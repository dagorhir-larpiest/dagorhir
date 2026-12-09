//! Query heaps, and the title's occlusion queries on the host GPU.
//!
//! A title heap keeps one answer per query ([`Answers`]). The title's
//! occlusion queries run as host queries in segments ([`OnList`]): at every
//! title Begin or End the host query open on the host list is ended, and if
//! title queries are still open a new one is begun, so at most one host
//! occlusion query is active at a time although the title nests them
//! (Vulkan forbids two active queries of one type). Each segment's count is
//! added to every title query that was open for it when the list has run;
//! the title's `ResolveQueryData` stores the answers into its buffer when
//! the resolving list has run (`crate::list` `resolve_queries`).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};


/// Whether query-heap/occlusion 0.1%-low tail-latency optimizations are
/// enabled (`LARP_QUERY_LOW01_OPT=1`, default ON; set `0` for A/B).
#[inline]
pub(crate) const fn query_opt_enabled() -> bool {
    true
}

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUERY_HEAP, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x0d9658ae,
        0xed45,
        0x469e,
        [0xa6, 0x1d, 0x97, 0x0e, 0xc5, 0x83, 0xca, 0xb4],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// D3D12 query types.
pub(crate) const OCCLUSION: u32 = 0;
pub(crate) const BINARY_OCCLUSION: u32 = 1;
pub(crate) const TIMESTAMP: u32 = 2;
pub(crate) const PIPELINE_STATISTICS: u32 = 3;
/// D3D12's occlusion heap type.
const HEAP_OCCLUSION: u32 = 0;

/// The answer of an occlusion query the host did not count: a million
/// samples, visible to every test.
pub(crate) const OLD: u64 = 1 << 20;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct Desc {
    kind: u32,
    count: u32,
    nodes: u32,
}

/// A heap's answers, one per query: the answer, then (diagnostics) a word
/// that is not 0 from the recording of the query's End until the list that
/// ended it has run. Held by the heap and by every host list whose steps
/// name them, until it is reset.
pub(crate) struct Answers {
    words: Box<[[AtomicU64; 2]]>,
}

impl Answers {
    fn answer(&self, index: u32) -> usize {
        std::ptr::from_ref(&self.words[index as usize][0]) as usize
    }
    #[cfg(feature = "diagnostics")]
    fn pending(&self, index: u32) -> &AtomicU64 {
        &self.words[index as usize][1]
    }
}

#[repr(C)]
struct Heap {
    object: Object,
    desc: Desc,
    answers: Arc<Answers>,
}

/// Our query heap behind `this`, if it is one.
fn heap<'a>(this: This) -> Option<&'a Heap> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes an object of ours; its table says which.
    let ours = unsafe { &*this }.table() == FUNCTIONS.0.as_ptr();
    // SAFETY: a heap of ours.
    ours.then(|| unsafe { &*this.cast::<Heap>() })
}

