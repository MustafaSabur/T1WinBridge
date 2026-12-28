//! Authenticate the *route* to Mesa by checking the USB parent and interface.
//! This is an identity/calibration query. It never authorizes a Windows logon.
use crate::{
    device_key::Key,
    factory::FactoryData,
    hub::Map,
    pnp::{self, Bridge, Result},
};
use std::{num::NonZeroU32, ptr::null_mut};
use t1_bridge::{
    control::{RequestIdSource, read_module_serial},
    live_operation::LiveBridgeConnection,
    rpc::RequestId,
};
use windows_sys::{
    Win32::{
        NetworkManagement::{
            IpHelper::{
                ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToIndex, GetIfEntry2, MIB_IF_ROW2,
            },
            Ndis::{IfOperStatusUp, NET_LUID_LH},
        },
        Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    },
    core::GUID,
};

fn parse_guid(s: &str) -> Result<GUID> {
    if s.len() != 38
        || !s.is_ascii()
        || !s.starts_with('{')
        || !s.ends_with('}')
        || !s.as_bytes()[1..37].iter().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err("invalid NCM network identifier".into());
    }
    let raw = u128::from_str_radix(&s[1..37].replace('-', ""), 16)
        .map_err(|_| "invalid network identifier")?;
    if raw == 0 {
        return Err("empty network identifier".into());
    }
    Ok(GUID::from_u128(raw))
}
/// No caller-provided interface, IP address or connection string is accepted.
pub fn network_index(bridge: &Bridge) -> Result<NonZeroU32> {
    if Map::read(bridge)?.active != 2 {
        return Err("full T1 USB configuration is not active".into());
    }
    let child = bridge
        .children()?
        .into_iter()
        .find(|c| c.number == 4)
        .ok_or("T1 private network missing")?;
    if !child.service.eq_ignore_ascii_case("UsbNcm") || child.error != 0 {
        return Err("T1 has no working Windows NCM binding".into());
    }
    let node = pnp::locate(&child.id)?;
    if pnp::parent(node)? != bridge.node {
        return Err("adapter parent changed".into());
    }
    let guid = parse_guid(&Key::adapter_guid(node)?)?;
    let mut luid = NET_LUID_LH::default();
    let mut index = 0;
    let mut row = MIB_IF_ROW2::default();
    // SAFETY: OS handles are not retained. LUID and index are initialized before use.
    unsafe {
        if ConvertInterfaceGuidToLuid(&guid, &mut luid) != 0
            || ConvertInterfaceLuidToIndex(&luid, &mut index) != 0
        {
            return Err("T1 adapter not registered with IP Helper".into());
        }
        row.InterfaceLuid = luid;
        if GetIfEntry2(&mut row) != 0
            || row.InterfaceIndex != index
            || row.OperStatus != IfOperStatusUp
        {
            return Err("T1 NCM link down".into());
        }
    }
    NonZeroU32::new(index).ok_or("invalid T1 scope".into())
}

#[derive(Default)]
pub(crate) struct RequestIds {
    failed: bool,
}
impl RequestIdSource for RequestIds {
    fn next_request_id(&mut self) -> Option<RequestId> {
        if self.failed {
            return None;
        }
        let mut bytes = [0u8; 16];
        // SAFETY: system-preferred RNG only, with one fully writable ID.
        if unsafe {
            BCryptGenRandom(
                null_mut(),
                bytes.as_mut_ptr(),
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        } != 0
        {
            self.failed = true;
            return None;
        }
        Some(RequestId::from_uuid_v4_bytes(bytes))
    }
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    Inactive = 0,
    NoLink,
    Negotiation,
    Client,
    Module,
    FactoryMismatch,
    Confirmed,
    LinkLost,
}
pub fn check(factory: &FactoryData) -> Stage {
    let Ok(t1) = Bridge::find() else {
        return Stage::Inactive;
    };
    let Ok(scope) = network_index(&t1) else {
        return Stage::NoLink;
    };
    // T1Bridge limits this socket to its fixed, link-local BridgeOS service.
    let Ok(connection) = LiveBridgeConnection::connect(scope) else {
        return Stage::Negotiation;
    };
    let mut result = Stage::Client;
    let prepared = connection.prepare(RequestIds { failed: false }, |client| {
        result = Stage::Module;
        let serial = read_module_serial(client).map_err(|_| ())?;
        result = Stage::FactoryMismatch;
        let _matching_record = factory.select(&serial).map_err(|_| ())?;
        result = Stage::Confirmed;
        Ok::<(), ()>(())
    });
    if prepared.is_err() && result == Stage::Confirmed {
        return Stage::Client;
    }
    if network_index(&t1) != Ok(scope) {
        return Stage::LinkLost;
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_arbitrary_network_interfaces() {
        for value in [
            "{00000000-0000-0000-0000-000000000000}",
            "0123",
            "{00-000000000-00000-00000-00000000000}",
            "Wi-Fi",
            "1",
        ] {
            assert!(parse_guid(value).is_err());
        }
        assert!(parse_guid("{12345678-9abc-4def-b012-3456789abcde}").is_ok());
    }
    #[test]
    fn obtains_windows_entropy_or_stops() {
        let mut ids = RequestIds { failed: false };
        assert!(ids.next_request_id().is_some());
        ids.failed = true;
        assert!(ids.next_request_id().is_none());
    }
}
