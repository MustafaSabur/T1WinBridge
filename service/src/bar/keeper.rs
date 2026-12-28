//! The service's part: keep one Touch Bar helper running in the session on the screen, as long
//! as the T1 stays in full mode.
use super::{DONE, UNLINKED, WORD};
use std::{
    env, io,
    io::{BufRead, BufReader},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use t1_windows::{
    home::{self, Home},
    touchbar::{self, Holder},
};
use windows_sys::{
    Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_OBJECT_0},
        Security::{
            DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
            TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
            TokenPrimary, TokenSessionId,
        },
        System::{Pipes::CreatePipe, RemoteDesktop::WTSGetActiveConsoleSessionId, Threading::*},
    },
    core::w,
};

/// How Windows ends the programs of a session when the user signs out or the Mac goes off.
const SESSION_OVER: u32 = 0x4001_0004;

/// What the service does for the Touch Bar. Simulated in the tests.
trait Stage {
    type Helper;
    /// The session on the screen, if the Touch Bar is this program's to draw.
    fn wanted(&self) -> Option<u32>;
    fn start(&mut self, session: u32) -> io::Result<Self::Helper>;
    /// Its exit code, once it ended.
    fn ended(&self, helper: &Self::Helper) -> Option<u32>;
    fn stop(&mut self, helper: Self::Helper);
    /// Get the drivers back.
    fn mend(&mut self) -> Holder;
    fn say(&mut self, line: &str);
}
struct Keeper<S: Stage> {
    stage: S,
    helper: Option<(u32, S::Helper)>,
    /// How often it ended without being asked to, or did not start.
    trouble: u32,
    started: Instant,
    next: Instant,
}
impl<S: Stage> Keeper<S> {
    /// A helper that ran this long was fine.
    const FINE: Duration = Duration::from_secs(120);
    const SOON: Duration = Duration::from_secs(2);
    fn new(stage: S, now: Instant) -> Self {
        Self {
            stage,
            helper: None,
            trouble: 0,
            started: now,
            next: now,
        }
    }
    fn wait_longer(&mut self, now: Instant) {
        let seconds = 1u64 << self.trouble.min(9);
        self.trouble += 1;
        self.next = now + Duration::from_secs(seconds);
    }
    fn look(&mut self, now: Instant) {
        let wanted = self.stage.wanted();
        if let Some((session, helper)) = self.helper.take() {
            if let Some(code) = self.stage.ended(&helper) {
                self.ended(now, code, wanted.is_some());
            } else if wanted == Some(session) {
                self.helper = Some((session, helper));
            } else {
                self.stage.stop(helper);
                // Another user, not trouble.
                self.next = now;
            }
        }
        if let Some(session) = wanted
            && self.helper.is_none()
            && now >= self.next
        {
            match self.stage.start(session) {
                Ok(helper) => {
                    self.started = now;
                    self.helper = Some((session, helper));
                }
                Err(why) => {
                    if self.trouble == 0 {
                        let line = format!("The Touch Bar helper did not start: {why}.");
                        self.stage.say(&line);
                    }
                    self.wait_longer(now);
                }
            }
        }
    }
    fn ended(&mut self, now: Instant, code: u32, wanted: bool) {
        if now.saturating_duration_since(self.started) >= Self::FINE {
            self.trouble = 0;
        }
        if code == SESSION_OVER {
            self.next = now + Self::SOON;
            return;
        }
        if code == u32::from(UNLINKED) && wanted {
            let line = match self.stage.mend() {
                Holder::Ours => "Windows had another driver for the Touch Bar. That was put right.",
                Holder::Other => {
                    "Windows has another driver for the Touch Bar. Run: t1winbridge repair"
                }
                // The sensor is in use, or the T1 is away for a moment. That is no trouble.
                Holder::Unclear => {
                    self.next = now + Self::SOON;
                    return;
                }
            };
            // Only the first few times. It would fill the log.
            if self.trouble <= 2 {
                self.stage.say(line);
            }
        } else if code != u32::from(DONE) && self.trouble == 0 {
            let line = format!("The Touch Bar helper ended with code {code}. It starts again.");
            self.stage.say(&line);
        }
        self.wait_longer(now);
    }
    fn close(&mut self) {
        if let Some((_, helper)) = self.helper.take() {
            self.stage.stop(helper);
        }
    }
}

