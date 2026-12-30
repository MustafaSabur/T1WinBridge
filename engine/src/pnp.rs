//! Windows device discovery. Instance paths never leave the process.
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Properties::*, Usb::GUID_DEVINTERFACE_USB_HUB},
        Foundation::DEVPROPKEY,
        System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
    },
    core::{GUID, w},
};

pub type Result<T> = std::result::Result<T, String>;
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn cm(label: &str, status: u32) -> Result<()> {
    if status == CR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{label} CM status {status}"))
    }
}
fn checked_multi(n: u32) -> Result<Vec<u16>> {
    if n == 0 || n > 1_048_576 {
        return Err("unexpected device list size".into());
    }
    Ok(vec![0; n as usize])
}
fn strings(list: &[u16]) -> Result<Vec<String>> {
    list.split(|u| *u == 0)
        .take_while(|s| !s.is_empty())
        .map(|s| String::from_utf16(s).map_err(|_| "invalid device string".into()))
        .collect()
}
fn bios(name: &str) -> Result<String> {
    let mut buffer = [0u16; 128];
    let mut length = std::mem::size_of_val(&buffer) as u32;
    // SAFETY: buffer size is supplied in bytes. Both strings are terminated.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("HARDWARE\\DESCRIPTION\\System\\BIOS"),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if status != 0 {
        return Err(format!("cannot identify system: Windows error {status}"));
    }
    strings(&buffer)?
        .into_iter()
        .next()
        .ok_or("missing system model".into())
}
/// The model as the Mac itself reports it, such as `MacBookPro13,3`.
pub fn model() -> Result<String> {
    bios("SystemProductName")
}
#[derive(Debug, PartialEq, Eq)]
pub enum T1Model {
    Tested,
    Experimental(String),
}

