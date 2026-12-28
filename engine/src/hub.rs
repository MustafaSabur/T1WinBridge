//! Only descriptor and connection-information IOCTLs are permitted here.
use crate::{
    descriptor::{self, Configuration},
    pnp::{Bridge, Result, wide},
};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Devices::Usb::{
        IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
    },
    Foundation::INVALID_HANDLE_VALUE,
    Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
    System::IO::DeviceIoControl,
};

pub struct Map {
    pub active: u8,
    pub configs: Vec<Configuration>,
}
struct Hub(OwnedHandle, u32);
impl Hub {
    fn open(t1: &Bridge) -> Result<Self> {
        // SAFETY: zero desired access; no file creation or data endpoints.
        let handle = unsafe {
            CreateFileW(
                wide(&t1.hub).as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            return Err(format!("hub open: {}", io::Error::last_os_error()));
        }
        // SAFETY: successful CreateFileW transfers ownership of a closable handle.
        Ok(Self(
            unsafe { OwnedHandle::from_raw_handle(handle) },
            t1.port,
        ))
    }
    fn request(&self, desc: Option<(u8, u16)>) -> Result<Vec<u8>> {
        let size = desc.map_or(4096, |(_, n)| 12 + usize::from(n));
        let mut input = vec![0u8; size];
        input[..4].copy_from_slice(&self.1.to_le_bytes());
        let code = if let Some((index, len)) = desc {
            // USB_DESCRIPTOR_REQUEST for a standard GET_DESCRIPTOR, type CONFIGURATION.
            input[4..8].copy_from_slice(&[0x80, 6, index, 2]);
            input[10..12].copy_from_slice(&len.to_le_bytes());
            IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION
        } else {
            IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX
        };
        let mut reply = vec![0u8; size];
        let mut actual = 0;
        // SAFETY: synchronous, separately owned buffers of size bytes.
        let ok = unsafe {
            DeviceIoControl(
                self.0.as_raw_handle(),
                code,
                input.as_ptr().cast(),
                size as u32,
                reply.as_mut_ptr().cast(),
                size as u32,
                &mut actual,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!("USB query: {}", io::Error::last_os_error()));
        }
        if actual as usize > size || actual < 4 || reply[..4] != input[..4] {
            return Err("wrong USB port in response".into());
        }
        reply.truncate(actual as usize);
        Ok(reply)
    }
    fn identity(&self) -> Result<(u8, u8)> {
        let i = self.request(None)?;
        if i.len() < 35
            || i[4..6] != [18, 1]
            || i[12..16] != [0xac, 5, 0, 0x86]
            || i[31..35] != [1, 0, 0, 0]
        {
            return Err("T1 identity or connection state changed".into());
        }
        if i[21] != 3 || !(1..=3).contains(&i[22]) {
            return Err(format!(
                "expected 3 configurations and active mode 1-3, found {} and {}",
                i[21], i[22]
            ));
        }
        Ok((i[21], i[22]))
    }
    fn config(&self, index: u8) -> Result<Configuration> {
        let header = self.request(Some((index, 9)))?;
        if header.len() != 21 || header[12..14] != [9, 2] {
            return Err("short or invalid configuration header".into());
        }
        let n = u16::from_le_bytes([header[14], header[15]]);
        if !(9..=16384).contains(&n) {
            return Err("configuration out of bounds".into());
        }
        let packet = self.request(Some((index, n)))?;
        if packet.len() != 12 + n as usize || packet[12..21] != header[12..21] {
            return Err("configuration changed while reading".into());
        }
        Ok(Configuration::parse(index, &packet[12..])?)
    }
}
impl Map {
    pub fn read(t1: &Bridge) -> Result<Self> {
        Self::inspect(t1, |_, _| {})
    }
    /// Diagnostics can describe an unfamiliar layout without accepting it for use.
    pub(crate) fn inspect(
        t1: &Bridge,
        describe: impl FnOnce(u8, &[Configuration]),
    ) -> Result<Self> {
        let hub = Hub::open(t1)?;
        let (count, active) = hub.identity()?;
        let configs = (0..count)
            .map(|n| hub.config(n))
            .collect::<Result<Vec<_>>>()?;
        describe(active, &configs);
        let expected = descriptor::select(&configs)?;
        if expected.index != 1
            || expected.value != 2
            || !configs.iter().any(|c| c.value == active)
            || hub.identity()? != (count, active)
        {
            return Err("unsupported or changing configuration layout".into());
        }
        Ok(Self { active, configs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// `cargo test -- --ignored` on a Mac with a T1. It only reads the USB description.
    #[test]
    #[ignore = "needs a T1"]
    fn a_real_t1_says_where_its_address_is() {
        let map = Map::read(&Bridge::find().unwrap()).unwrap();
        let full = map.configs.iter().find(|c| c.value == 2).unwrap();
        println!("mode {}, text {:?}", map.active, full.address());
        assert!(full.address().is_some());
    }
}
