//! The registry entries that make Windows load the sign-in tile.
use crate::owner::Done;
use std::{os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::{PCWSTR, w},
};

pub const FILE: &str = "T1LoginTile.dll";
/// Below HKLM\SOFTWARE. Windows loads every tile it finds in the first one.
const PROVIDER: PCWSTR = w!(
    "Microsoft\\Windows\\CurrentVersion\\Authentication\\Credential Providers\\{4d131478-25fc-4bea-b890-808df8b207e7}"
);
const CLASS: PCWSTR = w!("Classes\\CLSID\\{4d131478-25fc-4bea-b890-808df8b207e7}");
const SERVER: PCWSTR = w!("Classes\\CLSID\\{4d131478-25fc-4bea-b890-808df8b207e7}\\InprocServer32");
const TRIAL: PCWSTR = w!("UntilRestart");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Off,
    /// In memory only. Windows forgets it at a restart or a power cut, without any
    /// program having to remove it.
    Trial,
    On,
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by this program, closed once.
        unsafe { RegCloseKey(self.0) };
    }
}
type Step = Result<(), u32>;
fn worked(rc: u32) -> Step {
    if rc == ERROR_SUCCESS { Ok(()) } else { Err(rc) }
}
fn open(root: HKEY, path: PCWSTR, access: u32) -> Result<Key, u32> {
    let mut key = null_mut();
    // SAFETY: a terminated fixed path. The key gets one owner.
    worked(unsafe { RegOpenKeyExW(root, path, 0, access, &mut key) })?;
    Ok(Key(key))
}
fn software(access: u32) -> Result<Key, u32> {
    open(HKEY_LOCAL_MACHINE, w!("SOFTWARE"), access)
}
fn text(key: &Key, name: PCWSTR, value: &[u16]) -> Step {
    let value: Vec<u16> = value.iter().copied().chain([0]).collect();
    // SAFETY: a terminated name, and the exact size in bytes.
    worked(unsafe {
        RegSetValueExW(
            key.0,
            name,
            0,
            REG_SZ,
            value.as_ptr().cast(),
            size_of_val(value.as_slice()) as u32,
        )
    })
}
fn create(root: &Key, path: PCWSTR, trial: bool) -> Result<Key, u32> {
    let kind = if trial {
        REG_OPTION_VOLATILE
    } else {
        REG_OPTION_NON_VOLATILE
    };
    let mut key = null_mut();
    // SAFETY: a terminated fixed path. The key gets one owner.
    worked(unsafe {
        RegCreateKeyExW(
            root.0,
            path,
            0,
            null_mut(),
            kind,
            KEY_SET_VALUE,
            null_mut(),
            &mut key,
            null_mut(),
        )
    })?;
    Ok(Key(key))
}
fn look(root: &Key) -> Tile {
    let Ok(key) = open(root.0, PROVIDER, KEY_QUERY_VALUE) else {
        return Tile::Off;
    };
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: a fixed name, and a four-byte output that accepts only a DWORD.
    let rc = unsafe {
        RegGetValueW(
            key.0,
            null_mut(),
            TRIAL,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    if rc == ERROR_SUCCESS && value == 1 {
        Tile::Trial
    } else {
        Tile::On
    }
}
fn remove(root: &Key) -> Step {
    for path in [PROVIDER, CLASS] {
        // SAFETY: two fixed keys that belong to this program only.
        let rc = unsafe { RegDeleteTreeW(root.0, path) };
        if rc != ERROR_FILE_NOT_FOUND {
            worked(rc)?;
        }
    }
    // SAFETY: an open key.
    unsafe { RegFlushKey(root.0) };
    Ok(())
}
fn add(root: &Key, dll: &Path, trial: bool) -> Step {
    let key = create(root, SERVER, trial)?;
    let path: Vec<u16> = dll.as_os_str().encode_wide().collect();
    let words = |s: &str| s.encode_utf16().collect::<Vec<_>>();
    text(&key, null_mut(), &path)?;
    text(&key, w!("ThreadingModel"), &words("Apartment"))?;
    // Last, because this is the key that makes Windows load the tile.
    let key = create(root, PROVIDER, trial)?;
    if trial {
        let one = 1u32.to_le_bytes();
        // SAFETY: a fixed name and four bytes.
        worked(unsafe { RegSetValueExW(key.0, TRIAL, 0, REG_DWORD, one.as_ptr(), 4) })?;
    }
    text(&key, null_mut(), &words("Fingerprint Sign-in"))?;
    // SAFETY: an open key.
    unsafe { RegFlushKey(root.0) };
    Ok(())
}
fn change(root: &Key, want: Tile, dll: &Path) -> Done {
    let failed = |rc: u32| format!("Windows did not change the sign-in screen (error {rc}).");
    // An entry in memory cannot turn into one that stays, so always start anew.
    remove(root).map_err(failed)?;
    if want != Tile::Off
        && let Err(rc) = add(root, dll, want == Tile::Trial)
    {
        let _ = remove(root);
        return Err(failed(rc));
    }
    if look(root) != want {
        return Err("Windows did not keep the change to the sign-in screen.".into());
    }
    Ok(())
}

pub fn state() -> Tile {
    software(KEY_READ).map_or(Tile::Off, |root| look(&root))
}
/// Needs administrator rights. The password and PIN options are never touched.
pub fn set(want: Tile, dll: &Path) -> Done {
    if want != Tile::Off && !dll.is_file() {
        return Err(format!("Missing: {}", dll.display()));
    }
    let root = software(KEY_READ | KEY_WRITE | DELETE)
        .map_err(|_| "Administrator rights are needed to change the sign-in screen.")?;
    change(&root, want, dll)
}
const DELETE: u32 = 0x0001_0000;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A registry file of our own, never Windows' real settings.
    fn hive(file: &Path) -> Key {
        let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        let mut key = null_mut();
        // SAFETY: a terminated path in the temporary folder.
        let rc = unsafe { RegLoadAppKeyW(path.as_ptr(), &mut key, KEY_ALL_ACCESS, 0, 0) };
        assert_eq!(rc, ERROR_SUCCESS);
        Key(key)
    }
    fn has(root: &Key, path: PCWSTR) -> bool {
        open(root.0, path, KEY_READ).is_ok()
    }
    fn value(root: &Key, name: PCWSTR) -> String {
        let (mut out, mut size) = ([0u16; 128], 256u32);
        // SAFETY: a buffer with its size in bytes.
        let rc = unsafe {
            RegGetValueW(
                root.0,
                SERVER,
                name,
                RRF_RT_REG_SZ,
                null_mut(),
                out.as_mut_ptr().cast(),
                &mut size,
            )
        };
        assert_eq!(rc, ERROR_SUCCESS);
        String::from_utf16_lossy(&out[..size as usize / 2 - 1])
    }
    /// Other tiles, such as Windows' own password tile.
    const OTHERS: [PCWSTR; 2] = [
        w!(
            "Microsoft\\Windows\\CurrentVersion\\Authentication\\Credential Providers\\{other}\\inner"
        ),
        w!("Classes\\CLSID\\{other}\\inner"),
    ];
    #[test]
    fn a_tile_comes_and_goes_and_others_stay() {
        let folder = std::env::temp_dir().join(format!("t1login-tile-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("test.hiv");
        let dll = PathBuf::from(r"C:\folder with space\tile.dll");
        {
            let root = hive(&file);
            for path in OTHERS {
                create(&root, path, false).unwrap();
            }
            assert_eq!(look(&root), Tile::Off);
            change(&root, Tile::Off, &dll).unwrap();
            for want in [Tile::On, Tile::Trial, Tile::On, Tile::Trial, Tile::Off] {
                change(&root, want, &dll).unwrap();
                assert_eq!(look(&root), want);
            }
            assert!(!has(&root, PROVIDER) && !has(&root, CLASS));
            change(&root, Tile::On, &dll).unwrap();
            assert_eq!(value(&root, null_mut()), r"C:\folder with space\tile.dll");
            assert_eq!(value(&root, w!("ThreadingModel")), "Apartment");
            // Half an installation, after a crash between the two keys.
            // SAFETY: one fixed key in the test file.
            unsafe { RegDeleteTreeW(root.0, PROVIDER) };
            assert_eq!(look(&root), Tile::Off);
            change(&root, Tile::Off, &dll).unwrap();
            assert!(!has(&root, CLASS));
            change(&root, Tile::Trial, &dll).unwrap();
        }
        // Closing the file and opening it again does what a restart does.
        for (before, then) in [(Tile::Off, Tile::On), (Tile::On, Tile::Off)] {
            let root = hive(&file);
            assert_eq!(look(&root), before);
            assert_eq!(has(&root, CLASS), before == Tile::On);
            assert!(OTHERS.into_iter().all(|path| has(&root, path)));
            change(&root, then, &dll).unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
    #[test]
    fn the_tile_and_the_service_use_the_same_number() {
        let number = "{4d131478-25fc-4bea-b890-808df8b207e7}";
        assert!(include_str!("../../tile/native/common.hpp").contains(number));
        for path in [PROVIDER, CLASS] {
            // SAFETY: fixed terminated text.
            let text = unsafe { path.to_string() };
            assert!(text.ends_with(number));
        }
    }
    trait Text {
        unsafe fn to_string(self) -> String;
    }
    impl Text for PCWSTR {
        unsafe fn to_string(self) -> String {
            // SAFETY: the caller passes terminated text.
            unsafe {
                let size = (0..).find(|i| *self.add(*i) == 0).unwrap();
                String::from_utf16_lossy(std::slice::from_raw_parts(self, size))
            }
        }
    }
}
