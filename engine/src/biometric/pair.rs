//! The saved fingers. The T1 has them all under one biometric user, and names one by its id.
//! Whose finger that is stands only here. Its two exports, of the user and of the master, belong
//! together, and the T1 takes an older master no more once it was told that a newer one is saved.
//! So a change is saved next to the present record first, and takes its place when it is done.
use super::{EACH, FINGERS, Progress, Result, Step, USER};
use crate::vault::{self, Failure, Record, Secret, Store};
use std::sync::{Mutex, MutexGuard};
use t1_bridge::{
    catacomb::{
        parse_secure_catacomb_size, validate_secure_catacomb, validate_secure_catacomb_export,
    },
    commands::{
        CommandPacket, finish_save_secure_catacomb_command, load_secure_catacomb_command,
        save_secure_catacomb_command, secure_catacomb_size_command, set_active_user_command,
        validate_empty_response,
    },
    control::BiometricTransport,
    mesa::{Identity, IdentityIdentifier},
    policy::BiometricUserId,
    user_workflow::{list_user_identities, read_catacomb_states},
};

pub(crate) type Id = IdentityIdentifier;
const MAGIC: &[u8; 8] = b"T1WPAIR2";
const MAX_SID: usize = 184;
const MASTER: i64 = -1;

/// Removing a person or a finger can come at any moment. It must not be undone by a save that
/// started with the old owners. So everything below reads the owners from the disk again, and holds this.
static RECORDS: Mutex<()> = Mutex::new(());
fn hold() -> MutexGuard<'static, ()> {
    RECORDS.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct Entry {
    pub id: Id,
    /// The SID of the finger's owner. Empty until the T1 has named this finger in a check, and
    /// again when the person or this finger was removed. Then it opens nothing.
    pub who: String,
}
pub(super) fn is_sid(who: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    who.len() <= MAX_SID && who.starts_with("S-1-") && who.bytes().all(plain)
}
pub(crate) struct Pair {
    entries: Vec<Entry>,
    /// The export of the user, and from `split` on that of the master.
    exports: Secret,
    split: usize,
}
impl Pair {
    /// Without a master it is unfinished, and no use to anyone.
    pub fn new(entries: Vec<Entry>, user: &[u8], master: &[u8]) -> Result<Self> {
        for entry in &entries {
            let same = |other: fn(&Entry, &Entry) -> bool| {
                entries.iter().filter(|e| other(e, entry)).count()
            };
            let owned = !entry.who.is_empty();
            if entry.id == [0; 16]
                || same(|a, b| a.id == b.id) > 1
                || owned && (!is_sid(&entry.who) || same(|a, b| a.who == b.who) > EACH)
            {
                return Err(Step::BadPair);
            }
        }
        if !(1..=FINGERS).contains(&entries.len()) {
            return Err(Step::BadPair);
        }
        validate_secure_catacomb(user).map_err(|_| Step::BadPair)?;
        if !master.is_empty() {
            validate_secure_catacomb(master).map_err(|_| Step::BadPair)?;
        }
        let mut exports = Secret(Vec::with_capacity(user.len() + master.len()));
        exports.0.extend_from_slice(user);
        exports.0.extend_from_slice(master);
        Ok(Self {
            entries,
            exports,
            split: user.len(),
        })
    }
    pub fn encode(&self) -> Secret {
        let head = 8 + 1 + self.entries.len() * (16 + 1 + MAX_SID) + 8;
        let mut out = Secret(Vec::with_capacity(head + self.exports.0.len()));
        out.0.extend_from_slice(MAGIC);
        out.0.push(self.entries.len() as u8);
        for entry in &self.entries {
            out.0.extend_from_slice(&entry.id);
            out.0.push(entry.who.len() as u8);
            out.0.extend_from_slice(entry.who.as_bytes());
        }
        for part in [self.user(), self.master()] {
            out.0.extend_from_slice(&(part.len() as u32).to_le_bytes());
        }
        out.0.extend_from_slice(&self.exports.0);
        out
    }
    pub fn parse(record: &[u8]) -> Result<Self> {
        let mut rest = record;
        let mut take = |n: usize| -> Result<&[u8]> {
            let (part, more) = rest.split_at_checked(n).ok_or(Step::BadPair)?;
            rest = more;
            Ok(part)
        };
        if take(8)? != MAGIC {
            return Err(Step::BadPair);
        }
        let mut entries = Vec::new();
        for _ in 0..take(1)?[0] {
            let id = take(16)?.try_into().map_err(|_| Step::BadPair)?;
            let length = take(1)?[0].into();
            let who = String::from_utf8(take(length)?.to_vec()).map_err(|_| Step::BadPair)?;
            entries.push(Entry { id, who });
        }
        let mut size = || -> Result<usize> {
            let bytes = take(4)?.try_into().map_err(|_| Step::BadPair)?;
            Ok(u32::from_le_bytes(bytes) as usize)
        };
        let (user, master) = (size()?, size()?);
        let (user, master) = (take(user)?, take(master)?);
        if !rest.is_empty() {
            return Err(Step::BadPair);
        }
        Self::new(entries, user, master)
    }
    fn user(&self) -> &[u8] {
        &self.exports.0[..self.split]
    }
    fn master(&self) -> &[u8] {
        &self.exports.0[self.split..]
    }
    pub fn ids(&self) -> impl Iterator<Item = Id> {
        self.entries.iter().map(|e| e.id)
    }
    /// The fingers that may open something.
    pub fn owned(&self) -> impl Iterator<Item = Id> {
        let owned = self.entries.iter().filter(|e| !e.who.is_empty());
        owned.map(|e| e.id)
    }
    fn owner(&self, id: Id) -> Option<&str> {
        let entry = self.entries.iter().find(|e| e.id == id)?;
        (!entry.who.is_empty()).then_some(&entry.who)
    }
    /// Does the T1 have what is in this record? Fingers more or less do not matter, as long as
    /// they have no owner. If nobody has one, at least one of them must be known, or it all
    /// belongs to another system.
    fn fits(&self, live: &[Id]) -> bool {
        self.owned().all(|id| live.contains(&id)) && self.ids().any(|id| live.contains(&id))
    }
    /// Give both parts to a T1 that has no finger loaded. Then it must have those with an owner.
    fn load<T: BiometricTransport>(&self, t: &mut T, uid: BiometricUserId) -> Result<()> {
        let give = |t: &mut T, part: &[u8], step| {
            let load = load_secure_catacomb_command(part).map_err(|_| step)?;
            empty(t, load).map_err(|_| step)
        };
        let loaded = |t: &mut T, user: u32, bits: u32, step| {
            let states = read_catacomb_states(t).map_err(|_| step)?;
            let mut states = states.iter();
            let there = states.any(|e| e.user_id == user && e.state & bits == bits);
            there.then_some(()).ok_or(step)
        };
        let select = set_active_user_command(MASTER).map_err(|_| Step::LoadMaster)?;
        empty(t, select).map_err(|_| Step::LoadMaster)?;
        read_catacomb_states(t).map_err(|_| Step::LoadMaster)?;
        give(t, self.master(), Step::LoadMaster)?;
        loaded(t, u32::MAX, 1, Step::LoadMaster)?;
        give(t, self.user(), Step::LoadUser)?;
        loaded(t, uid.as_raw(), 3, Step::LoadUser)?;
        let live = list(t, uid).map_err(|_| Step::LoadUser)?;
        if self.fits(&live) {
            Ok(())
        } else {
            Err(Step::LoadUser)
        }
    }
}

