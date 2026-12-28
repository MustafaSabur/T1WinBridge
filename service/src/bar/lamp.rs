//! The light under the built-in keyboard. No driver turns it on by itself. Boot Camp's program
//! `Bootcamp.exe` does, while a user is signed in. If it runs, the light is its business alone,
//! and it only gets the two light keys from here. It ignores them in a bright room, so a key
//! that changes nothing says nothing about whether it works.
//!
//! Without it, the light is set here: on with the screen, also on the sign-in screen, and off
//! with it.
use super::{
    Event, boot_camp,
    input::{MANAGER, READ, WRITE, control, device},
};
use crate::sys;
use std::{
    io, mem,
    ptr::null_mut,
    slice,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTSEnumerateProcessesW, WTSFreeMemory,
};

const PROGRAM: &str = "Bootcamp.exe";
const KEYBOARD: &str = r"\\.\AppleSPIKeyboard";
/// Tell Boot Camp's program about one of the two keys, as its own drivers do.
const LESS: u32 = 0xb403_2080;
const MORE: u32 = 0xb403_207c;
/// One byte 1, then the level at the driver's start, the lowest and the highest.
const RANGE: u32 = 0xb403_204c;
/// One byte 1, then the level, and how many milliseconds the change takes.
const SET: u32 = 0xb403_2050;
const FADE: u16 = 300;
/// Boot Camp's program counts the same steps.
const TOP: u32 = 16;
/// Before anyone chose a level.
const USUAL: u32 = TOP / 2;
/// After a wake-up Boot Camp's program counts the keys at once, but it takes this long until it
/// sets the light again.
const STARTS: Duration = Duration::from_secs(20);
/// By then it has counted a key.
const COUNTS: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug)]
enum Order {
    /// The key for more light, or for less.
    Key(bool),
    /// The screen is on, or off.
    Screen(bool),
    /// The Mac goes to sleep.
    Asleep,
    /// It woke up.
    Awake,
    /// The helper ends.
    End,
}
/// It has a thread of its own, because the keyboard can take a while to answer.
pub struct Lamp(Sender<Order>);
impl Lamp {
    pub fn start(tx: &Sender<Event>) -> io::Result<Self> {
        let (orders, inbox) = mpsc::channel();
        let events = tx.clone();
        let work = move || {
            let mut care = Care::new(Real);
            let mut said = false;
            loop {
                let next = if care.told {
                    inbox.recv_timeout(COUNTS)
                } else {
                    inbox.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                let done = match next {
                    Ok(order) => care.obey(order, Instant::now()),
                    Err(RecvTimeoutError::Timeout) => care.settle(Instant::now()),
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                if let Err(why) = done
                    && !mem::replace(&mut said, true)
                {
                    let line = format!("The keyboard light cannot be set: {why}");
                    let _ = events.send(Event::Said(line));
                }
            }
        };
        let thread = thread::Builder::new().name("Keyboard light".into());
        thread.spawn(work)?;
        Ok(Self(orders))
    }
    pub fn key(&self, more: bool) {
        let _ = self.0.send(Order::Key(more));
    }
    pub fn screen(&self, on: bool) {
        let _ = self.0.send(Order::Screen(on));
    }
    pub fn asleep(&self) {
        let _ = self.0.send(Order::Asleep);
    }
    pub fn awake(&self) {
        let _ = self.0.send(Order::Awake);
    }
    pub fn end(&self) {
        let _ = self.0.send(Order::End);
    }
}

/// Simulated in the tests.
trait Keyboard {
    /// The level of Boot Camp's program, if that runs for the user on this screen and ever
    /// finished its start for them. It writes each change down at once.
    fn theirs(&self) -> Option<u32>;
    fn tell_them(&mut self, more: bool) -> io::Result<()>;
    /// The level for when the light is set here.
    fn ours(&self) -> Option<u32>;
    fn keep(&mut self, level: u32);
    fn set(&mut self, level: u32) -> io::Result<()>;
    /// Is this helper's session still the one on the screen?
    fn here(&self) -> bool;
}
struct Care<K: Keyboard> {
    keyboard: K,
    awake: Option<Instant>,
    /// Boot Camp's program got a key, and nobody looked at its level since.
    told: bool,
}
impl<K: Keyboard> Care<K> {
    fn new(keyboard: K) -> Self {
        Self {
            keyboard,
            awake: None,
            told: false,
        }
    }
    fn just_awake(&self, now: Instant) -> bool {
        self.awake
            .is_some_and(|at| now.saturating_duration_since(at) < STARTS)
    }
    fn obey(&mut self, order: Order, now: Instant) -> io::Result<()> {
        let theirs = self.keyboard.theirs();
        match (order, theirs) {
            (Order::Awake, _) => {
                // Windows can say it twice.
                if !self.just_awake(now) {
                    self.awake = Some(now);
                }
                return Ok(());
            }
            (Order::Asleep, _) => {
                // What was set here for them, they do not turn off yet.
                let off = theirs.is_some() && self.just_awake(now);
                self.awake = None;
                return if off { self.keyboard.set(0) } else { Ok(()) };
            }
            (Order::Key(more), Some(_)) => {
                self.told = true;
                return self.keyboard.tell_them(more);
            }
            (Order::Screen(on), Some(level)) => return self.follow(level, on, now),
            (Order::End, Some(_)) => return Ok(()),
            (_, None) => (),
        }
        let level = self.keyboard.ours().unwrap_or(USUAL).min(TOP);
        let level = match order {
            Order::Screen(true) => level,
            // The helper for the other session sets it now.
            Order::End if !self.keyboard.here() => return Ok(()),
            Order::Screen(false) | Order::Asleep | Order::Awake | Order::End => 0,
            Order::Key(more) => {
                let next = if more {
                    (level + 1).min(TOP)
                } else {
                    level.saturating_sub(1)
                };
                self.keyboard.keep(next);
                next
            }
        };
        self.keyboard.set(level)
    }
    /// Nothing happened for a moment.
    fn settle(&mut self, now: Instant) -> io::Result<()> {
        if !mem::take(&mut self.told) {
            return Ok(());
        }
        match self.keyboard.theirs() {
            Some(level) => self.follow(level, true, now),
            None => Ok(()),
        }
    }
    /// The sign-in screen, where their program never runs, gets their level too.
    fn follow(&mut self, level: u32, on: bool, now: Instant) -> io::Result<()> {
        if self.keyboard.ours() != Some(level) {
            self.keyboard.keep(level);
        }
        if self.just_awake(now) {
            self.keyboard.set(if on { level } else { 0 })?;
        }
        Ok(())
    }
}
/// Does a program with this name run in this session?
fn running(name: &str, session: u32) -> bool {
    let (mut list, mut count) = (null_mut(), 0);
    // SAFETY: Windows allocates the list. It is read within its length, each name up to its
    // end, and freed once.
    unsafe {
        if WTSEnumerateProcessesW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count) == 0
            || list.is_null()
        {
            return false;
        }
        let same = |text: *const u16| {
            let mut wanted = name.encode_utf16().chain([0]).enumerate();
            let small = |u: u16| u8::try_from(u).map_or(u, |b| b.to_ascii_lowercase().into());
            // It stops at the first difference, so never after the end.
            !text.is_null() && wanted.all(|(i, u)| small(*text.add(i)) == small(u))
        };
        let found = slice::from_raw_parts(list, count as usize)
            .iter()
            .any(|p| p.SessionId == session && same(p.pProcessName));
        WTSFreeMemory(list.cast());
        found
    }
}
struct Real;
impl Keyboard for Real {
    fn theirs(&self) -> Option<u32> {
        let level = boot_camp("Light Value")?;
        running(PROGRAM, sys::session()?).then_some(level.min(TOP))
    }
    fn tell_them(&mut self, more: bool) -> io::Result<()> {
        let code = if more { MORE } else { LESS };
        control(&device(MANAGER, 0)?, code, &[], &mut []).map(drop)
    }
    fn ours(&self) -> Option<u32> {
        sys::keyboard_light()
    }
    fn keep(&mut self, level: u32) {
        sys::keep_keyboard_light(level);
    }
    fn set(&mut self, level: u32) -> io::Result<()> {
        // Now and then the keyboard refuses one order, and takes the same one right after.
        patiently(|| {
            let keyboard = device(KEYBOARD, READ | WRITE)?;
            let mut range = [0u8; 7];
            let n = control(&keyboard, RANGE, &[], &mut range)?;
            let value = value(&range[..n.min(7)], level).ok_or(io::ErrorKind::InvalidData)?;
            control(&keyboard, SET, &order(value), &mut []).map(drop)
        })
    }
    fn here(&self) -> bool {
        sys::on_console()
    }
}
/// Three times, if that is what it takes.
fn patiently(mut what: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..2 {
        if what().is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(30));
    }
    what()
}
/// The keyboard's own number for a level.
fn value(range: &[u8], level: u32) -> Option<u16> {
    let [1, _, _, a, b, c, d] = *range else {
        return None;
    };
    let (low, high) = (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
    let width = high.checked_sub(low).filter(|_| high > 0)?;
    if level == 0 {
        return Some(0);
    }
    Some(low + (u32::from(width) * level.min(TOP) / TOP) as u16)
}
fn order(value: u16) -> [u8; 5] {
    let ([a, b], [c, d]) = (value.to_le_bytes(), FADE.to_le_bytes());
    [1, a, b, c, d]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        /// The level of Boot Camp's program, and whether the room is bright.
        theirs: Option<u32>,
        bright: bool,
        ours: Option<u32>,
        /// What was set here last.
        light: Option<u32>,
        broken: bool,
        elsewhere: bool,
    }
    impl Keyboard for Fake {
        fn theirs(&self) -> Option<u32> {
            self.theirs
        }
        fn tell_them(&mut self, more: bool) -> io::Result<()> {
            let level = self.theirs.as_mut().unwrap();
            if !self.bright {
                *level = if more { *level + 1 } else { *level - 1 };
            }
            Ok(())
        }
        fn ours(&self) -> Option<u32> {
            self.ours
        }
        fn keep(&mut self, level: u32) {
            self.ours = Some(level);
        }
        fn set(&mut self, level: u32) -> io::Result<()> {
            if self.broken {
                return Err(io::ErrorKind::NotFound.into());
            }
            self.light = Some(level);
            Ok(())
        }
        fn here(&self) -> bool {
            !self.elsewhere
        }
    }
    struct Try(Care<Fake>, Instant);
    impl Try {
        fn new(fake: Fake) -> Self {
            Self(Care::new(fake), Instant::now())
        }
        /// What was set here, if anything.
        fn give(&mut self, order: Order) -> Option<u32> {
            self.0.keyboard.light = None;
            self.0.obey(order, self.1).unwrap();
            self.0.keyboard.light
        }
        fn settle(&mut self) -> Option<u32> {
            self.0.keyboard.light = None;
            self.0.settle(self.1).unwrap();
            self.0.keyboard.light
        }
        fn later(&mut self, seconds: u64) {
            self.1 += Duration::from_secs(seconds);
        }
        fn ours(&self) -> Option<u32> {
            self.0.keyboard.ours
        }
    }
    use Order::{Asleep, Awake, End, Key, Screen};

    #[test]
    fn without_their_program_the_light_is_set_here() {
        let mut t = Try::new(Fake::default());
        assert_eq!((t.give(Screen(true)), t.ours()), (Some(USUAL), None));
        for (more, level) in [(true, 9), (false, 8), (false, 7)] {
            assert_eq!(t.give(Key(more)), Some(level));
        }
        assert_eq!(t.settle(), None);
        assert_eq!(t.give(Screen(false)), Some(0));
        assert_eq!(t.give(Awake), None);
        assert_eq!(t.give(Screen(true)), Some(7));
        for (more, end) in [(false, 0), (true, TOP)] {
            (0..20).for_each(|_| _ = t.give(Key(more)));
            // Someone who wants no light gets none.
            assert_eq!(t.give(Screen(true)), Some(end));
        }
        assert_eq!(t.give(End), Some(0));
        // Another session is on the screen already, and has a helper of its own.
        t.0.keyboard.elsewhere = true;
        assert_eq!(t.give(End), None);
        assert_eq!(t.ours(), Some(TOP));
    }
    #[test]
    fn with_their_program_nothing_is_set_here() {
        let mut t = Try::new(Fake {
            theirs: Some(5),
            ours: Some(12),
            ..Fake::default()
        });
        for bright in [false, true] {
            t.0.keyboard.bright = bright;
            for order in [Screen(true), Key(true), Key(true), Screen(false), End] {
                assert_eq!((t.give(order), t.settle()), (None, None));
            }
            // Twice more, and in a bright room they ignore it.
            assert_eq!(t.0.keyboard.theirs, Some(7));
        }
        // The sign-in screen after that gets the same.
        t.0.keyboard.theirs = None;
        assert_eq!(t.give(Screen(true)), Some(7));
    }
    #[test]
    fn after_a_wake_up_their_level_is_set_here_first() {
        let mut t = Try::new(Fake {
            theirs: Some(5),
            ..Fake::default()
        });
        t.later(100);
        assert_eq!(t.give(Awake), None);
        assert_eq!(t.give(Screen(true)), Some(5));
        t.later(15);
        // They count it, and nobody else would show it.
        assert_eq!(t.give(Key(true)), None);
        assert_eq!(t.settle(), Some(6));
        assert_eq!(t.settle(), None);
        // They do not turn it off either.
        assert_eq!(t.give(Screen(false)), Some(0));
        // The second message of the same wake-up.
        assert_eq!(t.give(Awake), None);
        t.later(5);
        assert_eq!(t.give(Screen(true)), None);
        assert_eq!((t.give(Key(true)), t.settle()), (None, None));
        assert_eq!(t.ours(), Some(7));
        assert_eq!(t.give(Screen(false)), None);
        assert_eq!(t.give(Asleep), None);
    }
    #[test]
    fn a_short_visit_between_two_sleeps() {
        let mut t = Try::new(Fake {
            theirs: Some(5),
            ..Fake::default()
        });
        t.give(Awake);
        t.give(Screen(true));
        t.later(5);
        assert_eq!(t.give(Asleep), Some(0));
        assert_eq!(t.give(Screen(false)), None);
        t.later(13);
        t.give(Awake);
        // Their 20 seconds start again with this one.
        t.later(10);
        assert_eq!((t.give(Key(true)), t.settle()), (None, Some(6)));
        // Without their program, going to sleep changes nothing. The screen does.
        t.0.keyboard.theirs = None;
        assert_eq!(t.give(Asleep), None);
        assert_eq!(t.give(Screen(false)), Some(0));
    }
    #[test]
    fn a_choice_is_kept_if_the_keyboard_is_away() {
        let mut t = Try::new(Fake {
            broken: true,
            ..Fake::default()
        });
        assert!(t.0.obey(Key(true), t.1).is_err());
        t.0.keyboard.broken = false;
        assert_eq!(t.give(Screen(true)), Some(9));
    }
    #[test]
    fn a_running_program_is_found_by_name_and_session() {
        let own = std::env::current_exe().unwrap();
        let own = own.file_name().unwrap().to_str().unwrap();
        let here = sys::session().unwrap();
        for name in [own.to_string(), own.to_ascii_uppercase()] {
            assert!(running(&name, here));
            assert!(!running(&name, here + 1000));
        }
        assert!(!running(&own[..own.len() - 1], here));
        assert!(!running(&format!("{own}x"), here));
    }
    #[test]
    fn a_refused_order_is_given_again() {
        for (refusals, works, calls) in [(0, true, 1), (1, true, 2), (2, true, 3), (9, false, 3)] {
            let mut n = 0;
            let done = patiently(|| {
                n += 1;
                if n > refusals {
                    Ok(())
                } else {
                    Err(io::ErrorKind::Other.into())
                }
            });
            assert_eq!((done.is_ok(), n), (works, calls));
        }
    }
    #[test]
    fn the_keyboards_own_numbers() {
        // What a real one said: 32 to 512.
        let real = [1, 0, 0, 0x20, 0, 0, 2];
        assert_eq!(value(&real, 0), Some(0));
        assert_eq!(value(&real, 1), Some(62));
        assert_eq!(value(&real, 8), Some(272));
        assert_eq!(value(&real, 16), Some(512));
        assert_eq!(value(&real, 99), Some(512));
        for bad in [
            &real[..6],
            &[0; 7],
            &[1, 0, 0, 0, 0, 0, 0],
            &[1, 0, 0, 0, 2, 0x20, 0],
        ] {
            assert_eq!(value(bad, 8), None);
        }
        assert_eq!(order(0x0110), [1, 0x10, 1, 0x2c, 1]);
    }
}
