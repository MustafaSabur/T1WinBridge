//! Bound the recovery for one documented T1Bridge startup failure: the first key
//! session after the T1 has started can fail once while it is being prepared.
//! See https://github.com/standardagents/t1bridge/issues/14#issuecomment-5575228079.
//! Seen on a real T1 both while making the keys and while loading them.
//! The caller supplies only the owner relay/bootstrap runner. No fingerprint
//! action, enrollment, login, reset, USB switch or policy update is retried.
use super::{Progress, Result, Step};
use crate::sep::lease::Task;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Stage {
    /// Makes the keys for the first finger.
    Bootstrap,
    /// The first time they are loaded. No finger was asked for before that.
    InitialRelay,
    Relay,
}

// stage_code in native/win_session.c only reports this after the native
// operation returns. Its independent teardown failure takes precedence.
const PREPARE_SHARED: i32 = -132;
/// Comes before any key is made or saved.
const PREPARE_DEVICE: i32 = -124;
const PAUSE: Duration = Duration::from_millis(50);
const TICKS: usize = 40;

pub(super) fn run(
    progress: &Progress,
    stage: Stage,
    check: impl Fn() -> Result<()>,
    mut wait: impl FnMut(Duration),
    mut open: impl FnMut(Task) -> std::result::Result<(), i32>,
) -> Result<()> {
    check()?;
    let (task, step) = match stage {
        Stage::Bootstrap => (Task::Bootstrap, Step::Bootstrap),
        Stage::InitialRelay | Stage::Relay => (Task::Notifications, Step::Relay),
    };
    progress.update(step);
    let first = open(task);
    let known = match stage {
        Stage::Bootstrap => first == Err(PREPARE_DEVICE),
        Stage::InitialRelay => first == Err(PREPARE_SHARED),
        Stage::Relay => false,
    };
    if known {
        // Keep the link and anti-replay service running. Reopen the same task
        // once, with all original owner, storage and protocol checks intact.
        for _ in 0..TICKS {
            check()?;
            wait(PAUSE);
        }
        check()?;
        return open(task).map_err(|status| progress.native_failure(status, step));
    }
    first.map_err(|status| progress.native_failure(status, step))
}

#[cfg(test)]
mod tests {
    use super::{super::Mode, *};
    use std::{cell::Cell, sync::atomic::Ordering};
    /// Each stage that may be repeated, with the one error that allows it.
    const KNOWN: [(Stage, Task, i32); 2] = [
        (Stage::Bootstrap, Task::Bootstrap, PREPARE_DEVICE),
        (Stage::InitialRelay, Task::Notifications, PREPARE_SHARED),
    ];
    const MODES: [fn() -> Mode; 3] = [
        || Mode::Enroll(String::new()),
        || Mode::Tidy,
        || Mode::Serve,
    ];
    #[test]
    fn one_clean_reopen_without_leaking_the_first_error_into_the_match() {
        for (stage, expected, known) in KNOWN {
            for mode in MODES {
                let p = Progress::new(mode());
                let mut count = 0;
                let mut delay = Duration::ZERO;
                let rc = run(
                    &p,
                    stage,
                    || Ok(()),
                    |time| delay += time,
                    |task| {
                        assert_eq!(task, expected);
                        count += 1;
                        if count == 1 { Err(known) } else { Ok(()) }
                    },
                );
                assert_eq!(rc, Ok(()));
                assert_eq!(count, 2);
                assert_eq!(delay, Duration::from_secs(2));
                assert_eq!(p.code(Step::Matched), 0x2c00);
            }
        }
    }
    #[test]
    fn no_reopen_on_success_or_any_other_error_including_cleanup() {
        for (stage, expected, known) in KNOWN {
            for rc in [
                Ok(()),
                Err(-109),
                Err(-103),
                Err(-124),
                Err(-125),
                Err(-126),
                Err(-131),
                Err(-132),
                Err(-133),
                Err(-111),
                Err(-1),
                Err(1),
            ] {
                if rc == Err(known) {
                    continue;
                }
                let p = Progress::new(Mode::Tidy);
                let mut count = 0;
                let out = run(
                    &p,
                    stage,
                    || Ok(()),
                    |_| panic!("unexpected delay"),
                    |task| {
                        assert_eq!(task, expected);
                        count += 1;
                        rc
                    },
                );
                assert_eq!(count, 1);
                assert_eq!(out.is_ok(), rc.is_ok());
                if rc == Err(-109) {
                    assert_eq!(out, Err(Step::Teardown));
                }
                if rc == Err(-103) {
                    assert_eq!(out, Err(Step::Cancelled));
                }
            }
        }
    }
    #[test]
    fn nothing_is_repeated_once_a_finger_was_asked_for() {
        for mode in MODES {
            for code in [PREPARE_DEVICE, PREPARE_SHARED] {
                let p = Progress::new(mode());
                let mut n = 0;
                let rc = run(
                    &p,
                    Stage::Relay,
                    || Ok(()),
                    |_| panic!("unexpected delay"),
                    |_| {
                        n += 1;
                        Err(code)
                    },
                );
                assert_eq!(n, 1);
                assert!(rc.is_err());
                assert_eq!(p.detail.load(Ordering::Acquire), code.unsigned_abs() as u8);
            }
        }
    }
    #[test]
    fn repeat_failure_returns_the_final_reason_and_never_tries_again() {
        for (stage, _, known) in KNOWN {
            for code in [known, -133, -109, -103] {
                let p = Progress::new(Mode::Tidy);
                let mut n = 0;
                let rc = run(
                    &p,
                    stage,
                    || Ok(()),
                    |_| {},
                    |_| {
                        n += 1;
                        Err(if n == 1 { known } else { code })
                    },
                );
                assert_eq!(n, 2);
                assert!(rc.is_err());
                assert_eq!(p.detail.load(Ordering::Acquire), code.unsigned_abs() as u8);
            }
        }
    }
    #[test]
    fn cancellation_and_link_loss_prevent_the_second_lease() {
        for (stage, _, known) in KNOWN {
            for problem in [Step::Cancelled, Step::Network] {
                for at in [0, 1, 20, TICKS] {
                    let p = Progress::new(Mode::Serve);
                    let slept = Cell::new(0);
                    let mut n = 0;
                    let rc = run(
                        &p,
                        stage,
                        || {
                            if slept.get() >= at {
                                Err(problem)
                            } else {
                                Ok(())
                            }
                        },
                        |_| slept.set(slept.get() + 1),
                        |_| {
                            n += 1;
                            Err(known)
                        },
                    );
                    assert_eq!(rc, Err(problem));
                    assert_eq!(n, usize::from(at > 0));
                }
            }
        }
    }
}
