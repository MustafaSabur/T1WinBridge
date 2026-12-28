//! What the service does and, more importantly, when it does nothing.
//! It touches the sensor for the Windows sign-in screen, for a test an
//! administrator queued, and to save a finger or take one out. Each request is
//! served once.
//!
//! A person is their SID here. No SID and no name goes into the log or the status:
//! there it is "person 2 of 3".
use crate::{
    account::{GONE, Stored},
    check::{LIMITS, Limits, Note, PREPARE, Report, SIGN_IN},
    enroll::{self, Stage},
    guard::{Guard, Refusal},
    owner::IN_USE,
    policy::Policy,
    signin::{Asked, Update, Why},
    verdict::{Ending, LINKS, busy, judge},
    wire::{Command, Facts, Finger, Message, OK, Person, Progress, REFUSED},
};
use std::{
    sync::mpsc::Sender,
    time::{Duration, Instant},
};
use t1_windows::{
    biometric::{FINGERS, PEOPLE, serve::Answer},
    recovery::Recovered,
    trial,
    vault::Secret,
};

pub const ONLY: &str =
    "This is the only person. To remove everything, go to Windows Settings > Apps.";
pub const LAST_FINGER: &str =
    "This is the only finger of this person. Save another one first, or remove the person.";
const NO_FINGER: &str = "That finger is not saved any more.";
const UNCLEAR: &str = "The service did not understand that. Run Setup again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Now,
    Boot,
    Lock,
    Resume,
}
impl Trigger {
    pub const ALL: [Self; 4] = [Self::Now, Self::Boot, Self::Lock, Self::Resume];
    pub fn word(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Boot => "boot",
            Self::Lock => "lock",
            Self::Resume => "resume",
        }
    }
    fn when(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Boot => "after the next restart, before sign-in",
            Self::Lock => "when the screen is locked next",
            Self::Resume => "after the next sleep",
        }
    }
}
/// Why the sensor is in use.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Job {
    Test(Trigger),
    SignIn,
    /// Load what the T1 lost while the Mac was off, before someone waits for it. No scan.
    Prepare,
    /// Save a finger for this person.
    Enroll(String),
    /// Take fingers that were removed out of the T1. They open nothing already.
    Tidy,
}
impl Job {
    fn said(&self, what: &str) -> String {
        match self {
            Self::Test(trigger) => format!("Test {what} ({})", trigger.word()),
            Self::SignIn => format!("Sign-in check {what}"),
            Self::Prepare => format!("Preparation {what}"),
            Self::Enroll(_) => format!("Saving a finger {what}"),
            Self::Tidy => format!("Taking out old fingers {what}"),
        }
    }
    /// Of a check. The others have their own.
    pub fn limits(&self) -> Limits {
        match self {
            Self::Test(_) => LIMITS,
            Self::SignIn => SIGN_IN,
            Self::Prepare | Self::Enroll(_) | Self::Tidy => PREPARE,
        }
    }
}
/// What the main display showed at that moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    SignIn,
    Locked,
    Desktop,
    Unknown,
}
impl Screen {
    pub fn words(self) -> &'static str {
        match self {
            Self::SignIn => "sign-in screen, nobody signed in",
            Self::Locked => "lock screen",
            Self::Desktop => "desktop",
            Self::Unknown => "unknown screen",
        }
    }
    fn asks_for_sign_in(self) -> bool {
        matches!(self, Self::SignIn | Self::Locked)
    }
}
pub enum Event {
    Recovered(Recovered),
    /// This session was locked.
    Locked(u32),
    /// Windows started this session. After an update it does that by itself, and
    /// locks the screen at once.
    LoggedOn(u32),
    /// Someone unlocked this session.
    Unlocked(u32),
    /// The Mac's own screen shows this session now. That is all Windows says when someone
    /// signs in who was signed in already. But it can also be a sign-in screen, or a locked one.
    Connected(u32),
    /// The sender is dropped as soon as the T1 is no longer in use.
    Suspending(Sender<()>),
    Resumed,
    /// The service must end, perhaps because Windows shuts down.
    Stopping {
        shutdown: bool,
    },
    /// The answer to `World::resume_diagnostics`.
    Diagnostics(bool),
    Note(Note, Screen),
    /// How far the saving of a finger is, and how much of it is there, in percent.
    Stage(Stage, u8),
    Finished(Report),
    Ask(Message, Sender<Message>),
    /// The sign-in screen wants a finger. The number tells attempts apart.
    SignIn(u64, Asked, Sender<Update>),
    /// That attempt's caller hung up, and whether the password was sent.
    Gone(u64, bool),
    /// Whose sign-in Windows did not accept, and its status codes.
    RefusedByWindows(String, u32, u32),
    /// A line for the log, from the Touch Bar helper.
    Said(String),
}
type Reply = Result<Secret, &'static str>;
/// Everything outside this module. Simulated in the tests.
pub trait World {
    /// Undo what an earlier crash or power loss left behind. The answer comes as an event.
    fn recover(&mut self);
    fn begin(&mut self, job: Job);
    fn cancel(&mut self);
    /// Start Windows' diagnostics service again if a check left it paused. The
    /// answer comes as an event.
    fn resume_diagnostics(&mut self);
    /// Windows shuts down and will start that service itself.
    fn forget_diagnostics(&mut self);
    fn queued(&self) -> Option<Trigger>;
    /// False if the change could not be saved.
    fn queue(&mut self, next: Option<Trigger>) -> bool;
    fn save_guard(&mut self, value: u32);
    /// Write down that a preparation begins. False if one is still written down,
    /// so the last one never ended, or if it could not be saved.
    fn preparing(&mut self) -> bool;
    /// It ended, or a later check showed that all is well.
    fn prepared(&mut self);
    /// Whether Windows still has the T1's driver links on record.
    fn linked(&self) -> bool;
    fn log(&mut self, line: &str);
    fn history(&self) -> String;
    fn screen(&self) -> Screen;
    /// False if the change could not be saved.
    fn save_policy(&mut self, policy: &Policy) -> bool;
    /// Whose fingers are saved: one SID for each finger, in the order in which they were saved.
    /// `None` if that cannot be read.
    fn fingers(&self) -> Option<Vec<String>>;
    /// Who has a stored password.
    fn passwords(&self) -> Vec<String>;
    /// Does Windows know this account?
    fn exists(&self, who: &str) -> bool;
    /// Check with Windows, then store it. If that fails, all stays as it was.
    fn set_password(&mut self, new: Stored) -> Result<(), &'static str>;
    /// Delete this person's password, and then take their name off their fingers.
    fn remove(&mut self, who: &str) -> Result<(), &'static str>;
    /// Take the name off this one of their two fingers.
    fn remove_finger(&mut self, finger: &Finger) -> Result<(), &'static str>;
    fn forget_passwords(&mut self) -> bool;
    /// SID, domain, user and password of this person, for the sign-in screen.
    fn credential(&mut self, who: &str) -> Option<Secret>;
    /// Who is signed in to this session.
    fn person_of(&self, session: u32) -> Option<String>;
    /// The session on the Mac's own screen.
    fn console(&self) -> Option<u32>;
    /// Tell the sign-in screen who can use a finger. False if that could not be saved.
    fn show_tile_for(&mut self, people: &[String]) -> bool;
    /// A sign-in worked, so the tile did not break the sign-in screen.
    fn tile_works(&mut self);
    /// And it was by finger. The app asks for the last time.
    fn finger_works(&mut self);
    fn tile_installed(&self) -> bool;
}

/// A new session that stays on the desktop this long was started by a person.
const STAYS: Duration = Duration::from_secs(20);
/// A new session that starts this soon after the password was released was
/// started by the finger, not by Windows itself.
const ANSWERS: Duration = Duration::from_secs(30);
/// A check leaves Windows' diagnostics service paused, because right after a
/// start it takes twelve seconds to stop again. The next check often follows
/// soon, so wait this long before starting it.
const LINGER: Duration = Duration::from_secs(120);
/// The same while the screen is still locked. Whoever comes back then wants to
/// sign in, and pausing the service first takes most of a second.
const LINGER_LOCKED: Duration = Duration::from_secs(30 * 60);

/// Another program had the T1 when the service looked. Look again this much later.
const AGAIN: Duration = Duration::from_secs(5);

/// After a wake-up the T1 and its drivers need a moment. Whoever is back meanwhile
/// starts a check, and that does the same work.
const WAKES: Duration = Duration::from_secs(3);
/// By then Windows has a screen to show.
const SHOWS: Duration = Duration::from_secs(30);
/// Whoever saves a finger asks all the time how it goes. If that ends, so does the saving.
const ASKS: Duration = Duration::from_secs(10);

/// Why the sensor cannot be used right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Starting,
    NotNormal,
    OtherProgram,
    Leaving,
    InUse,
    NoRecords,
    Protected,
    Resting,
}
impl Block {
    fn words(self) -> &'static str {
        match self {
            Self::Starting => "The service is still starting. Try again in a minute.",
            Self::NotNormal => {
                "The T1 could not be confirmed as normal at startup. Restart the Mac."
            }
            Self::OtherProgram => {
                "The T1 was in use while the service started. Try again in a minute."
            }
            Self::Leaving => "The Mac is going to sleep or shutting down.",
            Self::InUse => IN_USE,
            Self::NoRecords => "No finger is saved. Run: t1winbridge enroll",
            Self::Protected => {
                "Stopped after errors, to protect the T1. Shut the Mac down fully \
                 (hold Shift while choosing Shut down), then start it."
            }
            Self::Resting => "The T1 was used a moment ago. Try again in 20 seconds.",
        }
    }
    fn why(self) -> Why {
        match self {
            Self::Starting | Self::Leaving | Self::InUse | Self::Resting => Why::NotReady,
            Self::NotNormal | Self::OtherProgram | Self::Protected => Why::Unavailable,
            Self::NoRecords => Why::NotSetUp,
        }
    }
}
/// One request from the sign-in screen.
struct Attempt {
    id: u64,
    asked: Asked,
    caller: Sender<Update>,
    /// The final answer was given. Nothing that happens later can change it.
    over: bool,
    last: Option<Answer>,
}

/// A password that was given away, until Windows accepted or refused it.
struct Released {
    /// The attempt that got it.
    id: u64,
    who: String,
    at: Instant,
}
/// A session that came to the screen, until it is clear who started it.
struct Arrival {
    session: u32,
    at: Instant,
    /// It was there before. Windows only said that it is on the screen now.
    connected: bool,
}
/// Everybody with a finger once, in the order of their first one, and how many they have.
fn owners(fingers: &[String]) -> Vec<(String, u8)> {
    let mut people: Vec<(String, u8)> = Vec::new();
    for who in fingers {
        match people.iter_mut().find(|(one, _)| one == who) {
            Some((_, count)) => *count += 1,
            None => people.push((who.clone(), 1)),
        }
    }
    people
}
/// The last saving of a finger. How it ended stays known until the next one begins.
struct Saving {
    state: Progress,
    /// When someone asked for `state` last.
    asked: Instant,
    /// It was told to stop.
    stopped: bool,
    slept: bool,
}
impl Saving {
    fn new(state: Progress) -> Self {
        Self {
            state,
            asked: Instant::now(),
            stopped: false,
            slept: false,
        }
    }
}

