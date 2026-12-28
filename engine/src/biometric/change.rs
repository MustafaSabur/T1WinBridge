//! Adding one finger of a person, and taking fingers out that belong to nobody. A new finger is
//! saved without an owner. It gets one only after the T1 has named it in a scan.
use super::{
    EACH, FINGERS, PEOPLE, Progress, Result, Step,
    pair::{self, Id, Saved},
    serve::{LIFT, ready, scan},
    startup::Stage,
    work::{Outcome, Reader, Work},
};
use crate::vault::{Record, Store};
use std::{sync::atomic::Ordering, time::Duration};

/// To see that the finger is saved, and to lift it.
const PAUSE: Duration = Duration::from_millis(1300);
const TRIES: usize = 3;

pub(super) fn has_keys(store: &dyn Store) -> Result<bool> {
    let keys = store.load(Record::Keybag).map_err(|_| Step::Store)?;
    Ok(keys.is_some())
}
/// Everything that can be said without the T1. Returns what is saved so far.
pub(super) fn allowed(store: &dyn Store, who: &str) -> Result<Saved> {
    if !pair::is_sid(who) {
        return Err(Step::Owner);
    }
    let saved = Saved::read(store)?;
    let (mut people, theirs) = (saved.fingers(), saved.count(who));
    if theirs >= EACH {
        return Err(Step::Listed);
    }
    let fingers = people.len();
    people.sort_unstable();
    people.dedup();
    if fingers >= FINGERS || theirs == 0 && people.len() >= PEOPLE {
        return Err(Step::Full);
    }
    if !saved.is_empty() && !has_keys(store)? {
        return Err(Step::Missing);
    }
    Ok(saved)
}
pub(super) fn enroll(
    r: &impl Reader,
    store: &dyn Store,
    progress: &Progress,
    who: &str,
) -> Result<()> {
    let saved = allowed(store, who)?;
    let others = saved.count(who);
    let first = prepare(r, store, progress, &saved)?;
    let Outcome::Enrolled(id) = r.session(Work::Enroll { first })? else {
        return Err(Step::Confirm);
    };
    progress.update(Step::Approved);
    r.wait(PAUSE);
    let checked = check(r, store, progress, id);
    if matches!(
        checked,
        Err(Step::Duplicate | Step::Unconfirmed | Step::TimedOut)
    ) {
        // Once. If it stays, it opens nothing, and the next change takes it out.
        let left = tidy_up(r, store).is_err_and(|step| step != Step::Cancelled);
        progress.uneasy.store(left, Ordering::Release);
        progress.detail.store(0, Ordering::Release);
        return checked;
    }
    checked?;
    pair::own(store, id, who, others)?;
    progress.saved.store(true, Ordering::Release);
    Ok(())
}
/// Get the T1 ready for a new finger. Returns whether it is the first one.
fn prepare(r: &impl Reader, store: &dyn Store, progress: &Progress, saved: &Saved) -> Result<bool> {
    if !saved.is_empty() {
        return match ready(r, progress, saved, true) {
            Ok(_) => Ok(false),
            // It has nothing loaded and does not take the record. But that has nobody's finger.
            Err(Step::LoadMaster | Step::LoadUser) if saved.fingers().is_empty() => {
                r.keys(Stage::Relay)?;
                Ok(true)
            }
            Err(step) => Err(step),
        };
    }
    // Fail closed on any existing visible fingerprint, malformed list, or inability to query the
    // T1. Do this before creating a keybag.
    if !r.live()?.is_empty() {
        return Err(Step::Occupied);
    }
    if !has_keys(store)? {
        r.keys(Stage::Bootstrap)?;
    }
    r.keys(Stage::InitialRelay)?;
    Ok(true)
}
/// Is it really this finger that the T1 names now?
fn check(r: &impl Reader, store: &dyn Store, progress: &Progress, id: Id) -> Result<()> {
    let saved = Saved::read(store)?;
    r.keys(Stage::Relay)?;
    for _ in 0..TRIES {
        let touched = scan(
            || r.session(Work::Match(&saved, Some(id))),
            || r.keys(Stage::Relay),
            || r.missing(),
        );
        match touched {
            Ok(named) if named == id => return Ok(()),
            Ok(_) => return Err(Step::Duplicate),
            Err(Step::Rejected) => {
                progress.update(Step::Rejected);
                r.wait(LIFT);
            }
            Err(step) => return Err(step),
        }
    }
    Err(Step::Unconfirmed)
}
fn tidy_up(r: &impl Reader, store: &dyn Store) -> Result<()> {
    if Saved::read(store)?.fingers().is_empty() {
        return Ok(());
    }
    r.keys(Stage::Relay)?;
    r.session(Work::Tidy).map(drop)
}
pub(super) fn tidy(r: &impl Reader, store: &dyn Store, progress: &Progress) -> Result<()> {
    ready(r, progress, &super::serve::committed(store)?, true)?;
    r.session(Work::Tidy).map(drop)
}
