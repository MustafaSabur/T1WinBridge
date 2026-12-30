//! What an administrator does on the desktop: save someone's fingers, store their password,
//! remove a finger or a person, make or remove the driver links. The service does all of it but the links.
//! The app and the `t1winbridge` command share this. Everything that is worth telling goes
//! through `say`.
use crate::{
    account::{Stored, Wide},
    enroll::{self, STOPPED, Stage},
    pipe, scm, sys, verdict,
    wire::{Command, Facts, Finger, Message, OK, Progress},
};
use std::{
    thread,
    time::{Duration, Instant},
};
use t1_windows::{
    awake::{SleepWatch, slept},
    binding,
    home::{self, Home},
    recovery::{self, Recovered},
    touchbar,
    trial::{self, Hardware, LinkFault},
    vault::Secret,
};

pub type Done<T = ()> = Result<T, String>;
pub type Say<'a> = &'a mut dyn FnMut(&str);

pub const NOT_RUNNING: &str = "The T1WinBridge service is not running.";
/// The app shows this one too, whatever else happened.
pub const DIAGNOSTICS: &str =
    "Windows' Diagnostic Policy Service did not restart. Restart the Mac soon.";

pub fn call(command: Command, body: &[u8]) -> Done<Secret> {
    let pid = scm::running().ok_or(NOT_RUNNING)?;
    let reply = pipe::call(pid, &Message::new(command.code(), body)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            "Access denied. Open the terminal with \"Run as administrator\".".into()
        } else {
            format!("The service did not answer: {e}")
        }
    })?;
    if reply.kind == OK {
        Ok(reply.body)
    } else {
        Err(reply.text())
    }
}
fn tell(command: Command, body: &[u8]) -> Done<String> {
    call(command, body).map(|body| String::from_utf8_lossy(&body.0).into_owned())
}
pub fn ask(command: Command) -> Done<String> {
    tell(command, b"")
}
/// Who has a finger and a password, and are the driver links there?
pub fn facts() -> Done<Facts> {
    Facts::decode(&ask(Command::Facts)?).ok_or("The service gave an unclear answer.".into())
}
/// The moment of the last completed sign-in by finger. Sorts like time does.
pub fn last_sign_in() -> Option<String> {
    sys::last_sign_in()
}

pub const IN_USE: &str = "The T1 is in use. Try again in a minute.";
/// Right after its start the service uses the T1 by itself for some seconds.
fn once_free<T>(limit: Duration, mut work: impl FnMut() -> Done<T>) -> Done<T> {
    let end = Instant::now() + limit;
    loop {
        match work() {
            Err(why) if why == IN_USE && Instant::now() < end => {
                thread::sleep(Duration::from_millis(300));
            }
            done => return done,
        }
    }
}

/// Undo what a change of the driver links could not finish, for example because the power failed.
fn undo_unfinished(say: Say) -> Done {
    let state = recovery::recover(true);
    if state == Recovered::Restored {
        say("An unfinished change to the T1 was undone.");
    }
    still_unfinished(state).map_or(Ok(()), |(why, advice)| Err(format!("{why} {advice}")))
}
/// Why, and what to do before the next try.
fn still_unfinished(state: Recovered) -> Option<(&'static str, &'static str)> {
    match state {
        Recovered::Clean | Recovered::Unused | Recovered::Restored => None,
        Recovered::Busy => Some(("The T1 is in use.", "Try again in a minute.")),
        Recovered::Failed => Some(("The T1 is not in its normal mode.", "Restart the Mac.")),
    }
}
/// How long to wait for a service that uses the T1 for something else.
const PATIENCE: Duration = Duration::from_secs(60);
/// How often to ask how it goes. The service stops if nobody asks any more.
const PULSE: Duration = Duration::from_millis(150);

