//! Opt-in deterministic whole-map high-speed flying + spinning camera slew
//! driver (`LARP_SLEW_CAM=whole_map`).
//!
//! Disabled by default: when `LARP_SLEW_CAM` is unset (or set to anything other
//! than `whole_map`), no hooks are installed and zero bytes are patched in the
//! title image.
//!
//! When enabled, a zero-collision `DEFAULT_SCRIPTED_CAMERA` flies along a
//! closed-loop Catmull-Rom spline across real Leonida / Vice City landmarks at
//! street/building altitude (`z = 6..35 m`) and jet speed (`250 m/s` default),
//! slicing straight through buildings, walls, bridges, and foliage while
//! continuously spinning yaw/pitch and driving `FOCUS_SET_POS(&pos, &vel)` so
//! world/LOD/texture/BVH/collision streaming is exercised at worst-case across
//! the entire map.

use std::f32::consts::{PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

/// Default horizontal/3D flight speed in meters per second (~900 km/h).
pub const DEFAULT_SPEED_MPS: f32 = 250.0;
/// Default continuous yaw spin rate in degrees per second (0.5 rev/s).
pub const DEFAULT_YAW_DPS: f32 = 180.0;
/// Default number of in-game ticks to wait after spawn before activating.
pub const DEFAULT_START_DELAY_FRAMES: u32 = 90;
/// Fixed deterministic simulation step per game tick (60 Hz).
pub const FIXED_TICK_DT_SEC: f64 = 1.0 / 60.0;
/// Poll interval for `LARP_SLEW_TRIGGER_FILE` in game ticks (~0.5s at 60 Hz).
pub const TRIGGER_POLL_INTERVAL_TICKS: u32 = 30;
/// Minimum allowed low-altitude camera height (meters).
pub const MIN_ALTITUDE_M: f32 = 6.0;
/// Maximum allowed low-altitude camera height (meters).
pub const MAX_ALTITUDE_M: f32 = 35.0;
/// Vertical field of view (degrees) for the scripted slew camera.
pub const DEFAULT_FOV_DEG: f32 = 75.0;
/// Pitch oscillation amplitude in radians (~18 degrees).
const PITCH_OSC_AMPLITUDE_RAD: f32 = 18.0 * PI / 180.0;
/// Pitch oscillation angular frequency in radians per second.
const PITCH_OSC_OMEGA: f64 = 1.15;
/// Arc-length lookup subdivisions per spline segment.
const SUBDIVISIONS_PER_SEGMENT: usize = 32;

/// A named landmark waypoint on the closed-loop whole-map flight path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waypoint {
    pub name: &'static str,
    pub pos: [f32; 3],
}

/// Real Leonida / Vice City landmark coordinates (from `ACDevkit/Kerosene`
/// `data/locations.txt`), ordered as a closed loop spanning the entire map at
/// low street/building-slicing altitude (`z = 10..24 m`).
pub const WHOLE_MAP_WAYPOINTS: &[Waypoint] = &[
    Waypoint { name: "Downtown Vice City", pos: [-568.9, -174.8, 18.0] },
    Waypoint { name: "Vice City Shoreline", pos: [-132.5, 153.5, 12.0] },
    Waypoint { name: "Starfish Island", pos: [906.3, 661.1, 14.0] },
    Waypoint { name: "Vice Beach / Ocean Beach", pos: [1761.6, 772.3, 16.0] },
    Waypoint { name: "Washington Island", pos: [1535.9, 2085.7, 20.0] },
    Waypoint { name: "Decor District", pos: [-244.9, 2211.5, 15.0] },
    Waypoint { name: "Waning Sands", pos: [-129.1, 4242.1, 18.0] },
    Waypoint { name: "Ambrosia", pos: [-2670.0, 3984.7, 22.0] },
    Waypoint { name: "Port Gellhorn / Kelly County", pos: [-6562.1, 3613.2, 16.0] },
    Waypoint { name: "Wild Hog Point", pos: [-7238.2, 3412.5, 14.0] },
    Waypoint { name: "Capri", pos: [-6862.2, 183.2, 15.0] },
    Waypoint { name: "Grassrivers / Buckskin Swamp", pos: [-3845.4, 1432.1, 10.0] },
    Waypoint { name: "Mariana / Hamlet", pos: [-2595.7, -3180.0, 14.0] },
    Waypoint { name: "Southwind / Leonida Keys West", pos: [-6378.2, -6399.7, 12.0] },
    Waypoint { name: "Key Lento / Leonida Keys East", pos: [-2484.2, -5856.4, 11.0] },
    Waypoint { name: "Vice City Airport", pos: [-2860.3, -273.3, 10.0] },
    Waypoint { name: "Port Vice City", pos: [511.3, -649.4, 14.0] },
    Waypoint { name: "Tequesta High-Rises", pos: [-902.3, -1060.0, 24.0] },
];

