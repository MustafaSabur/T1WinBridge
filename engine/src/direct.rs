//! Device-local WinUSB path for systems on which UsbNcm cannot operate
//! the separate T1 control/data children. Does not enroll or match fingers.
use crate::{
    factory::FactoryData,
    link::{EthernetLink, Stream},
    ncm::{self, Limits},
    pnp::Bridge,
    sensor::RequestIds,
    winusb::{Function, Interface, Pending},
};
use std::{
    cell::Cell,
    io,
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};
use t1_bridge::{
    control::{SessionBiometricTransport, read_module_serial},
    session::BridgeXpcSession,
};
use t1_platform::secret::wipe;
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Phase {
    NotStarted = 0,
    OpenSep,
    OpenControl,
    OpenData,
    ReadParameters,
    CheckLimits,
    ReadAddress,
    EnableData,
    StartReceive,
    Connect,
    Hello,
    Client,
    Module,
    Calibration,
    Confirmed,
    SepHandshake,
    Ready,
}
pub const BOUND: u32 = 1 << 19;
pub const RETAINED: u32 = 1 << 18;
pub const UNDONE: u32 = 1 << 17;
pub const PARTIAL: u32 = 1 << 16;
#[derive(Default)]
struct Activity {
    sent: Cell<bool>,
    received: Cell<bool>,
    parsed: Cell<bool>,
    malformed: Cell<bool>,
    read_error: Cell<bool>,
    write_error: Cell<bool>,
    control_warning: Cell<bool>,
    ipv6: Cell<bool>,
}
impl Activity {
    fn flags(&self) -> u32 {
        [
            self.sent.get(),
            self.received.get(),
            self.parsed.get(),
            self.malformed.get(),
            self.read_error.get(),
            self.write_error.get(),
            self.control_warning.get(),
            self.ipv6.get(),
        ]
        .into_iter()
        .enumerate()
        .fold(0, |bits, (bit, value)| bits | ((value as u32) << bit))
    }
}
struct Adapter<'a> {
    data: &'a Interface,
    read: Option<Pending<'a>>,
    limits: Limits,
    sequence: u16,
    result: &'a Activity,
}
impl<'a> Adapter<'a> {
    fn arm(&mut self) -> io::Result<()> {
        self.read = Some(self.data.read(self.limits.receive.next_multiple_of(512))?);
        Ok(())
    }
}
impl EthernetLink for Adapter<'_> {
    fn send(&mut self, frame: &[u8]) -> io::Result<()> {
        let mut block = self
            .limits
            .encode(self.sequence, frame)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        self.sequence = self.sequence.wrapping_add(1);
        let write = self.data.write(&block, 1000);
        wipe(&mut block);
        if write.is_err() {
            self.result.write_error.set(true);
        } else {
            self.result.sent.set(true);
        }
        write
    }
    fn receive(&mut self, wait: Duration) -> io::Result<Vec<Vec<u8>>> {
        let Some(transfer) = self.read.as_mut() else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        let Some(mut block) = transfer
            .wait(wait)
            .inspect_err(|_| self.result.read_error.set(true))?
        else {
            return Ok(Vec::new());
        };
        self.arm()
            .inspect_err(|_| self.result.read_error.set(true))?;
        if block.is_empty() {
            return Ok(Vec::new());
        }
        self.result.received.set(true);
        let mut out = Vec::new();
        if let Ok(frames) = ncm::decode(&block) {
            self.result.parsed.set(true);
            for f in frames {
                if f.get(12..14) == Some(&[0x86, 0xdd]) {
                    self.result.ipv6.set(true);
                    out.push(f.to_vec());
                }
            }
        } else {
            self.result.malformed.set(true);
        }
        wipe(&mut block);
        Ok(out)
    }
}
fn seed() -> Option<u64> {
    let mut bytes = [0u8; 8];
    // SAFETY: eight-byte output buffer, system RNG only.
    let rc = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            8,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    (rc == 0).then_some(u64::from_le_bytes(bytes))
}

