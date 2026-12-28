//! Windows accounts: who is signed in, is this password right, and is the
//! program asking for it really the Windows sign-in screen? What accounts are
//! called is in `people`.
use crate::{people::online, signin::bundle};
use std::{
    os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::atomic::{Ordering, compiler_fence},
};
use t1_windows::vault::Secret;
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCOUNT_DISABLED, ERROR_ACCOUNT_EXPIRED, ERROR_ACCOUNT_LOCKED_OUT,
        ERROR_ACCOUNT_RESTRICTION, ERROR_INVALID_LOGON_HOURS, ERROR_INVALID_WORKSTATION,
        ERROR_LOGON_FAILURE, ERROR_LOGON_TYPE_NOT_GRANTED, ERROR_PASSWORD_EXPIRED,
        ERROR_PASSWORD_MUST_CHANGE, GetLastError, HANDLE, LocalFree, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW},
        GetTokenInformation, IsWellKnownSid, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
        LogonUserW, LookupAccountSidW, PSID, SidTypeUser, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinLocalSystemSid,
    },
    System::{
        Pipes::{GetNamedPipeClientProcessId, GetNamedPipeClientSessionId},
        RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken},
        SystemInformation::GetSystemDirectoryW,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
            WaitForSingleObject,
        },
    },
};

/// The longest password Windows accepts at the sign-in screen, and then some.
pub const MAX_PASSWORD: usize = 256;
/// As many as the tile can show.
pub const MAX_ACCOUNTS: usize = 5;

/// An account's Windows ID, as text.
pub fn is_sid(text: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    text.len() <= 184 && text.starts_with("S-1-") && text.bytes().all(plain)
}

