//! Boot Camp's own program, `Bootcamp.exe`. While a user is signed in, it keeps the T1's light
//! sensor open. Then Windows does not restart the T1, and wants a restart of the Mac instead.
//! So it is closed right before a switch, and started again when the T1 is no longer in use, for
//! the same user and with the same rights. If that does not work, it is back at the next
//! sign-in. Until then the keyboard light is set by this program, and nothing else is missing.
use crate::{binding::access::note, pnp::wide};
use std::{
    ffi::OsString,
    io,
    mem::{size_of, take},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Mutex, MutexGuard},
    thread,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Security::{
        AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, SE_DEBUG_NAME,
        SE_PRIVILEGE_ENABLED, SecurityImpersonation, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_PRIVILEGES,
        TOKEN_QUERY, TokenPrimary,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessWithTokenW,
            GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
            PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE, QueryFullProcessImageNameW, STARTUPINFOW, TerminateProcess,
            WaitForSingleObject,
        },
    },
};

const PROGRAM: &str = "Bootcamp.exe";
/// For it to be gone.
const CLOSES: u32 = 3000;
/// The light sensor is back a moment after the T1. The program looks for it when it starts.
const SENSOR: Duration = Duration::from_secs(1);

struct State {
    guards: usize,
    closed: Vec<Closed>,
}
static STATE: Mutex<State> = Mutex::new(State {
    guards: 0,
    closed: Vec::new(),
});
fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}
/// Around everything that can switch the T1. When the last one goes, the program is started
/// again, if it had to be closed.
pub(crate) struct Aside(());
impl Aside {
    pub fn new() -> Self {
        state().guards += 1;
        Self(())
    }
}
impl Drop for Aside {
    fn drop(&mut self) {
        let closed = {
            let mut state = state();
            state.guards -= 1;
            if state.guards > 0 {
                return;
            }
            take(&mut state.closed)
        };
        if closed.is_empty() {
            return;
        }
        thread::sleep(SENSOR);
        for one in closed {
            // Someone who just signed in has it already.
            if find(PROGRAM).iter().any(|p| p.1 == Some(one.session)) {
                continue;
            }
            note(&match one.start() {
                Ok(()) => format!("{PROGRAM} started again."),
                Err(why) => format!("{PROGRAM} comes back at the next sign-in: {why}."),
            });
        }
    }
}
/// Right before the T1 is restarted. Does nothing without an `Aside`. False if one still runs.
pub(crate) fn step_aside() -> bool {
    let mut state = state();
    if state.guards == 0 {
        return true;
    }
    // Only administrators can put something there.
    let place = std::env::var_os("ProgramFiles").unwrap_or(r"C:\Program Files".into());
    let right = CloseOthers::new();
    let (closed, all) = close(PROGRAM, Path::new(&place));
    drop(right);
    if !closed.is_empty() {
        note(&format!("{PROGRAM} closed for the switch."));
    }
    if !all {
        note(&format!("{PROGRAM} could not be closed."));
    }
    state.closed.extend(closed);
    all
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
/// An administrator's program may close programs of other users, but has to switch that right on.
/// The service has it anyway. Afterwards it is as before.
struct CloseOthers {
    token: OwnedHandle,
    before: TOKEN_PRIVILEGES,
}
impl CloseOthers {
    fn new() -> io::Result<Self> {
        let mut raw = null_mut();
        let mut wanted = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            ..Default::default()
        };
        wanted.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let mut before = TOKEN_PRIVILEGES::default();
        let mut length = 0;
        // SAFETY: this process's own token with one owner, one fixed name, and locals of the size
        // that Windows is told.
        unsafe {
            let rights = TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY;
            check(OpenProcessToken(GetCurrentProcess(), rights, &mut raw))?;
            let token = OwnedHandle::from_raw_handle(raw);
            let which = &mut wanted.Privileges[0].Luid;
            check(LookupPrivilegeValueW(null(), SE_DEBUG_NAME, which))?;
            check(AdjustTokenPrivileges(
                raw,
                0,
                &wanted,
                size_of::<TOKEN_PRIVILEGES>() as u32,
                &mut before,
                &mut length,
            ))?;
            Ok(Self { token, before })
        }
    }
}
impl Drop for CloseOthers {
    fn drop(&mut self) {
        // SAFETY: the same token, and what Windows said it was before.
        unsafe {
            let token = self.token.as_raw_handle();
            AdjustTokenPrivileges(token, 0, &self.before, 0, null_mut(), null_mut());
        }
    }
}
/// Every running program with this file name: its process, and its session if that can be read.
fn find(name: &str) -> Vec<(u32, Option<u32>)> {
    let mut found = Vec::new();
    // SAFETY: a private list, and one entry that says its own size. The name in it ends with a
    // zero, or with the entry.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if list == INVALID_HANDLE_VALUE {
            return found;
        }
        let list = OwnedHandle::from_raw_handle(list);
        let mut one = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(list.as_raw_handle(), &mut one);
        while more != 0 {
            let length = one.szExeFile.iter().position(|u| *u == 0);
            let file = String::from_utf16_lossy(&one.szExeFile[..length.unwrap_or(260)]);
            if file.eq_ignore_ascii_case(name) {
                let mut session = 0;
                let known = ProcessIdToSessionId(one.th32ProcessID, &mut session) != 0;
                found.push((one.th32ProcessID, known.then_some(session)));
            }
            more = Process32NextW(list.as_raw_handle(), &mut one);
        }
    }
    found
}
/// Close every one that is installed below this folder. Also tells whether all of them are gone.
fn close(name: &str, place: &Path) -> (Vec<Closed>, bool) {
    let (mut closed, mut all) = (Vec::new(), true);
    for (pid, session) in find(name) {
        match Closed::close(pid, session, name, place) {
            Ok((one, gone)) => {
                closed.extend(one);
                all &= gone;
            }
            // It ended by itself.
            Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => (),
            Err(_) => all = false,
        }
    }
    (closed, all)
}

