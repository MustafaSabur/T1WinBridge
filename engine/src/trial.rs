//! Explicit, elevated use of the T1's full mode. No path, VID, PID, USB port, device
//! instance, registry value, endpoint or command can be selected by the user.
//!
//! From Boot Camp mode each use switches there and back. Where the T1 stays in full mode,
//! see `home`, there is nothing to switch, unless the last use did not end well.
use crate::{
    binding::{access, bar},
    biometric::serve::{self, Port},
    bootcamp::{self, Aside},
    cycle::{self, FULL, Target, UNKNOWN},
    device_key::Key,
    factory::FactoryData,
    home::{self, Home},
    hub::Map,
    pause::{self, Control, Dps},
    pnp::{self, Bridge, Child, Result},
    recovery::{self, Keeper, Pending, note},
    registry,
    sensor::{self, Stage},
    winusb::FUNCTIONS,
};
use std::{
    ffi::OsString,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{
            SystemInformation::GetSystemDirectoryW,
            Threading::{CREATE_NO_WINDOW, CreateMutexW, GetCurrentProcess, OpenProcessToken},
        },
    },
    core::w,
};

const HEADER: u32 = 0x5000_0000;
const ABORT: u32 = 0x4000_0000;
const POLL: Duration = Duration::from_millis(300);

pub(crate) fn elevated() -> bool {
    let mut raw = null_mut();
    // SAFETY: token is returned through a writable pointer, query rights only.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 || raw.is_null()
    {
        return false;
    }
    // SAFETY: OpenProcessToken returned a new owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut info = TOKEN_ELEVATION::default();
    let mut length = 0;
    let size = std::mem::size_of_val(&info) as u32;
    // SAFETY: output size is exactly that of TOKEN_ELEVATION.
    let rc = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&mut info as *mut TOKEN_ELEVATION).cast(),
            size,
            &mut length,
        )
    };
    rc != 0 && length == size && info.TokenIsElevated != 0
}
/// Held by whichever program is using the T1. The T1Windows app uses it too.
pub fn exclusive() -> Option<OwnedHandle> {
    // SAFETY: a named, non-inheritable lifetime marker. No mutex ownership is requested.
    let handle = unsafe { CreateMutexW(null(), 0, w!("Global\\T1Windows-TemporaryUSB-05AC-8600")) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: check the return side channel before another Win32 call.
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // SAFETY: CreateMutexW returned a new owned handle.
    let marker = unsafe { OwnedHandle::from_raw_handle(handle) };
    (!exists).then_some(marker)
}
fn system_utility() -> Option<PathBuf> {
    let mut path = [0u16; 512];
    // SAFETY: the length is provided in UTF-16 code units.
    let n = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if n == 0 || n >= path.len() {
        return None;
    }
    let directory = PathBuf::from(OsString::from_wide(&path[..n]));
    let file = directory.join("pnputil.exe");
    (file.is_absolute() && file.is_file()).then_some(file)
}

pub(crate) fn current(original: &Bridge) -> Result<Bridge> {
    let now = Bridge::find()?;
    if now.id != original.id || now.hub != original.hub || now.port != original.port {
        return Err("USB path changed".into());
    }
    Ok(now)
}
/// Preserve the failed check even if Windows has settled by the time someone
/// runs diagnose. Only fixed codes leave this process, never device properties.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IdleFault {
    Path = 1,
    Layout = 2,
    Mode = 3,
    ReadInterfaces = 4,
    BootInterfaces = 5,
    Camera = 6,
    Touch = 7,
    Light = 8,
    Sensor = 9,
    ReadSetting = 10,
    Setting = 11,
}

impl IdleFault {
    fn status(self) -> u32 {
        // Keep the 0x40 abort class, the idle check (5) and a zero sensor step.
        ABORT | (self as u32) << 16 | 5
    }
}

/// Used by both the enrollment window and the saved driver change report.
pub fn idle_reason(status: u32) -> Option<&'static str> {
    use IdleFault::*;
    [
        (Path, "The T1's USB path changed or became unavailable."),
        (Layout, "The T1's USB layout could not be verified."),
        (Mode, "The T1 is in an unexpected USB mode."),
        (
            ReadInterfaces,
            "Windows could not list the T1's interfaces.",
        ),
        (
            BootInterfaces,
            "The T1 has unexpected Boot Camp interfaces.",
        ),
        (
            Camera,
            "The T1 camera interface (MI_00) is missing or has a driver problem.",
        ),
        (
            Touch,
            "The Touch Bar interface (MI_02) is missing or has a driver problem.",
        ),
        (
            Light,
            "The light sensor interface (MI_03) is missing or has a driver problem.",
        ),
        (Sensor, "A T1 interface needed for Touch ID is missing."),
        (ReadSetting, "Windows could not read the T1's USB setting."),
        (
            Setting,
            "The T1's USB setting differs from the expected mode.",
        ),
    ]
    .into_iter()
    .find_map(|(fault, words)| (status == fault.status()).then_some(words))
}

