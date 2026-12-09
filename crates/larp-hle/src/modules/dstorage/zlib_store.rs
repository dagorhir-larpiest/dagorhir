//! Isolated decoded-result cache for pure-ZLIB DirectStorage file requests
//! (`LARP_DSTORAGE_CACHE_ZLIB=1`, default OFF).
//!
//! Stored in `<cache_dir>/dstorage-zlib` (`data.bin` + `index.bin`), completely
//! separate from `<cache_dir>/dstorage` (BCPACK store) so toggling or filling
//! this cache never evicts or invalidates BCPack entries.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::OpenOptions;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::io::Write;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::time::Instant;

use super::store::FileId;
use super::{BCPACK, MEMORY_SOURCE, Request, ZLIB};

const MAGIC: &[u8; 16] = b"larp dszlib\0\0\0\0\0";
const FORMAT: u32 = 1;
const HEADER: u64 = 20; // 16-byte magic + 4-byte format
const KEY: usize = 48;
/// Key (48) + offset (8) + path_len (4) + len (4) + data_crc (4) + own_crc (4) = 72 bytes.
const INDEX_RECORD: usize = KEY + 8 + 4 + 4 + 4 + 4;
const RECORD_MAGIC: u32 = u32::from_le_bytes(*b"LDSZ");
const RECORD_HEAD: usize = 4 + 4 + KEY;
const QUEUE_BYTES: u64 = 256 << 20;
const DEFAULT_CAP_GB: u64 = 8;
const DEFAULT_SCRATCH_RETAIN_MB: usize = 64;
const INDEX_CHUNK_RECORDS: usize = 910;

const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;
const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const SECTOR: usize = 4096;

const OFF: u8 = 0;
const LOADING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;

static STATE: AtomicU8 = AtomicU8::new(OFF);
static WRITING: AtomicBool = AtomicBool::new(true);
static PENDING: AtomicU64 = AtomicU64::new(0);

static HITS: AtomicU64 = AtomicU64::new(0);
static DIRECT_HITS: AtomicU64 = AtomicU64::new(0);
static HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MAX_HIT_BYTES: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static STORED: AtomicU64 = AtomicU64::new(0);
static STORED_BYTES: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static DATA_END: AtomicU64 = AtomicU64::new(0);
static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);
static LAST_LOG_TOTAL: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_DSTORAGE_CACHE_ZLIB").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
        })
    })
}

#[inline]
pub(crate) const fn fast_read_enabled() -> bool {
    true
}

#[inline]
pub(crate) const fn unbuffered_enabled() -> bool {
    true
}

#[inline]
const fn scratch_retain_cap() -> usize {
    DEFAULT_SCRATCH_RETAIN_MB << 20
}

const fn cap_bytes() -> u64 {
    DEFAULT_CAP_GB << 30
}

#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key([u8; KEY]);

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        for chunk in self.0.chunks_exact(8) {
            state.write_u64(u64::from_le_bytes(chunk.try_into().unwrap_or_default()));
        }
    }
}

