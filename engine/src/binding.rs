//! Selection of the unmodified in-box Microsoft WinUSB class driver.
//! Preparing a driver list has no effect on the installed driver.
pub(crate) mod access;
pub(crate) mod bar;
use crate::pnp::{self, Result, wide};
use crate::{
    device_key::Key,
    winusb::{FUNCTIONS, Function},
};
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Devices::DeviceAndDriverInstallation::*,
    Foundation::{ERROR_NO_MORE_ITEMS, GetLastError},
    System::SystemInformation::GetSystemWindowsDirectoryW,
};

struct Set(HDEVINFO);
impl Drop for Set {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns one successfully created information set.
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
fn checked(result: i32, label: &str) -> Result<()> {
    if result == 0 {
        // SAFETY: read immediately following the failed setup operation.
        return Err(format!("{label} failed, Windows status 0x{:08X}", unsafe {
            GetLastError()
        }));
    }
    Ok(())
}
fn string(s: &[u16]) -> Result<String> {
    let end = s.iter().position(|v| *v == 0).ok_or("missing terminator")?;
    String::from_utf16(&s[..end]).map_err(|_| "invalid package field".into())
}
fn inf_path(filename: &str) -> Result<String> {
    let mut buffer = [0u16; 260];
    // SAFETY: the length is specified in u16 characters.
    let len = unsafe { GetSystemWindowsDirectoryW(buffer.as_mut_ptr(), 260) };
    if len == 0 || len >= 260 {
        return Err("unknown Windows root".into());
    }
    Ok(format!(r"{}\INF\{}", string(&buffer)?, filename))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Inbox {
    WinUsb,
    Ncm,
}
impl Inbox {
    fn package(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::WinUsb => ("winusb.inf", "WINUSB", r"USB\MS_COMP_WINUSB"),
            Self::Ncm => ("usbncm.inf", "UsbNcm_Device", r"USB\MS_COMP_WINNCM"),
        }
    }
}
struct Candidate {
    set: Set,
    info: SP_DEVINFO_DATA,
    selected: SP_DRVINFO_DATA_V2_W,
}
impl Candidate {
    fn matches(
        set: &Set,
        info: *const SP_DEVINFO_DATA,
        drv: &SP_DRVINFO_DATA_V2_W,
        binding: Inbox,
    ) -> Result<bool> {
        let (file, section, hardware) = binding.package();
        if !string(&drv.ProviderName)?.eq_ignore_ascii_case("Microsoft") {
            return Ok(false);
        }
        // This is a fixed struct followed by a variable MULTI_SZ. Use aligned backing.
        let mut store = [0usize; 1024];
        let ptr = store.as_mut_ptr().cast::<SP_DRVINFO_DETAIL_DATA_W>();
        let mut size = 0;
        // SAFETY: the aligned buffer holds the structure and up to 6 KiB of IDs.
        unsafe {
            (*ptr).cbSize = size_of::<SP_DRVINFO_DETAIL_DATA_W>() as u32;
            checked(
                SetupDiGetDriverInfoDetailW(
                    set.0,
                    info,
                    drv,
                    ptr,
                    std::mem::size_of_val(&store) as u32,
                    &mut size,
                ),
                "read driver details",
            )?;
            let off = std::mem::offset_of!(SP_DRVINFO_DETAIL_DATA_W, HardwareID);
            if size as usize <= off || size as usize > std::mem::size_of_val(&store) {
                return Err("invalid driver metadata length".into());
            }
            let ids = std::slice::from_raw_parts(
                store.as_ptr().cast::<u8>().add(off).cast::<u16>(),
                (size as usize - off) / 2,
            );
            Ok(
                string(&(*ptr).InfFileName)?.eq_ignore_ascii_case(&inf_path(file)?)
                    && string(&(*ptr).SectionName)?.eq_ignore_ascii_case(section)
                    && string(ids)?.eq_ignore_ascii_case(hardware),
            )
        }
    }

