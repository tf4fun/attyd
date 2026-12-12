use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Independent quiet and hard checkpoint deadlines. The caller supplies the clock.
pub struct Pacer {
    check: Duration,
    quiet: Duration,
    pending: BTreeMap<String, (Instant, Instant)>,
}

impl Default for Pacer {
    fn default() -> Self {
        Self::new(Duration::from_secs(2), Duration::from_millis(500))
    }
}

impl Pacer {
    pub fn new(check: Duration, quiet: Duration) -> Self {
        Self {
            check,
            quiet,
            pending: BTreeMap::new(),
        }
    }
    pub fn changed(&mut self, path: &str, now: Instant) {
        let (limit, due) = self
            .pending
            .entry(path.into())
            .or_insert((now + self.check, now));
        *due = (*limit).min(now + self.quiet);
    }
    pub fn settled(&mut self, path: &str) {
        self.pending.remove(path);
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.values().map(|&(_, due)| due).min()
    }
    pub fn due(&mut self, now: Instant) -> Vec<String> {
        let ready: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, (_, due))| *due <= now)
            .map(|(p, _)| p.clone())
            .collect();
        for p in &ready {
            self.pending.remove(p);
        }
        ready
    }
}
