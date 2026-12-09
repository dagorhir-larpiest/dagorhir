//! R-423: Pre-faulted 128 B-aligned [`FrameBumpArena`] and reusable per-thread
//! scratch helpers gated by `LARP_R423_ARENA_OPT` (default ON).
//!
//! Eliminates hot-path `RtlAllocateHeap` (`PEB->ProcessHeap` lock) cascades,
//! mid-draw demand page faults, and per-submit/per-landing temporary `Vec`
//! allocations across worker and submit threads.

use std::sync::atomic::{AtomicU8, Ordering};

/// OS page size used for eager physical-page pre-faulting (4 KiB on x86_64).
pub(crate) const PAGE_SIZE: usize = 4096;

/// Default minimum pre-faulted chunk size for R-423 upload bump arenas (256 KiB).
///
/// Starting at 256 KiB instead of 16 KiB eliminates the 4-step geometric growth
/// cascade (`16 -> 32 -> 64 -> 128 -> 256 KiB`) where every `>= 16 KiB` heap
/// allocation bypasses the Windows Low-Fragmentation Heap and acquires the
/// process heap lock.
pub(crate) const R423_UPLOAD_MIN_CHUNK: usize = 256 << 10;

/// Default maximum retained chunk size across frames for R-423 upload bump
/// arenas (8 MiB).
pub(crate) const R423_UPLOAD_MAX_KEEP: usize = 8 << 20;

/// Parses `LARP_R423_ARENA_OPT` (default ON; `"0"`, `"false"`, `"off"`, or
/// `"no"` to disable).
pub(crate) fn parse_r423_arena_opt(val: Option<&str>) -> bool {
    match val.map(str::trim) {
        Some("0") | Some("false") | Some("FALSE") | Some("off") | Some("OFF") | Some("no") | Some("NO") => false,
        Some("1") | Some("true") | Some("TRUE") | Some("on") | Some("ON") | Some("yes") | Some("YES") => true,
        _ => true,
    }
}

/// Returns whether the R-423 pre-faulted bump arena & scratch reuse
/// optimization is enabled (`LARP_R423_ARENA_OPT`, default ON).
///
/// Cached in a single relaxed `AtomicU8` (`0 = uninit`, `1 = off`, `2 = on`)
/// so hot-path checks compile to a single load + branch with zero TLS or lock
/// traffic.
#[inline(always)]
pub(crate) fn r423_arena_opt_enabled() -> bool {
    static FLAG: AtomicU8 = AtomicU8::new(0);
    match FLAG.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => init_r423_arena_opt(&FLAG),
    }
}

#[cold]
#[inline(never)]
fn init_r423_arena_opt(flag: &AtomicU8) -> bool {
    let on = parse_r423_arena_opt(std::env::var("LARP_R423_ARENA_OPT").ok().as_deref());
    flag.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    on
}

/// Pre-faults every 4 KiB page in `buf` by writing a zero byte at each page
/// boundary via volatile write so the compiler cannot elide the touch.
///
/// Forces physical page commit at arena/slab creation time instead of taking
/// demand-zero page faults inside the draw-recording hot path.
#[inline]
pub(crate) fn prefault_pages(buf: &mut [u8]) {
    let len = buf.len();
    if len == 0 {
        return;
    }
    let ptr = buf.as_mut_ptr();
    let mut off = 0usize;
    while off < len {
        // SAFETY: `off < len`, so `ptr.add(off)` is in-bounds and writable.
        unsafe {
            std::ptr::write_volatile(ptr.add(off), 0);
        }
        off += PAGE_SIZE;
    }
    // Also touch the last byte so a tail page whose start was not aligned to
    // `buf.as_ptr()` is guaranteed committed.
    // SAFETY: `len > 0`, so `len - 1 < len`.
    unsafe {
        std::ptr::write_volatile(ptr.add(len - 1), 0);
    }
}

/// 128 B cache-line-aligned, pre-faulted bump arena for per-list / per-worker
/// transient upload allocations.
///
/// Earlier backing chunks are never moved or reallocated while live, so raw
/// pointers returned by [`Self::alloc_with_stagger`] remain valid until
/// [`Self::clear_for_reuse`] or drop. On reuse, only the bytes that overlap
/// previously written storage (`..dirty_end`) are re-zeroed.
#[repr(align(128))]
pub(crate) struct FrameBumpArena {
    chunks: Vec<Vec<u8>>,
    cursor: usize,
    dirty_end: usize,
    used: bool,
}