    fn prepare(id: &str, binding: Inbox) -> Result<Self> {
        let mut params = SP_DEVINSTALL_PARAMS_W {
            cbSize: size_of::<SP_DEVINSTALL_PARAMS_W>() as u32,
            ..Default::default()
        };
        // SAFETY: create an in-memory list independent of the current driver class.
        let raw = unsafe { SetupDiCreateDeviceInfoList(null(), null_mut()) };
        if raw == -1 {
            return Err("device list creation failed".into());
        }
        let set = Set(raw);
        let path = wide(&inf_path(binding.package().0)?);
        if path.len() > params.DriverPath.len() {
            return Err("driver path too long".into());
        }
        // SAFETY: only the install parameters of this private information set
        // are changed, not the underlying device node or its properties.
        unsafe {
            checked(
                SetupDiGetDeviceInstallParamsW(raw, null(), &mut params),
                "driver search options",
            )?;
            params.Flags |= DI_ENUMSINGLEINF;
            // The USBDevice class is hidden from the default class list on
            // this Windows build. This affects discovery only. Keep all
            // installation policy and package signature checks in force.
            params.FlagsEx |= DI_FLAGSEX_ALLOWEXCLUDEDDRVS;
            params.DriverPath.fill(0);
            params.DriverPath[..path.len()].copy_from_slice(&path);
            checked(
                SetupDiSetDeviceInstallParamsW(raw, null(), &params),
                "restrict driver search",
            )?;
            checked(
                SetupDiBuildDriverInfoList(raw, null_mut(), SPDIT_CLASSDRIVER),
                "build class list",
            )?;
        }
        let mut found = None;
        for i in 0..32 {
            let mut item = SP_DRVINFO_DATA_V2_W {
                cbSize: size_of::<SP_DRVINFO_DATA_V2_W>() as u32,
                ..Default::default()
            };
            // SAFETY: using the same class list and a sized output structure.
            if unsafe { SetupDiEnumDriverInfoW(raw, null(), SPDIT_CLASSDRIVER, i, &mut item) } == 0
            {
                // SAFETY: called immediately following a failed enumeration.
                let code = unsafe { GetLastError() };
                if code == ERROR_NO_MORE_ITEMS {
                    break;
                }
                return Err(format!("driver list status {code}"));
            }
            if Self::matches(&set, null(), &item, binding)? && found.replace(item).is_some() {
                return Err("ambiguous device package".into());
            }
        }
        let mut selected = found.ok_or("in-box driver not found in the class list")?;
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        // SAFETY: DIOD_INHERIT_CLASSDRVS copies only this process's driver list.
        unsafe {
            checked(
                SetupDiSetSelectedDriverW(raw, null_mut(), &mut selected),
                "select driver in memory",
            )?;
            checked(
                SetupDiOpenDeviceInfoW(
                    raw,
                    wide(id).as_ptr(),
                    null_mut(),
                    DIOD_INHERIT_CLASSDRVS,
                    &mut info,
                ),
                "open target device",
            )?;
            checked(
                SetupDiGetSelectedDriverW(raw, &info, &mut selected),
                "check class list inheritance",
            )?;
        }
        if !Self::matches(&set, &info, &selected, binding)? {
            return Err("inherited driver changed".into());
        }
        Ok(Self {
            set,
            info,
            selected,
        })
    }
    fn verify(&self, binding: Inbox) -> Result<bool> {
        Self::matches(&self.set, &self.info, &self.selected, binding)
    }
    /// Device Manager equivalent for a single verified child. Windows still
    /// enforces its normal signature checks. Passing NeedReboot prevents
    /// the installer from restarting the machine.
    fn apply(&self, node: u32, driver: Option<Inbox>) -> Result<()> {
        if self.info.DevInst != node || driver.is_some_and(|d| self.verify(d) != Ok(true)) {
            return Err("target instance or driver changed".into());
        }
        let mut reboot = 0;
        let (drv, flags) = if driver.is_some() {
            (&self.selected as *const _, 0)
        } else {
            (null(), DIIDFLAG_INSTALLNULLDRIVER)
        };
        // SAFETY: information element and driver both belong to this set.
        // The null-driver operation leaves a function without a driver. By the
        // documentation it then has problem 28, as before the first link. A
        // real T1 showed problem 0 instead, and kept it.
        checked(
            unsafe { DiInstallDevice(null_mut(), self.set.0, &self.info, drv, flags, &mut reboot) },
            "apply in-box driver",
        )?;
        if reboot != 0 {
            return Err("Windows requested a device restart".into());
        }
        Ok(())
    }
}
/// `strict`: someone else's interface on one of the functions is a reason to stop. For a
/// removal it is not, because that leaves such a function alone.
pub(crate) fn check_packages(strict: bool) -> Result<()> {
    let recorded = pnp::recorded_functions()?;
    if recorded.len() != FUNCTIONS.len() {
        return Err("missing or ambiguous T1 function record".into());
    }
    for (function, (number, id)) in FUNCTIONS.into_iter().zip(recorded) {
        if number != function as u8 {
            return Err("ambiguous function number".into());
        }
        let node = pnp::recorded_node(&id)?;
        if strict {
            Key::marked(node, function)?;
        }
        let _candidate = Candidate::prepare(&id, Inbox::WinUsb)?;
        if function == Function::Control {
            let _original = Candidate::prepare(&id, Inbox::Ncm)?;
        }
    }
    Ok(())
}
/// What Windows has recorded for the T1's three functions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Links {
    /// WinUSB with our mark.
    pub ours: usize,
    /// Our mark without WinUSB.
    pub marks: usize,
    /// WinUSB without our mark. It belongs to someone else.
    pub foreign: usize,
}
impl Links {
    fn add(&mut self, winusb: bool, mark: bool) {
        match (winusb, mark) {
            (true, true) => self.ours += 1,
            (false, true) => self.marks += 1,
            (true, false) => self.foreign += 1,
            (false, false) => (),
        }
    }
    pub fn complete(self) -> bool {
        self.ours == FUNCTIONS.len()
    }
    /// Nothing of ours is there, not even a part.
    pub fn none(self) -> bool {
        self.ours + self.marks == 0
    }
}
/// Reads the saved device records only, so the T1 does not have to switch.
pub fn links() -> Result<Links> {
    let mut links = Links::default();
    for (number, id) in pnp::recorded_functions()? {
        let Some(function) = FUNCTIONS.into_iter().find(|f| *f as u8 == number) else {
            continue;
        };
        let node = pnp::recorded_node(&id)?;
        let service = pnp::service_if_any(node)?;
        links.add(
            service.is_some_and(|s| s.eq_ignore_ascii_case("WinUSB")),
            Key::counts(node, function)?,
        );
    }
    Ok(links)
}
/// True if Windows still has WinUSB recorded for all three T1 functions.
pub fn linked() -> Result<bool> {
    links().map(Links::complete)
}
/// What the last link or removal in this program saw, for a log. Only once, so that a later
/// try that ended early does not get the words of this one.
pub fn take_trace() -> String {
    access::take_trace()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn links(records: &[(bool, bool)]) -> Links {
        let mut links = Links::default();
        for (winusb, mark) in records {
            links.add(*winusb, *mark);
        }
        links
    }
    #[test]
    fn half_of_a_link_is_neither_complete_nor_gone() {
        let (ours, mark, foreign, empty) =
            ((true, true), (false, true), (true, false), (false, false));
        assert!(links(&[ours; 3]).complete() && !links(&[ours; 3]).none());
        for some in [[ours, ours, empty], [mark, empty, empty], [mark; 3]] {
            assert!(!links(&some).complete() && !links(&some).none());
        }
        // Someone else's driver is not ours to remove.
        for nothing in [[empty; 3], [foreign, empty, empty], [foreign; 3]] {
            assert!(!links(&nothing).complete() && links(&nothing).none());
        }
        assert!(links(&[]).none() && !links(&[]).complete());
    }
}
