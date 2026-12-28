//! A T1 in memory, and tests that stop the work with it at every point. It behaves like the real
//! one as far as that is known. Its list of fingers is gone after a power-off. Its two exports
//! belong together, and once a newer master was finished it refuses an older one. Whether it takes
//! a newer one that was not finished is not known, so it can do both.
use super::{
    Mode, Progress, Result, Step, change,
    pair::{self, Id, Saved},
    serve::{self, Answer, Event, Port},
    startup::Stage,
    work::{self, Outcome, Reader, Work},
};
use crate::{
    old,
    vault::{self, Failure, Record, Secret, Store},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    convert::Infallible,
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};
use t1_bridge::{
    commands::CommandPacket,
    control::BiometricTransport,
    enroll_workflow::{EnrollmentEvent, EnrollmentEventSource},
    match_workflow::{MatchEvent, MatchEventSource},
    mesa::{
        MESA_ENROLLMENT_COMPLETE, MESA_ENROLLMENT_STATUS, MESA_MATCH_RESULT,
        MESA_MATCH_RESULT_V1_SIZE, MESA_SERVICE_MESSAGE, ServiceStatusEvent,
    },
    policy::BiometricUserId,
    policy_workflow::UserPolicyRetryRuntime,
};

const USER: u32 = 501;
const MASTER: u32 = u32::MAX;
const A: &str = "S-1-5-21-1-2-3-1001";
const B: &str = "S-1-5-21-1-2-3-1002";
const C: &str = "S-1-5-21-1-2-3-1003";
/// A finger that nobody saves.
const STRANGER: u8 = 99;