fn check_current(home: Home, original: &Bridge) -> std::result::Result<(), IdleFault> {
    let t1 = current(original).map_err(|_| IdleFault::Path)?;
    check_idle(home, &t1)
}
/// Is the T1 as it belongs while nobody uses the sensor?
pub(crate) fn at_home(home: Home, t1: &Bridge) -> bool {
    check_idle(home, t1).is_ok()
}
fn check_idle(home: Home, t1: &Bridge) -> std::result::Result<(), IdleFault> {
    let map = Map::read(t1).map_err(|_| IdleFault::Layout)?;
    if map.active != home.mode() {
        return Err(IdleFault::Mode);
    }
    let children = t1.children().map_err(|_| IdleFault::ReadInterfaces)?;
    check_interfaces(home, &children)?;
    let selection = Key::hardware(t1.node, false)
        .and_then(|key| key.selection())
        .map_err(|_| IdleFault::ReadSetting)?;
    if !home.fits(selection) {
        return Err(IdleFault::Setting);
    }
    Ok(())
}
fn check_interfaces(home: Home, children: &[Child]) -> std::result::Result<(), IdleFault> {
    use pnp::BootProblem::MissingOrWrong;
    match home {
        Home::BootCamp => match pnp::boot_problem(children) {
            None => Ok(()),
            Some(MissingOrWrong(0)) => Err(IdleFault::Camera),
            Some(MissingOrWrong(2)) => Err(IdleFault::Touch),
            Some(MissingOrWrong(3)) => Err(IdleFault::Light),
            Some(_) => Err(IdleFault::BootInterfaces),
        },
        Home::Full if !sensor_there(children) => Err(IdleFault::Sensor),
        Home::Full => Ok(()),
    }
}
pub(crate) fn children_ok(home: Home, children: &[Child]) -> bool {
    check_interfaces(home, children).is_ok()
}
/// Whether their drivers are right is asked later, see `binding::linked`. The Touch Bar's are
/// put right on their own, see `bar::mend`.
fn sensor_there(children: &[Child]) -> bool {
    FUNCTIONS
        .into_iter()
        .all(|f| children.iter().any(|c| c.number == f as u8))
}

fn code(children: &[Child], mi: u8, expected: &str) -> u32 {
    let Some(c) = children.iter().find(|c| c.number == mi) else {
        return 127;
    };
    c.error.min(126)
        | if c.service.eq_ignore_ascii_case(expected) {
            128
        } else {
            0
        }
}
fn sample(original: &Bridge, factory: Option<FactoryData>, tx: mpsc::Sender<u32>) {
    let start = Instant::now();
    let mut observed = None;
    while start.elapsed() < Duration::from_secs(10) {
        let surface = (|| -> Result<_> {
            let current = current(original)?;
            if Map::read(&current)?.active != 2 {
                return Err("inactive".into());
            }
            let children = current.children()?;
            let ncm = code(&children, 4, "UsbNcm");
            let sep = code(&children, 7, "WinUSB");
            Ok((ncm, sep))
        })();
        if let Ok((ncm, sep)) = surface {
            let state = FULL | ncm | (sep << 8);
            if observed != Some(state) {
                if tx.send(state | ((Stage::NoLink as u32) << 16)).is_err() {
                    return;
                }
                observed = Some(state);
            }
            if ncm == 128 {
                if let Some(data) = factory.as_ref() {
                    let stage = sensor::check(data);
                    if stage != Stage::NoLink && stage != Stage::Inactive {
                        let _ = tx.send(state | ((stage as u32) << 16));
                        return;
                    }
                }
            } else if start.elapsed() >= Duration::from_secs(6)
                && ncm != 127
                && sep != 127
                && ncm != 0
            {
                // Both children have completed enumeration but the network driver is unavailable.
                return;
            }
        }
        thread::sleep(POLL);
    }
}
/// A single, exact instance ID. Never /reboot, /remove-device,
/// /disable-device, a class or a wildcard. No shell is involved.
pub(crate) fn restart_device(id: &str) -> bool {
    let Some(utility) = system_utility() else {
        return false;
    };
    bootcamp::step_aside();
    let mut command = Command::new(&utility);
    command
        .args(["/restart-device", id])
        .current_dir(utility.parent().expect("absolute system path"))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    // Stop only this utility process, then leave cleanup to the guard.
    let _ = child.kill();
    false
}

