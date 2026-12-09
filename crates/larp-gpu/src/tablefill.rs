//! Descriptor tables as the title describes them: what a table bound by
//! address holds, told where the title makes it.
//!
//! The title's unit is the fill. A flush that needs a table allocates it in
//! the context's transient page, fills it whole in one call
//! (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`: the table's
//! address and its layout) and binds it in the same call, on the same
//! thread. Nothing writes the table after the fill, and a table bound again
//! with no fill is the same table: the title forgets its cached tables at
//! every list begin and kick.
//! The front end detours both fill functions; after the
//! title's own fill each leaves a note for its thread ([`filled`]), which
//! the bind call of that very address takes ([`noted`]).
//!
//! The persistent tables of the title's global blocks are bound by address
//! with no fill before the bind. Each is a table object made once at the
//! title's init with its address and its layout (the same layout type), and
//! the objects stand in one array of the title's, read here once the title
//! has made them ([`persistent`]). Their entries are written only through
//! the device's `CopyDescriptorsSimple` (`crate::descriptor::copy_simple`),
//! which tells each write here ([`written`]): a table's count of writes is
//! what a list built from it stands under.
//!
//! A bind call's address is so described in one of two ways or not at all
//! ([`Described`]); the lists made from a description are `crate::draw`'s
//! (`State::table_lists`), which drops a draw that reads a table nothing
//! described: there is no derivation from title memory to fall back on.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Parses `LARP_XG_TABLEFILL_P3_OPT`: default ON (`1`), set `0` for A/B comparison.
fn parse_p3_opt_env(val: Option<&OsStr>) -> bool {
    val.is_none_or(|v| v != "0")
}

/// Whether Round 3 XG / tablefill / indirect optimizations are enabled
/// (`LARP_XG_TABLEFILL_P3_OPT`, default ON).
#[inline]
pub(crate) fn p3_opt_enabled() -> bool {
    // 0: uninitialized, 1: off, 2: on.
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Relaxed) {
        1 => false,
        2 => true,
        _ => p3_opt_init(&ENABLED),
    }
}

#[cold]
#[inline(never)]
fn p3_opt_init(state: &AtomicU8) -> bool {
    let on = parse_p3_opt_env(std::env::var_os("LARP_XG_TABLEFILL_P3_OPT").as_deref());
    state.store(if on { 2 } else { 1 }, Relaxed);
    on
}

/// Parses `LARP_R301_DESC_TIER`: default ON (`1`), set `0` for A/B comparison.
fn parse_r301_desc_tier_env(val: Option<&OsStr>) -> bool {
    val.is_none_or(|v| v != "0")
}

/// Whether R-301 3-tier direct table memoization & non-CBV template splitting
/// is enabled (`LARP_R301_DESC_TIER`, default ON).
#[inline]
pub(crate) fn r301_desc_tier_enabled() -> bool {
    // 0: uninitialized, 1: off, 2: on.
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Relaxed) {
        1 => false,
        2 => true,
        _ => r301_desc_tier_init(&ENABLED),
    }
}

#[cold]
#[inline(never)]
fn r301_desc_tier_init(state: &AtomicU8) -> bool {
    let on = parse_r301_desc_tier_env(std::env::var_os("LARP_R301_DESC_TIER").as_deref());
    state.store(if on { 2 } else { 1 }, Relaxed);
    on
}

/// Parses `LARP_R421_TABLEFILL_OPT`: default ON (`1`), set `0` for A/B comparison.
fn parse_r421_tablefill_opt_env(val: Option<&OsStr>) -> bool {
    val.is_none_or(|v| v != "0")
}

/// check compact 4B `entries` shape before 40B `records` in
/// `insert_tier2_synced` and use single-pass `extend` for `non_cbv_words`
/// (`LARP_TIER2_DEDUP_FAST_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn tier2_dedup_fast_opt_enabled() -> bool {
    true
}

/// batched bounds-check-free `insert_entries_batch` + in-place MRU
/// metadata update (skipping redundant 32B `raw` rewrite) and single-check
/// `lookup_entry_hashed` (`LARP_TIER_ENTRY_BATCH_OPT`, default ON / `=0` opt-out).
#[inline(always)]
pub(crate) const fn tier_entry_batch_opt_enabled() -> bool {
    true
}

/// Whether R-421 cross-list structural template & Tier-3 hit-rate optimizations
/// are enabled (`LARP_R421_TABLEFILL_OPT`, default ON).
#[inline]
pub(crate) fn r421_tablefill_opt_enabled() -> bool {
    // 0: uninitialized, 1: off, 2: on.
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Relaxed) {
        1 => false,
        2 => true,
        _ => r421_tablefill_opt_init(&ENABLED),
    }
}

#[cold]
#[inline(never)]
fn r421_tablefill_opt_init(state: &AtomicU8) -> bool {
    let on = parse_r421_tablefill_opt_env(std::env::var_os("LARP_R421_TABLEFILL_OPT").as_deref());
    state.store(if on { 2 } else { 1 }, Relaxed);
    on
}

/// Parses `LARP_ETW_DESC_OPT`: default ON (`1`), set `0` for A/B comparison.
fn parse_etw_desc_opt_env(val: Option<&OsStr>) -> bool {
    val.is_none_or(|v| v != "0")
}

/// Whether the ETW descriptor / `DescTierCache` / `structure_view_at` /
/// `create_placed_srv` / `heapfeed::written` hot-path optimizations are enabled
/// (`LARP_ETW_DESC_OPT`, default ON).
#[inline]
pub(crate) fn etw_desc_opt_enabled() -> bool {
    // 0: uninitialized, 1: off, 2: on.
    static ENABLED: AtomicU8 = AtomicU8::new(0);
    match ENABLED.load(Relaxed) {
        1 => false,
        2 => true,
        _ => etw_desc_opt_init(&ENABLED),
    }
}

#[cold]
#[inline(never)]
fn etw_desc_opt_init(state: &AtomicU8) -> bool {
    let on = parse_etw_desc_opt_env(std::env::var_os("LARP_ETW_DESC_OPT").as_deref());
    state.store(if on { 2 } else { 1 }, Relaxed);
    on
}

/// What describes a table bound by address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Described {
    /// Nothing: not the table of the thread's last fill, not a persistent
    /// table.
    #[default]
    None,
    /// The table of a fill, with the layout the fill was given (title data,
    /// `rage_desc_table_layout`).
    Transient(u64),
    /// Persistent table `i` of the title's array.
    Persistent(u32),
}

/// An entry's class in a layout: its run of words (shader resource views,
/// unordered access views, constant buffer views), in the order the title
/// lays them out. An entry of [`entries`] is its index in the table with
/// the class at [`CLASS_SHIFT`].
pub(crate) const SRV: u32 = 0;
pub(crate) const UAV: u32 = 1;
pub(crate) const CBV: u32 = 2;
pub(crate) const CLASS_SHIFT: u32 = 16;
/// The entry's index in the table.
pub(crate) const INDEX: u32 = 0xFFFF;

/// 2-way set-associative TLS cache geometry for decoded `rage_desc_table_layout`
/// entries (512 sets x 2 ways = 1024 entries when `LARP_DESC_LOW01_OPT=1`;
/// way 0 only = 512 direct-mapped entries when disabled).
const LAYOUT_CACHE_BITS: usize = 9;
const LAYOUT_CACHE_SETS: usize = 1 << LAYOUT_CACHE_BITS;
const LAYOUT_CACHE_WAYS: usize = 2;
/// Inline entry capacity stored directly inside [`CachedLayout`] to eliminate
/// heap allocation and secondary pointer chases on typical shader tables.
const LAYOUT_CACHE_INLINE_CAP: usize = 24;

struct CachedLayout {
    layout: u64,
    header: u64,
    first_word: u32,
    count: u32,
    len: u16,
    non_cbv_len: u16,
    persistent: bool,
    inline: [u32; LAYOUT_CACHE_INLINE_CAP],
    overflow: Vec<u32>,
}

impl Default for CachedLayout {
    fn default() -> Self {
        Self {
            layout: 0,
            header: 0,
            first_word: 0,
            count: 0,
            len: 0,
            non_cbv_len: 0,
            persistent: false,
            inline: [0u32; LAYOUT_CACHE_INLINE_CAP],
            overflow: Vec::new(),
        }
    }
}

impl CachedLayout {
    #[inline]
    fn entries_slice(&self) -> &[u32] {
        if self.overflow.is_empty() {
            &self.inline[..self.len as usize]
        } else {
            &self.overflow
        }
    }
}

#[derive(Default)]
struct CacheSet {
    mru: u8,
    ways: [CachedLayout; LAYOUT_CACHE_WAYS],
}

#[inline]
fn layout_slot(layout: u64, persistent: bool) -> usize {
    let key = layout.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (u64::from(persistent) << 56);
    ((key >> (64 - LAYOUT_CACHE_BITS)) as usize) & (LAYOUT_CACHE_SETS - 1)
}

thread_local! {
    /// The thread's last fill no bind has taken: the table's address and
    /// its layout (0: none).
    static NOTE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    /// Lock-free per-thread 2-way set-associative cache of decoded layout entries.
    static LAYOUT_CACHE: RefCell<Vec<CacheSet>> = const { RefCell::new(Vec::new()) };
    #[cfg(test)]
    static LAYOUT_CACHE_HITS: Cell<u64> = const { Cell::new(0) };
}

#[cold]
#[inline(never)]
fn note_odd_layout(layout: u64) {
    add(N::OddLayouts, 1);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            layout = format_args!("{layout:#x}"),
            "descriptor tables: a transient table's layout has bytes +10 or +12 set, which its fill does not read \
             (said once; counted)"
        )
    });
}

#[cold]
#[inline(never)]
fn note_oob_entry(layout: u64, k: u32, count: u32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            layout = format_args!("{layout:#x}"),
            k,
            count,
            "descriptor tables: a layout names an entry past the table's size; left out (said once)"
        )
    });
}

/// The title has filled the table at `table` (its CPU address, which is the
/// address its bind passes: the layer's heaps have one address for the CPU
/// and the GPU) whole, as `layout` lays it out. Called by the front end's
/// detour of each fill function after the function returned, on the thread
/// that filled; a fill with no bind after it (a table of no slots on a
/// compute flush) leaves a note the next fill replaces.
///
/// The transient fill reads the shader resource views' words by the count
/// at +11 and the unordered access views' by +13; the persistent tables'
/// writer adds +10 and +12 to those runs. A transient layout with either
/// set would be read in the wrong words by the title's own fill: counted,
/// and the first said.
pub fn filled(table: u64, layout: u64) {
    add(N::Fills, 1);
    if layout != 0 {
        let odd = if p3_opt_enabled() {
            // SAFETY: the layout the title's fill has just read, title data (+8..+16 is valid).
            (unsafe { ((layout + 10) as *const u32).read_unaligned() } & 0x00FF_00FF) != 0
        } else {
            // SAFETY: the layout the title's fill has just read, title data.
            let [a, b] = unsafe { [((layout + 10) as *const u8).read(), ((layout + 12) as *const u8).read()] };
            (a | b) != 0
        };
        if odd {
            note_odd_layout(layout);
        }
    }
    NOTE.set((table, layout));
}

