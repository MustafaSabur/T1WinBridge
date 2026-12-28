//! Small, checked wrappers around the Windows calls the service needs.
use crate::host::{Screen, Trigger};
use std::{
    process,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, SYSTEMTIME},
        System::{
            Registry::*,
            RemoteDesktop::{
                ProcessIdToSessionId, WTS_CURRENT_SERVER_HANDLE, WTS_SESSIONSTATE_LOCK,
                WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSINFOEXW,
                WTSQuerySessionInformationW, WTSSessionInfoEx,
            },
            SystemInformation::GetLocalTime,
        },
    },
    core::{PCWSTR, w},
};

const SETTINGS: PCWSTR = w!("SOFTWARE\\T1WinBridge");
/// A volatile key: Windows drops it at every restart.
const THIS_START: PCWSTR = w!("SOFTWARE\\T1WinBridge\\ThisStart");
const QUEUED: PCWSTR = w!("QueuedTest");
const GUARD: PCWSTR = w!("Guard");
/// Set while the T1 is prepared after a start.
const PREPARING: PCWSTR = w!("Preparing");
/// The tile counts how often it was loaded without a sign-in since, also across
/// restarts. After three times it switches itself off, see tile\native\system.cpp.
const TILE_LOADS: PCWSTR = w!("TileLoads");
const MAX_TILE_LOADS: u32 = 3;
/// Who gets a tile, as a list of SIDs. Not a secret: Windows shows the same accounts anyway.
const ACCOUNTS: PCWSTR = w!("Accounts");
/// The keyboard's light for when this program sets it, in steps. See `bar::lamp`.
const KEYBOARD_LIGHT: PCWSTR = w!("KeyboardLight");
/// How the last change of the driver links went.
const LINKING: PCWSTR = w!("LastLinking");
/// When a finger signed someone in last.
const SIGNED_IN: PCWSTR = w!("LastSignIn");

fn read(path: PCWSTR, name: PCWSTR) -> Result<Option<u32>, ()> {
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: fixed names, and a four-byte output that accepts only a DWORD.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    match rc {
        ERROR_SUCCESS if size == 4 => Ok(Some(value)),
        ERROR_FILE_NOT_FOUND => Ok(None),
        _ => Err(()),
    }
}
fn write(path: PCWSTR, volatile: bool, name: PCWSTR, value: u32) -> bool {
    let mut key = null_mut();
    let kind = if volatile {
        REG_OPTION_VOLATILE
    } else {
        REG_OPTION_NON_VOLATILE
    };
    // SAFETY: create or open one fixed key and set one fixed DWORD in it.
    unsafe {
        if RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path,
            0,
            null(),
            kind,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let bytes = value.to_le_bytes();
        let rc = RegSetValueExW(key, name, 0, REG_DWORD, bytes.as_ptr(), 4);
        // A queued test must be gone from disk before it runs, and a preparation written down.
        let flushed = volatile || RegFlushKey(key) == ERROR_SUCCESS;
        RegCloseKey(key);
        rc == ERROR_SUCCESS && flushed && read(path, name) == Ok(Some(value))
    }
}
pub fn queued() -> Option<Trigger> {
    let n = read(SETTINGS, QUEUED).ok()??;
    // Zero means nothing is queued. "Now" is never stored.
    Trigger::ALL.get(n as usize).copied().filter(|_| n != 0)
}
pub fn queue(next: Option<Trigger>) -> bool {
    let n = next.and_then(|t| Trigger::ALL.iter().position(|x| *x == t));
    write(SETTINGS, false, QUEUED, n.unwrap_or(0) as u32)
}
/// `None` if the value exists but cannot be read.
pub fn guard() -> Option<u32> {
    read(THIS_START, GUARD).ok().map(Option::unwrap_or_default)
}
pub fn save_guard(value: u32) -> bool {
    write(SETTINGS, false, w!("Version"), 1) && write(THIS_START, true, GUARD, value)
}