/// The last use in the standing full mode did not end well. Then the next one starts with a
/// switch, like every use from Boot Camp mode, because that clears more in the T1. For other
/// programs, and in case this one is killed, the same is in the registry.
static DOUBT: AtomicBool = AtomicBool::new(false);
/// The last use needed no switch.
static UNSWITCHED: AtomicBool = AtomicBool::new(false);
/// The sensor did not answer in the standing full mode, for example because the Mac was asleep.
/// Is it worth trying the same once more, now with a switch?
pub fn try_with_a_switch(status: u32) -> bool {
    hardware(status) == Hardware::Returned
        && DOUBT.load(Ordering::Acquire)
        && UNSWITCHED.load(Ordering::Acquire)
}
struct Trial {
    /// Where the T1 belongs once this is done.
    home: Home,
    /// It is in full mode already, and the first switch is not needed.
    there: bool,
    /// The Touch Bar's functions may have our links. Then the record stays until they have
    /// their own drivers again.
    bar: bool,
    /// The USB setting is gone, also on the disk.
    cleared: bool,
    /// Whether they have was looked at already.
    looked: bool,
    progress: Option<std::sync::Arc<crate::biometric::Progress>>,
    port: Option<Port>,
    /// Where each change is recorded, so a crash can be undone. The diagnostics
    /// service is paused in every case. The service leaves it paused, see
    /// `recovery::resume_diagnostics`. Anything else starts it after each switch.
    keeper: Keeper,
    entered: bool,
    action: Action,
    original: Bridge,
    key: Key,
    factory: Option<FactoryData>,
}
impl Trial {
    fn note(&self, change: impl FnOnce(&mut Pending)) -> bool {
        note(self.keeper, change)
    }
    fn mark(&self, what: &'static str) {
        if let Some(progress) = self.progress.as_ref() {
            progress.mark(what);
        }
    }
    /// The T1 belongs in Boot Camp mode again. `clear` and the switch come next.
    fn leave(&mut self) -> bool {
        // If only a part of this happens, the record is enough to put it right.
        if !self.note(|p| p.selector = true) || !home::write(Home::BootCamp) {
            return false;
        }
        self.home = Home::BootCamp;
        // The service sees that, and stops drawing.
        bar::wait_until_free(&self.original);
        true
    }
    /// With the sensor's links in place: stay in full mode from now on, so that the service
    /// can draw the Touch Bar. If that does not work, the T1 goes back after each use, and
    /// the Touch Bar stays dark until the Mac was shut down.
    fn stay(&mut self) {
        self.bar = true;
        let settled = self.home == Home::Full;
        let done = if settled {
            bar::bind(&self.original)
        } else {
            self.take_over()
        };
        let Err(why) = done else {
            return;
        };
        access::note(&format!("No Touch Bar: {why}."));
        if !settled {
            self.note(|p| p.selector = true);
            home::write(Home::BootCamp);
            self.home = Home::BootCamp;
            self.clear();
            bar::hand_back(&self.original);
        }
    }
    /// In Boot Camp mode again, after `leave`, or when `stay` did not work. If a driver is not
    /// back, the record says so, and the next start tries again.
    fn bar_back(&mut self) {
        if !self.bar || self.home != Home::BootCamp || std::mem::replace(&mut self.looked, true) {
            return;
        }
        // The drivers have to be on the disk before the record goes, as in `clear`.
        if bar::come_back(&self.original) && self.cleared && self.key.flush() {
            self.note(|p| p.selector = false);
        }
    }
    /// Written down before the first change, until all of it is on the disk.
    fn take_over(&mut self) -> Result<()> {
        if !self.note(|p| p.selector = true) {
            return Err("it could not be written down".into());
        }
        bar::bind(&self.original)?;
        if !home::write(Home::Full) {
            return Err("the new mode could not be saved".into());
        }
        self.home = Home::Full;
        self.key.request_full()?;
        if !self.key.flush() {
            return Err("the USB setting is not on the disk".into());
        }
        // If this does not work, the next start finds everything as it belongs.
        self.note(|p| p.selector = false);
        Ok(())
    }
}
impl Target for Trial {
    fn select(&mut self) -> bool {
        if check_current(self.home, &self.original).is_err() {
            return false;
        }
        if self.home == Home::Full {
            return self.action != Action::Undo || self.leave();
        }
        if !self.note(|p| p.selector = true) {
            return false;
        }
        let selected = self.key.request_full().is_ok();
        if !selected && self.key.clean() == Ok(true) {
            self.note(|p| p.selector = false);
        }
        self.mark("select");
        selected
    }
    fn clear(&mut self) -> bool {
        if self.home == Home::Full {
            return true;
        }
        let cleared = self.key.restore().is_ok();
        // The selector and its record are in different files of Windows' registry. After a
        // power loss the selector must not be back without its record. The other way round
        // does no harm: the next start finds a clean selector and clears the record.
        self.cleared = cleared && self.key.flush();
        if self.cleared && !self.bar {
            self.note(|p| p.selector = false);
        }
        cleared
    }
    fn restart(&mut self) -> bool {
        let first = !self.entered;
        self.entered = true;
        if first && self.there {
            return true;
        }
        let dps = Dps::open();
        let dps = dps.as_ref().map(|d| d as &dyn Control);
        let switch = || {
            self.mark("pause");
            // A try that Windows refuses would block the T1 until the Mac restarts. On the way
            // back there is nothing to lose.
            let restarted = (bootcamp::step_aside() || !first) && restart_device(&self.original.id);
            self.mark("switch");
            restarted
        };
        let record = |on| self.note(|p| p.diagnostics = on);
        let result = if self.keeper == Keeper::Vault {
            let held = pause::hold(dps, first, &record, switch);
            if held.owed {
                recovery::paused();
            }
            held.result
        } else {
            pause::around(dps, first, &record, switch).result
        };
        let restarted = result == Some(true);
        // The first one goes to full mode, whatever comes next.
        if restarted && !first {
            self.bar_back();
        }
        restarted
    }
    fn original(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut once = false;
        while Instant::now() < deadline {
            let ok = check_current(self.home, &self.original).is_ok();
            if once && ok {
                self.bar_back();
                self.mark("confirm");
                return true;
            }
            once = ok;
            if !ok
                && current(&self.original)
                    .and_then(|b| Map::read(&b))
                    .is_ok_and(|m| m.active != self.home.mode())
            {
                return false;
            }
            thread::sleep(POLL);
        }
        false
    }
    fn observe(&mut self) -> u32 {
        if let Some(progress) = self.progress.as_ref() {
            use crate::biometric::{self, Step};
            let Some(factory) = self.factory.take() else {
                return progress.code(Step::Calibration);
            };
            let Some(active) = access::bound(&self.original) else {
                return progress.code(Step::Usb);
            };
            progress.mark("drivers");
            let (tx, rx) = mpsc::sync_channel(1);
            let state = progress.clone();
            let port = self.port.take();
            let spawned = thread::Builder::new()
                .name("T1 biometric workflow".into())
                .stack_size(8 * 1024 * 1024)
                .spawn(move || {
                    let result = biometric::run(active, factory, &state, port);
                    let _ = tx.send(result);
                });
            let result = if spawned.is_ok() {
                match rx.recv_timeout(Duration::from_secs(470)) {
                    Ok(r) => r,
                    Err(mpsc::RecvTimeoutError::Disconnected) => Step::Internal,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        progress.cancel.store(true, Ordering::Release);
                        // It may still be at work, so this is no clean end.
                        rx.recv_timeout(Duration::from_secs(45))
                            .unwrap_or(Step::Internal)
                    }
                }
            } else {
                Step::Internal
            };
            progress.mark("close");
            progress.update(Step::Restoring);
            return FULL | crate::direct::BOUND | crate::direct::RETAINED | progress.code(result);
        }
        if self.action != Action::Inspect {
            let factory = self.factory.take();
            let status = access::session(&self.original, factory, self.action);
            if self.action == Action::Undo && self.bar {
                bar::hand_back(&self.original);
            } else if self.action == Action::Repair && status & crate::direct::RETAINED != 0 {
                self.stay();
            }
            return status;
        }
        let Ok(original) = current(&self.original) else {
            return UNKNOWN;
        };
        let factory = self.factory.take();
        let (tx, rx) = mpsc::channel();
        // Keep the cleanup guard independent from all BridgeOS socket waits.
        let Ok(_worker) = thread::Builder::new().spawn(move || sample(&original, factory, tx))
        else {
            return UNKNOWN;
        };
        let end = Instant::now() + Duration::from_secs(15);
        let mut latest = UNKNOWN;
        while let Ok(state) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            latest = state;
        }
        latest
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Switch once, so that Windows gets to know the three functions.
    Inspect,
    Handshake,
    /// Remove the driver links made by `Repair`, and go back to Boot Camp mode for good.
    Undo,
    /// Make the driver links, also those that Windows dropped, and stay in full mode. Never
    /// opens a Secure Enclave session and never uses the sensor.
    Repair,
}
/// Returns the status, and whether the diagnostics service is as it was.
fn watched(work: impl FnOnce() -> u32) -> (u32, bool) {
    let running = || Dps::open().is_some_and(|d| d.state() == pause::State::Running);
    let before = running();
    let status = work();
    (status, !before || running())
}
/// Make or restore the T1's driver links from an administrator's desktop
/// session. Returns the same as `watched`.
pub fn repair_links() -> (u32, bool) {
    let _aside = Aside::new();
    watched(|| {
        // Windows knows the three functions only after it saw them once.
        let known = || crate::pnp::recorded_functions().is_ok_and(|r| r.len() >= FUNCTIONS.len());
        if !known() {
            let seen = execute(Action::Inspect, None, None);
            if hardware(seen) != Hardware::Returned || refused(seen) {
                return seen;
            }
            if !known() {
                // The rest of that status means something else than after `Repair`.
                return seen & 0xfff0_0000 | UNSEEN << 8;
            }
        }
        execute(Action::Repair, None, None)
    })
}
/// Remove the driver links again. Returns the same as `watched`.
pub fn undo_links() -> (u32, bool) {
    watched(|| execute(Action::Undo, None, None))
}

