//! One in-process, IPv6-only Ethernet link to the T1. Neither a system
//! adapter nor an OS socket is created. No default route, DNS, IPv4 or VPN.
pub mod broker;
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{self, Device, DeviceCapabilities, Medium},
    socket::tcp::{self, State},
    time::Instant as NetworkTime,
    wire::{EthernetAddress, IpCidr},
};
use std::{
    collections::VecDeque,
    io::{self, Error, ErrorKind, Read, Write},
    net::Ipv6Addr,
    time::{Duration, Instant},
};
use t1_platform::secret::wipe;

const PEER: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0xaede, 0x48ff, 0xfe33, 0x4455);
const PORT: u16 = 52_032;
const MTU: usize = 1514;
const MAX_PENDING: usize = 128;
const POLL: Duration = Duration::from_millis(8);
pub trait EthernetLink {
    fn send(&mut self, frame: &[u8]) -> io::Result<()>;
    fn receive(&mut self, wait: Duration) -> io::Result<Vec<Vec<u8>>>;
}

#[derive(Default)]
struct Queue {
    incoming: VecDeque<Vec<u8>>,
    outgoing: VecDeque<Vec<u8>>,
}
impl Drop for Queue {
    fn drop(&mut self) {
        for frame in self.incoming.iter_mut().chain(self.outgoing.iter_mut()) {
            wipe(frame);
        }
    }
}
struct Rx(Vec<u8>);
struct Tx<'a>(&'a mut VecDeque<Vec<u8>>);
impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(mut self, f: F) -> R {
        let r = f(&self.0);
        wipe(&mut self.0);
        r
    }
}
impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let r = f(&mut frame);
        self.0.push_back(frame);
        r
    }
}
impl Device for Queue {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;
    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = MTU;
        caps.max_burst_size = Some(16);
        caps
    }
    fn receive(&mut self, _now: NetworkTime) -> Option<(Rx, Tx<'_>)> {
        if self.outgoing.len() >= MAX_PENDING {
            return None;
        }
        self.incoming
            .pop_front()
            .map(|b| (Rx(b), Tx(&mut self.outgoing)))
    }
    fn transmit(&mut self, _now: NetworkTime) -> Option<Tx<'_>> {
        (self.outgoing.len() < MAX_PENDING).then_some(Tx(&mut self.outgoing))
    }
}
fn local_address(mac: [u8; 6]) -> io::Result<Ipv6Addr> {
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut b = [0u8; 16];
    b[..2].copy_from_slice(&[0xfe, 0x80]);
    b[8..].copy_from_slice(&[
        mac[0] ^ 2,
        mac[1],
        mac[2],
        0xff,
        0xfe,
        mac[3],
        mac[4],
        mac[5],
    ]);
    let ip = Ipv6Addr::from(b);
    if ip == PEER {
        return Err(ErrorKind::AddrInUse.into());
    }
    Ok(ip)
}
struct Stack {
    born: Instant,
    queue: Queue,
    interface: Interface,
    sockets: SocketSet<'static>,
    client: SocketHandle,
}
impl Stack {
    fn new(mac: [u8; 6], ip: Ipv6Addr, seed: u64) -> io::Result<Self> {
        let mut config = Config::new(EthernetAddress(mac).into());
        config.random_seed = seed;
        let mut q = Queue::default();
        let mut iface = Interface::new(config, &mut q, NetworkTime::from_millis(0));
        iface.update_ip_addrs(|ips| {
            let _ = ips.push(IpCidr::new(ip.into(), 64));
        });
        if !iface.has_ip_addr(ip) {
            return Err(ErrorKind::AddrNotAvailable.into());
        }
        let mut sockets = SocketSet::new(Vec::new());
        let buffer = || tcp::SocketBuffer::new(vec![0; 65536]);
        let mut sock = tcp::Socket::new(buffer(), buffer());
        sock.set_nagle_enabled(false);
        sock.set_ack_delay(None);
        let client = sockets.add(sock);
        Ok(Self {
            born: Instant::now(),
            queue: q,
            interface: iface,
            sockets,
            client,
        })
    }
    fn socket(&mut self) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut(self.client)
    }
    fn poll(&mut self) {
        let now = NetworkTime::from_millis(self.born.elapsed().as_millis() as i64);
        self.interface.poll(now, &mut self.queue, &mut self.sockets);
    }
}
pub struct Stream<L: EthernetLink> {
    link: L,
    stack: Stack,
    deadline: Instant,
}
impl<L: EthernetLink> Stream<L> {
    pub fn connect(link: L, mac: [u8; 6], seed: u64, deadline: Instant) -> io::Result<Self> {
        let source = local_address(mac)?;
        let mut stack = Stack::new(mac, source, seed)?;
        let ephemeral = 49152 + ((seed >> 32) as u16 & 0x3fff);
        stack
            .sockets
            .get_mut::<tcp::Socket>(stack.client)
            .connect(stack.interface.context(), (PEER, PORT), ephemeral)
            .map_err(|_| ErrorKind::AddrNotAvailable)?;
        let mut stream = Self {
            link,
            stack,
            deadline,
        };
        let until = (Instant::now() + Duration::from_secs(5)).min(deadline);
        loop {
            stream.step(until)?;
            match stream.stack.socket().state() {
                State::Established => return Ok(stream),
                State::Closed => return Err(ErrorKind::ConnectionRefused.into()),
                _ => (),
            }
        }
    }
    fn dispatch(&mut self) -> io::Result<()> {
        self.stack.poll();
        while let Some(mut frame) = self.stack.queue.outgoing.pop_front() {
            let sent = self.link.send(&frame);
            wipe(&mut frame);
            sent?;
        }
        Ok(())
    }
    fn step(&mut self, deadline: Instant) -> io::Result<()> {
        if Instant::now() >= deadline {
            return Err(ErrorKind::TimedOut.into());
        }
        self.dispatch()?;
        let wait = POLL.min(deadline.saturating_duration_since(Instant::now()));
        let mut batch = self.link.receive(wait)?;
        if batch.len() + self.stack.queue.incoming.len() > MAX_PENDING
            || batch.iter().any(|b| b.len() > MTU)
        {
            for b in &mut batch {
                wipe(b);
            }
            return Err(ErrorKind::InvalidData.into());
        }
        self.stack.queue.incoming.extend(batch);
        self.dispatch()
    }
    pub fn close(&mut self) {
        self.stack.socket().close();
        let end = (Instant::now() + Duration::from_millis(250)).min(self.deadline);
        while self.stack.socket().is_active() && self.step(end).is_ok() {}
    }
}

