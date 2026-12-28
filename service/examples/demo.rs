//! Shows the app's window with a simulated Mac, to look at its pages. Changes nothing
//! and needs no administrator rights: `cargo run --example demo -- new`. After the first
//! word can come `light` for the light colors, and a number like `200` for the size of a
//! screen that is set to 200%.
#![windows_subsystem = "windows"]
use std::{
    os::windows::ffi::OsStrExt,
    ptr::null,
    sync::{Arc, Mutex},
    thread::{sleep, spawn},
    time::Duration,
};
use t1winbridge::{
    account::Wide,
    app::{Desk, Warning},
    enroll::Stage,
    owner::Done,
    people::Account,
    tile::Tile,
    window,
    wire::{Facts, Finger, Person},
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    System::Registry::{HKEY_CURRENT_USER, KEY_ALL_ACCESS, RegLoadAppKeyW, RegOverridePredefKey},
    UI::{
        HiDpi::GetDpiForWindow,
        WindowsAndMessaging::{
            FindWindowW, GetClientRect, GetWindowRect, SendMessageW, WM_DPICHANGED,
        },
    },
};

/// The accounts of this Mac: name and full name. The first one is signed in.
type Names = &'static [(&'static str, &'static str)];
const NAMES: Names = &[
    ("anna", "Anna Example"),
    ("ben", "Ben Example"),
    ("clara", ""),
    ("dora", "Dora Example"),
    ("emil", ""),
    ("frida", "Frida Example"),
    ("greta", "Greta Example"),
    ("hugo", "Hugo Example"),
];
const LONG: Names = &[
    ("annamaria.vonhohenst", "Annamaria Magdalena von Hohenstein"),
    (
        "maximilian.hohenst",
        "Maximilian Alexander Ferdinand Johannes von Hohenstein-Waldburg-Zollern",
    ),
    ("maximiliane.hohenst", ""),
    (
        "bartholomaeus.hohens",
        "Bartholomaeus Alexander Ferdinand Johannes von Hohenstein-Waldburg",
    ),
];
fn sid(n: usize) -> String {
    format!("S-1-5-21-{n}")
}
struct State {
    facts: Facts,
    tile: Tile,
    signed_in: Option<String>,
}
impl State {
    fn people(&mut self) -> &mut Vec<Person> {
        self.facts.people.get_or_insert_default()
    }
}
struct Demo {
    names: Names,
    state: Mutex<State>,
    /// Where an enrollment stands still, for a picture of it.
    hold: Option<u8>,
    fails: bool,
}
impl Demo {
    fn slowly(&self, change: impl FnOnce(&mut State)) -> Done {
        sleep(Duration::from_millis(700));
        if self.fails {
            return Err("Nobody touched the sensor in time. Nothing was saved.".into());
        }
        change(&mut self.state.lock().unwrap());
        Ok(())
    }
}
impl Desk for Demo {
    fn me(&self) -> Done<String> {
        Ok(sid(0))
    }
    fn facts(&self) -> Done<Facts> {
        Ok(self.state.lock().unwrap().facts.clone())
    }
    fn account(&self, who: &str) -> Option<Account> {
        self.accounts().into_iter().find(|one| one.sid == who)
    }
    fn accounts(&self) -> Vec<Account> {
        let account = |(n, (name, full)): (usize, &(&str, &str))| Account {
            sid: sid(n),
            name: (*name).into(),
            full: (*full).into(),
            online: *name == "dora",
        };
        self.names.iter().enumerate().map(account).collect()
    }
    fn tile(&self) -> Tile {
        self.state.lock().unwrap().tile
    }
    fn set_tile(&self, want: Tile) -> Done {
        self.state.lock().unwrap().tile = want;
        Ok(())
    }
    fn last_sign_in(&self) -> Option<String> {
        self.state.lock().unwrap().signed_in.clone()
    }
    fn enroll(
        &self,
        finger: &Finger,
        stop: &dyn Fn() -> bool,
        show: &mut dyn FnMut(Stage),
        level: &mut dyn FnMut(u8),
    ) -> Done<Warning> {
        if self.hold == Some(0) {
            show(Stage::Linking);
        } else {
            show(Stage::Preparing);
        }
        sleep(Duration::from_millis(if self.hold.is_some() {
            0
        } else {
            1500
        }));
        while self.hold == Some(0) && !stop() {
            sleep(Duration::from_millis(50));
        }
        if !self.state.lock().unwrap().people().is_empty() && self.hold.is_none() {
            show(Stage::Known);
            sleep(Duration::from_millis(1500));
        }
        show(Stage::Touch);
        for percent in 0..=100 {
            level(percent);
            while self.hold == Some(percent) && !stop() {
                sleep(Duration::from_millis(50));
            }
            if stop() {
                return Err("Stopped. Nothing was saved.".into());
            }
            if self.hold.is_none() {
                sleep(Duration::from_millis(60));
            }
        }
        for stage in [Stage::Saving, Stage::Wait, Stage::Check, Stage::Restoring] {
            show(stage);
            sleep(Duration::from_millis(1200));
        }
        self.slowly(|state| {
            state.facts.linked = true;
            let mut people = state.people().iter_mut();
            match people.find(|one| one.sid == finger.who) {
                Some(one) => one.fingers += 1,
                None => state.people().push(Person {
                    sid: finger.who.clone(),
                    fingers: 1,
                    password: false,
                    refused: false,
                }),
            }
        })
        .map(|()| None)
    }
    fn repair(&self) -> Done<Warning> {
        self.slowly(|state| state.facts.linked = true)
            .map(|()| None)
    }
    fn set_password(&self, who: &str, _: &Wide) -> Done {
        self.slowly(|state| {
            for one in state.people().iter_mut().filter(|one| one.sid == who) {
                one.password = true;
                one.refused = false;
            }
        })
    }
    fn remove(&self, who: &str) -> Done {
        self.slowly(|state| state.people().retain(|one| one.sid != who))
    }
    fn remove_finger(&self, finger: &Finger) -> Done {
        self.slowly(|state| {
            let mut people = state.people().iter_mut();
            people.find(|one| one.sid == finger.who).unwrap().fingers -= 1;
        })
    }
    fn lock(&self) {
        // The sign-in by finger that would follow.
        self.state.lock().unwrap().signed_in = Some("2".into());
    }
}
/// This program sees empty personal settings, and those mean light. The real ones stay.
fn light() {
    let file = std::env::temp_dir().join("T1WinBridge-demo.hive");
    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut empty = std::ptr::null_mut();
    // SAFETY: a terminated path, and a key that stays open.
    unsafe {
        if RegLoadAppKeyW(path.as_ptr(), &mut empty, KEY_ALL_ACCESS, 0, 0) == 0 {
            RegOverridePredefKey(HKEY_CURRENT_USER, empty);
        }
    }
}
/// Tell the window what Windows says when it comes to a screen of another scale.
fn zoom(percent: i32) {
    let dpi = percent * 96 / 100;
    // SAFETY: a window of this program, and structures that live until the call is over.
    unsafe {
        let mut window: HWND = std::ptr::null_mut();
        while window.is_null() {
            sleep(Duration::from_millis(50));
            window = FindWindowW(window::CLASS, null());
        }
        let (mut all, mut inside) = (RECT::default(), RECT::default());
        GetWindowRect(window, &mut all);
        GetClientRect(window, &mut inside);
        let now = GetDpiForWindow(window) as i32;
        all.right += inside.right * dpi / now - inside.right;
        all.bottom += inside.bottom * dpi / now - inside.bottom;
        let both = (dpi | dpi << 16) as usize;
        SendMessageW(window, WM_DPICHANGED, both, &raw const all as isize);
    }
}
fn main() {
    for word in std::env::args().skip(2) {
        if word == "light" {
            light();
        } else if let Ok(percent) = word.parse() {
            spawn(move || zoom(percent));
        }
    }
    let word = std::env::args().nth(1).unwrap_or("new".into());
    // For each person: how many fingers they have, whether the password is stored, and whether
    // Windows refused it.
    type One = (u8, bool, bool);
    const GOOD: One = (1, true, false);
    const BOTH: One = (2, true, false);
    let (linked, people, tile, signed_in): (bool, &[One], Tile, Option<&str>) = match word.as_str()
    {
        "password" => (true, &[(1, false, false)], Tile::Off, None),
        "relink" => (false, &[GOOD], Tile::On, None),
        "refused" => (true, &[(1, true, true)], Tile::On, None),
        "try" => (true, &[GOOD], Tile::Off, None),
        "on" | "alone" | "long1" => (true, &[GOOD], Tile::On, None),
        "both" => (true, &[BOTH], Tile::On, None),
        "off" => (true, &[GOOD], Tile::Off, Some("1")),
        "two" => (true, &[BOTH, (1, false, false)], Tile::On, None),
        "three" | "long" => (true, &[GOOD, (2, true, true), BOTH], Tile::On, None),
        "off3" => (true, &[GOOD, GOOD, GOOD], Tile::Off, Some("1")),
        _ => (false, &[], Tile::Off, None),
    };
    let person = |(n, (fingers, password, refused)): (usize, &One)| Person {
        sid: sid(n),
        fingers: *fingers,
        password: *password,
        refused: *refused,
    };
    let mut people: Vec<Person> = people.iter().enumerate().map(person).collect();
    if word == "three" {
        // Windows no longer knows the last one.
        people[2].sid = sid(99);
    }
    let demo = Demo {
        names: match word.as_str() {
            "alone" => &NAMES[..1],
            "long" | "long1" => LONG,
            _ => NAMES,
        },
        state: Mutex::new(State {
            facts: Facts {
                linked,
                people: Some(people),
            },
            tile,
            signed_in: signed_in.map(Into::into),
        }),
        hold: match word.as_str() {
            "link" => Some(0),
            "touch" => Some(62),
            _ => None,
        },
        fails: word == "fail",
    };
    let _ = window::run(Arc::new(demo));
}
