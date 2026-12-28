//! Scoped access to the T1's functions using the system WinUSB library: three for the
//! sensor, two for the Touch Bar. The parent and the camera are never opened as WinUSB
//! devices.
use crate::{
    hub::Map,
    pnp::{self, Bridge, Result, wide},
};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    time::Duration,
};
use t1_platform::secret::wipe;
use windows_sys::{
    Win32::{
        Devices::Usb::*,
        Foundation::{
            ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, INVALID_HANDLE_VALUE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING},
        System::{
            IO::{CancelIoEx, OVERLAPPED},
            Threading::{CreateEventW, WaitForSingleObject},
        },
    },
    core::GUID,
};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Function {
    /// The touch part of the Touch Bar. Only in full mode, as the display.
    Touch = 2,
    Display = 3,
    Control = 4,
    Data = 5,
    Sep = 7,
}
/// What the sensor needs. The driver package links these.
pub const FUNCTIONS: [Function; 3] = [Function::Control, Function::Data, Function::Sep];
/// What the Touch Bar needs, see `binding::bar`.
pub(crate) const BAR: [Function; 2] = [Function::Display, Function::Touch];
/// The one pipe of the touch part.
const TOUCHES: u8 = 0x83;
/// For a whole picture of the Touch Bar.
const LARGEST_PICTURE: usize = 1 << 20;
impl Function {
    pub fn uuid(self) -> u128 {
        match self {
            Self::Touch => 0x9b0d6e41_2c57_4f1e_8a63_d17c40b852fe,
            Self::Display => 0x6f3a1c52_7d0e_4b8a_9c41_5e2b7f90d6a1,
            Self::Control => 0xc2c3d9a3_4ab3_4f74_bd9c_eb21d3625e5d,
            Self::Data => 0x5658d091_67d7_4e9f_9322_54d30584d098,
            Self::Sep => 0xe27dc965_f151_4170_9fcb_f7b1184f4155,
        }
    }
    pub fn key(self) -> String {
        let s = format!("{:032x}", self.uuid());
        format!(
            "{{{}-{}-{}-{}-{}}}",
            &s[..8],
            &s[8..12],
            &s[12..16],
            &s[16..20],
            &s[20..]
        )
    }
    fn kind(self) -> [u8; 3] {
        match self {
            Self::Touch => [3, 0, 1],
            Self::Display => [16, 0, 0],
            Self::Control => [2, 13, 0],
            Self::Data => [10, 0, 1],
            Self::Sep => [255, 249, 17],
        }
    }
    /// The two bulk pipes, in and out.
    fn pipes(self, alt: u8) -> Option<(u8, u8)> {
        match (self, alt) {
            (Self::Display, 0) => Some((0x85, 2)),
            (Self::Data, 1) => Some((0x86, 4)),
            (Self::Sep, 0) => Some((0x88, 5)),
            _ => None,
        }
    }
}
fn check(rc: i32, subject: &str) -> Result<()> {
    if rc != 0 {
        return Ok(());
    }
    let n = io::Error::last_os_error().raw_os_error().unwrap_or(-1);
    Err(format!("{subject} Windows status {n}"))
}
pub struct Interface {
    raw: WINUSB_INTERFACE_HANDLE,
    file: OwnedHandle,
    function: Function,
    alt: u8,
    /// The largest report of the touch part.
    packet: usize,
    /// The text of the T1 with the address of its network function.
    address: Option<u8>,
}
impl Drop for Interface {
    fn drop(&mut self) {
        // SAFETY: all borrowed I/O requests must be dropped first. Return
        // the data function to its original idle setting before releasing it.
        unsafe {
            if self.function == Function::Data && self.alt == 1 {
                WinUsb_SetCurrentAlternateSetting(self.raw, 0);
            }
            WinUsb_Free(self.raw);
        }
    }
}
impl Interface {
    pub fn open(bridge: &Bridge, function: Function) -> Result<Self> {
        let map = Map::read(bridge)?;
        if map.active != 2 {
            return Err("T1 private functions inactive".into());
        }
        let config = map.configs.iter().find(|c| c.value == map.active);
        let address = config.and_then(|c| c.address());
        let c = bridge
            .children()?
            .into_iter()
            .find(|c| c.number == function as u8)
            .ok_or("missing T1 child")?;
        if !c.service.eq_ignore_ascii_case("WinUSB")
            || c.error != 0
            || pnp::parent(pnp::locate(&c.id)?)? != bridge.node
        {
            return Err("unavailable binding".into());
        }
        let paths = pnp::interfaces(&c.id, &GUID::from_u128(function.uuid()))?;
        if paths.len() != 1 {
            return Err("no unique WinUSB path".into());
        }
        let expected = format!(r"\\?\usb#vid_05ac&pid_8600&mi_{:02x}#", function as u8);
        let path = paths[0].to_ascii_lowercase();
        if !path.starts_with(&expected) || !path.ends_with(&function.key()) {
            return Err("unexpected T1 interface path".into());
        }
        // SAFETY: use only the verified PnP path. An exclusive, overlapped
        // existing device handle cannot create or truncate files.
        let raw = unsafe {
            CreateFileW(
                wide(&paths[0]).as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE || raw.is_null() {
            return Err(format!(
                "open function status {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: CreateFileW returned a new closable handle.
        let file = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut handle = null_mut();
        // SAFETY: file remains open until WinUsb_Free.
        check(
            unsafe { WinUsb_Initialize(raw, &mut handle) },
            "initialize interface",
        )?;
        let mut this = Self {
            raw: handle,
            file,
            function,
            alt: 0,
            packet: 0,
            address,
        };
        if function == Function::Touch {
            this.packet = this.verify_touch()?;
            return Ok(this);
        }
        this.verify_setting(0)?;
        if function == Function::Data {
            this.verify_setting(1)?;
        }
        let mut current = 255;
        // SAFETY: the initialized WinUSB handle is valid for this query.
        check(
            unsafe { WinUsb_GetCurrentAlternateSetting(this.raw, &mut current) },
            "get alternate setting",
        )?;
        if current != 0 {
            return Err("T1 child already in use".into());
        }
        Ok(this)
    }
    fn verify_setting(&self, alt: u8) -> Result<()> {
        let mut desc = USB_INTERFACE_DESCRIPTOR::default();
        // SAFETY: this copies one fixed-size interface descriptor.
        check(
            unsafe { WinUsb_QueryInterfaceSettings(self.raw, alt, &mut desc) },
            "interface descriptor",
        )?;
        let pair = self.function.pipes(alt);
        if desc.bInterfaceNumber != self.function as u8
            || desc.bAlternateSetting != alt
            || [
                desc.bInterfaceClass,
                desc.bInterfaceSubClass,
                desc.bInterfaceProtocol,
            ] != self.function.kind()
            || desc.bNumEndpoints != if pair.is_some() { 2 } else { 0 }
        {
            return Err("unexpected T1 child layout".into());
        }
        if let Some((rx, tx)) = pair {
            let mut ids = [0; 2];
            for (i, id) in ids.iter_mut().enumerate() {
                let mut pipe = WINUSB_PIPE_INFORMATION::default();
                // SAFETY: i is less than the verified endpoint count.
                check(
                    unsafe { WinUsb_QueryPipe(self.raw, alt, i as u8, &mut pipe) },
                    "pipe descriptor",
                )?;
                if pipe.PipeType != UsbdPipeTypeBulk || pipe.MaximumPacketSize != 512 {
                    return Err("unexpected T1 bulk pipe".into());
                }
                *id = pipe.PipeId;
            }
            if ids != [rx, tx] && ids != [tx, rx] {
                return Err("unexpected pipe addresses".into());
            }
        }
        Ok(())
    }
    /// One interrupt pipe to the computer, and nothing else.
    fn verify_touch(&self) -> Result<usize> {
        let mut desc = USB_INTERFACE_DESCRIPTOR::default();
        let mut pipe = WINUSB_PIPE_INFORMATION::default();
        // SAFETY: two queries that copy fixed-size structures.
        unsafe {
            check(
                WinUsb_QueryInterfaceSettings(self.raw, 0, &mut desc),
                "interface descriptor",
            )?;
            check(
                WinUsb_QueryPipe(self.raw, 0, 0, &mut pipe),
                "pipe descriptor",
            )?;
        }
        let kind = [
            desc.bInterfaceClass,
            desc.bInterfaceSubClass,
            desc.bInterfaceProtocol,
        ];
        let size = usize::from(pipe.MaximumPacketSize);
        if desc.bInterfaceNumber != self.function as u8
            || kind != self.function.kind()
            || desc.bNumEndpoints != 1
            || pipe.PipeType != UsbdPipeTypeInterrupt
            || pipe.PipeId != TOUCHES
            || !(40..=1024).contains(&size)
        {
            return Err("unexpected touch layout".into());
        }
        Ok(size)
    }
    pub(crate) fn packet(&self) -> usize {
        self.packet
    }
    /// Only to be told when Windows wants the device back.
    pub(crate) fn handle(&self) -> *mut std::ffi::c_void {
        self.file.as_raw_handle()
    }
    /// Start the pipes afresh, as other computers do before the first message. A pipe that
    /// stopped after an error does nothing until then.
    pub(crate) fn reset_pipes(&self) -> Result<()> {
        let pipes = match (self.function, self.function.pipes(self.alt)) {
            (Function::Touch, _) => vec![TOUCHES],
            (_, Some((rx, tx))) => vec![tx, rx],
            _ => return Err("no pipes".into()),
        };
        for ep in pipes {
            // SAFETY: a verified pipe of this open interface.
            check(unsafe { WinUsb_ResetPipe(self.raw, ep) }, "reset pipe")?;
        }
        Ok(())
    }
    /// Read what is left from before, until nothing comes for that long. Returns how much
    /// that was.
    pub(crate) fn drain(&self, capacity: usize, quiet: Duration) -> usize {
        for n in 0..16 {
            let Ok(mut read) = self.read(capacity) else {
                return n;
            };
            if !matches!(read.wait(quiet), Ok(Some(_))) {
                return n;
            }
        }
        16
    }
    pub fn start_data(&mut self) -> Result<()> {
        if self.function != Function::Data || self.alt != 0 {
            return Err("wrong setting target".into());
        }
        // SAFETY: only the T1 NCM bulk data child, after verification.
        check(
            unsafe { WinUsb_SetCurrentAlternateSetting(self.raw, 1) },
            "enable NCM data",
        )?;
        self.alt = 1;
        let zlp = 1u8;
        // SAFETY: a one-byte boolean policy on the NCM bulk out pipe.
        check(
            unsafe {
                WinUsb_SetPipePolicy(
                    self.raw,
                    4,
                    SHORT_PACKET_TERMINATE,
                    1,
                    (&zlp as *const u8).cast(),
                )
            },
            "NCM packet termination",
        )?;
        Ok(())
    }

    /// Back to the idle setting. The T1 takes that as the end of the network link.
    pub(crate) fn stop_data(&mut self) -> Result<()> {
        if self.function != Function::Data || self.alt != 1 {
            return Err("wrong setting target".into());
        }
        // SAFETY: only the T1 NCM data child, and no request is open on it any more.
        check(
            unsafe { WinUsb_SetCurrentAlternateSetting(self.raw, 0) },
            "disable NCM data",
        )?;
        self.alt = 0;
        Ok(())
    }

    /// The allowlist contains only NCM class operations on interface 4.
    pub(crate) fn control(&self, request: u8, value: u16, data: &mut [u8]) -> Result<()> {
        if self.function != Function::Control
            || !matches!(
                (request, value, data.len()),
                (0x80, 0, 28)
                    | (0x81, 0, 6)
                    | (0x84, 0, 0)
                    | (0x86, 0, 4)
                    | (0x8a, 0, 0)
                    | (0x43, 14, 0)
            )
        {
            return Err("invalid NCM operation".into());
        }
        let packet = WINUSB_SETUP_PACKET {
            RequestType: if matches!(request, 0x80 | 0x81) {
                0xa1
            } else {
                0x21
            },
            Request: request,
            Value: value,
            Index: 4,
            Length: data.len() as u16,
        };
        let ptr = if data.is_empty() {
            null_mut()
        } else {
            data.as_mut_ptr()
        };
        let mut n = 0;
        // SAFETY: fixed interface request, synchronous transfer of exactly the supplied buffer.
        check(
            unsafe {
                WinUsb_ControlTransfer(self.raw, packet, ptr, data.len() as u32, &mut n, null())
            },
            "NCM control",
        )?;
        if n != data.len() as u32 {
            return Err("short NCM control response".into());
        }
        Ok(())
    }
    pub(crate) fn ethernet_address(&self) -> Result<[u8; 6]> {
        let mut mac = [0u8; 6];
        if self.control(0x81, 0, &mut mac).is_ok() && usable(mac) {
            return Ok(mac);
        }
        if self.function != Function::Control {
            return Err("wrong address source".into());
        }
        let text = self.address.ok_or("no Ethernet address")?;
        let mut buf = [0u8; 26];
        let mut n = 0;
        // SAFETY: the text that the Ethernet descriptor names, into a buffer of this size.
        check(
            unsafe { WinUsb_GetDescriptor(self.raw, 3, text, 0x409, buf.as_mut_ptr(), 26, &mut n) },
            "Ethernet address",
        )?;
        if n != 26 || buf[0..2] != [26, 3] {
            return Err("bad Ethernet address descriptor".into());
        }
        for (pair, octet) in buf[2..].as_chunks::<4>().0.iter().zip(mac.iter_mut()) {
            if pair[1] != 0 || pair[3] != 0 {
                return Err("invalid Ethernet address".into());
            }
            let decode = |c: u8| {
                (c as char)
                    .to_digit(16)
                    .map(|d| d as u8)
                    .ok_or("invalid hex digit")
            };
            *octet = decode(pair[0])? * 16 + decode(pair[2])?;
        }
        if !usable(mac) {
            return Err("invalid Ethernet address".into());
        }
        Ok(mac)
    }
    pub(crate) fn write(&self, data: &[u8], timeout: u32) -> io::Result<()> {
        let (_, ep) = self
            .function
            .pipes(self.alt)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let most = match self.function {
            Function::Display => LARGEST_PICTURE,
            _ => 65535,
        };
        if data.is_empty()
            || data.len() > most
            || !(1..=60000).contains(&timeout)
            || (self.function == Function::Sep && data.len() != 0x4400)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut n = 0;
        // SAFETY: policy value is a DWORD. The write borrows its buffer until completion.
        unsafe {
            if WinUsb_SetPipePolicy(
                self.raw,
                ep,
                PIPE_TRANSFER_TIMEOUT,
                4,
                (&timeout as *const u32).cast(),
            ) == 0
                || WinUsb_WritePipe(
                    self.raw,
                    ep,
                    data.as_ptr(),
                    data.len() as u32,
                    &mut n,
                    null(),
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        if n != data.len() as u32 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
    pub(crate) fn read(&self, capacity: usize) -> io::Result<Pending<'_>> {
        let ep = match self.function {
            Function::Touch => TOUCHES,
            f => f.pipes(self.alt).ok_or(io::ErrorKind::InvalidInput)?.0,
        };
        if !(1..=65536).contains(&capacity)
            || (self.function == Function::Sep && capacity != 0x4400)
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: manual-reset event owned by one transfer.
        let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful CreateEventW created a new owned handle.
        let event = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut pending = Pending {
            iface: self,
            event,
            ov: Box::new(OVERLAPPED {
                hEvent: handle,
                ..Default::default()
            }),
            data: vec![0u8; capacity],
            submitted: false,
        };
        // SAFETY: both allocations stay fixed until completion or drained cancellation.
        let rc = unsafe {
            WinUsb_ReadPipe(
                self.raw,
                ep,
                pending.data.as_mut_ptr(),
                capacity as u32,
                null_mut(),
                &*pending.ov,
            )
        };
        // SAFETY: immediate error status after the transfer submission.
        if rc == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
            return Err(io::Error::last_os_error());
        }
        pending.submitted = true;
        Ok(pending)
    }
}
fn usable(mac: [u8; 6]) -> bool {
    mac[0] & 1 == 0 && mac != [0; 6] && mac != [0xac, 0xde, 0x48, 0x33, 0x44, 0x55]
}
pub(crate) struct Pending<'a> {
    iface: &'a Interface,
    event: OwnedHandle,
    ov: Box<OVERLAPPED>,
    data: Vec<u8>,
    submitted: bool,
}
impl Pending<'_> {
    pub(crate) fn wait(&mut self, wait: Duration) -> io::Result<Option<Vec<u8>>> {
        if !self.submitted {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: event is valid while the transfer is pending.
        match unsafe {
            WaitForSingleObject(
                self.event.as_raw_handle(),
                wait.as_millis().min(60000) as u32,
            )
        } {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => (),
            _ => return Err(io::Error::last_os_error()),
        }
        let mut n = 0;
        // SAFETY: this is the same overlapped request and the event is signalled.
        if unsafe { WinUsb_GetOverlappedResult(self.iface.raw, &*self.ov, &mut n, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.submitted = false;
        if n as usize > self.data.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.data.truncate(n as usize);
        Ok(Some(std::mem::take(&mut self.data)))
    }
}
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if self.submitted {
            let mut n = 0;
            // SAFETY: request remains alive through cancellation and completion.
            // Never abort unrelated endpoints or close an active transfer's handle.
            unsafe {
                CancelIoEx(self.iface.file.as_raw_handle(), &*self.ov);
                WinUsb_GetOverlappedResult(self.iface.raw, &*self.ov, &mut n, 1);
            }
        }
        wipe(&mut self.data);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// The driver package must link the same functions to the same IDs.
    #[test]
    fn the_driver_package_names_exactly_these_functions() {
        let inf = include_str!("../../driver/T1WinBridge.inf").replace("\r\n", "\n");
        let lines: Vec<&str> = inf
            .lines()
            .map(|l| l.split(';').next().unwrap_or("").trim())
            .collect();
        let models: Vec<&str> = lines
            .iter()
            .filter(|l| l.contains("USB\\"))
            .copied()
            .collect();
        assert_eq!(models.len(), FUNCTIONS.len());
        assert_eq!(inf.matches("DeviceInterfaceGUIDs").count(), FUNCTIONS.len());
        for (f, model) in FUNCTIONS.into_iter().zip(models) {
            let (_, target) = model.split_once('=').unwrap();
            let (section, id) = target.split_once(',').unwrap();
            let section = section.trim();
            let expected = format!("USB\\VID_05AC&PID_8600&MI_{:02}", f as u8);
            assert_eq!(id.trim(), expected);
            let body = |name: String| {
                let start = lines.iter().position(|l| *l == name).expect("section") + 1;
                let len = lines[start..]
                    .iter()
                    .take_while(|l| !l.starts_with('['))
                    .count();
                lines[start..start + len].join("\n")
            };
            let value = format!("HKR,,DeviceInterfaceGUIDs,0x10000,\"{}\"", f.key());
            assert_eq!(body(format!("[{section}.Interface]")).trim(), value);
            for (part, needs) in [("", ""), (".HW", ".HW"), (".Services", ".Services")] {
                let text = body(format!("[{section}.NT{part}]"));
                assert!(text.contains("Include = winusb.inf"));
                assert!(
                    text.lines()
                        .any(|l| l == format!("Needs   = WINUSB.NT{needs}"))
                );
            }
            let add = format!("AddReg  = Private, {section}.Interface");
            assert!(body(format!("[{section}.NT.HW]")).contains(&add));
        }
        assert!(inf.contains("HKR,,Security,,\"D:P(A;;GA;;;SY)(A;;GA;;;BA)\""));
    }
    #[test]
    fn only_these_functions_have_guids() {
        let mut keys = std::collections::BTreeSet::new();
        for f in FUNCTIONS.into_iter().chain(BAR) {
            assert_eq!(f.key().len(), 38);
            assert!(keys.insert(f.key()));
            // The camera, and the light sensor.
            assert!(![0, 1, 6].contains(&(f as u8)));
        }
        // The package would match the last two in Boot Camp mode as well.
        for f in FUNCTIONS {
            assert!(!BAR.contains(&f));
        }
        assert_eq!(Function::Touch.pipes(0), None);
        assert_eq!(Function::Display.pipes(0), Some((0x85, 2)));
        assert_eq!(Function::Data.pipes(0), None);
        assert_eq!(Function::Sep.pipes(0), Some((0x88, 5)));
        assert_eq!(Function::Control.pipes(1), None);
    }
}