/// The layout of the calling thread's last fill, if it filled the table at
/// `table`, which the thread binds now: the note is taken. A table with a
/// note is a table just filled, whatever was bound at its address before.
#[inline]
pub(crate) fn noted(table: u64) -> Option<u64> {
    let (at, layout) = NOTE.get();
    (at == table && layout != 0).then(|| {
        NOTE.set((0, 0));
        layout
    })
}

/// What describes `table`, bound with no fill of the calling thread's
/// before it: the persistent table at that address, else nothing.
#[inline]
pub(crate) fn unfilled(table: u64) -> Described {
    persistent().and_then(|p| p.at(table)).map_or(Described::None, Described::Persistent)
}

/// Decodes `runs` from `layout + 24` into `slot` (using inline storage when
/// `p3_opt && total <= LAYOUT_CACHE_INLINE_CAP` to avoid heap allocation).
///
/// # Safety
/// `layout + 24` must be readable for `total` `u32` words.
#[cold]
#[inline(never)]
unsafe fn decode_into_slot(
    slot: &mut CachedLayout,
    layout: u64,
    persistent: bool,
    header: u64,
    first_word: u32,
    count: u32,
    runs: [(u32, u32); 3],
    total: usize,
    use_inline: bool,
) {
    let mut written = 0usize;
    let mut non_cbv_written = 0usize;
    let mut src = (layout + 24) as *const u32;
    if use_inline && total <= LAYOUT_CACHE_INLINE_CAP {
        slot.overflow.clear();
        let dst = slot.inline.as_mut_ptr();
        for (class_bits, n) in runs {
            let is_non_cbv = class_bits != (CBV << CLASS_SHIFT);
            for _ in 0..n {
                // SAFETY: caller guarantees `total` words at `layout + 24`.
                let word = unsafe { src.read_unaligned() };
                // SAFETY: advancing within the layout's `total` words.
                src = unsafe { src.add(1) };
                let k = (word >> 16) & 0x3FF;
                if k >= count {
                    note_oob_entry(layout, k, count);
                    continue;
                }
                // SAFETY: `written < total <= LAYOUT_CACHE_INLINE_CAP`.
                unsafe { dst.add(written).write(k | class_bits) };
                written += 1;
                non_cbv_written += usize::from(is_non_cbv);
            }
        }
        slot.len = written as u16;
    } else {
        slot.overflow.clear();
        slot.overflow.reserve(total);
        // SAFETY: `slot.overflow.reserve(total)` guarantees room for at least `total` elements.
        let dst = slot.overflow.as_mut_ptr();
        for (class_bits, n) in runs {
            let is_non_cbv = class_bits != (CBV << CLASS_SHIFT);
            for _ in 0..n {
                // SAFETY: caller guarantees `total` words at `layout + 24`.
                let word = unsafe { src.read_unaligned() };
                // SAFETY: advancing within the layout's `total` words.
                src = unsafe { src.add(1) };
                let k = (word >> 16) & 0x3FF;
                if k >= count {
                    note_oob_entry(layout, k, count);
                    continue;
                }
                // SAFETY: `written < total <= slot.overflow.capacity()`.
                unsafe { dst.add(written).write(k | class_bits) };
                written += 1;
                non_cbv_written += usize::from(is_non_cbv);
            }
        }
        // SAFETY: `written` elements have been initialized.
        unsafe { slot.overflow.set_len(written) };
        slot.len = 0;
    }
    slot.non_cbv_len = non_cbv_written as u16;
    slot.layout = layout;
    slot.persistent = persistent;
    slot.header = header;
    slot.first_word = first_word;
    slot.count = count;
}

#[cold]
#[inline(never)]
fn init_layout_cache(cache: &mut Vec<CacheSet>) {
    cache.resize_with(LAYOUT_CACHE_SETS, CacheSet::default);
}

#[cold]
#[inline(never)]
unsafe fn entries_miss(
    layout: u64,
    persistent: bool,
    header: u64,
    set_idx: usize,
    p3_opt: bool,
    two_way: bool,
    out: &mut Vec<u32>,
) -> Option<(u32, usize)> {
    let count = (header & 0xFFFF) as u32;
    let b10 = ((header >> 16) & 0xFF) as u32;
    let b11 = ((header >> 24) & 0xFF) as u32;
    let b12 = ((header >> 32) & 0xFF) as u32;
    let b13 = ((header >> 40) & 0xFF) as u32;
    let b15 = ((header >> 56) & 0xFF) as u32;
    // The runs as the title's code that fills such a table reads them.
    let runs = if persistent {
        [(SRV << CLASS_SHIFT, b10 + b11), (UAV << CLASS_SHIFT, b12 + b13), (CBV << CLASS_SHIFT, b15)]
    } else {
        [(SRV << CLASS_SHIFT, b11), (UAV << CLASS_SHIFT, b13), (CBV << CLASS_SHIFT, b15)]
    };
    let total = (runs[0].1 + runs[1].1 + runs[2].1) as usize;
    if total == 0 {
        return Some((count, 0));
    }
    // SAFETY: `total > 0`, so at least one entry word exists at `layout + 24`.
    // Validating `(header, first_word)` alongside `(layout, persistent)` keeps
    // the TLS cache sound even if a layout address were ever reused.
    let first_word = unsafe { ((layout + 24) as *const u32).read_unaligned() };
    let non_cbv_len = LAYOUT_CACHE.with_borrow_mut(|cache| {
        if cache.is_empty() {
            init_layout_cache(cache);
        }
        let set = &mut cache[set_idx];
        let mru = if two_way { (set.mru & 1) as usize } else { 0 };
        if !p3_opt {
            let matches = |slot: &CachedLayout| {
                slot.layout == layout
                    && slot.persistent == persistent
                    && slot.header == header
                    && slot.first_word == first_word
            };
            if matches(&set.ways[mru]) {
                #[cfg(test)]
                LAYOUT_CACHE_HITS.with(|h| h.set(h.get() + 1));
                out.extend_from_slice(set.ways[mru].entries_slice());
                return usize::from(set.ways[mru].non_cbv_len);
            }
            if two_way {
                let other = mru ^ 1;
                if matches(&set.ways[other]) {
                    #[cfg(test)]
                    LAYOUT_CACHE_HITS.with(|h| h.set(h.get() + 1));
                    set.mru = other as u8;
                    out.extend_from_slice(set.ways[other].entries_slice());
                    return usize::from(set.ways[other].non_cbv_len);
                }
            }
        }
        // Evict LRU way (or way 0 when `LARP_DESC_LOW01_OPT=0`), overwriting
        // `mru` in-place if the same layout mutated to avoid evicting a healthy neighbor.
        let target_way = if !two_way {
            0
        } else if set.ways[mru].layout == layout && set.ways[mru].persistent == persistent {
            mru
        } else {
            mru ^ 1
        };
        let slot = &mut set.ways[target_way];
        // SAFETY: `total > 0` words exist at `layout + 24`.
        unsafe {
            decode_into_slot(
                slot,
                layout,
                persistent,
                header,
                first_word,
                count,
                runs,
                total,
                p3_opt,
            );
        }
        out.extend_from_slice(slot.entries_slice());
        let non_cbv = usize::from(slot.non_cbv_len);
        set.mru = target_way as u8;
        non_cbv
    });
    Some((count, non_cbv_len))
}

/// The size in slots of the table `described` describes, together with the
/// count of leading non-CBV (`SRV` + `UAV`) entries appended into `out`.
/// Because layouts always emit runs in `[SRV, UAV, CBV]` order, the appended
/// entries partition cleanly into `[0..non_cbv_len]` (non-CBV) and
/// `[non_cbv_len..]` (CBV).
pub(crate) fn entries_split(described: Described, out: &mut Vec<u32>) -> Option<(u32, usize)> {
    let (layout, persistent) = match described {
        Described::None => return None,
        Described::Transient(layout) => (layout, false),
        Described::Persistent(i) => (*persistent()?.layouts.get(i as usize)?, true),
    };
    if layout == 0 {
        return None;
    }
    // SAFETY: a layout the title's fill or table object names, title data
    // that lives as long as the program or the object using it. Bytes +8..+16
    // hold the u16 slot count at +8 and run-count bytes at +10, +11, +12,
    // +13, +15.
    let header = unsafe { ((layout + 8) as *const u64).read_unaligned() };
    let p3_opt = p3_opt_enabled();
    let two_way = true;
    let set_idx = layout_slot(layout, persistent);

    if p3_opt {
        let mut hit: Option<(u32, usize)> = None;
        LAYOUT_CACHE.with_borrow_mut(|cache| {
            if cache.is_empty() {
                init_layout_cache(cache);
            }
            let set = &mut cache[set_idx];
            let mru = if two_way { (set.mru & 1) as usize } else { 0 };
            let header_matches = |w: &CachedLayout| {
                w.layout == layout && w.persistent == persistent && w.header == header
            };
            // Because cached slots are only populated when `total > 0`, a header
            // match guarantees `layout + 24` is readable without unpacking `b10..b15`.
            if header_matches(&set.ways[mru]) {
                // SAFETY: `total > 0` is implied by matching `(layout, persistent, header)`.
                let first_word = unsafe { ((layout + 24) as *const u32).read_unaligned() };
                if set.ways[mru].first_word == first_word {
                    #[cfg(test)]
                    LAYOUT_CACHE_HITS.with(|h| h.set(h.get() + 1));
                    out.extend_from_slice(set.ways[mru].entries_slice());
                    hit = Some((set.ways[mru].count, usize::from(set.ways[mru].non_cbv_len)));
                    return;
                }
            } else if two_way {
                let other = mru ^ 1;
                if header_matches(&set.ways[other]) {
                    // SAFETY: `total > 0` is implied by matching `(layout, persistent, header)`.
                    let first_word = unsafe { ((layout + 24) as *const u32).read_unaligned() };
                    if set.ways[other].first_word == first_word {
                        #[cfg(test)]
                        LAYOUT_CACHE_HITS.with(|h| h.set(h.get() + 1));
                        set.mru = other as u8;
                        out.extend_from_slice(set.ways[other].entries_slice());
                        hit = Some((set.ways[other].count, usize::from(set.ways[other].non_cbv_len)));
                        return;
                    }
                }
            }
        });
        if let Some(res) = hit {
            return Some(res);
        }
    }

    // SAFETY: `layout` is a valid title `rage_desc_table_layout` pointer whose
    // header was just read above.
    unsafe { entries_miss(layout, persistent, header, set_idx, p3_opt, two_way, out) }
}

/// The size in slots of the table `described` describes, with its entries
/// put into `out` (each its index in the table, its class at
/// [`CLASS_SHIFT`]), read from its layout now. None for no description or
/// no layout. An entry at or past the table's size is left out (said once).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn entries(described: Described, out: &mut Vec<u32>) -> Option<u32> {
    entries_split(described, out).map(|(count, _)| count)
}

/// The front end's place of the title's array of persistent table objects
/// ([`persistent_tables`]): the array's address, its count, the address of
/// the byte that says they are made, and in an object the offsets of the
/// layout pointer and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

