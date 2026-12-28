//! The Touch Bar as the computer sees it in the T1's full mode: a picture to draw, and
//! touches to read. The keys, their look and what they do are the service's business.
//!
//! The message layout was learned from Linux's `appletbdrm` driver (GPL-2.0, by Kerem
//! Karabay), in T1Bridge's version for the T1, and then checked on a real T1. Only the
//! layout was taken from it, no code.
use crate::{
    binding::bar,
    pnp::{Bridge, Result},
    winusb::{Function, Interface},
};
use std::{
    ptr::null_mut,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;

/// Asks for the size and format of the picture, and answers with them.
const DESCRIBE: u32 = 0x4749_4e46;
/// The computer is ready to draw. Then the T1 reports each picture it took.
const READY: u32 = 0x5245_4459;
const CLEAR: u32 = 0x434c_5244;
/// The T1 took a picture.
const TAKEN: u32 = 0x5544_434c;
/// 24 bits for each point, in the order blue, green, red.
const FORMAT: u32 = 0x5247_4241;

const WRITE: u32 = 2000;
const ANSWER: Duration = Duration::from_millis(1000);
/// Nothing more comes.
const QUIET: Duration = Duration::from_millis(60);

/// A message without data: a 16-byte header, the message, eight zero bytes and the size.
fn message(kind: u32) -> [u8; 32] {
    let mut m = [0u8; 32];
    m[0..2].copy_from_slice(&2u16.to_le_bytes());
    m[2..4].copy_from_slice(&0x1512u16.to_le_bytes());
    m[12..16].copy_from_slice(&16u32.to_le_bytes());
    m[16..20].copy_from_slice(&kind.to_le_bytes());
    m[28..32].copy_from_slice(&16u32.to_le_bytes());
    m
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}
/// One part of the picture. The T1 wants columns from left to right, each from the bottom to
/// the top. `points` has one value 0x00RRGGBB each, row by row, `width` points wide.
fn picture(points: &[u32], width: u32, area: Area, stamp: u64) -> Vec<u8> {
    let bytes = (area.w * area.h * 3) as usize;
    let total = (48 + 12 + bytes + 80).next_multiple_of(16);
    let mut p = Vec::with_capacity(total);
    p.extend_from_slice(&2u16.to_le_bytes());
    p.extend_from_slice(&0x12u16.to_le_bytes());
    p.extend_from_slice(&9u32.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    p.extend_from_slice(&((total - 16) as u32).to_le_bytes());
    p.extend_from_slice(&1u16.to_le_bytes());
    p.push(stamp as u8);
    p.resize(48, 0);
    for n in [area.x, area.y, area.w, area.h] {
        p.extend_from_slice(&(n as u16).to_le_bytes());
    }
    p.extend_from_slice(&(bytes as u32).to_le_bytes());
    for x in area.x..area.x + area.w {
        for y in (area.y..area.y + area.h).rev() {
            let c = points[(y * width + x) as usize].to_le_bytes();
            p.extend_from_slice(&c[..3]);
        }
    }
    let foot = p.len();
    p.resize(total, 0);
    let mut put = |at: usize, b: &[u8]| p[foot + at..foot + at + b.len()].copy_from_slice(b);
    put(0x0c, &0xfffeu32.to_le_bytes());
    put(0x1c, &0x0008_0001u32.to_le_bytes());
    put(0x20, &stamp.to_le_bytes());
    put(0x34, &0x0008_0002u32.to_le_bytes());
    put(0x4c, &0xffffu32.to_le_bytes());
    p
}
fn kind(answer: &[u8]) -> Option<u32> {
    let four = answer.get(16..20)?;
    Some(u32::from_le_bytes(four.try_into().ok()?))
}
/// Width and height, if it is the one format that is known here.
fn size(answer: &[u8]) -> Option<(u32, u32)> {
    if answer.len() < 65 || kind(answer) != Some(DESCRIBE) {
        return None;
    }
    let at = |n: usize| u32::from_le_bytes(answer[n..n + 4].try_into().expect("four bytes"));
    let (width, height) = (at(0x20), at(0x24));
    let known = answer[0x28] == 24 && at(0x35) == FORMAT;
    (known && (400..8192).contains(&width) && (16..512).contains(&height))
        .then_some((width, height))
}
/// Is this the T1's answer to the picture with this stamp?
fn took(answer: &[u8], stamp: u64) -> bool {
    kind(answer) == Some(TAKEN) && answer.get(32..40) == Some(&stamp.to_le_bytes()[..])
}

/// Windows wants to restart or change the T1, and refuses to while a program has a part of
/// it open.
static ASKED: AtomicBool = AtomicBool::new(false);
static OPEN: AtomicUsize = AtomicUsize::new(0);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
/// `wake` is called when Windows asks for the Touch Bar. Drop `Display` and `Touches` then.
pub fn on_leave(wake: impl Fn() + Send + Sync + 'static) {
    let _ = WAKE.set(Box::new(wake));
}
/// Windows asked for the Touch Bar, and nobody called `stay` since.
pub fn must_leave() -> bool {
    ASKED.load(Ordering::Acquire)
}
/// Some time after both were dropped: they may be opened again.
pub fn stay() {
    ASKED.store(false, Ordering::Release);
}
unsafe extern "system" fn told(
    _: HCMNOTIFICATION,
    _: *const std::ffi::c_void,
    action: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEQUERYREMOVE {
        ASKED.store(true, Ordering::Release);
        if let Some(wake) = WAKE.get() {
            wake();
        }
        let end = Instant::now() + Duration::from_secs(4);
        while OPEN.load(Ordering::Acquire) > 0 && Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
    }
    0
}
/// One function that is open, and is given up when Windows asks.
struct Part {
    iface: Option<Interface>,
    watch: HCMNOTIFICATION,
}
// SAFETY: Windows' handle for the notification belongs to the process, not to a thread.
unsafe impl Send for Part {}
impl Part {
    fn open(function: Function) -> Result<Self> {
        if must_leave() {
            return Err("Windows is changing the T1".into());
        }
        let iface = Interface::open(&Bridge::find()?, function)?;
        OPEN.fetch_add(1, Ordering::AcqRel);
        let mut this = Self {
            iface: Some(iface),
            watch: null_mut(),
        };
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE,
            ..Default::default()
        };
        filter.u.DeviceHandle.hTarget = this.iface().handle();
        // SAFETY: an open device handle, and a callback without context that lives forever.
        let rc =
            unsafe { CM_Register_Notification(&filter, null_mut(), Some(told), &mut this.watch) };
        if rc != CR_SUCCESS {
            this.watch = null_mut();
            return Err(format!("no word about changes of the T1 (CM {rc})"));
        }
        Ok(this)
    }
    fn iface(&self) -> &Interface {
        self.iface.as_ref().expect("open until it is dropped")
    }
}
impl Drop for Part {
    fn drop(&mut self) {
        // In this order. `told` may be waiting for the first, and the last waits for `told`.
        self.iface = None;
        OPEN.fetch_sub(1, Ordering::AcqRel);
        if !self.watch.is_null() {
            // SAFETY: registered once in `open`, and never from inside the callback.
            unsafe { CM_Unregister_Notification(self.watch) };
        }
    }
}

pub struct Display {
    part: Part,
    start: Instant,
    pub width: u32,
    pub height: u32,
}
impl Display {
    /// Open it, and tell the T1 that this computer draws.
    pub fn open() -> Result<Self> {
        let mut this = Self {
            part: Part::open(Function::Display)?,
            start: Instant::now(),
            width: 0,
            height: 0,
        };
        this.part.iface().reset_pipes()?;
        this.part.iface().drain(512, QUIET);
        this.send(DESCRIBE)?;
        let answer = this.answer(|b| kind(b) == Some(DESCRIBE))?;
        (this.width, this.height) = size(&answer).ok_or("unknown picture format")?;
        this.send(READY)?;
        this.send(CLEAR)?;
        this.part.iface().drain(512, QUIET);
        Ok(this)
    }
    fn send(&self, kind: u32) -> Result<()> {
        let sent = self.part.iface().write(&message(kind), WRITE);
        sent.map_err(|e| format!("send {kind:08x}: {e}"))
    }
    /// Wait for one answer. Late ones to something else are dropped.
    fn answer(&self, wanted: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>> {
        let end = Instant::now() + ANSWER;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut read = self
                .part
                .iface()
                .read(512)
                .map_err(|e| format!("read: {e}"))?;
            match read.wait(left).map_err(|e| format!("answer: {e}"))? {
                Some(b) if wanted(&b) => return Ok(b),
                Some(_) if Instant::now() < end => (),
                _ => return Err("the T1 did not answer".into()),
            }
        }
    }

    /// Draw one part of the picture, and wait until the T1 took it.
    pub fn show(&self, points: &[u32], area: Area) -> Result<()> {
        let inside = area.x + area.w <= self.width && area.y + area.h <= self.height;
        if !inside || points.len() != (self.width * self.height) as usize {
            return Err("wrong picture size".into());
        }
        // Never the eight 0xff bytes of the T1's first answer.
        let stamp = self.start.elapsed().as_nanos() as u64;
        let sent = self
            .part
            .iface()
            .write(&picture(points, self.width, area, stamp), WRITE);
        sent.map_err(|e| format!("send picture: {e}"))?;
        self.answer(|b| took(b, stamp)).map(drop)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finger {
    pub id: u8,
    /// It touches. Otherwise it is only near.
    pub down: bool,
    /// From the left, up to `Finger::RIGHT`.
    pub x: u16,
}
impl Finger {
    pub const RIGHT: u32 = 32768;
}
/// Ten slots of four bytes, and something else after them. The height is always the same.
fn fingers(report: &[u8]) -> Vec<Finger> {
    let (slots, _) = report.as_chunks::<4>();
    slots
        .iter()
        .take(10)
        .filter(|slot| slot[0] & 0x30 != 0)
        .map(|slot| Finger {
            id: slot[0] & 15,
            down: slot[0] & 0x10 != 0,
            x: u16::from_le_bytes([slot[1], slot[2]]).min(32767),
        })
        .collect()
}
pub struct Touches(Part);
impl Touches {
    pub fn open() -> Result<Self> {
        Part::open(Function::Touch).map(Self)
    }
    /// Tell each report, until `stop` says so, or Windows wants the T1.
    pub fn read(&self, stop: impl Fn() -> bool, tell: impl FnMut(Vec<Finger>)) -> Result<()> {
        let end = self.follow(stop, tell);
        if end.is_err() {
            // For the next one who opens it.
            let _ = self.0.iface().reset_pipes();
        }
        end
    }
    fn follow(&self, stop: impl Fn() -> bool, mut tell: impl FnMut(Vec<Finger>)) -> Result<()> {
        let iface = self.0.iface();
        loop {
            let mut read = iface
                .read(iface.packet())
                .map_err(|e| format!("read touches: {e}"))?;
            let report = loop {
                if stop() || must_leave() {
                    return Ok(());
                }
                let some = read.wait(Duration::from_millis(100));
                if let Some(b) = some.map_err(|e| format!("touches: {e}"))? {
                    break b;
                }
            };
            tell(fingers(&report));
        }
    }
}
/// Who has the two parts of the Touch Bar now?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// This program can use them.
    Ours,
    /// Windows gave one to another driver, or to none.
    Other,
    /// The T1 is away or in use, or Windows is still at work on it.
    Unclear,
}
pub fn holder() -> Holder {
    bar::holder()
}
pub fn linked() -> bool {
    holder() == Holder::Ours
}
/// Take them back if Windows gave them to another driver.
pub fn mend() -> Holder {
    bar::mend()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_message_has_its_size_twice() {
        let m = message(DESCRIBE);
        assert_eq!(m[..12], [2, 0, 0x12, 0x15, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(m[12..20], [16, 0, 0, 0, 0x46, 0x4e, 0x49, 0x47]);
        assert_eq!(m[20..], [0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0]);
    }
    #[test]
    fn a_picture_goes_column_by_column_from_the_bottom() {
        // 4 x 3 points. Red is x, blue is y.
        let points: Vec<u32> = (0..12)
            .map(|n| ((n % 4) << 16) | 0x5500 | (n / 4))
            .collect();
        let area = Area {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        };
        let p = picture(&points, 4, area, 0x0102_0304_0506_0708);
        assert_eq!(p.len(), (48 + 12 + 12 + 80usize).next_multiple_of(16));
        let size = u32::from_le_bytes(p[12..16].try_into().unwrap());
        assert_eq!(size as usize, p.len() - 16);
        assert_eq!(p[..8], [2, 0, 0x12, 0, 9, 0, 0, 0]);
        assert_eq!((p[16], p[18]), (1, 8));
        assert_eq!(p[48..60], [1, 0, 1, 0, 2, 0, 2, 0, 12, 0, 0, 0]);
        let columns = [2, 0x55, 1, 1, 0x55, 1, 2, 0x55, 2, 1, 0x55, 2];
        assert_eq!(p[60..72], columns);
        let foot = &p[72..];
        assert_eq!(foot[0x0c..0x10], [0xfe, 0xff, 0, 0]);
        assert_eq!(foot[0x1c..0x28], [1, 0, 8, 0, 8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(foot[0x34..0x38], [2, 0, 8, 0]);
        assert_eq!(foot[0x4c..0x50], [0xff, 0xff, 0, 0]);
    }
    #[test]
    fn only_the_known_format_is_drawn() {
        let mut b = vec![0u8; 65];
        b[16..20].copy_from_slice(&DESCRIBE.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&2170u32.to_le_bytes());
        b[0x24..0x28].copy_from_slice(&60u32.to_le_bytes());
        b[0x28] = 24;
        b[0x35..0x39].copy_from_slice(&FORMAT.to_le_bytes());
        assert_eq!(size(&b), Some((2170, 60)));
        for (at, value) in [(16, 0), (0x22, 9), (0x24, 0), (0x28, 32), (0x35, 0)] {
            let mut bad = b.clone();
            bad[at] = value;
            assert_eq!(size(&bad), None, "{at:x}");
        }
        assert_eq!(size(&b[..64]), None);
        assert_eq!(size(&[]), None);
    }
    #[test]
    fn only_the_answer_to_this_picture_counts() {
        let answer = |stamp: u64| {
            let mut b = vec![0u8; 40];
            b[16..20].copy_from_slice(&TAKEN.to_le_bytes());
            b[32..].copy_from_slice(&stamp.to_le_bytes());
            b
        };
        assert!(took(&answer(7), 7));
        // An older picture, and the first answer after `READY`.
        assert!(!took(&answer(6), 7) && !took(&answer(u64::MAX), 7));
        assert!(!took(&answer(7)[..36], 7));
        assert!(!took(&message(TAKEN), 0));
    }
    #[test]
    fn fingers_are_read_from_their_slots() {
        // As a real T1 sent it: 40 bytes of slots, and 12 more.
        let mut b = vec![0u8; 52];
        b[..4].copy_from_slice(&[0x31, 0xff, 0x7f, 0x3f]);
        b[4..8].copy_from_slice(&[0x02, 1, 0, 0x3f]);
        b[8..12].copy_from_slice(&[0x23, 0, 0x10, 0x3f]);
        b[40..].fill(0xff);
        let want = [
            Finger {
                id: 1,
                down: true,
                x: 32767,
            },
            Finger {
                id: 3,
                down: false,
                x: 0x1000,
            },
        ];
        assert_eq!(fingers(&b), want);
        assert_eq!(fingers(&[]), []);
        assert_eq!(fingers(&b[..3]), []);
    }
}
