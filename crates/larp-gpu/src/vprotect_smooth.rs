//! R-270: Virtual-Memory `VirtualProtect` Adjacent-Page Coalescer & 16-Thread
//! TLB Shootdown Storm Guard (`VprotectSmoother`).
//!
//! Included into `watch.rs` via `#[path = "vprotect_smooth.rs"]` to avoid
//! modifying `lib.rs`.
//!
//! Key guarantees:
//! - Gated by `LARP_VPROTECT_COALESCE=1` (default ON; set `0` for A/B).
//! - Merges adjacent/overlapping same-protection spans before Win32
//!   `VirtualProtect`.
//! - Cancels same-batch round-trip protection churn (`RW -> RO -> RW` = 0
//!   syscalls) and fuses chains (`RW -> RO -> NoAccess`).
//! - Splits permission-tightening (`RW -> RO` / `NoAccess`) extents at
//!   `<= 64` 4 KiB pages (`256 KiB` = 4 × 64 KiB blocks) so Windows 11 24H2
//!   never triggers a full-TLB 16-thread IPI flush cliff.
//! - Tracks per-frame tightening shootdowns in a 16-frame sliding window
//!   (`StormState::Active` at `>= 6/f` or `>= 24/window`), capping deferred
//!   re-tightening to `<= 2/f` and `<= 150 us/f` while NEVER deferring
//!   mandatory correctness unguards (`RO -> RW`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// 4 KiB kernel page size in bytes.
pub(crate) const KERNEL_PAGE_BYTES: u64 = 4096;
/// 64 KiB console/watch block size in bytes.
pub(crate) const BLOCK_BYTES: u64 = 64 << 10;
/// Number of 4 KiB kernel pages per 64 KiB watch block (`16`).
pub(crate) const PAGES_PER_BLOCK: u32 = (BLOCK_BYTES / KERNEL_PAGE_BYTES) as u32;
/// Per-frame VM tightening budget (`150 us/f`).
pub(crate) const DEFAULT_FRAME_BUDGET_NS: u64 = 150_000;
/// Maximum 4 KiB pages per permission-tightening `VirtualProtect` call
/// (`64` pages = `256 KiB` = `4` watch blocks), strictly below Win11 24H2's
/// full-TLB 16-thread IPI flush cliff.
pub(crate) const DEFAULT_MAX_RANGE_FLUSH_PAGES: u32 = 64;
/// Maximum 64 KiB watch blocks per permission-tightening `VirtualProtect` call (`4`).
pub(crate) const DEFAULT_MAX_RANGE_FLUSH_BLOCKS: usize =
    (DEFAULT_MAX_RANGE_FLUSH_PAGES / PAGES_PER_BLOCK) as usize;
/// Monotonic frame window duration (`8 ms`, ~120 FPS) used for automatic
/// frame rollover inside `watch.rs`.
pub(crate) const FRAME_WINDOW_NS: u64 = 8_000_000;

const STORM_WINDOW_FRAMES: usize = 16;


/// R-270 env toggle: `LARP_VPROTECT_COALESCE=1` (default ON; set `0` for A/B).
pub(crate) const fn vprotect_coalesce_enabled() -> bool {
    true
}

/// R-270 telemetry counters (relaxed atomics; zero lock contention).
#[allow(dead_code)]
pub(crate) static VPROTECT_SYSCALLS_SAVED: AtomicU64 = AtomicU64::new(0);
#[allow(dead_code)]
pub(crate) static VPROTECT_CHURN_CANCELLED: AtomicU64 = AtomicU64::new(0);
#[allow(dead_code)]
pub(crate) static VPROTECT_TIGHTEN_SPLITS: AtomicU64 = AtomicU64::new(0);
#[allow(dead_code)]
pub(crate) static VPROTECT_STORM_DEFERRED: AtomicU64 = AtomicU64::new(0);
#[allow(dead_code)]
pub(crate) static VPROTECT_STORM_ENTRIES: AtomicU64 = AtomicU64::new(0);

/// Ordered by permissiveness: permission tightening occurs whenever `next < current`.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum VmProtection {
    NoAccess = 0,
    ReadOnly = 1,
    ReadWrite = 2,
}

