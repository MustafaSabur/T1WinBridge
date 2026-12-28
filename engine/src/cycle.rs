//! The only path from a temporary USB selection to observation.
//! Testable without a registry, process launch, USB device or biometric data.

pub(crate) trait Target {
    fn select(&mut self) -> bool;
    fn restart(&mut self) -> bool;
    fn clear(&mut self) -> bool;
    fn original(&mut self) -> bool;
    fn observe(&mut self) -> u32;
}

pub(crate) const SELECTED: u32 = 1 << 23;
pub(crate) const CLEARED: u32 = 1 << 22;
pub(crate) const VERIFIED: u32 = 1 << 21;
pub(crate) const FULL: u32 = 1 << 20;
pub(crate) const UNKNOWN: u32 = 0xf_7f7f;

struct Guard<'a, T: Target> {
    device: &'a mut T,
    pending_clear: bool,
    pending_restore: bool,
}

impl<T: Target> Guard<'_, T> {
    fn clear(&mut self) -> bool {
        if self.pending_clear && self.device.clear() {
            self.pending_clear = false;
        }
        !self.pending_clear
    }
    fn finish(&mut self) -> u32 {
        if !self.clear() {
            return 0;
        }
        let mut flags = CLEARED;
        if self.pending_restore {
            // The request may have succeeded despite an error return.
            // Check the actual state both before and after restoring.
            self.pending_restore = false;
            if self.device.original() {
                flags |= VERIFIED;
            } else {
                self.device.restart();
                if self.device.original() {
                    flags |= VERIFIED;
                }
            }
        }
        flags
    }
}
impl<T: Target> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        if self.pending_clear || self.pending_restore {
            let _ = self.finish();
        }
    }
}

pub(crate) fn perform(device: &mut impl Target) -> u32 {
    if !device.select() {
        return 0;
    }
    let mut guard = Guard {
        device,
        pending_clear: true,
        pending_restore: true,
    };
    let switched = guard.device.restart();
    // There is no need to leave the temporary DWORD installed while observing.
    let observed = if guard.clear() && switched {
        guard.device.observe()
    } else {
        UNKNOWN
    };
    SELECTED | observed | guard.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Sim {
        selected: bool,
        active: bool,
        deny: bool,
        failed_start: bool,
        clearing_errors: usize,
        crash: bool,
        fail_recovery: bool,
        restarts: usize,
        probes: usize,
    }
    impl Target for Sim {
        fn select(&mut self) -> bool {
            if self.deny {
                return false;
            }
            self.selected = true;
            true
        }
        fn restart(&mut self) -> bool {
            self.restarts += 1;
            if self.restarts > 1 && self.fail_recovery {
                return false;
            }
            self.active = self.selected;
            !self.failed_start
        }
        fn clear(&mut self) -> bool {
            if self.clearing_errors > 0 {
                self.clearing_errors -= 1;
                return false;
            }
            self.selected = false;
            true
        }
        fn original(&mut self) -> bool {
            !self.active && !self.selected
        }
        fn observe(&mut self) -> u32 {
            self.probes += 1;
            assert!(self.active && !self.selected);
            assert!(!self.crash, "simulated worker failure");
            FULL
        }
    }

    #[test]
    fn preexisting_selector_blocks_all_io() {
        let mut d = Sim {
            deny: true,
            selected: true,
            ..Sim::default()
        };
        assert_eq!(perform(&mut d), 0);
        assert!(d.selected && d.restarts == 0 && d.probes == 0);
    }
    #[test]
    fn clears_before_probe_and_restores_once() {
        let mut d = Sim::default();
        assert_eq!(perform(&mut d), SELECTED | CLEARED | VERIFIED | FULL);
        assert!(d.original() && d.restarts == 2 && d.probes == 1);
    }
    #[test]
    fn ambiguous_failure_still_restores_without_probing() {
        for mut d in [
            Sim {
                failed_start: true,
                ..Sim::default()
            },
            Sim {
                clearing_errors: 1,
                ..Sim::default()
            },
        ] {
            assert_eq!(perform(&mut d), SELECTED | CLEARED | VERIFIED | UNKNOWN);
            assert!(d.original() && d.probes == 0 && d.restarts == 2);
        }
    }
    #[test]
    fn unwind_restores_once() {
        let mut d = Sim {
            crash: true,
            ..Sim::default()
        };
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| perform(&mut d))).is_err()
        );
        assert!(d.original() && d.restarts == 2);
    }
    #[test]
    fn failure_to_restore_is_visible() {
        let mut d = Sim {
            fail_recovery: true,
            ..Sim::default()
        };
        assert_eq!(perform(&mut d), SELECTED | CLEARED | FULL);
        assert!(!d.selected && d.active && d.restarts == 2);
    }
    #[test]
    fn no_reselection_after_concurrent_change() {
        let mut d = Sim {
            clearing_errors: 99,
            ..Sim::default()
        };
        assert_eq!(perform(&mut d), SELECTED | UNKNOWN);
        assert_eq!((d.restarts, d.probes), (1, 0));
    }
}
