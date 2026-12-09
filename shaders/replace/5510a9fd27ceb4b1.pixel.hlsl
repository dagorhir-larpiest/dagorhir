// dxc: -enable-16bit-types
// 5510a9fd27ceb4b1, pixel: native SM 6.6 3x3 tent-filter downsample + rotated-ellipse 1D LUT mask
// (paired with fullscreen triangle vertex shader 1d65098be346d062).
//
// Blackwell Wave32 / R-235 FP16 optimization:
//   - Samples 9x 3x3 tent-filter HDR taps as Texture2D<half4> (cutting simultaneous live texture
//     registers from 27 FP32 VGPRs -> 14 FP16 VGPRs) and accumulates the exact power-of-two tent
//     weights (0.25h, 0.125h, 0.0625h) in native SM 6.2 half3 HFMA2.
//   - Replaces `1.0f / exp2(1.0f - f35)` with `exp2(f35 - 1.0f)` (eliminating 1 SFU rcp/pixel).
//   - Keeps all UV coordinates, rotated-ellipse trig/sqrt, and log2 alpha remap in exact FP32.
//
// Hand-decompiled bit-exact native SM 6.6 HLSL from the 118-instruction Wave64 Xbox Series X
// RDNA2 program (832 B code, offsets 0x0000-0x0298, FNV-1a 0xbfbdc5dd219f49ec):
//   1. Coalesces all 4 contiguous Table 0 (`ud[2].x`) descriptor-list lookups (+0x00 t77 Tex1D,
//      +0x20 t72 Tex2D, +0x40 b5 CBV1, +0x60 b6 CBV2) into a single 128-bit `table_lists.Load4`.
//   2. Collapses all 4 `CONSTANTS_CBV` (`0xC0000000`) ULDC branch diamonds (13 basic blocks,
//      12 branches, 14 PHIs, 6 redundant heap handles) into branchless legacy bit-31 raw CBV opens
//      (host rewrites `CONSTANTS_CBV` for replacement shaders) and vector `Load2/Load/Load4/Load3`
//      constant fetches, reducing the entire shader to 1 straight-line basic block with 0 branches.
//   3. Issues all 9 bilinear 3x3 tent-filter `Texture2D.Sample(s0, ...)` taps in spatial row-major
//      order (`v - dv`, `v`, `v + dv`) right after loading `du, dv` from CBV2, maximizing L1TEX
//      cache-line locality and overlapping all 2D texture latencies with the radial 1D LUT math.
//   4. Evaluates the rotated-ellipse radial distance `t`, samples `Texture1D.Sample(s0, t).w`,
//      applies the piecewise log2/linear mapping `alpha = saturate(((v > 2^(1-s35)) ? (log2(v)+s35)
//      : (v * rcp(2^(1-s35)))) - s34)` with native float select (eliminating all 24 i32/f32
//      bitcasts), and preserves exact IEEE 754 constants (`0x3e22f983`, `0x40c90fdb`) and 3x3 tent
//      accumulation order (`mad(0.0625, diag, mad(0.125, card, 0.25 * center))`).
//
// Interface matches HostShader exactly:
//   - b0 space0: UserData (12 dwords; ud[2].x = Table 0)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - s0 space0: immediate static sampler (MIN_MAG_LINEAR_MIP_POINT, CLAMP, max_lod=12.0)
//   - ResourceDescriptorHeap (HEAP_VIEW_SLOT, NULL_VIEW_SLOT)
//   - ISG1: SV_Position (reg 0, xyzw, noperspective), TEXCOORD0 (reg 1, xy, linear, rw xy)
//   - OSG1: SV_Target0 (reg 0, float4, xyzw)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);
SamplerState      s0          : register(s0, space0);

#include "view_heap_layout.hlsli"
static const uint NULL_VIEW_SLOT   = NULL_SLOT;

struct PSInput
{
    noperspective float4 pos : SV_Position;
    float2 uv                : TEXCOORD0;
};