pub fn unlinked(status: u32) -> bool {
    restored(status) && status & crate::direct::UNDONE != 0
}
pub fn relinked(status: u32) -> bool {
    let kept = crate::direct::BOUND | crate::direct::RETAINED;
    restored(status) && status & kept == kept
}
/// Step byte: Windows never showed the three functions, so there was nothing to link.
const UNSEEN: u32 = 0x87;
/// Why `repair_links` or `undo_links` did not work, as far as it helps to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFault {
    /// Windows did not switch the T1.
    Refused,
    /// One of the T1's functions is missing, or could not be read.
    Missing,
    /// Windows is not done with one of them, or waits for a restart.
    Unfinished,
    /// One is disabled, or has another driver, see `binding::take_trace`.
    Stuck,
    Other,
}
/// Only for a T1 that is back in its normal mode.
pub fn link_fault(status: u32) -> LinkFault {
    match (status >> 8) & 0xff {
        _ if refused(status) => LinkFault::Refused,
        UNSEEN | 0xb0..=0xbf => LinkFault::Missing,
        // The detail is `Look::code`: six bits of problem code, or a driver that was chosen
        // and has not started yet.
        0xa0..=0xaf if matches!(status & 0x3f, 1 | 14 | 18 | 56) => LinkFault::Unfinished,
        0xa0..=0xaf if matches!(status & 0xff, 0x40 | 0x80) => LinkFault::Unfinished,
        0xa0..=0xaf => LinkFault::Stuck,
        _ => LinkFault::Other,
    }
}
/// The service's work with the sensor. `Mode::Serve` answers ticketed requests until the port
/// closes, the idle limit passes, or `progress.cancel` is set. The others need no port.
pub fn run_service(
    progress: std::sync::Arc<crate::biometric::Progress>,
    port: Option<Port>,
) -> u32 {
    let serves = progress.mode == crate::biometric::Mode::Serve;
    if serves != port.is_some() || crate::vault::require_local_system().is_err() {
        return ABORT | 10;
    }
    execute(Action::Handshake, Some(progress), port)
}
/// What a status says about the T1 itself, whatever the check answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hardware {
    /// Refused before any change.
    Untouched,
    /// Changed, or an attempt was made, and the mode where it belongs was confirmed after.
    Returned,
    /// That mode could not be confirmed.
    Uncertain,
}
pub fn hardware(status: u32) -> Hardware {
    let done = cycle::CLEARED | cycle::VERIFIED;
    match status & 0xf000_0000 {
        ABORT => Hardware::Untouched,
        HEADER if status & cycle::SELECTED == 0 => Hardware::Untouched,
        HEADER if status & done == done => Hardware::Returned,
        _ => Hardware::Uncertain,
    }
}
/// Windows was asked to switch the T1, and did not. The rest of such a status is noise.
pub fn refused(status: u32) -> bool {
    hardware(status) == Hardware::Returned && status & (FULL | UNKNOWN) == UNKNOWN
}
/// True if a finger was saved for its owner, whatever happened after that.
pub fn saved(status: u32) -> bool {
    status & 0xf000_0000 == HEADER && status & (FULL | 1 << 16) == FULL | 1 << 16
}
/// True if the T1 is connected and in the mode where it belongs.
pub fn ready() -> bool {
    home::read().is_some_and(|home| Bridge::find().is_ok_and(|t1| at_home(home, &t1)))
}
/// True if the armed session ended normally and the T1 was as it belongs after it.
pub fn served(status: u32) -> bool {
    restored(status) && (status >> 8) & 0xff == crate::biometric::Step::Served as u32
}

