//! Deterministic monkey controller input driver (`LARP_MONKEY_PRESET`,
//! `LARP_MONKEY_SCRIPT`, `LARP_MONKEY_SEED`, `LARP_MONKEY_WARMUP_FRAMES`).
//!
//! When neither `LARP_MONKEY_PRESET` nor `LARP_MONKEY_SCRIPT` is set,
//! [`wrap`] returns the underlying [`Source`] unchanged (zero runtime overhead).
//!
//! When enabled, the driver stays transparent until live 3D rendering begins
//! (`larp_gpu::queue::live_3d_start()` reports the first >= 500-draw frame)
//! plus any configured `LARP_MONKEY_WARMUP_FRAMES`, keeping `LARP_SKIP_INTRO`
//! and `LARP_INPUT_SCRIPT` menu auto-advance completely intact. Once active,
//! it injects deterministic, live-3D-frame-keyed [`PadState`] readings on host
//! slot 0 (which is reported connected even without a physical controller),
//! logging `[monkey] active preset=... seed=...` once at activation.

use std::f32::consts::TAU;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, Source, UP, VIEW, X, Y,
};

const DEFAULT_SEED: u64 = 1337;
const MENU_AUTO_INITIAL_DELAY: Duration = Duration::from_secs(1);
const MENU_AUTO_PERIOD: Duration = Duration::from_secs(3);
const MENU_AUTO_HOLD: Duration = Duration::from_millis(200);

fn parse_menu_auto(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v.eq_ignore_ascii_case("0")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => true,
    }
}

const BUTTONS: [(&str, u32); 14] = [
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("MENU", MENU),
    ("VIEW", VIEW),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
    ("LEFT_SHOULDER", LEFT_SHOULDER),
    ("RIGHT_SHOULDER", RIGHT_SHOULDER),
    ("LEFT_STICK", LEFT_STICK),
    ("RIGHT_STICK", RIGHT_STICK),
];

/// Built-in deterministic monkey presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Preset {
    /// Slow walk forward + smooth 360-degree right-stick yaw/pitch camera sweep
    /// + sprint burst + turn back.
    SweepWalk,
    /// Rapid deterministic multi-angle camera pans + strafe/sprint/aim toggles
    /// + seeded PRNG micro-inputs.
    StressPan,
    /// Hold RT throttle + smooth steering weave + camera orbit + brake/reverse.
    DriveCruise,
    /// Full-deflection high-speed horizontal right-stick yaw whip (+1.0 right
    /// for 120 frames, reverse -1.0 left for 120 frames, alternating with pitch
    /// sweep + sprint forward) to stress frustum streaming, descriptor tables,
    /// RT BLAS/TLAS updates, and VRAM/RAM residency across 360 degrees.
    RapidYawStress,
    /// High-speed open-world map slew combining full-throttle vehicle drive
    /// (`RT = 1.0`), full-speed on-foot sprint (`left_y = 1.0` + rapid
    /// alternating `A` taps), and wide sweeping steering (`left_x`) + camera
    /// look sweeps (`right_x`/`right_y`) to continuously traverse world
    /// sectors and stress chunk streaming, LODs, textures, VRAM/RAM residency,
    /// and RT BLAS/TLAS updates.
    RapidSlewStress,
}

impl Preset {
    fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "sweep_walk" | "sweep-walk" => Some(Self::SweepWalk),
            "stress_pan" | "stress-pan" => Some(Self::StressPan),
            "drive_cruise" | "drive-cruise" => Some(Self::DriveCruise),
            "rapid_yaw_stress" | "rapid-yaw-stress" => Some(Self::RapidYawStress),
            "rapid_slew_stress" | "rapid-slew-stress" => Some(Self::RapidSlewStress),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::SweepWalk => "sweep_walk",
            Self::StressPan => "stress_pan",
            Self::DriveCruise => "drive_cruise",
            Self::RapidYawStress => "rapid_yaw_stress",
            Self::RapidSlewStress => "rapid_slew_stress",
        }
    }
}

/// One frame-keyed entry in a custom `LARP_MONKEY_SCRIPT` timeline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Keyframe {
    pub frame: u64,
    pub pad: PadState,
}

/// Parsed custom timeline (CSV or JSON).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Timeline {
    pub frames: Vec<Keyframe>,
    pub loop_frames: Option<u64>,
    pub warmup_frames: Option<u64>,
}

impl Timeline {
    fn sample(&self, live_frame: u64) -> PadState {
        if self.frames.is_empty() {
            return PadState::default();
        }
        let f = match self.loop_frames {
            Some(period) if period > 0 => live_frame % period,
            _ => live_frame,
        };
        // Piecewise-constant: last keyframe with kf.frame <= f.
        match self.frames.binary_search_by_key(&f, |kf| kf.frame) {
            Ok(idx) => self.frames[idx].pad,
            Err(0) => PadState::default(),
            Err(idx) => self.frames[idx - 1].pad,
        }
    }
}

enum Program {
    Builtin(Preset),
    Custom { name: String, timeline: Timeline },
}

impl Program {
    fn name(&self) -> &str {
        match self {
            Self::Builtin(p) => p.as_str(),
            Self::Custom { name, .. } => name.as_str(),
        }
    }

    fn sample(&self, live_frame: u64, seed: u64) -> PadState {
        match self {
            Self::Builtin(preset) => sample_preset(*preset, live_frame, seed),
            Self::Custom { timeline, .. } => timeline.sample(live_frame),
        }
    }
}

