pub const PARTIAL_FRAME_TIMEOUT_MS: u64 = 300_000;
unsafe extern "C" { fn stcp_kernel_monotonic_ms() -> u64; }
pub(crate) fn now_ms() -> u64 { unsafe { stcp_kernel_monotonic_ms() } }

// A partial TCP frame may make progress for longer than the idle limit.
// Keep a hard cap to bound unauthenticated resource retention.
pub const PARTIAL_FRAME_MAX_AGE_MS: u64 = 3_600_000;
#[derive(Default)]
pub(crate) struct PartialRx {
    started: Option<u64>,
    last_progress: u64,
    observed: usize,
    allocation_stall: Option<u64>,
}
impl PartialRx {
    pub(crate) fn clear(&mut self) { *self = Self::default(); }
    pub(crate) fn observe(&mut self, now: u64, bytes: usize) {
        if bytes == 0 { self.started = None; self.observed = 0; return; }
        if self.started.is_none() {
            self.started = Some(now);
            self.last_progress = now;
            self.observed = bytes;
        } else if bytes > self.observed {
            self.last_progress = now;
            self.observed = bytes;
        }
    }
    pub(crate) fn allocation_stall(&mut self, now: u64) {
        if self.allocation_stall.is_none() { self.allocation_stall = Some(now); }
    }
    pub(crate) fn active(&self) -> bool { self.started.is_some() || self.allocation_stall.is_some() }
    pub(crate) fn refresh(&mut self, now: u64, bytes: usize) {
        if self.started.is_some() && bytes > self.observed { self.observe(now, bytes); }
    }
    // reason: 1 idle, 2 absolute age, 3 allocation stall.
    pub(crate) fn expired(&self, now: u64, tcp: bool) -> Option<(usize, usize)> {
        if let Some(start) = self.allocation_stall {
            let age = now.saturating_sub(start);
            if age >= PARTIAL_FRAME_TIMEOUT_MS { return Some((3, age as usize)); }
        }
        let age = now.saturating_sub(self.started?);
        let idle = now.saturating_sub(self.last_progress);
        if age >= if tcp { PARTIAL_FRAME_MAX_AGE_MS } else { PARTIAL_FRAME_TIMEOUT_MS } {
            return Some((2, age as usize));
        }
        if idle >= PARTIAL_FRAME_TIMEOUT_MS { return Some((1, idle as usize)); }
        None
    }
}
#[cfg(test)]
mod partial_rx_tests {
    use super::*;
    #[test] fn progress_and_idle() {
        let mut p = PartialRx::default(); p.observe(0, 1);
        p.refresh(200_000, 2); p.refresh(400_000, 3);
        assert_eq!(p.expired(400_000, true), None);
        p.refresh(600_000, 3);
        assert_eq!(p.expired(700_000, true), Some((1, 300_000)));
    }
    #[test] fn absolute_cap_and_udp_compatibility() {
        let mut p = PartialRx::default(); p.observe(0, 1);
        p.refresh(299_999, 2);
        assert_eq!(p.expired(300_000, false), Some((2, 300_000)));
        p.refresh(3_599_999, 3);
        assert_eq!(p.expired(3_600_000, true), Some((2, 3_600_000)));
    }
    #[test] fn allocation_and_reset() {
        let mut p = PartialRx::default(); p.allocation_stall(0);
        p.allocation_stall(299_999); p.observe(299_999, 8);
        assert_eq!(p.expired(300_000, true), Some((3, 300_000)));
        p.clear(); assert_eq!(p.expired(9_000_000, true), None);
    }
}
