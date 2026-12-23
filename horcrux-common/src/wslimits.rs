//! Size and rate limits for everything a console user (or a guest) can push
//! at a root-owned relay. One place, so every relay uses the same numbers and
//! the same arithmetic.
use std::time::Instant;

/// Largest single websocket message a console relay accepts from a browser.
pub const MAX_WS_MESSAGE: usize = 1024 * 1024;
/// Largest single websocket frame (a message may span several).
pub const MAX_WS_FRAME: usize = 256 * 1024;
/// Sustained client->guest byte rate through a console relay (bytes/s) ...
pub const CLIENT_BYTES_PER_SEC: u64 = 4 * 1024 * 1024;
/// ... with this much burst (a paste, a file chunk).
pub const CLIENT_BURST_BYTES: u64 = 8 * 1024 * 1024;
/// Sustained client->guest message rate (messages/s) and burst.
pub const CLIENT_MSGS_PER_SEC: u64 = 2000;
pub const CLIENT_BURST_MSGS: u64 = 4000;
/// Serial and terminal input is typed or pasted text: far lower.
pub const TERMINAL_BYTES_PER_SEC: u64 = 256 * 1024;
pub const TERMINAL_BURST_BYTES: u64 = 1024 * 1024;

/// A classic token bucket. `take` is false when the caller is over its rate;
/// the relay then closes the session (a console user has no business
/// sustaining more).
#[derive(Debug, Clone)]
pub struct TokenBucket {
    rate: f64,
    cap: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(rate_per_sec: u64, burst: u64) -> Self {
        Self {
            rate: rate_per_sec as f64,
            cap: burst as f64,
            tokens: burst as f64,
            last: Instant::now(),
        }
    }

    pub fn take(&mut self, n: u64) -> bool {
        self.take_at(n, Instant::now())
    }

    pub fn take_at(&mut self, n: u64, now: Instant) -> bool {
        let dt = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + dt * self.rate).min(self.cap);
        let n = n as f64;
        if n > self.tokens {
            return false;
        }
        self.tokens -= n;
        true
    }
}

/// Byte + message limiter for one direction of one session.
#[derive(Debug, Clone)]
pub struct StreamLimit {
    bytes: TokenBucket,
    msgs: TokenBucket,
}

impl StreamLimit {
    pub fn client() -> Self {
        Self::new(
            CLIENT_BYTES_PER_SEC,
            CLIENT_BURST_BYTES,
            CLIENT_MSGS_PER_SEC,
            CLIENT_BURST_MSGS,
        )
    }

    pub fn terminal() -> Self {
        Self::new(
            TERMINAL_BYTES_PER_SEC,
            TERMINAL_BURST_BYTES,
            CLIENT_MSGS_PER_SEC,
            CLIENT_BURST_MSGS,
        )
    }

    pub fn new(bps: u64, burst: u64, mps: u64, mburst: u64) -> Self {
        Self {
            bytes: TokenBucket::new(bps, burst),
            msgs: TokenBucket::new(mps, mburst),
        }
    }

    /// One incoming message of `len` bytes: false = over the limit.
    pub fn allow(&mut self, len: usize) -> bool {
        len <= MAX_WS_MESSAGE && self.msgs.take(1) && self.bytes.take(len as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn bucket_refills_over_time_and_caps() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(100, 200);
        b.last = t0;
        assert!(b.take_at(200, t0));
        assert!(!b.take_at(1, t0));
        assert!(b.take_at(100, t0 + Duration::from_secs(1)));
        // never above the burst, however long it idles
        assert!(!b.take_at(201, t0 + Duration::from_secs(3600)));
        assert!(b.take_at(200, t0 + Duration::from_secs(7200)));
    }

    #[test]
    fn stream_limit_refuses_oversized_and_floods() {
        let mut l = StreamLimit::client();
        assert!(!l.allow(MAX_WS_MESSAGE + 1));
        let mut ok = 0;
        while l.allow(100) {
            ok += 1;
            assert!(ok <= CLIENT_BURST_MSGS as usize + 10, "unbounded");
        }
        assert!(ok > 1000);
    }
}
