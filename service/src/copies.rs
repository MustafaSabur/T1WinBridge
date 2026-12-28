//! Copies of Apple's T1 files, with checksums. The EFI
//! partition is only read. It is never mounted, changed or repaired.
use crate::owner::Done;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Component, Path, Prefix},
};
use t1_windows::{backup, vault::data_root};

const LIST: &str = "SHA256SUMS.txt";
/// The one file nobody can get back from Apple.
const CALIBRATION: &str = r"EMBEDDEDOS\FDRData";

fn drive(path: &Path) -> Option<u8> {
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(d.to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}
fn list(items: &[backup::Item], sums: &mut String, label: &str) {
    for i in items {
        sums.push_str(&format!("{} *{label}\\{}\r\n", i.sha256, i.name));
    }
}
/// A new file that is on the disk when this returns, also if the power fails right after.
fn write_list(path: &Path, sums: &str) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(sums.as_bytes())?;
    file.sync_all()
}
/// Copy everything into a new folder. `this_disk` allows one on Windows' own drive. A saved finger
/// is not copied: only this installation of Windows can read it.
pub fn save(folder: &Path, this_disk: bool) -> Done<usize> {
    let target = std::path::absolute(folder).map_err(|_| "That folder name is not valid.")?;
    let system = data_root().map_err(|_| "The program data folder was not found.")?;
    let (Some(to), Some(own)) = (drive(&target), drive(&system)) else {
        return Err("Choose a folder on a USB stick or another drive with a drive letter.".into());
    };
    if to == own && !this_disk {
        return Err("Choose another drive. A backup on this disk is lost with it.".into());
    }
    fs::create_dir(&target)
        .map_err(|e| format!("The backup folder must be new ({}).", e.kind()))?;
    let mut sums = String::new();
    let items = backup::embedded_os(&target.join("EMBEDDEDOS"))?;
    list(&items, &mut sums, "EMBEDDEDOS");

    // Last, so an interrupted copy has no list.
    write_list(&target.join(LIST), &sums)
        .map_err(|e| format!("The checksum list could not be written ({}).", e.kind()))?;
    Ok(items.len())
}
/// Is there a finished copy in this folder?
pub fn finished(folder: &Path) -> bool {
    folder.join(LIST).is_file()
}
/// Delete this copy, also an unfinished one, but only if all it holds is still on the EFI
/// partition too. If not, the reason ends a sentence with "because".
pub fn discard(folder: &Path) -> Done {
    let files = folder.join("EMBEDDEDOS");
    if files.exists() {
        match backup::originals_there(&files) {
            Ok(true) => (),
            Ok(false) => return Err("the originals are missing, or not the same any more".into()),
            Err(_) => return Err("the originals could not be read".into()),
        }
    }
    let gone = |done: std::io::Result<()>| match done {
        Err(e) if e.kind() != ErrorKind::NotFound => Err("some files there are in use"),
        _ => Ok(()),
    };
    // The list first. What an interruption leaves behind then counts as unfinished.
    gone(fs::remove_file(folder.join(LIST)))?;
    gone(fs::remove_dir_all(folder))?;
    Ok(())
}
/// Compare every file with its recorded checksum. Changes nothing.
pub fn verify(folder: &Path) -> Done<usize> {
    let text = fs::read_to_string(folder.join(LIST))
        .map_err(|_| format!("There is no {LIST} in {}.", folder.display()))?;
    let (mut count, mut calibration) = (0, false);
    for line in text.lines() {
        let (sum, name) = line
            .split_once(" *")
            .filter(|(sum, _)| sum.len() == 64)
            .ok_or("The checksum list of the backup is damaged.")?;
        let safe = Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !safe {
            return Err("The checksum list of the backup is damaged.".into());
        }
        let data = fs::read(folder.join(name))
            .map_err(|_| format!("A file is missing from the backup: {name}"))?;
        if !sum.eq_ignore_ascii_case(&backup::sha256(&data)?) {
            return Err(format!("A file in the backup has changed: {name}"));
        }
        calibration |= name.eq_ignore_ascii_case(CALIBRATION) && !data.is_empty();
        count += 1;
    }
    if !calibration {
        return Err("The backup does not contain the T1 calibration file (FDRData).".into());
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    #[test]
    fn a_copy_counts_only_if_it_is_complete_and_unchanged() {
        let root = std::env::temp_dir().join(format!("t1winbridge-copies-{}", std::process::id()));
        fs::create_dir_all(root.join("EMBEDDEDOS")).unwrap();
        let file = root.join(CALIBRATION);
        let write = |sums: &str| fs::write(root.join(LIST), sums).unwrap();
        fs::write(&file, b"abc").unwrap();
        assert!(!finished(&root) && verify(&root).is_err());
        write(&format!("{ABC} *{CALIBRATION}\r\n"));
        assert!(finished(&root));
        assert_eq!(verify(&root), Ok(1));
        fs::write(&file, b"abd").unwrap();
        assert!(verify(&root).unwrap_err().contains("changed"));
        fs::remove_file(&file).unwrap();
        assert!(verify(&root).unwrap_err().contains("missing"));
        fs::write(&file, b"abc").unwrap();
        for bad in [
            "",
            "nonsense",
            &format!("{ABC} *..\\other"),
            &format!("{ABC} *C:\\other"),
        ] {
            write(bad);
            assert!(verify(&root).is_err(), "{bad}");
        }
        // Nothing in it that could be missing elsewhere.
        fs::remove_dir_all(root.join("EMBEDDEDOS")).unwrap();
        assert!(discard(&root) == Ok(()) && !root.exists());
        assert_eq!(discard(&root), Ok(()));
    }
    #[test]
    fn only_real_drives_are_accepted() {
        assert_eq!(drive(Path::new(r"e:\copy")), Some(b'E'));
        assert_eq!(drive(Path::new(r"\\server\share\copy")), None);
    }
}