/// Where the title keeps its persistent tables: `count` pointers from
/// `array` to table objects, each with its layout pointer at `layout_at`
/// (the low two bits the table's root index) and its table's address at
/// `table_at`; an object is null for a block that has no layout. The title
/// makes them all in one call at its init and then sets the byte at `made`:
/// the array is read once that byte is set. Called by the front end before
/// the title runs.
pub fn persistent_tables(array: usize, count: usize, made: usize, layout_at: usize, table_at: usize) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

/// One persistent table.
struct Table {
    start: u64,
    end: u64,
    index: u32,
}

/// The persistent tables, by address, and by its index in the title's
/// array each one's layout (0: no table there) and count of writes.
struct Persistent {
    tables: Vec<Table>,
    by_start: HashMap<u64, u32, BuildHasherDefault<crate::descriptor::stage::KeyHasher>>,
    /// Compact power-of-2 open-addressed lookup table `(start, index)` with
    /// `0` as empty sentinel (`start == 0` is never inserted).
    by_start_flat: Box<[(u64, u32)]>,
    flat_shift: u32,
    layouts: Box<[u64]>,
    writes: Box<[AtomicU64]>,
    /// The first table's start and the last one's end.
    low: u64,
    high: u64,
}

impl Persistent {
    fn build_flat(tables: &[Table]) -> (Box<[(u64, u32)]>, u32) {
        let cap = tables.len().saturating_mul(2).next_power_of_two().max(16);
        let shift = 64 - cap.trailing_zeros();
        let mask = cap - 1;
        let mut flat = vec![(0u64, 0u32); cap].into_boxed_slice();
        for t in tables {
            if t.start == 0 {
                continue;
            }
            let mut idx = (t.start.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> shift) as usize;
            while flat[idx].0 != 0 && flat[idx].0 != t.start {
                idx = (idx + 1) & mask;
            }
            flat[idx] = (t.start, t.index);
        }
        (flat, shift)
    }

    #[inline]
    fn at_flat(&self, table: u64) -> Option<u32> {
        if table == 0 {
            return None;
        }
        let mask = self.by_start_flat.len() - 1;
        let mut idx = (table.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> self.flat_shift) as usize;
        loop {
            // SAFETY: `idx <= mask == self.by_start_flat.len() - 1`.
            let (k, v) = unsafe { *self.by_start_flat.get_unchecked(idx) };
            if k == table {
                return Some(v);
            }
            if k == 0 {
                return None;
            }
            idx = (idx + 1) & mask;
        }
    }

    /// The index of the table that begins at `table`.
    #[inline]
    fn at(&self, table: u64) -> Option<u32> {
        if table < self.low || table >= self.high {
            return None;
        }
        if p3_opt_enabled() {
            return self.at_flat(table);
        }
        self.by_start.get(&table).copied()
    }
}

static PERSISTENT: OnceLock<Persistent> = OnceLock::new();

/// The persistent tables, read from the title's array once the title has
/// made its objects; none before (or without the front end's place of it).
#[inline]
fn persistent() -> Option<&'static Persistent> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    persistent_init()
}

#[cold]
#[inline(never)]
fn persistent_init() -> Option<&'static Persistent> {
    let [array, count, made, layout_at, table_at] = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    // SAFETY: a byte of the title's image, which the front end placed.
    if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
        return None;
    }
    let mut tables = Vec::with_capacity(count);
    let mut layouts = vec![0u64; count].into_boxed_slice();
    for i in 0..count {
        // SAFETY: the title's array of `count` pointers, in its image.
        let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
        if object == 0 {
            continue;
        }
        // SAFETY: a table object the title made, which lives until its
        // shutdown.
        let (layout, start) = unsafe {
            (((object + layout_at) as *const u64).read() & !3, ((object + table_at) as *const u64).read())
        };
        if layout == 0 || start == 0 {
            continue;
        }
        // SAFETY: the object's layout, title data.
        let slots = u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
        layouts[i] = layout;
        tables.push(Table { start, end: start + 32 * slots, index: i as u32 });
    }
    tables.sort_by_key(|t| t.start);
    let mut by_start = HashMap::with_capacity_and_hasher(tables.len(), BuildHasherDefault::default());
    for t in &tables {
        by_start.insert(t.start, t.index);
    }
    let (by_start_flat, flat_shift) = Persistent::build_flat(&tables);
    let (low, high) = (tables.first().map_or(0, |t| t.start), tables.iter().map(|t| t.end).max().unwrap_or(0));
    let writes = (0..count).map(|_| AtomicU64::new(0)).collect();
    let p = PERSISTENT.get_or_init(|| Persistent {
        tables,
        by_start,
        by_start_flat,
        flat_shift,
        layouts,
        writes,
        low,
        high,
    });
    tracing::debug!(
        tables = p.tables.len(),
        "descriptor tables: the persistent ones read from the title's table objects, {:#x} to {:#x}",
        p.low,
        p.high
    );
    Some(p)
}

/// The count of writes into persistent table `i` so far.
#[inline]
pub(crate) fn writes(i: u32) -> u64 {
    PERSISTENT.get().and_then(|p| p.writes.get(i as usize)).map_or(0, |w| w.load(Relaxed))
}

/// Whether `[dst, dst + len)` may overlap any persistent descriptor table that
/// recording threads could concurrently read via `descriptor::read_record`.
#[inline]
#[allow(dead_code)]
pub(crate) fn maybe_persistent(dst: u64, len: u64) -> bool {
    if let Some(p) = PERSISTENT.get() {
        let end = dst.saturating_add(len);
        end > p.low && dst < p.high
    } else {
        OBJECTS[0].load(Relaxed) != 0
    }
}

/// The device wrote the view descriptors `[dst, dst + len)` (bytes): each
/// persistent table it meets has its count of writes moved.
#[inline]
pub(crate) fn written(dst: u64, len: u64) {
    let Some(p) = PERSISTENT.get() else {
        return;
    };
    let end = dst.saturating_add(len);
    if end <= p.low || dst >= p.high {
        return;
    }
    written_slow(p, dst, end);
}

#[cold]
#[inline(never)]
fn written_slow(p: &Persistent, dst: u64, end: u64) {
    // Tables are disjoint: from the last that begins at or before `dst`.
    let from = p.tables.partition_point(|t| t.start <= dst).saturating_sub(1);
    for t in p.tables[from..].iter().take_while(|t| t.start < end) {
        if t.end > dst {
            p.writes[t.index as usize].fetch_add(1, Relaxed);
        }
    }
}

/// What is counted of tables' lists, since the start.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    /// Fills noted ([`filled`]).
    Fills,
    /// Lists built, of transient and of persistent tables, and the entries
    /// in them.
    BuiltTransient,
    BuiltPersistent,
    Entries,
    /// Of those entries, the ones named by their bytes' place in the heap
    /// view (`crate::draw`'s `bytes_word`); and the views made of such
    /// bytes at a bind, for a stage whose program takes the entry's word as
    /// a slot alone, and those of them for a program that takes every entry
    /// of the table so (a replacement shader, a table reached at a place
    /// the code computes).
    Bytes,
    ByteViews,
    ByteViewsEvery,
    /// Binds that found their table's list standing with nothing owed by
    /// the entries their stage reads, and of them those with no entry of
    /// the list owed (no entry read).
    Found,
    Skipped,
    /// Binds that made entries their stage reads readable, and those
    /// entries.
    Worked,
    WorkedEntries,
    /// Standing lists whose entries were taken again (a record's staged
    /// slot may have moved), whose entries' work became owed again (the
    /// host list's bits of buffer views or of texture views emptied), and
    /// whose entries of buffer objects' copies' work did (a write lock on
    /// an object opened).
    Retaken,
    Emptied,
    Opened,
    /// Lists copied forward into the scratch chunk a bind reads.
    Copied,
    /// Transient lists built from the list of the fill before at their
    /// root slot (`crate::draw`'s `State::stand`): those lists, the entries
    /// they carried from it, and the lists that kept its place (no word
    /// changed).
    Carries,
    Carried,
    CarriesInPlace,
    /// Diagnostics builds' check: carried entries
    /// whose word was found again as a build finds it, and those found
    /// another.
    #[cfg(feature = "diagnostics")]
    CarryCompared,
    #[cfg(feature = "diagnostics")]
    CarryDifferent,
    /// Of the carried words a build finds another for, not counted
    /// different: a slot of a set of views of per-frame memory that ended
    /// (the list's word shows the same view until the list ends).
    #[cfg(feature = "diagnostics")]
    CarrySetEnded,
    /// Root arguments at a bind (`crate::draw`'s `Sent`): tables, views and
    /// blocks of constants sent to the host list, and those not sent as the
    /// list had them.
    RootTables,
    RootTablesSame,
    RootViews,
    RootViewsSame,
    RootConstants,
    RootConstantsSame,
    /// Draws and dispatches dropped for a table nothing described.
    Dropped,
    /// Fills whose layout has +10 or +12 set.
    OddLayouts,
    /// R-301 Tier 1 direct table memo hits (full table reused, zero `list_entry` & zero `put`).
    Tier1Hits,
    /// R-301 Tier 2 non-CBV template splitter hits (SRV/UAV prefix stamped, only CBV suffix resolved).
    Tier2Hits,
    /// Total non-CBV entries skipped across Tier 2 template hits.
    Tier2EntriesSkipped,
    /// R-301 Tier 2.5 per-entry record cache hits (skipped `bytes_word_of` & `list_entry`).
    Tier25EntryHits,
    /// R-301 Tier 3 fallback builds (full build, populating Tier 1/2/2.5 when carryable).
    Tier3Builds,
}

const COUNTS: usize = N::Tier3Builds as usize + 1;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// A thread's counts not yet in [`TOTAL`], and how many were added since
/// they last went there.
struct Local {
    counts: [Cell<u64>; COUNTS],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; COUNTS], adds: Cell::new(0) } };
}

/// A thread's counts go to the total after this many additions.
const TOGETHER: u32 = 4096;

/// Counts `by` of `n`. The recording threads count at every bind of every
/// table, so each counts for itself and adds to the total [`TOGETHER`] at a
/// time (a report is short of what its threads still hold: under that many
/// additions each); and only where a report is printed (a diagnostics
/// build, or with the card's time). What is rare and says a premise is
/// wrong is counted at once, always.
#[inline]
pub(crate) fn add(n: N, by: u64) {
    if matches!(n, N::Dropped | N::OddLayouts) {
        TOTAL[n as usize].fetch_add(by, Relaxed);
        return;
    }
    if !(cfg!(feature = "diagnostics") || crate::cardzones::times()) {
        return;
    }
    add_local_slow(n, by);
}

#[cold]
#[inline(never)]
fn add_local_slow(n: N, by: u64) {
    LOCAL.with(|l| {
        let c = &l.counts[n as usize];
        c.set(c.get() + by);
        l.adds.set(l.adds.get() + 1);
        if l.adds.get() == TOGETHER {
            l.adds.set(0);
            for (total, mine) in TOTAL.iter().zip(&l.counts) {
                match mine.replace(0) {
                    0 => {}
                    v => {
                        total.fetch_add(v, Relaxed);
                    }
                }
            }
        }
    });
}

/// The counts since the last call with `seen`, per frame.
fn since(seen: &Mutex<[u64; COUNTS]>, frames: f64) -> [f64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n as f64 / frames
    })
}

