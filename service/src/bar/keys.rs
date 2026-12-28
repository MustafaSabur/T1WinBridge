//! What the Touch Bar shows and what a touch does. No device, no thread and no clock here: the
//! caller tells what happened and when, and gets back what to do.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use t1_windows::touchbar::{Area, Finger};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// A Windows key code.
    Key(u16),
    /// One that repeats while it is held.
    Repeat(u16),
    ScreenDown,
    ScreenUp,
    KeysDown,
    KeysUp,
    /// No key. Windows, and Boot Camp's program that dims the bar as well, get to know that
    /// someone is here.
    Present,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub area: Area,
    pub text: &'static str,
    /// `text` is a sign from Windows' icon font.
    pub icon: bool,
    pub act: Act,
}
/// Also with fn. On the bar of Boot Camp's own drivers that is Pause, but fn is only a guess
/// here, and esc has to work always.
const ESC: (&str, bool, Act) = ("esc", false, Act::Key(0x1b));
const MEDIA: [(&str, bool, Act); 10] = [
    ("\u{EC8A}", true, Act::ScreenDown),
    ("\u{E706}", true, Act::ScreenUp),
    ("\u{ED3A}", true, Act::KeysDown),
    ("\u{ED39}", true, Act::KeysUp),
    ("\u{E892}", true, Act::Key(0xb1)),
    ("\u{E768}", true, Act::Key(0xb3)),
    ("\u{E893}", true, Act::Key(0xb0)),
    ("\u{E74F}", true, Act::Key(0xad)),
    ("\u{E993}", true, Act::Repeat(0xae)),
    ("\u{E995}", true, Act::Repeat(0xaf)),
];
const FUNCTIONS: [&str; 12] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12",
];
/// One row for a bar of this size: esc on the left, and the others share the rest.
fn row(width: u32, height: u32, functions: bool) -> Vec<Key> {
    let list: Vec<_> = if functions {
        let keys = FUNCTIONS.into_iter().zip(0x70u16..);
        keys.map(|(text, code)| (text, false, Act::Key(code)))
            .collect()
    } else {
        MEDIA.to_vec()
    };
    let scale = |n: u32| n * width / 2170;
    let (gap, esc) = (scale(12), scale(150));
    let left = esc + gap * 3;
    let each = (width - left + gap) / list.len() as u32;
    let key = |x, w, (text, icon, act)| Key {
        area: Area {
            x,
            y: 0,
            w,
            h: height,
        },
        text,
        icon,
        act,
    };
    let mut keys = vec![key(0, esc, ESC)];
    let places = (left..).step_by(each as usize);
    keys.extend(places.zip(list).map(|(x, one)| key(x, each - gap, one)));
    keys
}

