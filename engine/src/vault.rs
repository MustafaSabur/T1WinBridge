//! Windows owner-only persistence for opaque T1 state. No passwords, raw
//! images or keys are accepted on a command line or sent to diagnostics.
use std::{
    ffi::{OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use t1_platform::secret::wipe;
use windows_sys::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree},
        Security::{Authorization::*, Cryptography::*, *},
        Storage::FileSystem::*,
        System::{Com::CoTaskMemFree, Threading::*},
        UI::{
            Shell::{FOLDERID_ProgramData, KF_FLAG_DEFAULT_PATH, SHGetKnownFolderPath},
            WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId},
        },
    },
    core::w,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Owner,
    Directory,
    Permissions,
    Unreadable,
    Protection,
    Existing,
    Write,
    Invalid,
    Missing,
}
pub type Result<T> = std::result::Result<T, Failure>;

/// The service's folder. Only LocalSystem can read what is in it, with its own DPAPI keys: so
/// the records are readable before anyone signs in, and never by another account.
pub const FOLDER: &str = "T1WinBridge.Private";
/// The records stay readable only as long as this and the names do not change.
const PURPOSE: &str = "T1WinBridge/service/v1";
const MAX_VALUE: usize = 34 * 1024 * 1024;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Record {
    Owner,
    Keybag,
    AntiReplay,
    /// The fingers, and whose they are.
    Pair,
    /// The same, while it is being saved.
    Next,
    /// Unfinished USB or diagnostics change to undo at startup.
    Switch,
    /// The Windows passwords that a recognized finger releases.
    Password,
    /// Wrong fingers in a row and unfinished sign-ins.
    Tries,
}
impl Record {
    fn name(self) -> &'static str {
        match self {
            Self::Owner => "account.bin",
            Self::Keybag => "local-keybag.bin",
            Self::AntiReplay => "replay.bin",
            Self::Pair => "pair.bin",
            Self::Next => "next.bin",
            Self::Switch => "switch.bin",
            Self::Password => PASSWORD_FILE,
            Self::Tries => "tries.bin",
        }
    }
    fn purpose(self) -> String {
        format!("{PURPOSE}/{}", self.name())
    }
}
/// What the fingerprint work needs of a vault. The tests have one in memory.
pub(crate) trait Store {
    fn load(&self, which: Record) -> Result<Option<Secret>>;
    /// Replaces what was there. On the disk and checked when it returns.
    fn save(&self, which: Record, data: &[u8]) -> Result<()>;
    fn delete(&self, which: Record) -> Result<()>;
}
impl Store for Vault {
    fn load(&self, which: Record) -> Result<Option<Secret>> {
        self.load(which)
    }
    fn save(&self, which: Record, data: &[u8]) -> Result<()> {
        self.save(which, data, true)
    }
    fn delete(&self, which: Record) -> Result<()> {
        self.delete(which)
    }
}
/// All that the service needs to undo a switch of the T1 that it wrote down.
pub fn belongs_to_a_switch(name: &str) -> bool {
    [Record::Switch, Record::Owner]
        .iter()
        .any(|r| r.name().eq_ignore_ascii_case(name))
}
const PASSWORD_FILE: &str = "signin.bin";
/// A leftover staging file could hold a password too.
pub fn holds_password(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == PASSWORD_FILE || name.ends_with(".tmp")
}
pub struct Secret(pub Vec<u8>);
impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: all Local allocations originate in the matching Windows APIs.
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn transform(record: Record, source: &[u8], protect: bool) -> Result<Secret> {
    if source.is_empty() || source.len() > MAX_VALUE {
        return Err(Failure::Invalid);
    }
    let blob = |b: &[u8]| CRYPT_INTEGER_BLOB {
        cbData: b.len() as u32,
        pbData: b.as_ptr().cast_mut(),
    };
    // Additional entropy separates record purposes. Protection uses the
    // calling account's DPAPI keys. Never set CRYPTPROTECT_LOCAL_MACHINE.
    let purpose = record.purpose();
    let mut output = CRYPT_INTEGER_BLOB::default();
    let entropy = blob(purpose.as_bytes());
    // SAFETY: input slices remain live, output is a fresh allocation.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &blob(source),
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &blob(source),
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 || output.pbData.is_null() {
        return Err(Failure::Protection);
    }
    let _local = Local(output.pbData.cast());
    // SAFETY: DPAPI returned cbData valid bytes, owned until LocalFree.
    let data = unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let result = if data.is_empty() || data.len() > MAX_VALUE {
        Err(Failure::Invalid)
    } else {
        Ok(Secret(data.to_vec()))
    };
    wipe(data);
    result
}
fn process_user(process: HANDLE) -> Result<Vec<usize>> {
    let mut raw = null_mut();
    // SAFETY: process is current or a live query-only shell handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw) } == 0 {
        return Err(Failure::Owner);
    }
    // SAFETY: token was newly opened by OpenProcessToken.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut data = vec![0usize; 128];
    let mut n = 0;
    // SAFETY: aligned allocation lives through SID comparison.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            std::mem::size_of_val(data.as_slice()) as u32,
            &mut n,
        )
    } == 0
        || n < std::mem::size_of::<TOKEN_USER>() as u32
    {
        return Err(Failure::Owner);
    }
    Ok(data)
}
pub fn require_console_owner() -> Result<()> {
    let mut pid = 0;
    // SAFETY: the desktop shell in the current interactive session, no input
    // capture, remote process reads or requests for user credentials.
    unsafe {
        let shell = GetShellWindow();
        if shell.is_null() || GetWindowThreadProcessId(shell, &mut pid) == 0 || pid == 0 {
            return Err(Failure::Owner);
        }
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return Err(Failure::Owner);
        }
        let process = OwnedHandle::from_raw_handle(raw);
        let other = process_user(process.as_raw_handle())?;
        let current = process_user(GetCurrentProcess())?;
        if EqualSid(
            (*other.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*current.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        ) == 0
        {
            return Err(Failure::Owner);
        }
    }
    Ok(())
}
/// The sign-in service runs as LocalSystem. Nothing else may open its vault.
pub fn require_local_system() -> Result<()> {
    // SAFETY: the current process pseudo-handle and an aligned TOKEN_USER.
    unsafe {
        let current = process_user(GetCurrentProcess())?;
        if IsWellKnownSid(
            (*current.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            WinLocalSystemSid,
        ) == 0
        {
            return Err(Failure::Owner);
        }
    }
    Ok(())
}
fn path16(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
pub fn data_root() -> Result<PathBuf> {
    let mut raw = null_mut();
    // SAFETY: the shell API returns a terminated, CoTaskMem-owned string.
    let path = unsafe {
        if SHGetKnownFolderPath(
            &FOLDERID_ProgramData,
            KF_FLAG_DEFAULT_PATH as u32,
            null_mut(),
            &mut raw,
        ) != 0
            || raw.is_null()
        {
            return Err(Failure::Directory);
        }
        let mut len = 0;
        while len < 240 && *raw.add(len) != 0 {
            len += 1;
        }
        let path = OsString::from_wide(std::slice::from_raw_parts(raw, len));
        CoTaskMemFree(raw.cast());
        PathBuf::from(path)
    };
    if !path.is_absolute()
        || !path
            .as_os_str()
            .as_encoded_bytes()
            .get(1..3)
            .is_some_and(|s| s == b":\\")
    {
        return Err(Failure::Directory);
    }
    Ok(path)
}
/// A real folder, not a link that someone else put there. This does not stop anyone from
/// replacing it later: the rights that `private_folder` checks do.
pub fn directory(path: &Path) -> Result<File> {
    let d = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| Failure::Directory)?;
    let m = d.metadata().map_err(|_| Failure::Directory)?;
    if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Failure::Directory);
    }
    Ok(d)
}
fn verify_acl(file: &File) -> Result<()> {
    let (mut owner, mut acl, mut descriptor) = (null_mut(), null_mut(), null_mut());
    let mut flags = 0u16;
    let mut rev = 0;
    // SAFETY: GetSecurityInfo returns an OS-owned self-relative descriptor.
    // The local guard owns it for all subsequent owner and ACL checks.
    unsafe {
        if GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        ) != 0
            || descriptor.is_null()
        {
            return Err(Failure::Permissions);
        }
        let _d = Local(descriptor);
        if owner.is_null()
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) == 0
            || acl.is_null()
            || IsValidAcl(acl) == 0
            || (*acl).AceCount != 2
            || GetSecurityDescriptorControl(descriptor, &mut flags, &mut rev) == 0
            || flags & SE_DACL_PROTECTED == 0
        {
            return Err(Failure::Permissions);
        }
        let mut both = 0;
        for i in 0..2 {
            let mut raw = null_mut();
            if GetAce(acl, i, &mut raw) == 0 || raw.is_null() {
                return Err(Failure::Permissions);
            }
            let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
            if (*ace).Header.AceType != 0
                || (*ace).Header.AceFlags as u32 != OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
                || (*ace).Header.AceSize < 20
                || (*ace).Mask != FILE_ALL_ACCESS
            {
                return Err(Failure::Permissions);
            }
            let sid = std::ptr::addr_of_mut!((*ace).SidStart).cast();
            if IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 {
                both |= 1;
            }
            if IsWellKnownSid(sid, WinLocalSystemSid) != 0 {
                both |= 2;
            }
        }
        if both != 3 {
            return Err(Failure::Permissions);
        }
    }
    Ok(())
}
/// Open a folder that only administrators and SYSTEM can use. Refuses a folder that
/// anyone else made or can open. The second value says whether it was created now.
pub fn private_folder(path: &Path, create: bool) -> Result<(File, bool)> {
    let mut created = false;
    if create {
        let mut sd = null_mut();
        // SAFETY: create the application directory with a protected,
        // non-inherited DACL from the first moment it exists.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                w!("O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)"),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(Failure::Permissions);
            }
            let _sd = Local(sd);
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            created = CreateDirectoryW(path16(path).as_ptr(), &attrs) != 0;
            if !created && GetLastError() != ERROR_ALREADY_EXISTS {
                return Err(Failure::Directory);
            }
        }
    }
    let locked = directory(path)?;
    verify_acl(&locked)?;
    Ok((locked, created))
}
pub struct Vault {
    base: PathBuf,
    _root: File,
    _directory: File,
    volume: [u8; 16],
}
impl Vault {
    pub fn open(create: bool) -> Result<Self> {
        require_local_system()?;
        let root = data_root()?;
        let root_lock = directory(&root)?;
        let volume = volume_uuid(&root)?;
        let base = root.join(FOLDER);
        let (locked, created) = private_folder(&base, create)?;
        let this = Self {
            base,
            _root: root_lock,
            _directory: locked,
            volume,
        };
        let identity = PURPOSE.as_bytes();
        if created {
            this.save(Record::Owner, identity, false)?;
        }
        if this.load(Record::Owner)?.ok_or(Failure::Owner)?.0 != identity {
            return Err(Failure::Owner);
        }
        Ok(this)
    }
    pub fn volume(&self) -> [u8; 16] {
        self.volume
    }
    pub fn load(&self, which: Record) -> Result<Option<Secret>> {
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.base.join(which.name()));
        let mut file = match handle {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Failure::Unreadable),
        };
        let m = file.metadata().map_err(|_| Failure::Unreadable)?;
        if !m.is_file()
            || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || m.len() == 0
            || m.len() > MAX_VALUE as u64
        {
            return Err(Failure::Invalid);
        }
        let mut bytes = Secret(vec![0; m.len() as usize]);
        file.read_exact(&mut bytes.0)
            .map_err(|_| Failure::Unreadable)?;
        transform(which, &bytes.0, false).map(Some)
    }
    pub fn save(&self, which: Record, data: &[u8], replace: bool) -> Result<()> {
        if replace && matches!(which, Record::Owner | Record::Keybag) {
            return Err(Failure::Existing);
        }
        if self.load(which)?.is_some() && !replace {
            return Err(Failure::Existing);
        }
        let protected = transform(which, data, true)?;
        let dest = self.base.join(which.name());
        let mut random = [0u8; 16];
        // SAFETY: system entropy for a one-use staging name in our locked folder.
        if unsafe {
            BCryptGenRandom(
                null_mut(),
                random.as_mut_ptr(),
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } != 0
        {
            return Err(Failure::Write);
        }
        let path = self
            .base
            .join(format!("{:032x}.tmp", u128::from_le_bytes(random)));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_WRITE_THROUGH | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(|_| Failure::Write)?;
        let ok = file
            .write_all(&protected.0)
            .and_then(|_| file.sync_all())
            .is_ok();
        drop(file);
        let flags = MOVEFILE_WRITE_THROUGH
            | if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                0
            };
        // SAFETY: fixed destination in the same pinned, administrator-only directory.
        if !ok || unsafe { MoveFileExW(path16(&path).as_ptr(), path16(&dest).as_ptr(), flags) } == 0
        {
            let _ = fs::remove_file(path);
            return Err(Failure::Write);
        }
        if self.load(which)?.ok_or(Failure::Missing)?.0 != data {
            return Err(Failure::Write);
        }
        Ok(())
    }
}
impl Vault {
    /// Only the passwords, and a save that is no longer needed.
    pub fn delete(&self, which: Record) -> Result<()> {
        if !matches!(which, Record::Next | Record::Password) {
            return Err(Failure::Existing);
        }
        match fs::remove_file(self.base.join(which.name())) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(Failure::Write),
            _ => Ok(()),
        }
    }
    /// Delete what a crash in the middle of `save` left behind. Only while
    /// nothing else can be saving.
    pub fn sweep(&self) {
        for entry in fs::read_dir(&self.base).into_iter().flatten().flatten() {
            if is_staging(&entry.file_name().to_string_lossy()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}
fn is_staging(name: &str) -> bool {
    name.strip_suffix(".tmp")
        .is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}
const LOG: &str = "log.txt";
const OLD_LOG: &str = "log.old.txt";
const MAX_LOG: u64 = 256 * 1024;
/// Plain-text service log. It sits in the same administrator-only folder, so
/// an ordinary account can neither read it nor redirect where it is written.
impl Vault {
    pub fn log(&self, line: &str) -> Result<()> {
        let path = self.base.join(LOG);
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .map_err(|_| Failure::Write)?;
        let m = file.metadata().map_err(|_| Failure::Write)?;
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Failure::Invalid);
        }
        let full = m.len() > MAX_LOG;
        writeln!(file, "{line}").map_err(|_| Failure::Write)?;
        drop(file);
        if full {
            fs::rename(&path, self.base.join(OLD_LOG)).map_err(|_| Failure::Write)?;
        }
        Ok(())
    }
    pub fn read_log(&self) -> String {
        [OLD_LOG, LOG]
            .iter()
            .filter_map(|name| fs::read_to_string(self.base.join(name)).ok())
            .collect()
    }
}
fn volume_uuid(root: &Path) -> Result<[u8; 16]> {
    let path = path16(root);
    let mut volume = [0u16; 80];
    if path.len() < 4 {
        return Err(Failure::Directory);
    }
    let drive = [path[0], path[1], path[2], 0];
    // SAFETY: only the local volume hosting our state, supplied as a drive root.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(drive.as_ptr(), volume.as_mut_ptr(), volume.len() as u32)
    } == 0
    {
        return Err(Failure::Directory);
    }
    let s = String::from_utf16(&volume[11..47]).map_err(|_| Failure::Directory)?;
    let hex = s.replace('-', "");
    if hex.len() != 32 {
        return Err(Failure::Directory);
    }
    let id = u128::from_str_radix(&hex, 16).map_err(|_| Failure::Directory)?;
    if id == 0 {
        return Err(Failure::Directory);
    }
    Ok(id.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_records_are_bound_to_their_purpose() {
        let plain = b"throwaway mock record";
        let sealed = transform(Record::Keybag, plain, true).unwrap();
        assert_ne!(sealed.0, plain);
        let open = |which| transform(which, &sealed.0, false);
        assert_eq!(open(Record::Keybag).unwrap().0, plain);
        assert!(open(Record::AntiReplay).is_err() && open(Record::Next).is_err());
        // Saved records can only be read under these names.
        assert_eq!(Record::Pair.purpose(), "T1WinBridge/service/v1/pair.bin");
        assert_eq!(
            Record::Password.purpose(),
            "T1WinBridge/service/v1/signin.bin"
        );
    }
    #[test]
    fn an_ordinary_account_cannot_open_the_vault() {
        assert_eq!(require_local_system(), Err(Failure::Owner));
        assert_eq!(Vault::open(false).err(), Some(Failure::Owner));
    }
    #[test]
    fn only_unfinished_files_are_swept() {
        assert!(is_staging("00112233445566778899aabbccddeeff.tmp"));
        for name in ["signin.bin", "log.txt", "note.tmp", "0f3a.tmp", ".tmp"] {
            assert!(!is_staging(name));
        }
    }
    #[test]
    fn every_file_that_can_hold_a_password_is_known() {
        for name in ["signin.bin", "SignIn.bin", "0f3a.tmp"] {
            assert!(holds_password(name));
        }
        assert!(holds_password(Record::Password.name()));
        for which in [Record::Pair, Record::Next, Record::Keybag, Record::Switch] {
            assert!(!holds_password(which.name()));
        }
    }
    #[test]
    fn local_volume_identity_is_available_without_printing_it() {
        assert!(volume_uuid(&data_root().unwrap()).is_ok());
    }
}
