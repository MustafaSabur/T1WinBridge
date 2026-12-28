//! Locate this system's EFI volume without mounting it or accepting a path.
//! Only reads the built-in T1 factory calibration container. Never prints,
//! exports, or serializes its contents, names, module identifier or path.
use crate::pnp::{Result, require_model, wide};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use t1_bridge::biometric::ModuleSerial;
use t1_fdr::fdr::{FdrCalibrationRecord, MAX_FDR_INPUT_SIZE, select_fdr_calibration};
use t1_platform::secret;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FindFirstVolumeW, FindNextVolumeW,
            FindVolumeClose, QueryDosDeviceW,
        },
        System::{
            Diagnostics::Debug::ReadProcessMemory,
            Memory::{
                CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
            },
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
            Threading::GetCurrentProcess,
        },
    },
    core::w,
};

struct VolumeList(HANDLE);
impl Drop for VolumeList {
    fn drop(&mut self) {
        // SAFETY: this wrapper is created once for a successful FindFirstVolumeW.
        unsafe {
            FindVolumeClose(self.0);
        }
    }
}

fn one_string(units: &[u16]) -> Result<String> {
    let end = units
        .iter()
        .position(|u| *u == 0)
        .ok_or("missing string terminator")?;
    String::from_utf16(&units[..end]).map_err(|_| "invalid volume string".into())
}
fn valid_target(s: &str) -> bool {
    s.strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
fn windows_system_partition() -> Result<String> {
    let mut buffer = [0u16; 256];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: the OS writes at most the buffer size given in bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SYSTEM\\Setup"),
            w!("SystemPartition"),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if rc != 0 {
        return Err(format!("system partition lookup failed ({rc})"));
    }
    let s = one_string(&buffer)?;
    if !valid_target(&s) {
        return Err("unexpected system partition format".into());
    }
    Ok(s)
}
pub(crate) fn esp() -> Result<String> {
    let target = windows_system_partition()?;
    let mut name = [0u16; 128];
    // SAFETY: the supplied length is the number of writable UTF-16 code units.
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err("volume discovery failed".into());
    }
    let list = VolumeList(handle);
    let mut found = None;
    loop {
        let volume = one_string(&name)?;
        let key = volume
            .strip_prefix(r"\\?\")
            .and_then(|v| v.strip_suffix('\\'))
            .ok_or("invalid volume syntax")?;
        if !key.starts_with("Volume{")
            || !key.ends_with('}')
            || key.len() != 44
            || key[7..key.len() - 1]
                .bytes()
                .any(|b| !b.is_ascii_hexdigit() && b != b'-')
        {
            return Err("unsupported volume identifier".into());
        }
        let mut dest = [0u16; 512];
        // SAFETY: both buffers are live and correctly sized for this call.
        let n =
            unsafe { QueryDosDeviceW(wide(key).as_ptr(), dest.as_mut_ptr(), dest.len() as u32) };
        if n > 0
            && one_string(&dest)?.eq_ignore_ascii_case(&target)
            && found.replace(volume).is_some()
        {
            return Err("multiple matching system partitions".into());
        }
        // SAFETY: list is live. Name is a fixed-size output buffer.
        if unsafe { FindNextVolumeW(list.0, name.as_mut_ptr(), name.len() as u32) } == 0 {
            // SAFETY: called immediately after the failing function.
            if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
                return Err("volume discovery interrupted".into());
            }
            break;
        }
    }
    found.ok_or("no Windows system partition found".into())
}

/// Fill `out` from the start of a file on that volume. After an ordinary read, Windows' FAT
/// driver writes the day of the last access to the disk. Reading through a mapping does not
/// count for that, so nothing there ever changes.
pub(crate) fn read_only(file: &File, out: &mut [u8]) -> io::Result<()> {
    if out.is_empty() {
        return Ok(());
    }
    let last = io::Error::last_os_error;
    // SAFETY: a read-only mapping and one view of the wanted length, each freed once. Windows
    // copies out of it, so a disk that does not answer is an error here and not a crash.
    unsafe {
        let raw = CreateFileMappingW(file.as_raw_handle(), null(), PAGE_READONLY, 0, 0, null());
        if raw.is_null() {
            return Err(last());
        }
        let mapping = OwnedHandle::from_raw_handle(raw);
        let view = MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_READ, 0, 0, out.len());
        if view.Value.is_null() {
            return Err(last());
        }
        let mut got = 0;
        let done = ReadProcessMemory(
            GetCurrentProcess(),
            view.Value,
            out.as_mut_ptr().cast(),
            out.len(),
            &mut got,
        );
        let why = last();
        UnmapViewOfFile(view);
        if done == 0 || got != out.len() {
            Err(why)
        } else {
            Ok(())
        }
    }
}
fn file_path() -> Result<String> {
    require_model()?;
    Ok(format!("{}{}", esp()?, r"EFI\APPLE\EMBEDDEDOS\FDRData"))
}
fn validate_metadata(info: &std::fs::Metadata) -> Result<usize> {
    if !info.file_type().is_file() || info.len() == 0 || info.len() > MAX_FDR_INPUT_SIZE as u64 {
        return Err("factory file type or size outside T1Bridge limits".into());
    }
    Ok(info.len() as usize)
}

