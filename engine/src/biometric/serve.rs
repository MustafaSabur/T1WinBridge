//! Armed session for the sign-in service. The T1 is prepared once, then each
//! request gets exactly one scan. Nothing here retries a scan, re-arms on its
//! own, or turns a result into a Windows credential.
use super::{
    Progress, Result, Step,
    change::has_keys,
    pair::{Id, Saved},
    startup::Stage,
    work::{Outcome, Reader, Work},
};
use crate::vault::Store;
use std::{
    cell::Cell,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

/// The private USB link stops after ten minutes, and the supervisor in
/// trial.rs cancels after 470 seconds. Give the T1 back well before both.
pub const IDLE_LIMIT: Duration = Duration::from_secs(360);
const POLL: Duration = Duration::from_millis(100);
/// Time to lift a finger that was not recognized, before the sensor may look again.
pub(super) const LIFT: Duration = Duration::from_millis(900);

/// The last session did not end well, so the T1 may be in any state.
static DOUBT: AtomicBool = AtomicBool::new(false);
/// A session starts. In doubt until it has ended well too. Returns whether the last one did not.
pub(super) fn begin() -> bool {
    DOUBT.swap(true, Ordering::AcqRel)
}
pub(super) fn settle(clean: bool) {
    DOUBT.store(!clean, Ordering::Release);
}
/// Also true if only the network link did not close, whatever the session itself says.
pub(crate) fn in_doubt() -> bool {
    DOUBT.load(Ordering::Acquire)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The SID of the finger's owner.
    Matched(String),
    Rejected,
    Cancelled,
    TimedOut,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The T1 is ready. `restored` means the saved records had to be loaded.
    Armed { restored: bool },
    /// The sensor is waiting for a finger for this ticket.
    Touch(u64),
    /// Final answer, sent only after the Secure Enclave session that scanned
    /// the finger closed cleanly. The T1 may still be busy for a moment.
    Answer(u64, Answer),
}
/// The service side holds the other ends. Tickets are nonzero and increasing.
pub struct Port {
    requests: Receiver<u64>,
    events: Sender<Event>,
}
impl Port {
    pub fn new(requests: Receiver<u64>, events: Sender<Event>) -> Self {
        Self { requests, events }
    }
    /// Wait for the next ticket. `Disconnected` means the caller is done.
    pub fn request(&self, wait: Duration) -> std::result::Result<u64, RecvTimeoutError> {
        self.requests.recv_timeout(wait)
    }
    /// False means nobody is listening any more.
    pub fn send(&self, event: Event) -> bool {
        self.events.send(event).is_ok()
    }
}

/// Hand out one scan per request until the caller stops, hangs up, or the
/// idle limit passes. The first device error ends the whole session.
fn attend(
    port: &Port,
    limit: Duration,
    stopping: impl Fn() -> bool,
    mut scan: impl FnMut(u64, &dyn Fn(Answer)) -> Result<()>,
) -> Result<()> {
    let start = Instant::now();
    let mut last = 0;
    while !stopping() && start.elapsed() < limit {
        let ticket = match port.request(POLL) {
            Ok(ticket) => ticket,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if ticket <= last {
            // A repeated or stale ticket must never start a scan.
            return Err(Step::Internal);
        }
        last = ticket;
        let heard = Cell::new(true);
        scan(ticket, &|answer| {
            heard.set(port.send(Event::Answer(ticket, answer)));
        })?;
        if !heard.get() {
            break;
        }
    }
    Ok(())
}

/// One scan. If the T1 lost the saved fingerprints, load them once and scan once
/// more, as T1Bridge does. Returns the finger that the T1 named.
///
/// T1Bridge also loads the keys again after every scan. The T1 seems to have room
/// for some 64 of those loads, and then takes no more until it starts anew. But it
/// checks its keys itself, before it arms the sensor. So load them only if it says
/// they are `missing`.
pub(super) fn scan(
    mut session: impl FnMut() -> Result<Outcome>,
    mut load_keys: impl FnMut() -> Result<()>,
    missing: impl Fn() -> bool,
) -> Result<Id> {
    let (mut restored, mut loaded) = (false, false);
    loop {
        match session() {
            Ok(Outcome::Matched(id)) => return Ok(id),
            Ok(Outcome::Restored) if !restored => {
                restored = true;
                load_keys()?;
            }
            Err(Step::Authorize) if !loaded && missing() => {
                loaded = true;
                load_keys()?;
            }
            Ok(_) => return Err(Step::Reacquire),
            Err(step) => return Err(step),
        }
    }
}
/// What a scan says to the one who asked. An error ends the whole session instead.
fn answer(
    scanned: Result<Id>,
    owner: impl FnOnce(Id) -> Option<String>,
    stopping: bool,
) -> Result<Answer> {
    match scanned {
        // A finger without owner opens nothing.
        Ok(id) => Ok(owner(id).map_or(Answer::Rejected, Answer::Matched)),
        Err(Step::Rejected) => Ok(Answer::Rejected),
        Err(Step::TimedOut) => Ok(Answer::TimedOut),
        Err(Step::Cancelled) if !stopping => Ok(Answer::Cancelled),
        Err(step) => Err(step),
    }
}
/// Get the T1 ready for scans. Returns whether the fingerprints had to be loaded.
/// Load the keys first only in `doubt`, or after any trouble without them.
fn prepare(
    doubt: bool,
    mut load_keys: impl FnMut() -> Result<()>,
    mut live: impl FnMut() -> Result<bool>,
    load: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let mut keys = doubt;
    if keys {
        load_keys()?;
    }
    let loaded = match live() {
        Err(step) if !keys && step != Step::Cancelled => {
            keys = true;
            load_keys()?;
            live()?
        }
        other => other?,
    };
    if loaded {
        return Ok(false);
    }
    if !keys {
        // It started anew and lost the fingerprints, so it lost the keys too.
        load_keys()?;
    }
    load()?;
    Ok(true)
}
/// What the T1's security chip answers when the keys are not loaded or locked:
/// its own error, or T1Bridge's check of the state. See `stage_code` in
/// win_session.c.
pub(super) fn says_missing(detail: u8) -> bool {
    matches!(detail, 1 | 111 | 129 | 130)
}

/// Before scans and before every change: the T1 has the saved fingers loaded.
pub(super) fn ready(
    r: &impl Reader,
    progress: &Progress,
    saved: &Saved,
    doubt: bool,
) -> Result<bool> {
    let restored = prepare(
        doubt,
        || r.keys(Stage::InitialRelay),
        || {
            progress.update(Step::ReadIdentities);
            let live = r.live();
            progress.mark("list");
            let live = live?;
            if live.is_empty() {
                return Ok(false);
            }
            saved.fitting(&live).map(|_| true)
        },
        || {
            if !matches!(
                r.session(Work::Restore(saved))?,
                Outcome::Restored | Outcome::Live
            ) {
                return Err(Step::Internal);
            }
            progress.mark("load");
            r.keys(Stage::Relay)
        },
    )?;
    // Whatever did not work at once is over.
    progress.detail.store(0, Ordering::Release);
    Ok(restored)
}
pub(super) fn serve(
    r: &impl Reader,
    store: &dyn Store,
    progress: &Progress,
    port: &Port,
    doubt: bool,
) -> Result<()> {
    let saved = committed(store)?;
    let restored = ready(r, progress, &saved, doubt)?;
    if !port.send(Event::Armed { restored }) {
        return Ok(());
    }
    attend(
        port,
        IDLE_LIMIT,
        || r.stopping(),
        |ticket, tell| {
            progress.begin_scan(ticket);
            let scanned = scan(
                || r.session(Work::Match(&saved, None)),
                || r.keys(Stage::Relay),
                || r.missing(),
            );
            let answer = answer(scanned, |id| saved.owner(id), r.stopping());
            // From here a cancelled ticket no longer interrupts the clean-up.
            progress.end_scan();
            let answer = answer?;
            progress.mark("answer");
            let again = answer == Answer::Rejected;
            tell(answer);
            if again {
                r.wait(LIFT);
            }
            Ok(())
        },
    )
}
/// What is saved, if someone can sign in with it.
pub(super) fn committed(store: &dyn Store) -> Result<Saved> {
    let saved = Saved::read(store)?;
    if saved.fingers().is_empty() || !has_keys(store)? {
        return Err(Step::Missing);
    }
    Ok(saved)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::biometric::Mode;
    use std::{cell::RefCell, sync::mpsc};

    fn port() -> (Sender<u64>, Receiver<Event>, Port) {
        let (tx, requests) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        (tx, rx, Port::new(requests, events))
    }

    #[test]
    fn each_request_gets_one_scan_and_one_answer() {
        let (tx, rx, port) = port();
        for t in [1, 2, 9] {
            tx.send(t).unwrap();
        }
        drop(tx);
        let mut seen = Vec::new();
        let out = attend(
            &port,
            IDLE_LIMIT,
            || false,
            |t, tell| {
                seen.push(t);
                tell(Answer::Rejected);
                Ok(())
            },
        );
        assert_eq!(out, Ok(()));
        assert_eq!(seen, [1, 2, 9]);
        let answers: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            answers,
            [1, 2, 9].map(|t| Event::Answer(t, Answer::Rejected))
        );
    }
    #[test]
    fn repeated_or_stale_tickets_never_scan() {
        for pair in [[3, 3], [3, 2], [3, 0]] {
            let (tx, rx, port) = port();
            for t in pair {
                tx.send(t).unwrap();
            }
            let mut scans = 0;
            let out = attend(
                &port,
                IDLE_LIMIT,
                || false,
                |_, tell| {
                    scans += 1;
                    tell(Answer::Rejected);
                    Ok(())
                },
            );
            assert_eq!((out, scans), (Err(Step::Internal), 1));
            assert_eq!(rx.try_iter().count(), 1);
        }
    }
    #[test]
    fn device_error_ends_the_session_without_an_answer() {
        let (tx, rx, port) = port();
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        let out = attend(&port, IDLE_LIMIT, || false, |_, _| Err(Step::Relay));
        assert_eq!(out, Err(Step::Relay));
        assert!(rx.try_iter().next().is_none());
    }
    #[test]
    fn nobody_listening_ends_the_session() {
        let (tx, rx, port) = port();
        drop(rx);
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        let mut scans = 0;
        let out = attend(
            &port,
            IDLE_LIMIT,
            || false,
            |_, tell| {
                scans += 1;
                tell(Answer::Rejected);
                Ok(())
            },
        );
        assert_eq!((out, scans), (Ok(()), 1));
    }
    #[test]
    fn stop_and_idle_limit_return_the_reader() {
        let (tx, _rx, port) = port();
        tx.send(1).unwrap();
        let scan = |_, _: &dyn Fn(Answer)| -> Result<()> { panic!("must not scan") };
        assert_eq!(attend(&port, IDLE_LIMIT, || true, scan), Ok(()));
        assert_eq!(attend(&port, Duration::ZERO, || false, scan), Ok(()));
    }

    type Script = Vec<Result<Outcome>>;
    const FINGER: Id = [7; 16];
    const YES: Result<Outcome> = Ok(Outcome::Matched(FINGER));
    /// o = scan, m = the T1 was asked whether its keys are missing, k = load the keys.
    fn play(script: Script, missing: bool, keys: Result<()>) -> (Result<Id>, String) {
        let log = RefCell::new(String::new());
        let mut script = script.into_iter();
        let step = |c| log.borrow_mut().push(c);
        let out = scan(
            || {
                step('o');
                script.next().expect("unexpected extra scan")
            },
            || {
                step('k');
                keys
            },
            || {
                step('m');
                missing
            },
        );
        (out, log.into_inner())
    }
    #[test]
    fn a_scan_that_works_loads_no_keys() {
        assert_eq!(play(vec![YES], true, Ok(())), (Ok(FINGER), "o".into()));
        for step in [
            Step::Rejected,
            Step::TimedOut,
            Step::Cancelled,
            // A match is worthless if its own session did not close cleanly.
            Step::Teardown,
            Step::Network,
            Step::Internal,
        ] {
            let out = play(vec![Err(step)], true, Ok(()));
            assert_eq!(out, (Err(step), "o".into()));
        }
    }
    #[test]
    fn lost_fingerprints_are_loaded_once_only() {
        let restored = Ok(Outcome::Restored);
        for (script, keys, expected, steps) in [
            (vec![restored, YES], Ok(()), Ok(FINGER), "oko"),
            (vec![restored], Err(Step::Relay), Err(Step::Relay), "ok"),
            (vec![restored; 2], Ok(()), Err(Step::Reacquire), "oko"),
        ] {
            assert_eq!(play(script, false, keys), (expected, steps.into()));
        }
    }
    #[test]
    fn missing_keys_are_loaded_once_only() {
        let no = Err(Step::Authorize);
        let (denied, relay) = (Err(Step::Authorize), Err(Step::Relay));
        for (script, missing, keys, expected, steps) in [
            (vec![no, YES], true, Ok(()), Ok(FINGER), "omko"),
            (vec![no, no], true, Ok(()), denied, "omko"),
            (vec![no], false, Ok(()), denied, "om"),
            (vec![no], true, Err(Step::Relay), relay, "omk"),
        ] {
            assert_eq!(play(script, missing, keys), (expected, steps.into()));
        }
        // Never for the lock-up codes, a time-out or a broken connection.
        for code in [0, 102, 103, 106, 109, 110, 125, 126, 133, 254, 255] {
            assert!(!says_missing(code));
        }
    }
    #[test]
    fn unexpected_outcomes_and_shutdown_are_never_answers() {
        for step in [Outcome::Live, Outcome::Enrolled(FINGER), Outcome::Tidied] {
            let out = play(vec![Ok(step)], true, Ok(()));
            assert_eq!(out, (Err(Step::Reacquire), "o".into()));
        }
        let nobody = |_| None;
        let someone = |id| (id == FINGER).then(|| "S-1-5-21-1".to_owned());
        for (scanned, stopping, expected) in [
            (Ok(FINGER), false, Ok(Answer::Matched("S-1-5-21-1".into()))),
            (Ok([8; 16]), false, Ok(Answer::Rejected)),
            (Err(Step::Rejected), false, Ok(Answer::Rejected)),
            (Err(Step::TimedOut), false, Ok(Answer::TimedOut)),
            (Err(Step::Cancelled), false, Ok(Answer::Cancelled)),
            (Err(Step::Cancelled), true, Err(Step::Cancelled)),
            (Err(Step::Teardown), false, Err(Step::Teardown)),
        ] {
            assert_eq!(answer(scanned, someone, stopping), expected);
        }
        assert_eq!(answer(Ok(FINGER), nobody, false), Ok(Answer::Rejected));
    }
    #[test]
    fn a_t1_that_kept_the_fingerprint_loads_no_keys() {
        // k = load the keys, l = look at the list, f = load the fingerprint
        let (yes, no) = (Ok(true), Ok(false));
        let (open, stop) = (Err(Step::Open), Err(Step::Cancelled));
        for (doubt, live, expected, steps) in [
            (false, vec![yes], Ok(false), "l"),
            (true, vec![yes], Ok(false), "kl"),
            (false, vec![no], Ok(true), "lkf"),
            (true, vec![no], Ok(true), "klf"),
            (false, vec![open, yes], Ok(false), "lkl"),
            (false, vec![open, no], Ok(true), "lklf"),
            (false, vec![open, open], Err(Step::Open), "lkl"),
            (false, vec![stop], Err(Step::Cancelled), "l"),
            (true, vec![open], Err(Step::Open), "kl"),
        ] {
            let log = RefCell::new(String::new());
            let step = |c| log.borrow_mut().push(c);
            let mut live = live.into_iter();
            let out = prepare(
                doubt,
                || {
                    step('k');
                    Ok(())
                },
                || {
                    step('l');
                    live.next().expect("unexpected extra look")
                },
                || {
                    step('f');
                    Ok(())
                },
            );
            assert_eq!((out, log.borrow().as_str()), (expected, steps));
        }
        assert_eq!(
            prepare(true, || Err(Step::Relay), || Ok(true), || Ok(())),
            Err(Step::Relay)
        );
    }
    #[test]
    fn a_late_cancel_cannot_stop_a_newer_scan() {
        let p = Progress::new(Mode::Serve);
        p.begin_scan(4);
        p.revoke(3);
        assert!(!p.scan_revoked());
        p.revoke(4);
        assert!(p.scan_revoked());
        p.revoke(1);
        assert!(p.scan_revoked());
        p.end_scan();
        assert!(!p.scan_revoked());
        p.begin_scan(5);
        assert!(!p.scan_revoked());
    }
    #[test]
    fn the_time_of_each_part_is_kept_in_order() {
        let p = Progress::new(Mode::Serve);
        assert_eq!(p.timing(), "");
        std::thread::sleep(Duration::from_millis(30));
        p.mark("first");
        p.mark("second");
        let text = p.timing();
        let part = |i: usize| {
            let (name, time) = text.split(", ").nth(i).unwrap().split_once(' ').unwrap();
            (name.to_string(), time.parse::<u32>().unwrap())
        };
        assert!(part(0).0 == "first" && part(0).1 >= 30, "{text}");
        assert!(part(1).0 == "second" && part(1).1 < 30, "{text}");
        for _ in 0..200 {
            p.mark("more");
        }
        assert!(p.timing().len() < 1000);
        p.room.store(5, Ordering::Release);
        assert!(p.timing().ends_with(", the T1 has room for 5"));
    }
    #[test]
    fn a_finished_service_session_is_not_a_match_code() {
        let p = Progress::new(Mode::Serve);
        assert_ne!(p.code(Step::Served), p.code(Step::Matched));
    }
}