/// The counts as a report's text.
fn text(v: &[f64; COUNTS]) -> String {
    let at = |n: N| v[n as usize];
    format!(
        "{:.0} fills noted; lists built {:.0} of transient tables, {:.0} of persistent ones ({:.0} entries, {:.0} of \
         them views named by their bytes' place in the heap view; {:.1} views made of such bytes for a stage whose program \
         takes the entry as a slot alone, {:.1} of them for a program that takes every entry of the table so); binds of a standing list: {:.0} with nothing owed by the entries their stage reads ({:.0} of them with no entry of the \
         list owed: none read), {:.0} that made {:.0} entries readable; {:.0} standing lists taken again (a staged slot \
         may have moved), {:.0} with their entries' work owed again (bits emptied), {:.0} with their buffer objects' \
         entries' work owed again (a write lock on an object opened); {:.1} lists copied forward into a bind's scratch \
         chunk; {:.1} draws or dispatches dropped for a table nothing described; {:.1} fills whose layout has +10 or +12 \
         set; {:.0} transient lists built from the list of the fill before at their root slot, {:.0} entries carried \
         from it, {:.0} of those lists in its place (no word changed); R-301 tiers: {:.0} T1 memo hits, {:.0} T2 \
         non-CBV template hits ({:.0} non-CBV entries skipped), {:.0} T2.5 entry hits, {:.0} T3 fallback builds; root \
         arguments at a bind, sent and not sent as the host list had them: tables {:.0} and {:.0}, views {:.0} and \
         {:.0}, blocks of constants {:.0} and {:.0}{}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::ByteViews),
        at(N::ByteViewsEvery),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::WorkedEntries),
        at(N::Retaken),
        at(N::Emptied),
        at(N::Opened),
        at(N::Copied),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::Carries),
        at(N::Carried),
        at(N::CarriesInPlace),
        at(N::Tier1Hits),
        at(N::Tier2Hits),
        at(N::Tier2EntriesSkipped),
        at(N::Tier25EntryHits),
        at(N::Tier3Builds),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        carry_check_text(v),
    )
}

/// The check's counts, for [`text`].
fn carry_check_text(_v: &[f64; COUNTS]) -> String {
    #[cfg(feature = "diagnostics")]
    return format!(
        "; check: {:.0} carried words compared with the word a build finds, {:.3} different, {:.3} more a slot of \
         an ended set of views of per-frame memory",
        _v[N::CarryCompared as usize],
        _v[N::CarryDifferent as usize],
        _v[N::CarrySetEnded as usize],
    );
    #[cfg(not(feature = "diagnostics"))]
    String::new()
}

/// The diagnostics report's line (`crate::descriptor::host::drawstat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::debug!("  descriptor tables from the title's fills per frame: {}", text(&since(&SEEN, frames)));
}

/// Behind the report of the card's time (`LARP_CARD_TIMES`): the counts
/// since the last report, `frames` being the frames of that time.
pub(crate) fn report(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::info!(
        "descriptor tables from the title's fills (LARP_CARD_TIMES), per frame over {frames:.0} frames: {}",
        text(&since(&SEEN, frames))
    );
}

// ---------------------------------------------------------------------------
// R-301: 3-Tier Direct Table Memoization & Non-CBV Template Splitter
// ---------------------------------------------------------------------------

/// Entry shape mask: table slot index (`INDEX`) plus descriptor class (`SRV`/`UAV`/`CBV`).
pub(crate) const TIER_SHAPE_MASK: u32 = INDEX | (3 << CLASS_SHIFT);

/// 4-way set-associative geometry for Tier 1 (Direct Table Memo) and Tier 2
/// (Non-CBV Template Splitter): 256 sets x 4 ways = 1024 hot entries per tier
/// per recording thread, eliminating 2-way conflict misses on large command lists.
const TIER_SETS_DEFAULT: usize = 256;
const TIER_SETS_BIG: usize = 1024;

/// Whether expanded R-301 Tier 1/2 cache (`1024` sets x 4 ways = 4,096
/// entries/thread vs `256` sets = 1,024) is enabled (`LARP_TABLEFILL_BIG_CACHE=1`,
/// default ON; `=0` opt-out).
#[inline]
fn tablefill_big_cache_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_TABLEFILL_BIG_CACHE").ok().as_deref().map(str::trim),
            Some("0" | "false" | "FALSE" | "off" | "OFF" | "no" | "NO")
        )
    })
}

#[inline]
fn tier_sets() -> usize {
    if tablefill_big_cache_enabled() { TIER_SETS_BIG } else { TIER_SETS_DEFAULT }
}
const TIER_WAYS: usize = 4;

/// 2-way set-associative geometry for Tier 2.5 (Per-Entry Record Cache):
/// 512 sets x 2 ways = 1024 flat inline slots (~72 KiB, L2-resident, zero heap
/// allocations) keyed by `(entry_kind, raw [u64; 4])`.
const ENTRY_CACHE_SETS: usize = 512;
const ENTRY_CACHE_WAYS: usize = 2;

/// R-421 cross-list structural template cache geometry:
/// 512 sets x 4 ways = 2048 templates surviving across `list_id`, `state_ptr`,
/// `part`, `built_epoch`, and `live` transitions.
const GLOBAL_TIER2_SETS: usize = 512;

/// R-421 cross-list staged-entry cache geometry:
/// 1024 sets x 2 ways = 2048 flat inline staged-slot entries (zero heap allocs).
const GLOBAL_ENTRY_SETS: usize = 1024;

/// Number of simultaneously warm cross-list global contexts (`GlobalTierCtx`).
const GLOBAL_CTX_SLOTS: usize = 4;

/// Number of simultaneously warm recording contexts (`TierCtx`) retained in
/// `DescTierCache` so interleaving multiple command lists / `State`s on the
/// same recording thread does not thrash cached Tier 1/2/2.5 entries.
const TIER_CTX_SLOTS: usize = 8;

/// Upper bounds on cached table size so abnormally large tables fall through
/// cleanly to Tier 3 without bloating per-thread cache memory.
pub(crate) const TIER_MAX_ENTRIES: usize = 128;
pub(crate) const TIER_MAX_WORDS: usize = 512;

/// Recording-context epoch key for O(1) invalidation of all Tier 1, Tier 2,
/// and Tier 2.5 entries whenever the active `State`, host list, replay part,
/// live serial, view heap, staged-slot move counter, `built_epoch`, or staging
/// mode changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TierCtx {
    pub state_ptr: usize,
    pub part: u64,
    pub list_id: u64,
    pub live: u64,
    pub heap_key: usize,
    pub moved: u64,
    pub built_epoch: u64,
    pub staged_here: bool,
}

/// R-421 cross-list context key for structural non-CBV templates and staged
/// per-entry records. Survives across `list_id`, `state_ptr`, `part`,
/// `built_epoch`, and `live` transitions; invalidated only when `heap_key`,
/// `stage::moved()`, `staged_here`, or `title_null` changes.
///
/// Soundness contract: ONLY pure `Own::None` entries (out-of-heap `title_null`
/// for `raw == None`, or `stage::numbered` staged slots re-verified via
/// `stage::quick` whenever `live` changes) may reside in global tiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GlobalTierCtx {
    pub heap_key: usize,
    pub moved: u64,
    pub staged_here: bool,
    pub title_null: u32,
}

/// Snapshot of host-list invalidation counts (`buffers`, `textures`, `objects`)
/// captured when a Tier 1 table, Tier 2 non-CBV template, or Tier 2.5 entry
/// was built.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TierCounts {
    pub buffers: u64,
    pub textures: u64,
    pub objects: u64,
}

/// Fast 64-bit hash seed for a table's `(layout, count, entry_count)`.
#[inline]
pub(crate) fn tier_hash_seed(layout: u64, count: u32, entry_count: usize) -> u64 {
    let mut h = layout.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = (h ^ u64::from(count)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    (h ^ (entry_count as u64)).wrapping_mul(0x94D0_49BB_1331_11EB)
}

/// Continues a prefix hash (`0..non_cbv_len`) into the full-table hash domain
/// by domain-separating `total_entries`, avoiding hashing the non-CBV prefix
/// twice in `State::stand`.
#[inline]
pub(crate) fn tier_hash_continue(h_prefix: u64, total_entries: usize) -> u64 {
    (h_prefix ^ ((total_entries as u64).wrapping_mul(0x517C_C1B7_2722_0A95))).wrapping_mul(0x94D0_49BB_1331_11EB)
}

/// Mixes one entry's shape (`k | class`) and raw 32-byte record payload into `h`.
/// Distinguishes `None` (out of heap) from `Some([0; 4])` via a domain tag.
#[inline]
pub(crate) fn tier_hash_mix(mut h: u64, shape: u32, rec: Option<[u64; 4]>) -> u64 {
    h = (h ^ u64::from(shape)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    match rec {
        None => (h ^ 0xA5A5_5A5A_1234_5678).wrapping_mul(0x94D0_49BB_1331_11EB),
        Some([w0, w1, w2, w3]) => {
            h = (h ^ w0).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h = (h ^ w1).wrapping_mul(0x94D0_49BB_1331_11EB);
            h = (h ^ w2).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            (h ^ w3).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        }
    }
}

/// Fast 64-bit hash for a single descriptor entry's `(kind_bits, raw [u64; 4])`.
#[inline]
pub(crate) fn tier_entry_hash(kind_bits: u8, raw: [u64; 4]) -> u64 {
    let [w0, w1, w2, w3] = raw;
    let mut h = (u64::from(kind_bits) ^ 0x243F_6A88_85A3_08D3).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = (h ^ w0).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ w1).wrapping_mul(0x94D0_49BB_1331_11EB);
    h = (h ^ w2).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h ^ w3).wrapping_mul(0xBF58_476D_1CE4_E5B9)
}

/// Tier 2.5 (Per-Entry Record Cache) resolved entry payload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CachedEntry {
    pub word: u32,
    pub counts: TierCounts,
    pub own_bits: u8,
    pub lasts_bits: u8,
    pub owed: bool,
    pub texture: bool,
    pub is_bytes: bool,
}

#[derive(Clone, Copy, Default)]
struct EntryCacheSlot {
    generation: u64,
    hash: u64,
    raw: [u64; 4],
    counts: TierCounts,
    word: u32,
    /// Packed metadata:
    /// - bits 0..2: `kind_bits` (`SRV=0`, `UAV=1`, `CBV=2`)
    /// - bits 2..4: `own_bits` (`Own::None=0`, `View=1`, `Refused=2`, `Place=3`)
    /// - bits 4..6: `lasts_bits` (`Counts=0`, `Opening=1`, `List=2`)
    /// - bit 6: `owed`
    /// - bit 7: `texture`
    /// - bit 8: `is_bytes`
    flags: u16,
}

impl EntryCacheSlot {
    #[inline]
    fn pack_flags(kind_bits: u8, e: &CachedEntry) -> u16 {
        u16::from(kind_bits & 3)
            | (u16::from(e.own_bits & 3) << 2)
            | (u16::from(e.lasts_bits & 3) << 4)
            | (u16::from(e.owed) << 6)
            | (u16::from(e.texture) << 7)
            | (u16::from(e.is_bytes) << 8)
    }

    #[inline]
    fn kind_bits(&self) -> u8 {
        (self.flags & 3) as u8
    }

