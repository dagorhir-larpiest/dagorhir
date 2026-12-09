// 4e1ca5001eccbd27, pixel: PS_LinearDepthOpaque_f1f2249c_Wrapped
// (paired with mesh shader 321d411b20a35ef9, linear omni-shadow depth pass exporting SV_Depth).
//
// Hand-decompiled bit-exact native SM 6.6 HLSL from the 51-instruction Wave64 Xbox Series X
// RDNA2 program (offsets 0x0000-0x0114, FNV-1a 0xc57745f57977314f, 12 VGPRs, 20 SGPRs):
//   1. Resolves CBV at Table 1 (`ud[2].y`) + 0x160 (`b22 space1`) once (eliminating the
//      translator's duplicate `CONSTANTS_CBV` branch diamonds and redundant heap handles)
//      and loads inv_range (`cb[0x19c]`) + aligned float4 params (`cb[0x1a0..0x1ac]`).
//   2. Computes linear distance depth from perspective-interpolated `TEXCOORD0.xyz`:
//      `d = inv_range * (params.x + length(TEXCOORD0.xyz))`.
//   3. Evaluates Interleaved Gradient Noise (IGN) from `SV_Position.xy` using exact IEEE
//      constants (`0x42492d33`, `0x3d897143`, `0x3bbf4590`, `0x4253ee82`) and dither
//      threshold `thresh = saturate(params.w + params.w)`.
//   4. Computes coarse quad-derivative slope-scaled depth bias unconditionally in uniform
//      control flow via `QuadReadLaneAt(d, 0/1/2)` (matching RDNA2 WQM `ds_swizzle_b32`
//      `0x8000`/`0x8055`/`0x80aa` without divergent quad ops or branching):
//      `biased = saturate(mad(max(abs(d1 - d0), abs(d2 - d0)), abs(params.y), d))`.
//   5. Selects `(thresh >= ign) ? biased : 1.0f` and exports `SV_Depth`.
//
// Interface matches HostShader exactly:
//   - b0 space0: UserData (12 dwords; ud[2].y = Table 1)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - ISG1: SV_Position (xyzw, noperspective, rw xy), TEXCOORD0 (xyz, linear, rw xyz)
//   - OSG1: SV_Depth (float)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[3];
};

ByteAddressBuffer table_lists : register(t252, space1);

#include "view_heap_layout.hlsli"
static const uint NULL_VIEW_SLOT = NULL_SLOT;

struct PSInput
{
    noperspective float4 pos : SV_Position;
    float3 world_rel         : TEXCOORD0;
};

float main(PSInput input) : SV_Depth
{
    // Resolve CBV descriptor at Table 1 (ud[2].y) + 0x160 (0x0024..0x0030).
    uint w = table_lists.Load(((ud[2].y + 0x160u) >> 5u) << 2u);
    bool in_heap = (w >> 31u) != 0u;
    ByteAddressBuffer cb = ResourceDescriptorHeap[min(in_heap ? HEAP_VIEW_SLOT : w, NULL_VIEW_SLOT)];
    uint base = in_heap ? (w << 4u) : 0u;

    // Load inv_range (0x19c) and aligned float4 params (0x1a0..0x1ac) (0x007c..0x0084).
    float  inv_range = asfloat(cb.Load(base + 0x19cu));
    float4 params    = asfloat(cb.Load4(base + 0x1a0u));

    // Linear depth: d = inv_range * (params.x + length(world_rel)) (0x0038..0x00bc).
    float3 v = input.world_rel;
    float  dist_sq = mad(v.z, v.z, mad(v.y, v.y, v.x * v.x));
    float  d = inv_range * (params.x + sqrt(dist_sq));

    // Interleaved Gradient Noise from SV_Position.xy (0x0044..0x00a0).
    float2 p = input.pos.xy + asfloat(0x42492d33u);
    float  ign = frac(asfloat(0x4253ee82u) * frac(mad(asfloat(0x3bbf4590u), p.y, asfloat(0x3d897143u) * p.x)));

    // Dither threshold: saturate(cb[0x1ac] + cb[0x1ac]) (0x00b0).
    float thresh = saturate(params.w + params.w);

    // Coarse quad slope-scaled depth bias (0x00c8..0x00f8), hoisted to uniform control flow
    // to match RDNA2 WQM ds_swizzle_b32 (0x8000, 0x8055, 0x80aa) branchlessly.
    float d0 = QuadReadLaneAt(d, 0u);
    float d1 = QuadReadLaneAt(d, 1u);
    float d2 = QuadReadLaneAt(d, 2u);
    float slope  = max(abs(d1 - d0), abs(d2 - d0));
    float biased = saturate(mad(slope, abs(params.y), d));

    // Export biased depth when thresh >= ign, else 1.0f (0x00a4, 0x00c0..0x010c).
    return (thresh >= ign) ? biased : 1.0f;
}
