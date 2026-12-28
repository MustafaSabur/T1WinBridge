//! Windows USB configuration parsing and the interface checks from the MIT
//! T1Bridge selector. This module has no device I/O and rejects partial reads.
use std::collections::{BTreeMap, BTreeSet};

type Triple = [u8; 3];
type Endpoint = (u8, u8);
/// The control part of the network function.
const NCM: Triple = [2, 13, 0];

#[derive(Clone, Debug)]
pub struct Function {
    pub kind: Triple,
    expected: u8,
    pub endpoints: BTreeMap<u8, u8>,
    /// Which text of the T1 has the address of this network function. The T1 numbers its
    /// texts anew each time it starts, in no fixed order.
    pub address: Option<u8>,
}
#[derive(Clone, Debug)]
pub struct Configuration {
    pub index: u8,
    pub value: u8,
    pub alts: BTreeMap<(u8, u8), Function>,
}
pub type Result<T> = std::result::Result<T, &'static str>;

impl Configuration {
    pub fn parse(index: u8, data: &[u8]) -> Result<Self> {
        if data.len() < 9
            || data[0..2] != [9, 2]
            || data[5] == 0
            || u16::from_le_bytes([data[2], data[3]]) as usize != data.len()
        {
            return Err("invalid or truncated USB configuration");
        }
        let mut cfg = Self {
            index,
            value: data[5],
            alts: BTreeMap::new(),
        };
        let mut rest = &data[9..];
        let mut active = None;
        while !rest.is_empty() {
            let len = rest[0] as usize;
            if len < 2 || len > rest.len() {
                return Err("USB descriptor length outside buffer");
            }
            let (d, tail) = rest.split_at(len);
            rest = tail;
            match d[1] {
                2 => return Err("nested configuration"),
                4 if len == 9 => {
                    let key = (d[2], d[3]);
                    let entry = Function {
                        kind: [d[5], d[6], d[7]],
                        expected: d[4],
                        endpoints: BTreeMap::new(),
                        address: None,
                    };
                    if cfg.alts.insert(key, entry).is_some() {
                        return Err("duplicate interface setting");
                    }
                    active = Some(key);
                }
                5 if len >= 7 => {
                    let interface = active
                        .and_then(|key| cfg.alts.get_mut(&key))
                        .ok_or("endpoint outside interface")?;
                    if d[2] & 0x70 != 0
                        || d[2] & 15 == 0
                        || interface.endpoints.insert(d[2], d[3] & 3).is_some()
                    {
                        return Err("duplicate or invalid endpoint");
                    }
                }
                // The Ethernet descriptor. The camera has others with the same number.
                0x24 if len >= 13 && d[2] == 0x0f => {
                    let interface = active.and_then(|key| cfg.alts.get_mut(&key));
                    if let Some(f) = interface.filter(|f| f.kind == NCM) {
                        f.address = Some(d[3]).filter(|n| *n != 0);
                    }
                }
                4 | 5 => return Err("bad interface or endpoint descriptor size"),
                _ => {}
            }
        }
        let ids = cfg.alts.keys().map(|k| k.0).collect::<BTreeSet<_>>();
        if ids.is_empty()
            || ids.len() != data[4] as usize
            || ids.iter().any(|id| !cfg.alts.contains_key(&(*id, 0)))
        {
            return Err("incomplete interface list");
        }
        if cfg
            .alts
            .values()
            .any(|f| f.endpoints.len() != f.expected as usize)
        {
            return Err("incomplete endpoint list");
        }
        Ok(cfg)
    }

    fn has(&self, n: u8, alt: u8, kind: Triple, endpoints: &[Endpoint]) -> bool {
        self.alts.get(&(n, alt)).is_some_and(|f| {
            f.kind == kind
                && f.endpoints.len() == endpoints.len()
                && endpoints
                    .iter()
                    .all(|(ep, ty)| f.endpoints.get(ep) == Some(ty))
        })
    }

    fn camera(&self) -> bool {
        self.has(0, 0, [14, 1, 0], &[]) && self.has(1, 0, [14, 2, 0], &[(0x81, 2)])
    }

    pub fn boot_camp(&self) -> bool {
        self.value == 1
            && self.index == 0
            && self.alts.len() == 4
            && self.camera()
            && self.has(2, 0, [3, 1, 1], &[(0x83, 3)])
            && self.has(3, 0, [3, 0, 1], &[(0x85, 3)])
    }

    pub fn ncm(&self) -> bool {
        self.has(4, 0, NCM, &[])
            && self.has(5, 0, [10, 0, 1], &[])
            && self.has(5, 1, [10, 0, 1], &[(0x86, 2), (4, 2)])
    }

    /// Which text has the address of the network function.
    pub fn address(&self) -> Option<u8> {
        self.alts.get(&(4, 0))?.address
    }

    pub fn sep(&self) -> bool {
        self.has(7, 0, [0xff, 0xf9, 0x11], &[(0x88, 2), (5, 2)])
    }

