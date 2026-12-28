//! The work with the fingerprint sensor: up to three people, each with up to two fingers. Nothing
//! here knows a Windows password or changes the Windows biometric subsystem.
mod change;
pub(crate) mod pair;
pub mod serve;
#[cfg(test)]
mod simulated;
mod startup;
mod work;
use crate::{
    factory::FactoryData,
    link::broker::{self, Broker},
    pnp::Bridge,
    sensor::RequestIds,
    sep::lease,
    vault::Vault,
    winusb::{Function, Interface},
};
use pair::Id;
use serve::Port;
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use t1_bridge::{
    control::{
        ControlError, SessionBiometricTransport, ensure_fdr_calibration_loaded, read_module_serial,
    },
    live_operation::{LiveBridgeOperation, LivePolicyRetryRuntime, bridge_command_native_status},
    policy::BiometricUserId,
    session::BridgeXpcSession,
    user_workflow::{UserWorkflowError, list_user_identities},
};
use work::{Outcome, Reader, Work};

// This is the protocol's one fixed biometric UID. All fingers are saved under it. Whose they
// are stands in this program's own record, see `pair`.
const USER: i64 = 501;
/// The most people, fingers for one of them, and fingers for all together. Two people with two
/// fingers each leave room for a third person. The T1's list of fingers has no more than five
/// places.
pub const PEOPLE: usize = 3;
pub const EACH: usize = 2;
pub const FINGERS: usize = 5;
pub(crate) type Result<T> = std::result::Result<T, Step>;
/// The numbers are in the log. So the ones that are no longer used keep their place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Step {
    Starting = 1,
    Owner,
    Store,
    Network,
    Sep,
    Open,
    Client,
    Module,
    Calibration,
    ReadIdentities,
    Occupied,
    BadPair,
    Incomplete,
    Missing,
    Bootstrap,
    Relay,
    Authorize,
    Select,
    UserState,
    BindEmpty,
    SystemPolicy,
    UserPolicy,
    Reserve,
    Capture,
    Save,
    UserExport,
    UserSave,
    UserFinish,
    MasterExport,
    MasterSave,
    MasterFinish,
    Commit,
    Confirm,
    Reassert,
    LoadMaster,
    LoadUser,
    CheckLock,
    Reacquire,
    Match,
    Rejected,
    Cancelled,
    TimedOut,
    Teardown,
    Matched,
    Restoring,
    Internal,
    Usb,
    Approved,
    InspectInterrupted,
    Interrupted,
    NoInterruption,
    StagedSave,
    /// An armed session, or one that tidied up, ended normally. Never means a match.
    Served,
    /// The network link to the T1 did not come up. Nothing was asked of its security chip.
    /// The detail is how far it got, see `direct::Phase`.
    Link,
    /// Waits for the new finger once, to see that it is not saved yet.
    Known,
    /// It is saved already. Nothing new was saved.
    Duplicate,
    /// No room for one more finger, or for one more person. With a detail, the T1 said no by itself.
    Full,
    /// This person has as many fingers as one can have. The sensor was not used.
    Listed,
    /// The new finger was not recognized in any of the checks, so it was not kept.
    Unconfirmed,
    /// A finger that belongs to nobody is taken out of the T1.
    Remove,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Save a finger for the person with this SID.
    Enroll(String),
    /// Take out the fingers that belong to nobody, after a person or a finger was removed.
    Tidy,
    /// Arm once, then one ticketed scan at a time.
    Serve,
}
pub struct Progress {
    pub mode: Mode,
    ticket: AtomicU64,
    revoked: AtomicU64,
    begun: Instant,
    marks: std::sync::Mutex<Vec<(&'static str, Instant)>>,
    pub step: std::sync::Mutex<Step>,
    pub level: AtomicU8,
    pub cancel: AtomicBool,
    /// The new finger is on the disk, with its owner.
    pub saved: AtomicBool,
    pub detail: AtomicU8,
    /// How many fingers the T1 can hold, by its own account. 0 if it did not say.
    pub room: AtomicU8,
    /// The answer is certain, but the T1 had trouble after it.
    uneasy: AtomicBool,
}
impl Progress {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            ticket: AtomicU64::new(0),
            revoked: AtomicU64::new(0),
            begun: Instant::now(),
            marks: std::sync::Mutex::default(),
            step: std::sync::Mutex::new(Step::Starting),
            level: AtomicU8::new(0),
            cancel: AtomicBool::new(false),
            saved: AtomicBool::new(false),
            detail: AtomicU8::new(0),
            room: AtomicU8::new(0),
            uneasy: AtomicBool::new(false),
        }
    }

    /// Withdraw one scan and every earlier one. A later ticket is unaffected,
    /// so a late cancellation cannot stop a newer request.
    pub fn revoke(&self, ticket: u64) {
        self.revoked.fetch_max(ticket, Ordering::AcqRel);
    }
    fn begin_scan(&self, ticket: u64) {
        self.detail.store(0, Ordering::Release);
        self.ticket.store(ticket, Ordering::Release);
    }
    fn end_scan(&self) {
        self.ticket.store(0, Ordering::Release);
    }
    fn scan_revoked(&self) -> bool {
        let ticket = self.ticket.load(Ordering::Acquire);
        ticket != 0 && self.revoked.load(Ordering::Acquire) >= ticket
    }
    /// Note that one part of the work has just ended.
    pub(crate) fn mark(&self, what: &'static str) {
        let mut marks = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        if marks.len() < 60 {
            marks.push((what, Instant::now()));
        }
    }
    /// How long each part took, in milliseconds and in order. For the log.
    pub fn timing(&self) -> String {
        let marks = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        let mut before = self.begun;
        let mut parts = Vec::new();
        for (what, at) in marks.iter() {
            parts.push(format!("{what} {}", (*at - before).as_millis()));
            before = *at;
        }
        match self.room.load(Ordering::Acquire) {
            0 => (),
            room => parts.push(format!("the T1 has room for {room}")),
        }
        parts.join(", ")
    }
    pub fn update(&self, s: Step) {
        *self.step.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }
    pub fn code(&self, s: Step) -> u32 {
        ((self.saved.load(Ordering::Acquire) as u32) << 16)
            | ((s as u32) << 8)
            | u32::from(self.detail.load(Ordering::Acquire))
    }
    fn protocol_failure(&self, code: Option<i64>, step: Step) -> Step {
        let detail = code.map(|n| n.unsigned_abs() as u8).unwrap_or(254);
        self.detail.store(detail, Ordering::Release);
        step
    }
    fn native_failure(&self, rc: i32, step: Step) -> Step {
        self.detail
            .store(rc.unsigned_abs().min(255) as u8, Ordering::Release);
        if rc == -103 {
            Step::Cancelled
        } else if rc == -109 {
            Step::Teardown
        } else {
            step
        }
    }
}
struct Session<'a> {
    vault: &'a Vault,
    progress: &'a Progress,
    device: &'a Interface,
    network: &'a Broker,
    factory: &'a FactoryData,
    port: Option<&'a Port>,
    /// The T1 accepted the saved keys in the last session. Nothing arms the
    /// sensor before that.
    accepted: Cell<bool>,
}
impl Session<'_> {
    fn cancelled(&self) -> bool {
        self.stopping() || self.progress.scan_revoked()
    }
    fn check(&self) -> Result<()> {
        if self.network.failed() {
            Err(Step::Network)
        } else if self.cancelled() {
            Err(Step::Cancelled)
        } else {
            Ok(())
        }
    }
    fn run(&self, doubt: bool) -> Result<()> {
        match &self.progress.mode {
            Mode::Enroll(who) => change::enroll(self, self.vault, self.progress, who),
            Mode::Tidy => change::tidy(self, self.vault, self.progress),
            Mode::Serve => {
                let port = self.port.ok_or(Step::Internal)?;
                serve::serve(self, self.vault, self.progress, port, doubt)
            }
        }
    }
}
impl Reader for Session<'_> {
    fn stopping(&self) -> bool {
        self.progress.cancel.load(Ordering::Acquire) || self.network.failed()
    }
    fn wait(&self, time: Duration) {
        thread::sleep(time);
    }
    fn missing(&self) -> bool {
        let detail = self.progress.detail.load(Ordering::Acquire);
        let missing = !self.accepted.get() && serve::says_missing(detail);
        if missing {
            self.progress.detail.store(0, Ordering::Release);
            self.progress.mark("missing");
        }
        missing
    }
    fn keys(&self, stage: startup::Stage) -> Result<()> {
        let out = startup::run(
            self.progress,
            stage,
            || self.check(),
            thread::sleep,
            |task| {
                lease::run(
                    self.device,
                    self.vault,
                    task,
                    &|| self.cancelled(),
                    &mut |_| false,
                )
            },
        );
        // The number of these in the log is the number of loads.
        self.progress.mark("keys");
        out
    }
    fn live(&self) -> Result<Vec<Id>> {
        let uid = BiometricUserId::new(USER).map_err(|_| Step::Owner)?;
        let (io, _ready) = self.network.connect().map_err(|_| Step::Open)?;
        let mut session = BridgeXpcSession::connect(io, "t1-touchid").map_err(|_| Step::Open)?;
        let mut client = SessionBiometricTransport::new(&mut session, RequestIds::default());
        client.select_client_version().map_err(|_| Step::Client)?;
        let serial = read_module_serial(&mut client).map_err(|_| Step::Module)?;
        self.factory
            .select(&serial)
            .map_err(|_| Step::Calibration)?;
        match list_user_identities(&mut client, uid) {
            Ok(live) => Ok(pair::ids(&live)),
            Err(UserWorkflowError::Transport(e)) => {
                let status = bridge_command_native_status(&e);
                Err(self.progress.protocol_failure(status, Step::ReadIdentities))
            }
            Err(_) => Err(Step::ReadIdentities),
        }
    }
    fn session(&self, work: Work<'_>) -> Result<Outcome> {
        self.accepted.set(false);
        self.check()?;
        let uid = BiometricUserId::new(USER).map_err(|_| Step::Owner)?;
        self.progress.update(Step::Calibration);
        let (io, readiness) = self.network.connect().map_err(|_| Step::Open)?;
        let mut session = BridgeXpcSession::connect(io, "t1-touchid").map_err(|_| Step::Open)?;
        let mut client = SessionBiometricTransport::new(&mut session, RequestIds::default());
        client.select_client_version().map_err(|_| Step::Client)?;
        let serial = read_module_serial(&mut client).map_err(|_| Step::Module)?;
        let record = self
            .factory
            .select(&serial)
            .map_err(|_| Step::Calibration)?;
        ensure_fdr_calibration_loaded(&mut client, record.as_bytes()).map_err(|e| match e {
            ControlError::Transport(e) => self
                .progress
                .protocol_failure(bridge_command_native_status(&e), Step::Calibration),
            _ => Step::Calibration,
        })?;
        drop(record);
        let mut operation = Some(LiveBridgeOperation::new(client, readiness));
        let mut result = None;
        self.progress.update(Step::Authorize);
        let cancelled = || self.cancelled();
        // A part of the work can have less time than the whole.
        let end = Cell::new(None);
        let late = || end.get().is_some_and(|end| Instant::now() >= end);
        let lease_result = lease::run(
            self.device,
            self.vault,
            work.task(),
            &cancelled,
            &mut |credential| {
                self.accepted.set(true);
                result = Some((|| -> Result<Outcome> {
                    let (t, events) = operation
                        .take()
                        .ok_or(Step::Internal)?
                        .into_adapters(work.time(), || cancelled() || late())
                        .map_err(|_| Step::Internal)?;
                    work::Session {
                        t,
                        events,
                        retry: LivePolicyRetryRuntime::new(),
                        uid,
                        credential,
                        store: self.vault,
                        progress: self.progress,
                        check: &|| self.check(),
                        limit: &|time| end.set(Some(Instant::now() + time)),
                        armed: &|| {
                            if let Some(port) = self.port {
                                let ticket = self.progress.ticket.load(Ordering::Acquire);
                                port.send(serve::Event::Touch(ticket));
                            }
                        },
                    }
                    .run(work)
                })());
                result.as_ref().is_some_and(|r| r.is_ok())
            },
        );
        if let Err(status) = lease_result {
            // A callback failure is distinct from a native teardown failure.
            if status == -110
                && let Some(Err(step)) = result
            {
                return Err(step);
            }
            return Err(self.progress.native_failure(status, Step::Authorize));
        }
        result.ok_or(Step::Internal)?
    }
}
fn open(progress: &Progress) -> Result<Vault> {
    let create = matches!(progress.mode, Mode::Enroll(_));
    Vault::open(create).map_err(|e| {
        progress.detail.store(e as u8 + 1, Ordering::Release);
        Step::Store
    })
}
/// Validate existing records before temporarily taking the Touch Bar
/// offline. The workflow rechecks them once it owns the device too.
pub(crate) fn preflight(progress: &Progress) -> Result<()> {
    let vault = open(progress)?;
    match &progress.mode {
        Mode::Enroll(who) => change::allowed(&vault, who),
        Mode::Tidy | Mode::Serve => serve::committed(&vault),
    }
    .map(drop)
}
pub(crate) fn run(
    t1: Bridge,
    factory: FactoryData,
    progress: &Progress,
    port: Option<Port>,
) -> Step {
    let result = (|| -> Result<()> {
        progress.update(Step::Store);
        let store = Arc::new(open(progress)?);
        if progress.cancel.load(Ordering::Acquire) {
            return Err(Step::Cancelled);
        }
        let sep = Interface::open(&t1, Function::Sep).map_err(|_| Step::Sep)?;
        progress.update(Step::Network);
        let (network, worker) = broker::channel();
        let (tx, rx) = mpsc::sync_channel(1);
        let v = Arc::clone(&store);
        let reached = Arc::new(AtomicU8::new(0));
        let phase = Arc::clone(&reached);
        let pump = thread::Builder::new()
            .name("T1 private USB".into())
            .spawn(move || crate::direct::serve(t1, worker, v, tx, &phase))
            .map_err(|_| Step::Link)?;
        // The security chip can still say something after a session has ended. The next one
        // would take that for its first answer. Meanwhile the network link comes up.
        if sep.drain(0x4400, Duration::from_millis(50)) > 0 {
            progress.mark("late");
        }
        let linked = rx.recv_timeout(Duration::from_secs(8));
        progress.mark("link");
        let outcome = match linked {
            Ok(()) => Session {
                vault: &store,
                progress,
                device: &sep,
                network: &network,
                factory: &factory,
                port: port.as_ref(),
                accepted: Cell::new(false),
            }
            .run(serve::begin()),
            Err(_) => Err(Step::Link),
        };
        network.stop();
        let closed = pump.join().is_ok_and(|r| r.is_ok());
        if outcome == Err(Step::Link) {
            let phase = reached.load(Ordering::Acquire);
            progress.detail.store(phase, Ordering::Release);
        }
        let clean = match outcome {
            Ok(()) => true,
            Err(step) => ANSWERS.contains(&step),
        };
        serve::settle(closed && clean && !progress.uneasy.load(Ordering::Acquire));
        outcome?;
        if !closed {
            return Err(Step::Network);
        }
        Ok(())
    })();
    let done = match progress.mode {
        Mode::Enroll(_) => Step::Matched,
        Mode::Tidy | Mode::Serve => Step::Served,
    };
    result.err().unwrap_or(done)
}
/// These are answers too, for example that a finger is not recognized. The T1 is as it should be
/// after them, if its session closed.
pub(crate) const ANSWERS: [Step; 9] = [
    Step::Served,
    Step::Matched,
    Step::Rejected,
    Step::Cancelled,
    Step::TimedOut,
    Step::Duplicate,
    Step::Full,
    Step::Listed,
    Step::Unconfirmed,
];
/// Whose fingers are saved: one SID for each finger, in the order in which they were saved. An
/// error means that the record is damaged.
pub fn fingers(vault: &Vault) -> std::result::Result<Vec<String>, Step> {
    Ok(pair::Saved::read(vault)?.fingers())
}
/// This person's fingers open nothing any more. On the disk when it returns. `Mode::Tidy` takes
/// them out of the T1 later.
pub fn disown(vault: &Vault, who: &str) -> std::result::Result<(), Step> {
    pair::disown(vault, who, None)
}
/// The same for one of this person's two fingers: 1 is the one that was saved first. The last
/// finger goes only together with the person.
pub fn disown_finger(vault: &Vault, who: &str, number: u8) -> std::result::Result<(), Step> {
    pair::disown(vault, who, Some(number))
}