/// What it takes to start one of them again.
struct Closed {
    program: PathBuf,
    token: OwnedHandle,
    session: u32,
}
impl Closed {
    /// Returns what it takes, if it can be started again from here, and whether it is gone. One
    /// from another folder is left alone, and nobody waits for it.
    fn close(
        pid: u32,
        session: Option<u32>,
        name: &str,
        place: &Path,
    ) -> io::Result<(Option<Self>, bool)> {
        let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
        // SAFETY: a process handle with one owner. Everything it is asked for goes into a local
        // of the size that Windows is told.
        unsafe {
            let raw = OpenProcess(rights, 0, pid);
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let process = OwnedHandle::from_raw_handle(raw);
            // Before it is gone.
            let token = token_of(&process);
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            check(QueryFullProcessImageNameW(
                raw,
                0,
                path.as_mut_ptr(),
                &mut length,
            ))?;
            let program = PathBuf::from(OsString::from_wide(&path[..length as usize]));
            // The number could belong to another program by now. From here on it cannot change.
            if !is_at(&program, name, place) {
                return Ok((None, true));
            }
            check(TerminateProcess(raw, 0))?;
            let gone = WaitForSingleObject(raw, CLOSES) == WAIT_OBJECT_0;
            let one = token.ok().zip(session).map(|(token, session)| Self {
                program,
                token,
                session,
            });
            if one.is_none() {
                note(&format!("{name} comes back at that user's next sign-in."));
            }
            Ok((one, gone))
        }
    }
    /// As if the same user had started it.
    fn start(&self) -> io::Result<()> {
        let text = |s: &OsString| -> Vec<u16> { s.encode_wide().chain([0]).collect() };
        let mut quoted = OsString::from("\"");
        quoted.push(&self.program);
        quoted.push("\"");
        let mut command = text(&quoted);
        let program = text(&self.program.clone().into());
        let folder = self.program.parent().map(|f| text(&f.into()));
        let folder = folder.as_ref().map_or(null(), |f| f.as_ptr());
        let mut desktop = wide(r"winsta0\default");
        let info = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        let token = self.token.as_raw_handle();
        let mut made = PROCESS_INFORMATION::default();
        let mut own = 0;
        // SAFETY: terminated text and one token that live until the calls are over. The user's
        // own environment is freed once. Each new handle gets one owner.
        unsafe {
            let mut environment = null_mut();
            check(CreateEnvironmentBlock(&mut environment, token, 0))?;
            // Only the service may do it this way.
            let mut done = check(CreateProcessAsUserW(
                token,
                program.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                environment,
                folder,
                &info,
                &mut made,
            ));
            // An administrator's program may do it this way, in its own session.
            if done.is_err()
                && ProcessIdToSessionId(GetCurrentProcessId(), &mut own) != 0
                && own == self.session
            {
                done = check(CreateProcessWithTokenW(
                    token,
                    0,
                    program.as_ptr(),
                    command.as_mut_ptr(),
                    CREATE_UNICODE_ENVIRONMENT,
                    environment,
                    folder,
                    &info,
                    &mut made,
                ));
            }
            DestroyEnvironmentBlock(environment);
            done?;
            drop(OwnedHandle::from_raw_handle(made.hThread));
            drop(OwnedHandle::from_raw_handle(made.hProcess));
        }
        Ok(())
    }
}
fn is_at(program: &Path, name: &str, place: &Path) -> bool {
    let small = |p: &Path| PathBuf::from(p.as_os_str().to_ascii_lowercase());
    let named = program
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(name));
    named && place.is_absolute() && small(program).starts_with(small(place))
}
/// The user and the rights that a process runs with.
fn token_of(process: &OwnedHandle) -> io::Result<OwnedHandle> {
    let (mut raw, mut copy) = (null_mut(), null_mut());
    // SAFETY: two new token handles with one owner each.
    unsafe {
        check(OpenProcessToken(
            process.as_raw_handle(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut raw,
        ))?;
        let its = OwnedHandle::from_raw_handle(raw);
        check(DuplicateTokenEx(
            its.as_raw_handle(),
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
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_program_is_closed_and_remembered() {
        // Any program that runs for a while, under a name nobody else has.
        let name = format!("t1-aside-{}.exe", std::process::id());
        let file = std::env::temp_dir().join(&name);
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        std::fs::copy(ping.join(r"System32\PING.EXE"), &file).unwrap();
        let mut child = Command::new(&file)
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut session = 0;
        // SAFETY: one local DWORD.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
        assert_eq!(find(&name), [(child.id(), Some(session))]);
        let upper = name.to_ascii_uppercase();
        assert_eq!(find(&upper).len(), 1);
        assert!(find(&name[1..]).is_empty());
        // One from another folder is none of its business.
        let place = file.parent().unwrap();
        let (closed, all) = close(&name, &place.join("elsewhere"));
        assert!(closed.is_empty() && all && child.try_wait().unwrap().is_none());

        let (mut closed, all) = close(&upper, place);
        assert!(all && child.try_wait().unwrap().is_some() && find(&name).is_empty());
        let one = closed.pop().unwrap();
        assert!(closed.is_empty() && one.session == session);
        assert_eq!(one.program.file_name().unwrap(), name.as_str());
        // An ordinary account may not start it with another token. An administrator may.
        match one.start() {
            Ok(()) => (),
            Err(why) => assert_eq!(why.raw_os_error(), Some(1314), "{why}"),
        }
        for _ in 0..50 {
            if std::fs::remove_file(&file).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    #[test]
    fn only_the_installed_program_is_meant() {
        let place = Path::new(r"C:\Program Files");
        for (path, meant) in [
            (r"C:\Program Files\Boot Camp\Bootcamp.exe", true),
            (r"c:\PROGRAM FILES\Boot Camp Manager\BOOTCAMP.EXE", true),
            (r"C:\Program Files\Boot Camp\Other.exe", false),
            (r"C:\Program Files (x86)\Boot Camp\Bootcamp.exe", false),
            (r"C:\Users\Someone\Bootcamp.exe", false),
            (r"\\server\share\Bootcamp.exe", false),
        ] {
            assert_eq!(is_at(Path::new(path), PROGRAM, place), meant, "{path}");
        }
        assert!(!is_at(
            Path::new(r"C:\a\Bootcamp.exe"),
            PROGRAM,
            Path::new("")
        ));
    }
    #[test]
    fn the_right_to_close_others_is_given_back() {
        // An ordinary account does not have it. Then nothing changes.
        let first = CloseOthers::new().unwrap();
        let again = CloseOthers::new().unwrap();
        // Switched on already, so there is nothing to put back.
        assert_eq!(again.before.PrivilegeCount, 0);
        let had = first.before.PrivilegeCount;
        drop((again, first));
        assert_eq!(CloseOthers::new().unwrap().before.PrivilegeCount, had);
    }
    #[test]
    fn without_a_guard_nothing_is_closed() {
        assert_eq!(state().guards, 0);
        assert!(step_aside());
        assert!(state().closed.is_empty());
        let outer = Aside::new();
        drop(Aside::new());
        assert_eq!(state().guards, 1);
        drop(outer);
        assert_eq!(state().guards, 0);
    }
}