pub struct FactoryData(Vec<u8>);
impl Drop for FactoryData {
    fn drop(&mut self) {
        secret::wipe(&mut self.0);
    }
}
impl FactoryData {
    pub fn read() -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(file_path()?)
            .map_err(|e| {
                format!(
                    "FDRData read unavailable (Windows error {})",
                    e.raw_os_error().unwrap_or(-1)
                )
            })?;
        Self::read_file(file)
    }
    fn read_file(file: File) -> Result<Self> {
        let len = validate_metadata(
            &file
                .metadata()
                .map_err(|_| "factory file metadata unavailable")?,
        )?;
        let mut data = Self(vec![0; len]);
        read_only(&file, &mut data.0).map_err(|_| "factory file read incomplete")?;
        if !data.0.starts_with(b"bplist00") && !data.0.starts_with(b"<?xml") {
            return Err("unsupported FDRData format".into());
        }
        Ok(data)
    }
    pub fn select(&self, serial: &ModuleSerial) -> Result<FdrCalibrationRecord> {
        select_fdr_calibration(&self.0, serial.as_bytes())
            .map_err(|_| "no valid calibration for the live T1 sensor".into())
    }
    /// Validate structure and internal record binding before attempting the
    /// live sensor query. This does not establish a match to the live module.
    pub fn contains_calibration(&self) -> bool {
        use t1_bridge::bplist::{self, Value};
        let valid = |suffix: &str| select_fdr_calibration(&self.0, suffix.as_bytes()).is_ok();
        if self.0.starts_with(b"<?xml") {
            return std::str::from_utf8(&self.0).is_ok_and(|doc| {
                doc.split("<key>FSCl-")
                    .skip(1)
                    .filter_map(|s| s.split_once("</key>").map(|(key, _)| key))
                    .take(8)
                    .any(valid)
            });
        }
        let Ok(Value::Dictionary(mut root)) = bplist::decode(&self.0) else {
            return false;
        };
        let result = root
            .keys()
            .filter_map(|s| s.strip_prefix("FSCl-"))
            .take(8)
            .any(valid);
        for value in root.values_mut() {
            if let Value::Data(bytes) = value {
                secret::wipe(bytes);
            }
        }
        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_partition_syntax() {
        assert!(valid_target(r"\Device\HarddiskVolume123"));
        for bad in [
            "",
            r"\Device\HarddiskVolume",
            r"C:\",
            r"\Device\HarddiskVolume2\file",
            r"\\server\share",
        ] {
            assert!(!valid_target(bad));
        }
    }
    #[test]
    fn a_file_is_read_through_a_mapping() {
        let path = std::env::temp_dir().join(format!("t1winbridge-mapped-{}", std::process::id()));
        // More than one page, and not a whole number of them.
        let data: Vec<u8> = (0..70_001u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        let file = File::open(&path).unwrap();
        let mut out = vec![0; data.len()];
        read_only(&file, &mut out).unwrap();
        assert_eq!(out, data);
        read_only(&file, &mut out[..10]).unwrap();
        read_only(&file, &mut []).unwrap();
        // Longer than the file.
        assert!(read_only(&file, &mut vec![0; 200_000]).is_err());
        drop(file);
        std::fs::write(&path, b"").unwrap();
        assert!(read_only(&File::open(&path).unwrap(), &mut [0]).is_err());
        std::fs::remove_file(&path).unwrap();
    }
    #[test]
    fn invalid_calibration_never_reported_as_usable() {
        for data in [
            b"bplist00".as_slice(),
            b"<?xml<key>FSCl-123456789012345678</key>",
        ] {
            assert!(!FactoryData(data.to_vec()).contains_calibration());
        }
    }
}
