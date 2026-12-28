//! Serial, scoped child bindings. A failure at any step rolls back only
//! registrations created by this invocation, in reverse order.
use super::{Candidate, Inbox, Key};
use crate::{
    cycle::FULL,
    direct::{self, BOUND, PARTIAL, RETAINED, UNDONE},
    factory::FactoryData,
    hub::Map,
    pnp::{self, Bridge, Result},
    trial::Action,
    winusb::{FUNCTIONS, Function},
};
use std::{
    fmt,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(50);
/// For Windows to settle all three functions after a switch.
const SETTLE: Duration = Duration::from_secs(9);
/// For one driver change to show.
const CHANGE: Duration = Duration::from_secs(4);

/// What Windows says about one function.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Look {
    service: Option<String>,
    /// Windows chose a driver package, with or without a service.
    driver: bool,
    started: bool,
    problem: u32,
    /// Our interface GUID is registered for it.
    marker: bool,
}
impl Look {
    fn is(&self, service: &str) -> bool {
        self.service
            .as_ref()
            .is_some_and(|s| s.eq_ignore_ascii_case(service))
    }
    fn winusb(&self) -> bool {
        self.is("WinUSB")
    }
    /// WinUSB was chosen, and Windows has not finished with it.
    fn starting(&self) -> bool {
        self.winusb() && !self.started && self.problem == 0
    }
    /// As Windows leaves the function without us. It must never have started: a running
    /// function has problem 0 as well, and belongs to its driver.
    fn untouched(&self, f: Function) -> bool {
        if self.started {
            return false;
        }
        match f {
            // Windows' network driver is chosen, and fails. 10 is what a real T1 showed. The
            // others say as clearly that it was tried and does not run.
            Function::Control => self.is("UsbNcm") && matches!(self.problem, 10 | 31 | 37 | 39),
            // 28: Windows looked for a driver and found none. 0: a driver was taken away, by
            // `Lease::restore_one` for example. That stays so, also across restarts.
            Function::Data | Function::Sep => {
                self.service.is_none() && !self.driver && matches!(self.problem, 0 | 28)
            }
            // See `bar`.
            Function::Touch | Function::Display => false,
        }
    }
    /// Six bits of problem code, and above them what kind of driver it is.
    fn code(&self) -> u32 {
        let kind = if self.service.is_none() && !self.driver {
            0
        } else if self.is("UsbNcm") {
            1
        } else if self.winusb() {
            2
        } else {
            3
        };
        let problem = if self.started {
            63
        } else {
            self.problem.min(62)
        };
        (kind << 6) | problem
    }
}
impl fmt::Display for Look {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.write_str(match &self.service {
            Some(service) => service,
            None if self.driver => "a driver without a service",
            None => "no driver",
        })?;
        if self.started {
            out.write_str(", started")?;
        }
        write!(out, ", problem {}", self.problem)?;
        if self.marker {
            out.write_str(", marked")?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum State {
    Original,
    Ours,
    /// Windows dropped our driver choice but left our mark behind. This happens
    /// when any other WinUSB driver is installed, such as Apple's for an iPhone.
    Stale,
    /// Still changing, broken, or someone else's.
    Other,
}
fn state(f: Function, look: &Look) -> State {
    if look.untouched(f) {
        if look.marker {
            State::Stale
        } else {
            State::Original
        }
    } else if look.marker && look.winusb() && look.started && look.problem == 0 {
        State::Ours
    } else {
        State::Other
    }
}
struct Snapshot {
    id: String,
    node: u32,
    kind: State,
    look: Look,
}
enum Seen {
    Missing,
    Unreadable,
    Found(Snapshot),
}
type Survey = [Seen; 3];

fn active(t1: &Bridge) -> Result<Bridge> {
    let now = Bridge::find()?;
    if now.id != t1.id
        || now.port != t1.port
        || now.hub != t1.hub
        || Map::read(&now)?.active != 2
        || !crate::home::selection_fits(&now)?
    {
        return Err("T1 changed during access".into());
    }
    Ok(now)
}
fn read(parent: u32, id: String, f: Function) -> Result<Snapshot> {
    let node = pnp::locate(&id)?;
    if pnp::parent(node)? != parent {
        return Err("child parent changed".into());
    }
    let service = pnp::service_if_any(node)?;
    let (started, problem) = pnp::status(node)?;
    let look = Look {
        driver: service.is_some() || pnp::has_driver(node)?,
        service,
        started,
        problem,
        marker: Key::marked(node, f)?,
    };
    Ok(Snapshot {
        kind: state(f, &look),
        id,
        node,
        look,
    })
}
/// All three functions at once, so that the T1 is asked only once.
fn survey(t1: &Bridge) -> Survey {
    let Ok((parent, mut children)) = active(t1).and_then(|now| Ok((now.node, now.children()?)))
    else {
        return FUNCTIONS.map(|_| Seen::Unreadable);
    };
    FUNCTIONS.map(|f| {
        let Some(at) = children.iter().position(|c| c.number == f as u8) else {
            return Seen::Missing;
        };
        let id = children.swap_remove(at).id;
        read(parent, id, f).map_or(Seen::Unreadable, Seen::Found)
    })
}
fn snapshot(t1: &Bridge, function: Function) -> Result<Snapshot> {
    let seen = FUNCTIONS.into_iter().zip(survey(t1));
    match seen.into_iter().find(|(f, _)| *f == function) {
        Some((_, Seen::Found(s))) => Ok(s),
        Some((_, Seen::Missing)) | None => Err("T1 function missing".into()),
        Some((_, Seen::Unreadable)) => Err("T1 function unreadable".into()),
    }
}
pub(super) fn wait_for<T>(max: Duration, mut query: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + max;
    loop {
        if let Some(result) = query() {
            return Some(result);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(POLL);
    }
}

type Fits = fn(Function, &Look) -> bool;
/// Step byte 0xA0 plus the function: it is in a state that does not fit, see `Look::code`.
/// 0xB0 plus the function: it is missing (0), or could not be read (1).
fn fault(seen: &Survey, fits: Fits) -> Option<u32> {
    FUNCTIONS.into_iter().zip(seen).find_map(|(f, seen)| {
        let (step, detail) = match seen {
            Seen::Missing => (0xb0, 0),
            Seen::Unreadable => (0xb0, 1),
            Seen::Found(s) if !fits(f, &s.look) => (0xa0, s.look.code()),
            Seen::Found(_) => return None,
        };
        Some((step | f as u32) << 8 | detail)
    })
}
/// Is everything as it should be, twice in a row?
#[derive(Default)]
struct Calm(Option<Vec<Look>>);
impl Calm {
    fn now(&mut self, seen: &Survey, fits: Fits) -> bool {
        let looks: Vec<Look> = seen
            .iter()
            .filter_map(|s| match s {
                Seen::Found(s) => Some(s.look.clone()),
                _ => None,
            })
            .collect();
        let fine = fault(seen, fits).is_none().then_some(looks);
        let same = fine.is_some() && fine == self.0;
        self.0 = fine;
        same
    }
}
/// Wait for that. If it does not happen, the status says what stood in the way.
fn settle(t1: &Bridge, fits: Fits) -> (Survey, std::result::Result<(), u32>) {
    let mut calm = Calm::default();
    let mut last = survey(t1);
    let done = wait_for(SETTLE, || {
        last = survey(t1);
        calm.now(&last, fits).then_some(())
    });
    let result = done.ok_or_else(|| fault(&last, fits).unwrap_or(0x8100));
    (last, result)
}
fn linkable(f: Function, look: &Look) -> bool {
    state(f, look) != State::Other
}
fn all_ours(t1: &Bridge) -> bool {
    survey(t1)
        .iter()
        .all(|s| matches!(s, Seen::Found(s) if s.kind == State::Ours))
}
/// Biometric sessions can use only the three previously verified bindings.
/// A lost or replaced binding is never installed from the fingerprint app.
pub(crate) fn bound(t1: &Bridge) -> Option<Bridge> {
    wait_for(Duration::from_secs(8), || {
        if !all_ours(t1) {
            return None;
        }
        active(t1).ok()
    })
}

/// What the last link or removal saw, in words. Without it, only a code would be left.
static TRACE: Mutex<String> = Mutex::new(String::new());
/// Reading it empties it.
pub(crate) fn take_trace() -> String {
    std::mem::take(&mut *TRACE.lock().unwrap_or_else(|e| e.into_inner()))
}
pub(crate) fn note(what: &str) {
    let mut trace = TRACE.lock().unwrap_or_else(|e| e.into_inner());
    if !trace.is_empty() {
        trace.push(' ');
    }
    trace.push_str(what);
}
fn note_survey(when: &str, seen: &Survey) {
    let each = FUNCTIONS.into_iter().zip(seen).map(|(f, seen)| match seen {
        Seen::Missing => format!("{f:?} missing"),
        Seen::Unreadable => format!("{f:?} unreadable"),
        Seen::Found(s) => format!("{f:?} {}", s.look),
    });
    note(&format!("{when}: {}.", each.collect::<Vec<_>>().join("; ")));
}

/// Remove marks without a driver, so those functions count as untouched again. A link in
/// any other state is left alone and stops the repair.
fn clear_stale(t1: &Bridge) -> Result<()> {
    for f in FUNCTIONS {
        let s = snapshot(t1, f)?;
        if s.kind == State::Stale {
            Key::hardware(s.node, true)?.unregister(f)?;
        }
        if !matches!(snapshot(t1, f)?.kind, State::Original | State::Ours) {
            return Err("unexpected existing binding".into());
        }
    }
    Ok(())
}

struct Change {
    function: Function,
    id: String,
}
struct Lease<'a> {
    t1: &'a Bridge,
    changes: Vec<Change>,
}
impl Lease<'_> {
    fn bind(&mut self, f: Function) -> Result<()> {
        let target = snapshot(self.t1, f)?;
        match target.kind {
            State::Ours => return Ok(()),
            State::Original => (),
            _ => return Err("unexpected existing binding".into()),
        }
        // Windows kept the mark during the installation every time so far. Should it ever
        // drop it, the driver runs without our interface. Then do the same once more.
        for again in [false, true] {
            let candidate = Candidate::prepare(&target.id, Inbox::WinUsb)?;
            if candidate.info.DevInst != target.node || !candidate.verify(Inbox::WinUsb)? {
                return Err("driver preflight failed".into());
            }
            let key = Key::hardware(target.node, true)?;
            key.register(f)?;
            if !again {
                self.changes.push(Change {
                    function: f,
                    id: target.id.clone(),
                });
            }
            if !key.assigned(f)? {
                return Err("GUID did not persist".into());
            }
            drop(key);
            candidate.apply(target.node, Some(Inbox::WinUsb))?;
            let marked = wait_for(CHANGE, || {
                let now = snapshot(self.t1, f)
                    .ok()
                    .filter(|now| now.id == target.id && now.look.winusb() && now.look.started)?;
                match now.kind {
                    State::Ours => Some(true),
                    _ => (!now.look.marker).then_some(false),
                }
            });
            match marked {
                Some(true) => return Ok(()),
                Some(false) => note(&format!("{f:?} lost its mark.")),
                None => break,
            }
        }
        Err("device did not start with the expected binding".into())
    }
    /// Done once WinUSB and our mark are both gone. What Windows shows instead differs, so
    /// that is not a condition.
    fn restore_one(&self, change: &Change) -> Result<()> {
        let f = change.function;
        let target = snapshot(self.t1, f)?;
        if target.id != change.id {
            return Err("different child instance".into());
        }
        let mut applied = Ok(());
        if target.look.winusb() {
            // A class change can discard the initial GUID value. We know the
            // exact instance we changed in this process. No third-party
            // registration is ever touched (`read` enforces that check).
            let restore = if f == Function::Control {
                Some(Inbox::Ncm)
            } else {
                None
            };
            let candidate = Candidate::prepare(&target.id, restore.unwrap_or(Inbox::WinUsb))?;
            applied = candidate.apply(target.node, restore);
        }
        let gone = wait_for(CHANGE, || {
            let now = snapshot(self.t1, f).ok()?;
            if now.id != target.id || now.look.winusb() {
                return None;
            }
            if now.look.marker {
                // Look again before calling it done.
                let _ = Key::hardware(now.node, true).and_then(|key| key.unregister(f));
                return None;
            }
            Some(())
        });
        match gone {
            Some(()) => Ok(()),
            None => applied.and(Err("the link is still there".into())),
        }
    }
    fn rollback(&mut self) -> u32 {
        let mut status = UNDONE;
        while let Some(c) = self.changes.pop() {
            if let Err(why) = self.restore_one(&c) {
                note(&format!("{:?} not undone: {why}.", c.function));
                status = PARTIAL;
            }
        }
        status
    }
}
impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let _ = self.rollback();
    }
}
fn should_retain(status: u32) -> bool {
    // Require all three devices, an actual sent frame and a decoded IPv6
    // response on this isolated T1 link. Do not retain on an I/O failure.
    status & BOUND != 0
        && status & 0x87 == 0x87
        && status & 0x30 == 0
        && (status >> 8) & 255 >= direct::Phase::Hello as u32
}
/// Remove every link of ours, also half of one, or one that no longer works.
fn undo(t1: &Bridge) -> u32 {
    let (seen, _) = settle(t1, |_, look| !look.starting());
    note_survey("Before", &seen);
    let mut lease = Lease {
        t1,
        changes: Vec::with_capacity(3),
    };
    for (function, seen) in FUNCTIONS.into_iter().zip(&seen) {
        if let Seen::Found(s) = seen
            && s.look.marker
        {
            lease.changes.push(Change {
                function,
                id: s.id.clone(),
            });
        }
    }
    let status = lease.rollback();
    note_survey("After", &survey(t1));
    match fault(&seen, |_, _| true) {
        None => FULL | status,
        Some(why) => FULL | PARTIAL | why,
    }
}
/// Before anything that is worth telling.
pub(crate) fn forget_trace() {
    TRACE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}
