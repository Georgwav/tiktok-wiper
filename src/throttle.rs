//! Adaptive speed control.
//!
//! Starts at the speed the user picked. When TikTok pushes back (HTTP 429,
//! an error status_code, a streak of failures) the delay doubles. After a run
//! of successes it slowly shrinks back towards the user's setting. After too
//! many failures in a row it says "stop" so we never hammer the account.

use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThrottleConfig {
    /// The delay the user chose (the fastest we go).
    pub base_delay_ms: u64,
    pub max_delay_ms: u64,
    /// Delay right after the first push-back if the base is tiny.
    pub min_backoff_ms: u64,
    pub backoff_factor: f64,
    /// Successes needed before we speed up one step.
    pub speedup_after: u32,
    pub speedup_factor: f64,
    /// Plain failures in a row before we start backing off.
    pub failures_before_backoff: u32,
    /// Problems in a row (failures or rate limits) before we stop the run.
    pub hard_stop_after: u32,
}

impl Default for ThrottleConfig {
    fn default() -> Self {
        Self {
            base_delay_ms: 400,
            max_delay_ms: 5 * 60 * 1000,
            min_backoff_ms: 2_000,
            backoff_factor: 2.0,
            speedup_after: 10,
            speedup_factor: 0.8,
            failures_before_backoff: 3,
            hard_stop_after: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Success,
    Failure,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Continue,
    Stop(String),
}

#[derive(Debug, Clone)]
pub struct Throttle {
    pub cfg: ThrottleConfig,
    delay_ms: u64,
    streak_ok: u32,
    streak_bad: u32,
    streak_fail: u32,
}

impl Throttle {
    pub fn new(cfg: ThrottleConfig) -> Self {
        Self {
            cfg,
            delay_ms: cfg.base_delay_ms,
            streak_ok: 0,
            streak_bad: 0,
            streak_fail: 0,
        }
    }

    pub fn delay(&self) -> Duration {
        Duration::from_millis(self.delay_ms)
    }

    pub fn delay_ms(&self) -> u64 {
        self.delay_ms
    }

    pub fn is_backed_off(&self) -> bool {
        self.delay_ms > self.cfg.base_delay_ms
    }

    fn back_off(&mut self) {
        let grown = (self.delay_ms as f64 * self.cfg.backoff_factor) as u64;
        self.delay_ms = grown
            .max(self.cfg.min_backoff_ms)
            .min(self.cfg.max_delay_ms)
            .max(self.cfg.base_delay_ms);
    }

    pub fn on(&mut self, s: Signal) -> Verdict {
        match s {
            Signal::Success => {
                self.streak_bad = 0;
                self.streak_fail = 0;
                self.streak_ok += 1;
                if self.streak_ok >= self.cfg.speedup_after && self.is_backed_off() {
                    self.streak_ok = 0;
                    let shrunk = (self.delay_ms as f64 * self.cfg.speedup_factor) as u64;
                    self.delay_ms = shrunk.max(self.cfg.base_delay_ms);
                }
            }
            Signal::RateLimited => {
                self.streak_ok = 0;
                self.streak_bad += 1;
                self.back_off();
            }
            Signal::Failure => {
                self.streak_ok = 0;
                self.streak_bad += 1;
                self.streak_fail += 1;
                if self.streak_fail >= self.cfg.failures_before_backoff {
                    self.back_off();
                }
            }
        }
        if self.streak_bad >= self.cfg.hard_stop_after {
            Verdict::Stop(format!(
                "{} problems in a row — stopping to protect your account. TikTok is probably rate-limiting; wait a while (30–60 min) and press Start again, it will resume.",
                self.streak_bad
            ))
        } else {
            Verdict::Continue
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ThrottleConfig {
        ThrottleConfig {
            base_delay_ms: 100,
            ..Default::default()
        }
    }

    #[test]
    fn rate_limit_backs_off_exponentially_and_caps() {
        let mut t = Throttle::new(ThrottleConfig {
            hard_stop_after: 100,
            ..cfg()
        });
        t.on(Signal::RateLimited);
        assert_eq!(t.delay_ms(), 2_000); // min backoff
        t.on(Signal::RateLimited);
        assert_eq!(t.delay_ms(), 4_000);
        for _ in 0..20 {
            t.on(Signal::RateLimited);
        }
        assert_eq!(t.delay_ms(), t.cfg.max_delay_ms);
    }

    #[test]
    fn single_failures_do_not_slow_down() {
        let mut t = Throttle::new(cfg());
        t.on(Signal::Failure);
        t.on(Signal::Failure);
        assert_eq!(t.delay_ms(), 100);
        t.on(Signal::Failure);
        assert_eq!(t.delay_ms(), 2_000);
    }

    #[test]
    fn speeds_back_up_slowly_but_not_below_base() {
        let mut t = Throttle::new(cfg());
        t.on(Signal::RateLimited);
        t.on(Signal::RateLimited); // 4000
        for _ in 0..9 {
            t.on(Signal::Success);
        }
        assert_eq!(t.delay_ms(), 4_000);
        t.on(Signal::Success);
        assert_eq!(t.delay_ms(), 3_200);
        for _ in 0..1000 {
            t.on(Signal::Success);
        }
        assert_eq!(t.delay_ms(), 100);
    }

    #[test]
    fn hard_stop_after_streak_and_success_resets() {
        let mut t = Throttle::new(cfg());
        for _ in 0..7 {
            assert_eq!(t.on(Signal::Failure), Verdict::Continue);
        }
        assert_eq!(t.on(Signal::Success), Verdict::Continue);
        for _ in 0..7 {
            assert_eq!(t.on(Signal::RateLimited), Verdict::Continue);
        }
        assert!(matches!(t.on(Signal::Failure), Verdict::Stop(_)));
    }

    #[test]
    fn zero_base_delay_is_max_speed() {
        let mut t = Throttle::new(ThrottleConfig {
            base_delay_ms: 0,
            ..Default::default()
        });
        assert_eq!(t.delay_ms(), 0);
        t.on(Signal::Success);
        assert_eq!(t.delay_ms(), 0);
    }
}
