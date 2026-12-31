//! Wall-clock handling with a persistent last-trusted time.
//!
//! During a run expiry follows a monotonic anchor, never later wall-clock jumps. At start a clock
//! earlier than the saved time, or more than 30 days later, is treated as wrong: the store keeps
//! all objects and resumes from the saved time plus running time. An outage of up to 30 days is
//! accepted normally, so the clock does not lag after a long outage; a wrong clock more than 30
//! days ahead cannot delete every object.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub const CLOCK_MAX_STEP_SECS: u64 = 30 * 24 * 3600;

#[derive(Clone)]
pub struct Clock {
    inner: Arc<ClockInner>,
}

enum ClockInner {
    Manual(AtomicU64),
    System {
        start_unix: u64,
        start_instant: Instant,
    },
}

impl Clock {
    pub fn manual(start_unix: u64) -> Self {
        Self {
            inner: Arc::new(ClockInner::Manual(AtomicU64::new(start_unix))),
        }
    }

    pub fn system_anchored(start_unix: u64) -> Self {
        Self {
            inner: Arc::new(ClockInner::System {
                start_unix,
                start_instant: Instant::now(),
            }),
        }
    }

    pub fn now(&self) -> u64 {
        match &*self.inner {
            ClockInner::Manual(value) => value.load(Ordering::Relaxed),
            ClockInner::System {
                start_unix,
                start_instant,
            } => start_unix.saturating_add(start_instant.elapsed().as_secs()),
        }
    }

    /// Change a manual test clock. Returns false for a system clock.
    pub fn set_manual(&self, unix_secs: u64) -> bool {
        match &*self.inner {
            ClockInner::Manual(value) => {
                value.store(unix_secs, Ordering::Relaxed);
                true
            }
            ClockInner::System { .. } => false,
        }
    }

    pub fn advance_manual(&self, seconds: u64) -> bool {
        match &*self.inner {
            ClockInner::Manual(value) => {
                let old = value.load(Ordering::Relaxed);
                value.store(old.saturating_add(seconds), Ordering::Relaxed);
                true
            }
            ClockInner::System { .. } => false,
        }
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Decide the trusted start time from the wall clock and the saved last-trusted time.
/// Returns `(effective_start, trusted)`.
pub fn trust_start_time(now: u64, saved: Option<u64>) -> (u64, bool) {
    match saved {
        Some(saved) if now < saved || now > saved.saturating_add(CLOCK_MAX_STEP_SECS) => {
            (saved, false)
        }
        _ => (now, true),
    }
}

pub fn read_clock_file(path: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    text.trim().parse::<u64>().ok()
}

/// Write the last-trusted time mode 600. Replaces the file by rename in the same folder.
pub fn write_clock_file(path: &std::path::Path, unix_secs: u64) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_file_name(format!(".tmp-clock-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(&tmp)?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    writeln!(file, "{unix_secs}")?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_clock_guard_rejects_backward_and_big_forward_jumps() {
        assert_eq!(CLOCK_MAX_STEP_SECS, 30 * 24 * 3600);
        assert_eq!(trust_start_time(1000, None), (1000, true));
        assert_eq!(trust_start_time(1010, Some(1000)), (1010, true));
        assert_eq!(trust_start_time(999, Some(1000)), (1000, false));
        assert_eq!(
            trust_start_time(1000 + 10 * 24 * 3600, Some(1000)),
            (1000 + 10 * 24 * 3600, true)
        );
        assert_eq!(
            trust_start_time(1000 + CLOCK_MAX_STEP_SECS, Some(1000)),
            (1000 + CLOCK_MAX_STEP_SECS, true)
        );
        assert_eq!(
            trust_start_time(1000 + CLOCK_MAX_STEP_SECS + 1, Some(1000)),
            (1000, false)
        );
    }

    #[test]
    fn manual_clock_advances() {
        let clock = Clock::manual(5000);
        assert_eq!(clock.now(), 5000);
        assert!(clock.advance_manual(10));
        assert_eq!(clock.now(), 5010);
        assert!(clock.set_manual(700));
        assert_eq!(clock.now(), 700);
        let sys = Clock::system_anchored(5000);
        assert!(!sys.set_manual(1));
        assert!(sys.now() >= 5000);
    }
}