    #[inline]
    fn to_cached(&self) -> CachedEntry {
        CachedEntry {
            word: self.word,
            counts: self.counts,
            own_bits: ((self.flags >> 2) & 3) as u8,
            lasts_bits: ((self.flags >> 4) & 3) as u8,
            owed: (self.flags & (1 << 6)) != 0,
            texture: (self.flags & (1 << 7)) != 0,
            is_bytes: (self.flags & (1 << 8)) != 0,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct EntryCacheSet {
    mru: u8,
    ways: [EntryCacheSlot; ENTRY_CACHE_WAYS],
}

/// Tier 1 (Direct Table Memo): full transient table whose entries are all
/// carryable, including its already-placed scratch `(chunk, offset)`.
#[derive(Default)]
pub(crate) struct Tier1Entry {
    generation: u64,
    hash: u64,
    layout: u64,
    count: u32,
    pub counts: TierCounts,
    pub entries: Vec<u32>,
    pub words: Vec<u32>,
    pub at: Vec<u16>,
    pub records: Vec<Option<[u64; 4]>>,
    pub bytes: Vec<u16>,
    pub bytes_bits: Vec<u64>,
    pub chunk: usize,
    pub offset: u64,
    pub has_constants_cbv: bool,
    pub owed_any: bool,
}

#[derive(Default)]
struct Tier1Set {
    /// Parallel tag arrays packed into one 64-byte cache line so 4-way misses
    /// never touch the ~200-byte `Tier1Entry` payloads.
    hashes: [u64; TIER_WAYS],
    gens: [u64; TIER_WAYS],
    /// Next victim cursor for 4-way replacement (round-robin / clock).
    next_victim: u8,
    ways: [Tier1Entry; TIER_WAYS],
}

/// Tier 2 (Non-CBV Template Splitter): compact cached SRV/UAV prefix
/// (`0..non_cbv_len`) of a transient table whose non-CBV entries are all
/// carryable. Stores only the `non_cbv_len` populated words (`non_cbv_words`)
/// instead of dense `count`-sized `words`/`at`/`bytes_bits` arrays, cutting
/// memory footprint and insert work dramatically while guaranteeing zero stale
/// CBV handles when materialized into `Built`.
#[derive(Default)]
pub(crate) struct Tier2Entry {
    generation: u64,
    hash: u64,
    layout: u64,
    count: u32,
    pub non_cbv_len: usize,
    pub counts: TierCounts,
    pub entries: Vec<u32>,
    pub non_cbv_words: Vec<u32>,
    pub records: Vec<Option<[u64; 4]>>,
    pub bytes: Vec<u16>,
}

#[derive(Default)]
struct Tier2Set {
    hashes: [u64; TIER_WAYS],
    gens: [u64; TIER_WAYS],
    next_victim: u8,
    ways: [Tier2Entry; TIER_WAYS],
}

/// R-421 cross-list structural non-CBV template entry.
/// Contains ONLY `Own::None` staged slots (`stage::numbered`) and out-of-heap
/// `title_null` slots (zero `is_bytes`, zero `Own::Place`/`View`/`Refused`).
/// Stores compact `non_cbv_words` (`0..non_cbv_len`) instead of dense
/// `count`-sized `words`/`at` arrays.
/// Whenever `validated_live != current_live`, every entry in `staged_slots` is
/// re-verified via `stage::quick` before reuse; readiness (`OWED`) is always
/// evaluated against the active `HostList`'s `Seen` bitsets.
#[derive(Default)]
pub(crate) struct GlobalTier2Entry {
    pub(crate) generation: u64,
    hash: u64,
    layout: u64,
    count: u32,
    pub non_cbv_len: usize,
    pub validated_live: u64,
    pub entries: Vec<u32>,
    pub non_cbv_words: Vec<u32>,
    pub records: Vec<Option<[u64; 4]>>,
    /// Compact list of `(entry_idx, word, is_texture)` for all `raw.is_some()`
    /// staged slots in `0..non_cbv_len`.
    pub staged_slots: Vec<(u16, u32, bool)>,
}

#[derive(Default)]
struct GlobalTier2Set {
    hashes: [u64; TIER_WAYS],
    gens: [u64; TIER_WAYS],
    next_victim: u8,
    ways: [GlobalTier2Entry; TIER_WAYS],
}

/// Resolved hit from the R-421 cross-list staged entry cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlobalEntryHit {
    pub word: u32,
    pub texture: bool,
    pub need_named_set: bool,
}

/// Combined Tier 2.5 lookup outcome (local same-list or global cross-list).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryHit {
    Local(CachedEntry),
    Global(GlobalEntryHit),
}

#[derive(Clone, Copy, Default)]
struct GlobalEntrySlot {
    generation: u64,
    hash: u64,
    raw: [u64; 4],
    validated_live: u64,
    word: u32,
    /// bits 0..2: `kind_bits`, bit 2: `texture`.
    flags: u8,
}

impl GlobalEntrySlot {
    #[inline]
    fn pack_flags(kind_bits: u8, texture: bool) -> u8 {
        (kind_bits & 3) | (u8::from(texture) << 2)
    }

    #[inline]
    fn kind_bits(&self) -> u8 {
        self.flags & 3
    }

    #[inline]
    fn texture(&self) -> bool {
        (self.flags & (1 << 2)) != 0
    }
}

#[derive(Clone, Copy, Default)]
struct GlobalEntrySet {
    mru: u8,
    ways: [GlobalEntrySlot; ENTRY_CACHE_WAYS],
}

/// Per-thread 3-tier descriptor table cache (Tier 1 Direct Table Memo, Tier 2
/// Non-CBV Template Splitter, R-421 Cross-List Structural Templates & Staged
/// Entry Cache, and Tier 2.5 Per-Entry Record Cache, with Tier 3 falling back
/// to full dynamic build).
pub(crate) struct DescTierCache {
    active_ctx: TierCtx,
    active_gen: u64,
    next_gen: u64,
    ctxs: [TierCtx; TIER_CTX_SLOTS],
    ctx_gens: [u64; TIER_CTX_SLOTS],
    ctx_cursor: usize,
    tier1: Vec<Tier1Set>,
    tier2: Vec<Tier2Set>,
    entry_cache: Vec<EntryCacheSet>,
    global_active_ctx: GlobalTierCtx,
    global_active_gen: u64,
    global_next_gen: u64,
    global_ctxs: [GlobalTierCtx; GLOBAL_CTX_SLOTS],
    global_ctx_gens: [u64; GLOBAL_CTX_SLOTS],
    global_ctx_cursor: usize,
    global_tier2: Vec<GlobalTier2Set>,
    global_entry_cache: Vec<GlobalEntrySet>,
}

impl Default for DescTierCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DescTierCache {
    pub(crate) fn new() -> Self {
        Self {
            active_ctx: TierCtx::default(),
            active_gen: 0,
            next_gen: 1,
            ctxs: [TierCtx::default(); TIER_CTX_SLOTS],
            ctx_gens: [0; TIER_CTX_SLOTS],
            ctx_cursor: 0,
            tier1: Vec::new(),
            tier2: Vec::new(),
            entry_cache: Vec::new(),
            global_active_ctx: GlobalTierCtx::default(),
            global_active_gen: 0,
            global_next_gen: 1,
            global_ctxs: [GlobalTierCtx::default(); GLOBAL_CTX_SLOTS],
            global_ctx_gens: [0; GLOBAL_CTX_SLOTS],
            global_ctx_cursor: 0,
            global_tier2: Vec::new(),
            global_entry_cache: Vec::new(),
        }
    }

    #[inline]
    fn set_index(hash: u64) -> usize {
        ((hash ^ (hash >> 32)) as usize) & (tier_sets() - 1)
    }

    #[inline]
    fn entry_set_index(hash: u64) -> usize {
        ((hash ^ (hash >> 32)) as usize) & (ENTRY_CACHE_SETS - 1)
    }

    #[inline]
    fn global_tier2_set_index(hash: u64) -> usize {
        ((hash ^ (hash >> 32)) as usize) & (GLOBAL_TIER2_SETS - 1)
    }

    #[inline]
    fn global_entry_set_index(hash: u64) -> usize {
        ((hash ^ (hash >> 32)) as usize) & (GLOBAL_ENTRY_SETS - 1)
    }

    #[cold]
    #[inline(never)]
    fn reset_generations(&mut self) {
        for set in &mut self.tier1 {
            set.gens = [0; TIER_WAYS];
            for w in &mut set.ways {
                w.generation = 0;
            }
        }
        for set in &mut self.tier2 {
            set.gens = [0; TIER_WAYS];
            for w in &mut set.ways {
                w.generation = 0;
            }
        }
        for set in &mut self.entry_cache {
            for w in &mut set.ways {
                w.generation = 0;
            }
        }
        self.ctx_gens = [0; TIER_CTX_SLOTS];
        self.ctx_cursor = 0;
        self.next_gen = 1;
        self.active_gen = 0;
    }

    /// Synchronizes the cache to `ctx`. If `ctx` is one of the last
    /// [`TIER_CTX_SLOTS`] active contexts on this thread, switches to its
    /// existing generation with zero invalidation; otherwise allocates a fresh
    /// monotonic generation so stale entries can never match.
    #[inline]
    pub(crate) fn sync_ctx(&mut self, ctx: TierCtx) {
        if self.active_gen != 0 && self.active_ctx == ctx {
            return;
        }
        self.sync_ctx_slow(ctx);
    }

    #[cold]
    #[inline(never)]
    fn sync_ctx_slow(&mut self, ctx: TierCtx) {
        for i in 0..TIER_CTX_SLOTS {
            if self.ctx_gens[i] != 0 && self.ctxs[i] == ctx {
                self.active_ctx = ctx;
                self.active_gen = self.ctx_gens[i];
                return;
            }
        }
        let epoch = self.next_gen;
        let next = epoch.wrapping_add(1);
        if next == 0 {
            self.reset_generations();
            let fresh = 1u64;
            self.ctxs[0] = ctx;
            self.ctx_gens[0] = fresh;
            self.ctx_cursor = 1 % TIER_CTX_SLOTS;
            self.active_ctx = ctx;
            self.active_gen = fresh;
            self.next_gen = 2;
            return;
        }
        self.next_gen = next;
        let slot = self.ctx_cursor;
        self.ctxs[slot] = ctx;
        self.ctx_gens[slot] = epoch;
        self.ctx_cursor = (slot + 1) % TIER_CTX_SLOTS;
        self.active_ctx = ctx;
        self.active_gen = epoch;
    }

    #[cold]
    #[inline(never)]
    fn init_tier1(&mut self) {
        self.tier1.resize_with(tier_sets(), Tier1Set::default);
    }

    #[cold]
    #[inline(never)]
    fn init_tier2(&mut self) {
        self.tier2.resize_with(tier_sets(), Tier2Set::default);
    }

    #[cold]
    #[inline(never)]
    fn init_entry_cache(&mut self) {
        self.entry_cache.resize_with(ENTRY_CACHE_SETS, EntryCacheSet::default);
    }

