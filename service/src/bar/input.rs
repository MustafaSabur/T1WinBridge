//! Windows' side of the Touch Bar: press keys, change the brightness, and notice fn.
//!
//! Windows never tells programs about fn. But Boot Camp's keyboard driver tells Apple's
//! KeyManager driver about every report of the built-in keyboard, and passes that on as a bare
//! signal. A signal without a key means that fn changed. For that this program is told when a
//! key moves on the built-in keyboard. It passes on only which of four kinds it was, see
//! `keys::Moved`, and gets nothing at all on the sign-in screen. The number of the one key
//! that is held stays in one variable of `stay` until it comes up, because Windows repeats it.
use super::{
    Event,
    keys::{Act, Light, Moved},
};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    sync::{
        Arc,
        mpsc::{Receiver, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{HANDLE, HWND, WAIT_OBJECT_0},
        Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE},
        System::{
            IO::DeviceIoControl, LibraryLoader::GetModuleHandleW, Power::*, StationsAndDesktops::*,
            SystemInformation::GetTickCount, SystemServices::GUID_CONSOLE_DISPLAY_STATE,
            Threading::*,
        },
        UI::{
            Input::{Ime::ImmDisableIME, KeyboardAndMouse::*, *},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

pub const MANAGER: &str = r"\\.\KeyManager";
/// Give KeyManager an event that it signals for every report of the keyboard.
const WATCH: u32 = 0xb403_20e3;
/// The built-in keyboard as Windows' Raw Input names it.
const BUILT_IN: &str = "vid_05ac&pid_0278";
const POLL: u32 = 200;

pub const READ: u32 = 0x8000_0000;
pub const WRITE: u32 = 0x4000_0000;
/// Access 0 is enough for a control call that needs none.
pub fn device(path: &str, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}
pub fn control(device: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    // SAFETY: both buffers have the given sizes, and the call is not overlapped.
    let ok = unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            code,
            input.as_ptr().cast(),
            input.len() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut n,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as usize)
}
/// An event that turns itself off again.
pub struct Bell(OwnedHandle);
impl Bell {
    fn new() -> io::Result<Self> {
        // SAFETY: a private event with one owner.
        unsafe {
            let raw = CreateEventW(null(), 0, 0, null());
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(OwnedHandle::from_raw_handle(raw)))
        }
    }
    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
    fn ring(&self) {
        // SAFETY: our own event.
        unsafe { SetEvent(self.raw()) };
    }
}
/// Both must hear about a change before the next one comes.
fn hurry() {
    // SAFETY: only this thread of this program.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}
/// Tell every signal of the built-in keyboard. Never returns while the driver is there.
fn listen(tx: &Sender<Event>) -> io::Result<()> {
    let manager = device(MANAGER, 0)?;
    let bell = Bell::new()?;
    let mut n = 0;
    // SAFETY: the driver takes the event's handle in place of an input buffer, as Boot Camp's
    // own program does it. It reads and writes no memory of ours, and lets go of the event
    // when `manager` is closed.
    let ok = unsafe {
        DeviceIoControl(
            manager.as_raw_handle(),
            WATCH,
            bell.raw(),
            0,
            null_mut(),
            0,
            &mut n,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    loop {
        // SAFETY: waits on our own event.
        if unsafe { WaitForSingleObject(bell.raw(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        if tx.send(Event::Signal(Instant::now())).is_err() {
            return Ok(());
        }
    }
}

/// Where what is pressed goes to.
pub struct Hands {
    tx: Sender<(Act, bool)>,
    bell: Arc<Bell>,
}
impl Hands {
    /// Start everything here. It ends with the program.
    pub fn start(tx: &Sender<Event>) -> io::Result<Self> {
        let (orders, inbox) = std::sync::mpsc::channel();
        let bell = Arc::new(Bell::new()?);
        let (events, ring) = (tx.clone(), bell.clone());
        let input = thread::Builder::new().name("Input".into());
        input.spawn(move || follow(&events, &ring, inbox))?;
        let events = tx.clone();
        let signals = thread::Builder::new().name("Keyboard signals".into());
        signals.spawn(move || {
            hurry();
            let mut told = false;
            // The driver can come later than this program.
            while let Err(why) = listen(&events) {
                if !told {
                    told = true;
                    let _ = events.send(Event::Said(format!("No signals for fn yet: {why}")));
                }
                thread::sleep(Duration::from_secs(10));
            }
        })?;
        Ok(Self { tx: orders, bell })
    }
    pub fn move_key(&self, act: Act, down: bool) {
        let _ = self.tx.send((act, down));
        self.bell.ring();
    }
}

/// The desktop that gets the keyboard now: the user's own, or Windows' protected one.
struct Desktop {
    raw: HDESK,
    name: String,
}
// SAFETY: a handle that every thread of this process can use and close.
unsafe impl Send for Desktop {}
impl Desktop {
    fn now() -> Option<Self> {
        // Read and write objects, make windows, and switch.
        const ACCESS: u32 = 0x01ff;
        // SAFETY: a handle with one owner, and a name with its size in bytes.
        unsafe {
            let raw = OpenInputDesktop(0, 0, ACCESS);
            if raw.is_null() {
                return None;
            }
            let mut this = Self {
                raw,
                name: String::new(),
            };
            let mut text = [0u16; 64];
            let mut size = 0;
            let ok = GetUserObjectInformationW(
                raw,
                UOI_NAME,
                text.as_mut_ptr().cast(),
                size_of_val(&text) as u32,
                &mut size,
            );
            if ok == 0 {
                return None;
            }
            let end = text.iter().position(|u| *u == 0).unwrap_or(0);
            this.name = String::from_utf16_lossy(&text[..end]);
            Some(this)
        }
    }
    fn secure(&self) -> bool {
        !self.name.eq_ignore_ascii_case("Default")
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: opened in `now`. Windows refuses while a thread still uses it.
        unsafe { CloseDesktop(self.raw) };
    }
}
/// Keys go to the desktop of the thread that presses them. A thread can leave its desktop only
/// if it never had a window, so each desktop gets a new one.
fn follow(tx: &Sender<Event>, bell: &Bell, mut inbox: Receiver<(Act, bool)>) {
    // SAFETY: no input method for the threads of this program, because it has no text.
    unsafe { ImmDisableIME(u32::MAX) };
    let mut said = false;
    loop {
        let inbox = &mut inbox;
        let done = thread::scope(|scope| {
            let thread = thread::Builder::new().name("Desktop".into());
            thread
                .spawn_scoped(scope, move || visit(tx, bell, inbox))?
                .join()
                .or(Ok((None, Ok(true))))
        });
        let (desktop, done) = match done {
            Ok((desktop, done)) => (desktop, done),
            Err(why) => (None, Err(why)),
        };
        match done {
            // The other side is gone.
            Ok(false) => return,
            // Windows shows another one already.
            Ok(true) if desktop.is_some() => (),
            Ok(true) => thread::sleep(Duration::from_millis(50)),
            Err(why) => {
                if !std::mem::replace(&mut said, true) {
                    let _ = tx.send(Event::Said(format!("Keys cannot be pressed: {why}")));
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}
/// The whole life of one such thread.
fn visit(
    tx: &Sender<Event>,
    bell: &Bell,
    inbox: &mut Receiver<(Act, bool)>,
) -> (Option<Desktop>, io::Result<bool>) {
    hurry();
    let Some(desktop) = Desktop::now() else {
        // Windows is changing it right now.
        return (None, Ok(true));
    };
    // SAFETY: an open desktop, and this thread is new and has no window.
    if unsafe { SetThreadDesktop(desktop.raw) } == 0 {
        return (Some(desktop), Err(io::Error::last_os_error()));
    }
    let done = stay(tx, bell, inbox, &desktop);
    (Some(desktop), done)
}
/// Work on one desktop until Windows shows another one. False if there is no more work.
fn stay(
    tx: &Sender<Event>,
    bell: &Bell,
    inbox: &Receiver<(Act, bool)>,
    desktop: &Desktop,
) -> io::Result<bool> {
    let _window = if desktop.secure() {
        None
    } else {
        Some(Window::new()?)
    };
    // Only now, because from here on the keys are told on the user's own desktop.
    let _ = tx.send(Event::Desktop(Instant::now(), desktop.secure()));
    let mut held = None;
    let wake = bell.raw();
    loop {
        // Before anything is pressed.
        if Desktop::now().is_none_or(|now| now.name != desktop.name) {
            return Ok(true);
        }
        loop {
            match inbox.try_recv() {
                Ok((act, down)) => {
                    if let Err(why) = press(act, down) {
                        let _ = tx.send(Event::Said(format!("{act:?}: {why}")));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(false),
            }
        }
        // SAFETY: waits on our own event and this thread's messages.
        unsafe {
            MsgWaitForMultipleObjects(1, &wake, 0, POLL, QS_ALLINPUT);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if message.message == WM_INPUT
                    && let Some((number, down, kind)) = moved(message.lParam as HRAWINPUT)
                    && !repeats(&mut held, number, down)
                {
                    let _ = tx.send(Event::Moved(Instant::now(), kind));
                }
                DispatchMessageW(&message);
            }
        }
    }
}
/// Is this only Windows repeating a key that is held? The keyboard itself said nothing then.
fn repeats(held: &mut Option<u32>, number: u32, down: bool) -> bool {
    let same = *held == Some(number);
    if down {
        *held = Some(number);
    } else if same {
        *held = None;
    }
    down && same
}
/// Do the keys go to a protected desktop now, or to none?
pub fn protected() -> bool {
    Desktop::now().is_none_or(|now| now.secure())
}
/// Nobody can see it. It only gets word of moved keys.
struct Window(HWND);
impl Window {
    fn new() -> io::Result<Self> {
        let name = w!("T1WinBridge.TouchBar");
        let want = |flags, window| RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: flags,
            hwndTarget: window,
        };
        // SAFETY: a message-only window of this thread, and a request for this window only.
        unsafe {
            let module = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(DefWindowProcW),
                hInstance: module,
                lpszClassName: name,
                ..Default::default()
            };
            // It is there already after the first time.
            RegisterClassW(&class);
            let raw = CreateWindowExW(
                0,
                name,
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                module,
                null(),
            );
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let this = Self(raw);
            let size = size_of::<RAWINPUTDEVICE>() as u32;
            if RegisterRawInputDevices(&want(RIDEV_INPUTSINK, raw), 1, size) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(this)
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: made by this thread. Windows ends the request with the window.
        unsafe { DestroyWindow(self.0) };
    }
}
/// Which key moved, whether down, and its kind, if it was on the built-in keyboard.
fn moved(input: HRAWINPUT) -> Option<(u32, bool, Moved)> {
    let mut data = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let header = size_of::<RAWINPUTHEADER>() as u32;
    let mut name = [0u16; 512];
    let mut length = name.len() as u32;
    // SAFETY: a RAWINPUT is large enough for a keyboard, and nothing else was asked for. The
    // second size counts UTF-16 units.
    unsafe {
        let got = GetRawInputData(input, RID_INPUT, (&raw mut data).cast(), &mut size, header);
        if got == u32::MAX || got < header || data.header.dwType != RIM_TYPEKEYBOARD {
            return None;
        }
        let from = data.header.hDevice;
        let got =
            GetRawInputDeviceInfoW(from, RIDI_DEVICENAME, name.as_mut_ptr().cast(), &mut length);
        if got == u32::MAX || got as usize > name.len() {
            return None;
        }
        let name = String::from_utf16_lossy(&name[..got as usize]).to_lowercase();
        let key = data.data.keyboard;
        let flags = u32::from(key.Flags);
        let down = flags & RI_KEY_BREAK == 0;
        // Both Shift keys have the same code, but not the same number.
        let number = u32::from(key.MakeCode) | (flags & (RI_KEY_E0 | RI_KEY_E1)) << 16;
        name.contains(BUILT_IN)
            .then(|| (number, down, Moved::of(key.VKey, down)))
    }
}

fn press(act: Act, down: bool) -> io::Result<()> {
    match act {
        Act::Key(code) | Act::Repeat(code) => return press_key(code, down),
        _ if !down => return Ok(()),
        _ => (),
    }
    // The rest is no input for Windows by itself.
    let someone = present();
    match act {
        Act::ScreenDown => brightness(false),
        Act::ScreenUp => brightness(true),
        // The keyboard's light is up to `lamp`.
        _ => someone,
    }
}
/// The pointer moves by nothing. Windows counts that as someone who is here.
fn present() -> io::Result<()> {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: MOUSEEVENTF_MOVE,
                ..Default::default()
            },
        },
    };
    // SAFETY: one complete mouse input.
    if unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } != 1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn press_key(code: u16, down: bool) -> io::Result<()> {
    // SAFETY: two plain questions, and one complete keyboard input.
    unsafe {
        // Some programs look only at the number that a real keyboard would send.
        let scan = MapVirtualKeyW(u32::from(code), MAPVK_VK_TO_VSC_EX);
        let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
        if scan >> 8 == 0xe0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: code,
                    wScan: scan as u16 & 0xff,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: GetMessageExtraInfo() as usize,
                },
            },
        };
        if SendInput(1, &input, size_of::<INPUT>() as i32) != 1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
/// One step of about twelve on the built-in screen.
fn brightness(up: bool) -> io::Result<()> {
    const LEVELS: u32 = 0x23_0494;
    const LEVEL: u32 = 0x23_0498;
    const SET: u32 = 0x23_049c;
    let screen = device(r"\\.\LCD", READ)?;
    let mut levels = [0u8; 256];
    let n = control(&screen, LEVELS, &[], &mut levels)?;
    let mut now = [0u8; 3];
    control(&screen, LEVEL, &[], &mut now)?;
    // On battery or on the charger.
    let level = if now[0] == 1 { now[1] } else { now[2] };
    let next = step(&levels[..n.min(256)], level, up).ok_or(io::ErrorKind::InvalidData)?;
    // For both.
    control(&screen, SET, &[3, next, next], &mut []).map(drop)
}
fn step(levels: &[u8], level: u8, up: bool) -> Option<u8> {
    let at = levels.iter().position(|l| *l >= level).unwrap_or(0);
    let jump = (levels.len() / 12).max(1);
    let next = if up {
        (at + jump).min(levels.len().checked_sub(1)?)
    } else {
        at.saturating_sub(jump)
    };
    levels.get(next).copied()
}

/// How long ago the user did something.
pub fn idle() -> Duration {
    let mut last = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: a sized output, and a plain question.
    let ms = unsafe {
        if GetLastInputInfo(&mut last) == 0 {
            return Duration::ZERO;
        }
        GetTickCount().wrapping_sub(last.dwTime)
    };
    // Input can be a moment younger than this clock.
    Duration::from_millis(if ms > u32::MAX / 2 { 0 } else { ms.into() })
}

/// Tell when the built-in screen changes, and when the Mac wakes up. Lasts for good.
pub fn watch_power(tx: &Sender<Event>) -> io::Result<()> {
    let context: *mut Sender<Event> = Box::into_raw(Box::new(tx.clone()));
    let want = Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(power),
        Context: context.cast(),
    }));
    let to: HANDLE = (&raw mut *want).cast();
    let (mut screen, mut sleep) = (null_mut(), null_mut());
    // SAFETY: both calls get the same leaked structure and callback, which stay valid.
    let failed = unsafe {
        let id = &GUID_CONSOLE_DISPLAY_STATE;
        let rc = PowerSettingRegisterNotification(id, DEVICE_NOTIFY_CALLBACK, to, &mut screen);
        if rc == 0 {
            PowerRegisterSuspendResumeNotification(DEVICE_NOTIFY_CALLBACK, to, &mut sleep)
        } else {
            rc
        }
    };
    if failed == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(failed as i32))
    }
}
unsafe extern "system" fn power(
    context: *const core::ffi::c_void,
    kind: u32,
    setting: *const core::ffi::c_void,
) -> u32 {
    // SAFETY: the sender that `watch_power` leaked. Windows passes a valid setting with that
    // kind, and its data is one DWORD.
    unsafe {
        let Some(tx) = context.cast::<Sender<Event>>().as_ref() else {
            return 0;
        };
        let event = match kind {
            PBT_APMSUSPEND => Event::Asleep,
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Event::Awake,
            PBT_POWERSETTINGCHANGE if !setting.is_null() => {
                let setting = &*setting.cast::<POWERBROADCAST_SETTING>();
                if setting.DataLength < 4 {
                    return 0;
                }
                match (&raw const setting.Data).cast::<u32>().read_unaligned() {
                    0 => Event::Screen(Light::Off),
                    2 => Event::Screen(Light::Dim),
                    _ => Event::Screen(Light::Full),
                }
            }
            _ => return 0,
        };
        let _ = tx.send(event);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn brightness_goes_in_about_twelve_steps() {
        let levels: Vec<u8> = (0..=100).collect();
        assert_eq!(step(&levels, 50, true), Some(58));
        assert_eq!(step(&levels, 50, false), Some(42));
        assert_eq!(step(&levels, 97, true), Some(100));
        assert_eq!(step(&levels, 3, false), Some(0));
        assert_eq!(step(&[10, 90], 10, true), Some(90));
        assert_eq!(step(&[], 10, true), None);
        assert_eq!(step(&[], 10, false), None);
    }
    #[test]
    fn a_held_key_is_told_once() {
        let mut held = None;
        let mut again = |number, down| repeats(&mut held, number, down);
        // Alt, held. Then a letter with it, and Alt comes up first.
        assert!(!again(0x38, true) && again(0x38, true) && again(0x38, true));
        assert!(!again(0x1e, true) && again(0x1e, true));
        assert!(!again(0x38, false) && again(0x1e, true));
        assert!(!again(0x1e, false) && !again(0x1e, true));
        // The other Alt.
        assert!(!again(0x2_0038, true));
    }
    #[test]
    fn the_time_since_the_last_input_can_be_read() {
        assert!(idle() < Duration::from_secs(50 * 86_400));
    }
}
