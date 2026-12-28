//! What is asked of the T1 in one session with its authorization. The order of the commands is
//! T1Bridge's. The tests ask the same of a simulated T1.
use super::{
    FINGERS, Progress, Result, Step, USER,
    pair::{self, Id, Pair, Saved, commit, empty, ids, settle},
    startup::Stage,
};
use crate::{
    sep::lease::Task,
    vault::{Secret, Store},
};
use std::{sync::atomic::Ordering, time::Duration};
use t1_bridge::{
    biometric::parse_daemon_info,
    commands::{
        daemon_info_command, parse_sks_lock_state, remove_identity_command, sks_lock_state_command,
    },
    control::BiometricTransport,
    enroll_workflow::{
        EnrollmentError, EnrollmentEventSource, EnrollmentOutcome, EnrollmentProgress,
        EnrollmentStage, run_enrollment,
    },
    match_workflow::{IdentityMatchOutcome, MatchEventSource, match_fingerprint_identified},
    mesa::Identity,
    policy::{BiometricUserId, EBUSY_STATUS, KIORETURN_TIMEOUT_STATUS, SystemPolicyTarget},
    policy_workflow::{
        UserPolicyRetryRuntime, enable_system_touch_id, enable_user_touch_id, reassert_user_policy,
    },
    user_workflow::{
        UserWorkflowError, list_user_identities, prepare_user, read_catacomb_states,
        rebind_empty_user,
    },
};

/// macOS and T1Bridge stop at this many for one biometric user, so there is always room for them. It
/// is not known yet whether the T1 takes more, up to the places in its list.
const SURE: usize = 3;
/// To touch the sensor once.
const TOUCH: Duration = Duration::from_secs(55);
/// To save a finger, with all its touches.
const CAPTURE: Duration = Duration::from_secs(180);