/// False if a preparation is still written down, or if this one cannot be.
pub fn preparing() -> bool {
    matches!(read(SETTINGS, PREPARING), Ok(None | Some(0))) && write(SETTINGS, false, PREPARING, 1)
}
pub fn prepared() {
    if read(SETTINGS, PREPARING) != Ok(None) {
        // SAFETY: one fixed value in one fixed key.
        unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, SETTINGS, PREPARING) };
    }
}
pub fn tile_was_off() -> bool {
    read(SETTINGS, TILE_LOADS).is_ok_and(|n| n.unwrap_or(0) >= MAX_TILE_LOADS)
}
pub fn tile_works() -> bool {
    matches!(read(SETTINGS, TILE_LOADS), Ok(None | Some(0)))
        || write(SETTINGS, false, TILE_LOADS, 0)
}
pub fn keyboard_light() -> Option<u32> {
    read(SETTINGS, KEYBOARD_LIGHT).ok()?
}
/// It can be lost in a power cut. For that, nobody has to wait for the disk.
pub fn keep_keyboard_light(level: u32) {
    // SAFETY: one fixed value in one fixed key, and a DWORD with its size.
    unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            SETTINGS,
            KEYBOARD_LIGHT,
            REG_DWORD,
            (&raw const level).cast(),
            4,
        )
    };
}
/// `text` ends with a zero, and a list with one more.
fn write_text(name: PCWSTR, kind: REG_VALUE_TYPE, text: &[u16]) -> bool {
    // SAFETY: one fixed key, a terminated name, and a text with its exact size in bytes.
    let rc = unsafe {
        RegSetKeyValueW(
            HKEY_LOCAL_MACHINE,
            SETTINGS,
            name,
            kind,
            text.as_ptr().cast(),
            size_of_val(text) as u32,
        )
    };
    rc == ERROR_SUCCESS
}
/// Texts one after the other, each ended by a zero, and an empty one at the end.
fn list(texts: &[String]) -> Vec<u16> {
    let one = |text: &String| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    texts.iter().flat_map(one).chain([0]).collect()
}
/// Tell the tile who can use a finger. Without anyone it does not show up.
pub fn show_tile_for(people: &[String]) -> bool {
    !people.is_empty() && write_text(ACCOUNTS, REG_MULTI_SZ, &list(people))
        || people.is_empty() && forget(ACCOUNTS)
}
pub(crate) fn forget(name: PCWSTR) -> bool {
    // SAFETY: one terminated name in one fixed key.
    let rc = unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, SETTINGS, name) };
    matches!(rc, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND)
}
fn save_line(name: PCWSTR, line: &str) {
    let text: Vec<u16> = line.encode_utf16().chain([0]).collect();
    write_text(name, REG_SZ, &text);
}
pub fn save_sign_in() {
    save_line(SIGNED_IN, &clock());
}
pub fn last_sign_in() -> Option<String> {
    read_text(SIGNED_IN)
}
/// Nothing depends on this line. It is there for whoever looks into a problem.
pub fn save_linking(line: &str) {
    save_line(LINKING, line);
}
pub fn last_linking() -> Option<String> {
    read_text(LINKING)
}
pub(crate) fn read_text(name: PCWSTR) -> Option<String> {
    read_text_at(SETTINGS, name)
}
pub(crate) fn windows_build() -> Option<String> {
    const VERSION: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let build = read_text_at(VERSION, w!("CurrentBuildNumber"))?
        .parse::<u32>()
        .ok()?;
    Some(match read(VERSION, w!("UBR")) {
        Ok(Some(revision)) => format!("{build}.{revision}"),
        _ => build.to_string(),
    })
}
fn read_text_at(path: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut text = vec![0u16; 8192];
    let mut size = size_of_val(text.as_slice()) as u32;
    // SAFETY: fixed names, and a buffer with its size in bytes. Windows ends the text.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_SZ,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let end = text.iter().position(|u| *u == 0)?;
    (rc == ERROR_SUCCESS && end > 0).then(|| String::from_utf16_lossy(&text[..end]))
}

pub fn clock() -> String {
    let mut t = SYSTEMTIME::default();
    // SAFETY: a writable SYSTEMTIME.
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
fn classify(level: u32, flags: i32, user: u16) -> Screen {
    if level != 1 {
        return Screen::Unknown;
    }
    if user == 0 {
        // Only the first character is looked at. The name is never kept.
        return Screen::SignIn;
    }
    match flags as u32 {
        WTS_SESSIONSTATE_LOCK => Screen::Locked,
        WTS_SESSIONSTATE_UNLOCK => Screen::Desktop,
        _ => Screen::Unknown,
    }
}
/// The session this program runs in.
pub fn session() -> Option<u32> {
    let mut session = 0;
    // SAFETY: a plain question about this process.
    let known = unsafe { ProcessIdToSessionId(process::id(), &mut session) } != 0;
    known.then_some(session)
}
/// Is that session the one on the Mac's own screen now?
pub fn on_console() -> bool {
    // SAFETY: a plain question.
    session() == Some(unsafe { WTSGetActiveConsoleSessionId() })
}
pub fn screen() -> Screen {
    let mut raw = null_mut();
    let mut size = 0;
    // SAFETY: Windows allocates the reply. It is read only if it is large
    // enough for level 1, then freed once.
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX
            || WTSQuerySessionInformationW(
                WTS_CURRENT_SERVER_HANDLE,
                session,
                WTSSessionInfoEx,
                &mut raw,
                &mut size,
            ) == 0
            || raw.is_null()
        {
            return Screen::Unknown;
        }
        let out = if size as usize >= size_of::<WTSINFOEXW>() {
            let info = &*raw.cast::<WTSINFOEXW>();
            let one = &info.Data.WTSInfoExLevel1;
            classify(info.Level, one.SessionFlags, one.UserName[0])
        } else {
            Screen::Unknown
        };
        WTSFreeMemory(raw.cast());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screens_are_told_apart() {
        assert_eq!(classify(1, 0, 0), Screen::SignIn);
        assert_eq!(classify(1, 0, 65), Screen::Locked);
        assert_eq!(classify(1, 1, 65), Screen::Desktop);
        assert_eq!(classify(1, -1, 65), Screen::Unknown);
        assert_eq!(classify(2, 0, 65), Screen::Unknown);
    }
    #[test]
    fn a_list_of_accounts_ends_with_an_empty_text() {
        let ab = [String::from("ab"), String::from("c")];
        assert_eq!(list(&ab), [97, 98, 0, 99, 0, 0]);
        assert_eq!(list(&ab[..1]), [97, 98, 0, 0]);
    }
    #[test]
    fn the_clock_has_a_fixed_width() {
        assert_eq!(clock().len(), 23);
    }
}
