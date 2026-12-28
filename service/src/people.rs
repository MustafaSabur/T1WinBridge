//! What Windows accounts are called, and which there are. Only for the screen: the
//! SID is the key everywhere else, and no name goes into a record or the log.
use crate::{
    account::{Names, names, own, text},
    wire::Person,
};
use std::{
    ffi::c_void,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::NetworkManagement::NetManagement::{
        FILTER_NORMAL_ACCOUNT, MAX_PREFERRED_LENGTH, NERR_Success, NetApiBufferFree, NetUserEnum,
        NetUserGetInfo, UF_ACCOUNTDISABLE, USER_INFO_0, USER_INFO_23, USER_INFO_24,
    },
    core::PCWSTR,
};

/// Someone who can sign in to this PC.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Account {
    pub sid: String,
    /// The account's own name.
    pub name: String,
    /// The person's full name, if there is one.
    pub full: String,
    /// A Microsoft account. The password belongs to it, not to this PC.
    pub online: bool,
}
impl Account {
    /// The full name, with the account's name behind it if that is another one.
    pub fn shown(&self) -> String {
        if self.full.is_empty() || self.full == self.name {
            self.name.clone()
        } else {
            format!("{} ({})", self.full, self.name)
        }
    }
    /// Is this the SID or the name of this account?
    pub fn is(&self, who: &str) -> bool {
        self.sid.eq_ignore_ascii_case(who) || self.name.to_lowercase() == who.to_lowercase()
    }
}
/// How many fingers someone has.
pub fn fingers(count: u8) -> &'static str {
    match count {
        1 => "1 finger",
        _ => "2 fingers",
    }
}
/// What keeps this person's fingers from signing in, in a few words. Empty if nothing does.
pub fn trouble(one: &Person, account: Option<&Account>) -> &'static str {
    match one {
        _ if account.is_none() => "account gone",
        Person {
            password: false, ..
        } => "no password yet",
        Person { refused: true, .. } => "password refused",
        _ => "",
    }
}
/// Made by Windows, and given back once.
struct Buffer(*mut c_void);
impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: from one of the NetUser functions, freed once.
        unsafe {
            NetApiBufferFree(self.0);
        }
    }
}
/// SAFETY: `raw` is null or a terminated text from Windows.
unsafe fn read(raw: PCWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: see above. No such text is longer than this.
    unsafe {
        let size = (0..1024).take_while(|i| *raw.add(*i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(raw, size))
    }
}
/// The names that open a Microsoft account: its provider, and the mail address. `None` for all
/// other accounts. `name` is what the account is called on this PC.
pub fn online(sid: &str, name: &[u16]) -> Option<Names> {
    let ended: Vec<u16> = name.iter().copied().chain([0]).collect();
    let mut raw = null_mut();
    // SAFETY: a terminated name, this PC, and a reply of the kind that was asked for.
    unsafe {
        if NetUserGetInfo(null(), ended.as_ptr(), 24, &mut raw) != NERR_Success || raw.is_null() {
            return None;
        }
        let _raw = Buffer(raw.cast());
        let info = &*raw.cast::<USER_INFO_24>();
        // For an account without one, the other values say nothing.
        if info.usri24_internet_identity == 0 {
            return None;
        }
        let whose = text(info.usri24_user_sid)?;
        let provider = read(info.usri24_internet_provider_name);
        let mail = read(info.usri24_internet_principal_name);
        identity(sid, &whose, &provider, &mail)
    }
}
fn identity(sid: &str, whose: &str, provider: &str, mail: &str) -> Option<Names> {
    let wide = |text: &str| text.encode_utf16().collect();
    // The same name in a network is somebody else.
    let whole = whose == sid && !provider.is_empty() && !mail.is_empty();
    whole.then(|| (wide(provider), wide(mail)))
}
/// The second value says whether the account can be used at all.
fn local(name: PCWSTR) -> Option<(Account, bool)> {
    let mut raw = null_mut();
    // SAFETY: a terminated name, this PC, and a reply of the kind that was asked for.
    unsafe {
        let rc = NetUserGetInfo(null(), name, 23, &mut raw);
        if rc != NERR_Success || raw.is_null() {
            return None;
        }
        let _raw = Buffer(raw.cast());
        let info = &*raw.cast::<USER_INFO_23>();
        let (sid, name) = (text(info.usri23_user_sid)?, read(info.usri23_name));
        let units: Vec<u16> = name.encode_utf16().collect();
        let one = Account {
            online: online(&sid, &units).is_some(),
            full: read(info.usri23_full_name),
            sid,
            name,
        };
        Some((one, info.usri23_flags & UF_ACCOUNTDISABLE == 0))
    }
}
/// Everyone who can sign in to this PC, as far as Windows lists them, and the account that
/// this program runs as.
pub fn accounts() -> Vec<Account> {
    let mut all = Vec::new();
    let (mut raw, mut count, mut total, mut resume) = (null_mut(), 0, 0, 0);
    // SAFETY: this PC, output values of the right kind, and as many entries as Windows says.
    unsafe {
        let rc = NetUserEnum(
            null(),
            0,
            FILTER_NORMAL_ACCOUNT,
            &mut raw,
            MAX_PREFERRED_LENGTH,
            &mut count,
            &mut total,
            &mut resume,
        );
        if rc == NERR_Success && !raw.is_null() {
            let _raw = Buffer(raw.cast());
            let users = std::slice::from_raw_parts(raw.cast::<USER_INFO_0>(), count as usize);
            all.extend(users.iter().filter_map(|user| local(user.usri0_name)));
        }
    }
    let mut all: Vec<Account> = all
        .into_iter()
        .filter_map(|(one, enabled)| enabled.then_some(one))
        .collect();
    // Windows does not list the accounts of a company's network.
    if let Some(me) = own()
        && !all.iter().any(|one| one.sid == me)
    {
        all.extend(account(&me));
    }
    all
}
/// `None` if the account is gone.
pub fn account(sid: &str) -> Option<Account> {
    let (_, name) = names(sid)?;
    let ended: Vec<u16> = name.iter().copied().chain([0]).collect();
    // The same name in a network is somebody else.
    let here = local(ended.as_ptr()).filter(|(one, _)| one.sid == sid);
    Some(here.map_or_else(
        || Account {
            sid: sid.into(),
            name: String::from_utf16_lossy(&name),
            full: String::new(),
            online: false,
        },
        |(one, _)| one,
    ))
}
/// The account with this SID or this name. Nobody, if two have that name.
pub fn find(who: &str) -> Option<Account> {
    let mut all = accounts().into_iter().filter(|one| one.is(who));
    all.next().filter(|_| all.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_account_of_this_program_is_found_by_sid_and_by_name() {
        // Real names, so none of this is shown.
        let me = own().unwrap();
        let one = account(&me).unwrap();
        assert!(one.sid == me && !one.name.is_empty());
        assert!(accounts().iter().filter(|a| a.sid == me).count() == 1);
        for who in [&me, &one.name, &one.name.to_uppercase()] {
            assert!(find(who).is_some_and(|a| a.sid == me));
        }
        assert!(find("no such account, surely").is_none());
        assert!(account("S-1-5-21-1-2-3-4").is_none());
        // With somebody else's SID, the name says nothing.
        let name: Vec<u16> = one.name.encode_utf16().collect();
        assert!(online(&me, &name).is_some() == one.online);
        assert!(online("S-1-5-21-1-2-3-4", &name).is_none());
    }
    #[test]
    fn a_microsoft_account_is_named_by_its_mail_address() {
        const A: &str = "S-1-5-21-1";
        let (provider, mail) = ("MicrosoftAccount", "anna@example.com");
        let wide = |text: &str| text.encode_utf16().collect::<Vec<_>>();
        let both = Some((wide(provider), wide(mail)));
        assert_eq!(identity(A, A, provider, mail), both);
        assert_eq!(identity(A, "S-1-5-21-2", provider, mail), None);
        assert_eq!(identity(A, A, provider, ""), None);
        assert_eq!(identity(A, A, "", mail), None);
    }
    #[test]
    fn a_full_name_comes_first() {
        let one = |full: &str| Account {
            sid: "S-1-5-21-1".into(),
            name: "anna".into(),
            full: full.into(),
            online: false,
        };
        assert_eq!(one("Anna Example").shown(), "Anna Example (anna)");
        assert_eq!(one("anna").shown(), "anna");
        assert_eq!(one("").shown(), "anna");
    }
    #[test]
    fn the_first_thing_to_solve_is_named() {
        let sid = "S-1-5-21-1".to_owned();
        let account = Account {
            sid: sid.clone(),
            name: "anna".into(),
            full: String::new(),
            online: false,
        };
        for (password, refused, words) in [
            (true, false, ""),
            (true, true, "password refused"),
            (false, false, "no password yet"),
            (false, true, "no password yet"),
        ] {
            let sid = sid.clone();
            let one = Person {
                sid,
                fingers: 1,
                password,
                refused,
            };
            assert_eq!(trouble(&one, Some(&account)), words);
            assert_eq!(trouble(&one, None), "account gone");
        }
    }
}
