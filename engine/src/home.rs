//! Which USB mode the T1 is in while nobody uses the sensor.
//!
//! The sensor works only in the T1's full mode. After a start of the T1, Apple's program in
//! it draws the Touch Bar's keys itself, but only until the first switch to full mode. From
//! then on it leaves the drawing to the computer, also back in Boot Camp mode, until the T1
//! starts anew. So once the driver links are made, the T1 stays in full mode, and this
//! program's service draws the keys. That also saves the switch before each use of the sensor.
use crate::{
    device_key::{Key, Selection},
    pnp::{Bridge, Result},
    registry::{self, Name},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// As Windows starts it. Each use of the sensor switches to full mode and back.
    BootCamp,
    /// The USB setting that keeps it there is ours.
    Full,
}
impl Home {
    /// The number of its USB configuration.
    pub(crate) fn mode(self) -> u8 {
        match self {
            Self::BootCamp => 1,
            Self::Full => 2,
        }
    }
    pub(crate) fn fits(self, selection: Selection) -> bool {
        match self {
            Self::BootCamp => selection == Selection::Default,
            Self::Full => selection == Selection::Ours,
        }
    }
    fn of(saved: Option<u32>) -> Option<Self> {
        match saved {
            None => Some(Self::BootCamp),
            Some(1) => Some(Self::Full),
            Some(_) => None,
        }
    }
}
/// `None` if the record cannot be read, or says something unknown.
pub fn read() -> Option<Home> {
    Home::of(registry::load(Name::TouchBar)?)
}
pub(crate) fn write(home: Home) -> bool {
    registry::save(Name::TouchBar, (home == Home::Full).then_some(1))
}
/// Is the T1's USB setting as it belongs? Nobody else changed it then.
pub(crate) fn selection_fits(t1: &Bridge) -> Result<bool> {
    let home = read().ok_or("unknown home mode")?;
    Ok(home.fits(Key::hardware(t1.node, false)?.selection()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unknown_record_is_not_guessed() {
        assert_eq!(Home::of(None), Some(Home::BootCamp));
        assert_eq!(Home::of(Some(1)), Some(Home::Full));
        for bad in [0, 2, u32::MAX] {
            assert_eq!(Home::of(Some(bad)), None);
        }
    }
    #[test]
    fn someone_elses_setting_never_fits() {
        for home in [Home::BootCamp, Home::Full] {
            assert!(!home.fits(Selection::Foreign));
            let ours = home == Home::Full;
            assert_eq!(home.fits(Selection::Ours), ours);
            assert_eq!(home.fits(Selection::Default), !ours);
        }
    }
}