#[derive(Clone, Copy)]
pub(super) enum Work<'a> {
    /// Save one more finger, still without an owner. If it is the `first`, the T1 must be empty.
    Enroll {
        first: bool,
    },
    /// Take out the fingers without an owner.
    Tidy,
    Restore(&'a Saved),
    /// One scan. It names only fingers with an owner, and this new one.
    Match(&'a Saved, Option<Id>),
}
impl Work<'_> {
    pub fn task(self) -> Task {
        match self {
            Self::Enroll { .. } | Self::Tidy => Task::Enroll,
            Self::Restore(_) | Self::Match(..) => Task::Match,
        }
    }
    /// For all the waiting in it.
    pub fn time(self) -> Duration {
        match self {
            Self::Enroll { .. } => TOUCH + CAPTURE,
            _ => TOUCH,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Enrolled(Id),
    Tidied,
    Restored,
    /// The saved fingers were already loaded. No scan was requested.
    Live,
    Matched(Id),
}

/// The T1 and the way to it.
pub(super) trait Reader {
    fn keys(&self, stage: Stage) -> Result<()>;
    /// Which fingers the T1 has loaded. Needs no keys.
    fn live(&self) -> Result<Vec<Id>>;
    fn session(&self, work: Work<'_>) -> Result<Outcome>;
    /// Did the last session fail only because the T1 has no keys?
    fn missing(&self) -> bool;
    fn stopping(&self) -> bool;
    fn wait(&self, time: Duration);
}

/// One such session.
pub(super) struct Session<'a, T, E, R> {
    pub t: T,
    pub events: E,
    pub retry: R,
    pub uid: BiometricUserId,
    pub credential: &'a [u8],
    pub store: &'a dyn Store,
    pub progress: &'a Progress,
    pub check: &'a dyn Fn() -> Result<()>,
    /// From now on a finger is awaited for this long.
    pub limit: &'a dyn Fn(Duration),
    /// The sensor is about to wait for a finger.
    pub armed: &'a dyn Fn(),
}
impl<T, E, R> Session<'_, T, E, R>
where
    T: BiometricTransport,
    E: MatchEventSource + EnrollmentEventSource,
    R: UserPolicyRetryRuntime<T::Error>,
{
    pub fn run(&mut self, work: Work<'_>) -> Result<Outcome> {
        match work {
            Work::Enroll { first } => self.enroll(first),
            Work::Tidy => self.tidy(),
            Work::Restore(saved) => Ok(match self.load(saved)? {
                Some(_) => Outcome::Live,
                None => Outcome::Restored,
            }),
            Work::Match(saved, new) => self.scan(saved, new),
        }
    }
    fn user<V>(
        &self,
        out: std::result::Result<V, UserWorkflowError<T::Error>>,
        step: Step,
    ) -> Result<V> {
        out.map_err(|e| match e {
            UserWorkflowError::Transport(e) => {
                let status = self.retry.native_status(&e);
                self.progress.protocol_failure(status, step)
            }
            _ => step,
        })
    }
    fn list(&mut self, step: Step) -> Result<Vec<Identity>> {
        let out = list_user_identities(&mut self.t, self.uid);
        self.user(out, step)
    }
    fn reassert(&mut self) -> Result<()> {
        let credential = Some(self.credential);
        reassert_user_policy(&mut self.t, &mut self.retry, USER, credential)
            .map(drop)
            .map_err(|_| Step::Reassert)
    }
    /// The record that the T1 has loaded. `None` if it had nothing and got it only now. T1Bridge
    /// found that a scan in that same session may never hear of a finger.
    fn load<'s>(&mut self, saved: &'s Saved) -> Result<Option<&'s Pair>> {
        self.reassert()?;
        let live = self.list(Step::ReadIdentities)?;
        if !live.is_empty() {
            return saved.fitting(&ids(&live)).map(Some);
        }
        saved.load(&mut self.t, self.uid, self.store, self.progress)?;
        let lock = self.t.execute(&sks_lock_state_command(self.uid));
        let lock = lock.map_err(|_| Step::CheckLock)?;
        if parse_sks_lock_state(&lock).map_err(|_| Step::CheckLock)? & 0x80 != 0 {
            return Err(Step::CheckLock);
        }
        Ok(None)
    }
    fn scan(&mut self, saved: &Saved, new: Option<Id>) -> Result<Outcome> {
        let Some(pair) = self.load(saved)? else {
            return Ok(Outcome::Restored);
        };
        (self.check)()?;
        let fingers: Vec<Id> = pair.owned().chain(new).collect();
        self.progress.update(Step::Match);
        self.progress.mark("arm");
        (self.armed)();
        let touched = self.touch(&fingers);
        self.progress.mark("finger");
        touched.map(Outcome::Matched)
    }
    /// Wait for one touch. The T1 looks through all fingers it has. If it names another one than
    /// these, it is as strange as any other.
    fn touch(&mut self, fingers: &[Id]) -> Result<Id> {
        let mut expected = Secret(Vec::with_capacity(20 * fingers.len()));
        for id in fingers {
            expected.0.extend_from_slice(&(USER as i32).to_le_bytes());
            expected.0.extend_from_slice(id);
        }
        let touched =
            match_fingerprint_identified(&mut self.t, &mut self.events, self.uid, &expected.0);
        match touched.map_err(|_| Step::Match)? {
            IdentityMatchOutcome::Matched(id) => Ok(id),
            IdentityMatchOutcome::NoMatch => Err(Step::Rejected),
            IdentityMatchOutcome::Cancelled => Err(self.stopped()),
            IdentityMatchOutcome::TimedOut => Err(Step::TimedOut),
        }
    }
    /// Nobody waits for a finger any more. Was that asked for, or is the time up?
    fn stopped(&self) -> Step {
        match (self.check)() {
            Ok(()) => Step::TimedOut,
            Err(_) => Step::Cancelled,
        }
    }

    /// Before the first finger, the user is selected.
    fn select(&mut self) -> Result<Vec<Identity>> {
        let out = prepare_user(&mut self.t, self.uid);
        self.user(out, Step::Select)
    }
    /// The fingers that the T1 has loaded, before a change of them. Never select the user for that:
    /// then the T1 lets go of them all. It was selected when they were loaded or saved. If they are
    /// gone all the same, load them and go on, as T1Bridge does.
    fn loaded(&mut self) -> Result<Vec<Identity>> {
        let saved = Saved::read(self.store)?;
        if self.load(&saved)?.is_none() {
            self.progress.mark("loaded anew");
        }
        let live = self.list(Step::ReadIdentities)?;
        if live.is_empty() {
            return Err(Step::Reacquire);
        }
        Ok(live)
    }
    fn tidy(&mut self) -> Result<Outcome> {
        let live = self.loaded()?;
        let (pair, unsure) = settle(self.store, &ids(&live))?;
        // The last finger is never taken out. An empty record is of no use.
        if pair.owned().next().is_some() {
            self.take_out(&live, &pair, unsure)?;
        }
        Ok(Outcome::Tidied)
    }
    /// Only the fingers with an owner stay, in the T1 and in the record. Returns them.
    fn take_out(&mut self, live: &[Identity], pair: &Pair, unsure: bool) -> Result<Vec<Id>> {
        let owned: Vec<Id> = pair.owned().collect();
        let extra = live.iter().filter(|i| !owned.contains(&i.identifier()));
        let mut stale = unsure || pair.ids().count() != owned.len();
        for finger in extra {
            self.progress.update(Step::Remove);
            self.remove(*finger)?;
            stale = true;
        }
        if stale && !owned.is_empty() {
            commit(&mut self.t, self.uid, self.store, &owned)?;
        }
        Ok(owned)
    }
    /// The answer can get lost on the way. So the list tells whether it worked.
    fn remove(&mut self, finger: Identity) -> Result<()> {
        let _ = empty(&mut self.t, remove_identity_command(finger));
        let left = self.list(Step::Remove)?;
        if left.contains(&finger) {
            return Err(Step::Remove);
        }
        self.progress.mark("removed");
        Ok(())
    }
    fn check_room(&mut self, have: usize) -> Result<()> {
        let answer = self.t.execute(&daemon_info_command()).ok();
        let info = answer.and_then(|a| parse_daemon_info(&a).ok());
        let room = info.map_or(0, |i| i.identity_capacity.min(255)) as u8;
        self.progress.room.store(room, Ordering::Release);
        // A smaller number than what is known to fit is not about this.
        let room = usize::from(room);
        if have >= FINGERS || (room >= SURE && have >= room) {
            return Err(Step::Full);
        }
        Ok(())
    }
    fn secure(&mut self) -> Result<bool> {
        let states = read_catacomb_states(&mut self.t).map_err(|_| Step::UserState)?;
        let user = self.uid.as_raw();
        Ok(states.iter().any(|e| e.user_id == user && e.state & 3 == 3))
    }
    fn enroll(&mut self, first: bool) -> Result<Outcome> {
        let owned = if first {
            // Look before it, too. After it nothing is loaded any more.
            if !self.list(Step::ReadIdentities)?.is_empty() || !self.select()?.is_empty() {
                return Err(Step::Occupied);
            }
            self.check_room(0)?;
            Vec::new()
        } else {
            let live = self.loaded()?;
            let (pair, unsure) = settle(self.store, &ids(&live))?;
            self.check_room(pair.owned().count())?;
            self.take_out(&live, &pair, unsure)?
        };
        // Never with fingers that stay. T1Bridge does not ask for this either then.
        if owned.is_empty() && !self.secure()? {
            // T1Bridge's rebind operation independently refuses a nonempty user.
            let left = rebind_empty_user(&mut self.t, self.uid).map_err(|_| Step::BindEmpty)?;
            if !left.is_empty() {
                return Err(Step::Occupied);
            }
            if !self.secure()? {
                return Err(Step::UserState);
            }
        }
        let credential = Some(self.credential);
        enable_system_touch_id(&mut self.t, SystemPolicyTarget::TouchIdFeatures, credential)
            .map_err(|_| Step::SystemPolicy)?;
        enable_user_touch_id(&mut self.t, &mut self.retry, USER, credential)
            .map_err(|_| Step::UserPolicy)?;
        (self.check)()?;
        if !owned.is_empty() {
            // The T1 would save the same finger twice.
            self.progress.update(Step::Known);
            (self.limit)(TOUCH);
            match self.touch(&owned) {
                Ok(_) => return Err(Step::Duplicate),
                Err(Step::Rejected) => self.progress.mark("new"),
                Err(step) => return Err(step),
            }
            (self.check)()?;
        }
        self.progress.update(Step::Capture);
        (self.limit)(CAPTURE);
        let Some(id) = self.capture(owned.len())? else {
            // It can have been done just then.
            for finger in self.list(Step::Remove)? {
                if !owned.contains(&finger.identifier()) {
                    self.remove(finger)?;
                }
            }
            return Err(self.stopped());
        };
        self.progress.mark("capture");
        self.progress.update(Step::Save);
        let all: Vec<Id> = owned.into_iter().chain([id]).collect();
        pair::commit(&mut self.t, self.uid, self.store, &all)?;
        self.progress.mark("save");
        self.progress.level.store(100, Ordering::Release);
        Ok(Outcome::Enrolled(id))
    }
    /// `None` if it was stopped, or took too long. The T1 has this many fingers already.
    fn capture(&mut self, have: usize) -> Result<Option<Id>> {
        let level = &self.progress.level;
        let mut progress = |p: EnrollmentProgress| {
            let raw = p.value();
            if (100..=355).contains(&raw) {
                let percent = ((raw - 100) * 100 / 255) as u8;
                level.fetch_max(percent.min(99), Ordering::AcqRel);
            }
        };
        let out = run_enrollment(
            &mut self.t,
            &mut self.events,
            USER,
            Some(self.credential),
            Some(&mut progress),
        );
        let failed = |status| self.progress.protocol_failure(status, Step::Capture);
        match out {
            Ok(EnrollmentOutcome::Completed(id)) => Ok(Some(id)),
            Ok(EnrollmentOutcome::TimedOut) => Ok(None),
            Err(EnrollmentError::Transport { stage, error }) => {
                let status = self.retry.native_status(&error);
                let step = failed(status);
                // It heard the question and said no, before any touch. These two say nothing about
                // the number of fingers.
                let refused = stage == EnrollmentStage::Start
                    && status.is_some_and(|s| s != EBUSY_STATUS && s != KIORETURN_TIMEOUT_STATUS);
                if refused && have >= SURE {
                    // Most likely it has no room for more. But that is a guess, so the next use
                    // starts with a switch, as after any other trouble. The detail tells it from
                    // the answer that is certain, so it is never 0.
                    self.progress.uneasy.store(true, Ordering::Release);
                    self.progress.detail.fetch_max(1, Ordering::AcqRel);
                    return Err(Step::Full);
                }
                Err(step)
            }
            Err(EnrollmentError::Event(_)) => Err(failed(None)),
            Err(_) => Err(Step::Capture),
        }
    }
}