/// What is told about a key of the built-in keyboard. Which key it was stays unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    /// An arrow, Backspace or Return. With fn the keyboard sends something else for them.
    Plain,
    /// What it sends then: Home, End, Page Up, Page Down, Delete, Insert. This keyboard has
    /// none of these keys.
    Changed,
    /// Shift and the like, or a key that came up.
    Silent,
    Other,
}
impl Moved {
    pub fn of(code: u16, down: bool) -> Self {
        match code {
            _ if !down => Self::Silent,
            0x25..=0x28 | 0x08 | 0x0d => Self::Plain,
            0x21..=0x24 | 0x2d | 0x2e => Self::Changed,
            // Shift, Ctrl, Alt, Caps Lock and the Windows keys.
            0x10..=0x12 | 0x14 | 0x5b | 0x5c | 0xa0..=0xa5 => Self::Silent,
            _ => Self::Other,
        }
    }
}
/// The keyboard says that something changed, and Windows says which keys moved. If no key did,
/// it was fn. That gives only a change, never the state, so a lost one would turn it around for
/// good. Keys that fn changes put it right again.
#[derive(Debug, Default)]
struct Sense {
    down: bool,
    /// Not judged yet, oldest first.
    signals: VecDeque<Instant>,
    key: Option<Instant>,
    others: u8,
}
impl Sense {
    /// A key and its signal are never further apart.
    const NEAR: Duration = Duration::from_millis(30);
    /// Nobody types this many keys while holding fn.
    const TYPED: u8 = 3;
    fn signal(&mut self, at: Instant) {
        self.settle(at);
        self.signals.push_back(at);
    }
    fn moved(&mut self, at: Instant, key: Moved) {
        self.settle(at);
        self.key = Some(at);
        match key {
            Moved::Plain => self.set(false),
            Moved::Changed => self.set(true),
            Moved::Other if self.down => {
                self.others += 1;
                if self.others >= Self::TYPED {
                    self.set(false);
                }
            }
            Moved::Other | Moved::Silent => (),
        }
    }
    fn set(&mut self, down: bool) {
        self.down = down;
        self.others = 0;
    }
    /// `now`: everything up to that moment was told. That is not the clock while more is
    /// waiting to be told.
    fn settle(&mut self, now: Instant) {
        while let Some(at) = self.signals.front().copied()
            && now > at + Self::NEAR
        {
            self.signals.pop_front();
            if !self.explained(at) {
                self.set(!self.down);
            }
        }
    }
    fn explained(&self, at: Instant) -> bool {
        self.key
            .is_some_and(|key| key + Self::NEAR > at && key < at + Self::NEAR)
    }
    /// Would `settle` take one of them for fn?
    fn suspects(&self, now: Instant) -> bool {
        let mut old = self.signals.iter().filter(|at| now > **at + Self::NEAR);
        old.any(|at| !self.explained(*at))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Light {
    Off,
    Dim,
    Full,
}
impl Light {
    /// The same times as Boot Camp's own program. The bar would wear out otherwise.
    const DIM: Duration = Duration::from_secs(60);
    const OFF: Duration = Duration::from_secs(75);
    fn after(idle: Duration) -> Self {
        if idle < Self::DIM {
            Self::Full
        } else if idle < Self::OFF {
            Self::Dim
        } else {
            Self::Off
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    Press(Act),
    Release(Act),
    /// All of it, or only this key.
    Draw(Option<usize>),
}
#[derive(Clone, Copy, Debug)]
struct Held {
    key: usize,
    finger: u8,
    next: Instant,
}
/// How the bar looks now. Two equal looks have the same picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub functions: bool,
    pub light: Light,
    pub held: Option<usize>,
}
pub struct Brain {
    width: u32,
    height: u32,
    sense: Sense,
    /// The sign-in screen or a question by Windows. Nothing tells which keys move there.
    secure: bool,
    /// The user wants F1 to F12 without fn.
    functions_first: bool,
    held: Option<Held>,
    /// The fingers that were on the bar when it last told about them, one bit each.
    down: u16,
    /// The built-in screen.
    screen: Light,
    light: Light,
    row: bool,
    /// The last touch or signal. Windows knows about everything else.
    used: Instant,
    /// How long Windows has not seen anyone.
    alone: Duration,
}
impl Brain {
    /// Longer than this, and Windows hears of it when someone is here.
    const ALONE: Duration = Duration::from_secs(10);
    const FIRST: Duration = Duration::from_millis(450);
    const AGAIN: Duration = Duration::from_millis(90);
    pub fn new(now: Instant) -> Self {
        Self {
            width: 2170,
            height: 60,
            sense: Sense::default(),
            // Until someone listens for keys.
            secure: true,
            functions_first: false,
            held: None,
            down: 0,
            screen: Light::Full,
            light: Light::Full,
            row: false,
            used: now,
            alone: Duration::ZERO,
        }
    }
    pub fn resize(&mut self, width: u32, height: u32) {
        (self.width, self.height) = (width, height);
    }
    pub fn keys(&self) -> Vec<Key> {
        row(self.width, self.height, self.row)
    }
    pub fn look(&self) -> Look {
        Look {
            functions: self.row,
            light: self.light,
            held: self.held.map(|h| h.key),
        }
    }
    /// How soon `tick` is wanted.
    pub fn patience(&self) -> Duration {
        Duration::from_millis(if !self.sense.signals.is_empty() {
            10
        } else if self.held.is_some() {
            30
        } else {
            250
        })
    }
    /// The bar is gone, or the user is. Nothing may stay pressed, and a finger that is still
    /// there does nothing more.
    pub fn let_go(&mut self) -> Vec<Do> {
        let held = self.held.take();
        held.map(|h| vec![Do::Release(self.keys()[h.key].act)])
            .unwrap_or_default()
    }
    pub fn touch(&mut self, now: Instant, fingers: &[Finger]) -> Vec<Do> {
        self.sense.settle(now);
        let bit = |id: u8| 1u16 << (id & 15);
        let down = fingers.iter().filter(|f| f.down);
        let down = down.fold(0, |all, f| all | bit(f.id));
        let before = std::mem::replace(&mut self.down, down);
        let mut todo = Vec::new();
        if let Some(held) = self.held
            && down & bit(held.finger) == 0
        {
            self.held = None;
            todo.push(Do::Release(self.keys()[held.key].act));
            todo.push(Do::Draw(Some(held.key)));
        }
        if down == 0 {
            return todo;
        }
        let was = self.light;
        // If fn changed just before this finger came, the finger means the new row.
        todo.extend(self.wake(now));
        // A finger presses only when it comes, not when another one goes or the row changes.
        let new = fingers.iter().find(|f| f.down && before & bit(f.id) == 0);
        let Some(finger) = new else {
            return todo;
        };
        // And nobody can aim at a dark key.
        if was == Light::Off || self.held.is_some() {
            return todo;
        }
        let x = u32::from(finger.x) * self.width / Finger::RIGHT;
        let keys = self.keys();
        let hit = |k: &Key| (k.area.x..k.area.x + k.area.w).contains(&x);
        if let Some(key) = keys.iter().position(hit) {
            self.held = Some(Held {
                key,
                finger: finger.id,
                next: now + Self::FIRST,
            });
            todo.push(Do::Press(keys[key].act));
            todo.push(Do::Draw(Some(key)));
        }
        todo
    }
    /// The keyboard sent something.
    pub fn signal(&mut self, now: Instant) -> Vec<Do> {
        if !self.secure {
            self.sense.signal(now);
        }
        self.wake(now)
    }
    pub fn moved(&mut self, now: Instant, key: Moved) -> Vec<Do> {
        self.sense.moved(now, key);
        self.show()
    }
    pub fn desktop(&mut self, now: Instant, secure: bool) -> Vec<Do> {
        let mut todo = self.rest();
        // Its finger is not followed any more.
        if !todo.is_empty() {
            todo.push(Do::Draw(None));
        }
        self.secure = secure;
        self.used = now;
        todo.extend(self.show());
        todo
    }
    /// The Mac goes to sleep or wakes up, or the keys go somewhere else now. What happened to
    /// them meanwhile was not told.
    pub fn rest(&mut self) -> Vec<Do> {
        self.sense = Sense::default();
        self.let_go()
    }
    /// The Mac's own screen went on, dim or off.
    pub fn screen(&mut self, now: Instant, light: Light) -> Vec<Do> {
        self.screen = light;
        if light == Light::Full {
            self.used = now;
        }
        self.show()
    }
    /// Something looks like fn. Better make sure that the keys are still told here.
    pub fn suspects_fn(&self, now: Instant) -> bool {
        self.sense.suspects(now)
    }
    /// They are not, because Windows is changing to a protected desktop.
    pub fn forget_signals(&mut self) {
        self.sense.signals.clear();
    }
    /// Everything up to `now` was told, also a finger that went. So this is where a key
    /// repeats, and not whenever the clock says so.
    pub fn told_until(&mut self, now: Instant) -> Vec<Do> {
        self.sense.settle(now);
        let Some(held) = self.held.as_mut().filter(|held| now >= held.next) else {
            return Vec::new();
        };
        held.next = now + Self::AGAIN;
        let act = self.held.map(|held| self.keys()[held.key].act);
        let again = act.filter(|act| matches!(act, Act::Repeat(_) | Act::KeysDown | Act::KeysUp));
        again.map(Do::Press).into_iter().collect()
    }
    /// `idle`: how long ago the user last did anything that Windows knows of.
    pub fn tick(&mut self, now: Instant, idle: Duration, functions_first: bool) -> Vec<Do> {
        self.functions_first = functions_first;
        self.alone = idle;
        let idle = idle.min(now.saturating_duration_since(self.used));
        let light = Light::after(idle);
        if light == Light::Off {
            self.sense = Sense::default();
        }
        self.change(light)
    }
    /// Someone touched the bar or a key.
    fn wake(&mut self, now: Instant) -> Vec<Do> {
        self.used = now;
        let was = self.light;
        let mut todo = self.show();
        // Otherwise Windows would not know, and Boot Camp's program turns the bar dark.
        let alone = self.alone >= Self::ALONE;
        if (was != Light::Full || alone) && self.screen != Light::Off {
            self.alone = Duration::ZERO;
            todo.push(Do::Press(Act::Present));
        }
        todo
    }
    /// Just used, so it is as bright as the screen lets it be.
    fn show(&mut self) -> Vec<Do> {
        self.change(Light::Full)
    }
    fn change(&mut self, light: Light) -> Vec<Do> {
        let light = light.min(self.screen);
        let row = (self.sense.down && !self.secure) != self.functions_first;
        if row == self.row && light == self.light {
            return Vec::new();
        }
        // A key that went down comes up before it is gone.
        let mut todo = if row != self.row || light == Light::Off {
            self.let_go()
        } else {
            Vec::new()
        };
        (self.row, self.light) = (row, light);
        todo.push(Do::Draw(None));
        todo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ALL: Do = Do::Draw(None);
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    fn finger(id: u8, x: u32) -> Finger {
        Finger {
            id,
            down: true,
            x: (x * Finger::RIGHT / 2170 + 1) as u16,
        }
    }
    /// The middle of a key.
    fn on(brain: &Brain, key: usize) -> Finger {
        let area = brain.keys()[key].area;
        finger(1, area.x + area.w / 2)
    }
    fn tick(brain: &mut Brain, now: Instant) -> Vec<Do> {
        let mut todo = brain.told_until(now);
        todo.extend(brain.tick(now, Duration::ZERO, false));
        todo
    }
    /// On the user's own desktop, where keys are told.
    fn brain(now: Instant) -> Brain {
        let mut brain = Brain::new(now);
        assert_eq!(brain.desktop(now, false), []);
        brain
    }

    #[test]
    fn both_rows_fill_the_bar_and_nothing_overlaps() {
        for (width, height) in [(2170, 60), (1004, 30), (2008, 60)] {
            for functions in [false, true] {
                let keys = row(width, height, functions);
                assert_eq!(keys.len(), if functions { 13 } else { 11 });
                assert_eq!(keys[0].act, Act::Key(0x1b));
                for pair in keys.windows(2) {
                    let gap = pair[1].area.x - (pair[0].area.x + pair[0].area.w);
                    assert!(gap > 0 && gap < 40, "{gap}");
                }
                let last = keys.last().unwrap().area;
                assert!(last.x + last.w <= width && last.x + last.w + 20 > width);
                assert!(keys.iter().all(|k| k.area.h == height && k.area.w > 20));
            }
        }
        assert_eq!(row(2170, 60, true)[1].act, Act::Key(0x70));
        assert_eq!(row(2170, 60, true)[12].act, Act::Key(0x7b));
    }
    #[test]
    fn a_key_goes_down_once_and_comes_up() {
        let now = Instant::now();
        let mut b = brain(now);
        let play = on(&b, 6);
        let act = Act::Key(0xb3);
        let one = Do::Draw(Some(6));
        assert_eq!(b.touch(now, &[play]), [Do::Press(act), one]);
        assert_eq!(b.look().held, Some(6));
        // Moving, or a second finger, changes nothing.
        let far = Finger { x: 10, ..play };
        assert_eq!(b.touch(now, &[far]), []);
        assert_eq!(b.touch(now, &[far, finger(2, 100)]), []);
        assert_eq!(tick(&mut b, now + ms(900)), []);
        assert_eq!(b.touch(now, &[]), [Do::Release(act), one]);
        assert_eq!(b.look().held, None);
        // Near is not a touch, and neither is a gap between two keys.
        let near = Finger {
            down: false,
            ..play
        };
        assert_eq!(b.touch(now, &[near]), []);
        assert_eq!(b.touch(now, &[finger(1, 155)]), []);
    }
    #[test]
    fn volume_and_keyboard_light_repeat() {
        let now = Instant::now();
        let mut b = brain(now);
        let louder = on(&b, 10);
        let press = Do::Press(Act::Repeat(0xaf));
        assert_eq!(b.touch(now, &[louder])[0], press);
        assert_eq!(tick(&mut b, now + ms(400)), []);
        assert_eq!(tick(&mut b, now + ms(450)), [press]);
        assert_eq!(tick(&mut b, now + ms(500)), []);
        assert_eq!(tick(&mut b, now + ms(540)), [press]);
        assert_eq!(
            b.touch(now + ms(600), &[])[0],
            Do::Release(Act::Repeat(0xaf))
        );
        assert_eq!(tick(&mut b, now + ms(900)), []);
        let less = on(&b, 3);
        assert_eq!(b.touch(now + ms(910), &[less])[0], Do::Press(Act::KeysDown));
        let again = tick(&mut b, now + ms(1360));
        assert_eq!(again, [Do::Press(Act::KeysDown)]);
        b.touch(now + ms(1370), &[]);
        let now = now + ms(1000);
        // A short tap, told late because the T1 was slow to take a picture.
        b.touch(now + ms(1000), &[louder]);
        assert_eq!(b.tick(now + ms(1500), ms(0), false), []);
        let up = b.touch(now + ms(1100), &[]);
        assert_eq!(up[0], Do::Release(Act::Repeat(0xaf)));
        assert_eq!(b.told_until(now + ms(1100)), []);
        assert_eq!(tick(&mut b, now + ms(1501)), []);
    }
    #[test]
    fn a_finger_presses_only_when_it_comes() {
        let now = Instant::now();
        let mut b = brain(now);
        let esc = on(&b, 0);
        let louder = Finger {
            id: 2,
            ..on(&b, 10)
        };
        let (key, act) = (|n| Do::Draw(Some(n)), Act::Key(0x1b));
        assert_eq!(b.touch(now, &[esc]), [Do::Press(act), key(0)]);
        assert_eq!(b.touch(now, &[esc, louder]), []);
        assert_eq!(b.touch(now, &[louder]), [Do::Release(act), key(0)]);
        assert_eq!(b.touch(now, &[louder]), []);
        assert_eq!(b.touch(now, &[]), []);
        // One goes and another comes at once.
        b.touch(now, &[esc]);
        let next = Do::Press(Act::Repeat(0xaf));
        let todo = b.touch(now, &[louder]);
        assert_eq!(todo, [Do::Release(act), key(0), next, key(10)]);
        // The bar is lost, and that finger went meanwhile. The next one is another.
        assert_eq!(b.let_go().len(), 1);
        assert_eq!(b.touch(now, &[esc]), [Do::Press(act), key(0)]);
    }
    #[test]
    fn nothing_goes_on_in_another_place_or_after_sleep() {
        let now = Instant::now();
        for sleeps in [true, false] {
            let mut b = brain(now);
            let louder = on(&b, 10);
            b.touch(now, &[louder]);
            b.signal(now + ms(90));
            let todo = if sleeps {
                b.rest()
            } else {
                b.desktop(now + ms(100), true)
            };
            let release = Do::Release(Act::Repeat(0xaf));
            if sleeps {
                assert_eq!(todo, [release]);
            } else {
                assert_eq!(todo, [release, ALL]);
            }
            assert_eq!(tick(&mut b, now + ms(600)), []);
            assert_eq!(b.touch(now + ms(610), &[louder]), []);
        }
    }
    #[test]
    fn a_signal_without_a_key_is_fn() {
        let now = Instant::now();
        let mut b = brain(now);
        b.signal(now);
        assert_eq!(b.patience(), ms(10));
        assert_eq!(tick(&mut b, now + ms(20)), []);
        assert_eq!(tick(&mut b, now + ms(31)), [ALL]);
        assert!(b.look().functions);
        b.signal(now + ms(500));
        assert_eq!(tick(&mut b, now + ms(540)), [ALL]);
        assert!(!b.look().functions);
        // A key just before or after its signal.
        for (signal, key) in [(1000, 1008), (2008, 2000)] {
            b.signal(now + ms(signal));
            b.moved(now + ms(key), Moved::Other);
            assert_eq!(tick(&mut b, now + ms(signal + 60)), []);
        }
    }
    #[test]
    fn a_wrong_guess_about_fn_ends_soon() {
        let now = Instant::now();
        for (keys, shown) in [
            (&[Moved::Other, Moved::Other][..], true),
            (&[Moved::Other, Moved::Other, Moved::Other], false),
            (&[Moved::Silent; 9], true),
            (&[Moved::Plain], false),
            (&[Moved::Changed], true),
        ] {
            let mut b = brain(now);
            b.signal(now);
            tick(&mut b, now + ms(40));
            assert!(b.look().functions);
            for key in keys {
                b.moved(now + ms(100), *key);
            }
            assert_eq!(b.look().functions, shown, "{keys:?}");
        }
        // The other way round.
        let mut b = brain(now);
        assert_eq!(b.moved(now, Moved::Changed), [ALL]);
        assert!(b.look().functions);
        assert_eq!(Moved::of(0x24, true), Moved::Changed);
        assert_eq!(Moved::of(0x24, false), Moved::Silent);
        assert_eq!(Moved::of(0x25, true), Moved::Plain);
        assert_eq!(Moved::of(0x10, true), Moved::Silent);
        assert_eq!(Moved::of(0x41, true), Moved::Other);
    }
    #[test]
    fn a_held_key_comes_up_before_the_row_changes() {
        let now = Instant::now();
        let mut b = brain(now);
        let mute = on(&b, 8);
        b.touch(now, &[mute]);
        b.signal(now);
        let up = Do::Release(Act::Key(0xad));
        assert_eq!(tick(&mut b, now + ms(40)), [up, ALL]);
        // The same finger does not press what is there now.
        assert_eq!(b.touch(now + ms(50), &[mute]), []);
        b.touch(now + ms(60), &[]);
        let f8 = on(&b, 8);
        assert_eq!(b.touch(now + ms(70), &[f8])[0], Do::Press(Act::Key(0x77)));
    }
    #[test]
    fn the_users_choice_turns_the_rows_around() {
        let now = Instant::now();
        let mut b = brain(now);
        assert_eq!(b.tick(now, ms(0), true), [ALL]);
        assert!(b.look().functions);
        b.signal(now);
        assert_eq!(b.told_until(now + ms(40)), []);
        assert_eq!(b.tick(now + ms(40), ms(0), true), [ALL]);
        assert!(!b.look().functions);
    }
    #[test]
    fn typing_a_password_never_turns_the_row() {
        let now = Instant::now();
        let mut b = brain(now);
        b.signal(now);
        tick(&mut b, now + ms(40));
        assert_eq!(b.desktop(now + ms(50), true), [ALL]);
        assert!(!b.look().functions);
        for n in 0..9 {
            let at = now + ms(100 + n * 200);
            assert_eq!(b.signal(at), []);
            assert_eq!(tick(&mut b, at + ms(40)), []);
        }
        assert_eq!(b.desktop(now + ms(5000), false), []);
        assert!(!b.look().functions);
        // Keys that come up while Windows changes to the protected desktop.
        b.signal(now + ms(6000));
        assert!(!b.suspects_fn(now + ms(6020)) && b.suspects_fn(now + ms(6031)));
        b.forget_signals();
        assert_eq!(tick(&mut b, now + ms(6040)), []);
        assert!(!b.look().functions);
        // Nor before anyone listens for keys.
        let mut b = Brain::new(now);
        b.signal(now);
        assert_eq!(tick(&mut b, now + ms(40)), []);
    }
    #[test]
    fn the_first_tap_after_a_change_counts() {
        let now = Instant::now();
        // The T1 tells only of fingers that come, move or go. So nothing is told in between.
        let mut b = brain(now);
        b.signal(now);
        assert_eq!(tick(&mut b, now + ms(40)), [ALL]);
        let f8 = on(&b, 8);
        assert_eq!(b.touch(now + ms(200), &[f8])[0], Do::Press(Act::Key(0x77)));
        b.touch(now + ms(300), &[]);
        b.signal(now + ms(400));
        assert_eq!(tick(&mut b, now + ms(440)), [ALL]);
        let mute = on(&b, 8);
        assert_eq!(
            b.touch(now + ms(500), &[mute])[0],
            Do::Press(Act::Key(0xad))
        );
        b.touch(now + ms(600), &[]);
        // A finger that is faster than the new picture.
        b.signal(now + ms(700));
        let todo = b.touch(now + ms(731), &[f8]);
        let press = Do::Press(Act::Key(0x77));
        assert_eq!(todo, [ALL, press, Do::Draw(Some(8))]);
        b.touch(now + ms(800), &[]);

        // Dark, and lit again by the mouse.
        let mut b = brain(now);
        b.tick(now + ms(75_000), ms(75_000), false);
        assert_eq!(b.look().light, Light::Off);
        b.tick(now + ms(80_000), ms(0), false);
        assert_eq!(b.look().light, Light::Full);
        let esc = on(&b, 0);
        let todo = b.touch(now + ms(81_000), &[esc]);
        assert_eq!(todo[0], Do::Press(Act::Key(0x1b)));
    }
    #[test]
    fn a_late_look_judges_by_when_things_happened() {
        let now = Instant::now();
        // The signal and its key waited together while a picture was drawn.
        let mut b = brain(now);
        b.signal(now);
        assert_eq!(b.tick(now + ms(500), ms(0), false), []);
        b.moved(now + ms(1), Moved::Other);
        assert_eq!(tick(&mut b, now + ms(501)), []);
        assert!(!b.look().functions);
        // fn, and a key soon after it.
        b.signal(now + ms(1000));
        b.signal(now + ms(1040));
        b.moved(now + ms(1041), Moved::Changed);
        assert!(b.look().functions);
        tick(&mut b, now + ms(1100));
        assert!(b.look().functions);
    }
    #[test]
    fn it_goes_dark_when_nobody_is_there() {
        let now = Instant::now();
        let mut b = brain(now);
        let at = |s| Duration::from_secs(s);
        assert_eq!(b.tick(now + at(59), at(59), false), []);
        assert_eq!(b.tick(now + at(60), at(60), false), [ALL]);
        assert_eq!(b.look().light, Light::Dim);
        // Someone uses the mouse.
        assert_eq!(b.tick(now + at(61), at(0), false), [ALL]);
        assert_eq!(b.look().light, Light::Full);
        assert_eq!(b.tick(now + at(136), at(75), false), [ALL]);
        assert_eq!(b.look().light, Light::Off);
        assert_eq!(b.tick(now + at(137), at(76), false), []);
        // The first touch only wakes it up.
        let play = on(&b, 6);
        let someone = Do::Press(Act::Present);
        assert_eq!(b.touch(now + at(138), &[play]), [ALL, someone]);
        assert_eq!(b.touch(now + at(138), &[play]), []);
        assert_eq!(b.touch(now + at(138), &[]), []);
        assert!(matches!(b.touch(now + at(139), &[play])[0], Do::Press(_)));
        // A key that is held keeps it on, because the finger is still reported.
        assert_eq!(b.tick(now + at(139), at(77), false), []);
        // A dim bar can be used at once.
        b.touch(now + at(140), &[]);
        b.tick(now + at(201), at(62), false);
        assert_eq!(b.look().light, Light::Dim);
        let todo = b.touch(now + at(202), &[play]);
        assert_eq!(todo[..2], [ALL, someone]);
        assert_eq!(todo[2], Do::Press(Act::Key(0xb3)));
        // fn alone is no key for Windows either. It hears of it now and then.
        let mut c = brain(now);
        c.tick(now + at(5), at(5), false);
        assert_eq!(c.signal(now + at(5)), []);
        c.tick(now + at(50), at(50), false);
        assert_eq!(c.signal(now + at(50)), [ALL, someone]);
        assert_eq!(c.signal(now + at(50)), []);
        b.touch(now + at(203), &[]);
        b.tick(now + at(300), at(90), false);
        assert_eq!(b.signal(now + at(301)), [ALL, someone]);
    }
    #[test]
    fn it_follows_the_screen() {
        let now = Instant::now();
        let mut b = brain(now);
        assert_eq!(b.screen(now, Light::Off), [ALL]);
        assert_eq!(b.look().light, Light::Off);
        // Nothing lights it while the screen is off.
        assert_eq!(b.signal(now), []);
        assert_eq!(b.touch(now, &[on(&b, 1)]), []);
        assert_eq!(b.touch(now, &[]), []);
        assert_eq!(b.screen(now + ms(100), Light::Full), [ALL]);
        assert_eq!(b.look().light, Light::Full);
        assert_eq!(b.screen(now + ms(200), Light::Dim), [ALL]);
        assert_eq!(b.look().light, Light::Dim);
    }
    #[test]
    fn nothing_stays_pressed_when_the_bar_is_lost() {
        let now = Instant::now();
        let mut b = brain(now);
        let esc = on(&b, 0);
        b.touch(now, &[esc]);
        assert_eq!(b.let_go(), [Do::Release(Act::Key(0x1b))]);
        assert_eq!(b.let_go(), []);
        // The finger is still there when the bar is back.
        assert_eq!(b.touch(now, &[esc]), []);
    }
}
