//! Notice sleep while a program on the desktop uses the sensor, and keep the
//! Mac from falling asleep by itself meanwhile. The sensor is also the power
//! button, so a press still puts the Mac to sleep. After that the T1 has lost
//! its USB link, and the work must be given up instead of waited for.
use std::{
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::Win32::{System::Power::*, UI::WindowsAndMessaging::*};

static SLEPT: AtomicBool = AtomicBool::new(false);
unsafe extern "system" fn power_event(
    _: *const std::ffi::c_void,
    kind: u32,
    _: *const std::ffi::c_void,
) -> u32 {
    // Not the messages about waking up. They can come late, when the next watch has begun.
    if kind == PBT_APMSUSPEND {
        SLEPT.store(true, Ordering::Release);
    }
    0
}
/// Whether the Mac slept since the last `SleepWatch` was made.
pub fn slept() -> bool {
    SLEPT.load(Ordering::Acquire)
}
/// Create and drop this on the same thread.
pub struct SleepWatch {
    handle: *mut std::ffi::c_void,
    _callback: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    awake: bool,
}
impl SleepWatch {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        SLEPT.store(false, Ordering::Release);
        let mut callback = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(power_event),
            Context: null_mut(),
        });
        let mut handle = null_mut();
        // SAFETY: the subscription lives until unregister. The callback
        // touches only a static flag and never blocks the power transition.
        unsafe {
            if PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                std::ptr::from_mut(callback.as_mut()).cast(),
                &mut handle,
            ) != 0
            {
                handle = null_mut();
            }
            let awake =
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED)
                    != 0;
            Self {
                handle,
                _callback: callback,
                awake,
            }
        }
    }
}
impl Drop for SleepWatch {
    fn drop(&mut self) {
        // SAFETY: on the same thread, reset only this program's idle request.
        unsafe {
            if !self.handle.is_null() {
                PowerUnregisterSuspendResumeNotification(self.handle as isize);
            }
            if self.awake {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_earlier_sleep_does_not_stop_the_next_try() {
        let event = |kind| unsafe { power_event(std::ptr::null(), kind, std::ptr::null()) };
        event(PBT_APMSUSPEND);
        assert!(slept());
        let watch = SleepWatch::new();
        assert!(!slept());
        // Windows can still report the end of the sleep before.
        event(PBT_APMRESUMEAUTOMATIC);
        event(PBT_APMRESUMESUSPEND);
        assert!(!slept());
        event(PBT_APMSUSPEND);
        assert!(slept());
        drop(watch);
        assert!(slept());
    }
}
