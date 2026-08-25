use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDecision {
    Continue,
    PauseAfterFile,
    CancelNow,
}

#[derive(Debug, Default)]
pub struct ControlFlags {
    pause: AtomicBool,
    cancel: AtomicBool,
}

impl ControlFlags {
    pub fn request_pause(&self) {
        self.pause.store(true, Ordering::Release);
    }

    pub fn clear_pause(&self) {
        self.pause.store(false, Ordering::Release);
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn decision(&self) -> ControlDecision {
        if self.cancel.load(Ordering::Acquire) {
            ControlDecision::CancelNow
        } else if self.pause.load(Ordering::Acquire) {
            ControlDecision::PauseAfterFile
        } else {
            ControlDecision::Continue
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSample {
    pub completed_bytes: u64,
    pub bytes_per_second: f64,
    pub eta_seconds: Option<u64>,
}

#[derive(Debug)]
pub struct ProgressCounter {
    started: Instant,
    last_emitted: Instant,
    last_sampled: Instant,
    last_sample_bytes: u64,
    bytes: u64,
    smoothed_bps: f64,
    total_bytes: u64,
}

impl ProgressCounter {
    pub fn new(total_bytes: u64) -> Self {
        let now = Instant::now();
        Self {
            started: now,
            last_emitted: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            last_sampled: now,
            last_sample_bytes: 0,
            bytes: 0,
            smoothed_bps: 0.0,
            total_bytes,
        }
    }

    pub fn add_bytes(&mut self, count: u64) {
        self.bytes = self.bytes.saturating_add(count);
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_sampled).as_secs_f64();
        if elapsed >= 0.1 {
            let instantaneous = (self.bytes - self.last_sample_bytes) as f64 / elapsed;
            self.smoothed_bps = if self.smoothed_bps == 0.0 {
                instantaneous
            } else {
                self.smoothed_bps * 0.8 + instantaneous * 0.2
            };
            self.last_sampled = now;
            self.last_sample_bytes = self.bytes;
        }
    }

    pub fn should_emit(&self) -> bool {
        self.last_emitted.elapsed() >= Duration::from_millis(200)
    }

    pub fn sample(&mut self) -> ProgressSample {
        self.last_emitted = Instant::now();
        let remaining = self.total_bytes.saturating_sub(self.bytes);
        let eta_seconds =
            (self.smoothed_bps > 0.0).then(|| (remaining as f64 / self.smoothed_bps).ceil() as u64);
        ProgressSample {
            completed_bytes: self.bytes,
            bytes_per_second: self.smoothed_bps,
            eta_seconds,
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_has_priority_over_pause() {
        let flags = ControlFlags::default();
        assert_eq!(flags.decision(), ControlDecision::Continue);
        flags.request_pause();
        assert_eq!(flags.decision(), ControlDecision::PauseAfterFile);
        flags.request_cancel();
        assert_eq!(flags.decision(), ControlDecision::CancelNow);
        flags.clear_pause();
        assert_eq!(flags.decision(), ControlDecision::CancelNow);
    }

    #[test]
    fn progress_never_reports_more_than_the_total_as_remaining() {
        let mut counter = ProgressCounter::new(10);
        std::thread::sleep(Duration::from_millis(110));
        counter.add_bytes(20);
        let sample = counter.sample();
        assert_eq!(sample.completed_bytes, 20);
        assert!(sample.bytes_per_second > 0.0);
        assert_eq!(sample.eta_seconds, Some(0));
    }
}
