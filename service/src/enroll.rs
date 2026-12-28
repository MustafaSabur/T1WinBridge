//! Saving a finger, as a person sees it: what to do at each step, and what the
//! result means. The engine does the work, in the service.
use crate::{
    verdict::{Ending, judge},
    wire::{Finger, Person},
};
use t1_windows::{
    biometric::{EACH, FINGERS, PEOPLE, Step},
    trial::{self, Hardware},
};

/// The steps a person can notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The driver links are made first, if they are missing.
    Linking,
    Preparing,
    /// A finger that nobody uses any more goes first.
    Removing,
    /// One touch, to see that this finger is not saved yet.
    Known,
    Touch,
    Saving,
    /// It is not saved for good before the checks.
    Wait,
    /// One more touch, to check it.
    Check,
    /// That was not recognized.
    Again,
    Restoring,
}
impl Stage {
    const ALL: [Self; 10] = [
        Self::Linking,
        Self::Preparing,
        Self::Removing,
        Self::Known,
        Self::Touch,
        Self::Saving,
        Self::Wait,
        Self::Check,
        Self::Again,
        Self::Restoring,
    ];
    /// For `wire::Progress`.
    pub fn number(self) -> u8 {
        self as u8
    }
    pub fn from_number(n: u8) -> Option<Self> {
        Self::ALL.get(usize::from(n)).copied()
    }
    pub fn of(step: Step) -> Self {
        match step {
            Step::Remove => Self::Removing,
            Step::Known => Self::Known,
            Step::Capture => Self::Touch,
            Step::Save => Self::Saving,
            Step::Approved => Self::Wait,
            Step::Match => Self::Check,
            Step::Rejected => Self::Again,
            Step::Restoring => Self::Restoring,
            _ => Self::Preparing,
        }
    }
    /// For a terminal. The app has its own words.
    pub fn words(self) -> &'static str {
        match self {
            Self::Linking => {
                "Linking the T1 to Windows' own USB driver. The Touch Bar goes dark for a\n\
                 moment. This can take half a minute."
            }
            Self::Preparing => "Preparing the T1. Leave your finger off the sensor.",
            Self::Removing => "Taking an old finger out. Leave your finger off the sensor.",
            Self::Known => "Touch the sensor once, to see that this finger is new.",
            Self::Touch => {
                "Touch the sensor lightly, lift the finger, and repeat until 100%. Use the same\n\
                 finger, at a slightly different angle each time. Do not press: that puts the\n\
                 Mac to sleep."
            }
            Self::Saving => "Saving. Leave the finger off the sensor.",
            Self::Wait => "One more touch follows, to check it. Leave the finger off the sensor.",
            Self::Check => "Touch the sensor once more with the same finger.",
            Self::Again => "Not recognized. Lift your finger.",
            Self::Restoring => "Putting the sensor back to normal. This can take 20 seconds.",
        }
    }
}
pub const STOPPED: &str = "Stopped. Nothing was saved. Try again when you are ready.";
pub const LISTED: &str = "This finger was saved already.";
pub const TWO: &str = "This person has two saved fingers already. Remove one first.";
pub const FULL: &str = "There is no room for another finger. Remove a finger or a person first.";
/// Removing a finger would not help here.
pub const CROWD: &str = "Three people is the most. Remove a person first.";
pub const NOT_LISTED: &str = "This person is not listed.";
pub const DAMAGED: &str = "The saved fingers cannot be read. To start over, remove this program in \
     Windows Settings > Apps, shut down the Mac as its last page says, and run Setup again.";

/// Can this finger be saved next? The app asks for a certain one, so that it cannot save two when
/// the first answer got lost.
pub fn allowed(people: &[Person], finger: &Finger) -> Result<(), &'static str> {
    let person = people.iter().find(|one| one.sid == finger.who);
    let have = person.map_or(0, |one| one.fingers);
    let all: usize = people.iter().map(|one| usize::from(one.fingers)).sum();
    if finger.number <= have {
        Err(LISTED)
    } else if usize::from(have) >= EACH {
        Err(TWO)
    } else if finger.number > have + 1 {
        Err(NOT_LISTED)
    } else if have == 0 && people.len() >= PEOPLE {
        Err(CROWD)
    } else if all >= FINGERS {
        Err(FULL)
    } else {
        Ok(())
    }
}

