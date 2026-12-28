//! The background service as Windows sees it: create, start, stop, delete.
use crate::{SERVICE, owner::Done};
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
        System::Services::*,
    },
    core::w,
};

const DELETE: u32 = 0x0001_0000;
const ACCESS: u32 = SERVICE_QUERY_STATUS
    | SERVICE_CHANGE_CONFIG
    // Windows wants this too for the setting that starts it again after a crash.
    | SERVICE_START
    | SERVICE_STOP
    | DELETE;

struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by this program, closed once.
        unsafe { CloseServiceHandle(self.0) };
    }
}
fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}
fn error() -> u32 {
    // SAFETY: reads this thread's last error.
    unsafe { GetLastError() }
}
fn manager(access: u32) -> Done<Handle> {
    // SAFETY: this computer's own service list.
    let raw = unsafe { OpenSCManagerW(null(), null(), access) };
    if raw.is_null() {
        return Err("Administrator rights are needed to change the service.".into());
    }
    Ok(Handle(raw))
}

pub struct Service(Handle);
impl Service {
    /// `None` if it is not installed.
    pub fn open() -> Done<Option<Self>> {
        let manager = manager(SC_MANAGER_CONNECT)?;
        // SAFETY: an open manager and a terminated name.
        let raw = unsafe { OpenServiceW(manager.0, wide(SERVICE).as_ptr(), ACCESS) };
        if raw.is_null() {
            return match error() {
                ERROR_SERVICE_DOES_NOT_EXIST => Ok(None),
                code => Err(format!("The service could not be opened (error {code}).")),
            };
        }
        Ok(Some(Self(Handle(raw))))
    }
    /// Create it, or point the existing one to this program.
    pub fn install(program: &Path) -> Done<Self> {
        let command = wide(format!("\"{}\"", program.display()));
        let shown = w!("Fingerprint Sign-in service");
        let this = match Self::open()? {
            Some(this) => {
                // SAFETY: an open service and terminated text. The account stays.
                let ok = unsafe {
                    ChangeServiceConfigW(
                        this.0.0,
                        SERVICE_NO_CHANGE,
                        SERVICE_AUTO_START,
                        SERVICE_NO_CHANGE,
                        command.as_ptr(),
                        null(),
                        null_mut(),
                        null(),
                        null(),
                        null(),
                        shown,
                    )
                };
                if ok == 0 {
                    return Err(format!(
                        "The service could not be updated (error {}).",
                        error()
                    ));
                }
                this
            }
            None => {
                let manager = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
                // SAFETY: terminated text. No account means LocalSystem.
                let raw = unsafe {
                    CreateServiceW(
                        manager.0,
                        wide(SERVICE).as_ptr(),
                        shown,
                        ACCESS,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        command.as_ptr(),
                        null(),
                        null_mut(),
                        null(),
                        null(),
                        null(),
                    )
                };
                if raw.is_null() {
                    return Err(format!(
                        "Windows did not add the service (error {}).",
                        error()
                    ));
                }
                Self(Handle(raw))
            }
        };
        this.describe()?;
        Ok(this)
    }
    /// Start it again if it ever crashes or fails, so it can undo a half-done switch
    /// of the T1.
    fn describe(&self) -> Done {
        let mut text = wide("Reads the built-in Touch ID sensor for signing in to Windows.");
        let description = SERVICE_DESCRIPTIONW {
            lpDescription: text.as_mut_ptr(),
        };
        let action = |kind, seconds: u32| SC_ACTION {
            Type: kind,
            Delay: seconds * 1000,
        };
        let mut actions = [
            action(SC_ACTION_RESTART, 5),
            action(SC_ACTION_RESTART, 30),
            action(SC_ACTION_NONE, 0),
        ];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: null_mut(),
            lpCommand: null_mut(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        let also = SERVICE_FAILURE_ACTIONS_FLAG {
            fFailureActionsOnNonCrashFailures: 1,
        };
        // SAFETY: three documented settings, each with its own structure.
        let ok = unsafe {
            ChangeServiceConfig2W(
                self.0.0,
                SERVICE_CONFIG_DESCRIPTION,
                (&raw const description).cast(),
            ) != 0
                && ChangeServiceConfig2W(
                    self.0.0,
                    SERVICE_CONFIG_FAILURE_ACTIONS,
                    (&raw const failure).cast(),
                ) != 0
                && ChangeServiceConfig2W(
                    self.0.0,
                    SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                    (&raw const also).cast(),
                ) != 0
        };
        ok.then_some(())
            .ok_or("The settings of the service could not be saved.".into())
    }
    fn state(&self) -> u32 {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: an open service and a writable status.
        unsafe { QueryServiceStatus(self.0.0, &mut status) };
        status.dwCurrentState
    }
    fn reaches(&self, state: u32, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while self.state() != state {
            if Instant::now() > end {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
        true
    }
    pub fn start(&self) -> Done {
        // An earlier removal that stopped halfway can leave it disabled.
        self.enable();
        // SAFETY: an open service, without arguments.
        unsafe {
            if StartServiceW(self.0.0, 0, null()) == 0 && error() != ERROR_SERVICE_ALREADY_RUNNING {
                return Err(format!("The service did not start (error {}).", error()));
            }
        }
        self.reaches(SERVICE_RUNNING, Duration::from_secs(30))
            .then_some(())
            .ok_or("The service did not start. Restart the Mac and try again.".into())
    }
    /// It puts the T1 back in its normal mode before it stops.
    pub fn stop(&self) -> Done {
        let end = Instant::now() + Duration::from_secs(180);
        let mut asked = false;
        while self.state() != SERVICE_STOPPED {
            if Instant::now() > end {
                return Err("The service did not stop. Restart the Mac and try again.".into());
            }
            if !asked {
                // Refused while it is still starting, so ask again then.
                let mut status = SERVICE_STATUS::default();
                // SAFETY: an open service and a writable status.
                asked = unsafe { ControlService(self.0.0, SERVICE_CONTROL_STOP, &mut status) } != 0;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
    /// Keep Windows from starting it again while it is being removed.
    pub fn disable(&self) {
        self.start_type(SERVICE_DISABLED);
    }
    /// It starts with Windows.
    pub fn enable(&self) {
        self.start_type(SERVICE_AUTO_START);
    }
    fn start_type(&self, kind: u32) {
        // SAFETY: an open service. Only the start type changes.
        unsafe {
            ChangeServiceConfigW(
                self.0.0,
                SERVICE_NO_CHANGE,
                kind,
                SERVICE_NO_CHANGE,
                null(),
                null(),
                null_mut(),
                null(),
                null(),
                null(),
                null(),
            );
        }
    }
    pub fn delete(self) -> Done {
        // SAFETY: an open service. Its handle is closed right after this.
        if unsafe { DeleteService(self.0.0) } == 0 {
            return Err(
                "Windows did not remove the service. Restart the Mac and try again.".into(),
            );
        }
        Ok(())
    }
}
