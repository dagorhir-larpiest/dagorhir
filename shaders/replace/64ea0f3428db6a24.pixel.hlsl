// 64ea0f3428db6a24, pixel: PS_PropFoliageDeferredTo_GBuffer_490a951c_Wrapped
// (paired with mesh shader adc5c689b0552cc2, foliage deferred G-buffer pass exporting 3 MRTs).
//
// Hand-decompiled bit-exact native SM 6.6 HLSL from the 692-instruction Wave64 Xbox Series X
// RDNA2 program (3,648 B code, FNV-1a 0x7d9c50068ad48719):
//   1. Resolves bindless texture IDs from raw SRV Table 0 + 0x0ac0 at root-constant offset
//      ud[3].z (1 coalesced Load3 instead of 3 scalar loads) and samples albedo/alpha via
//      SamplerDescriptorHeap[82].
//   2. Loads material alpha/fade params from CBV Table 2 + 0x0000 (1 coalesced Load4 at 0x98..0xa4,
//      eliminating 5 duplicate CONSTANTS_CBV branch diamonds). Evaluates grazing-angle alpha test:
//      - When grazing_pow != 0: computes geometric normal via QuadReadLaneAt(TEXCOORD11, 0/1/2),
//        double-normalizes cross(ddx_coarse, ddy_coarse), and tests min(max_thresh, base_thresh +
//        (1 - |N_geo . V|^grazing_pow)) > saturate(albedo.a).
//      - When grazing_pow == 0 && base_thresh != 0: simplifies v_mul_legacy_f32(0, log2) = 0 to
//        min(max_thresh, base_thresh) > saturate(albedo.a) with zero quad swizzles.
//      - Discards failing pixels and wave-uniformly early-outs (WaveActiveAllTrue) when all live
//        lanes in the wave are killed, skipping voxel occlusion, normal/spec sampling, and G-buffer math.
//   3. Evaluates optional 3D volumetric voxel-occupancy cutout grid (Table 0 + 0x0120/0x0320/0x08e0,
//      Table 1 + 0x0140 camera origin, Table 0 + 0x0ac0 occupancy bitmask): loads each 84-byte volume
//      with 5 vector loads (down from 20 scalar loads), skips disabled bitmask_off == 0xffffffff
//      volumes, drops 3 redundant WaveReadLaneFirst + IsHelperLane ops on wave-uniform cell sizes,
//      and runs the exact 3x3x3 radial falloff filter pow(saturate(-2/3 * (r - 1.5)), exp).
//   4. Samples normal map (SamplerDescriptorHeap[75]) and spec/roughness/tint-mask map
//      (SamplerDescriptorHeap[67]), unpacks tangent-space normal with SV_IsFrontFace flip and
//      optional bump scale, computes Kaplanyan/Toksvig normal-variance roughness AA via
//      QuadReadLaneAt(N, 0/1/2), applies 10th-power grazing roughness boost, Rec.709-luminance
//      foliage color tinting (COLOR1), and jitter-compensated screen motion vectors (TEXCOORD6).
//   5. Applies optional distance fade (SV_Position.w, Table 0 + 0x06e0[0x5e8]) and temporal
//      Interleaved Gradient Noise (IGN) dither discard (exact IEEE constants 0x40b2d2d8,
//      0x3d897143, 0x3bbf4590, 0x4253ee82; Table 0 + 0x0640, Table 1 + 0x0020).
//   6. Octahedral-encodes world normal N and exports MRT0 (albedo.rgb, smoothness),
//      MRT1 (oct_n.xy, 1 - spec.x, 1 - spec.x), MRT2 (motion.xy).
//
// Interface matches HostShader exactly:
//   - b0 space0: UserData (16 dwords; ud[2].x = Table 0, ud[2].y = Table 1,
//                ud[2].z = Table 2, ud[3].z = root constant 4:1 material byte offset)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   - ResourceDescriptorHeap + SamplerDescriptorHeap[82, 75, 67] (0 immediate samplers)
//   - ISG1: SV_Position, TEXCOORD0..4, TEXCOORD5, TEXCOORD6, TEXCOORD11, COLOR1, COLOR3, SV_IsFrontFace
//           (dead SV_Barycentrics dropped)
//   - OSG1: SV_Target0 (xyzw), SV_Target1 (xyzw), SV_Target2 (xy)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