#[derive(Clone, Copy)]
enum Touch {
    Finger(u8),
    /// Placed so badly that it cannot be recognized.
    Badly,
    /// Nobody comes until the time is up.
    Nobody,
    /// This program wants to stop instead.
    Stop,
    /// The same, but the T1 was done with this finger just then.
    Late(u8),
}
#[derive(Default)]
enum Running {
    #[default]
    Nothing,
    Match,
    Enroll {
        finger: Option<u8>,
        touches: u64,
        go: bool,
    },
}
/// Everything that a power-off clears.
#[derive(Default)]
struct Loaded {
    keys: bool,
    active: Option<u32>,
    /// The number of the user's export that belongs to the master.
    master: Option<u32>,
    bound: bool,
    secure: bool,
    fingers: Vec<(Id, u8)>,
    user_policy: [i32; 4],
    system_policy: [i32; 4],
    export: Option<(u32, Vec<u8>)>,
    user_done: Option<Vec<u8>>,
    running: Running,
    /// Since the present session began.
    restored: bool,
}
#[derive(Default)]
struct T1 {
    loaded: Loaded,
    /// The number of the newest master that was finished.
    finished: u32,
    numbers: u32,
    room: u32,
    /// How many it really takes for one user, whatever it says.
    most: usize,
    /// What it says to one more.
    refusal: i64,
    /// Take no master that is newer than the finished one.
    strict: bool,
    /// Take no master at all, for example because the anti-replay record cannot be read.
    deaf: bool,
    /// Refuse to take a finger out.
    stubborn: bool,
    /// Let go of the fingers whenever a session begins that may change them.
    forgetful: bool,
    /// The present session may change them.
    changing: bool,
    log: Vec<u16>,
    /// Which users were selected, in this order.
    selected: Vec<u32>,
}
fn number(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn numbers<const N: usize>(b: &[u8]) -> [i32; N] {
    std::array::from_fn(|i| number(&b[4 * i..]) as i32)
}
fn bytes(n: impl IntoIterator<Item = i32>) -> Vec<u8> {
    n.into_iter().flat_map(i32::to_le_bytes).collect()
}
impl T1 {
    fn new_number(&mut self) -> u32 {
        self.numbers += 1;
        self.numbers
    }
    /// `next` is the unfinished save on the disk: the T1 must not hear that something is saved
    /// before it is.
    fn command(
        &mut self,
        code: u16,
        body: &[u8],
        next: &[u8],
    ) -> std::result::Result<Vec<u8>, i64> {
        self.log.push(code);
        let quiet = matches!(self.loaded.running, Running::Nothing);
        assert!(quiet || matches!(code, 0x0c | 0x0e), "{code:x} while busy");
        let new = if code == 0x3d { self.new_number() } else { 0 };
        let now = &mut self.loaded;
        let selected = now.active == Some(USER) && now.secure;
        let done = Ok(Vec::new());
        match code {
            0x03 => {
                assert!(selected && self.changing && now.fingers.len() < 5);
                if now.fingers.len() >= self.most {
                    return Err(self.refusal);
                }
                assert_eq!(number(&body[4..]), USER);
                assert!(now.system_policy == [1; 4] && now.user_policy[..3] == [1; 3]);
                now.running = Running::Enroll {
                    finger: None,
                    touches: 0,
                    go: true,
                };
                done
            }
            0x04 => {
                // After loading them in the same session a scan may never hear of a finger. For a
                // change T1Bridge does it all the same.
                assert!(now.secure && (!now.restored || self.changing));
                assert!(!now.fingers.is_empty());
                assert_eq!(number(&body[4..]), USER);
                now.running = Running::Match;
                done
            }
            0x0c => {
                now.running = Running::Nothing;
                done
            }
            0x0d => {
                assert!(selected && number(body) == USER);
                let place = now.fingers.iter().position(|f| f.0 == body[4..20]);
                match place {
                    Some(at) if !self.stubborn => {
                        now.fingers.remove(at);
                        done
                    }
                    _ => Err(5),
                }
            }
            0x0e => {
                let Running::Enroll { go, .. } = &mut now.running else {
                    panic!("nothing to go on with");
                };
                assert!(!std::mem::replace(go, true));
                done
            }
            0x27 => Ok(vec![0; 4]),
            0x28 => {
                let mut info = vec![0; 23];
                info[0] = 1;
                info[4..8].copy_from_slice(&self.room.to_le_bytes());
                info[22] = 1;
                Ok(info)
            }
            0x2e => Ok(bytes(now.user_policy.into_iter().chain(now.user_policy))),
            0x2f => {
                now.user_policy = numbers(&body[4..]);
                done
            }
            0x31 => {
                now.active = Some(number(body));
                self.selected.push(number(body));
                if number(body) == USER {
                    // The real one lets go of the fingers that it has loaded.
                    now.fingers.clear();
                    now.secure = now.bound;
                }
                done
            }
            0x3c => {
                let master = i32::from(now.master.is_some());
                let user = if now.secure { 3 } else { 0 };
                Ok(bytes([MASTER as i32, master, USER as i32, user]))
            }
            0x3d => {
                let mut blob = vec![if number(body) == USER { b'U' } else { b'M' }];
                blob.extend(new.to_le_bytes());
                if number(body) == USER {
                    assert!(selected);
                    for (id, finger) in &now.fingers {
                        blob.extend(id);
                        blob.push(*finger);
                    }
                } else {
                    let user = now.user_done.as_ref().expect("the user comes first");
                    blob.extend(&user[1..5]);
                }
                let size = blob.len() as u32;
                now.export = Some((number(body), blob));
                Ok(size.to_le_bytes().to_vec())
            }
            0x3e => {
                let (user, blob) = now.export.as_ref().unwrap();
                assert_eq!(*user, number(body));
                Ok(blob.clone())
            }
            0x3f => {
                let (user, blob) = now.export.take().unwrap();
                assert_eq!(user, number(body));
                if user == USER {
                    assert!(next.ends_with(&blob), "not saved yet");
                    now.user_done = Some(blob);
                } else {
                    let both = [now.user_done.take().unwrap(), blob.clone()].concat();
                    assert!(next.ends_with(&both), "not saved yet");
                    self.finished = number(&blob[1..]);
                    now.master = Some(number(&blob[5..]));
                }
                done
            }
            0x40 if body[0] == b'M' => {
                assert!(now.active == Some(MASTER) && now.fingers.is_empty());
                let newest = number(&body[1..]);
                if self.deaf || newest < self.finished || (self.strict && newest > self.finished) {
                    return Err(726);
                }
                now.master = Some(number(&body[5..]));
                now.secure = false;
                now.restored = true;
                done
            }
            0x40 => {
                if now.master != Some(number(&body[1..])) {
                    return Err(726);
                }
                let fingers = body[5..].chunks(17);
                now.fingers = fingers
                    .map(|f| (f[..16].try_into().unwrap(), f[16]))
                    .collect();
                // This selects the user too.
                now.active = Some(USER);
                now.secure = true;
                done
            }
            0x42 => {
                assert_eq!(number(body), USER);
                let one = |f: &(Id, u8)| [&USER.to_le_bytes()[..], &f.0].concat();
                Ok(now.fingers.iter().flat_map(one).collect())
            }
            0x43 => Ok(bytes([-1; 3].into_iter().chain(now.system_policy))),
            0x44 => {
                now.system_policy = numbers(&body[12..]);
                done
            }
            0x48 => {
                assert!(now.fingers.is_empty());
                (now.secure, now.bound) = (false, true);
                done
            }
            _ => panic!("{code:x} is not for this program"),
        }
    }
}

type Removal = fn(&Simulated) -> Result<()>;
/// The T1, the disk, and the moment when something goes wrong.
struct Simulated {
    t1: RefCell<T1>,
    disk: RefCell<Vec<(Record, Vec<u8>)>>,
    touches: RefCell<VecDeque<Touch>>,
    /// Commands and saves so far.
    steps: Cell<usize>,
    reads: Cell<usize>,
    /// This one of them does not work.
    bad_read: Cell<usize>,
    trouble: Cell<Option<Trouble>>,
    dead: Cell<bool>,
    /// The connection to the T1 is broken, until the next one is made.
    broken: Cell<bool>,
    stopping: Cell<bool>,
    key_loads: Cell<usize>,
    /// Someone removes a person or a finger while that command is sent.
    removal: Cell<Option<(usize, Removal)>>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Trouble {
    at: usize,
    /// It was done, and only the answer is lost.
    done: bool,
    who: Stops,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stops {
    /// Only this one thing did not work.
    Nobody,
    /// This program was ended right there.
    Program,
    /// The T1 lost its power, for example in sleep. The session with it is over.
    T1,
}
struct Lost;
impl Simulated {
    fn new() -> Self {
        let t1 = T1 {
            room: 5,
            most: 5,
            refusal: -7,
            ..T1::default()
        };
        Self {
            t1: t1.into(),
            disk: RefCell::default(),
            touches: RefCell::default(),
            steps: Cell::new(0),
            reads: Cell::new(0),
            bad_read: Cell::new(0),
            trouble: Cell::new(None),
            dead: Cell::new(false),
            broken: Cell::new(false),
            stopping: Cell::new(false),
            key_loads: Cell::new(0),
            removal: Cell::new(None),
        }
    }
    /// With a finger of each of these: 1, 2 and so on. Someone can be in it twice.
    fn with(people: &[&str]) -> Self {
        let this = Self::new();
        for (who, finger) in people.iter().zip(1..) {
            assert_eq!(this.enroll(who, &[Touch::Finger(finger); 3]), Ok(()));
        }
        this
    }
    /// Everything that this program does outside of itself goes through here.
    fn step<V>(&self, what: impl FnOnce() -> V) -> std::result::Result<V, Lost> {
        if self.dead.get() {
            return Err(Lost);
        }
        self.steps.set(self.steps.get() + 1);
        let trouble = self.trouble.get().filter(|t| t.at == self.steps.get());
        let Some(trouble) = trouble else {
            return Ok(what());
        };
        if trouble.done {
            what();
        }
        match trouble.who {
            Stops::Nobody => (),
            Stops::Program => self.dead.set(true),
            Stops::T1 => {
                self.t1.borrow_mut().loaded = Loaded::default();
                self.broken.set(true);
            }
        }
        Err(Lost)
    }
    /// The program starts again, after a power-off or not.
    fn again(&self, power_off: bool) {
        self.dead.set(false);
        self.trouble.set(None);
        let loaded = &mut self.t1.borrow_mut().loaded;
        loaded.running = Running::Nothing;
        if power_off {
            *loaded = Loaded::default();
        }
    }
    fn run(&self, mode: Mode, touches: &[Touch]) -> Run<'_> {
        *self.touches.borrow_mut() = touches.iter().copied().collect();
        self.stopping.set(false);
        Run {
            t1: self,
            progress: Progress::new(mode),
            missing: Cell::new(false),
        }
    }
    fn enroll(&self, who: &str, touches: &[Touch]) -> Result<()> {
        // The first finger is not looked for first.
        let first =
            self.t1.borrow().loaded.fingers.is_empty() && self.disk(Record::Pair).is_empty();
        let run = self.run(Mode::Enroll(who.into()), &touches[usize::from(first)..]);
        let out = change::enroll(&run, self, &run.progress, who);
        assert_eq!(run.progress.saved.load(Ordering::Acquire), out.is_ok());
        out
    }
    fn tidy(&self) -> Result<()> {
        let run = self.run(Mode::Tidy, &[]);
        change::tidy(&run, self, &run.progress)
    }
    /// An ordinary start of the service, and one touch.
    fn touch(&self, finger: u8) -> Result<Answer> {
        let (ask, requests) = mpsc::channel();
        let (events, answers) = mpsc::channel();
        ask.send(1).unwrap();
        drop(ask);
        let run = self.run(Mode::Serve, &[Touch::Finger(finger)]);
        let port = Port::new(requests, events);
        serve::serve(&run, self, &run.progress, &port, false)?;
        let mut answers = answers.try_iter().filter_map(|e| match e {
            Event::Answer(1, answer) => Some(answer),
            _ => None,
        });
        answers.next().ok_or(Step::Internal)
    }
    fn disk(&self, which: Record) -> Vec<u8> {
        let disk = self.disk.borrow();
        let found = disk.iter().find(|r| r.0 == which);
        found.map_or(Vec::new(), |r| r.1.clone())
    }
    /// The owners of the saved fingers.
    fn owners(&self) -> Vec<String> {
        Saved::read(self).ok().unwrap().fingers()
    }
    fn fingers(&self) -> Vec<u8> {
        let t1 = self.t1.borrow();
        t1.loaded.fingers.iter().map(|f| f.1).collect()
    }
    fn commands(&self) -> Vec<u16> {
        std::mem::take(&mut self.t1.borrow_mut().log)
    }
    /// Each of these opens the account of its owner, and nothing else does.
    fn expect(&self, owners: &[(u8, &str)], about: &dyn std::fmt::Debug) {
        for finger in [1, 2, 3, 4, 5, STRANGER] {
            let owner = owners.iter().find(|o| o.0 == finger);
            let expected = owner.map_or(Answer::Rejected, |o| Answer::Matched(o.1.into()));
            let expected = if owners.is_empty() {
                Err(Step::Missing)
            } else {
                Ok(expected)
            };
            assert_eq!(self.touch(finger), expected, "{finger} after {about:?}");
        }
    }
}
impl Store for Simulated {
    fn load(&self, which: Record) -> vault::Result<Option<Secret>> {
        self.reads.set(self.reads.get() + 1);
        if self.dead.get() || self.reads.get() == self.bad_read.get() {
            return Err(Failure::Unreadable);
        }
        let found = self.disk(which);
        Ok((!found.is_empty()).then_some(Secret(found)))
    }
    fn save(&self, which: Record, data: &[u8]) -> vault::Result<()> {
        assert!(!matches!(which, Record::Owner));
        let save = || {
            let disk = &mut *self.disk.borrow_mut();
            disk.retain(|r| r.0 != which);
            disk.push((which, data.to_vec()));
        };
        self.step(save).map_err(|_| Failure::Write)
    }
    fn delete(&self, which: Record) -> vault::Result<()> {
        assert_eq!(which, Record::Next);
        self.step(|| self.disk.borrow_mut().retain(|r| r.0 != which))
            .map_err(|_| Failure::Write)
    }
}
struct Run<'a> {
    t1: &'a Simulated,
    progress: Progress,
    missing: Cell<bool>,
}
impl Reader for Run<'_> {
    fn keys(&self, stage: Stage) -> Result<()> {
        if stage == Stage::Bootstrap {
            assert!(self.t1.disk(Record::Keybag).is_empty());
            return Store::save(self.t1, Record::Keybag, b"keys").map_err(|_| Step::Bootstrap);
        }
        assert!(!self.t1.disk(Record::Keybag).is_empty());
        self.t1.key_loads.set(self.t1.key_loads.get() + 1);
        self.t1
            .step(|| self.t1.t1.borrow_mut().loaded.keys = true)
            .map_err(|_| Step::Relay)
    }
    fn live(&self) -> Result<Vec<Id>> {
        let list = || {
            self.t1
                .t1
                .borrow()
                .loaded
                .fingers
                .iter()
                .map(|f| f.0)
                .collect()
        };
        self.t1.step(list).map_err(|_| Step::ReadIdentities)
    }
    fn session(&self, work: Work<'_>) -> Result<Outcome> {
        if self.stopping() {
            return Err(Step::Cancelled);
        }
        self.t1.broken.set(false);
        {
            let t1 = &mut *self.t1.t1.borrow_mut();
            t1.changing = matches!(work, Work::Enroll { .. } | Work::Tidy);
            let loaded = &mut t1.loaded;
            if t1.changing && t1.forgetful {
                loaded.fingers.clear();
                loaded.secure = false;
            }
            loaded.restored = false;
            self.missing.set(!loaded.keys);
        }
        if self.missing.get() || self.t1.dead.get() {
            return Err(Step::Authorize);
        }
        let out = work::Session {
            t: Wire(self.t1),
            events: Sensor(self.t1),
            retry: Patient,
            uid: BiometricUserId::new(USER.into()).unwrap(),
            credential: &[9; 16],
            store: self.t1,
            progress: &self.progress,
            check: &|| {
                if self.stopping() {
                    Err(Step::Cancelled)
                } else {
                    Ok(())
                }
            },
            limit: &|_| (),
            armed: &|| (),
        }
        .run(work);
        // Whatever still runs ends with the session.
        self.t1.t1.borrow_mut().loaded.running = Running::Nothing;
        out
    }
    fn missing(&self) -> bool {
        self.missing.get()
    }
    fn stopping(&self) -> bool {
        self.t1.stopping.get()
    }
    fn wait(&self, _: Duration) {}
}
struct Patient;
impl UserPolicyRetryRuntime<i64> for Patient {
    type WaitError = Infallible;
    fn native_status(&self, error: &i64) -> Option<i64> {
        (*error != 0).then_some(*error)
    }
    fn wait(&mut self, _: Duration) -> std::result::Result<(), Infallible> {
        Ok(())
    }
}
struct Wire<'a>(&'a Simulated);
impl BiometricTransport for Wire<'_> {
    type Error = i64;
    fn execute(&mut self, packet: &CommandPacket) -> std::result::Result<Vec<u8>, i64> {
        if self.0.broken.get() {
            return Err(0);
        }
        let request = packet.request();
        let code = u16::from_le_bytes(request[2..4].try_into().unwrap());
        if let Some((at, remove)) = self.0.removal.get()
            && at == self.0.steps.get() + 1
        {
            self.0.removal.set(None);
            remove(self.0).unwrap();
            return self.execute(packet);
        }
        let next = self.0.disk(Record::Next);
        let send = || self.0.t1.borrow_mut().command(code, &request[8..], &next);
        let answer = self.0.step(send).unwrap_or(Err(0))?;
        assert!(answer.len() <= packet.response_capacity());
        Ok(answer)
    }
}
struct Sensor<'a>(&'a Simulated);
fn event(status: u32, value: u64, payload: &[u8]) -> ServiceStatusEvent {
    let mut data = vec![0; 8];
    data.extend(status.to_le_bytes());
    data.extend(1u32.to_le_bytes());
    data.extend([0; 8]);
    data.extend(value.to_le_bytes());
    data.extend((payload.len() as u64).to_le_bytes());
    data.extend(payload);
    ServiceStatusEvent {
        service: MESA_SERVICE_MESSAGE,
        data,
        reference_timestamp: 0,
        continuous_time_delta: 0,
    }
}
impl MatchEventSource for Sensor<'_> {
    type Error = Lost;
    fn next_event(&mut self) -> std::result::Result<MatchEvent, Lost> {
        if self.0.dead.get() || self.0.broken.get() {
            return Err(Lost);
        }
        let t1 = self.0.t1.borrow();
        assert!(matches!(t1.loaded.running, Running::Match));
        let mut result = vec![0; MESA_MATCH_RESULT_V1_SIZE];
        result[..4].copy_from_slice(&(-1i32).to_le_bytes());
        match self.0.touches.borrow_mut().pop_front() {
            Some(Touch::Finger(finger)) => {
                let mut fingers = t1.loaded.fingers.iter();
                if let Some((id, _)) = fingers.find(|f| f.1 == finger) {
                    result[..4].copy_from_slice(&USER.to_le_bytes());
                    result[4..20].copy_from_slice(id);
                }
            }
            Some(Touch::Badly) => (),
            Some(Touch::Stop) => {
                self.0.stopping.set(true);
                return Ok(MatchEvent::Cancelled);
            }
            _ => return Ok(MatchEvent::TimedOut),
        }
        Ok(MatchEvent::Callback(event(MESA_MATCH_RESULT, 0, &result)))
    }
}
impl EnrollmentEventSource for Sensor<'_> {
    type Error = Lost;
    fn next_event(&mut self) -> std::result::Result<EnrollmentEvent, Lost> {
        if self.0.dead.get() || self.0.broken.get() {
            return Err(Lost);
        }
        let t1 = &mut *self.0.t1.borrow_mut();
        let new = t1.new_number();
        let mut id = [0xa5; 16];
        id[..4].copy_from_slice(&new.to_le_bytes());
        let Running::Enroll {
            finger,
            touches,
            go,
        } = &mut t1.loaded.running
        else {
            panic!("no enrollment");
        };
        assert!(*go, "the T1 waits for 0x0e");
        if finger.is_none() {
            match self.0.touches.borrow_mut().pop_front() {
                Some(Touch::Finger(one)) => *finger = Some(one),
                Some(Touch::Late(one)) => {
                    self.0.stopping.set(true);
                    t1.loaded.fingers.push((id, one));
                    return Ok(EnrollmentEvent::TimedOut);
                }
                Some(Touch::Stop) => {
                    self.0.stopping.set(true);
                    return Ok(EnrollmentEvent::TimedOut);
                }
                _ => return Ok(EnrollmentEvent::TimedOut),
            }
        }
        *touches += 1;
        if *touches < 4 {
            *go = false;
            let status = event(MESA_ENROLLMENT_STATUS, 100 + *touches * 80, &[]);
            return Ok(EnrollmentEvent::ServiceStatus(status));
        }
        let one = finger.unwrap();
        t1.loaded.fingers.push((id, one));
        t1.loaded.running = Running::Nothing;
        let done = [&USER.to_le_bytes()[..], &id].concat();
        let done = event(MESA_ENROLLMENT_COMPLETE, 0, &done);
        Ok(EnrollmentEvent::ServiceStatus(done))
    }
}

