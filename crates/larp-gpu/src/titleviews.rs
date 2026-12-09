//! The title's views of its physical pages, as the runtime maps them
//! (`larp_hle` xmem: each allocation of physical pages a section, each
//! mapping a view of consecutive pages of it): which title memory views
//! show now ([`shown`], what makes it readable in place), and which other
//! addresses show the same bytes ([`aliases_of_block`], for the write
//! guards).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

#[inline]
const fn interval_opt_enabled() -> bool {
    true
}

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// Legacy per-64 KiB block index (`LARP_TITLEVIEWS_INTERVAL_OPT=0`).
    by_bytes: BTreeMap<(usize, u64), BTreeSet<usize>>,
    /// Per-section view-interval index (`LARP_TITLEVIEWS_INTERVAL_OPT=1`):
    /// maps `section -> [(at, offset, end_offset)]` for block-aligned views,
    /// turning O(len / 64 KiB) BTreeMap+BTreeSet churn on map/unmap into O(1).
    by_section: BTreeMap<usize, Vec<(usize, u64, u64)>>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views {
    views: BTreeMap::new(),
    by_bytes: BTreeMap::new(),
    by_section: BTreeMap::new(),
});

/// The unit of [`Views::by_bytes`]: the write guards' block.
const ALIAS_BLOCK: usize = 64 << 10;

impl Views {
    #[cfg(test)]
    fn new() -> Self {
        Self {
            views: BTreeMap::new(),
            by_bytes: BTreeMap::new(),
            by_section: BTreeMap::new(),
        }
    }

    /// Adds (or, with `add` false, removes) the blocks of the view at `at`
    /// to the active alias index. Views not aligned to blocks are left out.
    fn index(&mut self, at: usize, (len, section, offset): (usize, usize, u64), add: bool, use_interval: bool) {
        if at % ALIAS_BLOCK != 0 || offset % ALIAS_BLOCK as u64 != 0 {
            return;
        }
        let blocks = len / ALIAS_BLOCK;
        if blocks == 0 {
            return;
        }
        if use_interval {
            let end_offset = offset.saturating_add((blocks * ALIAS_BLOCK) as u64);
            if add {
                self.by_section.entry(section).or_default().push((at, offset, end_offset));
            } else if let Some(list) = self.by_section.get_mut(&section) {
                if let Some(pos) = list.iter().position(|&(a, o, e)| a == at && o == offset && e == end_offset) {
                    list.swap_remove(pos);
                }
                if list.is_empty() {
                    self.by_section.remove(&section);
                }
            }
            return;
        }
        for i in 0..blocks {
            let key = (section, offset + (i * ALIAS_BLOCK) as u64);
            let address = at + i * ALIAS_BLOCK;
            if add {
                self.by_bytes.entry(key).or_default().insert(address);
            } else if let Some(set) = self.by_bytes.get_mut(&key) {
                set.remove(&address);
                if set.is_empty() {
                    self.by_bytes.remove(&key);
                }
            }
        }
    }

    fn insert_view(&mut self, at: usize, len: usize, section: usize, offset: u64, use_interval: bool) {
        if let Some(old) = self.views.insert(at, (len, section, offset)) {
            self.index(at, old, false, use_interval);
        }
        self.index(at, (len, section, offset), true, use_interval);
    }

    fn remove_range(&mut self, at: usize, len: usize, use_interval: bool) {
        if self.views.is_empty() {
            return;
        }
        let end = at.saturating_add(len);
        let first = self.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at).map(|(base, _)| *base);
        let gone: Vec<usize> = first.into_iter().chain(self.views.range(at.saturating_add(1)..end).map(|(base, _)| *base)).collect();
        for base in gone {
            if let Some(view) = self.views.remove(&base) {
                self.index(base, view, false, use_interval);
            }
        }
    }

    fn aliases_of_block_inner(&self, block: usize, use_interval: bool) -> Vec<usize> {
        let Some((&base, &(_, section, offset))) = self.views.range(..=block).next_back().filter(|(b, w)| **b + w.0 > block)
        else {
            return Vec::new();
        };
        let sec_off = offset + (block - base) as u64;
        if use_interval {
            let Some(list) = self.by_section.get(&section) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for &(v_at, v_off, v_end) in list {
                if sec_off >= v_off && sec_off < v_end {
                    let delta = sec_off - v_off;
                    if delta % ALIAS_BLOCK as u64 == 0 {
                        let addr = v_at + delta as usize;
                        if addr != block {
                            out.push(addr);
                        }
                    }
                }
            }
            if out.len() > 1 {
                out.sort_unstable();
                out.dedup();
            }
            return out;
        }
        let key = (section, sec_off);
        self.by_bytes
            .get(&key)
            .map(|set| set.iter().copied().filter(|&a| a != block).collect())
            .unwrap_or_default()
    }
}