fn complete(record: Secret) -> Result<Pair> {
    let pair = Pair::parse(&record.0)?;
    if pair.master().is_empty() {
        return Err(Step::BadPair);
    }
    Ok(pair)
}

type Loaded = vault::Result<Option<Secret>>;
/// What is on the disk. `next` is there only if a save did not come to its end.
#[derive(Default)]
pub(super) struct Saved {
    pub pair: Option<Pair>,
    pub next: Option<Pair>,
}
impl Saved {
    /// A file cannot be replaced while it is being read. So this waits for a save, and a save
    /// for this.
    pub fn read(store: &dyn Store) -> Result<Self> {
        let _held = hold();
        Self::held(store)
    }
    /// For whoever holds the records already.
    fn held(store: &dyn Store) -> Result<Self> {
        let next = store.load(Record::Next);
        Self::of(store.load(Record::Pair), next)
    }
    fn of(pair: Loaded, next: Loaded) -> Result<Self> {
        let next = next.ok().flatten();
        let next = next.and_then(|record| complete(record).ok());
        let pair = match pair {
            Ok(None) => None,
            Ok(Some(record)) => complete(record)
                .map(Some)
                .or_else(|step| if next.is_some() { Ok(None) } else { Err(step) })?,
            Err(_) if next.is_some() => None,
            Err(_) => return Err(Step::BadPair),
        };
        // The same exports: it took its place already, and was only not deleted. Owners have
        // been written there since.
        let next = next.filter(|next| {
            pair.as_ref()
                .is_none_or(|pair| pair.exports.0 != next.exports.0 || pair.split != next.split)
        });
        Ok(Self { pair, next })
    }
    fn newest_first(&self) -> impl Iterator<Item = &Pair> {
        self.next.iter().chain(&self.pair)
    }
    pub fn is_empty(&self) -> bool {
        self.newest_first().next().is_none()
    }
    /// The owner of each finger that has one, in the order in which they were saved.
    pub fn fingers(&self) -> Vec<String> {
        let newest = self.newest_first().next();
        let entries = newest.into_iter().flat_map(|pair| &pair.entries);
        entries
            .filter(|e| !e.who.is_empty())
            .map(|e| e.who.clone())
            .collect()
    }
    /// How many of them are this person's.
    pub fn count(&self, who: &str) -> usize {
        self.fingers().iter().filter(|one| *one == who).count()
    }
    pub fn owner(&self, id: Id) -> Option<String> {
        let owner = self.newest_first().find_map(|pair| pair.owner(id));
        owner.map(str::to_owned)
    }
    /// The record that fits what the T1 has loaded.
    pub fn fitting(&self, live: &[Id]) -> Result<&Pair> {
        let mut records = self.newest_first();
        records.find(|p| p.fits(live)).ok_or(Step::Occupied)
    }
    /// The T1 has nothing loaded: give it the newest record, and if it does not take that, the
    /// one before. What it took is the record from then on. If it took none, both stay.
    pub fn load<T: BiometricTransport>(
        &self,
        t: &mut T,
        uid: BiometricUserId,
        store: &dyn Store,
        progress: &Progress,
    ) -> Result<()> {
        let mut why = Step::Missing;
        if let Some(next) = &self.next {
            match next.load(t, uid) {
                Ok(()) => {
                    progress.mark("newest");
                    return promote(store);
                }
                Err(step) => why = step,
            }
            progress.mark("newest refused");
        }
        if let Some(pair) = &self.pair {
            pair.load(t, uid)?;
            let _held = hold();
            // Left there, it is tried again the next time.
            let _ = store.delete(Record::Next);
            return Ok(());
        }
        Err(why)
    }
}
/// The save is complete, and takes its place.
fn promote(store: &dyn Store) -> Result<()> {
    let _held = hold();
    let next = store.load(Record::Next).ok().flatten();
    let next = complete(next.ok_or(Step::Commit)?)?;
    store
        .save(Record::Pair, &next.encode().0)
        .map_err(|_| Step::Commit)?;
    // Left there, it does no harm, see `Saved::held`.
    let _ = store.delete(Record::Next);
    Ok(())
}
/// Before a change there must be one record, the one in use. Returns it, and whether the T1 has
/// not shown yet that it takes it.
pub(super) fn settle(store: &dyn Store, live: &[Id]) -> Result<(Pair, bool)> {
    let saved = Saved::read(store)?;
    let newest = saved.next.as_ref().is_some_and(|next| next.fits(live));
    saved.fitting(live)?;
    if newest {
        promote(store)?;
    } else if saved.next.is_some() {
        let _held = hold();
        let _ = store.delete(Record::Next);
    }
    let pair = Saved::read(store)?.pair.ok_or(Step::Missing)?;
    Ok((pair, newest))
}
/// Save all fingers that the T1 has now. Each step is on the disk before the T1 hears that it
/// is, so one of the two records always works. Owners stay with their fingers. A new finger has
/// none yet.
pub(super) fn commit<T: BiometricTransport>(
    t: &mut T,
    uid: BiometricUserId,
    store: &dyn Store,
    ids: &[Id],
) -> Result<()> {
    let stage = |user: &Secret, master: &[u8], step| {
        let _held = hold();
        let saved = Saved::held(store)?;
        let entries = ids.iter().map(|id| Entry {
            id: *id,
            who: saved.owner(*id).unwrap_or_default(),
        });
        let record = Pair::new(entries.collect(), &user.0, master)?.encode();
        store.save(Record::Next, &record.0).map_err(|_| step)
    };
    let user = export(t, USER).map_err(|_| Step::UserExport)?;
    stage(&user, &[], Step::UserSave)?;
    finish(t, USER).map_err(|_| Step::UserFinish)?;
    let master = export(t, MASTER).map_err(|_| Step::MasterExport)?;
    stage(&user, &master.0, Step::MasterSave)?;
    finish(t, MASTER).map_err(|_| Step::MasterFinish)?;
    let live = list(t, uid).map_err(|_| Step::Confirm)?;
    if live.len() != ids.len() || !ids.iter().all(|id| live.contains(id)) {
        return Err(Step::Confirm);
    }
    promote(store)
}
/// From now on this finger opens the account of `who`. If they have not as many others any more as
/// when it began, they were removed since, or one of their fingers was. That is not undone.
pub(super) fn own(store: &dyn Store, id: Id, who: &str, others: usize) -> Result<()> {
    let _held = hold();
    let saved = Saved::held(store)?;
    if saved.count(who) != others {
        return Err(Step::Confirm);
    }
    let (Some(mut pair), None) = (saved.pair, saved.next) else {
        return Err(Step::Confirm);
    };
    let mut entries = pair.entries.iter_mut();
    let entry = entries.find(|e| e.id == id).ok_or(Step::Confirm)?;
    if !entry.who.is_empty() {
        return Err(Step::Confirm);
    }
    entry.who = who.into();
    rewrite(store, Record::Pair, pair)
}
/// All of this person's fingers open nothing any more, or only the one with this number. The T1 is
/// not needed for that.
pub(super) fn disown(store: &dyn Store, who: &str, number: Option<u8>) -> Result<()> {
    let _held = hold();
    let (next, pair) = (store.load(Record::Next), store.load(Record::Pair));
    // A file that only cannot be read now keeps its owners, and can be the one in use later. So
    // this must not look like a file that is not there.
    let hidden = |file: &Loaded| matches!(file, Err(Failure::Unreadable));
    if hidden(&next) || hidden(&pair) {
        return Err(Step::Commit);
    }
    // Also if it is unfinished, or only was not deleted.
    let other = match &next {
        Ok(Some(record)) => Pair::parse(&record.0).ok(),
        _ => None,
    };
    let saved = Saved::of(pair, next)?;
    let theirs = |e: &&Entry| !e.who.is_empty() && e.who == who;
    let only = match number {
        None => None,
        Some(number) => {
            let newest = saved.newest_first().next().ok_or(Step::Missing)?;
            let mut theirs = newest.entries.iter().filter(theirs);
            let at = usize::from(number).checked_sub(1).ok_or(Step::Missing)?;
            if theirs.clone().count() < 2 {
                return Err(Step::Missing);
            }
            Some(theirs.nth(at).ok_or(Step::Missing)?.id)
        }
    };
    // The newest one last: until it is done, the person is still listed.
    for (slot, pair) in [(Record::Pair, saved.pair), (Record::Next, other)] {
        let Some(mut pair) = pair else { continue };
        let mut found = false;
        for entry in &mut pair.entries {
            if theirs(&&*entry) && only.is_none_or(|id| id == entry.id) {
                entry.who.clear();
                found = true;
            }
        }
        if found {
            rewrite(store, slot, pair)?;
        }
    }
    Ok(())
}
fn rewrite(store: &dyn Store, slot: Record, pair: Pair) -> Result<()> {
    let user = pair.split;
    // Through all checks again.
    let pair = Pair::new(
        pair.entries,
        &pair.exports.0[..user],
        &pair.exports.0[user..],
    )?;
    store.save(slot, &pair.encode().0).map_err(|_| Step::Commit)
}