/// Parsed runtime configuration for `LARP_SLEW_CAM`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlewCamConfig {
    /// Flight speed along the spline in meters per second.
    pub speed_mps: f32,
    /// Continuous yaw rotation rate in degrees per second.
    pub yaw_dps: f32,
    /// In-game ticks to wait after spawn before taking over the camera.
    pub start_delay_frames: u32,
}

impl Default for SlewCamConfig {
    fn default() -> Self {
        Self {
            speed_mps: DEFAULT_SPEED_MPS,
            yaw_dps: DEFAULT_YAW_DPS,
            start_delay_frames: DEFAULT_START_DELAY_FRAMES,
        }
    }
}

impl SlewCamConfig {
    /// Parses a speed override in meters per second (`1.0..=2000.0`, finite, > 0).
    pub fn parse_speed_mps(raw: &str) -> Option<f32> {
        raw.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(1.0, 2_000.0))
    }

    /// Parses companion tuning overrides (`LARP_SLEW_SPEED_MPS`,
    /// `LARP_SLEW_YAW_DPS`, `LARP_SLEW_START_DELAY_FRAMES`) with safe defaults.
    pub fn parse_tuning(
        speed_mps: Option<&str>,
        yaw_dps: Option<&str>,
        start_delay_frames: Option<&str>,
    ) -> Self {
        let speed_mps = speed_mps
            .and_then(Self::parse_speed_mps)
            .unwrap_or(DEFAULT_SPEED_MPS);
        let yaw_dps = yaw_dps
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(-1_440.0, 1_440.0))
            .unwrap_or(DEFAULT_YAW_DPS);
        let start_delay_frames = start_delay_frames
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(DEFAULT_START_DELAY_FRAMES);
        Self {
            speed_mps,
            yaw_dps,
            start_delay_frames,
        }
    }

    /// Reads companion tuning variables from the process environment.
    pub fn tuning_from_env() -> Self {
        let speed = std::env::var("LARP_SLEW_SPEED_MPS").ok();
        let yaw = std::env::var("LARP_SLEW_YAW_DPS").ok();
        let delay = std::env::var("LARP_SLEW_START_DELAY_FRAMES").ok();
        Self::parse_tuning(speed.as_deref(), yaw.as_deref(), delay.as_deref())
    }

    /// Parses `LARP_SLEW_CAM` and its companion tuning variables from raw
    /// optional environment strings. Returns `None` unless `mode` is
    /// `"whole_map"` (ASCII case-insensitive, trimmed).
    pub fn parse_env(
        mode: Option<&str>,
        speed_mps: Option<&str>,
        yaw_dps: Option<&str>,
        start_delay_frames: Option<&str>,
    ) -> Option<Self> {
        let mode = mode?.trim();
        if !mode.eq_ignore_ascii_case("whole_map") {
            return None;
        }
        Some(Self::parse_tuning(speed_mps, yaw_dps, start_delay_frames))
    }

    /// Reads `LARP_SLEW_CAM`, `LARP_SLEW_SPEED_MPS`, `LARP_SLEW_YAW_DPS`, and
    /// `LARP_SLEW_START_DELAY_FRAMES` from the process environment.
    pub fn from_env() -> Option<Self> {
        let mode = std::env::var("LARP_SLEW_CAM").ok();
        let speed = std::env::var("LARP_SLEW_SPEED_MPS").ok();
        let yaw = std::env::var("LARP_SLEW_YAW_DPS").ok();
        let delay = std::env::var("LARP_SLEW_START_DELAY_FRAMES").ok();
        Self::parse_env(
            mode.as_deref(),
            speed.as_deref(),
            yaw.as_deref(),
            delay.as_deref(),
        )
    }
}

/// Live command parsed from `LARP_SLEW_TRIGGER_FILE`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SlewTriggerCommand {
    /// Activate `whole_map` jet-speed camera (optionally overriding speed in m/s).
    WholeMap { speed_mps: Option<f32> },
    /// Release the scripted camera + `FOCUS_CLEAR` and resume normal player camera.
    Off,
}

