//! Diagnostic Policy Service (DPS) keeps a T1 sensor open and Windows then
//! refuses to switch the T1. Pause it while the T1 is in use. Its startup type
//! and every other service stay as they are.
//!
//! In the first test on the sign-in screen the T1 always came back about twelve
//! seconds after this service had started again, whatever the user did. So a
//! service that has only just started cannot stop quickly. That is why the
//! sign-in service pauses it once for a whole check, not once for each switch.
use std::{
    ptr::null,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_SERVICE_REQUEST_TIMEOUT, GetLastError},
        System::Services::*,
    },
    core::w,
};

const START_PENDING_LIMIT: Duration = Duration::from_secs(20);
/// Longer than the twelve seconds above.
const STOP_LIMIT: Duration = Duration::from_secs(20);
const START_LIMIT: Duration = Duration::from_secs(25);
const POLL: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Running,
    Stopped,
    /// Unknown, changing, refusing stops, or needed by another service.
    Blocked,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Accepted,
    Denied,
    Unknown,
}
pub(crate) trait Control {
    fn state(&self) -> State;
    fn stop(&self) -> Stop;
    fn stopped(&self) -> bool;
    fn start(&self) -> bool;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// None when the T1 was left alone.
    pub result: Option<bool>,
    /// False if the service was running before and is not confirmed now.
    pub restored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    /// None when the T1 was left alone.
    pub result: Option<bool>,
    /// The service was running, and whoever called this must start it again.
    pub owed: bool,
}

/// Pause the service, do the work, and leave the service paused.
///
/// `strict` is for leaving Boot Camp mode: if the service cannot be paused,
/// do nothing. On the way back the T1 must be returned in every case.
/// `note(true)` records the pause before it happens, `note(false)` ends it.
pub(crate) fn hold(
    dps: Option<&dyn Control>,
    strict: bool,
    note: &dyn Fn(bool) -> bool,
    work: impl FnOnce() -> bool,
) -> Held {
    let untouched = |result| Held {
        result,
        owed: false,
    };
    let Some(dps) = dps else {
        return untouched((!strict).then(work));
    };
    match dps.state() {
        State::Stopped => return untouched(Some(work())),
        State::Blocked => return untouched((!strict).then(work)),
        State::Running => (),
    }
    if !note(true) && strict {
        return untouched(None);
    }
    let paused = match dps.stop() {
        Stop::Denied => {
            note(false);
            return untouched((!strict).then(work));
        }
        Stop::Accepted | Stop::Unknown => dps.stopped(),
    };
    Held {
        result: (paused || !strict).then(work),
        owed: true,
    }
}
/// The same for a single switch: start the service again right after it.
pub(crate) fn around(
    dps: Option<&dyn Control>,
    strict: bool,
    note: &dyn Fn(bool) -> bool,
    work: impl FnOnce() -> bool,
) -> Outcome {
    let held = hold(dps, strict, note, work);
    let restored = !held.owed || dps.is_some_and(Control::start);
    if held.owed && restored {
        note(false);
    }
    Outcome {
        result: held.result,
        restored,
    }
}

struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: exactly one owner for each valid service manager handle.
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
pub(crate) struct Dps(Handle);
impl Dps {
    pub(crate) fn open() -> Option<Self> {
        // SAFETY: the local machine and one literal service name. No right to
        // change configuration, delete, or control processes is requested.
        unsafe {
            let raw = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
            if raw.is_null() {
                return None;
            }
            let manager = Handle(raw);
            let dps = OpenServiceW(
                manager.0,
                w!("DPS"),
                SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS | SERVICE_STOP | SERVICE_START,
            );
            (!dps.is_null()).then(|| Self(Handle(dps)))
        }
    }
    fn query(&self) -> Option<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        // SAFETY: the buffer type matches SC_STATUS_PROCESS_INFO.
        let ok = unsafe {
            QueryServiceStatusEx(
                self.0.0,
                SC_STATUS_PROCESS_INFO,
                std::ptr::from_mut(&mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            )
        };
        (ok != 0).then_some(status)
    }
    fn unused(&self) -> bool {
        let mut entry = ENUM_SERVICE_STATUSW::default();
        let (mut required, mut count) = (0, 0);
        // SAFETY: minimal output buffer. Any error, including one that needs
        // more space, counts as in use. Dependents are never touched.
        let ok = unsafe {
            EnumDependentServicesW(
                self.0.0,
                SERVICE_ACTIVE,
                &mut entry,
                size_of::<ENUM_SERVICE_STATUSW>() as u32,
                &mut required,
                &mut count,
            )
        };
        ok != 0 && count == 0
    }
    fn until(&self, limit: Duration, wanted: u32, passing: &[u32]) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            match self.query().map(|s| s.dwCurrentState) {
                Some(s) if s == wanted => return true,
                Some(s) if passing.contains(&s) && Instant::now() < deadline => thread::sleep(POLL),
                _ => return false,
            }
        }
    }
}
impl Control for Dps {
    fn state(&self) -> State {
        // At startup the service may still be starting. Wait for it to settle.
        let settled = self.until(
            START_PENDING_LIMIT,
            SERVICE_RUNNING,
            &[SERVICE_START_PENDING],
        );
        match self.query() {
            Some(s) if s.dwCurrentState == SERVICE_STOPPED => State::Stopped,
            Some(s)
                if settled
                    && s.dwCurrentState == SERVICE_RUNNING
                    && s.dwControlsAccepted & SERVICE_ACCEPT_STOP != 0
                    && self.unused() =>
            {
                State::Running
            }
            _ => State::Blocked,
        }
    }
    fn stop(&self) -> Stop {
        let mut reply = SERVICE_STATUS::default();
        // SAFETY: an ordinary stop request for the one service opened above.
        unsafe {
            if ControlService(self.0.0, SERVICE_CONTROL_STOP, &mut reply) != 0 {
                Stop::Accepted
            } else if GetLastError() == ERROR_SERVICE_REQUEST_TIMEOUT {
                Stop::Unknown
            } else {
                Stop::Denied
            }
        }
    }
    fn stopped(&self) -> bool {
        self.until(
            STOP_LIMIT,
            SERVICE_STOPPED,
            &[SERVICE_STOP_PENDING, SERVICE_RUNNING],
        )
    }
    fn start(&self) -> bool {
        // A stop that is still in progress must finish before a start works.
        self.until(STOP_LIMIT, SERVICE_STOPPED, &[SERVICE_STOP_PENDING]);
        // SAFETY: the same service that was running before. If something else
        // already started it, this call fails and the check below succeeds.
        unsafe {
            StartServiceW(self.0.0, 0, null());
        }
        self.until(
            START_LIMIT,
            SERVICE_RUNNING,
            &[SERVICE_START_PENDING, SERVICE_STOPPED],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    struct Fake {
        state: State,
        stop: Stop,
        stopped: bool,
        starts: bool,
        log: RefCell<String>,
    }
    impl Fake {
        fn new(state: State, stop: Stop, stopped: bool, starts: bool) -> Self {
            Self {
                state,
                stop,
                stopped,
                starts,
                log: RefCell::default(),
            }
        }
        fn play(&self, strict: bool) -> (Outcome, String) {
            let out = around(
                Some(self),
                strict,
                &|on| {
                    self.log.borrow_mut().push(if on { '[' } else { ']' });
                    true
                },
                || {
                    self.log.borrow_mut().push('w');
                    true
                },
            );
            (out, self.log.take())
        }
    }
    impl Control for Fake {
        fn state(&self) -> State {
            self.state
        }
        fn stop(&self) -> Stop {
            self.log.borrow_mut().push('-');
            self.stop
        }
        fn stopped(&self) -> bool {
            self.stopped
        }
        fn start(&self) -> bool {
            self.log.borrow_mut().push('+');
            self.starts
        }
    }
    fn outcome(result: Option<bool>, restored: bool) -> Outcome {
        Outcome { result, restored }
    }
    #[test]
    fn running_service_is_paused_only_around_the_switch() {
        for strict in [true, false] {
            let x = Fake::new(State::Running, Stop::Accepted, true, true);
            assert_eq!(x.play(strict), (outcome(Some(true), true), "[-w+]".into()));
        }
    }
    #[test]
    fn a_service_someone_else_stopped_stays_stopped() {
        let x = Fake::new(State::Stopped, Stop::Denied, false, false);
        assert_eq!(x.play(true), (outcome(Some(true), true), "w".into()));
    }
    #[test]
    fn leaving_boot_camp_needs_a_confirmed_pause_but_returning_never_waits() {
        let x = Fake::new(State::Blocked, Stop::Accepted, true, true);
        assert_eq!(x.play(true), (outcome(None, true), "".into()));
        assert_eq!(x.play(false), (outcome(Some(true), true), "w".into()));
        let x = Fake::new(State::Running, Stop::Denied, false, true);
        assert_eq!(x.play(true), (outcome(None, true), "[-]".into()));
        assert_eq!(x.play(false), (outcome(Some(true), true), "[-]w".into()));
        let x = Fake::new(State::Running, Stop::Unknown, false, true);
        assert_eq!(x.play(true), (outcome(None, true), "[-+]".into()));
        assert_eq!(x.play(false), (outcome(Some(true), true), "[-w+]".into()));
    }
    #[test]
    fn a_failed_restart_is_reported_and_stays_on_record() {
        let x = Fake::new(State::Running, Stop::Accepted, true, false);
        assert_eq!(x.play(true), (outcome(Some(true), false), "[-w+".into()));
    }
    /// Like the real service: it stops when told, and stays stopped.
    #[derive(Default)]
    struct Live {
        stopped: std::cell::Cell<bool>,
        log: RefCell<String>,
    }
    impl Control for Live {
        fn state(&self) -> State {
            if self.stopped.get() {
                State::Stopped
            } else {
                State::Running
            }
        }
        fn stop(&self) -> Stop {
            self.log.borrow_mut().push('-');
            self.stopped.set(true);
            Stop::Accepted
        }
        fn stopped(&self) -> bool {
            self.stopped.get()
        }
        fn start(&self) -> bool {
            self.log.borrow_mut().push('+');
            self.stopped.set(false);
            true
        }
    }
    #[test]
    fn one_pause_covers_a_whole_check() {
        let x = Live::default();
        let switch = |strict| {
            hold(
                Some(&x),
                strict,
                &|on| {
                    x.log.borrow_mut().push(if on { '[' } else { ']' });
                    true
                },
                || {
                    x.log.borrow_mut().push('w');
                    true
                },
            )
        };
        let held = |owed| Held {
            result: Some(true),
            owed,
        };
        // There, back, and there again. Only the first one stops it.
        assert_eq!(switch(true), held(true));
        assert_eq!(switch(false), held(false));
        assert_eq!(switch(true), held(false));
        assert_eq!(x.log.take(), "[-www");
        // Someone else started it in the meantime: pause it once more.
        x.stopped.set(false);
        assert_eq!(switch(false), held(true));
        assert_eq!(x.log.take(), "[-w");
    }
    #[test]
    fn a_pause_that_is_not_confirmed_still_has_to_be_ended() {
        let x = Fake::new(State::Running, Stop::Accepted, false, true);
        let out = hold(Some(&x), true, &|_| true, || panic!("must not switch"));
        assert_eq!(
            out,
            Held {
                result: None,
                owed: true
            }
        );
        // Nothing was stopped, so there is nothing to start again.
        for (state, stop) in [
            (State::Stopped, Stop::Accepted),
            (State::Blocked, Stop::Accepted),
            (State::Running, Stop::Denied),
        ] {
            let x = Fake::new(state, stop, false, true);
            assert!(!hold(Some(&x), false, &|_| true, || true).owed);
        }
    }
    #[test]
    fn without_a_record_the_service_is_not_paused_to_leave_boot_camp() {
        let x = Fake::new(State::Running, Stop::Accepted, true, true);
        let out = around(Some(&x), true, &|_| false, || panic!("must not switch"));
        assert_eq!((out, x.log.take()), (outcome(None, true), "".into()));
        assert_eq!(
            around(None, true, &|_| true, || panic!("must not switch")),
            outcome(None, true)
        );
        assert_eq!(
            around(None, false, &|_| true, || true),
            outcome(Some(true), true)
        );
    }
}