/// The other addresses (block starts) whose views show the same section
/// bytes as the block at `block` (a block start), if a view holds it.
pub(crate) fn aliases_of_block(block: usize) -> Vec<usize> {
    let v = views();
    v.aliases_of_block_inner(block, interval_opt_enabled())
}

fn views() -> std::sync::MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    {
        let mut v = views();
        v.insert_view(at, len, section, offset, interval_opt_enabled());
    }
    // Writable from now on: guarded blocks at other addresses of these
    // bytes are noted written (`crate::watch`; not under our lock, which
    // the guards take after their own).
    crate::watch::views_mapped(at, len);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(at: usize, len: usize) {
    let mut v = views();
    v.remove_range(at, len, interval_opt_enabled());
}

/// Snapshot of currently mapped title physical-page view ranges `(base, len)`.
pub(crate) fn ranges() -> Vec<(usize, usize)> {
    let v = views();
    v.views.iter().map(|(&base, &(len, ..))| (base, len)).collect()
}

/// Whether views the runtime mapped show every byte of `[at, at + len)`
/// now (`crate::safecopy::read`: what makes a step's source readable
/// in place). Holds only while the caller excludes changes of the mapping
/// over the range (`crate::watch::title_memory_reading_now`).
pub(crate) fn shown(at: usize, len: usize) -> bool {
    let v = views();
    let end = at + len.max(1);
    let Some((&base, &(bytes, ..))) = v.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at) else {
        return false;
    };
    let mut reached = base + bytes;
    while reached < end {
        let Some(&(bytes, ..)) = v.views.get(&reached) else {
            return false;
        };
        reached += bytes;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_index_matches_legacy_by_bytes() {
        let mut legacy = Views::new();
        let mut fast = Views::new();
        let b = ALIAS_BLOCK;

        let ops: &[(bool, usize, usize, usize, u64)] = &[
            // Two aliased 256 KiB views of section 1 at different offsets
            (true, 0x1000_0000, 4 * b, 1, 0),
            (true, 0x7000_0000, 4 * b, 1, 0),
            // Partial overlap starting at +2 blocks of section 1 with non-block tail
            (true, 0x9000_0000, 2 * b + 4096, 1, (2 * b) as u64),
            // Unaligned view (must be ignored by alias index)
            (true, 0x2000_1000, 2 * b, 1, 0),
            // Second section
            (true, 0x3000_0000, 2 * b, 2, b as u64),
            // Replace existing view at 0x7000_0000
            (true, 0x7000_0000, 2 * b, 1, (2 * b) as u64),
            // Unmap a range touching 0x1000_0000
            (false, 0x1000_0000 + b, b, 0, 0),
        ];

        let probes = [
            0x1000_0000,
            0x1000_0000 + b,
            0x1000_0000 + 2 * b,
            0x1000_0000 + 3 * b,
            0x7000_0000,
            0x7000_0000 + b,
            0x7000_0000 + 2 * b,
            0x9000_0000,
            0x9000_0000 + b,
            0x9000_0000 + 2 * b,
            0x2000_1000,
            0x3000_0000,
            0x4000_0000,
        ];

        for &(is_add, at, len, sec, off) in ops {
            if is_add {
                legacy.insert_view(at, len, sec, off, false);
                fast.insert_view(at, len, sec, off, true);
            } else {
                legacy.remove_range(at, len, false);
                fast.remove_range(at, len, true);
            }
            for &p in &probes {
                assert_eq!(
                    fast.aliases_of_block_inner(p, true),
                    legacy.aliases_of_block_inner(p, false),
                    "mismatch at probe {p:#x} after op ({is_add}, {at:#x}, {len:#x}, {sec}, {off:#x})"
                );
            }
        }
    }
}
