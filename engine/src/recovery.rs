//! Undo an unfinished switch after a crash or power loss. The record says
//! what this program itself changed. Anything else is reported, never fixed.
//! The service has its own record. Making or removing the driver links has one
//! that the service can read as well.
use crate::{
    binding::bar::{self, Left},
    bootcamp::Aside,
    device_key::{Key, Selection},
    home::{self, Home},
    hub::Map,
    pause::{self, Control, Dps},
    pnp::Bridge,
    registry::{self, Name},
    trial,
    vault::{Failure, Record, Vault},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// Where a change is written down before it is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keeper {
    /// The service's own.
    Vault,
    /// For everything that runs on a desktop. That cannot open the service's folder, and the
    /// service is what undoes a change after a power loss. Only administrators can write there.
    Registry,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pending {
    /// The USB setting, and the drivers of the Touch Bar's functions while they change.
    pub selector: bool,
    pub diagnostics: bool,
}
impl Pending {
    fn encode(self) -> [u8; 3] {
        [1, self.selector as u8, self.diagnostics as u8]
    }
    fn decode(b: &[u8]) -> Option<Self> {
        match b {
            [1, s @ 0..=1, d @ 0..=1] => Some(Self {
                selector: *s == 1,
                diagnostics: *d == 1,
            }),
            _ => None,
        }
    }
    fn bits(self) -> u32 {
        self.selector as u32 | (self.diagnostics as u32) << 1
    }
    fn from_bits(n: u32) -> Option<Self> {
        (n < 4).then_some(Self {
            selector: n & 1 != 0,
            diagnostics: n & 2 != 0,
        })
    }
    fn load(vault: &Vault) -> Option<Self> {
        match vault.load(Record::Switch) {
            Ok(None) => Some(Self::default()),
            Ok(Some(b)) => Self::decode(&b.0),
            Err(_) => None,
        }
    }
    fn load_from(keeper: Keeper) -> Option<Self> {
        match keeper {
            Keeper::Vault => Self::load(&Vault::open(false).ok()?),
            Keeper::Registry => Self::load_registry(),
        }
    }
    fn load_registry() -> Option<Self> {
        registry::load(Name::Unfinished)?.map_or(Some(Self::default()), Self::from_bits)
    }
    /// On disk before the T1 is touched.
    fn save_registry(self) -> bool {
        let bits = (self != Self::default()).then_some(self.bits());
        registry::save(Name::Unfinished, bits)
    }
}
/// Change the record durably. False means it could not be saved.
pub(crate) fn note(keeper: Keeper, change: impl FnOnce(&mut Pending)) -> bool {
    let Some(before) = Pending::load_from(keeper) else {
        return false;
    };
    let mut after = before;
    change(&mut after);
    after == before
        || match keeper {
            Keeper::Vault => Vault::open(false)
                .is_ok_and(|vault| vault.save(Record::Switch, &after.encode(), true).is_ok()),
            Keeper::Registry => after.save_registry(),
        }
}

/// The same as `Pending::diagnostics`, in case the record could not be saved.
static PAUSED: AtomicBool = AtomicBool::new(false);
pub(crate) fn paused() {
    PAUSED.store(true, Ordering::Release);
}
/// Start Windows' Diagnostic Policy Service again if a check left it paused.
/// False if it should run and does not.
pub fn resume_diagnostics() -> bool {
    let recorded = match Vault::open(false) {
        Ok(vault) => Pending::load(&vault).map(|p| p.diagnostics),
        Err(Failure::Directory) => Some(false),
        Err(_) => None,
    };
    if !owed(PAUSED.load(Ordering::Acquire), recorded) {
        return recorded.is_some();
    }
    let running = Dps::open().is_some_and(|d| d.start());
    if running {
        forget_diagnostics();
    }
    running
}
/// For a shutdown: Windows starts that service itself the next time.
pub fn forget_diagnostics() {
    PAUSED.store(false, Ordering::Release);
    note(Keeper::Vault, |p| p.diagnostics = false);
}
/// Never start a service that someone else may have stopped.
fn owed(paused: bool, recorded: Option<bool>) -> bool {
    paused || recorded == Some(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovered {
    /// Nothing was unfinished. The T1 was only read.
    Clean,
    Restored,
    /// There is nothing yet that this program could have changed.
    Unused,
    /// Enrolling or another test is using the T1.
    Busy,
    Failed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// Someone else's USB override. Leave it alone.
    Foreign,
    Do {
        /// Set or clear the USB setting, as it belongs.
        select: bool,
        restart: bool,
    },
}
fn plan(home: Home, noted: bool, now: Selection, active: u8) -> Plan {
    match now {
        Selection::Foreign => Plan::Foreign,
        Selection::Ours if home == Home::BootCamp && !noted => Plan::Foreign,
        _ => Plan::Do {
            select: !home.fits(now),
            restart: active != home.mode(),
        },
    }
}
fn wait<T>(limit: Duration, mut query: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(v) = query() {
            return Some(v);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(300));
    }
}

/// Is there still something to undo that a desktop program noted, or the mode where the T1
/// stays while this program is installed? Also true if that is unclear. A paused diagnostics
/// service does not count, because Windows starts it at the next start.
pub fn unfinished() -> bool {
    is_unfinished(home::read(), Pending::load_registry())
}
fn is_unfinished(home: Option<Home>, noted: Option<Pending>) -> bool {
    home != Some(Home::BootCamp) || noted.is_none_or(|p| p.selector)
}
/// Can the setting that switches the T1 still be there, whoever made it? Also true if the T1
/// cannot be found now. It is only read, so this also works in Safe Mode.
pub fn maybe_selected() -> bool {
    let clean = || Key::hardware(Bridge::find()?.node, false)?.clean();
    clean() != Ok(true)
}
/// May the T1 be left alone, because there is nothing that this program could have changed?
/// The record of a use from Boot Camp mode is cleared right after the first switch. So if a
/// desktop program was ended while it used the T1, only the T1's mode still tells.
fn unused(
    desktop: bool,
    home: Home,
    folder: bool,
    noted: Option<Pending>,
    mode: impl FnOnce() -> Option<u8>,
) -> bool {
    let nothing = home == Home::BootCamp && !folder && noted == Some(Pending::default());
    nothing && (!desktop || mode().is_none_or(|mode| mode == 1))
}
fn together(all: Vec<Pending>) -> Pending {
    Pending {
        selector: all.iter().any(|p| p.selector),
        diagnostics: all.iter().any(|p| p.diagnostics),
    }
}
/// The service runs this once when it starts, before it accepts any request.
/// A program on the `desktop` runs it for the desktop's own record. It cannot open the other.
pub fn recover(desktop: bool) -> Recovered {
    let keepers = if desktop {
        vec![Keeper::Registry]
    } else {
        match Vault::open(false) {
            Ok(_) => vec![Keeper::Vault, Keeper::Registry],
            // The first links are made before there is a finger.
            Err(Failure::Directory) => vec![Keeper::Registry],
            Err(_) => return Recovered::Failed,
        }
    };
    let noted = || {
        let all: Option<Vec<_>> = keepers.iter().map(|k| Pending::load_from(*k)).collect();
        all.map(together)
    };
    let mode = || Some(Map::read(&Bridge::find().ok()?).ok()?.active);
    let Some(before) = home::read() else {
        return Recovered::Failed;
    };
    if unused(desktop, before, keepers.len() > 1, noted(), mode) {
        return Recovered::Unused;
    }
    let Some(_exclusive) = trial::exclusive() else {
        return Recovered::Busy;
    };
    let _aside = Aside::new();
    // Read only now. Before, it could have been the record of a program still at work.
    let (Some(pending), Some(home)) = (noted(), home::read()) else {
        return Recovered::Failed;
    };
    let settle = |change: fn(&mut Pending)| keepers.iter().all(|k| note(*k, change));
    let mut changed = false;
    if pending.diagnostics {
        changed = true;
        if !Dps::open().is_some_and(|d| d.start()) || !settle(|p| p.diagnostics = false) {
            return Recovered::Failed;
        }
    }
    // The T1 can appear a little later than this service during startup.
    let Some((t1, active)) = wait(Duration::from_secs(30), || {
        let t1 = Bridge::find().ok()?;
        let active = Map::read(&t1).ok()?.active;
        Some((t1, active))
    }) else {
        return Recovered::Failed;
    };
    let Ok(key) = Key::hardware(t1.node, true) else {
        return Recovered::Failed;
    };
    let Ok(now) = key.selection() else {
        return Recovered::Failed;
    };
    let Plan::Do { select, restart } = plan(home, pending.selector, now, active) else {
        return Recovered::Failed;
    };
    if select {
        changed = true;
        let done = match home {
            Home::BootCamp => key.restore(),
            Home::Full => key.request_full(),
        };
        if done.is_err() {
            return Recovered::Failed;
        }
    }
    // Not on disk yet: then the record stays for the next start, see `Trial::clear`.
    let mut done = key.flush();
    if restart {
        changed = true;
        let dps = Dps::open();
        let out = pause::around(
            dps.as_ref().map(|d| d as &dyn Control),
            false,
            &|on| note(keepers[0], |p| p.diagnostics = on),
            || trial::restart_device(&t1.id),
        );
        if out.result != Some(true) || !out.restored {
            return Recovered::Failed;
        }
    }
    // After a crash while the Touch Bar was taken over or given back.
    if home == Home::BootCamp {
        let left = bar::clean_up(&t1, pending.selector, restart);
        changed |= left != Left::Nothing;
        // Otherwise the next start tries again. The sensor does not depend on it. The drivers
        // and the record are in different files of Windows' registry, like the selector.
        done &= left != Left::Something && key.flush();
    }
    if pending.selector && done && !settle(|p| p.selector = false) {
        return Recovered::Failed;
    }
    let there = || Bridge::find().ok().filter(|t1| trial::at_home(home, t1));
    if restart && wait(Duration::from_secs(10), there).is_none() {
        return Recovered::Failed;
    }
    if changed {
        Recovered::Restored
    } else {
        Recovered::Clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_our_own_override_is_ever_cleared() {
        for active in [1, 2] {
            for home in [Home::BootCamp, Home::Full] {
                for noted in [true, false] {
                    assert_eq!(plan(home, noted, Selection::Foreign, active), Plan::Foreign);
                }
            }
            assert_eq!(
                plan(Home::BootCamp, false, Selection::Ours, active),
                Plan::Foreign
            );
            let clear = plan(Home::BootCamp, true, Selection::Ours, active);
            assert_eq!(clear, steps(true, active == 2));
        }
    }
    fn steps(select: bool, restart: bool) -> Plan {
        Plan::Do { select, restart }
    }
    #[test]
    fn the_standing_full_mode_is_brought_back() {
        for noted in [true, false] {
            let plan = |now, active| plan(Home::Full, noted, now, active);
            assert_eq!(plan(Selection::Ours, 2), steps(false, false));
            assert_eq!(plan(Selection::Ours, 1), steps(false, true));
            // Windows made a new record for the T1, or the power failed too early.
            assert_eq!(plan(Selection::Default, 1), steps(true, true));
            assert_eq!(plan(Selection::Default, 2), steps(true, false));
        }
    }
    #[test]
    fn a_healthy_t1_is_left_alone() {
        for noted in [true, false] {
            let plan = |active| plan(Home::BootCamp, noted, Selection::Default, active);
            assert_eq!(plan(1), steps(false, false));
            assert_eq!(plan(2), steps(false, true));
        }
    }
    #[test]
    fn the_diagnostics_service_is_started_only_if_we_paused_it() {
        assert!(owed(true, None) && owed(true, Some(false)) && owed(false, Some(true)));
        assert!(!owed(false, None) && !owed(false, Some(false)));
    }
    #[test]
    fn damaged_records_are_not_guessed() {
        for p in [(false, false), (true, false), (false, true), (true, true)] {
            let p = Pending {
                selector: p.0,
                diagnostics: p.1,
            };
            assert_eq!(Pending::decode(&p.encode()), Some(p));
            assert_eq!(Pending::from_bits(p.bits()), Some(p));
        }
        assert_eq!(Pending::from_bits(4), None);
        assert_eq!(Pending::from_bits(u32::MAX), None);
        for bad in [&[][..], &[1, 0], &[1, 2, 0], &[2, 0, 0], &[1, 0, 0, 0]] {
            assert_eq!(Pending::decode(bad), None);
        }
    }
    #[test]
    fn only_a_noted_switch_is_worth_keeping() {
        let of = |selector, diagnostics| {
            Some(Pending {
                selector,
                diagnostics,
            })
        };
        let left = |noted| is_unfinished(Some(Home::BootCamp), noted);
        assert!(left(of(true, false)) && left(of(true, true)));
        assert!(left(None), "damaged");
        assert!(!left(of(false, false)) && !left(of(false, true)));
        // The T1 is still to go back, or that is unclear.
        for home in [Some(Home::Full), None] {
            assert!(is_unfinished(home, of(false, false)));
        }
    }
    #[test]
    fn an_ordinary_account_cannot_record_or_recover() {
        assert!(!note(Keeper::Vault, |p| p.selector = true));
        assert_eq!(recover(false), Recovered::Failed);
    }
    #[test]
    fn a_t1_left_in_the_wrong_mode_is_found_without_a_record() {
        let none = Some(Pending::default());
        let left =
            |desktop, folder, noted, mode| unused(desktop, Home::BootCamp, folder, noted, || mode);
        // The app was ended during the first linking.
        assert!(!left(true, false, none, Some(2)));
        // In its normal mode, or not to be found.
        assert!(left(true, false, none, Some(1)));
        assert!(left(true, false, none, None));
        // The service undoes only what is written down.
        assert!(left(false, false, none, Some(2)));
        for desktop in [true, false] {
            let noted = Some(Pending {
                selector: true,
                diagnostics: false,
            });
            assert!(!left(desktop, false, noted, Some(1)));
            assert!(!left(desktop, false, None, Some(1)));
            assert!(!left(desktop, true, none, Some(1)));
            assert!(!unused(desktop, Home::Full, false, none, || Some(2)));
        }
    }
    #[test]
    fn a_change_noted_in_either_place_is_undone() {
        let of = |selector, diagnostics| Pending {
            selector,
            diagnostics,
        };
        let none = of(false, false);
        assert_eq!(together(vec![none, none]), none);
        assert_eq!(together(vec![]), none);
        assert_eq!(together(vec![none, of(true, false)]), of(true, false));
        let both = vec![of(false, true), of(true, false)];
        assert_eq!(together(both), of(true, true));
    }
}
