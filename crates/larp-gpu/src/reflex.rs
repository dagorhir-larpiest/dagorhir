//! Reflex (NVIDIA's low latency mode): the driver holds the title's update
//! thread at the start of a game tick until the card can take the frame that
//! tick makes, so the frame's input is read as late as it can be and no
//! frame waits in the queue behind another.
//!
//! The driver needs two things from an application: a call in which it may
//! sleep, just before a frame's simulation reads its input, and markers that
//! say where a frame's simulation, its submission and its present begin and
//! end, each with the frame's number. The title has neither (a console has
//! no such driver), so the layer gives both from what it knows of the
//! title's frame:
//!
//! - The sleep and the simulation's markers stand around the title's
//!   in-game tick (`larp_game::hooks::Hooks::ingame_tick`), on its update
//!   thread: the tick runs the job graph that reads the pads, updates the
//!   game, then waits for the render thread and builds the frame's draws.
//! - The submission begins where the title's submit thread begins a frame
//!   (the origin event, [`crate::frame`]) and ends at its present; the
//!   present's markers stand around the layer's present of it. With frame
//!   generation that is where the frame is handed over: the driver puts the
//!   number on the swap chain's next present, whichever picture that shows.
//!
//! A frame's number is given at its tick and has to stand on its present,
//! which another thread makes a tick or two later. It goes there with the
//! frame, by the three places where the title hands a frame on:
//!
//! - The update thread flips the frame heaps once in the tick, when the
//!   render thread has finished the frame before and before it is let into
//!   this one ([`frame_built`]): the tick's number waits there for the
//!   render thread. A number still waiting from an earlier flip is of a
//!   frame the render thread never began.
//! - The render thread begins a frame by posting its token item to the
//!   submit thread ([`frame_posted`], `Hooks::post_frame_token`): the
//!   number joins a queue in the items' order, or with no number waiting
//!   (a frame no tick built: the loading screen) a new one does.
//! - The submit thread runs that item as the origin event and takes the
//!   queue's oldest number; the present that follows carries it.
//!
//! A tick that builds no frame (a change of the game's state) marks a
//! simulation whose number no present takes.
//!
//! The calls are NVAPI's (`nvapi64.dll`): the driver's own on Windows, and
//! under Proton dxvk-nvapi's, which hands them to vkd3d-proton's low latency
//! device (`VK_NV_low_latency2`). dxvk-nvapi numbers the frames anew in the
//! order it first sees each; vkd3d-proton takes the number 0 as none,
//! expects the presents' numbers to rise, and gives each submission the
//! lowest number of a simulation start above the last present's end. Numbers
//! from one counter, first marked at their ticks and presented in the ticks'
//! order, meet all of it; where frames of ticks and frames of none mix (into
//! and out of the loading screen) a present can come out of order, and
//! vkd3d-proton then leaves it without a number.
//!
//! The mode is asked for ([`set`]: off, on, or on with boost, which also
//! holds the card at its highest clock whatever the load) by the layer's
//! settings, at the start and from its menu while the title runs. What is
//! asked for is given to the driver by the title's thread that next comes
//! to a tick, an origin event or a present, so NVAPI is first called where
//! the host device is sure to be there, and is not loaded at all while the
//! mode stays off.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::core::Interface;

/// NVAPI's functions, by their numbers for `nvapi_QueryInterface`.
const INITIALIZE: u32 = 0x0150_E828;
const SET_SLEEP_MODE: u32 = 0xAC1C_A9E0;
const SLEEP: u32 = 0x852C_D1D2;
const SET_LATENCY_MARKER: u32 = 0xD998_4C05;

/// `NV_SET_SLEEP_MODE_PARAMS_V1`.
#[repr(C)]
struct SleepMode {
    version: u32,
    low_latency: u8,
    boost: u8,
    /// The shortest frame the driver's sleep allows, 0 for no limit.
    minimum_interval_us: u32,
    use_markers: u8,
    use_min_queue_time: u8,
    reserved: [u8; 30],
}

/// `NV_LATENCY_MARKER_PARAMS_V1`.
#[repr(C)]
struct Marker {
    version: u32,
    frame: u64,
    kind: u32,
    reserved0: u64,
    reserved: [u8; 56],
}

const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);

/// A structure's version word: its size, and version 1 above it.
const fn version<T>() -> u32 {
    size_of::<T>() as u32 | 1 << 16
}

/// `NV_LATENCY_MARKER_TYPE`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
enum Kind {
    SimulationStart = 0,
    SimulationEnd = 1,
    SubmitStart = 2,
    SubmitEnd = 3,
    PresentStart = 4,
    PresentEnd = 5,
    InputSample = 6,
}

/// R-216: 400 W-aware Reflex Boost hysteresis thresholds.
/// Keep `Mode::Boost` when CPU-bound (`gpu_busy < 0.85`) and relax to `Mode::On`
/// when GPU-bound (`gpu_busy >= 0.92`) so clocks do not oscillate at the 400 W cap.
pub const BOOST_ENABLE_GPU_BUSY: f32 = 0.85;
pub const BOOST_DISABLE_GPU_BUSY: f32 = 0.92;

/// Pure state machine for 400 W-aware Reflex Boost hysteresis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoostHysteresis {
    boost_active: bool,
}

impl BoostHysteresis {
    pub const fn new(initial_boost: bool) -> Self {
        Self { boost_active: initial_boost }
    }

    /// Computes the effective Reflex mode given the requested mode and current GPU busy ratio `[0.0, 1.0]`.
    pub fn update(&mut self, requested: Mode, gpu_busy_ratio: f32) -> Mode {
        match requested {
            Mode::Off => {
                self.boost_active = false;
                Mode::Off
            }
            Mode::On => {
                self.boost_active = false;
                Mode::On
            }
            Mode::Boost => {
                if gpu_busy_ratio.is_finite() {
                    if !self.boost_active && gpu_busy_ratio < BOOST_ENABLE_GPU_BUSY {
                        self.boost_active = true;
                    } else if self.boost_active && gpu_busy_ratio >= BOOST_DISABLE_GPU_BUSY {
                        self.boost_active = false;
                    }
                }
                if self.boost_active { Mode::Boost } else { Mode::On }
            }
        }
    }
}

/// Computes `NV_SET_SLEEP_MODE_PARAMS_V1::minimum_interval_us` for an optional VRR ceiling
/// (`LARP_VRR_CAP_HZ`). Returns `0` (uncapped) when `cap_hz <= 0.0` or non-finite.
/// Otherwise applies the Reflex VRR formula `hz - hz^2 / 3600` and converts to microseconds.
pub fn vrr_minimum_interval_us(cap_hz: f64) -> u32 {
    if !cap_hz.is_finite() || cap_hz <= 0.0 {
        return 0;
    }
    let effective_hz = (cap_hz - (cap_hz * cap_hz) / 3600.0).max(1.0);
    (1_000_000.0 / effective_hz).round().clamp(1.0, u32::MAX as f64) as u32
}

fn configured_vrr_minimum_interval_us() -> u32 {
    static VRR_MIN_US: OnceLock<u32> = OnceLock::new();
    *VRR_MIN_US.get_or_init(|| {
        std::env::var("LARP_VRR_CAP_HZ")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .map(vrr_minimum_interval_us)
            .unwrap_or(0)
    })
}

fn boost_hysteresis_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        // Explicit `LARP_REFLEX=off|on|boost` overrides always take precedence.
        if std::env::var_os("LARP_REFLEX").is_some() {
            return false;
        }
        std::env::var("LARP_REFLEX_BOOST_HYSTERESIS")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    })
}

