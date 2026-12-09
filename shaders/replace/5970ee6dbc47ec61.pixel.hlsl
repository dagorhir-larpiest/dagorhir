// dxc: -enable-16bit-types
// 5970ee6dbc47ec61, pixel: final full-resolution post-processing & tonemapping pass
// (drawn as one fullscreen triangle with vertex shader 7affbd5bbaa830f3 onto R10G10B10A2 RT0).
//
// Blackwell Wave32 / R-235 FP16 optimization:
//   - Typed Load<floatN> for all CBV reads (eliminates ~40 DXIL bitcasts).
//   - Native SM 6.2 Texture*<half4> + half3 HFMA2 across HDR scene/overlay composite,
//     separable 3-point Y/X color grading gradients (~36 FP32 FMAs -> ~18 HFMA2),
//     blur blend, 3D LUT fetches/blends (B+0x240/0x300/0x0c0/0x3e0), vignette, grain
//     blend modes, screen overlay, and final SDR blue-noise dither onto R10G10B10A2.
//   - Packs px_mod into 1 uint and keeps bn_xy in half to reduce live VGPRs across
//     the 400-line tonemapping pipeline, while keeping all UV, depth, log2/exp2 LUT
//     coordinates, local tone mapping, and sine-hash grain coordinates in exact FP32.
//
// Hand-decompiled native SM 6.6 HLSL from the 1,297-instruction Xbox Series X RDNA2 program:
//   1. Main HDR scene color (B+0x4c0) composited with premultiplied overlay (B+0x140).
//   2. Separable 3-point vertical (Y) and horizontal (X) color grading gradients driven by
//      CBV rows 0x290..0x320 and metadata texels (2,0) and (3,0) of B+0x080.
//   3. Optional elliptical-falloff blend with secondary blur/screen texture (B+0x480).
//   4. Pre-exposure scale (A+0x080[0]) and Rec.709-like luminance (0.2125, 0.7154, 0.0721).
//   5. 2D noise-texture grain/dither (B+0x260.w) scaled by pre-noise luminance.
//   6. Optional elliptical-falloff color tint (reusing the falloff computed in step 3).
//   7. Tonemapping (uniformly selected by cb[0x514] != 0):
//      - LUT path (cb[0x514] != 0): optional 3D bilateral-grid local tone mapping (B+0x4a0,
//        B+0x3a0, B+0x080(4,0)), blue-noise jittered bloom (A+0x2a0, B+0x4e0, B+0x520),
//        exposure multiply (TEXCOORD0.z), optional pivot power curve (cb[0x524]), optional
//        piecewise-linear + 1D LUT pre-curve (B+0x2c0), primary 3D log-space LUT (B+0x240),
//        optional depth- and mask-blended secondary 3D LUTs (B+0x400 depth, B+0x060 params,
//        B+0x300, B+0x460, B+0x0c0), and final display 3D LUT (B+0x3e0).
//      - Parametric path (cb[0x514] == 0): optional local exposure adaptation (B+0x000,
//        B+0x100, B+0x1c0 1D curve, TEXCOORD1.x), rational filmic curve (B+0x020[0..1]),
//        and linear-to-sRGB / display EOTF transfer (B+0x500).
//   8. Optional 1D-LUT vignette (B+0x0a0.w), optionally applied in Reinhard-compressed space.
//   9. Optional 8-tap procedural sine-hash film grain (cb[0x090] != 0) with debug visualization,
//      optional Reinhard wrapping, luminance attenuation, and soft-light / overlay / additive blend.
//  10. Purkinje / mesopic scotopic night-vision tint (CIE XYZ -> Jensen scotopic luminance).
//  11. Optional perspective-warped screen overlay composite (B+0x420).
//  12. Final luminance alpha, uniform or triangular blue-noise dithering (A+0x2a0, A+0x0c0[0x5f0],
//      B+0x500[0x0c], cb[0x180]), optional SDR saturate clamp, and SV_Target0 export.
//
// Interface matches HostShader exactly:
//   - b0 space0: UserData (12 dwords; ud[2].x = Table A, ud[2].y = Table B)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   - s0..s2 space0: static samplers (s0 = point clamp, s1 = linear/mip-point clamp, s2 = trilinear clamp)
//   - ISG1: SV_Position (xyzw, rw xy), TEXCOORD0 (xyzw, rw xyz), TEXCOORD1 (x, rw x)
//   - OSG1: SV_Target0 (xyzw)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

SamplerState s_point     : register(s0, space0);
SamplerState s_linear    : register(s1, space0);
SamplerState s_trilinear : register(s2, space0);

#include "view_heap_layout.hlsli"
static const uint NULL_VIEW_SLOT = NULL_SLOT;

struct PSInput
{
    float4 pos     : SV_Position;
    float4 uv_exp  : TEXCOORD0;
    float  log_exp : TEXCOORD1;
};

struct TableCbv
{
    ByteAddressBuffer buf;
    uint base;
};

