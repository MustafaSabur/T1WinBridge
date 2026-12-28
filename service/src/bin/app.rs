//! The app that people see: "Fingerprint Sign-in for Boot Camp". Windows asks for
//! administrator rights before it starts.
#![windows_subsystem = "windows"]
use std::{
    path::Path,
    ptr::{null, null_mut},
    sync::Arc,
    thread::sleep,
    time::Duration,
};
use t1_windows::vault::require_console_owner;
use t1login::{
    account::{self, Wide},
    app::{Desk, Warning},
    enroll::Stage,
    owner::{self, Done},
    people::{self, Account},
    setup,
    tile::{self, Tile},
    window,
    wire::{Facts, Finger},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError},
    System::{Shutdown::LockWorkStation, Threading::CreateMutexW},
    UI::WindowsAndMessaging::{
        FindWindowW, MB_ICONERROR, MB_OK, MessageBoxW, SW_RESTORE, SetForegroundWindow, ShowWindow,
    },
};

/// Only this warning is for the app. It has its own words for the rest.
fn warned(work: impl FnOnce(owner::Say) -> Done) -> Done<Warning> {
    let mut warning = None;
    let done = work(&mut |words| {
        if words == owner::DIAGNOSTICS {
            warning = Some(words.to_owned());
        }
    });
    match (done, warning) {
        (Ok(()), warning) => Ok(warning),
        (Err(why), None) => Err(why),
        (Err(why), Some(words)) => Err(format!("{why}\n\n{words}")),
    }
}
struct Real;
impl Desk for Real {
    fn me(&self) -> Done<String> {
        account::own().ok_or("Windows did not say which account this is.".into())
    }
    fn facts(&self) -> Done<Facts> {
        if require_console_owner().is_err() {
            return Err(
                "Sign in to Windows with an administrator account, and open this app there.".into(),
            );
        }
        owner::facts().map_err(|why| {
            if why == owner::NOT_RUNNING {
                "The background service is not running. Restart the Mac. If that does not \
                 help, run Setup again."
                    .into()
            } else {
                why
            }
        })
    }
    fn account(&self, who: &str) -> Option<Account> {
        people::account(who)
    }
    fn accounts(&self) -> Vec<Account> {
        people::accounts()
    }
    fn tile(&self) -> Tile {
        tile::state()
    }
    fn set_tile(&self, want: Tile) -> Done {
        if want == Tile::On {
            setup::check_recovery_menu()?;
        }
        let dll = if want == Tile::Off {
            Default::default()
        } else {
            setup::folder()?.join(tile::FILE)
        };
        tile::set(want, Path::new(&dll))
    }
    fn last_sign_in(&self) -> Option<String> {
        owner::last_sign_in()
    }
    fn enroll(
        &self,
        finger: &Finger,
        stop: &dyn Fn() -> bool,
        show: &mut dyn FnMut(Stage),
        level: &mut dyn FnMut(u8),
    ) -> Done<Warning> {
        warned(|say| owner::enroll(finger, stop, say, show, level))
    }
    fn repair(&self) -> Done<Warning> {
        warned(owner::repair)
    }
    fn set_password(&self, who: &str, typed: &Wide) -> Done {
        owner::set_password(who, typed).map(|_| ())
    }
    fn remove(&self, who: &str) -> Done {
        owner::remove(who).map(|_| ())
    }
    fn remove_finger(&self, finger: &Finger) -> Done {
        owner::remove_finger(finger).map(|_| ())
    }
    fn lock(&self) {
        // SAFETY: takes nothing. Does the same as Windows+L.
        unsafe { LockWorkStation() };
    }
}
/// Two of them would get in each other's way, also from different accounts. False: the app is
/// open already, but not here.
fn show_other() -> bool {
    // It may be just starting.
    for _ in 0..20 {
        // SAFETY: a terminated name, and the window that has it.
        unsafe {
            let other = FindWindowW(window::CLASS, null());
            if !other.is_null() {
                ShowWindow(other, SW_RESTORE);
                SetForegroundWindow(other);
                return true;
            }
        }
        sleep(Duration::from_millis(100));
    }
    false
}
fn main() {
    // SAFETY: a terminated name. The mutex stays until the program ends, which also
    // tells Setup and Uninstall that the app is open.
    let open = unsafe {
        CreateMutexW(null_mut(), 0, window::MUTEX);
        matches!(GetLastError(), ERROR_ALREADY_EXISTS | ERROR_ACCESS_DENIED)
    };
    let done = if !open {
        window::run(Arc::new(Real))
    } else if show_other() {
        Ok(())
    } else {
        Err(
            "This app is open already, for another account that is signed in on this Mac. Switch \
             to that account, and close it there.",
        )
    };
    if let Err(why) = done {
        let text: Vec<u16> = why.encode_utf16().chain([0]).collect();
        // SAFETY: terminated texts.
        unsafe {
            MessageBoxW(
                null_mut(),
                text.as_ptr(),
                window::NAME,
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
