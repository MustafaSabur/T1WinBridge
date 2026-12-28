//! The stored Windows passwords. All of them are one record, so a change replaces all of it, or
//! nothing.
use crate::account::{MAX_ACCOUNTS, Stored};
use t1_windows::vault::{Failure, Record, Secret, Vault};

/// Where that record is. Simulated in the tests.
pub trait Place {
    fn load(&self) -> Result<Option<Secret>, Failure>;
    fn save(&self, all: &[u8]) -> Result<(), Failure>;
    fn delete(&self) -> Result<(), Failure>;
}
impl Place for Vault {
    fn load(&self) -> Result<Option<Secret>, Failure> {
        self.load(Record::Password)
    }
    fn save(&self, all: &[u8]) -> Result<(), Failure> {
        self.save(Record::Password, all, true)
    }
    fn delete(&self) -> Result<(), Failure> {
        self.delete(Record::Password)
    }
}

#[derive(Default)]
pub struct Passwords(Vec<Stored>);
impl Passwords {
    pub fn decode(mut raw: &[u8]) -> Option<Self> {
        let mut all = Self::default();
        while !raw.is_empty() {
            let (one, rest) = Stored::read(raw)?;
            if all.0.len() == MAX_ACCOUNTS || all.get(&one.sid).is_some() {
                return None;
            }
            all.0.push(one);
            raw = rest;
        }
        (!all.0.is_empty()).then_some(all)
    }
    fn encode(&self) -> Option<Secret> {
        let parts: Vec<Secret> = self.0.iter().map(Stored::encode).collect::<Option<_>>()?;
        // Reserve once, so no unwiped copy is left by a growing buffer.
        let mut out = Secret(Vec::with_capacity(parts.iter().map(|p| p.0.len()).sum()));
        for part in &parts {
            out.0.extend_from_slice(&part.0);
        }
        Some(out)
    }
    pub fn get(&self, who: &str) -> Option<&Stored> {
        self.0.iter().find(|one| one.sid == who)
    }
    pub fn people(&self) -> Vec<String> {
        self.0.iter().map(|one| one.sid.clone()).collect()
    }
    /// The new one takes the place of this person's older one. False if there is no room.
    fn set(&mut self, new: Stored) -> bool {
        self.0.retain(|one| one.sid != new.sid);
        let room = self.0.len() < MAX_ACCOUNTS;
        if room {
            self.0.push(new);
        }
        room
    }
}

pub const FAILED: &str = "The password could not be stored.";
const UNREADABLE: &str = "The stored passwords cannot be read now, so nothing was changed. Restart \
     the Mac. If that does not help, run: t1winbridge password remove";
const STAYS: &str = "The stored password could not be deleted. Try again.";