pub fn identify(t1: &Bridge, factory: &FactoryData, handshake: bool) -> u32 {
    let mut phase = Phase::NotStarted;
    let report = Activity::default();
    let mut status = 0;
    let _ = (|| -> Option<()> {
        phase = Phase::OpenSep;
        let sep = Interface::open(t1, Function::Sep).ok()?;
        let (_control, data, limits, mac) = open_link(t1, &mut phase, &report)?;
        let mut link = Adapter {
            data: &data,
            read: None,
            limits,
            sequence: 0,
            result: &report,
        };
        link.arm().ok()?;
        status |= BOUND;
        phase = Phase::Connect;
        let tcp =
            Stream::connect(link, mac, seed()?, Instant::now() + Duration::from_secs(12)).ok()?;
        phase = Phase::Hello;
        let mut session = BridgeXpcSession::connect(tcp, "t1-touchid").ok()?;
        let verified = (|| -> Option<()> {
            let mut client = SessionBiometricTransport::new(&mut session, RequestIds::default());
            phase = Phase::Client;
            client.select_client_version().ok()?;
            phase = Phase::Module;
            let serial = read_module_serial(&mut client).ok()?;
            phase = Phase::Calibration;
            let _record = factory.select(&serial).ok()?;
            phase = Phase::Confirmed;
            Some(())
        })();
        session.into_inner().close();
        verified?;
        if handshake {
            phase = Phase::SepHandshake;
            crate::sep::negotiate(&sep).ok()?;
            phase = Phase::Ready;
        }
        Some(())
    })();
    status | ((phase as u32) << 8) | report.flags()
}
fn open_link(
    t1: &Bridge,
    phase: &mut Phase,
    report: &Activity,
) -> Option<(Interface, Interface, Limits, [u8; 6])> {
    *phase = Phase::OpenControl;
    let control = Interface::open(t1, Function::Control).ok()?;
    *phase = Phase::OpenData;
    let mut data = Interface::open(t1, Function::Data).ok()?;
    *phase = Phase::ReadParameters;
    let mut params = [0; 28];
    control.control(0x80, 0, &mut params).ok()?;
    *phase = Phase::CheckLimits;
    let limits = Limits::parse(&params).ok()?;
    *phase = Phase::ReadAddress;
    let mac = control.ethernet_address().ok()?;
    // NCM16/no CRC are the defaults. Some implementations stall on an
    // explicit request for the default. The decoder accepts only NCM16.
    if control.control(0x8a, 0, &mut []).is_err() {
        report.control_warning.set(true);
    }
    if limits.can_choose_format && control.control(0x84, 0, &mut []).is_err() {
        report.control_warning.set(true);
    }
    if control
        .control(0x86, 0, &mut (limits.receive as u32).to_le_bytes())
        .is_err()
    {
        report.control_warning.set(true);
    }
    *phase = Phase::EnableData;
    data.start_data().ok()?;
    if control.control(0x43, 14, &mut []).is_err() {
        report.control_warning.set(true);
    }
    *phase = Phase::StartReceive;
    Some((control, data, limits, mac))
}

/// `reached` tells how far the link got, in case it does not come up.
pub(crate) fn serve(
    t1: Bridge,
    worker: crate::link::broker::Worker,
    records: std::sync::Arc<crate::vault::Vault>,
    ready: std::sync::mpsc::SyncSender<()>,
    reached: &AtomicU8,
) -> io::Result<()> {
    let mut phase = Phase::NotStarted;
    let report = Activity::default();
    let link = open_link(&t1, &mut phase, &report);
    reached.store(phase as u8, Ordering::Release);
    let (_control, mut data, limits, mac) = link.ok_or(io::ErrorKind::NotConnected)?;
    let mut link = Adapter {
        data: &data,
        read: None,
        limits,
        sequence: 0,
        result: &report,
    };
    link.arm()?;
    let done = worker.run(
        link,
        mac,
        seed().ok_or(io::ErrorKind::InvalidData)?,
        records,
        ready,
    );
    // Without this, the next session could not use it.
    let idle = data.stop_data();
    done?;
    idle.map_err(io::Error::other)
}