impl Key {
    fn of(file: &FileId, request: &Request) -> Key {
        let mut key = [0u8; KEY];
        let decoding = request.options & (ZLIB | BCPACK);
        let intermediate = if decoding & ZLIB != 0 { request.intermediate_size } else { 0 };
        let words = [file.path_hash, file.size, file.time, request.offset];
        for (i, w) in words.iter().enumerate() {
            key[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let small = [request.source_size, intermediate, request.destination_size, decoding as u32];
        for (i, w) in small.iter().enumerate() {
            key[32 + i * 4..36 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        Key(key)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Loc {
    offset: u64,
    path_len: u32,
    len: u32,
    crc: u32,
}

impl Loc {
    fn record_len(&self) -> u64 {
        RECORD_HEAD as u64 + u64::from(self.path_len) + u64::from(self.len)
    }

    #[inline]
    fn payload_offset(&self) -> u64 {
        self.offset + RECORD_HEAD as u64 + u64::from(self.path_len)
    }
}

type IndexMap = HashMap<Key, Loc, BuildHasherDefault<KeyHasher>>;

struct Entry {
    key: Key,
    path: Box<str>,
    bytes: Kept,
}

struct Store {
    data: PathBuf,
    cap: u64,
    index: RwLock<IndexMap>,
    queue: Mutex<VecDeque<Entry>>,
    wake: Condvar,
}

static STORE: OnceLock<Store> = OnceLock::new();

fn start_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn maybe_log_summary() {
    let now = start_ms();
    let prev_ms = LAST_LOG_MS.load(Relaxed);
    if now.saturating_sub(prev_ms) < 5_000 {
        return;
    }
    let hits = HITS.load(Relaxed);
    let misses = MISSES.load(Relaxed);
    let total = hits.saturating_add(misses);
    if total == 0 || total == LAST_LOG_TOTAL.load(Relaxed) {
        return;
    }
    if LAST_LOG_MS.compare_exchange(prev_ms, now, Relaxed, Relaxed).is_ok() {
        LAST_LOG_TOTAL.store(total, Relaxed);
        tracing::info!(
            hits,
            direct_hits = DIRECT_HITS.load(Relaxed),
            hit_mb = HIT_BYTES.load(Relaxed) >> 20,
            max_hit_kb = MAX_HIT_BYTES.load(Relaxed) >> 10,
            misses,
            stored = STORED.load(Relaxed),
            stored_mb = STORED_BYTES.load(Relaxed) >> 20,
            dropped = DROPPED.load(Relaxed),
            entries = ENTRIES.load(Relaxed),
            data_mb = DATA_END.load(Relaxed) >> 20,
            "dstorage-zlib: summary"
        );
    }
}

#[inline]
fn sector_align_range(offset: u64, len: usize) -> (u64, usize, usize) {
    let mask = SECTOR as u64 - 1;
    let aligned_off = offset & !mask;
    let lead = (offset - aligned_off) as usize;
    let end_needed = lead.saturating_add(len);
    let aligned_len = (end_needed.saturating_add(SECTOR - 1)) & !(SECTOR - 1);
    (aligned_off, lead, aligned_len)
}

fn read_unbuffered_at(
    file: &std::fs::File,
    buf: &mut [u8],
    aligned_off: u64,
    min_bytes: usize,
) -> std::io::Result<usize> {
    let mut done = 0usize;
    while done < min_bytes {
        let remaining = &mut buf[done..];
        match file.seek_read(remaining, aligned_off + done as u64)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                done += n;
                if done < min_bytes && (n & (SECTOR - 1)) != 0 {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
    }
    Ok(done)
}

fn read_all_at(file: &std::fs::File, mut out: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !out.is_empty() {
        match file.seek_read(out, at)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => {
                out = &mut out[n..];
                at += n as u64;
            }
        }
    }
    Ok(())
}

fn header_bytes() -> [u8; HEADER as usize] {
    let mut h = [0u8; HEADER as usize];
    h[..16].copy_from_slice(MAGIC);
    h[16..20].copy_from_slice(&FORMAT.to_le_bytes());
    h
}


fn open_or_reset(path: &Path) -> std::io::Result<(std::fs::File, u64, bool)> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)?;
    let expected = header_bytes();
    let len = file.metadata()?.len();
    if len >= HEADER {
        let mut got = [0u8; HEADER as usize];
        if read_all_at(&file, &mut got, 0).is_ok() && got == expected {
            return Ok((file, len, false));
        }
    }
    file.set_len(0)?;
    file.seek_write(&expected, 0)?;
    file.flush()?;
    Ok((file, HEADER, true))
}

fn load_index(
    index_file: &std::fs::File,
    index_len: u64,
    data_len: u64,
) -> (IndexMap, u64, u64) {
    let mut map = IndexMap::default();
    let mut valid_data_end = HEADER;
    let mut valid_index_end = HEADER;
    let total_records = index_len.saturating_sub(HEADER) / INDEX_RECORD as u64;
    map.reserve(total_records as usize);
    let mut buf = vec![0u8; INDEX_CHUNK_RECORDS * INDEX_RECORD];
    let mut pos = HEADER;
    while pos + INDEX_RECORD as u64 <= index_len {
        let avail = (index_len - pos) as usize;
        let to_read = (avail / INDEX_RECORD).min(INDEX_CHUNK_RECORDS) * INDEX_RECORD;
        if to_read == 0 {
            break;
        }
        if read_all_at(index_file, &mut buf[..to_read], pos).is_err() {
            break;
        }
        let mut chunk_pos = pos;
        for rec in buf[..to_read].chunks_exact(INDEX_RECORD) {
            let own_crc = u32::from_le_bytes(rec[INDEX_RECORD - 4..].try_into().unwrap_or_default());
            if zlib_rs::crc32::crc32(0, &rec[..INDEX_RECORD - 4]) != own_crc {
                break;
            }
            let mut key = [0u8; KEY];
            key.copy_from_slice(&rec[..KEY]);
            let offset = u64::from_le_bytes(rec[KEY..KEY + 8].try_into().unwrap_or_default());
            let path_len = u32::from_le_bytes(rec[KEY + 8..KEY + 12].try_into().unwrap_or_default());
            let len = u32::from_le_bytes(rec[KEY + 12..KEY + 16].try_into().unwrap_or_default());
            let crc = u32::from_le_bytes(rec[KEY + 16..KEY + 20].try_into().unwrap_or_default());
            let loc = Loc { offset, path_len, len, crc };
            let rec_end = offset.saturating_add(loc.record_len());
            if offset < HEADER || rec_end > data_len {
                break;
            }
            map.insert(Key(key), loc);
            valid_data_end = valid_data_end.max(rec_end);
            chunk_pos += INDEX_RECORD as u64;
            valid_index_end = chunk_pos;
        }
        if chunk_pos < pos + to_read as u64 {
            break;
        }
        pos = chunk_pos;
    }
    (map, valid_data_end, valid_index_end)
}

/// Opens the sibling `dstorage-zlib` store beside `bcpack_dir` when
/// `LARP_DSTORAGE_CACHE_ZLIB=1`. No-op when disabled.
pub(crate) fn open(bcpack_dir: &Path) {
    if !enabled() {
        return;
    }
    if STATE.compare_exchange(OFF, LOADING, AcqRelOrRelease(), Relaxed).is_err() {
        return;
    }
    let dir = bcpack_dir.parent().unwrap_or(bcpack_dir).join("dstorage-zlib");
    let cap = cap_bytes();
    let _ = STORE.set(Store {
        data: dir.join("data.bin"),
        cap,
        index: RwLock::new(IndexMap::default()),
        queue: Mutex::new(VecDeque::new()),
        wake: Condvar::new(),
    });
    let spawned = std::thread::Builder::new()
        .name("dstorage-zlib".into())
        .spawn(move || writer_thread(dir, cap));
    if let Err(error) = spawned {
        tracing::warn!(%error, "dstorage-zlib: failed to spawn writer thread");
        STATE.store(FAILED, Release);
    }
}

#[inline]
const fn AcqRelOrRelease() -> std::sync::atomic::Ordering {
    std::sync::atomic::Ordering::AcqRel
}

fn writer_thread(dir: PathBuf, cap: u64) {
    if let Err(error) = std::fs::create_dir_all(&dir) {
        tracing::warn!(%error, dir = %dir.display(), "dstorage-zlib: create_dir_all failed");
        STATE.store(FAILED, Release);
        return;
    }
    let (data_file, data_len, data_reset) = match open_or_reset(&dir.join("data.bin")) {
        Ok(v) => v,
        Err(error) => {
            tracing::warn!(%error, "dstorage-zlib: open data.bin failed");
            STATE.store(FAILED, Release);
            return;
        }
    };
    let (index_file, index_len, index_reset) = match open_or_reset(&dir.join("index.bin")) {
        Ok(v) => v,
        Err(error) => {
            tracing::warn!(%error, "dstorage-zlib: open index.bin failed");
            STATE.store(FAILED, Release);
            return;
        }
    };
    let (mut data_end, mut index_end) = if data_reset || index_reset {
        let _ = data_file.set_len(HEADER);
        let _ = index_file.set_len(HEADER);
        (HEADER, HEADER)
    } else {
        let (map, d_end, i_end) = load_index(&index_file, index_len, data_len);
        if d_end < data_len {
            let _ = data_file.set_len(d_end);
        }
        if i_end < index_len {
            let _ = index_file.set_len(i_end);
        }
        let entries = map.len() as u64;
        if let Some(store) = STORE.get() {
            *store.index.write().unwrap_or_else(|e| e.into_inner()) = map;
        }
        ENTRIES.store(entries, Relaxed);
        (d_end, i_end)
    };
    DATA_END.store(data_end, Relaxed);
    if data_end >= cap {
        WRITING.store(false, Release);
    }
    STATE.store(READY, Release);
    tracing::info!(
        enabled = true,
        readonly = false,
        fast_read = fast_read_enabled(),
        unbuffered = unbuffered_enabled(),
        dir = %dir.display(),
        entries = ENTRIES.load(Relaxed),
        data_mb = data_end >> 20,
        cap_gb = cap >> 30,
        "dstorage-zlib: ready"
    );

    let Some(store) = STORE.get() else {
        return;
    };
    let mut rec_buf: Vec<u8> = Vec::with_capacity(64 << 10);
    loop {
        let entry = {
            let mut q = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(e) = q.pop_front() {
                    break e;
                }
                q = store.wake.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        if !WRITING.load(Acquire) {
            continue;
        }
        if store.index.read().unwrap_or_else(|e| e.into_inner()).contains_key(&entry.key) {
            continue;
        }
        let path_bytes = entry.path.as_bytes();
        let payload = &entry.bytes.0;
        let Ok(path_len) = u32::try_from(path_bytes.len()) else { continue };
        let Ok(len) = u32::try_from(payload.len()) else { continue };
        let rec_len = RECORD_HEAD as u64 + u64::from(path_len) + u64::from(len);
        if data_end.saturating_add(rec_len) > store.cap {
            WRITING.store(false, Release);
            let mut q = store.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.clear();
            tracing::info!(data_mb = data_end >> 20, cap_gb = store.cap >> 30, "dstorage-zlib: cap reached");
            continue;
        }

        let crc = zlib_rs::crc32::crc32(0, payload);
        rec_buf.clear();
        rec_buf.reserve(RECORD_HEAD + path_bytes.len());
        rec_buf.extend_from_slice(&RECORD_MAGIC.to_le_bytes());
        rec_buf.extend_from_slice(&path_len.to_le_bytes());
        rec_buf.extend_from_slice(&entry.key.0);
        rec_buf.extend_from_slice(path_bytes);

        let write_ok = (|| -> std::io::Result<()> {
            let mut off = data_end;
            let mut rem = &rec_buf[..];
            while !rem.is_empty() {
                let n = data_file.seek_write(rem, off)?;
                rem = &rem[n..];
                off += n as u64;
            }
            let mut pay = &payload[..];
            while !pay.is_empty() {
                let n = data_file.seek_write(pay, off)?;
                pay = &pay[n..];
                off += n as u64;
            }
            let mut idx = [0u8; INDEX_RECORD];
            idx[..KEY].copy_from_slice(&entry.key.0);
            idx[KEY..KEY + 8].copy_from_slice(&data_end.to_le_bytes());
            idx[KEY + 8..KEY + 12].copy_from_slice(&path_len.to_le_bytes());
            idx[KEY + 12..KEY + 16].copy_from_slice(&len.to_le_bytes());
            idx[KEY + 16..KEY + 20].copy_from_slice(&crc.to_le_bytes());
            let own_crc = zlib_rs::crc32::crc32(0, &idx[..INDEX_RECORD - 4]);
            idx[INDEX_RECORD - 4..].copy_from_slice(&own_crc.to_le_bytes());
            let mut ioff = index_end;
            let mut irem = &idx[..];
            while !irem.is_empty() {
                let n = index_file.seek_write(irem, ioff)?;
                irem = &irem[n..];
                ioff += n as u64;
            }
            Ok(())
        })();
        if let Err(error) = write_ok {
            tracing::warn!(%error, "dstorage-zlib: write failed; stopping further stores");
            WRITING.store(false, Release);
            store.queue.lock().unwrap_or_else(|e| e.into_inner()).clear();
            continue;
        }
        let loc = Loc {
            offset: data_end,
            path_len,
            len,
            crc,
        };
        data_end += rec_len;
        index_end += INDEX_RECORD as u64;
        DATA_END.store(data_end, Relaxed);
        STORED.fetch_add(1, Relaxed);
        STORED_BYTES.fetch_add(u64::from(len), Relaxed);
        let mut map = store.index.write().unwrap_or_else(|e| e.into_inner());
        if map.insert(entry.key, loc).is_none() {
            ENTRIES.fetch_add(1, Relaxed);
        }
    }
}

pub(crate) struct Wanted<'a> {
    key: Key,
    file: &'a FileId,
}

pub(crate) fn wanted<'a>(request: &Request, file: Option<&'a FileId>) -> Option<Wanted<'a>> {
    if !enabled() {
        return None;
    }
    if request.options & BCPACK != 0 || request.options & ZLIB == 0 {
        return None;
    }
    match STATE.load(Acquire) {
        LOADING | READY => {}
        _ => return None,
    }
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    let file = file?;
    Some(Wanted {
        key: Key::of(file, request),
        file,
    })
}

struct AlignedBuf {
    ptr: *mut u8,
    cap: usize,
}

impl AlignedBuf {
    const fn new() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            cap: 0,
        }
    }