/// Does the T1 need a switch before its next use, because of how this one ended?
fn doubtful(sensor: bool, status: u32) -> bool {
    let step = (status >> 8) & 0xff;
    if sensor {
        let answers = crate::biometric::ANSWERS;
        !restored(status) || !answers.iter().any(|s| *s as u32 == step)
    } else {
        !relinked(status) && !unlinked(status)
    }
}
fn execute(
    action: Action,
    progress: Option<std::sync::Arc<crate::biometric::Progress>>,
    port: Option<Port>,
) -> u32 {
    let sensor = progress.is_some();
    // Only the service uses the sensor. Everything else runs on a desktop, and is recorded where
    // the service finds it too, if the power fails meanwhile.
    let keeper = if sensor {
        Keeper::Vault
    } else {
        Keeper::Registry
    };
    if !elevated() {
        return ABORT | 1;
    }
    let Some(_exclusive) = exclusive() else {
        return ABORT | 2;
    };
    let _aside = Aside::new();
    if let Some(state) = progress.as_ref() {
        if let Err(step) = crate::biometric::preflight(state) {
            return 0x42000000 | state.code(step);
        }
        if state.cancel.load(Ordering::Acquire) {
            return 0x42000000 | state.code(crate::biometric::Step::Cancelled);
        }
    }
    if system_utility().is_none() {
        return ABORT | 3;
    }
    let Ok(original) = Bridge::find() else {
        return ABORT | 4;
    };
    let Some(home) = home::read() else {
        return ABORT | 13;
    };
    if let Err(fault) = check_current(home, &original) {
        return fault.status();
    }
    if crate::pnp::restart_pending(original.node) != Ok(false) {
        return ABORT | 11;
    }
    if sensor && crate::binding::linked() != Ok(true) {
        return ABORT | 12;
    }
    let Ok(key) = Key::hardware(original.node, true) else {
        return ABORT | 6;
    };
    if !key.selection().is_ok_and(|now| home.fits(now)) {
        return ABORT | 7;
    }
    let strict = action != Action::Undo;
    if action != Action::Inspect && crate::binding::check_packages(strict).is_err() {
        return ABORT | 8;
    }
    let factory = if action == Action::Undo {
        None
    } else {
        FactoryData::read().ok()
    };
    let calibration = match &factory {
        None => 0,
        Some(data) if data.contains_calibration() => 2,
        Some(_) => 1,
    };
    if matches!(action, Action::Handshake | Action::Repair) && calibration != 2 {
        return ABORT | 9;
    }
    if let Some(progress) = progress.as_ref() {
        progress.mark("checks");
    }
    access::forget_trace();
    let doubt = DOUBT.swap(false, Ordering::AcqRel) || registry::in_doubt();
    // To remove the links, nothing is asked of the sensor. The T1 goes back anyway.
    let there = home == Home::Full && (!doubt || action == Action::Undo);
    UNSWITCHED.store(there, Ordering::Release);
    if home == Home::Full {
        // Until it has ended well.
        registry::doubt(true);
    }
    let mut trial = Trial {
        home,
        there,
        bar: home == Home::Full,
        cleared: false,
        looked: false,
        progress,
        port,
        keeper,
        entered: false,
        action,
        original,
        key,
        factory,
    };
    let status = HEADER | (calibration << 24) | cycle::perform(&mut trial);
    let unsure = doubtful(sensor, status) || (sensor && serve::in_doubt());
    let doubt = trial.home == Home::Full && unsure;
    DOUBT.store(doubt, Ordering::Release);
    registry::doubt(doubt);
    status
}
/// Where the T1 cannot be switched now, as in Safe Mode, or did not go back: give up the full
/// mode. The rest happens at the next start of the Mac, without this program. The links stay,
/// and do nothing by themselves. False if the setting that keeps the mode is still there.
pub fn let_go() -> bool {
    exclusive().is_some_and(|_held| give_up())
}
/// The same while a service that hangs may still hold the T1. Nothing is asked of the T1 here,
/// and that service never sets again what this clears.
pub fn give_up() -> bool {
    if !recovery::unfinished() {
        return true;
    }
    // This order leaves a record of what is still to do, wherever it stops.
    if !elevated() || !note(Keeper::Registry, |p| p.selector = true) || !home::write(Home::BootCamp)
    {
        return false;
    }
    let Ok(t1) = Bridge::find() else {
        return false;
    };
    bar::hand_back_later(&t1);
    Key::hardware(t1.node, true).is_ok_and(|key| key.restore().is_ok() && key.flush())
        && note(Keeper::Registry, |p| p.selector = false)
}

