//! Request rate limiting for feed exchanges. Time is passed in, so tests need no sleeps.

/// A token bucket: `burst` tokens at most, refilled at `per_second` tokens per second.
#[derive(Debug)]
pub(crate) struct TokenBucket {
    capacity: f64,
    per_ms: f64,
    tokens: f64,
    last_ms: u64,
}

impl TokenBucket {
    pub(crate) fn new(per_second: f64, burst: f64, now_ms: u64) -> Self {
        Self {
            capacity: burst,
            per_ms: per_second / 1000.0,
            tokens: burst,
            last_ms: now_ms,
        }
    }

    /// Take one token if one is available at `now_ms`.
    pub(crate) fn take(&mut self, now_ms: u64) -> bool {
        let elapsed = now_ms.saturating_sub(self.last_ms) as f64;
        self.tokens = (self.tokens + elapsed * self.per_ms).min(self.capacity);
        self.last_ms = self.last_ms.max(now_ms);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_burst_then_refuses() {
        let mut bucket = TokenBucket::new(40.0, 80.0, 0);
        let allowed = (0..200).filter(|_| bucket.take(0)).count();
        assert_eq!(allowed, 80);
    }

    #[test]
    fn refills_at_the_steady_rate_and_never_beyond_the_burst() {
        let mut bucket = TokenBucket::new(40.0, 80.0, 0);
        for _ in 0..80 {
            assert!(bucket.take(0));
        }
        assert!(!bucket.take(0));
        // One second later, exactly 40 more are available.
        let allowed = (0..100).filter(|_| bucket.take(1000)).count();
        assert_eq!(allowed, 40);
        // A long idle period refills only up to the burst.
        let allowed = (0..200).filter(|_| bucket.take(1_000_000)).count();
        assert_eq!(allowed, 80);
    }

    #[test]
    fn a_clock_that_goes_backwards_does_not_refill() {
        let mut bucket = TokenBucket::new(40.0, 2.0, 5000);
        assert!(bucket.take(5000));
        assert!(bucket.take(5000));
        assert!(!bucket.take(4000));
        assert!(!bucket.take(5000));
    }
}
