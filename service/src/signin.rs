//! The conversation with the tile on the Windows sign-in screen.
//!
//! One connection is one attempt. The password travels back over the same
//! connection that asked for it, once, and only after the caller was checked.
//! The tile never learns "matched" as such, so there is nothing to fake.
use crate::{
    account::{MAX_ACCOUNTS, is_sid},
    host::Event,
    policy::MAX_MISSES,
    wire::Message,
};
use std::{
    io::{Read, Write},
    sync::mpsc::{RecvTimeoutError, channel},
    time::Duration,
};
use t1_windows::vault::Secret;

/// The tile asks for a finger, see `Asked`.
pub const ASK: u8 = 32;
/// The tile passes on that Windows refused the sign-in: two status codes and whose it was.
pub const REFUSED_BY_WINDOWS: u8 = 33;
/// The tile's own messages are small.
const LIMIT: usize = 1024;

/// Whose finger is good for this screen.
pub struct Asked {
    /// Only the user of the locked session can go on. At the sign-in screen it is anyone who
    /// is shown.
    pub own: bool,
    /// The accounts that the screen shows, as SIDs.
    pub people: Vec<String>,
}
impl Asked {
    /// One byte, 1 for everyone and 2 for the own user, then each SID after its length.
    fn read(body: &[u8]) -> Option<Self> {
        let [scope @ 1..=2, rest @ ..] = body else {
            return None;
        };
        let (mut rest, mut people) = (rest, Vec::new());
        while let [size, more @ ..] = rest {
            let (one, more) = more.split_at_checked(usize::from(*size))?;
            let one = sid(one)?;
            if people.len() == MAX_ACCOUNTS || people.contains(&one) {
                return None;
            }
            people.push(one);
            rest = more;
        }
        let own = *scope == 2;
        (!people.is_empty()).then_some(Self { own, people })
    }
}
fn sid(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    is_sid(text).then(|| text.into())
}

/// Why there is no password. The tile has its own words for each of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Why {
    /// Nothing is wrong. Ask again in a second.
    NotReady = 1,
    /// The T1 or the service has a problem.
    Unavailable = 2,
    /// Too many wrong fingers, or the last sign-in did not finish.
    PasswordNeeded = 3,
    /// Windows refused the stored password.
    PasswordChanged = 4,
    NoTouch = 5,
    NoMatch = 6,
    /// No password or no fingerprint is stored.
    NotSetUp = 7,
    Stopped = 8,
    /// The finger's account cannot sign in on this screen.
    NotHere = 9,
}
pub enum Update {
    Preparing,
    Touch,
    Missed,
    /// Wrong fingers in a row so far, also from earlier checks.
    Tries(u8),
    /// SID, domain, user and password, see `bundle`.
    Granted(Secret),
    /// With a SID if it is about one person. The others can go on then.
    Refused(Why, Option<String>),
}
impl Update {
    fn message(&self) -> Message {
        match self {
            Self::Preparing => Message::new(64, &[]),
            Self::Touch => Message::new(65, &[]),
            Self::Missed => Message::new(66, &[]),
            Self::Granted(body) => Message::new(67, &body.0),
            Self::Refused(why, who) => {
                let who = who.as_deref().unwrap_or_default();
                Message::new(68, &[&[*why as u8], who.as_bytes()].concat())
            }
            Self::Tries(n) => Message::new(69, &[*n, MAX_MISSES]),
        }
    }
    fn last(&self) -> bool {
        matches!(self, Self::Granted(_) | Self::Refused(..))
    }
}
/// Length-prefixed UTF-16 texts. Everything is copied once, into one buffer
/// that is wiped afterwards.
pub fn bundle(parts: &[&[u16]]) -> Option<Secret> {
    let size = parts.iter().map(|p| 2 + p.len() * 2).sum();
    let mut out = Secret(Vec::with_capacity(size));
    for part in parts {
        let count = u16::try_from(part.len()).ok()?;
        out.0.extend_from_slice(&count.to_le_bytes());
        for unit in *part {
            out.0.extend_from_slice(&unit.to_le_bytes());
        }
    }
    Some(out)
}
/// The caller's end of one connection.
pub trait Line: Read + Write {
    /// The other side hung up.
    fn gone(&self) -> bool;
}