impl Default for FrameBumpArena {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl FrameBumpArena {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            cursor: 0,
            dirty_end: 0,
            used: false,
        }
    }

    #[inline(always)]
    pub(crate) fn has_chunks(&self) -> bool {
        !self.chunks.is_empty()
    }

    #[allow(dead_code)]
    #[inline(always)]
    pub(crate) fn is_used(&self) -> bool {
        self.used
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn chunks(&self) -> &[Vec<u8>] {
        &self.chunks
    }

    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    #[cfg(test)]
    pub(crate) fn active_chunk_len(&self) -> usize {
        self.chunks.last().map_or(0, Vec::len)
    }

    /// Allocates `size` zero-initialized bytes aligned to `align` (must be a
    /// non-zero power of two), applying an optional `stagger` byte offset at
    /// the start of a fresh/reused chunk to eliminate 4K-aliasing across
    /// concurrent Zen 5 recording threads.
    ///
    /// When `prefault` is true, newly grown chunks are pre-faulted via
    /// [`prefault_pages`] before returning.
    pub(crate) fn alloc_with_stagger(
        &mut self,
        size: usize,
        align: usize,
        stagger: usize,
        min_chunk: usize,
        prefault: bool,
    ) -> *mut u8 {
        let Some(needed) = size.checked_add(align) else {
            return std::ptr::null_mut();
        };
        if !align.is_power_of_two() {
            return std::ptr::null_mut();
        }
        // Fast path: bump inside the active (last) chunk.
        if let Some(chunk) = self.chunks.last_mut() {
            let base_cursor = if self.cursor == 0
                && stagger > 0
                && needed.checked_add(stagger).is_some_and(|sn| chunk.len() >= sn)
            {
                stagger
            } else {
                self.cursor
            };
            // SAFETY: `base_cursor <= chunk.len()`.
            let cur_ptr = unsafe { chunk.as_mut_ptr().add(base_cursor) };
            let pad = cur_ptr.align_offset(align);
            if let Some(start) = base_cursor.checked_add(pad)
                && let Some(end) = start.checked_add(size)
                && end <= chunk.len()
            {
                if start < self.dirty_end {
                    let zero_end = end.min(self.dirty_end);
                    // SAFETY: `start < zero_end <= end <= chunk.len()`. Writing via the raw
                    // chunk pointer avoids creating a `&mut [u8]` over `0..chunk.len()` that
                    // would invalidate earlier live raw pointers into `0..start` under Stacked
                    // Borrows.
                    unsafe {
                        std::ptr::write_bytes(chunk.as_mut_ptr().add(start), 0, zero_end - start);
                    }
                }
                self.cursor = end;
                self.used = true;
                // SAFETY: `start <= end <= chunk.len()`.
                return unsafe { chunk.as_mut_ptr().add(start) };
            }
        }
        // Slow path: append a new zeroed chunk without moving earlier chunks.
        let prev_cap = self.chunks.last().map_or(0, Vec::len);
        let (base_cursor, min_cap) = match needed.checked_add(stagger) {
            Some(sn) if stagger > 0 => (stagger, sn),
            _ => (0, needed),
        };
        let cap = min_cap
            .max(prev_cap.saturating_mul(2))
            .max(min_chunk);
        let mut new_chunk = vec![0u8; cap];
        if prefault {
            prefault_pages(&mut new_chunk);
        }
        self.chunks.push(new_chunk);
        let chunk = self.chunks.last_mut().unwrap();
        // SAFETY: `base_cursor <= chunk.len()`.
        let pad = unsafe { chunk.as_mut_ptr().add(base_cursor) }.align_offset(align);
        let start = base_cursor + pad;
        let end = start + size;
        self.cursor = end;
        self.dirty_end = 0;
        self.used = true;
        // SAFETY: `cap >= base_cursor + size + align` and `pad < align`, so `end <= cap`.
        unsafe { chunk.as_mut_ptr().add(start) }
    }

    /// Resets the arena for reuse in a future recording, retaining the largest
    /// chunk up to `max_keep` so steady-state recordings make zero heap
    /// allocations.
    pub(crate) fn clear_for_reuse(&mut self, max_keep: usize) {
        self.used = false;
        if self.chunks.is_empty() {
            self.cursor = 0;
            self.dirty_end = 0;
            return;
        }
        if self.chunks.len() > 1 {
            // Geometric growth guarantees the last chunk is the largest.
            let last = self.chunks.pop().unwrap();
            self.chunks.clear();
            self.chunks.push(last);
        }
        if self.chunks[0].len() > max_keep {
            self.chunks.clear();
            self.cursor = 0;
            self.dirty_end = 0;
            return;
        }
        self.dirty_end = self.dirty_end.max(self.cursor);
        self.cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_is_128_bytes() {
        assert_eq!(std::mem::align_of::<FrameBumpArena>(), 128);
    }

    #[test]
    fn toggle_parser_defaults_on_and_handles_overrides() {
        assert!(parse_r423_arena_opt(None));
        assert!(parse_r423_arena_opt(Some("")));
        assert!(parse_r423_arena_opt(Some("1")));
        assert!(parse_r423_arena_opt(Some("true")));
        assert!(parse_r423_arena_opt(Some("ON")));
        assert!(parse_r423_arena_opt(Some("yes")));
        assert!(!parse_r423_arena_opt(Some("0")));
        assert!(!parse_r423_arena_opt(Some("false")));
        assert!(!parse_r423_arena_opt(Some("FALSE")));
        assert!(!parse_r423_arena_opt(Some("off")));
        assert!(!parse_r423_arena_opt(Some("OFF")));
        assert!(!parse_r423_arena_opt(Some("no")));
        assert!(!parse_r423_arena_opt(Some("  0  ")));
    }

    #[test]
    fn arena_bump_reset_and_lazy_zeroing() {
        let mut arena = FrameBumpArena::new();
        assert!(!arena.has_chunks());
        assert!(!arena.is_used());

        let p1 = arena.alloc_with_stagger(128, 64, 0, R423_UPLOAD_MIN_CHUNK, true);
        assert!(!p1.is_null());
        assert_eq!(p1 as usize % 64, 0);
        assert!(arena.has_chunks());
        assert!(arena.is_used());
        assert_eq!(arena.active_chunk_len(), R423_UPLOAD_MIN_CHUNK);

        // SAFETY: `p1` points to 128 valid zeroed bytes.
        unsafe {
            assert!(std::slice::from_raw_parts(p1, 128).iter().all(|&b| b == 0));
            std::ptr::write_bytes(p1, 0xA5, 128);
        }

        arena.clear_for_reuse(R423_UPLOAD_MAX_KEEP);
        assert!(arena.has_chunks());
        assert!(!arena.is_used());

        // Re-allocating over the dirty range must re-zero the overlapping bytes.
        let p2 = arena.alloc_with_stagger(256, 64, 0, R423_UPLOAD_MIN_CHUNK, true);
        assert_eq!(p2, p1);
        // SAFETY: `p2` points to 256 valid zeroed bytes.
        unsafe {
            assert!(std::slice::from_raw_parts(p2, 256).iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn arena_growth_preserves_earlier_pointers_and_retains_largest_chunk() {
        let mut arena = FrameBumpArena::new();
        let min_chunk = 8 << 10;
        let max_keep = 64 << 10;

        let p1 = arena.alloc_with_stagger(4096, 64, 0, min_chunk, true);
        assert!(!p1.is_null());
        // SAFETY: `p1` is valid for 4096 bytes.
        unsafe {
            std::ptr::write_bytes(p1, 0x5A, 4096);
        }

        // Force chunk growth past `min_chunk`.
        let p2 = arena.alloc_with_stagger(12 << 10, 64, 0, min_chunk, true);
        assert!(!p2.is_null());
        assert_eq!(arena.chunk_count(), 2);
        // Earlier pointer must remain valid and untouched while live.
        // SAFETY: earlier chunks are never moved until `clear_for_reuse`.
        unsafe {
            assert!(std::slice::from_raw_parts(p1, 4096).iter().all(|&b| b == 0x5A));
        }

        // Reuse keeps only the largest chunk if <= max_keep.
        arena.clear_for_reuse(max_keep);
        assert_eq!(arena.chunk_count(), 1);
        assert!(arena.active_chunk_len() >= (16 << 10));

        // Oversized one-off chunk (> max_keep) is evicted on reuse.
        let p3 = arena.alloc_with_stagger(max_keep + 4096, 64, 0, min_chunk, true);
        assert!(!p3.is_null());
        arena.clear_for_reuse(max_keep);
        assert!(!arena.has_chunks());
        assert_eq!(arena.chunk_count(), 0);
    }

    #[test]
    fn arena_rejects_invalid_align_and_applies_stagger() {
        let mut arena = FrameBumpArena::new();
        assert!(arena.alloc_with_stagger(64, 0, 0, 4096, true).is_null());
        assert!(arena.alloc_with_stagger(64, 3, 0, 4096, true).is_null());

        let mut a0 = FrameBumpArena::new();
        let mut a1 = FrameBumpArena::new();
        let p0 = a0.alloc_with_stagger(64, 16, 0, 8192, true);
        let p1 = a1.alloc_with_stagger(64, 16, 256, 8192, true);
        assert!(!p0.is_null());
        assert!(!p1.is_null());
        assert_eq!(p0 as usize % 16, 0);
        assert_eq!(p1 as usize % 16, 0);
        // Staggered allocation starts at least 256 bytes into its chunk.
        let base1 = a1.chunks[0].as_ptr() as usize;
        assert!((p1 as usize) - base1 >= 256);
    }
}
