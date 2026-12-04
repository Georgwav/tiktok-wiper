//! Live run statistics: counts, items/min, ETA.

use std::collections::VecDeque;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub total: usize,
    pub ok: usize,
    pub failed: usize,
    pub per_minute: f64,
    pub eta_secs: Option<f64>,
    pub delay_ms: u64,
}

/// Times are seconds since the run started (passed in, so this is testable).
#[derive(Debug, Clone)]
pub struct Stats {
    total: usize,
    ok: usize,
    failed: usize,
    window_secs: f64,
    recent: VecDeque<f64>,
}

impl Stats {
    pub fn new(total: usize) -> Self {
        Self {
            total,
            ok: 0,
            failed: 0,
            window_secs: 60.0,
            recent: VecDeque::new(),
        }
    }

    pub fn record(&mut self, ok: bool, now: f64) {
        if ok {
            self.ok += 1;
        } else {
            self.failed += 1;
        }
        self.recent.push_back(now);
        while self
            .recent
            .front()
            .is_some_and(|t| now - t > self.window_secs)
        {
            self.recent.pop_front();
        }
    }

    pub fn remaining(&self) -> usize {
        self.total.saturating_sub(self.ok + self.failed)
    }

    pub fn snapshot(&self, now: f64, delay_ms: u64) -> Snapshot {
        let span = match self.recent.front() {
            Some(first) => (now - first).max(1.0),
            None => 0.0,
        };
        let per_minute = if span > 0.0 {
            self.recent.len() as f64 / span * 60.0
        } else {
            0.0
        };
        let eta_secs = (per_minute > 0.0).then(|| self.remaining() as f64 / per_minute * 60.0);
        Snapshot {
            total: self.total,
            ok: self.ok,
            failed: self.failed,
            per_minute,
            eta_secs,
            delay_ms,
        }
    }
}

pub fn fmt_eta(secs: Option<f64>) -> String {
    match secs {
        None => "–".into(),
        Some(s) if s < 60.0 => format!("{:.0}s", s),
        Some(s) if s < 3600.0 => format!("{:.0}m {:.0}s", (s / 60.0).floor(), s % 60.0),
        Some(s) => format!("{:.0}h {:.0}m", (s / 3600.0).floor(), (s % 3600.0) / 60.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_and_eta() {
        let mut s = Stats::new(100);
        for i in 0..10 {
            s.record(true, i as f64 * 6.0); // one every 6 s = 10/min
        }
        let snap = s.snapshot(60.0, 0);
        assert_eq!(snap.ok, 10);
        assert!((snap.per_minute - 10.0).abs() < 0.5, "{}", snap.per_minute);
        let eta = snap.eta_secs.unwrap();
        assert!((eta - 540.0).abs() < 40.0, "{eta}");
    }

    #[test]
    fn old_entries_leave_the_window() {
        let mut s = Stats::new(10);
        s.record(true, 0.0);
        s.record(false, 100.0);
        assert_eq!(s.snapshot(100.0, 0).failed, 1);
        assert_eq!(s.remaining(), 8);
    }

    #[test]
    fn eta_format() {
        assert_eq!(fmt_eta(None), "–");
        assert_eq!(fmt_eta(Some(42.0)), "42s");
        assert_eq!(fmt_eta(Some(125.0)), "2m 5s");
        assert_eq!(fmt_eta(Some(7260.0)), "2h 1m");
    }
}
