//! The real tile and the real service code, talking over a real pipe. Only the
//! T1, Windows' answer and the stored password are simulated.
//! tools\Build.cmd builds the tile first and passes its location on.
use crate::{
    account::Stored,
    check::{
        self,
        tests::{Act, Sim, whose},
    },
    guard::Guard,
    host::{Event, Host, Job, Screen, Trigger, World},
    pipe::{Server, Stop},
    policy::Policy,
    signin::{self, Why, bundle},
    wire::Finger,
};
use std::{
    process::{Command as Program, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};
use t1_windows::{biometric::serve::Answer, recovery::Recovered, vault::Secret};
use windows_sys::core::w;

const A: &str = "S-1-5-21-1-2-3-1001";
const B: &str = "S-1-5-21-1-2-3-1002";
/// Not on the screen. Someone whose account is hidden, for example.
const C: &str = "S-1-5-21-1-2-3-1003";
/// SID, user and password.
const PEOPLE: [[&str; 3]; 3] = [
    [A, "someone", "p\u{e4}ss \u{1f600} word"],
    [B, "other", "second"],
    [C, "third", "never seen"],
];

struct Bench {
    events: Sender<Event>,
    sim: Arc<Sim>,
    stop: Arc<AtomicBool>,
    log: Vec<String>,
    screen: Screen,
}
impl World for Bench {
    fn recover(&mut self) {}
    fn begin(&mut self, job: Job) {
        let (events, sim) = (self.events.clone(), self.sim.clone());
        self.stop = Arc::default();
        let stop = self.stop.clone();
        thread::spawn(move || {
            let mut note = |n| {
                let _ = events.send(Event::Note(n, Screen::SignIn));
            };
            let report = check::run(sim, &stop, job.limits(), &mut note);
            let _ = events.send(Event::Finished(report));
        });
    }
    fn cancel(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
    fn resume_diagnostics(&mut self) {}
    fn forget_diagnostics(&mut self) {}
    fn queued(&self) -> Option<Trigger> {
        None
    }
    fn queue(&mut self, _: Option<Trigger>) -> bool {
        true
    }
    fn save_guard(&mut self, _: u32) {}
    fn preparing(&mut self) -> bool {
        true
    }
    fn prepared(&mut self) {}
    fn linked(&self) -> bool {
        true
    }
    fn log(&mut self, line: &str) {
        self.log.push(line.into());
    }
    fn history(&self) -> String {
        self.log.join("\n")
    }
    fn screen(&self) -> Screen {
        self.screen
    }
    fn save_policy(&mut self, _: &Policy) -> bool {
        true
    }
    fn fingers(&self) -> Option<Vec<String>> {
        Some(PEOPLE.iter().map(|[sid, ..]| (*sid).into()).collect())
    }
    fn passwords(&self) -> Vec<String> {
        self.fingers().unwrap()
    }
    fn exists(&self, _: &str) -> bool {
        true
    }
    fn set_password(&mut self, _: Stored) -> Result<(), &'static str> {
        Err("not part of this test")
    }
    fn remove(&mut self, _: &str) -> Result<(), &'static str> {
        Err("not part of this test")
    }
    fn remove_finger(&mut self, _: &Finger) -> Result<(), &'static str> {
        Err("not part of this test")
    }
    fn forget_passwords(&mut self) -> bool {
        false
    }
    fn credential(&mut self, who: &str) -> Option<Secret> {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let [sid, user, password] = PEOPLE.into_iter().find(|[sid, ..]| *sid == who)?;
        bundle(&[&wide(sid), &wide("PC"), &wide(user), &wide(password)])
    }
    /// The locked session is A's.
    fn person_of(&self, session: u32) -> Option<String> {
        (session == 1).then(|| A.into())
    }
    fn console(&self) -> Option<u32> {
        Some(1)
    }
    fn show_tile_for(&mut self, _: &[String]) -> bool {
        true
    }
    fn tile_works(&mut self) {}
    fn finger_works(&mut self) {}
    fn tile_installed(&self) -> bool {
        true
    }
}

