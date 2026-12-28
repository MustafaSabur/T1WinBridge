//! Windows service plumbing: start, stop, lock, sleep, and the real `World`.
use crate::{
    SERVICE,
    account::{self, Stored},
    bar::keeper,
    check::{self, Note, Reader, Report, T1},
    enroll::Stage,
    guard::Guard,
    host::{Event, Host, Job, Screen, Trigger, World},
    old, passwords, people,
    pipe::{Link, Server, Stop},
    policy::Policy,
    signin, sys,
    tile::{self, Tile},
    wire::{Finger, Message, REFUSED},
};
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering},
        mpsc::{self, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use t1_windows::{
    biometric::{self, Mode},
    recovery::{self, Recovered},
    vault::{Failure, Record, Secret, Vault},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR},
        System::{RemoteDesktop::WTSSESSION_NOTIFICATION, Services::*},
        UI::WindowsAndMessaging::{
            PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WTS_CONSOLE_CONNECT, WTS_SESSION_LOCK,
            WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
        },
    },
    core::PWSTR,
};

const FAILED: &str = "The saved fingers could not be changed. Try again.";
static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();
static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);
static STOPPING: AtomicBool = AtomicBool::new(false);

fn name() -> Vec<u16> {
    SERVICE.encode_utf16().chain([0]).collect()
}
fn report(state: u32, exit: u32) {
    let pending = matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP
                | SERVICE_ACCEPT_PRESHUTDOWN
                | SERVICE_ACCEPT_SESSIONCHANGE
                | SERVICE_ACCEPT_POWEREVENT
        } else {
            0
        },
        dwWin32ExitCode: if exit == 0 {
            NO_ERROR
        } else {
            ERROR_SERVICE_SPECIFIC_ERROR
        },
        dwServiceSpecificExitCode: exit,
        dwCheckPoint: if pending {
            CHECKPOINT.fetch_add(1, Ordering::AcqRel) + 1
        } else {
            0
        },
        dwWaitHint: if pending { 30_000 } else { 0 },
    };
    // SAFETY: the handle Windows returned for this service.
    unsafe {
        SetServiceStatus(HANDLE.load(Ordering::Acquire), &status);
    }
}
fn send(event: Event) {
    if let Some(events) = EVENTS.get() {
        let _ = events.send(event);
    }
}
unsafe extern "system" fn control(code: u32, kind: u32, data: *mut c_void, _: *mut c_void) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN => {
            if !STOPPING.swap(true, Ordering::AcqRel) {
                report(SERVICE_STOP_PENDING, 0);
                send(Event::Stopping {
                    shutdown: code == SERVICE_CONTROL_PRESHUTDOWN,
                });
            }
        }
        SERVICE_CONTROL_SESSIONCHANGE if !data.is_null() => {
            // SAFETY: Windows passes this structure with every session change.
            let session = unsafe { (*data.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId };
            match kind {
                WTS_SESSION_LOCK => send(Event::Locked(session)),
                WTS_SESSION_UNLOCK => send(Event::Unlocked(session)),
                WTS_SESSION_LOGON => send(Event::LoggedOn(session)),
                WTS_CONSOLE_CONNECT => send(Event::Connected(session)),
                _ => (),
            }
        }
        SERVICE_CONTROL_POWEREVENT if kind == PBT_APMSUSPEND => {
            let (ack, idle) = mpsc::channel::<()>();
            send(Event::Suspending(ack));
            // Windows waits a short while for services before it sleeps. Use
            // that time to switch the T1 back if a test is running.
            let _ = idle.recv_timeout(Duration::from_secs(10));
        }
        SERVICE_CONTROL_POWEREVENT if kind == PBT_APMRESUMEAUTOMATIC => send(Event::Resumed),
        SERVICE_CONTROL_SESSIONCHANGE
        | SERVICE_CONTROL_POWEREVENT
        | SERVICE_CONTROL_INTERROGATE => (),
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    NO_ERROR
}