    fn ensure(&mut self, needed: usize) -> Option<&mut [u8]> {
        if needed == 0 {
            return Some(&mut []);
        }
        let rounded = needed.checked_add(SECTOR - 1)? & !(SECTOR - 1);
        if self.cap < rounded {
            self.free();
            let layout = std::alloc::Layout::from_size_align(rounded, SECTOR).ok()?;
            // SAFETY: non-zero `rounded` multiple of `SECTOR`, valid layout.
            let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
            if ptr.is_null() {
                return None;
            }
            self.ptr = ptr;
            self.cap = rounded;
        }
        // SAFETY: `self.ptr` is valid, 4096-aligned, and initialized for `self.cap >= rounded` bytes.
        Some(unsafe { std::slice::from_raw_parts_mut(self.ptr, rounded) })
    }


    fn trim_oversized(&mut self) {
        if self.cap > scratch_retain_cap() {
            self.free();
        }
    }

    fn free(&mut self) {
        if !self.ptr.is_null() && self.cap > 0 {
            if let Ok(layout) = std::alloc::Layout::from_size_align(self.cap, SECTOR) {
                // SAFETY: matches allocation layout from `ensure()`.
                unsafe { std::alloc::dealloc(self.ptr, layout) };
            }
        }
        self.ptr = std::ptr::null_mut();
        self.cap = 0;
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        self.free();
    }
}