pub struct Host<W> {
    pub world: W,
    guard: Guard,
    policy: Policy,
    running: Option<Job>,
    saving: Saving,
    attempt: Option<Attempt>,
    released: Option<Released>,
    arrival: Option<Arrival>,
    recovered: Option<Recovered>,
    /// When another program was found to use the T1.
    busy: Option<Instant>,
    /// That is being looked at again right now.
    checking: bool,
    asleep: bool,
    stopping: bool,
    shutdown: bool,
    sleeper: Option<Sender<()>>,
    /// When the last check ended. It may have left Windows' diagnostics service
    /// paused.
    quiet: Option<Instant>,
    /// It is being started right now.
    resuming: bool,
    /// When the Mac woke up, until it is clear whether the T1 has to be prepared.
    awake: Option<Instant>,
}
impl<W: World> Host<W> {
    pub fn new(world: W, guard: Guard, policy: Policy) -> Self {
        Self {
            world,
            guard,
            policy,
            running: None,
            saving: Saving::new(Progress::Nothing),
            attempt: None,
            released: None,
            arrival: None,
            recovered: None,
            busy: None,
            checking: false,
            asleep: false,
            stopping: false,
            shutdown: false,
            sleeper: None,
            quiet: None,
            resuming: false,
            awake: None,
        }
    }
    pub fn stopping(&self) -> bool {
        self.stopping
    }
    /// The process may exit: no session is open, no repair is under way, and
    /// Windows' diagnostics service is not left paused.
    pub fn done(&self) -> bool {
        let checked = self.recovered.is_some() && !self.checking;
        self.stopping && self.running.is_none() && checked && self.quiet.is_none()
    }
    /// The other program may be done with the T1, or may have ended without giving it back.
    fn look_again(&mut self, now: Instant) {
        let due = |at: Instant| now.saturating_duration_since(at) >= AGAIN;
        if self.busy.is_some_and(due) && !self.checking && !self.stopping && !self.asleep {
            self.checking = true;
            self.world.recover();
        }
    }
    fn settle_diagnostics(&mut self, now: Instant) {
        let Some(since) = self.quiet else {
            return;
        };
        if self.running.is_some() || self.resuming {
            return;
        }
        let waited = now.saturating_duration_since(since);
        let over = waited >= LINGER_LOCKED
            || (waited >= LINGER && !self.world.screen().asks_for_sign_in());
        if self.shutdown {
            self.quiet = None;
            self.world.forget_diagnostics();
        } else if self.stopping || (over && !self.asleep) {
            self.resuming = true;
            self.world.resume_diagnostics();
        }
    }
    fn start(&mut self, job: Job) -> Result<(), Block> {
        match self.recovered {
            None => return Err(Block::Starting),
            Some(Recovered::Failed) => return Err(Block::NotNormal),
            Some(Recovered::Busy) => return Err(Block::OtherProgram),
            Some(_) => (),
        }
        if self.stopping || self.asleep {
            return Err(Block::Leaving);
        }
        if self.running.is_some() || self.resuming {
            return Err(Block::InUse);
        }
        if !matches!(job, Job::Enroll(_)) && self.people().is_empty() {
            return Err(Block::NoRecords);
        }
        match self.guard.admit(Instant::now()) {
            Ok(()) => (),
            Err(Refusal::Blocked) => return Err(Block::Protected),
            Err(Refusal::Resting(_)) => return Err(Block::Resting),
        }
        self.awake = None;
        self.world.log(&format!("{}.", job.said("started")));
        self.running = Some(job.clone());
        self.world.begin(job);
        Ok(())
    }
    /// Everybody who has a finger.
    fn people(&self) -> Vec<String> {
        let people = owners(&self.world.fingers().unwrap_or_default());
        people.into_iter().map(|(who, _)| who).collect()
    }
    fn listed(&self, who: &str) -> bool {
        self.people().iter().any(|one| one == who)
    }
    /// What to call this person where no name may be.
    fn number(&self, who: &str) -> String {
        let people = self.people();
        match people.iter().position(|one| one == who) {
            Some(at) => format!("person {} of {}", at + 1, people.len()),
            None => "someone who is not listed".into(),
        }
    }
    /// The sign-in screen shows a fingerprint for everyone who can use it. This comes last, after
    /// all else is saved.
    pub fn publish(&mut self) -> bool {
        if self.world.fingers().is_none() {
            return true;
        }
        let mut people = self.people();
        let passwords = self.world.passwords();
        people.retain(|who| passwords.contains(who));
        let told = self.world.show_tile_for(&people);
        if !told {
            self.world
                .log("The sign-in screen could not be told who can use a finger.");
        }
        told
    }
    /// Run a queued test once. It leaves the queue before it starts, so a
    /// crash or power loss can never make it repeat.
    fn fire(&mut self, trigger: Trigger) {
        if self.world.queued() != Some(trigger) {
            return;
        }
        let refused = if self.world.queue(None) {
            self.start(Job::Test(trigger)).err().map(Block::words)
        } else {
            Some("The queued test could not be cleared.")
        };
        if let Some(why) = refused {
            self.world
                .log(&format!("Test skipped ({}). {why}", trigger.word()));
        }
    }