/// R-283: Reflex sleep bypass, driver-suspend & Present-stall guard
/// (`LARP_REFLEX_LOW01_OPT=1`, default ON; set `0` for A/B).
///
/// Leaving `NvAPI_D3D_SetSleepMode(low_latency=1)` armed while skipping
/// `NvAPI_D3D_Sleep()` (during boot/preload `holding_input()`, frame-guard
/// survival mode, or CPU submit saturation) causes NVIDIA's Reflex driver to
/// fall back to Present-side pacing inside `IDXGISwapChain3::Present(0, 0x200)`,
/// slewing up to and hard-locking at `33.33 ms` (`30.00 Hz`) even with tearing
/// enabled and GPU utilization < 60%.
///
/// This guard:
/// 1. Never arms `NvAPI_D3D_SetSleepMode(low_latency=1)` until `tick_begin()`
///    runs with `!holding_input()` (eliminating preload 30 FPS locks).
/// 2. Cleanly disarms `NvAPI_D3D_SetSleepMode(low_latency=0, boost=0, use_markers=0)`
///    with hysteresis whenever sleep is bypassed instead of skipping
///    `NvAPI_D3D_Sleep()` with `low_latency=1` still armed.
/// 3. Trips an immediate driver-suspend circuit-breaker if `Present(0, ALLOW_TEARING)`
///    blocks >= 4 ms for 4 consecutive frames while Reflex is active.
/// Genuine CPU submit saturation threshold (`25 ms`, `< 40 FPS`): normal
/// 45-125 FPS (`8-22 ms`) gameplay must NEVER falsely trip `CpuBudgetSaturated`
/// and disarm `LARP_REFLEX=boost` / P0 GPU boost clocks. Requires
/// `CPU_SATURATED_STREAK_LIMIT` consecutive frames so an isolated streaming
/// hitch does not disarm Boost, and uses a `3 ms` Schmitt-trigger hysteresis
/// band (`22 ms` resume) so 45-60+ FPS frames (`18-22 ms`) cleanly re-arm after
/// save-load `SurvivalMode` ends without flapping near `25 ms`.
pub const CPU_SUBMIT_SATURATED_US: u64 = 25_000;
pub const CPU_SUBMIT_RESUME_US: u64 = 22_000;
pub const CPU_SATURATED_STREAK_LIMIT: u32 = 2;
pub const CPU_SATURATED_HOLD_FRAMES: u32 = 120;
pub const CPU_RESUME_CLEAN_STREAK: u32 = 16;
pub const BUSY_SUBMIT_FOR_OVERSHOOT_US: u64 = 16_000;
pub const SEVERE_SLEEP_OVERSHOOT_US: u64 = 5_000;
pub const OVERSHOOT_STREAK_LIMIT: u32 = 2;
pub const OVERSHOOT_COOLDOWN_FRAMES: u32 = 180;
pub const PRESENT_STALL_SUSPEND_US: u64 = 4_000;
pub const PRESENT_STALL_STREAK_LIMIT: u32 = 4;
pub const PRESENT_STALL_COOLDOWN_FRAMES: u32 = 300;
pub const SUSPEND_HOLD_FRAMES: u32 = 120;
pub const RESUME_CLEAN_STREAK: u32 = 30;


const fn reflex_low01_opt_enabled() -> bool {
    true
}

/// Reason `NvAPI_D3D_Sleep` was bypassed (and driver low-latency mode suspended).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepBypass {
    None,
    HoldingInput,
    SurvivalMode,
    CpuBudgetSaturated,
    OvershootCooldown,
    PresentStallCooldown,
}

/// Pure state machine for R-283 Reflex sleep bypass, driver-suspend hysteresis,
/// and Present-stall circuit-breaker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepGuard {
    cpu_saturated_streak: u32,
    overshoot_streak: u32,
    cooldown_remaining: u32,
    present_stall_streak: u32,
    present_stall_cooldown: u32,
    driver_suspended: bool,
    cpu_saturated_suspended: bool,
    suspend_hold_remaining: u32,
    clean_resume_streak: u32,
}

impl SleepGuard {
    pub const fn new() -> Self {
        Self {
            cpu_saturated_streak: 0,
            overshoot_streak: 0,
            cooldown_remaining: 0,
            present_stall_streak: 0,
            present_stall_cooldown: 0,
            driver_suspended: false,
            cpu_saturated_suspended: false,
            suspend_hold_remaining: 0,
            clean_resume_streak: 0,
        }
    }

    /// Decides whether `NvAPI_D3D_Sleep` should run on this tick.
    pub fn decide(
        &mut self,
        holding_input: bool,
        survival_mode: bool,
        last_submit_us: u64,
    ) -> SleepBypass {
        if holding_input {
            self.cpu_saturated_streak = 0;
            return SleepBypass::HoldingInput;
        }
        if self.present_stall_cooldown > 0 {
            self.cpu_saturated_streak = 0;
            self.present_stall_cooldown -= 1;
            return SleepBypass::PresentStallCooldown;
        }
        if survival_mode {
            self.cpu_saturated_streak = 0;
            return SleepBypass::SurvivalMode;
        }
        if last_submit_us >= CPU_SUBMIT_SATURATED_US {
            self.cpu_saturated_streak = self.cpu_saturated_streak.saturating_add(1);
            if self.cpu_saturated_streak >= CPU_SATURATED_STREAK_LIMIT {
                return SleepBypass::CpuBudgetSaturated;
            }
        } else {
            self.cpu_saturated_streak = 0;
        }
        if self.cooldown_remaining > 0 {
            self.cooldown_remaining -= 1;
            return SleepBypass::OvershootCooldown;
        }
        SleepBypass::None
    }

    /// Evaluates bypass + driver-suspend hysteresis for `tick_begin()`.
    /// Returns `(bypass_reason, driver_suspended)`.
    /// When `driver_suspended` is true, callers MUST disarm
    /// `NvAPI_D3D_SetSleepMode(low_latency=0)` instead of skipping
    /// `NvAPI_D3D_Sleep()` with `low_latency=1` still armed.
    pub fn decide_with_suspend(
        &mut self,
        holding_input: bool,
        survival_mode: bool,
        last_submit_us: u64,
    ) -> (SleepBypass, bool) {
        let raw = self.decide(holding_input, survival_mode, last_submit_us);
        if raw != SleepBypass::None {
            self.driver_suspended = true;
            if raw == SleepBypass::CpuBudgetSaturated {
                self.cpu_saturated_suspended = true;
                self.suspend_hold_remaining =
                    self.suspend_hold_remaining.max(CPU_SATURATED_HOLD_FRAMES);
            } else {
                self.suspend_hold_remaining = self.suspend_hold_remaining.max(SUSPEND_HOLD_FRAMES);
            }
            self.clean_resume_streak = 0;
            return (raw, true);
        }
        if self.driver_suspended {
            let hold_reason = if self.cpu_saturated_suspended {
                SleepBypass::CpuBudgetSaturated
            } else {
                SleepBypass::OvershootCooldown
            };
            if self.suspend_hold_remaining > 0 {
                self.suspend_hold_remaining -= 1;
                return (hold_reason, true);
            }
            if self.cpu_saturated_suspended && last_submit_us > CPU_SUBMIT_RESUME_US {
                self.clean_resume_streak = 0;
                return (SleepBypass::CpuBudgetSaturated, true);
            }
            let required_streak = if self.cpu_saturated_suspended {
                CPU_RESUME_CLEAN_STREAK
            } else {
                RESUME_CLEAN_STREAK
            };
            self.clean_resume_streak = self.clean_resume_streak.saturating_add(1);
            if self.clean_resume_streak < required_streak {
                return (hold_reason, true);
            }
            self.driver_suspended = false;
            self.cpu_saturated_suspended = false;
            self.clean_resume_streak = 0;
        }
        (SleepBypass::None, false)
    }