struct Helper {
    process: OwnedHandle,
    /// Closing it asks the helper to stop.
    stdin: Option<OwnedHandle>,
    reader: Option<JoinHandle<()>>,
}
struct Real<F> {
    log: Arc<F>,
}
impl<F: Fn(String) + Send + Sync + 'static> Stage for Real<F> {
    type Helper = Helper;
    fn wanted(&self) -> Option<u32> {
        if home::read() != Some(Home::Full) {
            return None;
        }
        // SAFETY: a plain question. All ones means that it is changing right now.
        Some(unsafe { WTSGetActiveConsoleSessionId() }).filter(|s| *s != u32::MAX)
    }
    fn start(&mut self, session: u32) -> io::Result<Helper> {
        let (process, stdin, stdout) = launch(session)?;
        let log = self.log.clone();
        let reader = thread::Builder::new()
            .name("Touch Bar log".into())
            .spawn(move || {
                let lines = BufReader::new(std::fs::File::from(stdout)).lines();
                // Far more than it says in months.
                for line in lines.map_while(Result::ok).take(500) {
                    log(line);
                }
            })
            .ok();
        Ok(Helper {
            process,
            stdin: Some(stdin),
            reader,
        })
    }
    fn ended(&self, helper: &Helper) -> Option<u32> {
        let mut code = 0;
        // SAFETY: a process handle of our own.
        unsafe {
            let over = WaitForSingleObject(helper.process.as_raw_handle(), 0) == WAIT_OBJECT_0;
            (over && GetExitCodeProcess(helper.process.as_raw_handle(), &mut code) != 0)
                .then_some(code)
        }
    }
    fn stop(&mut self, mut helper: Helper) {
        drop(helper.stdin.take());
        // SAFETY: only our own helper, and only if it does not listen any more.
        unsafe {
            let process = helper.process.as_raw_handle();
            if WaitForSingleObject(process, 4000) != WAIT_OBJECT_0 {
                TerminateProcess(process, 1);
                WaitForSingleObject(process, 1000);
            }
        }
        if let Some(reader) = helper.reader.take() {
            let _ = reader.join();
        }
    }
    fn mend(&mut self) -> Holder {
        touchbar::mend()
    }
    fn say(&mut self, line: &str) {
        (self.log)(line.into());
    }
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
/// A pipe with one end that the helper inherits. `read`: which end that is.
fn pipe(inherit_read: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: two new handles with one owner each.
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), 0))?;
        let ends = (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        );
        let theirs = if inherit_read { &ends.0 } else { &ends.1 };
        let theirs = theirs.as_raw_handle();
        check(SetHandleInformation(
            theirs,
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        ))?;
        Ok(ends)
    }
}
/// This service's own rights, in another session.
fn token_for(session: u32) -> io::Result<OwnedHandle> {
    let (mut raw, mut copy) = (null_mut(), null_mut());
    // SAFETY: two new token handles with one owner each. The session is one DWORD.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut raw,
        ))?;
        let own = OwnedHandle::from_raw_handle(raw);
        check(DuplicateTokenEx(
            own.as_raw_handle(),
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            null(),
            SecurityImpersonation,
            TokenPrimary,
            &mut copy,
        ))?;
        let token = OwnedHandle::from_raw_handle(copy);
        check(SetTokenInformation(
            token.as_raw_handle(),
            TokenSessionId,
            (&raw const session).cast(),
            4,
        ))?;
        Ok(token)
    }
}
/// Start this same program as the helper. Returns its process, and our ends of the pipes.
fn launch(session: u32) -> io::Result<(OwnedHandle, OwnedHandle, OwnedHandle)> {
    let program = env::current_exe()?;
    let text = |s: String| -> Vec<u16> { s.encode_utf16().chain([0]).collect() };
    let mut command = text(format!("\"{}\" {WORD}", program.display()));
    let program = text(program.display().to_string());
    let token = token_for(session)?;
    let (their_in, stdin) = pipe(true)?;
    let (stdout, their_out) = pipe(false)?;
    // Nothing else of this service may be open in the helper.
    let theirs: [HANDLE; 2] = [their_in.as_raw_handle(), their_out.as_raw_handle()];
    let mut store = [0usize; 32];
    let list: LPPROC_THREAD_ATTRIBUTE_LIST = store.as_mut_ptr().cast();
    let mut size = size_of_val(&store);
    let mut desktop = text(r"winsta0\default".into());
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    info.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = theirs[0];
    info.StartupInfo.hStdOutput = theirs[1];
    info.StartupInfo.hStdError = theirs[1];
    info.lpAttributeList = list;
    let mut made = PROCESS_INFORMATION::default();
    // SAFETY: a list for one attribute in an aligned buffer with its size, terminated text, and
    // everything lives until the helper was started.
    unsafe {
        check(InitializeProcThreadAttributeList(list, 1, 0, &mut size))?;
        let done = check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            theirs.as_ptr().cast(),
            size_of_val(&theirs),
            null_mut(),
            null(),
        ))
        .and_then(|()| {
            check(CreateProcessAsUserW(
                token.as_raw_handle(),
                program.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                null(),
                w!("C:\\"),
                (&raw const info).cast(),
                &mut made,
            ))
        });
        DeleteProcThreadAttributeList(list);
        done?;
        drop(OwnedHandle::from_raw_handle(made.hThread));
        let process = OwnedHandle::from_raw_handle(made.hProcess);
        Ok((process, stdin, stdout))
    }
}