/// Stateless SplitMix64 mixing function for deterministic per-frame PRNG.
#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministic float in `[-1.0, 1.0]` from `(seed, channel, bucket)`.
#[inline]
fn hash_signed(seed: u64, channel: u64, bucket: u64) -> f32 {
    let h = splitmix64(
        seed ^ channel
            .wrapping_mul(0x517C_C1B7_2722_0A95)
            .wrapping_add(bucket.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
    );
    // Top 24 bits -> [0, 1] -> [-1, 1]
    let u = ((h >> 40) as f32) / ((1u32 << 24) as f32);
    (u * 2.0 - 1.0).clamp(-1.0, 1.0)
}

/// Deterministic float in `[0.0, 1.0]` from `(seed, channel, bucket)`.
#[inline]
fn hash_unit(seed: u64, channel: u64, bucket: u64) -> f32 {
    let h = splitmix64(
        seed ^ channel
            .wrapping_mul(0x517C_C1B7_2722_0A95)
            .wrapping_add(bucket.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
    );
    (((h >> 40) as f32) / ((1u32 << 24) as f32)).clamp(0.0, 1.0)
}

/// Pure deterministic controller state for `(preset, live_frame, seed)`.
pub(super) fn sample_preset(preset: Preset, live_frame: u64, seed: u64) -> PadState {
    match preset {
        Preset::SweepWalk => sample_sweep_walk(live_frame, seed),
        Preset::StressPan => sample_stress_pan(live_frame, seed),
        Preset::DriveCruise => sample_drive_cruise(live_frame, seed),
        Preset::RapidYawStress => sample_rapid_yaw_stress(live_frame, seed),
        Preset::RapidSlewStress => sample_rapid_slew_stress(live_frame, seed),
    }
}

fn sample_sweep_walk(live_frame: u64, seed: u64) -> PadState {
    // Seed-derived phase offset in [0, 2*pi) so different seeds start at
    // distinct angles while staying smooth and repeatable.
    let phase_off = if seed == 0 {
        0.0
    } else {
        hash_unit(seed, 1, 0) * TAU
    };
    let cycle = live_frame % 900;
    let f = cycle as f32;
    let mut pad = PadState::default();

    if cycle < 360 {
        // Phase 0: slow walk forward + smooth 360-degree right-stick yaw/pitch sweep.
        pad.left_x = (0.10 * (f * TAU / 360.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.left_y = 0.55;
        pad.right_x = 0.45;
        pad.right_y = (0.18 * (f * TAU / 180.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else if cycle < 540 {
        // Phase 1: sprint burst with gentle weave + counter-pan.
        let t = (cycle - 360) as f32;
        pad.buttons = A;
        pad.left_x = (0.25 * (t * TAU / 120.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.left_y = 1.0;
        pad.right_x = -0.35;
        pad.right_y = (0.12 * (t * TAU / 90.0).cos()).clamp(-1.0, 1.0);
    } else if cycle < 720 {
        // Phase 2: turn back around + pitch sweep.
        let t = (cycle - 540) as f32;
        pad.left_y = -0.50;
        pad.right_x = 0.70;
        pad.right_y = (-0.18 * (t * TAU / 180.0).sin()).clamp(-1.0, 1.0);
    } else {
        // Phase 3: steady walk + reverse 360 yaw sweep.
        let t = (cycle - 720) as f32;
        pad.left_y = 0.60;
        pad.right_x = -0.50;
        pad.right_y = (0.20 * (t * TAU / 180.0 + phase_off).cos()).clamp(-1.0, 1.0);
    }

    pad
}

fn sample_stress_pan(live_frame: u64, seed: u64) -> PadState {
    // Rapid deterministic camera angle changes every 45 frames + seeded micro-inputs.
    let pan_bucket = live_frame / 45;
    let micro_bucket = live_frame / 9;
    let strafe_bucket = live_frame / 30;

    let yaw_sign = if hash_signed(seed, 10, pan_bucket) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let yaw_mag = 0.65 + 0.35 * hash_unit(seed, 11, pan_bucket);
    let pitch = 0.45 * hash_signed(seed, 12, pan_bucket);
    let micro_rx = 0.12 * hash_signed(seed, 13, micro_bucket);
    let micro_ry = 0.10 * hash_signed(seed, 14, micro_bucket);

    let strafe = if strafe_bucket % 2 == 0 { 0.85 } else { -0.85 };
    let forward = if (live_frame / 60) % 3 == 2 { -0.60 } else { 1.0 };

    let mut buttons = 0u32;
    // Sprint burst on alternating 60-frame windows.
    if (live_frame / 30) % 2 == 0 {
        buttons |= A;
    }
    // Periodic vault/jump pulse (6 frames every 150 frames).
    if live_frame % 150 < 6 {
        buttons |= X;
    }
    // Periodic crouch/click toggle (4 frames every 180 frames).
    if live_frame % 180 >= 90 && live_frame % 180 < 94 {
        buttons |= LEFT_STICK;
    }

    // Aim toggle (left trigger) for 30 frames every 90 frames.
    let left_trigger = if live_frame % 90 < 30 { 0.95 } else { 0.0 };

    PadState {
        buttons,
        left_trigger,
        right_trigger: 0.0,
        left_x: (strafe + 0.10 * hash_signed(seed, 15, micro_bucket)).clamp(-1.0, 1.0),
        left_y: forward,
        right_x: (yaw_sign * yaw_mag + micro_rx).clamp(-1.0, 1.0),
        right_y: (pitch + micro_ry).clamp(-1.0, 1.0),
    }
}

fn sample_drive_cruise(live_frame: u64, seed: u64) -> PadState {
    let phase_off = if seed == 0 {
        0.0
    } else {
        hash_unit(seed, 20, 0) * TAU
    };
    let cycle = live_frame % 900;
    let f = cycle as f32;
    let mut pad = PadState::default();

    if cycle < 600 {
        // Cruise forward: steady RT throttle + smooth steering weave + camera orbit.
        pad.right_trigger = 0.85;
        pad.left_x = (0.45 * (f * TAU / 240.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.right_x = (0.38 * (f * TAU / 300.0 + phase_off).cos()).clamp(-1.0, 1.0);
        pad.right_y = (0.10 * (f * TAU / 200.0).sin()).clamp(-1.0, 1.0);
    } else if cycle < 720 {
        // Hard brake + tight turn + look into apex.
        pad.left_trigger = 0.80;
        pad.left_x = 0.75;
        pad.right_x = -0.55;
    } else if cycle < 810 {
        // Reverse out.
        pad.left_trigger = 0.65;
        pad.left_x = -0.60;
        pad.right_x = 0.50;
    } else {
        // Full-throttle exit straight.
        pad.right_trigger = 1.0;
        pad.left_x = -0.20;
    }

    pad
}

fn sample_rapid_yaw_stress(live_frame: u64, seed: u64) -> PadState {
    let phase_off = if seed == 0 {
        0.0
    } else {
        hash_unit(seed, 30, 0) * TAU
    };
    let cycle = live_frame % 480;
    let mut pad = PadState::default();
    // Sprint forward continuously to force streaming + RT TLAS/BLAS updates.
    pad.buttons = A;
    pad.left_y = 1.0;

    if cycle < 120 {
        // Phase 0: full-deflection right yaw whip (+1.0 for 120 frames) + gentle pitch wave.
        let t = cycle as f32;
        pad.right_x = 1.0;
        pad.right_y = (0.25 * (t * TAU / 120.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else if cycle < 240 {
        // Phase 1: full-deflection left yaw whip (-1.0 for 120 frames) + counter pitch wave.
        let t = (cycle - 120) as f32;
        pad.right_x = -1.0;
        pad.right_y = (-0.25 * (t * TAU / 120.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else if cycle < 360 {
        // Phase 2: full-deflection right yaw whip + wide vertical pitch sweep + strafe.
        let t = (cycle - 240) as f32;
        pad.left_x = (0.35 * (t * TAU / 60.0 + phase_off).cos()).clamp(-1.0, 1.0);
        pad.right_x = 1.0;
        pad.right_y = (0.65 * (t * TAU / 60.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else {
        // Phase 3: full-deflection left yaw whip + wide vertical pitch sweep + counter strafe.
        let t = (cycle - 360) as f32;
        pad.left_x = (-0.35 * (t * TAU / 60.0 + phase_off).cos()).clamp(-1.0, 1.0);
        pad.right_x = -1.0;
        pad.right_y = (-0.65 * (t * TAU / 60.0 + phase_off).sin()).clamp(-1.0, 1.0);
    }

    pad
}

fn sample_rapid_slew_stress(live_frame: u64, seed: u64) -> PadState {
    let phase_off = if seed == 0 {
        0.0
    } else {
        hash_unit(seed, 40, 0) * TAU
    };
    let cycle = live_frame % 600;
    let mut pad = PadState::default();

    // Combine full-throttle vehicle drive (RT = 1.0) + full-speed on-foot
    // sprint (left_y = 1.0 + rapid alternating A sprint taps) so whether on
    // foot OR in a vehicle the player traverses world sectors at top speed.
    pad.left_y = 1.0;
    pad.right_trigger = 1.0;
    if (live_frame / 4) % 2 == 0 {
        pad.buttons = A;
    }

    if cycle < 150 {
        // Phase 0: high-speed forward push + gentle right weave + wide right camera sweep.
        let t = cycle as f32;
        pad.left_x = (0.45 * (t * TAU / 150.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.right_x = (0.80 + 0.15 * (t * TAU / 75.0 + phase_off).cos()).clamp(-1.0, 1.0);
        pad.right_y = (0.25 * (t * TAU / 150.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else if cycle < 300 {
        // Phase 1: wide left steering sweep + wide left camera sweep.
        let t = (cycle - 150) as f32;
        pad.left_x = (-0.55 * (t * TAU / 150.0 + phase_off).sin() - 0.15).clamp(-1.0, 1.0);
        pad.right_x = (-0.80 - 0.15 * (t * TAU / 75.0 + phase_off).cos()).clamp(-1.0, 1.0);
        pad.right_y = (-0.30 * (t * TAU / 150.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else if cycle < 450 {
        // Phase 2: fast S-curve slalom + full-deflection right camera slew + wide pitch sweep.
        let t = (cycle - 300) as f32;
        pad.left_x = (0.65 * (t * TAU / 75.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.right_x = 1.0;
        pad.right_y = (0.50 * (t * TAU / 75.0 + phase_off).sin()).clamp(-1.0, 1.0);
    } else {
        // Phase 3: counter S-curve slalom + full-deflection left camera slew + wide pitch sweep.
        let t = (cycle - 450) as f32;
        pad.left_x = (-0.65 * (t * TAU / 75.0 + phase_off).sin()).clamp(-1.0, 1.0);
        pad.right_x = -1.0;
        pad.right_y = (-0.50 * (t * TAU / 75.0 + phase_off).sin()).clamp(-1.0, 1.0);
    }

    pad
}

fn parse_buttons_str(s: &str) -> Result<u32, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "0" {
        return Ok(0);
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        return u32::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex button bitmask `{trimmed}`"));
    }
    if let Ok(num) = trimmed.parse::<u32>() {
        return Ok(num);
    }
    let mut mask = 0u32;
    for tok in trimmed.split(['|', '+', ' ']).filter(|t| !t.is_empty()) {
        let bit = BUTTONS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(tok))
            .map(|(_, bit)| *bit)
            .ok_or_else(|| format!("unknown button `{tok}`"))?;
        mask |= bit;
    }
    Ok(mask)
}

fn parse_stick(s: &str, field: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && (-1.0..=1.0).contains(v))
        .ok_or_else(|| format!("invalid {field} `{s}` (expected -1.0..=1.0)"))
}

fn parse_trigger(s: &str, field: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        .ok_or_else(|| format!("invalid {field} `{s}` (expected 0.0..=1.0)"))
}

/// Parses a CSV or JSON monkey timeline.
pub(super) fn parse_timeline(text: &str) -> Result<Timeline, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        parse_json_timeline(trimmed)
    } else {
        parse_csv_timeline(trimmed)
    }
}

fn parse_csv_timeline(text: &str) -> Result<Timeline, String> {
    let mut frames = Vec::new();
    let mut loop_frames = None;
    let mut warmup_frames = None;

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let stripped = raw_line.trim();
        if stripped.is_empty() {
            continue;
        }
        if let Some(comment) = stripped.strip_prefix('#') {
            let c = comment.trim();
            if let Some(rest) = c.strip_prefix("loop:") {
                loop_frames = Some(
                    rest.trim()
                        .parse::<u64>()
                        .map_err(|_| format!("line {line_no}: invalid loop directive"))?,
                );
            } else if let Some(rest) = c.strip_prefix("warmup:") {
                warmup_frames = Some(
                    rest.trim()
                        .parse::<u64>()
                        .map_err(|_| format!("line {line_no}: invalid warmup directive"))?,
                );
            }
            continue;
        }
        let body = stripped.split('#').next().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        let cols: Vec<&str> = body.split(',').map(str::trim).collect();
        // Skip optional header row.
        if frames.is_empty() && cols[0].eq_ignore_ascii_case("frame") {
            continue;
        }
        if cols.len() < 7 {
            return Err(format!(
                "line {line_no}: expected at least 7 CSV columns (frame,lx,ly,rx,ry,lt,rt[,buttons]), got {}",
                cols.len()
            ));
        }
        let frame = cols[0]
            .parse::<u64>()
            .map_err(|_| format!("line {line_no}: invalid frame `{}`", cols[0]))?;
        let left_x = parse_stick(cols[1], "lx").map_err(|e| format!("line {line_no}: {e}"))?;
        let left_y = parse_stick(cols[2], "ly").map_err(|e| format!("line {line_no}: {e}"))?;
        let right_x = parse_stick(cols[3], "rx").map_err(|e| format!("line {line_no}: {e}"))?;
        let right_y = parse_stick(cols[4], "ry").map_err(|e| format!("line {line_no}: {e}"))?;
        let left_trigger =
            parse_trigger(cols[5], "lt").map_err(|e| format!("line {line_no}: {e}"))?;
        let right_trigger =
            parse_trigger(cols[6], "rt").map_err(|e| format!("line {line_no}: {e}"))?;
        let buttons = if cols.len() >= 8 {
            parse_buttons_str(cols[7]).map_err(|e| format!("line {line_no}: {e}"))?
        } else {
            0
        };
        frames.push(Keyframe {
            frame,
            pad: PadState {
                buttons,
                left_trigger,
                right_trigger,
                left_x,
                left_y,
                right_x,
                right_y,
            },
        });
    }

    frames.sort_by_key(|kf| kf.frame);
    Ok(Timeline {
        frames,
        loop_frames,
        warmup_frames,
    })
}

// --- Zero-dependency minimal JSON parser for timeline scripts ---

#[derive(Debug)]
enum JsonVal {
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
    Bool,
    Null,
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        match self.peek() {
            Some(b'{') => self.parse_obj(),
            Some(b'[') => self.parse_arr(),
            Some(b'"') => self.parse_str().map(JsonVal::Str),
            Some(b't') => self.expect_lit(b"true").map(|()| JsonVal::Bool),
            Some(b'f') => self.expect_lit(b"false").map(|()| JsonVal::Bool),
            Some(b'n') => self.expect_lit(b"null").map(|()| JsonVal::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_num().map(JsonVal::Num),
            Some(c) => Err(format!("unexpected byte '{}' at offset {}", c as char, self.pos)),
            None => Err("unexpected EOF in JSON".into()),
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected literal at offset {}", self.pos))
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        self.skip_ws();
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| "unterminated escape in JSON string".to_string())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        _ => return Err(format!("unsupported escape \\{}", esc as char)),
                    }
                }
                _ => out.push(b as char),
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_num(&mut self) -> Result<f64, String> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_string())?;
        s.parse::<f64>()
            .map_err(|_| format!("invalid JSON number `{s}`"))
    }

    fn parse_arr(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_val()?);
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut pairs = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(pairs));
        }
        loop {
            let key = self.parse_str()?;
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_val()?;
            pairs.push((key, val));
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(pairs));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }
}

fn json_keyframe(val: &JsonVal) -> Result<Keyframe, String> {
    let JsonVal::Obj(pairs) = val else {
        return Err("keyframe entry must be a JSON object".into());
    };
    let mut frame: Option<u64> = None;
    let mut pad = PadState::default();

    for (k, v) in pairs {
        match k.as_str() {
            "frame" => {
                let JsonVal::Num(n) = v else {
                    return Err("`frame` must be a non-negative integer".into());
                };
                if !n.is_finite() || *n < 0.0 {
                    return Err("`frame` must be >= 0".into());
                }
                frame = Some(*n as u64);
            }
            "lx" | "left_x" => pad.left_x = json_range(v, -1.0, 1.0, k)?,
            "ly" | "left_y" => pad.left_y = json_range(v, -1.0, 1.0, k)?,
            "rx" | "right_x" => pad.right_x = json_range(v, -1.0, 1.0, k)?,
            "ry" | "right_y" => pad.right_y = json_range(v, -1.0, 1.0, k)?,
            "lt" | "left_trigger" => pad.left_trigger = json_range(v, 0.0, 1.0, k)?,
            "rt" | "right_trigger" => pad.right_trigger = json_range(v, 0.0, 1.0, k)?,
            "buttons" => match v {
                JsonVal::Num(n) => pad.buttons = (*n).max(0.0) as u32,
                JsonVal::Str(s) => pad.buttons = parse_buttons_str(s)?,
                JsonVal::Arr(arr) => {
                    let mut mask = 0u32;
                    for item in arr {
                        let JsonVal::Str(s) = item else {
                            return Err("`buttons` array items must be button name strings".into());
                        };
                        mask |= parse_buttons_str(s)?;
                    }
                    pad.buttons = mask;
                }
                JsonVal::Null => pad.buttons = 0,
                _ => return Err("`buttons` must be string, array of strings, or integer".into()),
            },
            _ => {}
        }
    }

    let frame = frame.ok_or_else(|| "keyframe object missing required `frame` field".to_string())?;
    Ok(Keyframe { frame, pad })
}

fn json_range(v: &JsonVal, lo: f32, hi: f32, field: &str) -> Result<f32, String> {
    let JsonVal::Num(n) = v else {
        return Err(format!("`{field}` must be a number"));
    };
    let f = *n as f32;
    if !f.is_finite() || !(lo..=hi).contains(&f) {
        return Err(format!("`{field}` out of range [{lo}, {hi}]"));
    }
    Ok(f)
}

fn parse_json_timeline(text: &str) -> Result<Timeline, String> {
    let mut parser = JsonParser::new(text);
    let root = parser.parse_val()?;
    let mut loop_frames = None;
    let mut warmup_frames = None;
    let items = match root {
        JsonVal::Arr(arr) => arr,
        JsonVal::Obj(pairs) => {
            let mut frames_arr = None;
            for (k, v) in pairs {
                match k.as_str() {
                    "loop_frames" => {
                        if let JsonVal::Num(n) = v
                            && n >= 0.0
                        {
                            loop_frames = Some(n as u64);
                        }
                    }
                    "warmup_frames" => {
                        if let JsonVal::Num(n) = v
                            && n >= 0.0
                        {
                            warmup_frames = Some(n as u64);
                        }
                    }
                    "frames" => {
                        if let JsonVal::Arr(arr) = v {
                            frames_arr = Some(arr);
                        } else {
                            return Err("`frames` must be a JSON array".into());
                        }
                    }
                    _ => {}
                }
            }
            frames_arr.ok_or_else(|| "JSON timeline object missing `frames` array".to_string())?
        }
        _ => return Err("JSON timeline root must be an array or object".into()),
    };

    let mut frames = Vec::with_capacity(items.len());
    for item in &items {
        frames.push(json_keyframe(item)?);
    }
    frames.sort_by_key(|kf| kf.frame);
    Ok(Timeline {
        frames,
        loop_frames,
        warmup_frames,
    })
}

/// Deterministic monkey input wrapper around the underlying [`Source`].
struct Monkey {
    inner: Box<dyn Source>,
    program: Program,
    seed: u64,
    warmup_frames: u64,
    activated: bool,
    menu_auto: bool,
    menu_ready_since: Option<Instant>,
    menu_auto_logged: bool,
}

impl Monkey {
    fn maybe_sample(&mut self, live_3d_start: Option<u64>, presented: u64) -> Option<PadState> {
        let start = live_3d_start?;
        let elapsed_3d = presented.saturating_sub(start);
        if elapsed_3d < self.warmup_frames {
            return None;
        }
        let active_frame = elapsed_3d - self.warmup_frames;
        if !self.activated {
            self.activated = true;
            tracing::info!(
                "[monkey] active preset={} seed={} start_frame={} warmup_frames={}",
                self.program.name(),
                self.seed,
                start,
                self.warmup_frames
            );
        }
        Some(self.program.sample(active_frame, self.seed))
    }

    /// Returns `true` when the periodic pre-3D menu `A` pulse should be held.
    /// Strictly inactive while pipeline preload holds input (`holding_input`)
    /// or once live 3D rendering begins (`live_3d_start.is_some()`), so
    /// gameplay monkey determinism is 100% unchanged.
    fn should_press_menu_a(
        &mut self,
        live_3d_start: Option<u64>,
        holding_input: bool,
        now: Instant,
    ) -> bool {
        if !self.menu_auto || live_3d_start.is_some() || holding_input {
            return false;
        }
        let ready_since = *self.menu_ready_since.get_or_insert(now);
        let Some(since_first) = now
            .checked_duration_since(ready_since)
            .and_then(|d| d.checked_sub(MENU_AUTO_INITIAL_DELAY))
        else {
            return false;
        };
        let phase_ms = since_first.as_millis() % MENU_AUTO_PERIOD.as_millis();
        let pressed = phase_ms < MENU_AUTO_HOLD.as_millis();
        if pressed && !self.menu_auto_logged {
            self.menu_auto_logged = true;
            tracing::info!(
                "[monkey] menu auto-advance active (periodic A press every {}s until live 3D >=500 draws/frame)",
                MENU_AUTO_PERIOD.as_secs()
            );
        }
        pressed
    }
}

impl Source for Monkey {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        if slot != 0 {
            return self.inner.pad(slot);
        }
        let start = larp_gpu::queue::live_3d_start();
        let presented = larp_gpu::queue::presented();
        if let Some(pad) = self.maybe_sample(start, presented) {
            return Some(pad);
        }
        // Before live 3D entry (or during warmup), stay transparent to
        // LARP_INPUT_SCRIPT / host pad. Once pipeline preload finishes
        // (`!holding_input()`) and we are still at the menu (`start.is_none()`),
        // inject periodic `A` pulses so runs never stall if LARP_INPUT_SCRIPT
        // expired while input was held. Stops immediately on `start.is_some()`.
        let base = self.inner.pad(slot);
        if self.menu_auto && start.is_none() {
            let holding = larp_gpu::pipeline::holding_input();
            if self.should_press_menu_a(start, holding, Instant::now()) {
                let mut pad = base.unwrap_or_default();
                pad.buttons |= A;
                return Some(pad);
            }
            if self.menu_ready_since.is_some() {
                return Some(base.unwrap_or_default());
            }
        }
        base
    }

    fn keys(&mut self) -> Vec<super::KeyState> {
        self.inner.keys()
    }

    fn rumbler(&self) -> super::Rumbler {
        self.inner.rumbler()
    }
}

/// Wraps `inner` with the deterministic monkey driver when `LARP_MONKEY_SCRIPT`
/// or `LARP_MONKEY_PRESET` is set. Returns `inner` untouched (zero overhead)
/// when neither is set or if configuration is invalid.
pub(super) fn wrap(inner: Box<dyn Source>) -> Box<dyn Source> {
    let script_env = std::env::var_os("LARP_MONKEY_SCRIPT").filter(|v| !v.is_empty());
    let preset_env = std::env::var("LARP_MONKEY_PRESET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if script_env.is_none() && preset_env.is_none() {
        return inner;
    }

    let seed = std::env::var("LARP_MONKEY_SEED")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SEED);

    let env_warmup = std::env::var("LARP_MONKEY_WARMUP_FRAMES")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());

    let (program, script_warmup) = if let Some(path_os) = script_env {
        let path = PathBuf::from(&path_os);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    %e,
                    "[monkey] failed to read LARP_MONKEY_SCRIPT; monkey disabled"
                );
                return inner;
            }
        };
        match parse_timeline(&text) {
            Ok(timeline) => {
                let w = timeline.warmup_frames;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("custom_script")
                    .to_string();
                (Program::Custom { name, timeline }, w)
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    "[monkey] invalid LARP_MONKEY_SCRIPT ({e}); monkey disabled"
                );
                return inner;
            }
        }
    } else if let Some(preset_name) = preset_env {
        match Preset::parse(&preset_name) {
            Some(preset) => (Program::Builtin(preset), None),
            None => {
                tracing::warn!(
                    preset = %preset_name,
                    "[monkey] unknown LARP_MONKEY_PRESET (expected sweep_walk, stress_pan, drive_cruise, rapid_yaw_stress, rapid_slew_stress); monkey disabled"
                );
                return inner;
            }
        }
    } else {
        return inner;
    };

    let warmup_frames = env_warmup.or(script_warmup).unwrap_or(0);
    let menu_auto = parse_menu_auto(std::env::var("LARP_MONKEY_MENU_AUTO").ok().as_deref());
    tracing::info!(
        "[monkey] armed preset={} seed={} warmup_frames={} menu_auto={} (waiting for live 3D >=500 draws/frame)",
        program.name(),
        seed,
        warmup_frames,
        menu_auto
    );

    Box::new(Monkey {
        inner,
        program,
        seed,
        warmup_frames,
        activated: false,
        menu_auto,
        menu_ready_since: None,
        menu_auto_logged: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_deterministic_and_bounded() {
        for preset in [
            Preset::SweepWalk,
            Preset::StressPan,
            Preset::DriveCruise,
            Preset::RapidYawStress,
            Preset::RapidSlewStress,
        ] {
            for frame in [0u64, 1, 44, 45, 180, 360, 540, 720, 899, 900, 1500] {
                let a = sample_preset(preset, frame, 42);
                let b = sample_preset(preset, frame, 42);
                assert_eq!(a, b, "preset {preset:?} frame {frame} must be deterministic");
                assert!((-1.0..=1.0).contains(&a.left_x));
                assert!((-1.0..=1.0).contains(&a.left_y));
                assert!((-1.0..=1.0).contains(&a.right_x));
                assert!((-1.0..=1.0).contains(&a.right_y));
                assert!((0.0..=1.0).contains(&a.left_trigger));
                assert!((0.0..=1.0).contains(&a.right_trigger));
            }
        }
        // Different seeds produce distinct stress_pan sequences.
        let s1: Vec<PadState> = (0..10).map(|i| sample_preset(Preset::StressPan, i * 45, 1)).collect();
        let s2: Vec<PadState> = (0..10).map(|i| sample_preset(Preset::StressPan, i * 45, 2)).collect();
        assert_ne!(s1, s2);
    }

    #[test]
    fn csv_timeline_parses_and_loops() {
        let csv = "\
# loop: 100
# warmup: 12
frame,lx,ly,rx,ry,lt,rt,buttons
0,0.0,0.5,0.4,0.0,0.0,0.0,A
50,-0.5,1.0,-0.4,0.2,0.0,0.8,A|LEFT_SHOULDER
";
        let tl = parse_timeline(csv).expect("csv parses");
        assert_eq!(tl.loop_frames, Some(100));
        assert_eq!(tl.warmup_frames, Some(12));
        assert_eq!(tl.frames.len(), 2);

        let p0 = tl.sample(10);
        assert_eq!(p0.left_y, 0.5);
        assert_eq!(p0.buttons, A);

        let p50 = tl.sample(75);
        assert_eq!(p50.right_trigger, 0.8);
        assert_eq!(p50.buttons, A | LEFT_SHOULDER);

        // Loops back at frame 100 -> 0
        assert_eq!(tl.sample(110), p0);
    }

    #[test]
    fn json_timeline_parses_array_and_object() {
        let json_obj = r#"{
            "loop_frames": 200,
            "warmup_frames": 5,
            "frames": [
                {"frame": 0, "ly": 0.6, "rx": 0.5, "buttons": ["A", "X"]},
                {"frame": 100, "rt": 0.9, "lx": -0.3, "buttons": "0x0400"}
            ]
        }"#;
        let tl = parse_timeline(json_obj).expect("json object parses");
        assert_eq!(tl.loop_frames, Some(200));
        assert_eq!(tl.warmup_frames, Some(5));
        assert_eq!(tl.sample(0).buttons, A | X);
        assert_eq!(tl.sample(120).right_trigger, 0.9);
        assert_eq!(tl.sample(120).buttons, LEFT_SHOULDER);

        let json_arr = r#"[{"frame": 0, "ly": 1.0}]"#;
        let tl2 = parse_timeline(json_arr).expect("json array parses");
        assert_eq!(tl2.loop_frames, None);
        assert_eq!(tl2.sample(10).left_y, 1.0);
    }

    #[test]
    fn monkey_waits_for_live_3d_and_warmup() {
        struct DummySource;
        impl Source for DummySource {
            fn pad(&mut self, _slot: usize) -> Option<PadState> {
                None
            }
            fn keys(&mut self) -> Vec<super::super::KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> super::super::Rumbler {
                unreachable!()
            }
        }
        let mut m = Monkey {
            inner: Box::new(DummySource),
            program: Program::Builtin(Preset::SweepWalk),
            seed: 7,
            warmup_frames: 10,
            activated: false,
            menu_auto: true,
            menu_ready_since: None,
            menu_auto_logged: false,
        };
        // Still in menu (live_3d_start is None) -> no injection
        assert_eq!(m.maybe_sample(None, 50), None);
        assert!(!m.activated);
        // Live 3D started at frame 100, but only 5 frames elapsed (< 10 warmup)
        assert_eq!(m.maybe_sample(Some(100), 105), None);
        assert!(!m.activated);
        // At frame 110 (elapsed == 10 warmup), activates on active_frame == 0
        let s = m.maybe_sample(Some(100), 110).expect("active");
        assert!(m.activated);
        assert_eq!(s, sample_preset(Preset::SweepWalk, 0, 7));
    }

    #[test]
    fn menu_auto_pulses_after_preload_and_stops_at_live_3d() {
        struct DummySource;
        impl Source for DummySource {
            fn pad(&mut self, _slot: usize) -> Option<PadState> {
                None
            }
            fn keys(&mut self) -> Vec<super::super::KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> super::super::Rumbler {
                unreachable!()
            }
        }
        assert!(parse_menu_auto(None));
        assert!(parse_menu_auto(Some("1")));
        assert!(!parse_menu_auto(Some("0")));
        assert!(!parse_menu_auto(Some("off")));
        assert!(!parse_menu_auto(Some("false")));

        let mut m = Monkey {
            inner: Box::new(DummySource),
            program: Program::Builtin(Preset::SweepWalk),
            seed: 1337,
            warmup_frames: 0,
            activated: false,
            menu_auto: true,
            menu_ready_since: None,
            menu_auto_logged: false,
        };
        let t0 = Instant::now();
        // While pipeline preload holds input, never pulse or arm timer.
        assert!(!m.should_press_menu_a(None, true, t0));
        assert!(m.menu_ready_since.is_none());
        // Preload finishes at t0 + 100s; grace period of 1s before first pulse.
        let t_ready = t0 + Duration::from_secs(100);
        assert!(!m.should_press_menu_a(None, false, t_ready));
        assert!(m.menu_ready_since.is_some());
        assert!(!m.should_press_menu_a(None, false, t_ready + Duration::from_millis(999)));
        // First 200ms pulse at +1.0s, released at +1.2s, repeats at +4.0s.
        assert!(m.should_press_menu_a(None, false, t_ready + Duration::from_millis(1000)));
        assert!(m.should_press_menu_a(None, false, t_ready + Duration::from_millis(1199)));
        assert!(!m.should_press_menu_a(None, false, t_ready + Duration::from_millis(1200)));
        assert!(m.should_press_menu_a(None, false, t_ready + Duration::from_millis(4000)));
        // Immediately disabled the moment live 3D begins (zero gameplay impact).
        assert!(!m.should_press_menu_a(Some(4800), false, t_ready + Duration::from_millis(4000)));
    }

    #[test]
    fn rapid_yaw_stress_whips_full_deflection() {
        assert_eq!(Preset::parse("rapid_yaw_stress"), Some(Preset::RapidYawStress));
        assert_eq!(Preset::parse("rapid-yaw-stress"), Some(Preset::RapidYawStress));
        assert_eq!(Preset::RapidYawStress.as_str(), "rapid_yaw_stress");
        // Phase 0: 120 frames full right (+1.0) + sprint forward
        for f in 0..120 {
            let p = sample_preset(Preset::RapidYawStress, f, 1337);
            assert_eq!(p.right_x, 1.0);
            assert_eq!(p.left_y, 1.0);
            assert_eq!(p.buttons, A);
        }
        // Phase 1: 120 frames full left (-1.0) + sprint forward
        for f in 120..240 {
            let p = sample_preset(Preset::RapidYawStress, f, 1337);
            assert_eq!(p.right_x, -1.0);
            assert_eq!(p.left_y, 1.0);
            assert_eq!(p.buttons, A);
        }
        // Phase 2 & 3: full deflection + wider pitch sweep
        let max_pitch_p2 = (240..360)
            .map(|f| sample_preset(Preset::RapidYawStress, f, 0).right_y.abs())
            .fold(0.0f32, f32::max);
        assert!(max_pitch_p2 > 0.6, "expected wide pitch sweep in phase 2, got {max_pitch_p2}");
        assert_eq!(
            sample_preset(Preset::RapidYawStress, 0, 1337),
            sample_preset(Preset::RapidYawStress, 480, 1337)
        );
    }

    #[test]
    fn rapid_slew_stress_combines_throttle_sprint_and_wide_sweeps() {
        assert_eq!(
            Preset::parse("rapid_slew_stress"),
            Some(Preset::RapidSlewStress)
        );
        assert_eq!(
            Preset::parse("rapid-slew-stress"),
            Some(Preset::RapidSlewStress)
        );
        assert_eq!(Preset::RapidSlewStress.as_str(), "rapid_slew_stress");

        let mut a_pressed = 0usize;
        let mut a_released = 0usize;
        let mut min_lx = 0.0f32;
        let mut max_lx = 0.0f32;
        let mut min_rx = 0.0f32;
        let mut max_rx = 0.0f32;
        let mut max_ry = 0.0f32;

        for f in 0..600 {
            let p = sample_preset(Preset::RapidSlewStress, f, 1337);
            assert_eq!(p.left_y, 1.0, "frame {f} must hold full forward stick");
            assert_eq!(
                p.right_trigger, 1.0,
                "frame {f} must hold full RT throttle"
            );
            assert_eq!(p.left_trigger, 0.0);
            assert_eq!(p.buttons & !A, 0, "only A sprint tap should be pressed");
            if p.buttons & A != 0 {
                a_pressed += 1;
            } else {
                a_released += 1;
            }
            min_lx = min_lx.min(p.left_x);
            max_lx = max_lx.max(p.left_x);
            min_rx = min_rx.min(p.right_x);
            max_rx = max_rx.max(p.right_x);
            max_ry = max_ry.max(p.right_y.abs());
        }

        assert!(
            a_pressed >= 250 && a_released >= 250,
            "expected alternating A sprint taps, got pressed={a_pressed} released={a_released}"
        );
        assert!(
            min_lx < -0.5 && max_lx > 0.5,
            "expected wide steering sweep, got [{min_lx}, {max_lx}]"
        );
        assert_eq!(min_rx, -1.0, "expected full-deflection left camera slew");
        assert_eq!(max_rx, 1.0, "expected full-deflection right camera slew");
        assert!(max_ry > 0.45, "expected wide pitch sweep, got {max_ry}");

        // Deterministic periodicity (600-frame cycle) and seed sensitivity.
        assert_eq!(
            sample_preset(Preset::RapidSlewStress, 0, 1337),
            sample_preset(Preset::RapidSlewStress, 600, 1337)
        );
        assert_ne!(
            sample_preset(Preset::RapidSlewStress, 30, 1),
            sample_preset(Preset::RapidSlewStress, 30, 2)
        );
    }
}
