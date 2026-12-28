//! One use of the sensor. A check prepares the T1, asks for a touch, notes the
//! answer, and gives the T1 back. The T1 sits behind a trait, so tests can
//! simulate it.
use crate::{
    enroll::Stage,
    verdict::{Ending, judge},
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, channel},
    },
    thread,
    time::{Duration, Instant},
};
use t1_windows::{
    biometric::{
        Mode, Progress, Step,
        serve::{Answer, Event, Port},
    },
    trial,
};

pub trait Reader: Send + Sync {
    /// Wait until the T1 is connected, for example after waking from sleep.
    fn settle(&self, stop: &AtomicBool);
    /// Blocks until the T1 is back in its normal mode or gave up trying. Only a check has a port.
    fn run(&self, progress: Arc<Progress>, port: Option<Port>) -> u32;
    /// It ended like this before the sensor was ready. Can a second try do better?
    fn again(&self, _status: u32) -> bool {
        false
    }
}
/// The built-in sensor.
pub struct T1;
impl Reader for T1 {
    fn settle(&self, stop: &AtomicBool) {
        let end = Instant::now() + Duration::from_secs(30);
        while !stop.load(Ordering::Acquire) && Instant::now() < end && !trial::ready() {
            thread::sleep(Duration::from_millis(200));
        }
    }
    fn run(&self, progress: Arc<Progress>, port: Option<Port>) -> u32 {
        trial::run_service(progress, port)
    }
    fn again(&self, status: u32) -> bool {
        trial::try_with_a_switch(status)
    }
}

#[derive(Clone, Copy)]
pub struct Limits {
    /// Stop asking after this long, counted from the start.
    pub total: Duration,
    pub scans: u64,
}
pub const LIMITS: Limits = Limits {
    total: Duration::from_secs(200),
    scans: 3,
};
/// Someone is at the sign-in screen, or nobody is. Do not keep the sensor on for
/// long in that case.
pub const SIGN_IN: Limits = Limits {
    total: Duration::from_secs(90),
    scans: 5,
};
/// The session loads the keys and the fingerprint if they are missing, and then ends.
pub const PREPARE: Limits = Limits {
    total: Duration::from_secs(60),
    scans: 0,
};
/// The worker died. Not a code the T1 session itself can produce.
const LOST: u32 = 0xffff_fffe;

/// A match says whose finger it was. So this is never printed.
#[derive(Clone, PartialEq, Eq)]
pub enum Note {
    Ready { restored: bool },
    Touch(u64),
    Answer(u64, Answer),
}
#[derive(Clone, PartialEq, Eq)]
pub struct Report {
    pub raw: u32,
    /// The enrolled finger was recognized and the session then ended cleanly.
    pub matched: bool,
    pub last: Option<Answer>,
    /// How long each part took, for the log.
    pub timing: String,
}
impl Report {
    pub fn lost() -> Self {
        Self {
            raw: LOST,
            matched: false,
            last: None,
            timing: String::new(),
        }
    }
}