    #[cold]
    #[inline(never)]
    fn reset_global_generations(&mut self) {
        for set in &mut self.global_tier2 {
            set.gens = [0; TIER_WAYS];
            for w in &mut set.ways {
                w.generation = 0;
            }
        }
        for set in &mut self.global_entry_cache {
            for w in &mut set.ways {
                w.generation = 0;
            }
        }
        self.global_ctx_gens = [0; GLOBAL_CTX_SLOTS];
        self.global_ctx_cursor = 0;
        self.global_next_gen = 1;
        self.global_active_gen = 0;
    }

    /// Synchronizes the R-421 cross-list global caches to `ctx`
    /// (`heap_key`, `moved`, `staged_here`). Survives across `list_id`,
    /// `state_ptr`, `part`, `built_epoch`, and `live` transitions!
    #[inline]
    pub(crate) fn sync_global_ctx(&mut self, ctx: GlobalTierCtx) {
        if self.global_active_gen != 0 && self.global_active_ctx == ctx {
            return;
        }
        self.sync_global_ctx_slow(ctx);
    }

    #[cold]
    #[inline(never)]
    fn sync_global_ctx_slow(&mut self, ctx: GlobalTierCtx) {
        for i in 0..GLOBAL_CTX_SLOTS {
            if self.global_ctx_gens[i] != 0 && self.global_ctxs[i] == ctx {
                self.global_active_ctx = ctx;
                self.global_active_gen = self.global_ctx_gens[i];
                return;
            }
        }
        let epoch = self.global_next_gen;
        let next = epoch.wrapping_add(1);
        if next == 0 {
            self.reset_global_generations();
            let fresh = 1u64;
            self.global_ctxs[0] = ctx;
            self.global_ctx_gens[0] = fresh;
            self.global_ctx_cursor = 1 % GLOBAL_CTX_SLOTS;
            self.global_active_ctx = ctx;
            self.global_active_gen = fresh;
            self.global_next_gen = 2;
            return;
        }
        self.global_next_gen = next;
        let slot = self.global_ctx_cursor;
        self.global_ctxs[slot] = ctx;
        self.global_ctx_gens[slot] = epoch;
        self.global_ctx_cursor = (slot + 1) % GLOBAL_CTX_SLOTS;
        self.global_active_ctx = ctx;
        self.global_active_gen = epoch;
    }

    #[cold]
    #[inline(never)]
    fn init_global_tier2(&mut self) {
        self.global_tier2.resize_with(GLOBAL_TIER2_SETS, GlobalTier2Set::default);
    }

    #[cold]
    #[inline(never)]
    fn init_global_entry_cache(&mut self) {
        self.global_entry_cache.resize_with(GLOBAL_ENTRY_SETS, GlobalEntrySet::default);
    }

    /// Looks up a full transient table in Tier 1 (Direct Table Memo).
    /// Verifies exact `(layout, count, entry shapes, raw 32-byte records)` so
    /// hash collisions can never return a mismatched table.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn lookup_tier1(
        &mut self,
        ctx: TierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        entries: &[u32],
        records: &[Option<[u64; 4]>],
    ) -> Option<&Tier1Entry> {
        self.sync_ctx(ctx);
        self.lookup_tier1_synced(hash, layout, count, entries, records)
    }

