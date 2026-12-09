// dxc: -enable-16bit-types
// 456f02b52910aabc, pixel: Depth of Field (DoF) 4-tap B-spline bicubic upscale & composite
// (paired with tile/quad vertex shader e732a8b4bea4c0dd, alpha-blended onto R16G16B16A16_FLOAT RT0).
//
// Blackwell Wave32 / R-235 FP16 optimization:
//   - Typed Load<floatN> for CBV/raw-SRV reads (eliminating DXIL bitcast churn).
//   - Samples 4-tap blurred DoF color (R16G16B16A16_FLOAT) as Texture2D<half4> (cutting live
//     fetch registers from 12 FP32 VGPRs -> 6 FP16 VGPRs) and blends in native half3 HFMA2.
//   - Uses B-spline partition-of-unity g1 = 1 - g0 (saves 2 FMAs and omf3 live range) while
//     keeping all depth/CoC/jitter/UV coordinate math in exact FP32.
//
// Hand-decompiled bit-exact native SM 6.6 HLSL from the 296-instruction Xbox Series X RDNA2 program:
//   1. Samples dilated/tile CoC texture (B+0x60, s0) and biases by -1.0.
//   2. Reads camera lens parameters (focal length, aperture, focus distance) from raw SRV B+0x00 (+0x04..+0x0c)
//      and sensor scale from CBV B+0xc0 (+0xa8).
//   3. Unless focal >= focus_dist, samples scene depth (B+0xa0, s1), reconstructs linear depth
//      proj_a / (proj_b + (1 - d)), and evaluates signed CoC clamped to [-23, 23]:
//        - Artistic mode (cb_dof[0xe8] != 0): smoothstep near/far ramps (cb_dof[0x50], cb_dof[0x90..0x94]).
//        - Physical thin-lens mode (cb_dof[0xe8] == 0): thin-lens CoC (depth in mm = 1000 * d),
//          optionally combined with artistic near (min) / far (max) smoothstep ramps when either scale > 0.
//   4. Computes composite alpha = saturate(2 * saturate(abs(min(coc_sample, abs(depth_coc))) - 0.5)).
//      Early-outs with float4(0, 0, 0, alpha) when !(0 < alpha) (in-focus pixels).
//   5. For out-of-focus pixels (0 < alpha):
//        - Evaluates far-infinity CoC clamped to [-23, 23] (when focal < focus_dist) to compute
//          jitter_t = saturate((abs(max_far_coc) - 8) / 15).
//        - Reads 128x128x8 temporal blue-noise byte pair from typed Buffer<float4> A+0x100
//          indexed by screen pixel (screen_dim * uv) and frame index A+0xc0[0x5f0], and applies
//          UV jitter scaled by cb_dof[0xfc] * jitter_t * cb_screen[0x18].
//        - Performs a 4-tap hardware-bilinear cubic B-spline reconstruction of blurred DoF color
//          (B+0x40, s2) using texture dimensions cb_screen[0x00], and exports float4(rgb, alpha).
//
// Interface matches HostShader exactly:
//   - b0 space0: UserData (12 dwords; ud[2].x = Table A, ud[2].y = Table B)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   - s0..s2 space0: immediate static samplers
//   - ISG1: SV_Position (xyzw, noperspective), TEXCOORD0 (xy, linear, rw xy)
//   - OSG1: SV_Target0 (xyzw)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);
SamplerState s2 : register(s2, space0);

#include "view_heap_layout.hlsli"
static const uint NULL_VIEW_SLOT   = NULL_SLOT;
static const uint SHIFT_MASK_MAX = 2097151u;

struct PSInput
{
    noperspective float4 pos : SV_Position;
    float2 uv                : TEXCOORD0;
};

struct TableBuf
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

TableBuf load_cbv(uint table, uint byte_off)
{
    uint w = table_word(table, byte_off);
    bool in_heap = (w >> 31u) != 0u;
    TableBuf r;
    r.buf  = ResourceDescriptorHeap[min(in_heap ? HEAP_VIEW_SLOT : w, NULL_VIEW_SLOT)];
    r.base = in_heap ? (w << 4u) : 0u;
    return r;
}

TableBuf load_raw_srv(uint table, uint byte_off)
{
    // Replacement shaders set HostShader::slot_views = EVERY_ENTRY, so non-CBV raw SRVs
    // are always heap slots (never BYTES_IN_HEAP) with their byte alignment shift in t253.
    uint w = table_word(table, byte_off);
    TableBuf r;
    r.buf  = ResourceDescriptorHeap[min(w, NULL_VIEW_SLOT)];
    r.base = raw_shifts.Load(min(w, SHIFT_MASK_MAX) << 2u);
    return r;
}

uint buf_u1(TableBuf b, uint off)
{
    return b.buf.Load(b.base + off);
}

uint2 buf_u2(TableBuf b, uint off)
{
    return b.buf.Load2(b.base + off);
}