    pub fn t1_full(&self) -> bool {
        self.alts.len() == 9
            && self.camera()
            && self.ncm()
            && self.sep()
            && self.has(2, 0, [3, 0, 1], &[(0x83, 3)])
            && self.has(6, 0, [3, 0, 1], &[(0x87, 3)])
            && self.has(3, 0, [16, 0, 0], &[(0x85, 2), (2, 2)])
    }
}

/// Require a unique matching configuration and a known recovery configuration.
pub fn select(configs: &[Configuration]) -> Result<&Configuration> {
    let ids = configs.iter().map(|c| c.value).collect::<BTreeSet<_>>();
    if ids.len() != configs.len() || !configs.iter().any(Configuration::boot_camp) {
        return Err("missing or ambiguous default configuration");
    }
    let mut candidates = configs.iter().filter(|c| c.t1_full());
    let found = candidates.next().ok_or("missing T1 interface set")?;
    if candidates.next().is_some() {
        return Err("ambiguous T1 interface set");
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn append(b: &mut Vec<u8>, id: u8, alt: u8, triple: Triple, eps: &[(u8, u8)]) {
        b.extend_from_slice(&[
            9,
            4,
            id,
            alt,
            eps.len() as u8,
            triple[0],
            triple[1],
            triple[2],
            0,
        ]);
        for &(addr, kind) in eps {
            b.extend_from_slice(&[7, 5, addr, kind, 64, 0, 1]);
        }
    }
    fn synthetic(full: bool) -> Vec<u8> {
        let mut b = vec![
            9,
            2,
            0,
            0,
            if full { 8 } else { 4 },
            if full { 2 } else { 1 },
            0,
            128,
            0,
        ];
        append(&mut b, 0, 0, [14, 1, 0], &[]);
        // The camera's own, with the same number.
        b.extend_from_slice(&[13, 0x24, 0x0f, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        append(&mut b, 1, 0, [14, 2, 0], &[(0x81, 2)]);
        append(&mut b, 2, 0, [3, if full { 0 } else { 1 }, 1], &[(0x83, 3)]);
        if full {
            append(&mut b, 3, 0, [16, 0, 0], &[(2, 2), (0x85, 2)]);
            append(&mut b, 4, 0, [2, 13, 0], &[]);
            b.extend_from_slice(&[13, 0x24, 0x0f, 9, 0, 0, 0, 0, 0xea, 5, 0, 0, 0]);
            append(&mut b, 5, 0, [10, 0, 1], &[]);
            append(&mut b, 5, 1, [10, 0, 1], &[(0x86, 2), (4, 2)]);
            append(&mut b, 6, 0, [3, 0, 1], &[(0x87, 3)]);
            append(&mut b, 7, 0, [255, 249, 17], &[(0x88, 2), (5, 2)]);
        } else {
            append(&mut b, 3, 0, [3, 0, 1], &[(0x85, 3)]);
        }
        let len = (b.len() as u16).to_le_bytes();
        b[2..4].copy_from_slice(&len);
        b
    }
    #[test]
    fn selects_exactly_one() {
        let a = Configuration::parse(0, &synthetic(false)).unwrap();
        let b = Configuration::parse(1, &synthetic(true)).unwrap();
        assert_eq!(select(&[a.clone(), b.clone()]).unwrap().value, 2);
        assert!(select(std::slice::from_ref(&b)).is_err());
        assert!(select(std::slice::from_ref(&a)).is_err());
        let mut c = b.clone();
        c.value = 3;
        assert!(select(&[a.clone(), b.clone(), c]).is_err());
        assert!(select(&[a, b.clone(), b]).is_err());
    }
    #[test]
    fn the_address_is_where_the_t1_says() {
        let mut data = synthetic(true);
        let full = Configuration::parse(1, &data).unwrap();
        assert_eq!(full.address(), Some(9));
        assert!(full.alts.values().filter(|f| f.address.is_some()).count() == 1);
        assert_eq!(
            Configuration::parse(0, &synthetic(false))
                .unwrap()
                .address(),
            None
        );
        let at = data
            .windows(4)
            .position(|w| w == [13, 0x24, 0x0f, 9])
            .unwrap();
        for (number, want) in [(10, Some(10)), (0, None)] {
            data[at + 3] = number;
            assert_eq!(Configuration::parse(1, &data).unwrap().address(), want);
        }
    }
    #[test]
    fn no_incomplete_buffers() {
        let mut data = synthetic(true);
        for n in 0..data.len() {
            data[2..4].copy_from_slice(&(n as u16).to_le_bytes());
            assert!(Configuration::parse(1, &data[..n]).is_err());
        }
    }
    #[test]
    fn malformed_records() {
        for (off, byte) in [(9, 0), (9, 2), (10, 5), (33, 0), (40, 1), (4, 9)] {
            let mut data = synthetic(true);
            data[off] = byte;
            assert!(Configuration::parse(1, &data).is_err());
        }
    }
    #[test]
    fn rejects_wrong_sep_pipe() {
        let mut data = synthetic(true);
        let n = data.len();
        data[n - 4] = 3;
        assert!(!Configuration::parse(1, &data).unwrap().t1_full());
        data[n - 5] = 0x88;
        assert!(Configuration::parse(1, &data).is_err());
    }
}
