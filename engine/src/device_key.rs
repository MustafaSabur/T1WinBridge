//! Device Manager keys opened via cfgmgr32; no machine-specific registry paths.
use crate::pnp::Result;
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_Open_DevNode_Key, CM_REGISTRY_HARDWARE, CM_REGISTRY_SOFTWARE,
            CR_NO_SUCH_REGISTRY_KEY, CR_SUCCESS, RegDisposition_OpenExisting,
        },
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
        System::Registry::*,
    },
    core::w,
};

const SELECTOR: *const u16 = w!("OriginalConfigurationValue");
const GUIDS: *const u16 = w!("DeviceInterfaceGUIDs");
pub struct Key(HKEY);
/// What the T1's USB setting says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Nothing, so Windows takes the first mode.
    Default,
    /// Full mode, in the way this program asks for it. Whether it was this program, the
    /// record of `home` or of `recovery` tells.
    Ours,
    Foreign,
}
impl Selection {
    fn of(value: Option<u32>, others: bool) -> Self {
        match (value, others) {
            (None, false) => Self::Default,
            (Some(1), false) => Self::Ours,
            _ => Self::Foreign,
        }
    }
}

/// True only for exactly the application-owned, single GUID value.
fn is_mark(function: crate::winusb::Function, kind: u32, size: u32, data: &[u16; 40]) -> bool {
    let mut expected = crate::pnp::wide(&function.key());
    expected.push(0);
    kind == REG_MULTI_SZ && size == 80 && data.as_slice() == expected.as_slice()
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this key is returned by CM_Open_DevNode_Key, never borrowed.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    /// Whose interface this function has: nobody's, ours, or someone else's (false).
    fn registration(&self, function: crate::winusb::Function) -> Result<Option<bool>> {
        // SAFETY: the query supplies no output buffer and cannot write to this key.
        let singular = unsafe {
            RegQueryValueExW(
                self.0,
                w!("DeviceInterfaceGUID"),
                null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        match singular {
            ERROR_FILE_NOT_FOUND => (),
            ERROR_SUCCESS => return Ok(Some(false)),
            rc => return Err(format!("device interface unreadable ({rc})")),
        }
        let mut data = [0u16; 40];
        let mut size = std::mem::size_of_val(&data) as u32;
        let mut kind = 0;
        // SAFETY: size is the number of writable bytes in the supplied array.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                GUIDS,
                null(),
                &mut kind,
                data.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match status {
            ERROR_FILE_NOT_FOUND => Ok(None),
            ERROR_SUCCESS => Ok(Some(is_mark(function, kind, size, &data))),
            // Longer than ours.
            ERROR_MORE_DATA => Ok(Some(false)),
            rc => Err(format!("device interface unreadable ({rc})")),
        }
    }
    /// Whether our mark is there. Anything else that is registered vetoes writes.
    pub(crate) fn assigned(&self, function: crate::winusb::Function) -> Result<bool> {
        match self.registration(function)? {
            Some(false) => Err("unrelated device interface registration".into()),
            other => Ok(other.is_some()),
        }
    }
    pub(crate) fn register(&self, function: crate::winusb::Function) -> Result<()> {
        if self.assigned(function)? {
            return Err("already registered".into());
        }
        let mut value = crate::pnp::wide(&function.key());
        value.push(0);
        // SAFETY: fixed application GUID in a double-terminated MULTI_SZ.
        let status = unsafe {
            RegSetValueExW(
                self.0,
                GUIDS,
                0,
                REG_MULTI_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if status != 0 {
            return Err(format!("cannot register device interface ({status})"));
        }
        Ok(())
    }
    pub(crate) fn unregister(&self, function: crate::winusb::Function) -> Result<()> {
        if self.assigned(function)? {
            // SAFETY: only the exact GUID value checked above is eligible.
            if unsafe { RegDeleteValueW(self.0, GUIDS) } != 0 {
                return Err("unable to remove private GUID".into());
            }
        }
        if self.assigned(function)? {
            return Err("private device interface still registered".into());
        }
        Ok(())
    }
    /// Whether this function carries our mark. Windows can delete the whole key together
    /// with a driver, and then there is no mark either.
    pub(crate) fn marked(node: u32, function: crate::winusb::Function) -> Result<bool> {
        match Self::open_if_any(node, KEY_QUERY_VALUE, CM_REGISTRY_HARDWARE)? {
            Some(key) => key.assigned(function),
            None => Ok(false),
        }
    }
    /// The same, only to count what is there. Someone else's registration is no mark then.
    pub(crate) fn counts(node: u32, function: crate::winusb::Function) -> Result<bool> {
        match Self::open_if_any(node, KEY_QUERY_VALUE, CM_REGISTRY_HARDWARE)? {
            Some(key) => Ok(key.registration(function)? == Some(true)),
            None => Ok(false),
        }
    }
    fn open(node: u32, access: u32, kind: u32) -> Result<Self> {
        Self::open_if_any(node, access, kind)?.ok_or("no device key".into())
    }
    fn open_if_any(node: u32, access: u32, kind: u32) -> Result<Option<Self>> {
        let mut key = null_mut();
        // SAFETY: open only an existing device key, with the requested rights.
        let rc = unsafe {
            CM_Open_DevNode_Key(node, access, 0, RegDisposition_OpenExisting, &mut key, kind)
        };
        if rc == CR_NO_SUCH_REGISTRY_KEY {
            return Ok(None);
        }
        if rc != CR_SUCCESS || key.is_null() {
            return Err(format!("device key unavailable (CM {rc})"));
        }
        Ok(Some(Self(key)))
    }

    pub(crate) fn adapter_guid(node: u32) -> Result<String> {
        let key = Self::open(node, KEY_QUERY_VALUE, CM_REGISTRY_SOFTWARE)?;
        let mut buf = [0u16; 64];
        let mut length = std::mem::size_of_val(&buf) as u32;
        // SAFETY: the length is in bytes and the key is borrowed for this call.
        let rc = unsafe {
            RegGetValueW(
                key.0,
                null(),
                w!("NetCfgInstanceId"),
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if rc != 0 || length != 78 || buf[38] != 0 {
            return Err("no network binding for T1".into());
        }
        String::from_utf16(&buf[..38]).map_err(|_| "invalid network binding".into())
    }
    pub(crate) fn hardware(node: u32, writable: bool) -> Result<Self> {
        Self::open(
            node,
            KEY_QUERY_VALUE | if writable { KEY_SET_VALUE } else { 0 },
            CM_REGISTRY_HARDWARE,
        )
    }
    fn value(&self, name: *const u16) -> Result<Option<u32>> {
        let (mut value, mut len) = (0u32, 4u32);
        // SAFETY: name is a static UTF-16 literal. Only a single DWORD is accepted.
        let rc = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name,
                RRF_RT_REG_DWORD,
                null_mut(),
                (&mut value as *mut u32).cast(),
                &mut len,
            )
        };
        match rc {
            ERROR_FILE_NOT_FOUND => Ok(None),
            ERROR_SUCCESS if len == 4 => Ok(Some(value)),
            _ => Err(format!("cannot inspect USB selection ({rc})")),
        }
    }
    pub(crate) fn selection(&self) -> Result<Selection> {
        let others = self.value(w!("AltConfigurationValue"))?.is_some()
            || self.value(w!("AlternateConfigurationValue"))?.is_some();
        Ok(Selection::of(self.value(SELECTOR)?, others))
    }
    pub(crate) fn clean(&self) -> Result<bool> {
        Ok(self.selection()? == Selection::Default)
    }
    /// The T1 display configuration is USB descriptor index 1, bConfigurationValue 2.
    pub(crate) fn request_full(&self) -> Result<()> {
        if !self.clean()? {
            return Err("existing USB overrides left untouched".into());
        }
        let bytes = 1u32.to_le_bytes();
        // SAFETY: existing T1-specific key, single fixed-name DWORD only.
        let rc = unsafe { RegSetValueExW(self.0, SELECTOR, 0, REG_DWORD, bytes.as_ptr(), 4) };
        if rc != ERROR_SUCCESS {
            return Err(format!("cannot set the USB selection ({rc})"));
        }
        Ok(())
    }
    /// Write what was changed to the disk now, instead of a few seconds later.
    pub(crate) fn flush(&self) -> bool {
        // SAFETY: a held key. Its data stays as it is.
        unsafe { RegFlushKey(self.0) == ERROR_SUCCESS }
    }
    /// Refuse to overwrite any concurrent change. The original state must be absent.
    pub(crate) fn restore(&self) -> Result<()> {
        match self.value(SELECTOR)? {
            Some(1) => {
                // SAFETY: fixed value on the same held device key only.
                let rc = unsafe { RegDeleteValueW(self.0, SELECTOR) };
                if rc != ERROR_SUCCESS {
                    return Err(format!("could not clear the USB selection ({rc})"));
                }
            }
            None => {}
            _ => return Err("USB selection changed by another program".into()),
        }
        if !self.clean()? {
            return Err("USB selection did not restore".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::winusb::FUNCTIONS;
    #[test]
    fn only_the_exact_setting_is_ours() {
        assert_eq!(Selection::of(None, false), Selection::Default);
        assert_eq!(Selection::of(Some(1), false), Selection::Ours);
        for (value, others) in [
            (Some(0), false),
            (Some(2), false),
            (None, true),
            (Some(1), true),
        ] {
            assert_eq!(Selection::of(value, others), Selection::Foreign);
        }
    }
    #[test]
    fn only_the_exact_mark_is_ours() {
        for (n, f) in FUNCTIONS.into_iter().enumerate() {
            let mut data = [0u16; 40];
            let text = crate::pnp::wide(&f.key());
            data[..text.len()].copy_from_slice(&text);
            assert!(is_mark(f, REG_MULTI_SZ, 80, &data));
            assert!(!is_mark(f, REG_SZ, 80, &data));
            assert!(!is_mark(f, REG_MULTI_SZ, 78, &data));
            // The mark of another function, and another program's.
            assert!(!is_mark(FUNCTIONS[(n + 1) % 3], REG_MULTI_SZ, 80, &data));
            data[5] ^= 1;
            assert!(!is_mark(f, REG_MULTI_SZ, 80, &data));
        }
    }
}