/// Parses the contents of `LARP_SLEW_TRIGGER_FILE`.
///
/// Supported commands (first non-empty line, ASCII case-insensitive, trimmed):
/// - `whole_map` -> `WholeMap { speed_mps: None }`
/// - `whole_map:<speed_mps>` -> `WholeMap { speed_mps: Some(clamped_mps) }`
/// - `off` | `normal` -> `Off`
pub fn parse_trigger_command(contents: &str) -> Option<SlewTriggerCommand> {
    let line = contents.lines().map(str::trim).find(|l| !l.is_empty())?;
    if line.eq_ignore_ascii_case("off") || line.eq_ignore_ascii_case("normal") {
        return Some(SlewTriggerCommand::Off);
    }
    if line.eq_ignore_ascii_case("whole_map") {
        return Some(SlewTriggerCommand::WholeMap { speed_mps: None });
    }
    if let Some((prefix, rest)) = line.split_once(':')
        && prefix.trim().eq_ignore_ascii_case("whole_map")
    {
        let speed = SlewCamConfig::parse_speed_mps(rest)?;
        return Some(SlewTriggerCommand::WholeMap {
            speed_mps: Some(speed),
        });
    }
    None
}

/// Low-overhead file poller for `LARP_SLEW_TRIGGER_FILE`.
///
/// Checks metadata (`mtime`, byte length) at most once every
/// [`TRIGGER_POLL_INTERVAL_TICKS`] ticks (~0.5s at 60 Hz) and only reads the
/// file when it appears or its metadata changes.
pub struct SlewTriggerPoller {
    path: PathBuf,
    ticks_until_poll: u32,
    last_stat: Option<(Option<SystemTime>, u64)>,
}

impl SlewTriggerPoller {
    /// Reads `LARP_SLEW_TRIGGER_FILE` from the process environment.
    /// Returns `None` when unset or empty (strictly opt-in, zero overhead).
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var("LARP_SLEW_TRIGGER_FILE").ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(Self::new(PathBuf::from(trimmed)))
    }

    /// Creates a poller watching `path`.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            ticks_until_poll: 0,
            last_stat: None,
        }
    }

    /// The trigger file path being watched.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Advances the tick counter and polls the trigger file when due.
    /// Returns `Some(cmd)` only when the file exists, its metadata changed
    /// since the last check, and its contents parse as a valid command.
    pub fn poll_if_due(&mut self) -> Option<SlewTriggerCommand> {
        if self.ticks_until_poll > 0 {
            self.ticks_until_poll -= 1;
            return None;
        }
        self.ticks_until_poll = TRIGGER_POLL_INTERVAL_TICKS.saturating_sub(1);

        let meta = std::fs::metadata(&self.path).ok()?;
        let stat = (meta.modified().ok(), meta.len());
        if self.last_stat == Some(stat) {
            return None;
        }
        let contents = std::fs::read_to_string(&self.path).ok()?;
        self.last_stat = Some(stat);
        parse_trigger_command(&contents)
    }
}

/// State transition emitted by [`SlewLiveState::apply_command`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SlewTransition {
    None,
    ActivateWholeMap { cfg: SlewCamConfig },
    Deactivate,
}

/// When `LARP_SLEW_WALLCLOCK=1` (default `false`), drive the `whole_map` spline
/// elapsed time from wall-clock `Instant` instead of `active_ticks * (1.0/60.0)`
/// so the camera flies the exact same `250 m/s` route at 60 FPS and 120+ FPS.
#[inline]
fn slew_wallclock_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LARP_SLEW_WALLCLOCK").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
        })
    })
}

/// Runtime mode state machine for boot-time `LARP_SLEW_CAM=whole_map` and
/// live `LARP_SLEW_TRIGGER_FILE` transitions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlewLiveState {
    base_cfg: SlewCamConfig,
    active_cfg: SlewCamConfig,
    active: bool,
    active_ticks: u64,
    activated_at: Option<std::time::Instant>,
    pending_camera_cut: bool,
}

impl SlewLiveState {
    /// Creates a new live state.
    ///
    /// When `boot_cfg` is `Some(cfg)` (`LARP_SLEW_CAM=whole_map`), starts
    /// active with that config (100% preserving boot-time behavior). Otherwise
    /// starts inactive until triggered live.
    pub fn new(boot_cfg: Option<SlewCamConfig>, base_cfg: SlewCamConfig) -> Self {
        match boot_cfg {
            Some(cfg) => Self {
                base_cfg: cfg,
                active_cfg: cfg,
                active: true,
                active_ticks: 0,
                activated_at: None,
                pending_camera_cut: true,
            },
            None => Self {
                base_cfg,
                active_cfg: base_cfg,
                active: false,
                active_ticks: 0,
                activated_at: None,
                pending_camera_cut: false,
            },
        }
    }

