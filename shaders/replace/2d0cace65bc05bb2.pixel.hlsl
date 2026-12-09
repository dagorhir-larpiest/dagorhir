// 2d0cace65bc05bb2, pixel: PS_HairStrandVBuffer_8e7634e5_Wrapped
// Hair strand visibility-buffer rasterization pass (paired with VS 1df91ec81a678fd0,
// VS_HairStrandGeometry_8e7634e5_Wrapped, writing 64-bit packed uint2 to R32G32_UINT RT0).
//
// Hand-decompiled 100% bit-exact native SM 6.6 HLSL from the 71-instruction Xbox Series X RDNA2 program:
//   1. Reads the per-hair-group flag word from raw SRV Table A + 0x2a0 at byte offset
//      group_id * 336 + 140 (group_id = ud[3].y / s13) and checks the 2x2 screen-quad
//      checkerboard mask in bits 24..27 against bit ((uint(pos.y) << 1) & 2) | (uint(pos.x) & 1).
//      Discards immediately if the quad bit is clear.
//   2. Reads the frame temporal seed from raw SRV Table A + 0x1a0 at byte offset 0x5f0,
//      combines it with the top 9 bits of TEXCOORD0 ((strand >> 23) + frame_seed + 37) & 63,
//      and evaluates Interleaved Gradient Noise (IGN) with exact RDNA2 IEEE-754 constants and
//      v_fract_f32 [0, 1 - 2^-24] clamping. Discards if TEXCOORD6 (coverage) < ign.
//   3. Quantizes saturate(SV_Position.z) to 24-bit unsigned depth via
//      uint(mad(16777215.0f, saturate(pos.z), 0.5f)) and packs the 64-bit visibility record
//      into SV_Target0 (uint2):
//        - bit  0:      0
//        - bits 1..3:   flags (ud[2].z / s10, ORed across full 32-bit width as s10 << 1 / s10 >> 31)
//        - bits 4..26:  strand & 0x7FFFFF (TEXCOORD0 low 23 bits)
//        - bits 27..39: group_id (ud[3].y / s13, ORed across full 32-bit width as s13 << 27 / s13 >> 5)
//        - bits 40..63: depth24 (bits 8..31 of SV_Target0.y)
//
// Key eliminations vs translated DXIL (100% bit-exact):
//   - Drops dead SV_Barycentrics input and all 64-bit integer (int64) shifts: the console program's
//     chained v_lshlrev_b64 (<< 13, << 23, << 3, << 1 = 40 bits total) shifts all 32 bits of the
//     uninitialized upper register v1 completely out of the 64-bit result. Pure 32-bit shifts/ORs
//     produce identical (lo, hi) for every possible 32-bit tuple (depth24, v1, s13, strand, s10).
//   - Drops both BYTES_IN_HEAP branches: replacement shaders set HostShader::slot_views = EVERY_ENTRY,
//     so non-CBV raw SRVs (Table A + 0x2a0 and Table A + 0x1a0) are always heap slots with t253 shifts.
//   - Early-outs directly to discard when the 2x2 quad mask fails, skipping the second SRV load and IGN.
//
// Interface matches HostShader and VS 1df91ec81a678fd0 exactly:
//   - b0 space0: UserData (16 dwords; ud[2].x = Table A, ud[2].z = s10 flags, ud[3].y = s13 group_id)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   - ISG1: SV_Position (xyzw, noperspective, used xyz), TEXCOORD0 (x, uint, nointerpolation),
//           TEXCOORD6 (x, float, linear)
//   - OSG1: SV_Target0 (xy, uint)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

#include "view_heap_layout.hlsli"
static const uint NULL_VIEW_SLOT   = NULL_SLOT;
static const uint SHIFT_MASK_MAX = 2097151u;
static const uint RAW_OFFSET_MAX = 2147483584u;

struct PSInput
{
    noperspective float4 pos      : SV_Position;
    nointerpolation uint strand   : TEXCOORD0;
    linear float         coverage : TEXCOORD6;
};

uint load_raw_srv_u32_checked(uint table, uint table_byte_off, uint buf_byte_off)
{
    uint slot = table_lists.Load(((table + table_byte_off) >> 5u) << 2u);
    uint shift = raw_shifts.Load(min(slot, SHIFT_MASK_MAX) << 2u);
    uint shifted = buf_byte_off + shift;
    uint off = min(shifted < shift ? buf_byte_off : shifted, RAW_OFFSET_MAX);
    ByteAddressBuffer buf = ResourceDescriptorHeap[min(slot, NULL_VIEW_SLOT)];
    return buf.Load(off);
}

uint load_raw_srv_u32_lit(uint table, uint table_byte_off, uint lit_byte_off)
{
    uint slot = table_lists.Load(((table + table_byte_off) >> 5u) << 2u);
    uint shift = raw_shifts.Load(min(slot, SHIFT_MASK_MAX) << 2u);
    ByteAddressBuffer buf = ResourceDescriptorHeap[min(slot, NULL_VIEW_SLOT)];
    return buf.Load(shift + lit_byte_off);
}

float rdna_fract(float x)
{
    float f = frac(x);
    return (f >= 1.0f) ? asfloat(0x3f7fffffu) : f;
}

uint2 main(PSInput input) : SV_Target0
{
    uint table_a  = ud[2].x;
    uint flags    = ud[2].z;
    uint group_id = ud[3].y;

    uint px = uint(input.pos.x);
    uint py = uint(input.pos.y);
    uint quad_idx = ((py << 1u) & 2u) | (px & 1u);
    uint group_word = load_raw_srv_u32_checked(table_a, 0x2a0u, group_id * 336u + 140u);

    if (((group_word >> 24u) & (1u << quad_idx)) != 0u)
    {
        uint frame_seed = load_raw_srv_u32_lit(table_a, 0x1a0u, 0x5f0u);
        uint seed_idx = ((input.strand >> 23u) + frame_seed + 37u) & 63u;
        float seed_f = float(seed_idx);

        float y = mad(asfloat(0x40b2d2d8u), seed_f, input.pos.y);
        float x = mad(asfloat(0x40b2d2d8u), seed_f, input.pos.x);
        float t = mad(asfloat(0x3d897143u), x, asfloat(0x3bbf4590u) * y);
        float f1 = rdna_fract(t);
        float ign = rdna_fract(asfloat(0x4253ee82u) * f1);

        if (!(input.coverage < ign))
        {
            uint depth24 = uint(mad(asfloat(0x4b7fffffu), saturate(input.pos.z), 0.5f));
            uint lo = (group_id << 27u) | ((input.strand & 0x7fffffu) << 4u) | (flags << 1u);
            uint hi = (depth24 << 8u) | (group_id >> 5u) | (flags >> 31u);
            return uint2(lo, hi);
        }
    }

    discard;
    return uint2(0u, 0u);
}
