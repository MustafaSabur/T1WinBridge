//! Copy Apple's T1 files from the EFI partition to a folder the user chose.
//! The partition is never mounted and every source file is opened read-only.
use crate::{factory, pnp::Result};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    ptr::null,
};
use windows_sys::Win32::{
    Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    },
};

const MAX_FILES: usize = 512;
const MAX_DEPTH: usize = 6;
const MAX_FILE: u64 = 256 * 1024 * 1024;

pub struct Item {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}
pub fn sha256(data: &[u8]) -> Result<String> {
    let size = u32::try_from(data.len()).map_err(|_| "file too large")?;
    let mut out = [0u8; 32];
    // SAFETY: a documented pseudo-handle, with exact input and output sizes.
    let rc = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            null(),
            0,
            data.as_ptr(),
            size,
            out.as_mut_ptr(),
            32,
        )
    };
    if rc != 0 {
        return Err("hash unavailable".into());
    }
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}
fn list(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("unexpected folder depth".into());
    }
    for entry in fs::read_dir(dir).map_err(|e| format!("cannot list source: {}", e.kind()))? {
        let entry = entry.map_err(|e| format!("cannot list source: {}", e.kind()))?;
        let info = entry
            .metadata()
            .map_err(|e| format!("cannot inspect source: {}", e.kind()))?;
        if info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("unexpected link in source".into());
        }
        if info.is_dir() {
            list(&entry.path(), depth + 1, out)?;
        } else {
            out.push(entry.path());
        }
        if out.len() > MAX_FILES {
            return Err("unexpected number of source files".into());
        }
    }
    Ok(())
}
fn read(path: &Path) -> Result<Vec<u8>> {
    let file: File = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| format!("cannot read a source file: {}", e.kind()))?;
    let size = file.metadata().map_err(|_| "no file size")?.len();
    if size > MAX_FILE {
        return Err("source file larger than expected".into());
    }
    let mut data = vec![0; size as usize];
    factory::read_only(&file, &mut data)
        .map_err(|e| format!("cannot read a source file: {}", e.kind()))?;
    Ok(data)
}
/// Copy a tree into a new folder, then read every copy back and compare. Files
/// whose name does not pass `keep` are left out.
pub fn copy_tree(source: &Path, dest: &Path, keep: fn(&str) -> bool) -> Result<Vec<Item>> {
    let mut files = Vec::new();
    list(source, 0, &mut files)?;
    files.retain(|f| f.file_name().is_some_and(|n| keep(&n.to_string_lossy())));
    if files.is_empty() {
        return Err("nothing to back up".into());
    }
    fs::create_dir(dest).map_err(|e| format!("cannot create the backup folder: {}", e.kind()))?;
    let mut items = Vec::new();
    for path in files {
        let relative = path.strip_prefix(source).map_err(|_| "path changed")?;
        let target = dest.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("cannot create: {}", e.kind()))?;
        }
        let data = read(&path)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("cannot write: {}", e.kind()))?;
        file.write_all(&data)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("cannot write: {}", e.kind()))?;
        drop(file);
        if read(&target)? != data {
            return Err("a copied file does not match its source".into());
        }
        items.push(Item {
            name: relative.to_string_lossy().into_owned(),
            bytes: data.len() as u64,
            sha256: sha256(&data)?,
        });
    }
    Ok(items)
}
fn source() -> Result<PathBuf> {
    let esp = factory::esp()?;
    Ok(PathBuf::from(format!(r"{esp}EFI\APPLE\EMBEDDEDOS")))
}
/// Is everything in this copy, also in an unfinished one, still on the EFI partition? macOS may
/// have put newer versions there, except of FDRData, which is made for one Mac. Changes nothing.
pub fn originals_there(copy: &Path) -> Result<bool> {
    covers(&source()?, copy)
}
fn covers(source: &Path, copy: &Path) -> Result<bool> {
    let mut files = Vec::new();
    list(copy, 0, &mut files)?;
    for path in files {
        let relative = path.strip_prefix(copy).map_err(|_| "path changed")?;
        let original = source.join(relative);
        match fs::metadata(&original) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("cannot inspect source: {}", e.kind())),
            Ok(info) if !info.is_file() => return Ok(false),
            Ok(_) => (),
        }
        let (now, then) = (read(&original)?, read(&path)?);
        let personal = relative.as_os_str().eq_ignore_ascii_case("FDRData");
        if (now.is_empty() && !then.is_empty()) || (personal && now != then) {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Back up EFI\APPLE\EMBEDDEDOS, which must include this Mac's FDRData.
pub fn embedded_os(dest: &Path) -> Result<Vec<Item>> {
    crate::pnp::require_model()?;
    let items = copy_tree(&source()?, dest, |_| true)?;
    if !items
        .iter()
        .any(|i| i.name.eq_ignore_ascii_case("FDRData") && i.bytes > 0)
    {
        return Err("the backup does not contain FDRData".into());
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copies_verify_and_never_overwrite() {
        let root = std::env::temp_dir().join(format!("t1winbridge-backup-{}", std::process::id()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("FDRData"), b"synthetic").unwrap();
        fs::write(src.join("sub").join("other"), b"").unwrap();
        fs::write(src.join("signin.bin"), b"never copied").unwrap();
        let keep: fn(&str) -> bool = |name| !crate::vault::holds_password(name);
        let mut names: Vec<_> = copy_tree(&src, &dst, keep)
            .unwrap()
            .into_iter()
            .map(|i| (i.name, i.bytes))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [("FDRData".into(), 9), (r"sub\other".to_string(), 0)]
        );
        assert_eq!(fs::read(dst.join("FDRData")).unwrap(), b"synthetic");
        assert!(copy_tree(&src, &dst, keep).is_err());
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn a_copy_is_needed_as_long_as_an_original_is_missing() {
        let root =
            std::env::temp_dir().join(format!("t1winbridge-originals-{}", std::process::id()));
        let (src, dst) = (root.join("src"), root.join("dst"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("FDRData"), b"synthetic").unwrap();
        fs::write(src.join("sub").join("firmware"), b"old").unwrap();
        copy_tree(&src, &dst, |_| true).unwrap();
        assert_eq!(covers(&src, &dst), Ok(true));
        // An update by macOS.
        fs::write(src.join("sub").join("firmware"), b"new").unwrap();
        fs::write(src.join("more"), b"new").unwrap();
        assert_eq!(covers(&src, &dst), Ok(true));
        for other in [&b""[..], b"another"] {
            fs::write(src.join("FDRData"), other).unwrap();
            assert_eq!(covers(&src, &dst), Ok(false));
        }
        fs::write(src.join("FDRData"), b"synthetic").unwrap();
        // An update that was cut short.
        fs::write(src.join("sub").join("firmware"), b"").unwrap();
        assert_eq!(covers(&src, &dst), Ok(false));
        fs::remove_file(src.join("sub").join("firmware")).unwrap();
        assert_eq!(covers(&src, &dst), Ok(false));
        assert_eq!(covers(&root.join("gone"), &dst), Ok(false));
        // The copy was cut short. What it has is still there.
        fs::remove_file(dst.join("sub").join("firmware")).unwrap();
        assert_eq!(covers(&src, &dst), Ok(true));
        fs::remove_file(dst.join("FDRData")).unwrap();
        assert_eq!(covers(&src, &dst), Ok(true));
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn hash_matches_the_published_test_value() {
        assert_eq!(
            sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