/// Save this finger. The person stands at the sensor. `show` gets each stage, `level` the progress
/// in percent. If it works, `say` gets the words for that.
pub fn enroll(
    finger: &Finger,
    stop: impl Fn() -> bool,
    say: Say,
    mut show: impl FnMut(Stage),
    level: impl FnMut(u8),
) -> Done {
    // Better to know that before the links are made.
    enroll::allowed(&facts()?.people.ok_or(enroll::DAMAGED)?, finger)?;
    let go_on = || if stop() { Err(STOPPED) } else { Ok(()) };
    once_free(PATIENCE, || {
        go_on()?;
        undo_unfinished(say)
    })?;
    if !linked() {
        // It cannot be interrupted, so ask before and after it.
        go_on()?;
        show(Stage::Linking);
        link(say)?;
    }
    show(Stage::Preparing);
    let _awake = SleepWatch::new();
    once_free(PATIENCE, || {
        go_on()?;
        call(Command::Enroll, finger.encode().as_bytes())
    })?;
    say(&follow(ask, stop, show, level)?);
    Ok(())
}
/// The service saves a finger. Pass on how it goes, until it is over. Returns the words for it.
fn follow(
    mut ask: impl FnMut(Command) -> Done<String>,
    stop: impl Fn() -> bool,
    mut show: impl FnMut(Stage),
    mut level: impl FnMut(u8),
) -> Done<String> {
    let (mut stage, mut percent, mut told) = (Some(Stage::Preparing), 0, false);
    let mut silent = 0;
    loop {
        // Once. The finger can still be saved, if that was almost done.
        if !told && stop() {
            told = ask(Command::Cancel).is_ok();
        }
        let answer = match ask(Command::Progress) {
            Ok(answer) => answer,
            // It may be back in a moment, and it goes on meanwhile.
            Err(why) => {
                silent += 1;
                if silent == 5 {
                    return Err(why);
                }
                thread::sleep(PULSE);
                continue;
            }
        };
        silent = 0;
        match Progress::decode(&answer) {
            Some(Progress::Working(number, now)) => {
                let new = Stage::from_number(number);
                if new != stage {
                    stage = new;
                    new.into_iter().for_each(&mut show);
                }
                if now != percent {
                    percent = now;
                    level(now);
                }
            }
            Some(Progress::Done(words)) => return Ok(words),
            Some(Progress::Failed(why)) => return Err(why),
            Some(Progress::Nothing) | None => {
                return Err("The service was started again meanwhile. Try again.".into());
            }
        }
        thread::sleep(PULSE);
    }
}
/// Store the Windows password of a person who has a finger. The service asks Windows first
/// whether it is right.
pub fn set_password(who: &str, typed: &Wide) -> Done<String> {
    let new = Stored::new(who, Wide::new(typed.units().iter().copied()))?;
    let raw = new.encode().ok_or("That password cannot be used.")?;
    once_free(PATIENCE, || tell(Command::SetPassword, &raw.0))
}
/// Neither this person's fingers nor their password open anything after this.
pub fn remove(who: &str) -> Done<String> {
    tell(Command::Remove, who.as_bytes())
}
/// This one of a person's two fingers opens nothing after this.
pub fn remove_finger(finger: &Finger) -> Done<String> {
    tell(Command::RemoveFinger, finger.encode().as_bytes())
}
/// Are the sensor's driver links there, and is the T1 where it stays with them?
fn linked() -> bool {
    binding::linked() == Ok(true) && home::read() == Some(Home::Full)
}
/// An older version switched the T1 for each use of the sensor, and left the Touch Bar dark.
/// Setup calls this while the service is stopped. If it does not work, that way still does.
pub fn settle(say: Say) -> Done {
    if binding::linked() != Ok(true) || home::read() == Some(Home::Full) {
        return Ok(());
    }
    undo_unfinished(say)?;
    link(say)
}
/// Runs on the desktop, where installing a driver choice is known to work.
pub fn repair(say: Say) -> Done {
    undo_unfinished(say)?;
    if linked() && touchbar::linked() {
        say("The T1's driver links are present. Nothing was changed.");
        return Ok(());
    }
    say(Stage::Linking.words());
    link(say)?;
    if touchbar::linked() {
        return Ok(());
    }
    Err(format!(
        "{NO_BAR} Restart the Mac, then try again. If that does not help, \"t1winbridge unlink\" and a \
         full shutdown bring Boot Camp's own keys back, without Touch ID."
    ))
}
/// Keep how it went, because a code alone does not say what Windows was doing.
fn keep(what: &str, status: u32) {
    sys::save_linking(&format!(
        "{} {what} 0x{status:08X}. {}",
        sys::clock(),
        binding::take_trace()
    ));
}
/// Why making or removing the links did not work, and what to do before the next try.
fn trouble(status: u32) -> (&'static str, &'static str) {
    const RESTART: &str = "Restart the Mac, then try again.";
    match trial::hardware(status) {
        Hardware::Uncertain => ("The T1 may not be in its normal mode.", "Restart the Mac."),
        Hardware::Untouched => (
            verdict::judge(status).words,
            match status {
                0x4000_0002 => "Try again in a minute.",
                0x4000_0004 => RESTART,
                _ if status == 0x4000_0005 || trial::idle_reason(status).is_some() => {
                    "Before restarting, run .\\t1winbridge.exe diagnose in the install folder."
                }
                _ => "",
            },
        ),
        Hardware::Returned if slept() => ("The Mac went to sleep meanwhile.", "Try again."),
        Hardware::Returned => match trial::link_fault(status) {
            LinkFault::Refused => ("Windows did not switch the T1.", RESTART),
            LinkFault::Missing => ("Windows did not show all parts of the T1.", RESTART),
            LinkFault::Unfinished => (
                "Windows has not finished setting up a part of the T1.",
                RESTART,
            ),
            LinkFault::Stuck => (
                "Windows does not let this program use a part of the T1.",
                "Restart the Mac, then try again. If the same code comes back, this version \
                 cannot use the sensor.",
            ),
            LinkFault::Other => ("The T1 is back to normal.", RESTART),
        },
    }
}
const NO_BAR: &str =
    "The Touch Bar could not be taken over. Touch ID works, but the keys there can stay dark.";
