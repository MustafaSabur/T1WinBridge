//! Windows persistence and framing for the pinned T1Bridge xART protocol.
//! Only one private user-space TCP stack can reach this responder.
use crate::vault::{self, Record, Secret, Vault};
use std::sync::Arc;
use t1_bridge::{
    bplist::{self, Value},
    framing::{FRAME_BINARY_PLIST, FRAME_HEADER_LEN, FRAME_HELLO, Frame, FrameHeader},
    hello,
};
use t1_platform::secret::wipe;
const MAX_PAYLOAD: usize = 0x3fef;
const MAX_MESSAGE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum XartStoreError {
    InvalidWireBlob,
    StorageUnavailable,
    UnsafeStorage,
    InvalidStoredBlob,
}
pub struct FetchedXart {
    pub wire_blob: Vec<u8>,
    pub volume_id: [u8; 16],
    pub volume_external: bool,
}
pub struct XartStore {
    records: Records,
    volume: [u8; 16],
}
enum Records {
    Windows(Arc<Vault>),
    #[cfg(test)]
    Memory(std::cell::RefCell<Option<Secret>>),
}
fn valid(b: &[u8]) -> bool {
    (5..=MAX_PAYLOAD + 4).contains(&b.len())
        && u32::from_le_bytes(b[..4].try_into().unwrap()) as usize == b.len() - 4
}
fn failure(f: vault::Failure) -> XartStoreError {
    use vault::Failure::*;
    match f {
        Owner | Permissions | Protection => XartStoreError::UnsafeStorage,
        Invalid => XartStoreError::InvalidStoredBlob,
        _ => XartStoreError::StorageUnavailable,
    }
}
impl XartStore {
    pub fn from_vault(v: Arc<Vault>) -> Self {
        Self {
            volume: v.volume(),
            records: Records::Windows(v),
        }
    }
    #[cfg(test)]
    pub(crate) fn new(_path: &std::path::Path, volume: [u8; 16], external: bool) -> Self {
        assert!(!external);
        Self {
            volume,
            records: Records::Memory(std::cell::RefCell::new(None)),
        }
    }
    pub fn fetch(&self) -> Result<FetchedXart, XartStoreError> {
        let mut data = match &self.records {
            Records::Windows(v) => v.load(Record::AntiReplay).map_err(failure)?,
            #[cfg(test)]
            Records::Memory(r) => r.borrow().as_ref().map(|b| Secret(b.0.clone())),
        };
        let wire_blob = if let Some(value) = data.as_mut() {
            if !valid(&value.0) {
                return Err(XartStoreError::InvalidStoredBlob);
            }
            std::mem::take(&mut value.0)
        } else {
            vec![0; 4]
        };
        Ok(FetchedXart {
            wire_blob,
            volume_id: self.volume,
            volume_external: false,
        })
    }
    pub fn save(&self, b: &[u8]) -> Result<(), XartStoreError> {
        if !valid(b) {
            return Err(XartStoreError::InvalidWireBlob);
        }
        match &self.records {
            Records::Windows(v) => v.save(Record::AntiReplay, b, true).map_err(failure),
            #[cfg(test)]
            Records::Memory(r) => {
                *r.borrow_mut() = Some(Secret(b.to_vec()));
                Ok(())
            }
        }
    }
}

#[derive(Default)]
pub struct Responder {
    hello: bool,
    pending: Vec<u8>,
}
impl Drop for Responder {
    fn drop(&mut self) {
        wipe(&mut self.pending);
    }
}
fn message(kind: u32, body: Vec<u8>) -> Option<Secret> {
    let mut frame = Frame::new(kind, body).ok()?;
    let encoded = frame.encode().ok();
    wipe(&mut frame.body);
    encoded.map(Secret)
}
impl Responder {
    pub fn begin() -> Option<Secret> {
        message(FRAME_HELLO, hello::encode_hello("xartstorageremoted").ok()?)
    }
    /// Accept fragments. Consume only one complete frame per response.
    pub fn feed(&mut self, b: &[u8], store: &XartStore) -> Option<Vec<Secret>> {
        if self.pending.len() + b.len() > MAX_MESSAGE * 2 {
            return None;
        }
        self.pending.extend_from_slice(b);
        let mut out = Vec::new();
        while self.pending.len() >= FRAME_HEADER_LEN {
            let header = FrameHeader::decode_exact(&self.pending[..FRAME_HEADER_LEN]).ok()?;
            if header.body_len > MAX_MESSAGE {
                return None;
            }
            let n = FRAME_HEADER_LEN + header.body_len;
            if self.pending.len() < n {
                break;
            }
            let body = &self.pending[FRAME_HEADER_LEN..n];
            if !self.hello {
                if header.message_type != FRAME_HELLO {
                    return None;
                }
                hello::validate_peer_hello(body).ok()?;
                self.hello = true;
            } else if header.message_type == FRAME_BINARY_PLIST {
                if out.len() >= 8 {
                    return None;
                }
                let mut request = bplist::decode(body).ok()?;
                let mut reply =
                    Value::Dictionary(crate::xart_protocol::handle_request(store, &request));
                let response = message(FRAME_BINARY_PLIST, bplist::encode(&reply).ok()?)?;
                for value in [&mut request, &mut reply] {
                    if let Value::Dictionary(fields) = value {
                        for v in fields.values_mut() {
                            if let Value::Data(bytes) = v {
                                wipe(bytes);
                            }
                        }
                    }
                }
                out.push(response);
            }
            wipe(&mut self.pending[..n]);
            self.pending.drain(..n);
        }
        Some(out)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_hello_and_invalid_opaque_record() {
        let store = XartStore::new(std::path::Path::new("."), [1; 16], false);
        let missing = message(FRAME_BINARY_PLIST, vec![0]).unwrap();
        assert!(Responder::default().feed(&missing.0, &store).is_none());
        for invalid in [&[][..], &[0; 4], &[1; 4], &[2, 0, 0, 0, 1]] {
            assert!(store.save(invalid).is_err());
        }
        let mut s = Responder::default();
        for b in Responder::begin().unwrap().0.iter() {
            assert!(s.feed(&[*b], &store).is_some());
        }
        assert!(s.hello);
    }
}