    /// Observes a completed `IDXGISwapChain::Present(0, ALLOW_TEARING)` duration
    /// while Reflex is active. Returns `true` when a new Present-stall suspension
    /// trips (caller should immediately disarm `NvAPI_D3D_SetSleepMode(0)`).
    pub fn observe_present(&mut self, present_us: u64, tearing_no_waitable: bool) -> bool {
        if !tearing_no_waitable {
            self.present_stall_streak = 0;
            return false;
        }
        if present_us >= PRESENT_STALL_SUSPEND_US {
            self.present_stall_streak = self.present_stall_streak.saturating_add(1);
            if self.present_stall_streak >= PRESENT_STALL_STREAK_LIMIT {
                self.present_stall_streak = 0;
                self.present_stall_cooldown = PRESENT_STALL_COOLDOWN_FRAMES;
                self.driver_suspended = true;
                self.suspend_hold_remaining = self.suspend_hold_remaining.max(SUSPEND_HOLD_FRAMES);
                self.clean_resume_streak = 0;
                return true;
            }
        } else {
            self.present_stall_streak = 0;
        }
        false
    }

    /// Observes a completed `NvAPI_D3D_Sleep` duration to detect overshoot streaks
    /// during busy CPU submit frames and enter a bounded bypass cooldown.
    pub fn observe_sleep(&mut self, slept_us: u64, last_submit_us: u64) {
        if slept_us >= SEVERE_SLEEP_OVERSHOOT_US && last_submit_us >= BUSY_SUBMIT_FOR_OVERSHOOT_US {
            self.overshoot_streak = self.overshoot_streak.saturating_add(1);
            if self.overshoot_streak >= OVERSHOOT_STREAK_LIMIT {
                self.overshoot_streak = 0;
                self.cooldown_remaining = OVERSHOOT_COOLDOWN_FRAMES;
            }
        } else {
            self.overshoot_streak = 0;
        }
    }

    pub const fn cooldown_remaining(&self) -> u32 {
        self.cooldown_remaining
    }

    pub const fn is_driver_suspended(&self) -> bool {
        self.driver_suspended
    }
}

struct Api {
    /// The host device (it lives as long as the process), as NVAPI takes it.
    device: usize,
    streamline: bool,
    set_sleep_mode: unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32,
    sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    marker: unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32,
}

/// What the driver's low latency mode is asked to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Mode {
    Off = 0,
    On = 1,
    /// On, and the card held at its highest clock.
    Boost = 2,
}

/// NVAPI's calls, or why there are none; looked for when the mode is first
/// asked to be on.
static API: OnceLock<Result<Api, String>> = OnceLock::new();
/// The mode asked for, the effective mode (after optional 400 W boost hysteresis),
/// the one last given to the driver (`NONE` before the first), and whether the
/// driver has the mode on.
static WANTED: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static EFFECTIVE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
static GIVEN: AtomicU8 = AtomicU8::new(NONE);
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// True while R-283 `SleepGuard` has temporarily disarmed driver low-latency
/// mode (`NvAPI_D3D_SetSleepMode(low_latency=0)`) to prevent NVIDIA's
/// Present-side 30.00 Hz fallback pacer from locking `Present(0, 0x200)`.
static DRIVER_SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of whether `SleepGuard` currently has a non-zero
/// `present_stall_streak`, avoiding mutex acquisition on nominal `< 4 ms` frames.
static PRESENT_STALL_TRACKING: AtomicBool = AtomicBool::new(false);
const NONE: u8 = u8::MAX;

fn mode_from_u8(v: u8) -> Mode {
    match v {
        0 => Mode::Off,
        1 => Mode::On,
        _ => Mode::Boost,
    }
}

/// Asks for `mode`, from any thread at any time.
pub fn set(mode: Mode) {
    WANTED.store(mode as u8, Relaxed);
    EFFECTIVE.store(mode as u8, Relaxed);
}

/// Updates the 400 W-aware Reflex Boost hysteresis with the latest GPU busy ratio
/// (`0.0..=1.0`). When `LARP_REFLEX_BOOST_HYSTERESIS=1` is enabled (and no explicit
/// `LARP_REFLEX` override is set), keeps `Mode::Boost` below `85%` GPU busy and
/// relaxes to `Mode::On` at `>= 92%` GPU busy.
pub fn update_gpu_busy(gpu_busy_ratio: f32) -> Mode {
    static HYSTERESIS: Mutex<BoostHysteresis> = Mutex::new(BoostHysteresis::new(true));
    let requested = mode_from_u8(WANTED.load(Relaxed));
    if !boost_hysteresis_enabled() {
        EFFECTIVE.store(requested as u8, Relaxed);
        return requested;
    }
    let mut state = HYSTERESIS.lock().unwrap_or_else(PoisonError::into_inner);
    let effective = state.update(requested, gpu_busy_ratio);
    EFFECTIVE.store(effective as u8, Relaxed);
    effective
}

/// For the settings menu: how the mode stands now.
pub fn status() -> String {
    let wanted = EFFECTIVE.load(Relaxed);
    if DRIVER_SUSPENDED.load(Relaxed) {
        return String::new();
    }
    if GIVEN.load(Relaxed) != wanted {
        return larp_core::i18n::text("status.reflex_next_frame").to_owned();
    }
    match API.get() {
        Some(Err(why)) if wanted != Mode::Off as u8 => larp_core::i18n::format("status.not_there", &[why]),
        _ if wanted != Mode::Off as u8 && !ACTIVE.load(Relaxed) => {
            larp_core::i18n::text("status.reflex_refused").to_owned()
        }
        _ => String::new(),
    }
}

/// The calls while the mode is on. A change of what is asked for is given
/// to the driver first. Called from `tick_begin()` when Reflex is permitted
/// to arm `NvAPI_D3D_SetSleepMode(low_latency=1)`.
fn api() -> Option<&'static Api> {
    let wanted = EFFECTIVE.load(Relaxed);
    if GIVEN.load(Relaxed) != wanted {
        give(wanted);
    }
    if ACTIVE.load(Relaxed) { API.get()?.as_ref().ok() } else { None }
}

/// Returns the active Reflex API for marker-only callers (`submit_begin`,
/// `present_begin`, `present_end`, `tick_end`, `input_sample`).
///
/// When `LARP_REFLEX_LOW01_OPT=1` (default), marker callers NEVER arm
/// `NvAPI_D3D_SetSleepMode(low_latency=1)` on their own (preventing boot/preload
/// frames without `NvAPI_D3D_Sleep()` from tripping NVIDIA's Present-side 30 Hz
/// fallback pacer). They still disarm the driver if `EFFECTIVE == Mode::Off` or
/// `DRIVER_SUSPENDED` is set.
fn active_api() -> Option<&'static Api> {
    if !reflex_low01_opt_enabled() {
        return api();
    }
    if DRIVER_SUSPENDED.load(Relaxed) || EFFECTIVE.load(Relaxed) == Mode::Off as u8 {
        let given = GIVEN.load(Relaxed);
        if given != Mode::Off as u8 && given != NONE {
            give(Mode::Off as u8);
        }
        return None;
    }
    if ACTIVE.load(Relaxed) { API.get()?.as_ref().ok() } else { None }
}

/// Disarms `NvAPI_D3D_SetSleepMode(low_latency=0)` if currently armed.
#[inline]
fn disarm_driver_if_armed() {
    let given = GIVEN.load(Relaxed);
    if given != Mode::Off as u8 && given != NONE {
        give(Mode::Off as u8);
    }
}

