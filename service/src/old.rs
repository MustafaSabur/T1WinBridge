//! Only for a PC that has a finger from before there were several people. Will be deleted.
use crate::{account::is_sid, passwords, sys};
use std::fs;
use t1_windows::{
    biometric, old,
    vault::{FOLDER, Record, Vault, data_root, private_folder},
};
use windows_sys::core::w;

/// The finger was saved for this account, and the only stored password is this one's.
fn owner(finger: Option<String>, passwords: Vec<String>) -> Option<String> {
    finger
        .filter(|who| is_sid(who))
        .or_else(|| passwords.into_iter().next())
}
/// The count of wrong fingers, and what was marked for the only person.
fn tries(old: &[u8], who: &str) -> Option<Vec<u8>> {
    let [1, misses, flags @ 0..=3] = old else {
        return None;
    };
    let mut new = vec![2, *misses];
    if *flags != 0 {
        new.extend([*flags, 0, who.len() as u8]);
        new.extend_from_slice(who.as_bytes());
    }
    Some(new)
}
/// Give the one finger to its owner, and then delete what is no longer used. Once at the start of
/// the service, before anything uses the records. It can be repeated.
pub fn adopt() {
    let (Ok(vault), Ok(root)) = (Vault::open(false), data_root()) else {
        return;
    };
    let finger = sys::read_text(w!("FingerOwner"));
    let owner = owner(finger, passwords::all(&vault).people()).unwrap_or_default();
    if !old::adopt(&vault, &owner) {
        return;
    }
    if let Ok(Some(old)) = vault.load(Record::Tries)
        && let Some(new) = tries(&old.0, &owner)
    {
        let _ = vault.save(Record::Tries, &new, true);
    }
    for name in ["custody.bin", "transaction.bin"] {
        let _ = fs::remove_file(root.join(FOLDER).join(name));
    }
    // An older copy of the same finger. Not before the new record can be read.
    let moved = root.join("T1Windows.Private.moved");
    if biometric::fingers(&vault).is_ok_and(|fingers| !fingers.is_empty())
        && private_folder(&moved, false).is_ok()
    {
        let _ = fs::remove_dir_all(moved);
    }
    sys::forget(w!("Account"));
    sys::forget(w!("FingerOwner"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{policy::Policy, signin::Why};
    #[test]
    fn the_finger_goes_to_the_account_it_was_saved_for() {
        let (a, b) = (String::from("S-1-5-21-1"), String::from("S-1-5-21-2"));
        assert_eq!(owner(None, vec![b.clone()]), Some(b.clone()));
        assert_eq!(owner(Some(a.clone()), vec![]), Some(a.clone()));
        // Someone else's password does not change whose finger it is.
        assert_eq!(owner(Some(a.clone()), vec![b.clone()]), Some(a));
        assert_eq!(owner(Some("damaged".into()), vec![b.clone()]), Some(b));
        assert_eq!(owner(None, vec![]), None);
    }
    #[test]
    fn the_count_and_the_marks_stay() {
        const A: &str = "S-1-5-21-1";
        let after = |old: &[u8]| {
            let new = tries(old, A).unwrap();
            let policy = Policy::decode(Some(&new));
            assert!(policy.encode() == new);
            (policy.misses(), policy.admit(A).err())
        };
        assert_eq!(after(&[1, 0, 0]), (0, None));
        assert_eq!(after(&[1, 3, 0]), (3, None));
        assert_eq!(after(&[1, 5, 0]), (5, Some(Why::PasswordNeeded)));
        assert_eq!(after(&[1, 0, 1]), (0, Some(Why::PasswordNeeded)));
        assert_eq!(after(&[1, 0, 2]), (0, Some(Why::PasswordChanged)));
        for other in [&[][..], &[2, 0], &[1, 0], &[1, 0, 4], &[1, 0, 0, 0]] {
            assert!(tries(other, A).is_none());
        }
    }
}
