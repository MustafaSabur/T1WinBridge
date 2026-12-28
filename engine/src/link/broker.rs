//! Single-threaded USB/TCP pump, one xART server and one BridgeXPC client.
//! The application thread can wait for SEP responses without starving xART.
use super::{EthernetLink, PEER, PORT, Stack, Stream, local_address};
use crate::{
    vault::{Secret, Vault},
    xart_store::{Responder, XartStore},
};
use smoltcp::{
    iface::SocketHandle,
    socket::tcp::{self, State},
    wire::IpAddress,
};
use std::{
    io::{self, ErrorKind, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};
use t1_bridge::live_operation::CallbackReadiness;

const XART_PORT: u16 = 0xf03c;
const IO: Duration = Duration::from_secs(20);
const CHUNK: usize = 32768;

struct Xart {
    socket: SocketHandle,
    store: XartStore,
    responder: Option<Responder>,
    pending: Secret,
    offset: usize,
}
impl Xart {
    fn new(stack: &mut Stack, store: XartStore) -> io::Result<Self> {
        let buf = || tcp::SocketBuffer::new(vec![0; 65536]);
        let mut sock = tcp::Socket::new(buf(), buf());
        sock.set_nagle_enabled(false);
        sock.set_ack_delay(None);
        sock.listen(XART_PORT).map_err(|_| ErrorKind::AddrInUse)?;
        Ok(Self {
            socket: stack.sockets.add(sock),
            store,
            responder: None,
            pending: Secret(vec![]),
            offset: 0,
        })
    }
    fn service(&mut self, stack: &mut Stack) -> io::Result<()> {
        let s = stack.sockets.get_mut::<tcp::Socket>(self.socket);
        if matches!(s.state(), State::Closed | State::TimeWait) {
            s.abort();
            self.responder = None;
            self.pending = Secret(vec![]);
            self.offset = 0;
            s.listen(XART_PORT).map_err(|_| ErrorKind::AddrInUse)?;
            return Ok(());
        }
        if !matches!(s.state(), State::Established | State::CloseWait) {
            return Ok(());
        }
        if !s
            .remote_endpoint()
            .is_some_and(|p| p.addr == IpAddress::Ipv6(PEER))
        {
            s.abort();
            return Err(ErrorKind::PermissionDenied.into());
        }
        if self.responder.is_none() {
            self.responder = Some(Responder::default());
            self.pending = Responder::begin().ok_or(ErrorKind::InvalidData)?;
            self.offset = 0;
        }
        if s.can_recv() && self.offset == self.pending.0.len() {
            let mut chunk = Secret(vec![0; 8192]);
            let n = s
                .recv_slice(&mut chunk.0)
                .map_err(|_| ErrorKind::ConnectionReset)?;
            let responses = self
                .responder
                .as_mut()
                .ok_or(ErrorKind::InvalidData)?
                .feed(&chunk.0[..n], &self.store)
                .ok_or(ErrorKind::InvalidData)?;
            self.pending = Secret(vec![]);
            self.offset = 0;
            for r in responses {
                self.pending.0.extend_from_slice(&r.0);
            }
        }
        if s.can_send() && self.offset < self.pending.0.len() {
            self.offset += s
                .send_slice(&self.pending.0[self.offset..])
                .map_err(|_| ErrorKind::BrokenPipe)?;
        }
        if !s.may_recv() && self.offset == self.pending.0.len() {
            s.close();
        }
        Ok(())
    }
}

enum Request {
    Open,
    Read(usize),
    Write(Secret),
    Ready,
    Close,
}
enum Reply {
    Done,
    Count(usize),
    Data(Secret),
    Readable(bool),
}
struct Call {
    request: Request,
    reply: SyncSender<io::Result<Reply>>,
    deadline: Instant,
    started: bool,
}
#[derive(Clone)]
pub struct Broker {
    tx: SyncSender<Call>,
    stopped: Arc<AtomicBool>,
}
pub struct Worker {
    rx: Receiver<Call>,
    stopped: Arc<AtomicBool>,
}
pub fn channel() -> (Broker, Worker) {
    let (tx, rx) = mpsc::sync_channel(2);
    let stopped = Arc::new(AtomicBool::new(false));
    (
        Broker {
            tx,
            stopped: Arc::clone(&stopped),
        },
        Worker { rx, stopped },
    )
}
impl Broker {
    fn invoke(&self, request: Request, timeout: Duration) -> io::Result<Reply> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(ErrorKind::NotConnected.into());
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .try_send(Call {
                request,
                reply: tx,
                deadline: Instant::now() + timeout,
                started: false,
            })
            .map_err(|_| ErrorKind::NotConnected)?;
        rx.recv_timeout(timeout + Duration::from_secs(1))
            .map_err(|_| ErrorKind::TimedOut)?
    }
    pub fn connect(&self) -> io::Result<(Socket, Readiness)> {
        let timeout = Arc::new(std::sync::Mutex::new(IO));
        if !matches!(
            self.invoke(Request::Open, Duration::from_secs(6))?,
            Reply::Done
        ) {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok((
            Socket {
                broker: self.clone(),
                timeout: timeout.clone(),
            },
            Readiness {
                broker: self.clone(),
                timeout,
            },
        ))
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }
    pub fn failed(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}
pub struct Socket {
    broker: Broker,
    timeout: Arc<std::sync::Mutex<Duration>>,
}
impl Read for Socket {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let wait = *self.timeout.lock().map_err(|_| ErrorKind::Interrupted)?;
        let Reply::Data(buf) = self
            .broker
            .invoke(Request::Read(b.len().min(CHUNK)), wait)?
        else {
            return Err(ErrorKind::InvalidData.into());
        };
        let n = buf.0.len();
        if n > b.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        b[..n].copy_from_slice(&buf.0);
        Ok(n)
    }
}
impl Write for Socket {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let data = Secret(b[..b.len().min(CHUNK)].to_vec());
        match self.broker.invoke(Request::Write(data), IO)? {
            Reply::Count(n) => Ok(n),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self
            .broker
            .invoke(Request::Close, Duration::from_millis(500));
    }
}
pub struct Readiness {
    broker: Broker,
    timeout: Arc<std::sync::Mutex<Duration>>,
}
impl CallbackReadiness for Readiness {
    type Error = io::Error;
    fn wait_readable(&mut self, timeout: Duration) -> io::Result<bool> {
        match self.broker.invoke(Request::Ready, timeout)? {
            Reply::Readable(ready) => Ok(ready),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }
    fn set_read_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        *self.timeout.lock().map_err(|_| ErrorKind::Interrupted)? = timeout.min(IO);
        Ok(())
    }
}
fn service(stack: &mut Stack, call: &mut Call, next_port: &mut u16) -> io::Result<Option<Reply>> {
    let expired = Instant::now() >= call.deadline;
    if expired && !matches!(call.request, Request::Ready | Request::Close) {
        return Err(ErrorKind::TimedOut.into());
    }
    if matches!(call.request, Request::Open) && !call.started {
        if stack.socket().state() != State::Closed {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let port = *next_port;
        *next_port = 49152 + ((port.wrapping_add(1)) & 0x3fff);
        stack
            .sockets
            .get_mut::<tcp::Socket>(stack.client)
            .connect(stack.interface.context(), (PEER, PORT), port)
            .map_err(|_| ErrorKind::AddrNotAvailable)?;
        call.started = true;
    }
    let sock = stack.socket();
    match &call.request {
        Request::Open => match sock.state() {
            State::Established => Ok(Some(Reply::Done)),
            State::Closed => Err(ErrorKind::ConnectionRefused.into()),
            _ => Ok(None),
        },
        Request::Close => {
            if !call.started {
                sock.close();
                call.started = true;
            }
            if !sock.is_active() || expired {
                sock.abort();
                Ok(Some(Reply::Done))
            } else {
                Ok(None)
            }
        }
        Request::Read(max) => {
            if sock.can_recv() {
                let mut b = Secret(vec![0; *max]);
                let n = sock
                    .recv_slice(&mut b.0)
                    .map_err(|_| ErrorKind::ConnectionReset)?;
                b.0.truncate(n);
                Ok(Some(Reply::Data(b)))
            } else if !sock.may_recv() {
                Ok(Some(Reply::Data(Secret(vec![]))))
            } else {
                Ok(None)
            }
        }
        Request::Write(data) => {
            if !sock.may_send() {
                return Err(ErrorKind::BrokenPipe.into());
            }
            if !sock.can_send() {
                return Ok(None);
            }
            let n = sock
                .send_slice(&data.0)
                .map_err(|_| ErrorKind::BrokenPipe)?;
            Ok(Some(Reply::Count(n)))
        }
        Request::Ready => {
            let ready = sock.can_recv() || !sock.may_recv();
            Ok((ready || expired).then_some(Reply::Readable(ready)))
        }
    }
}

impl Worker {
    pub fn run<L: EthernetLink>(
        self,
        link: L,
        mac: [u8; 6],
        seed: u64,
        vault: Arc<Vault>,
        ready: SyncSender<()>,
    ) -> io::Result<()> {
        self.pump(link, mac, seed, XartStore::from_vault(vault), ready)
    }
    fn pump<L: EthernetLink>(
        self,
        link: L,
        mac: [u8; 6],
        seed: u64,
        store: XartStore,
        ready: SyncSender<()>,
    ) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut net = Stream {
            stack: Stack::new(mac, local_address(mac)?, seed)?,
            link,
            deadline,
        };
        let mut port = 49152 + ((seed >> 32) as u16 & 0x3fff);
        let mut xart = Xart::new(&mut net.stack, store)?;
        let mut queued = None;
        ready.send(()).map_err(|_| ErrorKind::NotConnected)?;
        while !self.stopped.load(Ordering::Acquire) {
            if queued.is_none() {
                match self.rx.try_recv() {
                    Ok(call) => queued = Some(call),
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => (),
                }
            }
            if let Some(call) = queued.as_mut()
                && let Some(response) = service(&mut net.stack, call, &mut port).transpose()
            {
                call.reply
                    .send(response)
                    .map_err(|_| ErrorKind::NotConnected)?;
                queued = None;
            }
            xart.service(&mut net.stack)?;
            net.step(deadline)?;
        }
        net.stack.socket().close();
        net.stack
            .sockets
            .get_mut::<tcp::Socket>(xart.socket)
            .close();
        net.dispatch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL: [u8; 6] = [2, 1, 2, 3, 4, 5];
    struct Peer {
        net: Stack,
        xart: SocketHandle,
        greeting: Vec<u8>,
        received: Arc<AtomicBool>,
    }
    impl EthernetLink for Peer {
        fn send(&mut self, frame: &[u8]) -> io::Result<()> {
            assert_eq!(frame[12..14], [0x86, 0xdd]);
            self.net.queue.incoming.push_back(frame.to_vec());
            Ok(())
        }
        fn receive(&mut self, _wait: Duration) -> io::Result<Vec<Vec<u8>>> {
            self.net.poll();
            let s = self.net.socket();
            if matches!(s.state(), State::Closed | State::TimeWait) {
                s.abort();
                s.listen(PORT).unwrap();
            }
            if s.can_recv() && s.can_send() {
                let mut b = [0; 4096];
                let n = s.recv_slice(&mut b).unwrap();
                assert_eq!(s.send_slice(&b[..n]).unwrap(), n);
            } else if s.state() == State::CloseWait {
                s.close();
            }
            let inbound = self.net.sockets.get_mut::<tcp::Socket>(self.xart);
            if inbound.can_recv() {
                let mut part = [0; 512];
                let n = inbound.recv_slice(&mut part).unwrap();
                self.greeting.extend_from_slice(&part[..n]);
                let hello = Responder::begin().unwrap();
                assert!(hello.0.starts_with(&self.greeting));
                if self.greeting == hello.0 {
                    assert_eq!(inbound.send_slice(&hello.0).unwrap(), hello.0.len());
                    self.received.store(true, Ordering::Release);
                }
            }
            self.net.poll();
            Ok(self.net.queue.outgoing.drain(..).collect())
        }
    }
    #[test]
    fn consecutive_sessions_while_peer_connects_to_xart() {
        let mut net = Stack::new([0xac, 0xde, 0x48, 0x33, 0x44, 0x55], PEER, 51).unwrap();
        net.socket().listen(PORT).unwrap();
        let buf = || tcp::SocketBuffer::new(vec![0; 4096]);
        let mut inbound = tcp::Socket::new(buf(), buf());
        inbound
            .connect(
                net.interface.context(),
                (local_address(LOCAL).unwrap(), XART_PORT),
                51234,
            )
            .unwrap();
        let xart = net.sockets.add(inbound);
        let received = Arc::new(AtomicBool::new(false));
        let peer = Peer {
            net,
            xart,
            greeting: Vec::new(),
            received: Arc::clone(&received),
        };
        let (client, worker) = channel();
        let (tx, rx) = mpsc::sync_channel(1);
        let pump = std::thread::spawn(move || {
            let store = XartStore::new(std::path::Path::new("."), [1; 16], false);
            worker.pump(peer, LOCAL, 71, store, tx)
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for i in 1..=3 {
            let (mut socket, mut ready) = client.connect().unwrap();
            ready.set_read_timeout(Duration::from_secs(2)).unwrap();
            assert!(!ready.wait_readable(Duration::from_millis(2)).unwrap());
            let input = vec![i; CHUNK + 700];
            socket.write_all(&input).unwrap();
            assert!(ready.wait_readable(Duration::from_secs(2)).unwrap());
            let mut output = vec![0; input.len()];
            socket.read_exact(&mut output).unwrap();
            assert!(output == input);
        }
        assert!(received.load(Ordering::Acquire));
        client.stop();
        pump.join().unwrap().unwrap();
        assert!(client.connect().is_err());
    }
}
