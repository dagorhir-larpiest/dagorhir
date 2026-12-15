//! Persistent local storage: a host folder of the title's own
//! (`runtime::Title::storage`, under the data directory, never the cache)
//! with the quota its manifest declares, seen by the title as a drive
//! (`files`).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::xasync::{self, AsyncBlock, E_ABORT};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, NOT_SUPPORTED, Object, S_OK, add_ref, missing, put,
    put_string,
};
use crate::runtime;

pub const PROVIDER: Guid = Guid::new(
    0xf4fa_f4d4,
    0x2d04,
    0x4fce,
    [0xb3, 0xe0, 0x47, 0x4a, 0x71, 0x3a, 0x3e, 0x84],
);
pub const IID: Guid = Guid::new(
    0xd294_11df,
    0x0794,
    0x4553,
    [0x8b, 0x27, 0x95, 0xfc, 0x02, 0xd0, 0xf7, 0x5d],
);

/// As the title (2026) asks for it; it calls 0x20 (path) and 0x28
/// (space) with the same arguments.
pub const IID_2026: Guid = Guid::new(
    0x41a4_e10c,
    0x5a7e,
    0x41d9,
    [0x8c, 0x37, 0x37, 0xbd, 0xe6, 0x2a, 0x07, 0xd6],
);

pub static OBJECT: Object = Object::new("persistent local storage", &VTABLE);
pub const INTERFACES: &[Interface] = &[(PROVIDER, IID, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

type This = *const Object;

/// The path titles get: the root of a virtual drive over the folder. On the
/// console storage is a drive of its own, and titles rely on it: Minecraft
/// keeps only what precedes the path's last `:\` and mounts that as a
/// drive, so a host folder such as `C:\Users\..` would make it write to the
/// root of `C:`. None (the path calls fail) before the title is set.
fn folder() -> Option<String> {
    let storage = runtime::title().storage;
    if storage.as_os_str().is_empty() {
        return None;
    }
    if crate::low01::win32_hle_low01_opt_enabled() {
        prewarm_space_cache();
    }
    super::files::mount(&storage).map(|letter| format!("{letter}:\\"))
}

extern "system" fn path_size(_: This, out: *mut usize) -> HRESULT {
    match folder() {
        Some(path) => put(out, path.len() + 1),
        None => NOT_SUPPORTED,
    }
}

/// A buffer too small for the path fails with `E_FAIL`, the documented
/// Xbox result (a PC gets `ERROR_INSUFFICIENT_BUFFER`).
extern "system" fn path(_: This, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    match folder() {
        Some(path) if size <= path.len() => E_FAIL,
        Some(path) => put_string(&path, size, buffer, used),
        None => NOT_SUPPORTED,
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceInfo {
    /// Writable now.
    pub available_free: u64,
    /// Left in the quota.
    pub total_free: u64,
    pub used: u64,
    /// The quota.
    pub total: u64,
}

fn used_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => used_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// What the host disk under `dir` has free (unlimited if unknown).
pub(crate) fn disk_free(dir: &Path) -> u64 {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    let null = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path and a valid output.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            null,
            null,
        )
    };
    if ok != 0 {
        return free;
    }
    u64::MAX
}

struct CachedSpace {
    storage: PathBuf,
    info: SpaceInfo,
    updated: Instant,
}

static SPACE_CACHE: RwLock<Option<CachedSpace>> = RwLock::new(None);
static SPACE_REFRESHING: AtomicBool = AtomicBool::new(false);
const SPACE_CACHE_TTL: Duration = Duration::from_millis(500);

fn update_space_cache(storage: PathBuf, info: SpaceInfo) {
    *SPACE_CACHE.write().unwrap_or_else(|e| e.into_inner()) = Some(CachedSpace {
        storage,
        info,
        updated: Instant::now(),
    });
}

fn kick_space_refresh() {
    if SPACE_REFRESHING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    if std::thread::Builder::new()
        .name("larp-storage-space".to_owned())
        .spawn(|| {
            let title = runtime::title();
            let info = space_for(&title);
            update_space_cache(title.storage, info);
            SPACE_REFRESHING.store(false, Ordering::Release);
        })
        .is_err()
    {
        SPACE_REFRESHING.store(false, Ordering::Release);
    }
}

fn prewarm_space_cache() {
    if SPACE_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_none()
    {
        kick_space_refresh();
    }
}

fn space_for(title: &runtime::Title) -> SpaceInfo {
    let used = used_bytes(&title.storage);
    let free = title.storage_bytes.saturating_sub(used);
    SpaceInfo {
        // Writable now: the quota's rest, as far as the host disk allows.
        available_free: free.min(disk_free(&title.storage)),
        total_free: free,
        used,
        total: title.storage_bytes,
    }
}

fn space() -> SpaceInfo {
    let title = runtime::title();
    let info = space_for(&title);
    if crate::low01::win32_hle_low01_opt_enabled() {
        update_space_cache(title.storage, info);
    }
    info
}

fn space_nonblocking() -> SpaceInfo {
    let title = runtime::title();
    {
        let cache = SPACE_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.as_ref()
            && cached.storage == title.storage
            && cached.info.total == title.storage_bytes
        {
            let info = cached.info;
            let stale = cached.updated.elapsed() >= SPACE_CACHE_TTL;
            drop(cache);
            if stale {
                kick_space_refresh();
            }
            return info;
        }
    }
    kick_space_refresh();
    SpaceInfo {
        available_free: title.storage_bytes,
        total_free: title.storage_bytes,
        used: 0,
        total: title.storage_bytes,
    }
}

extern "system" fn space_info(_: This, out: *mut SpaceInfo) -> HRESULT {
    let info = if crate::low01::win32_hle_low01_opt_enabled() {
        space_nonblocking()
    } else {
        space()
    };
    put(out, info)
}

/// Tells our prompts apart from other calls on the same block.
static PROMPT: u8 = 0;

/// There is nobody to ask: granted when the quota has room, else declined.
extern "system" fn prompt_for_space(_: This, bytes: u64, block: *mut AsyncBlock) -> HRESULT {
    let hr = if bytes <= space().total_free {
        S_OK
    } else {
        E_ABORT
    };
    xasync::finished(block, (&raw const PROMPT).cast(), hr)
}

extern "system" fn prompt_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const PROMPT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    path_size as *const (),        // 0x18
    path as *const (),             // 0x20
    space_info as *const (),       // 0x28
    prompt_for_space as *const (), // 0x30
    prompt_result as *const (),    // 0x38
]);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_nonblocking_returns_cached_value_and_invalidates_on_quota_change() {
        let dir = std::env::temp_dir().join("larp_storage_space_cache_test");
        let info = SpaceInfo {
            available_free: 900,
            total_free: 900,
            used: 100,
            total: 1000,
        };
        runtime::set_title(runtime::Title {
            id: 1,
            store_id: String::new(),
            saves: Default::default(),
            storage: dir.clone(),
            storage_bytes: 1000,
        });
        update_space_cache(dir.clone(), info);
        assert_eq!(space_nonblocking(), info);

        // Changing quota invalidates the cached entry and returns a non-blocking fallback.
        runtime::set_title(runtime::Title {
            id: 1,
            store_id: String::new(),
            saves: Default::default(),
            storage: dir,
            storage_bytes: 2048,
        });
        let next = space_nonblocking();
        assert_eq!(next.total, 2048);
    }
}