uint table_word(uint table, uint byte_off)
{
    return table_lists.Load(((table + byte_off) >> 5u) << 2u);
}

uint table_slot(uint table, uint byte_off)
{
    return min(table_word(table, byte_off), NULL_VIEW_SLOT);
}

TableCbv load_cbv(uint table, uint byte_off)
{
    uint w = table_word(table, byte_off);
    bool in_heap = (w >> 31u) != 0u;
    TableCbv r;
    r.buf  = ResourceDescriptorHeap[min(in_heap ? HEAP_VIEW_SLOT : w, NULL_VIEW_SLOT)];
    r.base = in_heap ? (w << 4u) : 0u;
    return r;
}

uint cb_u1(TableCbv cb, uint off)
{
    return cb.buf.Load(cb.base + off);
}

uint2 cb_u2(TableCbv cb, uint off)
{
    return cb.buf.Load2(cb.base + off);
}

uint4 cb_u4(TableCbv cb, uint off)
{
    return cb.buf.Load4(cb.base + off);
}

float cb_f1(TableCbv cb, uint off)
{
    return cb.buf.Load<float>(cb.base + off);
}

float2 cb_f2(TableCbv cb, uint off)
{
    return cb.buf.Load<float2>(cb.base + off);
}

float3 cb_f3(TableCbv cb, uint off)
{
    return cb.buf.Load<float3>(cb.base + off);
}

float4 cb_f4(TableCbv cb, uint off)
{
    return cb.buf.Load<float4>(cb.base + off);
}

float med3(float a, float b, float c)
{
    return max(min(a, b), min(max(a, b), c));
}

// Elliptical exponential falloff shared by blur blend (0x0478) and vignette tint (0x09c8).
float compute_falloff(float2 uv, TableCbv cb, float scale)
{
    float4 r250 = cb_f4(cb, 0x250u);
    float4 r270 = cb_f4(cb, 0x270u);
    float4 r280 = cb_f4(cb, 0x280u);

    float2 d  = uv - r250.xy;
    float  rx = r250.z * (r270.x * d.x + r270.y * d.y);
    float  ry = r250.w * (r270.z * d.x + r270.w * d.y);
    float  t  = max(0.0f, r280.w * (ry * ry - r280.x + rx * rx));

    float f;
    if (t < 1.0f)
    {
        f = 1.0f - exp2(-10.0f * t);
    }
    else
    {
        float over = (t - 1.0f > 0.0f) ? exp2(10.0f * (t - 2.0f)) : 0.0f;
        f = asfloat(0x3f7f8034u) + over;
    }
    return scale * f;
}

// Local exposure EV evaluation (0x068c..0x07e0 and 0x07f0..0x0914).
float eval_exposure_ev(
    float x,
    bool flag_410,
    float c400,
    float4 r3f0,
    bool comp_const_flag,
    float comp_const_val,
    float comp_scale,
    Texture1D<float4> tex_b1c0,
    float4 r384,
    float4 r420)
{
    float ev;
    if (flag_410)
    {
        ev = log2(c400 * rcp(max(asfloat(0x358637bdu), x)));
        float comp;
        if (comp_const_flag)
        {
            comp = comp_const_val;
        }
        else
        {
            float u = (med3(ev, r3f0.x, r3f0.y) - r3f0.x) * rcp(r3f0.y - r3f0.x);
            comp = med3(tex_b1c0.SampleLevel(s_linear, u, 0.0f).x, r3f0.z, r3f0.w);
        }
        ev = mad(comp_scale, comp, ev);
    }
    else
    {
        float ln_term = asfloat(0x3f317218u) * log2(r384.z + x);
        ev = mad(r384.x, ln_term, r384.y + mad(r384.w, x, -10.0f));
    }

    ev = med3(ev, r420.x, r420.y);
    ev = mad(r420.w, ev, ev) + r420.z;
    return med3(ev, r420.x, r420.y);
}

// Piecewise-linear extrapolated 1D LUT lookup (0x0d34..0x0eec).
float eval_1d_curve(float c, float4 r530, float2 c504, float2 c540, Texture1D<float4> tex_b2c0)
{
    if (c < r530.x)
    {
        return mad(c540.x, c - r530.x, r530.z);
    }
    if (c > r530.y)
    {
        return mad(c540.y, c - r530.y, r530.w);
    }
    return tex_b2c0.SampleLevel(s_linear, mad(c504.x, c, c504.y), 0.0f).x;
}

// Single tap of the 8-tap procedural sine-hash noise (0x14e0..0x175c),
// with base_d = C_x * p.x + C_y * p.y and seed_step = (C_x + C_y) * seed hoisted.
float grain_hash_hoisted(float base_d, float seed_step, float tap_c)
{
    return frac(sin(mad(tap_c, seed_step, base_d)) * asfloat(0x472aee8cu));
}