/// Gives the mode asked for to the driver: one thread at a time.
#[cold]
fn give(wanted: u8) {
    static GIVING: Mutex<()> = Mutex::new(());
    let _one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    if GIVEN.load(Relaxed) == wanted {
        return;
    }
    let on = wanted != Mode::Off as u8;
    // Off with NVAPI never loaded: nothing to tell the driver.
    let api = if on { Some(API.get_or_init(load)) } else { API.get() };
    let active = match api {
        None => false,
        Some(Err(why)) => {
            if on {
                tracing::info!("Reflex: not available: {why}");
            }
            false
        }
        Some(Ok(api)) => {
            let boost = on && wanted == Mode::Boost as u8;
            let minimum_interval_us = if on { configured_vrr_minimum_interval_us() } else { 0 };
            let mut mode = SleepMode {
                version: version::<SleepMode>(),
                low_latency: u8::from(on),
                boost: u8::from(boost),
                minimum_interval_us,
                use_markers: u8::from(on),
                use_min_queue_time: 0,
                reserved: [0; 30],
            };
            // SAFETY: the host device and a structure of the version it
            // names. The mode is the device's: a swap chain made later
            // takes it.
            let status = if api.streamline {
                crate::slfg::reflex_set(u32::from(on) + u32::from(boost))
            } else {
                unsafe { (api.set_sleep_mode)(api.device as *mut c_void, &mut mode) }
            };
            if status != 0 {
                tracing::warn!(status, "Reflex: NvAPI_D3D_SetSleepMode refused the low latency mode (status -3: the driver has none)");
                false
            } else if on {
                tracing::info!(
                    boost,
                    "Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says"
                );
                true
            } else {
                tracing::info!("Reflex: low latency mode off");
                false
            }
        }
    };
    ACTIVE.store(active, Relaxed);
    GIVEN.store(wanted, Relaxed);
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let host = crate::host::host().ok_or("no host device")?;
    if crate::slfg::reflex_ready() {
        unsafe extern "C" fn unused_mode(_: *mut c_void, _: *mut SleepMode) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_sleep(_: *mut c_void) -> i32 {
            -1
        }
        unsafe extern "C" fn unused_marker(_: *mut c_void, _: *mut Marker) -> i32 {
            -1
        }
        return Ok(Api {
            device: host.device.as_raw() as usize,
            streamline: true,
            set_sleep_mode: unused_mode,
            sleep: unused_sleep,
            marker: unused_marker,
        });
    }
    let name: Vec<u16> = "nvapi64.dll\0".encode_utf16().collect();
    // SAFETY: a terminated name.
    let module = unsafe { LoadLibraryW(name.as_ptr()) };
    if module.is_null() {
        return Err("no nvapi64.dll: the card's driver is not NVIDIA's".into());
    }
    // SAFETY: a loaded module and a terminated name.
    let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("nvapi64.dll has no nvapi_QueryInterface")?;
    // SAFETY: NVAPI's one export, which takes a function's number and
    // returns the function or null.
    let query: unsafe extern "C" fn(u32) -> *mut c_void = unsafe { std::mem::transmute(query) };
    let find = |id: u32, name: &str| {
        // SAFETY: as above.
        let f = unsafe { query(id) };
        if f.is_null() { Err(format!("NVAPI has no {name}")) } else { Ok(f) }
    };
    // SAFETY: each is NVAPI's function of that number, with its signature
    // from NVAPI's header.
    let (initialize, set_sleep_mode, sleep, marker) = unsafe {
        (
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> i32>(find(INITIALIZE, "NvAPI_Initialize")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut SleepMode) -> i32>(find(
                SET_SLEEP_MODE,
                "NvAPI_D3D_SetSleepMode",
            )?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> i32>(find(SLEEP, "NvAPI_D3D_Sleep")?),
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *mut Marker) -> i32>(find(
                SET_LATENCY_MARKER,
                "NvAPI_D3D_SetLatencyMarker",
            )?),
        )
    };
    // SAFETY: NVAPI's initialisation, which takes nothing.
    let status = unsafe { initialize() };
    if status != 0 {
        return Err(format!("NvAPI_Initialize: status {status}"));
    }
    Ok(Api { device: host.device.as_raw() as usize, streamline: false, set_sleep_mode, sleep, marker })
}

/// The counter the frames' numbers come from (the first is 1).
static LAST: AtomicU64 = AtomicU64::new(0);

fn number() -> u64 {
    LAST.fetch_add(1, Relaxed) + 1
}

/// The frame of the tick being run (only the update thread ticks), and the
/// last one whose heaps flipped.
static TICK: AtomicU64 = AtomicU64::new(0);
static FLIPPED: AtomicU64 = AtomicU64::new(0);

/// The frame the update thread has built and the render thread has not
/// begun, 0 for none.
static BUILT: AtomicU64 = AtomicU64::new(0);

/// A frame's number, and whether a tick gave it.
type Frame = (u64, bool);

/// Frames whose token item the render thread has posted and the submit
/// thread has not run, oldest first, and the frame the submit thread is in.
#[derive(Default)]
struct Submitting {
    posted: VecDeque<Frame>,
    current: Option<Frame>,
}

/// The render thread ends a frame only when the submit thread has made the
/// present before last (one present is in flight), so more posted frames
/// than this are of items that did not come to the origin event.
const POSTED: usize = 4;

fn submitting() -> std::sync::MutexGuard<'static, Submitting> {
    static SUBMITTING: OnceLock<Mutex<Submitting>> = OnceLock::new();
    SUBMITTING.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

/// Since the last line: sleeps, their microseconds and the longest; presents
/// that carried a tick's number and those that carried their own; built
/// frames the render thread did not begin and posted ones the submit thread
/// did not; calls NVAPI refused.
static SLEEPS: AtomicU64 = AtomicU64::new(0);
static SLEPT_US: AtomicU64 = AtomicU64::new(0);
static LONGEST_US: AtomicU64 = AtomicU64::new(0);
static OF_A_TICK: AtomicU64 = AtomicU64::new(0);
static OF_THEIR_OWN: AtomicU64 = AtomicU64::new(0);
static NOT_BEGUN: AtomicU64 = AtomicU64::new(0);
static NOT_RUN: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static SLEEP_BYPASSED: AtomicU64 = AtomicU64::new(0);
/// Timestamp of the latest `submit_begin` (`crate::host::now_us`), accumulated
/// non-origin `frame::wait` / GPU backpressure pacing wait during the current
/// submission, and the last measured `submit_begin -> present_begin` active CPU
/// submission duration (including `drain_submit_queue` and `execute_own`,
/// excluding pacing waits) in us.
static SUBMIT_START_US: AtomicU64 = AtomicU64::new(0);
static SUBMIT_WAIT_US: AtomicU64 = AtomicU64::new(0);
static LAST_SUBMIT_US: AtomicU64 = AtomicU64::new(0);
/// True between `submit_begin()` emitting `Kind::SubmitStart` and
/// `present_begin()` / `submit_end_if_open()` emitting `Kind::SubmitEnd`.
static SUBMIT_OPEN: AtomicBool = AtomicBool::new(false);
static SLEEP_GUARD: Mutex<SleepGuard> = Mutex::new(SleepGuard::new());

fn mark(api: &Api, frame: u64, kind: Kind) {
    if api.streamline {
        if crate::slfg::pcl_marker(frame, kind as u32) != 0 {
            REFUSED.fetch_add(1, Relaxed);
        }
        return;
    }
    let mut marker = Marker { version: version::<Marker>(), frame, kind: kind as u32, reserved0: 0, reserved: [0; 56] };
    // SAFETY: the host device and a structure of the version it names.
    if unsafe { (api.marker)(api.device as *mut c_void, &mut marker) } != 0 {
        REFUSED.fetch_add(1, Relaxed);
    }
}