/// Serve one connection from the sign-in screen. `entitled` checks who holds the
/// other end, at the start and again right before the password is sent.
pub fn attend<L: Line>(
    line: &mut L,
    id: u64,
    entitled: impl Fn(&L) -> bool,
    stopping: impl Fn() -> bool,
    send: impl Fn(Event),
) {
    if !entitled(line) {
        return;
    }
    let Ok(request) = Message::read_up_to(line, LIMIT) else {
        return;
    };
    let asked = match (request.kind, request.body.0.as_slice()) {
        (ASK, body) => Asked::read(body),
        (REFUSED_BY_WINDOWS, [a, b, c, d, e, f, g, h, who @ ..]) => {
            let status = u32::from_le_bytes([*a, *b, *c, *d]);
            let detail = u32::from_le_bytes([*e, *f, *g, *h]);
            if let Some(who) = sid(who) {
                send(Event::RefusedByWindows(who, status, detail));
            }
            return;
        }
        _ => return,
    };
    let Some(asked) = asked else {
        return;
    };
    let (caller, updates) = channel();
    send(Event::SignIn(id, asked, caller));
    let mut sent = false;
    loop {
        let update = match updates.recv_timeout(Duration::from_millis(100)) {
            Ok(update) => update,
            Err(RecvTimeoutError::Timeout) if line.gone() || stopping() => break,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // Never put the password on a line nobody holds any more, or somebody
        // else does. After a user switch the Mac shows another session.
        let secret = matches!(update, Update::Granted(_));
        if line.gone() || (secret && !entitled(line)) {
            break;
        }
        sent = secret;
        if update.message().write(line).is_err() {
            break;
        }
        if update.last() {
            // Wait until the tile hangs up, so it has read everything.
            let _ = line.read(&mut [0]);
            return;
        }
    }
    send(Event::Gone(id, sent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        io::{Cursor, Result},
        sync::mpsc::Sender,
    };

    struct Tape {
        input: Cursor<Vec<u8>>,
        out: Vec<u8>,
        gone: Cell<bool>,
        /// How many more checks of the caller succeed.
        checks: Cell<u32>,
        broken: bool,
    }
    impl Read for Tape {
        fn read(&mut self, b: &mut [u8]) -> Result<usize> {
            self.input.read(b)
        }
    }
    impl Write for Tape {
        fn write(&mut self, b: &[u8]) -> Result<usize> {
            if self.broken {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            self.out.write(b)
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }
    impl Line for Tape {
        fn gone(&self) -> bool {
            self.gone.get()
        }
    }
    const A: &str = "S-1-5-21-1";
    const B: &str = "S-1-5-21-2";
    /// What the tile sends to ask for a finger.
    fn wanted(scope: u8, people: &[&str]) -> Vec<u8> {
        let mut body = vec![scope];
        for one in people {
            body.push(one.len() as u8);
            body.extend_from_slice(one.as_bytes());
        }
        body
    }
    fn ask() -> Tape {
        tape(ASK, &wanted(1, &[A]))
    }
    fn tape(kind: u8, body: &[u8]) -> Tape {
        let mut raw = Vec::new();
        Message::new(kind, body).write(&mut raw).unwrap();
        Tape {
            input: Cursor::new(raw),
            out: Vec::new(),
            gone: Cell::new(false),
            checks: Cell::new(9),
            broken: false,
        }
    }
    /// Run one connection. `script` plays the service's part.
    fn run(mut line: Tape, script: impl Fn(Sender<Update>)) -> (Vec<u8>, Vec<&'static str>) {
        let seen = RefCell::new(Vec::new());
        attend(
            &mut line,
            7,
            |line| {
                let left = line.checks.get();
                line.checks.set(left.saturating_sub(1));
                left > 0
            },
            || false,
            |event| {
                seen.borrow_mut().push(match event {
                    Event::SignIn(7, _, caller) => {
                        script(caller);
                        "ask"
                    }
                    Event::Gone(7, false) => "gone, not sent",
                    Event::Gone(7, true) => "gone, maybe sent",
                    Event::RefusedByWindows(who, 0xc000_006d, 5) if who == B => "refused",
                    _ => "other",
                });
            },
        );
        let mut raw = line.out.as_slice();
        let mut kinds = Vec::new();
        while let Ok(m) = Message::read(&mut raw) {
            kinds.push(m.kind);
        }
        (kinds, seen.into_inner())
    }

    #[test]
    fn an_attempt_ends_with_exactly_one_final_answer() {
        let secret = || Update::Granted(Secret(vec![1, 2]));
        let out = run(ask(), |c| {
            for u in [
                Update::Preparing,
                Update::Touch,
                Update::Tries(1),
                Update::Missed,
                secret(),
                secret(),
            ] {
                let _ = c.send(u);
            }
        });
        assert_eq!(out, (vec![64, 65, 69, 66, 67], vec!["ask"]));
        let out = run(ask(), |c| {
            let _ = c.send(Update::Refused(Why::NoMatch, None));
            let _ = c.send(secret());
        });
        assert_eq!(out, (vec![68], vec!["ask"]));
    }
    #[test]
    fn nothing_is_sent_after_the_tile_hung_up() {
        let line = ask();
        line.gone.set(true);
        let grant = |c: Sender<Update>| {
            let _ = c.send(Update::Granted(Secret(vec![1])));
        };
        assert_eq!(run(line, grant), (vec![], vec!["ask", "gone, not sent"]));
        // Part of it may have arrived, so this counts as sent.
        let mut line = ask();
        line.broken = true;
        assert_eq!(run(line, grant), (vec![], vec!["ask", "gone, maybe sent"]));
    }
    #[test]
    fn the_caller_is_checked_at_the_start_and_before_the_password() {
        let script = |c: Sender<Update>| {
            let _ = c.send(Update::Touch);
            let _ = c.send(Update::Granted(Secret(vec![1])));
        };
        for (checks, expected) in [
            (0, (vec![], vec![])),
            (1, (vec![65], vec!["ask", "gone, not sent"])),
            (2, (vec![65, 67], vec!["ask"])),
        ] {
            let line = ask();
            line.checks.set(checks);
            assert_eq!(run(line, script), expected);
        }
    }
    #[test]
    fn a_silent_end_of_the_service_side_is_reported() {
        let out = run(ask(), drop);
        assert_eq!(out, (vec![], vec!["ask", "gone, not sent"]));
    }
    #[test]
    fn a_refusal_by_windows_is_passed_on_and_anything_else_ignored() {
        let mut body = 0xc000_006du32.to_le_bytes().to_vec();
        body.extend(5u32.to_le_bytes());
        // Without a name it is nobody's.
        let nobody = body.clone();
        body.extend_from_slice(B.as_bytes());
        let out = run(tape(REFUSED_BY_WINDOWS, &body), drop);
        assert_eq!(out, (vec![], vec!["refused"]));
        body.push(b' ');
        for bad in [
            tape(REFUSED_BY_WINDOWS, &nobody),
            tape(REFUSED_BY_WINDOWS, &nobody[..7]),
            tape(REFUSED_BY_WINDOWS, &body),
            tape(16, &wanted(1, &[A])),
        ] {
            assert_eq!(run(bad, drop), (vec![], vec![]));
        }
    }
    #[test]
    fn only_a_clear_question_gets_an_answer() {
        let sids: Vec<String> = (1..=6).map(|n| format!("S-1-5-21-{n}")).collect();
        let sids: Vec<&str> = sids.iter().map(String::as_str).collect();
        for (scope, count) in [(1, 1), (2, 1), (1, 5), (2, 5)] {
            let asked = Asked::read(&wanted(scope, &sids[..count])).unwrap();
            assert!(asked.own == (scope == 2) && asked.people == sids[..count]);
        }
        let good = wanted(1, &[A, B]);
        let long = format!("S-1-{}", "1".repeat(181));
        for bad in [
            &[][..],
            &wanted(1, &[]),
            &wanted(0, &[A]),
            &wanted(3, &[A]),
            &wanted(1, &sids),
            &wanted(1, &[A, B, A]),
            &wanted(1, &["someone"]),
            &wanted(1, &[&long]),
            &good[..good.len() - 1],
            &[&good[..], &[0]].concat(),
        ] {
            assert!(Asked::read(bad).is_none());
            assert_eq!(run(tape(ASK, bad), drop), (vec![], vec![]));
        }
        let long = &long[..184];
        let five: Vec<String> = (0..5).map(|n| format!("{}{n}", &long[..183])).collect();
        let five: Vec<&str> = five.iter().map(String::as_str).collect();
        let most = wanted(2, &five);
        assert!(most.len() <= LIMIT && Asked::read(&most).is_some());
        assert_eq!(run(tape(ASK, &[1; LIMIT + 1]), drop), (vec![], vec![]));
    }
    #[test]
    fn a_reason_says_whom_it_is_about() {
        let body = |who: Option<&str>| {
            let update = Update::Refused(Why::NotHere, who.map(str::to_owned));
            update.message().body.0.clone()
        };
        assert_eq!(body(None), [9]);
        assert_eq!(body(Some("S-1-5")), b"\x09S-1-5");
    }
    #[test]
    fn a_bundle_is_exact() {
        let out = bundle(&[&[65], &[], &[0xd83d, 0xde00]]).unwrap();
        assert_eq!(out.0, [1, 0, 65, 0, 0, 0, 2, 0, 0x3d, 0xd8, 0x00, 0xde]);
        assert!(bundle(&[&[0; 70_000]]).is_none());
    }
}