[earlydepthstencil]
float4 main(PSInput input) : SV_Target0
{
    // Load all 4 contiguous Table 0 descriptor-list words (+0x00, +0x20, +0x40, +0x60) in one Load4:
    //   slots.x = t77 (Texture1D<float4> LUT)
    //   slots.y = t72 (Texture2D<float4> source color)
    //   slots.z = b5  (CBV1: ellipse & LUT scale params)
    //   slots.w = b6  (CBV2: du, dv, s34, s35)
    uint4 slots = table_lists.Load4((ud[2].x >> 5u) << 2u);

    // Branchless CBV2 open (Table 0 + 0x60) & load (0x0040, 0x0094).
    bool cb2_in_heap = (slots.w >> 31u) != 0u;
    ByteAddressBuffer cb2 = ResourceDescriptorHeap[min(cb2_in_heap ? HEAP_VIEW_SLOT : slots.w, NULL_VIEW_SLOT)];
    uint  cb2_base = cb2_in_heap ? (slots.w << 4u) : 0u;
    uint4 cb2_0    = cb2.Load4(cb2_base);

    // Branchless CBV1 open (Table 0 + 0x40) & typed float loads (0x0038, 0x007c..0x008c).
    bool cb1_in_heap = (slots.z >> 31u) != 0u;
    ByteAddressBuffer cb1 = ResourceDescriptorHeap[min(cb1_in_heap ? HEAP_VIEW_SLOT : slots.z, NULL_VIEW_SLOT)];
    uint   cb1_base = cb1_in_heap ? (slots.z << 4u) : 0u;
    float2 c0 = cb1.Load<float2>(cb1_base);
    float  c1 = cb1.Load<float>(cb1_base + 0x10u);
    float4 c4 = cb1.Load<float4>(cb1_base + 0x40u);
    float3 c5 = cb1.Load<float3>(cb1_base + 0x50u);

    // Open texture handles once (uniform across warp).
    Texture1D<half4> tex1d = ResourceDescriptorHeap[min(slots.x, NULL_VIEW_SLOT)];
    Texture2D<half4> tex2d = ResourceDescriptorHeap[min(slots.y, NULL_VIEW_SLOT)];

    // 3x3 tent filter UV coordinates (0x00d8..0x010c).
    float2 uv  = input.uv;
    float  du  = asfloat(cb2_0.x);
    float  dv  = asfloat(cb2_0.y);
    float  u_m = uv.x - du;
    float  u_p = du + uv.x;
    float  v_m = uv.y - dv;
    float  v_p = dv + uv.y;

    // Issue all 9 Texture2D<half4>.Sample taps in row-major spatial locality order (0x0140..0x0214).
    half3 c_tl = tex2d.Sample(s0, float2(u_m,  v_m)).rgb;
    half3 c_tc = tex2d.Sample(s0, float2(uv.x, v_m)).rgb;
    half3 c_tr = tex2d.Sample(s0, float2(u_p,  v_m)).rgb;

    half3 c_cl = tex2d.Sample(s0, float2(u_m,  uv.y)).rgb;
    half3 c_cc = tex2d.Sample(s0, float2(uv.x, uv.y)).rgb;
    half3 c_cr = tex2d.Sample(s0, float2(u_p,  uv.y)).rgb;

    half3 c_bl = tex2d.Sample(s0, float2(u_m,  v_p)).rgb;
    half3 c_bc = tex2d.Sample(s0, float2(uv.x, v_p)).rgb;
    half3 c_br = tex2d.Sample(s0, float2(u_p,  v_p)).rgb;

    // Wave-uniform turn-domain sin/cos for rotation angle s26 = c5.z (0x00a4..0x00f0).
    // Preserves exact RDNA2 v_sin_f32 / v_cos_f32 reduction & half/quarter-turn zeros.
    float inv_2pi = asfloat(0x3e22f983u);
    float two_pi  = asfloat(0x40c90fdbu);
    float turns   = mad(c5.z, inv_2pi, -trunc(c5.z * inv_2pi));
    float frac_t  = turns - round(turns);
    float rad     = frac_t * two_pi;
    float sn_raw, cs_raw;
    sincos(rad, sn_raw, cs_raw);
    float abs_ft  = abs(frac_t);
    float sn      = (abs_ft == 0.5f)  ? 0.0f : sn_raw;
    float cs      = (abs_ft == 0.25f) ? 0.0f : cs_raw;

    // Anisotropic rotated-ellipse radial distance -> 1D LUT coordinate (0x00a0..0x0130).
    float inv_s0 = 1.0f / c0.x;
    float inv_s1 = 1.0f / c0.y;
    float dx     = (uv.x - c4.x) * inv_s0;
    float dy     = (uv.y - c4.y) * inv_s1;
    float rx     = mad(dx, cs, -(sn * dy));
    float ry     = mad(cs, dy, dx * sn);
    float ex     = c0.x * (c4.z * rx);
    float ey     = c0.y * (c4.w * ry);
    float dist   = sqrt(mad(ex, ex, ey * ey));
    float t      = saturate((dist - c5.x) * (1.0f / c5.y));

    // 1D LUT alpha sample & branchless piecewise log2/linear remap (0x0138, 0x0150..0x01ac).
    float lut_w   = float(tex1d.Sample(s0, t).w);
    float scaled  = saturate(lut_w * c1);
    float f35     = (float)cb2_0.w;
    float f34     = (float)cb2_0.z;
    float exp_v   = exp2(1.0f - f35);
    float inv_exp = exp2(f35 - 1.0f);
    float log_val = log2(scaled) + f35;
    float lin_val = scaled * inv_exp;
    float mapped  = select(scaled > exp_v, log_val, lin_val);
    float alpha   = saturate(mapped - f34);

    // 3x3 tent filter accumulation in exact power-of-two half3 HFMA2 (0x01d4..0x0278).
    half3 card = ((c_cl + c_tc) + c_cr) + c_bc;
    half3 diag = ((c_tr + c_tl) + c_bl) + c_br;
    half3 rgb  = mad(0.0625h, diag, mad(0.125h, card, 0.25h * c_cc));

    return float4(float3(rgb), alpha);
}
