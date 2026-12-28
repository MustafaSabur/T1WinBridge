//! The service's two channels, never reachable over the network:
//! control, for SYSTEM and elevated administrators, and sign-in, for SYSTEM
//! only. The caller always checks that the real service is at the other end.
use crate::{PIPE, SIGN_IN_PIPE, signin::Line, wire::Message};
use std::{
    fs::{File, OpenOptions},
    io::{Error, ErrorKind, Read, Result, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
            LocalFree, WAIT_OBJECT_0,
        },
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
            SECURITY_IDENTIFICATION, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::*,
            Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
        },
    },
    core::{PCWSTR, w},
};

const BUFFER: u32 = 64 * 1024;
const PATIENCE: u32 = 10_000;

fn event() -> Result<OwnedHandle> {
    // SAFETY: an unnamed, manual-reset event with default security.
    let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
    if raw.is_null() {
        return Err(Error::last_os_error());
    }
    // SAFETY: a new handle with one owner.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}
/// Wakes the server out of any wait.
pub struct Stop(OwnedHandle);
impl Stop {
    pub fn new() -> Result<Self> {
        event().map(Self)
    }
    pub fn set(&self) {
        // SAFETY: a live event handle.
        unsafe {
            SetEvent(self.0.as_raw_handle());
        }
    }
}
pub struct Server {
    pipe: OwnedHandle,
    ready: OwnedHandle,
    stop: std::sync::Arc<Stop>,
}
impl Server {
    /// SYSTEM and administrators only.
    pub fn new(stop: std::sync::Arc<Stop>) -> Result<Self> {
        let access = w!("O:SYG:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)");
        Self::create(PIPE, access, stop)
    }
    /// SYSTEM only. The Windows sign-in screen runs as SYSTEM.
    pub fn sign_in(stop: std::sync::Arc<Stop>) -> Result<Self> {
        Self::create(SIGN_IN_PIPE, w!("O:SYG:SYD:P(A;;GA;;;SY)"), stop)
    }
    pub(crate) fn create(name: &str, access: PCWSTR, stop: std::sync::Arc<Stop>) -> Result<Self> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut sd = null_mut();
        // SAFETY: a constant access descriptor from this file, freed once. The
        // first-instance flag fails if any other program took the name.
        let raw = unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                access,
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(Error::last_os_error());
            }
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            let raw = CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                &attributes,
            );
            let error = Error::last_os_error();
            LocalFree(sd);
            if raw == INVALID_HANDLE_VALUE {
                return Err(error);
            }
            raw
        };
        Ok(Self {
            // SAFETY: a new handle with one owner.
            pipe: unsafe { OwnedHandle::from_raw_handle(raw) },
            ready: event()?,
            stop,
        })
    }
    /// Run one overlapped call to its end. It never outlives this function.
    fn io(
        &self,
        patience: u32,
        begin: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> Result<usize> {
        let pipe = self.pipe.as_raw_handle();
        let mut state = OVERLAPPED {
            hEvent: self.ready.as_raw_handle(),
            ..Default::default()
        };
        let mut count = 0;
        // SAFETY: `state` and the caller's buffer stay alive until the final
        // GetOverlappedResult has waited for the operation to end.
        unsafe {
            if begin(pipe, &mut state) == 0 {
                let error = Error::last_os_error();
                match error.raw_os_error().map(|e| e as u32) {
                    Some(ERROR_IO_PENDING) => (),
                    Some(ERROR_PIPE_CONNECTED) => return Ok(0),
                    _ => return Err(error),
                }
            }
            let handles = [state.hEvent, self.stop.0.as_raw_handle()];
            let finished = WaitForMultipleObjects(2, handles.as_ptr(), 0, patience);
            if finished != WAIT_OBJECT_0 {
                CancelIoEx(pipe, &state);
            }
            if GetOverlappedResult(pipe, &state, &mut count, 1) == 0 {
                return Err(Error::last_os_error());
            }
            if finished != WAIT_OBJECT_0 {
                return Err(ErrorKind::Interrupted.into());
            }
        }
        Ok(count as usize)
    }
    /// One request and one answer per caller.
    pub fn serve(&self, stopping: impl Fn() -> bool, mut answer: impl FnMut(Message) -> Message) {
        self.serve_links(stopping, |link| {
            if let Ok(request) = Message::read(link) {
                let _ = answer(request).write(link);
                // Wait for the caller to hang up, so it can read it all.
                let _ = link.read(&mut [0]);
            }
        });
    }
    /// Serve callers one at a time until `Stop` is set.
    pub fn serve_links(&self, stopping: impl Fn() -> bool, mut talk: impl FnMut(&mut Link)) {
        while !stopping() {
            // SAFETY: the overlapped structure belongs to `io`.
            let connected = self.io(INFINITE, |pipe, state| unsafe {
                ConnectNamedPipe(pipe, state)
            });
            if connected.is_ok() {
                talk(&mut Link(self));
            } else if !stopping() {
                thread::sleep(Duration::from_millis(200));
            }
            // SAFETY: our own pipe. This frees the single instance again.
            unsafe {
                DisconnectNamedPipe(self.pipe.as_raw_handle());
            }
        }
    }
}
pub struct Link<'a>(&'a Server);
impl Link<'_> {
    pub fn handle(&self) -> BorrowedHandle<'_> {
        self.0.pipe.as_handle()
    }
}
impl Line for Link<'_> {
    fn gone(&self) -> bool {
        // SAFETY: only asks for the state of our own pipe, reads nothing.
        unsafe {
            PeekNamedPipe(
                self.handle().as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
            ) == 0
        }
    }
}
impl Read for Link<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        let size = buffer.len().min(BUFFER as usize) as u32;
        // SAFETY: the size never exceeds the buffer, which outlives the call.
        self.0.io(PATIENCE, |pipe, state| unsafe {
            ReadFile(pipe, buffer.as_mut_ptr(), size, null_mut(), state)
        })
    }
}
impl Write for Link<'_> {
    fn write(&mut self, buffer: &[u8]) -> Result<usize> {
        let size = buffer.len().min(BUFFER as usize) as u32;
        // SAFETY: as above, with a read-only buffer.
        self.0.io(PATIENCE, |pipe, state| unsafe {
            WriteFile(pipe, buffer.as_ptr(), size, null_mut(), state)
        })
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn open(name: &str) -> Result<File> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        // The service may identify this caller but not act on its behalf.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(name);
        match file {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && Instant::now() < end => {
                thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}
/// Send one request. `service` is the process Windows started as the service.
pub fn call(service: u32, request: &Message) -> Result<Message> {
    call_at(PIPE, service, request)
}
fn call_at(name: &str, service: u32, request: &Message) -> Result<Message> {
    let mut file = open(name)?;
    let mut pid = 0;
    // SAFETY: a live client handle and a writable u32.
    let known = unsafe { GetNamedPipeServerProcessId(file.as_raw_handle(), &mut pid) } != 0;
    if !known || pid == 0 || pid != service {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "another program answered in its place",
        ));
    }
    request.write(&mut file)?;
    Message::read(&mut file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    /// A private pipe inside this test program, open to its own account only.
    struct Rig {
        name: String,
        stop: Arc<Stop>,
        halted: Arc<AtomicBool>,
        seen: Arc<AtomicUsize>,
        thread: Option<thread::JoinHandle<()>>,
    }
    fn server(name: &str, stop: Arc<Stop>) -> Result<Server> {
        Server::create(name, w!("D:P(A;;GA;;;OW)"), stop)
    }
    impl Rig {
        fn new(label: &str) -> Self {
            let name = format!(r"\\.\pipe\T1WinBridge.Test.{}.{label}", std::process::id());
            let stop = Arc::new(Stop::new().unwrap());
            let (halted, seen) = (Arc::<AtomicBool>::default(), Arc::<AtomicUsize>::default());
            let server = server(&name, stop.clone()).unwrap();
            let (flag, count) = (halted.clone(), seen.clone());
            let thread = thread::spawn(move || {
                server.serve(
                    || flag.load(Ordering::Acquire),
                    |request| {
                        count.fetch_add(1, Ordering::AcqRel);
                        request
                    },
                );
            });
            Self {
                name,
                stop,
                halted,
                seen,
                thread: Some(thread),
            }
        }
        fn finish(&mut self) -> Duration {
            let start = Instant::now();
            self.halted.store(true, Ordering::Release);
            self.stop.set();
            self.thread.take().unwrap().join().unwrap();
            start.elapsed()
        }
    }
    const QUICK: Duration = Duration::from_secs(3);

    #[test]
    fn several_callers_get_complete_answers() {
        let mut rig = Rig::new("echo");
        // One is larger than the pipe's buffer, like a long log.
        for size in [0, 1, 300_000, 5] {
            let body: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let sent = Message::new(17, &body);
            let back = call_at(&rig.name, std::process::id(), &sent).unwrap();
            assert_eq!(back.kind, 17);
            assert!(back.body.0 == body, "size {size}");
        }
        assert_eq!(rig.seen.load(Ordering::Acquire), 4);
        assert!(rig.finish() < QUICK);
    }
    #[test]
    fn nothing_is_sent_to_a_program_that_is_not_the_service() {
        let mut rig = Rig::new("imposter");
        let other = std::process::id() + 1;
        let sent = Message::new(17, b"body");
        assert!(call_at(&rig.name, other, &sent).is_err());
        assert!(rig.finish() < QUICK);
        assert_eq!(rig.seen.load(Ordering::Acquire), 0);
    }
    #[test]
    fn a_silent_caller_cannot_keep_the_service_from_stopping() {
        let mut rig = Rig::new("silent");
        let _silent = open(&rig.name).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(rig.finish() < QUICK);
    }
    #[test]
    fn a_taken_name_is_an_error() {
        let mut rig = Rig::new("taken");
        let stop = Arc::new(Stop::new().unwrap());
        assert!(server(&rig.name, stop).is_err());
        assert!(rig.finish() < QUICK);
    }
}