[earlydepthstencil]
float4 main(PSInput input) : SV_Target0
{
    uint table_a = ud[2].x;
    uint table_b = ud[2].y;

    float2 uv       = input.uv_exp.xy;
    float  exp_attr = input.uv_exp.z;

    // Resolve main CBV (B+0x540) and display CBV (B+0x500) once.
    TableCbv cb     = load_cbv(table_b, 0x540u);
    TableCbv cb_500 = load_cbv(table_b, 0x500u);

    uint4 r510_u = cb_u4(cb, 0x510u);
    bool  use_lut_tonemap = (r510_u.y != 0u);

    // -------------------------------------------------------------------------
    // 1. Main HDR scene color (B+0x4c0) + premultiplied overlay (B+0x140).
    // -------------------------------------------------------------------------
    Texture2D<half4> tex_scene   = ResourceDescriptorHeap[table_slot(table_b, 0x4c0u)];
    Texture2D<half4> tex_overlay = ResourceDescriptorHeap[table_slot(table_b, 0x140u)];

    half3 scene   = tex_scene.Sample(s_linear, uv).rgb;
    half4 overlay = tex_overlay.SampleLevel(s_trilinear, uv, 0.0f);
    half3 color_h = mad(1.0h - overlay.a, scene, overlay.rgb);

    // -------------------------------------------------------------------------
    // 2. Separable 3-point Y and X color grading gradients (0x0178..0x0458).
    // -------------------------------------------------------------------------
    float4 r290 = cb_f4(cb, 0x290u);
    float4 r2a0 = cb_f4(cb, 0x2a0u);
    float4 r2b0 = cb_f4(cb, 0x2b0u);
    float4 r2c0 = cb_f4(cb, 0x2c0u);
    float4 r2d0 = cb_f4(cb, 0x2d0u);
    float4 r2e0 = cb_f4(cb, 0x2e0u);
    float4 r2f0 = cb_f4(cb, 0x2f0u);
    float4 r300 = cb_f4(cb, 0x300u);
    float4 r310 = cb_f4(cb, 0x310u);
    half   grad_min = half(cb_f1(cb, 0x320u));

    uint meta_slot = table_slot(table_b, 0x080u);
    Texture2D<float4> tex_meta = ResourceDescriptorHeap[meta_slot];

    // Vertical (Y) gradient (half3 HFMA2)
    half3 meta2 = half3(tex_meta.Load(int3(2, 0, 0)).rgb);
    half  t_y0  = half(saturate(r290.w + saturate(r2c0.y * uv.y)));
    half  t_y1  = half(saturate(saturate(r2c0.x * saturate(uv.y - r2a0.w)) - r2b0.w));

    half3 y_top = max(grad_min, half3(r290.xyz) + half(r2c0.z) * meta2.x);
    half3 y_mid = max(grad_min, half3(r2a0.xyz) + half(r2c0.w) * meta2.y);
    half3 y_bot = max(grad_min, half3(r2b0.xyz) + half(r2d0.x) * meta2.z);
    y_mid = mad(half(r310.z), mad(y_bot + y_top, 0.5h, -y_mid), y_mid);

    half3 y_a    = mad(y_mid - y_top, t_y0, y_top);
    half3 y_b    = mad(y_bot - y_mid, t_y1, y_mid);
    half3 grad_y = mad(y_b - y_a, half(uv.y), y_a);

    // Horizontal (X) gradient (half3 HFMA2)
    half3 meta3 = half3(tex_meta.Load(int3(3, 0, 0)).rgb);
    half  t_x0  = half(saturate(r2e0.x + saturate(r300.z * uv.x)));
    half  t_x1  = half(saturate(saturate(r300.y * saturate(uv.x - r2f0.x)) - r300.x));

    half3 x_left  = max(grad_min, half3(r2d0.yzw) + half(r300.w) * meta3.x);
    half3 x_mid   = max(grad_min, half3(r2e0.yzw) + half(r310.x) * meta3.y);
    half3 x_right = max(grad_min, half3(r2f0.yzw) + half(r310.y) * meta3.z);
    x_mid = mad(half(r310.w), mad(x_right + x_left, 0.5h, -x_mid), x_mid);

    half3 x_a    = mad(x_mid - x_left, t_x0, x_left);
    half3 x_b    = mad(x_right - x_mid, t_x1, x_mid);
    half3 grad_x = mad(x_b - x_a, half(uv.x), x_a);

    color_h = (grad_y * color_h) * grad_x;

    // -------------------------------------------------------------------------
    // 3. Elliptical falloff (computed once) & optional blur/screen blend (0x045c..0x055c).
    // -------------------------------------------------------------------------
    float4 r260 = cb_f4(cb, 0x260u);
    bool   has_falloff = (asuint(r260.w) != 0u);
    float  falloff     = has_falloff ? compute_falloff(uv, cb, r260.w) : 0.0f;

    float2 c050 = cb_f2(cb, 0x050u);
    if (asuint(c050.x) != 0u)
    {
        half w = half(saturate(mad(saturate(falloff), c050.y, c050.x)));
        Texture2D<half4> tex_blur = ResourceDescriptorHeap[table_slot(table_b, 0x480u)];
        half3 blur_col = tex_blur.Sample(s_linear, uv).rgb;
        color_h = mad(blur_col - color_h, w, color_h);
    }

    // -------------------------------------------------------------------------
    // 4. Pre-exposure scale (A+0x080[0]) and luminance (0x0560..0x05a0).
    // -------------------------------------------------------------------------
    uint a80_slot  = table_slot(table_a, 0x080u);
    uint a80_shift = raw_shifts.Load(a80_slot << 2u);
    ByteAddressBuffer buf_a80 = ResourceDescriptorHeap[a80_slot];
    float pre_exp = buf_a80.Load<float>(a80_shift);

    float3 color = float3(color_h) * pre_exp;
    float luma = mad(asfloat(0x3d93a92au), color.b,
                 mad(asfloat(0x3e59999au), color.r, asfloat(0x3f372474u) * color.g));
    float scotopic_factor = asfloat(0x3d23d70au) * rcp(asfloat(0x3d23d70au) + luma);

    // -------------------------------------------------------------------------
    // 5. 2D noise-texture grain/dither (B+0x260.w) (0x0928..0x09c0).
    // -------------------------------------------------------------------------
    float4 r060 = cb_f4(cb, 0x060u);
    float2 noise_uv = frac(mad(r060.w, float2(asfloat(0x3fcccccdU) * uv.x, asfloat(0x3f666666u) * uv.y), r060.xy));
    Texture2D<half4> tex_noise = ResourceDescriptorHeap[table_slot(table_b, 0x260u)];
    float noise_w = float(tex_noise.Sample(s_linear, noise_uv).w);
    float noise_delta = r060.z * ((noise_w - 0.5f) * luma);
    color = max(0.5f * color, color + noise_delta);

    // -------------------------------------------------------------------------
    // 6. Optional elliptical-falloff color tint (0x09c4..0x0a78).
    // -------------------------------------------------------------------------
    if (has_falloff)
    {
        color = mad(r260.rgb * color - color, falloff, color);
    }

    // Blue-noise state shared between bloom jitter (LUT path) and final dithering.
    // Pack px_mod into 1 uint and keep bn_xy in half to reduce live VGPR pressure.
    uint px_mod_p = (uint(input.pos.x) & 63u) | ((uint(input.pos.y) & 63u) << 6u);
    uint bn_tex_slot = table_slot(table_a, 0x2a0u);
    Texture2DArray<half4> tex_bn = ResourceDescriptorHeap[bn_tex_slot];
    uint ac0_slot  = table_slot(table_a, 0x0c0u);
    uint ac0_shift = raw_shifts.Load(ac0_slot << 2u);
    ByteAddressBuffer buf_ac0 = ResourceDescriptorHeap[ac0_slot];
    uint bn_slice = buf_ac0.Load(ac0_shift + 0x5f0u) & 31u;
    half bn_xy = tex_bn.Load(int4(px_mod_p & 63u, px_mod_p >> 6u, bn_slice, 0)).x;

    // -------------------------------------------------------------------------
    // 7. Tonemapping: LUT path vs. parametric filmic path (0x0a7c..0x12b4).
    // -------------------------------------------------------------------------
    if (use_lut_tonemap)
    {
        // 7a. Optional 3D bilateral-grid local tone mapping (0x0a84..0x0bb8).
        float ltm_scale = 1.0f;
        if (cb_u1(cb, 0x3c0u) != 0u)
        {
            float2 min_max_luma = tex_meta.Load(int3(4, 0, 0)).yz;
            float4 r3c4 = cb_f4(cb, 0x3c4u);

            float log_exp  = log2(exp_attr);
            float log_luma = log2(asfloat(0x322bcc77u) + luma);
            float log_min  = log2(asfloat(0x322bcc77u) + min_max_luma.x);
            float log_max  = log2(asfloat(0x322bcc77u) + min_max_luma.y);
            float log_luma_exp = log_exp + log_luma;

            float grid_z = mad(asfloat(0x3f780000u) * (log_luma - log_min),
                               rcp(max(asfloat(0x322bcc77u), log_max - log_min)),
                               asfloat(0x3c800000u));

            Texture3D<float4> tex_grid  = ResourceDescriptorHeap[table_slot(table_b, 0x4a0u)];
            Texture2D<float4> tex_guide = ResourceDescriptorHeap[table_slot(table_b, 0x3a0u)];
            float2 grid  = tex_grid.Sample(s_linear, float3(uv, grid_z)).xy;
            float  guide = tex_guide.Sample(s_linear, uv).x;

            float base = (grid.y < asfloat(0x3a83126fu)) ? guide : (grid.x * rcp(grid.y));
            float log_base_exp = mad(r3c4.w, guide - base, base + log_exp);
            float key   = log_base_exp + asfloat(0x401e54e3u);
            float slope = (key > 0.0f) ? r3c4.y : r3c4.x;
            float log_adj = mad(slope, key,
                            mad(r3c4.z, log_luma_exp - log_base_exp, asfloat(0xc01e54e3u) - log_luma_exp));
            ltm_scale = exp2(log_adj);
        }

        // 7b. Blue-noise jittered bloom composite & exposure (0x0bbc..0x0cb8).
        TableCbv cb_520 = load_cbv(table_b, 0x520u);
        float2 inv_res = cb_f2(cb_520, 0x040u);
        float2 c040    = cb_f2(cb, 0x040u);
        uint4  r520_u  = cb_u4(cb, 0x520u);

        half bn_yx = tex_bn.Load(int4(px_mod_p >> 6u, px_mod_p & 63u, bn_slice, 0)).x;
        float2 bloom_uv = mad(inv_res * c040.y, float2(float(bn_xy), float(bn_yx)) * 2.0f - 1.0f, uv);

        Texture2D<half4> tex_bloom = ResourceDescriptorHeap[table_slot(table_b, 0x4e0u)];
        float3 bloom = float3(tex_bloom.Sample(s_trilinear, bloom_uv).rgb);

        color = max(0.0f, mad(c040.x, pre_exp * bloom, ltm_scale * color) * exp_attr);

        // 7c. Optional pivot power curve (0x0cbc..0x0d08).
        if (r520_u.y != 0u)
        {
            float power = asfloat(r510_u.w);
            float pivot = asfloat(r520_u.x);
            if (power == 0.0f)
            {
                color = pivot.xxx;
            }
            else
            {
                color = pivot * exp2(power * log2(color * rcp(pivot)));
            }
        }

        // 7d. Optional 1D pre-LUT tone curve (0x0d0c..0x0ef4).
        uint4 r500_u = cb_u4(cb, 0x500u);
        if (r500_u.x != 0u)
        {
            float4 r530 = cb_f4(cb, 0x530u);
            float2 c504 = asfloat(r500_u.yz);
            float2 c540 = cb_f2(cb, 0x540u);
            Texture1D<float4> tex_curve1d = ResourceDescriptorHeap[table_slot(table_b, 0x2c0u)];

            color.r = eval_1d_curve(color.r, r530, c504, c540, tex_curve1d);
            color.g = eval_1d_curve(color.g, r530, c504, c540, tex_curve1d);
            color.b = eval_1d_curve(color.b, r530, c504, c540, tex_curve1d);
        }

        // 7e. Primary 3D log-space color grading LUT (0x0ef8..0x0f80).
        float3 lut_uv = mad(asfloat(0x3d8dda53u), log2(color + asfloat(0x3b4b7e21u)), asfloat(0x3f179ac4u));
        Texture3D<half4> tex_lut0 = ResourceDescriptorHeap[table_slot(table_b, 0x240u)];
        half3 lut_col = tex_lut0.SampleLevel(s_linear, lut_uv, 0.0f).rgb;

        // 7f. Optional depth-zone / mask-blended secondary 3D LUTs (0x0f84..0x10e8).
        uint b60_slot  = table_slot(table_b, 0x060u);
        uint b60_shift = raw_shifts.Load(b60_slot << 2u);
        ByteAddressBuffer buf_b60 = ResourceDescriptorHeap[b60_slot];
        int lut_blend_count = asint(buf_b60.Load(b60_shift));

        if (lut_blend_count >= 1)
        {
            // Linear depth (B+0x400) is only needed inside this uniform branch.
            Texture2D<float4> tex_depth = ResourceDescriptorHeap[table_slot(table_b, 0x400u)];
            float2 c008 = cb_f2(cb, 0x008u);
            float  depth_raw = tex_depth.SampleLevel(s_point, uv, 0.0f).x;
            float  depth_lin = c008.x * rcp((c008.y + 1.0f) - depth_raw);

            float4 p0 = buf_b60.Load<float4>(b60_shift + 0x10u);
            float4 p1 = buf_b60.Load<float4>(b60_shift + 0x20u);
            float2 p2 = buf_b60.Load<float2>(b60_shift + 0x30u);

            // Secondary LUT #1 (33^3)
            Texture3D<half4> tex_lut1 = ResourceDescriptorHeap[table_slot(table_b, 0x300u)];
            float3 lut1_uv = mad(asfloat(0x3f783e10u), float3(lut_col), asfloat(0x3c783e10u));
            half3  lut1    = tex_lut1.SampleLevel(s_linear, lut1_uv, 0.0f).rgb;

            float t1_near = (p0.y == 0.0f) ? 0.0f : saturate((depth_lin - p0.x) * p0.y);
            float t1_far  = (p0.w == 0.0f) ? 1.0f : saturate(mad(-p0.w, depth_lin - p0.z, 1.0f));
            half  w1      = half(saturate(((depth_lin < p0.z) ? t1_near : t1_far) + p1.x));
            lut_col = mad(lut1 - lut_col, w1, lut_col);

            // Secondary LUT #2 (33^3), modulated by 2D mask luminance (B+0x460)
            Texture2D<half4> tex_mask = ResourceDescriptorHeap[table_slot(table_b, 0x460u)];
            Texture3D<half4> tex_lut2 = ResourceDescriptorHeap[table_slot(table_b, 0x0c0u)];
            half3 mask_rgb = tex_mask.Sample(s_linear, uv).rgb;
            half  mask_luma = mad(half(asfloat(0x3d93dd98u)), mask_rgb.b,
                              mad(half(asfloat(0x3e59b3d0u)), mask_rgb.r, half(asfloat(0x3f371759u)) * mask_rgb.g));

            float3 lut2_uv = mad(asfloat(0x3f783e10u), float3(lut_col), asfloat(0x3c783e10u));
            half3  lut2    = tex_lut2.SampleLevel(s_linear, lut2_uv, 0.0f).rgb;

            float t2_near = (p1.z == 0.0f) ? 0.0f : saturate((depth_lin - p1.y) * p1.z);
            float t2_far  = (p2.x == 0.0f) ? 1.0f : saturate(mad(-p2.x, depth_lin - p1.w, 1.0f));
            half  w2      = half(saturate(((depth_lin < p1.w) ? t2_near : t2_far) + p2.y));
            lut_col = mad((lut2 - lut_col) * w2, mask_luma, lut_col);
        }

        // 7g. Final display 3D LUT (B+0x3e0) (0x10ec..0x11ec).
        float  lut_dim = asfloat(r520_u.z);
        float  inv_dim = rcp(lut_dim);
        float  dim_scl = (lut_dim - 1.0f) * inv_dim;
        float  dim_off = 0.5f * inv_dim;
        float  enc_scl = dim_scl * asfloat(0x3d924925u);
        float  enc_off = mad(dim_scl, asfloat(0x3f18579au), dim_off);

        float3 lin = mad(asfloat(0x3e3851ecu), exp2(14.0f * (float3(lut_col) + asfloat(0xbed6358du))), asfloat(0x33d6bf95u));
        float3 out_lut_uv = mad(enc_scl, log2(lin), enc_off);

        Texture3D<half4> tex_lut_out = ResourceDescriptorHeap[table_slot(table_b, 0x3e0u)];
        color = float3(tex_lut_out.SampleLevel(s_linear, out_lut_uv, 0.0f).rgb);
    }
    else
    {
        // 7a'. Local exposure adaptation (0x05a8..0x0924; only consumed by this uniform branch).
        bool  flag_410 = (cb_u1(cb, 0x410u) != 0u);
        float w0, w1;
        if (flag_410)
        {
            Buffer<float4> buf_b000 = ResourceDescriptorHeap[table_slot(table_b, 0x000u)];
            float2 bw = buf_b000[0].xy;
            w0 = saturate(bw.x);
            w1 = saturate(bw.y);
        }
        else
        {
            float2 bw = cb_f2(cb, 0x3e8u);
            w0 = saturate(bw.x);
            w1 = saturate(bw.y);
        }

        float exposure = exp_attr;
        if ((asuint(w0) | asuint(w1)) != 0u)
        {
            Texture2D<float4> tex_blur_exp = ResourceDescriptorHeap[table_slot(table_b, 0x100u)];
            float3 blur_exp = tex_blur_exp.Sample(s_linear, uv).rgb * pre_exp;
            float  blur_luma = mad(asfloat(0x3d93a92au), blur_exp.b,
                               mad(asfloat(0x3e59999au), blur_exp.r, asfloat(0x3f372474u) * blur_exp.g));
            float2 c434 = cb_f2(cb, 0x434u);
            float  luma_clamped = med3(blur_luma, c434.x, c434.y);

            float  c400 = 0.0f;
            float4 r3f0 = 0.0f;
            bool   comp_const_flag = false;
            float  comp_const_val  = 0.0f;
            float  comp_scale      = 0.0f;
            uint   tex_b1c0_slot   = NULL_VIEW_SLOT;
            float4 r384 = 0.0f;
            if (flag_410)
            {
                uint4 r400_u    = cb_u4(cb, 0x400u);
                c400            = asfloat(r400_u.x);
                comp_scale      = asfloat(r400_u.y);
                comp_const_val  = asfloat(r400_u.z);
                comp_const_flag = (r400_u.w != 0u);
                r3f0            = cb_f4(cb, 0x3f0u);
                if (!comp_const_flag)
                {
                    tex_b1c0_slot = table_slot(table_b, 0x1c0u);
                }
            }
            else
            {
                r384 = cb_f4(cb, 0x384u);
            }
            Texture1D<float4> tex_b1c0 = ResourceDescriptorHeap[tex_b1c0_slot];
            float4 r420 = cb_f4(cb, 0x420u);

            float ev0 = eval_exposure_ev(luma_clamped, flag_410, c400, r3f0, comp_const_flag, comp_const_val,
                                         comp_scale, tex_b1c0, r384, r420);
            float ev1 = eval_exposure_ev(luma,         flag_410, c400, r3f0, comp_const_flag, comp_const_val,
                                         comp_scale, tex_b1c0, r384, r420);

            float log_e = mad(w0, ev0 - input.log_exp, input.log_exp);
            log_e       = mad(w1, ev1 - log_e, log_e);
            exposure    = exp2(log_e);
        }

        // 7b'. Parametric filmic rational curve (B+0x020[0..1]) (0x11f0..0x12b4).
        Buffer<float4> buf_b020 = ResourceDescriptorHeap[table_slot(table_b, 0x020u)];
        float3 t0 = buf_b020[0].xyz;
        float4 t1 = buf_b020[1];

        float3 x   = max(0.0f, color * exposure);
        float3 num = mad(mad(x, t0.x, t1.x), x, t1.y);
        float3 den = mad(mad(x, t0.x, t0.y), x, t1.z);
        color = saturate((num * rcp(den) - t1.w) * t0.z);
    }

    // -------------------------------------------------------------------------
    // 8. Optional 1D-LUT vignette (B+0x0a0.w) (0x12b8..0x1414).
    // -------------------------------------------------------------------------
    float4 r220 = cb_f4(cb, 0x220u);
    if (asuint(r220.w) != 0u)
    {
        float4 r210 = cb_f4(cb, 0x210u);
        float4 r230 = cb_f4(cb, 0x230u);
        float4 r240 = cb_f4(cb, 0x240u);

        float2 d  = uv - r210.xy;
        float  rx = r210.z * (r230.x * d.x + r230.y * d.y);
        float  ry = r210.w * (r230.z * d.x + r230.w * d.y);
        float  vig_u = saturate(r240.w * (ry * ry - r240.x + rx * rx));

        Texture1D<half4> tex_vig = ResourceDescriptorHeap[table_slot(table_b, 0x0a0u)];
        float vig = r220.w * float(tex_vig.Sample(s_linear, vig_u).w);

        float k = r240.z;
        if (k > 1.0f)
        {
            color = color * rcp(color + k);
            float3 target = clamp(r220.rgb, 0.0f, 0.5f);
            color = mad(target - color, vig, color);
            color = (k * color) * rcp(max(asfloat(0x358637bdu), 1.0f - color));
        }
        else
        {
            color = float3(mad(half3(r220.rgb) - half3(color), half(vig), half3(color)));
        }
    }

    // -------------------------------------------------------------------------
    // 9. Linear-to-sRGB / display EOTF transfer on parametric path (0x1418..0x149c).
    // -------------------------------------------------------------------------
    if (!use_lut_tonemap)
    {
        float4 eotf4     = cb_f4(cb_500, 0x02cu);
        float3 lin_part  = eotf4.x * color;
        float3 pow_part  = mad(exp2(eotf4.y * log2(max(color, 1e-30f))), eotf4.z, -eotf4.w);
        color = select(color < asfloat(0x3b4d2e1cu), lin_part, pow_part);
    }

    // -------------------------------------------------------------------------
    // 10. Optional 8-tap procedural film grain (0x14a0..0x19b0).
    // -------------------------------------------------------------------------
    uint4 r090_u = cb_u4(cb, 0x090u);
    if (r090_u.x != 0u)
    {
        float4 r070   = cb_f4(cb, 0x070u);
        uint4  r080_u = cb_u4(cb, 0x080u);
        float  grain_strength = asfloat(r080_u.x);
        float  k_grain        = asfloat(r090_u.y);

        float  seed      = r070.x;
        float2 p         = r070.w * uv;
        float  base_d    = mad(asfloat(0x41cfd639u), p.x, asfloat(0x431c774cu) * p.y);
        float  seed_step = (asfloat(0x41cfd639u) + asfloat(0x431c774cu)) * seed;
        float  sum8 =
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3d8f5c29u)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3de147aeu)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e051eb8u)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e2e147bu)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e428f5cu)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e6b851fu)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e947ae1u)) +
            grain_hash_hoisted(base_d, seed_step, asfloat(0x3e9eb852u));

        float grain = saturate(mad(0.125f, sum8, r070.z));

        if (r080_u.w != 0u)
        {
            color = grain.xxx;
        }
        else
        {
            bool reinhard = (r080_u.z != 0u);
            if (reinhard)
            {
                color = color * rcp(color + k_grain);
            }

            if (r080_u.y != 0u)
            {
                float lum = mad(asfloat(0x3d93dd98u), color.b,
                            mad(asfloat(0x3e59b3d0u), color.r, asfloat(0x3f371759u) * color.g));
                grain = mad((lum * lum) * (-0.5f * grain), lum, grain);
            }

            if (r090_u.z != 0u)
            {
                // Soft-light blend (half3 HFMA2 on [0, 1] display-referred color)
                half3 c_h   = half3(color);
                half  g_h   = half(grain);
                half  g2    = 2.0h * g_h;
                half3 dark  = c_h * mad(1.0h - g2, c_h, g2);
                half3 light = mad(sqrt(c_h), g2 - 1.0h, c_h * (2.0h * (1.0h - g_h)));
                half3 blended = (g_h < 0.5h) ? dark : light;
                color = float3(mad(half(grain_strength), blended - c_h, c_h));
            }
            else if (r090_u.w != 0u)
            {
                // Overlay blend (half3 HFMA2)
                half3 c_h     = half3(color);
                half  g_h     = half(grain);
                half3 dark    = c_h * (2.0h * g_h);
                half3 light   = mad(-(2.0h * (1.0h - c_h)), 1.0h - g_h, 1.0h);
                half3 blended = select(c_h < 0.5h, dark, light);
                color = float3(mad(half(grain_strength), blended - c_h, c_h));
            }
            else
            {
                // Additive blend with 2.5% floor (half3 HFMA2)
                half3 c_h     = half3(color);
                half  delta_g = half(grain_strength * (grain - 0.5f));
                color = float3(max(half(asfloat(0x3ccccccdu)) * c_h, c_h + delta_g));
            }

            if (reinhard)
            {
                color = (k_grain * color) * rcp(max(asfloat(0x358637bdu), 1.0f - color));
            }
        }
    }

    // -------------------------------------------------------------------------
    // 11. Purkinje / mesopic scotopic night-vision tint (0x19b4..0x1a80).
    // -------------------------------------------------------------------------
    float2 c460 = cb_f2(cb, 0x460u);
    float4 r480 = cb_f4(cb, 0x480u);
    float  scotopic_w = saturate(mad(scotopic_factor, c460.x, c460.y));
    [branch]
    if (scotopic_w > 0.0f)
    {
        float4 r450 = cb_f4(cb, 0x450u);
        float X = max(asfloat(0x3c23d70au),
                      mad(asfloat(0x3e248e8au), color.b,
                      mad(asfloat(0x3ea617c2u), color.g, asfloat(0x3f03d07du) * color.r)));
        float Y = max(0.0f,
                      mad(asfloat(0x3d837b4au), color.b,
                      mad(asfloat(0x3f2b9f56u), color.g, asfloat(0x3e87e282u) * color.r)));
        float Z = max(0.0f,
                      mad(asfloat(0x3f59b3d0u), color.b,
                      mad(asfloat(0x3dff9724u), color.g, asfloat(0x3ccb295fu) * color.r)));

        float scotopic_v = Y * mad(mad(Y + Z, rcp(X), 1.0f), asfloat(0x3faa3d71u), asfloat(0xbfd70a3du));
        color = mad(mad(r450.w * scotopic_v, r450.rgb, -color), scotopic_w, color);
    }

    // -------------------------------------------------------------------------
    // 12. Optional perspective-warped screen overlay (B+0x420) (0x1a84..0x1b28).
    // -------------------------------------------------------------------------
    if (asuint(r480.w) != 0u)
    {
        float4 r490 = cb_f4(cb, 0x490u);
        float  vx   = mad(r490.y - r490.x, uv.x, r490.x);
        float  vy   = mad(r490.z - r490.w, uv.y, r490.w);
        float  ou   = mad(r480.z * (uv.x - 0.5f), rcp(vy), 0.5f - r480.x);
        float  ov   = mad(r480.z * (uv.y - 0.5f), rcp(vx), 0.5f - r480.y);

        Texture2D<half4> tex_scr_ovl = ResourceDescriptorHeap[table_slot(table_b, 0x420u)];
        half3 scr_ovl = tex_scr_ovl.Sample(s_linear, float2(ou, ov)).rgb;
        color = float3(mad(scr_ovl - half3(color), half(r480.w), half3(color)));
    }

    // -------------------------------------------------------------------------
    // 13. Final luminance alpha, blue-noise dithering & SDR clamp (0x1b2c..0x1c18).
    // -------------------------------------------------------------------------
    float out_a = mad(asfloat(0x3d93a92au), color.b,
                  mad(asfloat(0x3e59999au), color.r, asfloat(0x3f372474u) * color.g));

    bool   sdr_mode     = (cb_u1(cb_500, 0x00cu) == 0u);
    float3 dither_scale = cb_f3(cb, 0x180u);
    float  dither       = mad(float(bn_xy), 2.0f, -1.0f);

    if (sdr_mode)
    {
        color = float3(saturate(mad(half3(dither_scale), half(dither), half3(color))));
        out_a = saturate(out_a);
    }
    else
    {
        float sgn = (dither != 0.0f) ? asfloat((asuint(dither) & 0x80000000u) | 0x3f800000u) : 0.0f;
        dither = (1.0f - sqrt(1.0f - abs(dither))) * sgn;
        color = mad(dither_scale, dither, color);
    }

    return float4(color, out_a);
}