/// Nobody has one if they cannot be read.
pub fn all(place: &impl Place) -> Passwords {
    let raw = place.load().ok().flatten();
    raw.and_then(|raw| Passwords::decode(&raw.0))
        .unwrap_or_default()
}
pub fn store(place: &impl Place, new: Stored) -> Result<(), &'static str> {
    // What is there but makes no sense is no use to anyone. What cannot be read now may be.
    let old = place.load().map_err(|_| UNREADABLE)?;
    let old = old.and_then(|raw| Passwords::decode(&raw.0));
    let mut all = old.unwrap_or_default();
    let new = all.set(new).then(|| all.encode()).flatten();
    place.save(&new.ok_or(FAILED)?.0).map_err(|_| FAILED)
}
pub fn remove(place: &impl Place, who: &str) -> Result<(), &'static str> {
    let Some(raw) = place.load().map_err(|_| UNREADABLE)? else {
        return Ok(());
    };
    let mut all = Passwords::decode(&raw.0).unwrap_or_default();
    all.0.retain(|one| one.sid != who);
    if all.0.is_empty() {
        return place.delete().map_err(|_| STAYS);
    }
    let left = all.encode().ok_or(STAYS)?;
    place.save(&left.0).map_err(|_| STAYS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::Wide;
    use std::cell::{Cell, RefCell};
    const A: &str = "S-1-5-21-1-2-3-1001";
    const B: &str = "S-1-5-21-1-2-3-1002";

    fn stored(sid: &str, password: &str) -> Stored {
        let units: Vec<u16> = password.encode_utf16().collect();
        Stored::new(sid, Wide::new(units.into_iter())).ok().unwrap()
    }
    #[derive(Default)]
    struct Fake {
        raw: RefCell<Option<Vec<u8>>>,
        unreadable: Cell<bool>,
        full: Cell<bool>,
    }
    impl Place for Fake {
        fn load(&self) -> Result<Option<Secret>, Failure> {
            if self.unreadable.get() {
                return Err(Failure::Unreadable);
            }
            Ok(self.raw.borrow().clone().map(Secret))
        }
        fn save(&self, all: &[u8]) -> Result<(), Failure> {
            if self.full.get() {
                return Err(Failure::Write);
            }
            *self.raw.borrow_mut() = Some(all.to_vec());
            Ok(())
        }
        fn delete(&self) -> Result<(), Failure> {
            if self.full.get() {
                return Err(Failure::Write);
            }
            *self.raw.borrow_mut() = None;
            Ok(())
        }
    }
    impl Fake {
        fn has(&self, who: &str, password: &str) -> bool {
            let all = all(self);
            let one = all.get(who).and_then(Stored::encode);
            one.is_some_and(|one| one.0 == stored(who, password).encode().unwrap().0)
        }
    }

    #[test]
    fn a_file_from_before_there_were_several_people_is_a_list_of_one() {
        // Written by hand, so a change of the format would be noticed.
        let mut old = vec![A.len() as u8, 0];
        old.extend(A.encode_utf16().flat_map(u16::to_le_bytes));
        old.extend([2, 0, b'p', 0, b'w', 0]);
        let place = Fake::default();
        *place.raw.borrow_mut() = Some(old.clone());
        assert_eq!(all(&place).people(), [A]);
        assert!(place.has(A, "pw"));
        assert!(all(&place).encode().unwrap().0 == old);
        store(&place, stored(B, "other")).unwrap();
        assert!(place.has(A, "pw") && place.has(B, "other"));
    }
    #[test]
    fn changing_one_password_leaves_the_others_alone() {
        let place = Fake::default();
        assert_eq!(remove(&place, A), Ok(()));
        for (who, password) in [(A, "first"), (B, "second"), (A, "third")] {
            store(&place, stored(who, password)).unwrap();
        }
        assert!(place.has(A, "third") && place.has(B, "second"));
        assert_eq!(all(&place).people().len(), 2);
        remove(&place, A).unwrap();
        assert!(all(&place).get(A).is_none() && place.has(B, "second"));
        remove(&place, A).unwrap();
        assert!(place.has(B, "second"));
        remove(&place, B).unwrap();
        assert!(place.raw.borrow().is_none());
    }
    #[test]
    fn a_failed_save_loses_nobodys_password() {
        let place = Fake::default();
        for (who, password) in [(A, "first"), (B, "second")] {
            store(&place, stored(who, password)).unwrap();
        }
        let before = place.raw.borrow().clone();
        for (fails, words) in [
            (&place.full, [FAILED, STAYS]),
            (&place.unreadable, [UNREADABLE; 2]),
        ] {
            fails.set(true);
            assert_eq!(store(&place, stored(A, "new")), Err(words[0]));
            assert_eq!(remove(&place, A), Err(words[1]));
            fails.set(false);
            assert!(*place.raw.borrow() == before);
        }
        assert!(place.has(A, "first") && place.has(B, "second"));
    }
    #[test]
    fn a_list_that_is_not_clear_opens_nothing_and_can_be_replaced() {
        let raw = |sids: &[String]| {
            let parts = sids.iter().map(|sid| stored(sid, "pw").encode().unwrap());
            parts.flat_map(|p| p.0.clone()).collect::<Vec<u8>>()
        };
        let sids: Vec<String> = (1..=6).map(|n| format!("S-1-5-21-{n}")).collect();
        let place = Fake::default();
        let five = raw(&sids[..5]);
        let twice = raw(&[A.into(), A.into()]);
        for bad in [&[][..], &five[..five.len() - 1], &raw(&sids), &twice] {
            assert!(Passwords::decode(bad).is_none());
            *place.raw.borrow_mut() = Some(bad.to_vec());
            assert!(all(&place).people().is_empty());
            store(&place, stored(B, "pw")).unwrap();
            assert_eq!(all(&place).people(), [B]);
            // It may hold this person's password.
            *place.raw.borrow_mut() = Some(bad.to_vec());
            remove(&place, A).unwrap();
            assert!(place.raw.borrow().is_none());
        }
        // There is no room for a sixth, and the five stay.
        *place.raw.borrow_mut() = Some(five.clone());
        assert_eq!(store(&place, stored(&sids[5], "pw")), Err(FAILED));
        assert!(*place.raw.borrow() == Some(five));
        store(&place, stored(&sids[0], "new")).unwrap();
        assert!(all(&place).people().len() == 5 && place.has(&sids[0], "new"));
    }
}