fn link(say: Say) -> Done {
    let awake = SleepWatch::new();
    let (status, diagnostics) = trial::repair_links();
    drop(awake);
    keep("link", status);
    if !diagnostics {
        say(DIAGNOSTICS);
    }
    if trial::relinked(status) && binding::linked() == Ok(true) {
        say(&format!(
            "The driver links are in place and the T1 answered. Code 0x{status:08X}."
        ));
        if !touchbar::linked() {
            say(NO_BAR);
        }
        return Ok(());
    }
    let (why, advice) = trouble(status);
    let space = if advice.is_empty() { "" } else { " " };
    Err(format!(
        "The driver links could not be made. {why}{space}{advice} Code 0x{status:08X}."
    ))
}
const LINKS_STAY: &str = "The T1's driver links stay. They do nothing by themselves.";
/// Take away all that `link` made, also what is left of an earlier try. A reason comes
/// without advice, because Uninstall leaves nothing behind to try again with, and ends with
/// the only step that helps.
pub fn unlink(say: Say) -> Done {
    let gone =
        || binding::links().is_ok_and(binding::Links::none) && home::read() == Some(Home::BootCamp);
    if let Some((why, _)) = still_unfinished(recovery::recover(true)) {
        return Err(if gone() {
            why.into()
        } else {
            format!("{LINKS_STAY} {why}")
        });
    }
    if gone() {
        say("There are no driver links. Nothing was changed.");
        return Ok(());
    }
    say(
        "Removing the driver links. The Touch Bar goes dark until the Mac is shut down completely.",
    );
    let awake = SleepWatch::new();
    let (status, diagnostics) = trial::undo_links();
    drop(awake);
    keep("unlink", status);
    if !diagnostics {
        say(DIAGNOSTICS);
    }
    let left = binding::links();
    if left.as_ref().is_ok_and(|left| left.foreign > 0) {
        say("Another program's WinUSB driver on the T1 was left alone.");
    }
    if !left.is_ok_and(binding::Links::none) {
        return Err(format!(
            "{LINKS_STAY} {} Code 0x{status:08X}.",
            trouble(status).0
        ));
    }
    // What counts is what Windows has recorded now, and that the T1 is back.
    if trial::hardware(status) != Hardware::Returned {
        return Err(format!(
            "The driver links are gone. {} Code 0x{status:08X}.",
            trouble(status).0
        ));
    }
    if recovery::unfinished() {
        return Err(
            "The driver links are gone. But Windows has not given the keys on the Touch Bar \
             their own driver back yet. Shut the Mac down completely."
                .into(),
        );
    }
    say(
        "The driver links are gone. To get the Touch Bar back, shut the Mac down completely: \
         shutdown /s /t 0. Touch ID needs: t1winbridge repair",
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_failed_link_says_why_and_what_to_do() {
        for (status, why, advice) in [
            (0x52f0_a47f, "does not let", "If the same code comes back"),
            (0x52f0_a50e, "not finished", "Restart the Mac"),
            (0x52f0_b501, "all parts", "Restart the Mac"),
            (0x52ef_7f7f, "did not switch", "Restart the Mac"),
            (0x52f0_8400, "back to normal", "Restart the Mac"),
            (0x52d0_a47f, "normal mode", "Restart the Mac"),
            (0x4000_0002, "Another program", "in a minute"),
            (0x4000_0005, "not ready", "diagnose"),
            (0x4006_0005, "MI_00", "diagnose"),
            (0x4000_000b, "wants a restart", ""),
        ] {
            let words = trouble(status);
            assert!(words.0.contains(why), "{status:08x}");
            assert!(words.1.contains(advice), "{status:08x}");
            assert_eq!(words.1.is_empty(), advice.is_empty(), "{status:08x}");
            // Uninstall shows only the first part, and offers to shut down.
            assert!(!words.0.contains("Restart"));
            assert!(!words.0.contains("try again") && !words.0.contains("Try again"));
        }
    }
    #[test]
    fn uninstall_gives_no_advice_against_its_last_page() {
        use Recovered::*;
        for (state, fine) in [
            (Clean, true),
            (Unused, true),
            (Restored, true),
            (Busy, false),
            (Failed, false),
        ] {
            let words = still_unfinished(state);
            assert_eq!(words.is_none(), fine, "{state:?}");
            let Some((why, advice)) = words else {
                continue;
            };
            assert!(!why.contains("Restart") && !why.contains("again") && !advice.is_empty());
        }
        assert_eq!(IN_USE, "The T1 is in use. Try again in a minute.");
    }
    #[test]
    fn a_t1_in_use_is_waited_for_and_nothing_else() {
        let mut left = 2;
        let free = once_free(Duration::from_secs(60), || {
            left -= 1;
            if left > 0 { Err(IN_USE.into()) } else { Ok(5) }
        });
        assert_eq!(free, Ok(5));
        assert_eq!(
            once_free(Duration::ZERO, || Done::<()>::Err(IN_USE.into())),
            Err(IN_USE.into())
        );
        let mut tries = 0;
        let other = once_free(Duration::from_secs(60), || {
            tries += 1;
            Done::<()>::Err(NOT_RUNNING.into())
        });
        assert!(other == Err(NOT_RUNNING.into()) && tries == 1);
    }
    /// Follow a service that gives these answers. Returns the outcome, what was shown, and how
    /// often it was told to stop.
    fn followed(answers: &[Done<Progress>], stop: bool) -> (Done<String>, Vec<String>, usize) {
        let shown = std::cell::RefCell::new(Vec::new());
        let (mut answers, mut cancels) = (answers.iter(), 0);
        let done = follow(
            |command| match command {
                Command::Cancel => {
                    cancels += 1;
                    Ok(String::new())
                }
                Command::Progress => {
                    let next = answers.next().expect("asked too often").clone();
                    next.map(|state| state.encode())
                }
                _ => panic!("{command:?}"),
            },
            || stop,
            |stage| shown.borrow_mut().push(format!("{stage:?}")),
            |percent| shown.borrow_mut().push(percent.to_string()),
        );
        assert!(answers.next().is_none());
        (done, shown.into_inner(), cancels)
    }
    #[test]
    fn a_saving_is_followed_to_its_end() {
        let at = |stage: Stage, percent| Ok(Progress::Working(stage.number(), percent));
        let saved = || Ok(Progress::Done("Saved.".into()));
        let failed = || Ok(Progress::Failed("Not saved.".into()));
        let away = || Err(NOT_RUNNING.into());
        let (done, shown, cancels) = followed(
            &[
                at(Stage::Preparing, 0),
                at(Stage::Touch, 0),
                away(),
                at(Stage::Touch, 40),
                at(Stage::Touch, 40),
                at(Stage::Check, 100),
                saved(),
            ],
            false,
        );
        assert_eq!(done, Ok("Saved.".into()));
        assert_eq!(shown, ["Touch", "40", "Check", "100"]);
        assert_eq!(cancels, 0);
        // It is told to stop once, and has the last word.
        for (end, expected) in [
            (saved(), Ok("Saved.".into())),
            (failed(), Err("Not saved.".into())),
        ] {
            let touch = || at(Stage::Touch, 0);
            let (done, _, cancels) = followed(&[touch(), touch(), end], true);
            assert_eq!((done, cancels), (expected, 1));
        }
        // The service ended, or lost its memory.
        let gone = [away(), away(), away(), away(), away()];
        assert_eq!(followed(&gone, false).0, Err(NOT_RUNNING.into()));
        let again = followed(&[Ok(Progress::Nothing)], false).0;
        assert!(again.unwrap_err().contains("started again"));
    }
}
