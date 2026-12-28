//! The `t1winbridge` command: administrator tool for the background service, and what
//! Setup and Uninstall run.
use std::{
    io::Write,
    path::Path,
    process::ExitCode,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use t1_windows::{
    biometric::{FINGERS, PEOPLE},
    home::{self, Home},
    touchbar,
    vault::require_console_owner,
};
use t1winbridge::{
    account::{self, MAX_PASSWORD, Wide},
    copies, enroll,
    host::Trigger,
    owner::{self, Done},
    people::{self, Account},
    setup, sys,
    tile::{self, Tile},
    wire::{Command, Finger, Person},
};
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT,
    GetConsoleMode, GetStdHandle, ReadConsoleW, STD_INPUT_HANDLE, SetConsoleCtrlHandler,
    SetConsoleMode,
};

const HELP: &str = "\
T1WinBridge - Touch ID and Touch Bar for Windows on T1 Macs

  t1winbridge status                     show what the service is doing
  t1winbridge diagnose                   show a read-only report for troubleshooting
  t1winbridge results                    show the log
  t1winbridge people                     list everyone with a saved finger
  t1winbridge enroll [account]           save a finger. Up to two each, five in all
  t1winbridge password [account]         store the Windows password for Touch ID sign-in
  t1winbridge password remove            delete all passwords and turn Touch ID sign-in off
  t1winbridge remove <account>           delete the fingers and the password of one person
  t1winbridge remove <account> 1|2       delete one of two fingers. 1 was saved first
  t1winbridge tile try                   show Touch ID on the lock screen until a restart
  t1winbridge tile on                    keep it there, after a try that worked
  t1winbridge tile off                   take it away. Also works in Safe Mode
  t1winbridge test now|lock|boot|resume  run one sensor test at that moment
  t1winbridge cancel                     stop the running or queued test
  t1winbridge backup <new folder>        copy Apple's T1 files
  t1winbridge backup verify <folder>     compare such a copy with its checksums
  t1winbridge repair                     restore the T1's driver links if Windows dropped
                                     them, or if making them was interrupted
  t1winbridge unlink                     remove the driver links, and give the Touch Bar back
  t1winbridge version                    show the version

An account is its name or its SID. Without one, it is the account that is signed in.

Setup and Uninstall use these:

  t1winbridge setup check                can this Mac use it? Changes nothing
  t1winbridge setup prepare              copy Apple's T1 files, stop an older service
  t1winbridge setup install              add or update the service, and start it
  t1winbridge setup start                start the service again
  t1winbridge setup remove               remove everything but the program files

Run it from a terminal opened with \"Run as administrator\".";

