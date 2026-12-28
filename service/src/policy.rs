//! When a finger may release a stored password, and when Windows' own password
//! or PIN is needed first. Saved after every change, so restarting the Mac does
//! not give anyone more tries.
use crate::{account::is_sid, signin::Why};

/// Wrong fingers in a row before Touch ID stops, for everybody.
pub const MAX_MISSES: u8 = 5;
/// Wrong fingers since a person's own last sign-in, before their fingers stop. Someone else's
/// sign-in does not clear these. Otherwise a listed person could try to pass for another one
/// without end.
const MAX_OWN: u8 = 25;
const VERSION: u8 = 2;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// The T1 cannot tell whose finger was wrong. So this counts for everybody.
    misses: u8,
    /// Only those with a mark.
    people: Vec<Marks>,
}
#[derive(Clone, PartialEq, Eq)]
struct Marks {
    sid: String,
    /// The password was released, and no sign-in has followed yet. Without
    /// this, a wrong password could be sent again and again until Windows
    /// locks the account.
    pending: bool,
    /// Windows refused the stored password. Only saving a new one clears it.
    stale: bool,
    misses: u8,
}
/// Windows' answers that say nothing about the password. After any other one it
/// is not sent again, so a wrong password can never lock the account.
const TEMPORARY: [u32; 7] = [
    0xc000_005e, // no sign-in server
    0xc000_006f, // not at this time of day
    0xc000_0070, // not on this computer
    0xc000_0072, // account disabled
    0xc000_00e5, // something in Windows went wrong
    0xc000_0193, // account expired
    0xc000_0234, // account locked for now
];
impl Policy {
    /// `None` means nothing was ever saved. Damaged data needs a password.
    pub fn decode(saved: Option<&[u8]>) -> Self {
        let Some(saved) = saved else {
            return Self::default();
        };
        Self::parse(saved).unwrap_or_else(Self::locked)
    }
    fn parse(saved: &[u8]) -> Option<Self> {
        let [VERSION, misses, rest @ ..] = saved else {
            return None;
        };
        let mut rest = rest;
        let mut all = Self {
            misses: *misses,
            people: Vec::new(),
        };
        while let [flags @ 0..=3, misses, size, more @ ..] = rest {
            let (sid, more) = more.split_at_checked(usize::from(*size))?;
            let sid = std::str::from_utf8(sid).ok().filter(|sid| is_sid(sid))?;
            if all.marks(sid).is_some() || (*flags, *misses) == (0, 0) {
                return None;
            }
            all.people.push(Marks {
                sid: sid.into(),
                pending: flags & 1 != 0,
                stale: flags & 2 != 0,
                misses: *misses,
            });
            rest = more;
        }
        rest.is_empty().then_some(all)
    }
    pub fn locked() -> Self {
        Self {
            misses: MAX_MISSES,
            people: Vec::new(),
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION, self.misses];
        for one in &self.people {
            let flags = u8::from(one.pending) | (u8::from(one.stale) << 1);
            out.extend([flags, one.misses, one.sid.len() as u8]);
            out.extend_from_slice(one.sid.as_bytes());
        }
        out
    }
    fn marks(&self, who: &str) -> Option<&Marks> {
        self.people.iter().find(|one| one.sid == who)
    }
    /// Change one person's marks. The others keep theirs.
    fn mark(&mut self, who: &str, change: impl FnOnce(&mut Marks)) {
        let at = self.people.iter().position(|one| one.sid == who);
        let at = at.unwrap_or_else(|| {
            self.people.push(Marks {
                sid: who.into(),
                pending: false,
                stale: false,
                misses: 0,
            });
            self.people.len() - 1
        });
        change(&mut self.people[at]);
        let marked = |one: &Marks| one.pending || one.stale || one.misses > 0;
        self.people.retain(marked);
    }
    pub fn admit(&self, who: &str) -> Result<(), Why> {
        if self.stale(who) {
            Err(Why::PasswordChanged)
        } else if self.exhausted() || self.waits(who) {
            Err(Why::PasswordNeeded)
        } else {
            Ok(())
        }
    }
    /// Only this person's own sign-in helps.
    fn waits(&self, who: &str) -> bool {
        let waits = |one: &Marks| one.pending || one.misses >= MAX_OWN;
        self.marks(who).is_some_and(waits)
    }
    /// `people` are all who are listed. It could have been meant for any of them.
    pub fn missed(&mut self, people: &[String]) {
        self.misses = self.misses.saturating_add(1);
        for who in people {
            self.mark(who, |one| one.misses = one.misses.saturating_add(1));
        }
    }
    pub fn misses(&self) -> u8 {
        self.misses
    }
    /// Too many wrong fingers. Nobody's finger helps now.
    pub fn exhausted(&self) -> bool {
        self.misses >= MAX_MISSES
    }
    pub fn released(&mut self, who: &str) {
        self.mark(who, |one| one.pending = true);
    }
    /// It never left the service after all.
    pub fn unsent(&mut self, who: &str) {
        self.mark(who, |one| one.pending = false);
    }
    pub fn awaiting(&self, who: &str) -> bool {
        self.marks(who).is_some_and(|one| one.pending)
    }
    pub fn stale(&self, who: &str) -> bool {
        self.marks(who).is_some_and(|one| one.stale)
    }
    /// A listed person signed in or unlocked, by any method Windows accepted.
    pub fn signed_in(&mut self, who: &str) {
        self.misses = 0;
        self.mark(who, |one| (one.pending, one.misses) = (false, 0));
    }
    /// Windows refused the sign-in that followed a release.
    pub fn refused(&mut self, who: &str, status: u32, detail: u32) {
        if self.awaiting(who) && ![status, detail].iter().any(|s| TEMPORARY.contains(s)) {
            self.mark(who, |one| one.stale = true);
        }
    }
    /// This person typed the current password, and Windows confirmed it.
    pub fn new_password(&mut self, who: &str) {
        self.misses = 0;
        self.forget(who);
    }
    /// This person was removed.
    pub fn forget(&mut self, who: &str) {
        self.people.retain(|one| one.sid != who);
    }
    pub fn words(&self) -> String {
        if self.exhausted() {
            "too many wrong fingers, sign in once with your password or PIN".into()
        } else {
            format!("ready, wrong fingers in a row: {}", self.misses)
        }
    }
    /// What stops only this person's fingers.
    pub fn words_about(&self, who: &str) -> Option<&'static str> {
        if self.stale(who) {
            return Some("Windows refused the stored password. Save the new one");
        }
        self.waits(who)
            .then_some("has to sign in once with their password or PIN")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "S-1-5-21-1";
    const B: &str = "S-1-5-21-2";
    fn with_misses(n: u8) -> Policy {
        let mut p = Policy::default();
        (0..n).for_each(|_| p.missed(&[]));
        p
    }
    fn again(p: &Policy) -> Policy {
        let back = Policy::decode(Some(&p.encode()));
        assert!(back == *p);
        back
    }
    #[test]
    fn five_wrong_fingers_stop_everybody_even_after_a_restart() {
        for who in [A, B] {
            assert_eq!(with_misses(4).admit(who), Ok(()));
            assert_eq!(with_misses(5).admit(who), Err(Why::PasswordNeeded));
        }
        let mut back = again(&with_misses(5));
        assert_eq!(back.admit(A), Err(Why::PasswordNeeded));
        // One of them is enough.
        back.signed_in(B);
        assert_eq!((back.admit(A), back.admit(B)), (Ok(()), Ok(())));
    }
    #[test]
    fn nobody_can_try_to_pass_for_someone_else_without_end() {
        let all = [A, B].map(String::from);
        let mut p = Policy::default();
        for tries in 1..=8 {
            // Four wrong ones, and then B's own finger, password or PIN.
            (0..4).for_each(|_| p.missed(&all));
            p.signed_in(B);
            p = again(&p);
            let open = tries * 4 < MAX_OWN;
            assert_eq!(p.admit(A).is_ok(), open, "{tries}");
            assert_eq!(p.words_about(A).is_none(), open);
            assert_eq!((p.admit(B), p.words_about(B)), (Ok(()), None));
        }
        assert_eq!(p.admit(A), Err(Why::PasswordNeeded));
        p.signed_in(A);
        assert!(p == Policy::default());
    }
    #[test]
    fn a_released_password_is_not_sent_twice_without_a_sign_in() {
        let mut p = Policy::default();
        p.released(A);
        assert_eq!(p.admit(A), Err(Why::PasswordNeeded));
        assert_eq!(p.admit(B), Ok(()));
        // Someone else's sign-in says nothing about it.
        p.signed_in(B);
        assert_eq!(again(&p).admit(A), Err(Why::PasswordNeeded));
        p.signed_in(A);
        assert_eq!(p.admit(A), Ok(()));
        assert!(p == Policy::default());
    }
    #[test]
    fn a_wrong_stored_password_is_tried_once_until_it_is_replaced() {
        for (status, detail) in [
            (0xc000_006d, 0xc000_006a),
            (0xc000_006e, 0xc000_0071),
            (0xc000_0224, 0),
            (0xc000_1234, 0), // unknown
        ] {
            let mut p = Policy::default();
            p.released(B);
            p.refused(B, status, detail);
            // Signing in with the new password does not repair the stored one.
            p.signed_in(B);
            assert_eq!(p.admit(B), Err(Why::PasswordChanged));
            assert_eq!(p.admit(A), Ok(()));
            let mut back = again(&p);
            back.new_password(A);
            assert_eq!(back.admit(B), Err(Why::PasswordChanged));
            back.new_password(B);
            assert_eq!(back.admit(B), Ok(()));
        }
    }
    #[test]
    fn other_refusals_only_ask_for_a_password_once() {
        for status in [0xc000_0234, 0xc000_00e5] {
            let mut p = Policy::default();
            p.released(A);
            p.refused(A, status, 0);
            assert_eq!(p.admit(A), Err(Why::PasswordNeeded));
            p.signed_in(A);
            assert_eq!(p.admit(A), Ok(()));
            // A report without a release changes nothing.
            p.refused(A, 0xc000_006d, 0);
            assert_eq!(p.admit(A), Ok(()));
        }
    }
    #[test]
    fn a_removed_person_leaves_nothing_behind() {
        let mut p = with_misses(2);
        p.released(A);
        p.released(B);
        p.refused(B, 0xc000_006d, 0);
        p.forget(B);
        assert_eq!((p.admit(B), p.misses()), (Ok(()), 2));
        assert_eq!(p.admit(A), Err(Why::PasswordNeeded));
        p.forget(A);
        assert!(p == with_misses(2));
    }
    #[test]
    fn damaged_data_needs_a_password() {
        let mut good = Policy::default();
        good.released(A);
        let good = good.encode();
        let twice = [&good[..], &good[2..]].concat();
        for bad in [
            &[][..],
            &[2],
            &[1, 0, 0],
            &[3, 0],
            &[2, 0, 0],
            &[2, 0, 4, 0, 0],
            &[2, 0, 1, 0, 3, b'a', b'b', b'c'],
            &[2, 0, 0, 0, 5, b'S', b'-', b'1', b'-', b'5'],
            &good[..good.len() - 1],
            &twice,
        ] {
            let p = Policy::decode(Some(bad));
            assert_eq!(p.admit(A), Err(Why::PasswordNeeded));
            assert_eq!(p.admit(B), Err(Why::PasswordNeeded));
        }
        assert_eq!(Policy::decode(None).admit(A), Ok(()));
    }
}