pub(super) fn ids(live: &[Identity]) -> Vec<Id> {
    live.iter().map(|i| i.identifier()).collect()
}
fn list<T: BiometricTransport>(
    t: &mut T,
    uid: BiometricUserId,
) -> std::result::Result<Vec<Id>, ()> {
    list_user_identities(t, uid)
        .map(|live| ids(&live))
        .map_err(|_| ())
}
fn export<T: BiometricTransport>(t: &mut T, uid: i64) -> std::result::Result<Secret, ()> {
    let response = t
        .execute(&secure_catacomb_size_command(uid).map_err(|_| ())?)
        .map_err(|_| ())?;
    let size = parse_secure_catacomb_size(&response).map_err(|_| ())?;
    let blob = Secret(
        t.execute(&save_secure_catacomb_command(uid, size).map_err(|_| ())?)
            .map_err(|_| ())?,
    );
    validate_secure_catacomb_export(&blob.0, size).map_err(|_| ())?;
    Ok(blob)
}
pub(super) fn empty<T: BiometricTransport>(
    t: &mut T,
    p: CommandPacket,
) -> std::result::Result<(), ()> {
    let response = t.execute(&p).map_err(|_| ())?;
    validate_empty_response(&response).map_err(|_| ())
}
fn finish<T: BiometricTransport>(t: &mut T, uid: i64) -> std::result::Result<(), ()> {
    empty(t, finish_save_secure_catacomb_command(uid).map_err(|_| ())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "S-1-5-21-1";
    const B: &str = "S-1-5-21-2";
    fn entries(all: &[(u8, &str)]) -> Vec<Entry> {
        let one = |e: &(u8, &str)| Entry {
            id: [e.0; 16],
            who: e.1.into(),
        };
        all.iter().map(one).collect()
    }
    #[test]
    fn a_record_reads_as_it_was_written_and_only_so() {
        let pair = Pair::new(entries(&[(1, A), (2, "")]), b"user", b"master")
            .ok()
            .unwrap();
        let bytes = pair.encode();
        let expected = [
            &b"T1WPAIR2\x02"[..],
            &[1; 16],
            b"\x0aS-1-5-21-1",
            &[2; 16],
            b"\0\x04\0\0\0\x06\0\0\0usermaster",
        ];
        assert!(bytes.0 == expected.concat());
        let again = Pair::parse(&bytes.0).ok().unwrap();
        assert!(again.encode().0 == bytes.0);
        assert_eq!(
            (again.user(), again.master()),
            (&b"user"[..], &b"master"[..])
        );
        assert_eq!(again.owner([1; 16]), Some(A));
        assert_eq!((again.owner([2; 16]), again.owner([3; 16])), (None, None));
        for cut in 0..bytes.0.len() {
            assert!(Pair::parse(&bytes.0[..cut]).is_err(), "{cut}");
        }
        assert!(Pair::parse(&[&bytes.0[..], b"x"].concat()).is_err());
        for at in 0..9 {
            let mut other = bytes.0.clone();
            other[at] ^= 1;
            assert!(Pair::parse(&other).is_err(), "{at}");
        }
    }
    #[test]
    fn a_record_that_is_not_clear_is_refused() {
        let long = format!("S-1-{}", "1".repeat(181));
        let new = |all: &[(u8, &str)]| Pair::new(entries(all), b"user", b"master").is_ok();
        for good in [
            &[(1, A)][..],
            &[(1, "")],
            &[(1, &long[..184])],
            &[(1, A), (2, A)],
            &[(1, A), (2, B), (3, A), (4, B), (5, "")],
            &[(1, A), (2, B), (3, ""), (4, ""), (5, "")],
        ] {
            assert!(new(good));
        }
        for bad in [
            &[][..],
            &[(0, A)],
            &[(1, A), (1, B)],
            &[(1, A), (1, A)],
            &[(1, ""), (1, "")],
            &[(1, A), (2, A), (3, A)],
            &[(1, A), (2, B), (3, A), (4, A)],
            &[(1, &long)],
            &[(1, "S-1-5 21")],
            &[(1, "S-1-5\n")],
            &[(1, "S-1-\u{e9}")],
            &[(1, "s-1-5-21-1")],
            &[(1, "someone")],
            &[(1, A), (2, B), (3, ""), (4, ""), (5, ""), (6, "")],
        ] {
            assert!(!new(bad));
        }
        assert!(Pair::new(entries(&[(1, A)]), b"", b"master").is_err());
    }
    #[test]
    fn a_record_fits_if_every_owner_has_their_finger() {
        for (saved, live, fits) in [
            (&[(1, A), (2, B)][..], &[1, 2][..], true),
            (&[(1, A), (2, B)], &[3, 2, 1], true),
            (&[(1, A), (2, "")], &[1], true),
            (&[(1, A), (2, B)], &[1], false),
            (&[(1, A), (2, A)], &[1], false),
            (&[(1, A), (2, "")], &[2], false),
            (&[(1, ""), (2, "")], &[2], true),
            (&[(1, "")], &[3], false),
            (&[(1, "")], &[], false),
        ] {
            let pair = Pair::new(entries(saved), b"user", b"master").ok().unwrap();
            let live: Vec<Id> = live.iter().map(|n| [*n; 16]).collect();
            assert_eq!(pair.fits(&live), fits);
        }
    }
}