fn parse_sleep_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether [`tick_begin`] invokes the driver's pre-tick sleep (`LARP_REFLEX_SLEEP`,
/// default `1`). Setting `LARP_REFLEX_SLEEP=0` keeps Reflex initialized and all
/// Streamline PCL frame markers active (required by DLSS Frame Generation) while
/// allowing one queued frame ahead so copy-queue work can overlap with graphics
/// work instead of waiting behind the pre-tick sleep.
fn sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_sleep_enabled(std::env::var("LARP_REFLEX_SLEEP").ok().as_deref());
        if !on {
            tracing::info!(
                "Reflex: pre-tick CPU sleep disabled (LARP_REFLEX_SLEEP=0); Streamline Reflex & PCL markers remain active for frame generation"
            );
        }
        on
    })
}

/// The title's update thread is about to run a game tick: the driver's
/// sleep, then the simulation of a new frame begins.
pub fn tick_begin() {
    crate::host::register_update_thread();
    if EFFECTIVE.load(Relaxed) == Mode::Off as u8 {
        DRIVER_SUSPENDED.store(false, Relaxed);
        disarm_driver_if_armed();
        return;
    }
    let last_submit_us = LAST_SUBMIT_US.load(Relaxed);
    if reflex_low01_opt_enabled() {
        let (bypass, suspended) = {
            let mut guard = SLEEP_GUARD.lock().unwrap_or_else(PoisonError::into_inner);
            guard.decide_with_suspend(
                crate::pipeline::holding_input(),
                false,
                last_submit_us,
            )
        };
        if suspended {
            let was_suspended = DRIVER_SUSPENDED.swap(true, Relaxed);
            disarm_driver_if_armed();
            if !was_suspended && bypass != SleepBypass::HoldingInput {
                tracing::info!(
                    ?bypass,
                    last_submit_us,
                    "Reflex: suspending driver low-latency mode to prevent Present(0, ALLOW_TEARING) 30 Hz fallback lock"
                );
            }
            SLEEP_BYPASSED.fetch_add(1, Relaxed);
            return;
        }
        DRIVER_SUSPENDED.store(false, Relaxed);
    }
    let Some(api) = api() else { return };
    let frame = number();
    if sleep_enabled() {
        let _zone = larp_tracy::zone!("Reflex: the driver's sleep before the game tick");
        let before = Instant::now();
        let refused = if api.streamline {
            crate::slfg::reflex_sleep(frame) != 0
        } else {
            // SAFETY: the host device.
            unsafe { (api.sleep)(api.device as *mut c_void) != 0 }
        };
        if refused {
            REFUSED.fetch_add(1, Relaxed);
        }
        let slept = before.elapsed().as_micros() as u64;
        SLEEPS.fetch_add(1, Relaxed);
        SLEPT_US.fetch_add(slept, Relaxed);
        LONGEST_US.fetch_max(slept, Relaxed);
        if reflex_low01_opt_enabled() {
            let mut guard = SLEEP_GUARD.lock().unwrap_or_else(PoisonError::into_inner);
            guard.observe_sleep(slept, last_submit_us);
        }
    }
    TICK.store(frame, Relaxed);
    mark(api, frame, Kind::SimulationStart);
    mark(api, frame, Kind::InputSample);
}

/// Observes a completed `IDXGISwapChain::Present(0, ALLOW_TEARING)` duration
/// from `Host::present()`. If `Present()` blocks >= 4 ms for 4 consecutive
/// frames while Reflex low-latency mode is active (the signature of NVIDIA's
/// Present-side 30.00 Hz fallback pacer), immediately disarms driver
/// low-latency mode for a cooldown window.
pub(crate) fn observe_present_elapsed(elapsed: std::time::Duration, tearing_no_waitable: bool) {
    if !ACTIVE.load(Relaxed) || !reflex_low01_opt_enabled() {
        return;
    }
    let us = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
    if us < PRESENT_STALL_SUSPEND_US && !PRESENT_STALL_TRACKING.load(Relaxed) {
        return;
    }
    let tripped = {
        let mut guard = SLEEP_GUARD.lock().unwrap_or_else(PoisonError::into_inner);
        let tripped = guard.observe_present(us, tearing_no_waitable);
        PRESENT_STALL_TRACKING.store(guard.present_stall_streak > 0, Relaxed);
        tripped
    };
    if tripped {
        DRIVER_SUSPENDED.store(true, Relaxed);
        disarm_driver_if_armed();
        tracing::warn!(
            present_ms = format_args!("{:.2}", us as f64 / 1000.0),
            cooldown_frames = PRESENT_STALL_COOLDOWN_FRAMES,
            "Reflex: Present(0, ALLOW_TEARING) stall streak detected while active; disarmed driver low-latency mode"
        );
    }
}

/// Marks an explicit `INPUT_SAMPLE` PCL event for the active game tick, if any.
pub fn input_sample() {
    let frame = TICK.load(Relaxed);
    if frame != 0
        && let Some(api) = active_api()
    {
        mark(api, frame, Kind::InputSample);
    }
}

/// The game tick [`tick_begin`] opened has returned.
pub fn tick_end() {
    let frame = TICK.swap(0, Relaxed);
    if frame != 0
        && let Some(api) = active_api()
    {
        mark(api, frame, Kind::SimulationEnd);
    }
}

/// The update thread flips the frame heaps: the tick it is in has a frame
/// for the render thread. Outside a tick (the title's start and end) and at
/// a tick's second flip, nothing.
pub fn frame_built() {
    let frame = TICK.load(Relaxed);
    if frame != 0 && FLIPPED.swap(frame, Relaxed) != frame && BUILT.swap(frame, Relaxed) != 0 {
        NOT_BEGUN.fetch_add(1, Relaxed);
    }
}

/// One-shot hook run on the first `frame_posted` call on a thread so
/// `larp-hle` placement can promote unlabeled title Render threads.
static ON_RENDER_THREAD: OnceLock<fn()> = OnceLock::new();

/// Registers the one-shot runtime promotion hook for title Render threads.
pub fn on_render_thread(hook: fn()) {
    let _ = ON_RENDER_THREAD.set(hook);
}