/// What is there before, what happens, and who can sign in after it.
struct Case {
    before: fn() -> Simulated,
    change: fn(&Simulated) -> Result<()>,
    /// These must work whatever happens.
    stay: &'static [(u8, &'static str)],
    /// This one works or not. It is never anyone else's.
    new: Option<(u8, &'static str)>,
}
const CASES: [Case; 9] = [
    // The first person.
    Case {
        before: Simulated::new,
        change: |t1| t1.enroll(A, &[Touch::Finger(1); 3]),
        stay: &[],
        new: Some((1, A)),
    },
    // The first person once more, after a finger that was not confirmed.
    Case {
        before: || {
            let t1 = Simulated::new();
            let out = t1.enroll(A, &[Touch::Badly, Touch::Finger(4), Touch::Stop]);
            assert_eq!(out, Err(Step::Cancelled));
            assert_eq!(t1.fingers(), [4]);
            t1
        },
        change: |t1| t1.enroll(A, &[Touch::Finger(1); 2]),
        stay: &[],
        new: Some((1, A)),
    },
    Case {
        before: || Simulated::with(&[A]),
        change: |t1| t1.enroll(B, &[Touch::Finger(2); 3]),
        stay: &[(1, A)],
        new: Some((2, B)),
    },
    // With a finger that belongs to nobody, in the T1 and in the record.
    Case {
        before: || {
            let t1 = Simulated::with(&[A, B]);
            let left = [Touch::Finger(4), Touch::Finger(4), Touch::Stop];
            assert_eq!(t1.enroll(C, &left), Err(Step::Cancelled));
            assert_eq!(t1.fingers(), [1, 2, 4]);
            t1
        },
        change: |t1| t1.enroll(C, &[Touch::Finger(3); 3]),
        stay: &[(1, A), (2, B)],
        new: Some((3, C)),
    },
    // One of three was removed.
    Case {
        before: || {
            let t1 = Simulated::with(&[A, B, C]);
            pair::disown(&t1, A, None).unwrap();
            t1
        },
        change: |t1| t1.tidy(),
        stay: &[(2, B), (3, C)],
        new: None,
    },
    // Someone is removed, and someone else comes instead.
    Case {
        before: || {
            let t1 = Simulated::with(&[A, B]);
            pair::disown(&t1, B, None).unwrap();
            t1
        },
        change: |t1| t1.enroll(C, &[Touch::Finger(3); 3]),
        stay: &[(1, A)],
        new: Some((3, C)),
    },
    // Someone's second finger.
    Case {
        before: || Simulated::with(&[A, B]),
        change: |t1| t1.enroll(A, &[Touch::Finger(3); 3]),
        stay: &[(1, A), (2, B)],
        new: Some((3, A)),
    },
    // One of someone's two fingers was removed.
    Case {
        before: || {
            let t1 = Simulated::with(&[A, B, A, B, C]);
            pair::disown(&t1, B, Some(1)).unwrap();
            t1
        },
        change: |t1| t1.tidy(),
        stay: &[(1, A), (3, A), (4, B), (5, C)],
        new: None,
    },
    // It is replaced, and there is no other place free.
    Case {
        before: || {
            let t1 = Simulated::with(&[A, B, C, A, B]);
            pair::disown(&t1, A, Some(1)).unwrap();
            t1
        },
        change: |t1| t1.enroll(A, &[Touch::Finger(1); 3]),
        stay: &[(2, B), (3, C), (4, A), (5, B)],
        new: Some((1, A)),
    },
];
impl Case {
    fn owners(&self, t1: &Simulated) -> Vec<(u8, &'static str)> {
        let mut found = t1.owners();
        let new = self.new.filter(|_| found.len() > self.stay.len());
        let owners: Vec<_> = self.stay.iter().copied().chain(new).collect();
        let mut expected: Vec<_> = owners.iter().map(|o| o.1).collect();
        expected.sort_unstable();
        found.sort_unstable();
        assert_eq!(found, expected);
        owners
    }
    /// How many steps it takes, from here.
    fn length(&self) -> usize {
        let t1 = (self.before)();
        let start = t1.steps.get();
        assert_eq!((self.change)(&t1), Ok(()));
        t1.steps.get() - start
    }
    /// Something went wrong. Nobody lost a finger, and the next try works.
    fn after(
        &self,
        t1: &Simulated,
        done: bool,
        power_off: bool,
        strict: bool,
        about: &dyn std::fmt::Debug,
    ) {
        t1.t1.borrow_mut().strict = strict;
        t1.bad_read.set(0);
        if done {
            // Then it must be true.
            let all = self.stay.len() + usize::from(self.new.is_some());
            assert_eq!(self.owners(t1).len(), all);
        }
        t1.again(power_off);
        // The very first finger is in the T1, but nothing is saved: nobody can tell whose it is,
        // until the Mac was shut down.
        if Saved::read(t1).ok().unwrap().is_empty() && !t1.fingers().is_empty() {
            assert_eq!((self.change)(t1), Err(Step::Occupied), "{about:?}");
            assert_eq!(t1.touch(1), Err(Step::Missing));
            t1.again(true);
        }
        for power_off in [false, true] {
            t1.expect(&self.owners(t1), about);
            t1.again(power_off);
        }
        // Once more from what is there now.
        self.finish(t1, about);
    }
    fn finish(&self, t1: &Simulated, about: &dyn std::fmt::Debug) {
        let now = self.owners(t1);
        let expected = match self.new.filter(|_| now.len() > self.stay.len()) {
            None => Ok(()),
            Some(new) if now.iter().filter(|o| o.1 == new.1).count() == 2 => Err(Step::Listed),
            // One more would be allowed, but not the same one.
            Some(_) => Err(Step::Duplicate),
        };
        assert_eq!((self.change)(t1), expected, "{about:?}");
        let all: Vec<_> = self.stay.iter().copied().chain(self.new).collect();
        for power_off in [false, true, true] {
            t1.expect(&all, about);
            assert_eq!(t1.fingers().len(), all.len(), "{about:?}");
            t1.again(power_off);
        }
        assert!(Saved::read(t1).ok().unwrap().next.is_none());
    }
    fn troubles(&self) -> impl Iterator<Item = Trouble> {
        let all = (1..=self.length()).flat_map(|at| [(at, false), (at, true)]);
        all.flat_map(|(at, done)| {
            [Stops::Nobody, Stops::Program, Stops::T1].map(|who| Trouble { at, done, who })
        })
    }
    /// The change, with something going wrong.
    fn with(&self, trouble: Trouble) -> (Simulated, Result<()>) {
        let t1 = (self.before)();
        let at = t1.steps.get() + trouble.at;
        t1.trouble.set(Some(Trouble { at, ..trouble }));
        let out = (self.change)(&t1);
        (t1, out)
    }
}