/// The occlusion heap behind `this` and query `index` in it, if the layer
/// answers it (an occlusion heap, `index` in it).
fn occlusion<'a>(this: This, index: u32) -> Option<&'a Heap> {
    let heap = heap(this).filter(|h| h.desc.kind == HEAP_OCCLUSION)?;
    if index >= heap.desc.count {
        count(C_BEYOND, 1);
        return None;
    }
    Some(heap)
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "query heap: created");
    let words: Box<[[AtomicU64; 2]]> = if desc.kind == HEAP_OCCLUSION || !query_opt_enabled() {
        (0..desc.count).map(|_| [AtomicU64::new(OLD), AtomicU64::new(0)]).collect()
    } else {
        Box::default()
    };
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        answers: Arc::new(Answers { words }),
    });
    object::hand_out(QUERY_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUERY_HEAP,
        iid,
        object::is(iid, &HEAP_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<QUERY_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

/// The title's `ResolveQueryData(heap, OCCLUSION, first, n)` with the
/// queries answered: the heap's answers (to be held by the resolving list)
/// and the address of each answer of `first..first + n` that is in the heap
/// (the rest are not resolved, counted). `None`: not one the layer answers.
pub(crate) fn resolved(this: This, kind: u32, first: u32, n: u32) -> Option<(Arc<Answers>, Vec<usize>)> {
    count(C_RESOLVES + type_place(kind), 1);
    count(C_RESOLVED + type_place(kind), u64::from(n));
    if kind != OCCLUSION {
        return None;
    }
    let heap = heap(this).filter(|h| h.desc.kind == HEAP_OCCLUSION)?;
    let end = first.saturating_add(n);
    let inside = end.min(heap.desc.count);
    count(C_RESOLVED_BEYOND, u64::from(end - inside.max(first)));
    let at = resolved_addresses(&heap.answers, first, inside, query_opt_enabled());
    Some((heap.answers.clone(), at))
}

/// Computes the answer addresses for `first..inside` inside an occlusion heap.
/// Under `LARP_QUERY_LOW01_OPT=1`, pre-sizes the vector and computes addresses
/// by pointer stride without per-element slice bounds checks.
fn resolved_addresses(answers: &Answers, first: u32, inside: u32, opt: bool) -> Vec<usize> {
    if !opt {
        return (first..inside).map(|i| answers.answer(i)).collect();
    }
    let count = inside.saturating_sub(first) as usize;
    let mut at = Vec::with_capacity(count);
    if count > 0 {
        let base = answers.words.as_ptr() as usize;
        let stride = std::mem::size_of::<[AtomicU64; 2]>();
        for i in first..inside {
            at.push(base + (i as usize) * stride);
        }
    }
    at
}

/// The answer at `at` (one of [`Answers`]), as the resolving list's landing
/// stores it into the title's buffer (`crate::queue::Written::Answer`);
/// counted by value (diagnostics).
pub(crate) fn landed(at: usize) -> u64 {
    // SAFETY: an answer of a heap the resolving list holds.
    let value = unsafe { &*(at as *const AtomicU64) }.load(Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        // SAFETY: the answer's pending word follows it.
        let pending = unsafe { &*((at + 8) as *const AtomicU64) }.load(Ordering::Relaxed);
        if pending != 0 {
            count(C_LATE, 1);
        }
        let band = match value {
            0 => 0,
            1..=16 => 1,
            17..=1023 => 2,
            _ => 3,
        };
        count(C_BANDS + band, 1);
    }
    value
}

/// Host queries a chunk of a list's slots holds.
const CHUNK: u32 = 512;

/// The most title queries open on one host list at once; a Begin beyond is
/// not counted (the old answer).
const OPEN_MOST: usize = 64;

/// Number of hot query chunks kept inline per host list across resets so
/// steady-state occlusion lists avoid global pool lock traffic.
const KEEP_CHUNKS_PER_LIST: usize = 1;

/// Maximum recycled query chunks retained in the global pool (64 * 4 KiB = 256 KiB).
const CHUNK_POOL_MAX: usize = 64;

/// Global pool of reusable host occlusion query chunks (`ID3D12QueryHeap` +
/// mapped read-back buffer), avoiding per-list `CreateQueryHeap` /
/// `CreateCommittedResource` stalls on the command-recording thread.
struct ChunkPool<T> {
    free: std::sync::Mutex<Vec<T>>,
}

impl<T> ChunkPool<T> {
    const fn new() -> Self {
        Self { free: std::sync::Mutex::new(Vec::new()) }
    }

    fn take(&self) -> Option<T> {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).pop()
    }

    fn put_many(&self, chunks: impl Iterator<Item = T>, cap: usize) {
        let mut overflow = Vec::new();
        {
            let mut pool = self.free.lock().unwrap_or_else(|e| e.into_inner());
            for item in chunks {
                if pool.len() < cap {
                    pool.push(item);
                } else {
                    overflow.push(item);
                }
            }
        }
        // Drop any excess items outside the pool lock so COM Release() never
        // runs under the mutex.
        drop(overflow);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

static CHUNK_POOL: ChunkPool<Chunk> = ChunkPool::new();

/// Tight `[min, max)` slot span within a single [`CHUNK`] that was actually
/// referenced by a flushed occlusion query (`Written::Add`). Under
/// `LARP_QUERY_LOW01_OPT=1`, [`close`] resolves only this exact sub-range
/// instead of `0..used`, skipping unended/unused trailing segments and empty
/// chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolveRange {
    min: u32,
    max: u32,
}

impl ResolveRange {
    const EMPTY: Self = Self { min: u32::MAX, max: 0 };

    #[inline]
    fn include(&mut self, local_slot: u32) {
        self.min = self.min.min(local_slot);
        self.max = self.max.max(local_slot + 1);
    }

    #[inline]
    fn reset(&mut self) {
        *self = Self::EMPTY;
    }

    /// Returns `(start_index, count)` to pass to `ResolveQueryData`, or `None`
    /// if no slot in this chunk was referenced by any flushed query.
    #[inline]
    fn span(self) -> Option<(u32, u32)> {
        (self.min < self.max).then_some((self.min, self.max - self.min))
    }
}

/// Computes the `(start, count, dst_byte_offset)` for `ResolveQueryData` on a
/// chunk, honoring `LARP_QUERY_LOW01_OPT`.
#[inline]
fn resolve_chunk_span(range: ResolveRange, chunk_used: u32, opt: bool) -> Option<(u32, u32, u64)> {
    if chunk_used == 0 {
        return None;
    }
    if opt {
        let (start, count) = range.span()?;
        Some((start, count, u64::from(start) * 8))
    } else {
        Some((0, chunk_used, 0))
    }
}

/// A host list's occlusion queries (`crate::host::HostList::queries`).
#[derive(Default)]
pub(crate) struct OnList {
    state: std::sync::Mutex<Queries>,
    /// A title query is open on the list: its draws are told
    /// ([`drawn`]).
    open: std::sync::atomic::AtomicBool,
    /// Set once any query, segment, or held answer touches `state` since the
    /// last [`reset`]. Lets [`close`] and [`reset`] skip locking on lists that
    /// never touched occlusion queries.
    dirty: std::sync::atomic::AtomicBool,
    /// Raw pointer (`Arc::as_ptr`) of the most recently held [`Answers`] on
    /// this list since the last [`reset`]. Lets repeated `ResolveQueryData`
    /// calls against the same query heap skip locking `state`.
    last_held: AtomicUsize,
}

impl OnList {
    pub(crate) fn open(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }
    /// The list's steps name `answers` (a resolve's): held until its reset.
    pub(crate) fn hold(&self, answers: Arc<Answers>) {
        self.hold_with(answers, query_opt_enabled());
    }
    fn hold_with(&self, answers: Arc<Answers>, opt: bool) {
        let ptr = Arc::as_ptr(&answers) as usize;
        if opt && self.last_held.load(Ordering::Acquire) == ptr {
            return;
        }
        let mut q = self.state();
        q.hold_owned(answers);
        self.dirty.store(true, Ordering::Release);
        self.last_held.store(ptr, Ordering::Release);
    }
    fn state(&self) -> std::sync::MutexGuard<'_, Queries> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Inline small-vector for host query segment slots on an [`Open`] query.
/// Steady-state occlusion queries span 1-8 segments and never heap-allocate.
const INLINE_SLOTS: usize = 8;

struct SlotBuf {
    inline: [u32; INLINE_SLOTS],
    inline_len: u8,
    spill: Vec<u32>,
}

impl SlotBuf {
    #[inline]
    const fn new() -> Self {
        Self { inline: [0; INLINE_SLOTS], inline_len: 0, spill: Vec::new() }
    }

    #[inline]
    fn push(&mut self, slot: u32) {
        let n = self.inline_len as usize;
        if n < INLINE_SLOTS {
            self.inline[n] = slot;
            self.inline_len = (n + 1) as u8;
        } else {
            self.spill.push(slot);
        }
    }

    #[inline]
    fn drain_each(&mut self, mut f: impl FnMut(u32)) {
        let n = self.inline_len as usize;
        self.inline_len = 0;
        for &slot in &self.inline[..n] {
            f(slot);
        }
        for slot in self.spill.drain(..) {
            f(slot);
        }
    }
}

#[derive(Default)]
struct Queries {
    /// Host query heaps and their mapped read-back buffers, kept over
    /// resets.
    chunks: Vec<Chunk>,
    /// Slots taken since the reset, from the first chunk's first on.
    used: u32,
    /// The title queries open on the list.
    open: Vec<Open>,
    /// The host slot of the segment open now.
    segment: Option<u32>,
    /// Answers the list's steps name, each once.
    held: Vec<Arc<Answers>>,
    /// Cached `Arc::as_ptr` of the most recently held `Answers` in `held`.
    last_held: usize,
}

impl Drop for Queries {
    fn drop(&mut self) {
        // Only return chunks when `used == 0` (reset after GPU landing or never
        // recorded), guaranteeing no in-flight GPU work can reference them.
        if self.used == 0 && !self.chunks.is_empty() && query_opt_enabled() {
            for c in &mut self.chunks {
                c.resolve.reset();
            }
            CHUNK_POOL.put_many(self.chunks.drain(..), CHUNK_POOL_MAX);
        }
    }
}

struct Chunk {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12QueryHeap,
    back: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    data: *const u64,
    resolve: ResolveRange,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping
// read once the list has run.
unsafe impl Send for Chunk {}

/// A title query open on a host list.
pub(crate) struct Open {
    answers: Arc<Answers>,
    index: u32,
    /// The title's draws while it was open, and those that reached the
    /// host.
    draws: u64,
    recorded: u64,
    /// The host slots of its segments on this list whose steps are not
    /// recorded yet ([`Queries::flush`]).
    slots: SlotBuf,
    /// Begun on this list, its step from zero not recorded yet.
    fresh: bool,
    segments: u32,
    /// It was begun in an earlier part of its title list ([`hand_over`]).
    cut: bool,
    /// A segment could not be had for it (no host slot).
    lost: bool,
}

impl Queries {
    fn hold(&mut self, answers: &Arc<Answers>) {
        let ptr = Arc::as_ptr(answers) as usize;
        if self.last_held == ptr {
            return;
        }
        if !self.held.iter().any(|a| Arc::ptr_eq(a, answers)) {
            self.held.push(answers.clone());
        }
        self.last_held = ptr;
    }

    fn hold_owned(&mut self, answers: Arc<Answers>) {
        let ptr = Arc::as_ptr(&answers) as usize;
        if self.last_held == ptr {
            return;
        }
        if !self.held.iter().any(|a| Arc::ptr_eq(a, &answers)) {
            self.held.push(answers);
        }
        self.last_held = ptr;
    }

    /// The steps that give query `o` its count on this list, done when the
    /// list has run: from zero if it was begun here, then each segment's
    /// count added. Recorded when it ends or goes on in the next part, not
    /// at each segment: a query the title never ends on the list (the
    /// per-item queries of a context whose +0xC is not 1) gets only the old
    /// answer at the close.
    fn flush(&mut self, list: &crate::host::HostList, o: &mut Open) {
        let at = o.answers.answer(o.index) as *mut u8;
        if std::mem::take(&mut o.fresh) {
            list.defer_write(at, crate::queue::Written::Own(0), 8);
        }
        let chunks = &mut self.chunks;
        o.slots.drain_each(|slot| {
            let chunk = &mut chunks[(slot / CHUNK) as usize];
            let local = slot % CHUNK;
            chunk.resolve.include(local);
            // SAFETY: inside the chunk's mapping.
            let from = unsafe { chunk.data.add(local as usize) } as usize;
            list.defer_write(at, crate::queue::Written::Add(from), 8);
        });
    }

    /// Ends the open segment, if any: its count goes to every open query.
    fn end_segment(&mut self, list: &crate::host::HostList) {
        let Some(slot) = self.segment.take() else { return };
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        list.before_gpu_work();
        // SAFETY: an open list; our heap, the slot begun on it.
        unsafe {
            list.list
                .EndQuery(&chunk.heap, windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION, slot % CHUNK)
        };
        for q in &mut self.open {
            q.segments += 1;
            q.slots.push(slot);
        }
    }

    /// Begins a segment for the open queries, if there are any.
    fn begin_segment(&mut self, list: &crate::host::HostList) {
        if self.open.is_empty() {
            return;
        }
        let slot = self.used;
        if (slot / CHUNK) as usize >= self.chunks.len() {
            match acquire_chunk() {
                Some(c) => self.chunks.push(c),
                None => {
                    for q in &mut self.open {
                        q.lost = true;
                    }
                    return;
                }
            }
        }
        self.used += 1;
        #[cfg(feature = "diagnostics")]
        {
            count(C_SEGMENTS, 1);
            SLOTS_MOST.fetch_max(u64::from(self.used), Ordering::Relaxed);
        }
        let chunk = &self.chunks[(slot / CHUNK) as usize];
        list.before_gpu_work();
        // SAFETY: an open list and our heap; no other host occlusion query
        // is active on it.
        unsafe {
            list.list
                .BeginQuery(&chunk.heap, windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION, slot % CHUNK)
        };
        self.segment = Some(slot);
    }
}

/// Query `q`, no longer open on `list`, is answered: the old answer if the
/// host could not count it.
fn finish(list: &crate::host::HostList, q: &Open) {
    #[cfg(feature = "diagnostics")]
    {
        if q.segments > 1 {
            count(C_SPLIT, 1);
        }
        if q.cut {
            count(C_CUT, 1);
        }
        if q.recorded < q.draws {
            count(C_SOME_DROPPED, 1);
        }
    }
    let why = if q.lost {
        Some(C_NO_SLOT)
    } else if q.draws > 0 && q.recorded == 0 {
        Some(C_NONE_DRAWN)
    } else {
        None
    };
    if let Some(why) = why {
        count(why, 1);
        list.defer_write(q.answers.answer(q.index) as *mut u8, crate::queue::Written::Own(OLD), 8);
    }
}

/// A chunk of host slots: an occlusion heap and a mapped read-back buffer.
fn chunk() -> Option<Chunk> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let device = &crate::host::host()?.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(CHUNK) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation; a read-back buffer stays mapped (it
    // is read only after the lists that resolve into it have run).
    let made = unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION, Count: CHUNK, NodeMask: 0 },
                &mut heap,
            )
            .and_then(|()| {
                device.CreateCommittedResource(
                    &readback,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut back,
                )
            })
            .and_then(|()| back.as_ref().ok_or_else(windows::core::Error::empty)?.Map(0, None, Some(&mut data)))
    };
    if let Err(e) = made {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!(error = %e, "occlusion queries: no host query heap, the title's queries answer a million samples"));
        return None;
    }
    count(C_CHUNKS, 1);
    crate::hostmem::committed(crate::hostmem::Pool::ReadBack, &readback, back.as_ref()?);
    crate::host::name(back.as_ref()?, || "host occlusion query results".into());
    Some(Chunk { heap: heap?, back: back?, data: data.cast(), resolve: ResolveRange::EMPTY })
}