/// Runs until `stop`. Each line for the log goes to `log`.
pub fn start(
    stop: Arc<AtomicBool>,
    log: impl Fn(String) + Send + Sync + 'static,
) -> Option<JoinHandle<()>> {
    let work = move || {
        let mut keeper = Keeper::new(Real { log: Arc::new(log) }, Instant::now());
        while !stop.load(Ordering::Acquire) {
            keeper.look(Instant::now());
            for _ in 0..5 {
                if !stop.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
        keeper.close();
    };
    let thread = thread::Builder::new().name("Touch Bar".into());
    thread.spawn(work).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fake {
        wanted: Option<u32>,
        /// What the running helper ended with.
        code: Cell<Option<u32>>,
        calls: Vec<String>,
        mends: Holder,
        refuses: bool,
    }
    impl Default for Fake {
        fn default() -> Self {
            Self {
                wanted: None,
                code: Cell::new(None),
                calls: Vec::new(),
                mends: Holder::Ours,
                refuses: false,
            }
        }
    }
    impl Stage for Fake {
        type Helper = u32;
        fn wanted(&self) -> Option<u32> {
            self.wanted
        }
        fn start(&mut self, session: u32) -> io::Result<u32> {
            self.calls.push(format!("start {session}"));
            if self.refuses {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(session)
        }
        fn ended(&self, _: &u32) -> Option<u32> {
            self.code.take()
        }
        fn stop(&mut self, helper: u32) {
            self.calls.push(format!("stop {helper}"));
        }
        fn mend(&mut self) -> Holder {
            self.calls.push("mend".into());
            self.mends
        }
        fn say(&mut self, line: &str) {
            self.calls
                .push(line.split(' ').take(4).collect::<Vec<_>>().join(" "));
        }
    }
    fn keeper(stage: Fake) -> (Keeper<Fake>, impl Fn(u64) -> Instant) {
        let now = Instant::now();
        (Keeper::new(stage, now), move |s| {
            now + Duration::from_secs(s)
        })
    }
    impl Keeper<Fake> {
        fn calls(&mut self) -> String {
            std::mem::take(&mut self.stage.calls).join(", ")
        }
    }

    #[test]
    fn it_follows_the_session_on_the_screen() {
        let (mut k, at) = keeper(Fake::default());
        k.look(at(0));
        assert_eq!(k.calls(), "");
        k.stage.wanted = Some(1);
        k.look(at(1));
        k.look(at(2));
        assert_eq!(k.calls(), "start 1");
        k.stage.wanted = Some(2);
        k.look(at(3));
        assert_eq!(k.calls(), "stop 1, start 2");
        // The T1 goes back to Boot Camp mode.
        k.stage.wanted = None;
        k.look(at(4));
        k.look(at(5));
        k.close();
        assert_eq!(k.calls(), "stop 2");
        k.stage.wanted = Some(2);
        k.look(at(6));
        k.close();
        assert_eq!(k.calls(), "start 2, stop 2");
    }
    #[test]
    fn a_helper_that_ends_comes_back_ever_more_slowly() {
        let (mut k, at) = keeper(Fake {
            wanted: Some(1),
            ..Fake::default()
        });
        let mut starts = Vec::new();
        for s in 0..40 {
            k.look(at(s));
            if k.calls().contains("start") {
                starts.push(s);
                k.stage.code.set(Some(1));
            }
        }
        assert_eq!(starts, [0, 2, 5, 10, 19, 36]);
        // It ran for long, so this counts as new.
        k.stage.code.set(None);
        k.look(at(2000));
        k.calls();
        k.look(at(3000));
        k.stage.code.set(Some(1));
        k.look(at(3001));
        assert_eq!(k.calls(), "The Touch Bar helper");
        k.look(at(3002));
        assert_eq!(k.calls(), "start 1");
    }
    #[test]
    fn lost_drivers_are_put_right() {
        for mends in [Holder::Ours, Holder::Other] {
            let (mut k, at) = keeper(Fake {
                wanted: Some(1),
                mends,
                ..Fake::default()
            });
            k.look(at(0));
            k.stage.code.set(Some(UNLINKED.into()));
            k.look(at(1));
            let line = if mends == Holder::Ours { "had" } else { "has" };
            let want = format!("start 1, mend, Windows {line} another driver");
            assert_eq!(k.calls(), want);
        }
        // The sensor is in use just then. It is never put off for long.
        let (mut k, at) = keeper(Fake {
            wanted: Some(1),
            mends: Holder::Unclear,
            ..Fake::default()
        });
        for n in 0..20 {
            k.look(at(n * 3));
            k.stage.code.set(Some(UNLINKED.into()));
            k.look(at(n * 3 + 1));
            assert_eq!(k.calls(), "start 1, mend");
        }
        // Not when it is not ours to draw any more.
        let (mut k, at) = keeper(Fake {
            wanted: Some(1),
            ..Fake::default()
        });
        k.look(at(0));
        k.stage.wanted = None;
        k.stage.code.set(Some(DONE.into()));
        k.look(at(1));
        assert_eq!(k.calls(), "start 1");
    }
    #[test]
    fn a_sign_out_is_no_trouble() {
        let (mut k, at) = keeper(Fake {
            wanted: Some(1),
            ..Fake::default()
        });
        for n in 0..5 {
            k.look(at(n * 3));
            k.stage.code.set(Some(SESSION_OVER));
            k.look(at(n * 3 + 1));
            assert_eq!(k.calls(), "start 1");
        }
    }
    #[test]
    fn a_failed_start_is_told_once() {
        let (mut k, at) = keeper(Fake {
            wanted: Some(1),
            refuses: true,
            ..Fake::default()
        });
        for s in 0..4 {
            k.look(at(s));
        }
        assert_eq!(k.calls(), "start 1, The Touch Bar helper, start 1, start 1");
    }
}