pub(crate) fn session(t1: &Bridge, factory: Option<FactoryData>, action: Action) -> u32 {
    if action == Action::Undo {
        return undo(t1);
    }
    let (seen, settled) = settle(t1, linkable);
    note_survey("Before", &seen);
    if let Err(why) = settled {
        return FULL | why;
    }
    if clear_stale(t1).is_err() {
        return FULL | 0x8500;
    }
    let mut lease = Lease {
        t1,
        changes: Vec::with_capacity(3),
    };
    let Some(factory) = factory else {
        return FULL | 0x8300;
    };
    // Install the two originally unbound interfaces first, leaving the
    // Microsoft network class change until all other setup has succeeded.
    for f in [Function::Sep, Function::Data, Function::Control] {
        if let Err(e) = lease.bind(f) {
            note(&format!("{f:?} not linked: {e}."));
            note_survey("Then", &survey(t1));
            let code = e
                .split_once("0x")
                .and_then(|(_, n)| u32::from_str_radix(n, 16).ok())
                .map_or(255, |n| n & 255);
            return FULL | lease.rollback() | ((0x90 + f as u32) << 8) | code;
        }
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let response = active(t1)
        .ok()
        .and_then(|current| {
            let _worker = thread::Builder::new()
                .spawn(move || {
                    let result = direct::identify(&current, &factory, action == Action::Handshake);
                    let _ = tx.send(result);
                })
                .ok()?;
            rx.recv_timeout(Duration::from_secs(22)).ok()
        })
        .unwrap_or(0x8400);
    note_survey("After", &survey(t1));
    if should_retain(response) && all_ours(t1) {
        lease.changes.clear();
        FULL | RETAINED | response
    } else {
        FULL | lease.rollback() | response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PLAIN: [Function; 2] = [Function::Data, Function::Sep];
    fn look(service: &str, problem: u32) -> Look {
        Look {
            service: (!service.is_empty()).then(|| service.to_owned()),
            driver: !service.is_empty(),
            started: false,
            problem,
            marker: false,
        }
    }
    fn started(service: &str) -> Look {
        Look {
            started: true,
            ..look(service, 0)
        }
    }
    fn marked(look: Look) -> Look {
        Look {
            marker: true,
            ..look
        }
    }
    fn seen(looks: [Look; 3]) -> Survey {
        let mut looks = looks.into_iter();
        FUNCTIONS.map(|f| {
            let look = looks.next().unwrap();
            Seen::Found(Snapshot {
                id: String::new(),
                node: 0,
                kind: state(f, &look),
                look,
            })
        })
    }
    /// The second look in a row decides.
    fn ready(looks: [Look; 3]) -> bool {
        let seen = seen(looks);
        let mut calm = Calm::default();
        assert!(!calm.now(&seen, linkable));
        calm.now(&seen, linkable)
    }

    #[test]
    fn every_mac_without_links_can_be_linked() {
        let ncm = || look("UsbNcm", 10);
        // Never linked, or Windows dropped the links.
        assert!(ready([ncm(), look("", 28), look("", 28)]));
        // After our own removal. A real T1 stayed like this, also after a restart.
        assert!(ready([ncm(), look("", 0), look("", 0)]));
        assert!(ready([ncm(), look("", 28), look("", 0)]));
        // After Apple's iPhone driver took them, with our marks still there.
        assert!(ready([
            marked(ncm()),
            marked(look("", 28)),
            marked(look("", 28))
        ]));
        // Partly linked, or all of it.
        let ours = || marked(started("WinUSB"));
        assert!(ready([ncm(), look("", 0), ours()]));
        assert!(ready([ours(), ours(), ours()]));
    }
    #[test]
    fn what_undo_leaves_behind_can_be_linked_again() {
        // `restore_one` accepts anything without WinUSB and without our mark. These are the
        // states Windows really shows then.
        for f in PLAIN {
            for problem in [0, 28] {
                assert_eq!(state(f, &look("", problem)), State::Original);
            }
        }
        let control = Function::Control;
        assert_eq!(state(control, &look("UsbNcm", 10)), State::Original);
        // Seen for 180 ms after the network driver came back. Wait for the end of it.
        assert_eq!(state(control, &look("UsbNcm", 56)), State::Other);
    }
    #[test]
    fn a_running_function_is_never_taken() {
        for f in FUNCTIONS {
            for service in ["", "UsbNcm", "HidUsb", "WinUSB"] {
                for problem in [0, 10, 28] {
                    for marker in [false, true] {
                        let look = Look {
                            marker,
                            problem,
                            ..started(service)
                        };
                        let ours = service == "WinUSB" && marker && problem == 0;
                        let want = if ours { State::Ours } else { State::Other };
                        assert_eq!(state(f, &look), want, "{f:?} {look}");
                    }
                }
            }
        }
    }
    #[test]
    fn other_drivers_and_unclear_states_are_left_alone() {
        for f in FUNCTIONS {
            for problem in [0, 1, 10, 14, 18, 22, 28, 56] {
                for service in ["HidUsb", "WinUSB"] {
                    assert_eq!(state(f, &look(service, problem)), State::Other);
                }
                // Some packages install a driver without a service.
                let silent = Look {
                    driver: true,
                    ..look("", problem)
                };
                assert_eq!(state(f, &silent), State::Other);
            }
            // Not finished, disabled by the user, or waiting for a restart.
            for problem in [1, 14, 18, 22, 56] {
                assert_eq!(state(f, &look("", problem)), State::Other);
                assert_eq!(state(f, &look("UsbNcm", problem)), State::Other);
            }
        }
        let control = Function::Control;
        assert_eq!(state(control, &look("", 28)), State::Other);
        assert_eq!(state(control, &look("UsbNcm", 0)), State::Other);
        for f in PLAIN {
            assert_eq!(state(f, &look("UsbNcm", 10)), State::Other);
        }
    }
    #[test]
    fn a_link_counts_only_once_it_runs() {
        for f in FUNCTIONS {
            let starting = marked(look("WinUSB", 0));
            assert!(starting.starting());
            assert_eq!(state(f, &starting), State::Other);
            assert_eq!(state(f, &marked(look("WinUSB", 10))), State::Other);
            assert_eq!(state(f, &marked(started("WinUSB"))), State::Ours);
        }
        assert!(!marked(look("WinUSB", 10)).starting());
        assert!(!marked(started("WinUSB")).starting());
        let ours = || marked(started("WinUSB"));
        assert!(!ready([ours(), marked(look("WinUSB", 0)), ours()]));
    }
    #[test]
    fn only_a_mark_without_its_driver_is_stale() {
        let control = Function::Control;
        assert_eq!(state(control, &marked(look("UsbNcm", 10))), State::Stale);
        for f in PLAIN {
            for problem in [0, 28] {
                assert_eq!(state(f, &marked(look("", problem))), State::Stale);
            }
        }
        for f in FUNCTIONS {
            for service in ["WinUSB", "HidUsb"] {
                assert_ne!(state(f, &marked(look(service, 10))), State::Stale);
                assert_ne!(state(f, &marked(started(service))), State::Stale);
            }
        }
    }
    #[test]
    fn a_change_starts_the_wait_again() {
        let first = seen([look("UsbNcm", 10), look("", 28), look("", 28)]);
        let second = seen([look("UsbNcm", 10), look("", 28), look("", 0)]);
        let bad = seen([look("UsbNcm", 56), look("", 28), look("", 0)]);
        let mut calm = Calm::default();
        for (seen, done) in [
            (&first, false),
            (&second, false),
            (&bad, false),
            (&second, false),
            (&second, true),
        ] {
            assert_eq!(calm.now(seen, linkable), done);
        }
        // Three times nothing is not calm.
        let nothing = FUNCTIONS.map(|_| Seen::Missing);
        assert!(!calm.now(&nothing, linkable) && !calm.now(&nothing, linkable));
    }
    #[test]
    fn the_status_names_the_function_and_its_state() {
        let ncm = || look("UsbNcm", 10);
        let code = |looks| fault(&seen(looks), linkable);
        assert_eq!(code([ncm(), look("", 0), look("", 28)]), None);
        assert_eq!(code([ncm(), look("", 14), look("", 0)]), Some(0xa50e));
        assert_eq!(
            code([started("UsbNcm"), look("", 0), look("", 0)]),
            Some(0xa47f)
        );
        assert_eq!(code([ncm(), look("", 0), look("HidUsb", 0)]), Some(0xa7c0));
        assert_eq!(code([ncm(), look("WinUSB", 99), ncm()]), Some(0xa5be));
        let silent = Look {
            driver: true,
            ..look("", 0)
        };
        assert_eq!(code([ncm(), silent, look("", 0)]), Some(0xa5c0));
        let mut some = seen([ncm(), look("", 0), look("", 0)]);
        some[1] = Seen::Missing;
        assert_eq!(fault(&some, linkable), Some(0xb500));
        some[1] = Seen::Unreadable;
        assert_eq!(fault(&some, |_, _| true), Some(0xb501));
    }
    #[test]
    fn a_later_try_does_not_get_the_words_of_an_earlier_one() {
        // The only test that uses this text.
        note("Before.");
        note("After.");
        assert_eq!(take_trace(), "Before. After.");
        assert_eq!(take_trace(), "");
    }
    #[test]
    fn a_state_is_told_in_words() {
        assert_eq!(look("", 0).to_string(), "no driver, problem 0");
        assert_eq!(
            marked(started("WinUSB")).to_string(),
            "WinUSB, started, problem 0, marked"
        );
    }
    #[test]
    fn no_retention_on_missing_binding_or_failed_network() {
        let good = BOUND | ((direct::Phase::Hello as u32) << 8) | 0x87;
        assert!(should_retain(good));
        for bit in [BOUND, 1, 2, 4, 0x80] {
            assert!(!should_retain(good ^ bit));
        }
        assert!(!should_retain(good | 16));
        assert!(!should_retain(good | 32));
        assert!(!should_retain(
            BOUND | ((direct::Phase::Connect as u32) << 8) | 0x87
        ));
    }
}