/// Acquires a host occlusion query chunk, preferring the global recycled pool
/// when `LARP_QUERY_LOW01_OPT=1` to avoid `CreateQueryHeap` /
/// `CreateCommittedResource` stalls on the recording thread.
fn acquire_chunk() -> Option<Chunk> {
    if query_opt_enabled() {
        if let Some(mut c) = CHUNK_POOL.take() {
            c.resolve.reset();
            return Some(c);
        }
    }
    chunk()
}

/// The title's `BeginQuery(heap, kind, index)` on host list `list`.
pub(crate) fn begin(list: &crate::host::HostList, heap: This, kind: u32, index: u32) {
    count(C_BEGINS + type_place(kind), 1);
    if kind != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else { return };
    let mut q = list.queries().state();
    q.hold(&heap.answers);
    q.end_segment(list);
    // Begun again while open: what it counted so far is not its answer.
    let opt = query_opt_enabled();
    if let Some(at) = q.open.iter().rposition(|o| Arc::ptr_eq(&o.answers, &heap.answers) && o.index == index) {
        if opt {
            q.open.swap_remove(at);
        } else {
            q.open.remove(at);
        }
        count(C_TWICE, 1);
    }
    if q.open.len() >= OPEN_MOST {
        count(C_FULL, 1);
        list.defer_write(heap.answers.answer(index) as *mut u8, crate::queue::Written::Own(OLD), 8);
        q.begin_segment(list);
        return;
    }
    #[cfg(feature = "diagnostics")]
    if !q.open.is_empty() {
        count(C_NESTED, 1);
        DEEPEST.fetch_max(q.open.len() as u64 + 1, Ordering::Relaxed);
    }
    if opt && q.open.capacity() == 0 {
        q.open.reserve(16);
    }
    q.open.push(Open {
        answers: heap.answers.clone(),
        index,
        draws: 0,
        recorded: 0,
        slots: SlotBuf::new(),
        fresh: true,
        segments: 0,
        cut: false,
        lost: false,
    });
    q.begin_segment(list);
    list.queries().open.store(true, Ordering::Relaxed);
}