pub fn restored(status: u32) -> bool {
    let required = cycle::SELECTED | cycle::CLEARED | cycle::VERIFIED | FULL;
    status & 0xf0000000 == HEADER && status & required == required
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_disabled_uvc_camera_is_exempt_from_the_boot_camp_problem_check() {
        let child = |number, service: &str, error| Child {
            number,
            id: "private instance".into(),
            service: service.into(),
            error,
        };
        let mut boot = vec![
            child(0, "usbvideo", 22),
            child(2, "HidUsb", 0),
            child(3, "hidusb", 0),
        ];
        let check = |children: &[Child]| check_interfaces(Home::BootCamp, children);
        assert_eq!(check(&boot), Ok(()));
        assert_eq!(check(&boot[1..]), Err(IdleFault::Camera));
        assert_eq!(check(&boot[..2]), Err(IdleFault::Light));
        for (index, service, problem, fault) in [
            (0, "usbvideo", 10, IdleFault::Camera),
            (0, "usbvideo", 28, IdleFault::Camera),
            (0, "WinUSB", 22, IdleFault::Camera),
            (0, "unbound", 22, IdleFault::Camera),
            (2, "hidusb", 22, IdleFault::Touch),
            (2, "AppleDFR", 0, IdleFault::Touch),
            (3, "hidusb", 22, IdleFault::Light),
        ] {
            let at = boot.iter().position(|c| c.number == index).unwrap();
            let old = std::mem::replace(&mut boot[at], child(index, service, problem));
            assert_eq!(check(&boot), Err(fault));
            boot[at] = old;
        }
        boot.push(child(4, "usbvideo", 0));
        assert_eq!(check(&boot), Err(IdleFault::BootInterfaces));
        assert_eq!(check_interfaces(Home::Full, &boot), Err(IdleFault::Sensor));
    }

    #[test]
    fn idle_codes_are_distinct_from_sensor_steps_and_completed_switches() {
        assert_eq!(IdleFault::Camera.status(), 0x4006_0005);
        for reason in 1..=11 {
            let status = ABORT | (reason << 16) | 5;
            assert!(idle_reason(status).is_some());
            assert_eq!(hardware(status), Hardware::Untouched);
            assert!(!saved(status) && !restored(status) && !served(status));
        }
        for other in [
            ABORT | 5,
            0x40ff_0005,
            0x4006_0105,
            0x4206_0005,
            0x5206_0005,
        ] {
            assert_eq!(idle_reason(other), None);
        }
    }

    #[test]
    fn reports_driver_binding_separately_from_status() {
        let fake = Child {
            number: 4,
            id: String::new(),
            service: "usbncm".into(),
            error: 10,
        };
        assert_eq!(code(std::slice::from_ref(&fake), 4, "UsbNcm"), 138);
        assert_eq!(code(std::slice::from_ref(&fake), 4, "WinUSB"), 10);
        assert_eq!(code(&[fake], 7, "WinUSB"), 127);
    }
    #[test]
    fn a_use_that_failed_makes_the_next_one_switch() {
        use crate::biometric::Step;
        let all = HEADER | cycle::SELECTED | cycle::CLEARED | cycle::VERIFIED | FULL;
        let end = |step: Step| all | (step as u32) << 8;
        for step in [
            Step::Served,
            Step::Matched,
            Step::Rejected,
            Step::Cancelled,
            Step::Duplicate,
            Step::Full,
            Step::Listed,
            Step::Unconfirmed,
            Step::TimedOut,
        ] {
            assert!(!doubtful(true, end(step)), "{step:?}");
        }
        for step in [
            Step::Network,
            Step::Link,
            Step::Internal,
            Step::Usb,
            Step::Remove,
        ] {
            assert!(doubtful(true, end(step)), "{step:?}");
        }
        // Not where it belongs, or refused.
        assert!(doubtful(true, end(Step::Served) & !cycle::VERIFIED));
        assert!(doubtful(true, 0x52ef_7f7f) && doubtful(true, ABORT | 5));
        let kept = crate::direct::BOUND | crate::direct::RETAINED;
        assert!(!doubtful(false, all | kept));
        assert!(!doubtful(false, all | crate::direct::UNDONE));
        assert!(doubtful(false, all | 0x8400));
    }
    #[test]
    fn the_sensor_needs_all_three_parts() {
        let part = |number| Child {
            number,
            id: String::new(),
            service: "unbound".into(),
            error: 28,
        };
        let some =
            |numbers: &[u8]| sensor_there(&numbers.iter().map(|n| part(*n)).collect::<Vec<_>>());
        assert!(some(&[0, 2, 3, 4, 5, 6, 7]) && some(&[4, 5, 7]));
        assert!(!some(&[0, 2, 3]) && !some(&[4, 5]) && !some(&[]));
    }
    #[test]
    fn hardware_state_is_certain_only_when_confirmed() {
        let all = cycle::SELECTED | cycle::CLEARED | cycle::VERIFIED;
        assert_eq!(hardware(ABORT | 5), Hardware::Untouched);
        assert_eq!(hardware(0x4200_0100), Hardware::Untouched);
        assert_eq!(hardware(HEADER | 2 << 24), Hardware::Untouched);
        assert_eq!(hardware(HEADER | all), Hardware::Returned);
        assert_eq!(hardware(HEADER | all | FULL), Hardware::Returned);
        for missing in [cycle::CLEARED, cycle::VERIFIED] {
            assert_eq!(hardware(HEADER | (all & !missing)), Hardware::Uncertain);
        }
        assert_eq!(hardware(u32::MAX), Hardware::Uncertain);
        let served = (crate::biometric::Step::Served as u32) << 8;
        assert!(served_example(HEADER | all | FULL | served));
        assert!(!served_example(HEADER | all | served));
        assert!(!served_example(HEADER | all | FULL));
    }
    #[test]
    fn a_refused_switch_is_not_a_saved_finger() {
        let refusal = 0x52ef_7f7f;
        assert!(refused(refusal) && !saved(refusal));
        assert_eq!(link_fault(refusal), LinkFault::Refused);
        // The same, but the T1's mode was never confirmed.
        assert!(!refused(SELECTED_ONLY | UNKNOWN) && !saved(SELECTED_ONLY | UNKNOWN));
        for real in [0x52fd_2c00, 0x52fd_1085, 0x52dd_2d00] {
            assert!(saved(real) && !refused(real), "{real:08x}");
        }
        for other in [0, u32::MAX, 0x4200_0000 | 1 << 16, 0x52fc_2c00] {
            assert!(!saved(other), "{other:08x}");
        }
    }
    const SELECTED_ONLY: u32 = HEADER | cycle::SELECTED;
    #[test]
    fn a_failed_link_says_what_stood_in_the_way() {
        let all = HEADER | cycle::SELECTED | cycle::CLEARED | cycle::VERIFIED | FULL;
        for (low, fault) in [
            (0xa500, LinkFault::Stuck),
            (0xa47f, LinkFault::Stuck),
            // Disabled by the user, or another driver.
            (0xa516, LinkFault::Stuck),
            (0xa7c0, LinkFault::Stuck),
            // Not configured yet, waiting for a restart, installing, not started yet.
            (0xa401, LinkFault::Unfinished),
            (0xa50e, LinkFault::Unfinished),
            (0xa478, LinkFault::Unfinished),
            (0xa440, LinkFault::Unfinished),
            (0xa580, LinkFault::Unfinished),
            (0xb501, LinkFault::Missing),
            (UNSEEN << 8, LinkFault::Missing),
            (0x95e3, LinkFault::Other),
            (0x8400, LinkFault::Other),
        ] {
            let status = all | low;
            assert_eq!(link_fault(status), fault, "{low:x}");
            assert_eq!(hardware(status), Hardware::Returned);
            assert!(restored(status) && !refused(status));
            assert!(!relinked(status) && !unlinked(status) && !served(status));
        }
        // None of these bytes is a step of the fingerprint work.
        assert!((crate::biometric::Step::Remove as u32) < 0x80);
    }
    #[test]
    fn only_the_service_uses_the_sensor() {
        use crate::biometric::{Mode, Progress};
        for mode in [Mode::Enroll("S-1-5-21-1".into()), Mode::Tidy, Mode::Serve] {
            let progress = std::sync::Arc::new(Progress::new(mode));
            assert_eq!(run_service(progress, None), ABORT | 10);
        }
    }
    fn served_example(status: u32) -> bool {
        super::served(status)
    }
    #[test]
    fn utility_path_is_absolute() {
        assert!(system_utility().unwrap().is_absolute());
    }
}