fn classify(manufacturer: &str, model: String) -> Result<T1Model> {
    match (manufacturer, model.as_str()) {
        ("Apple Inc.", "MacBookPro13,3") => Ok(T1Model::Tested),
        ("Apple Inc.", "MacBookPro13,2" | "MacBookPro14,2" | "MacBookPro14,3") => {
            Ok(T1Model::Experimental(model))
        }
        _ => Err(format!(
            "This program needs a 2016 or 2017 MacBook Pro with a Touch Bar and an Apple T1 chip. \
             This computer ({model}) is not supported."
        )),
    }
}
pub fn require_model() -> Result<T1Model> {
    classify(&bios("SystemManufacturer")?, model()?)
}
pub fn devices() -> Result<Vec<String>> {
    device_list(CM_GETIDLIST_FILTER_PRESENT | CM_GETIDLIST_FILTER_ENUMERATOR)
}
pub fn recorded_functions() -> Result<Vec<(u8, String)>> {
    require_model()?;
    let mut list = Vec::new();
    for id in device_list(CM_GETIDLIST_FILTER_ENUMERATOR)? {
        if let Some(number @ (4 | 5 | 7)) = interface_number(&id.to_ascii_uppercase()) {
            list.push((number, id));
        }
    }
    list.sort();
    Ok(list)
}
fn device_list(flags: u32) -> Result<Vec<String>> {
    let mut length = 0;
    // SAFETY: CM owns neither pointer after each synchronous call.
    unsafe {
        cm(
            "USB list length",
            CM_Get_Device_ID_List_SizeW(&mut length, w!("USB"), flags),
        )?;
        let mut ids = checked_multi(length)?;
        cm(
            "USB list",
            CM_Get_Device_ID_ListW(w!("USB"), ids.as_mut_ptr(), length, flags),
        )?;
        strings(&ids)
    }
}
pub fn locate(id: &str) -> Result<u32> {
    locate_with_flags(id, 0)
}
pub(crate) fn recorded_node(id: &str) -> Result<u32> {
    locate_with_flags(id, CM_LOCATE_DEVNODE_PHANTOM)
}
fn locate_with_flags(id: &str, flags: u32) -> Result<u32> {
    let mut node = 0;
    // SAFETY: valid output pointer and a temporary UTF-16 instance ID.
    cm("device lookup", unsafe {
        CM_Locate_DevNodeW(&mut node, wide(id).as_ptr(), flags)
    })?;
    Ok(node)
}
pub fn parent(node: u32) -> Result<u32> {
    let mut p = 0;
    // SAFETY: valid node number and output pointer.
    cm("parent", unsafe { CM_Get_Parent(&mut p, node, 0) })?;
    Ok(p)
}
fn node_id(node: u32) -> Result<String> {
    let mut id = [0u16; 512];
    // SAFETY: length counts UTF-16 code units.
    cm("parent ID", unsafe {
        CM_Get_Device_IDW(node, id.as_mut_ptr(), id.len() as u32, 0)
    })?;
    strings(&id)?
        .into_iter()
        .next()
        .ok_or("missing parent ID".into())
}
pub fn interfaces(id: &str, guid: &GUID) -> Result<Vec<String>> {
    let id = wide(id);
    let mut length = 0;
    // SAFETY: length counts UTF-16 code units, with the same filter on both calls.
    unsafe {
        cm(
            "interface list length",
            CM_Get_Device_Interface_List_SizeW(&mut length, guid, id.as_ptr(), 0),
        )?;
        let mut list = checked_multi(length)?;
        cm(
            "interface list",
            CM_Get_Device_Interface_ListW(guid, id.as_ptr(), list.as_mut_ptr(), length, 0),
        )?;
        strings(&list)
    }
}
fn prop(node: u32, key: &DEVPROPKEY, required: u32) -> Result<Vec<u8>> {
    prop_if_any(node, key, required)?.ok_or("no such device property".into())
}
/// `None` only if Windows says that the device has no such property.
fn prop_if_any(node: u32, key: &DEVPROPKEY, required: u32) -> Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; 1024];
    let mut kind = 0;
    let mut bytes = buf.len() as u32;
    // SAFETY: buffer length is in bytes and the call cannot retain the pointers.
    let status =
        unsafe { CM_Get_DevNode_PropertyW(node, key, &mut kind, buf.as_mut_ptr(), &mut bytes, 0) };
    if status == CR_NO_SUCH_VALUE {
        return Ok(None);
    }
    cm("device property", status)?;
    if kind != required || bytes as usize > buf.len() {
        return Err("unexpected device property type or size".into());
    }
    buf.truncate(bytes as usize);
    Ok(Some(buf))
}
pub fn service(node: u32) -> Result<String> {
    service_if_any(node)?.ok_or("no driver service".into())
}
/// `None` if the device has no driver service. A failed read is an error, never "none".
pub(crate) fn service_if_any(node: u32) -> Result<Option<String>> {
    prop_if_any(node, &DEVPKEY_Device_Service, DEVPROP_TYPE_STRING)?
        .map(|val| service_name(&val))
        .transpose()
}
/// Whether Windows chose a driver package for it, also one without a service.
pub(crate) fn has_driver(node: u32) -> Result<bool> {
    let inf = prop_if_any(node, &DEVPKEY_Device_DriverInfPath, DEVPROP_TYPE_STRING)?;
    Ok(inf.is_some())
}
/// Drivers below the main one that are set for this one device.
pub(crate) fn lower_filters(node: u32) -> Result<Vec<String>> {
    let list = prop_if_any(node, &DEVPKEY_Device_LowerFilters, DEVPROP_TYPE_STRING_LIST)?;
    let units = |b: Vec<u8>| -> Vec<u16> {
        let pairs = b.as_chunks::<2>().0.iter();
        pairs.copied().map(u16::from_le_bytes).collect()
    };
    list.map_or(Ok(Vec::new()), |b| strings(&units(b)))
}
/// Only for this one device. Its driver package sets them again when it is installed.
pub(crate) fn drop_lower_filters(node: u32) -> Result<()> {
    // SAFETY: no data means that the value is deleted.
    cm("lower filters", unsafe {
        CM_Set_DevNode_Registry_PropertyW(node, CM_DRP_LOWERFILTERS, null(), 0, 0)
    })
}
/// At the next start of the device Windows looks for its best driver again. This is what it
/// notes itself when a device has changed.
pub(crate) fn reinstall_later(node: u32) -> Result<()> {
    let (mut flags, mut size) = (0u32, 4u32);
    // SAFETY: a four-byte output for a DWORD, and the same as input.
    unsafe {
        let rc = CM_Get_DevNode_Registry_PropertyW(
            node,
            CM_DRP_CONFIGFLAGS,
            null_mut(),
            (&raw mut flags).cast(),
            &mut size,
            0,
        );
        if rc != CR_NO_SUCH_VALUE {
            cm("device flags", rc)?;
        }
        flags |= CONFIGFLAG_REINSTALL;
        cm(
            "device flags",
            CM_Set_DevNode_Registry_PropertyW(
                node,
                CM_DRP_CONFIGFLAGS,
                (&raw const flags).cast(),
                4,
                0,
            ),
        )
    }
}
fn service_name(val: &[u8]) -> Result<String> {
    let (units, trailing) = val.as_chunks::<2>();
    if !trailing.is_empty() || units.last() != Some(&[0, 0]) {
        return Err("invalid device service string".into());
    }
    let v: Vec<_> = units.iter().copied().map(u16::from_le_bytes).collect();
    strings(&v)?
        .into_iter()
        .next()
        .ok_or("no driver service".into())
}
/// True if Windows wants a restart before this device can change again.
/// A missing or malformed answer is an error, never "no".
pub fn restart_pending(node: u32) -> Result<bool> {
    match prop(node, &DEVPKEY_Device_IsRebootRequired, DEVPROP_TYPE_BOOLEAN)?.as_slice() {
        [DEVPROP_FALSE] => Ok(false),
        [DEVPROP_TRUE] => Ok(true),
        _ => Err("unreadable restart flag".into()),
    }
}
pub fn problem(node: u32) -> Result<u32> {
    status(node).map(|(_, problem)| problem)
}
/// Whether the device has started, and its problem code. A device without a driver can
/// have problem 0 too, so 0 alone does not mean that it works.
pub(crate) fn status(node: u32) -> Result<(bool, u32)> {
    let (mut flags, mut err) = (0, 0);
    // SAFETY: the two output arguments point at separate writable u32s.
    cm("device status", unsafe {
        CM_Get_DevNode_Status(&mut flags, &mut err, node, 0)
    })?;
    Ok((flags & DN_STARTED != 0, err))
}