    /// Consumes and returns whether a scripted camera cut/teleport occurred
    /// since the last check (so temporal upscalers like DLSS can reset history).
    #[inline]
    pub fn take_camera_cut(&mut self) -> bool {
        std::mem::replace(&mut self.pending_camera_cut, false)
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    #[inline]
    pub fn active_cfg(&self) -> &SlewCamConfig {
        &self.active_cfg
    }

    #[inline]
    pub fn active_ticks(&self) -> u64 {
        self.active_ticks
    }

    /// Applies a parsed live trigger command and returns the resulting transition.
    pub fn apply_command(&mut self, cmd: SlewTriggerCommand) -> SlewTransition {
        match cmd {
            SlewTriggerCommand::WholeMap { speed_mps } => {
                let mut cfg = self.base_cfg;
                if let Some(speed) = speed_mps {
                    cfg.speed_mps = speed;
                }
                self.active_cfg = cfg;
                self.active = true;
                self.active_ticks = 0;
                self.activated_at = None;
                self.pending_camera_cut = true;
                SlewTransition::ActivateWholeMap { cfg }
            }
            SlewTriggerCommand::Off => {
                if self.active {
                    self.active = false;
                    self.active_ticks = 0;
                    self.activated_at = None;
                    self.pending_camera_cut = true;
                    SlewTransition::Deactivate
                } else {
                    SlewTransition::None
                }
            }
        }
    }

    /// Samples the spline for the current tick and advances `active_ticks`.
    pub fn next_sample(&mut self, spline: &WholeMapSpline) -> SlewSample {
        let elapsed_sec = if slew_wallclock_enabled() {
            let start = *self.activated_at.get_or_insert_with(std::time::Instant::now);
            start.elapsed().as_secs_f64()
        } else {
            self.active_ticks as f64 * FIXED_TICK_DT_SEC
        };
        let sample = spline.sample(elapsed_sec, &self.active_cfg);
        self.active_ticks = self.active_ticks.wrapping_add(1);
        sample
    }
}

/// Deterministic camera pose + streaming velocity at a given elapsed time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlewSample {
    /// World position `(x, y, z)` in meters.
    pub pos: [f32; 3],
    /// World velocity `(vx, vy, vz)` in meters per second.
    pub vel: [f32; 3],
    /// Camera rotation `(pitch, roll, yaw)` in radians (rotation order 2).
    pub rot_rad: [f32; 3],
    /// Index of the current spline segment (nearest starting waypoint).
    pub segment: usize,
}

/// Precomputed arc-length table for constant-speed sampling of the closed-loop
/// Catmull-Rom spline.
pub struct WholeMapSpline {
    waypoints: &'static [Waypoint],
    /// Cumulative arc length at each sample index `0..=total_samples`.
    cum_len: Vec<f64>,
    total_len: f64,
}