/// UTF-16 text that is wiped when it goes out of use.
pub struct Wide(Vec<u16>);
impl Wide {
    pub fn new(units: impl ExactSizeIterator<Item = u16>) -> Self {
        // Reserve once, so no unwiped copy is left by a growing buffer.
        let mut text = Vec::with_capacity(units.len() + 1);
        text.extend(units);
        Self(text)
    }
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (pairs, []) = bytes.as_chunks::<2>() else {
            return None;
        };
        Some(Self::new(pairs.iter().map(|p| u16::from_le_bytes(*p))))
    }
    pub fn units(&self) -> &[u16] {
        &self.0
    }
    pub fn units_mut(&mut self) -> &mut [u16] {
        &mut self.0
    }
    fn terminated(&self) -> Self {
        Self::new(TextWithEnd(&self.0, 0))
    }
}
struct TextWithEnd<'a>(&'a [u16], usize);
impl Iterator for TextWithEnd<'_> {
    type Item = u16;
    fn next(&mut self) -> Option<u16> {
        let at = self.1;
        self.1 += 1;
        (at <= self.0.len()).then(|| self.0.get(at).copied().unwrap_or(0))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = (self.0.len() + 1).saturating_sub(self.1);
        (left, Some(left))
    }
}
impl ExactSizeIterator for TextWithEnd<'_> {}
impl Drop for Wide {
    fn drop(&mut self) {
        for unit in &mut self.0 {
            // SAFETY: a plain write to a live element that is not optimized out.
            unsafe { std::ptr::write_volatile(unit, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

/// One stored sign-in: whose it is, and the password. Names are looked up at
/// the moment they are needed, so renaming the PC or the account is harmless.
pub struct Stored {
    pub sid: String,
    password: Wide,
}
impl Stored {
    pub fn new(sid: &str, password: Wide) -> Result<Self, &'static str> {
        const NO: &str = "That password cannot be used.";
        let text = password.units();
        if text.is_empty() {
            return Err(
                "Touch ID needs an account with a password. Set one in Windows Settings > \
                 Accounts, or for a Microsoft account on account.microsoft.com under Security.",
            );
        }
        if !is_sid(sid) || text.len() > MAX_PASSWORD || text.contains(&0) {
            return Err(NO);
        }
        Ok(Self {
            sid: sid.into(),
            password,
        })
    }
    pub fn encode(&self) -> Option<Secret> {
        let sid: Vec<u16> = self.sid.encode_utf16().collect();
        bundle(&[&sid, self.password.units()])
    }
    /// One sign-in, and what comes after it.
    pub fn read(raw: &[u8]) -> Option<(Self, &[u8])> {
        let (sid, rest) = part(raw)?;
        let (password, rest) = part(rest)?;
        let sid = String::from_utf16(Wide::from_bytes(sid)?.units()).ok()?;
        let one = Self::new(&sid, Wide::from_bytes(password)?).ok()?;
        Some((one, rest))
    }
    pub fn decode(raw: &[u8]) -> Option<Self> {
        let (one, rest) = Self::read(raw)?;
        rest.is_empty().then_some(one)
    }
    /// What the sign-in screen needs: SID, domain, user, password.
    pub fn credential(&self) -> Option<Secret> {
        let sid: Vec<u16> = self.sid.encode_utf16().collect();
        let ((domain, user), _) = opens(&self.sid)?;
        bundle(&[&sid, &domain, &user, self.password.units()])
    }
    /// Ask Windows whether this password opens exactly this account. If not: why, and Windows'
    /// own number for it.
    pub fn accepted(&self) -> Result<(), (&'static str, u32)> {
        let (names, online) = opens(&self.sid).ok_or((GONE, 0))?;
        let (domain, user) = names;
        let end = |mut v: Vec<u16>| {
            v.push(0);
            v
        };
        let (domain, user) = (end(domain), end(user));
        let password = self.password.terminated();
        let mut token = null_mut();
        // SAFETY: three terminated strings and one output handle. The error is read before
        // anything else can change it.
        let token = unsafe {
            if LogonUserW(
                user.as_ptr(),
                domain.as_ptr(),
                password.0.as_ptr(),
                LOGON32_LOGON_INTERACTIVE,
                LOGON32_PROVIDER_DEFAULT,
                &mut token,
            ) == 0
                || token.is_null()
            {
                let error = GetLastError();
                return Err((why_not(error, online), error));
            }
            // It gets one owner, is only asked whose it is, and is then closed.
            OwnedHandle::from_raw_handle(token)
        };
        let opened = with_user(token.as_raw_handle(), text);
        if opened.as_ref() == Some(&self.sid) {
            Ok(())
        } else {
            let why = "Windows opened another account with that password. Nothing was stored.";
            Err((why, 0))
        }
    }
}
pub const GONE: &str = "Windows does not know this account any more.";
pub(crate) fn why_not(error: u32, online: bool) -> &'static str {
    match error {
        // Windows also says this if it cannot ask Microsoft.
        ERROR_LOGON_FAILURE if online => {
            "Windows did not accept that password. Nothing was stored. Is the Mac online, and is \
             it the password of the Microsoft account? If so, sign in to Windows with it once \
             instead of the PIN, and try again. Or use a local account."
        }
        ERROR_LOGON_FAILURE => "Windows did not accept that password. Nothing was stored.",
        ERROR_PASSWORD_EXPIRED | ERROR_PASSWORD_MUST_CHANGE => {
            "That password has expired. Nothing was stored. Sign in to Windows with it, choose a \
             new one there, and then save the new one here."
        }
        ERROR_ACCOUNT_LOCKED_OUT => {
            "Windows has locked this account for now, after too many wrong passwords. Nothing was \
             stored. Try again later."
        }
        ERROR_ACCOUNT_DISABLED | ERROR_ACCOUNT_EXPIRED => {
            "This Windows account is turned off. Nothing was stored."
        }
        ERROR_ACCOUNT_RESTRICTION
        | ERROR_INVALID_LOGON_HOURS
        | ERROR_INVALID_WORKSTATION
        | ERROR_LOGON_TYPE_NOT_GRANTED => {
            "Windows does not let this account sign in on this PC, or not now. Nothing was stored."
        }
        _ if online => {
            "Windows could not check that password. Nothing was stored. Is the Mac online? Then \
             try again."
        }
        _ => "Windows could not check that password. Nothing was stored. Try again.",
    }
}
fn part(raw: &[u8]) -> Option<(&[u8], &[u8])> {
    let (size, rest) = raw.split_first_chunk::<2>()?;
    rest.split_at_checked(usize::from(u16::from_le_bytes(*size)) * 2)
}
struct Local(*mut core::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows with LocalAlloc, freed once.
        unsafe {
            LocalFree(self.0);
        }
    }
}
/// Domain (or PC, or provider) and user.
pub type Names = (Vec<u16>, Vec<u16>);
/// Domain (or PC) and user name of a person's account.
pub fn names(sid: &str) -> Option<Names> {
    let text: Vec<u16> = sid.encode_utf16().chain([0]).collect();
    let mut raw: PSID = null_mut();
    let (mut user, mut domain) = (vec![0u16; 257], vec![0u16; 257]);
    let (mut user_size, mut domain_size) = (257, 257);
    let mut kind = 0;
    // SAFETY: a terminated string, buffers with their exact sizes, and a SID
    // that lives until the lookup is over.
    unsafe {
        if ConvertStringSidToSidW(text.as_ptr(), &mut raw) == 0 {
            return None;
        }
        let _raw = Local(raw);
        if LookupAccountSidW(
            null(),
            raw,
            user.as_mut_ptr(),
            &mut user_size,
            domain.as_mut_ptr(),
            &mut domain_size,
            &mut kind,
        ) == 0
        {
            return None;
        }
    }
    user.truncate(user_size as usize);
    domain.truncate(domain_size as usize);
    (!user.is_empty() && kind == SidTypeUser).then_some((domain, user))
}

/// The names that go with the password, and whether it is a Microsoft account. That one wants
/// its mail address: its name on this PC works only after Windows has seen the password here,
/// and a PIN does not count.
fn opens(sid: &str) -> Option<(Names, bool)> {
    let here = names(sid)?;
    Some(online(sid, &here.1).map_or((here, false), |names| (names, true)))
}

/// Look at the account behind a token, for example compare or print it.
fn with_user<T>(token: HANDLE, look: impl FnOnce(PSID) -> Option<T>) -> Option<T> {
    let mut data = [0usize; 32];
    let mut size = 0;
    // SAFETY: an aligned buffer that is larger than any TOKEN_USER and lives
    // until `look` is done with the SID inside it.
    unsafe {
        if GetTokenInformation(
            token,
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut size,
        ) == 0
            || (size as usize) < size_of::<TOKEN_USER>()
        {
            return None;
        }
        look((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}
pub(crate) fn text(sid: PSID) -> Option<String> {
    let mut raw = null_mut();
    // SAFETY: a valid SID from Windows, and a terminated string from Windows.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut raw) == 0 {
            return None;
        }
        let _raw = Local(raw.cast());
        let size = (0..256).find(|i| *raw.add(*i) == 0)?;
        String::from_utf16(std::slice::from_raw_parts(raw, size)).ok()
    }
}
/// The account that is signed in to this session. Needs SYSTEM.
pub fn session_user(session: u32) -> Option<String> {
    let mut raw = null_mut();
    // SAFETY: an output handle that gets one owner. Only queried, then closed.
    let token = unsafe {
        if WTSQueryUserToken(session, &mut raw) == 0 {
            return None;
        }
        OwnedHandle::from_raw_handle(raw)
    };
    with_user(token.as_raw_handle(), text)
}
/// The session on the Mac's own screen.
pub fn console_session() -> Option<u32> {
    // SAFETY: takes no arguments. u32::MAX means there is no such session.
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    (session != u32::MAX).then_some(session)
}
/// The account that this program runs as.
pub fn own() -> Option<String> {
    let mut raw = null_mut();
    // SAFETY: this process's own token, query only. The handle gets one owner.
    let token = unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) == 0 {
            return None;
        }
        OwnedHandle::from_raw_handle(raw)
    };
    with_user(token.as_raw_handle(), text)
}

/// Windows' own sign-in program, as SYSTEM, on the Mac's own screen.
pub fn is_sign_in_screen(pipe: BorrowedHandle) -> bool {
    let pipe = pipe.as_raw_handle();
    let (mut pid, mut session) = (0, 0);
    // SAFETY: our own connected pipe and two writable numbers.
    let known = unsafe {
        GetNamedPipeClientProcessId(pipe, &mut pid) != 0
            && GetNamedPipeClientSessionId(pipe, &mut session) != 0
            && session == WTSGetActiveConsoleSessionId()
    };
    known && pid != 0 && program_is(pid, "LogonUI.exe")
}
fn program_is(pid: u32, name: &str) -> bool {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    let mut raw = null_mut();
    // SAFETY: query access only. Both handles get one owner each.
    let (process, token) = unsafe {
        let process = OpenProcess(access, 0, pid);
        if process.is_null() {
            return false;
        }
        let process = OwnedHandle::from_raw_handle(process);
        if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut raw) == 0 {
            return false;
        }
        (process, OwnedHandle::from_raw_handle(raw))
    };
    let system = with_user(token.as_raw_handle(), |sid| {
        // SAFETY: a valid SID for the duration of this call.
        Some(unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0)
    });
    let mut path = [0u16; 512];
    let mut size = path.len() as u32;
    let mut folder = [0u16; 512];
    // SAFETY: buffers with their exact sizes, and a live process handle.
    let (named, folder_size, alive) = unsafe {
        (
            QueryFullProcessImageNameW(
                process.as_raw_handle(),
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut size,
            ) != 0,
            GetSystemDirectoryW(folder.as_mut_ptr(), 512) as usize,
            WaitForSingleObject(process.as_raw_handle(), 0) == WAIT_TIMEOUT,
        )
    };
    if !named || !alive || folder_size == 0 || folder_size >= folder.len() {
        return false;
    }
    let path = String::from_utf16_lossy(&path[..size as usize]);
    let folder = String::from_utf16_lossy(&folder[..folder_size]);
    system == Some(true) && path.eq_ignore_ascii_case(&format!("{folder}\\{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "S-1-5-21-1-2-3-1001";

    fn wide(s: &str) -> Wide {
        Wide::new(s.encode_utf16().collect::<Vec<_>>().into_iter())
    }
    fn stored(sid: &str, password: &str) -> Stored {
        Stored::new(sid, wide(password)).ok().unwrap()
    }
    #[test]
    fn a_stored_sign_in_survives_a_round_trip() {
        let sid = own().unwrap();
        let one = stored(&sid, "p\u{e4}ss \u{1f600}");
        let back = Stored::decode(&one.encode().unwrap().0).unwrap();
        assert!(back.sid == sid);
        assert_eq!(back.password.units(), wide("p\u{e4}ss \u{1f600}").units());
        assert_eq!(back.password.terminated().0.last(), Some(&0));
        // The current account's real names, without showing them.
        let raw = back.credential().unwrap();
        let (first, rest) = part(&raw.0).unwrap();
        let (domain, rest) = part(rest).unwrap();
        let (user, rest) = part(rest).unwrap();
        assert!(Wide::from_bytes(first).unwrap().units() == wide(&sid).units());
        assert!(!domain.is_empty() && !user.is_empty());
        let (password, rest) = part(rest).unwrap();
        assert!(password.len() == 14 && rest.is_empty());
    }
    #[test]
    fn unusable_or_damaged_passwords_are_refused() {
        for bad in ["", "a\0b", &"x".repeat(MAX_PASSWORD + 1)] {
            assert!(Stored::new(A, wide(bad)).is_err());
        }
        assert!(Stored::new(A, wide("")).err().unwrap().contains("Set one"));
        assert!(Stored::new("someone", wide("pw")).is_err());
        let good = stored(A, "pw").encode().unwrap();
        for cut in 0..good.0.len() {
            assert!(Stored::decode(&good.0[..cut]).is_none());
        }
        let mut longer = good.0.clone();
        longer.push(0);
        assert!(Stored::decode(&longer).is_none());
    }
    #[test]
    fn unknown_accounts_have_no_credential() {
        let one = stored("S-1-5-21-1-2-3-4", "pw");
        assert!(one.credential().is_none());
        assert_eq!(one.accepted(), Err((GONE, 0)));
        assert!(names("not an account").is_none());
        // Windows' own accounts and groups are nobody's.
        assert!(names("S-1-5-32-544").is_none() && names("S-1-1-0").is_none());
    }
    #[test]
    fn a_refused_password_gets_a_reason_that_helps() {
        for (error, part) in [
            (ERROR_LOGON_FAILURE, "did not accept"),
            (ERROR_PASSWORD_MUST_CHANGE, "choose a new one"),
            (ERROR_ACCOUNT_DISABLED, "turned off"),
            (ERROR_ACCOUNT_LOCKED_OUT, "later"),
            (ERROR_LOGON_TYPE_NOT_GRANTED, "does not let"),
            (5, "could not check"),
        ] {
            for online in [false, true] {
                let words = why_not(error, online);
                assert!(words.contains(part) && words.contains("Nothing was stored"));
                let network = matches!(error, ERROR_LOGON_FAILURE | 5);
                assert_eq!(words.contains("Is the Mac online"), online && network);
            }
        }
    }
    #[test]
    fn an_ordinary_program_is_not_the_sign_in_screen() {
        let me = std::process::id();
        assert!(!program_is(me, "LogonUI.exe"));
        assert!(!program_is(0, "LogonUI.exe"));
    }
}