pub fn run(
    reader: Arc<dyn Reader>,
    stop: &AtomicBool,
    limits: Limits,
    note: &mut dyn FnMut(Note),
) -> Report {
    let mut ready = false;
    let mut hear = |n: Note| {
        ready = true;
        note(n);
    };
    let first = once(reader.clone(), stop, limits, &mut hear);
    // A T1 whose security chip has locked up must be left alone.
    let hopeless = judge(first.raw).ending == Ending::Stuck;
    if ready || hopeless || stop.load(Ordering::Acquire) || !reader.again(first.raw) {
        return first;
    }
    twice(first, once(reader, stop, limits, note))
}
fn twice(first: Report, second: Report) -> Report {
    Report {
        timing: format!(
            "{}, code 0x{:08X}, again, {}",
            first.timing, first.raw, second.timing
        ),
        ..second
    }
}
/// Change which fingers the T1 has: `Mode::Enroll` or `Mode::Tidy`. `show` gets each stage, and
/// how much of the finger is there, in percent.
pub fn change(
    reader: Arc<dyn Reader>,
    mode: Mode,
    stop: &AtomicBool,
    show: &mut dyn FnMut(Stage, u8),
) -> Report {
    // Whoever has touched the sensor must not have to start over without a word.
    let mut touched = false;
    let mut hear = |stage, percent| {
        touched |= matches!(stage, Stage::Known | Stage::Touch);
        show(stage, percent);
    };
    let first = change_once(reader.clone(), mode.clone(), stop, &mut hear);
    let hopeless = judge(first.raw).ending == Ending::Stuck;
    if touched || hopeless || stop.load(Ordering::Acquire) || !reader.again(first.raw) {
        return first;
    }
    twice(first, change_once(reader, mode, stop, show))
}
fn change_once(
    reader: Arc<dyn Reader>,
    mode: Mode,
    stop: &AtomicBool,
    show: &mut dyn FnMut(Stage, u8),
) -> Report {
    let progress = Arc::new(Progress::new(mode));
    let shared = progress.clone();
    let worker = thread::Builder::new()
        .name("T1 session".into())
        .spawn(move || catch_unwind(AssertUnwindSafe(|| reader.run(shared, None))).unwrap_or(LOST));
    let Ok(worker) = worker else {
        return Report::lost();
    };
    let mut before = None;
    while !worker.is_finished() {
        if stop.load(Ordering::Acquire) {
            progress.cancel.store(true, Ordering::Release);
        }
        let step: Step = *progress.step.lock().unwrap_or_else(|e| e.into_inner());
        let now = (Stage::of(step), progress.level.load(Ordering::Acquire));
        if before != Some(now) {
            before = Some(now);
            show(now.0, now.1);
        }
        thread::sleep(Duration::from_millis(60));
    }
    Report {
        raw: worker.join().unwrap_or(LOST),
        matched: false,
        last: None,
        timing: progress.timing(),
    }
}
fn once(
    reader: Arc<dyn Reader>,
    stop: &AtomicBool,
    limits: Limits,
    note: &mut dyn FnMut(Note),
) -> Report {
    let progress = Arc::new(Progress::new(Mode::Serve));
    let (tickets, requests) = channel();
    let (events, inbox) = channel();
    let shared = progress.clone();
    let worker = thread::Builder::new()
        .name("T1 session".into())
        .spawn(move || {
            catch_unwind(AssertUnwindSafe(|| {
                reader.run(shared, Some(Port::new(requests, events)))
            }))
            .unwrap_or(LOST)
        });
    let Ok(worker) = worker else {
        return Report::lost();
    };
    let start = Instant::now();
    // Dropping this sender is how the session is told to finish normally.
    let mut tickets = Some(tickets);
    let (mut current, mut last, mut valid) = (0, None, true);
    loop {
        if stop.load(Ordering::Acquire) || start.elapsed() >= limits.total || !valid {
            progress.cancel.store(true, Ordering::Release);
            tickets = None;
        }
        let event = match inbox.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let mut ask = false;
        match event {
            Event::Armed { restored } if current == 0 => {
                note(Note::Ready { restored });
                ask = true;
            }
            Event::Touch(t) if t == current && current != 0 => note(Note::Touch(t)),
            // An answer that arrives after a stop request does not count.
            Event::Answer(t, answer) if t == current && tickets.is_some() => {
                ask = matches!(answer, Answer::Rejected | Answer::TimedOut);
                last = Some(answer.clone());
                note(Note::Answer(t, answer));
                if !ask {
                    tickets = None;
                }
            }
            // Except that a wrong finger stays a wrong finger.
            Event::Answer(t, Answer::Rejected) if t == current && t != 0 => {
                note(Note::Answer(t, Answer::Rejected));
            }
            Event::Answer(t, _) if t == current && t != 0 => (),
            _ => valid = false,
        }
        if ask && let Some(tx) = tickets.as_ref() {
            if current < limits.scans {
                current += 1;
                if tx.send(current).is_err() {
                    tickets = None;
                }
            } else {
                tickets = None;
            }
        }
    }
    let raw = worker.join().unwrap_or(LOST);
    Report {
        raw,
        matched: valid
            && matches!(last, Some(Answer::Matched(_)))
            && !stop.load(Ordering::Acquire)
            && trial::served(raw),
        last,
        timing: progress.timing(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::verdict::tests::status;
    use std::sync::Mutex;

    pub(crate) fn whose(who: &str) -> Answer {
        Answer::Matched(who.into())
    }
    fn matched() -> Answer {
        whose("S-1-5-21-1")
    }
    /// A simulated T1. Each entry is what the next ticket produces.
    pub(crate) struct Sim {
        pub script: Mutex<Vec<Act>>,
        pub end: Step,
    }
    #[derive(Clone)]
    pub(crate) enum Act {
        Say(Answer),
        WrongTicket,
        Unasked,
        Hang,
        LateMiss,
        Panic,
        Fail(u8),
    }
    impl Sim {
        pub(crate) fn new(script: &[Act]) -> Arc<Self> {
            Self::ending(script, Step::Served)
        }
        fn ending(script: &[Act], end: Step) -> Arc<Self> {
            Arc::new(Self {
                script: Mutex::new(script.to_vec()),
                end,
            })
        }
    }
    impl Reader for Sim {
        fn settle(&self, _: &AtomicBool) {}
        fn run(&self, progress: Arc<Progress>, port: Option<Port>) -> u32 {
            let port = port.unwrap();
            let cancelled = || progress.cancel.load(Ordering::Acquire);
            port.send(Event::Armed { restored: true });
            loop {
                if cancelled() {
                    return status(Step::Cancelled, 103);
                }
                let ticket = match port.request(Duration::from_millis(5)) {
                    Ok(t) => t,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return status(self.end, 0),
                };
                port.send(Event::Touch(ticket));
                let act = self.script.lock().unwrap().remove(0);
                match act {
                    Act::Say(a) => {
                        port.send(Event::Answer(ticket, a));
                    }
                    Act::WrongTicket => {
                        port.send(Event::Answer(ticket + 1, matched()));
                    }
                    Act::Unasked => {
                        port.send(Event::Answer(ticket, Answer::Rejected));
                        port.send(Event::Answer(ticket, matched()));
                    }
                    Act::Hang => {
                        while !cancelled() {
                            thread::sleep(Duration::from_millis(5));
                        }
                        // The finger arrives just after the stop request.
                        port.send(Event::Answer(ticket, matched()));
                    }
                    Act::LateMiss => {
                        while !cancelled() {
                            thread::sleep(Duration::from_millis(5));
                        }
                        port.send(Event::Answer(ticket, Answer::Rejected));
                    }
                    Act::Panic => panic!("simulated crash"),
                    Act::Fail(detail) => return status(Step::Relay, detail),
                }
            }
        }
    }
    /// Ends like this before it is ready, and then works.
    struct Asleep(u32, Mutex<usize>);
    impl Reader for Asleep {
        fn settle(&self, _: &AtomicBool) {}
        fn run(&self, progress: Arc<Progress>, port: Option<Port>) -> u32 {
            let mut runs = self.1.lock().unwrap();
            *runs += 1;
            if *runs == 1 {
                return self.0;
            }
            let sim = Sim::new(&[Act::Say(matched())]);
            sim.run(progress, port)
        }
        fn again(&self, _: u32) -> bool {
            true
        }
    }
    #[test]
    fn a_sensor_that_does_not_answer_gets_one_more_try() {
        for (raw, stopped, runs) in [
            (status(Step::Network, 0), false, 2),
            (status(Step::Open, 0), false, 2),
            (status(Step::Network, 0), true, 1),
            // A locked security chip.
            (status(Step::Relay, 133), false, 1),
        ] {
            let t1 = Arc::new(Asleep(raw, Mutex::new(0)));
            let limits = Limits {
                total: LONG,
                scans: 3,
            };
            let report = run(t1.clone(), &AtomicBool::new(stopped), limits, &mut |_| ());
            assert_eq!(*t1.1.lock().unwrap(), runs);
            assert_eq!(report.matched, runs == 2);
            assert_eq!(report.timing.contains("again"), runs == 2);
        }
        // Not after it was ready, whatever `again` says.
        let sim = Sim::new(&[Act::Fail(9), Act::Say(matched())]);
        assert!(!go(sim.clone(), LONG).0.matched);
        assert_eq!(sim.script.lock().unwrap().len(), 1);
    }
    fn go(sim: Arc<Sim>, total: Duration) -> (Report, Vec<Note>) {
        let mut notes = Vec::new();
        let limits = Limits { total, scans: 3 };
        let report = run(sim, &AtomicBool::new(false), limits, &mut |n| notes.push(n));
        (report, notes)
    }
    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn the_enrolled_finger_matches_after_a_wrong_one() {
        let sim = Sim::new(&[Act::Say(Answer::Rejected), Act::Say(matched())]);
        let (report, notes) = go(sim, LONG);
        assert!(report.matched);
        assert_eq!(judge(report.raw).ending, Ending::Clean);
        assert!(
            notes
                == [
                    Note::Ready { restored: true },
                    Note::Touch(1),
                    Note::Answer(1, Answer::Rejected),
                    Note::Touch(2),
                    Note::Answer(2, matched()),
                ]
        );
    }
    #[test]
    fn a_preparation_asks_for_no_finger() {
        let mut notes = Vec::new();
        let (sim, stop) = (Sim::new(&[]), AtomicBool::new(false));
        let report = run(sim, &stop, PREPARE, &mut |n| notes.push(n));
        assert!(notes == [Note::Ready { restored: true }]);
        assert!(!report.matched && report.last.is_none());
        assert_eq!(judge(report.raw).ending, Ending::Clean);
    }
    #[test]
    fn other_fingers_get_three_tries() {
        let sim = Sim::new(&vec![Act::Say(Answer::Rejected); 4]);
        let (report, _) = go(sim.clone(), LONG);
        assert!(!report.matched);
        assert!(report.last == Some(Answer::Rejected));
        assert_eq!(sim.script.lock().unwrap().len(), 1);
    }
    #[test]
    fn a_match_does_not_count_unless_the_t1_was_returned_cleanly() {
        for end in [Step::Teardown, Step::Network, Step::Matched] {
            let sim = Sim::ending(&[Act::Say(matched())], end);
            let (report, _) = go(sim, LONG);
            assert!(report.last == Some(matched()));
            assert!(!report.matched);
        }
    }
    #[test]
    fn answers_for_another_request_never_match() {
        for act in [Act::WrongTicket, Act::Unasked] {
            let sim = Sim::new(&[act, Act::Hang, Act::Hang]);
            assert!(!go(sim, LONG).0.matched);
        }
    }
    #[test]
    fn a_touch_after_the_time_limit_is_ignored() {
        let (report, notes) = go(Sim::new(&[Act::Hang]), Duration::from_millis(200));
        assert!(!report.matched);
        assert!(report.last.is_none());
        assert!(!notes.iter().any(|n| matches!(n, Note::Answer(..))));
        assert_eq!(judge(report.raw).ending, Ending::Cancelled);
    }
    #[test]
    fn a_wrong_finger_after_the_time_limit_is_still_reported() {
        let (report, notes) = go(Sim::new(&[Act::LateMiss]), Duration::from_millis(200));
        assert!(!report.matched);
        assert!(notes.last() == Some(&Note::Answer(1, Answer::Rejected)));
    }
    #[test]
    fn a_stop_request_ends_the_check() {
        let stop = AtomicBool::new(true);
        let limits = Limits {
            total: LONG,
            scans: 3,
        };
        let report = run(Sim::new(&[Act::Hang]), &stop, limits, &mut |_| ());
        assert!(!report.matched);
        assert_eq!(judge(report.raw).ending, Ending::Cancelled);
    }
    #[test]
    fn crashes_and_lock_ups_are_reported() {
        let (report, _) = go(Sim::new(&[Act::Panic]), LONG);
        assert_eq!(judge(report.raw).ending, Ending::Uncertain);
        let (report, _) = go(Sim::new(&[Act::Fail(133)]), LONG);
        assert_eq!(judge(report.raw).ending, Ending::Stuck);
    }

    /// A T1 that saves a finger. Each entry is one run: its steps, and how it ends.
    struct Saver(Mutex<Vec<(Vec<Step>, u32)>>);
    impl Reader for Saver {
        fn settle(&self, _: &AtomicBool) {}
        fn run(&self, progress: Arc<Progress>, port: Option<Port>) -> u32 {
            assert!(port.is_none() && progress.mode == Mode::Tidy);
            let (steps, end) = self.0.lock().unwrap().remove(0);
            for step in steps {
                progress.update(step);
                if step == Step::Capture {
                    progress.level.store(40, Ordering::Release);
                }
                thread::sleep(Duration::from_millis(150));
                if progress.cancel.load(Ordering::Acquire) {
                    return status(Step::Cancelled, 0);
                }
            }
            end
        }
        fn again(&self, _: u32) -> bool {
            true
        }
    }
    fn changed(runs: Vec<(Vec<Step>, u32)>, stop: bool) -> (u32, Vec<(Stage, u8)>, usize) {
        let saver = Arc::new(Saver(Mutex::new(runs)));
        let (stop, mut seen) = (AtomicBool::new(stop), Vec::new());
        let show = &mut |stage, percent| seen.push((stage, percent));
        let raw = change(saver.clone(), Mode::Tidy, &stop, show).raw;
        (raw, seen, saver.0.lock().unwrap().len())
    }
    #[test]
    fn a_change_of_the_fingers_shows_each_stage() {
        let good = status(Step::Matched, 0);
        let steps = vec![Step::Relay, Step::Known, Step::Capture, Step::Save];
        let (raw, seen, _) = changed(vec![(steps, good)], false);
        assert_eq!(raw, good);
        for wanted in [
            (Stage::Preparing, 0),
            (Stage::Known, 0),
            (Stage::Touch, 40),
            (Stage::Saving, 40),
        ] {
            assert!(seen.contains(&wanted), "{seen:?}");
        }
        assert!(!seen.windows(2).any(|two| two[0] == two[1]));
        let (raw, ..) = changed(vec![(vec![Step::Relay], good)], true);
        assert_eq!(judge(raw).ending, Ending::Cancelled);
    }
    #[test]
    fn a_change_is_repeated_only_if_nobody_touched_anything() {
        let (bad, good) = (status(Step::Network, 0), status(Step::Matched, 0));
        for (step, end, left) in [
            (Step::Relay, bad, 0),
            (Step::Known, bad, 1),
            (Step::Capture, bad, 1),
            (Step::Relay, status(Step::Relay, 133), 1),
        ] {
            let runs = vec![(vec![step], end), (vec![], good)];
            let (raw, _, rest) = changed(runs, false);
            assert_eq!((raw, rest), (if left == 0 { good } else { end }, left));
        }
    }
}
