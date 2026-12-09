//! Draws on the host GPU (decision 0007, step 3). A list keeps the state
//! the title sets for its draws (pipeline, descriptor heaps, root
//! arguments, vertex and index buffers, targets); each draw then brings the
//! host list up to date: the host pipeline and our root signature, the
//! user data the translated shaders read, the host copies of the buffers
//! and descriptors they read, and the states of the textures involved.
//! State the host keeps across draws (viewports, scissors, blend factor,
//! stencil reference, topology, targets) is set on the host list as the
//! title sets it.

use std::sync::atomic::{AtomicU64, Ordering};

use larp_shader::{ResourceType, RootType, UsedResource};

use crate::askwhy::{Ask, Who};
use crate::descriptor::View;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::tablefill::Described;

/// Inline fixed-capacity array backed by `[MaybeUninit<T>; N]` on the stack,
/// spilling to a heap `Vec<T>` only if `len > N`.
enum SmallArr<T: Copy, const N: usize> {
    Inline { buf: [std::mem::MaybeUninit<T>; N], len: u8 },
    Heap(Vec<T>),
}

impl<T: Copy, const N: usize> Default for SmallArr<T, N> {
    #[inline]
    fn default() -> Self {
        Self::Inline { buf: [const { std::mem::MaybeUninit::uninit() }; N], len: 0 }
    }
}

impl<T: Copy, const N: usize> SmallArr<T, N> {
    #[inline]
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Inline { buf, len } => {
                // SAFETY: `buf[..*len]` is initialized by `push`/`resize`.
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<T>(), usize::from(*len)) }
            }
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            Self::Inline { buf, len } => {
                // SAFETY: `buf[..*len]` is initialized by `push`/`resize`.
                unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<T>(), usize::from(*len)) }
            }
            Self::Heap(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Heap(v) => v.len(),
        }
    }

    #[inline]
    fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(v) => v.clear(),
        }
    }

    #[cold]
    #[inline(never)]
    fn push_spill(&mut self, value: T) {
        let Self::Inline { buf, len } = self else {
            return;
        };
        let old = usize::from(*len);
        let mut v = Vec::with_capacity(old + 1);
        // SAFETY: `buf[..old]` is initialized; `T: Copy`.
        let slice = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<T>(), old) };
        v.extend_from_slice(slice);
        v.push(value);
        *self = Self::Heap(v);
    }

    #[inline]
    fn push(&mut self, value: T) {
        match self {
            Self::Inline { buf, len } if usize::from(*len) < N => {
                buf[usize::from(*len)].write(value);
                *len += 1;
            }
            Self::Inline { .. } => self.push_spill(value),
            Self::Heap(v) => v.push(value),
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    #[inline]
    fn resize(&mut self, new_len: usize, value: T) {
        match self {
            Self::Inline { buf, len } if new_len <= N => {
                let old = usize::from(*len);
                if new_len > old {
                    for slot in &mut buf[old..new_len] {
                        slot.write(value);
                    }
                }
                *len = new_len as u8;
            }
            Self::Inline { buf, len } => {
                let old = usize::from(*len);
                let mut v = Vec::with_capacity(new_len);
                // SAFETY: `buf[..old]` is initialized; `T: Copy`.
                let slice = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<T>(), old) };
                v.extend_from_slice(slice);
                v.resize(new_len, value);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.resize(new_len, value),
        }
    }

    #[inline]
    fn iter(&self) -> std::slice::Iter<'_, T> {
        self.as_slice().iter()
    }

    #[inline]
    fn iter_mut(&mut self) -> std::slice::IterMut<'_, T> {
        self.as_mut_slice().iter_mut()
    }

    #[cfg(feature = "diagnostics")]
    #[inline]
    fn last(&self) -> Option<&T> {
        self.as_slice().last()
    }
}


#[inline(always)]
pub(crate) const fn prepare_pipe_opt_enabled() -> bool {
    true
}

/// defer `descriptor::Record` decoding in `State::stand` until an entry
/// actually misses the carry/tier caches, avoiding `scratch.rec` allocation,
/// population, and drop on every transient table (`LARP_STAND_LAZY_RECORD_OPT`,
/// default ON / `=0` opt-out).
#[inline(always)]
const fn stand_lazy_record_opt_enabled() -> bool {
    true
}

/// hoist per-bind invariants (`root_view_cache.sync`, `stage::seq`,
/// `frame::current`, `bias_shadows`, env flag loads), skip redundant `STORES`
/// TLS stores when `t.stores == true`, and skip `made_by_slot` init when empty
/// in `draw::State::bind_with_ctx` (`LARP_BIND_SHARED_STAGE_OPT`, default ON /
/// `=0` opt-out).
#[inline(always)]
const fn bind_shared_stage_opt_enabled() -> bool {
    true
}

/// skip redundant `set_quad_mask` / `set_heaps` cache invalidations
/// when the bound quad mask or descriptor heaps are unchanged
/// (`LARP_DRAW_SKIP_REDUNDANT_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn draw_skip_redundant_opt_enabled() -> bool {
    true
}

/// keep a secondary lazy `alt` [`Built`] cache in [`SlotTable`] so
/// alternating transient table layouts on the same root slot preserve their
/// `from_before` records across swaps (`LARP_SLOT_TABLE_ALT_OPT`, default ON /
/// `=0` opt-out).
#[inline(always)]
const fn slot_table_alt_opt_enabled() -> bool {
    true
}

/// fast early-return on unchanged `State::set_table` and defer
/// `descriptor::host::memo_scope` TLS write/restore past `bind_with_ctx`
/// `dirty == 0` reuse hit (`LARP_SET_TABLE_FAST_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn set_table_fast_opt_enabled() -> bool {
    true
}


/// reuse pure-read graphics [`State::bind`] across consecutive draws
/// and apply partial root constant / root CBV/SRV updates without rescanning
/// descriptor tables (`LARP_BIND_REUSE_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn bind_reuse_opt_enabled() -> bool {
    true
}

/// borrow TLS `TierScratch` in place via `tablefill::with_tier_scratch`
/// in `draw::State::stand`, eliminating `ScratchGuard::drop` (`stand::impl$0::drop`),
/// two 120-byte `Vec` moves, 5 redundant `.clear()`s, and the second TLS lookup
/// (`LARP_STAND_SCRATCH_BORROW_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn stand_scratch_borrow_opt_enabled() -> bool {
    true
}

/// hoist `read_cache_ctx` (5 atomic loads) once per `State::stand`
/// instead of recomputing per staged entry in `list_entry` (`LARP_DRAW_HOIST_READ_CTX_OPT`,
/// default ON / `=0` opt-out).
#[inline(always)]
const fn hoist_read_ctx_opt_enabled() -> bool {
    true
}

/// Per-draw/dispatch shared atomic-epoch context hoisted across [`State::bind`],
/// [`State::stage_lists`], and [`State::input_buffers`] (`LARP_PREPARE_PIPE_OPT`).
#[derive(Default)]
struct BindSharedCtx {
    refresh_key: Option<(u64, u64)>,
    opened: Option<u64>,
}

impl BindSharedCtx {
    #[inline(always)]
    fn refresh_key(&mut self, list: &HostList) -> (u64, u64) {
        *self.refresh_key.get_or_insert_with(|| list.refresh_key())
    }

    #[inline(always)]
    fn opened(&mut self) -> u64 {
        *self.opened.get_or_insert_with(crate::bufobj::opened)
    }
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view's GPU address, and the size the engine's setter stored
    /// for it right before the bind (`crate::rootsize`; 0: none).
    View(u64, u64),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct VertexView {
    address: u64,
    size: u32,
    stride: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IndexView {
    address: u64,
    size: u32,
    format: u32,
}

/// What a depth view does with its texture ([`depth_state`]): writes it
/// or only tests it, as the legacy state of each
/// (`crate::host::HostList::uses`).
const DEPTH_WRITE: u32 = 0x10;
const DEPTH_READ: u32 = 0x20;

thread_local! {
    /// While a stage's tables are walked (`State::bind`): whether that
    /// stage's shader can store to buffers (`Translated::stores`).
    static STORES: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// The grid of pixels last read after a draw on this thread
    /// (`State::cells_after`): the host list, the target and the grid's
    /// first slot. The next draw there takes it as its "before".
    #[cfg(feature = "diagnostics")]
    static CELLS_READ: std::cell::Cell<(usize, usize, u64)> = const { std::cell::Cell::new((0, 0, 0)) };
    /// While a draw or dispatch is prepared (`State::bind`): the title
    /// textures its views move to unordered access, and those it reads
    /// through a view in another format that is a view of the texture
    /// itself (`crate::formatviews`).
    static CAST_USE: std::cell::RefCell<CastUse> = const {
        std::cell::RefCell::new(CastUse {
            written: Vec::new(),
            #[cfg(feature = "diagnostics")]
            read: Vec::new(),
            #[cfg(feature = "diagnostics")]
            both: false,
        })
    };
    static CAST_USE_DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The pixel shaders of the title's decoration bake (the title:
/// `PS_BakeDecorations_*`), by the first 16 hex digits of their hash as the
/// frame listings print it. They draw into a 256x256 corner of 2048x2048
/// targets and name no texture in a table.
pub(crate) const BAKE_PIXEL_SHADERS: [&str; 12] = [
    // PS_BakeDecorations_*
    "c0a7fe77b1862e10",
    "0d1575a396dfe513",
    "b7cfd8dda91ebb6b",
    "280967ad158cee0b",
    // PS_DecorationBlend_* (one-time character decoration passes, #335)
    "fcee612943c008e0",
    "d126bcae5d5d8d26",
    // One-time env BRDF / area light / hair phase LUT integration (e4d137db, #335):
    // dropped once, these targets stay zeroed (black skin, crushed interiors).
    "a467d848ace5810d",
    "8992ac65c3b6b5eb",
    "f9b6e2728e0628b0",
    "1b86ffadd1d70850",
    "8919e24c5ce2816a",
    "2a0d503ba0532798",
];

// A buffer range a shader names through an unordered access view is given
// to shaders as written (snapshot before the submission, compare and write
// back after) only if that shader's code can store to buffers. The title
// binds buffers its shaders only read through such views, and every range
// declared costs a snapshot and a compare of its bytes: 3.97 GB a frame in
// 31 submissions, 0.49 s of snapshots and 0.28 s of comparing.

/// What the quad sample mask does to a draw ([`State::quad_class`]).
#[derive(Clone, Copy)]
enum Quad {
    /// Every pixel of the quad as the pipeline's own sample mask has it: drawn
    /// with the pipeline.
    Whole,
    /// Bit `(x & 1) | (y & 1) << 1` set: the pixel at window position (x, y)
    /// has a sample enabled; and whether a pixel has some of its samples but
    /// not all (drawn as if all were: the variant kills whole pixels).
    Pixels(u32, bool),
}

/// Diagnostics: the quad sample mask's counts ([`quad_report`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum QuadN {
    /// Per frame: masks set, of them not all enabled, of those put back by a
    /// pipeline set before a draw used them, and of those a draw used (of
    /// several set before one draw, the last).
    Set,
    SetOther,
    ResetUnused,
    UsedSets,
    /// Per frame: draws with a mask other than their pipeline's, by the
    /// pixels of the quad it enables (none: drawn for what their first stage
    /// stores), then 1 to 4.
    Pixels0,
    Pixels1,
    Pixels2,
    Pixels3,
    Pixels4,
    /// Per frame: of those, drawn with the variant, drawn whole, and with a
    /// pixel of only some of its samples; draws not recorded (no pixel).
    Variant,
    Whole,
    Partial,
    Skipped,
    /// Since the start: pixel programs' variants translated, of programs the
    /// console depth-tests before they run, of those storing through views;
    /// variant pipelines made, of them given a pixel stage.
    Translated,
    TranslatedFirst,
    TranslatedFirstStores,
    Made,
    MadeStage,
}

#[cfg(feature = "diagnostics")]
static QUAD: [AtomicU64; 18] = [const { AtomicU64::new(0) }; 18];

#[cfg(feature = "diagnostics")]
fn quad_count(n: impl Into<usize>, by: u64) {
    QUAD[n.into()].fetch_add(by, Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
impl From<QuadN> for usize {
    fn from(n: QuadN) -> usize {
        n as usize
    }
}

/// Diagnostics: a pixel program's quad mask variant was translated; whether the
/// console depth-tests the program before it runs, and whether it stores.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_translated(first: bool, stores: bool) {
    quad_count(QuadN::Translated, 1);
    if first {
        quad_count(QuadN::TranslatedFirst, 1);
        if stores {
            quad_count(QuadN::TranslatedFirstStores, 1);
        }
    }
}

/// Diagnostics: a quad mask variant pipeline was made; whether it was given a
/// pixel stage.
#[cfg(feature = "diagnostics")]
pub(crate) fn quad_variant_made(stage: bool) {
    quad_count(QuadN::Made, 1);
    if stage {
        quad_count(QuadN::MadeStage, 1);
    }
}

/// Diagnostics: each distinct quad sample mask value, the first time it is set
/// (at most 1,024 of them).
#[cfg(feature = "diagnostics")]
fn quad_value_seen(mask: u64) {
    static SEEN: std::sync::Mutex<Option<crate::host::FastSet<u64>>> = std::sync::Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() < 1024 && seen.insert(mask) {
        let fields = [0, 1, 2, 3].map(|i| format!("{:#06x}", (mask >> (16 * i)) & 0xffff));
        tracing::debug!(
            frame = crate::frame::current(),
            "quad sample mask: first set: {mask:#018x} (by pixel of the quad, x even y even, x odd y even, x even y \
             odd, x odd y odd: {})",
            fields.join(" ")
        );
    }
}

/// The quad sample mask lines (diagnostics), per frame and since the start.
#[cfg(feature = "diagnostics")]
fn quad_report(frames: f64) {
    use QuadN::*;
    let take = |n: QuadN| QUAD[n as usize].swap(0, Ordering::Relaxed) as f64 / frames;
    let [set, other, reset, used] = [Set, SetOther, ResetUnused, UsedSets].map(take);
    let [p0, p1, p2, p3, p4] = [Pixels0, Pixels1, Pixels2, Pixels3, Pixels4].map(take);
    let [variant, whole, partial, skipped] = [Variant, Whole, Partial, Skipped].map(take);
    let total = |n: QuadN| QUAD[n as usize].load(Ordering::Relaxed);
    tracing::debug!(
        "  quad sample mask, per frame: {set:.1} set ({other:.1} not all enabled, {used:.1} of those used by a draw, \
         {reset:.1} put back by a pipeline set before any draw used them); draws with a mask other than their \
         pipeline's: {:.1} by the pixels of the quad enabled: 1 {p1:.1}, 2 {p2:.1}, 3 {p3:.1}, 4 (fewer samples) \
         {p4:.1}, none {p0:.1} (drawn for their stores); {variant:.1} drawn with the variant, {whole:.1} drawn whole \
         (its variant not made yet, or none), {partial:.1} with a pixel of only some of its samples enabled (drawn as \
         all of them); {skipped:.1} draws not recorded (no pixel enabled); since the start: {} pixel programs' \
         variants translated ({} of programs the console depth-tests before they run, {} of those storing through \
         views, which the variant runs for pixels the depth test rejects), {} variant pipelines made ({} given a pixel \
         stage)",
        p0 + p1 + p2 + p3 + p4,
        total(Translated),
        total(TranslatedFirst),
        total(TranslatedFirstStores),
        total(Made),
        total(MadeStage),
    );
}

/// The indirect lines (diagnostics): root views inside list blocks, per
/// frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_report(frames: f64) {
    split_report(frames);
    quad_report(frames);
    let views = UPLOAD_VIEWS[0].swap(0, Ordering::Relaxed);
    let bytes = UPLOAD_VIEWS[1].swap(0, Ordering::Relaxed);
    if views > 0 {
        tracing::debug!(
            "  root views inside a block their list handed out (the list's allocation method): {:.1} a frame, {:.3} MB \
             a frame of blocks shown from the list's upload memory, no copy of title memory",
            views as f64 / frames,
            bytes as f64 / 1e6 / frames,
        );
    }
}

/// Diagnostics: an unordered access view a command binds, as
/// [`State::note_views`] tells them apart: title memory `[start, end)`, or a
/// texture by the title's resource (a placed one by its memory's address).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewKey {
    Range(u64, u64),
    Texture(usize),
}

#[cfg(feature = "diagnostics")]
impl ViewKey {
    /// Whether the two name memory in common.
    fn meets(&self, other: &ViewKey) -> bool {
        match (self, other) {
            (ViewKey::Range(a, b), ViewKey::Range(c, d)) => a < d && c < b,
            (ViewKey::Texture(a), ViewKey::Texture(b)) => a == b,
            _ => false,
        }
    }
}

/// Diagnostics: a view bound in a host list: the title's barrier calls
/// ordering execute-indirect recorded into the list before its last bind,
/// and the barrier calls of any kind before its last bind by a command
/// that may store, if one did (`crate::barriers::epochs`).
#[cfg(feature = "diagnostics")]
struct Bound {
    key: ViewKey,
    ordering: u64,
    stored: Option<u64>,
}

/// Diagnostics: the unordered access views bound in one host list (its
/// number, [`HostList::id`]), whether an indirect execution of the title's
/// record was recorded into it, and the keys of the command in hand.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Views {
    list: u64,
    bound: Vec<Bound>,
    indirect: bool,
    keys: Vec<ViewKey>,
}

#[cfg(feature = "diagnostics")]
impl crate::host::Reuse for Views {
    fn reuse(&mut self) {
        self.list = 0;
        self.bound.reuse();
        self.indirect = false;
        self.keys.reuse();
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires D3D12; two real shader-visible heaps, no title"]
fn every_rebound_stride_table_lives_until_the_list_is_released() {
    let list = crate::host::host().unwrap().new_list().unwrap();
    let heaps = [crate::descriptor::test_view_heap(), crate::descriptor::test_view_heap()];
    let mut state = Box::<State>::default();
    for heap in &heaps {
        state.set_heaps(&[std::ptr::from_ref(heap.as_ref()).cast()]);
        let host = heap.host().unwrap();
        assert_eq!(state.heap_buffers(&list), host.strides_gpu());
    }
    for heap in &heaps {
        assert!(list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    list.close();
    list.release();
    for heap in &heaps {
        assert!(!list.kept_for_test(heap.host().unwrap().strides_buffer().unwrap()));
    }
    let host_pointers: Vec<usize> = heaps
        .iter()
        .map(|heap| std::ptr::from_ref(heap.host().unwrap()) as usize)
        .collect();
    {
        let mut guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = guard.get_or_insert_with(Default::default);
        for &at in &host_pointers {
            picks.entry(at).or_insert_with(Picks::default);
        }
    }
    drop(heaps);
    let guard = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
    for &at in &host_pointers {
        assert!(
            !guard.as_ref().is_some_and(|picks| picks.contains_key(&at)),
            "a destroyed heap's picks must go"
        );
    }
}

/// What one title list has set, and what its host list was last given.
#[inline]
const fn draw_pso_cache_opt_enabled() -> bool {
    true
}

/// cache bound heap `(start, end)` bounds in `State::set_heaps` so
/// `user_value(RootType::Table)` resolves table offsets with 2 integer compares
/// and 0 divisions / 0 `descriptor::heap()` derefs (`LARP_DRAW_FAST_USER_VALUE_OPT`,
/// default ON / `=0` opt-out).
#[inline(always)]
const fn draw_fast_user_value_opt_enabled() -> bool {
    true
}

/// retain up to 64 KiB per vector in `Built::reuse` (up from 16 KiB)
/// so medium/large descriptor tables do not free and reallocate 10 `Vec`s on
/// every command list reset (`LARP_DRAW_BUILT_KEEP_64K_OPT`, default ON / `=0` opt-out).
#[inline(always)]
const fn draw_built_keep_64k_opt_enabled() -> bool {
    true
}

#[derive(Default)]
pub(crate) struct State {
    hud_radar_group: u8,
    pipeline: usize,
    /// Same-PSO fast cache (`LARP_DRAW_PSO_CACHE_OPT=1`): caches resolved
    /// `HostPipeline` pointer for `self.pipeline` when `quad_mask.is_none()`.
    /// Cleared on `clear()`/`reset()`, `set_pipeline()`, and `set_quad_mask()`.
    cached_pso_key: usize,
    cached_pso_ptr: usize,
    /// 0 = graphics non-mesh, 1 = graphics mesh, 2 = compute.
    cached_pso_kind: u8,
    /// View heap, sampler heap.
    heaps: [usize; 2],
    /// Cached `(start, end)` bounds of `heaps[0..2]` for division-free `user_value`.
    heap_bounds: [(u64, u64); 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    vertex: [VertexView; 32],
    /// Bitmask of non-default slots in `vertex` for O(popcount) `clear_vertex_buffers`.
    vertex_dirty: u32,
    index: IndexView,
    /// Bound render target and depth resources, for their host states.
    targets: Vec<usize>,
    depth: usize,
    /// The bound targets as one number, for the zones of the card's time
    /// (`crate::cardzones::mark`): another set, another zone.
    targets_key: u64,
    /// What the bound depth view needs of its texture ([`depth_state`]):
    /// `DEPTH_WRITE` or `DEPTH_READ`.
    depth_state: u32,
    /// The host list's last uses of its textures (`HostList::uses_key`)
    /// and the depth view's use when the targets were last noted as used:
    /// while both are the same they are not noted again
    /// ([`State::targets_used`]). Dropped whenever the targets are set.
    targets_noted: Option<((u64, u64), u32)>,
    /// The title's primitive topology (the host's may differ).
    topology: u32,
    /// What the title set that goes straight onto the host list, kept for
    /// the host list that continues this one after a cut ([`State::replay`]):
    /// whether a topology was set, the render target and depth handles, the
    /// viewports, the scissors, the blend factor and the stencil reference.
    topology_set: bool,
    target_handles: Vec<u64>,
    depth_handle: u64,
    targets_set: bool,
    /// The views those handles named when the title set the targets: what
    /// the host list is given when the targets are set on it again
    /// ([`State::set_again`]), whatever the title wrote into the
    /// descriptors since.
    target_views: Vec<crate::descriptor::RtvRecord>,
    depth_view: Option<crate::descriptor::RtvRecord>,
    viewports: Vec<D3D12_VIEWPORT>,
    scissors: Vec<RECT>,
    blend: Option<[f32; 4]>,
    stencil: Option<u32>,
    depth_bounds: Option<[f32; 2]>,
    /// The quad sample mask the title set since it last set a pipeline
    /// ([`State::set_quad_mask`]); none: the pipeline's own sample mask on all
    /// four pixels of the quad. A host list that continues this one after a
    /// cut needs nothing of it: every draw picks its pipeline and sets the
    /// mask's dword ([`State::quad_pipeline`]).
    quad_mask: Option<u64>,
    /// What the mask does to a draw with the host pipeline at this address
    /// ([`State::quad_class`]), until the title sets a mask or a pipeline.
    quad_classed: Option<(usize, Quad)>,
    /// The pixels of the quad the draw being bound enables, for its pixel
    /// stage's dword (`larp_shader::emit::USER_QUAD_MASK`).
    quad_bits: u32,
    /// Diagnostics: a quad sample mask not all enabled was set and no draw has
    /// used it yet.
    #[cfg(feature = "diagnostics")]
    quad_unused: bool,
    /// Diagnostics: the unordered access views bound in the host list
    /// ([`State::note_views`]).
    #[cfg(feature = "diagnostics")]
    views: Views,
    /// What the host list has: pipeline, root signature, heaps.
    host_pipeline: usize,
    /// Graphics, compute.
    host_roots: [usize; 2],
    /// The root arguments the host list has under those root signatures.
    sent: Sent,
    host_heaps: [usize; 2],
    /// The host list ([`HostList::id`]) and the view heap's table (its GPU
    /// address) that [`State::heap_buffers`] and [`State::view_shifts`] last
    /// asked the list about: a bind of the same takes no lock of the list's.
    /// Cached `(list_id, heaps, gpu)` for `heap_buffers` ([0]) and `view_shifts` ([1]).
    heap_tables: [(u64, [usize; 2], u64); 2],
    /// The dynamic slots the list holds: title heap, first, count; given
    /// back when the list has run, is reset or released.
    dynamic: Vec<(usize, u32, u32)>,
    /// The host resources of the views made at single slots of the list's
    /// own that its tables' lists name (views not staged, unsigned twins):
    /// held until the list has run.
    held: Vec<HeldResource>,
    /// The state's place in the order of lists
    /// (`crate::descriptor::stage::Live`): live from its first bind of
    /// tables through lists until the list has run or is reset, so the
    /// staged slots its lists name stay what they show meanwhile, with
    /// nothing held for them.
    live: crate::descriptor::stage::Live,
    /// The staged slots the host list's tables named and made readable
    /// ([`Seen`]).
    seen: Seen,
    /// Root UAVs bound as one-view tables in this list: (title heap, title
    /// address; 0 for none, 0) → dynamic slot, and the host copy the slot
    /// shows: later draws of the list bring that one up to date, whatever
    /// copy the address would find by then (`shadow.rs` `tails`).
    root_uav_slots: crate::host::FastMap<(usize, u64, u64), RootSlot>,
    /// Graphics, compute: by root parameter, the view table the title bound
    /// there last, what describes it, and the list of a transient one
    /// ([`SlotTable`]).
    table_slots: [Vec<SlotTable>; 2],
    /// The lists of the title's persistent tables, by the table's index in
    /// its array (`crate::tablefill`): a persistent table is bound again
    /// at whatever slot with no fill, and its list stands while nothing
    /// wrote into it.
    persistent: crate::host::FastMap<u32, Box<Built>>,
    /// Recycled [`Built`] allocations for [`State::persistent`], capped so
    /// idle lists do not retain per-table scratch buffers indefinitely.
    built_pool: Vec<Box<Built>>,
    /// Monotonic epoch incremented on [`State::clear`] so `DescTierCache`
    /// (`TierCtx.built_epoch`) never aliases across list resets.
    built_epoch: u64,
    /// What stands in a list's place while [`State::stand`] has it: a list
    /// is taken out and put back by its pointer, at every bind of a table.
    lent: Option<Box<Built>>,
    /// Single dynamic slots the list took and has not used yet, and the
    /// title heap they are of.
    singles: (usize, Vec<u32>),
    /// The raw view of each scratch chunk that holds lists, by the title
    /// heap and the chunk's buffer: its dynamic slot; under chunk 0, the
    /// slot that reads zeros for null constant views
    /// ([`State::null_constants`]).
    list_views: crate::host::FastMap<(usize, usize), u32>,
    /// Per-command-list 2-way readable cache for [`State::read_entry`],
    /// gated by `LARP_DRAW_LOW01_OPT` (default ON).
    read_cache: ReadEntryCache,
    /// The list ran and its dynamic slots were given back.
    tables_gone: bool,
    /// The blocks the list handed out to the title (`list.rs`,
    /// `allocate_upload`) since its reset.
    upload_blocks: Vec<UploadBlock>,
    /// The host lists the recording was continued on (cuts at waits).
    part: u64,
    /// Vectors a bind fills and empties again ([`Scratch`]).
    scratch: Scratch,
    /// Host copies the list's draws found by address ([`Memo`]).
    memo: Memo,
    /// What the host list's vertex buffers and its index buffer were recorded
    /// from ([`InputKey`]); none: the next draw that reads them records them.
    input_vertex: Option<InputKey>,
    input_index: Option<InputKey>,
    /// The host copies those recordings named (whether the index buffer's,
    /// the copy, the address and bytes asked): a draw that records nothing
    /// again still notes its use of each ([`crate::shadow::Shadow::used_by`]).
    input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// Inline 1-entry MRU cache `(kind, stride, sig)` for `host_signature_ref`
    /// (`LARP_ETW_P59_OPT=1`), avoiding TLS `RefCell` borrow + COM AddRef/Release.
    last_indirect_sig: (u32, u32, Option<&'static ID3D12CommandSignature>),
    /// Inline 16-entry per-list root SRV/CBV cache (`LARP_DRAW_ROOT_MEMO_OPT=1`),
    /// self-invalidating on `(refresh_key, stage_seq, frame)` changes.
    root_view_cache: RootViewCache,
    /// generation bumped on graphics table/heap/target/quad/upload changes.
    bind_gen: u64,
    /// bitmask of graphics root slots `< 64` modified via `set_view`
    /// or `set_constants` since the last bind.
    dirty_roots: u64,
    /// boxed snapshot of the last pure-read graphics `bind` that
    /// succeeded (`Option<Box<BoundKey>>` adds only 8 B to `State`).
    last_bound: Option<Box<BoundKey>>,
}

/// All host and title epochs a reusable graphics [`State::bind`] depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BoundKey {
    pso: usize,
    bind_gen: u64,
    refresh: (u64, u64),
    textures: u64,
    stage_seq: u64,
    ended: u64,
    opened: u64,
    list_bind: u64,
    frame: u64,
    quad_bits: u32,
}

const ROOT_VIEW_CACHE_LEN: usize = 16;

#[derive(Default)]
struct RootViewCache {
    ctx: ((u64, u64), u64, u64),
    valid: bool,
    len: usize,
    cursor: usize,
    /// `(address, size, kind_tag, gpu)` where `kind_tag`: 0 = CBV, 1 = SRV unbiased, 2 = SRV biased.
    entries: [(u64, u64, u8, u64); ROOT_VIEW_CACHE_LEN],
}

impl RootViewCache {
    #[inline]
    fn invalidate(&mut self) {
        self.valid = false;
        self.len = 0;
        self.cursor = 0;
    }

    #[inline]
    fn sync(&mut self, ctx: ((u64, u64), u64, u64)) {
        if !self.valid || self.ctx != ctx {
            self.ctx = ctx;
            self.valid = true;
            self.len = 0;
            self.cursor = 0;
        }
    }

    #[inline]
    fn get(&self, address: u64, size: u64, kind_tag: u8) -> Option<u64> {
        for &(a, s, k, gpu) in &self.entries[..self.len] {
            if a == address && s == size && k == kind_tag {
                return Some(gpu);
            }
        }
        None
    }

    #[inline]
    fn insert(&mut self, address: u64, size: u64, kind_tag: u8, gpu: u64) {
        if self.len < ROOT_VIEW_CACHE_LEN {
            self.entries[self.len] = (address, size, kind_tag, gpu);
            self.len += 1;
        } else {
            self.entries[self.cursor] = (address, size, kind_tag, gpu);
            self.cursor = (self.cursor + 1) & (ROOT_VIEW_CACHE_LEN - 1);
        }
    }
}

/// What a recording of the vertex buffers or the index buffer on a host list
/// rests on, beside the title's own set calls (which empty the note): the
/// list and its refreshes ([`HostList::refresh_key`]: another host list has
/// nothing set, and after the list's refreshes were emptied each copy is
/// asked again), the count of changes and the frame the host copies were
/// found at (as [`Memo`] keeps its answers), and the pipeline's vertex slots
/// (0 for the index buffer).
type InputKey = ((u64, u64), u64, u64, u32);

/// The host resource of a view made at a single slot of a list's own
/// ([`State::held`]).
struct HeldResource(#[allow(dead_code)] ID3D12Resource);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for HeldResource {}

/// The repeat check found a skipped push of `what` (at `at`, under the
/// note `note`) missing: counted, the first 16 said.
#[cfg(feature = "diagnostics")]
fn repeat_differs(what: &str, at: u64, note: u64) {
    use crate::descriptor::host::drawstat;
    drawstat::add(drawstat::REPEAT_DIFFERENT, 1);
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
        tracing::warn!(
            at = format_args!("{at:#x}"),
            note,
            "bind path check: {what} was skipped as a repeat but its list does not have it (the first 16 are said)"
        );
    }
}

/// Who asks the bind path for a host copy by address, for the counts
/// (`drawstat::FINDS` + this, but for the last).
#[derive(Clone, Copy)]
enum Asker {
    Vertex,
    Index,
    RootCbv,
    ViewBias,
    Constants,
    Indirect,
    /// A buffer view of a table, resolved by `buffer_copy` (one or two
    /// finds).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    TableView,
    /// Counted apart (`drawstat::FIND_ROOT_SRV`).
    RootSrv,
}

impl Asker {
    #[cfg(feature = "diagnostics")]
    fn words(self) -> &'static str {
        match self {
            Asker::Vertex => "a vertex buffer",
            Asker::Index => "an index buffer",
            Asker::RootCbv => "a root constant view",
            Asker::RootSrv => "a root shader resource view",
            Asker::ViewBias => "a root view's bias",
            Asker::Constants => "a table's constant view",
            Asker::Indirect => "indirect arguments or count",
            Asker::TableView => "a table's buffer view",
        }
    }
}

/// Slots of a [`Memo`].
const MEMO_SLOTS: usize = 64;

/// The host copies `crate::shadow::find` gave a list's draws, by (address,
/// length), one per slot by a hash of the two (a later answer takes the
/// slot); bytes of the fed heap are answered ahead of it ([`Memo::find`]). An answer stands while no change was told
/// (`crate::descriptor::stage::seq`: every change of what `find` answers
/// for an address is told, `crate::shadow`), in the frame it was given in.
/// Emptied when the count moves or the frame changes (at the next ask), and
/// when the list's tables are done or its state cleared: it holds copies no
/// longer than the list's own refreshes do, and never keeps a window of
/// memory outside buffers from being let go once its list has run
/// (`crate::shadow::let_go_idle` lets one go only when nothing else holds
/// it).
#[derive(Default)]
struct Memo {
    slots: Vec<Option<(u64, u64, std::sync::Arc<crate::shadow::Shadow>)>>,
    /// Slots that hold an answer.
    filled: usize,
    /// The count of changes and the frame the answers were given at.
    seq: u64,
    frame: u64,
}

impl Memo {
    fn clear(&mut self) {
        if self.filled > 0 {
            self.slots.iter_mut().for_each(|s| *s = None);
            self.filled = 0;
        }
    }

    /// Borrows the copy `crate::shadow::find(address, len)` gives now without
    /// cloning the `Arc<Shadow>` on fed-heap or memo hits (`LARP_DRAW_FED_SHADOW_BORROW_OPT=1`),
    /// eliminating cross-thread atomic refcount ping-pong on the global fed-heap `Arc`.
    #[track_caller]
    fn find_ref(&mut self, address: u64, len: u64, asker: Asker) -> Option<&std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed);
        }
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        if let Some((a, l, shadow)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return self.slots[i].as_ref().map(|(_, _, s)| s);
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len)?;
        if self.slots[i].is_none() {
            self.filled += 1;
        }
        self.slots[i] = Some((address, len, found));
        self.slots[i].as_ref().map(|(_, _, s)| s)
    }

    /// The copy `crate::shadow::find(address, len)` gives now: kept, or
    /// found and kept.
    #[track_caller]
    fn find(&mut self, address: u64, len: u64, asker: Asker) -> Option<std::sync::Arc<crate::shadow::Shadow>> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(not(feature = "diagnostics"))]
        let _ = asker;
        // Bytes of the fed heap: its one copy, which every title buffer in
        // the heap answers with and no change replaces
        // (`crate::descriptor::host::fed_bytes`): no lookup, nothing kept.
        if let Some(fed) = crate::heapfeed::copy_holding(address, len) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_FED, 1);
                let stamp = crate::descriptor::stage::seq();
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the fed heap",
                    address,
                    len,
                    stamp,
                    None,
                    Some((fed, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            return Some(fed.clone());
        }
        // Before the find: a change it does not see moves the count after.
        let seq = crate::descriptor::stage::seq();
        let frame = crate::frame::current();
        if seq != self.seq || frame != self.frame {
            self.clear();
            self.seq = seq;
            self.frame = frame;
        }
        if self.slots.is_empty() {
            self.slots.resize_with(MEMO_SLOTS, || None);
        }
        let h = (address ^ address >> 17 ^ len.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let i = (h >> 58) as usize % MEMO_SLOTS;
        if let Some((a, l, shadow)) = &self.slots[i]
            && *a == address
            && *l == len
        {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_MEMO, 1);
                let fresh = crate::shadow::find(address, len);
                resolved_check::compare(
                    asker.words(),
                    "the draw state's memo",
                    address,
                    len,
                    self.seq,
                    None,
                    Some((shadow, address, len)),
                    fresh.as_ref().map(|f| (f, address, len)),
                );
            }
            shadow.used_again();
            return Some(shadow.clone());
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(
            match asker {
                Asker::RootSrv => drawstat::FIND_ROOT_SRV,
                asker => drawstat::FINDS + asker as usize,
            },
            1,
        );
        let found = crate::shadow::find(address, len);
        if let Some(shadow) = &found {
            if self.slots[i].is_none() {
                self.filled += 1;
            }
            self.slots[i] = Some((address, len, shadow.clone()));
        }
        found
    }
}

/// Diagnostics builds: every kept answer
/// used is compared with the one found now; differences counted, the first
/// few said.
#[cfg(feature = "diagnostics")]
mod resolved_check {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use crate::descriptor::host::drawstat;
    use crate::shadow::Shadow;

    /// A kept answer (`kept`: copy, address, bytes) against the one found
    /// now (`fresh`), for `asker`, kept by `cache` with the count of
    /// changes at `stamp`: a memo's (`range` none: any change since empties
    /// it), or a staged view's, the count up to which no change told met
    /// its `range`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn compare(
        asker: &str,
        cache: &str,
        address: u64,
        len: u64,
        stamp: u64,
        range: Option<(u64, u64)>,
        kept: Option<(&Arc<Shadow>, u64, u64)>,
        fresh: Option<(&Arc<Shadow>, u64, u64)>,
    ) {
        drawstat::add(drawstat::CHECK_COMPARED, 1);
        let same = match (kept, fresh) {
            (Some(k), Some(f)) => Arc::ptr_eq(k.0, f.0) && k.1 == f.1 && k.2 == f.2,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // A change told since the stamp that could account for it: the
        // kept answer may be one a change on another thread replaced
        // meanwhile. None: a change of the answer was not told (the
        // premise of the kept answers).
        let now = crate::descriptor::stage::seq();
        let told = match range {
            Some(range) => crate::descriptor::stage::met_since(stamp, range),
            None => now != stamp,
        };
        drawstat::add(if told { drawstat::CHECK_DIFFERENT_TOLD } else { drawstat::CHECK_DIFFERENT }, 1);
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 16 {
            let copy = |c: Option<(&Arc<Shadow>, u64, u64)>| match c {
                Some((s, a, l)) => {
                    let (start, bytes) = s.span();
                    format!("copy {} of {start:#x}+{bytes:#x} ({}), read {a:#x}+{l:#x}", s.id(), s.placement())
                }
                None => "none".into(),
            };
            tracing::warn!(
                address = format_args!("{address:#x}"),
                len,
                stamp,
                now,
                told,
                "bind path check: {cache} kept for {asker} another host copy than a find gives now: kept {}, found {} \
                 (the first 16 are said)",
                copy(kept),
                copy(fresh),
            );
        }
    }
}

/// The temporaries of a bind, kept with the list's state so that a bind
/// allocates none (a run's profile: heap allocation 6% of the recording
/// threads' samples). Each is emptied where it is filled; what one holds
/// between binds is never read.
#[derive(Default)]
struct Scratch {
    /// A stage's user-data dwords ([`State::bind`]).
    values: Vec<u32>,
    /// [`State::memory_ready`]: the root views' addresses and the root
    /// constants.
    addresses: Vec<u64>,
    constants: Vec<u32>,
    /// [`State::set_targets`]: the host's render target views.
    rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// [`State::table_lists`]: the words of the stage's own lists, and the
    /// entries one table selects.
    words: Vec<u32>,
    selected: Vec<u32>,
}

#[inline]
fn reuse_vec_limit<T>(v: &mut Vec<T>, limit: usize) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > limit {
        *v = Vec::new();
    } else if !v.is_empty() {
        v.clear();
    }
}

impl Scratch {
    fn clear(&mut self) {
        use crate::host::Reuse;
        let Scratch { values, addresses, constants, rtvs, words, selected } = self;
        if crate::heapfeed::etw_p56_opt_enabled() {
            let limit = crate::host::KEEP_BYTES;
            reuse_vec_limit(values, limit);
            reuse_vec_limit(addresses, limit);
            reuse_vec_limit(constants, limit);
            reuse_vec_limit(rtvs, limit);
            reuse_vec_limit(words, limit);
            reuse_vec_limit(selected, limit);
            return;
        }
        values.reuse();
        addresses.reuse();
        constants.reuse();
        rtvs.reuse();
        words.reuse();
        selected.reuse();
    }
}

/// Memory the list handed out for the CPU to write and the GPU to read at
/// the same address, the list's until its reset: ours, from our heap, not
/// title memory. A root view bound inside it shows the block's bytes as
/// they are when the list is submitted, in the host list's upload memory;
/// no copy of title memory is made for it.
struct UploadBlock {
    start: u64,
    len: u64,
    /// The block's bytes in the host list's upload memory: the buffer, the
    /// offset there and the host GPU address. Made at the first bind, and
    /// again after a cut (the part before keeps its own memory).
    copy: Option<(ID3D12Resource, u64, u64)>,
}

/// Root views bound inside a list's upload block, and their bytes, since
/// the last report.
#[cfg(feature = "diagnostics")]
static UPLOAD_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Drop for State {
    fn drop(&mut self) {
        for &(heap, first, n) in &self.dynamic {
            crate::descriptor::release_dynamic(heap, first, n);
        }
    }
}

/// Resources extracted from [`State`] during [`State::tables_done_deferred`] so
/// `Arc<Shadow>` refcount drops, [`crate::descriptor::stage::Live::end`], and
/// `ID3D12Resource::Release()` COM calls execute outside `List::state`'s lock.
#[derive(Default)]
pub(crate) struct TablesDoneDrop {
    _input_copies: Vec<(bool, std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    _live: crate::descriptor::stage::Live,
    _held: Vec<HeldResource>,
}

impl State {
    /// Same as [`State::tables_done`], but returns [`TablesDoneDrop`] holding
    /// any `Arc<Shadow>` refs, staged [`Live`] handle, and `held` COM
    /// resources so the caller can drop them after releasing `List::state`'s
    /// lock (`LARP_LIST_IPI_OPT`).
    pub(crate) fn tables_done_deferred(&mut self) -> TablesDoneDrop {
        self.invalidate_all_binds();
        self.memo.clear();
        self.input_vertex = None;
        self.input_index = None;
        let input_copies = if self.input_copies.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut self.input_copies)
        };
        let live = std::mem::take(&mut self.live);
        if self.tables_gone && self.dynamic.is_empty() {
            return TablesDoneDrop {
                _input_copies: input_copies,
                _live: live,
                _held: Vec::new(),
            };
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        let held = if self.held.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut self.held)
        };
        self.root_uav_slots.clear();
        self.table_slots.iter_mut().flatten().for_each(SlotTable::reuse);
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.built_epoch = self.built_epoch.wrapping_add(1);
        self.singles.1.clear();
        self.list_views.clear();
        self.read_cache.invalidate();
        self.tables_gone = true;
        TablesDoneDrop {
            _input_copies: input_copies,
            _live: live,
            _held: held,
        }
    }

    /// The list's submission has run (submissions are waited for): the
    /// dynamic slots its lists and root views took, and what those slots
    /// show, are given back, not kept until the title resets the list.
    /// shortcut: a list the title runs a second time without a reset then
    /// reads slots others may have taken (logged once).
    #[allow(dead_code)]
    pub(crate) fn tables_done(&mut self) {
        self.invalidate_all_binds();
        self.memo.clear();
        self.input_vertex = None;
        self.input_index = None;
        self.input_copies.clear();
        // The staged slots its lists named may be given back.
        self.live.end();
        if self.tables_gone && self.dynamic.is_empty() {
            return;
        }
        if self.tables_gone {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("descriptor tables: a list ran again after they were given back"));
        }
        for (heap, first, n) in self.dynamic.drain(..) {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        self.held.clear();
        self.root_uav_slots.clear();
        // The lists name the slots given back: built again at their next
        // bind (the tables stay described).
        self.table_slots.iter_mut().flatten().for_each(SlotTable::reuse);
        for (_, mut b) in self.persistent.drain() {
            b.reuse();
            if self.built_pool.len() < BUILT_POOL_MOST {
                self.built_pool.push(b);
            }
        }
        crate::host::Reuse::reuse(&mut self.persistent);
        self.singles.1.clear();
        self.list_views.clear();
        self.read_cache.invalidate();
        self.tables_gone = true;
    }
}


#[inline]
const fn draw_low01_opt_enabled() -> bool {
    true
}


#[inline]
pub(crate) const fn draw_rec_low01_opt_enabled() -> bool {
    true
}

const COUNTER_SHARDS: usize = 32;

#[repr(align(64))]
struct PaddedCounter(AtomicU64);

impl PaddedCounter {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
}

/// Cache-line-padded per-thread sharded counter so 8 parallel D3D12 command-list
/// recording threads never bounce a shared cache line on per-draw/dispatch counts.
struct ShardedCounter {
    shards: [PaddedCounter; COUNTER_SHARDS],
}

impl ShardedCounter {
    const fn new() -> Self {
        Self { shards: [const { PaddedCounter::new() }; COUNTER_SHARDS] }
    }

    #[inline]
    fn inc(&self) {
        let slot = rec_counter_shard();
        self.shards[slot].0.fetch_add(1, Ordering::Relaxed);
    }

    fn sum(&self) -> u64 {
        let mut total = 0u64;
        for shard in &self.shards {
            total = total.wrapping_add(shard.0.load(Ordering::Relaxed));
        }
        total
    }
}

static NEXT_COUNTER_SHARD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn rec_counter_shard() -> usize {
    thread_local! {
        static SHARD: usize = NEXT_COUNTER_SHARD.fetch_add(1, Ordering::Relaxed) & (COUNTER_SHARDS - 1);
    }
    SHARD.with(|&s| s)
}

#[inline]
fn note_constants_in_place() {
    if cfg!(feature = "diagnostics") || !draw_rec_low01_opt_enabled() {
        crate::host::CONSTANTS_IN_PLACE.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
fn note_card_constant(idx: usize) {
    if cfg!(feature = "diagnostics") || !draw_rec_low01_opt_enabled() {
        crate::host::CARD_CONSTANTS[idx].fetch_add(1, Ordering::Relaxed);
    }
}

/// Per-command-list 2-way set-associative readable cache for [`State::read_entry`],
/// gated by `LARP_DRAW_LOW01_OPT` (default ON, `0` for A/B).
const READ_CACHE_LEN: usize = 2048;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct ReadCacheCtx {
    list_id: u64,
    part: u64,
    live: u64,
    heap_key: usize,
    moved: u64,
    refresh: u64,
    textures: u64,
    objects_emptied: u64,
}

#[derive(Clone, Copy, Default)]
struct ReadCacheSlot {
    epoch: u32,
    lasts: u8,
    key: u64,
}

#[derive(Default)]
struct ReadEntryCache {
    ctx: ReadCacheCtx,
    epoch: u32,
    slots: Vec<ReadCacheSlot>,
}

#[inline]
fn read_cache_kind_tag(kind: ResourceType) -> u8 {
    match kind {
        ResourceType::Srv => 1,
        ResourceType::Sampler => 2,
        ResourceType::Cbv => 3,
        ResourceType::Uav => 4,
        ResourceType::Other(v) => 0x80 | (v & 0x7F),
    }
}

#[inline]
fn read_cache_key(word: u32, kind: ResourceType) -> u64 {
    u64::from(word) | (u64::from(read_cache_kind_tag(kind)) << 32)
}

impl ReadEntryCache {
    #[inline]
    fn bucket(key: u64) -> (usize, usize) {
        let h = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let idx0 = ((h >> 32) as usize) & (READ_CACHE_LEN - 1);
        (idx0, idx0 ^ 1)
    }

    #[inline]
    fn bump_epoch(&mut self) -> u32 {
        let next = self.epoch.wrapping_add(1);
        if next == 0 {
            for s in &mut self.slots {
                s.epoch = 0;
            }
            self.epoch = 1;
        } else {
            self.epoch = next;
        }
        self.epoch
    }

    #[inline]
    fn invalidate(&mut self) {
        self.ctx = ReadCacheCtx::default();
        self.bump_epoch();
    }

    #[inline]
    fn ensure_ctx(&mut self, ctx: ReadCacheCtx) -> u32 {
        if self.ctx != ctx || self.epoch == 0 {
            self.ctx = ctx;
            return self.bump_epoch();
        }
        self.epoch
    }

    #[inline]
    fn lookup(&mut self, ctx: ReadCacheCtx, key: u64) -> Option<Lasts> {
        let epoch = self.ensure_ctx(ctx);
        if self.slots.is_empty() {
            return None;
        }
        let (idx0, idx1) = Self::bucket(key);
        let s0 = self.slots[idx0];
        if s0.epoch == epoch && s0.key == key {
            return Some(Lasts::from_u8(s0.lasts));
        }
        let s1 = self.slots[idx1];
        if s1.epoch == epoch && s1.key == key {
            return Some(Lasts::from_u8(s1.lasts));
        }
        None
    }

    #[inline]
    fn insert(&mut self, ctx: ReadCacheCtx, key: u64, lasts: Lasts) {
        let epoch = self.ensure_ctx(ctx);
        if self.slots.is_empty() {
            self.slots.resize(READ_CACHE_LEN, ReadCacheSlot::default());
        }
        let (idx0, idx1) = Self::bucket(key);
        let entry = ReadCacheSlot { epoch, lasts: lasts as u8, key };
        let s0 = self.slots[idx0];
        if s0.epoch != epoch || s0.key == key {
            self.slots[idx0] = entry;
            return;
        }
        let s1 = self.slots[idx1];
        if s1.epoch != epoch || s1.key == key {
            self.slots[idx1] = entry;
            return;
        }
        // 2-way LRU eviction: demote idx0 -> idx1, place newest at idx0.
        self.slots[idx1] = s0;
        self.slots[idx0] = entry;
    }
}

/// A table slot index. `tablefill::INDEX` is the complete index field in
/// an entry, so the byte-slot lists need no wider integer.
type TableSlot = u16;
const _: () = assert!(crate::tablefill::INDEX <= TableSlot::MAX as u32);

/// A view table's list of host view slots ([`State::table_lists`]): a word
/// per slot of the table, the slot its entry's record names
/// ([`State::list_entry`]) for an entry its layout names and the null slot
/// for one it does not (the title does not write such a slot: it holds the
/// page's earlier bytes). Built once at the first draw or dispatch
/// that reads the table, from its description (`crate::tablefill`): a
/// transient table is not written after its fill, so a later bind finds
/// the list where it lies and reads nothing of the table.
///
/// The list stands in the part of the title's list it was built in
/// ([`State::replay`]), in the host list it was built for (its words lie in
/// that list's scratch memory and name the slots it holds), while the state
/// is live as it was then ([`State::live`]: the staged slots it names stay
/// what they show), for the view heap it names slots
/// of, and for a persistent table while nothing wrote into the table
/// (`crate::tablefill::writes`); otherwise it is built again.
///
/// The list's words are the table's: every stage that reads the table reads
/// them (or its own copy of them with some entries replaced,
/// [`State::stage_lists`]). Making an entry's memory readable is the
/// reading stage's work, done for the entries that stage names or selects
/// and no others (a table holds views its stages do not all read, and a
/// view with no steady answer is made readable at every use); an entry
/// named by its bytes' place has the list's read of the fed heap noted at
/// the build, whoever reads it ([`bytes_word`]). So each entry keeps whether that work is
/// owed ([`OWED`]): not done yet, or done with no steady answer (`readable`:
/// unordered access through a copy whose writes do not stay, a view the
/// title placed, a depth texture, unordered access to a texture), and how
/// long the work done stands ([`Lasts`], at [`LASTS_SHIFT`]). A bind does
/// it for the owed entries its stage reads, through the entry's view with
/// nothing taken ([`State::read_entry`]), and reads nothing else; with no
/// entry owed (`owed`), it reads no entry at all. Which those are it finds
/// without a look at the table's other entries: the owed entries are bits
/// by slot (`owing`), and so are the entries a stage names
/// (`TablePlan::named_bits`).
///
/// What undoes that work is an event of the host list, told by the counts
/// the state keeps: the list's bits of buffer views or of texture views
/// emptied ([`Seen`]), after which the work of the entries that lasts
/// until then ([`Lasts::Counts`]) is owed again; a write lock on a buffer
/// object opened, after which the work of the entries of buffer objects'
/// copies is ([`Lasts::Opening`]); and a staged view's slot that may have
/// moved (`stage::moved`), after which the entries are taken again by the
/// function that built them. An entry whose copy's card buffer is the
/// layer's ([`Lasts::List`]) owes nothing more while the list stands: the
/// host list holds the copy, which is all it needs of it.
///
/// A transient table is filled anew for nearly every draw, and most of a
/// fill's records are those of the fill before at the same root slot (the
/// title's flush fills a table whole when one of its slots was bound). So
/// where the list of the fill before would stand but for the new fill, the
/// new list is built from it ([`State::stand`]): an entry whose record's
/// 32 bytes are the ones its word was found from keeps its word, its owed
/// work and how long that lasts, exactly as in a list that stands. The
/// others are found as a build finds them; so is a constant view whose
/// place holds bytes taken when it was made (a copy on the card, scratch
/// memory): only constants the card reads in place are carried, since a
/// fill is at another point of the list than the fill before. A single
/// slot of the list's own is taken again for the same record, as at a walk
/// again. A list no word of which changed keeps its place too.
#[derive(Default)]
struct Built {
    /// It holds a list.
    made: bool,
    /// Where it stands: the part of the title's list, the host list
    /// ([`HostList::id`]), the state's serial in the order of lists
    /// ([`State::live`]), the view heap (`heap_key`), the persistent
    /// table's writes (else 0).
    part: u64,
    list: u64,
    live: u64,
    heap: usize,
    writes: u64,
    /// The counts its entries' words and work stand under.
    counts: Counts,
    /// The table's size in slots.
    count: u32,
    /// The entries its layout names, each its index in the table, its class
    /// (`crate::tablefill::CLASS_SHIFT`), how long its work done stands
    /// ([`Lasts`], at [`LASTS_SHIFT`]), whether its work is owed again at
    /// its next use ([`OWED`]) and what its word is ([`Own`], at
    /// [`OWN_SHIFT`]).
    entries: Vec<u32>,
    /// How many of `entries` are [`OWED`], and which, a bit by the entry's
    /// slot of the table.
    owed: u32,
    owing: Vec<u64>,
    /// By slot of the table, its entry's place in `entries` plus one (0: the
    /// layout names none there).
    at: Vec<u16>,
    /// The list: a word per slot, at least one.
    words: Vec<u32>,
    /// The slots whose word names bytes of the fed heap by their place
    /// ([`bytes_word`]): a stage whose program takes one as a slot alone
    /// reads a view of them at it, in a list of its own
    /// ([`State::stage_lists`]).
    bytes: Vec<TableSlot>,
    /// Bitset mirror of [`Built::bytes`] (1 bit per slot) for O(1) membership
    /// tests and `DescTierCache` Tier 1 snapshots.
    bytes_bits: Vec<u64>,
    /// Where its words lie: the scratch chunk (its buffer, as a number) and
    /// the byte offset there.
    chunk: usize,
    offset: u64,
    /// A transient table's, for a build from the list of the fill before
    /// at this root slot ([`State::stand`]): whether a list stood here when
    /// the fill now bound was bound ([`State::set_table`]), the layout the
    /// list was built from, and by entry the 32 bytes of the record its
    /// word was found from (none past the heap's end).
    prior: bool,
    layout: u64,
    records: Vec<Option<[u64; 4]>>,
    /// The entries and the bytes' slots of the list before, while a build
    /// reads them (kept for their room).
    before: Vec<u32>,
    before_bytes: Vec<TableSlot>,
    /// During the bind that built the list from the list before: the
    /// entries the build found anew, a bit by the entry's slot of the table
    /// (their work was done by the build; the carried ones' is owed work).
    found: Vec<u64>,
}

/// The counts a list's entries were walked under ([`Built`]):
/// `stage::moved`, and [`Seen`]'s of the bits of buffer views, of texture
/// views and of buffer objects' views emptied.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Counts {
    moved: u64,
    buffers: u64,
    textures: u64,
    objects: u64,
}

/// The entries of a table a stage reads: those it names (`TablePlan::named`,
/// by entry, and as bits) and those a bind selects beside them (by a root
/// constant, or moved halves through), in order.
#[derive(Clone, Copy)]
struct Reads<'a> {
    named: &'a [Option<ResourceType>],
    bits: &'a [u64],
    picks: &'a [u32],
}

impl Reads<'_> {
    fn names(&self, k: u32) -> bool {
        self.named.get(k as usize).is_some_and(Option::is_some)
    }

    fn has(&self, k: u32) -> bool {
        self.names(k) || self.picks.binary_search(&k).is_ok()
    }
}

/// The view table a root parameter has, as the title last bound it there:
/// its address, what describes it, and its list if it is a transient table
/// (a persistent table's is the state's, [`State::persistent`]).
#[derive(Default)]
struct SlotTable {
    table: u64,
    described: Described,
    built: Box<Built>,
    /// Secondary lazy layout cache so alternating transient fills keep their
    /// `from_before` records intact (`LARP_SLOT_TABLE_ALT_OPT`).
    alt: Option<Box<Built>>,
}

/// Max capacity kept per vector inside a [`Built`] across list resets.
const BUILT_KEEP_BYTES: usize = 4 << 10;
/// Higher per-vector retention limit under `LARP_ETW_P56_OPT=1` (16 KiB).
const BUILT_KEEP_BYTES_P56: usize = 16 << 10;
/// Retention limit (64 KiB: retains up to 1,638 `records` and 16,384
/// `words`/`entries` across resets with zero allocator churn).
const BUILT_KEEP_BYTES_64K: usize = 64 << 10;
/// Max recycled [`Built`] boxes kept per idle [`State`].
const BUILT_POOL_MOST: usize = 8;

#[inline]
fn reuse_built_vec<T>(v: &mut Vec<T>, limit: usize) {
    if v.capacity().saturating_mul(std::mem::size_of::<T>()) > limit {
        *v = Vec::new();
    } else if !v.is_empty() {
        v.clear();
    }
}

impl Built {
    /// Empties the built list and drops oversized per-vector capacities so
    /// idle command lists do not retain megabytes of descriptor-table scratch.
    fn reuse(&mut self) {
        let limit = if draw_built_keep_64k_opt_enabled() {
            BUILT_KEEP_BYTES_64K
        } else if crate::heapfeed::etw_p56_opt_enabled() {
            BUILT_KEEP_BYTES_P56
        } else {
            BUILT_KEEP_BYTES
        };
        self.made = false;
        self.prior = false;
        self.owed = 0;
        reuse_built_vec(&mut self.entries, limit);
        reuse_built_vec(&mut self.owing, limit);
        reuse_built_vec(&mut self.at, limit);
        reuse_built_vec(&mut self.words, limit);
        reuse_built_vec(&mut self.bytes, limit);
        reuse_built_vec(&mut self.bytes_bits, limit);
        reuse_built_vec(&mut self.records, limit);
        reuse_built_vec(&mut self.before, limit);
        reuse_built_vec(&mut self.before_bytes, limit);
        reuse_built_vec(&mut self.found, limit);
    }
}

impl SlotTable {
    fn reuse(&mut self) {
        self.built.reuse();
        if let Some(alt) = &mut self.alt {
            alt.reuse();
        }
    }

    fn forget(&mut self) {
        self.table = 0;
        self.described = Described::None;
        self.reuse();
    }
}

/// What an entry's word in a list is, for a walk again of the list
/// ([`State::list_entry`]): a staged view's slot or the null slot, found
/// again at every walk; or the list's own, which stands: a single slot
/// with a view of the entry's record made in it, a single slot with the
/// null view made for a view staging refused, the place of a constant
/// view's constants or of a view's bytes ([`bytes_word`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Own {
    None = 0,
    View = 1,
    Refused = 2,
    Place = 3,
}

const OWN_SHIFT: u32 = 30;
/// In an entry of [`Built::entries`]: making its memory readable is owed at
/// its next read by a stage ([`Built`]).
const OWED: u32 = 1 << 29;
/// In an entry of [`Built::entries`]: where its [`Lasts`] is (two bits).
const LASTS_SHIFT: u32 = 27;
/// In an entry of [`Built::entries`]: whether the staged view is a texture view
/// (preserved across `OWED`/`Lasts` updates for R-421 Global Tier 2 templates).
const ENTRY_TEXTURE: u32 = 1 << 26;

/// How long the work of making an entry's memory readable stands in its
/// list ([`Built`], [`Seen`]): until the list's bits of the view's kind are
/// emptied (a mirrored copy, a texture); until a write
/// lock on a buffer object opens (a buffer object's copy, whose read under
/// an open lock the list must note, `crate::bufobj::opened`); while the
/// list stands (a copy whose card buffer is the layer's, held by the list;
/// a constant view's place; the null slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Lasts {
    Counts = 0,
    Opening = 1,
    List = 2,
}

impl Lasts {
    fn of(entry: u32) -> Lasts {
        match entry >> LASTS_SHIFT & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }

    fn from_u8(bits: u8) -> Lasts {
        match bits & 3 {
            1 => Lasts::Opening,
            2 => Lasts::List,
            _ => Lasts::Counts,
        }
    }
}

impl Own {
    fn of(entry: u32) -> Own {
        match entry >> OWN_SHIFT {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }

    fn from_u8(bits: u8) -> Own {
        match bits & 3 {
            1 => Own::View,
            2 => Own::Refused,
            3 => Own::Place,
            _ => Own::None,
        }
    }
}

/// An entry of a list ([`State::list_entry`]): its word, whether its
/// memory's work is owed again at its next use, how long the work done
/// stands, and what the word is.
struct Entry {
    word: u32,
    owed: bool,
    lasts: Lasts,
    own: Own,
    texture: bool,
}

/// Where a table's list is, for [`State::built_mut`]: in the root slot,
/// or the state's for a persistent table.
#[derive(Clone, Copy)]
enum At {
    Slot(u8),
    Persistent(u32),
}

/// Where a stage's bind reads a table's list ([`State::table_lists`]): the
/// root parameter, the list's words (the table's, or the stage's own: the
/// table's with unsigned twins in place, or longer than the table), and
/// where they lie.
#[derive(Clone, Copy)]
struct Placed {
    slot: u8,
    source: Source,
    len: usize,
    chunk: usize,
    offset: u64,
}

#[derive(Clone, Copy)]
enum Source {
    Table(At),
    /// From this word of `Scratch::words` on.
    Own(usize),
}

/// The staged slots (`crate::descriptor::stage::numbered`) a draw state's
/// tables named in its host list, a bit each: named (the state's lists
/// named the slot since it was made live, [`State::live`]), and made
/// readable with nothing left to do at a later use in the list
/// ([`Steady`]). A slot named is the same view, of the same copy, while the
/// state stays live, so the bits are emptied when it is made live again (a
/// new serial); the made-readable bits also at another host list (a
/// reset, a cut). Within the list: the bits of a copy whose card buffer is
/// the layer's (`owned_read`, `owned_write`) stand, as the list holds the
/// copy; those of a buffer object's copy (`object_read`) are emptied when
/// a write lock on an object has opened since (`crate::bufobj::opened`,
/// looked at before a bind's first entry); those of the other buffer
/// views when the list's refreshes are emptied (a title copy,
/// `HostList::refresh_key`); the textures' when a texture of the list goes
/// from another use to one that writes it (`HostList::texture_writes`).
#[derive(Default)]
struct Seen {
    /// The state's serial in the order of lists the bits stand under.
    live: u64,
    list: u64,
    refresh: u64,
    textures: u64,
    /// `crate::bufobj::opened` as last looked at.
    opened: u64,
    named: Bits,
    /// Buffer views ready for a read, for unordered access; texture views
    /// ready for a read.
    read: Bits,
    write: Bits,
    texture: Bits,
    /// Buffer views of a copy whose card buffer is the layer's, held by the
    /// list: ready for a read, for any use (the fed heap's, whose shader
    /// writes stay in it).
    owned_read: Bits,
    owned_write: Bits,
    /// Buffer views of a buffer object's copy ready for a read.
    object_read: Bits,
    /// How often the buffer views' bits (`read`, `write`), the texture
    /// views' (`texture`) and the buffer objects' (`object_read`) were
    /// emptied, each with `named` too: while one stands, every bit of its
    /// kind set since stays set ([`Counts`]).
    buffers_emptied: u64,
    textures_emptied: u64,
    objects_emptied: u64,
}

/// What a later use of a view made readable needs in the same list
/// (`readable`'s answer): nothing until the list's refreshes are emptied, for
/// a read ([`Steady::Read`]) or any use ([`Steady::Any`]: a view of
/// nothing); nothing while the
/// list stands, for a read or (`writes`: the fed heap's) any use
/// ([`Steady::Held`]: a copy whose card buffer is the layer's, which the
/// list holds); nothing until a write lock on a buffer object opens, for a
/// read ([`Steady::Object`]); nothing until a texture of the list is
/// written, for a read ([`Steady::Texture`]).
#[derive(Clone, Copy)]
enum Steady {
    Read,
    Any,
    Held { writes: bool },
    Object,
    Texture,
}

impl Steady {
    fn lasts(self) -> Lasts {
        match self {
            Steady::Read | Steady::Any | Steady::Texture => Lasts::Counts,
            Steady::Held { .. } => Lasts::List,
            Steady::Object => Lasts::Opening,
        }
    }
}

impl Seen {
    fn clear(&mut self) {
        (self.live, self.list, self.refresh, self.textures) = (0, 0, 0, 0);
        self.named.clear();
        self.empty_list_bits();
    }

    /// Every made-readable bit, at another host list or serial.
    fn empty_list_bits(&mut self) {
        self.read.clear();
        self.write.clear();
        self.texture.clear();
        self.owned_read.clear();
        self.owned_write.clear();
        self.object_read.clear();
        self.buffers_emptied += 1;
        self.textures_emptied += 1;
        self.objects_emptied += 1;
    }

    /// Before a bind of `list`'s tables, the state live with serial `live`.
    fn begin(&mut self, list: &HostList, live: u64) {
        if self.live != live {
            self.clear();
            self.live = live;
        }
        let id = list.id();
        if self.list != id {
            self.list = id;
            self.empty_list_bits();
            self.refresh = list.refresh_key().1;
            self.textures = list.texture_writes();
        }
    }

    /// Whether slot `n`'s view was made readable for a use of `kind` in
    /// `list`, with nothing left to do now, and how long that stands;
    /// `texture`: it views a texture.
    fn ready(&mut self, list: &HostList, n: usize, kind: ResourceType, texture: bool) -> Option<Lasts> {
        if texture {
            (kind == ResourceType::Srv && {
                self.textures_now(list);
                self.texture.test(n)
            })
            .then_some(Lasts::Counts)
        } else if kind == ResourceType::Uav {
            if self.owned_write.test(n) {
                return Some(Lasts::List);
            }
            self.refreshes_now(list);
            self.write.test(n).then_some(Lasts::Counts)
        } else {
            if self.owned_read.test(n) {
                return Some(Lasts::List);
            }
            if self.object_read.test(n) {
                return Some(Lasts::Opening);
            }
            self.refreshes_now(list);
            self.read.test(n).then_some(Lasts::Counts)
        }
    }

    /// Slot `n`'s view was made readable in `list`, `steady` so.
    fn made_ready(&mut self, list: &HostList, n: usize, steady: Steady) {
        match steady {
            Steady::Held { writes } => {
                self.owned_read.set(n);
                if writes {
                    self.owned_write.set(n);
                }
            }
            Steady::Object => self.object_read.set(n),
            Steady::Read | Steady::Any => {
                self.refreshes_now(list);
                self.read.set(n);
                if matches!(steady, Steady::Any) {
                    // (A view of nothing is a texture view to `quick` too.)
                    self.textures_now(list);
                    self.write.set(n);
                    self.texture.set(n);
                }
            }
            Steady::Texture => {
                self.textures_now(list);
                self.texture.set(n);
            }
        }
    }

    fn sync_refreshes(&mut self, epoch: u64) {
        if epoch != self.refresh {
            self.refresh = epoch;
            self.read.clear();
            self.write.clear();
            self.buffers_emptied += 1;
        }
    }

    fn refreshes_now(&mut self, list: &HostList) {
        self.sync_refreshes(list.refresh_key().1);
    }

    fn textures_now(&mut self, list: &HostList) {
        let writes = list.texture_writes();
        if writes != self.textures {
            self.textures = writes;
            self.texture.clear();
            self.textures_emptied += 1;
        }
    }

    /// Before a bind's first entry (and only then: an ask of a buffer
    /// object's copy at that bind saw every lock this count includes).
    #[inline]
    fn sync_objects(&mut self, opened: u64) {
        if opened != self.opened {
            self.opened = opened;
            self.object_read.clear();
            self.objects_emptied += 1;
        }
    }

    fn objects_now(&mut self) {
        self.sync_objects(crate::bufobj::opened());
    }
}

/// A staged entry of a list, for the report's counts (diagnostics builds):
/// its slot answered by the kept views' table, by the slot its record
/// carried, by the fallback (the binding thread's views of per-frame
/// memory, the views of placed memory kept by address), made now; the
/// list's first sight of the slot, a later one.
#[derive(Clone, Copy)]
enum Sight {
    Table,
    Carried,
    Fallback,
    Made,
    First,
    Repeat,
}

#[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
fn count_view(sight: Sight) {
    #[cfg(feature = "diagnostics")]
    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SIGHTS + sight as usize, 1);
}

/// Bits by number, grown as set; emptied by the words set since.
#[derive(Default)]
struct Bits {
    words: Vec<u64>,
    set: Vec<u32>,
}

impl Bits {
    fn test(&self, n: usize) -> bool {
        self.words.get(n / 64).is_some_and(|w| w & 1 << (n % 64) != 0)
    }

    fn set(&mut self, n: usize) {
        let at = n / 64;
        if at >= self.words.len() {
            self.words.resize(at + 1, 0);
        }
        if self.words[at] == 0 {
            self.set.push(at as u32);
        }
        self.words[at] |= 1 << (n % 64);
    }

    fn clear(&mut self) {
        for at in self.set.drain(..) {
            self.words[at as usize] = 0;
        }
        if crate::heapfeed::etw_p56_opt_enabled() {
            let limit = crate::host::KEEP_BYTES;
            // `self.words` is already all-zero after clearing dirty indices
            // above; preserve its zeroed length when within `limit` so the next
            // `set()` does not pay a full `resize(at + 1, 0)` memset.
            if self.words.capacity().saturating_mul(std::mem::size_of::<u64>()) > limit {
                self.words = Vec::new();
            }
            if self.set.capacity().saturating_mul(std::mem::size_of::<u32>()) > limit {
                self.set = Vec::new();
            }
        }
    }
}

/// Single dynamic slots a list takes at a time (`State::single`).
const SINGLES_AT_ONCE: u32 = 16;

/// The most entries a table's list has: a selected entry past it (an index
/// from a root constant) is not written.
const LIST_MOST: u32 = 1 << 14;

/// How many of the entries of `table`, a handle that lies in `heap`
/// ([`crate::descriptor::Heap::index`]), lie in the heap: the first so
/// many. Entry k, at `table` + 32·k, is at or past the heap's start as
/// `table` is, so it lies in the heap exactly when it is below the heap's
/// end ([`crate::descriptor::Heap::end`]): when k < ceil((end − table) / 32).
/// Found once for a table, so that no entry's test divides; past these, an
/// entry has no record (`State::list_entry` names the null slot).
fn entries_in(heap: &crate::descriptor::Heap, table: u64) -> u32 {
    u32::try_from(heap.end().saturating_sub(table).div_ceil(32)).unwrap_or(u32::MAX)
}

/// A table's constant view of `size` bytes at `address` inside a piece
/// (`crate::pieces`), not on 256 bytes of its buffer: where no program was
/// declared to write the piece, its bytes are its system copy's, read into
/// the list's scratch memory now, and the view reads them there. A piece's
/// system copy is final while the piece lives (a placed buffer's from its
/// place to its release; a vertex copy is not filled again after a bind).
/// None where a program was declared to write it (the card's bytes are not
/// the system copy's) or with no scratch memory: the copy on the card is
/// kept.
fn piece_constants(list: &HostList, address: u64, size: u32) -> Option<Constants> {
    let Some(from) = crate::pieces::readable_unwritten(address, u64::from(size), crate::pieces::Reader::Constants) else {
        note_card_constant(10);
        return None;
    };
    let Some((buffer, offset, _, to)) = list.scratch_view(u64::from(size)) else {
        note_card_constant(11);
        return None;
    };
    // SAFETY: `size` bytes of the list's scratch memory, which it holds
    // until its reset.
    let into = unsafe { std::slice::from_raw_parts_mut(to, size as usize) };
    if !crate::host::read_title(from as *const u8, into) {
        return None;
    }
    Some(Constants::At(buffer.to_owned(), offset))
}

/// Where a draw reads the constants of a table's constant view
/// ([`table_constants`]).
enum Constants {
    /// In the heap view (`HostHeap::heap_view`), at this offset in units of
    /// 16 bytes: the card reads the fed heap's bytes where they are.
    InHeap(u32),
    /// At this byte of a buffer of the host's, on 256 bytes with room for
    /// the view: a raw view is made of them at a slot of the list's own.
    At(ID3D12Resource, u64),
}

/// Where a table's constant view of `size` bytes at `address` reads its
/// constants for a draw of `list`: in the heap view of `host`, the title's
/// graphics heap fed in the card's memory; the copy on the card where
/// flights write them; the host copy of memory the GPU owns (inside a
/// piece, off 256 bytes: the list's scratch memory, filled now from the
/// piece's system copy); else the list's scratch memory, filled
/// when it is submitted (none without scratch memory).
fn table_constants(
    list: &HostList,
    host: &crate::descriptor::host::HostHeap,
    memo: &mut Memo,
    address: u64,
    size: u32,
) -> Option<Constants> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    // Fed in the card's memory (`crate::heapfeed`): read where it is, at its
    // offset in the heap view. Its bytes are complete before the list is
    // closed (announced before, and the list's submission goes behind their
    // copies). The ask for its refresh moves no bytes: the submission reads
    // it as the list's read of that memory.
    if crate::heapfeed::holds(address, u64::from(size))
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && shadow.fed()
    {
        if let Some(units) = host.heap_view(address, size) {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            note_constants_in_place();
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OFF_256, u64::from(!address.is_multiple_of(256)));
            return Some(Constants::InHeap(units));
        }
        // No heap view: on 256 bytes with the view's room, bound in the card
        // buffer where it is, as a root view is; else filled from title
        // memory below.
        if shadow.room(address) >= u64::from(size).next_multiple_of(256)
            && let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256))
        {
            shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
            return Some(Constants::At(shadow.buffer.clone(), offset));
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::CONSTANTS_NOT_VIEWED, 1);
    }
    // Memory whose bytes are in a buffer on the card (what flights' shaders
    // write, or memory the GPU owns): read there. On 256 bytes with the
    // view's room they are read where they are, as the console reads them
    // and as a root view is (`root_view`): the title's barriers order the
    // read behind the write. Elsewhere the bytes are copied on the card
    // into the list's constants buffer, a copy between two transitions
    // behind a wait for every earlier store; or, inside a piece no program
    // writes, read on the CPU from its system copy.
    let on_card = |shadow: &std::sync::Arc<crate::shadow::Shadow>, which: usize| {
        shadow.refresh(list, address, u64::from(size), Ask::sized(Who::TableCbv, u64::from(size)));
        let gpu = shadow.gpu(address);
        let reason = if !gpu.is_multiple_of(256) {
            if address.is_multiple_of(256) {
                note_card_constant(7);
            }
            // Inside a piece: its system copy's bytes, read on the CPU with
            // no copy on the card where no program writes the piece
            // ([`piece_constants`]).
            if shadow.pieces_buffer() {
                note_card_constant(8);
                if let Some(at) = piece_constants(list, address, size) {
                    note_card_constant(9);
                    return Some(at);
                }
            }
            note_card_constant(which + 1);
            "not on 256 bytes of the host buffer"
        } else if shadow.room(address) < u64::from(size).next_multiple_of(256) {
            note_card_constant(which + 2);
            "no room for the view in the host buffer"
        } else if let Some(offset) = shadow.offset_in(address).filter(|at| at.is_multiple_of(256)) {
            note_card_constant(which);
            return Some(Constants::At(shadow.buffer.clone(), offset));
        } else {
            "not on 256 bytes of the host buffer's own bytes"
        };
        // The first copies in each 64 KiB of title memory, named: what the
        // title keeps there says what would let the view be bound.
        static NAMED_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !draw_rec_low01_opt_enabled() || !NAMED_FULL.load(Ordering::Relaxed) {
            static NAMED: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
            let (start, len) = shadow.span();
            let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
            if named.len() < 32 && !named.contains(&(address >> 16)) {
                named.push(address >> 16);
                tracing::debug!(
                    "constant view: copied on the card ({reason}): title {address:#x}, {size} bytes, {:#x} bytes into \
                     the copy of {start:#x}+{len:#x}",
                    address - start,
                );
            }
            if named.len() >= 32 {
                NAMED_FULL.store(true, Ordering::Relaxed);
            }
        }
        list.card_constants_at(shadow, address, u64::from(size)).map(|(buffer, at)| Constants::At(buffer, at))
    };
    if crate::host::late()
        && crate::host::flights_write(address as usize, address as usize + size as usize)
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && !shadow.writes_stay()
        && crate::host::flights_write_only(shadow, address as usize, address as usize + size as usize)
        && let Some(at) = on_card(shadow, 0)
    {
        return Some(at);
    }
    if (crate::regions::owned(address as usize, size as usize) || crate::pieces::holds(address, u64::from(size)))
        && let Some(shadow) = memo.find_ref(address, u64::from(size), Asker::Constants)
        && shadow.owned()
        && let Some(at) = on_card(shadow, 3)
    {
        return Some(at);
    }
    if crate::regions::touches_owned(address as usize, size as usize) {
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
    }
    let (buffer, offset, _, to) = list.scratch_view(u64::from(size))?;
    list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
    #[cfg(feature = "diagnostics")]
    drawstat::add(drawstat::CONSTANTS_FILLED, 1);
    Some(Constants::At(buffer.to_owned(), offset))
}

/// Diagnostics: the hash of the program of `pipeline` translated as `t`.
#[cfg(feature = "diagnostics")]
fn program_of(pipeline: usize, t: &crate::pipeline::Translated) -> String {
    crate::pipeline::host_pipeline(pipeline as This)
        .and_then(|p| p.stages.iter().find(|s| std::ptr::eq(s.translated(), t)))
        .map_or_else(|| "?".to_owned(), |s| s.shader.hash.to_string())
}

static DRAWN_SHARDED: ShardedCounter = ShardedCounter::new();

#[inline]
fn count_drawn() {
    {
        DRAWN_SHARDED.inc();
    }
}

/// Draws run on the host so far.
pub(crate) fn drawn() -> u64 {
    {
        DRAWN_SHARDED.sum()
    }
}

/// The draws traced since the last present (diagnostics builds, with
/// debug logging for this module): logged when the frame comes out black.
#[cfg(feature = "diagnostics")]
static FRAME: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The draws traced since the last call.
#[cfg(feature = "diagnostics")]
pub(crate) fn take_frame() -> Vec<String> {
    std::mem::take(&mut *FRAME.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Draws, mesh dispatches and dispatches recorded but not run on the host
/// (no host pipeline) since the last call.
pub(crate) fn take_dropped() -> u64 {
    DROPPED.swap(0, Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_dropped`].
pub(crate) fn dropped_now() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// A root SRV's dynamic slot in a list, and the host copy it shows.
type RootSlot = (u32, Option<std::sync::Arc<crate::shadow::Shadow>>);

/// Buffer views of the heap whose slot showed another host buffer than
/// the copy the pass brought up to date for them, since the start
/// (diagnostics; for the memory line). It stays 0 while the pass and the
/// slots agree.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_VIEWS_ELSEWHERE: AtomicU64 = AtomicU64::new(0);
/// Draws that recorded their vertex buffers or index buffer on the host
/// list, and draws that found both as recorded ([`State::input_buffers`]).
#[cfg(feature = "diagnostics")]
static INPUT_SETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The diagnostics report's line of [`INPUT_SETS`].
#[cfg(feature = "diagnostics")]
pub(crate) fn input_report(frames: f64) {
    let n = |k: usize| INPUT_SETS[k].swap(0, Ordering::Relaxed) as f64 / frames;
    tracing::debug!(
        "vertex and index buffers per frame: draws that recorded them on their host list {:.0}, draws that found them as \
         recorded {:.0}",
        n(0),
        n(1)
    );
}
/// Passes over the view heap's buffer views for shaders that pick them by
/// index ([`State::heap_buffers`]), and the microseconds they took.
pub(crate) static HEAP_BUFFER_PASSES: AtomicU64 = AtomicU64::new(0);
pub(crate) static HEAP_BUFFER_MICROS: AtomicU64 = AtomicU64::new(0);
/// Buffer views the pass looked at, and the host copies it refreshed.
pub(crate) static HEAP_PASS_VIEWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Of the views looked at, by what named them: the slot was written; a
/// release ended its view; the host copies of its memory changed; a pass
/// over every slot (a heap's first, or after more releases or changes than
/// their logs keep); in a diagnostics build, the sweep's share
/// (`SWEEP_PASSES`).
pub(crate) static HEAP_PASS_WHY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What the sweep's looks found that none of the events had named
/// ([`Picks::unheard`]): a view that had ended; a view whose memory has no
/// copy any more; a copy where there was none; another copy; another range
/// of the same copy. While these stay 0 the events name every slot whose
/// answer changes, and the sweep finds nothing.
#[cfg(feature = "diagnostics")]
pub(crate) static HEAP_SWEEP_FOUND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Passes in which the sweep comes round to every buffer view of the heap
/// once.
#[cfg(feature = "diagnostics")]
const SWEEP_PASSES: usize = 16;

/// What the pass over the buffer views shaders pick by index
/// ([`State::heap_buffers`]) keeps of a title slot from pass to pass.
struct Picked {
    /// The host copy the slot's view reads and the range `[from, to)` it
    /// reads there; none while its memory has no copy.
    copy: Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)>,
    /// The title memory whose host copies decide `copy`
    /// (`descriptor::host::buffer_copy_watched`).
    watch: (u64, u64),
    /// The view table's entry the slot's record names, if it names one.
    entry: Option<u32>,
}

/// The pass's slots of one host heap, with what names the ones to look at
/// again: a release by the entry of the view it ends, a change of host
/// copies by the memory it is told for.
#[derive(Default)]
struct Picks {
    passes: u64,
    /// The counts of copy changes (`descriptor::stage::seq`) and of ended
    /// views (`descriptor::ended_count`) the last pass began at.
    seq: u64,
    ended: u64,
    /// Where the sweep's next share begins.
    #[cfg(feature = "diagnostics")]
    cursor: u32,
    slots: crate::host::FastMap<u32, Picked>,
    /// (entry, slot) of the slots whose record names a table entry.
    by_entry: std::collections::BTreeSet<(u32, u32)>,
    /// The slots of each watched range.
    by_watch: crate::host::FastMap<(u64, u64), std::collections::BTreeSet<u32>>,
    /// Per host copy that slots' views read (by the copy's address): what
    /// they read of it ([`Span`]). Kept as slots are taken and put: a pass
    /// refreshes each copy over the span its views cover, and working the
    /// spans out from every slot at every pass was most of the pass (some
    /// 80,000 slots for 6,400 copies, each hashed into a map made anew).
    spans: crate::host::FastMap<usize, Span>,
    /// The slots whose view reads a copy.
    views: u32,
}

/// The views of [`Picks`]' slots that read one host copy: where they begin
/// and end in title memory, each with the number of views there. The span
/// they cover is from the lowest beginning to the highest end.
struct Span {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    from: std::collections::BTreeMap<u64, u32>,
    to: std::collections::BTreeMap<u64, u32>,
}

/// Per host view heap: what each slot's buffer view reads, kept from pass to
/// pass ([`Picks`]). A heap's entry is dropped with the heap
/// ([`forget_heap`]). Without that, entries for destroyed heaps outlive them
/// for the run, and a recycled `HostHeap` address would reuse stale passes,
/// slots, spans and copies — the stale state is the worse half of the bug.
static HEAP_PICKS: std::sync::Mutex<Option<std::collections::HashMap<usize, Picks>>> =
    std::sync::Mutex::new(None);

/// Drops the per-heap buffer-view cache when a title descriptor heap's
/// `HostHeap` is destroyed (`crate::descriptor::Heap::drop`).
pub(crate) fn forget_heap(host: &crate::descriptor::host::HostHeap) {
    forget_heap_at(std::ptr::from_ref(host) as usize);
}

/// [`forget_heap`] by the address `heap_buffers` keys `Picks` by.
fn forget_heap_at(host_ptr: usize) {
    // Take the entry out under the lock and drop it after: a large view
    // heap's `Picks` holds tens of thousands of entries and `Arc<Shadow>`s,
    // and every recording thread passes through this mutex.
    let gone = HEAP_PICKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|kept| kept.remove(&host_ptr));
    drop(gone);
}

impl Picks {
    fn take(&mut self, slot: u32) -> Option<Picked> {
        let was = self.slots.remove(&slot)?;
        if let Some(entry) = was.entry {
            self.by_entry.remove(&(entry, slot));
        }
        if let Some((shadow, from, to)) = &was.copy {
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            if let Some(span) = self.spans.get_mut(&key) {
                for (ends, at) in [(&mut span.from, from), (&mut span.to, to)] {
                    if let Some(n) = ends.get_mut(at) {
                        *n -= 1;
                        if *n == 0 {
                            ends.remove(at);
                        }
                    }
                }
                if span.from.is_empty() {
                    self.spans.remove(&key);
                }
                self.views -= 1;
            }
        }
        if let Some(at) = self.by_watch.get_mut(&was.watch) {
            at.remove(&slot);
            if at.is_empty() {
                self.by_watch.remove(&was.watch);
            }
        }
        Some(was)
    }

    fn put(&mut self, slot: u32, picked: Picked) {
        if let Some(entry) = picked.entry {
            self.by_entry.insert((entry, slot));
        }
        if let Some((shadow, from, to)) = &picked.copy {
            let span = self.spans.entry(std::sync::Arc::as_ptr(shadow) as usize).or_insert_with(|| Span {
                shadow: shadow.clone(),
                from: Default::default(),
                to: Default::default(),
            });
            *span.from.entry(*from).or_default() += 1;
            *span.to.entry(*to).or_default() += 1;
            self.views += 1;
        }
        self.by_watch.entry(picked.watch).or_default().insert(slot);
        self.slots.insert(slot, picked);
    }

    /// What a look at a slot no event named found changed, as an index of
    /// [`HEAP_SWEEP_FOUND`]: `before` and `now` what was kept of the slot
    /// and what is, `alive` whether its record names a view now.
    #[cfg(feature = "diagnostics")]
    fn unheard(before: Option<&Picked>, alive: bool, now: Option<&Picked>) -> Option<usize> {
        let had = before.and_then(|p| p.copy.as_ref());
        let has = now.and_then(|p| p.copy.as_ref());
        match (had, has) {
            (_, None) if before.is_some() && !alive => Some(0),
            (Some(_), None) => Some(1),
            (None, Some(_)) => Some(2),
            (Some(a), Some(b)) if !std::sync::Arc::ptr_eq(&a.0, &b.0) => Some(3),
            (Some(a), Some(b)) if (a.1, a.2) != (b.1, b.2) => Some(4),
            _ => None,
        }
    }
}

/// `ranges` in order, those that meet joined.
fn joined(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

/// Whether one of the ranges of [`joined`] meets `[start, end)`.
fn meets(joined: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    // The first that ends past `start`: they are apart, so in order by
    // their ends too.
    let k = joined.partition_point(|r| r.1 <= start);
    joined.get(k).is_some_and(|r| r.0 < end)
}
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Marks the last traced draw as not run on the host.
#[cfg(feature = "diagnostics")]
fn dropped(pipeline: usize) {
    crate::pipeline::note_drop(pipeline as This);
    if let Some(last) = FRAME.lock().unwrap_or_else(|e| e.into_inner()).last_mut() {
        last.push_str(" DROPPED");
    }
}

static DISPATCHED_SHARDED: ShardedCounter = ShardedCounter::new();

#[inline]
fn count_dispatched() {
    {
        DISPATCHED_SHARDED.inc();
    }
}

pub(crate) fn dispatched() -> u64 {
    {
        DISPATCHED_SHARDED.sum()
    }
}

/// The host address of a root constant buffer view: its buffer's host
/// copy, or for a constant buffer not 256-byte aligned there (the console
/// needs 16) a copy in upload memory.
/// shortcut: a root view has no size; constant buffers are taken as 64 KiB
/// (cut at their buffer's end).
///
/// `size`: what the engine's setter stored for the view (0: nothing).
fn root_view_cacheable(list: &HostList, memo: &mut Memo, address: u64, size: u64) -> (Option<u64>, bool) {
    // A root view at a null address: a buffer of zeros, what a null view
    // reads, and no copy of the memory from 0 on.
    if crate::shadow::in_null_page(address) {
        return (crate::shadow::zeros(), false);
    }
    if draw_fed_shadow_borrow_opt_enabled() {
        let Some(shadow) = memo.find_ref(address, 1, Asker::RootCbv) else {
            return (None, false);
        };
        let len = shadow.left(address).min(1 << 16);
        let gpu = shadow.gpu(address);
        let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
        if gpu % 256 == 0 {
            shadow.refresh(list, address, len, ask);
            return (Some(gpu), !shadow.has_uploaded());
        }
        if shadow.owned() {
            shadow.refresh(list, address, len, ask);
            if let Some(gpu) = list.card_constants(shadow, address, len) {
                note_card_constant(6);
                return (Some(gpu), false);
            }
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
        }
        let Some((gpu, to)) = list.scratch(len) else {
            return (None, false);
        };
        list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
        return (Some(gpu), false);
    }
    let Some(shadow) = memo.find_ref(address, 1, Asker::RootCbv) else {
        return (None, false);
    };
    let len = shadow.left(address).min(1 << 16);
    let gpu = shadow.gpu(address);
    // Who asks: with the engine's size, it is what the reader may read.
    let ask = if size != 0 { Ask::sized(Who::RootCbv, size) } else { Ask::sizeless(Who::RootCbv) };
    if gpu % 256 == 0 {
        shadow.refresh(list, address, len, ask);
        return (Some(gpu), !shadow.has_uploaded());
    }
    // Memory the GPU owns: from its host copy, on the card where the list
    // stands.
    if shadow.owned() {
        shadow.refresh(list, address, len, ask);
        if let Some(gpu) = list.card_constants(shadow, address, len) {
            note_card_constant(6);
            return (Some(gpu), false);
        }
        crate::regions::refused(crate::regions::Refused::Constants, address as usize, len as usize);
    }
    let Some((gpu, to)) = list.scratch(len) else {
        return (None, false);
    };
    list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillRoot);
    (Some(gpu), false)
}

/// The user-data dword `USER_VIEW_BIAS` of the root view at `slot` of
/// `roots`: the bytes it begins past 16 in the host copy `find` gives for
/// its address (`State::root_uav`, `State::root_srv`), or in a block
/// of `blocks` the list handed out (on 16 bytes in title memory and in the
/// list's upload memory alike).
/// shortcut: found again here, not taken from the list's slot.
/// Whether draw hot-path optimizations (`LARP_DRAW_HOTPATH_OPT=1`,
/// default ON; `=0` opt-out) are enabled:
/// - Uses cached `Shadow::gpu_base()` instead of per-draw `GetGPUVirtualAddress()` COM calls.
/// - Deduplicates `memo.find()` between `USER_VIEW_BIAS` and `root_srv` in `bind_with_ctx()`.
/// - Iterates set bits of `slots: u32` in `input_buffers_with_ctx()` without zeroing unused slots.
#[inline]
/// Whether fixed-function state deduplication (`LARP_DRAW_STATE_DEDUP_OPT=1`,
/// default ON; `=0` opt-out) is enabled: skips redundant D3D12 COM state-setter calls
/// (`IASetPrimitiveTopology`, `RSSetViewports`, `RSSetScissorRects`, `OMSetBlendFactor`,
/// `OMSetStencilRef`, `OMSetDepthBounds`) when values are bit-identical.
/// Whether zero-clone fed-heap/memo shadow borrowing (`LARP_DRAW_FED_SHADOW_BORROW_OPT=1`,
/// default ON; `=0` opt-out) is enabled.
const fn draw_fed_shadow_borrow_opt_enabled() -> bool {
    true
}

/// Whether deferred tablefill hashing (`LARP_TABLEFILL_DEFER_HASH_OPT=1`,
/// default ON; `=0` opt-out) is enabled: defers `tier_hash_mix` until after
/// `from_before_exact` / fast-carry checks.
#[inline]
const fn tablefill_defer_hash_opt_enabled() -> bool {
    true
}

/// Whether fast root-constants diffing & O(1) table-slot lookup
/// (`LARP_DRAW_CONSTANTS_FAST_OPT=1`, default ON; `=0` opt-out) is enabled.
#[inline]
const fn draw_constants_fast_opt_enabled() -> bool {
    true
}

#[inline]
fn tablefill_skip_carry_t1_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_TABLEFILL_SKIP_CARRY_T1").ok().as_deref().map(str::trim),
            Some("0" | "false" | "FALSE" | "off" | "OFF" | "no" | "NO")
        )
    })
}

fn view_bias_ref<'a>(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<&'a std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        let base = {
            s.gpu_base()
        };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Whether input-assembler & PSO-rebind dedup (`LARP_DRAW_IA_DEDUP_OPT=1`,
/// default ON; `=0` opt-out) is enabled: skips invalidating `input_vertex`,
/// `input_index`, and `cached_pso_*` when the title rebinds identical views or PSO.
const fn draw_ia_dedup_opt_enabled() -> bool {
    true
}

/// Whether render-target dedup (`LARP_DRAW_TARGET_DEDUP_OPT=1`, default ON;
/// `=0` opt-out) is enabled: skips `OMSetRenderTargets`, `host.rtv`/`host.dsv`, and
/// `read_cache.invalidate()` when both target handles and resolved `RtvRecord`s are
/// identical to the currently bound targets.
#[inline]
const fn draw_target_dedup_opt_enabled() -> bool {
    true
}

const fn draw_state_dedup_opt_enabled() -> bool {
    true
}

/// Whether per-list root SRV/CBV memoization + standing-input `used_by` skip
/// (`LARP_DRAW_ROOT_MEMO_OPT=1`, default ON; `=0` opt-out) is enabled.
#[inline]
const fn draw_root_memo_opt_enabled() -> bool {
    true
}

#[inline]
fn viewports_eq(a: &[D3D12_VIEWPORT], b: &[D3D12_VIEWPORT]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.TopLeftX.to_bits() == y.TopLeftX.to_bits()
                && x.TopLeftY.to_bits() == y.TopLeftY.to_bits()
                && x.Width.to_bits() == y.Width.to_bits()
                && x.Height.to_bits() == y.Height.to_bits()
                && x.MinDepth.to_bits() == y.MinDepth.to_bits()
                && x.MaxDepth.to_bits() == y.MaxDepth.to_bits()
        })
}

const fn draw_hotpath_opt_enabled() -> bool {
    true
}

fn view_bias(
    roots: &[Root],
    blocks: &[UploadBlock],
    slot: u8,
    find: impl FnOnce(u64) -> Option<std::sync::Arc<crate::shadow::Shadow>>,
) -> u32 {
    let Some(&Root::View(address, _)) = roots.get(usize::from(slot)) else {
        return 0;
    };
    if blocks.iter().any(|b| b.start <= address && address - b.start < b.len) {
        return (address & 15) as u32;
    }
    find(address).map_or(0, |s| {
        let base = {
            s.gpu_base()
        };
        ((s.gpu(address) - base) & 15) as u32
    })
}

/// Brings a root shader resource view at `address` in `shadow` up to date
/// for a draw: with a `size` from the engine's setter (`crate::rootsize`)
/// that many bytes, copied whole at submission with nothing asked of the
/// guards (`Shadow::refresh_exact`); without one `len` bytes from there,
/// as root views always were. Counted either way (diagnostics).
fn refresh_root_srv(list: &HostList, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: u64, size: u64, len: u64) {
    let left = shadow.left(address);
    if size != 0 {
        let len = size.min(left);
        #[cfg(feature = "diagnostics")]
        {
            crate::rootsize::used(false, address, size, len, left);
            crate::finals::view_bound(address as usize, len as usize);
        }
        shadow.refresh_exact(list, address, len, Ask::sized(Who::RootSrvSized, size));
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::rootsize::used(false, address, size, len, left);
    shadow.refresh(list, address, len, Ask::sizeless(Who::RootSrv));
}

/// Binds host address `gpu` as the root SRV at `param`, or with none the
/// buffer of zeros (`crate::shadow::zeros`): what a null view reads. False
/// if there is nothing to bind.
fn root_srv_at(sent: &mut Sent, list: &HostList, gpu: Option<u64>, param: u32, compute: bool) -> bool {
    let Some(gpu) = gpu.or_else(crate::shadow::zeros) else {
        return false;
    };
    // SAFETY: an open list; the address is in a buffer the list holds, or
    // in the buffer of zeros, which lives as long as the process.
    unsafe { sent.set(list, compute, param, Arg::Srv, gpu) };
    true
}

/// A kind of root argument a bind sends a host list ([`Sent`]).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Arg {
    Srv = 1,
    Cbv,
    Uav,
    Table,
    Constants,
}

/// Maximum D3D12 root parameter slots (a D3D12 root signature is capped at
/// 64 DWORDs total, so valid parameter indices are always in `0..64`).
const SENT_MAX_SLOTS: usize = 64;
/// Maximum inline 32-bit root constant banks per bind point (Graphics/Compute).
const SENT_MAX_CONST_BANKS: usize = 8;

/// Inline shadow storage for one root-constants parameter (up to 64 DWORDs).
#[derive(Clone, Copy)]
struct ConstBank {
    words: [u32; SENT_MAX_SLOTS],
    len: u8,
}

impl Default for ConstBank {
    #[inline]
    fn default() -> Self {
        Self {
            words: [0; SENT_MAX_SLOTS],
            len: 0,
        }
    }
}

/// Shadowed root arguments for one bind point (Graphics or Compute).
///
/// Uses inline fixed-size L1d-friendly SoA arrays with a 64-bit `valid_mask` for
/// O(1) bulk invalidation (`valid_mask = 0`) on root signature change or list
/// reset, with zero heap allocation and zero loop clearing.
struct SentSpace {
    valid_mask: u64,
    bank_assigned_mask: u64,
    kinds: [u8; SENT_MAX_SLOTS],
    values: [u64; SENT_MAX_SLOTS],
    const_banks: [ConstBank; SENT_MAX_CONST_BANKS],
    used_banks: u8,
}

impl Default for SentSpace {
    #[inline]
    fn default() -> Self {
        Self {
            valid_mask: 0,
            bank_assigned_mask: 0,
            kinds: [0; SENT_MAX_SLOTS],
            values: [0; SENT_MAX_SLOTS],
            const_banks: [ConstBank::default(); SENT_MAX_CONST_BANKS],
            used_banks: 0,
        }
    }
}

impl SentSpace {
    #[inline]
    fn clear(&mut self) {
        self.valid_mask = 0;
        self.bank_assigned_mask = 0;
        self.used_banks = 0;
    }

    #[inline]
    fn forget(&mut self, param: u32) {
        let idx = param as usize;
        if idx < SENT_MAX_SLOTS {
            self.valid_mask &= !(1u64 << idx);
        }
    }

    #[inline]
    fn words(&self, param: u32) -> Option<&[u32]> {
        let idx = param as usize;
        if idx >= SENT_MAX_SLOTS {
            return None;
        }
        let bit = 1u64 << idx;
        if (self.valid_mask & bit) != 0 && self.kinds[idx] == Arg::Constants as u8 {
            let bank = &self.const_banks[self.values[idx] as usize];
            return Some(&bank.words[..usize::from(bank.len)]);
        }
        None
    }

    #[inline]
    fn record_value(&mut self, param: u32, kind: Arg, value: u64) -> bool {
        let idx = param as usize;
        if idx >= SENT_MAX_SLOTS {
            return true;
        }
        let bit = 1u64 << idx;
        let k = kind as u8;
        if (self.valid_mask & bit) != 0 && self.kinds[idx] == k && self.values[idx] == value {
            return false;
        }
        self.kinds[idx] = k;
        self.values[idx] = value;
        self.valid_mask |= bit;
        self.bank_assigned_mask &= !bit;
        true
    }

    /// Compares `values` against the shadowed root constants at `param`,
    /// updates the shadow bank, and returns `Some((offset, count))` for the
    /// minimal contiguous dirty DWORD span `[offset..offset + count]` to emit,
    /// or `None` if the call can be elided completely.
    #[inline]
    fn record_constants(&mut self, param: u32, values: &[u32]) -> Option<(u32, u32)> {
        let len = values.len();
        if len == 0 {
            return None;
        }
        let idx = param as usize;
        if idx >= SENT_MAX_SLOTS || len > SENT_MAX_SLOTS {
            if idx < SENT_MAX_SLOTS {
                self.valid_mask &= !(1u64 << idx);
            }
            return Some((0, len as u32));
        }
        let bit = 1u64 << idx;
        if (self.valid_mask & bit) != 0 && self.kinds[idx] == Arg::Constants as u8 {
            let bank = &mut self.const_banks[self.values[idx] as usize];
            if usize::from(bank.len) == len {
                let old = &mut bank.words[..len];
                let mut first = 0;
                if draw_constants_fast_opt_enabled() && len >= 4 {
                    while first + 2 <= len {
                        let a = u64::from(old[first]) | (u64::from(old[first + 1]) << 32);
                        let b = u64::from(values[first]) | (u64::from(values[first + 1]) << 32);
                        if a != b {
                            if old[first] == values[first] {
                                first += 1;
                            }
                            break;
                        }
                        first += 2;
                    }
                    while first < len && old[first] == values[first] {
                        first += 1;
                    }
                } else {
                    while first < len && old[first] == values[first] {
                        first += 1;
                    }
                }
                if first == len {
                    return None;
                }
                let mut last = len - 1;
                if draw_constants_fast_opt_enabled() && last > first + 1 {
                    while last >= first + 2 {
                        let a = u64::from(old[last - 1]) | (u64::from(old[last]) << 32);
                        let b = u64::from(values[last - 1]) | (u64::from(values[last]) << 32);
                        if a != b {
                            if old[last] == values[last] {
                                last -= 1;
                            }
                            break;
                        }
                        last -= 2;
                    }
                    while last > first && old[last] == values[last] {
                        last -= 1;
                    }
                } else {
                    while last > first && old[last] == values[last] {
                        last -= 1;
                    }
                }
                old[first..=last].copy_from_slice(&values[first..=last]);
                return Some((first as u32, (last - first + 1) as u32));
            }
            bank.words[..len].copy_from_slice(values);
            bank.len = len as u8;
            return Some((0, len as u32));
        }

        let bank_idx = if (self.bank_assigned_mask & bit) != 0 {
            self.values[idx] as usize
        } else {
            let next = usize::from(self.used_banks);
            if next >= SENT_MAX_CONST_BANKS {
                self.valid_mask &= !bit;
                return Some((0, len as u32));
            }
            self.used_banks += 1;
            self.bank_assigned_mask |= bit;
            next
        };
        let bank = &mut self.const_banks[bank_idx];
        bank.words[..len].copy_from_slice(values);
        bank.len = len as u8;
        self.kinds[idx] = Arg::Constants as u8;
        self.values[idx] = bank_idx as u64;
        self.valid_mask |= bit;
        Some((0, len as u32))
    }
}

/// The root arguments the host list has, by bind point (graphics, compute)
/// and root parameter, as the binds sent them under the root signature set
/// there ([`State::host_roots`]): a bind sends an argument only if it is
/// another than the list has. A list keeps its root arguments from draw to
/// draw while the root signature stays, and vkd3d-proton does not compare
/// them: every set marks its parameter dirty, and the next draw sends the
/// driver what is dirty (the constants, the tables' offsets, the root
/// descriptors), equal or not.
///
/// Known from the root signature's set on ([`Sent::begin`]). Whatever else
/// sets root arguments on the list, a pass of the layer's, sets its own
/// root signature for them, after which the next bind sets the pipeline's
/// again (`State::host_compute_lost`, `State::set_again`). A dword written
/// alone into a block of constants leaves the block not known
/// ([`Sent::forget`]).
#[derive(Default)]
struct Sent {
    spaces: [SentSpace; 2],
}

impl Sent {
    /// Clears both Graphics and Compute root spaces in O(1) (`valid_mask = 0`).
    #[inline]
    fn clear(&mut self) {
        self.spaces[0].clear();
        self.spaces[1].clear();
    }

    /// A root signature was set at the bind point: none of its arguments is
    /// known. O(1) bulk clear via `valid_mask = 0`.
    #[inline]
    fn begin(&mut self, compute: bool) {
        self.spaces[usize::from(compute)].clear();
    }

    #[inline]
    fn forget(&mut self, compute: bool, param: u32) {
        self.spaces[usize::from(compute)].forget(param);
    }

    #[inline]
    fn words(&self, compute: bool, param: u32) -> Option<&[u32]> {
        self.spaces[usize::from(compute)].words(param)
    }

    #[inline]
    fn record_value(&mut self, compute: bool, param: u32, kind: Arg, value: u64) -> bool {
        self.spaces[usize::from(compute)].record_value(param, kind, value)
    }

    #[inline]
    fn record_constants(&mut self, compute: bool, param: u32, values: &[u32]) -> Option<(u32, u32)> {
        self.spaces[usize::from(compute)].record_constants(param, values)
    }

    /// Sets the view at address `value`, or the table at handle `value`, at
    /// root parameter `param`, unless the list has it there.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; the address is
    /// in memory that lives until the list has run, the handle in the bound
    /// heap.
    unsafe fn set(&mut self, list: &HostList, compute: bool, param: u32, kind: Arg, value: u64) {
        use crate::tablefill::{N, add};
        let table = kind == Arg::Table;
        if !self.record_value(compute, param, kind, value) {
            add(if table { N::RootTablesSame } else { N::RootViewsSame }, 1);
            return;
        }
        add(if table { N::RootTables } else { N::RootViews }, 1);
        let l = &list.list;
        // SAFETY: the caller's.
        unsafe {
            match (kind, compute) {
                (Arg::Srv, false) => l.SetGraphicsRootShaderResourceView(param, value),
                (Arg::Srv, true) => l.SetComputeRootShaderResourceView(param, value),
                (Arg::Cbv, false) => l.SetGraphicsRootConstantBufferView(param, value),
                (Arg::Cbv, true) => l.SetComputeRootConstantBufferView(param, value),
                (Arg::Uav, false) => l.SetGraphicsRootUnorderedAccessView(param, value),
                (Arg::Uav, true) => l.SetComputeRootUnorderedAccessView(param, value),
                (Arg::Table, false) => l.SetGraphicsRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Table, true) => l.SetComputeRootDescriptorTable(param, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value }),
                (Arg::Constants, _) => unreachable!("constants are set whole (Sent::constants)"),
            }
        }
    }

    /// Sets the constants `values`, the whole of root parameter `param`,
    /// unless the list has them there, trimming partial updates to the minimal
    /// contiguous dirty DWORD span `[offset..offset + count]`.
    ///
    /// # Safety
    /// An open list with the root signature of `param` set; `values` covers
    /// the parameter.
    unsafe fn constants(&mut self, list: &HostList, compute: bool, param: u32, values: &[u32]) {
        use crate::tablefill::{N, add};
        let Some((offset, count)) = self.record_constants(compute, param, values) else {
            if !values.is_empty() {
                add(N::RootConstantsSame, 1);
            }
            return;
        };
        add(N::RootConstants, 1);
        let l = &list.list;
        // SAFETY: the caller's; `offset + count <= values.len()` by construction.
        unsafe {
            let ptr = values.as_ptr().add(offset as usize).cast();
            if compute {
                l.SetComputeRoot32BitConstants(param, count, ptr, offset);
            } else {
                l.SetGraphicsRoot32BitConstants(param, count, ptr, offset);
            }
        }
    }
}

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        self.clear();
        self.pipeline = pipeline as usize;
    }

    /// What dropping it and taking `State::default()` did, keeping the
    /// containers' capacity (`crate::host::Reuse`): the dynamic slots given
    /// back first, as [`Drop`] does, then each field in the order of its
    /// declaration, the order they were dropped in (what the slots showed,
    /// `held`, the state's place in the order of lists and the root slots'
    /// copies, goes after the slots).
    pub(crate) fn clear(&mut self) {
        use crate::host::Reuse;
        let State {
            hud_radar_group,
            pipeline,
            cached_pso_key,
            cached_pso_ptr,
            cached_pso_kind,
            heaps,
            heap_bounds,
            graphics,
            compute,
            vertex,
            vertex_dirty,
            index,
            targets,
            depth,
            targets_key,
            depth_state,
            targets_noted,
            topology,
            topology_set,
            target_handles,
            depth_handle,
            targets_set,
            target_views,
            depth_view,
            viewports,
            scissors,
            blend,
            stencil,
            depth_bounds,
            quad_mask,
            quad_classed,
            quad_bits,
            #[cfg(feature = "diagnostics")]
            quad_unused,
            #[cfg(feature = "diagnostics")]
            views,
            host_pipeline,
            host_roots,
            sent,
            host_heaps,
            heap_tables,
            dynamic,
            held,
            live,
            seen,
            root_uav_slots,
            table_slots,
            persistent,
            built_pool,
            built_epoch,
            lent,
            singles,
            list_views,
            read_cache,
            tables_gone,
            upload_blocks,
            part,
            scratch,
            memo,
            input_vertex,
            input_index,
            input_copies,
            last_indirect_sig: _,
            root_view_cache: _,
            bind_gen,
            dirty_roots,
            last_bound,
        } = self;
        for &(heap, first, n) in dynamic.iter() {
            crate::descriptor::release_dynamic(heap, first, n);
        }
        *hud_radar_group = 0;
        *pipeline = 0;
        *cached_pso_key = 0;
        *cached_pso_ptr = 0;
        *cached_pso_kind = 0;
        *heaps = [0; 2];
        *heap_bounds = [(0, 0); 2];
        graphics.reuse();
        compute.reuse();
        *vertex = [VertexView::default(); 32];
        *vertex_dirty = 0;
        *index = IndexView::default();
        targets.reuse();
        *depth = 0;
        *targets_key = 0;
        *depth_state = 0;
        *targets_noted = None;
        *topology = 0;
        *topology_set = false;
        target_handles.reuse();
        *depth_handle = 0;
        *targets_set = false;
        target_views.reuse();
        *depth_view = None;
        viewports.reuse();
        scissors.reuse();
        *blend = None;
        *stencil = None;
        *depth_bounds = None;
        *quad_mask = None;
        *quad_classed = None;
        *quad_bits = 0;
        #[cfg(feature = "diagnostics")]
        {
            *quad_unused = false;
        }
        #[cfg(feature = "diagnostics")]
        views.reuse();
        *host_pipeline = 0;
        *host_roots = [0; 2];
        sent.clear();
        *host_heaps = [0; 2];
        *heap_tables = [(0, [0; 2], 0); 2];
        dynamic.reuse();
        held.reuse();
        live.end();
        seen.clear();
        root_uav_slots.reuse();
        // (Kept with bounded vectors' room: a list reset forgets them.)
        table_slots.iter_mut().flatten().for_each(SlotTable::forget);
        for (_, mut b) in persistent.drain() {
            b.reuse();
            if built_pool.len() < BUILT_POOL_MOST {
                built_pool.push(b);
            }
        }
        persistent.reuse();
        *built_epoch = built_epoch.wrapping_add(1);
        if let Some(b) = lent.as_mut() {
            b.reuse();
        }
        singles.0 = 0;
        singles.1.reuse();
        list_views.reuse();
        read_cache.invalidate();
        *tables_gone = false;
        upload_blocks.reuse();
        *part = 0;
        scratch.clear();
        memo.clear();
        *input_vertex = None;
        *input_index = None;
        input_copies.reuse();
        *bind_gen = 0;
        *dirty_roots = 0;
        {
            if let Some(b) = last_bound.as_deref_mut() {
                b.pso = 0;
            }
        }
    }

    #[inline(always)]
    fn clear_last_bound(&mut self) {
        {
            if let Some(b) = self.last_bound.as_deref_mut() {
                b.pso = 0;
            }
        }
    }

    #[inline(always)]
    fn invalidate_bind(&mut self, compute: bool) {
        if !compute {
            self.bind_gen = self.bind_gen.wrapping_add(1);
            self.dirty_roots = 0;
            self.clear_last_bound();
        }
    }

    #[inline(always)]
    fn invalidate_all_binds(&mut self) {
        self.bind_gen = self.bind_gen.wrapping_add(1);
        self.dirty_roots = 0;
        self.clear_last_bound();
    }

    #[inline]
    fn matches_last_bound(&self, list: &HostList, pso: usize) -> bool {
        let Some(prev) = self.last_bound.as_deref() else {
            return false;
        };
        // Short-circuit on local fields first (0 atomic loads on PSO/table/quad change).
        if prev.pso != pso || prev.bind_gen != self.bind_gen || prev.quad_bits != self.quad_bits {
            return false;
        }
        prev.refresh == list.refresh_key()
            && prev.textures == list.texture_writes()
            && prev.stage_seq == crate::descriptor::stage::seq()
            && prev.ended == crate::descriptor::ended_count()
            && prev.opened == crate::bufobj::opened()
            && prev.list_bind == list.bind_epoch()
            && prev.frame == crate::frame::current()
    }

    #[inline]
    fn bound_key(&self, list: &HostList, pso: usize) -> BoundKey {
        BoundKey {
            pso,
            bind_gen: self.bind_gen,
            refresh: list.refresh_key(),
            textures: list.texture_writes(),
            stage_seq: crate::descriptor::stage::seq(),
            ended: crate::descriptor::ended_count(),
            opened: crate::bufobj::opened(),
            list_bind: list.bind_epoch(),
            frame: crate::frame::current(),
            quad_bits: self.quad_bits,
        }
    }

    #[inline]
    fn store_last_bound(&mut self, key: BoundKey) {
        if let Some(b) = &mut self.last_bound {
            **b = key;
        } else {
            self.last_bound = Some(Box::new(key));
        }
    }

    /// The list handed `[at, at + len)` out to the title (`list.rs`,
    /// `allocate_upload`).
    pub(crate) fn upload_block(&mut self, at: u64, len: u64) {
        self.invalidate_all_binds();
        if len > 0 {
            self.upload_blocks.push(UploadBlock { start: at, len, copy: None });
        }
    }

    /// Whether `address` lies in a block the list handed out.
    fn in_upload_block(&self, address: u64) -> bool {
        self.upload_blocks.iter().any(|b| b.start <= address && address - b.start < b.len)
    }

    /// For a root view at `address` inside a block the list handed out:
    /// the buffer of `list`'s upload memory that holds the block's bytes,
    /// the offset of `address` there, its host GPU address and the bytes
    /// of the block from there on. The bytes are filled when the list is
    /// submitted, once per block and host list.
    fn upload_view(&mut self, list: &HostList, address: u64) -> Option<(ID3D12Resource, u64, u64, u64)> {
        let block = self.upload_blocks.iter_mut().find(|b| b.start <= address && address - b.start < b.len)?;
        if block.copy.is_none() {
            let (buffer, offset, gpu, to) = list.scratch_view(block.len)?;
            list.defer_fill(to, block.start as *const u8, block.len as usize, crate::host::StepFrom::FillUpload);
            block.copy = Some((buffer.to_owned(), offset, gpu));
        }
        let (buffer, offset, gpu) = block.copy.as_ref()?;
        let into = address - block.start;
        #[cfg(feature = "diagnostics")]
        {
            UPLOAD_VIEWS[0].fetch_add(1, Ordering::Relaxed);
            UPLOAD_VIEWS[1].fetch_add(block.len - into, Ordering::Relaxed);
        }
        Some((buffer.clone(), offset + into, gpu + into, block.len - into))
    }

    /// The title's topology; console-only ones become host lists (see
    /// [`crate::primitive`]).
    pub(crate) fn set_topology(&mut self, list: &HostList, topology: u32) {
        if draw_state_dedup_opt_enabled() && self.topology_set && self.topology == topology {
            return;
        }
        self.topology = topology;
        self.topology_set = true;
        let host = match topology {
            RECTANGLES => 4,
            TRIANGLE_FAN | LINE_LOOP | QUADS | QUAD_STRIP => {
                once!(topology, "topology: a console topology is drawn as a triangle list");
                4
            }
            t => t,
        };
        // SAFETY: an open list.
        unsafe {
            list.list
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(host as i32))
        };
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        let next = pipeline as usize;
        if draw_ia_dedup_opt_enabled() && self.pipeline == next && self.quad_mask.is_none() {
            #[cfg(feature = "diagnostics")]
            if std::mem::take(&mut self.quad_unused) {
                quad_count(QuadN::ResetUnused, 1);
            }
            return;
        }
        self.pipeline = next;
        self.cached_pso_key = 0;
        self.cached_pso_ptr = 0;
        self.cached_pso_kind = 0;
        // A pipeline set puts its own sample mask back on the four pixels of
        // the quad.
        #[cfg(feature = "diagnostics")]
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::ResetUnused, 1);
        }
        self.quad_mask = None;
        self.quad_classed = None;
    }

    /// The title's quad sample mask (slot 142, vt+0x470): sixteen bits of
    /// sample enables for each pixel of a 2 x 2 quad, from the low bits up the
    /// pixels at (x even, y even), (x odd, y even), (x even, y odd) and (x odd,
    /// y odd) of the window. In place of the pipeline's sample mask until the
    /// next pipeline set. (The order of the four is inferred from the
    /// hardware's layout of these masks, not read in code.)
    pub(crate) fn set_quad_mask(&mut self, mask: u64) {
        if !draw_skip_redundant_opt_enabled() || self.quad_mask != Some(mask) {
            self.invalidate_bind(false);
            self.quad_mask = Some(mask);
            self.quad_classed = None;
            self.cached_pso_key = 0;
            self.cached_pso_ptr = 0;
            self.cached_pso_kind = 0;
        }
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Set, 1);
            if mask != u64::MAX {
                quad_count(QuadN::SetOther, 1);
                self.quad_unused = true;
            }
            quad_value_seen(mask);
        }
    }

    /// What the quad sample mask does to a draw with `p`.
    fn quad_class(&mut self, p: &HostPipeline) -> Quad {
        let Some(mask) = self.quad_mask else {
            return Quad::Whole;
        };
        // The mask and the pipeline's samples and sample mask say it all: kept
        // until the title sets either.
        let key = std::ptr::from_ref(p) as usize;
        if let Some((k, class)) = self.quad_classed
            && k == key
        {
            return class;
        }
        let class = Self::quad_class_of(mask, p);
        self.quad_classed = Some((key, class));
        class
    }

    fn quad_class_of(mask: u64, p: &HostPipeline) -> Quad {
        // Only the target's samples count: bit 0 alone for one sample.
        let all = if p.samples >= 16 { 0xffff } else { (1u32 << p.samples) - 1 };
        let fields = [0, 1, 2, 3].map(|i| (mask >> (16 * i)) as u32 & all);
        if fields.iter().all(|&f| f == p.sample_mask & all) {
            return Quad::Whole;
        }
        let pixels = fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i);
        Quad::Pixels(pixels, fields.iter().any(|&f| f != 0 && f != all))
    }

    /// A draw with the bound pipeline whose quad sample mask enables no pixel
    /// and whose first stage stores nothing: it is not recorded (no pixel of
    /// it exists, and its vertices leave nothing behind).
    fn masked_out(&mut self) -> bool {
        if self.quad_mask.is_none() {
            return false;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let out = matches!(self.quad_class(p), Quad::Pixels(0, _))
            && !p.stages.first().is_some_and(|s| s.translated().stores || s.translated().stores_images);
        #[cfg(feature = "diagnostics")]
        if out {
            quad_count(QuadN::Skipped, 1);
            self.quad_used();
        }
        out
    }

    /// The host pipeline a draw with `p`, the bound pipeline's, runs with:
    /// its quad mask variant (`crate::pipeline::quad_pipeline`) when the quad
    /// sample mask leaves out pixels of the quad, with their bits for its
    /// pixel stage; `p` itself otherwise, and while the variant is being made
    /// or when it cannot be (drawn whole, as without the mask).
    fn quad_pipeline<'p>(&mut self, p: &'p HostPipeline) -> &'p HostPipeline {
        #[cfg(feature = "diagnostics")]
        if self.quad_mask.is_some() {
            self.quad_used();
        }
        let Quad::Pixels(pixels, _partial) = self.quad_class(p) else {
            return p;
        };
        #[cfg(feature = "diagnostics")]
        {
            quad_count(QuadN::Pixels0 as usize + pixels.count_ones() as usize, 1);
            if _partial {
                quad_count(QuadN::Partial, 1);
            }
        }
        match crate::pipeline::quad_pipeline(self.pipeline as This) {
            // (the same geometry stage, or none, as the draw was checked for)
            Some(v) if v.rects == p.rects && v.mesh == p.mesh => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Variant, 1);
                self.quad_bits = pixels;
                v
            }
            _ => {
                #[cfg(feature = "diagnostics")]
                quad_count(QuadN::Whole, 1);
                p
            }
        }
    }

    /// Diagnostics: a draw used the quad sample mask set last.
    #[cfg(feature = "diagnostics")]
    fn quad_used(&mut self) {
        if std::mem::take(&mut self.quad_unused) {
            quad_count(QuadN::UsedSets, 1);
        }
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        let mut next = [0usize; 2];
        let mut next_bounds = [(0u64, 0u64); 2];
        for &h in heaps {
            if !h.is_null() {
                let heap = crate::descriptor::heap(h);
                let idx = usize::from(heap.samplers());
                next[idx] = h as usize;
                next_bounds[idx] = (heap.start, heap.end());
            }
        }
        if draw_skip_redundant_opt_enabled() && next == self.heaps {
            return;
        }
        self.invalidate_all_binds();
        self.heaps = next;
        self.heap_bounds = next_bounds;
        self.heap_tables = Default::default();
        self.read_cache.invalidate();
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    /// The title binds the view table at `handle` at root parameter `slot`:
    /// the slot takes what describes it (`crate::tablefill`). A table the
    /// thread has just filled is a new table with that fill's layout,
    /// whatever the slot had. With no fill before it, the address the slot
    /// had last is the table it had (the title binds a table again with no
    /// fill only within the list it filled it in) and nothing changes;
    /// another address is a persistent table's or nothing described it,
    /// and a slot nothing described asks again at its next bind (the
    /// persistent tables are read once the title has made them).
    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        let noted = crate::tablefill::noted(handle);
        let s = slot as usize;
        let root_same = matches!(self.roots_ref(compute).get(s), Some(Root::Table(h)) if *h == handle);
        if set_table_fast_opt_enabled()
            && noted.is_none()
            && root_same
            && draw_skip_redundant_opt_enabled()
            && let Some(at) = self.table_slots[usize::from(compute)].get(s)
            && at.table == handle
            && at.described != Described::None
        {
            return;
        }
        let slots = &mut self.table_slots[usize::from(compute)];
        if slots.len() <= s {
            slots.resize_with(s + 1, SlotTable::default);
        }
        let at = &mut slots[s];
        let changed = noted.is_some() || at.table != handle || at.described == Described::None || !root_same;
        if let Some(layout) = noted {
            if slot_table_alt_opt_enabled() && at.built.made && at.built.layout != layout {
                let alt = at.alt.get_or_insert_with(Default::default);
                std::mem::swap(&mut at.built, alt);
            }
            // (Whether the list of the fill before stands: a build from it.)
            at.built.prior = at.built.made;
            (at.table, at.described, at.built.made) = (handle, Described::Transient(layout), false);
        } else if at.table != handle || at.described == Described::None {
            (at.table, at.described, at.built.made) = (handle, crate::tablefill::unfilled(handle), false);
        }
        if !draw_skip_redundant_opt_enabled() || changed {
            self.invalidate_bind(compute);
            set(self.roots(compute), slot, Root::Table(handle));
        }
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64, size: u64) {
        if !compute && slot < 64 {
            self.dirty_roots |= 1u64 << slot;
        } else {
            self.invalidate_bind(compute);
        }
        set(self.roots(compute), slot, Root::View(address, size));
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        if !compute && slot < 64 {
            self.dirty_roots |= 1u64 << slot;
        } else {
            self.invalidate_bind(compute);
        }
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    pub(crate) fn set_vertex_buffers(&mut self, start: u32, views: &[VertexView]) {
        let dedup = draw_ia_dedup_opt_enabled();
        let mut changed = !dedup;
        let empty = VertexView::default();
        for (i, v) in views.iter().enumerate() {
            let idx = start as usize + i;
            if let Some(slot) = self.vertex.get_mut(idx) {
                if dedup && *slot == *v {
                    continue;
                }
                changed = true;
                *slot = *v;
                if idx < 32 {
                    if *v == empty {
                        self.vertex_dirty &= !(1u32 << idx);
                    } else {
                        self.vertex_dirty |= 1u32 << idx;
                    }
                }
            }
        }
        if changed {
            self.input_vertex = None;
        }
    }

    pub(crate) fn clear_vertex_buffers(&mut self, start: u32, count: u32) {
        if prepare_pipe_opt_enabled() {
            if start < 32 && count > 0 {
                let end = (start as usize).saturating_add(count as usize).min(32);
                let width = end - start as usize;
                let range_mask = if width == 32 { u32::MAX } else { ((1u32 << width) - 1) << start };
                let mut m = self.vertex_dirty & range_mask;
                if m != 0 {
                    let empty = VertexView::default();
                    self.vertex_dirty &= !m;
                    self.input_vertex = None;
                    while m != 0 {
                        let i = m.trailing_zeros() as usize;
                        m &= m - 1;
                        self.vertex[i] = empty;
                    }
                }
            }
            return;
        }
        self.input_vertex = None;
        let empty = VertexView::default();
        for (i, slot) in self.vertex.iter_mut().enumerate().skip(start as usize).take(count as usize) {
            *slot = empty;
            if i < 32 {
                self.vertex_dirty &= !(1u32 << i);
            }
        }
    }

    pub(crate) fn set_index_buffer(&mut self, view: Option<&IndexView>) {
        let next = view.copied().unwrap_or_default();
        if draw_ia_dedup_opt_enabled() && self.index == next {
            return;
        }
        self.input_index = None;
        self.index = next;
    }

    /// Render targets and depth, set on the host list at once.
    pub(crate) fn set_targets(&mut self, list: &HostList, handles: &[u64], depth: u64) {
        self.invalidate_bind(false);
        if crate::host::host().is_none() {
            return;
        }
        if draw_target_dedup_opt_enabled()
            && self.targets_set
            && self.depth_handle == depth
            && self.target_handles.as_slice() == handles
            && handles.len() <= 8
        {
            let next_depth = crate::descriptor::dsv_record(depth);
            if next_depth == self.depth_view {
                let mut same = true;
                let mut rtv_idx = 0usize;
                for &h in handles {
                    if let Some(rec) = crate::descriptor::rtv_record(h) {
                        if self.target_views.get(rtv_idx) != Some(&rec) {
                            same = false;
                            break;
                        }
                        rtv_idx += 1;
                    }
                }
                if same && rtv_idx == self.target_views.len() {
                    return;
                }
            }
        }
        self.target_handles.clear();
        self.target_handles.extend_from_slice(handles);
        self.depth_handle = depth;
        self.targets_set = true;
        self.target_views.clear();
        for &h in handles {
            match crate::descriptor::rtv_record(h) {
                Some(record) => self.target_views.push(record),
                None => once!(
                    handle = format_args!("{h:#x}"),
                    "render target: no recorded view"
                ),
            }
        }
        self.depth_view = crate::descriptor::dsv_record(depth);
        if self.depth_view.is_some_and(|record| crate::resource::depth_and_unordered(record.resource)) {
            crate::resource::DEPTH_UNORDERED[1].fetch_add(1, Ordering::Relaxed);
        }
        self.targets_viewed(list);
    }

    /// The targets the title set last, set on `list`: host views of the
    /// views its handles named then.
    fn targets_viewed(&mut self, list: &HostList) {
        let Some(host) = crate::host::host() else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        self.targets_noted = None;
        self.read_cache.invalidate();
        self.targets.clear();
        let mut rtvs = std::mem::take(&mut self.scratch.rtvs);
        rtvs.clear();
        for record in &self.target_views {
            let Some(texture) = crate::resource::host_resource(record.resource) else {
                // A typed null view (or a target without a host copy) still
                // takes its slot: left out, the next live target would move
                // into it and the pixel shader's outputs reach the wrong
                // targets.
                // shortcut: a view without a description or a format has no
                // null view to stand for it and is left out, as before.
                let null = record
                    .desc()
                    .filter(|d| d.Format.0 != 0 && d.ViewDimension.0 != 0);
                if let Some(desc) = null {
                    rtvs.push(host.rtv(rtvs.len() as u32, None, Some(&desc)));
                }
                continue;
            };
            self.targets.push(record.resource as usize);
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            rtvs.push(host.rtv(rtvs.len() as u32, Some(texture), record.desc().as_ref()));
        }
        self.depth = 0;
        self.depth_state = DEPTH_WRITE;
        let dsv = self.depth_view.and_then(|record| {
            let texture = crate::resource::host_resource(record.resource)?;
            self.depth = record.resource as usize;
            self.depth_state = depth_state(texture, record.depth_desc().as_ref());
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(record.resource);
            Some(host.dsv(texture, record.depth_desc().as_ref()))
        });
        self.targets_key = self.targets.iter().fold(self.depth as u64, |key, &t| key.rotate_left(17) ^ t as u64) << 2 | 2;
        // SAFETY: an open list; the views were just made.
        unsafe {
            list.list.OMSetRenderTargets(
                rtvs.len() as u32,
                (!rtvs.is_empty()).then_some(rtvs.as_ptr()),
                false,
                dsv.as_ref().map(std::ptr::from_ref),
            )
        };
        self.scratch.rtvs = rtvs;
    }

    /// The bound targets for a zone's name (`crate::cardzones`): the size
    /// of the first one's texture (the depth texture's with none), and how
    /// many there are.
    fn targets_name(&self) -> std::borrow::Cow<'static, str> {
        let first = self.targets.first().copied().or((self.depth != 0).then_some(self.depth));
        let Some(texture) = first.and_then(|t| crate::resource::host_resource(t as crate::object::This)) else {
            return "draws, no target".into();
        };
        // SAFETY: a live host texture.
        let desc = unsafe { texture.GetDesc() };
        let depth = if self.depth != 0 { " and depth" } else { "" };
        match self.targets.len() {
            0 => format!("draws {}x{}, depth only", desc.Width, desc.Height).into(),
            1 => format!("draws {}x{}, 1 target{depth}", desc.Width, desc.Height).into(),
            n => format!("draws {}x{}, {n} targets{depth}", desc.Width, desc.Height).into(),
        }
    }

    /// Viewports, scissors, the blend factor and the stencil reference: set
    /// on the host list at once, and kept for [`State::replay`].
    pub(crate) fn set_viewports(&mut self, list: &HostList, viewports: &[D3D12_VIEWPORT]) {
        if draw_state_dedup_opt_enabled() && !self.viewports.is_empty() && viewports_eq(&self.viewports, viewports) {
            return;
        }
        self.viewports.clear();
        self.viewports.extend_from_slice(viewports);
        crate::draw::viewports(list, viewports);
    }

    pub(crate) fn set_scissors(&mut self, list: &HostList, rects: &[RECT]) {
        if draw_state_dedup_opt_enabled() && !self.scissors.is_empty() && self.scissors.as_slice() == rects {
            return;
        }
        self.scissors.clear();
        self.scissors.extend_from_slice(rects);
        crate::draw::scissors(list, rects);
    }

    pub(crate) fn set_blend_factor(&mut self, list: &HostList, factor: Option<&[f32; 4]>) {
        if draw_state_dedup_opt_enabled()
            && let (Some(prev), Some(next)) = (self.blend, factor)
            && prev[0].to_bits() == next[0].to_bits()
            && prev[1].to_bits() == next[1].to_bits()
            && prev[2].to_bits() == next[2].to_bits()
            && prev[3].to_bits() == next[3].to_bits()
        {
            return;
        }
        self.blend = factor.copied();
        crate::draw::blend_factor(list, factor);
    }

    pub(crate) fn set_stencil_ref(&mut self, list: &HostList, reference: u32) {
        if draw_state_dedup_opt_enabled() && self.stencil == Some(reference) {
            return;
        }
        self.stencil = Some(reference);
        crate::draw::stencil_ref(list, reference);
    }

    pub(crate) fn set_depth_bounds(&mut self, list: &HostList, min: f32, max: f32) {
        if draw_state_dedup_opt_enabled()
            && let Some([pmin, pmax]) = self.depth_bounds
            && pmin.to_bits() == min.to_bits()
            && pmax.to_bits() == max.to_bits()
        {
            return;
        }
        self.depth_bounds = Some([min, max]);
        crate::draw::depth_bounds(list, min, max);
    }

    /// Work of the layer's recorded on the host list set its own compute root signature and
    /// pipeline (`crate::rt`): the next dispatch sets the title's again.
    pub(crate) fn host_compute_lost(&mut self) {
        self.invalidate_all_binds();
        self.host_pipeline = 0;
        self.host_roots[1] = 0;
    }

    /// `list` is a new host list that continues the title's list (it was
    /// cut at a wait for a memory value, `crate::list::cut`): a new host
    /// list has nothing set, so what the title set so far is set again.
    /// The pipeline, the root signatures and the heaps are set by the next
    /// draw or dispatch (`bind`, which is told here that the host list has
    /// none); root arguments, vertex and index buffers are set by every
    /// draw anyway. The dynamic descriptor slots and the lists that name
    /// them stay: the parts before the cut have not run yet, and they are
    /// given back when the title's list has run or is reset.
    pub(crate) fn replay(&mut self, list: &HostList) {
        self.invalidate_all_binds();
        crate::cardzones::own(list, crate::cardzones::START);
        self.part += 1;
        for block in &mut self.upload_blocks {
            block.copy = None;
        }
        self.set_again(list);
    }

    /// Something not of ours recorded into `list` and left it in a state of
    /// its own (NGX, `crate::dlss`): as for a new list ([`Self::replay`]),
    /// the next draw or dispatch sets the heaps, root signatures and
    /// pipeline, and the fixed-function state the title set is set again.
    pub(crate) fn after_foreign(&mut self, list: &HostList) {
        self.set_again(list);
    }

    /// The host list has none of the state the title set: the pipeline, root
    /// signatures and heaps are set by the next bind, the rest here.
    fn set_again(&mut self, list: &HostList) {
        self.host_pipeline = 0;
        self.host_roots = [0; 2];
        self.host_heaps = [0; 2];
        self.input_vertex = None;
        self.input_index = None;
        self.read_cache.invalidate();
        self.root_view_cache.invalidate();
        if self.topology_set {
            self.topology_set = false;
            self.set_topology(list, self.topology);
        }
        if self.targets_set {
            self.targets_viewed(list);
        } else {
            // The title set none: none of ours stays set (the depth target
            // of the pass that draws a twin into its depth plane).
            // SAFETY: an open list.
            unsafe { list.list.OMSetRenderTargets(0, None, false, None) };
        }
        if !self.viewports.is_empty() {
            crate::draw::viewports(list, &self.viewports);
        }
        if !self.scissors.is_empty() {
            let rects = std::mem::take(&mut self.scissors);
            self.set_scissors(list, &rects);
        }
        if let Some(factor) = self.blend {
            crate::draw::blend_factor(list, Some(&factor));
        }
        if let Some(reference) = self.stencil {
            crate::draw::stencil_ref(list, reference);
        }
        if let Some([min, max]) = self.depth_bounds {
            crate::draw::depth_bounds(list, min, max);
        }
    }

    /// The user-data value of a root argument, as translated shaders read
    /// it: a table's byte offset in its heap, a constant's value.
    #[inline]
    fn user_value(&self, compute: bool, slot: u8, root: RootType, dword: u32) -> u32 {
        match (self.roots_ref(compute).get(usize::from(slot)), root) {
            (Some(Root::Table(handle)), RootType::Table) => {
                let h = *handle;
                if draw_fast_user_value_opt_enabled() {
                    let (s0, e0) = self.heap_bounds[0];
                    if h >= s0 && h < e0 {
                        return (h - s0) as u32;
                    }
                    let (s1, e1) = self.heap_bounds[1];
                    if h >= s1 && h < e1 {
                        return (h - s1) as u32;
                    }
                    once!(
                        handle = format_args!("{handle:#x}"),
                        "descriptor table: outside the bound heaps, read as 0"
                    );
                    return 0;
                }
                match self.heap_of(h) {
                    Some(heap) => (h - heap.start) as u32,
                    None => {
                        once!(
                            handle = format_args!("{handle:#x}"),
                            "descriptor table: outside the bound heaps, read as 0"
                        );
                        0
                    }
                }
            }
            (Some(Root::Constants(c)), RootType::Constants) => {
                c.get(dword as usize).copied().unwrap_or(0)
            }
            // The host's own ([`Self::host_word`]): no root argument.
            (_, RootType::Other(_)) => 0,
            _ => {
                once!(
                    slot,
                    ?root,
                    "root argument: a shader reads one the title did not set, it reads 0"
                );
                0
            }
        }
    }

    /// The title address of the ray-tracing structure the view at dword `dword` of the
    /// descriptor table of root parameter `slot` names (`crate::bvh::structure_view`).
    fn structure_view_address(&self, compute: bool, slot: u8, dword: u32) -> Option<u64> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
            return None;
        };
        crate::descriptor::view(table + u64::from(dword) * 4).as_ref().and_then(crate::bvh::structure_view)
    }

    /// A user-data dword the host computes for a translated shader
    /// (`larp_shader::emit::USER_MEMORY_BASE`, `USER_VIEW_ADDRESS`).
    fn host_word(
        &self,
        compute: bool,
        kind: u32,
        slot: u8,
        dword: u32,
        memory: Option<&crate::memory::Ready>,
    ) -> u32 {
        use larp_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK, USER_VIEW_ADDRESS, USER_VIEW_BIAS,
        };
        // Set between the parts of a large dispatch (`group_base`).
        if kind == USER_GROUP_BASE {
            return 0;
        }
        // The pixels of the quad the draw enables ([`State::quad_pipeline`]).
        if kind == USER_QUAD_MASK {
            return self.quad_bits;
        }
        if kind == USER_MEMORY_BASE {
            return memory.map_or(0, |m| m.base);
        }
        if kind == USER_VIEW_BIAS {
            // ([`view_bias`]; a bind takes it with the list's memo,
            // `State::bind`.)
            return view_bias(self.roots_ref(compute), &self.upload_blocks, slot, |a| {
                crate::descriptor::host::find_in_list(a, 1)
            });
        }
        if kind.wrapping_sub(larp_shader::emit::sites::USER_RTAS) < u32::from(larp_shader::emit::sites::RTAS_VIEWS) {
            // The host structure view a ray query traces (`bind` binds it); the shader
            // does not read the dword.
            return 0;
        }
        if kind != USER_VIEW_ADDRESS && kind != USER_VIEW_ADDRESS + 1 {
            once!(kind, "host value: a shader reads one this build does not know, it reads 0");
            return 0;
        }
        // The title address of the buffer view at that dword of the table,
        // or of the ray-tracing structure a view names (the passes that walk
        // structures read the view's address dwords as numbers).
        let view = match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        let address = view
            .as_ref()
            .and_then(|view| {
                crate::descriptor::host::buffer_range(view)
                    .map(|range| range.0)
                    .or_else(|| crate::bvh::structure_view(view))
            })
            .unwrap_or(0);
        if address == 0 {
            once!(slot, dword, view = ?view, "buffer view address: a shader takes it of a view that is not there, it reads 0");
        }
        if kind == USER_VIEW_ADDRESS {
            address as u32
        } else {
            (address >> 32) as u32
        }
    }

    /// For a shader that reads title memory by address
    /// ([`crate::memory`]): its directory, fault notes and view slots,
    /// with the pages of the root views the list has set made ready.
    fn memory_ready(
        &mut self,
        list: &HostList,
        compute: bool,
        writes: bool,
    ) -> Option<crate::memory::Ready> {
        let heap = match self.heaps[0] {
            0 => None,
            h => crate::descriptor::heap(h as This).host(),
        }?;
        let mut addresses = std::mem::take(&mut self.scratch.addresses);
        let mut constants = std::mem::take(&mut self.scratch.constants);
        addresses.clear();
        constants.clear();
        for root in self.roots_ref(compute) {
            match root {
                Root::View(address, _) => addresses.push(*address),
                Root::Constants(values) => constants.extend_from_slice(values),
                _ => {}
            }
        }
        let ready = crate::memory::ready(list, heap, &addresses, &constants, writes);
        self.scratch.addresses = addresses;
        self.scratch.constants = constants;
        ready
    }

    /// The bound heap holding `handle`.
    fn heap_of(&self, handle: u64) -> Option<&'static crate::descriptor::Heap> {
        self.heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| h.index(handle).is_some())
    }

    /// Brings the host list up to date for a draw; false if the draw cannot
    /// run on the host.
    fn prepare(&mut self, list: &HostList, indexed: bool) -> bool {
        self.prepare_for(list, indexed, false)
    }

    /// As [`State::prepare`], for draws (`mesh` false) or mesh dispatches.
    fn prepare_for(&mut self, list: &HostList, indexed: bool, mesh: bool) -> bool {
        let want_kind = u8::from(mesh);
        let p: &HostPipeline = if draw_pso_cache_opt_enabled()
            && self.quad_mask.is_none()
            && self.pipeline != 0
            && self.pipeline == self.cached_pso_key
            && self.cached_pso_ptr != 0
            && self.cached_pso_kind == want_kind
        {
            // SAFETY: `cached_pso_ptr` points into `Pending::made`'s `OnceLock`
            // for `self.pipeline` (kept alive by the title while bound on this
            // command list) and is cleared on `clear()`/`reset()`, `set_pipeline()`,
            // and `set_quad_mask()`.
            unsafe { &*(self.cached_pso_ptr as *const HostPipeline) }
        } else {
            if crate::pipeline::is_skipped(self.pipeline as This) {
                return false;
            }
            let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
                return false;
            };
            if p.compute || p.mesh != mesh {
                once!(mesh, "draw: a draw or mesh dispatch with another kind of pipeline is dropped");
                return false;
            }
            if p.rects && self.topology != RECTANGLES {
                // Its geometry stage would turn each triangle into a rectangle.
                once!("rectangle pipeline: drawn with another topology");
            }
            let p = self.quad_pipeline(p);
            if draw_pso_cache_opt_enabled() && self.quad_mask.is_none() {
                self.cached_pso_key = self.pipeline;
                self.cached_pso_ptr = std::ptr::from_ref(p) as usize;
                self.cached_pso_kind = want_kind;
            }
            p
        };
        {
            let mut shared = BindSharedCtx::default();
            if !self.bind_with_ctx(list, p, false, Some(&mut shared)) {
                return false;
            }
            if !self.input_buffers_with_ctx(list, p.slots, indexed, Some(&mut shared)) {
                return false;
            }
        }
        self.targets_used(list);
        #[cfg(feature = "diagnostics")]
        {
            use std::hash::{Hash, Hasher};
            let mut key = std::collections::hash_map::DefaultHasher::new();
            (&self.target_handles, self.depth_handle).hash(&mut key);
            crate::barriers::drawn(list, key.finish());
        }
        true
    }


    fn input_buffers_with_ctx(
        &mut self,
        list: &HostList,
        slots: u32,
        indexed: bool,
        shared_ctx: Option<&mut BindSharedCtx>,
    ) -> bool {
        let l = &list.list;
        // Before the finds: a change they do not see moves the count after.
        // Always read a fresh `stage::seq()` here: `bind_with_ctx` can bump it
        // mid-draw via `Shadow::gpu_writes` / `shadow::find` -> `stage::changed()`,
        // which must invalidate `input_vertex` / `input_index`.
        let stage_seq = crate::descriptor::stage::seq();
        let refresh_key = match shared_ctx {
            Some(shared) => shared.refresh_key(list),
            None => list.refresh_key(),
        };
        let at = (refresh_key, stage_seq, crate::frame::current());
        let vertex_key = (at.0, at.1, at.2, slots);
        let index_key = (at.0, at.1, at.2, 0);
        let vertex_stands = self.input_vertex == Some(vertex_key);
        let index_stands = !indexed || self.input_index == Some(index_key);
        // What stands: its copies' use noted.
        let root_memo_opt = draw_root_memo_opt_enabled();
        for (index, shadow, address, len) in &self.input_copies {
            let (stands, who) = if *index { (indexed && index_stands, Who::Index) } else { (vertex_stands, Who::Vertex) };
            if stands {
                // Non-uploaded static/fed copies were already noted on this exact
                // `(refresh_key, stage_seq, frame)` when recorded; only copies backed
                // by title buffer objects (`has_uploaded()`) can open a write lock mid-list.
                if root_memo_opt && !cfg!(feature = "diagnostics") && !shadow.has_uploaded() {
                    continue;
                }
                shadow.used_by(list, *address, *len, Ask::sized(who, *len));
            }
        }
        #[cfg(feature = "diagnostics")]
        INPUT_SETS[usize::from(vertex_stands && index_stands)].fetch_add(1, Ordering::Relaxed);
        if !vertex_stands {
            self.input_vertex = None;
            self.input_copies.retain(|c| c.0);
            // Whether every slot the layout reads got its host copy (one
            // without is asked again by the next draw).
            let mut whole = true;
            {
                if slots != 0 {
                    let count = 32 - slots.leading_zeros() as usize;
                    let mut views = [std::mem::MaybeUninit::<D3D12_VERTEX_BUFFER_VIEW>::uninit(); 32];
                    for v in &mut views[..count] {
                        v.write(D3D12_VERTEX_BUFFER_VIEW::default());
                    }
                    let mut rem = slots;
                    while rem != 0 {
                        let slot = rem.trailing_zeros() as usize;
                        rem &= rem - 1;
                        let v = self.vertex[slot];
                        if v.address == 0 || v.size == 0 {
                            continue;
                        }
                        let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Vertex) else {
                            whole = false;
                            continue;
                        };
                        shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Vertex, u64::from(v.size)));
                        views[slot].write(D3D12_VERTEX_BUFFER_VIEW {
                            BufferLocation: shadow.gpu(v.address),
                            SizeInBytes: v.size,
                            StrideInBytes: v.stride,
                        });
                        self.input_copies.push((false, shadow, v.address, u64::from(v.size)));
                    }
                    // SAFETY: `views[..count]` is fully initialized and names live host buffers.
                    unsafe {
                        let slice = std::slice::from_raw_parts(
                            views.as_ptr().cast::<D3D12_VERTEX_BUFFER_VIEW>(),
                            count,
                        );
                        l.IASetVertexBuffers(0, Some(slice));
                    }
                }
            }
            if whole {
                self.input_vertex = Some(vertex_key);
            }
        }
        if !index_stands {
            self.input_index = None;
            self.input_copies.retain(|c| !c.0);
            let v = self.index;
            let Some(shadow) = self.memo.find(v.address, u64::from(v.size), Asker::Index) else {
                return false;
            };
            shadow.refresh(list, v.address, u64::from(v.size), Ask::sized(Who::Index, u64::from(v.size)));
            let view = D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: shadow.gpu(v.address),
                SizeInBytes: v.size,
                Format: DXGI_FORMAT(v.format as i32),
            };
            // SAFETY: an open list; the view names a live host buffer.
            unsafe { l.IASetIndexBuffer(Some(&view)) };
            self.input_copies.push((true, shadow, v.address, u64::from(v.size)));
            self.input_index = Some(index_key);
        }
        true
    }

    /// The render targets and the depth texture noted as the draw uses
    /// them (`HostList::uses`: the title's barriers have them in the
    /// layouts it needs), unless the list's last uses are as the last note
    /// of these targets left them.
    fn targets_used(&mut self, list: &HostList) {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        const RENDER_TARGET: u32 = 0x4;
        let depth_state = if self.depth == 0 { 0 } else { self.depth_state };
        if self.targets_noted == Some((list.uses_key(), depth_state)) {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::TARGETS_SKIPPED, 1);
                self.check_targets(list, RENDER_TARGET, depth_state);
            }
            return;
        }
        for &t in &self.targets {
            crate::list::uses(list, t as This, RENDER_TARGET);
        }
        if self.depth != 0 {
            crate::list::uses(list, self.depth as This, depth_state);
        }
        self.targets_noted = Some((list.uses_key(), depth_state));
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::TARGETS_NOTED, 1);
    }

    /// Diagnostics builds, at skipped notes: each target and the
    /// depth texture looked up in the list's last uses; one whose last use
    /// is another than the draw's counted, the first 16 said.
    #[cfg(feature = "diagnostics")]
    fn check_targets(&self, list: &HostList, target_state: u32, depth_state: u32) {
        use crate::descriptor::host::drawstat;
        let wanted = self
            .targets
            .iter()
            .map(|&t| (t, target_state))
            .chain((self.depth != 0).then_some((self.depth, depth_state)));
        for (t, state) in wanted {
            let Some(copy) = crate::resource::host_copy_made(t as This) else { continue };
            drawstat::add(drawstat::TARGETS_COMPARED, 1);
            let want = crate::host::use_class(crate::host::legal_for(copy.flags(), state));
            let found = list.last_use(&copy);
            if found == Some(want) {
                continue;
            }
            drawstat::add(drawstat::TARGETS_DIFFERENT, 1);
            static SAID: AtomicU64 = AtomicU64::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
                tracing::warn!(
                    texture = format_args!("{t:#x}"),
                    wanted = format_args!("{want:#x}"),
                    found = ?found,
                    key = ?list.uses_key(),
                    "bind path check: a draw skipped the note of its targets with a target last used otherwise (the \
                     first 16 are said)"
                );
            }
        }
    }

    /// A descriptor a shader reads through a table: its host slot made if
    /// it changed, constant data copied, textures made readable.
    /// What draws and dispatches share: heaps, our root signature, the
    /// pipeline, and per stage the user data, root views and the
    /// descriptors its tables hold.
    /// False if the draw or dispatch must not run: a root SRV it reads
    /// could not be given a view.
    pub(crate) fn bind(&mut self, list: &HostList, p: &HostPipeline, compute: bool) -> bool {
        self.bind_with_ctx(list, p, compute, None)
    }

    fn bind_with_ctx(
        &mut self,
        list: &HostList,
        p: &HostPipeline,
        compute: bool,
        shared_ctx: Option<&mut BindSharedCtx>,
    ) -> bool {
        let _zone = larp_tracy::zone_fine!("draw: bind (pipeline, roots, tables)");
        let prepare_pipe_opt = prepare_pipe_opt_enabled();
        // The pass that gave a depth plane what shaders wrote to its twin
        // (`HostList::twin_out`) left the list with state of its own.
        if list.pass_state_left() {
            self.set_again(list);
        }
        if !prepare_pipe_opt || crate::cardzones::on() {
            if compute || crate::cardzones::draws_by_pipeline() {
                crate::cardzones::mark(list, p.pso.as_raw() as u64, || crate::cardzones::pipeline(p));
            } else {
                crate::cardzones::mark(list, self.targets_key | 2, || self.targets_name());
            }
        }
        let reusable = cfg!(not(feature = "diagnostics"))
            && bind_reuse_opt_enabled()
            && !compute
            && p.can_reuse_bind();
        let defer_memo = set_table_fast_opt_enabled();
        let _early_memo = (!defer_memo && crate::descriptor::host::copy_memo())
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        if reusable && self.matches_last_bound(list, p.pso.as_raw() as usize) {
            let dirty = self.dirty_roots;
            if dirty == 0 {
                return true;
            }
            if p.can_partial_bind() {
                let _partial_memo = (defer_memo && crate::descriptor::host::copy_memo())
                    .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
                self.dirty_roots = 0;
                if self.bind_dirty_roots(list, p, dirty) {
                    let key = self.bound_key(list, p.pso.as_raw() as usize);
                    self.store_last_bound(key);
                    return true;
                }
            }
        }
        let _memo = (defer_memo && crate::descriptor::host::copy_memo())
            .then(|| crate::descriptor::host::memo_scope(std::ptr::from_ref(list) as usize));
        if !compute {
            self.clear_last_bound();
            self.dirty_roots = 0;
        }
        let l = &list.list;
        if !prepare_pipe_opt || cfg!(feature = "diagnostics") {
            CAST_USE.with_borrow_mut(CastUse::clear);
        } else if CAST_USE_DIRTY.get() {
            CAST_USE_DIRTY.set(false);
            CAST_USE.with_borrow_mut(CastUse::clear);
        }
        #[cfg(feature = "diagnostics")]
        self.watch_picks(p, compute);
        // Heaps first: a root signature with directly indexed heaps must be
        // set after them.
        if self.host_heaps != self.heaps {
            let mut heaps: [Option<ID3D12DescriptorHeap>; 2] = [None, None];
            let mut n = 0usize;
            for &h in &self.heaps {
                if h != 0
                    && let Some(host_heap) = crate::descriptor::heap(h as This).host()
                {
                    list.keep(&host_heap.heap);
                    if n < heaps.len() {
                        heaps[n] = Some(host_heap.heap.clone());
                        n += 1;
                    }
                }
            }
            // SAFETY: an open list and shader-visible heaps.
            unsafe { l.SetDescriptorHeaps(&heaps[..n]) };
            self.host_heaps = self.heaps;
            self.host_roots = [0; 2];
        }
        let root = p.root.as_raw() as usize;
        if self.host_roots[usize::from(compute)] != root {
            // SAFETY: an open list and a live root signature.
            unsafe {
                if compute {
                    l.SetComputeRootSignature(&p.root);
                } else {
                    l.SetGraphicsRootSignature(&p.root);
                }
            }
            self.host_roots[usize::from(compute)] = root;
            self.sent.begin(compute);
        }
        // By host object: a title pipeline released and another made at its
        // address is another host pipeline (the list keeps the old one).
        if self.host_pipeline != p.pso.as_raw() as usize {
            // SAFETY: an open list and a live pipeline.
            unsafe { l.SetPipelineState(&p.pso) };
            self.host_pipeline = p.pso.as_raw() as usize;
            list.used_pipeline(&p.name);
            // The title may release the pipeline before it submits the list.
            if crate::host::hostlist_used_pipe_fast_opt_enabled() {
                list.keep_pair(&p.pso, &p.root);
            } else {
                list.keep(&p.pso);
                list.keep(&p.root);
            }
        }
        let mut local_shared = BindSharedCtx::default();
        let shared: &mut BindSharedCtx = match shared_ctx {
            Some(s) => s,
            None => &mut local_shared,
        };
        let bind_shared_opt = bind_shared_stage_opt_enabled();
        let hotpath_opt = draw_hotpath_opt_enabled();
        let fast_consts = draw_constants_fast_opt_enabled();
        let borrow_opt = draw_fed_shadow_borrow_opt_enabled();
        let root_memo_opt = draw_root_memo_opt_enabled() && !cfg!(feature = "diagnostics");
        let mut root_memo_synced = false;
        let mut bias_shadows: [Option<(u8, u64, std::sync::Arc<crate::shadow::Shadow>)>; 4] = [None, None, None, None];
        let mut bias_shadow_len = 0usize;
        for stage in &p.stages {
            let t = stage.translated();
            let plan = &stage.plan;
            // Diagnostics, with the fed heap's check: what the stage's roots
            // and tables ask of the fed heap is this program's.
            #[cfg(feature = "diagnostics")]
            let _fed = crate::heapfeed::Binding::stage(stage.shader.stage, &stage.shader.hash);
            #[cfg(feature = "diagnostics")]
            if plan.memory || plan.structures {
                crate::bvh::walker_bound(&stage.shader.hash);
            }
            if stage.walks_listed {
                crate::rt::walks_bound(&stage.shader.hash);
            }
            // Structures it picks from the view heap: kept for the list, or the dispatch is
            // dropped before the host side is ready.
            if stage.heap_structures && !crate::rt::heap_structures(list, &stage.shader.hash) {
                return false;
            }
            // A program that reads title memory by address and traces no host structure walks
            // the console's structures, which nothing builds.
            if plan.memory && !plan.structures {
                crate::rt::walks_unbuilt(&stage.shader.hash);
            }
            if !bind_shared_opt || !t.stores {
                STORES.set(t.stores);
            }
            #[cfg(feature = "diagnostics")]
            crate::nullviews::begin();
            // A stage that reads a view descriptor through a table reads
            // its view tables through lists (`t<SLOT_TABLES>`).
            let mut made: SmallArr<(u8, u32), 8> = SmallArr::default();
            let list_view = if plan.lists {
                let shared_for_lists = prepare_pipe_opt.then_some(&mut *shared);
                match self.table_lists(list, t, plan, compute, &mut made, shared_for_lists) {
                    Some(view) => Some(view),
                    None => {
                        made.clear();
                        made.push((0, u32::MAX));
                        None
                    }
                }
            } else {
                #[cfg(feature = "diagnostics")]
                if !plan.table_used.is_empty() {
                    crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_NONE, 1);
                }
                self.sampler_tables(list, &plan.table_used, compute);
                None
            };
            #[cfg(feature = "diagnostics")]
            crate::nullviews::end(stage.shader.stage, &stage.shader.hash);
            if !bind_shared_opt || !t.stores {
                STORES.set(true);
            }
            if made.iter().any(|m| m.1 == u32::MAX) {
                once!(
                    "draw: dropped, its tables' lists could not be made (a table nothing described, no scratch memory or \
                     no free slot)"
                );
                return false;
            }
            // What the shader stores through root views and raw addresses is
            // copied back into title memory afterwards.
            let writes = t.stores;
            // Title memory by address: what the shader finds it by.
            let memory = if plan.memory {
                // A shader that stores only through its views declares no copy of title memory
                // by address written (every one was, each list: GBs a frame compared on the
                // CPU).
                let writes = writes && t.stores_by_address;
                let Some(ready) = self.memory_ready(list, compute, writes) else {
                    once!("draw: dropped, its shader reads title memory by address and no view heap holds its views");
                    return false;
                };
                Some(ready)
            } else {
                None
            };
            if bias_shadow_len > 0 {
                for slot in &mut bias_shadows[..bias_shadow_len] {
                    *slot = None;
                }
                bias_shadow_len = 0;
            }
            if let Some((param, dwords)) = stage.user_data {
                let dwords_usize = dwords as usize;
                let mut stack_uninit = [std::mem::MaybeUninit::<u32>::uninit(); 64];
                let use_stack = prepare_pipe_opt && dwords_usize <= stack_uninit.len();
                let mut heap_values = if use_stack {
                    Vec::new()
                } else {
                    let mut v = std::mem::take(&mut self.scratch.values);
                    v.clear();
                    v.resize(dwords_usize, 0);
                    v
                };
                let values: &mut [u32] = if use_stack {
                    for slot in &mut stack_uninit[..dwords_usize] {
                        slot.write(0);
                    }
                    // SAFETY: `stack_uninit[..dwords_usize]` was just initialized.
                    unsafe { std::slice::from_raw_parts_mut(stack_uninit.as_mut_ptr().cast::<u32>(), dwords_usize) }
                } else {
                    &mut heap_values[..dwords_usize]
                };
                if prepare_pipe_opt {
                    let made_slice = made.as_slice();
                    let has_made = !made_slice.is_empty();
                    let mut made_by_slot = [u32::MAX; 16];
                    if fast_consts && has_made {
                        for &(s, off) in made_slice {
                            if (s as usize) < made_by_slot.len() {
                                made_by_slot[s as usize] = off;
                            }
                        }
                    }
                    let user_data = &t.host.user_data;
                    let mut ui = 0usize;
                    while ui < user_data.len() {
                        let u = &user_data[ui];
                        ui += 1;
                        match u.root {
                            RootType::Constants => {
                                let slot = u.slot;
                                let roots = if compute { &self.compute } else { &self.graphics };
                                if let Some(Root::Constants(c)) = roots.get(usize::from(slot)) {
                                    values[u.index as usize] = c.get(u.dword as usize).copied().unwrap_or(0);
                                    while ui < user_data.len() {
                                        let next = &user_data[ui];
                                        if next.root == RootType::Constants && next.slot == slot {
                                            values[next.index as usize] =
                                                c.get(next.dword as usize).copied().unwrap_or(0);
                                            ui += 1;
                                        } else {
                                            break;
                                        }
                                    }
                                } else {
                                    values[u.index as usize] = self.user_value(compute, slot, u.root, u.dword);
                                }
                            }
                            RootType::Table => {
                                let found_off = if !has_made {
                                    None
                                } else if fast_consts && (u.slot as usize) < made_by_slot.len() {
                                    let v = made_by_slot[u.slot as usize];
                                    (v != u32::MAX).then_some(v)
                                } else {
                                    made_slice.iter().find(|m| m.0 == u.slot).map(|&(_, off)| off)
                                };
                                if let Some(offset) = found_off {
                                    values[u.index as usize] = offset;
                                } else {
                                    values[u.index as usize] = self.user_value(compute, u.slot, u.root, u.dword);
                                }
                            }
                            RootType::Other(kind) if kind == larp_shader::emit::USER_VIEW_BIAS => {
                                let roots = if compute { &self.compute } else { &self.graphics };
                                if borrow_opt {
                                    values[u.index as usize] = view_bias_ref(roots, &self.upload_blocks, u.slot, |a| {
                                        self.memo.find_ref(a, 1, Asker::ViewBias)
                                    });
                                } else {
                                    values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                                        let found = self.memo.find(a, 1, Asker::ViewBias);
                                        if hotpath_opt && bias_shadow_len < bias_shadows.len()
                                            && let Some(s) = &found
                                        {
                                            bias_shadows[bias_shadow_len] = Some((u.slot, a, s.clone()));
                                            bias_shadow_len += 1;
                                        }
                                        found
                                    });
                                }
                            }
                            RootType::Other(kind) => {
                                values[u.index as usize] =
                                    self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                            }
                            _ => {
                                values[u.index as usize] = self.user_value(compute, u.slot, u.root, u.dword);
                            }
                        }
                    }
                } else {
                    for u in &t.host.user_data {
                        if u.root == RootType::Other(larp_shader::emit::USER_VIEW_BIAS) {
                            let roots = if compute { &self.compute } else { &self.graphics };
                            values[u.index as usize] = view_bias(roots, &self.upload_blocks, u.slot, |a| {
                                self.memo.find(a, 1, Asker::ViewBias)
                            });
                            continue;
                        }
                        if let RootType::Other(kind) = u.root {
                            values[u.index as usize] =
                                self.host_word(compute, kind, u.slot, u.dword, memory.as_ref());
                            continue;
                        }
                        let listed = made
                            .iter()
                            .find(|m| m.0 == u.slot && u.root == RootType::Table);
                        values[u.index as usize] = match listed {
                            Some(&(_, offset)) => offset,
                            None => self.user_value(compute, u.slot, u.root, u.dword),
                        };
                    }
                }
                // SAFETY: an open list; `values` covers the parameter.
                unsafe { self.sent.constants(list, compute, param, values) };
                if !use_stack {
                    self.scratch.values = heap_values;
                }
            }
            // The instance arrays of the top levels bound to the structure views (`crate::rt`).
            let mut arrays: Option<[Option<u64>; larp_shader::emit::sites::RTAS_VIEWS as usize]> = None;
            let root_memo_active = if root_memo_opt && (!stage.root_cbvs.is_empty() || !stage.root_srvs.is_empty()) {
                if !bind_shared_opt || !root_memo_synced {
                    let ctx = (shared.refresh_key(list), crate::descriptor::stage::seq(), crate::frame::current());
                    self.root_view_cache.sync(ctx);
                    root_memo_synced = true;
                }
                true
            } else {
                false
            };
            for (views, srv) in [(&stage.root_cbvs, false), (&stage.root_srvs, true)] {
                for &(slot, param) in views {
                    if srv && slot == larp_shader::emit::SLOT_MEMORY {
                        // Ours: the directory of title memory by address.
                        if let Some(m) = &memory {
                            // SAFETY: an open list; the directory lives as
                            // long as the process and the list holds it.
                            unsafe { self.sent.set(list, compute, param, Arg::Srv, m.directory) };
                        }
                        continue;
                    }
                    if srv && larp_shader::emit::sites::is_rtas_slot(slot) {
                        // Ours: the host top level of the structure view the shader's
                        // query traces (`crate::rt`).
                        let k = u32::from(slot - larp_shader::emit::sites::SLOT_RTAS);
                        let title = plan.structure_user[k as usize]
                            .and_then(|(slot, dword)| self.structure_view_address(compute, slot, dword));
                        let Some((gpu, array)) = crate::rt::structure(list, title, &stage.shader.hash, k) else {
                            return false;
                        };
                        // (its instance array, from the same look-up, for `u<SLOT_INSTANCES + k>`)
                        arrays.get_or_insert([None; larp_shader::emit::sites::RTAS_VIEWS as usize])[k as usize] =
                            Some(array);
                        // SAFETY: an open list; the structure lives while the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_TABLES {
                        // Ours: the stage's table lists, a one-view table of
                        // the scratch chunk that holds them.
                        if let Some(handle) = list_view {
                            // SAFETY: an open list; the slot is in the bound
                            // view heap and the list holds the chunk.
                            unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_STRIDES {
                        // Ours, not the title's: the shader picks buffers
                        // from the view heap by an index it computes.
                        match self.heap_buffers(list) {
                            // SAFETY: an open list; the table lives as long
                            // as the heap the list holds.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => once!("view heap: a shader picks buffers from one that is not set"),
                        }
                        continue;
                    }
                    if srv && slot == larp_shader::emit::SLOT_SHIFTS {
                        // Ours, not the title's: the bytes each raw buffer
                        // view of the bound view heap begins before the
                        // title's view, which the shader adds to its offsets.
                        match self.view_shifts(list) {
                            // SAFETY: an open list; the list holds the table.
                            Some(gpu) => unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) },
                            None => once!("view heap: a shader reads buffers through one that is not set"),
                        }
                        continue;
                    }
                    let Some(&Root::View(address, size)) = self.roots_ref(compute).get(usize::from(slot))
                    else {
                        once!(slot, "root view: a shader reads one the title did not set");
                        // A root view left unset is undefined: zeros.
                        if srv && !root_srv_at(&mut self.sent, list, None, param, compute) {
                            return false;
                        }
                        continue;
                    };
                    if srv {
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::clear();
                        // The shader adds the bytes a raw view begins early by.
                        let biased = plan.biased(slot);
                        let kind_tag = if biased { 2u8 } else { 1u8 };
                        let gpu = if root_memo_active
                            && !self.in_upload_block(address)
                            && let Some(cached_gpu) = self.root_view_cache.get(address, size, kind_tag)
                        {
                            Some(cached_gpu)
                        } else {
                            let cached_shadow = if hotpath_opt && bias_shadow_len > 0 {
                                bias_shadows[..bias_shadow_len]
                                    .iter()
                                    .flatten()
                                    .find(|&&(bs, ba, _)| bs == slot && ba == address)
                                    .map(|(_, _, s)| s.clone())
                            } else {
                                None
                            };
                            let (gpu, cacheable) = self.root_srv_with_cached(
                                list,
                                address,
                                size,
                                biased,
                                cached_shadow,
                            );
                            if root_memo_active && cacheable && let Some(g) = gpu {
                                self.root_view_cache.insert(address, size, kind_tag, g);
                            }
                            gpu
                        };
                        if !root_srv_at(&mut self.sent, list, gpu, param, compute) {
                            return false;
                        }
                        #[cfg(feature = "diagnostics")]
                        crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
                        continue;
                    }
                    // A constant buffer view inside a block the list handed
                    // out: the block's bytes (on 256 bytes of it only).
                    let block = self
                        .upload_view(list, address)
                        .map(|(_, _, gpu, _)| gpu)
                        .filter(|gpu| gpu % 256 == 0);
                    let Some(gpu) = block.or_else(|| {
                        if root_memo_active
                            && let Some(cached_gpu) = self.root_view_cache.get(address, size, 0)
                        {
                            return Some(cached_gpu);
                        }
                        let (gpu, cacheable) = root_view_cacheable(list, &mut self.memo, address, size);
                        if root_memo_active && cacheable && let Some(g) = gpu {
                            self.root_view_cache.insert(address, size, 0, g);
                        }
                        gpu
                    }) else {
                        continue;
                    };
                    // SAFETY: an open list; the address is in live memory.
                    unsafe { self.sent.set(list, compute, param, Arg::Cbv, gpu) };
                }
            }
            for &(slot, param) in &stage.root_uavs {
                if crate::rt::is_positions_slot(slot) {
                    // Ours: the positions' pool, or the instance array of the top level bound
                    // to structure view k (`crate::rt`; a replacement that declares positions).
                    let gpu = match crate::rt::instances_view(slot) {
                        Some(k) => arrays.and_then(|arr| arr[k]),
                        None => crate::rt::pool(),
                    };
                    let Some(gpu) = gpu else {
                        once!(slot, "dispatch: dropped, its shader reads positions the host side does not have (or its structure view is not bound)");
                        return false;
                    };
                    // SAFETY: an open list; the pool lives as long as the process, the array
                    // while the list holds it.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::sites::SLOT_RT_COUNTS {
                    // Ours: comparison mode's counters (`crate::rt`).
                    let Some(gpu) = crate::rt::counters() else { return false };
                    // SAFETY: an open list; the buffer lives as long as the process.
                    unsafe { self.sent.set(list, compute, param, Arg::Uav, gpu) };
                    continue;
                }
                if slot == larp_shader::emit::SLOT_FAULTS {
                    // Ours: where shaders note the pages they found empty.
                    if let Some(m) = &memory {
                        // SAFETY: an open list; the buffer lives as long as
                        // the process and the list holds it.
                        unsafe { self.sent.set(list, compute, param, Arg::Uav, m.faults) };
                    }
                    continue;
                }
                let address = match self.roots_ref(compute).get(usize::from(slot)) {
                    Some(&Root::View(address, _)) => Some(address),
                    _ => {
                        once!(slot, "root view: a shader writes through one the title did not set");
                        None
                    }
                };
                #[cfg(feature = "diagnostics")]
                crate::nullviews::clear();
                if !self.root_uav(list, address, param, compute, writes) {
                    return false;
                }
                #[cfg(feature = "diagnostics")]
                crate::nullviews::root_made(stage.shader.stage, &stage.shader.hash);
            }
        }
        #[cfg(feature = "diagnostics")]
        if CAST_USE.with_borrow(|c| c.both) {
            crate::formatviews::both_ways(&p.name);
        }
        if reusable {
            let key = self.bound_key(list, p.pso.as_raw() as usize);
            self.store_last_bound(key);
        }
        true
    }

    /// Binds one title root CBV or SRV on `list` for `stage` (used by
    /// [`State::bind_dirty_roots`] for partial root updates).
    fn bind_title_root_view_partial(
        &mut self,
        list: &HostList,
        stage: &crate::pipeline::host::Stage,
        slot: u8,
        param: u32,
        srv: bool,
        root_memo_active: bool,
    ) -> bool {
        let Some(&Root::View(address, size)) = self.graphics.get(usize::from(slot)) else {
            once!(slot, "root view: a shader reads one the title did not set");
            return !srv || root_srv_at(&mut self.sent, list, None, param, false);
        };
        if srv {
            let biased = stage.plan.biased(slot);
            let kind_tag = if biased { 2u8 } else { 1u8 };
            let gpu = if root_memo_active
                && !self.in_upload_block(address)
                && let Some(cached_gpu) = self.root_view_cache.get(address, size, kind_tag)
            {
                Some(cached_gpu)
            } else {
                let (gpu, cacheable) = self.root_srv_with_cached(list, address, size, biased, None);
                if root_memo_active && cacheable && let Some(g) = gpu {
                    self.root_view_cache.insert(address, size, kind_tag, g);
                }
                gpu
            };
            return root_srv_at(&mut self.sent, list, gpu, param, false);
        }
        let block = self
            .upload_view(list, address)
            .map(|(_, _, gpu, _)| gpu)
            .filter(|gpu| gpu % 256 == 0);
        let Some(gpu) = block.or_else(|| {
            if root_memo_active
                && let Some(cached_gpu) = self.root_view_cache.get(address, size, 0)
            {
                return Some(cached_gpu);
            }
            let (gpu, cacheable) = root_view_cacheable(list, &mut self.memo, address, size);
            if root_memo_active && cacheable && let Some(g) = gpu {
                self.root_view_cache.insert(address, size, 0, g);
            }
            gpu
        }) else {
            return true;
        };
        // SAFETY: an open list; the address is in live memory.
        unsafe { self.sent.set(list, false, param, Arg::Cbv, gpu) };
        true
    }

    /// Updates only root slots in `dirty` for a pure-read graphics draw whose
    /// pipeline, heaps, descriptor tables, and list epochs match the last bind.
    fn bind_dirty_roots(&mut self, list: &HostList, p: &HostPipeline, dirty: u64) -> bool {
        let root_memo_opt = draw_root_memo_opt_enabled() && !cfg!(feature = "diagnostics");
        let mut root_memo_synced = false;
        for stage in &p.stages {
            if stage.user_slot_mask & dirty != 0
                && let Some((param, dwords)) = stage.user_data
            {
                let Some(prev) = self.sent.words(false, param) else {
                    return false;
                };
                if prev.len() != dwords as usize {
                    return false;
                }
                let t = stage.translated();
                let mut stack_values = [0u32; 64];
                let use_stack = dwords as usize <= stack_values.len();
                let mut heap_values = Vec::new();
                let values: &mut [u32] = if use_stack {
                    stack_values[..dwords as usize].copy_from_slice(prev);
                    &mut stack_values[..dwords as usize]
                } else {
                    heap_values = std::mem::take(&mut self.scratch.values);
                    heap_values.clear();
                    heap_values.extend_from_slice(prev);
                    &mut heap_values[..dwords as usize]
                };
                for u in &t.host.user_data {
                    if u.slot >= 64 || dirty & (1u64 << u.slot) == 0 {
                        continue;
                    }
                    if u.root == RootType::Other(larp_shader::emit::USER_VIEW_BIAS) {
                        values[u.index as usize] = view_bias(&self.graphics, &self.upload_blocks, u.slot, |a| {
                            self.memo.find(a, 1, Asker::ViewBias)
                        });
                    } else if !matches!(u.root, RootType::Table | RootType::Other(_)) {
                        values[u.index as usize] = self.user_value(false, u.slot, u.root, u.dword);
                    }
                }
                // SAFETY: an open list with the same root signature; `values` covers the parameter.
                unsafe { self.sent.constants(list, false, param, values) };
                if !use_stack {
                    self.scratch.values = heap_values;
                }
            }
            if stage.root_view_mask & dirty != 0 {
                if root_memo_opt && !root_memo_synced {
                    let ctx = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
                    self.root_view_cache.sync(ctx);
                    root_memo_synced = true;
                }
                for &(slot, param) in &stage.root_cbvs {
                    if slot < 64
                        && dirty & (1u64 << slot) != 0
                        && !self.bind_title_root_view_partial(list, stage, slot, param, false, root_memo_opt)
                    {
                        return false;
                    }
                }
                for &(slot, param) in &stage.root_srvs {
                    if slot < 64
                        && dirty & (1u64 << slot) != 0
                        && !crate::pipeline::host::is_internal_srv(slot)
                        && !self.bind_title_root_view_partial(list, stage, slot, param, true, root_memo_opt)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Binds a root UAV: a raw unordered access view of the title buffer's
    /// host copy from `address` on, as a one-view table (a null view
    /// without an address, without a host copy shaders can write, or at an
    /// address not on 16 bytes). With `writes`, what the shader stored is copied
    /// back into title memory when the list has run. False if the draw
    /// must be dropped.
    /// shortcut: a root view has no size: the view, the refresh and the
    /// copy back cover all that is left of the title's buffer.
    fn root_uav(&mut self, list: &HostList, address: Option<u64>, param: u32, compute: bool, writes: bool) -> bool {
        const UNORDERED: i32 = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        let find = |a: u64| {
            let s = crate::descriptor::host::find_in_list(a, 1)?;
            let flags = s.host_shape().1;
            if flags.0 & UNORDERED == 0 {
                once!("root UAV: of a buffer whose host copy shaders cannot write");
                return None;
            }
            Some(s)
        };
        let ready = |a: u64, s: &std::sync::Arc<crate::shadow::Shadow>| {
            let len = s.left(a);
            #[cfg(feature = "diagnostics")]
            crate::rootsize::used(true, a, 0, len, s.left(a));
            s.refresh(list, a, len, Ask::sizeless(Who::RootUav));
            if writes {
                s.gpu_writes(list, a, len);
            }
        };
        let heap = match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        };
        let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
            once!("draw: dropped, a root UAV without a bound view heap");
            return false;
        };
        let key = (std::ptr::from_ref(heap) as usize, address.unwrap_or(0), 0);
        let (index, shadow) = match self.root_uav_slots.get(&key) {
            Some((index, shadow)) => (*index, address.zip(shadow.clone())),
            None => {
                let shadow = address.and_then(|a| find(a).map(|s| (a, s)));
                let Some(index) = host.dynamic(1) else {
                    return false;
                };
                #[cfg(feature = "diagnostics")]
                crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::SLOTS_ROOT_UAVS, 1);
                self.dynamic.push((key.0, index, 1));
                if let Some((a, s)) = &shadow {
                    let base = {
                        s.gpu_base()
                    };
                    let offset = s.gpu(*a) - base;
                    // Raw views start on 16 bytes: from the 16 bytes
                    // below, and the shader adds the rest to its offsets
                    // (`larp_shader::emit::USER_VIEW_BIAS`).
                    let bias = offset & 15;
                    let len = s.left(*a);
                    host.raw_uav_at(index, &s.buffer, offset - bias, len + bias);
                }
                if shadow.is_none() {
                    host.null_raw_uav_at(index);
                    #[cfg(feature = "diagnostics")]
                    if let Some(a) = address {
                        use crate::descriptor::host::buffer_null as w;
                        crate::nullviews::path(crate::nullviews::PATH_ROOT);
                        crate::nullviews::made_null(if crate::shadow::find(a, 1).is_some() { w::NOT_WRITABLE } else { w::NO_COPY });
                    }
                }
                self.root_uav_slots
                    .insert(key, (index, shadow.as_ref().map(|(_, s)| s.clone())));
                (index, shadow)
            }
        };
        if let Some((a, s)) = &shadow {
            ready(*a, s);
        }
        let handle = host.gpu_handle(index);
        // SAFETY: an open list; the slot is in the bound view heap.
        unsafe { self.sent.set(list, compute, param, Arg::Table, handle.ptr) };
        true
    }

    /// The host address a root SRV at `address` is bound at
    /// ([`root_srv_at`]): of its bytes in a block the list handed out
    /// (`UploadBlock`: the block's bytes in this host list's upload memory,
    /// no copy of title memory, nothing to bring up to date), or in the
    /// title buffer's host copy, brought up to date and held by the list
    /// ([`refresh_root_srv`]); from the 16 bytes below for a shader that
    /// adds the rest (`larp_shader::emit::USER_VIEW_BIAS`). None, for
    /// zeros: a null address, no host copy, or an address not on 16 bytes
    /// of a shader that adds nothing (its every read would be shifted).
    ///
    /// A root descriptor, not a view: the title binds a root SRV at every
    /// draw by its address alone, and a descriptor is that address in the
    /// host copy, with no slot taken and no view made for a bind. Nothing
    /// bounds the shader's reads; the copy reaches to its buffer's end.
    /// shortcut: a root view has no size; without the engine's
    /// (`crate::rootsize`) all that is left of its buffer is brought up to
    /// date. (Root views were taken as 1 MiB: 1,452 of the 2,021 mesh vertex
    /// streams of a cutscene frame reach further, and what lay past the
    /// first megabyte was never brought up to date - meshes without bodies,
    /// exploded triangles.)
    fn root_srv_with_cached(
        &mut self,
        list: &HostList,
        address: u64,
        size: u64,
        biased: bool,
        cached_shadow: Option<std::sync::Arc<crate::shadow::Shadow>>,
    ) -> (Option<u64>, bool) {
        #[cfg(feature = "diagnostics")]
        let null = |why: u8| {
            crate::nullviews::path(crate::nullviews::PATH_ROOT);
            crate::nullviews::made_null(why);
        };
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::buffer_null;
        if crate::shadow::in_null_page(address) {
            return (None, false);
        }
        let mut cacheable = false;
        let (gpu, offset) = if self.in_upload_block(address) {
            let Some((_, offset, gpu, _)) = self.upload_view(list, address) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return (None, false);
            };
            (gpu, offset)
        } else if cached_shadow.is_none() && draw_fed_shadow_borrow_opt_enabled() {
            let Some(s) = self.memo.find_ref(address, 1, Asker::RootSrv) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return (None, false);
            };
            refresh_root_srv(list, s, address, size, s.left(address));
            cacheable = !s.has_uploaded();
            let base = {
                s.gpu_base()
            };
            (s.gpu(address), s.gpu(address) - base)
        } else {
            let Some(s) = cached_shadow.or_else(|| self.memo.find(address, 1, Asker::RootSrv)) else {
                #[cfg(feature = "diagnostics")]
                null(buffer_null::NO_COPY);
                return (None, false);
            };
            refresh_root_srv(list, &s, address, size, s.left(address));
            cacheable = !s.has_uploaded();
            let base = {
                s.gpu_base()
            };
            (s.gpu(address), s.gpu(address) - base)
        };
        let out = match (biased, offset & 15) {
            (true, bias) => Some(gpu - bias),
            (false, 0) => Some(gpu),
            (false, _) => {
                once!(address = format_args!("{address:#x}"), "root SRV: not on 16 bytes, it reads zeros");
                #[cfg(feature = "diagnostics")]
                null(buffer_null::ROOT_OFF_16);
                None
            }
        };
        (out, cacheable)
    }

    /// `LARP_FAST_HEAP_TABLES=0` disables the early `(list.id(), heaps)` cache
    /// check in `heap_buffers` and `view_shifts` (default: on).
    #[inline]
    fn fast_heap_tables() -> bool {
        crate::perf_flags::fast_heap_tables()
    }

    /// For a shader that reads buffers through descriptors from tables or
    /// the view heap: the GPU address of the bound view heap's table of raw
    /// view shifts by host slot (`larp_shader::emit::SLOT_SHIFTS`), held
    /// by `list`.
    fn view_shifts(&mut self, list: &HostList) -> Option<u64> {
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[1].0 == id
            && self.heap_tables[1].1 == self.heaps
            && self.heap_tables[1].2 != 0
        {
            return Some(self.heap_tables[1].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.shifts_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[1] == asked {
            return Some(gpu);
        }
        self.heap_tables[1] = asked;
        // The list may outlive the title's heap object, which owns the table.
        if let Some(buffer) = host.shifts_buffer()
            && list.first_use(buffer.as_raw() as usize)
        {
            list.keep(buffer);
        }
        Some(gpu)
    }

    /// For a shader that picks buffers from the view heap by an index it
    /// computes (SM 6.6 dynamic resources): the GPU address of the heap's
    /// table of element strides, with every buffer view of the heap given
    /// its host slot and its memory brought up to date when `list` is
    /// submitted. Tables tell us which views a draw reads; nothing tells
    /// us which of the heap's a computed index names, so all of them are
    /// made ready, once per list.
    /// shortcut: the buffers are read, not written: what such a shader
    /// writes through a picked unordered access view stays in the host
    /// copy. A list refreshes them where it first runs such a shader;
    /// title writes recorded later in the same list are not seen.
    fn heap_buffers(&mut self, list: &HostList) -> Option<u64> {
        let _zone = larp_tracy::zone_fine!("draw: heap buffer views pass");
        let id = list.id();
        if Self::fast_heap_tables()
            && self.heap_tables[0].0 == id
            && self.heap_tables[0].1 == self.heaps
            && self.heap_tables[0].2 != 0
        {
            return Some(self.heap_tables[0].2);
        }
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        let host = heap.host()?;
        let gpu = host.strides_gpu()?;
        let asked = (id, self.heaps, gpu);
        if self.heap_tables[0] == asked {
            return Some(gpu);
        }
        self.heap_tables[0] = asked;
        // The sweep is once per list, but every bound table must live until
        // execution, including a second heap bound after the first sweep.
        if let Some(buffer) = host.strides_buffer() {
            list.keep(buffer);
        }
        // One key per list, as textures have: no title resource is there.
        const ONCE: usize = usize::MAX - 0x5e;
        if !list.first_use(ONCE) {
            return Some(gpu);
        }
        // The pass itself once per frame: per list it ran up to 51 times a
        // frame over 81,000 views and 4,100 host copies, 18 s of every
        // frame.
        // shortcut: what the title writes into such buffers between lists
        // of one frame is seen a frame late.
        static FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
        let frame = crate::frame::current();
        if FRAME.swap(frame, Ordering::Relaxed) == frame {
            return Some(gpu);
        }
        let started = std::time::Instant::now();
        // Diagnostics: the pass is a phase of its own (`crate::vmcalls`).
        let _phase = crate::vmcalls::enter(crate::vmcalls::Phase::HeapPass);
        // Per host heap: what each slot's buffer view reads, kept from pass
        // to pass ([`Picks`]; to look at all 83,000 slots takes 0.1 s at
        // best). A pass looks again at the slots something named since the
        // last one: the title wrote the slot (`HostHeap::buffer_changes`),
        // a release ended its view (`descriptor::ended_in`), or the host
        // copies of its memory changed (`descriptor::stage::changes_in`).
        // At a heap's first pass, and after more releases or changes than
        // their logs keep, it looks at all of them.
        let mut kept = HEAP_PICKS.lock().unwrap_or_else(|e| e.into_inner());
        let picks = kept
            .get_or_insert_with(Default::default)
            .entry(std::ptr::from_ref(host) as usize)
            .or_default();
        // The counts before anything is resolved: what this pass finds
        // shows every change and release up to them, and a later one names
        // its slots at the next pass.
        let seq = crate::descriptor::stage::seq();
        let ended = crate::descriptor::ended_count();
        let changes = crate::descriptor::stage::changes_in(picks.seq, seq);
        let entries = crate::descriptor::ended_in(picks.ended, ended);
        let mut slots = host.buffer_changes();
        let mut why = [0u64; 5];
        let all = match (picks.passes, changes, entries) {
            (1.., Some(changes), Some(entries)) => {
                let written = slots.len();
                for entry in entries {
                    slots.extend(picks.by_entry.range((entry, 0)..=(entry, u32::MAX)).map(|&(_, slot)| slot));
                }
                let released = slots.len();
                if !changes.is_empty() {
                    let changes = joined(changes);
                    for (watch, at) in &picks.by_watch {
                        if meets(&changes, *watch) {
                            slots.extend(at.iter().copied());
                        }
                    }
                }
                why[0] = written as u64;
                why[1] = (released - written) as u64;
                why[2] = (slots.len() - released) as u64;
                false
            }
            _ => {
                slots.extend(host.buffer_slots());
                slots.extend(picks.slots.keys().copied());
                true
            }
        };
        slots.sort_unstable();
        slots.dedup();
        if all {
            why[3] = slots.len() as u64;
        }
        picks.seq = seq;
        picks.ended = ended;
        picks.passes += 1;
        // In a diagnostics build, the sweep: a share of the heap's buffer
        // slots at every pass, named or not, so that each is looked at once
        // in `SWEEP_PASSES` passes. It checks the events above: a slot it
        // finds changed that none of them named is counted and said
        // (`HEAP_SWEEP_FOUND`), and brought up to date as a named one is.
        // (One run: none found in 45 reports, 16,000 slots swept a frame.)
        // Without it a slot is looked at when an event names it, and at no
        // other time.
        #[cfg(feature = "diagnostics")]
        let named = slots.len();
        #[cfg(feature = "diagnostics")]
        if !all {
            let share = host.buffer_slot_count().div_ceil(SWEEP_PASSES);
            let swept = host.buffer_slots_from(picks.cursor, share);
            picks.cursor = match swept.last() {
                Some(&last) if swept.len() == share => last.saturating_add(1),
                _ => 0,
            };
            for slot in swept {
                if slots[..named].binary_search(&slot).is_err() {
                    slots.push(slot);
                }
            }
            why[4] = (slots.len() - named) as u64;
        }
        for (count, n) in HEAP_PASS_WHY.iter().zip(why) {
            count.fetch_add(n, Ordering::Relaxed);
        }
        // Whether the device was there before the pass: a view that removes
        // it is named below.
        static GONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let mut alive = !GONE.load(Ordering::Relaxed) && crate::descriptor::host::device_removed().is_none();
        for (n, &index) in slots.iter().enumerate() {
            let _before = picks.take(index);
            // For a slot of the sweep's share: whether the title wrote it
            // since the pass began, and the counts now. Taken before the
            // look, which may make a copy itself.
            #[cfg(feature = "diagnostics")]
            let swept = (n >= named)
                .then(|| (host.buffer_changed(index), crate::descriptor::stage::seq(), crate::descriptor::ended_count()));
            let handle = heap.handle(index);
            let view = handle.and_then(|handle| host.mirror(index, handle, true));
            let now = match (&view, handle) {
                (Some(view), Some(handle)) => {
                    // Every 64 views while the device lives (a cheap query).
                    if alive
                        && n % 64 == 63
                        && let Some(why) = crate::descriptor::host::device_removed()
                    {
                        alive = false;
                        GONE.store(true, Ordering::Relaxed);
                        let last: Vec<String> = slots[n - 63..=n]
                            .iter()
                            .filter_map(|&i| crate::descriptor::view(heap.handle(i)?).map(|v| format!("{i}: {v:?}")))
                            .map(|s| s.chars().take(200).collect())
                            .collect();
                        tracing::error!(why, slot = index, "host device: removed while buffer views of the heap were made; one of: {last:#?}");
                        crate::host::log_removal_context();
                    }
                    // The copy the slot shows (`buffer_copy`), not the one
                    // the view's range alone would find.
                    crate::descriptor::host::buffer_copy_watched(view).map(|(found, watch)| {
                        let copy = found.map(|((shadow, address, len), _)| {
                            #[cfg(feature = "diagnostics")]
                            if host.shows(index, &shadow.buffer) == Some(false) {
                                HEAP_VIEWS_ELSEWHERE.fetch_add(1, Ordering::Relaxed);
                            }
                            (shadow.shared(), address, address + len)
                        });
                        Picked { copy, watch, entry: crate::descriptor::entry_at(handle) }
                    })
                }
                _ => None,
            };
            #[cfg(feature = "diagnostics")]
            if let Some((written, seq_then, ended_then)) = swept
                && let before = &_before
                && let Some(what) = Picks::unheard(before.as_ref(), view.is_some(), now.as_ref())
                && !written
            {
                // Named since the pass began, for the next pass: by a
                // change of the copies of its memory, or by a release that
                // ended its view. (A log that lost some counts as naming.)
                let watches = [before.as_ref().map(|p| p.watch), now.as_ref().map(|p| p.watch)];
                let changed = crate::descriptor::stage::changes_in(seq, seq_then).is_none_or(|told| {
                    let told = joined(told);
                    watches.iter().flatten().any(|watch| meets(&told, *watch))
                });
                let released = crate::descriptor::ended_in(ended, ended_then).is_none_or(|gone| {
                    before.as_ref().and_then(|p| p.entry).is_some_and(|entry| gone.contains(&entry))
                });
                if !changed && !released {
                    HEAP_SWEEP_FOUND[what].fetch_add(1, Ordering::Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Ordering::Relaxed) < 32 {
                        const WHAT: [&str; 5] = [
                            "its view had ended",
                            "its memory has no copy any more",
                            "its memory has a copy where it had none",
                            "its memory has another copy",
                            "its view reads another range of the same copy",
                        ];
                        let text: String =
                            view.as_ref().map(|v| format!("{v:?}")).unwrap_or_default().chars().take(200).collect();
                        tracing::warn!(
                            slot = index,
                            found = WHAT[what],
                            watched = ?before.as_ref().map(|p| format!("{:#x}..{:#x}", p.watch.0, p.watch.1)),
                            entry = ?before.as_ref().and_then(|p| p.entry),
                            view = %text,
                            "buffer views picked by index: the sweep found a slot changed that no event had named (the \
                             first 32 are said)"
                        );
                    }
                }
            }
            if let Some(now) = now {
                picks.put(index, now);
            }
        }
        // Per host copy, the span its picked views cover ([`Picks`]' own).
        let views = picks.views;
        let spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = picks
            .spans
            .values()
            .filter_map(|span| Some((span.shadow.clone(), *span.from.keys().next()?, *span.to.keys().next_back()?)))
            .collect();
        drop(kept);
        let bytes: u64 = spans.iter().map(|s| s.2 - s.1).sum();
        // Memory that is not write-watched is copied whole by every refresh.
        // It was once refreshed only every 120 frames (unmapped pages read
        // one by one cost 14 GB a frame in one run, before they were
        // remembered): streamed geometry then drew from stale buffers, and
        // the garbage ended runs (the card stopped answering 14-90 frames
        // into the opening cutscene; with every frame it ran on). The pass
        // costs some 30 ms a frame this way.
        static WHOLE: std::sync::Mutex<Option<crate::host::FastMap<usize, u64>>> = std::sync::Mutex::new(None);
        let mut whole = WHOLE.lock().unwrap_or_else(|e| e.into_inner());
        let whole = whole.get_or_insert_with(Default::default);
        for (shadow, from, to) in &spans {
            if shadow.unwatched() {
                // By the copy's number: a copy made where one let go was
                // (`shadow::let_go_idle`) has never been refreshed.
                let key = shadow.id() as usize;
                // At most one whole refresh of it a frame.
                const EVERY: u64 = 1;
                match whole.get(&key) {
                    Some(&last) if frame < last + EVERY => continue,
                    _ => {
                        whole.insert(key, frame);
                    }
                }
            }
            shadow.refresh(list, *from, to - from, Ask::sized(Who::HeapViews, to - from));
        }
        HEAP_PASS_VIEWS[0].fetch_add(slots.len() as u64, Ordering::Relaxed);
        HEAP_PASS_VIEWS[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
        HEAP_BUFFER_PASSES.fetch_add(1, Ordering::Relaxed);
        HEAP_BUFFER_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        static LOGGED: AtomicU64 = AtomicU64::new(0);
        // The first pass and every growth of the set by half.
        let seen = LOGGED.load(Ordering::Relaxed);
        if u64::from(views) > seen + seen / 2 {
            LOGGED.store(u64::from(views), Ordering::Relaxed);
            tracing::debug!(
                slots = slots.len(),
                views,
                copies = spans.len(),
                mb = bytes >> 20,
                ms = started.elapsed().as_millis(),
                "buffer views picked by index: those of the heap made ready"
            );
        }
        Some(gpu)
    }

    /// For the frame listing, after a dropped dispatch's line: its group
    /// counts and the compute root arguments it was recorded with (root
    /// constants as hex dwords, root views with the title buffer they
    /// point into). A program that does not translate has no bindings to
    /// list; these say which memory it would have read and written.
    #[cfg(feature = "diagnostics")]
    fn list_dropped_roots(&self, groups: [u32; 3]) {
        crate::capture::op(0, || {
            use std::fmt::Write;
            let [x, y, z] = groups;
            let mut text = format!("  its roots ({x}x{y}x{z}):");
            for (slot, root) in self.compute.iter().enumerate() {
                match root {
                    Root::None => {}
                    Root::Table(a) => {
                        let _ = write!(text, " {slot}=table {a:#x}");
                    }
                    Root::Constants(v) => {
                        let _ = write!(text, " {slot}=constants {:x?}", &v[..v.len().min(48)]);
                    }
                    Root::View(a, size) => {
                        let _ = write!(text, " {slot}=view {a:#x}");
                        if *size != 0 {
                            let _ = write!(text, " of {size} bytes");
                        }
                        match crate::shadow::extent(*a) {
                            Some((start, len)) => {
                                let _ = write!(text, " in buffer {start:#x}+{len:#x}");
                            }
                            None => text.push_str(" in no buffer"),
                        }
                    }
                }
            }
            text
        });
    }

    /// Diagnostics: a draw, dispatch or indirect execution was recorded
    /// into `list` (`compute`: with the compute roots). Its unordered access
    /// views ([`State::view_keys`]) are compared with those bound earlier in
    /// the host list (`crate::barriers` counts):
    /// - `indirect`, an indirect execution of the title's record: `None`
    ///   when clamped, else the record's range. As
    ///   [`crate::barriers::Execution`] has it: the record in a view bound
    ///   earlier in the list, and
    ///   whether a title barrier ordering execute-indirect stands after the
    ///   last such bind; or bound nowhere earlier in it.
    /// - Whether a command that may store bound one of the views earlier in
    ///   the list with no barrier call since: on the host nothing orders the
    ///   two (texture transitions the layer records at binds are not
    ///   counted as barrier calls: an upper bound).
    #[cfg(feature = "diagnostics")]
    fn note_views(&mut self, list: &HostList, compute: bool, indirect: Option<Option<(u64, u64)>>) {
        let (calls, ordering) = crate::barriers::epochs(list);
        let id = list.id();
        let mut views = std::mem::take(&mut self.views);
        if views.list != id {
            views.bound.clear();
            views.indirect = false;
            views.list = id;
        }
        views.keys.clear();
        let stores = self.view_keys(compute, &mut views.keys);
        if let Some(record) = indirect {
            use crate::barriers::Execution;
            let first = !std::mem::replace(&mut views.indirect, true);
            let e = match record {
                None => Execution::Clamped,
                Some((at, len)) => {
                    let r = ViewKey::Range(at, at.saturating_add(len.max(1)));
                    match views.bound.iter().filter(|b| b.key.meets(&r)).map(|b| b.ordering).max() {
                        Some(last) => Execution::Bound(last < ordering),
                        None => Execution::Elsewhere,
                    }
                }
            };
            crate::barriers::execution(e, first);
        }
        if views.keys.iter().any(|k| views.bound.iter().any(|b| b.stored == Some(calls) && b.key.meets(k))) {
            crate::barriers::unordered(indirect.is_some());
        }
        let Views { bound, keys, .. } = &mut views;
        for k in keys.iter() {
            match bound.iter_mut().find(|b| b.key == *k) {
                Some(b) => {
                    b.ordering = ordering;
                    if stores {
                        b.stored = Some(calls);
                    }
                }
                None => bound.push(Bound { key: *k, ordering, stored: stores.then_some(calls) }),
            }
        }
        self.views = views;
    }

    /// Diagnostics: the unordered access views the bound pipeline's stages
    /// name, into `keys`: root views by the title's address and the size
    /// its setter stored (4 bytes when none), the first view of each table
    /// entry the program reads as unordered access (buffers by the range
    /// they view, textures by resource); the layer's own slots and the views
    /// a program picks from the heap by index are not seen. Whether a stage
    /// may store.
    #[cfg(feature = "diagnostics")]
    fn view_keys(&self, compute: bool, keys: &mut Vec<ViewKey>) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let roots = self.roots_ref(compute);
        let mut stores = false;
        for stage in &p.stages {
            let t = stage.translated();
            stores |= t.stores || t.stores_images;
            for &(slot, _) in &stage.root_uavs {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                if let Some(&Root::View(address, size)) = roots.get(usize::from(slot)) {
                    keys.push(ViewKey::Range(address, address.saturating_add(size.max(4))));
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind == ResourceType::Uav) {
                let Some(&Root::Table(table)) = roots.get(usize::from(u.slot)) else {
                    continue;
                };
                let Some(view) = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) else {
                    continue;
                };
                let key = match (crate::descriptor::host::buffer_range(&view), &view) {
                    (Some((at, len)), _) => ViewKey::Range(at, at.saturating_add(len.max(1))),
                    (None, View::Unordered(r, _, desc)) => match crate::resource::buffer_bytes(*r as This) {
                        Some((base, size)) if desc.is_none() => {
                            ViewKey::Range(base as u64, (base as u64).saturating_add(size.max(1)))
                        }
                        _ => ViewKey::Texture(*r),
                    },
                    (None, View::Placed(true, _, desc)) => {
                        ViewKey::Texture((u64::from(desc[10]) | u64::from(desc[11]) << 32) as usize)
                    }
                    _ => continue,
                };
                keys.push(key);
            }
        }
        stores
    }

    /// Runs a dispatch on the host. `threads`: x, y and z count threads
    /// (`DispatchX` with the hardware's `USE_THREAD_DIMENSIONS`), else
    /// thread groups.
    pub(crate) fn dispatch(&mut self, list: &HostList, x: u32, y: u32, z: u32, threads: bool) {
        let p: &HostPipeline = if draw_pso_cache_opt_enabled()
            && self.pipeline != 0
            && self.pipeline == self.cached_pso_key
            && self.cached_pso_ptr != 0
            && self.cached_pso_kind == 2
        {
            // SAFETY: `cached_pso_ptr` points into `Pending::made`'s `OnceLock`
            // for `self.pipeline` (compute PSO) and is cleared on `clear()`/`reset()`
            // and `set_pipeline()`.
            unsafe { &*(self.cached_pso_ptr as *const HostPipeline) }
        } else {
            if crate::pipeline::is_skipped(self.pipeline as This) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::pipeline::note_drop(self.pipeline as This);
                return;
            }
            // The console's structure builder never runs (`crate::bvh`): reached only with its
            // calls not hooked.
            if crate::pipeline::is_builder(self.pipeline as This) {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                once!("ray-tracing structure builder: a stage of the console's is dispatched (its calls are not hooked), not run");
                #[cfg(feature = "diagnostics")]
                crate::pipeline::note_why_of(
                    self.pipeline as This,
                    "a stage of the console's ray-tracing structure builder, which never runs".to_owned(),
                );
                return;
            }
            let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
                once!(
                    pipeline = format_args!("{:#x}", self.pipeline),
                    "dispatch: dropped, no host pipeline"
                );
                DROPPED.fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                {
                    crate::pipeline::note_drop(self.pipeline as This);
                    self.list_dropped_roots([x, y, z]);
                }
                return;
            };
            if !p.compute {
                once!("dispatch: dropped, with a graphics pipeline");
                return;
            }
            if draw_pso_cache_opt_enabled() {
                self.cached_pso_key = self.pipeline;
                self.cached_pso_ptr = std::ptr::from_ref(p) as usize;
                self.cached_pso_kind = 2;
            }
            p
        };
        if !self.bind(list, p, true) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let asked = [x, y, z];
        let [x, y, z] = if threads { groups_of(p, asked) } else { asked };
        #[cfg(feature = "diagnostics")]
        if threads {
            let all = |n: [u32; 3]| n.iter().map(|n| u64::from(*n)).product();
            crate::list::note_dispatch_x(all(asked), all([x, y, z]));
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| self.op_text(format!("dispatch {x}x{y}x{z}"), true));
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("dispatch"));
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, true, || format!("dispatch {x}x{y}x{z}"));
        list.before_gpu_work();
        match group_base(p) {
            Some((param, dword)) if x > crate::indirect::PART => {
                // More than the host runs in one dimension: in parts.
                // SAFETY: an open list with everything set; the parameter
                // and dword are the pipeline's.
                unsafe {
                    let mut base = 0;
                    while base < x {
                        list.list.SetComputeRoot32BitConstant(param, base, dword);
                        list.list.Dispatch((x - base).min(crate::indirect::PART), y, z);
                        base += crate::indirect::PART;
                    }
                    list.list.SetComputeRoot32BitConstant(param, 0, dword);
                }
                self.sent.forget(true, param);
            }
            // SAFETY: an open list with everything set.
            _ => unsafe { list.list.Dispatch(x, y, z) },
        }
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, true, None);
        count_dispatched();
    }

    /// With the pass recorder on (`crate::passrec`), before an execution of
    /// the bound pipeline (`what`: the command as recorded): what it reads
    /// is recorded, and what [`crate::passrec::after`] copies of what it
    /// writes.
    #[cfg(feature = "diagnostics")]
    fn record_before(&self, list: &HostList, compute: bool, what: impl FnOnce() -> String) -> Option<crate::passrec::Token> {
        if !crate::passrec::on() {
            return None;
        }
        let p = crate::pipeline::host_pipeline(self.pipeline as This)?;
        let (targets, depth): (&[usize], _) =
            if compute { (&[], None) } else { (&self.targets, Some((self.depth, self.depth_state != DEPTH_READ))) };
        crate::passrec::before(list, p, what, || self.record_views(p, compute), targets, depth)
    }

    /// The views the tables of `p`'s stages name, as the title's records
    /// have them now: each table's entries the stage names and those it
    /// picks by a root constant (a range of several views is named by its
    /// first; a view the program reaches by a heap index it computes is not
    /// here).
    #[cfg(feature = "diagnostics")]
    fn record_views(&self, p: &HostPipeline, compute: bool) -> Vec<crate::passrec::Named> {
        let roots = self.roots_ref(compute);
        let mut out = Vec::new();
        for stage in &p.stages {
            for table_plan in &stage.plan.tables {
                let Some(&Root::Table(table)) = roots.get(usize::from(table_plan.slot)) else {
                    continue;
                };
                let mut entries: Vec<u32> = table_plan
                    .named
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| n.is_some())
                    .map(|(k, _)| k as u32)
                    .collect();
                for index in &table_plan.indexed {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    entries.push(index.byte_offset.wrapping_add(constant << index.shift) / 32);
                }
                entries.sort_unstable();
                entries.dedup();
                for k in entries.into_iter().filter(|&k| k < LIST_MOST) {
                    if let Some(view) = crate::descriptor::view(table + u64::from(k) * 32) {
                        out.push(crate::passrec::Named { stage: stage.shader.stage, slot: table_plan.slot, entry: k, view });
                    }
                }
            }
        }
        out
    }

    /// Before a draw in a frame whose targets are dumped: the grid of
    /// pixels of its first target (`capture::probe_cells`), read now or as
    /// the draw before it on this list left it. With the draw's line in the
    /// frame's operations, for [`State::cells_after`].
    #[cfg(feature = "diagnostics")]
    fn cells_before(&self, list: &HostList) -> Option<(u64, usize, u64)> {
        let target = *self.targets.first()?;
        let texture = crate::resource::host_made(target as This)?;
        let (on, of, slot) = CELLS_READ.with(std::cell::Cell::get);
        let before = if on == std::ptr::from_ref(list) as usize && of == target {
            slot
        } else {
            crate::capture::probe_cells(&list.list, texture)?
        };
        Some((crate::capture::last_op(), target, before))
    }

    /// After the draw [`State::cells_before`] was called for: reads the
    /// grid again and notes the two for the frame's `frame-<n>-cells.txt`.
    #[cfg(feature = "diagnostics")]
    fn cells_after(&self, list: &HostList, before: Option<(u64, usize, u64)>) {
        CELLS_READ.with(|c| c.set((0, 0, 0)));
        let Some((op, target, before)) = before else { return };
        let Some(texture) = crate::resource::host_made(target as This) else { return };
        let Some(after) = crate::capture::probe_cells(&list.list, texture) else { return };
        crate::capture::cells_of_draw(op, target, before, after);
        CELLS_READ.with(|c| c.set((std::ptr::from_ref(list) as usize, target, after)));
    }

    /// With `LARP_DUMP_DRAW_BYTES`, in a frame whose targets are dumped,
    /// after the draw's line in the frame's operations and before the draw:
    /// for each stage whose hash the switch names, the views its program
    /// reads, with where the host holds each one's bytes, to
    /// `capture::draw_bytes` (`frame-<n>-bytes.txt`).
    ///
    /// `arguments`: an indirect execution's record, read with the first
    /// named stage. Of a dispatch only that is read.
    #[cfg(feature = "diagnostics")]
    fn draw_bytes(&self, list: &HostList, arguments: Option<crate::capture::ByteView>) {
        let Some(wanted) = crate::capture::bytes_wanted() else { return };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else { return };
        let mut arguments = arguments;
        // (The draw's line: the dump's own wait adds one.)
        let op = crate::capture::last_op();
        for stage in &p.stages {
            let hash = stage.shader.hash.to_ascii_lowercase();
            let mut entries = wanted.iter().filter(|w| hash.starts_with(w.hash.as_str())).peekable();
            if entries.peek().is_none() {
                continue;
            }
            let follows: Vec<&crate::capture::Follow> = entries.flat_map(|w| &w.follows).collect();
            let (notes, mut views) = if p.compute {
                (vec!["a dispatch: only its arguments are read".to_owned()], Vec::new())
            } else {
                self.bytes_of(stage, &follows)
            };
            if let Some(arguments) = arguments.take() {
                views.insert(0, arguments);
            }
            crate::capture::draw_bytes(list, op, stage.shader.hash.clone(), notes, views);
        }
    }

    /// [`State::draw_bytes`] for one stage of a draw: lines for what is not
    /// read, and the views to read (each with its name in the op record,
    /// its title address, and the host buffer and offset holding its bytes
    /// as the bind found them, or why none is read). Then, per follow, the
    /// source's word and the target's bytes at the offset it gives, or the
    /// bytes of the view its heap pick names.
    #[cfg(feature = "diagnostics")]
    fn bytes_of(
        &self,
        stage: &crate::pipeline::host::Stage,
        follows: &[&crate::capture::Follow],
    ) -> (Vec<String>, Vec<crate::capture::ByteView>) {
        use crate::capture::ByteView;
        // The host buffer, the offset in it, what it is, and the bytes of
        // it from there that hold the view's memory; or why none is read.
        type Host = Result<(ID3D12Resource, u64, String, u64), String>;
        let t = stage.translated();
        let mut notes = Vec::new();
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
            notes.push("reads title memory by address too: those reads are not listed".to_owned());
        }
        if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
            notes.push("picks buffers from the view heap by index too: only those user data names are listed".to_owned());
        }
        // A host copy at a title address: its buffer and the address's
        // offset there.
        let copy_at = |s: &crate::shadow::Shadow, address: u64| -> (ID3D12Resource, u64, String, u64) {
            let base = {
                s.gpu_base()
            };
            let what = format!("copy {} {}", s.id(), s.placement());
            (s.buffer.clone(), s.gpu(address) - base, what, s.left(address))
        };
        // A buffer view's host bytes: the copy the slot's making finds.
        let buffer_view = |view: &View| -> Option<(u64, u64, Host)> {
            let (address, len) = crate::descriptor::host::buffer_range(view)?;
            let host = match crate::descriptor::host::buffer_copy(view) {
                Some((s, a, _)) => Ok(copy_at(&s, a)),
                None if len == 0 => Err("an empty view".to_owned()),
                None => Err("no host copy".to_owned()),
            };
            Some((address, len, host))
        };
        // (name, title address, view bytes if known, host)
        let mut base: Vec<(String, u64, Option<u64>, Host)> = Vec::new();
        for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav")] {
            for &(slot, _) in views {
                if slot >= larp_shader::emit::sites::SLOT_RTAS {
                    continue;
                }
                let name = format!("root{slot} {what}");
                let Some(&Root::View(address, size)) = self.roots_ref(false).get(usize::from(slot)) else {
                    notes.push(format!("{name}: not set"));
                    continue;
                };
                if crate::shadow::in_null_page(address) {
                    notes.push(format!("{name} {address:#x}: a null address (a buffer of zeros)"));
                    continue;
                }
                let block = self
                    .upload_blocks
                    .iter()
                    .find(|b| b.start <= address && address - b.start < b.len);
                let host: Host = match block {
                    // A view inside a block the list handed out: the
                    // block's bytes in the list's upload memory.
                    Some(UploadBlock { start, len, copy: Some((buffer, offset, gpu)) })
                        if what != "uav" && (what == "srv" || (gpu + address - start) % 256 == 0) =>
                    {
                        let into = address - start;
                        Ok((buffer.clone(), offset + into, "list upload block".to_owned(), len - into))
                    }
                    Some(UploadBlock { copy: None, .. }) if what != "uav" => {
                        Err("in a list upload block not yet copied".to_owned())
                    }
                    _ => match crate::shadow::find(address, 1) {
                        None => Err("no host copy".to_owned()),
                        // A root constant view not on 256 bytes of a copy
                        // the GPU does not own: filled in scratch (`root_view`).
                        Some(s) if what == "cbv" && s.gpu(address) % 256 != 0 && !s.owned() => Err(
                            "constants not on 256 bytes of their copy: filled from title memory into list scratch at \
                             submission"
                                .to_owned(),
                        ),
                        Some(s) => Ok(copy_at(&s, address)),
                    },
                };
                base.push((name, address, (size != 0).then_some(size), host));
            }
        }
        for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
            let kind = format!("{:?}", u.kind).to_ascii_lowercase();
            let name = format!("s{}+{} {kind}", u.slot, u.table_offset_dwords);
            let Some(Root::Table(table)) = self.roots_ref(false).get(usize::from(u.slot)) else {
                notes.push(format!("{name}: table not set"));
                continue;
            };
            match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                None => notes.push(format!("{name}: no view in the title's slot")),
                Some(View::Constant(address, size)) => {
                    let len = u64::from(size);
                    let on_card = crate::shadow::find(address, len).filter(|s| {
                        let (a, end) = (address as usize, (address + len) as usize);
                        (crate::host::late()
                            && crate::host::flights_write(a, end)
                            && !s.writes_stay()
                            && crate::host::flights_write_only(s, a, end))
                            || ((crate::regions::owned(a, size as usize) || crate::pieces::holds(address, len))
                                && s.owned())
                    });
                    let host = match on_card {
                        // Copied on the card from its host copy, on the list.
                        Some(s) => Ok(copy_at(&s, address)),
                        None => Err("constants: filled from title memory into list scratch at submission".to_owned()),
                    };
                    base.push((name, address, Some(len), host));
                }
                Some(view) => {
                    if let Some((address, len, host)) = buffer_view(&view) {
                        base.push((name, address, Some(len), host));
                    }
                }
            }
        }
        // User data that names a slot of the view heap holding a buffer
        // view (as the op record reads them).
        let heap = (self.heaps[0] != 0).then(|| crate::descriptor::heap(self.heaps[0] as This));
        for u in &t.host.user_data {
            if let RootType::Other(_) = u.root {
                continue;
            }
            let v = self.user_value(false, u.slot, u.root, u.dword);
            let index = if u.root == RootType::Table { v / 32 } else { v };
            let Some(view) = heap.and_then(|h| h.handle(index)).and_then(crate::descriptor::view) else {
                continue;
            };
            if let Some((address, len, host)) = buffer_view(&view) {
                base.push((format!("u{} heap slot {index}", u.index), address, Some(len), host));
            }
        }
        // The host side of the bytes `by` past a view's first.
        let shift = |host: &Host, by: u64| -> Host {
            match host.clone()? {
                (_, _, what, left) if by >= left => Err(format!("{what}: {by:#x} is past the bytes it holds ({left:#x})")),
                (buffer, offset, what, left) => Ok((buffer, offset + by, what, left - by)),
            }
        };
        let mut views: Vec<ByteView> = base
            .iter()
            .map(|(name, address, len, host)| ByteView {
                label: name.clone(),
                address: *address,
                // A view of unknown length: its first 128 bytes.
                len: len.unwrap_or(128).min(crate::capture::BYTES_SLOT),
                note: len.map(|l| format!("view {l:#x}")).unwrap_or_default(),
                host: host.clone(),
            })
            .collect();
        let named = |n: &str| base.iter().find(|b| b.0.split(' ').next() == Some(n));
        // `len` bytes of a view from byte `by`, in pieces of what one read
        // holds.
        let pieces = |views: &mut Vec<ByteView>, label: &str, note: String, address: u64, host: &Host, by: u64, len: u64| {
            const PIECE: u64 = 128;
            for at in (0..len).step_by(PIECE as usize) {
                views.push(ByteView {
                    label: if at == 0 { label.to_owned() } else { format!("{label} +{at:#x}") },
                    address: address.wrapping_add(by + at),
                    len: (len - at).min(PIECE),
                    note: if at == 0 { note.clone() } else { String::new() },
                    host: shift(host, by + at),
                });
            }
        };
        for f in follows {
            if let Some(pick) = &f.pick {
                let spec = format!("heap@{}", f.source);
                let Some(u) = t
                    .host
                    .user_data
                    .iter()
                    .find(|u| u.index == pick.user && !matches!(u.root, RootType::Other(_)))
                else {
                    notes.push(format!("{spec}: the program has no such user data"));
                    continue;
                };
                let v = u64::from(self.user_value(false, u.slot, u.root, u.dword));
                let slot = v & pick.slot_mask;
                let picked = heap
                    .and_then(|h| h.handle(slot as u32))
                    .and_then(crate::descriptor::view)
                    .and_then(|view| buffer_view(&view));
                let Some((address, len, host)) = picked else {
                    notes.push(format!("{spec}: value {v:#x}, heap slot {slot} holds no buffer view"));
                    continue;
                };
                let by = ((v >> pick.shift) & pick.element_mask).wrapping_mul(f.scale);
                let note = format!(
                    "value {v:#x}: heap slot {slot}, view {address:#x} of {len:#x} bytes, from byte {by:#x}{}",
                    if by >= len { ", past its end" } else { "" }
                );
                pieces(&mut views, &spec, note, address, &host, by, f.len);
                continue;
            }
            let mut spec = format!("{}@{}.{}", f.target, f.source, f.word);
            if f.shift != 0 {
                spec.push_str(&format!(">>{}", f.shift));
            }
            if f.mask != u64::from(u32::MAX) {
                spec.push_str(&format!("&{}", f.mask));
            }
            spec.push_str(&format!("*{}", f.scale));
            if f.count != 1 {
                spec.push_str(&format!("^{}/{}", f.count, f.stride));
            }
            let Some(source) = named(&f.source) else {
                notes.push(format!("{spec}: the program reads no such view"));
                continue;
            };
            // `None`: the heap slot the value names (`slot@`).
            let target = if f.target == "slot" {
                None
            } else {
                let Some(target) = named(&f.target) else {
                    notes.push(format!("{spec}: the program reads no such view"));
                    continue;
                };
                Some(target)
            };
            // Per heap slot named, the elements that name it.
            let mut slots: std::collections::BTreeMap<u64, Vec<u64>> = std::collections::BTreeMap::new();
            let (mut spent, mut unreadable) = (0u64, 0u64);
            for e in 0..f.count {
                let at = e * f.stride + f.word * 4;
                let past = source.2.is_some_and(|l| at + 4 > l);
                if past && f.count > 1 {
                    notes.push(format!("{spec}: element {e} on is past the source view's end"));
                    break;
                }
                if f.count == 1 && target.is_some() {
                    views.push(ByteView {
                        label: format!("{} word {}", f.source, f.word),
                        address: source.1 + at,
                        len: 4,
                        note: if past { "past the view's end".to_owned() } else { String::new() },
                        host: shift(&source.3, at),
                    });
                }
                let mut word = [0u8; 4];
                if !crate::host::read_title((source.1 + at) as *const u8, &mut word) {
                    unreadable += 1;
                    continue;
                }
                let word = u64::from(u32::from_le_bytes(word));
                let by = ((word >> f.shift) & f.mask).wrapping_mul(f.scale);
                let Some(target) = target else {
                    slots.entry(by).or_default().push(e);
                    continue;
                };
                if spent + f.len > crate::capture::FOLLOW_MOST {
                    notes.push(format!("{spec}: elements from {e} on not read (more than the bytes one follow reads)"));
                    break;
                }
                spent += f.len;
                let note = format!(
                    "word {word:#x} -> {by:#x} into the view{}",
                    if target.2.is_some_and(|l| by >= l) { ", past its end" } else { "" }
                );
                let label = if f.count == 1 {
                    format!("{}@{}.{}", f.target, f.source, f.word)
                } else {
                    format!("{}@{}.{}[{e}]", f.target, f.source, f.word)
                };
                pieces(&mut views, &label, note, target.1, &target.3, by, f.len);
            }
            if unreadable > 0 {
                notes.push(format!("{spec}: the source's word is unreadable in {unreadable} element(s)"));
            }
            let view_heap = self
                .heaps
                .iter()
                .filter(|&&h| h != 0)
                .map(|&h| crate::descriptor::heap(h as This))
                .find(|h| !h.samplers());
            for (index, elements) in &slots {
                let mut named_by: Vec<String> = elements.iter().take(8).map(u64::to_string).collect();
                if elements.len() > 8 {
                    named_by.push(format!("and {} more", elements.len() - 8));
                }
                let what = match (u32::try_from(*index), view_heap) {
                    (Err(_), _) => "past any heap".to_owned(),
                    (_, None) => "no view heap set".to_owned(),
                    (Ok(index), Some(h)) => match h.host() {
                        Some(host) => host.describe_pick(index, h.handle(index)),
                        None => "the view heap has no host heap".to_owned(),
                    },
                };
                notes.push(format!(
                    "{spec}: heap slot {index} (named by {} element(s): {}): {what}",
                    elements.len(),
                    named_by.join(" ")
                ));
            }
        }
        (notes, views)
    }

    /// What a draw or dispatch runs, for the device-removed report of a
    /// build without diagnostics (`HostList::note_program`): its kind and
    /// the pipeline, whose name is its programs'.
    #[cfg(not(feature = "diagnostics"))]
    fn program_text(&self, kind: &str) -> String {
        match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) => format!("{kind} {}", p.name),
            None => kind.to_owned(),
        }
    }

    /// What a draw or dispatch runs, for the device-removed report
    /// (diagnostics): the pipeline, then per stage the user data it gets
    /// (with the view at that heap index, if one is), the host addresses
    /// of its root views and the views its tables name.
    #[cfg(feature = "diagnostics")]
    fn op_text(&self, kind: String, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return kind;
        };
        let mut text = format!("{kind} {}", p.name);
        // What it draws into (a dispatch writes through its views below).
        if !compute {
            let described = |t: usize| {
                crate::resource::host_made(t as This).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{t:#x} {}x{} f{}", d.Width, d.Height, d.Format.0)
                })
            };
            let targets: Vec<String> = self.targets.iter().filter_map(|&t| described(t)).collect();
            let _ = write!(text, " targets {targets:?} depth {:?} state [{}]", described(self.depth), p.state);
            // The title's scissor and viewport at this draw (the first of
            // each): the title draws what it sees through a
            // portal (a window, from inside a room) under the portal's
            // rectangle, and the listing did not say which draws those are.
            if let Some(r) = self.scissors.first() {
                let _ = write!(text, " scissor [{} {} {} {}]", r.left, r.top, r.right, r.bottom);
            }
            if let Some(v) = self.viewports.first() {
                let _ = write!(
                    text,
                    " viewport [{} {} {} {} depth {}..{}]",
                    v.TopLeftX, v.TopLeftY, v.Width, v.Height, v.MinDepth, v.MaxDepth
                );
            }
        }
        let views = (self.heaps[0] != 0)
            .then(|| crate::descriptor::heap(self.heaps[0] as This).host())
            .flatten();
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}:", stage.shader.hash);
            for u in &t.host.user_data {
                let v = match u.root {
                    RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                    _ => self.user_value(compute, u.slot, u.root, u.dword),
                };
                let _ = write!(text, " u{}={v:#x}", u.index);
                let index = if u.root == RootType::Table { v / 32 } else { v };
                if let Some(slot) = views.and_then(|h| h.describe_slot(index)) {
                    let _ = write!(text, " [heap {index}: {slot}]");
                }
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot)) {
                    let host = crate::shadow::find(*address, 1)
                        .map(|s| (s.gpu(*address), s.left(*address)));
                    let _ = write!(text, " root{slot}={address:#x} host {host:#x?}");
                }
            }
        }
        let _ = write!(text, " tables {:?}", self.reads(compute));
        let _ = write!(text, " {{mem {}}}", self.placements(&kind, compute).join(","));
        // The timing run's slowest programs: everything they bind, said in
        // the report (`crate::copystat::where_wanted`).
        if crate::host::timing_run()
            && let Some(key) = crate::copystat::where_wanted(&text)
        {
            crate::copystat::where_note(key, self.where_text(&kind, compute));
        }
        text
    }

    /// `LARP_WATCH_PICKS` (`crate::pickwatch`): for a stage of `p` that
    /// is the watched program, the slots it picks by the indices in its
    /// table, each with what the host heap holds there now, and the four
    /// floats of its constants.
    #[cfg(feature = "diagnostics")]
    fn watch_picks(&self, p: &HostPipeline, compute: bool) {
        use crate::pickwatch;
        let Some(w) = pickwatch::wanted() else { return };
        if self.heaps[0] == 0 {
            return;
        }
        let heap = crate::descriptor::heap(self.heaps[0] as This);
        let Some(host) = heap.host() else { return };
        // The view the listing names `s<slot>+<dword>`.
        let named = |(slot, dword): pickwatch::Named| match self.roots_ref(compute).get(usize::from(slot)) {
            Some(&Root::Table(table)) => crate::descriptor::view(table + u64::from(dword) * 4),
            _ => None,
        };
        for stage in &p.stages {
            let program = stage.shader.hash.to_string();
            if !program.starts_with(&w.hash) {
                continue;
            }
            let t = stage.translated();
            let Some(u) = t.host.user_data.iter().find(|u| u.index == w.user) else { continue };
            let offset = match u.root {
                RootType::Other(kind) => self.host_word(compute, kind, u.slot, u.dword, None),
                _ => self.user_value(compute, u.slot, u.root, u.dword),
            };
            let Some(View::Placed(_, _, desc)) = named(w.heap_view) else { continue };
            let table = (u64::from(desc[10]) | u64::from(desc[11]) << 32) + u64::from(offset);
            for &at in &w.offsets {
                let Some(slot) = pickwatch::peek::<u32>(table + u64::from(at)) else { continue };
                let handle = heap.handle(slot);
                if pickwatch::pick_changed(table, at, slot, host.pick_key(slot, handle)) {
                    pickwatch::say_pick(&program, table, at, slot, &host.describe_pick(slot, handle));
                }
            }
            // The floats' view: constants, or a buffer view (the glass reads
            // them from the first record of a buffer view of its draw).
            let floats_at = w.constants.and_then(|(view, byte)| {
                let address = match named(view)? {
                    View::Constant(address, _) => address,
                    view => crate::descriptor::host::buffer_range(&view)?.0,
                };
                Some(address + u64::from(byte))
            });
            if let Some(at) = floats_at
                && let Some(values) = pickwatch::peek::<[f32; 4]>(at)
            {
                pickwatch::floats(&program, table, values);
            }
        }
    }

    /// The heap of the element stride table of the bound view heap
    /// ([`larp_shader::emit::SLOT_STRIDES`]; diagnostics).
    #[cfg(feature = "diagnostics")]
    fn strides_heap(&self) -> Option<String> {
        let heap = self
            .heaps
            .iter()
            .filter(|&&h| h != 0)
            .map(|&h| crate::descriptor::heap(h as This))
            .find(|h| !h.samplers())?;
        Some(crate::host::heap_kind(heap.host()?.strides_buffer()?))
    }

    /// Everything a command binds, for the timing run's report on the
    /// slowest programs (diagnostics): the command (group counts of a
    /// dispatch; an indirect one's arguments are the card's, written
    /// before it runs, and are not read here), then per stage its root
    /// views and the views its tables name, each with the title range, the
    /// host copy's range and placement ([`crate::shadow::Shadow::placement`])
    /// and the heap its buffer was made in, whether the program may write
    /// it, textures with their size and heap; our directory of title memory
    /// by address with what it numbers, our fault notes and stride table;
    /// a draw's vertex and index buffers.
    #[cfg(feature = "diagnostics")]
    fn where_text(&self, kind: &str, compute: bool) -> String {
        use std::fmt::Write;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return format!("{kind}: no host pipeline");
        };
        let copy = |s: &crate::shadow::Shadow| {
            let (start, len) = s.span();
            format!(
                "copy {start:#x}+{len:#x} {} {}{}",
                s.placement(),
                crate::host::heap_kind(&s.buffer),
                if s.writes_pending() { " (shader writes pending)" } else { "" }
            )
        };
        let texture = |r: This| {
            crate::resource::host_made(r).map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!(
                    "texture dim {} {}x{}x{} mips {} f{} {}",
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::heap_kind(t)
                )
            })
        };
        let mut text = format!("{kind} {}", p.name);
        for stage in &p.stages {
            let t = stage.translated();
            let _ = write!(text, " | {}: stores {} stores-by-address {}", stage.shader.hash, t.stores, t.stores_by_address);
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                let _ = write!(text, "; reads title memory by address: {}", crate::memory::where_text());
            }
            if t.host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES) {
                let _ = write!(
                    text,
                    "; picks buffers from the view heap by index (any buffer view of the heap; not listed), stride table {}",
                    self.strides_heap().unwrap_or_else(|| "none".into())
                );
            }
            for (views, what) in [(&stage.root_cbvs, "cbv"), (&stage.root_srvs, "srv"), (&stage.root_uavs, "uav (written)")] {
                for &(slot, _) in views {
                    if slot >= larp_shader::emit::sites::SLOT_RTAS {
                        continue;
                    }
                    match self.roots_ref(compute).get(usize::from(slot)) {
                        Some(&Root::View(address, size)) => {
                            let host = crate::shadow::find(address, 1).map(|s| copy(&s)).unwrap_or_else(|| "no copy".into());
                            let _ = write!(text, "; root {slot} {what} {address:#x} size {size:#x}: {host}");
                        }
                        _ => {
                            let _ = write!(text, "; root {slot} {what} not set");
                        }
                    }
                }
            }
            for u in t.used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    let _ = write!(text, "; table {}+{} {:?} not set", u.slot, u.table_offset_dwords, u.kind);
                    continue;
                };
                let view = crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4);
                let what = match &view {
                    None => "no view".to_owned(),
                    Some(View::Constant(address, size)) => format!("constants {address:#x} size {size:#x} (scratch: up)"),
                    Some(v) => match crate::descriptor::host::buffer_copy(v) {
                        Some((s, address, len)) => format!("buffer {address:#x} size {len:#x}: {}", copy(&s)),
                        None => match v {
                            View::Shader(r, _) | View::Unordered(r, ..) => {
                                texture(*r as This).unwrap_or_else(|| describe(Some(v)))
                            }
                            _ => describe(Some(v)),
                        },
                    },
                };
                let written = matches!(view, Some(View::Unordered(..)) | Some(View::Placed(true, ..)));
                let _ = write!(
                    text,
                    "; table {}+{} {:?}{}: {what}",
                    u.slot,
                    u.table_offset_dwords,
                    u.kind,
                    if written { " (written)" } else { "" }
                );
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0 && v.address != 0 {
                    let host = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                        .map(|s| copy(&s))
                        .unwrap_or_else(|| "no copy".into());
                    let _ = write!(text, "; vertex {slot} {:#x} size {:#x}: {host}", v.address, v.size);
                }
            }
            if kind.starts_with("indexed") {
                let host = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
                    .map(|s| copy(&s))
                    .unwrap_or_else(|| "no copy".into());
                let _ = write!(text, "; index {:#x} size {:#x}: {host}", self.index.address, self.index.size);
            }
            for &t in &self.targets {
                if let Some(d) = texture(t as This) {
                    let _ = write!(text, "; target {d}");
                }
            }
            if let Some(d) = texture(self.depth as This) {
                let _ = write!(text, "; depth {d}");
            }
        }
        text
    }

    /// Where the buffer memory a command reads lives (diagnostics, for the
    /// timing run's sums by placement, `crate::copystat`): for its root
    /// views, vertex and index buffers and the buffer views of its tables,
    /// each host copy's [`crate::shadow::Shadow::placement`], and "up" for
    /// constant buffer views of tables (filled in scratch memory, or on the
    /// card behind flights). Views picked by index from the heap are not
    /// looked at.
    #[cfg(feature = "diagnostics")]
    fn placements(&self, kind: &str, compute: bool) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        let mut add = |what: &'static str| {
            if !out.contains(&what) {
                out.push(what);
            }
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return Vec::new();
        };
        for stage in &p.stages {
            // Our own buffers of a program that reads title memory by
            // address or picks buffers from the heap by index.
            let host = &stage.translated().host;
            if host.root_srvs.contains(&larp_shader::emit::SLOT_MEMORY) {
                match crate::memory::directory_in_pc() {
                    Some(true) => add("dir-pc"),
                    Some(false) => add("dir-card"),
                    None => {}
                }
            }
            if host.root_uavs.contains(&larp_shader::emit::SLOT_FAULTS) {
                add("faults-pc");
            }
            if host.root_srvs.contains(&larp_shader::emit::SLOT_STRIDES)
                && self.strides_heap().is_some_and(|h| h.contains("PC memory"))
            {
                add("strides-pc");
            }
            for &(slot, _) in stage.root_cbvs.iter().chain(&stage.root_srvs).chain(&stage.root_uavs) {
                if let Some(Root::View(address, _)) = self.roots_ref(compute).get(usize::from(slot))
                    && let Some(s) = crate::shadow::find(*address, 1)
                {
                    add(s.placement());
                }
            }
            for u in stage.translated().used.iter().filter(|u| u.root == RootType::Table && u.kind != ResourceType::Sampler) {
                let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                    continue;
                };
                match crate::descriptor::view(table + u64::from(u.table_offset_dwords) * 4) {
                    Some(View::Constant(..)) => add("up"),
                    Some(view) => {
                        if let Some((s, _, _)) = crate::descriptor::host::buffer_copy(&view) {
                            add(s.placement());
                        }
                    }
                    None => {}
                }
            }
        }
        if !compute {
            for (slot, v) in self.vertex.iter().enumerate() {
                if p.slots & 1 << slot != 0
                    && v.address != 0
                    && let Some(s) = crate::shadow::find(v.address, u64::from(v.size.max(1)))
                {
                    add(s.placement());
                }
            }
            if kind.starts_with("indexed")
                && let Some(s) = crate::shadow::find(self.index.address, u64::from(self.index.size.max(1)))
            {
                add(s.placement());
            }
        }
        out
    }

    /// Runs a mesh dispatch of `x` groups on the host (the title's mesh
    /// programs are one-dimensional).
    pub(crate) fn dispatch_mesh(&mut self, list: &HostList, x: u32) {
        if self.masked_out() {
            return;
        }
        // More than 65,535 groups in a dimension is undefined on the host
        // (D3D12's limit); cut to that, said once.
        let x = if x > 65_535 {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(groups = x, "a mesh dispatch over 65,535 groups is cut to 65,535"));
            65_535
        } else {
            x
        };
        #[cfg(feature = "diagnostics")]
        self.trace("mesh", x, 0);
        let ran = if self.prepare_for(list, false, true) {
            {
                list.before_gpu_work();
                #[cfg(feature = "diagnostics")]
                list.note_op(|| self.op_text(format!("mesh {x}"), false));
                #[cfg(not(feature = "diagnostics"))]
                list.note_program(|| self.program_text("mesh"));
                #[cfg(feature = "diagnostics")]
                self.draw_bytes(list, None);
                #[cfg(feature = "diagnostics")]
                let cells = self.cells_before(list);
                #[cfg(feature = "diagnostics")]
                let recorded = self.record_before(list, false, || format!("mesh {x}"));
                // SAFETY: an open list with everything set; `list7` inherits `ID3D12GraphicsCommandList6`.
                unsafe {
                    list.list7.DispatchMesh(x, 1, 1);
                }
                #[cfg(feature = "diagnostics")]
                crate::passrec::after(list, recorded);
                #[cfg(feature = "diagnostics")]
                self.cells_after(list, cells);
                #[cfg(feature = "diagnostics")]
                self.note_views(list, false, None);
                count_drawn();
                true
            }
        } else {
            false
        };
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    fn roots_ref(&self, compute: bool) -> &Vec<Root> {
        if compute {
            &self.compute
        } else {
            &self.graphics
        }
    }

    /// The host slot of the title's slot that the table entry `u` names,
    /// made from the title's record, and the memory of its view made
    /// readable for the draw.
    fn table_entry(&self, list: &HostList, u: &UsedResource, compute: bool) {
        let Some(Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return;
        };
        let handle = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(handle) else {
            return;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(handle)) else {
            return;
        };
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        if let Some(view) = host.mirror(index, handle, true) {
            // Why the slot reads nothing: as made now, or as made before.
            #[cfg(feature = "diagnostics")]
            {
                let now = crate::nullviews::last();
                let why = if now != 0 { now } else { host.null_why(index) };
                crate::nullviews::note(why, u.slot, u.table_offset_dwords, &view);
            }
            readable(list, u.kind, &view, None);
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::is_texture_view(&view) {
                crate::texlevels::bind(std::ptr::from_ref(list) as usize, handle);
            }
        }
    }

    /// Whether the table entry `u` names lies at or past the host heap's
    /// count: the title's slot there has no host slot of its own.
    fn past_host(&self, u: &UsedResource, compute: bool) -> bool {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
            return false;
        };
        let end = table + u64::from(u.table_offset_dwords) * 4;
        let Some(heap) = self.heap_of(table) else {
            return false;
        };
        let (Some(host), Some(index)) = (heap.host(), heap.index(end)) else {
            return false;
        };
        index >= host.count()
    }

    /// For a stage that reads no table through lists: the host slots of
    /// the entries `used` names in sampler tables, made from the title's
    /// records. (The translator reads every view descriptor of a table
    /// through the stage's lists; such a stage reads samplers alone through
    /// its tables.)
    fn sampler_tables(&self, list: &HostList, used: &[UsedResource], compute: bool) {
        #[cfg(feature = "diagnostics")]
        let _whole = {
            use crate::descriptor::host::drawstat;
            drawstat::span(drawstat::TABLES, drawstat::TABLES_T)
        };
        // (The plan's entries read through tables.)
        for u in used {
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(u.slot)) else {
                continue;
            };
            if self.heap_of(table).is_some_and(|h| h.samplers()) && !self.past_host(u, compute) {
                self.table_entry(list, u, compute);
            }
        }
    }

    /// The view tables the stage of `t` reads, as lists of host view slots
    /// in the host list's scratch memory ([`Built`]). Returns the handle of
    /// the raw view of the scratch chunk that holds them (`t<SLOT_TABLES>`)
    /// and puts into `made`, by root parameter, each table's user-data
    /// dword: its list's byte offset in the chunk times 8. None if the stage
    /// cannot run (no view heap, a table nothing described, no scratch
    /// memory, no single slot); `made` is then as it was. `plan`: the
    /// stage's tables, as its host pipeline laid them out.
    fn table_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut SmallArr<(u8, u32), 8>,
        shared_ctx: Option<&mut BindSharedCtx>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        #[cfg(feature = "diagnostics")]
        let _whole = (drawstat::span(drawstat::TABLES, drawstat::TABLES_T), drawstat::span(drawstat::LIST_BINDS, drawstat::LIST_T));
        let mut words = std::mem::take(&mut self.scratch.words);
        let mut selected = std::mem::take(&mut self.scratch.selected);
        words.clear();
        let handle = self.stage_lists(list, t, plan, compute, made, (&mut words, &mut selected), shared_ctx);
        self.scratch.words = words;
        self.scratch.selected = selected;
        #[cfg(feature = "diagnostics")]
        if handle.is_none() {
            drawstat::add(drawstat::LIST_DROPPED, 1);
        }
        handle
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_lists(
        &mut self,
        list: &HostList,
        t: &crate::pipeline::Translated,
        plan: &crate::pipeline::host::Plan,
        compute: bool,
        made: &mut SmallArr<(u8, u32), 8>,
        (words, selected): (&mut Vec<u32>, &mut Vec<u32>),
        shared_ctx: Option<&mut BindSharedCtx>,
    ) -> Option<D3D12_GPU_DESCRIPTOR_HANDLE> {
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let Some(heap) = (match self.heaps[0] {
            0 => None,
            h => Some(crate::descriptor::heap(h as This)),
        }) else {
            once!("draw: dropped, a stage reads its tables through lists without a bound view heap");
            return None;
        };
        let host = heap.host()?;
        let heap_key = std::ptr::from_ref(heap) as usize;
        let staged_here = crate::descriptor::stage::region_in(&host.heap);
        // Live from here, before any look at a staged view
        // (`crate::descriptor::stage::Live`): what the lists name and made
        // readable stands while the state stays live.
        let live = self.live.begin();
        self.seen.begin(list, live);
        // The counts the lists stand under, before any record's slot is
        // loaded: a count that moves after this is found moved at the next
        // bind.
        let now = {
            let moved = crate::descriptor::stage::moved();
            if let Some(shared) = shared_ctx {
                let (_, refresh_epoch) = shared.refresh_key(list);
                let opened = shared.opened();
                self.seen.sync_refreshes(refresh_epoch);
                self.seen.textures_now(list);
                self.seen.sync_objects(opened);
            } else {
                self.seen.refreshes_now(list);
                self.seen.textures_now(list);
                self.seen.objects_now();
            }
            Counts {
                moved,
                buffers: self.seen.buffers_emptied,
                textures: self.seen.textures_emptied,
                objects: self.seen.objects_emptied,
            }
        };
        let mut starts: SmallArr<Placed, 8> = SmallArr::default();
        if !t.host.half_views.is_empty() {
            crate::halves::add(crate::halves::N::Binds, 1);
        }
        for table_plan in &plan.tables {
            let slot = table_plan.slot;
            let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(slot)) else {
                continue;
            };
            // A table of another heap (samplers): as without lists, its
            // entries' host slots made from the title's records. (The view
            // heap is the bound heap `heap_of` asks first, and the other
            // is a sampler heap: the table is of the view heap exactly
            // when it lies in it.)
            let Some(first) = heap.index(table) else {
                for u in &table_plan.used {
                    if !self.past_host(u, compute) {
                        self.table_entry(list, u, compute);
                    }
                }
                continue;
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::LIST_TABLES, 1);
            let described = self.table_slots[usize::from(compute)]
                .get(usize::from(slot))
                .filter(|s| s.table == table)
                .map_or(Described::None, |s| s.described);
            let at = match described {
                Described::None => {
                    once!(
                        slot,
                        table = format_args!("{table:#x}"),
                        "descriptor table: a draw or dispatch reads one nothing described (not the table of its \
                         thread's last fill, not a persistent table), it is dropped"
                    );
                    crate::tablefill::add(crate::tablefill::N::Dropped, 1);
                    return None;
                }
                Described::Transient(_) => At::Slot(slot),
                Described::Persistent(i) => At::Persistent(i),
            };
            // The entries the stage reads beside those it names: those it
            // selects by a root constant, those it moves halves through (a
            // range of several views names only its first).
            let picks: &[u32] = if table_plan.indexed.is_empty() && table_plan.halves.last().is_none_or(|&k| k < LIST_MOST) {
                &table_plan.halves
            } else {
                selected.clear();
                selected.extend(table_plan.indexed.iter().map(|index| {
                    let constant = self.user_value(compute, index.constant_slot, RootType::Constants, index.constant_dword);
                    // The shader adds i32 byte offsets and shifts by 5.
                    index.byte_offset.wrapping_add(constant << index.shift) / 32
                }));
                selected.extend_from_slice(&table_plan.halves);
                selected.sort_unstable();
                selected.dedup();
                if selected.last().is_some_and(|&k| k >= LIST_MOST) {
                    once!(slot, "table entry: one selected past the most a list holds is not written");
                    selected.retain(|&k| k < LIST_MOST);
                }
                &selected[..]
            };
            let reads = Reads { named: &table_plan.named, bits: &table_plan.named_bits, picks };
            let lent = self.lent.take().unwrap_or_default();
            let mut built = std::mem::replace(self.built_mut(compute, at), lent);
            let stood = self.stand(list, host, heap, heap_key, staged_here, (table, first, described), now, reads, &mut built);
            self.lent = Some(std::mem::replace(self.built_mut(compute, at), built));
            stood?;
            let reach = (table_plan.named.len() as u32).max(picks.last().map_or(0, |&k| k + 1));
            // The entries at which the shader is shown the unsigned twin of
            // a 16-bit float or signed view (`crate::halves`).
            let twins = if table_plan.half_dwords.is_empty() {
                Vec::new()
            } else {
                half_twins(heap, &self.live, table, &table_plan.half_dwords)
            };
            let built = self.built_ref(compute, at);
            let len = built.words.len();
            // The entries named by their bytes' place that the stage reads
            // and whose word its program takes as a slot alone
            // (`slot_views`): each with the class the layout names it as.
            let viewed: Vec<(u32, ResourceType)> = built
                .bytes
                .iter()
                .filter(|&&k| {
                    let slot = table_plan.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
                    (table_plan.every_slot || slot) && reads.has(u32::from(k))
                })
                .filter_map(|&k| Some((u32::from(k), entry_kind(*built.entries.get(usize::from(*built.at.get(k as usize)?).checked_sub(1)?)?))))
                .collect();
            if twins.is_empty() && viewed.is_empty() && reach as usize <= len {
                starts.push(Placed { slot, source: Source::Table(at), len, chunk: built.chunk, offset: built.offset });
            } else {
                if reach > built.count {
                    once!(
                        slot,
                        reach,
                        count = built.count,
                        "table entry: a stage names or selects one at or past the table's size, it reads the null \
                         slot"
                    );
                }
                let start = words.len();
                words.extend_from_slice(&built.words);
                words.resize(start + len.max(reach as usize), host.title_null());
                // Each twin made readable as the kind the layout names its
                // entry as. A place the layout does not name has no twin:
                // the title wrote no record there, and it reads the null
                // slot as in the table's list.
                let kinds: Vec<Option<ResourceType>> = twins
                    .iter()
                    .map(|(k, ..)| built.entries.iter().find(|&&e| e & crate::tablefill::INDEX == *k).map(|&e| entry_kind(e)))
                    .collect();
                if !twins.is_empty() {
                    crate::halves::add(crate::halves::N::Fresh, 1);
                }
                for ((k, view, twin), kind) in twins.iter().zip(kinds) {
                    let Some(kind) = kind else {
                        continue;
                    };
                    let word = self.twin_entry(list, host, heap_key, view, twin, kind)?;
                    if let Some(w) = words.get_mut(start + *k as usize) {
                        *w = word;
                    }
                }
                if table_plan.every_slot {
                    crate::tablefill::add(crate::tablefill::N::ByteViewsEvery, viewed.len() as u64);
                }
                for (k, kind) in viewed {
                    let word = self.view_entry(list, host, heap_key, table + u64::from(k) * 32, kind)?;
                    if let Some(w) = words.get_mut(start + k as usize) {
                        *w = word;
                    }
                }
                starts.push(Placed { slot, source: Source::Own(start), len: words.len() - start, chunk: 0, offset: 0 });
            }
            // Diagnostics: the constant views in the heap view this stage
            // reads past their size (`crate::constcheck::read_past`).
            #[cfg(feature = "diagnostics")]
            if let Some(placed) = starts.last() {
                for &(dword, end, computed) in &table_plan.constant_reads {
                    let k = (dword / 8) as usize;
                    let word = match placed.source {
                        Source::Table(at) => self.built_ref(compute, at).words.get(k).copied(),
                        Source::Own(start) => words[start..start + placed.len].get(k).copied(),
                    };
                    if word.is_some_and(|w| w & larp_shader::emit::CONSTANTS_IN_HEAP != 0)
                        && let Some(View::Constant(address, size)) = crate::descriptor::view(table + k as u64 * 32)
                    {
                        let place = (std::ptr::from_ref(t) as usize, slot, dword);
                        crate::constcheck::read_past(place, address, size, end, computed, || program_of(self.pipeline, t));
                    }
                }
            }
        }
        // A stage that reads no view table here still reads its view.
        let lone = starts.is_empty();
        if lone {
            words.push(host.title_null());
            starts.push(Placed { slot: 0, source: Source::Own(0), len: 1, chunk: 0, offset: 0 });
        }
        // The stage's own lists, together.
        if !words.is_empty() {
            let (chunk, offset) = self.put(list, heap_key, host, words)?;
            for p in starts.iter_mut() {
                if let Source::Own(start) = p.source {
                    (p.chunk, p.offset) = (chunk, offset + start as u64 * 4);
                }
            }
        }
        // One chunk: that of the stage's own lists, written just now, else
        // that of the first table's list. Lists elsewhere are copied into
        // room taken for them together; if that room is in another chunk
        // (the list's scratch memory has gone on to its next), that chunk
        // is the bind's and the rest follow: three rounds at most, the
        // lists in the first chunk, then those in the second.
        let prepare_pipe_opt = prepare_pipe_opt_enabled();
        let mut target = starts.iter().find(|p| matches!(p.source, Source::Own(_))).unwrap_or(&starts.as_slice()[0]).chunk;
        let mut all_on_target = starts.len() == 1 || starts.iter().all(|p| p.chunk == target);
        if !all_on_target {
            for _ in 0..3 {
                let away: usize = starts.iter().filter(|p| p.chunk != target).map(|p| p.len).sum();
                if away == 0 {
                    break;
                }
                let (chunk, offset, to) = self.place(list, heap_key, host, away)?;
                let mut at = 0;
                for p in starts.iter_mut().filter(|p| p.chunk != target) {
                    {
                        let from: &[u32] = match p.source {
                            Source::Table(table) => &self.built_ref(compute, table).words,
                            Source::Own(start) => &words[start..start + p.len],
                        };
                        // SAFETY: room for `away` words at `to`, of the list's
                        // scratch memory, which nothing else writes; `at` and
                        // the list's length are within it.
                        unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), to.add(at), p.len) };
                    }
                    (p.chunk, p.offset) = (chunk, offset + at as u64 * 4);
                    if let Source::Table(table) = p.source {
                        let built = self.built_mut(compute, table);
                        (built.chunk, built.offset) = (p.chunk, p.offset);
                        crate::tablefill::add(crate::tablefill::N::Copied, 1);
                    }
                    at += p.len;
                }
                if prepare_pipe_opt && chunk == target {
                    break;
                }
                target = chunk;
            }
            all_on_target = starts.len() == 1 || starts.iter().all(|p| p.chunk == target);
        }
        // Diagnostics: the lists' slots that show a destroyed object
        // (`crate::shows`).
        #[cfg(feature = "diagnostics")]
        if crate::shows::stale_any() {
            for p in starts.iter() {
                let list_words: &[u32] = match p.source {
                    Source::Table(table) => &self.built_ref(compute, table).words,
                    Source::Own(start) => &words[start..start + p.len],
                };
                crate::shows::listed(list_words, |slot| host.cpu(slot).ptr, || program_of(self.pipeline, t));
            }
        }
        let view = match self.list_views.get(&(heap_key, target)) {
            Some(&view) if all_on_target => view,
            _ => {
                once!("draw: dropped, a stage's table lists could not be put in one scratch chunk");
                return None;
            }
        };
        if !lone {
            for p in starts.iter() {
                made.push((p.slot, (p.offset * 8) as u32));
            }
        }
        Some(host.gpu_handle(view))
    }

    /// Makes `built` the list of the view table at `table`, descriptor
    /// `first` of `heap`, as `described` lays it out, for a bind by a stage
    /// that reads the entries `reads`, under the counts `now` ([`Built`]).
    /// Where the list does not stand it is built: every entry's slot taken,
    /// the memory of those the stage reads made readable, but for the
    /// entries carried from the list of the fill before ([`Built`]), whose
    /// owed work is then done as a standing list's (and theirs alone: the
    /// build did the work of the entries it found). Where it
    /// stands, a staged slot that may have moved has every entry taken
    /// again, and a count moved leaves owed the work of the entries whose
    /// work lasted until it ([`Lasts`]); then, if any entry is owed, the
    /// work owed by the entries the stage reads is done, and nothing else
    /// is read. None (and the list not made) if the description gives no
    /// layout, an entry needs a single slot and none is free, or there is no
    /// scratch memory.
    #[allow(clippy::too_many_arguments)]
    fn stand(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap: &crate::descriptor::Heap,
        heap_key: usize,
        staged_here: bool,
        (table, first, described): (u64, u32, Described),
        now: Counts,
        reads: Reads<'_>,
        built: &mut Built,
    ) -> Option<()> {
        use crate::tablefill::{self, N};
        let writes = match described {
            Described::Persistent(i) => tablefill::writes(i),
            _ => 0,
        };
        let stands = built.made
            && built.part == self.part
            && built.list == list.id()
            && built.live == self.live.serial()
            && built.heap == heap_key
            && built.writes == writes;
        if stands && built.counts == now && built.owed == 0 {
            built.found.clear();
            tablefill::add(N::Found, 1);
            tablefill::add(N::Skipped, 1);
            return Some(());
        }
        // The entries with a record: those in the heap ([`entries_in`]).
        let in_heap = entries_in(heap, table);
        let title = |k: u32| (k < in_heap).then_some(first + k);
        let handle = |k: u32| table + u64::from(k) * 32;
        if !stands {
            // Built from the list of the fill before at this root slot
            // ([`Built`]), where that list would stand now but for the new
            // fill: it stood when this fill was bound, in the same part of
            // the title's list, host list, live serial and view heap, with
            // no staged slot moved since its words were taken, and the
            // layout is the same one and, read now, names the same entries.
            let layout = match described {
                Described::Transient(layout) => layout,
                _ => 0,
            };
            let from_before = std::mem::take(&mut built.prior)
                && layout != 0
                && built.layout == layout
                && built.part == self.part
                && built.list == list.id()
                && built.live == self.live.serial()
                && built.heap == heap_key
                && built.counts.moved == now.moved;
            built.made = false;
            std::mem::swap(&mut built.entries, &mut built.before);
            std::mem::swap(&mut built.bytes, &mut built.before_bytes);
            built.entries.clear();
            built.bytes.clear();
            let (count, non_cbv_len) = tablefill::entries_split(described, &mut built.entries)?;
            const SHAPE: u32 = tablefill::INDEX | 3 << tablefill::CLASS_SHIFT;
            let from_before = from_before
                && count == built.count
                && built.entries.len() == built.before.len()
                && built.entries.iter().zip(&built.before).all(|(e, old)| (e ^ old) & SHAPE == 0);
            let total_entries = built.entries.len();
            let words_len = count.max(1) as usize;
            let use_r301 = layout != 0
                && total_entries > 0
                && total_entries <= tablefill::TIER_MAX_ENTRIES
                && words_len <= tablefill::TIER_MAX_WORDS
                && tablefill::r301_desc_tier_enabled();

            struct ScratchGuard(Option<tablefill::TierScratch>);
            impl Drop for ScratchGuard {
                fn drop(&mut self) {
                    if let Some(s) = self.0.take() {
                        tablefill::put_tier_scratch(s);
                    }
                }
            }
            let mut run_rebuild = |mut scratch_opt: Option<&mut tablefill::TierScratch>| -> Option<bool> {
            let r421_opt = tablefill::r421_tablefill_opt_enabled();
            let mut r301_ctx = tablefill::TierCtx::default();
            let r421_gctx = tablefill::GlobalTierCtx {
                heap_key,
                moved: now.moved,
                staged_here,
                title_null: host.title_null(),
            };
            let current_live = self.live.serial();
            let mut non_cbv_hash = 0u64;
            let mut full_hash = 0u64;
            let mut r301_handled = false;
            let mut r301_need_owed = false;
            let mut from_before_exact = false;
            let mut from_before_non_cbv_exact = false;
            let mut any_entry_cache_hit = false;
            let etw_desc_opt = tablefill::etw_desc_opt_enabled();
            let lazy_rec = stand_lazy_record_opt_enabled();
            let hoisted_read_ctx = if hoist_read_ctx_opt_enabled() && draw_low01_opt_enabled() {
                Some(self.read_cache_ctx(list, heap_key, now.moved))
            } else {
                None
            };
            let title_null = host.title_null();

            if use_r301 {
                r301_ctx = tablefill::TierCtx {
                    state_ptr: std::ptr::from_ref(self) as usize,
                    part: self.part,
                    list_id: list.id(),
                    live: current_live,
                    heap_key,
                    moved: now.moved,
                    built_epoch: self.built_epoch,
                    staged_here,
                };
                let scratch = scratch_opt.as_deref_mut().unwrap();
                scratch.raw.clear();
                if !lazy_rec {
                    scratch.rec.clear();
                    scratch.rec.reserve(total_entries);
                }
                scratch.entry_hits.clear();
                scratch.new_entries.clear();
                scratch.staged_slots.clear();
                scratch.raw.reserve(total_entries);
                let defer_hash = tablefill_defer_hash_opt_enabled() && from_before;
                let mut h = if defer_hash { 0 } else { tablefill::tier_hash_seed(layout, count, non_cbv_len) };
                from_before_exact = from_before;
                from_before_non_cbv_exact = from_before && non_cbv_len > 0;
                for i in 0..total_entries {
                    if !defer_hash && i == non_cbv_len {
                        non_cbv_hash = h;
                        h = tablefill::tier_hash_continue(h, total_entries);
                    }
                    let e = built.entries[i];
                    let k = e & tablefill::INDEX;
                    let raw_opt = if lazy_rec {
                        title(k).map(|_| crate::descriptor::read_raw_slot(handle(k)))
                    } else {
                        let (raw_opt, rec_opt) = match title(k) {
                            Some(_) => {
                                let (rec, raw) = crate::descriptor::staged_record_with_raw(handle(k));
                                (Some(raw), rec)
                            }
                            None => (None, None),
                        };
                        scratch.rec.push(rec_opt);
                        raw_opt
                    };
                    if from_before_exact && (raw_opt.is_none() || built.records[i] != raw_opt) {
                        from_before_exact = false;
                    }
                    if i < non_cbv_len
                        && from_before_non_cbv_exact
                        && (raw_opt.is_none() || built.records[i] != raw_opt)
                    {
                        from_before_non_cbv_exact = false;
                    }
                    if !defer_hash {
                        let shape = e & SHAPE;
                        h = tablefill::tier_hash_mix(h, shape, raw_opt);
                    }
                    scratch.raw.push(raw_opt);
                }
                let skip_carry_t1_lookup = defer_hash
                    && !from_before_exact
                    && from_before_non_cbv_exact
                    && r421_opt
                    && etw_desc_opt
                    && tablefill_skip_carry_t1_enabled();
                if defer_hash && !from_before_exact && !skip_carry_t1_lookup {
                    let mut dh = tablefill::tier_hash_seed(layout, count, non_cbv_len);
                    for i in 0..total_entries {
                        if i == non_cbv_len {
                            non_cbv_hash = dh;
                            dh = tablefill::tier_hash_continue(dh, total_entries);
                        }
                        let shape = built.entries[i] & SHAPE;
                        dh = tablefill::tier_hash_mix(dh, shape, scratch.raw[i]);
                    }
                    if non_cbv_len == total_entries {
                        non_cbv_hash = dh;
                        full_hash = tablefill::tier_hash_continue(dh, total_entries);
                    } else {
                        full_hash = dh;
                    }
                } else if !defer_hash {
                    if non_cbv_len == total_entries {
                        non_cbv_hash = h;
                        full_hash = tablefill::tier_hash_continue(h, total_entries);
                    } else {
                        full_hash = h;
                    }
                }
                if !from_before_exact {
                    enum LookupOutcome {
                        Tier1,
                        Tier2,
                        GlobalTier2 { need_named_set: bool },
                        Miss { any_entry_hit: bool },
                    }
                    let scratch_ref = scratch_opt.as_deref_mut().unwrap();
                    let raw_slice = scratch_ref.raw.as_slice();
                    let rec_slice = scratch_ref.rec.as_slice();
                    let quick_matches = |idx: usize, word: u32, texture: bool| -> bool {
                        let q = if lazy_rec {
                            raw_slice[idx]
                                .and_then(crate::descriptor::record_from_raw)
                                .as_ref()
                                .and_then(crate::descriptor::stage::quick)
                        } else {
                            rec_slice[idx].as_ref().and_then(crate::descriptor::stage::quick)
                        };
                        q.is_some_and(|q| q.index == word && q.texture == texture)
                    };
                    let entry_hits = &mut scratch_ref.entry_hits;
                    let staged_slots_out = &mut scratch_ref.staged_slots;
                    let can_lookup_tier2 = non_cbv_len > 0 && non_cbv_len < total_entries;
                    let skip_tier2_for_carry = r421_opt && from_before_non_cbv_exact;
                    let outcome = tablefill::with_tier_cache(|cache| {
                        cache.sync_ctx(r301_ctx);
                        if r421_opt {
                            cache.sync_global_ctx(r421_gctx);
                        }
                        if !skip_carry_t1_lookup
                            && let Some(t1) = cache.lookup_tier1_synced(
                            full_hash,
                            layout,
                            count,
                            &built.entries,
                            raw_slice,
                        ) {
                            let emptied =
                                (t1.counts.buffers, t1.counts.textures) != (now.buffers, now.textures);
                            let opened = t1.counts.objects != now.objects;
                            let words_bits_len = t1.words.len().div_ceil(64);
                            built.words.clear();
                            built.words.extend_from_slice(&t1.words);
                            built.at.clear();
                            built.at.extend_from_slice(&t1.at);
                            built.records.clear();
                            built.records.extend_from_slice(&t1.records);
                            built.bytes.clear();
                            built.bytes.extend_from_slice(&t1.bytes);
                            built.bytes_bits.clear();
                            built.bytes_bits.extend_from_slice(&t1.bytes_bits);
                            built.entries.clear();
                            built.owing.clear();
                            built.owing.resize(words_bits_len, 0);
                            built.owed = 0;
                            if !emptied && !opened && !t1.owed_any {
                                built.entries.extend_from_slice(&t1.entries);
                            } else {
                                built.entries.reserve(t1.entries.len());
                                for &old in &t1.entries {
                                    let updated = match Lasts::of(old) {
                                        Lasts::Counts if emptied => old | OWED,
                                        Lasts::Opening if opened => old | OWED,
                                        _ => old,
                                    };
                                    built.entries.push(updated);
                                    if updated & OWED != 0 {
                                        let k = (updated & tablefill::INDEX) as usize;
                                        built.owing[k / 64] |= 1u64 << (k % 64);
                                        built.owed += 1;
                                    }
                                }
                            }
                            built.found.clear();
                            built.chunk = t1.chunk;
                            built.offset = t1.offset;
                            return LookupOutcome::Tier1;
                        }
                        if can_lookup_tier2
                            && !skip_tier2_for_carry
                            && let Some(t2) = cache.lookup_tier2_synced(
                                non_cbv_hash,
                                layout,
                                count,
                                &built.entries[..non_cbv_len],
                                &raw_slice[..non_cbv_len],
                            )
                        {
                            let emptied = (t2.counts.buffers, t2.counts.textures)
                                != (now.buffers, now.textures);
                            let opened = t2.counts.objects != now.objects;
                            let words_len = count.max(1) as usize;
                            let words_bits_len = words_len.div_ceil(64);
                            built.words.clear();
                            built.words.resize(words_len, title_null);
                            built.at.clear();
                            built.at.resize(words_len, 0);
                            built.records.clear();
                            built.records.extend_from_slice(&t2.records);
                            built.records.resize(total_entries, None);
                            built.bytes.clear();
                            built.bytes.extend_from_slice(&t2.bytes);
                            built.bytes_bits.clear();
                            built.bytes_bits.resize(words_bits_len, 0);
                            for &k in &t2.bytes {
                                let idx = k as usize / 64;
                                if let Some(w) = built.bytes_bits.get_mut(idx) {
                                    *w |= 1u64 << (k % 64);
                                }
                            }
                            built.owing.clear();
                            built.owing.resize(words_bits_len, 0);
                            built.owed = 0;
                            for i in 0..non_cbv_len {
                                let old = t2.entries[i];
                                let k = (old & tablefill::INDEX) as usize;
                                if k < words_len {
                                    built.words[k] = t2.non_cbv_words[i];
                                    built.at[k] = i as u16 + 1;
                                }
                                let updated = match Lasts::of(old) {
                                    Lasts::Counts if emptied => old | OWED,
                                    Lasts::Opening if opened => old | OWED,
                                    _ => old,
                                };
                                built.entries[i] = updated;
                                if updated & OWED != 0 {
                                    built.owing[k / 64] |= 1u64 << (k % 64);
                                    built.owed += 1;
                                }
                            }
                            built.found.clear();
                            built.found.resize(words_bits_len, 0);
                            entry_hits.resize(total_entries, None);
                            for i in non_cbv_len..total_entries {
                                if let Some(raw) = raw_slice[i] {
                                    let kind_bits = ((built.entries[i] >> tablefill::CLASS_SHIFT) & 3) as u8;
                                    if etw_desc_opt {
                                        let eh = tablefill::tier_entry_hash(kind_bits, raw);
                                        entry_hits[i] = cache
                                            .lookup_entry_hashed(eh, kind_bits, raw)
                                            .map(tablefill::EntryHit::Local);
                                        if r421_opt && entry_hits[i].is_none() {
                                            entry_hits[i] = cache
                                                .lookup_global_entry_hashed(eh, kind_bits, raw, current_live, |word, texture| {
                                                    quick_matches(i, word, texture)
                                                })
                                                .map(tablefill::EntryHit::Global);
                                        }
                                    } else {
                                        entry_hits[i] = cache
                                            .lookup_entry_synced(kind_bits, raw)
                                            .map(tablefill::EntryHit::Local);
                                        if r421_opt && entry_hits[i].is_none() {
                                            entry_hits[i] = cache
                                                .lookup_global_entry_synced(kind_bits, raw, current_live, |word, texture| {
                                                    quick_matches(i, word, texture)
                                                })
                                                .map(tablefill::EntryHit::Global);
                                        }
                                    }
                                }
                            }
                            return LookupOutcome::Tier2;
                        }
                        if r421_opt
                            && non_cbv_len > 0
                            && !skip_tier2_for_carry
                            && let Some((t2g, t2g_gen)) = cache.lookup_global_tier2_synced_with_gen(
                                non_cbv_hash,
                                layout,
                                count,
                                &built.entries[..non_cbv_len],
                                &raw_slice[..non_cbv_len],
                            )
                        {
                            let need_named_set = t2g.validated_live != current_live;
                            let valid = if need_named_set {
                                t2g.staged_slots.iter().all(|&(idx, word, is_texture)| {
                                    quick_matches(idx as usize, word, is_texture)
                                })
                            } else {
                                true
                            };
                            if !valid {
                                t2g.generation = 0;
                                *t2g_gen = 0;
                            } else {
                                if need_named_set {
                                    t2g.validated_live = current_live;
                                }
                                let words_len = count.max(1) as usize;
                                let words_bits_len = words_len.div_ceil(64);
                                built.words.clear();
                                built.words.resize(words_len, title_null);
                                built.at.clear();
                                built.at.resize(words_len, 0);
                                for i in 0..non_cbv_len {
                                    let e = t2g.entries[i];
                                    let k = (e & tablefill::INDEX) as usize;
                                    if k < words_len {
                                        built.words[k] = t2g.non_cbv_words[i];
                                        built.at[k] = i as u16 + 1;
                                    }
                                }
                                built.records.clear();
                                built.records.extend_from_slice(&t2g.records);
                                built.records.resize(total_entries, None);
                                built.bytes.clear();
                                built.bytes_bits.clear();
                                built.bytes_bits.resize(words_bits_len, 0);
                                built.entries[..non_cbv_len].copy_from_slice(&t2g.entries);
                                staged_slots_out.clear();
                                staged_slots_out.extend_from_slice(&t2g.staged_slots);
                                built.owing.clear();
                                built.owing.resize(words_bits_len, 0);
                                built.owed = 0;
                                built.found.clear();
                                built.found.resize(words_bits_len, 0);
                                if non_cbv_len < total_entries {
                                    entry_hits.resize(total_entries, None);
                                    for i in non_cbv_len..total_entries {
                                        if let Some(raw) = raw_slice[i] {
                                            let kind_bits =
                                                ((built.entries[i] >> tablefill::CLASS_SHIFT) & 3) as u8;
                                            if etw_desc_opt {
                                                let eh = tablefill::tier_entry_hash(kind_bits, raw);
                                                entry_hits[i] = cache
                                                    .lookup_entry_hashed(eh, kind_bits, raw)
                                                    .map(tablefill::EntryHit::Local);
                                                if entry_hits[i].is_none() {
                                                    entry_hits[i] = cache
                                                        .lookup_global_entry_hashed(
                                                            eh,
                                                            kind_bits,
                                                            raw,
                                                            current_live,
                                                            |word, texture| quick_matches(i, word, texture),
                                                        )
                                                        .map(tablefill::EntryHit::Global);
                                                }
                                            } else {
                                                entry_hits[i] = cache
                                                    .lookup_entry_synced(kind_bits, raw)
                                                    .map(tablefill::EntryHit::Local);
                                                if entry_hits[i].is_none() {
                                                    entry_hits[i] = cache
                                                        .lookup_global_entry_synced(
                                                            kind_bits,
                                                            raw,
                                                            current_live,
                                                            |word, texture| quick_matches(i, word, texture),
                                                        )
                                                        .map(tablefill::EntryHit::Global);
                                                }
                                            }
                                        }
                                    }
                                }
                                return LookupOutcome::GlobalTier2 { need_named_set };
                            }
                        }
                        entry_hits.resize(total_entries, None);
                        let mut any_entry_hit = false;
                        let entry_start = if etw_desc_opt && from_before_non_cbv_exact {
                            non_cbv_len
                        } else {
                            0
                        };
                        for i in entry_start..total_entries {
                            let Some(raw) = raw_slice[i] else {
                                continue;
                            };
                            if from_before && built.records[i] == Some(raw) {
                                continue;
                            }
                            let kind_bits = ((built.entries[i] >> tablefill::CLASS_SHIFT) & 3) as u8;
                            if etw_desc_opt {
                                let eh = tablefill::tier_entry_hash(kind_bits, raw);
                                if let Some(hit) = cache.lookup_entry_hashed(eh, kind_bits, raw) {
                                    entry_hits[i] = Some(tablefill::EntryHit::Local(hit));
                                    any_entry_hit = true;
                                } else if r421_opt
                                    && let Some(ghit) = cache.lookup_global_entry_hashed(
                                        eh,
                                        kind_bits,
                                        raw,
                                        current_live,
                                        |word, texture| quick_matches(i, word, texture),
                                    )
                                {
                                    entry_hits[i] = Some(tablefill::EntryHit::Global(ghit));
                                    any_entry_hit = true;
                                }
                            } else if let Some(hit) = cache.lookup_entry_synced(kind_bits, raw) {
                                entry_hits[i] = Some(tablefill::EntryHit::Local(hit));
                                any_entry_hit = true;
                            } else if r421_opt
                                && let Some(ghit) = cache.lookup_global_entry_synced(
                                    kind_bits,
                                    raw,
                                    current_live,
                                    |word, texture| quick_matches(i, word, texture),
                                )
                            {
                                entry_hits[i] = Some(tablefill::EntryHit::Global(ghit));
                                any_entry_hit = true;
                            }
                        }
                        LookupOutcome::Miss { any_entry_hit }
                    });
                    match outcome {
                        LookupOutcome::Tier1 => {
                            (built.part, built.list, built.live, built.heap, built.writes) =
                                (self.part, list.id(), current_live, heap_key, writes);
                            (built.counts, built.count, built.layout, built.made) =
                                (now, count, layout, true);
                            tablefill::add(N::Tier1Hits, 1);
                            tablefill::add(N::BuiltTransient, 1);
                            tablefill::add(N::Entries, built.entries.len() as u64);
                            tablefill::add(N::Bytes, built.bytes.len() as u64);
                            r301_handled = true;
                            r301_need_owed = built.owed > 0;
                        }
                        LookupOutcome::Tier2 | LookupOutcome::GlobalTier2 { .. } => {
                            if let LookupOutcome::GlobalTier2 { need_named_set } = outcome {
                                let staged_slots = &scratch_opt.as_deref().unwrap().staged_slots;
                                for &(idx, word, is_texture) in staged_slots {
                                    let i = idx as usize;
                                    let e = built.entries[i];
                                    let k = e & tablefill::INDEX;
                                    let ku = k as usize;
                                    let ready = crate::descriptor::stage::numbered(word).and_then(|n| {
                                        if need_named_set {
                                            self.seen.named.set(n);
                                        }
                                        self.seen.ready(list, n, entry_kind(e), is_texture)
                                    });
                                    let updated = e & !(OWED | 3 << LASTS_SHIFT)
                                        | if ready.is_none() { OWED } else { 0 }
                                        | (ready.unwrap_or(Lasts::Counts) as u32) << LASTS_SHIFT;
                                    built.entries[i] = updated;
                                    if updated & OWED != 0 {
                                        built.owing[ku / 64] |= 1u64 << (k % 64);
                                        built.owed += 1;
                                    }
                                }
                            }
                            let mut all_cbv_carryable = true;
                            let mut entry_cache_hits = 0u64;
                            let now_t_counts = tablefill::TierCounts {
                                buffers: now.buffers,
                                textures: now.textures,
                                objects: now.objects,
                            };
                            for i in non_cbv_len..total_entries {
                                let e = built.entries[i];
                                let k = e & tablefill::INDEX;
                                let ku = k as usize;
                                let bit = 1u64 << (k % 64);
                                let raw_opt = scratch_opt.as_deref().unwrap().raw[i];
                                if let Some(hit) = scratch_opt.as_deref().unwrap().entry_hits[i] {
                                    let (entry, is_bytes) = match hit {
                                        tablefill::EntryHit::Local(cached) => {
                                            let c_emptied = (cached.counts.buffers, cached.counts.textures)
                                                != (now.buffers, now.textures);
                                            let c_opened = cached.counts.objects != now.objects;
                                            let lasts = Lasts::from_u8(cached.lasts_bits);
                                            let owed = cached.owed
                                                || (lasts == Lasts::Counts && c_emptied)
                                                || (lasts == Lasts::Opening && c_opened);
                                            (
                                                Entry {
                                                    word: cached.word,
                                                    owed,
                                                    lasts,
                                                    own: Own::from_u8(cached.own_bits),
                                                    texture: cached.texture,
                                                },
                                                cached.is_bytes,
                                            )
                                        }
                                        tablefill::EntryHit::Global(g) => {
                                            let ready = crate::descriptor::stage::numbered(g.word).and_then(|n| {
                                                if g.need_named_set {
                                                    self.seen.named.set(n);
                                                }
                                                self.seen.ready(list, n, entry_kind(e), g.texture)
                                            });
                                            (
                                                Entry {
                                                    word: g.word,
                                                    owed: ready.is_none(),
                                                    lasts: ready.unwrap_or(Lasts::Counts),
                                                    own: Own::None,
                                                    texture: g.texture,
                                                },
                                                false,
                                            )
                                        }
                                    };
                                    if is_bytes {
                                        built.bytes.push(k as TableSlot);
                                        built.bytes_bits[ku / 64] |= bit;
                                    }
                                    built.words[ku] = entry.word;
                                    built.at[ku] = i as u16 + 1;
                                    built.records[i] = raw_opt;
                                    let walked_entry = walked(e, &entry);
                                    built.entries[i] = walked_entry;
                                    if built.owing[ku / 64] & bit != 0 {
                                        built.owing[ku / 64] &= !bit;
                                        built.owed -= 1;
                                    }
                                    if walked_entry & OWED != 0 {
                                        built.owing[ku / 64] |= bit;
                                        built.owed += 1;
                                    }
                                    entry_cache_hits += 1;
                                    continue;
                                }
                                built.found[ku / 64] |= bit;
                                let prefetched = if lazy_rec {
                                    raw_opt.and_then(crate::descriptor::record_from_raw)
                                } else {
                                    scratch_opt.as_deref_mut().unwrap().rec[i].take()
                                };
                                let mut is_bytes = false;
                                let entry = match prefetched.as_ref().and_then(|r| bytes_word_of(list, host, r)) {
                                    Some(word) => {
                                        is_bytes = true;
                                        built.bytes.push(k as TableSlot);
                                        built.bytes_bits[ku / 64] |= bit;
                                        Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, texture: false }
                                    }
                                    None => self.list_entry(
                                        list,
                                        title(k),
                                        host,
                                        heap_key,
                                        staged_here,
                                        handle(k),
                                        entry_kind(e),
                                        reads.has(k),
                                        None,
                                        Some(prefetched),
                                        hoisted_read_ctx,
                                    )?,
                                };
                                built.words[ku] = entry.word;
                                built.at[ku] = i as u16 + 1;
                                built.records[i] = raw_opt;
                                let walked_entry = walked(e, &entry);
                                built.entries[i] = walked_entry;
                                if built.owing[ku / 64] & bit != 0 {
                                    built.owing[ku / 64] &= !bit;
                                    built.owed -= 1;
                                }
                                if walked_entry & OWED != 0 {
                                    built.owing[ku / 64] |= bit;
                                    built.owed += 1;
                                }
                                let carryable = match Own::of(walked_entry) {
                                    Own::None | Own::View | Own::Refused => true,
                                    Own::Place => is_bytes || entry.word & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                                };
                                all_cbv_carryable &= carryable;
                                if carryable && let Some(raw) = raw_opt {
                                    let kind_bits = ((e >> tablefill::CLASS_SHIFT) & 3) as u8;
                                    scratch_opt.as_deref_mut().unwrap().new_entries.push((
                                        kind_bits,
                                        raw,
                                        tablefill::CachedEntry {
                                            word: entry.word,
                                            counts: now_t_counts,
                                            own_bits: entry.own as u8,
                                            lasts_bits: entry.lasts as u8,
                                            owed: entry.owed,
                                            texture: entry.texture,
                                            is_bytes,
                                        },
                                    ));
                                }
                            }
                            (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
                            (built.part, built.list, built.live, built.heap, built.writes) =
                                (self.part, list.id(), current_live, heap_key, writes);
                            (built.counts, built.count, built.layout, built.made) =
                                (now, count, layout, true);
                            let new_entries = &scratch_opt.as_deref().unwrap().new_entries;
                            if all_cbv_carryable || !new_entries.is_empty() {
                                Self::stand_promote_tier2_to_tier1(
                                    r301_ctx,
                                    r421_gctx,
                                    r421_opt,
                                    full_hash,
                                    layout,
                                    count,
                                    now,
                                    built,
                                    all_cbv_carryable,
                                    new_entries,
                                );
                            }
                            tablefill::add(N::Tier2Hits, 1);
                            tablefill::add(N::Tier2EntriesSkipped, non_cbv_len as u64);
                            if entry_cache_hits > 0 {
                                tablefill::add(N::Tier25EntryHits, entry_cache_hits);
                            }
                            tablefill::add(N::BuiltTransient, 1);
                            tablefill::add(N::Entries, built.entries.len() as u64);
                            tablefill::add(N::Bytes, built.bytes.len() as u64);
                            r301_handled = true;
                            r301_need_owed = built.owed > 0;
                        }
                        LookupOutcome::Miss { any_entry_hit } => {
                            any_entry_cache_hit = any_entry_hit;
                        }
                    }
                }
            }

            if !r301_handled {
                if !from_before {
                    built.words.clear();
                    built.words.resize(count.max(1) as usize, host.title_null());
                    built.at.clear();
                    built.at.resize(built.words.len(), 0);
                    built.records.clear();
                    built.records.resize(built.entries.len(), None);
                }
                let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
                let opened = built.counts.objects != now.objects;
                let mut changed = !from_before;
                let (mut carried, mut next_bytes) = (0u64, 0);
                let mut all_non_cbv_carryable = true;
                let mut all_non_cbv_global_safe = true;
                let mut all_cbv_carryable = true;
                let mut non_cbv_bytes_len = 0usize;
                let mut entry_cache_hits = 0u64;
                let now_t_counts = tablefill::TierCounts {
                    buffers: now.buffers,
                    textures: now.textures,
                    objects: now.objects,
                };
                built.found.clear();
                let words_bits_len = built.words.len().div_ceil(64);
                let track_found = from_before || any_entry_cache_hit;
                if track_found {
                    built.found.resize(words_bits_len, 0);
                }
                built.bytes_bits.clear();
                built.bytes_bits.resize(words_bits_len, 0);
                built.owing.clear();
                built.owing.resize(words_bits_len, 0);
                built.owed = 0;
                for i in 0..built.entries.len() {
                    let e = built.entries[i];
                    let k = e & tablefill::INDEX;
                    let slot = k as TableSlot;
                    let (record, prefetched_opt) = if let Some(scratch) = scratch_opt.as_deref_mut() {
                        if lazy_rec {
                            (scratch.raw[i], None)
                        } else {
                            (scratch.raw[i], Some(scratch.rec[i].take()))
                        }
                    } else if lazy_rec {
                        (title(k).map(|_| crate::descriptor::read_raw_slot(handle(k))), None)
                    } else {
                        match title(k) {
                            Some(_) => {
                                let (rec, raw) = crate::descriptor::staged_record_with_raw(handle(k));
                                (Some(raw), Some(rec))
                            }
                            None => (None, Some(None)),
                        }
                    };
                    let before = (from_before && record.is_some() && built.records[i] == record).then(|| built.before[i]);
                    let was_bytes = from_before && built.before_bytes.get(next_bytes) == Some(&slot);
                    next_bytes += usize::from(was_bytes);
                    let carries = |old: u32| match Own::of(old) {
                        Own::None => true,
                        Own::Place => was_bytes || built.words[k as usize] & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                        Own::View | Own::Refused => false,
                    };
                    let kept = match before {
                        Some(old) if carries(old) => {
                            #[cfg(feature = "diagnostics")]
                            self.carry_checked(list, title(k), host, heap_key, staged_here, handle(k), old, built.words[k as usize], was_bytes);
                            let updated = match Lasts::of(old) {
                                Lasts::Counts if emptied => old | OWED,
                                Lasts::Opening if opened => old | OWED,
                                _ => old,
                            };
                            built.entries[i] = updated;
                            if updated & OWED != 0 {
                                built.owing[k as usize / 64] |= 1 << (k % 64);
                                built.owed += 1;
                            }
                            if was_bytes {
                                built.bytes.push(slot);
                                built.bytes_bits[k as usize / 64] |= 1 << (k % 64);
                            }
                            if use_r301 && i < non_cbv_len {
                                all_non_cbv_global_safe &= Own::of(updated) == Own::None
                                    && !was_bytes
                                    && crate::descriptor::stage::numbered(built.words[k as usize]).is_some();
                            }
                            if i + 1 == non_cbv_len {
                                non_cbv_bytes_len = built.bytes.len();
                            }
                            carried += 1;
                            continue;
                        }
                        Some(old) if Own::of(old) != Own::Place => Some((Own::of(old), built.words[k as usize])),
                        _ => None,
                    };
                    if any_entry_cache_hit
                        && let Some(hit) = scratch_opt.as_deref().and_then(|s| s.entry_hits.get(i).copied().flatten())
                    {
                        let ku = k as usize;
                        let bit = 1u64 << (k % 64);
                        let (entry, is_bytes, is_global_safe) = match hit {
                            tablefill::EntryHit::Local(cached) => {
                                let c_emptied =
                                    (cached.counts.buffers, cached.counts.textures) != (now.buffers, now.textures);
                                let c_opened = cached.counts.objects != now.objects;
                                let lasts = Lasts::from_u8(cached.lasts_bits);
                                let owed = cached.owed
                                    || (lasts == Lasts::Counts && c_emptied)
                                    || (lasts == Lasts::Opening && c_opened);
                                let own = Own::from_u8(cached.own_bits);
                                let global_safe = own == Own::None
                                    && !cached.is_bytes
                                    && crate::descriptor::stage::numbered(cached.word).is_some();
                                (
                                    Entry {
                                        word: cached.word,
                                        owed,
                                        lasts,
                                        own,
                                        texture: cached.texture,
                                    },
                                    cached.is_bytes,
                                    global_safe,
                                )
                            }
                            tablefill::EntryHit::Global(g) => {
                                let ready = crate::descriptor::stage::numbered(g.word).and_then(|n| {
                                    if g.need_named_set {
                                        self.seen.named.set(n);
                                    }
                                    self.seen.ready(list, n, entry_kind(e), g.texture)
                                });
                                (
                                    Entry {
                                        word: g.word,
                                        owed: ready.is_none(),
                                        lasts: ready.unwrap_or(Lasts::Counts),
                                        own: Own::None,
                                        texture: g.texture,
                                    },
                                    false,
                                    true,
                                )
                            }
                        };
                        if is_bytes {
                            built.bytes.push(slot);
                            built.bytes_bits[ku / 64] |= bit;
                        }
                        changed |= entry.word != built.words[ku];
                        built.words[ku] = entry.word;
                        built.at[ku] = i as u16 + 1;
                        built.records[i] = record;
                        let walked_entry = walked(e, &entry);
                        built.entries[i] = walked_entry;
                        if built.owing[ku / 64] & bit != 0 {
                            built.owing[ku / 64] &= !bit;
                            built.owed -= 1;
                        }
                        if walked_entry & OWED != 0 {
                            built.owing[ku / 64] |= bit;
                            built.owed += 1;
                        }
                        if i < non_cbv_len {
                            all_non_cbv_global_safe &= is_global_safe;
                        }
                        if i + 1 == non_cbv_len {
                            non_cbv_bytes_len = built.bytes.len();
                        }
                        entry_cache_hits += 1;
                        continue;
                    }
                    if track_found {
                        built.found[k as usize / 64] |= 1 << (k % 64);
                    }
                    let mut is_bytes = false;
                    let prefetched = match prefetched_opt {
                        Some(rec) => rec,
                        None => record.and_then(crate::descriptor::record_from_raw),
                    };
                    let entry = match prefetched.as_ref().and_then(|r| bytes_word_of(list, host, r)) {
                        Some(word) => {
                            is_bytes = true;
                            built.bytes.push(slot);
                            built.bytes_bits[k as usize / 64] |= 1 << (k % 64);
                            Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, texture: false }
                        }
                        None => self.list_entry(
                            list,
                            title(k),
                            host,
                            heap_key,
                            staged_here,
                            handle(k),
                            entry_kind(e),
                            reads.has(k),
                            kept,
                            Some(prefetched),
                            hoisted_read_ctx,
                        )?,
                    };
                    changed |= entry.word != built.words[k as usize];
                    built.words[k as usize] = entry.word;
                    built.at[k as usize] = i as u16 + 1;
                    built.records[i] = record;
                    let walked_entry = walked(e, &entry);
                    built.entries[i] = walked_entry;
                    let ku = k as usize;
                    let bit = 1u64 << (k % 64);
                    if built.owing[ku / 64] & bit != 0 {
                        built.owing[ku / 64] &= !bit;
                        built.owed -= 1;
                    }
                    if walked_entry & OWED != 0 {
                        built.owing[ku / 64] |= bit;
                        built.owed += 1;
                    }
                    if use_r301 {
                        let carryable = match Own::of(walked_entry) {
                            Own::None | Own::View | Own::Refused => true,
                            Own::Place => is_bytes || entry.word & larp_shader::emit::CONSTANTS_IN_HEAP != 0,
                        };
                        if i < non_cbv_len {
                            all_non_cbv_carryable &= carryable;
                            all_non_cbv_global_safe &= record.is_none()
                                || (Own::of(walked_entry) == Own::None
                                    && !is_bytes
                                    && crate::descriptor::stage::numbered(entry.word).is_some());
                        } else {
                            all_cbv_carryable &= carryable;
                        }
                        if carryable && let Some(raw) = record {
                            let kind_bits = ((e >> tablefill::CLASS_SHIFT) & 3) as u8;
                            scratch_opt.as_deref_mut().unwrap().new_entries.push((
                                kind_bits,
                                raw,
                                tablefill::CachedEntry {
                                    word: entry.word,
                                    counts: now_t_counts,
                                    own_bits: entry.own as u8,
                                    lasts_bits: entry.lasts as u8,
                                    owed: entry.owed,
                                    texture: entry.texture,
                                    is_bytes,
                                },
                            ));
                        }
                        if i + 1 == non_cbv_len {
                            non_cbv_bytes_len = built.bytes.len();
                        }
                    }
                }
                if changed {
                    (built.chunk, built.offset) = self.put(list, heap_key, host, &built.words)?;
                }
                (built.part, built.list, built.live, built.heap, built.writes) =
                    (self.part, list.id(), self.live.serial(), heap_key, writes);
                (built.counts, built.count, built.layout, built.made) = (now, count, layout, true);
                if entry_cache_hits > 0 {
                    tablefill::add(N::Tier25EntryHits, entry_cache_hits);
                }
                if use_r301 && !from_before_exact {
                    let scratch_ref = scratch_opt.as_deref_mut().unwrap();
                    Self::stand_insert_tier_cache(
                        r301_ctx,
                        r421_gctx,
                        r421_opt,
                        etw_desc_opt,
                        etw_desc_opt && from_before_non_cbv_exact,
                        full_hash,
                        non_cbv_hash,
                        layout,
                        count,
                        now,
                        title_null,
                        non_cbv_len,
                        total_entries,
                        non_cbv_bytes_len,
                        all_non_cbv_carryable,
                        all_non_cbv_global_safe,
                        all_cbv_carryable,
                        built,
                        &scratch_ref.new_entries,
                        &mut scratch_ref.staged_slots,
                    );
                }
                tablefill::add(if matches!(described, Described::Persistent(_)) { N::BuiltPersistent } else { N::BuiltTransient }, 1);
                tablefill::add(N::Entries, built.entries.len() as u64);
                tablefill::add(N::Bytes, built.bytes.len() as u64);
                if from_before {
                    tablefill::add(N::Carries, 1);
                    tablefill::add(N::Carried, carried);
                    tablefill::add(N::CarriesInPlace, u64::from(!changed));
                } else if !any_entry_cache_hit || built.owed == 0 {
                    return Some(true);
                }
            } else if !r301_need_owed {
                return Some(true);
            }
            Some(false)
            };
            let early = if use_r301 && stand_scratch_borrow_opt_enabled() {
                tablefill::with_tier_scratch(|s| run_rebuild(Some(s)))?
            } else if use_r301 {
                let mut guard = ScratchGuard(Some(tablefill::take_tier_scratch()));
                run_rebuild(guard.0.as_mut())?
            } else {
                run_rebuild(None)?
            };
            if early {
                return Some(());
            }
            // (The work owed by the carried entries this stage reads: below,
            // as a standing list's; not that of the entries found anew,
            // whose work this build did.)
        }
        if built.counts.moved != now.moved {
            // Taken again by the function that built it: a word that changed
            // (a staged view's slot moved) is written with the rest anew, as
            // the draws recorded before read the list where it lies.
            tablefill::add(N::Retaken, 1);
            let mut changed = false;
            for e in &mut built.entries {
                let k = *e & tablefill::INDEX;
                // (Bytes named by their place lie there for the run.)
                if built.bytes.contains(&(k as TableSlot)) {
                    continue;
                }
                let word = &mut built.words[k as usize];
                let kept = match Own::of(*e) {
                    Own::None => None,
                    own => Some((own, *word)),
                };
                let entry =
                    self.list_entry(list, title(k), host, heap_key, staged_here, handle(k), entry_kind(*e), reads.has(k), kept, None, None);
                let Some(entry) = entry else {
                    built.made = false;
                    return None;
                };
                changed |= entry.word != *word;
                *word = entry.word;
                *e = walked(*e, &entry);
            }
            built.owe();
            if changed {
                let Some(place) = self.put(list, heap_key, host, &built.words) else {
                    built.made = false;
                    return None;
                };
                (built.chunk, built.offset) = place;
            }
            built.counts = now;
            return Some(());
        }
        if built.counts != now {
            // What lasted until a count that moved is owed again: bits
            // emptied, a write lock on a buffer object opened.
            let emptied = (built.counts.buffers, built.counts.textures) != (now.buffers, now.textures);
            let opened = built.counts.objects != now.objects;
            if emptied {
                tablefill::add(N::Emptied, 1);
            }
            if opened {
                tablefill::add(N::Opened, 1);
            }
            for e in &mut built.entries {
                match Lasts::of(*e) {
                    Lasts::Counts if emptied => *e |= OWED,
                    Lasts::Opening if opened => *e |= OWED,
                    _ => {}
                }
            }
            built.owe();
            built.counts = now;
        }
        // Nothing owed by any entry: nothing to read.
        if built.owed == 0 {
            built.found.clear();
            if stands {
                tablefill::add(N::Found, 1);
                tablefill::add(N::Skipped, 1);
            }
            return Some(());
        }
        // The work owed by the entries this stage reads: those it names,
        // then those the bind selects beside them.
        let mut worked = 0;
        let mut work = |state: &mut Self, built: &mut Built, k: u32| {
            let i = usize::from(built.at[k as usize]) - 1;
            let e = built.entries[i];
            worked += 1;
            if let Some(lasts) =
                state.read_entry(list, heap_key, now.moved, title(k), built.words[k as usize], handle(k), entry_kind(e))
            {
                built.entries[i] = e & !(OWED | 3 << LASTS_SHIFT) | (lasts as u32) << LASTS_SHIFT;
                built.owed -= 1;
                built.owing[k as usize / 64] &= !(1 << (k % 64));
            }
        };
        for at in 0..built.owing.len().min(reads.bits.len()) {
            let mut both = built.owing[at] & reads.bits[at] & !built.found.get(at).copied().unwrap_or(0);
            while both != 0 {
                work(self, built, at as u32 * 64 + both.trailing_zeros());
                both &= both - 1;
            }
        }
        for &k in reads.picks {
            if !reads.names(k) && built.owes(k) && !built.found.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0) {
                work(self, built, k);
            }
        }
        built.found.clear();
        if !stands {
            // (A list just built: not a bind of a standing list.)
        } else if worked == 0 {
            tablefill::add(N::Found, 1);
        } else {
            tablefill::add(N::Worked, 1);
            tablefill::add(N::WorkedEntries, worked);
        }
        Some(())
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn stand_promote_tier2_to_tier1(
        r301_ctx: crate::tablefill::TierCtx,
        r421_gctx: crate::tablefill::GlobalTierCtx,
        r421_opt: bool,
        full_hash: u64,
        layout: u64,
        count: u32,
        now: Counts,
        built: &Built,
        promote_tier1: bool,
        new_entries: &[(u8, [u64; 4], crate::tablefill::CachedEntry)],
    ) {
        let t_counts = crate::tablefill::TierCounts {
            buffers: now.buffers,
            textures: now.textures,
            objects: now.objects,
        };
        crate::tablefill::with_tier_cache(|cache| {
            cache.sync_ctx(r301_ctx);
            if r421_opt {
                cache.sync_global_ctx(r421_gctx);
            }
            if promote_tier1 {
                cache.insert_tier1_synced(
                    full_hash,
                    layout,
                    count,
                    t_counts,
                    &built.entries,
                    &built.words,
                    &built.at,
                    &built.records,
                    &built.bytes,
                    &built.bytes_bits,
                    built.chunk,
                    built.offset,
                    false,
                    built.owed > 0,
                );
            }
            let etw_opt = crate::tablefill::etw_desc_opt_enabled();
            if etw_opt && crate::tablefill::tier_entry_batch_opt_enabled() {
                cache.insert_entries_batch(new_entries, r421_opt, Own::None as u8, r301_ctx.live);
            } else {
                for &(kind_bits, raw, entry) in new_entries {
                    if etw_opt {
                        let eh = crate::tablefill::tier_entry_hash(kind_bits, raw);
                        cache.insert_entry_hashed(eh, kind_bits, raw, entry);
                        if r421_opt
                            && entry.own_bits == Own::None as u8
                            && !entry.is_bytes
                            && crate::descriptor::stage::numbered(entry.word).is_some()
                        {
                            cache.insert_global_entry_hashed(eh, kind_bits, raw, entry.word, entry.texture, r301_ctx.live);
                        }
                    } else {
                        cache.insert_entry_synced(kind_bits, raw, entry);
                        if r421_opt
                            && entry.own_bits == Own::None as u8
                            && !entry.is_bytes
                            && crate::descriptor::stage::numbered(entry.word).is_some()
                        {
                            cache.insert_global_entry_synced(kind_bits, raw, entry.word, entry.texture, r301_ctx.live);
                        }
                    }
                }
            }
        });
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn stand_insert_tier_cache(
        r301_ctx: crate::tablefill::TierCtx,
        r421_gctx: crate::tablefill::GlobalTierCtx,
        r421_opt: bool,
        etw_desc_opt: bool,
        skip_tier2_insert: bool,
        full_hash: u64,
        non_cbv_hash: u64,
        layout: u64,
        count: u32,
        now: Counts,
        title_null: u32,
        non_cbv_len: usize,
        total_entries: usize,
        non_cbv_bytes_len: usize,
        all_non_cbv_carryable: bool,
        all_non_cbv_global_safe: bool,
        all_cbv_carryable: bool,
        built: &Built,
        new_entries: &[(u8, [u64; 4], crate::tablefill::CachedEntry)],
        staged_slots: &mut Vec<(u16, u32, bool)>,
    ) {
        use crate::tablefill::{self, N};
        let t_counts = tablefill::TierCounts {
            buffers: now.buffers,
            textures: now.textures,
            objects: now.objects,
        };
        let can_tier1 = all_non_cbv_carryable
            && all_cbv_carryable
            && !(skip_tier2_insert && tablefill_skip_carry_t1_enabled());
        let unique_non_cbv_slots = !skip_tier2_insert
            && non_cbv_len > 0
            && (0..non_cbv_len).all(|i| {
                let k = (built.entries[i] & tablefill::INDEX) as usize;
                built.at.get(k).copied() == Some(i as u16 + 1)
            });
        let can_tier2 = non_cbv_len < total_entries && all_non_cbv_carryable && unique_non_cbv_slots;
        let can_global_tier2 = r421_opt && all_non_cbv_global_safe && unique_non_cbv_slots;
        if can_tier1 || can_tier2 || can_global_tier2 || !new_entries.is_empty() {
            if can_global_tier2 {
                staged_slots.clear();
                for i in 0..non_cbv_len {
                    if built.records[i].is_some() {
                        let e = built.entries[i];
                        let k = (e & tablefill::INDEX) as usize;
                        staged_slots.push((i as u16, built.words[k], e & ENTRY_TEXTURE != 0));
                    }
                }
            }
            tablefill::with_tier_cache(|cache| {
                cache.sync_ctx(r301_ctx);
                if r421_opt {
                    cache.sync_global_ctx(r421_gctx);
                }
                if can_tier1 {
                    cache.insert_tier1_synced(
                        full_hash,
                        layout,
                        count,
                        t_counts,
                        &built.entries,
                        &built.words,
                        &built.at,
                        &built.records,
                        &built.bytes,
                        &built.bytes_bits,
                        built.chunk,
                        built.offset,
                        false,
                        built.owed > 0,
                    );
                }
                if can_tier2 {
                    cache.insert_tier2_synced(
                        non_cbv_hash,
                        layout,
                        count,
                        t_counts,
                        title_null,
                        &built.entries[..non_cbv_len],
                        &built.words,
                        &built.records[..non_cbv_len],
                        &built.bytes[..non_cbv_bytes_len],
                    );
                }
                if can_global_tier2 {
                    cache.insert_global_tier2_synced(
                        non_cbv_hash,
                        layout,
                        count,
                        r301_ctx.live,
                        title_null,
                        &built.entries[..non_cbv_len],
                        &built.words,
                        &built.records[..non_cbv_len],
                        staged_slots,
                    );
                }
                if etw_desc_opt && tablefill::tier_entry_batch_opt_enabled() {
                    cache.insert_entries_batch(new_entries, r421_opt, Own::None as u8, r301_ctx.live);
                } else {
                    for &(kind_bits, raw, entry) in new_entries {
                        if etw_desc_opt {
                            let eh = tablefill::tier_entry_hash(kind_bits, raw);
                            cache.insert_entry_hashed(eh, kind_bits, raw, entry);
                            if r421_opt
                                && entry.own_bits == Own::None as u8
                                && !entry.is_bytes
                                && crate::descriptor::stage::numbered(entry.word).is_some()
                            {
                                cache.insert_global_entry_hashed(
                                    eh,
                                    kind_bits,
                                    raw,
                                    entry.word,
                                    entry.texture,
                                    r301_ctx.live,
                                );
                            }
                        } else {
                            cache.insert_entry_synced(kind_bits, raw, entry);
                            if r421_opt
                                && entry.own_bits == Own::None as u8
                                && !entry.is_bytes
                                && crate::descriptor::stage::numbered(entry.word).is_some()
                            {
                                cache.insert_global_entry_synced(
                                    kind_bits,
                                    raw,
                                    entry.word,
                                    entry.texture,
                                    r301_ctx.live,
                                );
                            }
                        }
                    }
                }
            });
        }
        tablefill::add(N::Tier3Builds, 1);
    }

    /// Diagnostics builds: the word a build finds
    /// for the record at `handle`, against `word`, which the list carries
    /// for it from the list before as entry `old`. Found as a build finds it
    /// for a stage that does not read the entry (a view not staged yet is
    /// made, nothing is made readable). The first differences are said.
    #[cfg(feature = "diagnostics")]
    #[allow(clippy::too_many_arguments)]
    fn carry_checked(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        old: u32,
        word: u32,
        was_bytes: bool,
    ) {
        use crate::tablefill::{self, N};
        let found = if was_bytes {
            bytes_word(list, host, handle)
        } else {
            self.list_entry(list, title, host, heap_key, staged_here, handle, entry_kind(old), false, None, None, None)
                .filter(|e| e.own == Own::of(old))
                .map(|e| e.word)
        };
        tablefill::add(N::CarryCompared, 1);
        if found == Some(word) {
            return;
        }
        // A slot of a set of views of per-frame memory that ended (a new
        // frame began, or the set was full): a build makes the view again
        // in the thread's new set, and the list's word shows the same view
        // until the list ends (`stage::moved`), as a standing list's does.
        let record = crate::descriptor::staged_record(handle);
        if !was_bytes && Own::of(old) == Own::None && crate::descriptor::stage::of_ended_set(word) {
            tablefill::add(N::CarrySetEnded, 1);
            return;
        }
        tablefill::add(N::CarryDifferent, 1);
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::warn!(
                handle = format_args!("{handle:#x}"),
                word = format_args!("{word:#x}"),
                found = ?found.map(|w| format!("{w:#x}")),
                was_bytes,
                own = Own::of(old) as u32,
                record = ?record.map(|r| format!("i {:#x} generation {:#x} carried {:x?}", r.i, r.generation, r.carried)),
                quick = ?record.as_ref().and_then(crate::descriptor::stage::quick).map(|q| format!("{:#x} carried {}", q.index, q.carried)),
                "table lists: a list carries for a record another word than a build finds (the first 8 are said)"
            );
        }
    }

    /// The memory of a list's entry made readable for a stage that reads
    /// it, at a bind after the one that took its slot: `word` is the list's
    /// word for the record at `handle`, an entry its layout names as `kind`,
    /// and stands ([`Built`]). Whether nothing is owed at its next read, and
    /// for how long: the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer. The view is the one
    /// the record names, found with nothing taken or made: a staged view at
    /// the slot the record gives with one load (`stage::quick`), else the
    /// record's own view. `title`: as for [`State::list_entry`].
    #[allow(clippy::too_many_arguments)]
    fn read_entry(
        &mut self,
        list: &HostList,
        heap_key: usize,
        moved: u64,
        title: Option<u32>,
        word: u32,
        handle: u64,
        kind: ResourceType,
    ) -> Option<Lasts> {
        use crate::descriptor::stage;
        if title.is_none() {
            return Some(Lasts::List);
        }
        let cache_key = {
            let ctx = self.read_cache_ctx(list, heap_key, moved);
            let key = read_cache_key(word, kind);
            if let Some(lasts) = self.read_cache.lookup(ctx, key) {
                count_view(Sight::Repeat);
                return Some(lasts);
            }
            Some(key)
        };
        let result = 'resolve: {
            if let Some(r) = crate::descriptor::staged_record(handle)
                && let Some(q) = stage::quick(&r)
                && q.index == word
                && let Some(n) = stage::numbered(word)
            {
                if self.seen.named.test(n)
                    && let Some(lasts) = self.seen.ready(list, n, kind, q.texture)
                {
                    #[cfg(feature = "diagnostics")]
                    self.repeat_checked(list, &r, !q.texture);
                    count_view(Sight::Repeat);
                    break 'resolve Some(lasts);
                }
                if let Some(taken) = stage::find(&r, &self.live)
                    && taken.index() == word
                {
                    break 'resolve match readable(list, kind, taken.view(), Some(&taken)) {
                        Some(steady) if self.seen.named.test(n) => {
                            self.seen.made_ready(list, n, steady);
                            Some(steady.lasts())
                        }
                        _ => None,
                    };
                }
            }
            match crate::descriptor::view(handle) {
                Some(View::Constant(..)) | None => Some(Lasts::List),
                Some(view) => readable(list, kind, &view, None).map(Steady::lasts),
            }
        };
        if let (Some(key), Some(lasts)) = (cache_key, result) {
            let ctx = self.read_cache_ctx(list, heap_key, moved);
            self.read_cache.insert(ctx, key, lasts);
        }
        result
    }

    #[inline]
    fn read_cache_ctx(&self, list: &HostList, heap_key: usize, moved: u64) -> ReadCacheCtx {
        ReadCacheCtx {
            list_id: list.id(),
            part: self.part,
            live: self.live.serial(),
            heap_key,
            moved,
            refresh: list.refresh_key().1,
            textures: list.texture_writes(),
            objects_emptied: self.seen.objects_emptied,
        }
    }

    /// The list at `at` (a root slot's of graphics or of compute, or a
    /// persistent table's), made empty where there is none yet.
    fn built_mut(&mut self, compute: bool, at: At) -> &mut Box<Built> {
        match at {
            At::Slot(slot) => &mut self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => {
                let pool = &mut self.built_pool;
                self.persistent.entry(i).or_insert_with(|| pool.pop().unwrap_or_default())
            }
        }
    }

    /// The list at `at`, which [`State::built_mut`] has made.
    fn built_ref(&self, compute: bool, at: At) -> &Built {
        match at {
            At::Slot(slot) => &self.table_slots[usize::from(compute)][usize::from(slot)].built,
            At::Persistent(i) => &self.persistent[&i],
        }
    }

    /// Room for `n` words of lists in `list`'s scratch memory: the chunk
    /// they lie in (its buffer, as a number), their byte offset there and
    /// their CPU address. The chunk's raw view, what a stage reads its
    /// lists through (`t<SLOT_TABLES>`), is made at a single slot of the
    /// list's own when a list first lies in the chunk. None without scratch
    /// memory or a free slot.
    fn place(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        n: usize,
    ) -> Option<(usize, u64, *mut u32)> {
        // (The chunk's buffer is lent for this call, not counted: the list
        // holds the chunk until its reset, `HostList::scratch_view`.)
        let Some((buffer, offset, _, to)) = list.scratch_view(n as u64 * 4) else {
            once!("draw: dropped, no scratch memory for a stage's table lists");
            return None;
        };
        let chunk = buffer.as_raw() as usize;
        if !self.list_views.contains_key(&(heap_key, chunk)) {
            let view = self.single(heap_key, host)?;
            // SAFETY: a live buffer.
            let width = unsafe { buffer.GetDesc() }.Width;
            host.raw_at(view, &buffer, 0, width);
            self.list_views.insert((heap_key, chunk), view);
        }
        Some((chunk, offset, to.cast()))
    }

    /// `words` written into `list`'s scratch memory ([`State::place`]):
    /// their chunk and byte offset.
    fn put(
        &mut self,
        list: &HostList,
        heap_key: usize,
        host: &crate::descriptor::host::HostHeap,
        words: &[u32],
    ) -> Option<(usize, u64)> {
        let (chunk, offset, to) = self.place(list, heap_key, host, words.len())?;
        // SAFETY: room for these words of the list's scratch memory, which
        // nothing else writes.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some((chunk, offset))
    }

    /// The word a table's list holds for the record at `handle`, an entry
    /// its layout names as `kind`: the host view slot of its staged view; a
    /// single slot of the list's own for a view not staged here; the null
    /// slot for no view. For a constant view, where its constants lie: their
    /// offset in the heap view, or a single slot of the list's own made a
    /// raw view of them ([`table_constants`]). `read`: the binding stage
    /// reads the entry, and the view's memory is made readable for `kind`.
    /// The entry says whether that work is owed at its next read by a
    /// stage: unless the list's bits say its staged slot is ready
    /// ([`Seen`]), or `readable` gave a steady answer for a view at a slot
    /// of the list's own; and how long the work done stands ([`Lasts`]). A
    /// constant view's place owes nothing while the list stands: its bytes
    /// were asked for when it was made. None if a single slot is needed and
    /// none is free. `title`: the index of the record's descriptor in its
    /// heap, none past the heap's end (the caller's [`entries_in`]).
    ///
    /// `kept`: at a walk again of a list, the entry's word as built when it
    /// is the list's own ([`Own`]): taken again where the record still asks
    /// for that kind of word, with its view's memory made readable again and
    /// nothing made.
    ///
    /// A staged slot the list named already whose view the list made
    /// readable with nothing left to do ([`Seen`]) is named with no more
    /// work: its record's slot is found with one load
    /// (`crate::descriptor::stage::quick`). Otherwise the view is taken
    /// (found, or made now; nothing is held for it, [`State::live`]) and
    /// made readable.
    #[allow(clippy::too_many_arguments)]
    fn list_entry(
        &mut self,
        list: &HostList,
        title: Option<u32>,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        staged_here: bool,
        handle: u64,
        kind: ResourceType,
        read: bool,
        kept: Option<(Own, u32)>,
        prefetched: Option<Option<crate::descriptor::Record>>,
        hoisted_read_ctx: Option<ReadCacheCtx>,
    ) -> Option<Entry> {
        use crate::descriptor::stage::{self, Found, Got};
        #[cfg(feature = "diagnostics")]
        use crate::descriptor::host::drawstat;
        let count = |_what: usize| {
            #[cfg(feature = "diagnostics")]
            drawstat::add(_what, 1);
        };
        #[cfg(feature = "diagnostics")]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind) =
            (drawstat::LIST_STAGED, drawstat::LIST_CONSTANT, drawstat::LIST_SINGLE, drawstat::LIST_NULL, drawstat::LIST_ELSEWHERE);
        #[cfg(feature = "diagnostics")]
        let constant_made_kind = drawstat::CONSTANTS_MADE;
        #[cfg(not(feature = "diagnostics"))]
        let (staged_kind, constant_kind, single_kind, null_kind, elsewhere_kind, constant_made_kind) = (0, 0, 0, 0, 0, 0);
        // The word kept for the entry, if it was of this kind.
        let kept_as = |own: Own| kept.and_then(|(was, word)| (was == own).then_some(word));
        // Diagnostics: an entry the layout names as constants whose record
        // is another view's (the stage reads that view's slot as a raw view
        // of constants).
        let as_constants = || {
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::CONSTANTS_OTHER_RECORD, u64::from(kind == ResourceType::Cbv));
        };
        if title.is_none() {
            count(null_kind);
            return Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, texture: false });
        }
        let record = match prefetched {
            Some(r) => r,
            None => crate::descriptor::staged_record(handle),
        };
        let p59_opt = crate::etw_p59_opt_enabled();
        let mut quick_not_ready: Option<(u32, bool)> = None;
        let staged_got = if staged_here && let Some(r) = &record {
            if p59_opt {
                match stage::quick_or_take(r, &self.live, |q| {
                    let n = stage::numbered(q.index)?;
                    if !self.seen.named.test(n) {
                        return None;
                    }
                    let ready = self.seen.ready(list, n, kind, q.texture);
                    if ready.is_some() || !read {
                        Some((q, ready))
                    } else {
                        quick_not_ready = Some((q.index, q.texture));
                        None
                    }
                }) {
                    stage::QuickOrGot::Quick((q, ready)) => {
                        #[cfg(feature = "diagnostics")]
                        self.repeat_checked(list, r, read && !q.texture);
                        count_view(if q.carried { Sight::Carried } else { Sight::Table });
                        count_view(Sight::Repeat);
                        count(staged_kind);
                        as_constants();
                        let lasts = ready.unwrap_or(Lasts::Counts);
                        if read && ready.is_some() && draw_low01_opt_enabled() {
                            let ctx = hoisted_read_ctx.unwrap_or_else(|| self.read_cache_ctx(list, heap_key, stage::moved()));
                            self.read_cache.insert(ctx, read_cache_key(q.index, kind), lasts);
                        }
                        return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None, texture: q.texture });
                    }
                    stage::QuickOrGot::Got(got) => Some(got),
                }
            } else {
                // Named by the list already, with nothing left to make readable (or
                // nothing to make readable now: the stage does not read it).
                if let Some(q) = stage::quick(r)
                    && let Some(n) = stage::numbered(q.index)
                    && self.seen.named.test(n)
                {
                    let ready = self.seen.ready(list, n, kind, q.texture);
                    if ready.is_some() || !read {
                        #[cfg(feature = "diagnostics")]
                        self.repeat_checked(list, r, read && !q.texture);
                        count_view(if q.carried { Sight::Carried } else { Sight::Table });
                        count_view(Sight::Repeat);
                        count(staged_kind);
                        as_constants();
                        let lasts = ready.unwrap_or(Lasts::Counts);
                        if read && ready.is_some() && draw_low01_opt_enabled() {
                            let ctx = hoisted_read_ctx.unwrap_or_else(|| self.read_cache_ctx(list, heap_key, stage::moved()));
                            self.read_cache.insert(ctx, read_cache_key(q.index, kind), lasts);
                        }
                        return Some(Entry { word: q.index, owed: ready.is_none(), lasts, own: Own::None, texture: q.texture });
                    }
                }
                Some(stage::take(r, &self.live))
            }
        } else {
            None
        };
        // What follows a view's slot: its memory made readable if the stage
        // reads the entry.
        let after = |view: &View, staged: Option<&stage::Taken>| {
            if read { readable(list, kind, view, staged) } else { None }
        };
        // A buffer view the stage reads left null: counted by why for the
        // stage's program (`crate::nullviews`).
        #[cfg(feature = "diagnostics")]
        crate::nullviews::clear();
        let null_read = |_view: &View| {
            #[cfg(feature = "diagnostics")]
            if read {
                crate::nullviews::note(crate::nullviews::buffer_why(crate::nullviews::last()), 0, 0, _view);
            }
        };
        let view = match staged_got {
            Some(got) => match got {
                Got::Staged(taken) => {
                    // What its making noted (a structured view read raw).
                    #[cfg(feature = "diagnostics")]
                    let why = taken.why();
                    #[cfg(not(feature = "diagnostics"))]
                    let why = 0;
                    #[cfg(feature = "diagnostics")]
                    if read {
                        crate::nullviews::note(crate::nullviews::buffer_why(why), 0, 0, taken.view());
                    }
                    let index = taken.index();
                    let n = stage::numbered(index);
                    count_view(match (taken.made, taken.found) {
                        (true, _) => Sight::Made,
                        (false, Found::Table) => Sight::Table,
                        (false, Found::Carried) => Sight::Carried,
                        (false, Found::Fallback) => Sight::Fallback,
                    });
                    let was_named = match n {
                        Some(n) if self.seen.named.test(n) => {
                            count_view(Sight::Repeat);
                            true
                        }
                        _ => {
                            count_view(Sight::First);
                            if let Some(n) = n {
                                self.seen.named.set(n);
                            }
                            false
                        }
                    };
                    let texture = crate::descriptor::host::is_texture_view(taken.view());
                    // (A view whose making noted something is made
                    // readable at every use: the note is counted so.)
                    let skip_ready = p59_opt && (!was_named || quick_not_ready == Some((index, texture)));
                    let initial = if skip_ready {
                        None
                    } else {
                        n.and_then(|n| self.seen.ready(list, n, kind, texture))
                    };
                    let ready = if initial.is_some() {
                        initial
                    } else if let Some(steady) = after(taken.view(), Some(&taken))
                        && let Some(n) = n
                        && why == 0
                    {
                        self.seen.made_ready(list, n, steady);
                        self.seen.ready(list, n, kind, texture)
                    } else {
                        None
                    };
                    count(staged_kind);
                    as_constants();
                    let lasts = ready.unwrap_or(Lasts::Counts);
                    if read && ready.is_some() && draw_low01_opt_enabled() {
                        let ctx = if !taken.made && initial.is_some() {
                            hoisted_read_ctx.unwrap_or_else(|| self.read_cache_ctx(list, heap_key, stage::moved()))
                        } else {
                            self.read_cache_ctx(list, heap_key, stage::moved())
                        };
                        self.read_cache.insert(ctx, read_cache_key(index, kind), lasts);
                    }
                    return Some(Entry { word: index, owed: ready.is_none(), lasts, own: Own::None, texture });
                }
                Got::Direct(view) | Got::Other(view) => Some(view),
                Got::Refused(view) => {
                    null_read(&view);
                    let index = match kept_as(Own::Refused) {
                        Some(index) => index,
                        None => {
                            let index = self.single(heap_key, host)?;
                            host.make_null_for(index, &view);
                            index
                        }
                    };
                    let steady = after(&view, None);
                    count(single_kind);
                    as_constants();
                    return Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::Refused, texture: false });
                }
                Got::Gone => None,
            },
            _ => {
                let view = crate::descriptor::view(handle);
                if record.is_some() && view.as_ref().is_some_and(|v| !matches!(v, View::Constant(..))) {
                    count(elsewhere_kind);
                }
                view
            }
        };
        let constants = |word: u32| Some(Entry { word, owed: false, lasts: Lasts::List, own: Own::Place, texture: false });
        // A constant view's place, kept: its bytes were asked for when it was
        // made.
        if matches!(view, Some(View::Constant(..)))
            && let Some(word) = kept_as(Own::Place)
        {
            count(constant_kind);
            return constants(word);
        }
        match view {
            // The null constant view (no address, or no bytes): the
            // console's view of no bytes reads zeros, so does the raw view
            // the shader reads it through. (A raw view of its scratch would
            // hold no fewer than four bytes, which no fill writes.)
            Some(View::Constant(address, size)) if address == 0 || size == 0 => {
                let index = self.null_constants(heap_key, host)?;
                count(constant_kind);
                #[cfg(feature = "diagnostics")]
                drawstat::add(drawstat::CONSTANTS_NULL, 1);
                constants(index)
            }
            // A constant view: where its constants lie, for the shader's
            // raw loads (`larp_shader::emit::SLOT_TABLES`).
            Some(View::Constant(address, size)) => match table_constants(list, host, &mut self.memo, address, size) {
                Some(Constants::InHeap(units)) => {
                    count(constant_kind);
                    // Diagnostics: the bytes kept for the compare once the
                    // list has run (`crate::constcheck`); and an entry the
                    // layout names as another kind of view, which reads the
                    // null slot for this dword.
                    #[cfg(feature = "diagnostics")]
                    {
                        list.heap_constants(address, size, self.pipeline);
                        drawstat::add(drawstat::CONSTANTS_OTHER_KIND, u64::from(kind != ResourceType::Cbv));
                    }
                    constants(larp_shader::emit::CONSTANTS_IN_HEAP | units)
                }
                Some(Constants::At(buffer, offset)) => {
                    let index = self.single(heap_key, host)?;
                    // (With the room a constant buffer view of them had:
                    // each source holds them on 256 bytes.)
                    host.raw_at(index, &buffer, offset, u64::from(size).next_multiple_of(256));
                    count(constant_kind);
                    count(constant_made_kind);
                    constants(index)
                }
                None => {
                    count(null_kind);
                    Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, texture: false })
                }
            },
            Some(view) => {
                let index = match kept_as(Own::View) {
                    Some(index) => index,
                    None => {
                        let index = self.single(heap_key, host)?;
                        if let Some(resource) = host.make_held(index, &view) {
                            self.held.push(HeldResource(resource));
                        }
                        index
                    }
                };
                null_read(&view);
                let steady = after(&view, None);
                count(single_kind);
                as_constants();
                Some(Entry { word: index, owed: steady.is_none(), lasts: lasts_of(steady), own: Own::View, texture: false })
            }
            None => {
                once!("table entry: one its layout names holds no view, it is given the null slot");
                count(null_kind);
                Some(Entry { word: host.title_null(), owed: false, lasts: Lasts::List, own: Own::None, texture: false })
            }
        }
    }

    /// A list's entry for the view whose record is at `handle`, made in a
    /// single slot of the stage's own list, for a stage whose program takes
    /// as a slot alone an entry named by its bytes' place ([`bytes_word`],
    /// `slot_views`); the view's
    /// memory made readable as `kind`, the layout's class of the entry. The
    /// null slot where the record names no view; None if no single slot is
    /// free.
    fn view_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        handle: u64,
        kind: ResourceType,
    ) -> Option<u32> {
        let Some(view) = crate::descriptor::view(handle) else {
            return Some(host.title_null());
        };
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, &view) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, &view, None);
        crate::tablefill::add(crate::tablefill::N::ByteViews, 1);
        Some(index)
    }

    /// A list's entry for `view`, at a place the shader moves halves
    /// through, shown as `twin`, its unsigned twin (`crate::halves`): a
    /// single slot of the stage's own list; the view's memory made readable
    /// as `kind`, the layout's class of the entry. None if no single slot is
    /// free.
    fn twin_entry(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        view: &View,
        twin: &View,
        kind: ResourceType,
    ) -> Option<u32> {
        let index = self.single(heap_key, host)?;
        if let Some(resource) = host.make_held(index, twin) {
            self.held.push(HeldResource(resource));
        }
        readable(list, kind, view, None);
        crate::halves::add(crate::halves::N::Twins, 1);
        Some(index)
    }

    /// Diagnostics builds, at an entry of
    /// record `r` named with no more work as a staged slot: (`refreshed`: a
    /// buffer view made readable) the list has its refresh, or holds its
    /// copy whose card buffer is the layer's; of a buffer object's copy, if
    /// no write lock on an object opened since the bind's count ([`Seen`])
    /// and one on this object is open, the list noted its use under the open
    /// lock (the lock was open at the ask the slot's bit stands on).
    #[cfg(feature = "diagnostics")]
    fn repeat_checked(&self, list: &HostList, r: &crate::descriptor::Record, refreshed: bool) {
        use crate::descriptor::host::drawstat;
        drawstat::add(drawstat::REPEAT_COMPARED, 1);
        let Some(taken) = crate::descriptor::stage::find(r, &self.live) else {
            return;
        };
        let Some(((shadow, address, len), _, _)) = taken.answer().filter(|_| refreshed) else {
            return;
        };
        if !shadow.refresh_asked(list, address, len) {
            repeat_differs("a staged buffer view's refresh or its copy's hold", address, list.refresh_key().1);
        }
        if let Some(object) = shadow.object()
            && object.in_class()
            && self.seen.opened == crate::bufobj::opened()
            && object.lock_open()
            && !list.noted_open_use(object)
        {
            repeat_differs("a buffer object's use under an open write lock", address, self.seen.opened);
        }
    }

    /// The slot of the list's own, in the view heap `heap_key`, that reads
    /// zeros as a raw view: what a table's null constant view is read
    /// through. Made at the list's first such entry, held with its other
    /// dynamic slots; kept in `list_views` under no chunk.
    fn null_constants(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if let Some(&index) = self.list_views.get(&(heap_key, 0)) {
            return Some(index);
        }
        let index = self.single(heap_key, host)?;
        host.null_raw_at(index);
        self.list_views.insert((heap_key, 0), index);
        Some(index)
    }

    /// A single dynamic slot of the view heap `heap_key`
    /// for this list, taken [`SINGLES_AT_ONCE`] at a time and held with the
    /// list's other dynamic slots until its submission has run.
    fn single(&mut self, heap_key: usize, host: &crate::descriptor::host::HostHeap) -> Option<u32> {
        if self.singles.0 != heap_key {
            self.singles.0 = heap_key;
            self.singles.1.clear();
        }
        if let Some(index) = self.singles.1.pop() {
            return Some(index);
        }
        let (first, n) = match host.dynamic(SINGLES_AT_ONCE) {
            Some(first) => (first, SINGLES_AT_ONCE),
            None => (host.dynamic(1)?, 1),
        };
        self.dynamic.push((heap_key, first, n));
        #[cfg(feature = "diagnostics")]
        crate::descriptor::host::drawstat::add(crate::descriptor::host::drawstat::LIST_SINGLES, u64::from(n));
        self.singles.1.extend((first + 1..first + n).rev());
        Some(first)
    }

    /// The first draws, at debug level: what they bind and read
    /// (diagnostics builds).
    #[cfg(feature = "diagnostics")]
    fn trace(&self, kind: &str, count: u32, first: u32) {
        static TRACED: AtomicU64 = AtomicU64::new(0);
        if !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let listed = crate::capture::listed(crate::queue::presented() + 1);
        let logged = listed || TRACED.fetch_add(1, Ordering::Relaxed) < 64;
        let targets: Vec<String> = self
            .targets
            .iter()
            .filter_map(|&t| crate::resource::host_made(t as This))
            .map(|t| {
                // SAFETY: a live resource.
                let d = unsafe { t.GetDesc() };
                format!("{}x{} f{}", d.Width, d.Height, d.Format.0)
            })
            .collect();
        let v = self.vertex[0];
        let line = format!(
            "{kind} {count} from {first} topology {} pipeline {:#x} targets {targets:?} vb {:#x}+{} stride {} reads {:?}",
            self.topology,
            self.pipeline,
            v.address,
            v.size,
            v.stride,
            self.reads(false)
        );
        if logged {
            tracing::debug!("draw {line}");
        }
        let mut frame = FRAME.lock().unwrap_or_else(|e| e.into_inner());
        if frame.len() < 256 {
            frame.push(line);
        }
    }

    /// What a draw's shaders read, one line per used resource (diagnostics
    /// builds).
    #[cfg(feature = "diagnostics")]
    fn reads(&self, compute: bool) -> Vec<String> {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return vec!["no host pipeline".into()];
        };
        let mut out = Vec::new();
        for stage in &p.stages {
            let t = stage.translated();
            for u in &t.used {
                let what = match (u.root, self.roots_ref(compute).get(usize::from(u.slot))) {
                    (RootType::Table, Some(Root::Table(table))) => {
                        let handle = table + u64::from(u.table_offset_dwords) * 4;
                        describe(crate::descriptor::view(handle).as_ref())
                    }
                    (root, _) => format!("{root:?}"),
                };
                out.push(format!(
                    "{} {:?} s{}+{}: {what}",
                    stage.shader.hash, u.kind, u.slot, u.table_offset_dwords
                ));
            }
        }
        out
    }

    /// With frame generation (`crate::hudless`), before a draw into one
    /// colour target without depth: if the target is one the title
    /// presents, the draw is told there, where the colour without the
    /// interface is copied in front of the title's interface composite.
    /// `triangle`: one triangle, one instance (the composite's shape).
    /// Only copies and barriers are recorded; the target is moved back to
    /// a render target by the draw's own preparation.
    fn before_shown_target(&self, list: &HostList, triangle: bool) {
        if self.depth != 0 {
            return;
        }
        let &[target] = self.targets.as_slice() else {
            return;
        };
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return;
        };
        if p.compute || p.mesh {
            return;
        }
        crate::hudless::before_target_draw(list, target as This, p, triangle);
    }

    pub(crate) fn draw(
        &mut self,
        list: &HostList,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("draw", vertices, first);
        if crate::hudless::wanted() {
            self.before_shown_target(list, vertices == 3 && instances == 1);
        }
        let ready = self.prepare(list, false);
        // A pipeline with the rectangle geometry stage draws the title's
        // vertices as they are; any other gets its rectangles expanded.
        let rects = self.topology == RECTANGLES && !self.completes_rects();
        let ran = ready && (!rects || self.rectangles(list, vertices, first));
        if rects {
            // (the expansion set vertex buffers of its own on the host list)
            self.input_vertex = None;
        }
        if ran {
            // Rectangles were expanded into their own vertex buffers.
            let (count, from) = if rects {
                (vertices / 3 * 6, 0)
            } else {
                (vertices, first)
            };
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("draw {count}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("draw"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded =
                self.record_before(list, false, || format!("draw {count}x{instances} from {from} instance {first_instance}"));
            let hud = self.hud_viewport();
            let frontend = hud.or_else(|| if count == 3 && instances == 1 { self.native_frontend_viewport() } else { None });
            if let Some(viewport) = hud { self.set_hud_scissors(list, viewport); }
            if let Some(viewport) = frontend {
                viewports(list, &[viewport]);
            }
            list.before_gpu_work();
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawInstanced(count, instances, from, first_instance)
            };
            if hud.is_some() { scissors(list, &self.scissors); }
            if frontend.is_some() {
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            count_drawn();
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }

    /// A title draw on `list`, recorded on the host if `ran`: the title's
    /// occlusion queries open there note it (`crate::query::drawn`), with
    /// the host pipeline's depth, stencil and blend state and the targets
    /// it drew into (diagnostics).
    pub(crate) fn queried(&self, list: &HostList, ran: bool) {
        if !list.queries().open() {
            return;
        }
        crate::query::drawn(list, ran, || match crate::pipeline::host_pipeline(self.pipeline as This) {
            Some(p) if ran => format!(
                "{}; {} colour targets, depth target {}",
                if p.state.is_empty() { "no state" } else { &p.state },
                self.targets.len(),
                self.depth != 0
            ),
            _ => "not drawn".to_owned(),
        });
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    /// Draw the legacy frontend projection on its authored canvas (Darner / DexNom).
    fn set_hud_scissors(&self, list: &HostList, viewport: D3D12_VIEWPORT) {
        let rects: Vec<RECT> = self.scissors.iter().map(|r| RECT {
            left: (viewport.TopLeftX + r.left as f32 * viewport.Width / 3840.0).floor() as i32,
            right: (viewport.TopLeftX + r.right as f32 * viewport.Width / 3840.0).ceil() as i32,
            top: (viewport.TopLeftY + r.top as f32 * viewport.Height / 2160.0).floor() as i32,
            bottom: (viewport.TopLeftY + r.bottom as f32 * viewport.Height / 2160.0).ceil() as i32,
        }).collect();
        scissors(list, &rects);
    }

    fn hud_viewport(&mut self) -> Option<D3D12_VIEWPORT> {
        if !crate::hud_layout::active() {
            return None;
        }
        let &[target] = self.targets.as_slice() else { return None };
        let resource = crate::resource::host_copy_made(target as This)?;
        // SAFETY: the shared host copy remains live for this query.
        let desc = unsafe { resource.texture.GetDesc() };
        let [viewport] = self.viewports.as_slice() else { return None };
        if (desc.Width, desc.Height, desc.Format.0) != (3840, 2160, 28)
            || (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, 3840.0, 2160.0)
        {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        // A stencil quad begins the radar background group. Identify its
        // geometry as well as its shader, since menus use the same shader.
        if pipeline.stages.iter().any(|s| s.shader.hash == "2372f66e8b65736f") {
            self.hud_radar_group = (|| {
                let Root::Table(table) = self.roots_ref(false).first()? else { return None };
                let View::Constant(address, 768) = crate::descriptor::view(*table)? else { return None };
                let mut bytes = [0u8; 16];
                if !crate::host::read_into(address as *const u8, &mut bytes) { return None; }
                let x = f32::from_le_bytes(bytes[..4].try_into().ok()?);
                let translation = f32::from_le_bytes(bytes[12..].try_into().ok()?);
                Some((x - 0.3229167).abs() < 0.0001 && (translation + 0.97083336).abs() < 0.0001)
            })().is_some_and(|matched| matched) as u8;
        }
        let minimap = (|| {
            if !pipeline.stages.iter().any(|s| s.shader.hash == "67e814f3c3be6dac")
                || !pipeline.stages.iter().any(|s| s.shader.hash == "46447d58f4954cd1")
            {
                return None;
            }
            let Root::Table(table) = self.roots_ref(false).first()? else { return None };
            let View::Shader(source, _) = crate::descriptor::view(*table)? else { return None };
            let source = crate::resource::host_copy_made(source as This)?;
            // SAFETY: the shared host copy remains live for this query.
            let source = unsafe { source.texture.GetDesc() };
            // The isolated radar surface observed in the retail Series X capture.
            Some((source.Width, source.Height, source.Format.0) == (994, 624, 87))
        })().unwrap_or(false);
        let radar_group = self.hud_radar_group != 0;
        if minimap {
            // The adjacent clock and mouse glyph are submitted after the
            // radar texture, until the next stencil group starts.
            self.hud_radar_group = 2;
        }
        crate::hud_layout::viewport(*viewport, minimap || radar_group)
    }

    fn native_frontend_viewport(&self) -> Option<D3D12_VIEWPORT> {
        let &(width, height) = larp_core::NATIVE_OUTPUT.get()?;
        if self.depth != 0 {
            return None;
        }
        let [viewport] = self.viewports.as_slice() else {
            return None;
        };
        if (viewport.TopLeftX, viewport.TopLeftY, viewport.Width, viewport.Height) != (0.0, 0.0, width as f32, height as f32) {
            return None;
        }
        let pipeline = crate::pipeline::host_pipeline(self.pipeline as This)?;
        if !pipeline.stages.iter().any(|stage| stage.shader.hash == "0602c2384acbb3b2")
            || !pipeline.stages.iter().any(|stage| stage.shader.hash == "a78d088fa55aa495")
        {
            return None;
        }
        let Root::Table(table) = self.roots_ref(false).first()? else {
            return None;
        };
        let View::Constant(address, 480) = crate::descriptor::view(table.checked_add(64)?)? else {
            return None;
        };
        let mut matrix = [0u8; 64];
        if !crate::host::read_into(address.checked_add(64)? as *const u8, &mut matrix) {
            return None;
        }
        #[rustfmt::skip]
        let legacy_projection: [f32; 16] = [
            2.0 / 3840.0, 0.0, 0.0, 0.0,
            0.0, -2.0 / 2160.0, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ];
        if !matrix.as_chunks::<4>().0.iter().zip(legacy_projection).all(|(word, expected)| f32::from_le_bytes(*word) == expected)
        {
            return None;
        }
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| tracing::info!("the frontend's legacy 4K projection drawn on the 1440p target"));
        Some(D3D12_VIEWPORT { Width: 3840.0, Height: 2160.0, ..*viewport })
    }

    /// Binds vertex buffers holding the rectangles of vertices `first..first
    /// + count` as triangles, made when the list is submitted.
    fn rectangles(&self, list: &HostList, count: u32, first: u32) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        let rects = u64::from(count / 3);
        for slot in 0..32 {
            let elements: Vec<(u32, u32)> = p
                .inputs
                .iter()
                .filter(|e| e.slot == slot && !e.per_instance)
                .map(|e| (e.offset, e.format))
                .collect();
            if elements.is_empty() {
                continue;
            }
            let v = self.vertex[slot as usize];
            let stride = u64::from(v.stride);
            let from = v.address + u64::from(first) * stride;
            if v.address == 0
                || stride == 0
                || u64::from(first + count) * stride > u64::from(v.size)
                || crate::shadow::find(from, rects * 3 * stride).is_none()
            {
                once!(slot, "rectangles: vertices outside their buffer, not drawn");
                return false;
            }
            // Vertices in memory the GPU owns: title memory there holds
            // nothing (said once, counted).
            if crate::regions::touches_owned(from as usize, (rects * 3 * stride) as usize) {
                crate::regions::refused(crate::regions::Refused::Rects, from as usize, (rects * 3 * stride) as usize);
                return false;
            }
            let Some((gpu, to)) = list.scratch(rects * 6 * stride) else {
                return false;
            };
            // A piece's address is not memory: its system copy is read
            // (`crate::pieces`).
            let address = from;
            let from = crate::pieces::readable(from, rects * 3 * stride, crate::pieces::Reader::Rects);
            // No live piece behind a piece's address: nothing to read.
            if crate::pieces::holds(from, 1) {
                once!(slot, "rectangles: vertices at a piece's address with no piece, not drawn");
                return false;
            }
            // A piece's system copy lies in the streaming allocator's arena,
            // whose blocks' pages are decommitted at their release
            // (`crate::pager`), which nothing orders with the submission
            // that reads them.
            let system_copy = from != address;
            let (from, to, stride) = (from as usize, to as usize, stride as usize);
            let n = rects as usize;
            list.defer_host_read(from as *const u8, n * 3 * stride, move || {
                // The vertices are read in place, at submission: no change
                // of mapping under the read (see
                // `crate::watch::title_memory_reading`).
                let _mapped = crate::watch::title_memory_reading(from, n * 3 * stride);
                // SAFETY: the scratch memory is the list's.
                let dst = unsafe { std::slice::from_raw_parts_mut(to as *mut u8, n * 6 * stride) };
                if system_copy {
                    // A piece's system copy may be gone by now: copied with
                    // a read that fails instead of faulting. Gone, the
                    // vertices are zeros: every vertex the same, triangles
                    // of no area, nothing drawn (but by a vertex shader
                    // that places vertices by `SV_VertexID`).
                    let mut src = vec![0u8; n * 3 * stride];
                    if crate::safecopy::copy_known(from as *const u8, src.as_mut_ptr(), src.len()) {
                        crate::primitive::expand_rects(&src, dst, stride, &elements);
                    } else {
                        dst.fill(0);
                        crate::pieces::rects_gone();
                    }
                    return;
                }
                // SAFETY: the vertices lie in a title buffer (checked when
                // recorded).
                let src = unsafe { std::slice::from_raw_parts(from as *const u8, n * 3 * stride) };
                crate::primitive::expand_rects(src, dst, stride, &elements);
            });
            let view = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: gpu,
                SizeInBytes: (rects * 6 * stride as u64) as u32,
                StrideInBytes: v.stride,
            };
            // SAFETY: an open list; the view names live scratch memory.
            unsafe { list.list.IASetVertexBuffers(slot, Some(&[view])) };
        }
        true
    }

    pub(crate) fn draw_indexed(
        &mut self,
        list: &HostList,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        if self.masked_out() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        self.trace("indexed", indices, first);
        // Indexed rectangles are drawn by the rectangle geometry stage
        // alone (nothing expands them on the CPU).
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("rectangles: indexed ones not drawn");
        }
        if crate::hudless::wanted() {
            self.before_shown_target(list, false);
        }
        let ran = !lost && self.prepare(list, true);
        if ran {
            #[cfg(feature = "diagnostics")]
            list.note_op(|| self.op_text(format!("indexed {indices}x{instances}"), false));
            #[cfg(not(feature = "diagnostics"))]
            list.note_program(|| self.program_text("indexed"));
            #[cfg(feature = "diagnostics")]
            self.draw_bytes(list, None);
            #[cfg(feature = "diagnostics")]
            let cells = self.cells_before(list);
            #[cfg(feature = "diagnostics")]
            let recorded = self.record_before(list, false, || {
                format!("indexed {indices}x{instances} from {first} base {base} instance {first_instance}")
            });
            let hud = self.hud_viewport();
            if let Some(viewport) = hud {
                self.set_hud_scissors(list, viewport);
                viewports(list, &[viewport]);
            }
            list.before_gpu_work();
            // SAFETY: an open list with everything set.
            unsafe {
                list.list
                    .DrawIndexedInstanced(indices, instances, first, base, first_instance)
            };
            if hud.is_some() {
                scissors(list, &self.scissors);
                viewports(list, &self.viewports);
            }
            #[cfg(feature = "diagnostics")]
            crate::passrec::after(list, recorded);
            #[cfg(feature = "diagnostics")]
            self.cells_after(list, cells);
            #[cfg(feature = "diagnostics")]
            self.note_views(list, false, None);
            count_drawn();
        }
        self.queried(list, ran);
        if !ran {
            DROPPED.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            dropped(self.pipeline);
        }
    }
}

impl State {
    /// Indirect execution of a one-argument signature of `kind` (PC
    /// numbering: 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch) with
    /// records `stride` bytes apart at title address `arguments`, and the
    /// record count at `count` if the title gives one: the GPU reads them
    /// from the buffer's host copy, where earlier dispatches may have
    /// written them. False if it cannot run on the host.
    pub(crate) fn execute_indirect(
        &mut self,
        list: &HostList,
        (kind, stride, max): (u32, u32, u32),
        arguments: u64,
        count: Option<u64>,
    ) -> bool {
        // Skip before the argument clamp can mutate the indirect buffer.
        if crate::pipeline::is_skipped(self.pipeline as This) {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        }
        if crate::pipeline::is_builder(self.pipeline as This) {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        // (done: nothing of it exists)
        if kind != DISPATCH && self.masked_out() {
            return true;
        }
        #[cfg(feature = "diagnostics")]
        let why = |what: &str| crate::pipeline::note_why(format!("indirect kind {kind}: {what}"));
        #[cfg(not(feature = "diagnostics"))]
        let why = |_: &str| {};
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            #[cfg(feature = "diagnostics")]
            crate::pipeline::note_drop(self.pipeline as This);
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256
        // indirect draws a frame, makes their corners from the vertex
        // number) are completed by the pipeline's geometry stage: the
        // arguments stay the title's, three vertices a rectangle. They
        // cannot be expanded on the CPU, which does not know their count.
        // shortcut: in a pipeline without that stage, a rectangle with no
        // per-vertex inputs is drawn as its first triangle (three vertices,
        // half of it), and one with vertex buffers is not drawn.
        let made_rects = !p.rects
            && kind == DRAW
            && self.topology == RECTANGLES
            && !p.inputs.iter().any(|e| !e.per_instance);
        if made_rects {
            once!("rectangles: indirect ones without vertex inputs drawn as their first triangle");
        }
        let matches_kind = match kind {
            DRAW | INDEXED => {
                (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh
            }
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            why(&format!(
                "pipeline mismatch (compute {}, mesh {}, topology {})",
                p.compute, p.mesh, self.topology
            ));
            return false;
        }
        let len = u64::from(stride) * u64::from(max.max(1));
        let Some(args) = self.memo.find(arguments, len, Asker::Indirect) else {
            why("arguments outside title buffers");
            return false;
        };
        let counter = match count {
            Some(at) => match self.memo.find(at, 4, Asker::Indirect) {
                Some(s) => Some((s, at)),
                None => {
                    why("count outside title buffers");
                    return false;
                }
            },
            None => None,
        };
        let signature: &ID3D12CommandSignature = if crate::etw_p59_opt_enabled()
            && matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
        {
            if self.last_indirect_sig.0 == kind
                && self.last_indirect_sig.1 == stride
                && let Some(sig) = self.last_indirect_sig.2
            {
                sig
            } else {
                let Some(sig) = host_signature_ref(kind, stride) else {
                    why("no host signature");
                    return false;
                };
                self.last_indirect_sig = (kind, stride, Some(sig));
                sig
            }
        } else {
            let Some(sig) = matches!(kind, DRAW | INDEXED | DISPATCH | MESH)
                .then(|| host_signature_ref(kind, stride))
                .flatten()
            else {
                why("no host signature");
                return false;
            };
            sig
        };
        let offset = args.offset(arguments);
        // A dispatch by a program that takes the number of its first group,
        // which may have more groups than the host runs in one dimension:
        // in parts if its program's record can pass that
        // (`crate::indirect::bounded` says no), else as the title made it.
        let based = if kind == DISPATCH && max == 1 && count.is_none() {
            group_base(p)
        } else {
            None
        };
        let exempt = based
            .and(p.stages.first())
            .and_then(|stage| crate::indirect::bounded(stage.shader.hash.as_str()));
        let parts = based
            .filter(|_| exempt.is_none())
            .zip(host_signature_ref(DISPATCH, crate::indirect::PART_BYTES as u32));
        let (bounded, at) = {
            args.refresh(list, arguments, len, Ask::sized(Who::Indirect, len));
            if let Some((s, at)) = &counter {
                s.refresh(list, *at, 4, Ask::sized(Who::Indirect, 4));
            }
            // The title's own record is executed where it is, in its host
            // copy: an indirect execution as the title made it. By the
            // title's ordering a record holds what its writer put there when
            // it is executed (its barrier to execute-indirect after the
            // write, passed through, or its wait for the writer's value: a
            // barrier at the start of the host list after it, `crate::list`
            // `cut`), and the title bounds nothing itself;
            // a clamp pass per such
            // record changed the counts of none. The list's budget does not
            // apply to it. Records executed in parts are clamped: a clamp
            // binds a compute pipeline of its own and copies clamped active
            // records into a place of a scratch buffer.
            let unclamped = parts.is_none();
            let bounded = if parts.is_some() {
                crate::indirect::bound_split(list, (&args.buffer, offset))
            } else {
                Some((args.buffer.clone(), offset))
            };
            let Some((bounded, at)) = bounded else {
                why("not bounded (no clamp, or arguments not 4-byte aligned)");
                return false;
            };
            #[cfg(feature = "diagnostics")]
            note_based(exempt, parts.is_some().then_some(p));
            // Diagnostics: whether a record executed as made by its count's
            // bound asks more than the host runs.
            #[cfg(feature = "diagnostics")]
            let checked = exempt.is_some() && {
                let tag = p.stages.first().and_then(|s| u32::from_str_radix(s.shader.hash.get(..8)?, 16).ok());
                crate::indirect::record_check(list, (&bounded, at), tag.unwrap_or(u32::MAX))
            };
            #[cfg(not(feature = "diagnostics"))]
            let checked = false;
            // (A clamp or a check bound its own compute pipeline and root.)
            if !unclamped || checked {
                self.host_pipeline = 0;
                self.host_roots[1] = 0;
            }
            // Where the record is in what the execution reads: in the
            // scratch buffer, or in the host copy itself.
            (bounded, at)
        };
        let ran = match kind {
            DRAW | INDEXED => self.prepare(list, kind == INDEXED),
            MESH => self.prepare_for(list, false, true),
            DISPATCH => self.bind(list, p, true),
            _ => false,
        };
        if !ran {
            why("prepare failed");
            return false;
        }
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            self.op_text(format!("indirect kind {kind} max {max} at {arguments:#x}"), kind == DISPATCH)
        });
        #[cfg(not(feature = "diagnostics"))]
        list.note_program(|| self.program_text("indirect"));
        #[cfg(feature = "diagnostics")]
        self.draw_bytes(
            list,
            Some(crate::capture::ByteView {
                label: "indirect arguments".to_owned(),
                address: arguments,
                len,
                note: format!("kind {kind}, {max} record(s) of {stride} bytes, as the execution reads them"),
                host: if parts.is_some() {
                    Err("clamped into the scratch buffer in parts: not read".to_owned())
                } else {
                    Ok((bounded.clone(), at, format!("copy {} {}", args.id(), args.placement()), len))
                },
            }),
        );
        #[cfg(feature = "diagnostics")]
        let cells = if kind == DISPATCH { None } else { self.cells_before(list) };
        #[cfg(feature = "diagnostics")]
        let recorded = self.record_before(list, kind == DISPATCH, || {
            format!("indirect kind {kind} max {max} stride {stride} at {arguments:#x}{}", if parts.is_some() { " in parts" } else { "" })
        });
        list.before_gpu_work();
        // SAFETY: an open list with everything set; the scratch buffer and
        // host copies are kept alive by the list, and the signature is cached.
        unsafe {
            if let Some(((param, dword), signature)) = &parts {
                for part in 0..crate::indirect::SPLIT {
                    list.list.SetComputeRoot32BitConstant(*param, part * crate::indirect::PART, *dword);
                    let at = at + u64::from(part) * crate::indirect::PART_BYTES;
                    list.list.ExecuteIndirect(*signature, 1, &bounded, at, None, 0);
                }
                list.list.SetComputeRoot32BitConstant(*param, 0, *dword);
                self.sent.forget(true, *param);
            } else {
                list.list.ExecuteIndirect(
                    signature,
                    max,
                    &bounded,
                    at,
                    counter.as_ref().map(|(s, _)| &s.buffer),
                    counter.as_ref().map_or(0, |(s, at)| s.offset(*at)),
                )
            }
        };
        #[cfg(feature = "diagnostics")]
        crate::passrec::after(list, recorded);
        #[cfg(feature = "diagnostics")]
        self.cells_after(list, cells);
        #[cfg(feature = "diagnostics")]
        self.note_views(list, kind == DISPATCH, Some(if parts.is_some() { None } else { Some((arguments, len)) }));
        if kind == DISPATCH {
            count_dispatched();
        } else {
            count_drawn();
        }
        true
    }
}

/// The thread groups that hold `threads` threads in each dimension of a
/// compute pipeline's program: each count divided by the console program's
/// group size, rounded up. The host starts every lane of the last group.
fn groups_of(p: &HostPipeline, threads: [u32; 3]) -> [u32; 3] {
    let Some(stage) = p.stages.first() else { return threads };
    let Some(group) = stage.translated().threads.filter(|g| !g.contains(&0)) else {
        once!(
            pipeline = %p.name,
            "dispatch: counted in threads, of a program without a thread-group size; the counts are dispatched as \
             groups"
        );
        return threads;
    };
    std::array::from_fn(|d| threads[d].div_ceil(group[d]))
}

/// Diagnostics: indirect dispatches of programs with a group base executed
/// as made, by [`crate::indirect::Bound`], and those split, by program.
#[cfg(feature = "diagnostics")]
static BASED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
#[cfg(feature = "diagnostics")]
static SPLIT_BY: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);

/// Diagnostics: an indirect dispatch of a program with a group base,
/// executed as made by its count's bound (`exempt`), or split (`split`,
/// its pipeline).
#[cfg(feature = "diagnostics")]
fn note_based(exempt: Option<crate::indirect::Bound>, split: Option<&crate::pipeline::host::HostPipeline>) {
    if let Some(b) = exempt {
        BASED[b as usize].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(p) = split {
        let hash = p.stages.first().map_or("?", |s| s.shader.hash.as_str());
        let mut by = SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner());
        let by = by.get_or_insert_with(Default::default);
        match by.get_mut(hash) {
            Some(n) => *n += 1,
            None => {
                by.insert(hash.to_owned(), 1);
            }
        }
    }
}

/// The split lines (diagnostics): indirect dispatches of programs with a
/// group base, executed as made or in parts, and the check of those
/// executed as made, per frame.
#[cfg(feature = "diagnostics")]
fn split_report(frames: f64) {
    let [cpu, writer, screen, unread] = [0, 1, 2, 3].map(|i| BASED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by: Vec<(String, u64)> =
        SPLIT_BY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default().into_iter().collect();
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let split = by.iter().map(|(_, n)| *n).sum::<u64>() as f64 / frames;
    let most: Vec<String> = by.iter().take(16).map(|(h, n)| format!("{h} {:.1}", *n as f64 / frames)).collect();
    tracing::debug!(
        "  indirect dispatches of programs that take their first group's number, per frame: {:.1} executed as the \
         title made them ({cpu:.1} bounded by the CPU's caps, {writer:.1} by their writer's groups, {screen:.1} by \
         the screen's tiles, {unread:.1} with no bound read and nothing read that passes the limit); {split:.1} \
         executed in two parts through our clamp pass ({} programs), by program, most first: {}",
        cpu + writer + screen + unread,
        by.len(),
        most.join(", "),
    );
    let asked = &crate::indirect::EXEMPT_ASKED;
    let [over, largest, tag] = [0, 1, 2].map(|i| asked[i].swap(0, Ordering::Relaxed));
    tracing::debug!(
        "  indirect records executed as made that asked more than 65,535 groups in a dimension (must be 0; a \
         program that does belongs in indirect.rs OVER): {:.1} per frame; the most groups in x one asked: \
         {largest}; a program one of them was of: {}",
        over as f64 / frames,
        if over == 0 { "none".to_owned() } else { format!("{tag:08x}") },
    );
}

/// Where a compute pipeline's program takes the number of its first thread
/// group (`larp_shader::emit::USER_GROUP_BASE`): the root parameter of
/// its user data and the dword in it.
fn group_base(p: &crate::pipeline::host::HostPipeline) -> Option<(u32, u32)> {
    let stage = p.stages.first().filter(|_| p.compute)?;
    let (param, _) = stage.user_data?;
    let base = RootType::Other(larp_shader::emit::USER_GROUP_BASE);
    let word = stage.translated().host.user_data.iter().find(|u| u.root == base)?;
    Some((param, word.index))
}

/// The host command signature for one argument of `kind` with records
/// `stride` bytes apart (no root arguments, so no root signature), made
/// once.
fn host_signature_ref(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    type Made = Vec<((u32, u32), &'static ID3D12CommandSignature)>;
    // Each thread keeps the ones it asked for: the lock is taken at a
    // thread's first ask of a kind only.
    thread_local! {
        static MINE: std::cell::RefCell<Made> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let mine = MINE.with_borrow(|m| m.iter().find(|(k, _)| *k == (kind, stride)).map(|(_, s)| *s));
    if mine.is_some() {
        return mine;
    }
    let signature = host_signature_made(kind, stride)?;
    MINE.with_borrow_mut(|m| m.push(((kind, stride), signature)));
    Some(signature)
}

/// [`host_signature_ref`], from the signatures every thread shares.
fn host_signature_made(kind: u32, stride: u32) -> Option<&'static ID3D12CommandSignature> {
    struct StaticSig(&'static ID3D12CommandSignature);
    // SAFETY: D3D12 command signatures are immutable free-threaded COM objects
    // that live for the process duration.
    unsafe impl Send for StaticSig {}
    static MADE: std::sync::Mutex<Vec<((u32, u32), StaticSig)>> =
        std::sync::Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = made.iter().find(|(k, _)| *k == (kind, stride)) {
        return Some(s.0);
    }
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    };
    let desc = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: a description of one argument; no root arguments.
    let result = unsafe {
        crate::host::host()?.device.CreateCommandSignature(
            &desc,
            None::<&ID3D12RootSignature>,
            &mut signature,
        )
    };
    if let Err(e) = result {
        once!(error = %e, kind, stride, "host command signature: refused");
        return None;
    }
    let signature: &'static ID3D12CommandSignature = Box::leak(Box::new(signature?));
    #[cfg(feature = "diagnostics")]
    crate::passes::signature(signature, kind);
    made.push(((kind, stride), StaticSig(signature)));
    Some(signature)
}

/// For the table at `table`, the entries among the shader's half places
/// there (`halves`, their dwords, `HostShader::half_views`) whose view has
/// an unsigned twin (`crate::halves::twin`): (entry, view, twin). Each half
/// place's view is counted by its format (`crate::halves::looked`).
fn half_twins(
    heap: &crate::descriptor::Heap,
    live: &crate::descriptor::stage::Live,
    table: u64,
    halves: &[u32],
) -> Vec<(u32, View, View)> {
    let mut twins = Vec::new();
    for &dword in halves {
        let k = dword / 8;
        let handle = table + u64::from(k) * 32;
        // (An entry past the heap's end has no record: the list names the null slot.)
        let view = if heap.index(handle).is_none() {
            None
        } else if let Some(r) = crate::descriptor::staged_record(handle)
            && let Some(taken) = crate::descriptor::stage::find(&r, live)
        {
            Some(taken.view().clone())
        } else {
            crate::descriptor::view(handle)
        };
        if let Some(twin) = crate::halves::looked(view.as_ref())
            && let Some(view) = view
            && !twins.iter().any(|w: &(u32, View, View)| w.0 == k)
        {
            twins.push((k, view, twin));
        }
    }
    twins
}

/// The kind a list's entry is made readable as: its class in the table's
/// layout ([`Built::entries`]).
fn entry_kind(entry: u32) -> ResourceType {
    match entry >> crate::tablefill::CLASS_SHIFT & 3 {
        crate::tablefill::SRV => ResourceType::Srv,
        crate::tablefill::UAV => ResourceType::Uav,
        _ => ResourceType::Cbv,
    }
}

/// The word of the table entry at `handle` if its record carries bytes of
/// the fed heap (`crate::descriptor::stage::carried_bytes`): their place in
/// the heap view (`larp_shader::emit::BYTES_IN_HEAP`), and the list's
/// read of them noted, as for a table's constants ([`table_constants`]):
/// they are complete before the list is closed, and its submission goes
/// behind their copies. No view is made and nothing is held; the word
/// stands while the list does. None for any other record, and for bytes the
/// heap view does not show on 16 bytes (or with no heap view): that entry
/// is a view like any other.
fn bytes_word_of(list: &HostList, host: &crate::descriptor::host::HostHeap, r: &crate::descriptor::Record) -> Option<u32> {
    let (at, len) = crate::descriptor::stage::carried_bytes(r)?;
    let units = host.heap_view(at, len)?;
    let copy = crate::heapfeed::copy_holding(at, u64::from(len))?;
    copy.refresh(list, at, u64::from(len), Ask::sized(Who::TableSrv, u64::from(len)));
    Some(larp_shader::emit::BYTES_IN_HEAP | units)
}

#[cfg(feature = "diagnostics")]
fn bytes_word(list: &HostList, host: &crate::descriptor::host::HostHeap, handle: u64) -> Option<u32> {
    let r = crate::descriptor::staged_record(handle)?;
    bytes_word_of(list, host, &r)
}

/// A list's entry (its index and class) with what a walk found: what its
/// word is ([`Own`]), whether its work is owed again ([`OWED`]), how long
/// the work done stands ([`Lasts`]), and whether it is a texture view
/// ([`ENTRY_TEXTURE`]).
fn walked(entry: u32, found: &Entry) -> u32 {
    entry & !(3 << OWN_SHIFT | OWED | 3 << LASTS_SHIFT | ENTRY_TEXTURE)
        | (found.own as u32) << OWN_SHIFT
        | if found.owed { OWED } else { 0 }
        | (found.lasts as u32) << LASTS_SHIFT
        | if found.texture { ENTRY_TEXTURE } else { 0 }
}

impl Built {
    /// Sets `owed` and `owing` by the entries that are [`OWED`].
    fn owe(&mut self) {
        self.owing.clear();
        self.owing.resize(self.words.len().div_ceil(64), 0);
        self.owed = 0;
        for &e in &self.entries {
            if e & OWED != 0 {
                let k = (e & crate::tablefill::INDEX) as usize;
                self.owing[k / 64] |= 1 << (k % 64);
                self.owed += 1;
            }
        }
    }

    /// Whether the entry at slot `k` of the table is owed.
    fn owes(&self, k: u32) -> bool {
        self.owing.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0)
    }
}

/// How long the work of `readable`'s answer stands; with none, it is owed
/// at every read.
fn lasts_of(steady: Option<Steady>) -> Lasts {
    steady.map_or(Lasts::Counts, Steady::lasts)
}

/// What a depth view does with its texture: `DEPTH_READ` if the view
/// writes no plane the format has (the title's read-only flags, with
/// which the host view is made), else `DEPTH_WRITE`
/// (`State::targets_used` notes each).
fn depth_state(texture: &ID3D12Resource, desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> u32 {
    // D16_UNORM and D32_FLOAT: depth formats without a stencil plane.
    const ONE_PLANE: [i32; 2] = [55, 40];
    let Some(desc) = desc else {
        return DEPTH_WRITE;
    };
    let format = if desc.Format.0 == 0 {
        // SAFETY: a live texture; a view without a format has its own.
        unsafe { texture.GetDesc() }.Format.0
    } else {
        desc.Format.0
    };
    let mut needed = D3D12_DSV_FLAG_READ_ONLY_DEPTH.0;
    if !ONE_PLANE.contains(&format) {
        needed |= D3D12_DSV_FLAG_READ_ONLY_STENCIL.0;
    }
    if desc.Flags.0 & needed == needed {
        DEPTH_READ
    } else {
        DEPTH_WRITE
    }
}

/// `staged`: the staged view the list took for `view`. What its making
/// resolved is used in place of resolving the view again: a buffer view's
/// copy (`crate::descriptor::stage`'s `Answer`), and what a use of a texture
/// view finds it to be (`crate::descriptor::host::TextureUse`: the view a
/// placed one stands for, the host copy, a cast, an alias). What is left
/// here is the list's and the command's: the note of the use, an alias's
/// copy, the cast's read or write, the twin's hold. Returns what a later use
/// of the view in the same list needs ([`Steady`]); none: all of this again.
///
/// A buffer view's copy whose card buffer is the layer's
/// (`Shadow::only_held`: the fed heap, pieces, memory the GPU owns, a
/// buffer object's copy) needs of the list only that it hold the copy
/// (`Shadow::owned_use`), so the answer stands while the list does; of a
/// buffer object's copy, until a write lock on an object opens (the use
/// under an open lock is noted, `crate::bufobj::opened`). Any other copy
/// gets its refresh step, which stands until the list's refreshes are
/// emptied. Shaders' writes through a copy whose writes do not stay are
/// declared at every use.
fn readable(
    list: &HostList,
    kind: ResourceType,
    view: &View,
    staged: Option<&crate::descriptor::stage::Taken>,
) -> Option<Steady> {
    #[cfg(feature = "diagnostics")]
    use crate::descriptor::host::drawstat;
    #[cfg(feature = "diagnostics")]
    let _timed = drawstat::span(drawstat::READABLE, drawstat::READABLE_T);
    #[cfg(feature = "diagnostics")]
    crate::texevents::picked(view);
    #[cfg(feature = "diagnostics")]
    if let View::Shader(resource, _) = view
        && crate::descriptor::host::is_texture_view(view)
    {
        crate::texevents::drawn_object(*resource as crate::object::This);
    }
    // Diagnostics: what the ask found.
    #[cfg(feature = "diagnostics")]
    let mut found = drawstat::OTHER;
    const UNORDERED_ACCESS: u32 = 0x8;
    // A view of nothing: nothing to make readable, now or later.
    if crate::descriptor::stage::of_nothing(view) {
        #[cfg(feature = "diagnostics")]
        drawstat::add(found, 1);
        return Some(Steady::Any);
    }
    let mut steady = None;
    // A texture view's resolution, kept by its staged view.
    let kept = staged.and_then(crate::descriptor::stage::Taken::texture);
    #[cfg(feature = "diagnostics")]
    if let Some(kept) = kept {
        use crate::descriptor::host::texture_check;
        drawstat::add(drawstat::TEXTURE_KEPT, 1);
        texture_check::compare(view, kept);
    }
    let fresh_placed;
    let placed = match kept {
        Some(kept) => kept.placed.as_ref(),
        None => {
            fresh_placed = crate::descriptor::host::placed_texture(view);
            fresh_placed.as_ref()
        }
    };
    let view = placed.unwrap_or(view);
    // Buffer views read title memory: their range is copied at submission;
    // what shaders write through unordered access goes back to it after.
    let fresh;
    let copy = match staged.and_then(crate::descriptor::stage::Taken::answer) {
        Some((resolved, _stamp, _range)) => {
            #[cfg(feature = "diagnostics")]
            {
                drawstat::add(drawstat::RESOLVED_STAGED, 1);
                let (shadow, address, len) = resolved;
                let now = crate::descriptor::host::buffer_copy(view);
                resolved_check::compare(
                    Asker::TableView.words(),
                    "the staged view",
                    address,
                    len,
                    _stamp,
                    Some(_range),
                    Some((shadow, address, len)),
                    now.as_ref().map(|(s, a, l)| (&**s, *a, *l)),
                );
            }
            resolved.0.used_again();
            Some(resolved)
        }
        // A view of a texture has no buffer copy.
        None if kept.is_some() => None,
        None => {
            #[cfg(feature = "diagnostics")]
            if crate::descriptor::host::buffer_range(view).is_some_and(|r| r.1 > 0) {
                drawstat::add(drawstat::FINDS + Asker::TableView as usize, 1);
            }
            fresh = crate::descriptor::host::buffer_copy(view);
            fresh.as_ref().map(|(copy, address, len)| (&**copy, *address, *len))
        }
    };
    if let Some((shadow, address, len)) = copy {
        let who = match kind {
            ResourceType::Srv => Who::TableSrv,
            ResourceType::Uav => Who::TableUav,
            ResourceType::Cbv => Who::TableCbv,
            _ => Who::TableOther,
        };
        // Shaders' writes through it stay in the buffer, with nothing to
        // declare: the fed heap. Through any other copy they are declared at
        // every use.
        let declared = kind == ResourceType::Uav && !shadow.writes_stay();
        if shadow.only_held() {
            let _first = shadow.owned_use(list, address, len, Ask::sized(who, len));
            steady = match (shadow.uploaded(), declared) {
                (_, true) => None,
                (true, false) => Some(Steady::Object),
                (false, false) => Some(Steady::Held { writes: shadow.writes_stay() }),
            };
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_OWNED;
                drawstat::add(if _first { drawstat::OWNED_FIRST } else { drawstat::OWNED_AGAIN }, 1);
                drawstat::add(drawstat::OWNED_OBJECT, u64::from(matches!(steady, Some(Steady::Object))));
            }
        } else {
            shadow.refresh(list, address, len, Ask::sized(who, len));
            if !declared {
                steady = Some(Steady::Read);
            }
            #[cfg(feature = "diagnostics")]
            {
                found = drawstat::BUFFER_REFRESH;
                drawstat::add(drawstat::REFRESHES, 1);
            }
        }
        #[cfg(feature = "diagnostics")]
        drawstat::add(drawstat::UNORDERED_DECLARED, u64::from(declared));
        if kind == ResourceType::Uav {
            // A shader that cannot store to buffers leaves the range as
            // the title has it: nothing to find afterwards.
            if STORES.get() {
                shadow.gpu_writes(list, address, len);
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOut, 1);
                    crate::copystat::add(crate::copystat::C::GpuWritesLeftOutBytes, len);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    if found == drawstat::OTHER && view.is_buffer() {
        found = drawstat::BUFFER_NONE;
    }
    // A texture view's host side, asked by the uses below that read it
    // (`crate::descriptor::host::TextureSide`) unless it was kept.
    let mut asked = None;
    match (view, kind) {
        (View::Shader(resource, _), ResourceType::Srv) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE;
            }
            let this = *resource as This;
            // Its host side: whether it is a view the title placed in
            // another format that is a view of the texture the host writes
            // there (`crate::formatviews`), its host copy, and an alias.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            drawstat::add(drawstat::TEXTURE_RESOLVED, u64::from(side.copy.is_some()));
            // A view the title placed, in another format, in the memory of
            // a texture the host writes: that texture's texels, copied on
            // the host (title memory does not have them).
            let alias = side.alias.map(|source| source as This);
            let aliased = alias.is_some_and(|source| crate::texture::alias(list, this, source));
            // Diagnostics: a use of a texture the title fills.
            #[cfg(feature = "diagnostics")]
            if !aliased
                && let Some(copy) = &side.copy
                && copy.title_written()
            {
                crate::texture::used(this);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = aliased;
            if let Some(copy) = &side.copy {
                // Read through a view in another format by a command that
                // also writes it (`CS_ScreenProbes_PrefilterRadianceMips`):
                // the command's use of it is the write, as the console
                // reads the memory as it is.
                let written_here = side.cast && CAST_USE.with_borrow_mut(|c| c.read(*resource));
                if !written_here {
                    const SHADER_READ: u32 = 0x40 | 0x80;
                    list.uses(this, copy, SHADER_READ);
                }
                // Read again in the list, the note stands until a texture
                // of the list is written: but a view placed by the title,
                // an alias's copy, and a depth texture (a draw between may
                // write it) are asked at every use.
                const DEPTH_STENCIL: u32 = 0x2;
                if placed.is_none() && alias.is_none() && copy.flags() & DEPTH_STENCIL == 0 {
                    steady = Some(Steady::Texture);
                }
            }
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::read(*resource as usize, &d);
                if d.Flags.0 & 7 == 0 {
                    tracing::trace!(
                        resource = format_args!("{resource:#x}"),
                        ?d,
                        "texture read: a shader reads a texture the title fills"
                    );
                }
            }
        }
        (View::Unordered(resource, _, _), ResourceType::Uav) => {
            #[cfg(feature = "diagnostics")]
            if found == drawstat::OTHER {
                found = drawstat::TEXTURE_UNORDERED;
            }
            #[cfg(feature = "diagnostics")]
            crate::capture::note_target(*resource as This);
            // Its host side: its host copy and a depth texture's twin.
            let side = match kept {
                Some(kept) => &kept.side,
                None => &*asked.insert(crate::descriptor::host::TextureSide::of(view, placed.is_some())),
            };
            #[cfg(feature = "diagnostics")]
            if let Some(copy) = &side.copy {
                drawstat::add(drawstat::TEXTURE_RESOLVED, 1);
                // SAFETY: a live resource.
                let d = unsafe { copy.texture.GetDesc() };
                crate::skinstat::written(*resource as usize, &d);
            }
            if let Some(copy) = &side.copy {
                list.uses(*resource as This, copy, UNORDERED_ACCESS);
                match &side.twin {
                    // Unordered access to a depth texture is its colour
                    // twin's, which holds what the texture does from the
                    // title's barrier into that layout on
                    // (`HostList::twin_in`).
                    Some(twin) => list.holds_twin(twin),
                    None => {
                        CAST_USE_DIRTY.set(true);
                        CAST_USE.with_borrow_mut(|c| c.wrote(*resource));
                    }
                }
            }
        }
        _ => {}
    }
    #[cfg(feature = "diagnostics")]
    drawstat::add(found, 1);
    steady
}

/// A view in a few words (diagnostics builds).
#[cfg(feature = "diagnostics")]
fn describe(view: Option<&View>) -> String {
    let texture = |r: This| {
        crate::resource::host_made(r).map(|t| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!("{}x{} f{} flags {:#x} of {r:?}", d.Width, d.Height, d.Format.0, d.Flags.0)
        })
    };
    match view {
        None => "no view".into(),
        // A ray-tracing structure (dimension 11): its location.
        Some(View::Shader(0, Some(d))) if d[1] == 11 => {
            format!("structure at {:#x}", u64::from(d[4]) | u64::from(d[5]) << 32)
        }
        Some(v @ View::Shader(r, _)) => texture(*r as This)
            .unwrap_or_else(|| format!("buffer {:?}", crate::descriptor::host::buffer_range(v))),
        Some(v @ View::Unordered(r, ..)) => match texture(*r as This) {
            Some(t) => format!("uav texture {t}"),
            None => format!(
                "uav resource {r:#x} buffer {:?}",
                crate::descriptor::host::buffer_range(v)
            ),
        },
        Some(View::Placed(u, r, d)) => format!(
            "placed uav={u} dim {} {}x{} f{} layout {:#x} at {:#x}",
            r[0],
            u64::from(r[4]) | u64::from(r[5]) << 32,
            r[6],
            r[8],
            r[11],
            u64::from(d[10]) | u64::from(d[11]) << 32
        ),
        // The first four values, as a colour rectangle's constants are.
        Some(View::Constant(address, size))
            if *size >= 16 && crate::texture::committed(*address as *const u8, 16) =>
        {
            // Read through the kernel, not in place.
            let mut bytes = [0u8; 16];
            crate::host::read_into(*address as *const u8, &mut bytes);
            let v: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap_or_default()));
            format!("Constant({address:#x}, {size}) {v:?}")
        }
        Some(v) => format!("{v:?}").chars().take(60).collect(),
    }
}

/// The console's own primitive topologies.
const TRIANGLE_FAN: u32 = 6;
const RECTANGLES: u32 = 17;
const LINE_LOOP: u32 = 18;
const QUADS: u32 = 19;
const QUAD_STRIP: u32 = 20;

/// What one draw or dispatch does with textures it may also read through
/// a view in another format ([`CAST_USE`]).
struct CastUse {
    written: Vec<usize>,
    /// Diagnostics: those read through such a view, and whether one is
    /// both (counted, `crate::formatviews::both_ways`).
    #[cfg(feature = "diagnostics")]
    read: Vec<usize>,
    #[cfg(feature = "diagnostics")]
    both: bool,
}

impl CastUse {
    fn clear(&mut self) {
        self.written.clear();
        #[cfg(feature = "diagnostics")]
        {
            self.read.clear();
            self.both = false;
        }
    }

    /// The command reads `texture` through a view in another format:
    /// whether it moved it to unordered access already.
    fn read(&mut self, texture: usize) -> bool {
        let written = self.written.contains(&texture);
        #[cfg(feature = "diagnostics")]
        {
            self.read.push(texture);
            self.both |= written;
        }
        written
    }

    /// The command moves `texture` to unordered access.
    fn wrote(&mut self, texture: usize) {
        self.written.push(texture);
        #[cfg(feature = "diagnostics")]
        if !self.read.is_empty() && self.read.contains(&texture) {
            self.both = true;
        }
    }
}

/// Fixed-function state, straight onto the host list.
pub(crate) fn viewports(list: &HostList, viewports: &[D3D12_VIEWPORT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetViewports(viewports) };
}

pub(crate) fn scissors(list: &HostList, rects: &[RECT]) {
    // SAFETY: an open list.
    unsafe { list.list.RSSetScissorRects(rects) };
}

pub(crate) fn blend_factor(list: &HostList, factor: Option<&[f32; 4]>) {
    // SAFETY: an open list.
    unsafe { list.list.OMSetBlendFactor(factor) };
}

pub(crate) fn stencil_ref(list: &HostList, reference: u32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || format!("STENCIL REF {reference:#x}"));
    // SAFETY: an open list.
    unsafe { list.list.OMSetStencilRef(reference) };
}

pub(crate) fn depth_bounds(list: &HostList, min: f32, max: f32) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        format!("DEPTH BOUNDS {min}..{max}")
    });
    if crate::host::host().is_some_and(|h| h.depth_bounds()) {
        if draw_rec_low01_opt_enabled() {
            // SAFETY: an open list on a device that supports depth bounds; `list7` inherits `ID3D12GraphicsCommandList1`.
            unsafe { list.list7.OMSetDepthBounds(min, max) };
        } else if let Ok(l1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
            // SAFETY: an open list on a device that supports depth bounds.
            unsafe { l1.OMSetDepthBounds(min, max) };
        }
    }
}