fn say(words: &str) {
    println!("{words}");
}
/// Setup and Uninstall show what comes here, and nothing else.
fn warn(words: &str) {
    eprintln!("{words}");
}
fn show(command: Command) -> Done {
    say(&owner::ask(command)?);
    Ok(())
}
fn status() -> Done {
    show(Command::Status)?;
    say(&format!(
        "Touch Bar: {}",
        match home::read() {
            Some(Home::Full) if touchbar::linked() => "drawn by this program",
            Some(Home::Full) => "without its driver. If that stays so, run: t1winbridge repair",
            Some(Home::BootCamp) => "left alone",
            None => "unknown",
        }
    ));
    if let Some(line) = sys::last_linking() {
        say(&format!("Last change of the driver links: {line}"));
    }
    Ok(())
}
/// Read one line from the keyboard without showing it. Ends at Enter.
fn hidden_line() -> Done<Wide> {
    const NO_KEYBOARD: &str = "Type the password in a normal terminal window.";
    // Room for the line end, and for noticing a password that is too long.
    let mut line = Wide::new(vec![0u16; MAX_PASSWORD + 3].into_iter());
    let (mut before, mut count) = (0, 0);
    // SAFETY: this program's own console. The buffer and its size match, and
    // the previous mode is put back in every case.
    let read = unsafe {
        let input = GetStdHandle(STD_INPUT_HANDLE);
        if GetConsoleMode(input, &mut before) == 0 {
            return Err(NO_KEYBOARD.into());
        }
        let quiet = (before & !ENABLE_ECHO_INPUT) | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
        if SetConsoleMode(input, quiet) == 0 {
            return Err(NO_KEYBOARD.into());
        }
        let ok = ReadConsoleW(
            input,
            line.units_mut().as_mut_ptr().cast(),
            line.units().len() as u32,
            &mut count,
            std::ptr::null(),
        );
        SetConsoleMode(input, before);
        ok != 0
    };
    println!();
    let typed = &line.units()[..(count as usize).min(line.units().len())];
    let end = typed.iter().position(|u| *u == 13 || *u == 10);
    match (read, end) {
        (true, Some(0)) => Err("Nothing was typed. Nothing was changed.".into()),
        (true, Some(n)) if n <= MAX_PASSWORD => Ok(Wide::new(typed[..n].iter().copied())),
        (true, _) => Err("That password is too long.".into()),
        (false, _) => Err(NO_KEYBOARD.into()),
    }
}
/// The signed-in account, if this terminal belongs to it.
fn me() -> Done<String> {
    require_console_owner()
        .ok()
        .and_then(|()| account::own())
        .ok_or("Run this as the Windows account that is signed in.".into())
}
/// Everyone with a saved finger, and what Windows calls them.
fn listed() -> Done<Vec<(Person, Option<Account>)>> {
    let people = owner::facts()?.people.ok_or(enroll::DAMAGED)?;
    let named = |one: Person| {
        let account = people::account(&one.sid);
        (one, account)
    };
    Ok(people.into_iter().map(named).collect())
}
fn people() -> Done {
    let all = listed()?;
    for (one, account) in &all {
        // The SID is all that is left of an account that is gone.
        let name = account.as_ref().map_or(one.sid.clone(), Account::shown);
        let trouble = people::trouble(one, account.as_ref());
        let space = if trouble.is_empty() { "" } else { ", " };
        say(&format!(
            "{name}: {}{space}{trouble}",
            people::fingers(one.fingers)
        ));
    }
    let fingers: usize = all.iter().map(|(one, _)| usize::from(one.fingers)).sum();
    say(&format!(
        "{fingers} of {FINGERS} fingers are saved, for {} of {PEOPLE} people.",
        all.len()
    ));
    Ok(())
}
/// The SID of the person who was meant.
fn person(who: &str) -> Done<String> {
    let mut all = listed()?;
    all.retain(|(one, account)| {
        one.sid.eq_ignore_ascii_case(who) || account.as_ref().is_some_and(|a| a.is(who))
    });
    match all.as_slice() {
        [(one, _)] => Ok(one.sid.clone()),
        [] => Err("Nobody with that name has a saved finger. See: t1winbridge people".into()),
        _ => Err("Two people have that name. Give the SID of the account instead.".into()),
    }
}
fn password(who: Option<&str>) -> Done {
    let sid = who.map_or_else(me, person)?;
    let account = people::account(&sid);
    let online = account.as_ref().is_some_and(|one| one.online);
    let whose = match account {
        Some(account) if who.is_some() => account.shown(),
        _ => "the signed-in account".into(),
    };
    say("This stores a Windows password on this PC, so a recognized finger can use it.");
    say("It is encrypted for Windows' SYSTEM account. An administrator, or someone with a");
    if online {
        say("copy of an unencrypted disk, can still get it. This is a Microsoft account, so the");
        say("same password opens mail and files online. A local account is safer.");
    } else {
        say("copy of an unencrypted disk, can still get it. Use a password you use nowhere else.");
    }
    say("");
    print!("Windows password of {whose}, not the PIN: ");
    std::io::stdout().flush().map_err(|_| "No terminal.")?;
    say(&owner::set_password(&sid, &hidden_line()?)?);
    Ok(())
}
fn remove(who: &str) -> Done {
    say(&owner::remove(&person(who)?)?);
    Ok(())
}
fn remove_finger(who: &str, number: u8) -> Done {
    let who = person(who)?;
    say(&owner::remove_finger(&Finger { who, number })?);
    Ok(())
}
static STOP: AtomicBool = AtomicBool::new(false);
static ENDED: AtomicBool = AtomicBool::new(false);
/// Ctrl+C, a closed window or a sign-out must not leave the T1 in the wrong
/// mode. Windows ends the program when this returns, or after five seconds.
unsafe extern "system" fn interrupted(kind: u32) -> i32 {
    STOP.store(true, Ordering::Release);
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        let limit = Instant::now() + Duration::from_millis(4800);
        while !ENDED.load(Ordering::Acquire) && Instant::now() < limit {
            thread::sleep(Duration::from_millis(50));
        }
    }
    1
}
fn enroll(who: Option<&str>) -> Done {
    let sid = match who {
        None => me()?,
        Some(who) => {
            let account = people::find(who)
                .ok_or("Windows knows no such account, or two of them. The SID always works.")?;
            say(&format!(
                "This saves a finger of {}. That person touches the sensor.",
                account.shown()
            ));
            account.sid
        }
    };
    let people = owner::facts()?.people.ok_or(enroll::DAMAGED)?;
    let person = people.into_iter().find(|one| one.sid == sid);
    let ready = |one: &Person| one.password && !one.refused;
    let (have, ready) = person.map_or((0, false), |one| (one.fingers, ready(&one)));
    let finger = Finger {
        who: sid,
        number: have + 1,
    };
    // SAFETY: the handler only uses atomics and sleeps.
    unsafe { SetConsoleCtrlHandler(Some(interrupted), 1) };
    say("Ctrl+C stops.");
    // A percentage stays on its line until something else is said.
    let open = std::cell::Cell::new(false);
    let line = || {
        if open.replace(false) {
            println!();
        }
    };
    let done = owner::enroll(
        &finger,
        || STOP.load(Ordering::Acquire),
        &mut |words| {
            line();
            say(words);
        },
        |stage| {
            line();
            say(stage.words());
        },
        |percent| {
            open.set(true);
            print!("\r  {percent:3}%");
            let _ = std::io::stdout().flush();
        },
    );
    ENDED.store(true, Ordering::Release);
    line();
    done?;
    if ready {
        return Ok(());
    }
    let whose = who.map(|who| format!(" \"{who}\"")).unwrap_or_default();
    say(&format!(
        "Now store the Windows password: t1winbridge password{whose}"
    ));
    Ok(())
}
fn backup(folder: &str) -> Done {
    let count = copies::save(Path::new(folder), false)?;
    say(&format!(
        "{count} files copied to {folder} and checked against the originals."
    ));
    say("Keep this backup private. It belongs to this Mac only.");
    Ok(())
}
fn verify(folder: &str) -> Done {
    let count = copies::verify(Path::new(folder))?;
    say(&format!("All {count} files are complete and unchanged."));
    Ok(())
}
fn set_tile(want: Tile) -> Done {
    if want == Tile::On {
        if owner::last_sign_in().is_none() {
            return Err(
                "Touch ID has not signed you in yet. Try it first: t1winbridge tile try".into(),
            );
        }
        setup::check_recovery_menu()?;
    }
    tile::set(want, &setup::folder()?.join(tile::FILE))?;
    say(match want {
        Tile::Off => "Touch ID is gone from the next sign-in screen on.",
        Tile::Trial => "You see Touch ID the next time the screen is locked, until a restart.",
        Tile::On => "Touch ID stays on the sign-in screen.",
    });
    Ok(())
}
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let trigger = |word: &str| Trigger::ALL.into_iter().find(|t| t.word() == word);
    let result = match args.as_slice() {
        ["status"] => status(),
        ["diagnose"] => {
            say(&t1winbridge::diagnose::report());
            Ok(())
        }
        ["results"] => show(Command::Results),
        ["cancel"] => show(Command::Cancel),
        ["people"] => people(),
        ["enroll"] => enroll(None),
        ["enroll", who] => enroll(Some(who)),
        ["repair"] => owner::repair(&mut say),
        ["unlink"] => owner::unlink(&mut say),
        ["password"] => password(None),
        ["password", "remove"] => show(Command::ForgetPassword),
        ["password", who] => password(Some(who)),
        ["remove", who] => remove(who),
        ["remove", who, "1"] => remove_finger(who, 1),
        ["remove", who, "2"] => remove_finger(who, 2),
        ["tile", "try"] => set_tile(Tile::Trial),
        ["tile", "on"] => set_tile(Tile::On),
        ["tile", "off"] => set_tile(Tile::Off),
        ["backup", "verify", folder] => verify(folder),
        ["backup", folder] => backup(folder),
        ["setup", "check"] => setup::check(&mut warn),
        ["setup", "prepare"] => setup::prepare(false),
        ["setup", "prepare", "--experimental"] => setup::prepare(true),
        ["setup", "install"] => setup::install(),
        ["setup", "start"] => setup::start(),
        ["setup", "remove"] => setup::remove(&mut say, &mut warn),
        ["test", word] => match trigger(word) {
            Some(t) => show(Command::Test(t)),
            None => Err("Choose now, lock, boot or resume.".into()),
        },
        ["version"] => {
            say(env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            say(HELP);
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