impl<L: EthernetLink> Read for Stream<L> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        loop {
            let sock = self.stack.socket();
            if sock.can_recv() {
                return sock
                    .recv_slice(b)
                    .map_err(|_| Error::from(ErrorKind::ConnectionReset));
            }
            if !sock.may_recv() {
                return Ok(0);
            }
            self.step(self.deadline)?;
        }
    }
}
impl<L: EthernetLink> Write for Stream<L> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        loop {
            if Instant::now() >= self.deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            let sock = self.stack.socket();
            if sock.can_send() {
                let n = sock.send_slice(b).map_err(|_| ErrorKind::BrokenPipe)?;
                self.dispatch()?;
                return Ok(n);
            }
            if !sock.may_send() {
                return Err(ErrorKind::BrokenPipe.into());
            }
            self.step(self.deadline)?;
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        self.dispatch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct VirtualT1(Stack);
    impl EthernetLink for VirtualT1 {
        fn send(&mut self, frame: &[u8]) -> io::Result<()> {
            assert_eq!(frame[12..14], [0x86, 0xdd]);
            self.0.queue.incoming.push_back(frame.to_vec());
            Ok(())
        }
        fn receive(&mut self, _wait: Duration) -> io::Result<Vec<Vec<u8>>> {
            self.0.poll();
            let sock = self.0.socket();
            if sock.can_recv() && sock.can_send() {
                let mut b = vec![0; 2048];
                let n = sock.recv_slice(&mut b).unwrap();
                b[..n].iter_mut().for_each(|v| *v ^= 0x5a);
                assert_eq!(sock.send_slice(&b[..n]).unwrap(), n);
            }
            self.0.poll();
            Ok(self.0.queue.outgoing.drain(..).collect())
        }
    }
    #[test]
    fn private_tcp_handshake_and_segmented_duplex_io() {
        let mut p = Stack::new([0xac, 0xde, 0x48, 0x33, 0x44, 0x55], PEER, 41).unwrap();
        p.socket().listen(PORT).unwrap();
        let mut client = Stream::connect(
            VirtualT1(p),
            [2, 1, 2, 3, 4, 5],
            77,
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
        let data = vec![0x13; 32769];
        client.write_all(&data).unwrap();
        client.flush().unwrap();
        let mut read = vec![0; data.len()];
        client.read_exact(&mut read).unwrap();
        assert!(read.iter().all(|v| *v == 0x49));
    }
    #[test]
    fn rejects_colliding_and_non_unicast_hosts() {
        for mac in [[0; 6], [1; 6], [0xac, 0xde, 0x48, 0x33, 0x44, 0x55]] {
            assert!(local_address(mac).is_err());
        }
        assert!(
            local_address([2, 4, 1, 1, 0, 1])
                .unwrap()
                .is_unicast_link_local()
        );
    }
}