struct Reader {
    open: Option<(PathBuf, std::fs::File)>,
    open_unbuf: Option<(PathBuf, std::fs::File)>,
    aligned: AlignedBuf,
    scratch: Vec<u8>,
}

impl Reader {
    const fn new() -> Self {
        Self {
            open: None,
            open_unbuf: None,
            aligned: AlignedBuf::new(),
            scratch: Vec::new(),
        }
    }

    fn file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
            let mut opts = OpenOptions::new();
            opts.read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_RANDOM_ACCESS);
            self.open = opts.open(path).ok().map(|file| (path.to_path_buf(), file));
        }
        self.open.as_ref().map(|(_, file)| file)
    }

    fn unbuf_file_for(&mut self, path: &Path) -> Option<&std::fs::File> {
        let matches = self.open_unbuf.as_ref().is_some_and(|(p, _)| p == path);
        if !matches {
        let mut opts = OpenOptions::new();
        opts.read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_NO_BUFFERING);
        self.open_unbuf = opts.open(path).ok().map(|file| (path.to_path_buf(), file));
        }
        self.open_unbuf.as_ref().map(|(_, file)| file)
    }

    fn read_unbuffered_into(&mut self, path: &Path, offset: u64, dst: &mut [u8]) -> bool {
        if dst.is_empty() {
        return true;
        }
        let (aligned_off, lead, aligned_len) = sector_align_range(offset, dst.len());
        if self.unbuf_file_for(path).is_none() {
        return false;
        }
        let Some((_, ref file)) = self.open_unbuf else {
        return false;
        };
        let ok = match self.aligned.ensure(aligned_len) {
        Some(buf) => match read_unbuffered_at(file, buf, aligned_off, lead + dst.len()) {
            Ok(_) => {
                dst.copy_from_slice(&buf[lead..lead + dst.len()]);
                true
            }
            Err(_) => false,
        },
        None => false,
        };
        self.aligned.trim_oversized();
        ok
    }

    fn return_scratch(&mut self, buf: Vec<u8>) {
        if buf.capacity() <= scratch_retain_cap() && buf.capacity() > self.scratch.capacity() {
        self.scratch = buf;
        }
    }
}