#[inline]
fn ensure_render_thread_promoted() {
    thread_local! {
        static PROMOTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !PROMOTED.with(std::cell::Cell::get) {
        PROMOTED.with(|p| p.set(true));
        if crate::critical_path_opt_enabled()
            && let Some(hook) = ON_RENDER_THREAD.get()
        {
            hook();
        }
    }
}

/// The render thread posts a frame's token item, with the token the frame's
/// record has: 0 for a new frame, whose item the submit thread runs as the
/// origin event. A record that has its token is shown again with no origin
/// event; its present takes a number of its own.
pub fn frame_posted(token: u64) {
    ensure_render_thread_promoted();
    let built = BUILT.swap(0, Relaxed);
    if token != 0 {
        NOT_BEGUN.fetch_add(u64::from(built != 0), Relaxed);
        return;
    }
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let frame = if built != 0 { (built, true) } else { (number(), false) };
    let mut submitting = submitting();
    submitting.posted.push_back(frame);
    while submitting.posted.len() > POSTED {
        submitting.posted.pop_front();
        NOT_RUN.fetch_add(1, Relaxed);
    }
}

/// Records non-origin `frame::wait` sleep (e.g. `FLIP` pacing wait) so
/// `LAST_SUBMIT_US` measures active submit time rather than guest pacing sleep.
#[inline]
#[allow(dead_code)]
pub(crate) fn record_frame_wait_us(slept_us: u64) {
    if slept_us > 0 && SUBMIT_START_US.load(Relaxed) != 0 {
        SUBMIT_WAIT_US.fetch_add(slept_us, Relaxed);
    }
}

/// The title's submit thread begins a frame at the origin event: the oldest
/// posted one, or with none posted one of its own.
pub(crate) fn submit_begin() {
    SUBMIT_WAIT_US.store(0, Relaxed);
    SUBMIT_START_US.store(crate::host::now_us(), Relaxed);
    let Some(api) = active_api() else {
        SUBMIT_OPEN.store(false, Relaxed);
        return;
    };
    let frame = {
        let mut submitting = submitting();
        let frame = submitting.posted.pop_front().unwrap_or_else(|| (number(), false));
        submitting.current = Some(frame);
        frame.0
    };
    SUBMIT_OPEN.store(true, Relaxed);
    mark(api, frame, Kind::SubmitStart);
}

/// Closes `SUBMIT_START_US` / `SUBMIT_WAIT_US` and updates `LAST_SUBMIT_US`.
#[inline]
fn finish_submit_timer() {
    let start = SUBMIT_START_US.swap(0, Relaxed);
    let waited = SUBMIT_WAIT_US.swap(0, Relaxed);
    if start != 0 {
        let elapsed = crate::host::now_us().saturating_sub(start);
        LAST_SUBMIT_US.store(elapsed.saturating_sub(waited), Relaxed);
    }
}

/// The title presents: the frame its submission ends and its present
/// begins with, for [`present_end`]; 0 without the mode.
///
/// Must be called immediately around the actual `IDXGISwapChain::Present()`
/// call so `PresentStart`/`PresentEnd` do not wrap GPU fence waits
/// (`relay_wait`), `drain_submit_queue()`, `execute_own()`, or `Meter::frame`.
/// The number of the frame being presented (0: none, Reflex inactive), for
/// Streamline's tags of it (`crate::slfg`).
static PRESENTING: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presenting() -> u64 {
    if ACTIVE.load(Relaxed) { PRESENTING.load(Relaxed) } else { 0 }
}

pub(crate) fn present_begin() -> u64 {
    finish_submit_timer();
    SUBMIT_OPEN.store(false, Relaxed);
    let Some(api) = active_api() else { return 0 };
    let (frame, ticked) = submitting().current.take().unwrap_or_else(|| (number(), false));
    if ticked { &OF_A_TICK } else { &OF_THEIR_OWN }.fetch_add(1, Relaxed);
    PRESENTING.store(frame, Relaxed);
    mark(api, frame, Kind::SubmitEnd);
    mark(api, frame, Kind::PresentStart);
    frame
}

/// The present [`present_begin`] opened has been made.
pub(crate) fn present_end(frame: u64) {
    if frame != 0
        && let Some(api) = active_api()
    {
        mark(api, frame, Kind::PresentEnd);
    }
}

/// Closes an open `SubmitStart` marker when a `Host::present` call returns
/// early (headless, minimized, resize error, `GetBuffer` error, etc.) without
/// executing `IDXGISwapChain::Present()`, so `RenderSubmitEnd` is never leaked
/// unpaired and `PresentStart`/`PresentEnd` are not emitted without a Present.
#[allow(dead_code)]
pub(crate) fn submit_end_if_open() {
    if SUBMIT_START_US.load(Relaxed) != 0 {
        finish_submit_timer();
    }
    if !SUBMIT_OPEN.swap(false, Relaxed) {
        return;
    }
    let Some((frame, _)) = submitting().current.take() else { return };
    if let Some(api) = active_api() {
        mark(api, frame, Kind::SubmitEnd);
    }
}

/// RAII guard for `Host::present()` ensuring `SubmitEnd` is always closed on
/// every early-return path if `present_begin()` was not reached.
#[allow(dead_code)]
pub(crate) struct SubmitGuard;

#[allow(dead_code)]
impl SubmitGuard {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl Drop for SubmitGuard {
    #[inline]
    fn drop(&mut self) {
        submit_end_if_open();
    }
}

/// The log's line of what was counted since the last, while the mode is on.
pub(crate) fn line() {
    if !ACTIVE.load(Relaxed) {
        return;
    }
    let sleeps = SLEEPS.swap(0, Relaxed);
    let slept = SLEPT_US.swap(0, Relaxed);
    tracing::debug!(
        "Reflex since the last line: {} sleeps before a game tick ({} bypassed), {:.1} ms on average, the longest {:.1} ms; presents with a tick's frame number {} and with one of their own {}; built frames the render thread did not begin {} and posted ones the submit thread did not {}; calls refused {}",
        sleeps,
        SLEEP_BYPASSED.swap(0, Relaxed),
        slept as f64 / 1e3 / sleeps.max(1) as f64,
        LONGEST_US.swap(0, Relaxed) as f64 / 1e3,
        OF_A_TICK.swap(0, Relaxed),
        OF_THEIR_OWN.swap(0, Relaxed),
        NOT_BEGUN.swap(0, Relaxed),
        NOT_RUN.swap(0, Relaxed),
        REFUSED.swap(0, Relaxed),
    );
}

/// For tests of [`line`] through the frame meter (`crate::host`'s
/// `meter_tests`, under their lock: the mode and the counts are
/// process-wide).
#[cfg(test)]
pub(crate) mod testing {
    use super::{ACTIVE, LONGEST_US, Relaxed, SLEEPS, SLEPT_US};

    /// The mode on, as if the driver had taken it, until dropped; then off
    /// with no sleeps counted.
    pub(crate) struct On;

    impl On {
        pub(crate) fn new() -> Self {
            ACTIVE.store(true, Relaxed);
            On
        }
    }

    impl Drop for On {
        fn drop(&mut self) {
            ACTIVE.store(false, Relaxed);
            for count in [&SLEEPS, &SLEPT_US, &LONGEST_US] {
                count.store(0, Relaxed);
            }
        }
    }

    /// A sleep before a game tick of `us` microseconds, counted as
    /// `tick_begin` counts the driver's.
    pub(crate) fn slept(us: u64) {
        SLEEPS.fetch_add(1, Relaxed);
        SLEPT_US.fetch_add(us, Relaxed);
        LONGEST_US.fetch_max(us, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_hysteresis_relaxes_at_400w_gpu_bound_and_holds_band() {
        let mut h = BoostHysteresis::new(true);
        // Below 85%: stays Boost
        assert_eq!(h.update(Mode::Boost, 0.70), Mode::Boost);
        // Inside hysteresis band [0.85, 0.92): stays Boost
        assert_eq!(h.update(Mode::Boost, 0.88), Mode::Boost);
        // At or above 92%: relaxes to Mode::On
        assert_eq!(h.update(Mode::Boost, 0.92), Mode::On);
        // Inside hysteresis band [0.85, 0.92): stays Mode::On (no oscillation)
        assert_eq!(h.update(Mode::Boost, 0.86), Mode::On);
        // Drops below 85%: re-enables Mode::Boost
        assert_eq!(h.update(Mode::Boost, 0.84), Mode::Boost);
    }

    #[test]
    fn boost_hysteresis_respects_off_and_on_requests() {
        let mut h = BoostHysteresis::new(true);
        assert_eq!(h.update(Mode::On, 0.40), Mode::On);
        assert_eq!(h.update(Mode::Off, 0.40), Mode::Off);
    }

    #[test]
    fn vrr_minimum_interval_us_matches_reflex_formula() {
        assert_eq!(vrr_minimum_interval_us(0.0), 0);
        assert_eq!(vrr_minimum_interval_us(-120.0), 0);
        assert_eq!(vrr_minimum_interval_us(f64::NAN), 0);
        // 120 Hz -> 120 - 14400/3600 = 116.0 Hz -> 8621 us
        assert_eq!(vrr_minimum_interval_us(120.0), 8621);
        // 144 Hz -> 144 - 20736/3600 = 138.24 Hz -> 7234 us
        assert_eq!(vrr_minimum_interval_us(144.0), 7234);
        // 240 Hz -> 240 - 57600/3600 = 224.0 Hz -> 4464 us
        assert_eq!(vrr_minimum_interval_us(240.0), 4464);
    }

    #[test]
    fn input_sample_marker_matches_nvapi_enum() {
        assert_eq!(Kind::InputSample as u32, 6);
    }

    #[test]
    fn reflex_low01_opt_env_defaults_on_and_respects_disable() {
        assert!(parse_reflex_low01_opt(None));
        assert!(parse_reflex_low01_opt(Some("1")));
        assert!(parse_reflex_low01_opt(Some("true")));
        assert!(!parse_reflex_low01_opt(Some("0")));
        assert!(!parse_reflex_low01_opt(Some("false")));
        assert!(!parse_reflex_low01_opt(Some("OFF")));
        assert!(!parse_reflex_low01_opt(Some("no")));
    }

    #[test]
    fn sleep_guard_bypasses_holding_input_survival_and_saturated_cpu() {
        let mut g = SleepGuard::new();
        assert_eq!(g.decide(true, false, 1_000), SleepBypass::HoldingInput);
        assert_eq!(g.decide(false, true, 1_000), SleepBypass::SurvivalMode);
        // Single isolated >= 16 ms submit spike does NOT trip CpuBudgetSaturated.
        assert_eq!(
            g.decide(false, false, CPU_SUBMIT_SATURATED_US),
            SleepBypass::None
        );
        // Second consecutive >= 16 ms submit frame trips CpuBudgetSaturated.
        assert_eq!(
            g.decide(false, false, CPU_SUBMIT_SATURATED_US),
            SleepBypass::CpuBudgetSaturated
        );
        // Clean frame resets the streak.
        assert_eq!(g.decide(false, false, 3_000), SleepBypass::None);
        assert_eq!(
            g.decide(false, false, CPU_SUBMIT_SATURATED_US),
            SleepBypass::None
        );
    }

    #[test]
    fn sleep_guard_isolated_cpu_spike_immune_and_hold_is_120_frames() {
        assert_eq!(CPU_SATURATED_STREAK_LIMIT, 2);
        assert_eq!(SUSPEND_HOLD_FRAMES, 120);
        assert_eq!(OVERSHOOT_COOLDOWN_FRAMES, 180);
        assert_eq!(RESUME_CLEAN_STREAK, 30);
        assert_eq!(BUSY_SUBMIT_FOR_OVERSHOOT_US, 16_000);
        let mut g = SleepGuard::new();

        // Alternating isolated >= 16 ms spikes and clean frames must never disarm Boost.
        for _ in 0..10 {
            assert_eq!(
                g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US + 5_000),
                (SleepBypass::None, false)
            );
            assert!(!g.is_driver_suspended());
            assert_eq!(
                g.decide_with_suspend(false, false, 10_000),
                (SleepBypass::None, false)
            );
            assert!(!g.is_driver_suspended());
        }

        // 2 consecutive >= 16 ms frames trip suspension.
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::None, false)
        );
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::CpuBudgetSaturated, true)
        );
        assert!(g.is_driver_suspended());

        // Recovery after CpuBudgetSaturated takes CPU_SATURATED_HOLD_FRAMES (120)
        // + CPU_RESUME_CLEAN_STREAK (16) = 136 clean ticks <= CPU_SUBMIT_RESUME_US.
        let recovery_ticks = CPU_SATURATED_HOLD_FRAMES + CPU_RESUME_CLEAN_STREAK;
        for tick in 1..recovery_ticks {
            let (_, suspended) = g.decide_with_suspend(false, false, 8_000);
            assert!(suspended, "expected suspended on recovery tick {tick}");
        }
        assert_eq!(
            g.decide_with_suspend(false, false, 8_000),
            (SleepBypass::None, false)
        );
        assert!(!g.is_driver_suspended());
    }

    #[test]
    fn sleep_guard_cpu_saturation_hover_near_16ms_never_flaps() {
        let mut g = SleepGuard::new();
        // Start armed.
        assert_eq!(g.decide_with_suspend(false, false, 10_000), (SleepBypass::None, false));

        // Simulate 600 frames (~10s at 60 FPS) oscillating across CPU_SUBMIT_SATURATED_US.
        // Once suspended on initial saturation, SetSleepMode must NEVER flap back ON.
        let pattern: [u64; 10] = [
            CPU_SUBMIT_SATURATED_US + 100,
            CPU_SUBMIT_SATURATED_US + 500,
            CPU_SUBMIT_SATURATED_US - 100,
            CPU_SUBMIT_SATURATED_US - 50,
            CPU_SUBMIT_SATURATED_US + 1_100,
            CPU_SUBMIT_SATURATED_US - 100,
            CPU_SUBMIT_SATURATED_US - 100,
            CPU_SUBMIT_SATURATED_US - 100,
            CPU_SUBMIT_SATURATED_US + 200,
            CPU_SUBMIT_SATURATED_US - 50,
        ];
        let mut prev_suspended = false;
        let mut disarm_transitions = 0u32;
        let mut rearm_transitions = 0u32;
        for i in 0..600 {
            let submit_us = pattern[i % pattern.len()];
            let (_, suspended) = g.decide_with_suspend(false, false, submit_us);
            if !prev_suspended && suspended {
                disarm_transitions += 1;
            } else if prev_suspended && !suspended {
                rearm_transitions += 1;
            }
            prev_suspended = suspended;
        }
        assert_eq!(disarm_transitions, 1, "should disarm exactly once");
        assert_eq!(rearm_transitions, 0, "must never flap back ON while hovering near saturation");
        assert!(g.is_driver_suspended());

        // Hovering just above the Schmitt-trigger resume threshold (CPU_SUBMIT_RESUME_US + 1)
        // for 200 frames must also stay suspended.
        for _ in 0..200 {
            let (bypass, suspended) =
                g.decide_with_suspend(false, false, CPU_SUBMIT_RESUME_US + 1);
            assert_eq!(bypass, SleepBypass::CpuBudgetSaturated);
            assert!(suspended);
        }

        // 15 clean frames <= CPU_SUBMIT_RESUME_US interrupted by one frame above it resets the streak.
        for _ in 0..(CPU_RESUME_CLEAN_STREAK - 1) {
            let (_, suspended) = g.decide_with_suspend(false, false, CPU_SUBMIT_RESUME_US);
            assert!(suspended);
        }
        let (_, suspended) = g.decide_with_suspend(false, false, CPU_SUBMIT_RESUME_US + 500);
        assert!(suspended);

        // Full CPU_RESUME_CLEAN_STREAK consecutive frames <= CPU_SUBMIT_RESUME_US cleanly re-arms.
        for _ in 0..(CPU_RESUME_CLEAN_STREAK - 1) {
            let (_, suspended) = g.decide_with_suspend(false, false, CPU_SUBMIT_RESUME_US);
            assert!(suspended);
        }
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_RESUME_US),
            (SleepBypass::None, false)
        );
        assert!(!g.is_driver_suspended());
    }

    #[test]
    fn sleep_guard_rearms_after_survival_mode_at_45_to_60_fps() {
        let mut g = SleepGuard::new();
        // Save-load triggers SurvivalMode with heavy 40 ms frames.
        for _ in 0..5 {
            assert_eq!(
                g.decide_with_suspend(false, true, 40_000),
                (SleepBypass::SurvivalMode, true)
            );
        }
        assert!(g.is_driver_suspended());

        // SurvivalMode ends and steady 55 FPS (18.25 ms) gameplay begins.
        // Reflex MUST re-arm cleanly after SUSPEND_HOLD_FRAMES + RESUME_CLEAN_STREAK
        // instead of staying permanently disarmed.
        let recovery_ticks = SUSPEND_HOLD_FRAMES + RESUME_CLEAN_STREAK;
        for tick in 1..recovery_ticks {
            let (_, suspended) = g.decide_with_suspend(false, false, 18_250);
            assert!(suspended, "expected suspended during hold/resume tick {tick}");
        }
        assert_eq!(
            g.decide_with_suspend(false, false, 18_250),
            (SleepBypass::None, false)
        );
        assert!(!g.is_driver_suspended());

        // Sustained 45-60 FPS (18-22 ms) gameplay stays armed with zero false disarms.
        for submit_us in [18_250u64, 19_500, 21_000, 22_000, 18_000, 20_500] {
            assert_eq!(
                g.decide_with_suspend(false, false, submit_us),
                (SleepBypass::None, false)
            );
        }
        assert!(!g.is_driver_suspended());

        // Even after a genuine >25 ms CPU saturation spike, 45 FPS (22 ms) frames re-arm.
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::None, false)
        );
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::CpuBudgetSaturated, true)
        );
        for _ in 1..(CPU_SATURATED_HOLD_FRAMES + CPU_RESUME_CLEAN_STREAK) {
            let (_, suspended) = g.decide_with_suspend(false, false, 22_000);
            assert!(suspended);
        }
        assert_eq!(
            g.decide_with_suspend(false, false, 22_000),
            (SleepBypass::None, false)
        );
        assert!(!g.is_driver_suspended());
    }

    #[test]
    fn sleep_guard_enters_bounded_cooldown_on_busy_overshoot_streak() {
        let mut g = SleepGuard::new();
        // Overshoot on an idle submit frame does not trip cooldown.
        g.observe_sleep(SEVERE_SLEEP_OVERSHOOT_US, 1_000);
        g.observe_sleep(SEVERE_SLEEP_OVERSHOOT_US, 1_000);
        assert_eq!(g.cooldown_remaining(), 0);
        assert_eq!(g.decide(false, false, 2_000), SleepBypass::None);

        // Two consecutive severe overshoots on busy submit frames enter cooldown.
        g.observe_sleep(SEVERE_SLEEP_OVERSHOOT_US, BUSY_SUBMIT_FOR_OVERSHOOT_US);
        assert_eq!(g.cooldown_remaining(), 0);
        g.observe_sleep(SEVERE_SLEEP_OVERSHOOT_US, BUSY_SUBMIT_FOR_OVERSHOOT_US);
        assert_eq!(g.cooldown_remaining(), OVERSHOOT_COOLDOWN_FRAMES);

        for _ in 0..OVERSHOOT_COOLDOWN_FRAMES {
            assert_eq!(g.decide(false, false, 2_000), SleepBypass::OvershootCooldown);
        }
        assert_eq!(g.cooldown_remaining(), 0);
        assert_eq!(g.decide(false, false, 2_000), SleepBypass::None);
    }

    #[test]
    fn sleep_guard_suspends_driver_with_hysteresis_and_breaks_present_stall_lock() {
        let mut g = SleepGuard::new();
        // Clean frame starts unsuspended.
        assert_eq!(g.decide_with_suspend(false, false, 3_000), (SleepBypass::None, false));
        assert!(!g.is_driver_suspended());

        // 1-frame CPU saturation spike does not suspend driver; 2nd consecutive frame does.
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::None, false)
        );
        assert!(!g.is_driver_suspended());
        assert_eq!(
            g.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::CpuBudgetSaturated, true)
        );
        assert!(g.is_driver_suspended());

        // Stays suspended during CPU-saturated hold window + clean resume streak (no per-frame thrashing).
        for _ in 0..(CPU_SATURATED_HOLD_FRAMES + CPU_RESUME_CLEAN_STREAK - 1) {
            let (_, suspended) = g.decide_with_suspend(false, false, 2_000);
            assert!(suspended);
        }
        assert_eq!(g.decide_with_suspend(false, false, 2_000), (SleepBypass::None, false));
        assert!(!g.is_driver_suspended());

        // Non-CPU-saturated suspend (SurvivalMode) uses the shorter SUSPEND_HOLD_FRAMES + RESUME_CLEAN_STREAK.
        assert_eq!(
            g.decide_with_suspend(false, true, 2_000),
            (SleepBypass::SurvivalMode, true)
        );
        for _ in 0..(SUSPEND_HOLD_FRAMES + RESUME_CLEAN_STREAK - 1) {
            let (_, suspended) = g.decide_with_suspend(false, false, 2_000);
            assert!(suspended);
        }
        assert_eq!(g.decide_with_suspend(false, false, 2_000), (SleepBypass::None, false));
        assert!(!g.is_driver_suspended());

        // 4 consecutive >= 4 ms Present(0, ALLOW_TEARING) stalls trip the circuit-breaker.
        for _ in 0..(PRESENT_STALL_STREAK_LIMIT - 1) {
            assert!(!g.observe_present(PRESENT_STALL_SUSPEND_US, true));
        }
        assert!(g.observe_present(PRESENT_STALL_SUSPEND_US, true));
        assert!(g.is_driver_suspended());
        assert_eq!(
            g.decide_with_suspend(false, false, 2_000),
            (SleepBypass::PresentStallCooldown, true)
        );
    }

    #[test]
    fn normal_100fps_10ms_frames_keep_reflex_boost_armed() {
        let mut sleep_guard = SleepGuard::new();

        // Simulate 60 steady 10 ms (100 FPS) frames with normal 3 ms Reflex
        // driver sleeps and 10 ms submit-to-present periods.
        // Reflex Boost MUST stay armed (zero false CpuBudgetSaturated or
        // OvershootCooldown disarms).
        for f in 1..=60u64 {
            let (bypass, suspended) =
                sleep_guard.decide_with_suspend(false, false, 10_000);
            assert_eq!(bypass, SleepBypass::None, "frame {f} falsely bypassed Reflex");
            assert!(!suspended, "frame {f} falsely suspended Reflex driver");
            sleep_guard.observe_sleep(3_000, 10_000);
        }
        assert!(!sleep_guard.is_driver_suspended());
        assert_eq!(sleep_guard.cooldown_remaining(), 0);

        // Even 14 ms (71 FPS) gameplay and a single isolated >= 25 ms hitch stay armed;
        // only 2 consecutive >= 25 ms CPU stalls disarm.
        assert_eq!(
            sleep_guard.decide_with_suspend(false, false, 14_000),
            (SleepBypass::None, false)
        );
        assert_eq!(
            sleep_guard.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::None, false)
        );
        assert_eq!(
            sleep_guard.decide_with_suspend(false, false, CPU_SUBMIT_SATURATED_US),
            (SleepBypass::CpuBudgetSaturated, true)
        );
    }

    #[test]
    fn reflex_sleep_defaults_on_and_honors_disable_values() {
        assert!(parse_sleep_enabled(None));
        assert!(parse_sleep_enabled(Some("")));
        assert!(parse_sleep_enabled(Some("1")));
        assert!(parse_sleep_enabled(Some("true")));
        assert!(!parse_sleep_enabled(Some("0")));
        assert!(!parse_sleep_enabled(Some("off")));
        assert!(!parse_sleep_enabled(Some("FALSE")));
        assert!(!parse_sleep_enabled(Some(" no ")));
    }
}