/// Run the tile once for each of `runs` against one service: the screen, whether Windows accepts
/// the password, and which account is selected. The screen shows A and B. Returns each run's exit
/// code and output, and the service's log.
fn play(
    label: &str,
    script: &[Act],
    runs: &[(Screen, bool, &str)],
) -> Option<(Vec<(i32, String)>, String)> {
    let Some(tile) = std::env::var_os("T1_TILE_CONTRACT") else {
        eprintln!("Skipped: T1_TILE_CONTRACT is not set. Use tools\\Build.cmd test.");
        return None;
    };
    let name = format!(r"\\.\pipe\T1WinBridge.Bench.{}.{label}", std::process::id());
    let stop = Arc::new(Stop::new().unwrap());
    let server = Server::create(&name, w!("D:P(A;;GA;;;OW)"), stop.clone()).unwrap();
    let (events, inbox) = channel();
    let halted = Arc::<AtomicBool>::default();
    let (flag, ask) = (halted.clone(), events.clone());
    let serving = thread::spawn(move || {
        let halted = || flag.load(Ordering::Acquire);
        let mut attempt = 0;
        server.serve_links(halted, |link| {
            attempt += 1;
            signin::attend(
                link,
                attempt,
                |_| true,
                halted,
                |event| {
                    let _ = ask.send(event);
                },
            );
        });
    });
    let world = Bench {
        events,
        sim: Sim::new(script),
        stop: Arc::default(),
        log: vec![],
        screen: Screen::SignIn,
    };
    let mut host = Host::new(world, Guard::restore(Some(0)), Policy::default());
    host.handle(Event::Recovered(Recovered::Clean));
    let mut results = Vec::new();
    for (screen, accepts, selected) in runs {
        host.world.screen = *screen;
        let mut run = Program::new(&tile)
            .args(["live", &name, &std::process::id().to_string()])
            .arg(match screen {
                Screen::Locked => "unlock",
                _ => "logon",
            })
            .args([if *accepts { "accepts" } else { "refuses" }, selected])
            .args(PEOPLE[..2].iter().flatten())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(40);
        while run.try_wait().unwrap().is_none() {
            if let Ok(event) = inbox.recv_timeout(Duration::from_millis(20)) {
                host.handle(event);
            }
            if Instant::now() > end {
                run.kill().unwrap();
            }
        }
        while let Ok(event) = inbox.recv_timeout(Duration::from_millis(200)) {
            host.handle(event);
        }
        let out = run.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        results.push((out.status.code().unwrap_or(-1), text));
    }
    halted.store(true, Ordering::Release);
    stop.set();
    serving.join().unwrap();
    Some((results, host.world.history()))
}

fn say(who: &str) -> Act {
    Act::Say(whose(who))
}
fn went_in(who: &str) -> (i32, String) {
    (0, who.into())
}
fn refused(heading: &str) -> (i32, String) {
    (4, heading.into())
}
const LOGON: Screen = Screen::SignIn;
/// Nothing in the log says who it was, or their password.
fn discreet(log: &str) {
    assert!(!log.contains("S-1-"), "{log}");
    for [_, user, password] in PEOPLE {
        assert!(!log.contains(password) && !log.contains(user), "{log}");
    }
}

#[test]
fn each_finger_opens_its_own_account_whoever_is_selected() {
    for (label, finger, selected) in [("aa", A, "0"), ("ab", B, "0"), ("ba", A, "1")] {
        let script = [Act::Say(Answer::Rejected), say(finger)];
        let Some((results, log)) = play(label, &script, &[(LOGON, true, selected)]) else {
            return;
        };
        assert_eq!(results, [went_in(finger)], "{label}: {log}");
        discreet(&log);
    }
}
#[test]
fn a_refused_password_is_never_repeated_and_stops_nobody_else() {
    let script = [say(B), say(B), say(A)];
    let runs = [(LOGON, false, "1"), (LOGON, true, "1"), (LOGON, true, "0")];
    let Some((results, log)) = play("refused", &script, &runs) else {
        return;
    };
    assert_eq!(results[0], went_in(B), "{log}");
    assert_eq!(
        results[1],
        refused("The stored password is out of date"),
        "{log}"
    );
    assert_eq!(results[2], went_in(A), "{log}");
    assert!(log.contains("the sign-in of person 2 of 3 (0xC000006D, 0xC000006A)."));
    assert!(log.contains(&format!("{:?}", Why::PasswordChanged)));
    discreet(&log);
}
#[test]
fn a_finger_that_has_no_use_on_this_screen_opens_nothing() {
    // B on A's lock screen, and someone whom no screen shows.
    let script = [say(B), say(C), say(A)];
    let runs = [
        (Screen::Locked, true, "0"),
        (LOGON, true, "0"),
        (Screen::Locked, true, "0"),
    ];
    let Some((results, log)) = play("elsewhere", &script, &runs) else {
        return;
    };
    let no = refused("Not on this screen");
    assert_eq!(results, [no.clone(), no, went_in(A)], "{log}");
    assert_eq!(log.matches("was given").count(), 1);
    discreet(&log);
}
#[test]
fn wrong_fingers_end_at_the_password() {
    let script = vec![Act::Say(Answer::Rejected); 6];
    let runs = [(LOGON, true, "0"), (LOGON, true, "1")];
    let Some((results, log)) = play("wrong", &script, &runs) else {
        return;
    };
    for result in results {
        assert_eq!(result, refused("Use your password once"), "{log}");
    }
    assert!(!log.contains("was given"));
}
#[test]
fn a_t1_that_fails_never_signs_in() {
    for (label, act) in [("stuck", Act::Fail(133)), ("crash", Act::Panic)] {
        let runs = [(LOGON, true, "0"); 2];
        let Some((results, log)) = play(label, &[act], &runs) else {
            return;
        };
        for result in results {
            assert_eq!(result, refused("Touch ID is not available"), "{log}");
        }
        assert!(!log.contains("was given"));
    }
}
