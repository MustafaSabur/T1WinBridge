//! Only for a PC that has a finger from before there were several people. Will be deleted.
use crate::{
    biometric::pair::{Entry, Pair},
    vault::{Record, Store, Vault},
};

const MAGIC: &[u8] = b"T1WPAIR1";
const HEAD: usize = 32;

/// Give the one finger of an old record to its only owner. True if no old record is left, also
/// if there never was one.
pub fn adopt(vault: &Vault, who: &str) -> bool {
    convert(vault, who)
}
pub(crate) fn convert(store: &dyn Store, who: &str) -> bool {
    let Ok(record) = store.load(Record::Pair) else {
        return false;
    };
    let Some(record) = record.filter(|r| r.0.starts_with(MAGIC)) else {
        return true;
    };
    let new = read(&record.0, who).map(|pair| pair.encode());
    new.is_some_and(|new| store.save(Record::Pair, &new.0).is_ok())
}
fn read(old: &[u8], who: &str) -> Option<Pair> {
    let size = |at: usize| Some(u32::from_le_bytes(old.get(at..at + 4)?.try_into().ok()?) as usize);
    let (user, master) = (size(24)?, size(28)?);
    let split = HEAD.checked_add(user)?;
    if who.is_empty() || master == 0 || split.checked_add(master)? != old.len() {
        return None;
    }
    let entry = Entry {
        id: old[8..24].try_into().ok()?,
        who: who.into(),
    };
    Pair::new(vec![entry], &old[HEAD..split], &old[split..]).ok()
}