#include "view_heap_layout.hlsli"
static const uint TITLE_VIEW_LIMIT = TITLE_LIMIT;
static const uint NULL_VIEW_SLOT   = NULL_SLOT;
static const uint SHIFT_MASK_MAX   = 2097151u;

struct PSInput
{
    noperspective float4 pos       : SV_Position;
    float4               uv0       : TEXCOORD0;
    float3               normal    : TEXCOORD1;
    float                color3    : COLOR3;
    float3               view_geo  : TEXCOORD11;
    float3               tangent   : TEXCOORD2;
    float3               bitangent : TEXCOORD3;
    float3               world_pos : TEXCOORD4;
    nointerpolation uint texcoord5 : TEXCOORD5;
    bool                 is_front  : SV_IsFrontFace;
    float4               color1    : COLOR1;
    float4               prev_pos  : TEXCOORD6;
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float2 rt2 : SV_Target2;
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

uint shifted(uint shift, uint off)
{
    uint s = off + shift;
    return (s < shift) ? off : s;
}

uint buf_u1(TableBuf b, uint off)
{
    return b.buf.Load(b.base + off);
}

uint3 buf_u3(TableBuf b, uint off)
{
    return b.buf.Load3(b.base + off);
}

uint4 buf_u4(TableBuf b, uint off)
{
    return b.buf.Load4(b.base + off);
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

uint buf_u1_dyn(TableBuf b, uint off)
{
    return b.buf.Load(shifted(b.base, off));
}

uint3 buf_u3_dyn(TableBuf b, uint off)
{
    return b.buf.Load3(shifted(b.base, off));
}

uint4 buf_u4_dyn(TableBuf b, uint off)
{
    return b.buf.Load4(shifted(b.base, off));
}

float3 buf_f3_dyn(TableBuf b, uint off)
{
    return b.buf.Load<float3>(shifted(b.base, off));
}

float4 buf_f4_dyn(TableBuf b, uint off)
{
    return b.buf.Load<float4>(shifted(b.base, off));
}

uint heap_tex_slot(uint raw_idx)
{
    return min(raw_idx & 0x07ffffffu, TITLE_VIEW_LIMIT);
}

PSOutput main(PSInput input)
{
    const uint table0  = ud[2].x;
    const uint table1  = ud[2].y;
    const uint table2  = ud[2].z;
    const uint mat_off = ud[3].z;
    const float2 uv    = input.uv0.xy;

    // 1. Resolve bindless byte buffer (T0+0xac0) and load 3 texture heap indices (0x002c..0x00f0).
    TableBuf buf_byte = load_raw_srv(table0, 0x0ac0u);
    uint3 tex_ids = buf_u3_dyn(buf_byte, mat_off);

    // Sample albedo/alpha texture (tex_ids.x, SamplerDescriptorHeap[82]) (0x00a4..0x00bc).
    Texture2D<float4> tex_albedo = ResourceDescriptorHeap[heap_tex_slot(tex_ids.x)];
    SamplerState s82 = SamplerDescriptorHeap[82u];
    float4 albedo = tex_albedo.Sample(s82, uv);

    // 2. Material CBV (T2+0x0000): coalesced load of 0x98..0xa4 (0x00d4..0x028c, 0x0bf8).
    TableBuf cb_mat = load_cbv(table2, 0x0000u);
    uint4 cfg98 = buf_u4(cb_mat, 0x0098u);
    uint  enable_dist_fade = cfg98.x;
    float base_thresh      = asfloat(cfg98.y);
    float grazing_pow      = asfloat(cfg98.z);
    float max_thresh       = asfloat(cfg98.w);

    // Grazing-angle alpha test (0x0130..0x03e4).
    if (grazing_pow != 0.0f || base_thresh != 0.0f)
    {
        float thresh;
        if (grazing_pow != 0.0f)
        {
            float3 p  = input.view_geo;
            float3 p0 = QuadReadLaneAt(p, 0u);
            float3 p1 = QuadReadLaneAt(p, 1u);
            float3 p2 = QuadReadLaneAt(p, 2u);
            float3 dx = p1 - p0;
            float3 dy = p2 - p0;

            float3 c = float3(
                mad(dx.y, dy.z, -(dx.z * dy.y)),
                mad(dx.z, dy.x, -(dx.x * dy.z)),
                mad(dx.x, dy.y, -(dx.y * dy.x)));
            c *= rsqrt(mad(c.z, c.z, mad(c.x, c.x, c.y * c.y)));
            c *= rsqrt(mad(c.z, c.z, mad(c.x, c.x, c.y * c.y)));

            float3 pn = p * rsqrt(mad(p.z, p.z, mad(p.x, p.x, p.y * p.y)));
            float neg_ndotv = mad(-pn.z, c.z, mad(-pn.x, c.x, -(pn.y * c.y)));
            thresh = min(max_thresh, base_thresh + (1.0f - exp2(grazing_pow * log2(abs(neg_ndotv)))));
        }
        else
        {
            // When grazing_pow == 0, RDNA2 v_mul_legacy_f32(0, log2) = 0 -> exp2(0) = 1 -> 1 - 1 = 0.
            thresh = min(max_thresh, base_thresh);
        }

        bool kill_alpha = (thresh > saturate(albedo.a));
        bool all_killed = WaveActiveAllTrue(kill_alpha);
        clip(kill_alpha ? -1.0f : 1.0f);
        if (all_killed)
        {
            return (PSOutput)0;
        }
    }

    // 3. Object group flags and optional 3D voxel-occupancy cutout grid (0x00cc..0x0114, 0x03e8..0x08c4).
    TableBuf buf_draw_inst = load_raw_srv(table1, 0x0060u);
    uint obj_idx = buf_u1(buf_draw_inst, 0x0014u);

    TableBuf buf_obj = load_raw_srv(table0, 0x0b20u);
    uint obj_word = buf_u1_dyn(buf_obj, obj_idx * 48u + 36u);
    uint group_off = (obj_word & 0xffffu) * 76u;

    TableBuf buf_voxel_group = load_raw_srv(table0, 0x0320u);
    uint group_flags = buf_u1_dyn(buf_voxel_group, group_off + 0x0048u);

    TableBuf buf_voxel_cfg = load_raw_srv(table0, 0x0120u);
    uint cfg_flags = buf_u1(buf_voxel_cfg, 0x0028u);

    float voxel_vis = 1.0f;
    if ((cfg_flags & 1u) != 0u && (group_flags & 16u) == 0u)
    {
        TableBuf cb_cam = load_cbv(table1, 0x0140u);
        float3 cam_origin = buf_f3(cb_cam, 0x00c0u);
        float3 p_world = input.world_pos - cam_origin;

        uint vol_count = buf_u1_dyn(buf_voxel_group, group_off);
        if (vol_count != 0u)
        {
            TableBuf buf_voxel_vols = load_raw_srv(table0, 0x08e0u);
            float max_dist = max(buf_f1(buf_voxel_cfg, 0x0020u), 0.0f);

            bool   found      = false;
            uint   hit_bm_off = 0u;
            uint3  hit_dims   = uint3(0u, 0u, 0u);
            float3 hit_grid_p = float3(0.0f, 0.0f, 0.0f);
            float  hit_dist   = 1.0f;

            [loop]
            for (uint vi = 0u; vi < vol_count; ++vi)
            {
                uint vol_idx = buf_u1_dyn(buf_voxel_group, group_off + 4u + (vi << 2u));
                uint vo = vol_idx * 84u;

                uint bm_off = buf_u1_dyn(buf_voxel_vols, vo);
                if (bm_off == 0xffffffffu)
                {
                    continue;
                }

                float4 r0   = buf_f4_dyn(buf_voxel_vols, vo + 0x0004u);
                float4 r1   = buf_f4_dyn(buf_voxel_vols, vo + 0x0014u);
                float4 r2   = buf_f4_dyn(buf_voxel_vols, vo + 0x0024u);
                uint4  r3   = buf_u4_dyn(buf_voxel_vols, vo + 0x0034u);
                float3 bmax = buf_f3_dyn(buf_voxel_vols, vo + 0x0044u);

                uint packed = r3.x;
                uint3 dims = uint3(
                    packed & 1023u,
                    (packed >> 10u) & 1023u,
                    (packed >> 20u) & 1023u);
                float3 dims_f    = (float3)dims;
                float3 bmin      = asfloat(r3.yzw);
                float3 cell_size = (bmax - bmin) * rcp(dims_f);

                float3 rel     = p_world - float3(r0.w, r1.w, r2.w);
                float3 local_p = mad(r2.xyz, rel.z, mad(r1.xyz, rel.y, r0.xyz * rel.x)) - bmin;
                float3 grid_p  = local_p * rcp(cell_size);

                bool inside = (0.0f <= grid_p.x) && (0.0f <= grid_p.y) && (0.0f <= grid_p.z)
                           && (grid_p.x < dims_f.x) && (grid_p.y < dims_f.y) && (grid_p.z < dims_f.z);

                float dist;
                if (inside)
                {
                    float3 d_edge = min(dims_f - grid_p, grid_p) * cell_size;
                    dist = -min(min(d_edge.x, d_edge.y), d_edge.z);
                }
                else
                {
                    float3 clamped = clamp(grid_p, 0.0f, dims_f);
                    float3 diff = (grid_p - clamped) * cell_size;
                    dist = sqrt(mad(diff.z, diff.z, mad(diff.y, diff.y, diff.x * diff.x)));
                }

                if (dist <= max_dist)
                {
                    found      = true;
                    hit_bm_off = bm_off;
                    hit_dims   = dims;
                    hit_grid_p = grid_p;
                    hit_dist   = dist;
                    break;
                }
            }

            if (found && hit_dist <= 0.0f)
            {
                float falloff_exp = buf_f1(buf_voxel_cfg, 0x000cu);
                int3 base_cell    = (int3)floor(hit_grid_p);
                float3 c_bias     = 0.5f - hit_grid_p;

                float weight_sum = 0.0f;
                float occ_sum    = 0.0f;

                [loop]
                for (int dx = -1; dx <= 1; ++dx)
                {
                    int cx = base_cell.x + dx;
                    bool in_x = ((uint)cx < hit_dims.x);
                    float fx = c_bias.x + (float)cx;
                    float d2x = fx * fx;

                    [loop]
                    for (int dy = -1; dy <= 1; ++dy)
                    {
                        int cy = base_cell.y + dy;
                        bool in_xy = in_x && ((uint)cy < hit_dims.y);
                        float fy = c_bias.y + (float)cy;
                        float d2xy = mad(fy, fy, d2x);

                        [loop]
                        for (int dz = -1; dz <= 1; ++dz)
                        {
                            int cz = base_cell.z + dz;
                            float fz = c_bias.z + (float)cz;
                            float d2 = mad(fz, fz, d2xy);

                            float w_lin = saturate(asfloat(0xbf2aaaabu) * (sqrt(d2) - 1.5f));
                            float w = exp2(falloff_exp * log2(w_lin));

                            if (in_xy && ((uint)cz < hit_dims.z))
                            {
                                uint lin = (((uint)cz * hit_dims.y + (uint)cy) * hit_dims.x) + (uint)cx;
                                uint byte_off = ((lin >> 3u) & 0x1ffffffcu) + hit_bm_off;
                                uint bits = buf_u1_dyn(buf_byte, byte_off);
                                if ((bits & (1u << (lin & 31u))) != 0u)
                                {
                                    occ_sum += w;
                                }
                            }

                            weight_sum += w;
                        }
                    }
                }

                voxel_vis = mad(-occ_sum, rcp(weight_sum), 1.0f);
            }
        }
    }

    // 4. Optional distance fade and temporal IGN dither discard (0x0bec..0x0cf0),
    //    hoisted before normal/spec texture fetches, TBN, QuadReadLaneAt(N), and G-buffer math.
    //    clip() demotes killed lanes to helpers (preserving quad derivatives for surviving lanes),
    //    and WaveActiveAllTrue() wave-uniformly early-outs fully culled waves with zero visual loss.
    float3 mat_params  = buf_f3(cb_mat, 0x0084u);
    TableBuf buf_frame = load_raw_srv(table0, 0x06e0u);

    int   uv_band      = (int)(10.0f * uv.y);
    float vis_fade     = voxel_vis * input.color3;
    float motion_fade3 = 1.0f;
    uint  frame_idx;
    if ((group_flags & 2u) == 0u && enable_dist_fade != 0u)
    {
        uint3 f5e8   = buf_u3(buf_frame, 0x05e8u);
        float fade   = saturate(asfloat(f5e8.y) * (input.pos.w - asfloat(f5e8.x)));
        motion_fade3 = (fade * fade) * fade;
        vis_fade    *= fade;
        uv_band      = (int)(motion_fade3 * (float)uv_band);
        frame_idx    = f5e8.z;
    }
    else
    {
        frame_idx = buf_u1(buf_frame, 0x05f0u);
    }

    float4 d260       = buf_f4(load_raw_srv(table0, 0x0640u), 0x0260u); // .x = 0x260, .w = 0x26c
    bool   inv_dither = (buf_u1(load_raw_srv(table1, 0x0020u), 0x0020u) != 0u);

    uint   seed_u = (frame_idx + (((uint)uv_band << 4u) | 9u)) & 63u;
    float2 p_ign  = mad(asfloat(0x40b2d2d8u), (float)seed_u, input.pos.xy);
    float  ign    = frac(asfloat(0x4253ee82u) * frac(mad(asfloat(0x3d897143u), p_ign.x, asfloat(0x3bbf4590u) * p_ign.y)));

    float thresh2 = saturate((mat_params.z * albedo.a) * d260.w)
                  * mad(inv_dither ? d260.x : -d260.x, 1.0f - vis_fade, inv_dither ? 0.0f : 1.0f);

    bool kill_dither       = (ign > thresh2);
    bool all_dither_killed = WaveActiveAllTrue(kill_dither);
    clip(kill_dither ? -1.0f : 1.0f);
    if (all_dither_killed)
    {
        return (PSOutput)0;
    }

    // 5. Sample normal (tex_ids.z, s75) and spec/roughness/tint-mask (tex_ids.y, s67) (0x08c8..0x0934).
    Texture2D<float4> tex_norm = ResourceDescriptorHeap[heap_tex_slot(tex_ids.z)];
    SamplerState s75 = SamplerDescriptorHeap[75u];
    float2 norm_rg = tex_norm.Sample(s75, uv).xy;

    Texture2D<float4> tex_spec = ResourceDescriptorHeap[heap_tex_slot(tex_ids.y)];
    SamplerState s67 = SamplerDescriptorHeap[67u];
    float4 spec_sample = tex_spec.Sample(s67, uv);

    float2 tint_params = buf_f2(cb_mat, 0x0020u);

    // Unpack tangent-space normal and transform via TBN with SV_IsFrontFace flip (0x08dc..0x0a18).
    float2 n_xy = mad(norm_rg, 2.0f, -1.0f);
    float  n_z  = sqrt(max(asfloat(0x38d1b717u), mad(-n_xy.x, n_xy.x, mad(-n_xy.y, n_xy.y, 1.0f))));
    if (mat_params.x != 1.0f)
    {
        n_xy *= mat_params.x;
    }

    float  face_sign = input.is_front ? 1.0f : -1.0f;
    float3 n_vtx     = face_sign * input.normal;
    float3 n_ws      = mad(n_xy.x, input.tangent, mad(n_xy.y, input.bitangent, n_vtx * n_z));
    float3 N         = n_ws * rsqrt(mad(n_ws.z, n_ws.z, mad(n_ws.x, n_ws.x, n_ws.y * n_ws.y)));

    // Normal-variance roughness anti-aliasing (0x0a20..0x0be0).
    float3 N0   = QuadReadLaneAt(N, 0u);
    float3 N1   = QuadReadLaneAt(N, 1u);
    float3 N2   = QuadReadLaneAt(N, 2u);
    float3 dNdx = N1 - N0;
    float3 dNdy = N2 - N0;
    float  dN2  = mad(dNdy.z, dNdy.z, mad(dNdy.x, dNdy.x, dNdy.y * dNdy.y))
                + mad(dNdx.z, dNdx.z, mad(dNdx.x, dNdx.x, dNdx.y * dNdx.y));

    float rough_aa_bias = buf_f1(buf_frame, 0x0620u);
    float rough_aa      = sqrt(min(asfloat(0x3e3851ecu), (asfloat(0x3e22f983u) * dN2) * (rough_aa_bias + 1.0f)));

    // Grazing / Fresnel 10th-power roughness modulation (0x09f4..0x0b94, 0x0be0, 0x0cfc).
    float3 V_raw     = input.world_pos;
    float3 V         = V_raw * rsqrt(mad(V_raw.z, V_raw.z, mad(V_raw.x, V_raw.x, V_raw.y * V_raw.y)));
    float  neg_ndotv = mad(-N.z, V.z, mad(-N.x, V.x, -(N.y * V.y)));
    float  f1        = saturate(1.0f - neg_ndotv);
    float  f2        = f1 * f1;
    float  f4        = f2 * f2;
    float  f8        = f4 * f4;
    float  f10       = f8 * f2;

    float rough_base     = spec_sample.y;
    float rough_delta    = mad(mat_params.y + 1.0f, rough_base, -rough_base);
    float rough_mod      = mad(f10, rough_delta, rough_base);
    float smoothness_out = 1.0f - saturate(rough_mod + rough_aa);

    // Foliage albedo luminance-scaled color tinting (0x0ad0..0x0bdc).
    float  luma        = mad(asfloat(0x3d93a92au), albedo.b, mad(asfloat(0x3e59999au), albedo.r, asfloat(0x3f372474u) * albedo.g));
    float  luma_scaled = tint_params.y * luma;
    float  tint_w      = tint_params.x * (spec_sample.w * input.color1.a);
    float3 albedo_out  = mad(mad(luma_scaled, input.color1.rgb, -albedo.rgb), tint_w, albedo.rgb);

    // Jitter-compensated screen-space motion vectors (0x09b4, 0x0acc..0x0bc8).
    float2 jitter_delta = buf_f2(load_raw_srv(table1, 0x00c0u), 0x0044u);
    float2 motion       = mad(jitter_delta, 0.5f, mad(input.prev_pos.xy, rcp(input.prev_pos.w), -input.pos.xy)) * motion_fade3;

    float out_rt1_z    = 1.0f - spec_sample.x;

    // 6. Octahedral normal encoding and 3-MRT G-buffer export (0x0cf4..0x0d94).
    float inv_l1 = rcp((abs(N.y) + abs(N.x)) + abs(N.z));
    float nx     = N.x * inv_l1;
    float ny     = N.y * inv_l1;
    float z_fold = saturate(N.z * (-inv_l1));
    float oct_x  = mad(mad(N.x, inv_l1, (0.0f <= nx) ? z_fold : -z_fold), 0.5f, 0.5f);
    float oct_y  = mad(mad(N.y, inv_l1, (0.0f <= ny) ? z_fold : -z_fold), 0.5f, 0.5f);

    PSOutput o;
    o.rt0 = float4(albedo_out, smoothness_out);
    o.rt1 = float4(oct_x, oct_y, out_rt1_z, out_rt1_z);
    o.rt2 = motion;
    return o;
}
