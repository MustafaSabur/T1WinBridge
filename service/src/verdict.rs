//! Turn a numeric session status into a decision and one plain sentence.
use t1_windows::{
    biometric::Step,
    trial::{self, Hardware},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// The session ended normally and the T1 is as it belongs.
    Clean,
    Cancelled,
    /// The T1's security session never started. Trying again later is safe.
    NotStarted,
    /// The link to the T1 did not come up, so its security chip was asked nothing.
    NoLink,
    Failed,
    /// The known T1 lock-up: only a full power-off clears it.
    Stuck,
    /// The T1's normal mode could not be confirmed.
    Uncertain,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub ending: Ending,
    pub words: &'static str,
}

/// The T1 no longer creates, activates or loads its key storage. T1Bridge issue 14
/// describes this state, and that more attempts do not clear it. On a real T1 it
/// came after some 66 loads, as its own error 1 while loading the keys. In a scan
/// that number can mean missing keys, but never while they are being made.
fn locked_up(step: u32, detail: u32) -> bool {
    let at = |s: Step| s as u32 == step;
    match detail {
        1 => at(Step::Bootstrap) || at(Step::Relay),
        125 | 126 | 133 => at(Step::Bootstrap) || at(Step::Relay) || at(Step::Authorize),
        _ => false,
    }
}
pub const LINKS: &str = "Windows dropped the T1's driver links. Run: t1winbridge repair";

