//! Keep the service from hammering a T1 that has stopped cooperating.
//! T1Bridge issue 14: repeated attempts can lock up the T1's security chip
//! until the Mac is fully powered off. So stop early, and stay stopped.
use crate::verdict::Ending;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const FAILURES: u8 = 2;
/// Leave the T1 alone this long after an error, or after a burst of checks.
/// T1Bridge itself needs no pause after a check that ended well.
const REST: Duration = Duration::from_secs(20);
/// This many checks within this time are a burst.
const BURST: usize = 6;
const WINDOW: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Blocked,
    Resting(Duration),
}
#[derive(Debug, Default)]
pub struct Guard {
    blocked: bool,
    failures: u8,
    /// When the last checks ended, newest last.
    ended: VecDeque<Instant>,
    /// The last check ended with an error.
    sore: bool,
}
impl Guard {
    /// The saved value is kept until Windows restarts. An unreadable value
    /// counts as blocked.
    pub fn restore(saved: Option<u32>) -> Self {
        let (blocked, failures) = match saved {
            Some(n @ 0..=0x1ff) => (n & 0x100 != 0, n as u8),
            _ => (true, FAILURES),
        };
        Self {
            blocked: blocked || failures >= FAILURES,
            failures,
            ended: VecDeque::new(),
            sore: false,
        }
    }
    pub fn save(&self) -> u32 {
        u32::from(self.failures) | if self.blocked { 0x100 } else { 0 }
    }
    pub fn blocked(&self) -> bool {
        self.blocked
    }
    pub fn admit(&self, now: Instant) -> Result<(), Refusal> {
        if self.blocked {
            return Err(Refusal::Blocked);
        }
        let since = |e: &Instant| now.saturating_duration_since(*e);
        let burst = self.ended.iter().filter(|e| since(e) < WINDOW).count() >= BURST;
        if !self.sore && !burst {
            return Ok(());
        }
        match self.ended.back().map(|e| REST.saturating_sub(since(e))) {
            Some(left) if !left.is_zero() => Err(Refusal::Resting(left)),
            _ => Ok(()),
        }
    }
    pub fn finished(&mut self, ending: Ending, now: Instant) {
        match ending {
            // The T1 was not used, so there is nothing to count or rest from.
            Ending::NotStarted => return,
            Ending::Clean => self.failures = 0,
            // Without a link the security chip was not asked anything. Only rest.
            Ending::Cancelled | Ending::NoLink => (),
            Ending::Failed => self.failures = self.failures.saturating_add(1),
            Ending::Stuck | Ending::Uncertain => self.blocked = true,
        }
        self.blocked |= self.failures >= FAILURES;
        self.sore = !matches!(ending, Ending::Clean | Ending::Cancelled);
        if self.ended.len() == BURST {
            self.ended.pop_front();
        }
        self.ended.push_back(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn after(endings: &[Ending]) -> Guard {
        let mut g = Guard::restore(Some(0));
        for e in endings {
            g.finished(*e, Instant::now());
        }
        g
    }
    #[test]
    fn lock_up_or_a_lost_t1_blocks_at_once() {
        for e in [Ending::Stuck, Ending::Uncertain] {
            assert!(after(&[e]).blocked());
        }
    }
    #[test]
    fn two_failures_in_a_row_block_and_success_resets() {
        use Ending::*;
        assert!(!after(&[Failed]).blocked());
        assert!(after(&[Failed, Failed]).blocked());
        assert!(after(&[Failed, Cancelled, NotStarted, Failed]).blocked());
        assert!(!after(&[Failed, Clean, Failed]).blocked());
        // Nothing lifts a block except a restart of Windows.
        assert!(after(&[Stuck, Clean]).blocked());
    }
    #[test]
    fn a_missing_link_rests_but_never_blocks() {
        use Ending::*;
        let g = after(&[NoLink; 8]);
        assert!(!g.blocked());
        assert!(matches!(g.admit(Instant::now()), Err(Refusal::Resting(_))));
        // It is no success either.
        assert!(after(&[Failed, NoLink, Failed]).blocked());
    }
    #[test]
    fn a_restarted_service_remembers() {
        for list in [&[Ending::Failed][..], &[Ending::Stuck], &[]] {
            let g = after(list);
            let back = Guard::restore(Some(g.save()));
            assert_eq!((back.blocked, back.failures), (g.blocked, g.failures));
        }
        assert!(Guard::restore(None).blocked());
        assert!(Guard::restore(Some(u32::MAX)).blocked());
        assert!(Guard::restore(Some(2)).blocked());
    }
    #[test]
    fn rests_only_after_an_error() {
        use Ending::*;
        let now = Instant::now();
        for good in [&[Clean][..], &[Cancelled], &[NotStarted], &[Failed, Clean]] {
            assert_eq!(after(good).admit(Instant::now()), Ok(()));
        }
        // An error that never reached the T1 does not end the rest.
        for bad in [&[Failed][..], &[Failed, NotStarted]] {
            let g = after(bad);
            assert!(matches!(g.admit(now), Err(Refusal::Resting(_))));
            assert_eq!(g.admit(Instant::now() + REST), Ok(()));
        }
        assert_eq!(after(&[Stuck]).admit(now + REST), Err(Refusal::Blocked));
    }
    #[test]
    fn a_burst_of_checks_is_slowed_down() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut g = Guard::restore(Some(0));
        for n in 0..BURST as u64 {
            assert_eq!(g.admit(at(n * 10)), Ok(()));
            g.finished(Ending::Clean, at(n * 10 + 5));
        }
        let last = at((BURST as u64 - 1) * 10 + 5);
        assert!(matches!(g.admit(last), Err(Refusal::Resting(_))));
        assert_eq!(g.admit(last + REST), Ok(()));
        // It ends by itself once the first check is long enough ago.
        g.finished(Ending::Clean, last + REST);
        assert!(g.admit(last + REST).is_err());
        assert_eq!(g.admit(last + WINDOW), Ok(()));
    }
}