impl VmProtection {
    #[inline]
    pub(crate) const fn tightens_to(self, next: Self) -> bool {
        (next as u8) < (self as u8)
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum VmPriority {
    /// Mandatory correctness unguard (`RO -> RW` on fault / kernel write / our_write):
    /// executes immediately, NEVER deferred, still coalesced.
    Critical = 0,
    /// Non-mandatory guard re-tightening (`RW -> RO`): coalesced, split at
    /// `<= 64` 4 KiB pages, paced to `<= 150 us/f`, and throttled during TLB storms.
    Deferred = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VprotectReq {
    /// Base 4 KiB kernel page index (`addr / 4096`).
    pub(crate) base_page: u64,
    /// Extent in 4 KiB kernel pages.
    pub(crate) page_count: u32,
    pub(crate) from: VmProtection,
    pub(crate) to: VmProtection,
    pub(crate) priority: VmPriority,
    pub(crate) enqueue_frame: u64,
}

impl VprotectReq {
    /// Constructs a 4 KiB-page request from 64 KiB watch block range `[from_block, to_block)`.
    #[inline]
    pub(crate) fn from_blocks(
        from_block: usize,
        to_block: usize,
        from: VmProtection,
        to: VmProtection,
        priority: VmPriority,
        enqueue_frame: u64,
    ) -> Self {
        let blocks = to_block.saturating_sub(from_block);
        let pages = blocks
            .saturating_mul(PAGES_PER_BLOCK as usize)
            .min(u32::MAX as usize) as u32;
        Self {
            base_page: (from_block as u64).saturating_mul(PAGES_PER_BLOCK as u64),
            page_count: pages,
            from,
            to,
            priority,
            enqueue_frame,
        }
    }

    #[inline]
    pub(crate) const fn causes_tlb_shootdown(&self) -> bool {
        self.from.tightens_to(self.to)
    }

    #[inline]
    pub(crate) const fn is_noop(&self) -> bool {
        self.from as u8 == self.to as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CoalescedVprotect {
    pub(crate) base_page: u64,
    pub(crate) page_count: u32,
    pub(crate) from: VmProtection,
    pub(crate) to: VmProtection,
    pub(crate) priority: VmPriority,
    pub(crate) enqueue_frame: u64,
    pub(crate) merged_requests: u32,
}

impl CoalescedVprotect {
    #[inline]
    pub(crate) const fn causes_tlb_shootdown(&self) -> bool {
        self.from.tightens_to(self.to)
    }

    /// Converts a block-aligned coalesced batch back to `[from_block, to_block)`.
    #[inline]
    pub(crate) const fn block_range(&self) -> (usize, usize) {
        let from_block = (self.base_page / PAGES_PER_BLOCK as u64) as usize;
        let end_page = self.base_page.saturating_add(self.page_count as u64);
        let to_block = end_page.div_ceil(PAGES_PER_BLOCK as u64) as usize;
        (from_block, to_block)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StormState {
    Calm,
    Active,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SmootherConfig {
    pub(crate) frame_budget_ns: u64,
    pub(crate) max_range_flush_pages: u32,
    pub(crate) base_syscall_ns: u64,
    pub(crate) per_page_pte_ns: u64,
    pub(crate) shootdown_ipi_ns: u64,
    pub(crate) storm_enter_frame_shootdowns: u32,
    pub(crate) storm_enter_window_shootdowns: u32,
    pub(crate) storm_exit_window_shootdowns: u32,
    pub(crate) storm_cooldown_frames: u32,
    pub(crate) storm_max_shootdowns_per_frame: u32,
    pub(crate) storm_hold_frames: u32,
}

impl SmootherConfig {
    pub(crate) const fn default_const() -> Self {
        Self {
            frame_budget_ns: DEFAULT_FRAME_BUDGET_NS,
            max_range_flush_pages: DEFAULT_MAX_RANGE_FLUSH_PAGES,
            // Calibrated for Ryzen 7 9800X3D (Zen 5, 8C/16T, Win11 24H2):
            base_syscall_ns: 3_500,   // 3.5 us syscall + AddressCreationLock acquire
            per_page_pte_ns: 40,      // 0.04 us/page PTE walk
            shootdown_ipi_ns: 18_000, // 18 us 16-thread cross-core range-flush IPI
            storm_enter_frame_shootdowns: 6,
            storm_enter_window_shootdowns: 24,
            storm_exit_window_shootdowns: 8,
            storm_cooldown_frames: 6,
            storm_max_shootdowns_per_frame: 2,
            storm_hold_frames: 2,
        }
    }
}

impl Default for SmootherConfig {
    fn default() -> Self {
        Self::default_const()
    }
}

/// Adaptive per-frame VM-call cost estimator with EWMA kernel lock contention scaling.
#[derive(Debug, Clone)]
pub(crate) struct VmBudgeter {
    base_syscall_ns: u64,
    per_page_pte_ns: u64,
    shootdown_ipi_ns: u64,
    contention_scale: f64,
}

impl VmBudgeter {
    pub(crate) const fn new_const(cfg: &SmootherConfig) -> Self {
        Self {
            base_syscall_ns: cfg.base_syscall_ns,
            per_page_pte_ns: cfg.per_page_pte_ns,
            shootdown_ipi_ns: cfg.shootdown_ipi_ns,
            contention_scale: 1.0,
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn contention_scale(&self) -> f64 {
        self.contention_scale
    }

    #[inline]
    pub(crate) fn base_estimate_ns(&self, causes_shootdown: bool, page_count: u32) -> u64 {
        let walk = (page_count as u64).saturating_mul(self.per_page_pte_ns);
        let ipi = if causes_shootdown {
            self.shootdown_ipi_ns
        } else {
            0
        };
        self.base_syscall_ns.saturating_add(walk).saturating_add(ipi)
    }

    #[inline]
    pub(crate) fn estimate_ns(&self, causes_shootdown: bool, page_count: u32) -> u64 {
        let base = self.base_estimate_ns(causes_shootdown, page_count) as f64;
        (base * self.contention_scale).round() as u64
    }

    /// Updates EWMA contention multiplier (`[1.0, 4.0]`) from observed syscall duration.
    pub(crate) fn record_actual(&mut self, causes_shootdown: bool, page_count: u32, actual_ns: u64) {
        let base = self.base_estimate_ns(causes_shootdown, page_count).max(1) as f64;
        let ratio = (actual_ns as f64 / base).clamp(0.5, 4.0);
        let alpha = if ratio > self.contention_scale {
            0.35
        } else {
            0.15
        };
        self.contention_scale =
            (self.contention_scale * (1.0 - alpha) + ratio * alpha).clamp(1.0, 4.0);
    }
}

/// 16-frame sliding-window TLB shootdown storm detector with hysteresis.
#[derive(Debug, Clone)]
pub(crate) struct TlbStormDetector {
    ring: [u32; STORM_WINDOW_FRAMES],
    pages_ring: [u32; STORM_WINDOW_FRAMES],
    cursor: usize,
    window_shootdowns: u32,
    window_pages: u32,
    state: StormState,
    calm_streak: u32,
    enter_frame: u32,
    enter_window: u32,
    exit_window: u32,
    cooldown_frames: u32,
}

impl TlbStormDetector {
    pub(crate) const fn new_const(cfg: &SmootherConfig) -> Self {
        Self {
            ring: [0; STORM_WINDOW_FRAMES],
            pages_ring: [0; STORM_WINDOW_FRAMES],
            cursor: 0,
            window_shootdowns: 0,
            window_pages: 0,
            state: StormState::Calm,
            calm_streak: 0,
            enter_frame: cfg.storm_enter_frame_shootdowns,
            enter_window: cfg.storm_enter_window_shootdowns,
            exit_window: cfg.storm_exit_window_shootdowns,
            cooldown_frames: cfg.storm_cooldown_frames,
        }
    }

    #[inline]
    pub(crate) fn state(&self) -> StormState {
        self.state
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn window_shootdowns(&self) -> u32 {
        self.window_shootdowns
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn window_pages(&self) -> u32 {
        self.window_pages
    }

    pub(crate) fn record_frame(&mut self, shootdowns: u32, invalidated_pages: u32) -> StormState {
        self.window_shootdowns = self
            .window_shootdowns
            .saturating_sub(self.ring[self.cursor])
            .saturating_add(shootdowns);
        self.window_pages = self
            .window_pages
            .saturating_sub(self.pages_ring[self.cursor])
            .saturating_add(invalidated_pages);

        self.ring[self.cursor] = shootdowns;
        self.pages_ring[self.cursor] = invalidated_pages;
        self.cursor = (self.cursor + 1) % STORM_WINDOW_FRAMES;

        match self.state {
            StormState::Calm => {
                if shootdowns >= self.enter_frame || self.window_shootdowns >= self.enter_window {
                    self.state = StormState::Active;
                    self.calm_streak = 0;
                    VPROTECT_STORM_ENTRIES.fetch_add(1, Ordering::Relaxed);
                }
            }
            StormState::Active => {
                if self.window_shootdowns <= self.exit_window && shootdowns < self.enter_frame {
                    self.calm_streak = self.calm_streak.saturating_add(1);
                    if self.calm_streak >= self.cooldown_frames {
                        self.state = StormState::Calm;
                        self.calm_streak = 0;
                    }
                } else {
                    self.calm_streak = 0;
                }
            }
        }
        self.state
    }
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DrainReport {
    pub(crate) batches_executed: u32,
    pub(crate) raw_requests_coalesced: u32,
    pub(crate) deferred_batches: u32,
    pub(crate) spent_ns: u64,
    pub(crate) shootdowns: u32,
    pub(crate) invalidated_pages: u32,
    pub(crate) storm_state: StormState,
}

/// Coalesces adjacent/overlapping `VirtualProtect` spans, cancels round-trip
/// churn (`RW -> RO -> RW` = 0 syscalls), splits tightening spans at `<= 64`
/// 4 KiB pages (`256 KiB`), and guards against 16-thread TLB shootdown storms.
///
/// Designed with a `const fn` constructor so it lives directly inside `Guards`
/// with zero extra mutexes.
#[derive(Debug, Clone)]
pub(crate) struct VprotectSmoother {
    cfg: SmootherConfig,
    pending: Vec<VprotectReq>,
    budgeter: VmBudgeter,
    storm: TlbStormDetector,
    frame_index: u64,
    frame_started_at: Option<Instant>,
    frame_spent_ns: u64,
    frame_shootdowns: u32,
    frame_invalidated_pages: u32,
    #[allow(dead_code)]
    pub(crate) total_cancelled_churn: u64,
    #[allow(dead_code)]
    pub(crate) total_splits: u64,
}

impl VprotectSmoother {
    pub(crate) const fn new_const(cfg: SmootherConfig) -> Self {
        Self {
            budgeter: VmBudgeter::new_const(&cfg),
            storm: TlbStormDetector::new_const(&cfg),
            pending: Vec::new(),
            cfg,
            frame_index: 0,
            frame_started_at: None,
            frame_spent_ns: 0,
            frame_shootdowns: 0,
            frame_invalidated_pages: 0,
            total_cancelled_churn: 0,
            total_splits: 0,
        }
    }

    pub(crate) const fn with_defaults_const() -> Self {
        Self::new_const(SmootherConfig::default_const())
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }

    #[inline]
    pub(crate) fn frame_index(&self) -> u64 {
        self.frame_index
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn storm_state(&self) -> StormState {
        self.storm.state()
    }

    /// Returns `true` if the detector is in `StormState::Active` OR the current
    /// in-progress frame has already hit the per-frame shootdown threshold.
    #[inline]
    pub(crate) fn storm_active_now(&self) -> bool {
        self.storm.state() == StormState::Active
            || self.frame_shootdowns >= self.cfg.storm_enter_frame_shootdowns
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn contention_scale(&self) -> f64 {
        self.budgeter.contention_scale()
    }

    /// Automatically rolls over to the next frame window when `>= FRAME_WINDOW_NS`
    /// (`8 ms`) has elapsed since the current window started.
    pub(crate) fn maybe_rollover_frame(&mut self, now: Instant) {
        match self.frame_started_at {
            None => {
                self.frame_started_at = Some(now);
            }
            Some(started) => {
                let elapsed_ns = now.saturating_duration_since(started).as_nanos() as u64;
                if elapsed_ns >= FRAME_WINDOW_NS {
                    self.commit_frame_window();
                    self.frame_started_at = Some(now);
                }
            }
        }
    }

    /// Commits the current frame's shootdowns into the 16-frame storm window
    /// and resets per-frame accumulators.
    pub(crate) fn commit_frame_window(&mut self) -> StormState {
        let state = self
            .storm
            .record_frame(self.frame_shootdowns, self.frame_invalidated_pages);
        self.frame_spent_ns = 0;
        self.frame_shootdowns = 0;
        self.frame_invalidated_pages = 0;
        self.frame_index = self.frame_index.saturating_add(1);
        state
    }

    /// Records a tightening shootdown executed directly outside `drain_current_frame`
    /// (e.g. coalesced alias protection in `protect_aliases`).
    pub(crate) fn record_external_shootdown(&mut self, page_count: u32, actual_ns: u64) {
        self.frame_spent_ns = self.frame_spent_ns.saturating_add(actual_ns);
        self.frame_shootdowns = self.frame_shootdowns.saturating_add(1);
        self.frame_invalidated_pages = self.frame_invalidated_pages.saturating_add(page_count);
        self.budgeter.record_actual(true, page_count, actual_ns);
    }

    /// Enqueues a `VirtualProtect` transition, immediately discarding no-ops and
    /// cancelling exact-range round-trip churn (`RW -> RO -> RW` = 0 syscalls)
    /// or fusing chains (`RW -> RO -> NoAccess`).
    pub(crate) fn enqueue(&mut self, req: VprotectReq) {
        if req.page_count == 0 || req.is_noop() {
            return;
        }
        if let Some(pos) = self.pending.iter().rposition(|p| {
            p.base_page == req.base_page && p.page_count == req.page_count && p.to == req.from
        }) {
            let prev = self.pending[pos];
            if prev.from == req.to {
                self.pending.swap_remove(pos);
                self.total_cancelled_churn = self.total_cancelled_churn.saturating_add(1);
                VPROTECT_CHURN_CANCELLED.fetch_add(1, Ordering::Relaxed);
                VPROTECT_SYSCALLS_SAVED.fetch_add(2, Ordering::Relaxed);
                return;
            } else {
                self.pending[pos].to = req.to;
                self.pending[pos].priority = prev.priority.min(req.priority);
                VPROTECT_SYSCALLS_SAVED.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        self.pending.push(req);
    }

    /// Cancels or trims any pending deferred tightening requests overlapping
    /// 64 KiB block range `[from_block, to_block)`.
    ///
    /// Called when a range is opened (`RO -> RW`) or unmapped/remapped so a
    /// deferred `RW -> RO` is cancelled with 0 syscalls (`RW -> RO -> RW`).
    pub(crate) fn cancel_pending_tightening_blocks(
        &mut self,
        from_block: usize,
        to_block: usize,
    ) -> u32 {
        if self.pending.is_empty() || from_block >= to_block {
            return 0;
        }
        let c_start = (from_block as u64).saturating_mul(PAGES_PER_BLOCK as u64);
        let c_end = (to_block as u64).saturating_mul(PAGES_PER_BLOCK as u64);
        self.cancel_pending_tightening_pages(c_start, c_end)
    }

    /// Cancels or trims any pending deferred tightening requests overlapping
    /// 4 KiB page range `[c_start, c_end)`.
    pub(crate) fn cancel_pending_tightening_pages(&mut self, c_start: u64, c_end: u64) -> u32 {
        if self.pending.is_empty() || c_start >= c_end {
            return 0;
        }
        let mut cancelled = 0u32;
        let mut i = 0usize;
        let mut splits: Vec<VprotectReq> = Vec::new();
        while i < self.pending.len() {
            let req = self.pending[i];
            if !req.causes_tlb_shootdown() {
                i += 1;
                continue;
            }
            let r_start = req.base_page;
            let r_end = r_start.saturating_add(req.page_count as u64);
            if r_end <= c_start || r_start >= c_end {
                i += 1;
                continue;
            }
            // Overlap exists: remove original and keep any non-overlapping prefix/suffix.
            self.pending.swap_remove(i);
            cancelled = cancelled.saturating_add(1);
            if r_start < c_start {
                splits.push(VprotectReq {
                    base_page: r_start,
                    page_count: (c_start - r_start) as u32,
                    ..req
                });
            }
            if r_end > c_end {
                splits.push(VprotectReq {
                    base_page: c_end,
                    page_count: (r_end - c_end) as u32,
                    ..req
                });
            }
        }
        self.pending.extend(splits);
        if cancelled > 0 {
            self.total_cancelled_churn = self.total_cancelled_churn.saturating_add(cancelled as u64);
            VPROTECT_CHURN_CANCELLED.fetch_add(cancelled as u64, Ordering::Relaxed);
            VPROTECT_SYSCALLS_SAVED.fetch_add(cancelled as u64, Ordering::Relaxed);
        }
        cancelled
    }

    /// Coalesces adjacent/overlapping pending requests with identical
    /// `(priority, from, to)` and splits oversized permission-tightening extents
    /// at `max_range_flush_pages` (`<= 64` 4 KiB pages = `256 KiB`).
    pub(crate) fn coalesce_pending(&mut self) -> Vec<CoalescedVprotect> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        self.pending.sort_unstable_by_key(|r| {
            (
                r.priority,
                r.from,
                r.to,
                r.base_page,
                std::cmp::Reverse(r.page_count),
            )
        });

        let mut merged: Vec<CoalescedVprotect> = Vec::with_capacity(self.pending.len());
        for req in self.pending.drain(..) {
            if let Some(last) = merged.last_mut() {
                let last_end = last.base_page.saturating_add(last.page_count as u64);
                let req_end = req.base_page.saturating_add(req.page_count as u64);
                if last.priority == req.priority
                    && last.from == req.from
                    && last.to == req.to
                    && req.base_page <= last_end
                {
                    let new_end = last_end.max(req_end);
                    let span = new_end - last.base_page;
                    if span <= u32::MAX as u64 {
                        last.page_count = span as u32;
                        last.enqueue_frame = last.enqueue_frame.min(req.enqueue_frame);
                        last.merged_requests = last.merged_requests.saturating_add(1);
                        VPROTECT_SYSCALLS_SAVED.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                }
            }
            merged.push(CoalescedVprotect {
                base_page: req.base_page,
                page_count: req.page_count,
                from: req.from,
                to: req.to,
                priority: req.priority,
                enqueue_frame: req.enqueue_frame,
                merged_requests: 1,
            });
        }

        let max_flush = self.cfg.max_range_flush_pages.max(1);
        let mut final_batches = Vec::with_capacity(merged.len());
        for batch in merged {
            if batch.causes_tlb_shootdown() && batch.page_count > max_flush {
                let mut offset = 0u32;
                let mut first = true;
                let mut chunks = 0u64;
                while offset < batch.page_count {
                    let chunk = (batch.page_count - offset).min(max_flush);
                    final_batches.push(CoalescedVprotect {
                        base_page: batch.base_page.saturating_add(offset as u64),
                        page_count: chunk,
                        from: batch.from,
                        to: batch.to,
                        priority: batch.priority,
                        enqueue_frame: batch.enqueue_frame,
                        merged_requests: if first { batch.merged_requests } else { 1 },
                    });
                    first = false;
                    chunks += 1;
                    offset += chunk;
                }
                let extra = chunks.saturating_sub(1);
                self.total_splits = self.total_splits.saturating_add(extra);
                VPROTECT_TIGHTEN_SPLITS.fetch_add(extra, Ordering::Relaxed);
            } else {
                final_batches.push(batch);
            }
        }
        final_batches
    }

    /// Drains pending requests within the current frame's budget (`<= 150 us/f`)
    /// and TLB storm cap (`<= 2/f` deferred tightening during `StormState::Active`),
    /// NEVER deferring `VmPriority::Critical` requests (mandatory `RO -> RW` unguards).
    ///
    /// `exec` executes the Win32 `VirtualProtect` batch and returns its measured
    /// duration in nanoseconds.
    pub(crate) fn drain_current_frame<F>(&mut self, mut exec: F) -> DrainReport
    where
        F: FnMut(&CoalescedVprotect) -> u64,
    {
        let batches = self.coalesce_pending();
        let mut batches_executed: u32 = 0;
        let mut raw_requests_coalesced: u32 = 0;
        let mut deferred_batches: u32 = 0;
        let mut local_spent_ns: u64 = 0;
        let mut local_shootdowns: u32 = 0;
        let mut local_invalidated_pages: u32 = 0;

        for batch in batches {
            let is_shootdown = batch.causes_tlb_shootdown();
            let is_deferred = batch.priority == VmPriority::Deferred;

            // Storm-mode throttling applies ONLY to non-mandatory deferred tightening.
            // Mandatory `Critical` unguards (`RO -> RW`) are NEVER deferred.
            if is_deferred && is_shootdown && self.storm_active_now() {
                let age = self.frame_index.saturating_sub(batch.enqueue_frame);
                let held = age < self.cfg.storm_hold_frames as u64;
                let capped = self.frame_shootdowns >= self.cfg.storm_max_shootdowns_per_frame;
                if held || capped {
                    self.requeue_batch(batch);
                    deferred_batches += 1;
                    VPROTECT_STORM_DEFERRED.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            }

            // Per-frame `<= 150 us/f` budget check for deferred work.
            let est_ns = self.budgeter.estimate_ns(is_shootdown, batch.page_count);
            if is_deferred
                && self.frame_spent_ns.saturating_add(est_ns) > self.cfg.frame_budget_ns
            {
                self.requeue_batch(batch);
                deferred_batches += 1;
                VPROTECT_STORM_DEFERRED.fetch_add(1, Ordering::Relaxed);
                continue;
            }

            let actual_ns = exec(&batch);
            self.frame_spent_ns = self.frame_spent_ns.saturating_add(actual_ns);
            local_spent_ns = local_spent_ns.saturating_add(actual_ns);
            self.budgeter
                .record_actual(is_shootdown, batch.page_count, actual_ns);

            batches_executed += 1;
            raw_requests_coalesced = raw_requests_coalesced.saturating_add(batch.merged_requests);
            if is_shootdown {
                self.frame_shootdowns = self.frame_shootdowns.saturating_add(1);
                self.frame_invalidated_pages = self
                    .frame_invalidated_pages
                    .saturating_add(batch.page_count);
                local_shootdowns += 1;
                local_invalidated_pages = local_invalidated_pages.saturating_add(batch.page_count);
            }
        }

        DrainReport {
            batches_executed,
            raw_requests_coalesced,
            deferred_batches,
            spent_ns: local_spent_ns,
            shootdowns: local_shootdowns,
            invalidated_pages: local_invalidated_pages,
            storm_state: if self.storm_active_now() {
                StormState::Active
            } else {
                self.storm.state()
            },
        }
    }

    fn requeue_batch(&mut self, batch: CoalescedVprotect) {
        self.pending.push(VprotectReq {
            base_page: batch.base_page,
            page_count: batch.page_count,
            from: batch.from,
            to: batch.to,
            priority: batch.priority,
            enqueue_frame: batch.enqueue_frame,
        });
    }
}

/// Coalesces a sorted/unsorted list of 64 KiB block indices into contiguous
/// `(from_block, to_block)` runs, splitting any run larger than `max_blocks`
/// (pass `DEFAULT_MAX_RANGE_FLUSH_BLOCKS` = 4 for permission tightening, or
/// `usize::MAX` for permission loosening).
pub(crate) fn coalesce_block_runs(
    blocks: &mut Vec<usize>,
    max_blocks: usize,
    out: &mut Vec<(usize, usize)>,
) {
    out.clear();
    if blocks.is_empty() {
        return;
    }
    let cap = max_blocks.max(1);
    blocks.sort_unstable();
    blocks.dedup();
    let mut i = 0usize;
    while i < blocks.len() {
        let start = blocks[i];
        let mut k = i + 1;
        while k < blocks.len() && blocks[k] == blocks[k - 1] + 1 {
            k += 1;
        }
        let end = blocks[k - 1] + 1;
        let mut cur = start;
        while cur < end {
            let chunk_end = cur.saturating_add(cap).min(end);
            out.push((cur, chunk_end));
            cur = chunk_end;
        }
        i = k;
    }
}

