//! What Setup and Uninstall do besides copying files: check the Mac, copy Apple's T1
//! files, add or remove the service, and clean up. The installer runs these steps
//! through `t1winbridge setup`.
use crate::{
    copies,
    manage::Service,
    owner::{self, Done, Say},
    tile::{self, Tile},
};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};
use t1_windows::{
    pnp, recovery, trial,
    vault::{self, FOLDER, data_root, directory, private_folder},
};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteTreeW},
    },
    core::w,
};

/// The folder this program is in.
pub fn folder() -> Done<PathBuf> {
    env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned))
        .ok_or("The program folder was not found.".into())
}
fn data(name: &str) -> Done<PathBuf> {
    Ok(data_root()
        .map_err(|_| "The program data folder was not found.")?
        .join(name))
}

/// Setup asks for confirmation only after both checks have passed.
pub fn check(warn: Say) -> Done {
    let model = pnp::require_model()?;
    check_recovery_menu()?;
    if let pnp::T1Model::Experimental(id) = model {
        warn(&format!(
            "T1WinBridge has not been tested on this Mac ({id}). Only the 15-inch \
             MacBook Pro from 2016 (MacBookPro13,3) has been tested.\n\n\
             Touch ID or the Touch Bar may stop working, and you may need Safe Mode to \
             remove the program. Before continuing, make sure you know your Windows \
             password and have the recovery guide on another device."
        ));
    }
    Ok(())
}
/// The path of the recovery system is printed in every language, but only while the
/// menu is on.
fn has_recovery(info: &str) -> bool {
    info.to_ascii_lowercase()
        .split("harddisk")
        .skip(1)
        .any(|rest| {
            let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            rest.strip_prefix(r"\partition")
                .is_some_and(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        })
}
/// Windows' own recovery menu is the way into Safe Mode if the sign-in screen breaks.
pub fn check_recovery_menu() -> Done {
    let system = env::var_os("SystemRoot").unwrap_or(r"C:\Windows".into());
    let tool = Path::new(&system).join(r"System32\reagentc.exe");
    let info = Command::new(tool)
        .arg("/info")
        .output()
        .map_err(|_| "Windows' recovery settings could not be read.")?;
    if has_recovery(&String::from_utf8_lossy(&info.stdout)) {
        return Ok(());
    }
    Err(
        "Windows' recovery menu is off. It is your way back if the sign-in screen ever \
         breaks. Turn it on first: open a terminal as administrator, type\n\n\
         reagentc /enable\n\nand try again. Nothing was changed."
            .into(),
    )
}
const COPY: &str = "T1WinBridge.Backup";
/// Keep a checked copy of Apple's T1 files on this PC, as long as this program is here.
fn keep_copy() -> Done {
    let base = data(COPY)?;
    private_folder(&base, true).map_err(|_| {
        format!(
            "{} could not be used, or others can change it. Move it away and open Setup again.",
            base.display()
        )
    })?;
    let full = base.join("full");
    let aside = |what, why| {
        format!(
            "Setup's older copy of Apple's T1 files in {} {what}{why}. Move that folder to another \
             place, keep it, and open Setup again.",
            base.display()
        )
    };
    if copies::finished(&full) {
        copies::verify(&full).map_err(|_| aside("is damaged", String::new()))?;
        return Ok(());
    }
    // What an interrupted copy left behind.
    copies::discard(&full).map_err(|why| aside("is incomplete and has to stay, because ", why))?;
    copies::save(&full, true)
        .map(|_| ())
        .map_err(|why| format!("Apple's T1 files could not be copied: {why}"))
}
/// Everything before the files are copied. An older version stops here, because its
/// files are replaced next.
pub fn prepare(confirmed: bool) -> Done {
    if matches!(pnp::require_model()?, pnp::T1Model::Experimental(_)) && !confirmed {
        return Err("Open Setup and confirm that you want to test on this Mac.".into());
    }
    check_recovery_menu()?;
    keep_copy()?;
    match Service::open()? {
        Some(service) => service.stop(),
        None => Ok(()),
    }
}
/// Everything after the files were copied.
pub fn install() -> Done {
    let program = folder()?.join("T1WinBridgeService.exe");
    if !program.is_file() {
        return Err(format!("Missing: {}", program.display()));
    }
    let new = Service::open()?.is_none();
    let service = Service::install(&program)?;
    // Before the service uses the T1. Nothing depends on it, and `t1winbridge status` tells.
    let _ = owner::settle(&mut |_| ());
    service.start().inspect_err(|_| {
        // Leave nothing half done. An older service stays for the next try.
        if new {
            let _ = service.stop();
            // Without the service, nobody draws the Touch Bar.
            if owner::unlink(&mut |_| ()).is_err() {
                trial::let_go();
            }
            let _ = Service::open().map(|s| s.map(Service::delete));
        }
    })
}
/// After a cancelled update: the old service goes on.
pub fn start() -> Done {
    match Service::open()? {
        Some(service) => service.start(),
        None => Ok(()),
    }
}

/// What removing needs from Windows and the T1.
trait Machine {
    fn tile_off(&mut self) -> Done;
    fn has_service(&mut self) -> Done<bool>;
    fn stop_service(&mut self) -> Done;
    fn delete_service(&mut self) -> Done;
    fn unlink(&mut self) -> Done;
    /// Without a T1 that can be switched now: it goes back at the next start of the Mac.
    fn let_go(&mut self);
    fn delete_password(&mut self);
    /// Is a switch of the T1 written down that nobody has undone?
    fn unfinished(&self) -> bool;
    /// All that is left on the disk, except that record if it is still needed.
    fn clean(&mut self, keep_record: bool) -> Done;
    /// The settings, and a record of that kind among them.
    fn forget(&mut self);
    /// The copy of Apple's T1 files, if the originals are where they belong.
    fn delete_copy(&mut self);
    fn safe_mode(&self) -> bool;
    fn warn(&mut self, words: &str);
}
fn take_away(on: &mut impl Machine) -> Done {
    // First, so the sign-in screen is back to normal whatever happens next.
    on.tile_off()?;
    let service = on.has_service()?;
    // Before the service, because stopping a broken service can take long.
    on.delete_password();
    if service {
        on.stop_service()?;
    }
    // Safe Mode cannot switch the T1.
    if on.safe_mode() {
        on.let_go();
    } else if let Err(why) = on.unlink() {
        on.warn(&format!(
            "{why} The rest of the program is removed all the same."
        ));
        on.let_go();
    }
    if service {
        on.delete_service()?;
    }
    // Again, for a service that was still running the first time.
    on.delete_password();
    // That record is the only thing that still says what to undo.
    let unfinished = on.unfinished();
    on.clean(unfinished)?;
    if unfinished {
        on.warn(
            "One change to the T1 could not be undone yet. If the Touch Bar is still dark after the \
             Mac was shut down completely, run Setup once more, and then remove the program again.",
        );
    } else {
        on.forget();
    }
    on.delete_copy();
    Ok(())
}

struct Real<'a> {
    service: Option<Service>,
    say: Say<'a>,
    warn: Say<'a>,
}
impl Real<'_> {
    /// The files in the service's folder that fit. Before there is a finger, anyone could make
    /// a folder with this name and swap it for a link later. So only a folder that belongs to
    /// administrators counts. The service uses no other.
    fn files(fits: fn(&str) -> bool) -> Vec<PathBuf> {
        let folder = data(FOLDER).ok();
        let folder = folder.filter(|folder| private_folder(folder, false).is_ok());
        let entries = folder.and_then(|folder| fs::read_dir(folder).ok());
        let files = entries.into_iter().flatten().flatten();
        let files = files.filter(|e| fits(&e.file_name().to_string_lossy()));
        files.map(|e| e.path()).collect()
    }
    fn delete_folder(&mut self, folder: &Path) {
        match fs::remove_dir_all(folder) {
            Err(e) if e.kind() != ErrorKind::NotFound => self.warn(&format!(
                "Some files in {} are in use or protected. Delete that folder after the next start \
                 of the Mac.",
                folder.display()
            )),
            _ => (),
        }
    }
}
impl Machine for Real<'_> {
    fn tile_off(&mut self) -> Done {
        tile::set(Tile::Off, Path::new(""))
    }
    fn has_service(&mut self) -> Done<bool> {
        self.service = Service::open()?;
        Ok(self.service.is_some())
    }
    fn stop_service(&mut self) -> Done {
        let Some(service) = &self.service else {
            return Ok(());
        };
        // It still starts with Windows. The driver links come next, and if the power fails
        // meanwhile, this service is what brings the T1 back.
        service.stop().inspect_err(|_| {
            // It would hang again after the restart that comes now. But without it nobody
            // draws the Touch Bar, so the T1 has to go back to Boot Camp mode then.
            service.disable();
            trial::give_up();
        })
    }
    fn delete_service(&mut self) -> Done {
        let Some(service) = self.service.take() else {
            return Ok(());
        };
        service.disable();
        service.stop()?;
        service.delete()
    }
    fn unlink(&mut self) -> Done {
        let (say, warn) = (&mut self.say, &mut self.warn);
        // The uninstaller shows only warnings. This is one.
        owner::unlink(&mut |line| {
            if line == owner::DIAGNOSTICS {
                // Its advice is to restart the Mac. The last page has a better one.
                warn("Windows' Diagnostic Policy Service stays off until the Mac starts again.");
            } else {
                say(line);
            }
        })
    }
    fn let_go(&mut self) {
        trial::let_go();
    }
    fn delete_password(&mut self) {
        // Encrypted, but no use to anyone once the service is gone. An unfinished
        // file could hold it too.
        for path in Self::files(vault::holds_password) {
            let _ = fs::remove_file(path);
        }
    }
    fn unfinished(&self) -> bool {
        // The service's own record can only be read by the service.
        let recorded = || !Self::files(vault::belongs_to_a_switch).is_empty();
        recovery::unfinished() || (recorded() && recovery::maybe_selected())
    }
    fn clean(&mut self, keep_record: bool) -> Done {
        if keep_record {
            for path in Self::files(|name| !vault::belongs_to_a_switch(name)) {
                let _ = fs::remove_file(path);
            }
        } else {
            self.delete_folder(&data(FOLDER)?);
        }
        Ok(())
    }
    fn forget(&mut self) {
        // SAFETY: one fixed key that belongs to this program only.
        let rc = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\T1WinBridge")) };
        if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
            self.warn("The settings in the registry could not be deleted.");
        }
    }
    fn delete_copy(&mut self) {
        let Ok(base) = data(COPY) else {
            return;
        };
        // Not there, or a link that Setup did not make.
        if directory(&base).is_err() {
            return;
        }
        match copies::discard(&base.join("full")) {
            Ok(()) => self.delete_folder(&base),
            Err(why) => self.warn(&format!(
                "Setup's copy of Apple's files for the sensor stays in {}, because {why}. Keep it.",
                base.display()
            )),
        }
    }
    fn safe_mode(&self) -> bool {
        env::var_os("SAFEBOOT_OPTION").is_some()
    }
    fn warn(&mut self, words: &str) {
        (self.warn)(words);
    }
}
/// Everything but the program files, which the uninstaller deletes. Also works in Safe
/// Mode, and when the service is broken. The uninstaller shows only the warnings.
pub fn remove(say: Say, warn: Say) -> Done {
    let mut real = Real {
        service: None,
        say,
        warn,
    };
    take_away(&mut real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        calls: Vec<&'static str>,
        fails: &'static str,
        no_service: bool,
        safe: bool,
        unfinished: bool,
    }
    impl Fake {
        fn call(&mut self, name: &'static str) -> Done {
            self.calls.push(name);
            if self.fails == name {
                Err(format!("no {name}."))
            } else {
                Ok(())
            }
        }
    }
    impl Machine for Fake {
        fn tile_off(&mut self) -> Done {
            self.call("tile")
        }
        fn has_service(&mut self) -> Done<bool> {
            Ok(!self.no_service)
        }
        fn stop_service(&mut self) -> Done {
            self.call("stop")
        }
        fn delete_service(&mut self) -> Done {
            self.call("delete")
        }
        fn unlink(&mut self) -> Done {
            self.call("unlink")
        }
        fn let_go(&mut self) {
            self.calls.push("let go");
        }
        fn delete_password(&mut self) {
            self.calls.push("password");
        }
        fn clean(&mut self, keep_record: bool) -> Done {
            assert_eq!(keep_record, self.unfinished);
            self.call(if keep_record {
                "clean but the record"
            } else {
                "clean"
            })
        }
        fn unfinished(&self) -> bool {
            self.unfinished
        }
        fn forget(&mut self) {
            self.calls.push("forget");
        }
        fn delete_copy(&mut self) {
            self.calls.push("copy");
        }
        fn safe_mode(&self) -> bool {
            self.safe
        }
        fn warn(&mut self, _: &str) {
            self.calls.push("warning");
        }
    }
    fn removal(mut fake: Fake) -> (Done, String) {
        let done = take_away(&mut fake);
        (done, fake.calls.join(" "))
    }
    #[test]
    fn removing_starts_with_the_sign_in_screen() {
        let (done, calls) = removal(Fake::default());
        assert_eq!(done, Ok(()));
        assert_eq!(
            calls,
            "tile password stop unlink delete password clean forget copy"
        );
    }
    #[test]
    fn a_broken_or_missing_service_can_still_be_removed() {
        let gone = Fake {
            no_service: true,
            ..Fake::default()
        };
        assert_eq!(
            removal(gone).1,
            "tile password unlink password clean forget copy"
        );
        // The driver links are harmless, so they never stop a removal.
        let stuck = Fake {
            fails: "unlink",
            ..Fake::default()
        };
        let (done, calls) = removal(stuck);
        assert_eq!(done, Ok(()));
        assert_eq!(
            calls,
            "tile password stop unlink warning let go delete password clean forget copy"
        );
        // While it runs, its files must stay.
        let runs = Fake {
            fails: "stop",
            ..Fake::default()
        };
        let (done, calls) = removal(runs);
        assert!(done.is_err());
        assert_eq!(calls, "tile password stop");
    }
    #[test]
    fn safe_mode_leaves_the_t1_alone() {
        let safe = Fake {
            safe: true,
            ..Fake::default()
        };
        let (done, calls) = removal(safe);
        assert_eq!(done, Ok(()));
        assert_eq!(
            calls,
            "tile password stop let go delete password clean forget copy"
        );
    }
    #[test]
    fn a_switch_that_nobody_undid_is_not_forgotten() {
        let safe = Fake {
            safe: true,
            unfinished: true,
            ..Fake::default()
        };
        let (done, calls) = removal(safe);
        assert_eq!(done, Ok(()));
        assert_eq!(
            calls,
            "tile password stop let go delete password clean but the record warning copy"
        );
    }
    #[test]
    fn the_recovery_menu_is_found_in_any_language() {
        let on = r"    Windows RE status:         Enabled
    Windows RE location:       \\?\GLOBALROOT\device\harddisk0\partition4\Recovery\WindowsRE";
        assert!(has_recovery(on));
        assert!(has_recovery(&on.to_uppercase()));
        for off in [
            "",
            "Windows RE location:",
            r"harddisk0\",
            r"harddisk\partition",
        ] {
            assert!(!has_recovery(off), "{off}");
        }
    }
}