    /// Same as [`lookup_tier1`] assuming [`sync_ctx`] was already called.
    pub(crate) fn lookup_tier1_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        entries: &[u32],
        records: &[Option<[u64; 4]>],
    ) -> Option<&Tier1Entry> {
        if self.tier1.is_empty() || entries.len() != records.len() {
            return None;
        }
        let epoch = self.active_gen;
        let set = &self.tier1[Self::set_index(hash)];
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                if w.layout == layout
                    && w.count == count
                    && w.entries.len() == entries.len()
                    && w.records.as_slice() == records
                    && w.entries
                        .iter()
                        .zip(entries)
                        .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                {
                    return Some(w);
                }
            }
        }
        None
    }

    /// Inserts a fully carryable transient table into Tier 1, reusing existing
    /// `Vec` capacities in the evicted way to avoid heap churn.
    #[cfg_attr(not(test), allow(dead_code))]
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_tier1(
        &mut self,
        ctx: TierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        counts: TierCounts,
        entries: &[u32],
        words: &[u32],
        at: &[u16],
        records: &[Option<[u64; 4]>],
        bytes: &[u16],
        bytes_bits: &[u64],
        chunk: usize,
        offset: u64,
        has_constants_cbv: bool,
        owed_any: bool,
    ) {
        self.sync_ctx(ctx);
        self.insert_tier1_synced(
            hash,
            layout,
            count,
            counts,
            entries,
            words,
            at,
            records,
            bytes,
            bytes_bits,
            chunk,
            offset,
            has_constants_cbv,
            owed_any,
        );
    }

    /// Same as [`insert_tier1`] assuming [`sync_ctx`] was already called.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_tier1_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        counts: TierCounts,
        entries: &[u32],
        words: &[u32],
        at: &[u16],
        records: &[Option<[u64; 4]>],
        bytes: &[u16],
        bytes_bits: &[u64],
        chunk: usize,
        offset: u64,
        has_constants_cbv: bool,
        owed_any: bool,
    ) {
        if entries.is_empty()
            || entries.len() > TIER_MAX_ENTRIES
            || words.len() > TIER_MAX_WORDS
            || entries.len() != records.len()
        {
            return;
        }
        if self.tier1.is_empty() {
            self.init_tier1();
        }
        let epoch = self.active_gen;
        let set = &mut self.tier1[Self::set_index(hash)];
        // Deduplicate: find an existing live way with matching shape & records.
        // Only take the zero-copy metadata-only path when `entries` (including
        // `OWED`, `LASTS_SHIFT`, `Own` bits) and `words` also match identically;
        // otherwise overwrite that same way in place so stale `OWED=0` or words
        // are never left paired with updated `counts`.
        let mut matched = None;
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                if w.layout == layout
                    && w.count == count
                    && w.entries.len() == entries.len()
                    && w.records.as_slice() == records
                    && w.entries
                        .iter()
                        .zip(entries)
                        .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                {
                    matched = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = matched {
            let slot = &mut set.ways[i];
            if slot.entries.as_slice() == entries
                && slot.words.as_slice() == words
                && slot.bytes.as_slice() == bytes
            {
                slot.counts = counts;
                slot.chunk = chunk;
                slot.offset = offset;
                slot.has_constants_cbv = has_constants_cbv;
                slot.owed_any = owed_any;
                return;
            }
        }
        let target = if let Some(i) = matched {
            i
        } else if let Some(i) = set.gens.iter().position(|&g| g != epoch) {
            i
        } else if let Some(i) = (0..TIER_WAYS).find(|&i| set.hashes[i] == hash && set.ways[i].layout == layout) {
            i
        } else {
            let v = (set.next_victim as usize) & (TIER_WAYS - 1);
            set.next_victim = ((v + 1) & (TIER_WAYS - 1)) as u8;
            v
        };
        set.gens[target] = epoch;
        set.hashes[target] = hash;
        let slot = &mut set.ways[target];
        slot.generation = epoch;
        slot.hash = hash;
        slot.layout = layout;
        slot.count = count;
        slot.counts = counts;
        slot.entries.clear();
        slot.entries.extend_from_slice(entries);
        slot.words.clear();
        slot.words.extend_from_slice(words);
        slot.at.clear();
        slot.at.extend_from_slice(at);
        slot.records.clear();
        slot.records.extend_from_slice(records);
        slot.bytes.clear();
        slot.bytes.extend_from_slice(bytes);
        slot.bytes_bits.clear();
        slot.bytes_bits.extend_from_slice(bytes_bits);
        slot.chunk = chunk;
        slot.offset = offset;
        slot.has_constants_cbv = has_constants_cbv;
        slot.owed_any = owed_any;
    }

    /// Looks up a non-CBV (`SRV` + `UAV`) prefix template in Tier 2.
    /// Verifies exact `(layout, count, non_cbv_len, prefix shapes, prefix raw records)`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn lookup_tier2(
        &mut self,
        ctx: TierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        non_cbv_entries: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
    ) -> Option<&Tier2Entry> {
        self.sync_ctx(ctx);
        self.lookup_tier2_synced(hash, layout, count, non_cbv_entries, non_cbv_records)
    }

    /// Same as [`lookup_tier2`] assuming [`sync_ctx`] was already called.
    pub(crate) fn lookup_tier2_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        non_cbv_entries: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
    ) -> Option<&Tier2Entry> {
        if self.tier2.is_empty()
            || non_cbv_entries.is_empty()
            || non_cbv_entries.len() != non_cbv_records.len()
        {
            return None;
        }
        let epoch = self.active_gen;
        let set = &self.tier2[Self::set_index(hash)];
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                if w.layout == layout
                    && w.count == count
                    && w.non_cbv_len == non_cbv_entries.len()
                    && w.records.as_slice() == non_cbv_records
                    && w.entries
                        .iter()
                        .zip(non_cbv_entries)
                        .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                {
                    return Some(w);
                }
            }
        }
        None
    }

    /// Inserts a carryable non-CBV (`SRV` + `UAV`) prefix template into Tier 2.
    /// Stores only the `non_cbv_len` populated words (`non_cbv_words`),
    /// guaranteeing zero stale CBV handles and avoiding dense `count`-sized
    /// `words`/`at`/`bytes_bits` fills.
    #[cfg_attr(not(test), allow(dead_code))]
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_tier2(
        &mut self,
        ctx: TierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        counts: TierCounts,
        title_null: u32,
        non_cbv_entries: &[u32],
        full_words: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
        non_cbv_bytes: &[u16],
    ) {
        self.sync_ctx(ctx);
        self.insert_tier2_synced(
            hash,
            layout,
            count,
            counts,
            title_null,
            non_cbv_entries,
            full_words,
            non_cbv_records,
            non_cbv_bytes,
        );
    }

    /// Same as [`insert_tier2`] assuming [`sync_ctx`] was already called.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_tier2_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        counts: TierCounts,
        title_null: u32,
        non_cbv_entries: &[u32],
        full_words: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
        non_cbv_bytes: &[u16],
    ) {
        let non_cbv_len = non_cbv_entries.len();
        let words_len = (count.max(1)) as usize;
        if non_cbv_len == 0
            || non_cbv_len > TIER_MAX_ENTRIES
            || words_len > TIER_MAX_WORDS
            || full_words.len() < words_len
            || non_cbv_len != non_cbv_records.len()
        {
            return;
        }
        if self.tier2.is_empty() {
            self.init_tier2();
        }
        let epoch = self.active_gen;
        let set = &mut self.tier2[Self::set_index(hash)];
        // Deduplicate: find an existing live way with matching shape & records.
        // Only take the zero-copy metadata-only path when `non_cbv_entries`
        // (including `OWED`, `LASTS_SHIFT`, `Own` bits) and all non-CBV `words`
        // also match identically; otherwise overwrite that same way in place so
        // stale `OWED=0` or words are never left paired with updated `counts`.
        let dedup_fast = tier2_dedup_fast_opt_enabled();
        let mut matched = None;
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                let hit = if dedup_fast {
                    w.layout == layout
                        && w.count == count
                        && w.non_cbv_len == non_cbv_len
                        && w.entries
                            .iter()
                            .zip(non_cbv_entries)
                            .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                        && w.records.as_slice() == non_cbv_records
                } else {
                    w.layout == layout
                        && w.count == count
                        && w.non_cbv_len == non_cbv_len
                        && w.records.as_slice() == non_cbv_records
                        && w.entries
                            .iter()
                            .zip(non_cbv_entries)
                            .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                };
                if hit {
                    matched = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = matched {
            let slot = &mut set.ways[i];
            let words_match = slot.non_cbv_words.len() == non_cbv_len
                && non_cbv_entries.iter().enumerate().all(|(idx, &e)| {
                    let k = (e & INDEX) as usize;
                    let expected = if k < words_len { full_words[k] } else { title_null };
                    slot.non_cbv_words[idx] == expected
                });
            if slot.entries.as_slice() == non_cbv_entries
                && words_match
                && slot.bytes.as_slice() == non_cbv_bytes
            {
                slot.counts = counts;
                return;
            }
        }
        let target = if let Some(i) = matched {
            i
        } else if let Some(i) = set.gens.iter().position(|&g| g != epoch) {
            i
        } else if let Some(i) = (0..TIER_WAYS).find(|&i| set.hashes[i] == hash && set.ways[i].layout == layout) {
            i
        } else {
            let v = (set.next_victim as usize) & (TIER_WAYS - 1);
            set.next_victim = ((v + 1) & (TIER_WAYS - 1)) as u8;
            v
        };
        set.gens[target] = epoch;
        set.hashes[target] = hash;
        let slot = &mut set.ways[target];
        slot.generation = epoch;
        slot.hash = hash;
        slot.layout = layout;
        slot.count = count;
        slot.non_cbv_len = non_cbv_len;
        slot.counts = counts;
        slot.entries.clear();
        slot.entries.extend_from_slice(non_cbv_entries);
        slot.non_cbv_words.clear();
        if dedup_fast {
            slot.non_cbv_words.extend(non_cbv_entries.iter().map(|&e| {
                let k = (e & INDEX) as usize;
                if k < words_len { full_words[k] } else { title_null }
            }));
        } else {
            slot.non_cbv_words.reserve(non_cbv_len);
            for &e in non_cbv_entries {
                let k = (e & INDEX) as usize;
                slot.non_cbv_words.push(if k < words_len { full_words[k] } else { title_null });
            }
        }
        slot.records.clear();
        slot.records.extend_from_slice(non_cbv_records);
        slot.bytes.clear();
        slot.bytes.extend_from_slice(non_cbv_bytes);
    }

    /// Looks up a single resolved entry in Tier 2.5 (Per-Entry Record Cache)
    /// using a precomputed `hash = tier_entry_hash(kind_bits, raw)`.
    #[inline]
    pub(crate) fn lookup_entry_hashed(&mut self, hash: u64, kind_bits: u8, raw: [u64; 4]) -> Option<CachedEntry> {
        let set = self.entry_cache.get_mut(Self::entry_set_index(hash))?;
        let epoch = self.active_gen;
        let mru = (set.mru & 1) as usize;
        let w0 = &set.ways[mru];
        if w0.generation == epoch && w0.hash == hash && w0.kind_bits() == kind_bits && w0.raw == raw {
            return Some(w0.to_cached());
        }
        let other = mru ^ 1;
        let w1 = &set.ways[other];
        if w1.generation == epoch && w1.hash == hash && w1.kind_bits() == kind_bits && w1.raw == raw {
            set.mru = other as u8;
            return Some(w1.to_cached());
        }
        None
    }

    /// Looks up a single resolved entry in Tier 2.5 (Per-Entry Record Cache),
    /// assuming [`sync_ctx`] was already called.
    #[inline]
    pub(crate) fn lookup_entry_synced(&mut self, kind_bits: u8, raw: [u64; 4]) -> Option<CachedEntry> {
        if self.entry_cache.is_empty() {
            return None;
        }
        self.lookup_entry_hashed(tier_entry_hash(kind_bits, raw), kind_bits, raw)
    }

    /// Looks up a single resolved entry in Tier 2.5 (Per-Entry Record Cache).
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn lookup_entry(&mut self, ctx: TierCtx, kind_bits: u8, raw: [u64; 4]) -> Option<CachedEntry> {
        self.sync_ctx(ctx);
        self.lookup_entry_synced(kind_bits, raw)
    }

    /// Inserts a single carryable entry into Tier 2.5 (Per-Entry Record Cache)
    /// using a precomputed `hash = tier_entry_hash(kind_bits, raw)`.
    #[inline]
    pub(crate) fn insert_entry_hashed(&mut self, hash: u64, kind_bits: u8, raw: [u64; 4], entry: CachedEntry) {
        if self.entry_cache.is_empty() {
            self.init_entry_cache();
        }
        let epoch = self.active_gen;
        let set = &mut self.entry_cache[Self::entry_set_index(hash)];
        let mru = (set.mru & 1) as usize;
        let target = if set.ways[mru].generation != epoch {
            mru
        } else if set.ways[mru ^ 1].generation != epoch {
            mru ^ 1
        } else if set.ways[mru].hash == hash && set.ways[mru].kind_bits() == kind_bits && set.ways[mru].raw == raw {
            mru
        } else {
            mru ^ 1
        };
        set.ways[target] = EntryCacheSlot {
            generation: epoch,
            hash,
            raw,
            counts: entry.counts,
            word: entry.word,
            flags: EntryCacheSlot::pack_flags(kind_bits, &entry),
        };
        set.mru = target as u8;
    }

    /// batched Tier 2.5 + optional global Tier 2.5 insertion with
    /// one-time init/slice hoist and in-place metadata refresh on MRU hit
    /// (skipping redundant 32-byte `raw` rewrite).
    pub(crate) fn insert_entries_batch(
        &mut self,
        entries: &[(u8, [u64; 4], CachedEntry)],
        r421_opt: bool,
        own_none_bits: u8,
        live: u64,
    ) {
        if entries.is_empty() {
            return;
        }
        if self.entry_cache.is_empty() {
            self.init_entry_cache();
        }
        let epoch = self.active_gen;
        let cache = &mut self.entry_cache[..ENTRY_CACHE_SETS];
        for &(kind_bits, raw, entry) in entries {
            let eh = tier_entry_hash(kind_bits, raw);
            let set = &mut cache[Self::entry_set_index(eh)];
            let mru = (set.mru & 1) as usize;
            let flags = EntryCacheSlot::pack_flags(kind_bits, &entry);
            let w_mru = &mut set.ways[mru];
            if w_mru.generation == epoch && w_mru.hash == eh && w_mru.kind_bits() == kind_bits && w_mru.raw == raw {
                w_mru.counts = entry.counts;
                w_mru.word = entry.word;
                w_mru.flags = flags;
            } else {
                let target = if w_mru.generation != epoch {
                    mru
                } else {
                    mru ^ 1
                };
                set.ways[target] = EntryCacheSlot {
                    generation: epoch,
                    hash: eh,
                    raw,
                    counts: entry.counts,
                    word: entry.word,
                    flags,
                };
                set.mru = target as u8;
            }
        }
        if r421_opt {
            for &(kind_bits, raw, entry) in entries {
                if entry.own_bits == own_none_bits
                    && !entry.is_bytes
                    && crate::descriptor::stage::numbered(entry.word).is_some()
                {
                    let eh = tier_entry_hash(kind_bits, raw);
                    self.insert_global_entry_hashed(eh, kind_bits, raw, entry.word, entry.texture, live);
                }
            }
        }
    }

    /// Inserts a single carryable entry into Tier 2.5 (Per-Entry Record Cache),
    /// assuming [`sync_ctx`] was already called.
    #[inline]
    pub(crate) fn insert_entry_synced(&mut self, kind_bits: u8, raw: [u64; 4], entry: CachedEntry) {
        self.insert_entry_hashed(tier_entry_hash(kind_bits, raw), kind_bits, raw, entry);
    }

    /// Inserts a single carryable entry into Tier 2.5 (Per-Entry Record Cache).
    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn insert_entry(&mut self, ctx: TierCtx, kind_bits: u8, raw: [u64; 4], entry: CachedEntry) {
        self.sync_ctx(ctx);
        self.insert_entry_synced(kind_bits, raw, entry);
    }

    /// Looks up an R-421 cross-list structural non-CBV template in `global_tier2`,
    /// assuming [`sync_global_ctx`] was already called. Returns both `&mut GlobalTier2Entry`
    /// and its parallel tag generation slot `&mut u64` so eviction clears both.
    pub(crate) fn lookup_global_tier2_synced_with_gen(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        non_cbv_entries: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
    ) -> Option<(&mut GlobalTier2Entry, &mut u64)> {
        if self.global_tier2.is_empty()
            || non_cbv_entries.is_empty()
            || non_cbv_entries.len() != non_cbv_records.len()
        {
            return None;
        }
        let epoch = self.global_active_gen;
        let set = &mut self.global_tier2[Self::global_tier2_set_index(hash)];
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                if w.layout == layout
                    && w.count == count
                    && w.non_cbv_len == non_cbv_entries.len()
                    && w.records.as_slice() == non_cbv_records
                    && w.entries
                        .iter()
                        .zip(non_cbv_entries)
                        .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                {
                    return Some((&mut set.ways[i], &mut set.gens[i]));
                }
            }
        }
        None
    }

    /// Looks up an R-421 cross-list structural non-CBV template in `global_tier2`,
    /// assuming [`sync_global_ctx`] was already called.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn lookup_global_tier2_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        non_cbv_entries: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
    ) -> Option<&mut GlobalTier2Entry> {
        self.lookup_global_tier2_synced_with_gen(hash, layout, count, non_cbv_entries, non_cbv_records)
            .map(|(w, _)| w)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn lookup_global_tier2(
        &mut self,
        ctx: GlobalTierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        non_cbv_entries: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
    ) -> Option<&mut GlobalTier2Entry> {
        self.sync_global_ctx(ctx);
        self.lookup_global_tier2_synced(hash, layout, count, non_cbv_entries, non_cbv_records)
    }

    /// Inserts a pure `Own::None` cross-list structural non-CBV template into
    /// `global_tier2`. Deduplicates if an identical live template already exists.
    #[cfg_attr(not(test), allow(dead_code))]
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_global_tier2(
        &mut self,
        ctx: GlobalTierCtx,
        hash: u64,
        layout: u64,
        count: u32,
        validated_live: u64,
        title_null: u32,
        non_cbv_entries: &[u32],
        full_words: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
        staged_slots: &[(u16, u32, bool)],
    ) {
        self.sync_global_ctx(ctx);
        self.insert_global_tier2_synced(
            hash,
            layout,
            count,
            validated_live,
            title_null,
            non_cbv_entries,
            full_words,
            non_cbv_records,
            staged_slots,
        );
    }

    /// Same as [`insert_global_tier2`] assuming [`sync_global_ctx`] was already called.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_global_tier2_synced(
        &mut self,
        hash: u64,
        layout: u64,
        count: u32,
        validated_live: u64,
        title_null: u32,
        non_cbv_entries: &[u32],
        full_words: &[u32],
        non_cbv_records: &[Option<[u64; 4]>],
        staged_slots: &[(u16, u32, bool)],
    ) {
        let non_cbv_len = non_cbv_entries.len();
        let words_len = (count.max(1)) as usize;
        if non_cbv_len == 0
            || non_cbv_len > TIER_MAX_ENTRIES
            || words_len > TIER_MAX_WORDS
            || full_words.len() < words_len
            || non_cbv_len != non_cbv_records.len()
        {
            return;
        }
        if self.global_tier2.is_empty() {
            self.init_global_tier2();
        }
        let epoch = self.global_active_gen;
        let set = &mut self.global_tier2[Self::global_tier2_set_index(hash)];
        // Deduplicate: find an existing live way with matching shape & records.
        // Only stamp `validated_live` in place when `staged_slots`, `entries`,
        // and non-CBV `words` all match identically; otherwise overwrite that
        // same way in place so a newer `validated_live` is never stamped onto
        // stale `staged_slots` from another state/live.
        let dedup_fast = tier2_dedup_fast_opt_enabled();
        let mut matched = None;
        for i in 0..TIER_WAYS {
            if set.gens[i] == epoch && set.hashes[i] == hash {
                let w = &set.ways[i];
                let hit = if dedup_fast {
                    w.layout == layout
                        && w.count == count
                        && w.non_cbv_len == non_cbv_len
                        && w.entries
                            .iter()
                            .zip(non_cbv_entries)
                            .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                        && w.records.as_slice() == non_cbv_records
                } else {
                    w.layout == layout
                        && w.count == count
                        && w.non_cbv_len == non_cbv_len
                        && w.records.as_slice() == non_cbv_records
                        && w.entries
                            .iter()
                            .zip(non_cbv_entries)
                            .all(|(a, b)| (a ^ b) & TIER_SHAPE_MASK == 0)
                };
                if hit {
                    matched = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = matched {
            let slot = &mut set.ways[i];
            let words_match = slot.non_cbv_words.len() == non_cbv_len
                && non_cbv_entries.iter().enumerate().all(|(idx, &e)| {
                    let k = (e & INDEX) as usize;
                    let expected = if k < words_len { full_words[k] } else { title_null };
                    slot.non_cbv_words[idx] == expected
                });
            if slot.staged_slots.as_slice() == staged_slots
                && slot.entries.as_slice() == non_cbv_entries
                && words_match
            {
                slot.validated_live = validated_live;
                return;
            }
        }
        let target = if let Some(i) = matched {
            i
        } else if let Some(i) = set.gens.iter().position(|&g| g != epoch) {
            i
        } else if let Some(i) = (0..TIER_WAYS).find(|&i| set.hashes[i] == hash && set.ways[i].layout == layout) {
            i
        } else {
            let v = (set.next_victim as usize) & (TIER_WAYS - 1);
            set.next_victim = ((v + 1) & (TIER_WAYS - 1)) as u8;
            v
        };
        set.gens[target] = epoch;
        set.hashes[target] = hash;
        let slot = &mut set.ways[target];
        slot.generation = epoch;
        slot.hash = hash;
        slot.layout = layout;
        slot.count = count;
        slot.non_cbv_len = non_cbv_len;
        slot.validated_live = validated_live;
        slot.entries.clear();
        slot.entries.extend_from_slice(non_cbv_entries);
        slot.non_cbv_words.clear();
        if dedup_fast {
            slot.non_cbv_words.extend(non_cbv_entries.iter().map(|&e| {
                let k = (e & INDEX) as usize;
                if k < words_len { full_words[k] } else { title_null }
            }));
        } else {
            slot.non_cbv_words.reserve(non_cbv_len);
            for &e in non_cbv_entries {
                let k = (e & INDEX) as usize;
                slot.non_cbv_words.push(if k < words_len { full_words[k] } else { title_null });
            }
        }
        slot.records.clear();
        slot.records.extend_from_slice(non_cbv_records);
        slot.staged_slots.clear();
        slot.staged_slots.extend_from_slice(staged_slots);
    }

    /// Looks up a single pure `Own::None` staged entry in the R-421 cross-list
    /// entry cache using a precomputed `hash = tier_entry_hash(kind_bits, raw)`.
    #[inline]
    pub(crate) fn lookup_global_entry_hashed<F>(
        &mut self,
        hash: u64,
        kind_bits: u8,
        raw: [u64; 4],
        current_live: u64,
        validate: F,
    ) -> Option<GlobalEntryHit>
    where
        F: FnOnce(u32, bool) -> bool,
    {
        if self.global_entry_cache.is_empty() {
            return None;
        }
        let epoch = self.global_active_gen;
        let set = &mut self.global_entry_cache[Self::global_entry_set_index(hash)];
        let mru = (set.mru & 1) as usize;
        let hit_way = if set.ways[mru].generation == epoch
            && set.ways[mru].hash == hash
            && set.ways[mru].kind_bits() == kind_bits
            && set.ways[mru].raw == raw
        {
            Some(mru)
        } else {
            let other = mru ^ 1;
            if set.ways[other].generation == epoch
                && set.ways[other].hash == hash
                && set.ways[other].kind_bits() == kind_bits
                && set.ways[other].raw == raw
            {
                Some(other)
            } else {
                None
            }
        };
        let way = hit_way?;
        let slot = &mut set.ways[way];
        let word = slot.word;
        let texture = slot.texture();
        if slot.validated_live == current_live {
            set.mru = way as u8;
            return Some(GlobalEntryHit { word, texture, need_named_set: false });
        }
        if validate(word, texture) {
            slot.validated_live = current_live;
            set.mru = way as u8;
            Some(GlobalEntryHit { word, texture, need_named_set: true })
        } else {
            slot.generation = 0;
            None
        }
    }

    /// Looks up a single pure `Own::None` staged entry in the R-421 cross-list
    /// entry cache, assuming [`sync_global_ctx`] was already called.
    #[inline]
    pub(crate) fn lookup_global_entry_synced<F>(
        &mut self,
        kind_bits: u8,
        raw: [u64; 4],
        current_live: u64,
        validate: F,
    ) -> Option<GlobalEntryHit>
    where
        F: FnOnce(u32, bool) -> bool,
    {
        if self.global_entry_cache.is_empty() {
            return None;
        }
        self.lookup_global_entry_hashed(tier_entry_hash(kind_bits, raw), kind_bits, raw, current_live, validate)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn lookup_global_entry<F>(
        &mut self,
        ctx: GlobalTierCtx,
        kind_bits: u8,
        raw: [u64; 4],
        current_live: u64,
        validate: F,
    ) -> Option<GlobalEntryHit>
    where
        F: FnOnce(u32, bool) -> bool,
    {
        self.sync_global_ctx(ctx);
        self.lookup_global_entry_synced(kind_bits, raw, current_live, validate)
    }

    /// Inserts a pure `Own::None` staged entry into the R-421 cross-list entry
    /// cache using a precomputed `hash = tier_entry_hash(kind_bits, raw)`.
    #[inline]
    pub(crate) fn insert_global_entry_hashed(
        &mut self,
        hash: u64,
        kind_bits: u8,
        raw: [u64; 4],
        word: u32,
        texture: bool,
        validated_live: u64,
    ) {
        if self.global_entry_cache.is_empty() {
            self.init_global_entry_cache();
        }
        let epoch = self.global_active_gen;
        let set = &mut self.global_entry_cache[Self::global_entry_set_index(hash)];
        let mru = (set.mru & 1) as usize;
        let target = if set.ways[mru].generation != epoch {
            mru
        } else if set.ways[mru ^ 1].generation != epoch {
            mru ^ 1
        } else if set.ways[mru].hash == hash
            && set.ways[mru].kind_bits() == kind_bits
            && set.ways[mru].raw == raw
        {
            mru
        } else {
            mru ^ 1
        };
        set.ways[target] = GlobalEntrySlot {
            generation: epoch,
            hash,
            raw,
            validated_live,
            word,
            flags: GlobalEntrySlot::pack_flags(kind_bits, texture),
        };
        set.mru = target as u8;
    }

    /// Inserts a pure `Own::None` staged entry into the R-421 cross-list entry
    /// cache, assuming [`sync_global_ctx`] was already called.
    #[inline]
    pub(crate) fn insert_global_entry_synced(
        &mut self,
        kind_bits: u8,
        raw: [u64; 4],
        word: u32,
        texture: bool,
        validated_live: u64,
    ) {
        self.insert_global_entry_hashed(tier_entry_hash(kind_bits, raw), kind_bits, raw, word, texture, validated_live);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub(crate) fn insert_global_entry(
        &mut self,
        ctx: GlobalTierCtx,
        kind_bits: u8,
        raw: [u64; 4],
        word: u32,
        texture: bool,
        validated_live: u64,
    ) {
        self.sync_global_ctx(ctx);
        self.insert_global_entry_synced(kind_bits, raw, word, texture, validated_live);
    }
}

/// Reusable per-thread scratch vectors for prefetching raw descriptor records
/// and Tier 2.5 entry-cache hits/inserts in `State::stand` without per-draw
/// heap allocation.
#[derive(Default)]
pub(crate) struct TierScratch {
    pub raw: Vec<Option<[u64; 4]>>,
    pub rec: Vec<Option<crate::descriptor::Record>>,
    pub entry_hits: Vec<Option<EntryHit>>,
    pub new_entries: Vec<(u8, [u64; 4], CachedEntry)>,
    pub staged_slots: Vec<(u16, u32, bool)>,
}

thread_local! {
    static DESC_TIER_CACHE: RefCell<DescTierCache> = RefCell::new(DescTierCache::new());
    static TIER_SCRATCH: RefCell<TierScratch> = const {
        RefCell::new(TierScratch {
            raw: Vec::new(),
            rec: Vec::new(),
            entry_hits: Vec::new(),
            new_entries: Vec::new(),
            staged_slots: Vec::new(),
        })
    };
}

/// Runs `f` with mutable access to the calling thread's [`DescTierCache`].
#[inline]
pub(crate) fn with_tier_cache<R>(f: impl FnOnce(&mut DescTierCache) -> R) -> R {
    DESC_TIER_CACHE.with_borrow_mut(f)
}

/// runs `f` with direct mutable access to the calling thread's
/// [`TierScratch`] in place, avoiding `take_tier_scratch`/`put_tier_scratch`
/// 120-byte `Vec` moves, `ScratchGuard` drop glue, and a second TLS lookup.
#[inline]
pub(crate) fn with_tier_scratch<R>(f: impl FnOnce(&mut TierScratch) -> R) -> R {
    TIER_SCRATCH.with_borrow_mut(f)
}

/// Takes the calling thread's reusable [`TierScratch`] buffer (return with
/// [`put_tier_scratch`]).
#[inline]
pub(crate) fn take_tier_scratch() -> TierScratch {
    TIER_SCRATCH.with_borrow_mut(std::mem::take)
}

/// Returns a [`TierScratch`] buffer to the calling thread's TLS slot.
#[inline]
pub(crate) fn put_tier_scratch(mut scratch: TierScratch) {
    if !scratch.raw.is_empty() {
        scratch.raw.clear();
    }
    if !scratch.rec.is_empty() {
        scratch.rec.clear();
    }
    if !scratch.entry_hits.is_empty() {
        scratch.entry_hits.clear();
    }
    if !scratch.new_entries.is_empty() {
        scratch.new_entries.clear();
    }
    if !scratch.staged_slots.is_empty() {
        scratch.staged_slots.clear();
    }
    TIER_SCRATCH.with_borrow_mut(|slot| {
        *slot = scratch;
    });
}

