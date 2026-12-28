//! The Touch Bar while the T1 stays in full mode: this program draws the keys and does what
//! they say. It runs as a helper of the service, in the session that is on the screen, because
//! a service itself cannot press keys there. `keeper` starts and ends it.
mod input;
pub mod keeper;
mod keys;
mod lamp;
mod paint;

use crate::{account, sys};
use input::Hands;
use keys::{Act, Brain, Do, Light, Look, Moved};
use lamp::Lamp;
use paint::Canvas;
use std::{
    io::{self, BufRead, Write},
    process,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use t1_windows::{
    home::{self, Home},
    touchbar::{self, Area, Display, Finger, Holder, Touches},
    vault,
};
use windows_sys::Win32::{
    Foundation::ERROR_SUCCESS,
    System::Registry::{HKEY_USERS, RRF_RT_REG_DWORD, RegGetValueW},
};

/// What `T1WinBridgeService.exe` is started with to be this helper.
pub const WORD: &str = "bar";
/// How it ended.
const DONE: u8 = 0;
const FAILED: u8 = 1;
/// Windows has another driver for the Touch Bar now.
const UNLINKED: u8 = 3;

enum Event {
    /// Worth a line in the log.
    Said(String),
    Signal(Instant),
    Moved(Instant, Moved),
    /// The number tells connections to the Touch Bar apart.
    Touch(u32, Instant, Vec<Finger>),
    /// The touches cannot be read any more.
    Lost(u32, String),
    /// The keyboard belongs to another desktop now, and whether that is a protected one.
    Desktop(Instant, bool),
    Screen(Light),
    Asleep,
    Awake,
    /// Windows wants the Touch Bar back for a moment.
    Leave,
    Stop,
}
impl Event {
    /// Everything that happened before this was told already.
    fn time(&self) -> Option<Instant> {
        match self {
            Self::Signal(at) | Self::Moved(at, _) | Self::Touch(_, at, _) => Some(*at),
            _ => None,
        }
    }
}

fn say(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// A setting that Boot Camp's own program keeps for the user who is signed in.
fn boot_camp(name: &str) -> Option<u32> {
    let sid = account::session_user(sys::session()?)?;
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let place = format!(r"{sid}\Software\Apple Inc.\Apple Keyboard Support");
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: terminated names, and a four-byte output that accepts only a DWORD.
    let rc = unsafe {
        RegGetValueW(
            HKEY_USERS,
            wide(&place).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (rc == ERROR_SUCCESS).then_some(value)
}
/// Does this user want F1 to F12 without fn?
fn functions_first() -> bool {
    boot_camp("OSXFnBehavior") == Some(0)
}

/// Both parts of the Touch Bar, open.
struct Bar {
    /// Taken away only in `drop`.
    display: Option<Display>,
    canvas: Canvas,
    shown: Option<Look>,
    over: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
}
impl Bar {
    fn open(tx: &Sender<Event>, number: u32) -> Result<Self, String> {
        let display = Display::open()?;
        let canvas = Canvas::new(display.width, display.height)
            .ok_or("Windows' fonts for the keys are missing")?;
        let over = Arc::new(AtomicBool::new(false));
        let mut this = Self {
            display: Some(display),
            canvas,
            shown: None,
            over: over.clone(),
            reader: None,
        };
        let touches = Touches::open()?;
        let tx = tx.clone();
        let read = move || {
            let stop = || over.load(Ordering::Acquire);
            let end = touches.read(stop, |fingers| {
                let _ = tx.send(Event::Touch(number, Instant::now(), fingers));
            });
            // Before anyone hears of it, because Windows may be waiting for this.
            drop(touches);
            if let Err(why) = end {
                let _ = tx.send(Event::Lost(number, why));
            }
        };
        let thread = thread::Builder::new().name("Touches".into());
        this.reader = Some(thread.spawn(read).map_err(|e| e.to_string())?);
        Ok(this)
    }
    fn draw(&mut self, brain: &Brain, only: Option<usize>) -> Result<(), String> {
        let (look, keys) = (brain.look(), brain.keys());
        let display = self.display.as_ref().ok_or("closed")?;
        let all = Area {
            x: 0,
            y: 0,
            w: display.width,
            h: display.height,
        };
        // One key alone only if nothing but keys that are held can have changed.
        let same = |old: Look| Look { held: None, ..old } == Look { held: None, ..look };
        let area = only
            .filter(|_| self.shown.is_some_and(same))
            .and_then(|key| keys.get(key))
            .map_or(all, |key| key.area);
        self.canvas.draw(&keys, look.held, look.light);
        self.shown = None;
        display.show(self.canvas.points(), area)?;
        self.shown = Some(look);
        Ok(())
    }
}
impl Drop for Bar {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
        // The display first: while Windows waits for both, neither may wait for the other.
        self.display = None;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// When to try again, and what to do if it does not get better.
struct Patience {
    /// Tries since the bar last worked for a while.
    tries: u32,
    next: Instant,
    opened: Instant,
    /// The last word in the log was that the bar is on.
    told_on: bool,
    /// That more trouble is not written was said.
    silent: bool,
}
impl Patience {
    const PAUSE: Duration = Duration::from_millis(1500);
    /// After this many tries, about ten seconds, look at the drivers.
    const ENOUGH: u32 = 7;
    /// A bar that worked this long was fine.
    const FINE: Duration = Duration::from_secs(10);
    fn new(now: Instant) -> Self {
        Self {
            tries: 0,
            next: now,
            opened: now,
            told_on: false,
            silent: false,
        }
    }
    fn failed(&mut self, now: Instant) {
        self.tries += 1;
        self.next = now + Self::PAUSE;
    }
    fn lost(&mut self, now: Instant) {
        if now.saturating_duration_since(self.opened) >= Self::FINE {
            self.tries = 0;
        }
        self.failed(now);
    }
    /// Windows wanted it back for a moment.
    fn left(&mut self, now: Instant) {
        self.tries = 0;
        self.next = now + Self::PAUSE;
    }
    fn enough(&self) -> bool {
        self.tries > 0 && self.tries.is_multiple_of(Self::ENOUGH)
    }
    /// The same trouble again and again would fill the log. So this is for the log, or nothing.
    fn trouble(&mut self, why: &str) -> Option<String> {
        let line = if self.tries < 3 {
            format!("The Touch Bar was lost: {why}.")
        } else if !std::mem::replace(&mut self.silent, true) {
            format!("The Touch Bar was lost again: {why}. More of this is not written.")
        } else {
            return None;
        };
        self.told_on = false;
        Some(line)
    }
    fn no_answer(&mut self, why: &str) -> Option<String> {
        (self.tries == Self::ENOUGH).then(|| {
            self.told_on = false;
            format!("The Touch Bar does not answer: {why}.")
        })
    }
    /// It is open. After a lot of trouble that means little, until it lasts.
    fn is_on(&mut self, now: Instant) -> bool {
        let lasts = now.saturating_duration_since(self.opened) >= Self::FINE;
        let news = !self.told_on && (self.tries < 3 || lasts);
        if news {
            (self.told_on, self.silent) = (true, false);
        }
        news
    }
}
/// Is this touch for the brain? Not from a connection that is closed, because nobody would
/// tell when that finger goes. But that all are gone is always good to know.
fn counts(open: bool, fingers: &[Finger]) -> bool {
    open || fingers.iter().all(|f| !f.down)
}
/// What to draw for this list, one after the other. The whole picture has every key in it.
fn pictures(todo: &[Do]) -> Vec<Option<usize>> {
    let some = todo.iter().filter_map(|one| match one {
        Do::Draw(only) => Some(*only),
        _ => None,
    });
    let all: Vec<_> = some.collect();
    if all.contains(&None) { vec![None] } else { all }
}
struct Helper {
    tx: Sender<Event>,
    rx: Receiver<Event>,
    hands: Hands,
    lamp: Lamp,
    /// The Mac's own screen is on.
    lit: bool,
    brain: Brain,
    bar: Option<Bar>,
    /// Which connection this is.
    number: u32,
    patience: Patience,
    /// Draw everything again then, and set the keyboard's light. What wakes up can still miss
    /// the first order.
    again: Vec<Instant>,
    /// Keep the last few reasons out of the log if they are the same.
    said: String,
    functions_first: bool,
    asked: Option<Instant>,
}
impl Helper {
    fn new() -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let stop = tx.clone();
        thread::Builder::new()
            .name("Service".into())
            .spawn(move || {
                // The service only ever closes this, also when it ends by accident.
                for line in io::stdin().lock().lines() {
                    if line.is_err() {
                        break;
                    }
                }
                let _ = stop.send(Event::Stop);
                thread::sleep(Duration::from_secs(2));
                process::exit(DONE.into());
            })?;
        let leave = tx.clone();
        touchbar::on_leave(move || {
            let _ = leave.send(Event::Leave);
        });
        input::watch_power(&tx)?;
        let now = Instant::now();
        let mut this = Self {
            hands: Hands::start(&tx)?,
            lamp: Lamp::start(&tx)?,
            lit: true,
            tx,
            rx,
            brain: Brain::new(now),
            bar: None,
            number: 0,
            patience: Patience::new(now),
            again: Vec::new(),
            said: String::new(),
            functions_first: false,
            asked: None,
        };
        this.refresh(now);
        Ok(this)
    }
    fn tell(&mut self, line: String) {
        if line != self.said {
            say(&line);
            self.said = line;
        }
    }
    /// Close the Touch Bar for now. Nothing stays pressed.
    fn lose(&mut self, why: Option<String>) {
        let todo = self.brain.let_go();
        self.bar = None;
        self.act(todo);
        let now = Instant::now();
        let Some(why) = why else {
            self.patience.left(now);
            return;
        };
        self.patience.lost(now);
        if let Some(line) = self.patience.trouble(&why) {
            self.tell(line);
        }
    }
    /// The keys first, in this order. Drawing takes longer, and if it does not work, `lose`
    /// lets go of what was pressed here.
    fn act(&mut self, todo: Vec<Do>) {
        for one in &todo {
            match one {
                Do::Press(act) => {
                    if let Act::KeysDown | Act::KeysUp = act {
                        self.lamp.key(*act == Act::KeysUp);
                    }
                    self.hands.move_key(*act, true);
                }
                Do::Release(act) => self.hands.move_key(*act, false),
                Do::Draw(_) => (),
            }
        }
        for only in pictures(&todo) {
            if let Some(bar) = self.bar.as_mut()
                && let Err(why) = bar.draw(&self.brain, only)
            {
                self.lose(Some(why));
            }
        }
    }
    /// `Some` ends this program.
    fn connect(&mut self) -> Option<u8> {
        if home::read() != Some(Home::Full) {
            return Some(DONE);
        }
        if self.patience.enough() && touchbar::holder() == Holder::Other {
            return Some(UNLINKED);
        }
        touchbar::stay();
        self.number += 1;
        let opened = Bar::open(&self.tx, self.number);
        let now = Instant::now();
        match opened {
            Ok(bar) => {
                self.patience.opened = now;
                self.brain.resize(bar.canvas.width, bar.canvas.height);
                self.bar = Some(bar);
                self.act(vec![Do::Draw(None)]);
            }
            Err(why) => {
                self.patience.failed(now);
                if let Some(line) = self.patience.no_answer(&why) {
                    self.tell(line);
                }
            }
        }
        None
    }
    /// The keys may go to a protected desktop already, where nothing is told about them.
    /// Then a signal alone means nothing.
    fn check_signals(&mut self, now: Instant) {
        if self.brain.suspects_fn(now) && input::protected() {
            self.brain.forget_signals();
        }
    }
    fn refresh(&mut self, now: Instant) {
        self.again = [0, 400, 1500, 4000]
            .map(|ms| now + Duration::from_millis(ms))
            .to_vec();
    }
    fn handle(&mut self, event: Event) -> Vec<Do> {
        let now = Instant::now();
        match event {
            Event::Said(line) => self.tell(line),
            Event::Signal(at) => return self.brain.signal(at),
            Event::Moved(at, key) => return self.brain.moved(at, key),
            Event::Touch(number, at, fingers)
                if number == self.number && counts(self.bar.is_some(), &fingers) =>
            {
                return self.brain.touch(at, &fingers);
            }
            Event::Touch(..) => (),
            Event::Lost(number, why) if number == self.number => self.lose(Some(why)),
            Event::Lost(..) => (),
            Event::Desktop(at, secure) => {
                self.asked = None;
                return self.brain.desktop(at, secure);
            }
            Event::Screen(light) => {
                self.lit = light != Light::Off;
                if self.lit {
                    self.refresh(now);
                } else {
                    self.lamp.screen(false);
                }
                return self.brain.screen(now, light);
            }
            Event::Asleep => {
                self.lamp.asleep();
                return self.brain.rest();
            }
            Event::Awake => {
                self.lamp.awake();
                self.refresh(now);
                return self.brain.rest();
            }
            Event::Leave => self.lose(None),
            Event::Stop => (),
        }
        Vec::new()
    }
    fn tick(&mut self, now: Instant) {
        // The user can change it at any time.
        if self
            .asked
            .is_none_or(|at| now > at + Duration::from_secs(5))
        {
            self.asked = Some(now);
            self.functions_first = functions_first();
        }
        let todo = self.brain.tick(now, input::idle(), self.functions_first);
        self.act(todo);
        let due = self.again.iter().filter(|at| now >= **at).count();
        if due > 0 {
            self.again.drain(..due);
            self.act(vec![Do::Draw(None)]);
            self.lamp.screen(self.lit);
        }
        if let Some(bar) = self.bar.as_ref()
            && self.patience.is_on(now)
        {
            let (width, height) = (bar.canvas.width, bar.canvas.height);
            self.tell(format!("The Touch Bar is on, {width} x {height}."));
        }
    }
    fn run(&mut self) -> u8 {
        let end = self.work();
        // Keys that nobody answers any more should not be seen.
        let todo = self.brain.screen(Instant::now(), Light::Off);
        self.act(todo);
        self.lose(None);
        self.lamp.end();
        // For the threads that do this and let go of a pressed key.
        thread::sleep(Duration::from_millis(300));
        end
    }
    fn work(&mut self) -> u8 {
        loop {
            let now = Instant::now();
            if self.bar.is_none()
                && now >= self.patience.next
                && let Some(end) = self.connect()
            {
                return end;
            }
            match self.rx.recv_timeout(self.brain.patience()) {
                Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return DONE,
                Ok(event) => {
                    let time = event.time();
                    if let Some(at) = time {
                        self.check_signals(at);
                    }
                    let mut todo = self.handle(event);
                    if let Some(at) = time {
                        todo.extend(self.brain.told_until(at));
                    }
                    self.act(todo);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    self.check_signals(now);
                    let todo = self.brain.told_until(now);
                    self.act(todo);
                }
            }
            self.tick(Instant::now());
        }
    }
}
/// The whole life of the helper. The service starts it as SYSTEM, and nobody else can.
pub fn run() -> u8 {
    if vault::require_local_system().is_err() {
        return FAILED;
    }
    match Helper::new() {
        Ok(mut helper) => helper.run(),
        Err(why) => {
            say(&format!("The Touch Bar helper could not start: {why}."));
            FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_drivers_are_looked_at_now_and_then() {
        let now = Instant::now();
        let mut p = Patience::new(now);
        assert!(!p.enough());
        let mut looks = Vec::new();
        for n in 1..=20 {
            // It opens each time, and is lost again at once.
            p.opened = now;
            p.lost(now + Patience::PAUSE);
            if p.enough() {
                looks.push(n);
            }
        }
        assert_eq!(looks, [7, 14]);
        assert!(p.tries == 20 && p.next == now + Patience::PAUSE * 2);
        // It worked for a while.
        p.lost(now + Patience::FINE);
        assert_eq!(p.tries, 1);
        p.left(now);
        assert_eq!(p.tries, 0);
    }
    #[test]
    fn the_last_line_in_the_log_is_true() {
        let now = Instant::now();
        // It opens each time, and is lost again at once.
        let mut p = Patience::new(now);
        let mut lines = Vec::new();
        for _ in 0..20 {
            p.opened = now;
            if p.is_on(now) {
                lines.push("on".to_owned());
            }
            p.lost(now);
            lines.extend(p.trouble("gone"));
        }
        assert_eq!(lines.len(), 6);
        assert!(lines[5].ends_with("More of this is not written."));
        // At last it works.
        p.opened = now;
        assert!(!p.is_on(now));
        assert!(p.is_on(now + Patience::FINE));
        assert!(!p.is_on(now + Patience::FINE * 2));
        // The T1 needs some time when the Mac starts.
        let mut p = Patience::new(now);
        let told: Vec<_> = (1..=9)
            .filter(|_| {
                p.failed(now);
                p.no_answer("missing").is_some()
            })
            .collect();
        assert_eq!(told, [7]);
        assert!(!p.is_on(now) && p.is_on(now + Patience::FINE));
        // Windows wanted it back for a moment. That is no news.
        p.left(now);
        p.opened = now;
        assert!(!p.is_on(now));
        // But then it takes some time, opens, and does not last.
        p.left(now);
        (0..3).for_each(|_| p.failed(now));
        p.opened = now;
        p.lost(now);
        assert!(!p.told_on || p.trouble("gone").is_some());
        assert!(!p.told_on && !p.is_on(now));
        p.lost(now);
        assert_eq!(p.trouble("gone"), None);
    }
    #[test]
    fn a_closed_bar_still_tells_that_the_fingers_are_gone() {
        let finger = |down| Finger {
            id: 1,
            down,
            x: 100,
        };
        assert!(counts(true, &[finger(true)]) && counts(true, &[]));
        assert!(!counts(false, &[finger(true)]));
        assert!(counts(false, &[]) && counts(false, &[finger(false)]));
    }
    #[test]
    fn a_whole_picture_is_drawn_once() {
        let press = Do::Press(keys::Act::ScreenUp);
        let one = |key| Do::Draw(Some(key));
        assert_eq!(pictures(&[Do::Draw(None), press, one(3)]), [None]);
        assert_eq!(pictures(&[one(1), press, one(3)]), [Some(1), Some(3)]);
        assert_eq!(pictures(&[press]), []);
    }
}