thread_local! {
    static READER: RefCell<Reader> = const { RefCell::new(Reader::new()) };
}

pub(crate) struct Stored {
    record: Vec<u8>,
    start: usize,
    end: usize,
}

impl Stored {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.record[self.start..self.end]
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.record);
        if buf.capacity() <= scratch_retain_cap() && !buf.is_empty() {
        let _ = READER.try_with(|cell| {
            if let Ok(mut reader) = cell.try_borrow_mut() {
                reader.return_scratch(buf);
            }
        });
        }
    }
}

pub(crate) struct Kept(Vec<u8>);

impl Drop for Kept {
    fn drop(&mut self) {
        PENDING.fetch_sub(self.0.len() as u64, Relaxed);
    }
}

impl Wanted<'_> {
    /// Zero-copy fast-read directly into an unguarded destination buffer (`Destination::Buffer`).
    /// Uses a single positioned `ReadFile` (`FileExt::seek_read`) directly into `dst[..n]`
    /// without allocating or copying through a scratch buffer.
    pub(crate) fn get_into(&self, dst: &mut [u8]) -> Option<usize> {
        if STATE.load(Acquire) != READY {
        return None;
        }
        let store = STORE.get()?;
        let Some(loc) = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&self.key).copied() else {
        MISSES.fetch_add(1, Relaxed);
        maybe_log_summary();
        return None;
        };
        let n = (loc.len as usize).min(dst.len());
        let ok = READER.with(|cell| {
        let mut reader = cell.borrow_mut();
        if unbuffered_enabled()
            && reader.read_unbuffered_into(&store.data, loc.payload_offset(), &mut dst[..n])
        {
            return true;
        }
        let Some(file) = reader.file_for(&store.data) else {
            return false;
        };
        read_all_at(file, &mut dst[..n], loc.payload_offset()).is_ok()
        });
        if !ok {
        MISSES.fetch_add(1, Relaxed);
        return None;
        }
        HITS.fetch_add(1, Relaxed);
        DIRECT_HITS.fetch_add(1, Relaxed);
        HIT_BYTES.fetch_add(n as u64, Relaxed);
        MAX_HIT_BYTES.fetch_max(n as u64, Relaxed);
        maybe_log_summary();
        Some(n)
    }

    pub(crate) fn get(&self) -> Option<Stored> {
        if STATE.load(Acquire) != READY {
        return None;
        }
        let store = STORE.get()?;
        let Some(loc) = store.index.read().unwrap_or_else(|e| e.into_inner()).get(&self.key).copied() else {
        MISSES.fetch_add(1, Relaxed);
        maybe_log_summary();
        return None;
        };
        let payload_len = loc.len as usize;
        let read_res = READER.with(|cell| {
            let mut reader = cell.borrow_mut();
            let mut buf = std::mem::take(&mut reader.scratch);
            if buf.len() < payload_len {
                buf.resize(payload_len, 0);
            }
            if unbuffered_enabled()
                && reader.read_unbuffered_into(
                    &store.data,
                    loc.payload_offset(),
                    &mut buf[..payload_len],
                )
            {
                return Some(buf);
            }
            let Some(file) = reader.file_for(&store.data) else {
                reader.return_scratch(buf);
                return None;
            };
            if read_all_at(file, &mut buf[..payload_len], loc.payload_offset()).is_err() {
                reader.return_scratch(buf);
                return None;
            }
            Some(buf)
        });
        let buf = match read_res {
            Some(b) => b,
            None => {
                MISSES.fetch_add(1, Relaxed);
                return None;
            }
        };
        HITS.fetch_add(1, Relaxed);
        HIT_BYTES.fetch_add(u64::from(loc.len), Relaxed);
        MAX_HIT_BYTES.fetch_max(u64::from(loc.len), Relaxed);
        maybe_log_summary();
        return Some(Stored {
            record: buf,
            start: 0,
            end: payload_len,
        });
    }

    pub(crate) fn keep(&self, bytes: &[u8]) -> Option<Kept> {
        if !WRITING.load(Acquire) || STATE.load(Acquire) != READY {
            return None;
        }
        let n = bytes.len() as u64;
        if n == 0 || n > QUEUE_BYTES {
            return None;
        }
        let mut cur = PENDING.load(Relaxed);
        loop {
            if cur.saturating_add(n) > QUEUE_BYTES {
                DROPPED.fetch_add(1, Relaxed);
                return None;
            }
            match PENDING.compare_exchange_weak(cur, cur + n, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        Some(Kept(bytes.to_vec()))
    }

    pub(crate) fn put(&self, bytes: Kept) {
        if !WRITING.load(Acquire) {
            return;
        }
        let Some(store) = STORE.get() else {
            return;
        };
        let mut q = store.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(Entry {
            key: self.key,
            path: self.file.path.clone(),
            bytes,
        });
        store.wake.notify_one();
    }
}