pub struct Bridge {
    pub id: String,
    pub node: u32,
    pub(crate) hub: String,
    pub(crate) port: u32,
}
pub struct Child {
    pub number: u8,
    pub id: String,
    pub service: String,
    pub error: u32,
}
fn interface_number(instance: &str) -> Option<u8> {
    let s = instance
        .split('\\')
        .nth(1)?
        .strip_prefix("VID_05AC&PID_8600&MI_")?;
    if s.len() != 2 {
        return None;
    }
    u8::from_str_radix(s, 16).ok()
}
impl Bridge {
    pub fn find() -> Result<Self> {
        require_model()?;
        let ids = devices()?;
        let mut matches = ids.into_iter().filter(|s| {
            s.to_ascii_uppercase()
                .starts_with("USB\\VID_05AC&PID_8600\\")
        });
        let id = matches.next().ok_or("T1 composite not present")?;
        if matches.next().is_some() {
            return Err("ambiguous T1 composite".into());
        }
        let node = locate(&id)?;
        if !service(node)?.eq_ignore_ascii_case("usbccgp") || problem(node)? != 0 {
            return Err("composite parent is not using healthy Windows USBCCGP".into());
        }
        let parent = node_id(parent(node)?)?;
        if !parent.to_ascii_uppercase().starts_with("USB\\ROOT_HUB") {
            return Err("unexpected T1 parent".into());
        }
        let mut hubs = interfaces(&parent, &GUID_DEVINTERFACE_USB_HUB)?;
        if hubs.len() != 1 {
            return Err("expected one T1 parent hub".into());
        }
        let hub = hubs.remove(0);
        let port = u32::from_le_bytes(
            prop(node, &DEVPKEY_Device_Address, DEVPROP_TYPE_UINT32)?
                .try_into()
                .map_err(|_| "port has wrong size")?,
        );
        if !(1..=255).contains(&port) {
            return Err("invalid assigned port".into());
        }
        Ok(Self {
            id,
            node,
            hub,
            port,
        })
    }
    pub fn children(&self) -> Result<Vec<Child>> {
        let mut children = Vec::new();
        for id in devices()? {
            if let Some(number) = interface_number(&id.to_ascii_uppercase()) {
                let n = locate(&id)?;
                if parent(n)? != self.node {
                    return Err("T1 child has wrong parent".into());
                }
                let service = service(n).unwrap_or_else(|_| "unbound".into());
                children.push(Child {
                    number,
                    service,
                    id,
                    error: problem(n)?,
                });
            }
        }
        children.sort_by_key(|c| c.number);
        if children.windows(2).any(|p| p[0].number == p[1].number) {
            return Err("duplicated interface".into());
        }
        Ok(children)
    }
}
pub(crate) const BOOT_DRIVERS: [(u8, &str); 3] = [(0, "usbvideo"), (2, "hidusb"), (3, "hidusb")];

