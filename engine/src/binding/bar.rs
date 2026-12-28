//! WinUSB for the two functions of the Touch Bar: the display and the touch part. They have
//! it only while the T1 stays in full mode, see `home`. In Boot Camp mode Windows has the
//! same two device records for other parts of the T1, with Windows' and Apple's own drivers.
//! So these links cannot be in the driver package, and they are taken away again before the
//! T1 goes back.
use super::{
    Candidate, Inbox, Key, Set,
    access::{note, wait_for},
    checked,
};
use crate::{
    home::{self, Home},
    hub::Map,
    pnp::{self, Bridge, Result, wide},
    registry,
    touchbar::Holder,
    trial,
    winusb::{BAR, Function, Interface},
};
use std::{
    fmt,
    mem::size_of,
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;

/// For Windows to settle a function after a switch.
const SETTLE: Duration = Duration::from_secs(8);
/// For one driver change to show.
const CHANGE: Duration = Duration::from_secs(5);
/// Boot Camp's driver for the keys on the Touch Bar.
const APPLES: &str = "AppleDFR";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Look {
    id: String,
    service: String,
    started: bool,
    problem: u32,
    marked: bool,
    /// Drivers below the main one.
    filters: Vec<String>,
}
impl fmt::Display for Look {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.write_str(if self.service.is_empty() {
            "no driver"
        } else {
            &self.service
        })?;
        if self.started {
            out.write_str(", started")?;
        }
        write!(out, ", problem {}", self.problem)?;
        if self.marked {
            out.write_str(", marked")?;
        }
        if !self.filters.is_empty() {
            write!(out, ", with {}", self.filters.join(" and "))?;
        }
        Ok(())
    }
}
impl Look {
    fn is(&self, service: &str) -> bool {
        self.service.eq_ignore_ascii_case(service)
    }
    fn runs(&self) -> bool {
        self.started && self.problem == 0
    }
    fn ours(&self) -> bool {
        self.is("WinUSB") && self.runs() && self.marked
    }
    /// Windows is done with it: it runs, or clearly does not.
    fn settled(&self) -> bool {
        self.started || matches!(self.problem, 10 | 28 | 31 | 37 | 39)
    }
    /// As in Boot Camp mode without this program. Apple's driver for the keys sits below
    /// Windows' own, if this PC has it.
    fn at_home(&self, f: Function, has_apples: bool) -> bool {
        let apples = |s: &String| s.eq_ignore_ascii_case(APPLES);
        self.is("HidUsb")
            && self.runs()
            && (f != Function::Touch || !has_apples || self.filters.iter().any(apples))
    }
    /// Something here was made by this program, or for it.
    fn touched(&self) -> bool {
        self.marked || self.is("WinUSB")
    }
    /// In Boot Camp mode: is there something to put right? If a change was `noted`, a mark or
    /// WinUSB is not all that counts: Apple's driver can be missing without them.
    fn wrong(&self, f: Function, noted: bool, has_apples: bool) -> bool {
        self.touched() || (noted && !self.at_home(f, has_apples))
    }
}
fn look(t1: &Bridge, f: Function) -> Result<Look> {
    let now = Bridge::find()?;
    if now.id != t1.id {
        return Err("T1 changed".into());
    }
    let id = now
        .children()?
        .into_iter()
        .find(|c| c.number == f as u8)
        .ok_or("a part of the Touch Bar is missing")?
        .id;
    let node = pnp::locate(&id)?;
    let (started, problem) = pnp::status(node)?;
    Ok(Look {
        id,
        service: pnp::service_if_any(node)?.unwrap_or_default(),
        started,
        problem,
        marked: Key::counts(node, f)?,
        filters: pnp::lower_filters(node)?,
    })
}
/// Wait until two looks in a row are the same, and are what is wanted.
fn settle(t1: &Bridge, f: Function, max: Duration, wanted: impl Fn(&Look) -> bool) -> Result<Look> {
    let mut last: Option<Look> = None;
    let done = wait_for(max, || {
        let now = look(t1, f).ok().filter(&wanted);
        let same = now.is_some() && now == last;
        last = now;
        same.then(|| last.clone()).flatten()
    });
    done.ok_or_else(|| match look(t1, f) {
        Ok(now) => format!("{f:?} did not settle: {now}"),
        Err(why) => why,
    })
}
/// Give both to this program. Only while the T1 is in full mode.
pub(crate) fn bind(t1: &Bridge) -> Result<()> {
    if Map::read(t1)?.active != Home::Full.mode() {
        return Err("not in full mode".into());
    }
    BAR.into_iter().try_for_each(|f| bind_one(t1, f))
}
fn bind_one(t1: &Bridge, f: Function) -> Result<()> {
    let first = settle(t1, f, SETTLE, Look::settled)?;
    if first.ours() {
        return Ok(());
    }
    note(&format!("{f:?} was {first}."));
    // The touch part keeps the record of Apple's driver from Boot Camp mode, which is of no
    // use here. Nothing should run on the display, except WinUSB that lost our mark.
    if first.started && f != Function::Touch && !first.is("WinUSB") {
        return Err(format!("{f:?} has another driver"));
    }
    let node = pnp::locate(&first.id)?;
    // Should Windows drop the mark during the installation, do the same once more.
    for _ in 0..2 {
        let candidate = Candidate::prepare(&first.id, Inbox::WinUsb)?;
        if candidate.info.DevInst != node || !candidate.verify(Inbox::WinUsb)? {
            return Err("driver preflight failed".into());
        }
        let key = Key::hardware(node, true)?;
        if !key.assigned(f)? {
            key.register(f)?;
        }
        drop(key);
        // Apple's filter would stop WinUSB. Its package puts it back later.
        if !pnp::lower_filters(node)?.is_empty() {
            pnp::drop_lower_filters(node)?;
        }
        if let Err(why) = candidate.apply(node, Some(Inbox::WinUsb)) {
            note(&format!("{f:?}: {why}."));
        }
        // Windows takes the change only at the next start of the device.
        if look(t1, f).is_ok_and(|now| !now.runs() || !now.filters.is_empty()) {
            pnp::drop_lower_filters(node)?;
            trial::restart_device(&first.id);
        }
        let now = settle(t1, f, CHANGE, |now| now.is("WinUSB") && now.runs())?;
        note(&format!("{f:?} is {now}."));
        if now.ours() {
            return Ok(());
        }
    }
    Err(format!("{f:?} did not keep our mark"))
}
fn unmark(t1: &Bridge, f: Function) -> Result<()> {
    let node = pnp::locate(&look(t1, f)?.id)?;
    Key::hardware(node, true)?.unregister(f)
}
/// Still in full mode, before the T1 goes back: give the touch part to Apple's driver. The
/// display needs nothing: in Boot Camp mode Windows chooses its driver anew.
pub(crate) fn hand_back(t1: &Bridge) {
    let f = Function::Touch;
    if let Ok(now) = look(t1, f)
        && now.touched()
    {
        let done = unmark(t1, f).and_then(|()| best_driver(&now.id));
        // Windows asks for a restart then. The switch back is one.
        let words = done.map_or_else(|why| why, |()| "done".into());
        note(&format!("{f:?} back to its own driver: {words}."));
    }
}
/// Without a T1 that can switch now: Windows chooses the drivers itself when it finds the
/// changed functions at its next start. It is told so, to be sure.
pub(crate) fn hand_back_later(t1: &Bridge) {
    let has_apples = registry::has_driver(APPLES);
    for f in BAR {
        if let Ok(now) = look(t1, f)
            && (now.touched() || !now.at_home(f, has_apples))
        {
            let _ = unmark(t1, f);
            let _ = pnp::locate(&now.id).and_then(pnp::reinstall_later);
        }
    }
}
/// The service draws in another process, and stops when it sees that the mode changed.
pub(crate) fn wait_until_free(t1: &Bridge) {
    // Only one program at a time can open them.
    let free = || BAR.into_iter().all(|f| Interface::open(t1, f).is_ok());
    if wait_for(CHANGE, || free().then_some(())).is_none() {
        note("The Touch Bar was still in use, or could not be opened.");
    }
}
/// Let Windows choose, the same as "search automatically" in Device Manager.
fn best_driver(id: &str) -> Result<()> {
    // SAFETY: a private device list with one element, and Windows' own choice of driver.
    unsafe {
        let raw = SetupDiCreateDeviceInfoList(null(), null_mut());
        if raw == -1 {
            return Err("device list creation failed".into());
        }
        let set = Set(raw);
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        checked(
            SetupDiOpenDeviceInfoW(set.0, wide(id).as_ptr(), null_mut(), 0, &mut info),
            "open the function",
        )?;
        let mut reboot = 0;
        checked(
            DiInstallDevice(null_mut(), set.0, &info, null(), 0, &mut reboot),
            "best driver",
        )?;
        if reboot != 0 {
            return Err("done, with a restart of the device".into());
        }
    }
    Ok(())
}
/// Back in Boot Camp mode: both must have their own drivers again. Changes nothing if they do.
pub(crate) fn come_back(t1: &Bridge) -> bool {
    let has_apples = registry::has_driver(APPLES);
    let mut all = true;
    for f in BAR {
        let home = |max| settle(t1, f, max, |now| now.at_home(f, has_apples));
        let mut done = home(SETTLE);
        if done.is_err()
            && let Ok(now) = look(t1, f)
        {
            note(&format!("{f:?} was {now}."));
            let _ = best_driver(&now.id);
            trial::restart_device(&now.id);
            done = home(SETTLE);
        }
        if let Err(why) = &done {
            note(&format!("{why}."));
        }
        // A mark is only a name, and does nothing without WinUSB.
        let _ = unmark(t1, f);
        all &= done.is_ok();
    }
    all
}
/// What `clean_up` found in Boot Camp mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    Nothing,
    /// There was something of ours, and it is gone.
    Gone,
    /// It is not gone, or that is unclear.
    Something,
}
/// After a crash. `noted` if something was written down, `switched` if the T1 was switched just
/// now. In both cases Windows may still be at work on the two.
pub(crate) fn clean_up(t1: &Bridge, noted: bool, switched: bool) -> Left {
    let has_apples = registry::has_driver(APPLES);
    let found = BAR.map(|f| {
        let now = if noted || switched {
            settle(t1, f, SETTLE, Look::settled)
        } else {
            look(t1, f)
        };
        now.map(|now| now.wrong(f, noted, has_apples))
    });
    if found.contains(&Ok(true)) {
        if come_back(t1) {
            Left::Gone
        } else {
            Left::Something
        }
    } else if (noted || switched) && found.iter().any(Result::is_err) {
        Left::Something
    } else {
        Left::Nothing
    }
}
pub fn holder() -> Holder {
    if home::read() != Some(Home::Full) {
        return Holder::Unclear;
    }
    let Ok(t1) = Bridge::find() else {
        return Holder::Unclear;
    };
    held(BAR.map(|f| look(&t1, f).ok()))
}
fn held(both: [Option<Look>; 2]) -> Holder {
    let is = |test: fn(&Look) -> bool| both.iter().all(|now| now.as_ref().is_some_and(test));
    if is(Look::ours) {
        Holder::Ours
    } else if is(Look::settled) {
        Holder::Other
    } else {
        Holder::Unclear
    }
}
/// Windows can give both to another driver, as it does with the sensor's functions. Take them
/// back.
pub fn mend() -> Holder {
    if home::read() != Some(Home::Full) {
        return Holder::Unclear;
    }
    let Some(_exclusive) = trial::exclusive() else {
        return Holder::Unclear;
    };
    if Bridge::find().is_ok_and(|t1| bind(&t1).is_ok()) {
        Holder::Ours
    } else {
        holder()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn look(service: &str, started: bool, problem: u32) -> Look {
        Look {
            id: String::new(),
            service: service.into(),
            started,
            problem,
            marked: false,
            filters: Vec::new(),
        }
    }
    #[test]
    fn what_a_real_t1_showed_is_understood() {
        // Right after the switch to full mode.
        let display = look("", false, 28);
        let touch = Look {
            filters: vec!["AppleDFR".into()],
            ..look("HidUsb", false, 10)
        };
        assert!(display.settled() && touch.settled());
        assert!(!display.ours() && !touch.ours() && !touch.at_home(Function::Touch, true));
        // With our links. A mark alone, or WinUSB alone, is not one.
        let linked = Look {
            marked: true,
            ..look("WINUSB", true, 0)
        };
        assert!(linked.ours() && linked.settled());
        let unmarked = look("WINUSB", true, 0);
        assert!(!unmarked.ours() && unmarked.touched());
        assert!(
            !Look {
                marked: true,
                ..display
            }
            .ours()
        );
        // Back in Boot Camp mode. The mark of the display was still there.
        let keys = Look {
            started: true,
            problem: 0,
            ..touch
        };
        let sensor = Look {
            marked: true,
            ..look("HidUsb", true, 0)
        };
        for has_apples in [true, false] {
            assert!(keys.at_home(Function::Touch, has_apples));
            assert!(sensor.at_home(Function::Display, has_apples));
            assert!(!linked.at_home(Function::Display, has_apples));
        }
        assert!(!keys.touched() && sensor.touched());
        // Apple's driver has to be back, unless this PC never had it.
        assert!(!sensor.at_home(Function::Touch, true));
        assert!(sensor.at_home(Function::Touch, false));
        // It can also be missing without any mark. That counts only after a change of ours.
        let plain = look("HidUsb", true, 0);
        assert!(plain.wrong(Function::Touch, true, true));
        assert!(!plain.wrong(Function::Touch, false, true));
        assert!(!plain.wrong(Function::Touch, true, false));
        assert!(!plain.wrong(Function::Display, true, true));
        assert!(!keys.wrong(Function::Touch, true, true));
        assert!(sensor.wrong(Function::Display, false, true));
        // Not finished yet.
        assert!(!look("WINUSB", false, 0).settled() && !look("", false, 56).settled());
    }
    #[test]
    fn a_t1_that_is_away_has_no_other_driver() {
        let ours = Look {
            marked: true,
            ..look("WinUSB", true, 0)
        };
        let none = look("", false, 28);
        let busy = look("WinUSB", false, 0);
        for (display, touch, holder) in [
            (Some(&ours), Some(&ours), Holder::Ours),
            (Some(&none), Some(&ours), Holder::Other),
            (Some(&ours), Some(&none), Holder::Other),
            (Some(&busy), Some(&ours), Holder::Unclear),
            (Some(&none), None, Holder::Unclear),
            (None, None, Holder::Unclear),
        ] {
            assert_eq!(held([display.cloned(), touch.cloned()]), holder);
        }
    }
    #[test]
    fn a_state_is_told_in_words() {
        assert_eq!(look("", false, 28).to_string(), "no driver, problem 28");
        let touch = Look {
            marked: true,
            filters: vec!["AppleDFR".into()],
            ..look("HidUsb", true, 0)
        };
        let words = "HidUsb, started, problem 0, marked, with AppleDFR";
        assert_eq!(touch.to_string(), words);
    }
}