/// These say nothing against the T1, as long as it is back where it belongs.
const ANSWERS: [Step; 6] = [
    Step::Matched,
    Step::Duplicate,
    Step::Full,
    Step::Listed,
    Step::Unconfirmed,
    Step::TimedOut,
];
/// For the protection of the T1.
pub fn ending(status: u32) -> Ending {
    let answered = ANSWERS.iter().any(|s| *s as u32 == (status >> 8) & 0xff);
    if trial::restored(status) && answered {
        Ending::Clean
    } else {
        judge(status).ending
    }
}
/// What the status of an enrollment means. `Ok` if the finger is saved for its owner.
pub fn outcome(status: u32, slept: bool) -> Result<&'static str, String> {
    let step = |s: Step| (status >> 8) & 0xff == s as u32;
    // Kept apart from the step, so a problem after saving does not hide it.
    let saved = trial::saved(status);
    let fail = |why: &str| Err(format!("{why} Code 0x{status:08X}."));
    if !trial::restored(status) && trial::hardware(status) == Hardware::Uncertain {
        return fail(if saved {
            "The finger is saved, but the T1 may not be back in its normal mode. Restart the Mac."
        } else {
            "The T1 may not be back in its normal mode. Restart the Mac, then try again."
        });
    }
    if saved {
        return Ok("The finger was saved and recognized.");
    }
    if slept {
        return fail("The Mac went to sleep, so nothing was saved. Try again.");
    }
    if trial::refused(status) {
        return fail("Windows did not switch the T1. Restart the Mac, then try again.");
    }
    // The step of another refusal means something else.
    if status >> 24 != 0x40 {
        // The program had room for it, but the T1 said no. It does not say why.
        if step(Step::Full) && status & 0xff != 0 {
            return fail(
                "The sensor did not take another finger, so nothing was saved. Try once more. If \
                 this comes back, it has no room for more fingers than now.",
            );
        }
        for (answer, words) in [
            (
                Step::Duplicate,
                "That finger is saved already. Use another one.",
            ),
            (Step::Full, FULL),
            (Step::Listed, TWO),
            (
                Step::Unconfirmed,
                "The new finger was not recognized, so it was not saved. Try again.",
            ),
            (
                Step::TimedOut,
                "Nobody touched the sensor in time. Nothing was saved. Try again.",
            ),
            (Step::Cancelled, STOPPED),
        ] {
            if step(answer) {
                return Err(words.into());
            }
        }
    }
    let at = |list: &[Step]| list.iter().any(|s| step(*s));
    if step(Step::Occupied) {
        return fail(
            "The T1 already holds another finger. Nothing was saved. Shut the Mac down fully (hold \
             Shift while choosing Shut down), then try again. If this comes back, it may be from \
             macOS. Then delete it there first.",
        );
    }
    if step(Step::Remove) {
        return fail(
            "An old finger could not be taken out of the T1, so nothing was saved. Shut the Mac \
             down fully (hold Shift while choosing Shut down), then try again.",
        );
    }
    if at(&[Step::LoadMaster, Step::LoadUser]) {
        return fail(
            "The T1 did not take the saved fingers, so nothing was changed. Shut the Mac down \
             fully (hold Shift while choosing Shut down), then try again.",
        );
    }
    if step(Step::BadPair) {
        return fail(DAMAGED);
    }
    if step(Step::Usb) {
        return fail("Windows gave the sensor to another driver. Try again.");
    }
    if step(Step::Capture) {
        return fail(STOPPED);
    }
    if at(&[
        Step::UserExport,
        Step::UserSave,
        Step::UserFinish,
        Step::MasterExport,
        Step::MasterSave,
        Step::MasterFinish,
        Step::Commit,
        Step::Confirm,
    ]) {
        return fail("Saving stopped halfway, so the new finger was not saved. Try again.");
    }
    if status >> 24 == 0x42 {
        return fail("The folder for the saved fingers could not be used.");
    }
    fail(judge(status).words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::tests::status;
    const SAVED: u32 = 1 << 16;

    #[test]
    fn only_the_next_finger_can_be_saved_and_only_if_there_is_room() {
        let people = |all: &[u8]| -> Vec<Person> {
            let person = |(n, fingers): (usize, &u8)| Person {
                sid: format!("S-1-5-21-{n}"),
                fingers: *fingers,
                password: true,
                refused: false,
            };
            all.iter().enumerate().map(person).collect()
        };
        // How many each person has, whose finger it is, and which one.
        for (all, who, number, expected) in [
            (&[][..], 0, 1, Ok(())),
            (&[1], 0, 2, Ok(())),
            (&[1], 1, 1, Ok(())),
            (&[2, 2], 2, 1, Ok(())),
            (&[2, 1, 1], 1, 2, Ok(())),
            (&[1], 0, 1, Err(LISTED)),
            (&[2], 0, 2, Err(LISTED)),
            (&[2], 0, 3, Err(TWO)),
            // Someone removed them meanwhile.
            (&[1], 1, 2, Err(NOT_LISTED)),
            (&[1, 1, 1], 3, 1, Err(CROWD)),
            (&[2, 2, 1], 3, 1, Err(CROWD)),
            (&[2, 2, 1], 2, 2, Err(FULL)),
        ] {
            let finger = Finger {
                who: format!("S-1-5-21-{who}"),
                number,
            };
            assert_eq!(allowed(&people(all), &finger), expected, "{all:?} {who}");
        }
    }
    #[test]
    fn only_a_saved_finger_counts() {
        assert!(outcome(status(Step::Matched, 0) | SAVED, false).is_ok());
        // Something went wrong after saving. The finger is still there.
        assert!(outcome(status(Step::Network, 0) | SAVED, true).is_ok());
        for raw in [
            // Windows refused the switch. The same bit is set by chance.
            0x52ef_7f7f,
            0,
            !SAVED,
            0x4000_0004,
            0x4200_0000,
            0x4200_0000 | SAVED,
            status(Step::Matched, 0),
            status(Step::Served, 0),
        ] {
            assert!(outcome(raw, false).is_err(), "{raw:08x}");
        }
    }
    #[test]
    fn a_t1_in_the_wrong_mode_is_always_reported() {
        // Selected and cleared, but the T1's mode was never confirmed.
        for raw in [0x52dc_2d00, 0x52dc_2d00 | SAVED, 0] {
            assert!(outcome(raw, false).unwrap_err().contains("Restart the Mac"));
            assert_eq!(ending(raw), Ending::Uncertain);
        }
        assert!(
            outcome(0x52dc_2d00 | SAVED, false)
                .unwrap_err()
                .contains("is saved")
        );
    }
    #[test]
    fn an_answer_needs_no_code_and_is_no_trouble() {
        for (step, part) in [
            (Step::Duplicate, "Use another one"),
            (Step::Full, "no room"),
            (Step::Listed, "already"),
            (Step::Unconfirmed, "not recognized"),
            (Step::TimedOut, "in time"),
            (Step::Cancelled, "Stopped"),
        ] {
            for raw in [status(step, 0), 0x4200_0000 | (step as u32) << 8] {
                let words = outcome(raw, false).unwrap_err();
                assert!(words.contains(part) && !words.contains("Code"), "{words}");
                assert!(!matches!(ending(raw), Ending::Failed | Ending::Uncertain));
            }
        }
        assert_eq!(ending(status(Step::Matched, 0) | SAVED), Ending::Clean);
        assert_eq!(ending(status(Step::Served, 0)), Ending::Clean);
        for step in [Step::Remove, Step::Capture, Step::MasterSave, Step::Match] {
            assert_eq!(ending(status(step, 0)), Ending::Failed);
        }
        assert_eq!(ending(status(Step::Relay, 133)), Ending::Stuck);
    }
    #[test]
    fn each_other_ending_says_what_to_do() {
        for (raw, slept, part) in [
            (status(Step::Occupied, 0), false, "already holds"),
            (status(Step::Capture, 254), false, "Nothing was saved"),
            (status(Step::Full, 7), false, "did not take another"),
            (status(Step::Remove, 0), false, "old finger"),
            (status(Step::LoadUser, 0), false, "did not take"),
            (0x52e0_2f00, false, "Try again"),
            (0x52ef_7f7f, false, "did not switch"),
            (status(Step::Cancelled, 103), true, "went to sleep"),
            (status(Step::MasterSave, 0), false, "halfway"),
            (status(Step::Relay, 133), false, "Shut the Mac down fully"),
            (status(Step::Bootstrap, 1), false, "Shut the Mac down fully"),
            (0x4000_0002, false, "Another program"),
            (0x4000_000b, false, "restart"),
            (0x4000_000c, false, "driver links"),
            (0x4200_0304, false, "folder"),
            (
                0x4200_0000 | (Step::BadPair as u32) << 8,
                false,
                "cannot be read",
            ),
        ] {
            let words = outcome(raw, slept).unwrap_err();
            assert!(words.contains(part), "{raw:08x}: {words}");
            assert!(words.contains(&format!("0x{raw:08X}")));
        }
    }
    #[test]
    fn nobody_is_told_to_touch_too_early_or_saved_too_soon() {
        assert!(!Stage::Linking.words().contains("Touch the sensor"));
        for step in [
            Step::Starting,
            Step::Store,
            Step::Bootstrap,
            Step::Relay,
            Step::Authorize,
            Step::Remove,
            Step::Save,
            Step::Approved,
        ] {
            assert!(Stage::of(step).words().contains("off the sensor"));
        }
        for stage in Stage::ALL {
            assert!(!stage.words().contains("aved"), "{stage:?}");
            assert_eq!(Stage::from_number(stage.number()), Some(stage));
        }
        assert_eq!(Stage::from_number(Stage::ALL.len() as u8), None);
        assert_eq!(Stage::of(Step::Capture), Stage::Touch);
        assert!(Stage::Touch.words().contains("Do not press"));
    }
}