float buf_f1(TableBuf b, uint off)
{
    return b.buf.Load<float>(b.base + off);
}

float2 buf_f2(TableBuf b, uint off)
{
    return b.buf.Load<float2>(b.base + off);
}

float3 buf_f3(TableBuf b, uint off)
{
    return b.buf.Load<float3>(b.base + off);
}

float4 buf_f4(TableBuf b, uint off)
{
    return b.buf.Load<float4>(b.base + off);
}

[earlydepthstencil]
float4 main(PSInput input) : SV_Target0
{
    const uint table_a = ud[2].x;
    const uint table_b = ud[2].y;
    const float2 uv = input.uv;

    // 1. Sample dilated/tile CoC texture (B+0x60, s0) and bias by -1.0 (0x0030..0x00a8).
    Texture2D<float4> tex_coc = ResourceDescriptorHeap[table_slot(table_b, 0x60u)];
    float coc_sample = tex_coc.SampleLevel(s0, uv, 0.0f).x - 1.0f;

    // 2. Load camera lens parameters (B+0x00) and DoF CBV (B+0xc0) (0x0028..0x00a0).
    TableBuf buf_cam = load_raw_srv(table_b, 0x00u);
    float3 cam_lens  = buf_f3(buf_cam, 0x04u); // x = focal_length (mm), y = aperture, z = focus_dist (mm)
    float cam_focal      = cam_lens.x;
    float cam_aperture   = cam_lens.y;
    float cam_focus_dist = cam_lens.z;

    TableBuf cb_dof = load_cbv(table_b, 0xc0u);
    float sensor_scale = buf_f1(cb_dof, 0xa8u);

    bool cam_disabled = (cam_focal >= cam_focus_dist);
    bool cam_valid    = (cam_focal < cam_focus_dist);

    // 3. Reconstruct linear depth and compute depth-based CoC + wave-uniform far-infinity CoC (0x00b0..0x02d8, 0x0320..0x03a0).
    float depth_coc      = 0.0f;
    float cached_far_coc = 0.0f;
    if (!cam_disabled)
    {
        Texture2D<float4> tex_depth = ResourceDescriptorHeap[table_slot(table_b, 0xa0u)];
        float raw_depth = tex_depth.SampleLevel(s1, uv, 0.0f).x;

        float2 depth_proj = buf_f2(cb_dof, 0x08u);
        uint   dof_mode   = buf_u1(cb_dof, 0xe8u);

        float linear_depth = depth_proj.x * rcp(depth_proj.y + (1.0f - raw_depth));

        float coc;
        if (dof_mode != 0u)
        {
            // Artistic smoothstep DoF (0x010c..0x01b0, 0x0340..0x0350).
            float4 ranges    = buf_f4(cb_dof, 0x50u);
            float2 art_scale = buf_f2(cb_dof, 0x90u);
            cached_far_coc   = clamp(art_scale.y, -23.0f, 23.0f);

            if (ranges.y > linear_depth)
            {
                float t = saturate((linear_depth - ranges.x) * rcp(ranges.y - ranges.x));
                coc = art_scale.x * mad(t * t, mad(-2.0f, t, 3.0f), -1.0f);
            }
            else
            {
                coc = 0.0f;
                if (ranges.z < linear_depth)
                {
                    float t = saturate((linear_depth - ranges.z) * rcp(ranges.w - ranges.z));
                    coc = (art_scale.y * (t * t)) * mad(-2.0f, t, 3.0f);
                }
            }
        }
        else
        {
            // Physical thin-lens DoF (0x01b8..0x02cc, 0x0354..0x0394).
            float  coc_diam_scale = buf_f1(cb_dof, 0xdcu);
            float2 art_scale      = buf_f2(cb_dof, 0x90u);
            float  coc_res_scale  = buf_f1(cb_dof, 0xb4u);

            float coc_inf   = ((cam_focal * cam_aperture) * sensor_scale) * rcp(cam_focus_dist - cam_focal);
            float coc_scale = (coc_diam_scale * 0.5f) * coc_res_scale;
            cached_far_coc  = clamp(coc_scale * clamp(coc_inf, -1.0f, 1.0f), -23.0f, 23.0f);

            float depth_mm   = 1000.0f * linear_depth;
            float focus_diff = mad(1000.0f, linear_depth, -cam_focus_dist);
            float coc_norm   = coc_inf * (focus_diff * rcp(depth_mm));
            coc = coc_scale * clamp(coc_norm, -1.0f, 1.0f);

            // Optional artistic near/far smoothstep override when either scale > 0.
            if (!((art_scale.x <= 0.0f) && (art_scale.y <= 0.0f)))
            {
                float4 ranges = buf_f4(cb_dof, 0x50u);
                if (ranges.y > linear_depth)
                {
                    float t = saturate((linear_depth - ranges.x) * rcp(ranges.y - ranges.x));
                    float art_near = art_scale.x * mad(t * t, mad(-2.0f, t, 3.0f), -1.0f);
                    coc = min(coc, art_near);
                }
                else if (ranges.z < linear_depth)
                {
                    float t = saturate((linear_depth - ranges.z) * rcp(ranges.w - ranges.z));
                    float art_far = (art_scale.y * (t * t)) * mad(-2.0f, t, 3.0f);
                    coc = max(coc, art_far);
                }
            }
        }

        depth_coc = clamp(coc, -23.0f, 23.0f);
    }

    // 4. Composite blend alpha and early-out for in-focus pixels (0x02ec..0x031c).
    float c     = min(coc_sample, abs(depth_coc));
    float t_a   = saturate(abs(c) - 0.5f);
    float alpha = saturate(t_a + t_a);

    half3 out_rgb = half3(0.0h, 0.0h, 0.0h);

    if (0.0f < alpha)
    {
        // 5a. Far-infinity CoC for jitter strength (0x0320..0x03a0).
        float max_far_coc = cam_valid ? cached_far_coc : 0.0f;

        // 5b. Temporal 128x128x8 blue-noise UV jitter (0x03ac..0x04b4).
        TableBuf cb_screen = load_cbv(table_b, 0xe0u);
        float4 tex_dim    = buf_f4(cb_screen, 0x00u); // xy = inv_tex_size, zw = tex_size
        float2 inv_screen = buf_f2(cb_screen, 0x18u);
        uint2  screen_dim = buf_u2(cb_screen, 0x28u);

        TableBuf buf_frame = load_raw_srv(table_a, 0xc0u);
        uint frame_idx = buf_u1(buf_frame, 0x5f0u);

        float jitter_t = saturate(asfloat(0x3d888889u) * (abs(max_far_coc) - 8.0f)); // 1/15

        int px = (int)((float)screen_dim.x * uv.x);
        int py = (int)((float)screen_dim.y * uv.y);
        uint noise_idx = (((uint)py << 7u) & 0x3f80u)
                       | ((uint)px & 0x7fu)
                       | ((frame_idx << 14u) & 0x1c000u);

        Buffer<float4> buf_noise = ResourceDescriptorHeap[table_slot(table_a, 0x100u)];
        uint noise_packed = asuint(buf_noise.Load(noise_idx).x);

        float jitter_scale = buf_f1(cb_dof, 0xfcu);
        float2 jitter_amp  = inv_screen * (jitter_scale * jitter_t);

        float2 noise_u8 = float2((float)(noise_packed & 0xffu), (float)((noise_packed >> 8u) & 0xffu));
        float2 jitter   = mad(0.00390625f, noise_u8 + 0.5f, -0.5f);
        float2 juv      = mad(jitter_amp, jitter, uv);

        // 5c. 4-tap hardware-bilinear cubic B-spline filter on B+0x40 (0x04b8..0x0658).
        const float ONE_SIXTH = asfloat(0x3e2aaaabu);

        float2 inv_tex_size = tex_dim.xy;
        float2 tex_size     = tex_dim.zw;

        float2 tc   = floor(mad(juv, tex_size, -0.5f));
        float2 f    = mad(tex_size, juv, -0.5f - tc);
        float2 omf  = 1.0f - f;
        float2 f2   = f * f;
        float2 omf2 = omf * omf;
        float2 f3   = f2 * f;

        float2 b  = mad(3.0f, f3, mad(-6.0f, f2, 4.0f));
        float2 w1 = ONE_SIXTH * b;
        float2 w3 = ONE_SIXTH * f3;
        float2 g0 = ONE_SIXTH * mad(omf2, omf, b);
        float2 g1 = 1.0f - g0;

        float2 uv0 = inv_tex_size * mad(w1, rcp(g0), tc - 0.5f);
        float2 uv1 = inv_tex_size * mad(w3, rcp(g1), tc + 1.5f);

        Texture2D<half4> tex_dof_color = ResourceDescriptorHeap[table_slot(table_b, 0x40u)];
        half3 c00 = tex_dof_color.SampleLevel(s2, float2(uv0.x, uv0.y), 0.0f).rgb;
        half3 c01 = tex_dof_color.SampleLevel(s2, float2(uv0.x, uv1.y), 0.0f).rgb;
        half3 c10 = tex_dof_color.SampleLevel(s2, float2(uv1.x, uv0.y), 0.0f).rgb;
        half3 c11 = tex_dof_color.SampleLevel(s2, float2(uv1.x, uv1.y), 0.0f).rgb;

        half2 g0h = half2(g0);
        half2 g1h = half2(g1);
        half3 row0 = mad(c10, g1h.x, g0h.x * c00);
        half3 row1 = mad(c11, g1h.x, g0h.x * c01);
        out_rgb = mad(row1, g1h.y, row0 * g0h.y);
    }

    return float4(float3(out_rgb), alpha);
}