    /// If it cannot be now, the first sign-in check does the same work. Nobody asked
    /// for this, so a crash of Windows during it must not come back at every start.
    fn prepare(&mut self) {
        if self.running.is_some() || self.world.passwords().is_empty() {
            return;
        }
        if !self.world.preparing() {
            self.world.log("No preparation: the last one did not end.");
        } else if self.start(Job::Prepare).is_err() {
            self.world.prepared();
        }
    }
    /// Windows' fast startup keeps this service through a shutdown, so a start of the Mac
    /// looks like a wake-up with nobody signed in. The T1 kept everything in the one test of
    /// that, after four minutes, but it may not after a longer time.
    /// With someone signed in, the lock screen starts a check at once.
    fn prepare_after_waking(&mut self, now: Instant) {
        let Some(since) = self.awake.map(|at| now.saturating_duration_since(at)) else {
            return;
        };
        if since < WAKES {
            return;
        }
        let screen = self.world.screen();
        if screen == Screen::Unknown && since < SHOWS {
            return;
        }
        self.awake = None;
        if screen == Screen::SignIn {
            self.prepare();
        }
    }
    /// Can this person sign in on the screen that asked?
    fn offered(&self, asked: &Asked, who: &str) -> bool {
        let own = || {
            let user = self.world.console().and_then(|s| self.world.person_of(s));
            user.as_deref() == Some(who)
        };
        asked.people.iter().any(|one| one == who) && (!asked.own || own())
    }
    fn admit_sign_in(&mut self, asked: &Asked) -> Result<(), Why> {
        let passwords = self.world.passwords();
        let mut ready = self.people();
        ready.retain(|who| passwords.contains(who) && self.offered(asked, who));
        if ready.is_empty() {
            return Err(Why::NotSetUp);
        }
        if self.policy.exhausted() {
            return Err(Why::PasswordNeeded);
        }
        if !ready.iter().any(|who| self.policy.admit(who).is_ok()) {
            let why = if ready.iter().all(|who| self.policy.stale(who)) {
                Why::PasswordChanged
            } else {
                Why::PasswordNeeded
            };
            return Err(why);
        }
        // Windows marks the session as locked a moment after the lock screen
        // appears, so a desktop only means "ask again".
        if !self.world.screen().asks_for_sign_in() {
            return Err(Why::NotReady);
        }
        self.start(Job::SignIn).map_err(Block::why)
    }
    fn sign_in(&mut self, id: u64, asked: Asked, caller: Sender<Update>) {
        if self.policy.misses() > 0 {
            let _ = caller.send(Update::Tries(self.policy.misses()));
        }
        match self.admit_sign_in(&asked) {
            Ok(()) => {
                let _ = caller.send(Update::Preparing);
                self.attempt = Some(Attempt {
                    id,
                    asked,
                    caller,
                    over: false,
                    last: None,
                });
            }
            Err(why) => {
                if why != Why::NotReady {
                    self.world.log(&format!("Sign-in check refused: {why:?}."));
                }
                // Without a SID, even if it is about one person: nobody has touched the sensor.
                let _ = caller.send(Update::Refused(why, None));
            }
        }
    }
    /// The first final answer counts. Later ones are dropped.
    fn tell(&mut self, update: Update) {
        if let Some(attempt) = self.attempt.as_mut().filter(|a| !a.over) {
            attempt.over = matches!(update, Update::Granted(_) | Update::Refused(..));
            let _ = attempt.caller.send(update);
        }
    }
    /// End the attempt early and give the T1 back.
    fn abandon(&mut self, why: Why) {
        if self.attempt.as_ref().is_some_and(|a| !a.over) {
            self.tell(Update::Refused(why, None));
            self.world.cancel();
        }
    }
    fn save_policy(&mut self) -> bool {
        let saved = self.world.save_policy(&self.policy);
        if !saved {
            self.world.log("The sign-in state could not be saved.");
        }
        saved
    }
    fn answered(&mut self, answer: Answer) {
        let missed = answer == Answer::Rejected;
        let mut saved = true;
        if missed && self.running == Some(Job::SignIn) {
            // Counts even if the tile was left before the answer came.
            let people = self.people();
            self.policy.missed(&people);
            saved = self.save_policy();
        }
        let Some(attempt) = self.attempt.as_mut().filter(|a| !a.over) else {
            return;
        };
        attempt.last = Some(answer.clone());
        if missed {
            self.tell(Update::Tries(self.policy.misses()));
            self.tell(Update::Missed);
        }
        match answer {
            Answer::Matched(who) => self.release(&who),
            // If the count cannot be saved, a restart would forget it.
            Answer::Rejected if !saved || self.policy.exhausted() => {
                self.abandon(Why::PasswordNeeded);
            }
            Answer::Rejected | Answer::Cancelled | Answer::TimedOut => (),
        }
    }
    /// The T1 named this person's finger. Does it open anything here and now?
    fn admit(&self, who: &str) -> Result<(), Why> {
        let attempt = self.attempt.as_ref().ok_or(Why::Stopped)?;
        if !self.offered(&attempt.asked, who) {
            return Err(Why::NotHere);
        }
        // The check goes on with the fingers it began with, also after someone was removed.
        if !self.listed(who) || !self.world.passwords().iter().any(|one| one == who) {
            return Err(Why::NotSetUp);
        }
        self.policy.admit(who)
    }
    /// The only place where a password leaves the service. The T1's security
    /// session has closed cleanly by now, see `biometric::serve`.
    fn release(&mut self, who: &str) {
        if self.stopping || self.asleep || !self.world.screen().asks_for_sign_in() {
            return self.abandon(Why::Stopped);
        }
        if let Err(why) = self.admit(who) {
            self.world.log(&format!(
                "Finger recognized, but it opens nothing now: {why:?}."
            ));
            // The check ends by itself after a match.
            return self.tell(Update::Refused(why, Some(who.into())));
        }
        let Some(credential) = self.world.credential(who) else {
            self.world.log("The stored password could not be read.");
            return self.abandon(Why::Unavailable);
        };
        // Written down first, so a crash can never send it twice.
        self.released = self.attempt.as_ref().map(|a| Released {
            id: a.id,
            who: who.into(),
            at: Instant::now(),
        });
        self.policy.released(who);
        if !self.save_policy() {
            return self.abandon(Why::Unavailable);
        }
        self.world
            .log("Finger recognized. The password was given to the Windows sign-in screen.");
        self.tell(Update::Granted(credential));
    }
    fn hung_up(&mut self, id: u64, sent: bool) {
        if self.attempt.as_ref().is_some_and(|a| a.id == id) {
            self.abandon(Why::Stopped);
        }
        if sent {
            return;
        }
        if let Some(released) = self.released.take_if(|r| r.id == id) {
            self.policy.unsent(&released.who);
            self.save_policy();
            self.world
                .log("The sign-in screen was gone, so the password was not sent.");
        }
    }
    /// The sign-in screen did its work, whoever signed in.
    fn past_the_sign_in_screen(&mut self) {
        self.world.tile_works();
        // Signing in another way ends a check that is still waiting.
        self.abandon(Why::Stopped);
    }
    /// Call this every few seconds.
    pub fn tick(&mut self, now: Instant) {
        let stays = |a: &mut Arrival| now.saturating_duration_since(a.at) >= STAYS;
        if let Some(arrival) = self.arrival.take_if(stays)
            && self.world.screen() == Screen::Desktop
            && self.world.console() == Some(arrival.session)
        {
            if arrival.connected {
                self.past_the_sign_in_screen();
            }
            self.confirmed(arrival.session);
        }
        if now.saturating_duration_since(self.saving.asked) >= ASKS {
            self.stop_saving("nobody waits for it any more");
        }
        self.settle_diagnostics(now);
        self.look_again(now);
        self.prepare_after_waking(now);
    }
    /// Did the password that was just released start this session, or open it again?
    fn answers_a_release(&self, session: u32) -> bool {
        self.released.as_ref().is_some_and(|r| {
            r.at.elapsed() < ANSWERS && self.world.person_of(session).as_ref() == Some(&r.who)
        })
    }
    /// A person proved to Windows who they are. For the count of wrong fingers one of the listed
    /// people is as good as another. What was released stays a matter of its owner.
    fn confirmed(&mut self, session: u32) {
        let Some(who) = self.world.person_of(session).filter(|who| self.listed(who)) else {
            return;
        };
        // Not if Windows refused or never used it, and the person then typed their password.
        let released = self.released.take_if(|r| r.who == who);
        let by_finger = released.is_some_and(|r| r.at.elapsed() < ANSWERS);
        let before = self.policy.clone();
        self.policy.signed_in(&who);
        if self.policy != before {
            if by_finger {
                self.world.log("Windows completed the sign-in.");
                self.world.finger_works();
            }
            self.save_policy();
        }
    }
    /// The words are for the log.
    fn stop_saving(&mut self, why: &str) {
        if matches!(self.running, Some(Job::Enroll(_))) && !self.saving.stopped {
            self.saving.stopped = true;
            self.world.log(&format!("Saving a finger stops: {why}."));
            self.world.cancel();
        }
    }
    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Recovered(state) => {
                self.checking = false;
                self.busy = (state == Recovered::Busy).then(Instant::now);
                let before = self.recovered.replace(state);
                if before == Some(state) {
                    return;
                }
                let what = match before {
                    None => "Service started",
                    Some(_) => "Looked again",
                };
                self.world.log(&format!(
                    "{what}{}",
                    match state {
                        Recovered::Clean => ". The T1 is in its normal mode.",
                        Recovered::Restored =>
                            ". An unfinished change was undone and the T1 is normal.",
                        Recovered::Unused => ". No finger was saved yet.",
                        Recovered::Busy => " while another program was using the T1.",
                        Recovered::Failed => ", but the T1 is not confirmed as normal.",
                    }
                ));
                if before.is_none() {
                    self.fire(Trigger::Boot);
                }
                self.prepare();
            }
            Event::Locked(session) => {
                self.arrival.take_if(|a| a.session == session);
                self.stop_saving("the screen was locked");
                self.fire(Trigger::Lock);
            }
            Event::LoggedOn(session) => {
                self.past_the_sign_in_screen();
                self.arrived(session, false);
            }
            Event::Unlocked(session) => {
                self.arrival = None;
                self.past_the_sign_in_screen();
                self.confirmed(session);
            }
            Event::Connected(session) => {
                self.stop_saving("the screen shows something else");
                self.arrival = None;
                if self.world.person_of(session).is_some() {
                    self.arrived(session, true);
                }
            }
            Event::Suspending(ack) => {
                self.asleep = true;
                self.awake = None;
                if self.running.is_some() {
                    self.world
                        .log("The Mac is going to sleep. Stopping the sensor.");
                    self.saving.slept = true;
                    self.world.cancel();
                    self.sleeper = Some(ack);
                }
            }
            Event::Resumed => {
                self.asleep = false;
                self.awake = Some(Instant::now());
                self.fire(Trigger::Resume);
            }
            Event::Stopping { shutdown } => {
                self.stopping = true;
                self.shutdown = shutdown;
                if self.running.is_some() {
                    self.world.cancel();
                }
                self.settle_diagnostics(Instant::now());
            }
            Event::Diagnostics(running) => {
                self.resuming = false;
                self.quiet = None;
                if !running {
                    self.world.log(
                        "Windows' Diagnostic Policy Service did not restart. Restart the Mac.",
                    );
                }
            }
            Event::Note(note, screen) => self.note(note, screen),
            Event::Stage(stage, percent) => {
                if matches!(self.running, Some(Job::Enroll(_))) {
                    self.saving.state = Progress::Working(stage.number(), percent);
                }
            }
            Event::Finished(report) => self.finish(report),
            Event::Ask(message, reply) => {
                let (kind, body) = match self.answer(&message) {
                    Ok(body) => (OK, body),
                    Err(why) => (REFUSED, Secret(why.as_bytes().to_vec())),
                };
                let _ = reply.send(Message { kind, body });
            }
            Event::SignIn(id, asked, caller) => self.sign_in(id, asked, caller),
            Event::Gone(id, sent) => self.hung_up(id, sent),
            Event::Said(line) => self.world.log(&line),
            Event::RefusedByWindows(who, status, detail) => {
                self.world.log(&format!(
                    "Windows did not accept the sign-in of {} (0x{status:08X}, 0x{detail:08X}).",
                    self.number(&who)
                ));
                self.released.take_if(|r| r.who == who);
                self.policy.refused(&who, status, detail);
                self.save_policy();
            }
        }
    }
    /// Someone's session is on the screen. If a finger asked for it, that is enough. Waiting would
    /// lose it if the person locks at once.
    fn arrived(&mut self, session: u32, connected: bool) {
        if self.answers_a_release(session) {
            self.arrival = None;
            if connected {
                self.past_the_sign_in_screen();
            }
            self.confirmed(session);
        } else {
            self.arrival = Some(Arrival {
                session,
                at: Instant::now(),
                connected,
            });
        }
    }
    fn note(&mut self, note: Note, screen: Screen) {
        let line = match &note {
            Note::Ready { restored } => format!(
                "T1 ready{}.",
                if *restored {
                    ", saved fingers loaded"
                } else {
                    ""
                }
            ),
            Note::Touch(n) => format!("Touch the sensor now (try {n})."),
            Note::Answer(n, answer) => format!(
                "Try {n}: {}",
                match answer {
                    Answer::Matched(who) => format!("finger of {} recognized", self.number(who)),
                    Answer::Rejected => "finger not recognized".into(),
                    Answer::Cancelled => "stopped".into(),
                    Answer::TimedOut => "no touch in time".into(),
                }
            ),
        };
        self.world.log(&format!("{line} [{}]", screen.words()));
        match note {
            Note::Ready { .. } => (),
            Note::Touch(_) => self.tell(Update::Touch),
            Note::Answer(_, answer) => self.answered(answer),
        }
    }
    fn finish(&mut self, report: Report) {
        let job = self.running.take();
        let verdict = judge(report.raw);
        let ending = if matches!(job, Some(Job::Enroll(_))) {
            enroll::ending(report.raw)
        } else {
            verdict.ending
        };
        self.guard.finished(ending, Instant::now());
        self.world.save_guard(self.guard.save());
        if job == Some(Job::Prepare) || ending == Ending::Clean {
            self.world.prepared();
        }
        let said = job
            .as_ref()
            .map_or("Finished".into(), |j| j.said("finished"));
        let line = match job {
            Some(Job::Enroll(_)) => {
                let saved = trial::saved(report.raw);
                self.saving.state = match enroll::outcome(report.raw, self.saving.slept) {
                    Ok(words) => Progress::Done(words.into()),
                    Err(why) => Progress::Failed(why),
                };
                self.publish();
                format!("{said}: {}.", if saved { "saved" } else { "not saved" })
            }
            Some(Job::Prepare | Job::Tidy) => format!("{said}. {}", verdict.words),
            _ if report.matched => format!("{said}: MATCH. {}", verdict.words),
            _ => format!("{said}: NO MATCH. {}", verdict.words),
        };
        self.world
            .log(&format!("{line} Code 0x{:08X}.", report.raw));
        let last = self.attempt.as_mut().and_then(|a| a.last.take());
        let why = match (ending, last) {
            (Ending::Clean, Some(Answer::Rejected)) => Why::NoMatch,
            (Ending::Clean, _) => Why::NoTouch,
            (Ending::Cancelled, _) => Why::Stopped,
            // The tile asks again by itself.
            _ if busy(report.raw) => Why::NotReady,
            _ => Why::Unavailable,
        };
        self.tell(Update::Refused(why, None));
        self.attempt = None;
        if !report.timing.is_empty() {
            self.world
                .log(&format!("Time in milliseconds: {}.", report.timing));
        }
        if self.guard.blocked() {
            self.world.log(
                "The sensor stays off until the Mac has been shut down fully and started again.",
            );
        }
        self.sleeper = None;
        let now = Instant::now();
        self.quiet = Some(now);
        self.settle_diagnostics(now);
    }
    fn answer(&mut self, message: &Message) -> Reply {
        let text = |s: String| Ok(Secret(s.into_bytes()));
        let command = Command::decode(message.kind).ok_or("Unknown command.")?;
        match command {
            Command::Status => text(self.status()),
            Command::Results => text(self.world.history()),
            Command::Test(Trigger::Now) => {
                self.start(Job::Test(Trigger::Now)).map_err(Block::words)?;
                text("Started. To see how it goes: t1winbridge results".into())
            }
            Command::Test(trigger) => {
                if self.people().is_empty() {
                    return Err(Block::NoRecords.words());
                }
                if self.guard.blocked() {
                    return Err(Block::Protected.words());
                }
                if !self.world.queue(Some(trigger)) {
                    return Err("The test could not be saved.");
                }
                self.world
                    .log(&format!("Test queued ({}).", trigger.word()));
                text(format!("One test will run {}.", trigger.when()))
            }
            Command::Cancel => {
                let cleared = self.world.queue(None);
                match self.running {
                    // The next one would only have to do it again.
                    None | Some(Job::Tidy) => (),
                    Some(Job::Enroll(_)) => self.stop_saving("someone asked for that"),
                    Some(_) => self.world.cancel(),
                }
                if cleared {
                    text("Any queued or running test was stopped.".into())
                } else {
                    Err("The queued test could not be cleared.")
                }
            }
            Command::Facts => text(self.facts().encode()),
            Command::Enroll => {
                self.enroll(&Finger::decode(&message.text()).ok_or(UNCLEAR)?)?;
                text("Started.".into())
            }
            Command::Progress => {
                self.saving.asked = Instant::now();
                text(self.saving.state.encode())
            }
            Command::Remove => {
                self.remove(&message.text())?;
                text("Removed. Their fingers and their password open nothing any more.".into())
            }
            Command::RemoveFinger => {
                self.remove_finger(&Finger::decode(&message.text()).ok_or(UNCLEAR)?)?;
                text("Removed. That finger opens nothing any more.".into())
            }
            Command::SetPassword => {
                self.set_password(&message.body)?;
                text("Windows confirmed the password, and the service stored it.".into())
            }
            Command::ForgetPassword => {
                self.abandon(Why::Stopped);
                let had = !self.world.passwords().is_empty();
                let gone = self.world.forget_passwords();
                self.publish();
                if !gone {
                    return Err("The stored passwords could not be deleted.");
                }
                if had {
                    self.world.log("All stored passwords were deleted.");
                }
                text("The service holds no password. Touch ID sign-in is off.".into())
            }
        }
    }
    fn enroll(&mut self, finger: &Finger) -> Result<(), &'static str> {
        let who = finger.who.as_str();
        enroll::allowed(&self.facts().people.ok_or(enroll::DAMAGED)?, finger)?;
        if !self.world.exists(who) {
            return Err(GONE);
        }
        if self.world.screen() != Screen::Desktop {
            return Err("Sign in to Windows first, then save the finger.");
        }
        if !self.world.linked() {
            return Err(LINKS);
        }
        self.start(Job::Enroll(who.into()))
            .map_err(|block| match block {
                // It passes by itself, so it is worth waiting for.
                Block::Starting | Block::OtherProgram | Block::Resting => IN_USE,
                _ => block.words(),
            })?;
        self.saving = Saving::new(Progress::Working(Stage::Preparing.number(), 0));
        Ok(())
    }
    fn remove(&mut self, who: &str) -> Result<(), &'static str> {
        let people = owners(&self.world.fingers().ok_or(enroll::DAMAGED)?);
        let listed = people.iter().any(|(one, _)| one == who);
        if listed && people.len() == 1 {
            return Err(ONLY);
        }
        if !listed && !self.world.passwords().iter().any(|one| one == who) {
            return Err(enroll::NOT_LISTED);
        }
        // Saved a moment ago, and the T1 is not back yet.
        if self.running == Some(Job::Enroll(who.into())) {
            return Err(IN_USE);
        }
        let number = self.number(who);
        let done = self.world.remove(who);
        self.publish();
        if done.is_ok() || !self.listed(who) {
            self.released.take_if(|r| r.who == who);
            self.policy.forget(who);
            self.save_policy();
            let what = if done.is_ok() {
                "fingers and password"
            } else {
                "fingers, but not the password"
            };
            self.world.log(&format!("Removed {number}: {what}."));
            self.tidy();
        }
        done
    }
    fn remove_finger(&mut self, finger: &Finger) -> Result<(), &'static str> {
        let who = finger.who.as_str();
        let people = owners(&self.world.fingers().ok_or(enroll::DAMAGED)?);
        let person = people.iter().find(|(one, _)| one == who);
        let (_, have) = person.ok_or(enroll::NOT_LISTED)?;
        if finger.number > *have {
            return Err(NO_FINGER);
        }
        if *have < 2 {
            return Err(LAST_FINGER);
        }
        if self.running == Some(Job::Enroll(who.into())) {
            return Err(IN_USE);
        }
        // A check goes on with the fingers it began with. The owner stays listed, so nothing else
        // would keep this finger out.
        self.abandon(Why::Stopped);
        let before = self.number(who);
        self.world.remove_finger(finger)?;
        // The numbers follow the order of the fingers. So another person can have this one now.
        let now = self.number(who);
        let after = if now == before {
            String::new()
        } else {
            format!(", who is {now} from now on")
        };
        self.world
            .log(&format!("Removed a finger of {before}{after}."));
        self.tidy();
        Ok(())
    }
    /// If it cannot be now, the T1 lets go of the finger when the next one is saved.
    fn tidy(&mut self) {
        let _ = self.start(Job::Tidy);
    }
    fn set_password(&mut self, body: &Secret) -> Result<(), &'static str> {
        let new = Stored::decode(&body.0).ok_or("That password cannot be used.")?;
        let who = new.sid.clone();
        if !self.listed(&who) {
            return Err("Save a finger for this person first.");
        }
        if !matches!(self.running, None | Some(Job::Prepare | Job::Tidy)) {
            return Err(IN_USE);
        }
        if self.world.screen() != Screen::Desktop {
            return Err("Sign in to Windows first, then set the password.");
        }
        self.world.set_password(new)?;
        self.released.take_if(|r| r.who == who);
        self.policy.new_password(&who);
        // Not saved, it is stricter than it has to be after a restart. That does no harm.
        self.save_policy();
        let told = self.publish();
        self.world.log(&format!(
            "The password of {} was stored.",
            self.number(&who)
        ));
        told.then_some(()).ok_or(
            "The password is stored, but the sign-in screen does not know it yet. Restart the Mac.",
        )
    }
    fn facts(&self) -> Facts {
        let passwords = self.world.passwords();
        let person = |(sid, fingers): (String, u8)| Person {
            fingers,
            password: passwords.contains(&sid),
            refused: self.policy.stale(&sid),
            sid,
        };
        let fingers = self.world.fingers();
        Facts {
            linked: self.world.linked(),
            people: fingers.map(|all| owners(&all).into_iter().map(person).collect()),
        }
    }
    fn status(&self) -> String {
        let people = self.people();
        let passwords = self.world.passwords();
        let mut text = format!(
            "Saved fingers: {}\nPeople: {} of {PEOPLE}\nStored passwords: {}\nDriver links: {}\n\
             Running: {}\nQueued: {}\nT1 at startup: {}\nProtection: {}\nSign-in tile: {}\n\
             Touch ID sign-in: {}",
            self.world.fingers().map_or("damaged".into(), |all| format!(
                "{} of {FINGERS}",
                all.len()
            )),
            people.len(),
            passwords.len(),
            if self.world.linked() {
                "present"
            } else {
                "missing, run: t1winbridge repair"
            },
            match &self.running {
                None => "nothing",
                Some(Job::Test(trigger)) => trigger.word(),
                Some(Job::SignIn) => "sign-in check",
                Some(Job::Prepare) => "preparation",
                Some(Job::Enroll(_)) => "saving a finger",
                Some(Job::Tidy) => "taking out old fingers",
            },
            self.world
                .queued()
                .map_or("nothing".into(), |t| format!("one test {}", t.when())),
            match self.recovered {
                None => "still checking",
                Some(Recovered::Clean) => "normal",
                Some(Recovered::Restored) => "normal, after undoing an unfinished change",
                Some(Recovered::Unused) => "not checked, no finger was saved yet",
                Some(Recovered::Busy) => "in use by another program",
                Some(Recovered::Failed) => "not confirmed as normal",
            },
            if self.guard.blocked() {
                "blocked until a full shutdown and start"
            } else {
                "ready"
            },
            if self.world.tile_installed() {
                "installed"
            } else {
                "not installed"
            },
            if passwords.is_empty() {
                "off, no password stored".into()
            } else {
                self.policy.words()
            }
        );
        for who in people.iter().filter(|who| passwords.contains(who)) {
            if let Some(words) = self.policy.words_about(who) {
                let number = self.number(who);
                text += &format!("\n{}{}: {words}.", number[..1].to_uppercase(), &number[1..]);
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{account::Wide, check::tests::whose, verdict::tests::status};
    use std::sync::mpsc::{Receiver, channel};
    use t1_windows::biometric::Step;

    const A: &str = "S-1-5-21-1";
    const B: &str = "S-1-5-21-2";
    const C: &str = "S-1-5-21-3";
    /// Whose session each number is. All others are sign-in screens.
    const SESSIONS: [(u32, &str); 3] = [(1, A), (2, B), (9, "S-1-5-21-9")];

    struct Fake {
        begun: Vec<Job>,
        cancels: usize,
        queued: Option<Trigger>,
        queue_works: bool,
        fingers: Option<Vec<String>>,
        passwords: Vec<String>,
        /// Removing works only so far: the password, and then the fingers.
        removable: usize,
        /// Whom the sign-in screen shows a fingerprint for.
        shown: Vec<String>,
        linked: bool,
        console: u32,
        guard: u32,
        preparing: bool,
        log: Vec<String>,
        screen: Screen,
        policy: Option<Policy>,
        policy_works: bool,
        working: usize,
        by_finger: usize,
        resumed: usize,
        forgotten: usize,
        recovers: usize,
    }
    impl World for Fake {
        fn recover(&mut self) {
            self.recovers += 1;
        }
        fn resume_diagnostics(&mut self) {
            self.resumed += 1;
        }
        fn forget_diagnostics(&mut self) {
            self.forgotten += 1;
        }
        fn begin(&mut self, job: Job) {
            // A test must be off the queue before the T1 is touched.
            assert!(!matches!(job, Job::Test(_)) || self.queued.is_none());
            self.begun.push(job);
        }
        fn screen(&self) -> Screen {
            self.screen
        }
        fn save_policy(&mut self, policy: &Policy) -> bool {
            if self.policy_works {
                self.policy = Some(policy.clone());
            }
            self.policy_works
        }
        fn fingers(&self) -> Option<Vec<String>> {
            self.fingers.clone()
        }
        fn passwords(&self) -> Vec<String> {
            self.passwords.clone()
        }
        fn exists(&self, who: &str) -> bool {
            who != "S-1-5-21-404"
        }
        fn set_password(&mut self, new: Stored) -> Result<(), &'static str> {
            if new.encode().unwrap().0 != typed(&new.sid, "right") {
                return Err("wrong");
            }
            self.passwords.retain(|one| *one != new.sid);
            self.passwords.push(new.sid);
            Ok(())
        }
        fn remove(&mut self, who: &str) -> Result<(), &'static str> {
            if self.removable > 0 {
                self.passwords.retain(|one| one != who);
            }
            if self.removable > 1 {
                self.fingers.as_mut().unwrap().retain(|one| one != who);
            }
            (self.removable > 1).then_some(()).ok_or("stuck")
        }
        fn remove_finger(&mut self, finger: &Finger) -> Result<(), &'static str> {
            if self.removable < 2 {
                return Err("stuck");
            }
            let fingers = self.fingers.as_mut().unwrap();
            let theirs = fingers
                .iter()
                .enumerate()
                .filter(|(_, one)| **one == finger.who);
            let (at, _) = theirs.clone().nth(finger.number as usize - 1).unwrap();
            fingers.remove(at);
            Ok(())
        }
        fn forget_passwords(&mut self) -> bool {
            self.passwords.clear();
            true
        }
        fn credential(&mut self, who: &str) -> Option<Secret> {
            // Must be written down before it can be used.
            let has = self.passwords.iter().any(|one| one == who);
            has.then(|| Secret(password(who).into_bytes()))
        }
        fn person_of(&self, session: u32) -> Option<String> {
            let one = SESSIONS.iter().find(|(number, _)| *number == session);
            one.map(|(_, who)| (*who).into())
        }
        fn console(&self) -> Option<u32> {
            Some(self.console)
        }
        fn show_tile_for(&mut self, people: &[String]) -> bool {
            self.shown = people.to_vec();
            true
        }
        fn tile_works(&mut self) {
            self.working += 1;
        }
        fn finger_works(&mut self) {
            self.by_finger += 1;
        }
        fn tile_installed(&self) -> bool {
            true
        }
        fn cancel(&mut self) {
            self.cancels += 1;
        }
        fn queued(&self) -> Option<Trigger> {
            self.queued
        }
        fn queue(&mut self, next: Option<Trigger>) -> bool {
            if self.queue_works {
                self.queued = next;
            }
            self.queue_works
        }
        fn save_guard(&mut self, value: u32) {
            self.guard = value;
        }
        fn preparing(&mut self) -> bool {
            !std::mem::replace(&mut self.preparing, true)
        }
        fn prepared(&mut self) {
            self.preparing = false;
        }
        fn linked(&self) -> bool {
            self.linked
        }
        fn log(&mut self, line: &str) {
            self.log.push(line.into());
        }
        fn history(&self) -> String {
            self.log.join("\n")
        }
    }
    fn password(who: &str) -> String {
        format!("password of {who}")
    }
    fn typed(who: &str, password: &str) -> Vec<u8> {
        let units: Vec<u16> = password.encode_utf16().collect();
        let new = Stored::new(who, Wide::new(units.into_iter())).ok().unwrap();
        new.encode().unwrap().0.clone()
    }
    fn host(recovered: Option<Recovered>) -> Host<Fake> {
        let world = Fake {
            begun: vec![],
            cancels: 0,
            queued: None,
            queue_works: true,
            fingers: Some(vec![A.into()]),
            passwords: vec![],
            removable: 2,
            shown: vec![],
            linked: true,
            console: 1,
            guard: 0,
            preparing: false,
            log: vec![],
            screen: Screen::Desktop,
            policy: None,
            policy_works: true,
            working: 0,
            by_finger: 0,
            resumed: 0,
            forgotten: 0,
            recovers: 0,
        };
        let mut h = Host::new(world, Guard::restore(Some(0)), Policy::default());
        if let Some(r) = recovered {
            h.handle(Event::Recovered(r));
        }
        h
    }
    fn ask(h: &mut Host<Fake>, command: Command) -> (u8, String) {
        ask_about(h, command, b"")
    }
    fn ask_about(h: &mut Host<Fake>, command: Command, body: &[u8]) -> (u8, String) {
        let (tx, rx) = channel();
        h.handle(Event::Ask(Message::new(command.code(), body), tx));
        let m = rx.recv().unwrap();
        (m.kind, m.text())
    }
    fn report(step: Step, detail: u8, matched: bool) -> Event {
        Event::Finished(Report {
            raw: status(step, detail),
            matched,
            ..Report::lost()
        })
    }

    #[test]
    fn a_t1_that_is_busy_for_a_moment_is_asked_again() {
        for (raw, told_last) in [(0x4000_0002, "NotReady"), (0x4000_0008, "Unavailable")] {
            let mut h = locked();
            let rx = tile(&mut h, 1);
            h.handle(Event::Finished(Report {
                raw,
                ..Report::lost()
            }));
            assert_eq!(told(&rx), ["preparing", told_last]);
        }
    }
    #[test]
    fn nothing_happens_unless_a_test_was_queued() {
        let mut h = host(Some(Recovered::Clean));
        for _ in 0..3 {
            h.handle(Event::Locked(1));
            h.handle(Event::Suspending(channel().0));
            h.handle(Event::Resumed);
        }
        assert!(h.world.begun.is_empty());
    }
    #[test]
    fn the_t1_is_prepared_once_after_a_start() {
        let mut h = host(None);
        h.world.passwords = vec![A.into()];
        h.handle(Event::Recovered(Recovered::Busy));
        assert!(h.world.begun.is_empty());
        h.handle(Event::Recovered(Recovered::Clean));
        assert_eq!(h.world.begun, [Job::Prepare]);
        assert!(h.world.preparing);
        assert_eq!(Job::Prepare.limits().scans, 0);
        // Someone is at the sign-in screen already. The tile asks again by itself.
        h.world.screen = Screen::SignIn;
        assert_eq!(told(&tile(&mut h, 1)), ["NotReady"]);
        h.handle(report(Step::Served, 0, false));
        assert_eq!(h.world.begun, [Job::Prepare]);
        assert!(!h.world.preparing);
        let rx = tile(&mut h, 2);
        assert_eq!(told(&rx), ["preparing"]);
        assert_eq!(h.world.begun, [Job::Prepare, Job::SignIn]);
        assert!(h.world.history().contains("Preparation finished. "));
        // Not if nobody signs in with it or something is wrong.
        for (password, state, people) in [
            (false, Recovered::Clean, Some(vec![A.into()])),
            (true, Recovered::Failed, Some(vec![A.into()])),
            (true, Recovered::Unused, Some(vec![])),
            (true, Recovered::Clean, None),
        ] {
            let mut h = host(None);
            h.world.passwords.extend(password.then(|| A.into()));
            h.world.fingers = people;
            h.handle(Event::Recovered(state));
            h.world.screen = Screen::SignIn;
            h.handle(Event::Resumed);
            h.tick(Instant::now() + WAKES);
            assert!(h.world.begun.is_empty() && !h.world.preparing);
        }
        // A queued test does the same, and more.
        let mut h = host(None);
        h.world.passwords = vec![A.into()];
        h.world.queued = Some(Trigger::Boot);
        h.handle(Event::Recovered(Recovered::Clean));
        assert_eq!(h.world.begun, [Job::Test(Trigger::Boot)]);
    }
    #[test]
    fn a_start_that_looks_like_a_wake_up_prepares_the_t1_too() {
        let later = || Instant::now() + WAKES;
        let woken = |screen| {
            let mut h = host(None);
            h.world.passwords = vec![A.into()];
            h.handle(Event::Recovered(Recovered::Clean));
            h.handle(report(Step::Served, 0, false));
            h.world.begun.clear();
            h.world.screen = screen;
            h.handle(Event::Suspending(channel().0));
            h.tick(later());
            h.handle(Event::Resumed);
            h.tick(Instant::now());
            assert!(h.world.begun.is_empty(), "too early");
            h
        };
        let mut h = woken(Screen::SignIn);
        h.tick(later());
        assert_eq!(h.world.begun, [Job::Prepare]);
        h.handle(report(Step::Served, 0, false));
        h.tick(later());
        assert_eq!(h.world.begun, [Job::Prepare], "only once");
        // Someone is signed in, so this was a sleep.
        for screen in [Screen::Locked, Screen::Desktop] {
            let mut h = woken(screen);
            h.tick(later());
            h.world.screen = Screen::SignIn;
            h.tick(later());
            assert!(h.world.begun.is_empty(), "{screen:?}");
        }
        // Windows has no screen yet. That is looked at again, but not for ever.
        for (wait, begun) in [(WAKES, 1), (SHOWS, 0)] {
            let mut h = woken(Screen::Unknown);
            h.tick(Instant::now() + wait);
            assert!(h.world.begun.is_empty());
            h.world.screen = Screen::SignIn;
            h.tick(later());
            assert_eq!(h.world.begun.len(), begun);
        }
        // A check came first, and it did the work.
        let mut h = woken(Screen::SignIn);
        let _rx = tile(&mut h, 1);
        h.tick(later());
        h.handle(report(Step::Served, 0, false));
        h.tick(later());
        assert_eq!(h.world.begun, [Job::SignIn]);
        // It went to sleep again, or the service has to end.
        for event in [
            Event::Suspending(channel().0),
            Event::Stopping { shutdown: true },
        ] {
            let mut h = woken(Screen::SignIn);
            h.handle(event);
            h.tick(later());
            assert!(h.world.begun.is_empty() && !h.world.preparing);
        }
    }
    #[test]
    fn a_crash_during_a_preparation_does_not_come_back() {
        let mut h = host(None);
        h.world.passwords = vec![A.into()];
        h.world.preparing = true;
        h.handle(Event::Recovered(Recovered::Clean));
        assert!(h.world.begun.is_empty() && h.world.preparing);
        // Someone signs in with a finger, and that goes well.
        h.world.screen = Screen::SignIn;
        assert_eq!(told(&tile(&mut h, 1)), ["preparing"]);
        h.handle(report(Step::Served, 0, false));
        assert!(!h.world.preparing);
        // An ordinary error is counted, like after any check.
        let mut h = host(None);
        h.world.passwords = vec![A.into()];
        h.handle(Event::Recovered(Recovered::Clean));
        h.handle(report(Step::Match, 125, false));
        assert!(!h.world.preparing && h.world.guard == 1);
    }
    #[test]
    fn each_queued_test_runs_once_and_only_at_its_moment() {
        for (trigger, right, wrong) in [
            (Trigger::Lock, Event::Locked(1), Event::Resumed),
            (Trigger::Resume, Event::Resumed, Event::Locked(1)),
        ] {
            let mut h = host(Some(Recovered::Clean));
            assert_eq!(ask(&mut h, Command::Test(trigger)).0, OK);
            h.handle(wrong);
            assert!(h.world.begun.is_empty());
            h.handle(right);
            assert_eq!(h.world.begun, [Job::Test(trigger)]);
            h.handle(report(Step::Served, 0, true));
            h.handle(Event::Locked(1));
            h.handle(Event::Resumed);
            assert_eq!(h.world.begun, [Job::Test(trigger)]);
        }
        let mut h = host(None);
        ask(&mut h, Command::Test(Trigger::Boot));
        h.handle(Event::Locked(1));
        assert!(h.world.begun.is_empty());
        h.handle(Event::Recovered(Recovered::Clean));
        assert_eq!(h.world.begun, [Job::Test(Trigger::Boot)]);
    }
    #[test]
    fn a_test_that_cannot_leave_the_queue_does_not_run() {
        let mut h = host(Some(Recovered::Clean));
        h.world.queued = Some(Trigger::Lock);
        h.world.queue_works = false;
        h.handle(Event::Locked(1));
        assert!(h.world.begun.is_empty());
    }
    #[test]
    fn unsafe_states_refuse_every_test() {
        for state in [None, Some(Recovered::Failed), Some(Recovered::Busy)] {
            let mut h = host(state);
            assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
            assert!(h.world.begun.is_empty());
        }
        for people in [None, Some(vec![])] {
            let mut h = host(Some(Recovered::Clean));
            h.world.fingers = people;
            for t in Trigger::ALL {
                assert_eq!(ask(&mut h, Command::Test(t)).0, REFUSED);
            }
            assert!(h.world.begun.is_empty() && h.world.queued.is_none());
        }
    }
    #[test]
    fn a_lock_up_stops_all_later_tests() {
        let mut h = host(Some(Recovered::Clean));
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, OK);
        h.handle(report(Step::Relay, 133, false));
        assert!(Guard::restore(Some(h.world.guard)).blocked());
        for t in Trigger::ALL {
            assert_eq!(ask(&mut h, Command::Test(t)).0, REFUSED);
        }
        assert_eq!(h.world.begun.len(), 1);
    }
    #[test]
    fn sleep_waits_for_the_t1_to_be_returned() {
        let mut h = host(Some(Recovered::Clean));
        let (ack, idle) = channel::<()>();
        h.handle(Event::Suspending(ack));
        assert!(idle.recv().is_err(), "idle service must not delay sleep");
        h.handle(Event::Resumed);

        ask(&mut h, Command::Test(Trigger::Now));
        let (ack, idle) = channel::<()>();
        h.handle(Event::Suspending(ack));
        assert_eq!(h.world.cancels, 1);
        assert!(idle.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty));
        h.handle(report(Step::Cancelled, 103, false));
        assert!(idle.try_recv() == Err(std::sync::mpsc::TryRecvError::Disconnected));
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
    }
    #[test]
    fn the_service_exits_only_when_the_t1_is_returned() {
        let mut h = host(None);
        h.handle(Event::Stopping { shutdown: false });
        assert!(!h.done(), "startup repair must finish first");
        h.handle(Event::Recovered(Recovered::Clean));
        assert!(h.done());

        for shutdown in [false, true] {
            let mut h = host(Some(Recovered::Clean));
            ask(&mut h, Command::Test(Trigger::Now));
            h.handle(Event::Stopping { shutdown });
            assert!(!h.done() && h.world.cancels == 1);
            assert_eq!((h.world.resumed, h.world.forgotten), (0, 0));
            h.handle(report(Step::Cancelled, 103, false));
            if shutdown {
                assert_eq!((h.world.resumed, h.world.forgotten), (0, 1));
            } else {
                assert_eq!((h.world.resumed, h.world.forgotten), (1, 0));
                assert!(!h.done(), "the diagnostics service must run first");
                h.handle(Event::Diagnostics(true));
            }
            assert!(h.done());
            assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
        }
    }
    #[test]
    fn a_t1_that_was_in_use_at_the_start_is_looked_at_again() {
        let later = || Instant::now() + AGAIN;
        let mut h = host(Some(Recovered::Busy));
        h.tick(Instant::now());
        assert_eq!(h.world.recovers, 0);
        for _ in 0..3 {
            h.tick(later());
        }
        assert_eq!(h.world.recovers, 1, "one at a time");
        // The app is still making the driver links. It waits then.
        assert_eq!(enroll(&mut h, B), (REFUSED, IN_USE.into()));
        h.handle(Event::Recovered(Recovered::Busy));
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
        h.tick(later());
        // A test for the next start must not run now.
        ask(&mut h, Command::Test(Trigger::Boot));
        h.handle(Event::Recovered(Recovered::Clean));
        assert_eq!((h.world.recovers, h.world.begun.len()), (2, 0));
        assert_eq!(h.world.queued, Some(Trigger::Boot));
        ask(&mut h, Command::Cancel);
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, OK);
        h.tick(later());
        assert_eq!(h.world.recovers, 2);
        let started = |l: &&String| l.contains("while another program");
        assert_eq!(h.world.log.iter().filter(started).count(), 1);

        // Not while the Mac goes to sleep, and the service waits for the end of it.
        let mut h = host(Some(Recovered::Busy));
        h.handle(Event::Suspending(channel().0));
        h.tick(later());
        assert_eq!(h.world.recovers, 0);
        h.handle(Event::Resumed);
        h.tick(later());
        assert_eq!(h.world.recovers, 1);
        h.handle(Event::Stopping { shutdown: false });
        assert!(!h.done());
        h.handle(Event::Recovered(Recovered::Restored));
        assert!(h.done());
        for state in [Recovered::Clean, Recovered::Unused, Recovered::Failed] {
            let mut h = host(Some(state));
            h.tick(later());
            assert_eq!(h.world.recovers, 0);
        }
    }
    #[test]
    fn the_diagnostics_service_comes_back_once_the_sensor_is_no_longer_needed() {
        let mut h = host(Some(Recovered::Clean));
        h.tick(Instant::now() + LINGER * 2);
        assert_eq!(h.world.resumed, 0, "nothing was paused");
        ask(&mut h, Command::Test(Trigger::Now));
        h.tick(Instant::now() + LINGER * 2);
        assert_eq!(h.world.resumed, 0, "still needed");
        h.handle(report(Step::Served, 0, true));
        // The next check starts at once, and starts the wait again. Until it
        // has ended, the wait of the one before it means nothing.
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, OK);
        h.tick(Instant::now() + LINGER * 2);
        assert_eq!(h.world.resumed, 0, "still needed");
        h.handle(report(Step::Served, 0, true));
        h.tick(Instant::now());
        assert_eq!(h.world.resumed, 0);
        // Not in the middle of going to sleep.
        h.handle(Event::Suspending(channel().0));
        h.tick(Instant::now() + LINGER);
        assert_eq!(h.world.resumed, 0);
        h.handle(Event::Resumed);
        for _ in 0..3 {
            h.tick(Instant::now() + LINGER);
        }
        assert_eq!(h.world.resumed, 1);
        // Both would change the same record.
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
        h.handle(Event::Diagnostics(true));
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, OK);
        assert_eq!(h.world.forgotten, 0);
        assert!(!h.world.log.join("\n").contains("did not restart"));
        h.handle(report(Step::Served, 0, true));
        h.tick(Instant::now() + LINGER);
        h.handle(Event::Diagnostics(false));
        assert!(h.world.log.last().unwrap().contains("did not restart"));
        h.tick(Instant::now() + LINGER_LOCKED * 9);
        assert_eq!(h.world.resumed, 2);
    }
    #[test]
    fn the_diagnostics_service_stays_paused_longer_while_the_screen_is_locked() {
        for (screen, later, resumed) in [
            (Screen::Locked, LINGER, 0),
            (Screen::SignIn, LINGER, 0),
            (Screen::Desktop, LINGER, 1),
            (Screen::Unknown, LINGER, 1),
            (Screen::Locked, LINGER_LOCKED, 1),
        ] {
            let mut h = locked();
            let _rx = tile(&mut h, 1);
            h.handle(report(Step::Served, 0, false));
            h.world.screen = screen;
            h.tick(Instant::now() + later / 2);
            assert_eq!(h.world.resumed, 0);
            h.tick(Instant::now() + later);
            assert_eq!(h.world.resumed, resumed, "{screen:?}");
        }
    }
    #[test]
    fn unknown_commands_are_refused() {
        let mut h = host(Some(Recovered::Clean));
        for code in [0, 1, 15, 29, 255] {
            let (tx, rx) = channel();
            h.handle(Event::Ask(Message::new(code, b""), tx));
            assert_eq!(rx.recv().unwrap().kind, REFUSED);
        }
    }
    #[test]
    fn the_log_has_the_result_and_the_screen_but_no_records() {
        let mut h = host(Some(Recovered::Clean));
        ask(&mut h, Command::Test(Trigger::Now));
        h.handle(Event::Note(Note::Answer(1, whose(A)), Screen::Locked));
        h.handle(report(Step::Served, 0, true));
        let log = ask(&mut h, Command::Results).1;
        assert!(log.contains("finger of person 1 of 1 recognized [lock screen]"));
        assert!(log.contains("Test finished (now): MATCH."));
        let status = ask(&mut h, Command::Status).1;
        assert!(status.contains("Touch ID sign-in: off, no password stored"));
    }
    #[test]
    fn everyone_is_told_apart_but_not_named() {
        let mut h = both();
        h.policy.released(B);
        h.policy.refused(B, 0xC000_006D, 0);
        h.world.fingers = Some([A, B, C, B].map(Into::into).to_vec());
        let facts = |h: &mut Host<Fake>| Facts::decode(&ask(h, Command::Facts).1).unwrap();
        let now = facts(&mut h);
        assert!(now.linked);
        let marks = |p: &Person| (p.sid.clone(), p.fingers, p.password, p.refused);
        assert_eq!(
            now.people.unwrap().iter().map(marks).collect::<Vec<_>>(),
            [
                (A.into(), 1, true, false),
                (B.into(), 2, true, true),
                (C.into(), 1, false, false)
            ]
        );
        let status = ask(&mut h, Command::Status).1;
        for line in [
            "Saved fingers: 4 of 5",
            "People: 3 of 3",
            "Stored passwords: 2",
            "Person 2 of 3: Windows refused the stored password. Save the new one.",
        ] {
            assert!(status.lines().any(|l| l == line), "{status}");
        }
        assert!(!status.contains("S-1-") && !status.contains("Person 1"));
        h.world.fingers = None;
        assert!(facts(&mut h).people.is_none());
        let status = ask(&mut h, Command::Status).1;
        assert!(status.contains("Saved fingers: damaged"));
    }
    /// A locked Mac that is ready for Touch ID sign-in.
    fn locked() -> Host<Fake> {
        let mut h = host(Some(Recovered::Clean));
        h.world.passwords = vec![A.into()];
        h.world.screen = Screen::Locked;
        h
    }
    /// The same with two people. The screen belongs to A.
    fn both() -> Host<Fake> {
        let mut h = locked();
        h.world.fingers = Some(vec![A.into(), B.into()]);
        h.world.passwords = vec![A.into(), B.into()];
        h
    }
    /// Nobody is signed in, so the screen is for both.
    fn anyone() -> Host<Fake> {
        let mut h = both();
        h.world.screen = Screen::SignIn;
        h
    }
    fn tile(h: &mut Host<Fake>, id: u64) -> Receiver<Update> {
        let own = h.world.screen == Screen::Locked;
        tile_for(h, id, own, &[A, B])
    }
    fn tile_for(h: &mut Host<Fake>, id: u64, own: bool, shown: &[&str]) -> Receiver<Update> {
        let (tx, rx) = channel();
        let people = shown.iter().map(|who| (*who).into()).collect();
        h.handle(Event::SignIn(id, Asked { own, people }, tx));
        rx
    }
    fn says(h: &mut Host<Fake>, n: u64, answer: Answer) {
        h.handle(Event::Note(Note::Touch(n), Screen::Locked));
        h.handle(Event::Note(Note::Answer(n, answer), Screen::Locked));
    }
    fn short(who: &str) -> &'static str {
        let names = [(A, "A"), (B, "B"), (C, "C")];
        names.iter().find(|(sid, _)| *sid == who).unwrap().1
    }
    /// What the tile was told, as short words.
    fn told(rx: &Receiver<Update>) -> Vec<String> {
        rx.try_iter()
            .map(|u| match u {
                Update::Preparing => "preparing".into(),
                Update::Touch => "touch".into(),
                Update::Missed => "missed".into(),
                Update::Tries(n) => format!("{n} wrong"),
                Update::Granted(s) => String::from_utf8(s.0.clone()).unwrap(),
                Update::Refused(why, None) => format!("{why:?}"),
                Update::Refused(why, Some(who)) => format!("{why:?} {}", short(&who)),
            })
            .collect()
    }

    #[test]
    fn a_recognized_finger_releases_the_password_once() {
        let mut h = locked();
        let rx = tile(&mut h, 1);
        assert_eq!(h.world.begun, [Job::SignIn]);
        says(&mut h, 1, Answer::Rejected);
        says(&mut h, 2, whose(A));
        says(&mut h, 3, whose(A));
        h.handle(report(Step::Served, 0, true));
        assert_eq!(
            told(&rx),
            [
                "preparing",
                "touch",
                "1 wrong",
                "missed",
                "touch",
                password(A).as_str()
            ]
        );
        // Until Windows confirms a sign-in, no second release.
        let refused = ["1 wrong", "PasswordNeeded"];
        assert_eq!(told(&tile(&mut h, 2)), refused);
        h.handle(Event::Unlocked(2));
        assert_eq!(told(&tile(&mut h, 3)), refused);
        h.handle(Event::Unlocked(1));
        assert_eq!(told(&tile(&mut h, 4)), ["preparing"]);
        assert_eq!(h.world.working, 2);
        assert!(!h.world.log.join("\n").contains("password of"));
    }
    #[test]
    fn signing_in_does_not_interrupt_the_t1_while_it_tidies_up() {
        for (end, detail, blocked) in [(Step::Served, 0, false), (Step::Relay, 133, true)] {
            let mut h = locked();
            let rx = tile(&mut h, 1);
            says(&mut h, 1, whose(A));
            // All of this happens before the T1 is back.
            h.handle(Event::Unlocked(1));
            h.handle(Event::Gone(1, true));
            h.handle(Event::Locked(1));
            assert_eq!(h.world.cancels, 0);
            assert_eq!(told(&tile(&mut h, 2)), ["NotReady"]);
            h.handle(report(end, detail, !blocked));
            assert_eq!(told(&rx), ["preparing", "touch", password(A).as_str()]);
            assert_eq!(h.policy.admit(A), Ok(()));
            let next = if blocked { "Unavailable" } else { "preparing" };
            assert_eq!(told(&tile(&mut h, 3)), [next]);
        }
    }
    #[test]
    fn the_release_is_written_down_before_the_password_leaves() {
        let mut h = locked();
        let rx = tile(&mut h, 1);
        h.world.policy_works = false;
        says(&mut h, 1, whose(A));
        assert_eq!(told(&rx), ["preparing", "touch", "Unavailable"]);

        let mut h = locked();
        let rx = tile(&mut h, 1);
        says(&mut h, 1, whose(A));
        assert_eq!(*told(&rx).last().unwrap(), password(A));
        let saved = h.world.policy.unwrap();
        assert_eq!(saved.admit(A), Err(Why::PasswordNeeded));
    }
    #[test]
    fn five_wrong_fingers_end_the_attempt_and_stay_counted() {
        let mut h = locked();
        let rx = tile(&mut h, 1);
        for n in 1..=3 {
            says(&mut h, n, Answer::Rejected);
        }
        h.handle(report(Step::Served, 0, false));
        assert_eq!(told(&rx).last().unwrap(), "NoMatch");
        // The tile hears the number before each touch and after each wrong one.
        let rx = tile(&mut h, 2);
        says(&mut h, 1, Answer::Rejected);
        assert_eq!(h.world.cancels, 0);
        assert_eq!(
            told(&rx),
            ["3 wrong", "preparing", "touch", "4 wrong", "missed"]
        );
        says(&mut h, 2, Answer::Rejected);
        assert_eq!(h.world.cancels, 1);
        // The right finger comes too late now.
        says(&mut h, 3, whose(A));
        assert_eq!(told(&rx), ["touch", "5 wrong", "missed", "PasswordNeeded"]);
        h.handle(report(Step::Cancelled, 103, false));
        assert_eq!(told(&tile(&mut h, 3)), ["5 wrong", "PasswordNeeded"]);
    }
    #[test]
    fn a_match_after_the_caller_left_or_signed_in_is_worthless() {
        type Leave = fn(&mut Host<Fake>);
        let ways: [Leave; 6] = [
            |h| h.handle(Event::Gone(1, false)),
            |h| h.handle(Event::Unlocked(1)),
            |h| h.handle(Event::LoggedOn(1)),
            |h| h.handle(Event::Suspending(channel().0)),
            |h| h.handle(Event::Stopping { shutdown: false }),
            |h| h.world.screen = Screen::Desktop,
        ];
        for leave in ways {
            let mut h = locked();
            let rx = tile(&mut h, 1);
            leave(&mut h);
            says(&mut h, 1, whose(A));
            h.handle(report(Step::Cancelled, 103, false));
            let told = told(&rx);
            assert!(!told.contains(&password(A)), "{told:?}");
            assert_eq!(told.last().unwrap(), "Stopped");
            assert!(h.world.cancels > 0);
            assert_eq!(h.policy.admit(A), Ok(()));
        }
        // A late hang-up of an older attempt does not end the current one.
        let mut h = locked();
        let rx = tile(&mut h, 2);
        h.handle(Event::Gone(1, false));
        says(&mut h, 1, whose(A));
        assert_eq!(*told(&rx).last().unwrap(), password(A));
        assert_eq!(h.policy.admit(A), Err(Why::PasswordNeeded));
    }
    #[test]
    fn a_password_that_was_not_sent_needs_no_confirmation() {
        for (id, sent, expected) in [
            (1, false, Ok(())),
            (1, true, Err(Why::PasswordNeeded)),
            (2, false, Err(Why::PasswordNeeded)),
        ] {
            let mut h = locked();
            let _rx = tile(&mut h, 1);
            says(&mut h, 1, whose(A));
            h.handle(report(Step::Served, 0, true));
            h.handle(Event::Gone(id, sent));
            assert_eq!(h.policy.admit(A), expected);
            assert_eq!(h.world.policy.unwrap().admit(A), expected);
        }
    }
    #[test]
    fn a_wrong_finger_counts_even_if_the_tile_was_left() {
        let mut h = locked();
        for id in 1..=5 {
            assert_eq!(h.policy.admit(A), Ok(()));
            let _rx = tile(&mut h, id);
            h.handle(Event::Gone(id, false));
            says(&mut h, 1, Answer::Rejected);
            h.handle(report(Step::Cancelled, 103, false));
        }
        assert_eq!(h.policy.admit(A), Err(Why::PasswordNeeded));
        // Sensor tests are for the administrator and count for nothing.
        let mut h = host(Some(Recovered::Clean));
        ask(&mut h, Command::Test(Trigger::Now));
        says(&mut h, 1, Answer::Rejected);
        assert!(h.policy == Policy::default());
    }
    #[test]
    fn a_sign_in_windows_does_by_itself_does_not_reset_the_limits() {
        type Next = fn(&mut Host<Fake>);
        let cases: [(Next, bool); 5] = [
            // After an update, Windows starts the session and locks it.
            (|h| h.world.screen = Screen::Locked, false),
            (|h| h.handle(Event::Locked(1)), false),
            (|h| h.handle(Event::LoggedOn(2)), false),
            (|_| (), true),
            (
                |h| {
                    h.handle(Event::Locked(1));
                    h.handle(Event::Unlocked(1));
                },
                true,
            ),
        ];
        for (next, cleared) in cases {
            let mut h = locked();
            h.policy = Policy::locked();
            h.world.screen = Screen::Desktop;
            h.handle(Event::LoggedOn(1));
            h.tick(Instant::now());
            assert!(h.policy.admit(A).is_err());
            next(&mut h);
            h.tick(Instant::now() + STAYS);
            assert_eq!(h.policy.admit(A).is_ok(), cleared);
            // It is asked once, not whenever the desktop shows up later.
            h.world.screen = Screen::Desktop;
            h.tick(Instant::now() + STAYS * 2);
            assert_eq!(h.policy.admit(A).is_ok(), cleared);
        }
    }
    #[test]
    fn a_sign_in_started_by_the_finger_is_confirmed_at_once() {
        type Change = fn(&mut Host<Fake>);
        let cases: [(Change, u32, bool); 7] = [
            (|_| (), 1, true),
            (|_| (), 2, false),
            // The password never left, or Windows refused it.
            (|h| h.handle(Event::Gone(1, false)), 1, false),
            (
                |h| h.handle(Event::RefusedByWindows(A.into(), 0xc000_006d, 0xc000_006a)),
                1,
                false,
            ),
            (
                |h| h.handle(Event::RefusedByWindows(A.into(), 0xc000_0234, 0)),
                1,
                false,
            ),
            // Too long ago, for example an update in between.
            (|h| h.released.as_mut().unwrap().at -= ANSWERS, 1, false),
            // The service was started again in between.
            (|h| h.released = None, 1, false),
        ];
        for (change, session, at_once) in cases {
            let mut h = locked();
            h.world.screen = Screen::SignIn;
            h.policy.missed(&[]);
            let _rx = tile(&mut h, 1);
            says(&mut h, 1, whose(A));
            change(&mut h);
            h.world.screen = Screen::Desktop;
            h.handle(Event::LoggedOn(session));
            // Locked again within a second.
            h.world.screen = Screen::Locked;
            h.handle(Event::Locked(1));
            h.tick(Instant::now() + STAYS);
            assert_eq!(h.policy == Policy::default(), at_once);
            assert_eq!(h.world.policy.unwrap() == Policy::default(), at_once);
        }
    }
    #[test]
    fn the_tile_is_told_when_to_ask_again_and_when_not() {
        let mut h = locked();
        h.world.passwords.clear();
        assert_eq!(told(&tile(&mut h, 1)), ["NotSetUp"]);
        let mut h = locked();
        h.world.fingers = Some(vec![]);
        assert_eq!(told(&tile(&mut h, 1)), ["NotSetUp"]);
        let mut h = locked();
        h.world.screen = Screen::Desktop;
        assert_eq!(told(&tile(&mut h, 1)), ["NotReady"]);
        let mut h = host(None);
        h.world.passwords = vec![A.into()];
        h.world.screen = Screen::SignIn;
        assert_eq!(told(&tile(&mut h, 1)), ["NotReady"]);
        let mut h = host(Some(Recovered::Failed));
        h.world.passwords = vec![A.into()];
        h.world.screen = Screen::SignIn;
        assert_eq!(told(&tile(&mut h, 1)), ["Unavailable"]);

        let mut h = locked();
        let first = tile(&mut h, 1);
        assert_eq!(told(&tile(&mut h, 2)), ["NotReady"]);
        h.handle(report(Step::Relay, 133, false));
        assert_eq!(told(&first), ["preparing", "Unavailable"]);
        assert_eq!(told(&tile(&mut h, 3)), ["Unavailable"]);
        assert_eq!(h.world.begun.len(), 1);
    }
    #[test]
    fn no_touch_and_a_stopped_check_are_told_apart() {
        for (answer, step, why) in [
            (Some(Answer::TimedOut), Step::Served, "NoTouch"),
            (None, Step::Served, "NoTouch"),
            (Some(Answer::TimedOut), Step::Cancelled, "Stopped"),
        ] {
            let mut h = locked();
            let rx = tile(&mut h, 1);
            if let Some(answer) = answer {
                says(&mut h, 1, answer);
            }
            h.handle(report(step, 0, false));
            assert_eq!(told(&rx).last().unwrap(), why);
        }
    }
    #[test]
    fn a_password_windows_refused_is_not_sent_again() {
        let mut h = locked();
        let _rx = tile(&mut h, 1);
        says(&mut h, 1, whose(A));
        h.handle(report(Step::Served, 0, true));
        h.handle(Event::RefusedByWindows(A.into(), 0xc000_006d, 0xc000_006a));
        h.handle(Event::Unlocked(1));
        assert_eq!(told(&tile(&mut h, 2)), ["PasswordChanged"]);
        h.world.screen = Screen::Desktop;
        let set = |h: &mut Host<Fake>, password: &str| {
            ask_about(h, Command::SetPassword, &typed(A, password)).0
        };
        assert_eq!(set(&mut h, "wrong"), REFUSED);
        assert_eq!(h.policy.admit(A), Err(Why::PasswordChanged));
        assert_eq!(set(&mut h, "right"), OK);
        h.world.screen = Screen::Locked;
        assert_eq!(told(&tile(&mut h, 3)), ["preparing"]);
        // Never from the lock screen, and not while the sensor is in use.
        assert_eq!(set(&mut h, "right"), REFUSED);
        h.handle(report(Step::Served, 0, false));
        assert_eq!(set(&mut h, "right"), REFUSED);
    }
    #[test]
    fn deleting_all_passwords_ends_a_check() {
        let mut h = locked();
        let rx = tile(&mut h, 1);
        assert_eq!(ask(&mut h, Command::ForgetPassword).0, OK);
        says(&mut h, 1, whose(A));
        assert_eq!(told(&rx), ["preparing", "Stopped"]);
        assert!(h.world.passwords.is_empty() && h.world.shown.is_empty());
    }

    #[test]
    fn a_finger_opens_only_its_own_account() {
        for (first, second) in [(A, B), (B, A)] {
            let mut h = anyone();
            let rx = tile(&mut h, 1);
            says(&mut h, 1, whose(first));
            assert_eq!(told(&rx), ["preparing", "touch", password(first).as_str()]);
            assert!(h.policy.awaiting(first) && !h.policy.awaiting(second));
            h.handle(report(Step::Served, 0, true));
            // It is not clear yet what came of that. The other one can go on.
            let rx = tile(&mut h, 2);
            says(&mut h, 1, whose(second));
            assert_eq!(told(&rx), ["preparing", "touch", password(second).as_str()]);
            h.handle(report(Step::Served, 0, true));
            // Each sign-in confirms only its own password.
            let session = |who| SESSIONS.iter().find(|(_, w)| *w == who).unwrap().0;
            h.handle(Event::Unlocked(session(second)));
            assert_eq!(h.policy.admit(second), Ok(()));
            assert_eq!(h.policy.admit(first), Err(Why::PasswordNeeded));
            h.handle(Event::Unlocked(session(first)));
            assert!(h.policy == Policy::default());
            let log = h.world.log.join("\n");
            assert!(!log.contains("S-1-") && !log.contains("password of"));
            assert_eq!(h.world.by_finger, 1, "not the one that was typed");
        }
    }
    #[test]
    fn five_unknown_touches_stop_everybody_and_one_sign_in_clears_that() {
        for session in [1, 2] {
            let mut h = anyone();
            let _rx = tile(&mut h, 1);
            (1..=5).for_each(|n| says(&mut h, n, Answer::Rejected));
            h.handle(report(Step::Cancelled, 103, false));
            for who in [A, B] {
                let rx = tile_for(&mut h, 2, false, &[who]);
                assert_eq!(told(&rx), ["5 wrong", "PasswordNeeded"]);
            }
            // Not someone who has no finger here.
            h.handle(Event::Unlocked(9));
            assert_eq!(told(&tile(&mut h, 3)), ["5 wrong", "PasswordNeeded"]);
            h.handle(Event::Unlocked(session));
            assert_eq!(told(&tile(&mut h, 4)), ["preparing"]);
        }
    }
    #[test]
    fn one_password_out_of_date_stops_nobody_else() {
        let mut h = anyone();
        let _rx = tile(&mut h, 1);
        says(&mut h, 1, whose(B));
        h.handle(report(Step::Served, 0, true));
        h.handle(Event::RefusedByWindows(B.into(), 0xc000_006d, 0xc000_006a));
        // B signs in with the new password. The stored one stays the old one.
        h.handle(Event::Unlocked(2));
        let rx = tile(&mut h, 2);
        says(&mut h, 1, whose(B));
        assert_eq!(told(&rx), ["preparing", "touch", "PasswordChanged B"]);
        assert_eq!((h.policy.misses(), h.world.cancels), (0, 0));
        h.handle(report(Step::Served, 0, true));
        let alone = tile_for(&mut h, 3, false, &[B]);
        assert_eq!(told(&alone), ["PasswordChanged"]);
        let rx = tile(&mut h, 4);
        says(&mut h, 1, whose(A));
        assert_eq!(*told(&rx).last().unwrap(), password(A));
        h.handle(report(Step::Served, 0, true));
        // Now nobody is left, for two reasons, and then for one.
        assert_eq!(told(&tile(&mut h, 5)), ["PasswordNeeded"]);
        h.handle(Event::RefusedByWindows(A.into(), 0xc000_006d, 0));
        assert_eq!(told(&tile(&mut h, 6)), ["PasswordChanged"]);
    }
    #[test]
    fn a_finger_that_the_screen_has_no_use_for_gets_nothing_and_is_not_blocked() {
        type Change = fn(&mut Host<Fake>);
        let cases: [(bool, &[&str], &str, Change, &str); 7] = [
            // Someone else's lock screen, and a screen that does not show B.
            (true, &[A, B], B, |_| (), "NotHere B"),
            (false, &[A], B, |_| (), "NotHere B"),
            // The T1 still knows a finger that is not listed.
            (false, &[A, B, C], C, |_| (), "NotSetUp C"),
            // It changed after the check began.
            (
                false,
                &[A, B],
                B,
                |h| h.world.passwords = vec![A.into()],
                "NotSetUp B",
            ),
            (
                false,
                &[A, B],
                B,
                |h| {
                    ask_about(h, Command::Remove, B.as_bytes());
                },
                "NotSetUp B",
            ),
            (
                false,
                &[A, B],
                B,
                |h| {
                    h.world.fingers = Some([A, B, B].map(Into::into).to_vec());
                    ask_about(h, Command::Remove, B.as_bytes());
                },
                "NotSetUp B",
            ),
            (false, &[A, B], A, |h| h.world.fingers = None, "NotSetUp A"),
        ];
        for (own, shown, finger, change, expected) in cases {
            let mut h = both();
            let rx = tile_for(&mut h, 1, own, shown);
            change(&mut h);
            says(&mut h, 1, whose(finger));
            // Whatever comes later, this attempt is over.
            says(&mut h, 2, whose(A));
            assert_eq!(told(&rx), ["preparing", "touch", expected]);
            assert!(h.policy == Policy::default() && h.released.is_none());
            assert_eq!(h.world.cancels, 0);
            h.handle(report(Step::Served, 0, true));
            h.world.fingers = Some(vec![A.into(), B.into()]);
            h.world.passwords = vec![A.into(), B.into()];
            let rx = tile_for(&mut h, 2, false, &[A, B]);
            says(&mut h, 1, whose(finger.replace(C, B).as_str()));
            assert!(told(&rx).last().unwrap().starts_with("password of"));
        }
    }
    #[test]
    fn a_locked_session_is_only_for_its_own_user() {
        for (console, shown, passwords, expected) in [
            (1, &[A, B][..], &[A, B][..], "preparing"),
            (2, &[A, B], &[A, B], "preparing"),
            (2, &[A, B], &[A], "NotSetUp"),
            (1, &[B], &[A, B], "NotSetUp"),
            (9, &[A, B, "S-1-5-21-9"], &[A, B], "NotSetUp"),
            // Nobody is signed in there.
            (5, &[A, B], &[A, B], "NotSetUp"),
        ] {
            let mut h = both();
            h.world.console = console;
            h.world.passwords = passwords.iter().map(|who| (*who).into()).collect();
            let rx = tile_for(&mut h, 1, true, shown);
            assert_eq!(told(&rx), [expected], "{console} {shown:?}");
        }
        // The Mac shows another session now.
        let mut h = both();
        let rx = tile_for(&mut h, 1, true, &[A, B]);
        h.world.console = 2;
        says(&mut h, 1, whose(A));
        assert_eq!(told(&rx).last().unwrap(), "NotHere A");
    }
    #[test]
    fn a_sign_in_into_a_session_that_was_there_already_counts() {
        let released = || {
            let mut h = anyone();
            h.policy.missed(&[]);
            let _rx = tile(&mut h, 1);
            says(&mut h, 1, whose(B));
            h.handle(report(Step::Served, 0, true));
            h
        };
        let mut h = released();
        // Another sign-in screen, and then B's own session.
        h.handle(Event::Connected(5));
        assert!(h.policy.awaiting(B) && h.world.working == 0);
        h.handle(Event::Connected(2));
        assert!(h.policy == Policy::default() && h.world.working == 1);
        assert_eq!(h.world.by_finger, 1);
        // Someone else came, or it took too long.
        let mut h = released();
        h.handle(Event::Connected(1));
        assert!(h.policy.awaiting(B) && h.world.working == 0);
        let mut h = released();
        h.released.as_mut().unwrap().at -= ANSWERS;
        h.handle(Event::Connected(2));
        assert!(h.policy.awaiting(B));
    }
    #[test]
    fn a_session_that_only_comes_to_the_screen_counts_once_it_is_used() {
        type Next = fn(&mut Host<Fake>);
        let cases: [(Next, bool); 5] = [
            (|_| (), true),
            (|h| h.world.screen = Screen::Locked, false),
            (|h| h.handle(Event::Locked(2)), false),
            (|h| h.handle(Event::Connected(5)), false),
            (|h| h.world.console = 5, false),
        ];
        for (next, cleared) in cases {
            let mut h = anyone();
            h.policy = Policy::locked();
            h.world.console = 2;
            h.world.screen = Screen::Desktop;
            h.handle(Event::Connected(2));
            h.tick(Instant::now());
            assert!(h.policy.exhausted() && h.world.working == 0);
            next(&mut h);
            h.tick(Instant::now() + STAYS);
            assert_eq!(!h.policy.exhausted(), cleared);
            assert_eq!(h.world.working == 1, cleared);
        }
        // The lock of another session says nothing about this one.
        let mut h = anyone();
        h.policy = Policy::locked();
        h.world.screen = Screen::Desktop;
        h.handle(Event::Connected(1));
        h.handle(Event::Locked(2));
        h.tick(Instant::now() + STAYS);
        assert!(!h.policy.exhausted());
    }

    /// At the desktop, with A's finger and password.
    fn desk() -> Host<Fake> {
        let mut h = locked();
        h.world.screen = Screen::Desktop;
        h
    }
    /// This person's next finger.
    fn enroll(h: &mut Host<Fake>, who: &str) -> (u8, String) {
        let fingers = h.world.fingers.iter().flatten();
        let have = fingers.filter(|one| *one == who).count() as u8;
        finger(h, Command::Enroll, who, have + 1)
    }
    fn finger(h: &mut Host<Fake>, command: Command, who: &str, number: u8) -> (u8, String) {
        let who = who.into();
        ask_about(h, command, Finger { who, number }.encode().as_bytes())
    }
    fn progress(h: &mut Host<Fake>) -> Progress {
        Progress::decode(&ask(h, Command::Progress).1).unwrap()
    }
    fn saved(h: &mut Host<Fake>, who: &str) {
        h.world.fingers.get_or_insert_default().push(who.into());
        h.handle(Event::Finished(Report {
            raw: status(Step::Matched, 0) | 1 << 16,
            ..Report::lost()
        }));
    }
    #[test]
    fn a_second_person_gets_a_finger_and_a_password() {
        let mut h = desk();
        assert_eq!(progress(&mut h), Progress::Nothing);
        assert_eq!(enroll(&mut h, B).0, OK);
        assert_eq!(h.world.begun, [Job::Enroll(B.into())]);
        let at = |stage: Stage, percent| Progress::Working(stage.number(), percent);
        assert_eq!(progress(&mut h), at(Stage::Preparing, 0));
        h.handle(Event::Stage(Stage::Touch, 40));
        assert_eq!(progress(&mut h), at(Stage::Touch, 40));
        // Nothing else can use the sensor or change B meanwhile.
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, REFUSED);
        saved(&mut h, B);
        assert!(matches!(progress(&mut h), Progress::Done(_)));
        assert!(
            h.world.guard == 0 && h.world.shown == [A],
            "no password yet"
        );
        assert!(ask(&mut h, Command::Status).1.contains("fingers: 2 of 5"));
        let set =
            |h: &mut Host<Fake>, who| ask_about(h, Command::SetPassword, &typed(who, "right"));
        assert_eq!(set(&mut h, B).0, OK);
        assert_eq!(h.world.shown, [A, B]);
        // Not without a finger, and nothing that is unclear.
        assert!(set(&mut h, C).1.contains("Save a finger"));
        assert_eq!(ask_about(&mut h, Command::SetPassword, b"right").0, REFUSED);
        assert_eq!(h.world.passwords, [A, B]);
        // How it ended is still known after something else used the sensor.
        assert_eq!(ask(&mut h, Command::Test(Trigger::Now)).0, OK);
        h.handle(report(Step::Served, 0, true));
        assert!(matches!(progress(&mut h), Progress::Done(_)));
        let log = h.world.log.join("\n");
        assert!(!log.contains("S-1-") && log.contains("The password of person 2 of 2"));
    }
    #[test]
    fn a_second_finger_needs_no_new_password() {
        let mut h = desk();
        h.world.passwords = vec![A.into()];
        assert_eq!(enroll(&mut h, A).0, OK);
        assert_eq!(h.world.begun, [Job::Enroll(A.into())]);
        // The first one cannot go, and neither can A, before the T1 is back.
        assert_eq!(finger(&mut h, Command::RemoveFinger, A, 1).0, REFUSED);
        saved(&mut h, A);
        assert!(matches!(progress(&mut h), Progress::Done(_)));
        assert_eq!(
            (h.world.shown.clone(), h.world.passwords.len()),
            (vec![A.into()], 1)
        );
        let status = ask(&mut h, Command::Status).1;
        assert!(status.contains("fingers: 2 of 5") && status.contains("People: 1 of 3"));
        // The answer got lost, and the app asks for the same finger again.
        let again = finger(&mut h, Command::Enroll, A, 2);
        assert_eq!(again, (REFUSED, enroll::LISTED.into()));
        assert_eq!(finger(&mut h, Command::Enroll, A, 3).1, enroll::TWO);
        for unclear in ["", A, "S-1-5-21-1 0", "someone 1"] {
            for command in [Command::Enroll, Command::RemoveFinger] {
                let answer = ask_about(&mut h, command, unclear.as_bytes());
                assert_eq!(answer, (REFUSED, UNCLEAR.into()), "{unclear}");
            }
        }
        assert_eq!(h.world.begun.len(), 1);
    }
    #[test]
    fn one_of_two_fingers_can_be_removed() {
        let remove = |h: &mut Host<Fake>, who, number| {
            let (kind, words) = finger(h, Command::RemoveFinger, who, number);
            if kind == OK { "gone".into() } else { words }
        };
        let two = || {
            let mut h = both();
            h.world.fingers = Some([A, B, A].map(Into::into).to_vec());
            h.world.screen = Screen::Desktop;
            h
        };
        let mut h = two();
        for (who, number, why) in [
            (A, 3, NO_FINGER),
            (B, 1, LAST_FINGER),
            (B, 2, NO_FINGER),
            (C, 1, enroll::NOT_LISTED),
        ] {
            assert_eq!(remove(&mut h, who, number), why);
        }
        assert!(h.world.begun.is_empty() && h.world.fingers.as_ref().unwrap().len() == 3);
        // Only the finger goes. The person stays as they were.
        h.policy.released(A);
        let policy = h.policy.clone();
        assert_eq!(remove(&mut h, A, 1), "gone");
        assert_eq!(h.world.fingers, Some(vec![B.into(), A.into()]));
        assert_eq!(h.world.begun, [Job::Tidy]);
        assert!(h.policy == policy && h.world.passwords.len() == 2);
        let log = h.world.log.join("\n");
        let line = "Removed a finger of person 1 of 2, who is person 2 of 2 from now on.";
        assert!(log.contains(line) && !log.contains("S-1-"));
        assert_eq!(remove(&mut h, A, 1), LAST_FINGER);

        // A check that began with it gives nothing away, whatever finger it was.
        let mut h = two();
        h.world.screen = Screen::Locked;
        let rx = tile(&mut h, 1);
        assert_eq!(remove(&mut h, A, 2), "gone");
        assert_eq!(h.world.cancels, 1);
        says(&mut h, 1, whose(A));
        assert_eq!(told(&rx), ["preparing", "Stopped"]);
        assert!(h.released.is_none() && h.world.begun == [Job::SignIn]);
        h.handle(report(Step::Cancelled, 103, false));
        let rx = tile(&mut h, 2);
        says(&mut h, 1, whose(A));
        assert_eq!(*told(&rx).last().unwrap(), password(A));

        // It did not work: nothing is said to be gone.
        let mut h = two();
        h.world.removable = 1;
        assert_eq!(remove(&mut h, A, 2), "stuck");
        assert!(h.world.begun.is_empty() && !h.world.log.join("\n").contains("Removed"));
        h.world.fingers = None;
        assert_eq!(remove(&mut h, A, 2), enroll::DAMAGED);
    }
    #[test]
    fn the_first_person_needs_nothing_from_before() {
        let mut h = host(Some(Recovered::Unused));
        h.world.fingers = Some(vec![]);
        assert_eq!(enroll(&mut h, A).0, OK);
        saved(&mut h, A);
        assert!(matches!(progress(&mut h), Progress::Done(_)));
    }
    #[test]
    fn a_finger_is_only_saved_when_all_is_in_place() {
        type Change = fn(&mut Host<Fake>);
        let cases: [(Change, &str, &str); 10] = [
            (
                |h| h.world.fingers = Some(vec![A.into(); 2]),
                A,
                enroll::TWO,
            ),
            (
                |h| h.world.fingers = Some(vec![A.into(), C.into(), "S-1-5-21-9".into()]),
                B,
                enroll::CROWD,
            ),
            (
                |h| h.world.fingers = Some([A, A, B, C, C].map(Into::into).to_vec()),
                B,
                enroll::FULL,
            ),
            (|h| h.world.fingers = None, B, enroll::DAMAGED),
            (|_| (), "S-1-5-21-404", GONE),
            (
                |h| h.world.screen = Screen::Locked,
                B,
                "Sign in to Windows first",
            ),
            (|h| h.world.linked = false, B, LINKS),
            (
                |h| {
                    ask(h, Command::Test(Trigger::Now));
                },
                B,
                IN_USE,
            ),
            (
                |h| {
                    ask(h, Command::Test(Trigger::Now));
                    h.handle(report(Step::Relay, 133, false));
                },
                B,
                "Stopped after errors",
            ),
            (|h| h.handle(Event::Suspending(channel().0)), B, "sleep"),
        ];
        for (change, who, why) in cases {
            let mut h = desk();
            change(&mut h);
            let (kind, words) = enroll(&mut h, who);
            assert!(kind == REFUSED && words.contains(why), "{words}");
            let wanted = |job: &Job| matches!(job, Job::Enroll(_));
            assert!(!h.world.begun.iter().any(wanted));
            assert_eq!(progress(&mut h), Progress::Nothing);
        }
    }
    #[test]
    fn saving_a_finger_stops_when_nobody_waits_for_it_any_more() {
        let later = |seconds| Instant::now() + Duration::from_secs(seconds);
        let mut h = desk();
        enroll(&mut h, B);
        h.tick(later(9));
        assert_eq!(h.world.cancels, 0);
        h.saving.asked -= ASKS;
        progress(&mut h);
        h.tick(Instant::now());
        assert_eq!(h.world.cancels, 0, "someone asked just now");
        h.tick(later(10));
        h.tick(later(20));
        assert_eq!(h.world.cancels, 1);
        // The next one starts anew.
        h.handle(report(Step::Cancelled, 103, false));
        assert_eq!(progress(&mut h), Progress::Failed(enroll::STOPPED.into()));
        enroll(&mut h, B);
        h.tick(later(9));
        assert_eq!(h.world.cancels, 1);
        h.tick(later(10));
        assert_eq!(h.world.cancels, 2);
        // A check has its own limits.
        let mut h = desk();
        ask(&mut h, Command::Test(Trigger::Now));
        h.tick(later(60));
        assert_eq!(h.world.cancels, 0);
    }
    #[test]
    fn saving_a_finger_stops_at_everything_that_comes_between() {
        type Next = fn(&mut Host<Fake>);
        let all: [(Next, &str); 5] = [
            (|h| h.handle(Event::Locked(1)), "Stopped"),
            (|h| h.handle(Event::Connected(2)), "Stopped"),
            (
                |h| {
                    ask(h, Command::Cancel);
                },
                "Stopped",
            ),
            (|h| h.handle(Event::Stopping { shutdown: true }), "Stopped"),
            (
                |h| h.handle(Event::Suspending(channel().0)),
                "went to sleep",
            ),
        ];
        for (next, words) in all {
            let mut h = desk();
            enroll(&mut h, B);
            next(&mut h);
            assert_eq!(h.world.cancels, 1);
            h.handle(report(Step::Cancelled, 103, false));
            let Progress::Failed(why) = progress(&mut h) else {
                panic!("{words}");
            };
            assert!(why.contains(words), "{why}");
            assert_eq!(h.world.fingers, Some(vec![A.into()]));
        }
        // Taking old fingers out goes on, except when the Mac or the service stops.
        for (n, (next, _)) in all.into_iter().enumerate() {
            let mut h = desk();
            h.world.fingers.as_mut().unwrap().push(B.into());
            ask_about(&mut h, Command::Remove, B.as_bytes());
            assert_eq!(h.world.begun, [Job::Tidy]);
            next(&mut h);
            h.tick(Instant::now() + ASKS);
            assert_eq!(h.world.cancels, usize::from(n > 2));
        }
    }
    #[test]
    fn a_removed_person_opens_nothing_at_once() {
        let remove = |h: &mut Host<Fake>, who: &str| ask_about(h, Command::Remove, who.as_bytes());
        let two = || {
            let mut h = both();
            h.world.screen = Screen::Desktop;
            h.policy.released(B);
            h
        };
        let mut h = two();
        assert_eq!(remove(&mut h, B).0, OK);
        assert_eq!(h.world.fingers, Some(vec![A.into()]));
        assert_eq!(
            (&h.world.passwords[..], &h.world.shown[..]),
            (&[A.into()][..], &[A.into()][..])
        );
        assert!(h.policy == Policy::default());
        assert_eq!(h.world.begun, [Job::Tidy]);
        assert!(!h.world.log.join("\n").contains("S-1-"));
        // The last one stays, and so does whoever is not there.
        assert_eq!(remove(&mut h, A), (REFUSED, ONLY.into()));
        assert_eq!(remove(&mut h, B).0, REFUSED);
        assert_eq!((h.world.passwords.len(), h.world.shown.len()), (1, 1));
        // The sensor is in use. The T1 lets go of the finger later.
        let mut h = two();
        ask(&mut h, Command::Test(Trigger::Now));
        assert_eq!(remove(&mut h, A).0, OK);
        assert_eq!(h.world.begun, [Job::Test(Trigger::Now)]);
        assert_eq!(h.world.fingers, Some(vec![B.into()]));
        // Half done is told, and can be repeated.
        let mut h = two();
        h.world.removable = 1;
        assert_eq!(remove(&mut h, B), (REFUSED, "stuck".into()));
        assert!(h.world.shown == [A] && h.policy.awaiting(B) && h.world.begun.is_empty());
        h.world.removable = 2;
        assert_eq!(remove(&mut h, B).0, OK);
        let mut h = two();
        h.world.fingers = None;
        assert_eq!(remove(&mut h, B), (REFUSED, enroll::DAMAGED.into()));
        assert_eq!(h.world.passwords.len(), 2);
        // It is saved, but the T1 is not back yet.
        let mut h = desk();
        enroll(&mut h, B);
        h.world.fingers.as_mut().unwrap().push(B.into());
        assert_eq!(remove(&mut h, B), (REFUSED, IN_USE.into()));
        // Someone with two fingers can still be the only person.
        let mut h = desk();
        h.world.fingers = Some(vec![A.into(); 2]);
        assert_eq!(remove(&mut h, A), (REFUSED, ONLY.into()));
    }
    #[test]
    fn the_sign_in_screen_shows_only_who_can_use_a_finger() {
        let mut h = both();
        h.world.fingers = Some([B, C, B].map(Into::into).to_vec());
        assert!(h.publish());
        assert_eq!(h.world.shown, [B]);
        // Unclear now, so it stays as it is.
        h.world.fingers = None;
        assert!(h.publish());
        assert_eq!(h.world.shown, [B]);
        assert_eq!(told(&tile(&mut h, 1)), ["NotSetUp"]);
    }
}