/// What a switch of the T1 had to say, if there was one.
fn tell_trace(events: &Sender<Event>) {
    let trace = t1_windows::binding::take_trace();
    if !trace.is_empty() {
        let _ = events.send(Event::Said(trace));
    }
}
struct Real {
    events: Sender<Event>,
    reader: Arc<dyn Reader>,
    stop: Arc<AtomicBool>,
    lines: VecDeque<String>,
}
fn vault() -> Result<Vault, Failure> {
    Vault::open(false)
}
/// An unreadable state needs a password first. No folder means no state yet.
fn policy() -> Policy {
    match vault().and_then(|v| v.load(Record::Tries)) {
        Ok(raw) => Policy::decode(raw.as_ref().map(|r| r.0.as_slice())),
        Err(Failure::Directory) => Policy::default(),
        Err(_) => Policy::locked(),
    }
}
impl World for Real {
    fn begin(&mut self, job: Job) {
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (events, reader) = (self.events.clone(), self.reader.clone());
        let spawned = thread::Builder::new()
            .name("T1 test".into())
            .spawn(move || {
                if job != Job::Test(Trigger::Now) {
                    reader.settle(&stop);
                }

                let mut note = |n: Note| {
                    let _ = events.send(Event::Note(n, sys::screen()));
                };
                let mut show = |stage: Stage, percent: u8| {
                    let _ = events.send(Event::Stage(stage, percent));
                };
                let limits = job.limits();
                let report = match job {
                    Job::Enroll(who) => check::change(reader, Mode::Enroll(who), &stop, &mut show),
                    Job::Tidy => check::change(reader, Mode::Tidy, &stop, &mut show),
                    _ => check::run(reader, &stop, limits, &mut note),
                };
                tell_trace(&events);
                let _ = events.send(Event::Finished(report));
            });
        if spawned.is_err() {
            let _ = self.events.send(Event::Finished(Report::lost()));
        }
    }
    fn cancel(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
    fn recover(&mut self) {
        let events = self.events.clone();
        let spawned = thread::Builder::new()
            .name("Look at the T1".into())
            .spawn(move || {
                let state = std::panic::catch_unwind(|| recovery::recover(false))
                    .unwrap_or(Recovered::Failed);
                tell_trace(&events);
                let _ = events.send(Event::Recovered(state));
            });
        if spawned.is_err() {
            let _ = self.events.send(Event::Recovered(Recovered::Failed));
        }
    }
    fn resume_diagnostics(&mut self) {
        let events = self.events.clone();
        let spawned = thread::Builder::new()
            .name("Diagnostics".into())
            .spawn(move || {
                let running =
                    std::panic::catch_unwind(recovery::resume_diagnostics).unwrap_or(false);
                let _ = events.send(Event::Diagnostics(running));
            });
        if spawned.is_err() {
            let _ = self.events.send(Event::Diagnostics(false));
        }
    }
    fn forget_diagnostics(&mut self) {
        recovery::forget_diagnostics();
    }
    fn queued(&self) -> Option<Trigger> {
        sys::queued()
    }
    fn queue(&mut self, next: Option<Trigger>) -> bool {
        sys::queue(next)
    }
    fn save_guard(&mut self, value: u32) {
        if !sys::save_guard(value) {
            self.log("The protection state could not be saved.");
        }
    }
    fn preparing(&mut self) -> bool {
        sys::preparing()
    }
    fn prepared(&mut self) {
        sys::prepared();
    }
    fn linked(&self) -> bool {
        t1_windows::binding::linked() == Ok(true)
    }
    fn log(&mut self, line: &str) {
        let line = format!("{}  {line}", sys::clock());
        // Before the first finger there is no protected folder. Keep the
        // lines in memory then, never in a folder others could prepare.
        if let Ok(vault) = vault() {
            let _ = vault.log(&line);
        }
        if self.lines.len() == 200 {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }
    fn history(&self) -> String {
        let saved = vault().map(|v| v.read_log());
        match saved {
            Ok(text) if !text.is_empty() => {
                let lines: Vec<_> = text.lines().collect();
                lines[lines.len().saturating_sub(200)..].join("\n")
            }
            _ => self.lines.iter().cloned().collect::<Vec<_>>().join("\n"),
        }
    }
    fn screen(&self) -> Screen {
        sys::screen()
    }
    fn save_policy(&mut self, policy: &Policy) -> bool {
        vault().is_ok_and(|v| v.save(Record::Tries, &policy.encode(), true).is_ok())
    }
    fn fingers(&self) -> Option<Vec<String>> {
        match vault() {
            Ok(vault) => biometric::fingers(&vault).ok(),
            Err(Failure::Directory) => Some(Vec::new()),
            Err(_) => None,
        }
    }
    fn passwords(&self) -> Vec<String> {
        vault().map_or(Vec::new(), |vault| passwords::all(&vault).people())
    }
    fn exists(&self, who: &str) -> bool {
        account::names(who).is_some()
    }
    fn set_password(&mut self, new: Stored) -> Result<(), &'static str> {
        if let Err((why, error)) = new.accepted() {
            let kind = people::account(&new.sid).map_or("unknown", |one| {
                if one.online { "Microsoft" } else { "local" }
            });
            self.log(&format!(
                "Windows did not confirm a password ({kind} account, error {error})."
            ));
            return Err(why);
        }
        let vault = vault().map_err(|_| passwords::FAILED)?;
        passwords::store(&vault, new)
    }
    fn remove(&mut self, who: &str) -> Result<(), &'static str> {
        let vault = vault().map_err(|_| FAILED)?;
        // Each of the two is enough to keep them out, so do both, whatever happens.
        let password = passwords::remove(&vault, who);
        biometric::disown(&vault, who).map_err(|_| FAILED)?;
        password
    }
    fn remove_finger(&mut self, finger: &Finger) -> Result<(), &'static str> {
        let vault = vault().map_err(|_| FAILED)?;
        biometric::disown_finger(&vault, &finger.who, finger.number).map_err(|_| FAILED)
    }
    fn forget_passwords(&mut self) -> bool {
        match vault() {
            Ok(vault) => vault.delete(Record::Password).is_ok(),
            Err(Failure::Directory) => true,
            Err(_) => false,
        }
    }
    fn credential(&mut self, who: &str) -> Option<Secret> {
        passwords::all(&vault().ok()?).get(who)?.credential()
    }
    fn person_of(&self, session: u32) -> Option<String> {
        account::session_user(session)
    }
    fn console(&self) -> Option<u32> {
        account::console_session()
    }
    fn show_tile_for(&mut self, people: &[String]) -> bool {
        sys::show_tile_for(people)
    }
    fn tile_works(&mut self) {
        if sys::tile_was_off() {
            self.log("The tile had switched itself off. It is back at the next sign-in screen.");
        }
        if !sys::tile_works() {
            self.log("The tile's counter could not be reset.");
        }
    }
    fn finger_works(&mut self) {
        sys::save_sign_in();
    }
    fn tile_installed(&self) -> bool {
        tile::state() != Tile::Off
    }
}
/// Ask Windows for enough time to return the T1 during a shutdown.
fn request_shutdown_time() {
    let info = SERVICE_PRESHUTDOWN_INFO {
        dwPreshutdownTimeout: 60_000,
    };
    // SAFETY: this service only, one documented setting. If it fails, the
    // default time applies and the next start repairs an unfinished switch.
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return;
        }
        let service = OpenServiceW(manager, name().as_ptr(), SERVICE_CHANGE_CONFIG);
        if !service.is_null() {
            ChangeServiceConfig2W(
                service,
                SERVICE_CONFIG_PRESHUTDOWN_INFO,
                (&raw const info).cast(),
            );
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
    }
}
fn body() -> u32 {
    if t1_windows::vault::require_local_system().is_err() {
        return 1;
    }
    // Before anything else can save a record.
    if let Ok(vault) = vault() {
        vault.sweep();
    }
    old::adopt();
    let (events, inbox) = mpsc::channel();
    if EVENTS.set(events.clone()).is_err() {
        return 2;
    }
    let Ok(stop) = Stop::new().map(Arc::new) else {
        return 3;
    };
    let Ok(server) = Server::new(stop.clone()) else {
        return 4;
    };
    let ask = events.clone();
    let halted = Arc::new(AtomicBool::new(false));
    let flag = halted.clone();
    let control = thread::Builder::new()
        .name("Control".into())
        .spawn(move || {
            let refused = |why: &str| Message::new(REFUSED, why.as_bytes());
            server.serve(
                || flag.load(Ordering::Acquire),
                |request| {
                    let (tx, rx) = mpsc::channel();
                    if ask.send(Event::Ask(request, tx)).is_err() {
                        return refused("The service is stopping.");
                    }
                    rx.recv_timeout(Duration::from_secs(60))
                        .unwrap_or_else(|_| refused("The service did not answer in time."))
                },
            );
        });
    let Ok(control) = control else {
        return 5;
    };
    // Without this channel only Touch ID sign-in is off. Tests still work.
    let (ask, flag) = (events.clone(), halted.clone());
    let sign_in = Server::sign_in(stop.clone()).ok().and_then(|server| {
        let serve = move || {
            let halted = || flag.load(Ordering::Acquire);
            let mut attempt = 0;
            server.serve_links(halted, |link| {
                attempt += 1;
                let entitled = |link: &Link| account::is_sign_in_screen(link.handle());
                signin::attend(link, attempt, entitled, halted, |event| {
                    let _ = ask.send(event);
                });
            });
        };
        let thread = thread::Builder::new().name("Sign-in".into());
        thread.spawn(serve).ok()
    });
    let ask = events.clone();
    let bar = keeper::start(halted.clone(), move |line| {
        let _ = ask.send(Event::Said(line));
    });
    let mut world = Real {
        events,
        reader: Arc::new(T1),
        stop: Arc::default(),
        lines: VecDeque::new(),
    };
    world.recover();
    report(SERVICE_RUNNING, 0);
    request_shutdown_time();
    let mut host = Host::new(world, Guard::restore(sys::guard()), policy());
    host.publish();
    if sign_in.is_none() {
        host.world
            .log("The sign-in channel could not be opened. Touch ID sign-in is off.");
    }
    if bar.is_none() {
        host.world.log("The Touch Bar helper could not be started.");
    }
    while !host.done() {
        host.tick(Instant::now());
        match inbox.recv_timeout(Duration::from_secs(2)) {
            Ok(event) => host.handle(event),
            Err(_) if host.stopping() => report(SERVICE_STOP_PENDING, 0),
            Err(_) => (),
        }
    }
    halted.store(true, Ordering::Release);
    stop.set();
    if let Some(bar) = bar {
        let _ = bar.join();
    }
    host.world.log("Service stopped.");
    let _ = control.join();
    if let Some(sign_in) = sign_in {
        let _ = sign_in.join();
    }
    0
}
unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    // SAFETY: a static handler for this service, without a context pointer.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(name().as_ptr(), Some(control), null()) };
    if handle.is_null() {
        return;
    }
    HANDLE.store(handle, Ordering::Release);
    report(SERVICE_START_PENDING, 0);
    let code = std::panic::catch_unwind(body).unwrap_or(99);
    report(SERVICE_STOPPED, code);
}
/// False if the program was started by hand instead of by Windows.
pub fn dispatch() -> bool {
    let mut name = name();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: a terminated table that outlives this blocking call.
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) != 0 }
}
/// Process ID of the running service, for the administrator tool.
pub fn running() -> Option<u32> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    // SAFETY: query access to this one service, with a matching buffer.
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return None;
        }
        let service = OpenServiceW(manager, name().as_ptr(), SERVICE_QUERY_STATUS);
        let ok = !service.is_null()
            && QueryServiceStatusEx(
                service,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &mut needed,
            ) != 0;
        if !service.is_null() {
            CloseServiceHandle(service);
        }
        CloseServiceHandle(manager);
        (ok && status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0)
            .then_some(status.dwProcessId)
    }
}