#[test]
fn a_stop_at_any_point_costs_nobody_a_finger() {
    for (number, case) in CASES.iter().enumerate() {
        for trouble in case.troubles() {
            for power_off in [false, true] {
                for strict in [false, true] {
                    let (t1, out) = case.with(trouble);
                    let done = out.is_ok() && trouble.who != Stops::Program;
                    let about = (number, trouble, power_off, strict);
                    case.after(&t1, done, power_off, strict, &about);
                }
            }
        }
    }
}
#[test]
fn a_file_that_cannot_be_read_once_costs_nobody_a_finger() {
    for (number, case) in CASES.iter().enumerate() {
        let t1 = (case.before)();
        let start = t1.reads.get();
        assert_eq!((case.change)(&t1), Ok(()));
        for at in start + 1..=t1.reads.get() {
            for power_off in [false, true] {
                let t1 = (case.before)();
                t1.bad_read.set(at);
                let done = (case.change)(&t1).is_ok();
                case.after(&t1, done, power_off, true, &(number, at, power_off));
            }
        }
    }
}
#[test]
fn a_second_stop_never_swaps_people() {
    for (number, case) in CASES.iter().enumerate() {
        let length = case.length();
        for first in case.troubles().filter(|t| t.who == Stops::Program) {
            for second in (1 + first.at % 3..=length).step_by(3) {
                for power_off in [false, true] {
                    let (t1, _) = case.with(first);
                    t1.again(power_off);
                    t1.t1.borrow_mut().strict = true;
                    // Complete on the disk, but the T1 did not hear of it. If it stays on, this
                    // one is in use. The next save replaces the one before it. So the T1 may take
                    // none of them after another stop, and everybody needs the password.
                    let newest = t1.disk(Record::Next);
                    let unheard = Saved::read(&t1).ok().unwrap().next.is_some()
                        && number_at_end(&newest) > t1.t1.borrow().finished;
                    let trouble = Trouble {
                        at: t1.steps.get() + second,
                        ..first
                    };
                    t1.trouble.set(Some(trouble));
                    let _ = (case.change)(&t1);
                    t1.again(true);
                    let about = (number, first, second, power_off);
                    let mut stay = case.stay.to_vec();
                    stay.extend(case.new);
                    for (finger, who) in stay {
                        match t1.touch(finger) {
                            Ok(Answer::Matched(owner)) => assert_eq!(owner, who, "{about:?}"),
                            Ok(_) => assert_eq!(Some((finger, who)), case.new, "{about:?}"),
                            Err(Step::Missing) => assert!(case.stay.is_empty(), "{about:?}"),
                            Err(step) => {
                                assert_eq!(step, Step::LoadMaster, "{about:?}");
                                assert!(unheard && !power_off, "{about:?}");
                            }
                        }
                    }
                    let stranger = t1.touch(STRANGER);
                    assert!(!matches!(stranger, Ok(Answer::Matched(_))));
                }
            }
        }
    }
}
/// Every master ends with its own number and that of the user's part.
fn number_at_end(record: &[u8]) -> u32 {
    number(&record[record.len().saturating_sub(8)..])
}
/// What happens if someone removes a person or a finger while a case is running, and which fingers
/// are left.
fn removed_in_the_middle(case: &Case, remove: Removal, expected: Result<()>, left: &[(u8, &str)]) {
    let start = (case.before)().steps.get();
    let mut seen = 0;
    for at in 1..=case.length() {
        for power_off in [false, true] {
            let t1 = (case.before)();
            t1.removal.set(Some((start + at, remove)));
            let out = (case.change)(&t1);
            if t1.removal.take().is_some() {
                continue;
            }
            seen += 1;
            assert_eq!(out, expected, "{at}");
            t1.again(power_off);
            t1.expect(left, &at);
            assert_eq!(t1.tidy(), Ok(()));
            let mut there = t1.fingers();
            there.sort_unstable();
            assert_eq!(there, left.iter().map(|o| o.0).collect::<Vec<_>>());
            assert_eq!(t1.owners().len(), left.len());
        }
    }
    assert!(seen > 40);
}
#[test]
fn someone_removed_in_the_middle_stays_removed() {
    let left = [(1, A), (3, C)];
    removed_in_the_middle(&CASES[3], |t1| pair::disown(t1, B, None), Ok(()), &left);
}
#[test]
fn a_second_finger_does_not_bring_back_who_was_removed_meanwhile() {
    let out = Err(Step::Confirm);
    removed_in_the_middle(&CASES[6], |t1| pair::disown(t1, A, None), out, &[(2, B)]);
    // Someone else's fingers are not in the way.
    let left = [(1, A), (3, A)];
    removed_in_the_middle(&CASES[6], |t1| pair::disown(t1, B, None), Ok(()), &left);
    // Nor is one of them.
    let left = [(1, A), (3, C), (4, A), (5, B)];
    removed_in_the_middle(&CASES[8], |t1| pair::disown(t1, B, Some(1)), Ok(()), &left);
}
#[test]
fn three_people_with_five_fingers() {
    let t1 = Simulated::new();
    let all = [(1, A), (2, B), (3, A), (4, C), (5, B)];
    for (finger, who) in all {
        assert_eq!(t1.enroll(who, &[Touch::Finger(finger); 3]), Ok(()));
    }
    assert_eq!(t1.owners(), [A, B, A, C, B]);
    for power_off in [false, true] {
        t1.expect(&all, &power_off);
        t1.again(power_off);
    }
    let before = t1.steps.get();
    for (who, expected) in [(A, Step::Listed), (B, Step::Listed), (C, Step::Full)] {
        assert_eq!(t1.enroll(who, &[]), Err(expected));
    }
    let fourth = "S-1-5-21-1-2-3-1004";
    assert_eq!(t1.enroll(fourth, &[]), Err(Step::Full));
    for nobody in ["", "S-1-", "Someone", "S-1-5-21\n"] {
        let expected = if nobody == "S-1-" {
            Step::Full
        } else {
            Step::Owner
        };
        assert_eq!(t1.enroll(nobody, &[]), Err(expected), "{nobody}");
    }
    assert_eq!(t1.steps.get(), before, "the T1 was not asked");

    // Three people with one finger each: a second one still goes, a fourth person does not.
    let t1 = Simulated::with(&[A, B, C]);
    assert_eq!(t1.enroll(fourth, &[]), Err(Step::Full));
    assert_eq!(t1.enroll(C, &[Touch::Finger(4); 3]), Ok(()));
    // Two people with two fingers each: a third person always has a place.
    let t1 = Simulated::with(&[A, A, B, B]);
    assert_eq!(t1.enroll(C, &[Touch::Finger(5); 3]), Ok(()));
    t1.expect(&[(1, A), (2, A), (3, B), (4, B), (5, C)], &"third");
}
#[test]
fn one_of_two_fingers_can_go() {
    let t1 = Simulated::with(&[A, B, A]);
    let before = t1.disk.borrow().clone();
    // Never the only one, and only one that is there.
    for (who, number) in [(B, 1), (C, 1), (A, 0), (A, 3)] {
        let out = pair::disown(&t1, who, Some(number));
        assert_eq!(out, Err(Step::Missing), "{number}");
    }
    assert!(before == *t1.disk.borrow());
    // The number is the order in which this person's fingers were saved.
    assert_eq!(pair::disown(&t1, A, Some(2)), Ok(()));
    assert_eq!(t1.owners(), [A, B]);
    t1.expect(&[(1, A), (2, B)], &"one less");
    assert_eq!(pair::disown(&t1, A, Some(1)), Err(Step::Missing));
    // The next one is a second one again, and this time the first one goes.
    assert_eq!(t1.enroll(A, &[Touch::Finger(4); 3]), Ok(()));
    assert_eq!(t1.fingers(), [1, 2, 4]);
    assert_eq!(pair::disown(&t1, A, Some(1)), Ok(()));
    assert_eq!(t1.tidy(), Ok(()));
    assert_eq!(
        (t1.owners(), t1.fingers()),
        (vec![B.into(), A.into()], vec![2, 4])
    );
    for power_off in [false, true] {
        t1.expect(&[(2, B), (4, A)], &power_off);
        t1.again(power_off);
    }
    // With the person all of them go.
    assert_eq!(t1.enroll(A, &[Touch::Finger(1); 3]), Ok(()));
    assert_eq!(pair::disown(&t1, A, None), Ok(()));
    t1.expect(&[(2, B)], &"nobody");
    assert_eq!(t1.tidy(), Ok(()));
    assert_eq!(t1.fingers(), [2]);
}
#[test]
fn a_t1_that_takes_no_more_costs_nobody_a_finger() {
    let three = &[A, B, C][..];
    for (people, refusal, detail, expected) in [
        (three, -7, 7, Step::Full),
        (three, 0x100, 1, Step::Full),
        // Busy, or too slow.
        (three, 16, 16, Step::Capture),
        (three, -536_870_186, 42, Step::Capture),
        (&[A, B], -7, 7, Step::Capture),
    ] {
        let t1 = Simulated::with(people);
        t1.t1.borrow_mut().most = people.len();
        t1.t1.borrow_mut().refusal = refusal;
        let run = t1.run(Mode::Enroll(A.into()), &[Touch::Finger(5)]);
        let out = change::enroll(&run, &t1, &run.progress, A);
        assert_eq!(out, Err(expected));
        assert_eq!(run.progress.detail.load(Ordering::Acquire), detail);
        // It is only a guess that this is why. The other one is no answer anyway.
        let guess = expected == Step::Full;
        assert_eq!(run.progress.uneasy.load(Ordering::Acquire), guess);
        let all: Vec<_> = (1..).zip(people.iter().copied()).collect();
        for power_off in [false, true] {
            t1.expect(&all, &expected);
            t1.again(power_off);
        }
    }
}
#[test]
fn an_ordinary_start_and_scan_ask_no_more_than_with_one_finger() {
    let scan = [0x2e, 0x2f, 0x2e, 0x42, 0x04, 0x0c];
    let load = [
        0x31, 0x28, 0x3c, 0x40, 0x28, 0x3c, 0x40, 0x28, 0x3c, 0x42, 0x27,
    ];
    for people in [&[A][..], &[A, B], &[A, B, C], &[A, B, B, C, A]] {
        let t1 = Simulated::with(people);
        t1.commands();
        assert_eq!(t1.key_loads.take(), 2 * people.len());
        assert_eq!(t1.touch(1), Ok(Answer::Matched(A.into())));
        assert_eq!((t1.commands(), t1.key_loads.take()), (scan.to_vec(), 0));
        t1.again(true);
        assert_eq!(t1.touch(1), Ok(Answer::Matched(A.into())));
        let cold = [&scan[..4], &load, &scan].concat();
        assert_eq!((t1.commands(), t1.key_loads.take()), (cold, 2));
    }
}
#[test]
fn a_finger_that_the_record_does_not_know_opens_nothing_and_is_taken_out() {
    for tidy in [false, true] {
        let t1 = Simulated::with(&[A, B]);
        t1.t1.borrow_mut().loaded.fingers.insert(0, ([1; 16], 4));
        t1.expect(&[(1, A), (2, B)], &"extra");
        if tidy {
            assert_eq!(t1.tidy(), Ok(()));
            assert_eq!(t1.fingers(), [1, 2]);
        } else {
            assert_eq!(t1.enroll(C, &[Touch::Finger(3); 3]), Ok(()));
            assert_eq!(t1.fingers(), [1, 2, 3]);
        }
    }
}
#[test]
fn other_fingers_are_never_touched() {
    let t1 = Simulated::with(&[A, B]);
    t1.t1.borrow_mut().loaded.fingers.remove(0);
    let disk = t1.disk(Record::Pair);
    t1.commands();
    assert_eq!(t1.touch(2), Err(Step::Occupied));
    assert_eq!(t1.tidy(), Err(Step::Occupied));
    assert_eq!(t1.enroll(C, &[]), Err(Step::Occupied));
    assert_eq!((t1.commands(), t1.fingers()), (vec![], vec![2]));
    assert!(disk == t1.disk(Record::Pair));

    let t1 = Simulated::new();
    t1.t1.borrow_mut().loaded.fingers = vec![([1; 16], 1)];
    assert_eq!(t1.enroll(A, &[Touch::Finger(1); 3]), Err(Step::Occupied));
    assert_eq!((t1.commands(), t1.fingers()), (vec![], vec![1]));
    assert!(t1.disk.borrow().is_empty());
}
/// The save of C's finger, stopped when both records are complete.
fn between_two_records(people: &[&str], finished: bool) -> Simulated {
    let new = people.len() as u8 + 1;
    let mut at = 1;
    loop {
        let t1 = Simulated::with(people);
        let number = t1.t1.borrow().finished;
        let trouble = Trouble {
            at: t1.steps.get() + at,
            done: true,
            who: Stops::Program,
        };
        t1.trouble.set(Some(trouble));
        assert!(t1.enroll(C, &[Touch::Finger(new); 3]).is_err());
        t1.again(true);
        let told = t1.t1.borrow().finished > number;
        if told == finished && Saved::read(&t1).ok().unwrap().next.is_some() {
            return t1;
        }
        at += 1;
    }
}
#[test]
fn the_t1_can_refuse_either_record() {
    for (finished, strict, fingers) in [
        (false, false, &[1, 2, 3][..]),
        (false, true, &[1, 2]),
        (true, false, &[1, 2, 3]),
        (true, true, &[1, 2, 3]),
    ] {
        let t1 = between_two_records(&[A, B], finished);
        t1.t1.borrow_mut().strict = strict;
        let (pair, next) = (t1.disk(Record::Pair), t1.disk(Record::Next));
        assert_eq!(t1.touch(1), Ok(Answer::Matched(A.into())));
        assert_eq!(t1.fingers(), fingers);
        let used = if fingers.len() == 3 { next } else { pair };
        assert!(t1.disk(Record::Pair) == used && t1.disk(Record::Next).is_empty());
        t1.again(true);
        t1.expect(&[(1, A), (2, B)], &(finished, strict));
    }
    // It takes none, this time. Both stay, for the next one.
    let t1 = between_two_records(&[A, B], false);
    let before = t1.disk.borrow().clone();
    t1.t1.borrow_mut().deaf = true;
    for step in [t1.touch(1).map(drop), t1.tidy(), t1.enroll(C, &[])] {
        assert_eq!(step, Err(Step::LoadMaster));
    }
    assert!(before == *t1.disk.borrow());
    t1.t1.borrow_mut().deaf = false;
    t1.expect(&[(1, A), (2, B)], &"deaf");
}
#[test]
fn a_record_without_owners_does_not_block_the_first_person() {
    let t1 = (CASES[1].before)();
    t1.again(true);
    t1.t1.borrow_mut().finished += 1;
    assert_eq!(t1.touch(4), Err(Step::Missing));
    assert_eq!(t1.enroll(A, &[Touch::Finger(1); 3][1..]), Ok(()));
    t1.again(true);
    t1.expect(&[(1, A)], &"refused");
}
#[test]
fn a_finger_that_is_saved_already_is_not_saved_again() {
    let t1 = Simulated::with(&[A]);
    let before = t1.disk.borrow().clone();
    let again = [Touch::Finger(1); 3];
    assert_eq!(t1.enroll(B, &again), Err(Step::Duplicate));
    assert!(before == *t1.disk.borrow() && t1.fingers() == [1]);
    // Not recognized the first time. Then the T1 has it twice, and names the older one.
    let again = [Touch::Badly, Touch::Finger(1), Touch::Finger(1)];
    assert_eq!(t1.enroll(B, &again), Err(Step::Duplicate));
    assert_eq!(t1.fingers(), [1]);
    // It saved another finger than the one in the checks.
    let other = [Touch::Finger(2), Touch::Finger(2), Touch::Finger(1)];
    assert_eq!(t1.enroll(B, &other), Err(Step::Duplicate));
    for power_off in [false, true] {
        assert_eq!((t1.owners(), t1.fingers()), (vec![A.into()], vec![1]));
        t1.expect(&[(1, A)], &"duplicate");
        t1.again(power_off);
    }
    // It is not a second finger of the same person either.
    assert_eq!(t1.enroll(A, &[Touch::Finger(1)]), Err(Step::Duplicate));
    let again = [Touch::Badly, Touch::Finger(1), Touch::Finger(1)];
    assert_eq!(t1.enroll(A, &again), Err(Step::Duplicate));
    assert_eq!((t1.owners(), t1.fingers()), (vec![A.into()], vec![1]));
}
#[test]
fn a_finger_that_is_not_named_gets_no_owner() {
    const NEW: Touch = Touch::Finger(2);
    const BAD: Touch = Touch::Badly;
    for (touches, expected, kept) in [
        (&[NEW, NEW, BAD, BAD, NEW][..], Ok(()), true),
        (
            &[NEW, NEW, BAD, BAD, BAD, NEW],
            Err(Step::Unconfirmed),
            false,
        ),
        (
            &[NEW, NEW, Touch::Finger(3), Touch::Nobody],
            Err(Step::TimedOut),
            false,
        ),
        (&[NEW, NEW, Touch::Stop], Err(Step::Cancelled), true),
        (&[NEW, NEW, BAD, Touch::Stop], Err(Step::Cancelled), true),
        (&[NEW, Touch::Nobody], Err(Step::TimedOut), false),
        (&[NEW, Touch::Stop], Err(Step::Cancelled), false),
        (&[NEW, Touch::Late(2)], Err(Step::Cancelled), false),
        (&[Touch::Nobody], Err(Step::TimedOut), false),
        (&[Touch::Stop], Err(Step::Cancelled), false),
    ] {
        for first in [false, true] {
            let t1 = if first {
                Simulated::new()
            } else {
                Simulated::with(&[A])
            };
            if first && touches.len() == 1 {
                continue;
            }
            assert_eq!(t1.enroll(B, touches), expected);
            let mut owners = if first { vec![] } else { vec![(1, A)] };
            let mut there: Vec<u8> = owners.iter().map(|o| o.0).collect();
            // Without anyone else there is no smaller record to go back to.
            let kept = kept || first && touches.len() > 3;
            there.extend(kept.then_some(2));
            assert_eq!(t1.fingers(), there, "{expected:?}");
            if expected.is_ok() {
                owners.push((2, B));
            }
            for power_off in [false, true] {
                t1.expect(&owners, &expected);
                t1.again(power_off);
            }
        }
    }
}
#[test]
fn a_change_never_selects_the_user_while_fingers_are_loaded() {
    // The one selection is that of the master, before the record is loaded.
    const MASTER_ONLY: &[u32] = &[MASTER];
    for (power_off, selected) in [(false, &[][..]), (true, MASTER_ONLY)] {
        for change in [
            |t1: &Simulated| t1.enroll(A, &[Touch::Finger(3); 3]),
            |t1: &Simulated| t1.enroll(C, &[Touch::Finger(3); 3]),
            |t1: &Simulated| {
                pair::disown(t1, B, None).unwrap();
                t1.tidy()
            },
        ] {
            let t1 = Simulated::with(&[A, B]);
            t1.again(power_off);
            t1.commands();
            t1.t1.borrow_mut().selected.clear();
            assert_eq!(change(&t1), Ok(()));
            assert_eq!(t1.t1.borrow().selected, selected);
            // Nor is the user removed.
            assert!(!t1.commands().contains(&0x48));
        }
    }
}
#[test]
fn a_change_goes_on_if_the_t1_let_go_of_the_fingers() {
    let t1 = Simulated::with(&[A, B]);
    t1.t1.borrow_mut().forgetful = true;
    assert_eq!(t1.enroll(A, &[Touch::Finger(3); 3]), Ok(()));
    assert_eq!(t1.fingers(), [1, 2, 3]);
    t1.expect(&[(1, A), (2, B), (3, A)], &"more");
    pair::disown(&t1, A, Some(1)).unwrap();
    assert_eq!(t1.tidy(), Ok(()));
    assert_eq!(t1.fingers(), [2, 3]);
    for power_off in [false, true] {
        t1.expect(&[(2, B), (3, A)], &power_off);
        t1.again(power_off);
    }
    // It takes the record no more, just then. Nobody lost a finger.
    let mut at = 0;
    let out = loop {
        at += 1;
        let trouble = Trouble {
            at: t1.steps.get() + at,
            done: false,
            who: Stops::Nobody,
        };
        t1.trouble.set(Some(trouble));
        let out = t1.enroll(C, &[Touch::Finger(4); 3]);
        t1.again(false);
        if matches!(out, Err(Step::LoadMaster | Step::LoadUser)) {
            break out;
        }
        assert!(out.is_err());
    };
    assert!(out.is_err());
    t1.expect(&[(2, B), (3, A)], &"refused");
    assert_eq!(t1.enroll(C, &[Touch::Finger(4); 3]), Ok(()));
    t1.expect(&[(2, B), (3, A), (4, C)], &"again");
}
#[test]
fn a_state_that_means_nothing_does_not_stop_a_change() {
    let t1 = Simulated::with(&[A]);
    t1.commands();
    assert_eq!(t1.enroll(A, &[Touch::Finger(2); 3]), Ok(()));
    // With a finger that stays, the state is not even asked for.
    assert!(!t1.commands().contains(&0x3c));
}
#[test]
fn no_room_for_one_more() {
    let t1 = Simulated::with(&[A, B, C]);
    t1.t1.borrow_mut().room = 3;
    let run = t1.run(Mode::Enroll(A.into()), &[]);
    let out = change::enroll(&run, &t1, &run.progress, A);
    assert_eq!(out, Err(Step::Full));
    assert_eq!(run.progress.room.load(Ordering::Acquire), 3);
    assert_eq!(run.progress.code(Step::Full) & 0xff, 0);
    t1.expect(&[(1, A), (2, B), (3, C)], &"full");
    // One is removed: there is room again.
    pair::disown(&t1, A, None).unwrap();
    assert_eq!(t1.enroll(B, &[Touch::Finger(4); 3]), Ok(()));
    t1.expect(&[(2, B), (3, C), (4, B)], &"room");
    // It is known that more than this fit. So this number means something else.
    for room in [0, 1, 2] {
        let t1 = Simulated::with(&[A, B]);
        t1.t1.borrow_mut().room = room;
        assert_eq!(t1.enroll(C, &[Touch::Finger(3); 3]), Ok(()));
        t1.expect(&[(1, A), (2, B), (3, C)], &room);
    }
}
#[test]
fn a_removed_finger_opens_nothing_at_once() {
    let t1 = Simulated::with(&[A, B, C]);
    pair::disown(&t1, B, None).unwrap();
    pair::disown(&t1, B, None).unwrap();
    assert_eq!(t1.fingers(), [1, 2, 3]);
    for power_off in [false, true] {
        t1.expect(&[(1, A), (3, C)], &power_off);
        t1.again(power_off);
    }
    // The T1 does not let go of it. The others are still there.
    t1.t1.borrow_mut().stubborn = true;
    assert_eq!(t1.tidy(), Err(Step::Remove));
    t1.expect(&[(1, A), (3, C)], &"stubborn");
    t1.t1.borrow_mut().stubborn = false;
    assert_eq!(t1.tidy(), Ok(()));
    assert_eq!(t1.fingers(), [1, 3]);
    // Nothing to do: nothing is saved.
    let before = t1.disk(Record::Pair);
    t1.commands();
    assert_eq!(t1.tidy(), Ok(()));
    assert!(before == t1.disk(Record::Pair) && !t1.commands().contains(&0x3f));
    // The same person can come back, with any finger.
    assert_eq!(t1.enroll(B, &[Touch::Finger(2); 3]), Ok(()));
    t1.expect(&[(1, A), (2, B), (3, C)], &"back");
}
#[test]
fn the_last_finger_is_never_taken_out() {
    let t1 = Simulated::with(&[A]);
    pair::disown(&t1, A, None).unwrap();
    let before = t1.disk.borrow().clone();
    assert_eq!(t1.tidy(), Err(Step::Missing));
    assert_eq!(t1.touch(1), Err(Step::Missing));
    assert!(before == *t1.disk.borrow() && t1.fingers() == [1]);
    assert_eq!(t1.enroll(B, &[Touch::Finger(1), Touch::Finger(1)]), Ok(()));
    t1.expect(&[(1, B)], &"new owner");
}
#[test]
fn a_damaged_record_opens_nothing_and_is_not_replaced() {
    let t1 = Simulated::with(&[A, B]);
    let good = t1.disk(Record::Pair);
    for bad in [&good[..good.len() - 1], b"T1WPAIR1", &[0]] {
        Store::save(&t1, Record::Pair, bad).unwrap();
        for step in [t1.touch(1).map(drop), t1.tidy(), t1.enroll(C, &[])] {
            assert_eq!(step, Err(Step::BadPair));
        }
        for number in [None, Some(1)] {
            assert_eq!(pair::disown(&t1, A, number), Err(Step::BadPair));
        }
        assert_eq!(t1.disk(Record::Pair), bad);
    }
    // But if a newer one is complete, that is the one.
    let t1 = between_two_records(&[A, B], true);
    Store::save(&t1, Record::Pair, b"damaged").unwrap();
    t1.expect(&[(1, A), (2, B)], &"damaged");
    Store::save(&t1, Record::Next, b"damaged").unwrap();
    t1.expect(&[(1, A), (2, B)], &"damaged next");
}
#[test]
fn the_old_record_gets_its_owner() {
    let t1 = Simulated::with(&[A]);
    let new = t1.disk(Record::Pair);
    // Magic, a one, the id, its owner and its length, both sizes, both parts.
    let sizes = 8 + 1 + 16 + 1 + A.len();
    let old = [b"T1WPAIR1", &new[9..25], &new[sizes..]].concat();
    Store::save(&t1, Record::Pair, &old).unwrap();
    assert_eq!(t1.touch(1), Err(Step::BadPair));
    for nobody in ["", "someone"] {
        assert!(!old::convert(&t1, nobody));
        assert_eq!(t1.disk(Record::Pair), old);
    }
    assert!(old::convert(&t1, A) && old::convert(&t1, B));
    assert!(t1.disk(Record::Pair) == new);
    t1.expect(&[(1, A)], &"adopted");
    for bad in [
        &old[..old.len() - 1],
        &old[..20],
        &[&old[..], b"x"].concat(),
    ] {
        Store::save(&t1, Record::Pair, bad).unwrap();
        assert!(!old::convert(&t1, A));
        assert_eq!(t1.disk(Record::Pair), bad);
    }
    assert!(old::convert(&Simulated::new(), A));
}
#[test]
fn a_stop_while_someone_is_removed_leaves_them_in_or_out() {
    // B has two fingers. Both go, or only the first one.
    for (number, left) in [
        (None, &[(1, A)][..]),
        (Some(1), &[(1, A), (3, B)]),
        (Some(2), &[(1, A), (2, B)]),
    ] {
        for finished in [false, true] {
            for ((at, done), at_once) in [(1, false), (1, true), (2, false), (2, true)]
                .into_iter()
                .flat_map(|stop| [(stop, false), (stop, true)])
            {
                let about = (number, finished, at, done, at_once);
                let t1 = between_two_records(&[A, B, B], finished);
                t1.trouble.set(Some(Trouble {
                    at: t1.steps.get() + at,
                    done,
                    who: Stops::Program,
                }));
                assert_eq!(pair::disown(&t1, B, number), Err(Step::Commit));
                t1.again(true);
                let still = t1.owners().len() == 3;
                assert_eq!(still, (at, done) != (2, true));
                if still {
                    // The next try can come while the two records are different.
                    if !at_once {
                        t1.expect(&[(1, A), (2, B), (3, B)], &about);
                    }
                    assert_eq!(pair::disown(&t1, B, number), Ok(()));
                }
                assert_eq!(t1.owners().len(), left.len());
                t1.expect(left, &about);
            }
        }
    }
}
#[test]
fn a_removal_that_cannot_read_a_file_is_not_done() {
    for (number, left) in [(None, &[(1, A)][..]), (Some(1), &[(1, A), (3, B)])] {
        for finished in [false, true] {
            // It reads each file once. The third time stands for no trouble at all.
            for at in 1..=3 {
                let about = (number, finished, at);
                let t1 = between_two_records(&[A, B, B], finished);
                let before = t1.disk.borrow().clone();
                t1.bad_read.set(t1.reads.get() + at);
                let out = pair::disown(&t1, B, number);
                let reads = t1.bad_read.take() + 2 - at;
                assert_eq!(t1.reads.get(), reads, "{about:?}");
                if at < 3 {
                    assert_eq!(out, Err(Step::Commit), "{about:?}");
                    assert!(before == *t1.disk.borrow());
                    assert_eq!(pair::disown(&t1, B, number), Ok(()));
                } else {
                    assert_eq!(out, Ok(()), "{about:?}");
                }
                for power_off in [false, true] {
                    t1.expect(left, &about);
                    t1.again(power_off);
                }
            }
        }
    }
}
#[test]
fn a_new_finger_that_cannot_be_taken_out_again_leaves_doubt() {
    for stubborn in [false, true] {
        let t1 = Simulated::with(&[A]);
        t1.t1.borrow_mut().stubborn = stubborn;
        let touches = [Touch::Badly, Touch::Finger(1), Touch::Finger(1)];
        let run = t1.run(Mode::Enroll(B.into()), &touches);
        let out = change::enroll(&run, &t1, &run.progress, B);
        assert_eq!(out, Err(Step::Duplicate));
        assert_eq!(run.progress.uneasy.load(Ordering::Acquire), stubborn);
        t1.expect(&[(1, A)], &stubborn);
    }
}