impl WholeMapSpline {
    /// Returns the shared, lazily initialized whole-map spline table.
    pub fn global() -> &'static Self {
        static SPLINE: OnceLock<WholeMapSpline> = OnceLock::new();
        SPLINE.get_or_init(|| Self::new(WHOLE_MAP_WAYPOINTS))
    }

    /// Builds an arc-length-parameterized closed-loop Catmull-Rom spline over
    /// `waypoints` (must contain at least 4 points).
    pub fn new(waypoints: &'static [Waypoint]) -> Self {
        assert!(waypoints.len() >= 4, "closed-loop spline requires at least 4 waypoints");
        let n = waypoints.len();
        let total_samples = n * SUBDIVISIONS_PER_SEGMENT;
        let mut cum_len = Vec::with_capacity(total_samples + 1);
        cum_len.push(0.0);
        let mut prev = eval_catmull_rom_pos(waypoints, 0, 0.0);
        let mut acc = 0.0f64;
        for seg in 0..n {
            for step in 1..=SUBDIVISIONS_PER_SEGMENT {
                let t = step as f32 / SUBDIVISIONS_PER_SEGMENT as f32;
                let cur = eval_catmull_rom_pos(waypoints, seg, t);
                let dx = (cur[0] - prev[0]) as f64;
                let dy = (cur[1] - prev[1]) as f64;
                let dz = (cur[2] - prev[2]) as f64;
                acc += (dx * dx + dy * dy + dz * dz).sqrt();
                cum_len.push(acc);
                prev = cur;
            }
        }
        Self {
            waypoints,
            cum_len,
            total_len: acc,
        }
    }

    /// Total closed-loop perimeter length in meters.
    pub fn total_length_m(&self) -> f64 {
        self.total_len
    }

    /// Samples the closed-loop spline at `elapsed_sec` for `cfg`.
    pub fn sample(&self, elapsed_sec: f64, cfg: &SlewCamConfig) -> SlewSample {
        let elapsed = if elapsed_sec.is_finite() && elapsed_sec >= 0.0 {
            elapsed_sec
        } else {
            0.0
        };
        let dist = (elapsed * cfg.speed_mps as f64).rem_euclid(self.total_len);
        let (seg, t) = self.param_at_distance(dist);
        let pos = eval_catmull_rom_pos(self.waypoints, seg, t);
        let deriv = eval_catmull_rom_deriv(self.waypoints, seg, t);
        let dlen = (deriv[0] * deriv[0] + deriv[1] * deriv[1] + deriv[2] * deriv[2]).sqrt();
        let vel = if dlen > 1e-6 {
            let scale = cfg.speed_mps / dlen;
            [deriv[0] * scale, deriv[1] * scale, deriv[2] * scale]
        } else {
            [cfg.speed_mps, 0.0, 0.0]
        };

        let yaw_rad = wrap_angle_rad((elapsed * (cfg.yaw_dps as f64).to_radians()) as f32);
        let pitch_rad = ((elapsed * PITCH_OSC_OMEGA).sin() as f32) * PITCH_OSC_AMPLITUDE_RAD;
        let roll_rad = 0.0;

        SlewSample {
            pos,
            vel,
            rot_rad: [pitch_rad, roll_rad, yaw_rad],
            segment: seg,
        }
    }

    /// Maps an arc-length distance `dist in [0, total_len)` to `(segment, t)`.
    fn param_at_distance(&self, dist: f64) -> (usize, f32) {
        let idx = match self.cum_len.binary_search_by(|v| v.total_cmp(&dist)) {
            Ok(i) => i.min(self.cum_len.len() - 2),
            Err(i) => i.saturating_sub(1).min(self.cum_len.len() - 2),
        };
        let d0 = self.cum_len[idx];
        let d1 = self.cum_len[idx + 1];
        let frac = if d1 > d0 {
            ((dist - d0) / (d1 - d0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let seg = idx / SUBDIVISIONS_PER_SEGMENT;
        let sub = idx % SUBDIVISIONS_PER_SEGMENT;
        let t = ((sub as f64 + frac) / SUBDIVISIONS_PER_SEGMENT as f64) as f32;
        (seg % self.waypoints.len(), t)
    }
}

/// Evaluates uniform closed-loop Catmull-Rom position on segment `seg`,
/// `t in [0, 1]`, clamping `z` to `[MIN_ALTITUDE_M, MAX_ALTITUDE_M]`.
fn eval_catmull_rom_pos(waypoints: &[Waypoint], seg: usize, t: f32) -> [f32; 3] {
    let n = waypoints.len();
    let p0 = waypoints[(seg + n - 1) % n].pos;
    let p1 = waypoints[seg % n].pos;
    let p2 = waypoints[(seg + 1) % n].pos;
    let p3 = waypoints[(seg + 2) % n].pos;
    let t2 = t * t;
    let t3 = t2 * t;

    let eval_axis = |i: usize| -> f32 {
        0.5 * ((2.0 * p1[i])
            + (-p0[i] + p2[i]) * t
            + (2.0 * p0[i] - 5.0 * p1[i] + 4.0 * p2[i] - p3[i]) * t2
            + (-p0[i] + 3.0 * p1[i] - 3.0 * p2[i] + p3[i]) * t3)
    };

    [
        eval_axis(0),
        eval_axis(1),
        eval_axis(2).clamp(MIN_ALTITUDE_M, MAX_ALTITUDE_M),
    ]
}

/// Evaluates the derivative `dp/dt` of the uniform closed-loop Catmull-Rom
/// spline on segment `seg` at `t in [0, 1]`.
fn eval_catmull_rom_deriv(waypoints: &[Waypoint], seg: usize, t: f32) -> [f32; 3] {
    let n = waypoints.len();
    let p0 = waypoints[(seg + n - 1) % n].pos;
    let p1 = waypoints[seg % n].pos;
    let p2 = waypoints[(seg + 1) % n].pos;
    let p3 = waypoints[(seg + 2) % n].pos;
    let t2 = t * t;

    let eval_axis = |i: usize| -> f32 {
        0.5 * ((-p0[i] + p2[i])
            + 2.0 * (2.0 * p0[i] - 5.0 * p1[i] + 4.0 * p2[i] - p3[i]) * t
            + 3.0 * (-p0[i] + 3.0 * p1[i] - 3.0 * p2[i] + p3[i]) * t2)
    };

    [eval_axis(0), eval_axis(1), eval_axis(2)]
}

/// Wraps an angle in radians into `[-PI, PI]`.
fn wrap_angle_rad(rad: f32) -> f32 {
    let mut a = (rad + PI).rem_euclid(TAU) - PI;
    if !a.is_finite() {
        a = 0.0;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parsing_is_strictly_opt_in_and_disabled_by_default() {
        assert_eq!(SlewCamConfig::parse_env(None, None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some(""), None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some("0"), None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some("off"), None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some("false"), None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some("1"), None, None, None), None);
        assert_eq!(SlewCamConfig::parse_env(Some("invalid"), None, None, None), None);

        let def = SlewCamConfig::parse_env(Some("whole_map"), None, None, None)
            .expect("whole_map enables slew cam");
        assert_eq!(def, SlewCamConfig::default());
        assert_eq!(def.speed_mps, 250.0);
        assert_eq!(def.yaw_dps, 180.0);
        assert_eq!(def.start_delay_frames, 90);

        let custom = SlewCamConfig::parse_env(
            Some("  WHOLE_MAP "),
            Some("180.0"),
            Some("-360.0"),
            Some("120"),
        )
        .expect("case-insensitive whole_map");
        assert_eq!(custom.speed_mps, 180.0);
        assert_eq!(custom.yaw_dps, -360.0);
        assert_eq!(custom.start_delay_frames, 120);

        // Invalid numeric overrides fall back to safe defaults.
        let fallback = SlewCamConfig::parse_env(
            Some("whole_map"),
            Some("-5.0"),
            Some("nan"),
            Some("abc"),
        )
        .unwrap();
        assert_eq!(fallback, SlewCamConfig::default());
    }

    #[test]
    fn spline_is_continuous_closed_loop_constant_speed_and_low_altitude() {
        let spline = WholeMapSpline::global();
        let cfg = SlewCamConfig::default();
        let total = spline.total_length_m();
        assert!(total > 35_000.0, "whole-map loop should span >35 km, got {total:.1} m");

        let lap_sec = total / cfg.speed_mps as f64;
        let steps = 2_000usize;
        let dt = lap_sec / steps as f64;
        let expected_step_dist = cfg.speed_mps as f64 * dt;

        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        let mut prev = spline.sample(0.0, &cfg);
        for i in 1..=steps {
            let t = i as f64 * dt;
            let cur = spline.sample(t, &cfg);
            assert!(cur.pos.iter().all(|v| v.is_finite()));
            assert!(cur.vel.iter().all(|v| v.is_finite()));
            assert!(cur.rot_rad.iter().all(|v| v.is_finite()));

            // Low-altitude ground/building-slicing envelope.
            assert!(
                (MIN_ALTITUDE_M..=MAX_ALTITUDE_M).contains(&cur.pos[2]),
                "z={} out of [{MIN_ALTITUDE_M}, {MAX_ALTITUDE_M}] at t={t}",
                cur.pos[2]
            );

            // Velocity magnitude matches configured speed_mps.
            let vmag = (cur.vel[0] * cur.vel[0]
                + cur.vel[1] * cur.vel[1]
                + cur.vel[2] * cur.vel[2])
                .sqrt();
            assert!(
                (vmag - cfg.speed_mps).abs() < 1e-2,
                "vel magnitude {vmag} != {}",
                cfg.speed_mps
            );

            // Step continuity: no sudden jumps along the path.
            let dx = (cur.pos[0] - prev.pos[0]) as f64;
            let dy = (cur.pos[1] - prev.pos[1]) as f64;
            let dz = (cur.pos[2] - prev.pos[2]) as f64;
            let step_dist = (dx * dx + dy * dy + dz * dz).sqrt();
            assert!(
                step_dist <= expected_step_dist * 1.15 + 0.5,
                "discontinuity at step {i}: step_dist={step_dist:.2}, expected~{expected_step_dist:.2}"
            );

            min_x = min_x.min(cur.pos[0]);
            max_x = max_x.max(cur.pos[0]);
            min_y = min_y.min(cur.pos[1]);
            max_y = max_y.max(cur.pos[1]);
            prev = cur;
        }

        // Closed-loop wrap continuity: t = lap_sec returns to t = 0.
        let start = spline.sample(0.0, &cfg);
        let end = spline.sample(lap_sec, &cfg);
        let wrap_err = ((end.pos[0] - start.pos[0]).powi(2)
            + (end.pos[1] - start.pos[1]).powi(2)
            + (end.pos[2] - start.pos[2]).powi(2))
            .sqrt();
        assert!(wrap_err < 1e-2, "loop wrap error {wrap_err} m");

        // Whole-map spatial coverage (Leonida Keys to Northern counties, West coast to Vice Beach).
        assert!(min_x < -7_000.0 && max_x > 1_700.0, "x range [{min_x}, {max_x}]");
        assert!(min_y < -6_300.0 && max_y > 4_200.0, "y range [{min_y}, {max_y}]");
    }

    #[test]
    fn sampling_is_deterministic_and_spins_yaw_and_pitch() {
        let spline = WholeMapSpline::global();
        let cfg = SlewCamConfig::default();

        let a1 = spline.sample(12.5, &cfg);
        let a2 = spline.sample(12.5, &cfg);
        assert_eq!(a1, a2);

        // At yaw_dps = 180, t = 0.5s -> +90 deg (+PI/2 rad); t = 1.0s -> PI or -PI.
        let half = spline.sample(0.5, &cfg);
        assert!((half.rot_rad[2] - PI / 2.0).abs() < 1e-4);
        assert!(half.rot_rad[0].abs() > 0.1, "pitch oscillates away from 0");
        assert_eq!(half.rot_rad[1], 0.0, "roll stays 0");
    }

    #[test]
    fn trigger_command_parsing_supports_whole_map_speed_off_and_normal() {
        assert_eq!(parse_trigger_command(""), None);
        assert_eq!(parse_trigger_command("   \r\n  "), None);
        assert_eq!(parse_trigger_command("unknown"), None);
        assert_eq!(parse_trigger_command("whole_map:"), None);
        assert_eq!(parse_trigger_command("whole_map:abc"), None);
        assert_eq!(parse_trigger_command("whole_map:-10"), None);
        assert_eq!(parse_trigger_command("whole_map:0"), None);
        assert_eq!(parse_trigger_command("whole_map:nan"), None);
        assert_eq!(parse_trigger_command("whole_map:inf"), None);

        assert_eq!(
            parse_trigger_command("whole_map"),
            Some(SlewTriggerCommand::WholeMap { speed_mps: None })
        );
        assert_eq!(
            parse_trigger_command("\n  WHOLE_MAP \r\n# ignored"),
            Some(SlewTriggerCommand::WholeMap { speed_mps: None })
        );
        assert_eq!(
            parse_trigger_command("whole_map:350"),
            Some(SlewTriggerCommand::WholeMap {
                speed_mps: Some(350.0)
            })
        );
        assert_eq!(
            parse_trigger_command("WHOLE_MAP: 180.5\n"),
            Some(SlewTriggerCommand::WholeMap {
                speed_mps: Some(180.5)
            })
        );
        // Out-of-range positive speeds clamp safely to [1.0, 2000.0].
        assert_eq!(
            parse_trigger_command("whole_map:9999"),
            Some(SlewTriggerCommand::WholeMap {
                speed_mps: Some(2_000.0)
            })
        );
        assert_eq!(
            parse_trigger_command("whole_map:0.25"),
            Some(SlewTriggerCommand::WholeMap {
                speed_mps: Some(1.0)
            })
        );
        assert_eq!(parse_trigger_command("off"), Some(SlewTriggerCommand::Off));
        assert_eq!(
            parse_trigger_command("  OFF \r\n"),
            Some(SlewTriggerCommand::Off)
        );
        assert_eq!(
            parse_trigger_command("normal"),
            Some(SlewTriggerCommand::Off)
        );
        assert_eq!(
            parse_trigger_command("NORMAL"),
            Some(SlewTriggerCommand::Off)
        );
    }

    #[test]
    fn live_state_transitions_reset_waypoint_and_preserve_boot_mode() {
        let spline = WholeMapSpline::global();
        let base_cfg = SlewCamConfig::default();

        // 1. Trigger-only mode starts inactive; `off` while inactive is a no-op.
        let mut live = SlewLiveState::new(None, base_cfg);
        assert!(!live.is_active());
        assert_eq!(live.apply_command(SlewTriggerCommand::Off), SlewTransition::None);
        assert!(!live.is_active());

        // 2. Activating `whole_map` starts at waypoint 0 (`active_ticks == 0`).
        let tr = live.apply_command(SlewTriggerCommand::WholeMap { speed_mps: None });
        assert_eq!(tr, SlewTransition::ActivateWholeMap { cfg: base_cfg });
        assert!(live.is_active());
        assert_eq!(live.active_ticks(), 0);
        let first = live.next_sample(spline);
        assert_eq!(first.segment, 0);
        assert_eq!(live.active_ticks(), 1);

        // Advance well past waypoint 0.
        for _ in 0..300 {
            live.next_sample(spline);
        }
        assert!(live.active_ticks() > 300);

        // 3. Re-triggering with a speed override resets waypoint index to 0 and applies speed.
        let tr2 = live.apply_command(SlewTriggerCommand::WholeMap {
            speed_mps: Some(400.0),
        });
        let expected_cfg = SlewCamConfig {
            speed_mps: 400.0,
            ..base_cfg
        };
        assert_eq!(tr2, SlewTransition::ActivateWholeMap { cfg: expected_cfg });
        assert_eq!(live.active_ticks(), 0);
        assert_eq!(live.active_cfg().speed_mps, 400.0);
        assert_eq!(live.next_sample(spline).segment, 0);

        // 4. `off` deactivates cleanly and resets ticks.
        assert_eq!(
            live.apply_command(SlewTriggerCommand::Off),
            SlewTransition::Deactivate
        );
        assert!(!live.is_active());
        assert_eq!(live.active_ticks(), 0);
        assert_eq!(live.apply_command(SlewTriggerCommand::Off), SlewTransition::None);

        // 5. Boot-time `LARP_SLEW_CAM=whole_map` starts active immediately with boot config.
        let boot_cfg = SlewCamConfig {
            speed_mps: 300.0,
            yaw_dps: 90.0,
            start_delay_frames: 45,
        };
        let mut boot_live = SlewLiveState::new(Some(boot_cfg), base_cfg);
        assert!(boot_live.is_active());
        assert_eq!(*boot_live.active_cfg(), boot_cfg);
        assert!(boot_live.take_camera_cut());
        assert!(!boot_live.take_camera_cut());

        // 6. Camera-cut flag fires once on live activation, re-trigger, and deactivation.
        let mut cut_live = SlewLiveState::new(None, base_cfg);
        assert!(!cut_live.take_camera_cut());
        assert_eq!(cut_live.apply_command(SlewTriggerCommand::Off), SlewTransition::None);
        assert!(!cut_live.take_camera_cut());
        let _ = cut_live.apply_command(SlewTriggerCommand::WholeMap { speed_mps: None });
        assert!(cut_live.take_camera_cut());
        assert!(!cut_live.take_camera_cut());
        let _ = cut_live.apply_command(SlewTriggerCommand::WholeMap { speed_mps: Some(250.0) });
        assert!(cut_live.take_camera_cut());
        let _ = cut_live.apply_command(SlewTriggerCommand::Off);
        assert!(cut_live.take_camera_cut());
        assert!(!cut_live.take_camera_cut());
    }

    #[test]
    fn trigger_poller_respects_cadence_and_detects_file_updates() {
        let unique = format!(
            "larp-slew-trigger-test-{}-{}.txt",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_file(&path);

        let mut poller = SlewTriggerPoller::new(path.clone());
        assert_eq!(poller.path(), path.as_path());

        // Tick 0: file does not exist -> None.
        assert_eq!(poller.poll_if_due(), None);

        // Write `whole_map:320` while between polls: ticks 1..29 do not touch disk.
        std::fs::write(&path, "whole_map:320\n").unwrap();
        for _ in 1..TRIGGER_POLL_INTERVAL_TICKS {
            assert_eq!(poller.poll_if_due(), None);
        }

        // Tick 30: polls and sees `whole_map:320`.
        assert_eq!(
            poller.poll_if_due(),
            Some(SlewTriggerCommand::WholeMap {
                speed_mps: Some(320.0)
            })
        );

        // Unchanged file on next due poll -> None (no duplicate firing).
        for _ in 1..TRIGGER_POLL_INTERVAL_TICKS {
            assert_eq!(poller.poll_if_due(), None);
        }
        assert_eq!(poller.poll_if_due(), None);

        // Overwrite with `off` (different length -> detected even on coarse mtime FS).
        std::fs::write(&path, "off\n").unwrap();
        for _ in 1..TRIGGER_POLL_INTERVAL_TICKS {
            assert_eq!(poller.poll_if_due(), None);
        }
        assert_eq!(poller.poll_if_due(), Some(SlewTriggerCommand::Off));

        let _ = std::fs::remove_file(&path);
    }
}
