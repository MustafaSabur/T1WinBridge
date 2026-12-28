//! The engine's own numbers in this program's registry key. Everyone can read them, only
//! administrators can change them.
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

const PLACE: PCWSTR = w!("SOFTWARE\\T1WinBridge");
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Name {
    /// See `recovery::Pending`.
    Unfinished,
    /// See `home`.
    TouchBar,
}
impl Name {
    fn text(self) -> PCWSTR {
        match self {
            Self::Unfinished => w!("Unfinished"),
            Self::TouchBar => w!("TouchBar"),
        }
    }
}
/// The T1 is in use, or its last use did not end well. For all programs, also after this one
/// was killed. Windows forgets it at its next start, as the T1 forgets such a use.
const IN_DOUBT: PCWSTR = w!("SOFTWARE\\T1WinBridge\\InDoubt");
pub(crate) fn in_doubt() -> bool {
    let mut key = null_mut();
    // SAFETY: a fixed key, opened only to see whether it is there, and closed at once.
    unsafe {
        let there = RegOpenKeyExW(HKEY_LOCAL_MACHINE, IN_DOUBT, 0, KEY_QUERY_VALUE, &mut key) == 0;
        if there {
            RegCloseKey(key);
        }
        there
    }
}
/// Only where this program's own key is there already. Windows would forget that one too.
pub(crate) fn doubt(on: bool) {
    let mut key = null_mut();
    // SAFETY: one fixed, empty key that belongs to this program.
    unsafe {
        if !on {
            RegDeleteKeyW(HKEY_LOCAL_MACHINE, IN_DOUBT);
        } else if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            IN_DOUBT,
            0,
            null(),
            REG_OPTION_VOLATILE,
            KEY_QUERY_VALUE,
            null(),
            &mut key,
            null_mut(),
        ) == ERROR_SUCCESS
        {
            RegCloseKey(key);
        }
    }
}
/// Is there a driver with this name on this PC?
pub(crate) fn has_driver(name: &str) -> bool {
    let place = crate::pnp::wide(&format!(r"SYSTEM\CurrentControlSet\Services\{name}"));
    let mut key = null_mut();
    // SAFETY: a terminated name, opened only to see whether it is there, and closed at once.
    unsafe {
        let there = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            place.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        ) == ERROR_SUCCESS;
        if there {
            RegCloseKey(key);
        }
        there
    }
}
/// The inner `None` means that there is no such number. An error is never "none".
pub(crate) fn load(name: Name) -> Option<Option<u32>> {
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: fixed names, and a four-byte output that accepts only a DWORD.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PLACE,
            name.text(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    match rc {
        ERROR_FILE_NOT_FOUND => Some(None),
        ERROR_SUCCESS if size == 4 => Some(Some(value)),
        _ => None,
    }
}
/// True once the change is on the disk. `None` deletes the number.
pub(crate) fn save(name: Name, value: Option<u32>) -> bool {
    if load(name) == Some(value) {
        return true;
    }
    let mut key = null_mut();
    // SAFETY: create or open one fixed key, and set or delete one fixed value in it.
    let saved = unsafe {
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PLACE,
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let rc = match value {
            None => RegDeleteValueW(key, name.text()),
            Some(n) => RegSetValueExW(key, name.text(), 0, REG_DWORD, n.to_le_bytes().as_ptr(), 4),
        };
        let flushed = RegFlushKey(key) == ERROR_SUCCESS;
        RegCloseKey(key);
        rc == ERROR_SUCCESS && flushed
    };
    saved && load(name) == Some(value)
}