pub(crate) enum BootProblem {
    MissingOrWrong(u8),
    Extra,
}

/// The camera has the same function in both modes and we never bind it.
/// It can be disabled by the user (Code 22), but it must still be present
/// with its UVC driver.
pub(crate) fn boot_problem(children: &[Child]) -> Option<BootProblem> {
    for (number, service) in BOOT_DRIVERS {
        if !children.iter().any(|c| {
            c.number == number
                && c.service.eq_ignore_ascii_case(service)
                && (c.error == 0 || (number == 0 && c.error == CM_PROB_DISABLED))
        }) {
            return Some(BootProblem::MissingOrWrong(number));
        }
    }
    (children.len() != BOOT_DRIVERS.len()).then_some(BootProblem::Extra)
}

pub fn boot_children_ok(children: &[Child]) -> bool {
    boot_problem(children).is_none()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_apple_t1_models_can_proceed() {
        let apple = |model: &str| classify("Apple Inc.", model.into());
        assert_eq!(apple("MacBookPro13,3"), Ok(T1Model::Tested));
        for id in ["MacBookPro13,2", "MacBookPro14,2", "MacBookPro14,3"] {
            assert_eq!(apple(id), Ok(T1Model::Experimental(id.into())));
        }
        for id in [
            "MacBookPro13,1",
            "MacBookPro14,1",
            "MacBookPro15,1",
            "MacBookPro14,30",
            "",
        ] {
            assert!(apple(id).is_err());
        }
        assert!(classify("Other", "MacBookPro13,3".into()).is_err());
        assert!(classify("Other", "MacBookPro14,3".into()).is_err());
    }

    #[test]
    fn a_service_name_is_read_exactly() {
        let bytes = |s: &str| -> Vec<u8> { wide(s).iter().flat_map(|u| u.to_le_bytes()).collect() };
        assert_eq!(service_name(&bytes("WinUSB")).unwrap(), "WinUSB");
        assert!(service_name(&bytes("")).is_err());
        assert!(service_name(&bytes("WinUSB")[..12]).is_err());
        assert!(service_name(&[0]).is_err() && service_name(&[]).is_err());
    }
    #[test]
    fn matches_only_the_right_apple_function() {
        assert_eq!(
            interface_number("USB\\VID_05AC&PID_8600&MI_07\\TEST"),
            Some(7)
        );
        assert_eq!(interface_number("USB\\VID_05AC&PID_8600\\TEST"), None);
        assert_eq!(
            interface_number("USB\\VID_05AC&PID_8600&MI_070\\TEST"),
            None
        );
        assert_eq!(interface_number("USB\\VID_05AC&PID_8302&MI_07\\TEST"), None);
    }
}