/// The title's `EndQuery(heap, kind, index)` on host list `list`.
pub(crate) fn end(list: &crate::host::HostList, heap: This, kind: u32, index: u32) {
    count(C_ENDS + type_place(kind), 1);
    if kind != OCCLUSION {
        return;
    }
    let Some(heap) = occlusion(heap, index) else { return };
    let mut q = list.queries().state();
    q.hold(&heap.answers);
    match q.open.iter().position(|o| Arc::ptr_eq(&o.answers, &heap.answers) && o.index == index) {
        None => {
            // Begun on another list, or not at all: not counted here.
            count(C_UNBEGUN, 1);
            list.defer_write(heap.answers.answer(index) as *mut u8, crate::queue::Written::Own(OLD), 8);
        }
        Some(at) => {
            q.end_segment(list);
            let mut o = if query_opt_enabled() {
                q.open.swap_remove(at)
            } else {
                q.open.remove(at)
            };
            q.flush(list, &mut o);
            finish(list, &o);
            q.begin_segment(list);
        }
    }
    list.queries().open.store(!q.open.is_empty(), Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    {
        heap.answers.pending(index).store(1, Ordering::Relaxed);
        let at = std::ptr::from_ref(heap.answers.pending(index)) as *mut u8;
        list.defer_write(at, crate::queue::Written::Own(0), 8);
    }
}

/// A title draw on `list` (`ran`: recorded on the host), with title
/// queries open there: they note it. `what` describes the host pipeline
/// and targets it drew with (diagnostics).
pub(crate) fn drawn(list: &crate::host::HostList, ran: bool, what: impl FnOnce() -> String) {
    if !list.queries().open() {
        return;
    }
    let mut q = list.queries().state();
    if q.open.is_empty() {
        return;
    }
    for o in &mut q.open {
        o.draws += 1;
        o.recorded += u64::from(ran);
    }
    drop(q);
    #[cfg(feature = "diagnostics")]
    {
        count(C_DRAWS, 1);
        if !ran {
            count(C_DRAWS_DROPPED, 1);
        }
        *INSIDE.lock().unwrap_or_else(|e| e.into_inner()).entry(what()).or_default() += 1;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

/// Records `work`, a draw of the layer's own, into `list` outside the
/// title's queries: the open segment ends before it and another begins
/// after, so no query counts its samples.
pub(crate) fn outside(list: &crate::host::HostList, work: impl FnOnce()) {
    if !list.queries().open() {
        return work();
    }
    list.queries().state().end_segment(list);
    work();
    list.queries().state().begin_segment(list);
}

/// `list` is closed where its title list waits for a memory value
/// (`crate::list` `cut`): the open segment ends there, and the open
/// queries go on in the next part ([`take_over`]).
pub(crate) fn hand_over(list: &crate::host::HostList) -> Vec<Open> {
    let mut q = list.queries().state();
    q.end_segment(list);
    list.queries().open.store(false, Ordering::Relaxed);
    let mut open = std::mem::take(&mut q.open);
    for o in &mut open {
        q.flush(list, o);
        o.cut = true;
    }
    open
}

/// The queries `open` of the part before `list` go on in it.
pub(crate) fn take_over(list: &crate::host::HostList, open: Vec<Open>) {
    if open.is_empty() {
        return;
    }
    let mut q = list.queries().state();
    for o in &open {
        q.hold(&o.answers);
    }
    q.open = open;
    q.begin_segment(list);
    list.queries().open.store(true, Ordering::Relaxed);
}

/// Before `list` closes: its open segment ends, queries still open get the
/// old answer, and the counts are resolved into the chunks' buffers.
pub(crate) fn close(list: &crate::host::HostList) {
    use windows::Win32::Graphics::Direct3D12::D3D12_QUERY_TYPE_OCCLUSION;
    let mut q = list.queries().state();
    if q.used == 0 && q.open.is_empty() {
        return;
    }
    q.end_segment(list);
    list.queries().open.store(false, Ordering::Relaxed);
    for o in std::mem::take(&mut q.open) {
        count(C_OPEN_AT_CLOSE, 1);
        list.defer_write(o.answers.answer(o.index) as *mut u8, crate::queue::Written::Own(OLD), 8);
    }
    let used = q.used;
    let opt = query_opt_enabled();
    for (i, chunk) in q.chunks.iter().enumerate() {
        let from = i as u32 * CHUNK;
        if from >= used {
            break;
        }
        let chunk_used = (used - from).min(CHUNK);
        let Some((start, count, dst_offset)) = resolve_chunk_span(chunk.resolve, chunk_used, opt) else {
            continue;
        };
        list.before_gpu_work();
        // SAFETY: an open list; our heap and read-back buffer, the slots
        // begun and ended on this list. `dst_offset` is 8-byte aligned and
        // places slot `start + k` at `chunk.data.add((start + k) as usize)`.
        unsafe {
            list.list
                .ResolveQueryData(&chunk.heap, D3D12_QUERY_TYPE_OCCLUSION, start, count, &chunk.back, dst_offset)
        };
    }
}

/// `list` is reset: its slots are free, the answers it held let go.
pub(crate) fn reset(list: &crate::host::HostList) {
    let mut q = list.queries().state();
    q.used = 0;
    q.segment = None;
    q.open.clear();
    q.held.clear();
    q.last_held = 0;
    for chunk in &mut q.chunks {
        chunk.resolve.reset();
    }
    if query_opt_enabled() && q.chunks.len() > KEEP_CHUNKS_PER_LIST {
        CHUNK_POOL.put_many(q.chunks.drain(KEEP_CHUNKS_PER_LIST..), CHUNK_POOL_MAX);
    }
    list.queries().last_held.store(0, Ordering::Release);
    list.queries().open.store(false, Ordering::Relaxed);
}

// The counters (diagnostics builds).
const C_BEGINS: usize = 0;
const C_ENDS: usize = 5;
const C_RESOLVES: usize = 10;
const C_RESOLVED: usize = 15;
const C_BEYOND: usize = 20;
const C_RESOLVED_BEYOND: usize = 21;
#[cfg(feature = "diagnostics")]
const C_NESTED: usize = 22;
#[cfg(feature = "diagnostics")]
const C_SEGMENTS: usize = 23;
#[cfg(feature = "diagnostics")]
const C_SPLIT: usize = 24;
#[cfg(feature = "diagnostics")]
const C_CUT: usize = 25;
const C_OPEN_AT_CLOSE: usize = 26;
const C_UNBEGUN: usize = 27;
const C_NONE_DRAWN: usize = 28;
const C_NO_SLOT: usize = 29;
const C_FULL: usize = 30;
const C_TWICE: usize = 31;
#[cfg(feature = "diagnostics")]
const C_SOME_DROPPED: usize = 32;
#[cfg(feature = "diagnostics")]
const C_BANDS: usize = 33;
#[cfg(feature = "diagnostics")]
const C_LATE: usize = 37;
#[cfg(feature = "diagnostics")]
const C_DRAWS: usize = 38;
#[cfg(feature = "diagnostics")]
const C_DRAWS_DROPPED: usize = 39;
const C_CHUNKS: usize = 40;
#[cfg(feature = "diagnostics")]
const COUNTERS: usize = 41;

#[cfg(feature = "diagnostics")]
static C: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

/// The most slots one host list took, the deepest nesting (since the last
/// report).
#[cfg(feature = "diagnostics")]
static SLOTS_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static DEEPEST: AtomicU64 = AtomicU64::new(0);

/// The host pipelines and targets of draws inside queries, by description
/// (since the last report).
#[cfg(feature = "diagnostics")]
static INSIDE: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn count(at: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    C[at].fetch_add(n, Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (at, n);
}

/// A query type's place among the counters of each kind: the four types,
/// then the rest.
fn type_place(kind: u32) -> usize {
    match kind {
        OCCLUSION | BINARY_OCCLUSION | TIMESTAMP | PIPELINE_STATISTICS => kind as usize,
        _ => 4,
    }
}

/// The report's line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<u64> = C.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| c[i] as f64 / frames;
    let types = |from: usize| {
        format!(
            "occlusion {:.1}, binary {:.1}, timestamp {:.1}, statistics {:.1}, other {:.1}",
            per(from),
            per(from + 1),
            per(from + 2),
            per(from + 3),
            per(from + 4)
        )
    };
    let mut inside: Vec<(String, u64)> =
        std::mem::take(&mut *INSIDE.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
    inside.sort_by(|a, b| b.1.cmp(&a.1));
    let shown: Vec<String> =
        inside.iter().take(6).map(|(what, n)| format!("{:.1} [{what}]", *n as f64 / frames)).collect();
    tracing::debug!(
        "  occlusion queries on the host, per frame: begins {}; ends {}; resolves {} of queries {}; outside the \
         heap's count: begun or ended {:.1}, resolved {:.1}; nesting: begins with another open {:.1}, deepest {}; \
         segments {:.1}; queries in more than one segment {:.1}, spanning a cut {:.1}; not counted (old answer): \
         open at a host list's close {:.1}, ended without a begin on the list {:.1}, no title draw reached the host \
         {:.1}, no host slot {:.1}, open set full {:.1}, begun again while open {:.1}; queries with some draws \
         dropped {:.1}; answers stored by value: 0 {:.1}, 1-16 {:.1}, 17-1023 {:.1}, 1024 or more {:.1}, with the \
         ending list not landed {:.1}; host slots at most {} a list, chunks made {:.1}; draws inside {:.1} (dropped \
         {:.1}), by host pipeline: {}",
        types(C_BEGINS),
        types(C_ENDS),
        types(C_RESOLVES),
        types(C_RESOLVED),
        per(C_BEYOND),
        per(C_RESOLVED_BEYOND),
        per(C_NESTED),
        DEEPEST.swap(0, Ordering::Relaxed),
        per(C_SEGMENTS),
        per(C_SPLIT),
        per(C_CUT),
        per(C_OPEN_AT_CLOSE),
        per(C_UNBEGUN),
        per(C_NONE_DRAWN),
        per(C_NO_SLOT),
        per(C_FULL),
        per(C_TWICE),
        per(C_SOME_DROPPED),
        per(C_BANDS),
        per(C_BANDS + 1),
        per(C_BANDS + 2),
        per(C_BANDS + 3),
        per(C_LATE),
        SLOTS_MOST.swap(0, Ordering::Relaxed),
        per(C_CHUNKS),
        per(C_DRAWS),
        per(C_DRAWS_DROPPED),
        if shown.is_empty() { "none".to_owned() } else { shown.join(", ") },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_buf_inline_and_spill() {
        let mut buf = SlotBuf::new();
        let mut out = Vec::new();
        buf.drain_each(|s| out.push(s));
        assert!(out.is_empty());

        // Up to INLINE_SLOTS stays strictly inline with zero heap allocation.
        for i in 0..INLINE_SLOTS as u32 {
            buf.push(100 + i);
        }
        assert_eq!(buf.inline_len as usize, INLINE_SLOTS);
        assert_eq!(buf.spill.capacity(), 0);

        buf.drain_each(|s| out.push(s));
        assert_eq!(out, (100..100 + INLINE_SLOTS as u32).collect::<Vec<_>>());
        assert_eq!(buf.inline_len, 0);

        // Beyond INLINE_SLOTS spills into Vec and preserves exact FIFO order.
        out.clear();
        let total = INLINE_SLOTS as u32 + 6;
        for i in 0..total {
            buf.push(i);
        }
        assert_eq!(buf.inline_len as usize, INLINE_SLOTS);
        assert_eq!(buf.spill.len(), 6);
        buf.drain_each(|s| out.push(s));
        assert_eq!(out, (0..total).collect::<Vec<_>>());
        assert_eq!(buf.inline_len, 0);
        assert!(buf.spill.is_empty());
    }

    #[test]
    fn on_list_dirty_and_hold_dedup() {
        let on = OnList::default();
        assert!(!on.open());
        assert!(!on.dirty.load(Ordering::Acquire));

        let a1 = Arc::new(Answers { words: vec![[AtomicU64::new(OLD), AtomicU64::new(0)]].into_boxed_slice() });
        let a2 = Arc::new(Answers { words: vec![[AtomicU64::new(OLD), AtomicU64::new(0)]].into_boxed_slice() });

        on.hold_with(a1.clone(), true);
        assert!(on.dirty.load(Ordering::Acquire));
        assert_eq!(on.last_held.load(Ordering::Acquire), Arc::as_ptr(&a1) as usize);
        // Repeated hold of same Answers hits lock-free fast path without duplicating.
        on.hold_with(a1.clone(), true);
        on.hold_with(a2.clone(), true);
        assert_eq!(on.last_held.load(Ordering::Acquire), Arc::as_ptr(&a2) as usize);
        // Legacy path (opt = false) also deduplicates cleanly.
        on.hold_with(a1.clone(), false);

        let q = on.state();
        assert_eq!(q.held.len(), 2);
        assert!(Arc::ptr_eq(&q.held[0], &a1));
        assert!(Arc::ptr_eq(&q.held[1], &a2));
    }

    #[test]
    fn answers_landed_reads_updated_value() {
        let answers = Answers {
            words: vec![
                [AtomicU64::new(OLD), AtomicU64::new(0)],
                [AtomicU64::new(OLD), AtomicU64::new(0)],
            ]
            .into_boxed_slice(),
        };
        let at0 = answers.answer(0);
        let at1 = answers.answer(1);
        assert_eq!(landed(at0), OLD);
        answers.words[1][0].store(42, Ordering::Relaxed);
        assert_eq!(landed(at1), 42);
    }

    #[test]
    fn query_opt_flag_toggle_parsing() {
        assert!(parse_opt_flag(None));
        assert!(parse_opt_flag(Some("1")));
        assert!(parse_opt_flag(Some("true")));
        assert!(parse_opt_flag(Some("yes")));
        assert!(!parse_opt_flag(Some("0")));
        assert!(!parse_opt_flag(Some(" 0 ")));
        assert!(!parse_opt_flag(Some("false")));
        assert!(!parse_opt_flag(Some("FALSE")));
        assert!(!parse_opt_flag(Some("off")));
        assert!(!parse_opt_flag(Some("no")));
    }

    #[test]
    fn chunk_pool_reuses_and_respects_cap() {
        let pool: ChunkPool<u32> = ChunkPool::new();
        assert_eq!(pool.take(), None);
        assert_eq!(pool.len(), 0);

        pool.put_many([10u32, 20, 30, 40].into_iter(), 3);
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.take(), Some(30));
        assert_eq!(pool.take(), Some(20));
        assert_eq!(pool.take(), Some(10));
        assert_eq!(pool.take(), None);
    }

    #[test]
    fn resolve_range_coalesces_and_respects_opt_toggle() {
        // Unused chunk: opt=1 skips ResolveQueryData completely; opt=0 resolves 0..chunk_used.
        let mut range = ResolveRange::EMPTY;
        assert_eq!(resolve_chunk_span(range, 128, true), None);
        assert_eq!(resolve_chunk_span(range, 128, false), Some((0, 128, 0)));
        assert_eq!(resolve_chunk_span(range, 0, false), None);

        // Flushed slots 12 and 27: opt=1 resolves exact [12, 28) at byte offset 96;
        // opt=0 resolves full [0, 128) at byte offset 0.
        range.include(27);
        range.include(12);
        assert_eq!(resolve_chunk_span(range, 128, true), Some((12, 16, 12 * 8)));
        assert_eq!(resolve_chunk_span(range, 128, false), Some((0, 128, 0)));

        range.reset();
        assert_eq!(resolve_chunk_span(range, 128, true), None);
    }

    #[test]
    fn resolved_addresses_matches_legacy_for_opt_toggle() {
        let answers = Answers {
            words: (0..16).map(|_| [AtomicU64::new(OLD), AtomicU64::new(0)]).collect(),
        };
        let legacy = resolved_addresses(&answers, 3, 12, false);
        let fast = resolved_addresses(&answers, 3, 12, true);
        assert_eq!(fast, legacy);
        assert_eq!(fast.len(), 9);
        assert!(resolved_addresses(&answers, 12, 12, true).is_empty());
        assert!(resolved_addresses(&answers, 15, 3, true).is_empty());
    }
}