/// Another program has the T1 for a moment, or this one while it repairs the drivers of the
/// Touch Bar.
pub fn busy(raw: u32) -> bool {
    raw == 0x4000_0002
}
const SILENT: &str = "The Touch ID part of the T1 did not answer.";
pub fn judge(raw: u32) -> Verdict {
    let say = |ending, words| Verdict { ending, words };
    if trial::served(raw) {
        return say(Ending::Clean, "The T1 is back to normal.");
    }
    let (step, detail) = ((raw >> 8) & 0xff, raw & 0xff);
    let at = |list: &[Step]| list.iter().any(|s| *s as u32 == step);
    match trial::hardware(raw) {
        Hardware::Uncertain => say(
            Ending::Uncertain,
            "The T1 may not be in its normal mode. Restart the Mac.",
        ),
        Hardware::Untouched if raw >> 24 == 0x40 => say(
            Ending::NotStarted,
            match raw & 0xffff {
                2 => "Another program is using the T1.",
                4 | 5 => trial::idle_reason(raw).unwrap_or("The T1 was not ready."),
                6 | 7 => "Another USB setting is active for the T1. It was left alone.",
                8 => "A required Windows driver is missing.",
                9 => "The sensor's calibration data could not be read.",
                12 => LINKS,
                11 => "Windows wants a restart before it can switch the T1 again.",
                13 => {
                    "The record of the T1's mode is damaged. Remove this program and install it again."
                }
                _ => "The service was not allowed to use the T1.",
            },
        ),
        Hardware::Untouched if at(&[Step::Cancelled]) => {
            say(Ending::Cancelled, "Stopped before the T1 was changed.")
        }
        Hardware::Untouched if raw >> 24 == 0x42 => {
            say(Ending::NotStarted, "The saved fingers could not be used.")
        }
        Hardware::Untouched => say(Ending::NotStarted, "The T1 could not be prepared."),
        // The T1 did switch, but its driver links did not come up.
        Hardware::Returned if at(&[Step::Usb]) => say(Ending::NotStarted, LINKS),
        Hardware::Returned if !trial::restored(raw) => say(
            Ending::NotStarted,
            "Windows did not switch the T1. It is still in its normal mode.",
        ),
        Hardware::Returned if at(&[Step::Cancelled]) => {
            say(Ending::Cancelled, "Stopped. The T1 is back to normal.")
        }
        Hardware::Returned if locked_up(step, detail) => say(
            Ending::Stuck,
            "The T1's security chip has locked up. Shut the Mac down fully (hold Shift while \
             choosing Shut down), then start it.",
        ),
        Hardware::Returned if at(&[Step::Link, Step::Sep]) => say(Ending::NoLink, SILENT),
        Hardware::Returned => say(
            Ending::Failed,
            if at(&[
                Step::Bootstrap,
                Step::Relay,
                Step::Authorize,
                Step::Teardown,
            ]) {
                "The T1's security chip did not answer correctly."
            } else if at(&[Step::Network, Step::Open, Step::Client, Step::Module]) {
                SILENT
            } else if at(&[Step::Missing, Step::BadPair, Step::Store]) {
                "The saved fingers could not be used."
            } else if at(&[Step::LoadMaster, Step::LoadUser, Step::Occupied]) {
                "The T1 does not take the saved fingers."
            } else if at(&[Step::Remove]) {
                "A finger could not be taken out of the T1."
            } else {
                "The check failed. The T1 is back to normal."
            },
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    const RETURNED: u32 = 0x52fc_0000;
    pub(crate) fn status(step: Step, detail: u8) -> u32 {
        RETURNED | ((step as u32) << 8) | u32::from(detail)
    }
    #[test]
    fn only_a_served_session_is_clean() {
        assert_eq!(judge(status(Step::Served, 0)).ending, Ending::Clean);
        // That is how the saving of a finger ends well, never a check. See `enroll::ending`.
        assert_eq!(judge(status(Step::Matched, 0)).ending, Ending::Failed);
        assert_eq!(judge(0).ending, Ending::Uncertain);
        assert_eq!(judge(u32::MAX).ending, Ending::Uncertain);
    }
    #[test]
    fn lock_up_is_recognized_only_in_the_security_session() {
        for step in [Step::Bootstrap, Step::Relay, Step::Authorize] {
            for detail in [125, 126, 133] {
                assert_eq!(judge(status(step, detail)).ending, Ending::Stuck);
            }
            assert_eq!(judge(status(step, 132)).ending, Ending::Failed);
        }
        assert_eq!(judge(status(Step::Match, 125)).ending, Ending::Failed);
        // Seen on a real T1. In a scan the same number only means missing keys.
        assert_eq!(judge(0x52fc_1001).ending, Ending::Stuck);
        assert_eq!(judge(status(Step::Bootstrap, 1)).ending, Ending::Stuck);
        assert_eq!(judge(status(Step::Authorize, 1)).ending, Ending::Failed);
    }
    #[test]
    fn a_link_that_never_came_up_is_told_apart() {
        for step in [Step::Link, Step::Sep] {
            assert_eq!(judge(status(step, 6)).ending, Ending::NoLink);
        }
        // These can follow a security session.
        for step in [Step::Network, Step::Open, Step::Teardown] {
            assert_eq!(judge(status(step, 0)).ending, Ending::Failed);
        }
    }
    #[test]
    fn real_results_are_classified_as_recorded() {
        // Refused by Windows, and an anti-replay error.
        assert_eq!(judge(0x52ef_7f7f).ending, Ending::NotStarted);
        assert_eq!(judge(0x52fc_1084).ending, Ending::Failed);
        // The links were gone, after an iPhone driver was installed.
        assert_eq!(judge(0x52e0_2f00).words, LINKS);
        assert_eq!(judge(0x4000_000c).words, LINKS);
        assert_ne!(judge(0x52ef_7f7f).words, LINKS);
    }
    #[test]
    fn refusals_and_lost_devices_are_told_apart() {
        for n in 1..=13 {
            assert_eq!(judge(0x4000_0000 | n).ending, Ending::NotStarted);
        }
        for (status, reason) in [
            (0x4001_0005, "USB path"),
            (0x4002_0005, "USB layout"),
            (0x4003_0005, "USB mode"),
            (0x4004_0005, "list"),
            (0x4005_0005, "Boot Camp"),
            (0x4006_0005, "MI_00"),
            (0x4007_0005, "MI_02"),
            (0x4008_0005, "MI_03"),
            (0x4009_0005, "Touch ID"),
            (0x400a_0005, "read"),
            (0x400b_0005, "differs"),
        ] {
            let verdict = judge(status);
            assert_eq!(verdict.ending, Ending::NotStarted);
            assert!(verdict.words.contains(reason), "{status:08X}");
        }
        let cancelled = (Step::Cancelled as u32) << 8;
        assert_eq!(judge(0x4200_0000 | cancelled).ending, Ending::Cancelled);
        assert_eq!(
            judge(status(Step::Cancelled, 103)).ending,
            Ending::Cancelled
        );
        // Selected and cleared, but the T1's mode was never confirmed.
        assert_eq!(judge(0x52dc_2d00).ending, Ending::Uncertain);
    }
}
