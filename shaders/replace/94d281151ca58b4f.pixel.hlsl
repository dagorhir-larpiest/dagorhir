// 94d281151ca58b4f, pixel: PS_DeferredPedTexturedNC_6a40bffd_Wrapped
// (paired with mesh shader ef5409053e14aa82; deferred ped multi-layer material GBuffer pass
//  exporting 6 MRTs: SV_Target0..3 float4, SV_Target4 float2, SV_Target5 float4).
//
// Bit-exact native SM 6.6 HLSL replacement lifted from the 4,596-instruction Wave32
// Xbox Series X RDNA2 program (20,712 B DXBC, 4,212 IR insts, 626 BBs, 18 loops):
//   - Collapsed ALL 9 double-nested RDNA2 bindless waterfall loops (ALL 18 loops in the
//     shader -> 0 loops, pure DAG!) into direct SM 6.6 NonUniformResourceIndex texture
//     and sampler fetches (`ResourceDescriptorHeap` + `SamplerDescriptorHeap`).
//   - Eliminated ALL wave-ballot/broadcast ops (19 WaveReadLaneFirst, 19 IsHelperLane,
//     9 WaveActiveBallot, 9 WaveGetLaneIndex, 9 WaveReadLaneAt, 18 FirstbitLo -> 0),
//     including the bb 9475 statically wave-uniform read, keeping only the 2 QuadOp +
//     9 QuadReadLaneAt float quad intrinsics in bb 11014/11031.
//   - Collapsed ALL 30 8-way [0..7] select chains over strided material/sampler tables
//     (240 scalar rawBufferLoads -> 10 vector/scalar indexed loads, eliminating 210 selects
//     and 230 address-wrap guards across bb 260 and bb 2180..3050).
//   - Collapsed all 7 CONSTANTS_CBV (0xC0000000) ULDC branch diamonds (2 CBVs: Table 1+224
//     and Table 2+0; 8 heap cbufferLoadLegacy -> 0) and all 83 BYTES_IN_HEAP / t253
//     raw_shifts branch diamonds (HostShader::slot_views = EVERY_ENTRY guarantees bit 31 = 0
//     for all 12 non-CBV raw SRVs; t253 loads cut 83 -> 12).
//   - Deduplicated t252 table loads (27 -> 23), raw SRV/CBV handles, immediate samplers
//     (s0..s2: 18 -> 3), and constant heap samplers (75/80/82: 9 -> 3); trimmed 5 over-wide
//     CBV loads; folded 38 unreachable wrap clamps on small constant raw-shift offsets;
//     coalesced 35 contiguous scalar load groups into Load2/Load3/Load4 (-68 scalar loads).
//   - Eliminated the dead constant QuadOp(0, 0)/QuadOp(0, 1) branch (bb 10965 -> bb 11024);
//     promoted 482 float-carrying i32 PHIs/selects/quad ops to native float and promoted
//     uint-only rawBufferLoads to native uint Load/Load2/3/4; tightly block-scoped all
//     locals and PHI declarations to minimize VGPR pressure (0 allocas).
//   - Verified 500/500 randomized 4-lane quad differential trials (2,000 pixels, 0 bit
//     mismatches across all 22 SV_Target0..5 outputs).
//
// Interface matches HostShader 100%:
//   - b0 space0: UserData (16 dwords; ud[2].xyz = Tables 0/1/2, ud[3].z = root const 4:1)
//   - t252 space1: view table slot lists (SLOT_TABLES)
//   - t253 space1: raw buffer view byte shifts (SLOT_SHIFTS)
//   - s0..s2 space0: immediate static samplers (non-comparison SamplerState)
//   - ResourceDescriptorHeap + SamplerDescriptorHeap (TITLE_LIMIT, HEAP_VIEW_SLOT,
//     NULL_SLOT, MAX_SHIFT_IDX=2097151)
//   - ISG1 (21 elements, v0..v14 exact) & OSG1 (6 MRTs: SV_Target0..5 exact)

cbuffer UserData : register(b0, space0)
{
    uint4 ud[4];
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer raw_shifts  : register(t253, space1);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);
SamplerState s2 : register(s2, space0);

#include "view_heap_layout.hlsli"
static const uint MAX_SHIFT_IDX  = 2097151u;

uint table_word(uint tableBase, uint byteOff)
{
    return table_lists.Load(((tableBase + byteOff) >> 5u) << 2u);
}

uint raw_shift(uint slotWord)
{
    return raw_shifts.Load(min(slotWord, MAX_SHIFT_IDX) << 2u);
}

struct PSInput
{
    noperspective float4 pos         : SV_Position;
    float4               tc0         : TEXCOORD0;
    float4               tc1         : TEXCOORD1;
    float4               tc2         : TEXCOORD2;
    float4               tc3         : TEXCOORD3;
    float3               tc4         : TEXCOORD4;
    float                tc7         : TEXCOORD7;
    float3               tc5         : TEXCOORD5;
    float                tc8         : TEXCOORD8;
    float3               tc6         : TEXCOORD6;
    float                tc14        : TEXCOORD14;
    float4               tc11        : TEXCOORD11;
    float3               tc12        : TEXCOORD12;
    float                tc15        : TEXCOORD15;
    float3               tc13        : TEXCOORD13;
    float                tc16        : TEXCOORD16;
    float4               tc17        : TEXCOORD17;
    float4               tc18        : TEXCOORD18;
    float3               tc19        : TEXCOORD19;
    nointerpolation uint col0        : COLOR0;
    bool                 isFrontFace : SV_IsFrontFace;
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float4 rt2 : SV_Target2;
    float4 rt3 : SV_Target3;
    float2 rt4 : SV_Target4;
    float4 rt5 : SV_Target5;
};

[earlydepthstencil]
PSOutput main(PSInput input)
{
    PSOutput out_s = (PSOutput)0;
    const uint u_t0 = ud[2].x;
    const uint u_t1 = ud[2].y;
    const uint u_t2 = ud[2].z;
    const uint u_rc = ud[3].z;
    SamplerState v_s0_50381 = s0;
    const uint v_tw_640_50335 = table_word(u_t0, 640u);
    ByteAddressBuffer v_raw_buf_50372 = ResourceDescriptorHeap[min(v_tw_640_50335, NULL_SLOT)];
    const uint v_shift_50356 = raw_shift(v_tw_640_50335);
    const uint v_tw_2848_50334 = table_word(u_t0, 2848u);
    ByteAddressBuffer v_raw_buf_50371 = ResourceDescriptorHeap[min(v_tw_2848_50334, NULL_SLOT)];
    const uint v_shift_50355 = raw_shift(v_tw_2848_50334);
    const uint v_tw_0_50333 = table_word(u_t2, 0u);
    const uint v_cbv_base_50368 = ((v_tw_0_50333 >> 31u) != 0u) ? (v_tw_0_50333 << 4u) : 0u;
    ByteAddressBuffer v_cbv_buf_50367 = ResourceDescriptorHeap[min(((v_tw_0_50333 >> 31u) != 0u) ? HEAP_VIEW_SLOT : v_tw_0_50333, NULL_SLOT)];
    const uint v_tw_224_50332 = table_word(u_t1, 224u);
    const uint v_cbv_base_50366 = ((v_tw_224_50332 >> 31u) != 0u) ? (v_tw_224_50332 << 4u) : 0u;
    ByteAddressBuffer v_cbv_buf_50365 = ResourceDescriptorHeap[min(((v_tw_224_50332 >> 31u) != 0u) ? HEAP_VIEW_SLOT : v_tw_224_50332, NULL_SLOT)];
    const uint v_tw_32_50331 = table_word(u_t1, 32u);
    ByteAddressBuffer v_raw_buf_50370 = ResourceDescriptorHeap[min(v_tw_32_50331, NULL_SLOT)];
    const uint v_shift_50354 = raw_shift(v_tw_32_50331);
    const uint v_tw_2752_50330 = table_word(u_t0, 2752u);
    ByteAddressBuffer v_raw_buf_50369 = ResourceDescriptorHeap[min(v_tw_2752_50330, NULL_SLOT)];
    const uint v_shift_50353 = raw_shift(v_tw_2752_50330);
    const uint v_31 = u_rc + 8u;
    const uint v_32 = v_31 + v_shift_50353;
    const bool v_33 = (v_32 < v_shift_50353);
    const uint v_34 = v_33 ? v_31 : v_32;
    const uint v_35 = min(v_34, 0x7fffffc0u);
    const uint v_38 = v_raw_buf_50369.Load(v_35);
    const uint v_39 = v_38;
    const uint v_62 = 20u + v_shift_50354;
    const uint2 v_68 = v_raw_buf_50370.Load2(v_62);
    const uint v_69 = v_68.x;
    const uint v_75 = v_68.y;
    const uint v_100 = v_cbv_base_50366 + 16u;
    const uint v_trim_off_50460 = v_100 + 12u;
    const uint v_trim_cl_50461 = min(v_trim_off_50460, 0x7fffffc0u);
    const uint v_102 = v_cbv_buf_50365.Load(v_trim_cl_50461);
    const uint v_103 = v_102;
    const uint v_134 = v_cbv_base_50368 + 64u;
    const uint v_trim_off_50462 = v_134 + 12u;
    const uint v_trim_cl_50463 = min(v_trim_off_50462, 0x7fffffc0u);
    const float v_136 = v_cbv_buf_50367.Load<float>(v_trim_cl_50463);
    const float v_137 = v_136;
    const uint v_138 = v_cbv_base_50368 + 80u;
    const uint v_139 = min(v_138, 0x7fffffc0u);
    const float v_140 = v_cbv_buf_50367.Load<float>(v_139);
    const float v_141 = v_140;
    const uint v_177 = v_69 * 48u;
    const uint v_178 = v_177 + 28u;
    const uint v_179 = v_178 + v_shift_50355;
    const bool v_180 = (v_179 < v_shift_50355);
    const uint v_181 = v_180 ? v_178 : v_179;
    const uint v_182 = min(v_181, 0x7fffffc0u);
    const uint v_185 = v_raw_buf_50371.Load(v_182);
    const uint v_186 = v_185;
    const uint v_208 = v_103 + 3600u;
    const uint v_209 = v_208 + v_shift_50356;
    const bool v_210 = (v_209 < v_shift_50356);
    const uint v_211 = v_210 ? v_208 : v_209;
    const uint v_212 = min(v_211, 0x7fffffc0u);
    const uint v_216 = v_raw_buf_50372.Load(v_212);
    const uint v_217 = v_216;
    const uint v_218 = (v_177 | 4u);
    const uint v_219 = v_218 + v_shift_50355;
    const bool v_220 = (v_219 < v_shift_50355);
    const uint v_221 = v_220 ? v_218 : v_219;
    const uint v_222 = min(v_221, 0x7fffffc0u);
    const uint v_223 = v_raw_buf_50371.Load(v_222);
    const uint v_224 = v_223;
    const uint v_227 = v_75 + 1u;
    const uint v_228 = (v_227 & 31u);
    const uint v_229 = (1u << v_228);
    const uint v_230 = (v_229 & v_217);
    const bool v_231 = (v_230 != 0u);
    const uint v_232 = input.col0;
    const float v_233 = input.tc0.w;
    const float v_234 = input.tc0.z;
    const float v_235 = input.tc0.y;
    const float v_236 = input.tc0.x;
    const float v_237 = input.tc11.w;
    const float v_238 = input.tc11.z;
    const float v_239 = input.tc11.y;
    const float v_240 = input.tc11.x;
    const float v_241 = input.tc17.w;
    const float v_242 = input.tc17.z;
    const float v_243 = input.tc17.y;
    const float v_244 = input.tc17.x;
    uint v_2061 = 0u;
    uint v_2062 = 0u;
    float v_2063 = 0.0f;
    float v_2064 = 0.0f;
    float v_2065 = 0.0f;
    float v_2066 = 0.0f;
    float v_2067 = 0.0f;
    float v_2068 = 0.0f;
    float v_2069 = 0.0f;
    float v_2070 = 0.0f;
    float v_2071 = 0.0f;
    float v_2072 = 0.0f;
    if (v_231)
    {
        const uint v_262 = v_103 + v_shift_50356;
        const bool v_263 = (v_262 < v_shift_50356);
        const uint v_264 = v_263 ? v_103 : v_262;
        const uint v_265 = min(v_264, 0x7fffffc0u);
        const uint v_266 = v_raw_buf_50372.Load(v_265);
        const uint v_267 = v_266;
        const uint v_269 = (v_267 << 5u);
        const uint v_270 = (v_269 >> 5u);
        const uint v_htex_cl_50387 = min(v_270, TITLE_LIMIT);
        Texture2D<float4> v_htex_h_50388 = ResourceDescriptorHeap[v_htex_cl_50387];
        const float4 v_275 = v_htex_h_50388.SampleBias(v_s0_50381, float2(v_236, v_235), -1.0f);
        const float v_276 = v_275.x;
        const float v_445 = 63.0f * v_276;
        const uint v_446 = (uint)v_445;
        const bool v_447 = (7u < v_446);
        const uint v_448 = v_447 ? 7u : v_446;
        const uint v_449 = (v_448 << 4u);
        const uint v_450 = v_103 + v_449;
        const uint v_451 = 528u + v_450;
        const uint v_452 = v_451 + v_shift_50356;
        const bool v_453 = (v_452 < v_shift_50356);
        const uint v_454 = v_453 ? v_451 : v_452;
        const uint v_455 = min(v_454, 0x7fffffc0u);
        const float3 v_456 = v_raw_buf_50372.Load<float3>(v_455);
        const float v_457 = v_456.y;
        const float v_458 = v_456.z;
        const float v_459 = v_456.x;
        const uint v_460 = 656u + v_450;
        const uint v_461 = v_460 + v_shift_50356;
        const bool v_462 = (v_461 < v_shift_50356);
        const uint v_463 = v_462 ? v_460 : v_461;
        const uint v_464 = min(v_463, 0x7fffffc0u);
        const float3 v_465 = v_raw_buf_50372.Load<float3>(v_464);
        const float v_466 = v_465.y;
        const float v_467 = v_465.z;
        const float v_468 = v_465.x;
        const float v_469 = mad(v_459, v_234, v_458);
        const float v_470 = mad(v_468, v_234, v_467);
        const float v_471 = mad(v_457, v_233, v_469);
        const float v_479 = mad(v_466, v_233, v_470);
        const uint v_idx16_50094 = (v_448 << 4u);
        const uint v_c8_b1_50095 = v_103 + v_idx16_50094;
        const uint v_c8_b2_50096 = v_c8_b1_50095 + 792u;
        const uint v_c8_sum_50097 = v_c8_b2_50096 + v_shift_50356;
        const bool v_c8_ov_50098 = (v_c8_sum_50097 < v_shift_50356);
        const uint v_c8_wr_50099 = v_c8_ov_50098 ? v_c8_b2_50096 : v_c8_sum_50097;
        const uint v_c8_cl_50100 = min(v_c8_wr_50099, 0x7fffffc0u);
        const float v_c8_ld_50101 = v_raw_buf_50372.Load<float>(v_c8_cl_50100);
        const float v_c8_ev_50102 = v_c8_ld_50101;
        const uint v_c8_b2_50103 = v_c8_b1_50095 + 784u;
        const uint v_c8_sum_50104 = v_c8_b2_50103 + v_shift_50356;
        const bool v_c8_ov_50105 = (v_c8_sum_50104 < v_shift_50356);
        const uint v_c8_wr_50106 = v_c8_ov_50105 ? v_c8_b2_50103 : v_c8_sum_50104;
        const uint v_c8_cl_50107 = min(v_c8_wr_50106, 0x7fffffc0u);
        const float v_c8_ld_50108 = v_raw_buf_50372.Load<float>(v_c8_cl_50107);
        const float v_c8_ev_50109 = v_c8_ld_50108;
        const uint v_c8_b2_50110 = v_c8_b1_50095 + 788u;
        const uint v_c8_sum_50111 = v_c8_b2_50110 + v_shift_50356;
        const bool v_c8_ov_50112 = (v_c8_sum_50111 < v_shift_50356);
        const uint v_c8_wr_50113 = v_c8_ov_50112 ? v_c8_b2_50110 : v_c8_sum_50111;
        const uint v_c8_cl_50114 = min(v_c8_wr_50113, 0x7fffffc0u);
        const float v_c8_ld_50115 = v_raw_buf_50372.Load<float>(v_c8_cl_50114);
        const float v_c8_ev_50116 = v_c8_ld_50115;
        const uint v_c8_b2_50117 = v_c8_b1_50095 + 912u;
        const uint v_c8_sum_50118 = v_c8_b2_50117 + v_shift_50356;
        const bool v_c8_ov_50119 = (v_c8_sum_50118 < v_shift_50356);
        const uint v_c8_wr_50120 = v_c8_ov_50119 ? v_c8_b2_50117 : v_c8_sum_50118;
        const uint v_c8_cl_50121 = min(v_c8_wr_50120, 0x7fffffc0u);
        const float3 v_c8_ld_50122 = v_raw_buf_50372.Load<float3>(v_c8_cl_50121);
        const float v_c8_ev_50123 = v_c8_ld_50122.x;
        const float v_837 = mad(v_c8_ev_50109, v_234, v_c8_ev_50102);
        const float v_c8_ev_50130 = v_c8_ld_50122.z;
        const float v_c8_ev_50137 = v_c8_ld_50122.y;
        const uint v_c8_b2_50138 = v_c8_b1_50095 + 1048u;
        const uint v_c8_sum_50139 = v_c8_b2_50138 + v_shift_50356;
        const bool v_c8_ov_50140 = (v_c8_sum_50139 < v_shift_50356);
        const uint v_c8_wr_50141 = v_c8_ov_50140 ? v_c8_b2_50138 : v_c8_sum_50139;
        const uint v_c8_cl_50142 = min(v_c8_wr_50141, 0x7fffffc0u);
        const float v_c8_ld_50143 = v_raw_buf_50372.Load<float>(v_c8_cl_50142);
        const float v_c8_ev_50144 = v_c8_ld_50143;
        const float v_1074 = mad(v_c8_ev_50123, v_234, v_c8_ev_50130);
        const float v_1111 = mad(v_c8_ev_50137, v_233, v_1074);
        const uint v_c8_b2_50145 = v_c8_b1_50095 + 1040u;
        const uint v_c8_sum_50146 = v_c8_b2_50145 + v_shift_50356;
        const bool v_c8_ov_50147 = (v_c8_sum_50146 < v_shift_50356);
        const uint v_c8_wr_50148 = v_c8_ov_50147 ? v_c8_b2_50145 : v_c8_sum_50146;
        const uint v_c8_cl_50149 = min(v_c8_wr_50148, 0x7fffffc0u);
        const float v_c8_ld_50150 = v_raw_buf_50372.Load<float>(v_c8_cl_50149);
        const float v_c8_ev_50151 = v_c8_ld_50150;
        const uint v_c8_b2_50152 = v_c8_b1_50095 + 1044u;
        const uint v_c8_sum_50153 = v_c8_b2_50152 + v_shift_50356;
        const bool v_c8_ov_50154 = (v_c8_sum_50153 < v_shift_50356);
        const uint v_c8_wr_50155 = v_c8_ov_50154 ? v_c8_b2_50152 : v_c8_sum_50153;
        const uint v_c8_cl_50156 = min(v_c8_wr_50155, 0x7fffffc0u);
        const float v_c8_ld_50157 = v_raw_buf_50372.Load<float>(v_c8_cl_50156);
        const float v_c8_ev_50158 = v_c8_ld_50157;
        const uint v_c8_b2_50159 = v_c8_b1_50095 + 1168u;
        const uint v_c8_sum_50160 = v_c8_b2_50159 + v_shift_50356;
        const bool v_c8_ov_50161 = (v_c8_sum_50160 < v_shift_50356);
        const uint v_c8_wr_50162 = v_c8_ov_50161 ? v_c8_b2_50159 : v_c8_sum_50160;
        const uint v_c8_cl_50163 = min(v_c8_wr_50162, 0x7fffffc0u);
        const float3 v_c8_ld_50164 = v_raw_buf_50372.Load<float3>(v_c8_cl_50163);
        const float v_c8_ev_50165 = v_c8_ld_50164.x;
        const float v_c8_ev_50172 = v_c8_ld_50164.z;
        const float v_1273 = mad(v_c8_ev_50151, v_234, v_c8_ev_50144);
        const float v_1278 = mad(v_c8_ev_50165, v_234, v_c8_ev_50172);
        const float v_1301 = mad(v_c8_ev_50158, v_233, v_1273);
        const float v_1337 = mad(v_c8_ev_50116, v_233, v_837);
        const float v_c8_ev_50179 = v_c8_ld_50164.y;
        const uint v_c8_b2_50180 = v_c8_b1_50095 + 1304u;
        const uint v_c8_sum_50181 = v_c8_b2_50180 + v_shift_50356;
        const bool v_c8_ov_50182 = (v_c8_sum_50181 < v_shift_50356);
        const uint v_c8_wr_50183 = v_c8_ov_50182 ? v_c8_b2_50180 : v_c8_sum_50181;
        const uint v_c8_cl_50184 = min(v_c8_wr_50183, 0x7fffffc0u);
        const float v_c8_ld_50185 = v_raw_buf_50372.Load<float>(v_c8_cl_50184);
        const float v_c8_ev_50186 = v_c8_ld_50185;
        const uint v_c8_b2_50187 = v_c8_b1_50095 + 1296u;
        const uint v_c8_sum_50188 = v_c8_b2_50187 + v_shift_50356;
        const bool v_c8_ov_50189 = (v_c8_sum_50188 < v_shift_50356);
        const uint v_c8_wr_50190 = v_c8_ov_50189 ? v_c8_b2_50187 : v_c8_sum_50188;
        const uint v_c8_cl_50191 = min(v_c8_wr_50190, 0x7fffffc0u);
        const float v_c8_ld_50192 = v_raw_buf_50372.Load<float>(v_c8_cl_50191);
        const float v_c8_ev_50193 = v_c8_ld_50192;
        const uint v_c8_b2_50194 = v_c8_b1_50095 + 1300u;
        const uint v_c8_sum_50195 = v_c8_b2_50194 + v_shift_50356;
        const bool v_c8_ov_50196 = (v_c8_sum_50195 < v_shift_50356);
        const uint v_c8_wr_50197 = v_c8_ov_50196 ? v_c8_b2_50194 : v_c8_sum_50195;
        const uint v_c8_cl_50198 = min(v_c8_wr_50197, 0x7fffffc0u);
        const float v_c8_ld_50199 = v_raw_buf_50372.Load<float>(v_c8_cl_50198);
        const float v_c8_ev_50200 = v_c8_ld_50199;
        const uint v_c8_b2_50201 = v_c8_b1_50095 + 1424u;
        const uint v_c8_sum_50202 = v_c8_b2_50201 + v_shift_50356;
        const bool v_c8_ov_50203 = (v_c8_sum_50202 < v_shift_50356);
        const uint v_c8_wr_50204 = v_c8_ov_50203 ? v_c8_b2_50201 : v_c8_sum_50202;
        const uint v_c8_cl_50205 = min(v_c8_wr_50204, 0x7fffffc0u);
        const float3 v_c8_ld_50206 = v_raw_buf_50372.Load<float3>(v_c8_cl_50205);
        const float v_c8_ev_50207 = v_c8_ld_50206.x;
        const float v_c8_ev_50214 = v_c8_ld_50206.z;
        const float v_1709 = mad(v_c8_ev_50193, v_234, v_c8_ev_50186);
        const float v_1714 = mad(v_c8_ev_50207, v_234, v_c8_ev_50214);
        const float v_1739 = mad(v_c8_ev_50200, v_233, v_1709);
        const float v_c8_ev_50221 = v_c8_ld_50206.y;
        const uint v_c8_b2_50222 = v_c8_b1_50095 + 1560u;
        const uint v_c8_sum_50223 = v_c8_b2_50222 + v_shift_50356;
        const bool v_c8_ov_50224 = (v_c8_sum_50223 < v_shift_50356);
        const uint v_c8_wr_50225 = v_c8_ov_50224 ? v_c8_b2_50222 : v_c8_sum_50223;
        const uint v_c8_cl_50226 = min(v_c8_wr_50225, 0x7fffffc0u);
        const float v_c8_ld_50227 = v_raw_buf_50372.Load<float>(v_c8_cl_50226);
        const float v_c8_ev_50228 = v_c8_ld_50227;
        const float v_1927 = mad(v_c8_ev_50221, v_233, v_1714);
        const uint v_c8_b2_50229 = v_c8_b1_50095 + 1552u;
        const uint v_c8_sum_50230 = v_c8_b2_50229 + v_shift_50356;
        const bool v_c8_ov_50231 = (v_c8_sum_50230 < v_shift_50356);
        const uint v_c8_wr_50232 = v_c8_ov_50231 ? v_c8_b2_50229 : v_c8_sum_50230;
        const uint v_c8_cl_50233 = min(v_c8_wr_50232, 0x7fffffc0u);
        const float v_c8_ld_50234 = v_raw_buf_50372.Load<float>(v_c8_cl_50233);
        const float v_c8_ev_50235 = v_c8_ld_50234;
        const float v_2023 = mad(v_c8_ev_50179, v_233, v_1278);
        const uint v_c8_b2_50236 = v_c8_b1_50095 + 1556u;
        const uint v_c8_sum_50237 = v_c8_b2_50236 + v_shift_50356;
        const bool v_c8_ov_50238 = (v_c8_sum_50237 < v_shift_50356);
        const uint v_c8_wr_50239 = v_c8_ov_50238 ? v_c8_b2_50236 : v_c8_sum_50237;
        const uint v_c8_cl_50240 = min(v_c8_wr_50239, 0x7fffffc0u);
        const float v_c8_ld_50241 = v_raw_buf_50372.Load<float>(v_c8_cl_50240);
        const float v_c8_ev_50242 = v_c8_ld_50241;
        const float v_2034 = mad(v_c8_ev_50235, v_234, v_c8_ev_50228);
        const float v_2042 = mad(v_c8_ev_50242, v_233, v_2034);
        const uint v_c8_b2_50243 = v_c8_b1_50095 + 1680u;
        const uint v_c8_sum_50244 = v_c8_b2_50243 + v_shift_50356;
        const bool v_c8_ov_50245 = (v_c8_sum_50244 < v_shift_50356);
        const uint v_c8_wr_50246 = v_c8_ov_50245 ? v_c8_b2_50243 : v_c8_sum_50244;
        const uint v_c8_cl_50247 = min(v_c8_wr_50246, 0x7fffffc0u);
        const float3 v_c8_ld_50248 = v_raw_buf_50372.Load<float3>(v_c8_cl_50247);
        const float v_c8_ev_50249 = v_c8_ld_50248.x;
        const float v_c8_ev_50256 = v_c8_ld_50248.z;
        const float v_c8_ev_50263 = v_c8_ld_50248.y;
        const float v_2053 = mad(v_c8_ev_50249, v_234, v_c8_ev_50256);
        const float v_2055 = mad(v_c8_ev_50263, v_233, v_2053);
        v_2061 = v_448;
        v_2062 = v_449;
        v_2063 = v_1337;
        v_2064 = v_1111;
        v_2065 = v_1301;
        v_2066 = v_471;
        v_2067 = v_479;
        v_2068 = v_2023;
        v_2069 = v_1739;
        v_2070 = v_1927;
        v_2071 = v_2042;
        v_2072 = v_2055;
    }
    else
    {
        const uint v_247 = (v_232 << 4u);
        v_2061 = v_232;
        v_2062 = v_247;
        v_2063 = v_240;
        v_2064 = v_239;
        v_2065 = v_238;
        v_2066 = v_234;
        v_2067 = v_233;
        v_2068 = v_237;
        v_2069 = v_244;
        v_2070 = v_243;
        v_2071 = v_242;
        v_2072 = v_241;
    }
    SamplerState v_hs82_50384 = SamplerDescriptorHeap[82u];
    SamplerState v_s1_50382 = s1;
    const uint v_2083 = v_103 + 4u;
    const uint v_2084 = v_2083 + v_shift_50356;
    const bool v_2085 = (v_2084 < v_shift_50356);
    const uint v_2086 = v_2085 ? v_2083 : v_2084;
    const uint v_2087 = min(v_2086, 0x7fffffc0u);
    const uint3 v_2088 = v_raw_buf_50372.Load3(v_2087);
    const uint v_2089 = v_2088.x;
    const uint v_2096 = v_2088.y;
    const uint v_2103 = v_2088.z;
    const uint v_2148 = v_cbv_base_50368 + 48u;
    const uint v_trim_off_50464 = v_2148 + 12u;
    const uint v_trim_cl_50465 = min(v_trim_off_50464, 0x7fffffc0u);
    const float v_2150 = v_cbv_buf_50367.Load<float>(v_trim_cl_50465);
    const float v_2151 = v_2150;
    const uint v_2168 = v_cbv_base_50368 + 112u;
    const uint v_2169 = min(v_2168, 0x7fffffc0u);
    const float2 v_2170 = v_cbv_buf_50367.Load<float2>(v_2169);
    const float v_2171 = v_2170.y;
    const float v_2172 = v_2170.x;
    const uint v_2204 = v_103 + v_2062;
    const uint v_2205 = 1936u + v_2204;
    const uint v_2206 = v_2205 + v_shift_50356;
    const bool v_2207 = (v_2206 < v_shift_50356);
    const uint v_2208 = v_2207 ? v_2205 : v_2206;
    const uint v_2209 = min(v_2208, 0x7fffffc0u);
    const uint v_2210 = v_raw_buf_50372.Load(v_2209);
    const uint v_2211 = v_2210;
    const bool v_2220 = (v_2172 == 0.0f);
    const bool v_2222 = (v_2171 == 0.0f);
    const bool v_2223 = (v_2222 || v_2220);
    const uint v_2228 = (v_2096 << 5u);
    const uint v_2229 = (v_2228 >> 5u);
    const uint v_htex_cl_50389 = min(v_2229, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50390 = ResourceDescriptorHeap[v_htex_cl_50389];
    const float4 v_2234 = v_htex_h_50390.Sample(v_hs82_50384, float2(v_236, v_235));
    const float v_2235 = v_2234.y;
    const float v_2236 = v_2234.z;
    const float v_2237 = v_2234.x;
    const bool v_k_ok_50264 = (v_2061 < 8u);
    const uint v_k_cl_50265 = v_k_ok_50264 ? v_2061 : 0u;
    const uint v_idx16_50266 = (v_k_cl_50265 << 4u);
    const uint v_c8_b1_50267 = v_103 + v_idx16_50266;
    const uint v_c8_b2_50268 = v_c8_b1_50267 + 3660u;
    const uint v_c8_sum_50269 = v_c8_b2_50268 + v_shift_50356;
    const bool v_c8_ov_50270 = (v_c8_sum_50269 < v_shift_50356);
    const uint v_c8_wr_50271 = v_c8_ov_50270 ? v_c8_b2_50268 : v_c8_sum_50269;
    const uint v_c8_cl_50272 = min(v_c8_wr_50271, 0x7fffffc0u);
    const float v_c8_ld_50273 = v_raw_buf_50372.Load<float>(v_c8_cl_50272);
    const float v_c8_ev_50274 = v_c8_ld_50273;
    const float v_2250 = v_2223 ? 2.0f : v_2171;
    const float v_2251 = v_2223 ? 2.0f : v_2172;
    const uint v_2254 = (v_2211 << 5u);
    const uint v_2255 = (v_2254 >> 5u);
    const uint v_htex_cl_50391 = min(v_2255, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50392 = ResourceDescriptorHeap[NonUniformResourceIndex(v_htex_cl_50391)];
    const float4 v_2260 = v_htex_h_50392.Sample(v_s1_50382, float2(v_2066, v_2067));
    const float v_2261 = v_2260.z;
    const float v_2262 = v_2260.x;
    const uint v_2274 = 16u + v_2204;
    const uint v_2275 = v_2274 + v_shift_50356;
    const bool v_2276 = (v_2275 < v_shift_50356);
    const uint v_2277 = v_2276 ? v_2274 : v_2275;
    const uint v_2278 = min(v_2277, 0x7fffffc0u);
    const uint v_2279 = v_raw_buf_50372.Load(v_2278);
    const uint v_2280 = v_2279;
    const uint v_2282 = (131072u & v_2280);
    const bool v_2283 = (0u == v_2282);
    float v_2313 = 0.0f;
    if (v_2283)
    {
        const uint v_2297 = (4u | v_2062);
        const uint v_2298 = v_103 + v_2297;
        const uint v_2299 = 3648u + v_2298;
        const uint v_2300 = v_2299 + v_shift_50356;
        const bool v_2301 = (v_2300 < v_shift_50356);
        const uint v_2302 = v_2301 ? v_2299 : v_2300;
        const uint v_2303 = min(v_2302, 0x7fffffc0u);
        const uint v_2304 = v_raw_buf_50372.Load(v_2303);
        const uint v_2305 = v_2304;
        const uint v_2307 = (v_2305 >> 24u);
        const uint v_2308 = (v_2307 & 255u);
        const float v_2309 = (float)v_2308;
        const float v_2310 = asfloat(0x3b808081u) * v_2309;
        v_2313 = v_2310;
    }
    else
    {
        v_2313 = v_2261;
    }
    const uint v_2314 = (65536u & v_2280);
    const bool v_2315 = (0u == v_2314);
    float v_2339 = 0.0f;
    if (v_2315)
    {
        const uint v_2328 = (8u | v_2062);
        const uint v_2329 = v_103 + v_2328;
        const uint v_2330 = 16u + v_2329;
        const uint v_2331 = v_2330 + v_shift_50356;
        const bool v_2332 = (v_2331 < v_shift_50356);
        const uint v_2333 = v_2332 ? v_2330 : v_2331;
        const uint v_2334 = min(v_2333, 0x7fffffc0u);
        const float v_2335 = v_raw_buf_50372.Load<float>(v_2334);
        const float v_2336 = v_2335;
        v_2339 = v_2336;
    }
    else
    {
        v_2339 = v_2261;
    }
    const uint v_tw_1600_50336 = table_word(u_t0, 1600u);
    ByteAddressBuffer v_raw_buf_50373 = ResourceDescriptorHeap[min(v_tw_1600_50336, NULL_SLOT)];
    const uint v_shift_50357 = raw_shift(v_tw_1600_50336);
    const uint v_2350 = 144u + v_2204;
    const uint v_2351 = v_2350 + v_shift_50356;
    const bool v_2352 = (v_2351 < v_shift_50356);
    const uint v_2353 = v_2352 ? v_2350 : v_2351;
    const uint v_2354 = min(v_2353, 0x7fffffc0u);
    const float v_2355 = v_raw_buf_50372.Load<float>(v_2354);
    const float v_2356 = v_2355;
    const uint v_2378 = 308u + v_shift_50357;
    const float v_2385 = v_raw_buf_50373.Load<float>(v_2378);
    const float v_2386 = v_2385;
    const uint v_2388 = (v_39 << 5u);
    const uint v_2389 = (v_2388 >> 5u);
    const uint v_htex_cl_50393 = min(v_2389, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50394 = ResourceDescriptorHeap[v_htex_cl_50393];
    const float4 v_2394 = v_htex_h_50394.Sample(v_s1_50382, float2(v_2066, v_2067));
    const float v_2395 = v_2394.w;
    const float v_2396 = v_2356 * v_2262;
    const float v_2398 = 1.0f - v_141;
    const float v_2399 = v_2398 - v_2395;
    const float4 v_2403 = v_htex_h_50392.Sample(v_hs82_50384, float2(v_2066, v_2067));
    const float v_2404 = v_2403.y;
    const uint v_2406 = 2064u + v_2204;
    const uint v_2407 = (v_217 & 1u);
    const bool v_2408 = (v_2407 == 0u);
    float v_3196 = 0.0f;
    float v_3197 = 0.0f;
    float v_3198 = 0.0f;
    float v_3199 = 0.0f;
    float v_3200 = 0.0f;
    float v_3201 = 0.0f;
    if (v_2408)
    {
        const uint v_2578 = v_2406 + v_shift_50356;
        const bool v_2579 = (v_2578 < v_shift_50356);
        const uint v_2580 = v_2579 ? v_2406 : v_2578;
        const uint v_2581 = min(v_2580, 0x7fffffc0u);
        const uint v_2582 = v_raw_buf_50372.Load(v_2581);
        const uint v_2583 = v_2582;
        const bool v_k_ok_50286 = (v_2061 < 8u);
        const uint v_k_cl_50287 = v_k_ok_50286 ? v_2061 : 0u;
        const uint v_idx16_50288 = (v_k_cl_50287 << 4u);
        const uint v_c8_b1_50289 = v_103 + v_idx16_50288;
        const uint v_c8_b2_50290 = v_c8_b1_50289 + 2192u;
        const uint v_c8_sum_50291 = v_c8_b2_50290 + v_shift_50356;
        const bool v_c8_ov_50292 = (v_c8_sum_50291 < v_shift_50356);
        const uint v_c8_wr_50293 = v_c8_ov_50292 ? v_c8_b2_50290 : v_c8_sum_50291;
        const uint v_c8_cl_50294 = min(v_c8_wr_50293, 0x7fffffc0u);
        const uint v_c8_ld_50295 = v_raw_buf_50372.Load(v_c8_cl_50294);
        const uint v_c8_ev_50296 = v_c8_ld_50295;
        const uint v_2655 = (v_c8_ev_50296 << 4u);
        const uint v_2657 = (v_2583 << 5u);
        const uint v_wf_tshr_50014 = (v_2657 >> 5u);
        const uint v_wf_tidx_50015 = min(v_wf_tshr_50014, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50396 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50015)];
        const uint v_wf_sshr_50018 = (v_2655 >> 4u);
        const uint v_wf_sidx_50019 = min(v_wf_sshr_50018, 2047u);
        SamplerState v_wf_smp_h_50444 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50019)];
        const float4 v_wf_smp_50022 = v_wf_tex_50396.Sample(v_wf_smp_h_50444, float2(v_2063, v_2064));
        const float v_wf_ch_50023 = v_wf_smp_50022.x;
        const uint v_2720 = (4u | v_2062);
        const uint v_2721 = v_103 + v_2720;
        const uint v_2722 = 2064u + v_2721;
        const uint v_2723 = v_2722 + v_shift_50356;
        const bool v_2724 = (v_2723 < v_shift_50356);
        const uint v_2725 = v_2724 ? v_2722 : v_2723;
        const uint v_2726 = min(v_2725, 0x7fffffc0u);
        const uint v_2727 = v_raw_buf_50372.Load(v_2726);
        const uint v_2728 = v_2727;
        const bool v_k_ok_50297 = (v_2061 < 8u);
        const uint v_k_cl_50298 = v_k_ok_50297 ? v_2061 : 0u;
        const uint v_idx16_50299 = (v_k_cl_50298 << 4u);
        const uint v_c8_b1_50300 = v_103 + v_idx16_50299;
        const uint v_c8_b2_50301 = v_c8_b1_50300 + 2196u;
        const uint v_c8_sum_50302 = v_c8_b2_50301 + v_shift_50356;
        const bool v_c8_ov_50303 = (v_c8_sum_50302 < v_shift_50356);
        const uint v_c8_wr_50304 = v_c8_ov_50303 ? v_c8_b2_50301 : v_c8_sum_50302;
        const uint v_c8_cl_50305 = min(v_c8_wr_50304, 0x7fffffc0u);
        const uint v_c8_ld_50306 = v_raw_buf_50372.Load(v_c8_cl_50305);
        const uint v_c8_ev_50307 = v_c8_ld_50306;
        const uint v_2810 = (v_c8_ev_50307 << 4u);
        const uint v_2812 = (v_2728 << 5u);
        const uint v_wf_tshr_50024 = (v_2812 >> 5u);
        const uint v_wf_tidx_50025 = min(v_wf_tshr_50024, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50397 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50025)];
        const uint v_wf_sshr_50028 = (v_2810 >> 4u);
        const uint v_wf_sidx_50029 = min(v_wf_sshr_50028, 2047u);
        SamplerState v_wf_smp_h_50445 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50029)];
        const float4 v_wf_smp_50032 = v_wf_tex_50397.Sample(v_wf_smp_h_50445, float2(v_2065, v_2068));
        const float v_wf_ch_50033 = v_wf_smp_50032.x;
        const uint v_2876 = (8u | v_2062);
        const uint v_2877 = v_103 + v_2876;
        const uint v_2878 = 2064u + v_2877;
        const uint v_2879 = v_2878 + v_shift_50356;
        const bool v_2880 = (v_2879 < v_shift_50356);
        const uint v_2881 = v_2880 ? v_2878 : v_2879;
        const uint v_2882 = min(v_2881, 0x7fffffc0u);
        const uint v_2883 = v_raw_buf_50372.Load(v_2882);
        const uint v_2884 = v_2883;
        const bool v_k_ok_50308 = (v_2061 < 8u);
        const uint v_k_cl_50309 = v_k_ok_50308 ? v_2061 : 0u;
        const uint v_idx16_50310 = (v_k_cl_50309 << 4u);
        const uint v_c8_b1_50311 = v_103 + v_idx16_50310;
        const uint v_c8_b2_50312 = v_c8_b1_50311 + 2200u;
        const uint v_c8_sum_50313 = v_c8_b2_50312 + v_shift_50356;
        const bool v_c8_ov_50314 = (v_c8_sum_50313 < v_shift_50356);
        const uint v_c8_wr_50315 = v_c8_ov_50314 ? v_c8_b2_50312 : v_c8_sum_50313;
        const uint v_c8_cl_50316 = min(v_c8_wr_50315, 0x7fffffc0u);
        const uint v_c8_ld_50317 = v_raw_buf_50372.Load(v_c8_cl_50316);
        const uint v_c8_ev_50318 = v_c8_ld_50317;
        const uint v_2966 = (v_c8_ev_50318 << 4u);
        const uint v_2968 = (v_2884 << 5u);
        const uint v_wf_tshr_50034 = (v_2968 >> 5u);
        const uint v_wf_tidx_50035 = min(v_wf_tshr_50034, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50398 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50035)];
        const uint v_wf_sshr_50038 = (v_2966 >> 4u);
        const uint v_wf_sidx_50039 = min(v_wf_sshr_50038, 2047u);
        SamplerState v_wf_smp_h_50446 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50039)];
        const float4 v_wf_smp_50042 = v_wf_tex_50398.Sample(v_wf_smp_h_50446, float2(v_2069, v_2070));
        const float v_wf_ch_50043 = v_wf_smp_50042.x;
        const uint v_3033 = (12u | v_2062);
        const uint v_3034 = v_103 + v_3033;
        const uint v_3035 = 2064u + v_3034;
        const uint v_3036 = v_3035 + v_shift_50356;
        const bool v_3037 = (v_3036 < v_shift_50356);
        const uint v_3038 = v_3037 ? v_3035 : v_3036;
        const uint v_3039 = min(v_3038, 0x7fffffc0u);
        const uint v_3040 = v_raw_buf_50372.Load(v_3039);
        const uint v_3041 = v_3040;
        const uint v_3052 = v_103 + 2196u;
        const uint v_3053 = v_3052 + v_shift_50356;
        const bool v_3054 = (v_3053 < v_shift_50356);
        const uint v_3055 = v_3054 ? v_3052 : v_3053;
        const uint v_3056 = min(v_3055, 0x7fffffc0u);
        const float2 v_3057 = v_raw_buf_50372.Load<float2>(v_3056);
        const float v_3058 = v_3057.x;
        const float v_3065 = v_3057.y;
        const bool v_k_ok_50319 = (v_2061 < 8u);
        const uint v_k_cl_50320 = v_k_ok_50319 ? v_2061 : 0u;
        const uint v_idx16_50321 = (v_k_cl_50320 << 4u);
        const uint v_c8_b1_50322 = v_103 + v_idx16_50321;
        const uint v_c8_b2_50323 = v_c8_b1_50322 + 2204u;
        const uint v_c8_sum_50324 = v_c8_b2_50323 + v_shift_50356;
        const bool v_c8_ov_50325 = (v_c8_sum_50324 < v_shift_50356);
        const uint v_c8_wr_50326 = v_c8_ov_50325 ? v_c8_b2_50323 : v_c8_sum_50324;
        const uint v_c8_cl_50327 = min(v_c8_wr_50326, 0x7fffffc0u);
        const uint v_c8_ld_50328 = v_raw_buf_50372.Load(v_c8_cl_50327);
        const uint v_c8_ev_50329 = v_c8_ld_50328;
        const uint v_3137 = (v_c8_ev_50329 << 4u);
        const uint v_3139 = (v_3041 << 5u);
        const uint v_wf_tshr_50044 = (v_3139 >> 5u);
        const uint v_wf_tidx_50045 = min(v_wf_tshr_50044, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50399 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50045)];
        const uint v_wf_sshr_50048 = (v_3137 >> 4u);
        const uint v_wf_sidx_50049 = min(v_wf_sshr_50048, 2047u);
        SamplerState v_wf_smp_h_50447 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50049)];
        const float4 v_wf_smp_50052 = v_wf_tex_50399.Sample(v_wf_smp_h_50447, float2(v_2071, v_2072));
        const float v_wf_ch_50053 = v_wf_smp_50052.x;
        v_3196 = v_3058;
        v_3197 = v_3065;
        v_3198 = v_wf_ch_50023;
        v_3199 = v_wf_ch_50033;
        v_3200 = v_wf_ch_50043;
        v_3201 = v_wf_ch_50053;
    }
    else
    {
        const uint v_2420 = v_2406 + v_shift_50356;
        const bool v_2421 = (v_2420 < v_shift_50356);
        const uint v_2422 = v_2421 ? v_2406 : v_2420;
        const uint v_2423 = min(v_2422, 0x7fffffc0u);
        const uint v_2424 = v_raw_buf_50372.Load(v_2423);
        const uint v_2425 = v_2424;
        const bool v_k_ok_50275 = (v_2061 < 8u);
        const uint v_k_cl_50276 = v_k_ok_50275 ? v_2061 : 0u;
        const uint v_idx16_50277 = (v_k_cl_50276 << 4u);
        const uint v_c8_b1_50278 = v_103 + v_idx16_50277;
        const uint v_c8_b2_50279 = v_c8_b1_50278 + 2192u;
        const uint v_c8_sum_50280 = v_c8_b2_50279 + v_shift_50356;
        const bool v_c8_ov_50281 = (v_c8_sum_50280 < v_shift_50356);
        const uint v_c8_wr_50282 = v_c8_ov_50281 ? v_c8_b2_50279 : v_c8_sum_50280;
        const uint v_c8_cl_50283 = min(v_c8_wr_50282, 0x7fffffc0u);
        const uint v_c8_ld_50284 = v_raw_buf_50372.Load(v_c8_cl_50283);
        const uint v_c8_ev_50285 = v_c8_ld_50284;
        const uint v_2497 = (v_c8_ev_50285 << 4u);
        const uint v_2499 = (v_2425 << 5u);
        const uint v_wf_tshr_50001 = (v_2499 >> 5u);
        const uint v_wf_tidx_50002 = min(v_wf_tshr_50001, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50395 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50002)];
        const uint v_wf_sshr_50005 = (v_2497 >> 4u);
        const uint v_wf_sidx_50006 = min(v_wf_sshr_50005, 2047u);
        SamplerState v_wf_smp_h_50443 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50006)];
        const float4 v_wf_smp_50009 = v_wf_tex_50395.Sample(v_wf_smp_h_50443, float2(v_2063, v_2064));
        const float v_wf_ch_50010 = v_wf_smp_50009.x;
        const float v_wf_ch_50011 = v_wf_smp_50009.y;
        const float v_wf_ch_50012 = v_wf_smp_50009.z;
        const float v_wf_ch_50013 = v_wf_smp_50009.w;
        v_3196 = 0.0f;
        v_3197 = 0.0f;
        v_3198 = v_wf_ch_50010;
        v_3199 = v_wf_ch_50011;
        v_3200 = v_wf_ch_50012;
        v_3201 = v_wf_ch_50013;
    }
    const uint v_3212 = 2320u + v_2204;
    const uint v_3213 = v_3212 + v_shift_50356;
    const bool v_3214 = (v_3213 < v_shift_50356);
    const uint v_3215 = v_3214 ? v_3212 : v_3213;
    const uint v_3216 = min(v_3215, 0x7fffffc0u);
    const float3 v_3217 = v_raw_buf_50372.Load<float3>(v_3216);
    const float v_3218 = v_3217.y;
    const float v_3219 = v_3217.z;
    const float v_3220 = v_3217.x;
    const uint v_3221 = v_103 + 3616u;
    const uint v_3222 = v_3221 + v_shift_50356;
    const bool v_3223 = (v_3222 < v_shift_50356);
    const uint v_3224 = v_3223 ? v_3221 : v_3222;
    const uint v_3225 = min(v_3224, 0x7fffffc0u);
    const float v_3226 = v_raw_buf_50372.Load<float>(v_3225);
    const float v_3227 = v_3226;
    const uint v_3228 = asuint(v_3220);
    const bool v_3229 = (0.5f > v_2404);
    const uint v_3230 = asuint(v_3218);
    const uint v_3231 = (v_3230 & 255u);
    const float v_3232 = (float)v_3231;
    const uint v_3233 = (v_3230 >> 8u);
    const uint v_3234 = (v_3233 & 255u);
    const float v_3235 = (float)v_3234;
    const uint v_3236 = (v_3230 >> 16u);
    const uint v_3237 = (v_3236 & 255u);
    const float v_3238 = (float)v_3237;
    float v_3261 = 0.0f;
    float v_3262 = 0.0f;
    float v_3263 = 0.0f;
    float v_3264 = 0.0f;
    float v_3265 = 0.0f;
    float v_3266 = 0.0f;
    if (v_3229)
    {
        const uint v_3242 = (v_3228 & 255u);
        const float v_3243 = (float)v_3242;
        const float v_3244 = v_3232 - v_3243;
        const float v_3245 = v_2404 + v_2404;
        const float v_3246 = mad(v_3244, v_3245, v_3243);
        const uint v_3248 = (v_3228 >> 8u);
        const uint v_3249 = (v_3248 & 255u);
        const float v_3250 = (float)v_3249;
        const float v_3251 = v_3235 - v_3250;
        const float v_3252 = mad(v_3251, v_3245, v_3250);
        const uint v_3254 = (v_3228 >> 16u);
        const uint v_3255 = (v_3254 & 255u);
        const float v_3256 = (float)v_3255;
        const float v_3257 = v_3238 - v_3256;
        const float v_3258 = mad(v_3257, v_3245, v_3256);
        v_3261 = v_3244;
        v_3262 = v_3251;
        v_3263 = v_3257;
        v_3264 = v_3258;
        v_3265 = v_3252;
        v_3266 = v_3246;
    }
    else
    {
        v_3261 = v_3232;
        v_3262 = v_3235;
        v_3263 = v_3238;
        v_3264 = v_3220;
        v_3265 = v_3218;
        v_3266 = v_3219;
    }
    const uint v_f2i_50476 = asuint(v_3266);
    float v_3289 = 0.0f;
    float v_3290 = 0.0f;
    float v_3291 = 0.0f;
    if (v_3229)
    {
        v_3289 = v_3264;
        v_3290 = v_3265;
        v_3291 = v_3266;
    }
    else
    {
        const float v_3268 = v_2404 + -0.5f;
        const float v_3269 = v_3268 * 2.0f;
        const uint v_3270 = (v_f2i_50476 >> 16u);
        const uint v_3271 = (v_3270 & 255u);
        const float v_3272 = (float)v_3271;
        const float v_3273 = v_3272 - v_3263;
        const float v_3274 = mad(v_3273, v_3269, v_3263);
        const uint v_3275 = (v_f2i_50476 >> 8u);
        const uint v_3276 = (v_3275 & 255u);
        const float v_3277 = (float)v_3276;
        const float v_3278 = v_3277 - v_3262;
        const float v_3279 = mad(v_3278, v_3269, v_3262);
        const uint v_3280 = (v_f2i_50476 & 255u);
        const float v_3281 = (float)v_3280;
        const float v_3282 = v_3281 - v_3261;
        const float v_3283 = mad(v_3282, v_3269, v_3261);
        v_3289 = v_3274;
        v_3290 = v_3279;
        v_3291 = v_3283;
    }
    const float v_3293 = asfloat(0x3b808081u) * v_3291;
    const uint v_3294 = (v_3230 >> 24u);
    const uint v_3295 = (v_3294 & 255u);
    const float v_3296 = (float)v_3295;
    const float v_3297 = asfloat(0x3b808081u) * v_3296;
    const float v_3298 = mad(asfloat(0xbb808081u), v_3296, 1.0f);
    const float v_3299 = v_3298 * v_2404;
    const float v_3300 = mad(v_3293, v_3297, v_3299);
    const uint v_3301 = 2576u + v_2204;
    const float v_3303 = asfloat(0x3b808081u) * v_3290;
    const float v_3304 = mad(v_3303, v_3297, v_3299);
    const float v_3306 = asfloat(0x3b808081u) * v_3289;
    const float v_3307 = mad(v_3306, v_3297, v_3299);
    float v_4196 = 0.0f;
    float v_4197 = 0.0f;
    float v_4198 = 0.0f;
    float v_4199 = 0.0f;
    float v_4200 = 0.0f;
    if (v_2408)
    {
        const uint v_3726 = 796u + v_2204;
        const uint v_3727 = v_3726 + v_shift_50356;
        const bool v_3728 = (v_3727 < v_shift_50356);
        const uint v_3729 = v_3728 ? v_3726 : v_3727;
        const uint v_3730 = min(v_3729, 0x7fffffc0u);
        const uint v_3731 = v_raw_buf_50372.Load(v_3730);
        const uint v_3732 = v_3731;
        const uint v_3733 = 1052u + v_2204;
        const uint v_3734 = v_3733 + v_shift_50356;
        const bool v_3735 = (v_3734 < v_shift_50356);
        const uint v_3736 = v_3735 ? v_3733 : v_3734;
        const uint v_3737 = min(v_3736, 0x7fffffc0u);
        const uint v_3738 = v_raw_buf_50372.Load(v_3737);
        const uint v_3739 = v_3738;
        const uint v_3740 = 1308u + v_2204;
        const uint v_3741 = v_3740 + v_shift_50356;
        const bool v_3742 = (v_3741 < v_shift_50356);
        const uint v_3743 = v_3742 ? v_3740 : v_3741;
        const uint v_3744 = min(v_3743, 0x7fffffc0u);
        const uint v_3745 = v_raw_buf_50372.Load(v_3744);
        const uint v_3746 = v_3745;
        const uint v_3747 = 1564u + v_2204;
        const uint v_3748 = v_3747 + v_shift_50356;
        const bool v_3749 = (v_3748 < v_shift_50356);
        const uint v_3750 = v_3749 ? v_3747 : v_3748;
        const uint v_3751 = min(v_3750, 0x7fffffc0u);
        const uint v_3752 = v_raw_buf_50372.Load(v_3751);
        const uint v_3753 = v_3752;
        const uint v_3754 = v_3301 + v_shift_50356;
        const bool v_3755 = (v_3754 < v_shift_50356);
        const uint v_3756 = v_3755 ? v_3301 : v_3754;
        const uint v_3757 = min(v_3756, 0x7fffffc0u);
        const float3 v_3758 = v_raw_buf_50372.Load<float3>(v_3757);
        const float v_3759 = v_3758.y;
        const float v_3760 = v_3758.z;
        const float v_3761 = v_3758.x;
        const uint v_3762 = 924u + v_2204;
        const uint v_3763 = v_3762 + v_shift_50356;
        const bool v_3764 = (v_3763 < v_shift_50356);
        const uint v_3765 = v_3764 ? v_3762 : v_3763;
        const uint v_3766 = min(v_3765, 0x7fffffc0u);
        const float v_3767 = v_raw_buf_50372.Load<float>(v_3766);
        const float v_3768 = v_3767;
        const uint v_3769 = 1180u + v_2204;
        const uint v_3770 = v_3769 + v_shift_50356;
        const bool v_3771 = (v_3770 < v_shift_50356);
        const uint v_3772 = v_3771 ? v_3769 : v_3770;
        const uint v_3773 = min(v_3772, 0x7fffffc0u);
        const float v_3774 = v_raw_buf_50372.Load<float>(v_3773);
        const float v_3775 = v_3774;
        const uint v_3776 = 1436u + v_2204;
        const uint v_3777 = v_3776 + v_shift_50356;
        const bool v_3778 = (v_3777 < v_shift_50356);
        const uint v_3779 = v_3778 ? v_3776 : v_3777;
        const uint v_3780 = min(v_3779, 0x7fffffc0u);
        const float v_3781 = v_raw_buf_50372.Load<float>(v_3780);
        const float v_3782 = v_3781;
        const uint v_3783 = 1692u + v_2204;
        const uint v_3784 = v_3783 + v_shift_50356;
        const bool v_3785 = (v_3784 < v_shift_50356);
        const uint v_3786 = v_3785 ? v_3783 : v_3784;
        const uint v_3787 = min(v_3786, 0x7fffffc0u);
        const float v_3788 = v_raw_buf_50372.Load<float>(v_3787);
        const float v_3789 = v_3788;
        const uint v_3790 = 2704u + v_2204;
        const uint v_3791 = v_3790 + v_shift_50356;
        const bool v_3792 = (v_3791 < v_shift_50356);
        const uint v_3793 = v_3792 ? v_3790 : v_3791;
        const uint v_3794 = min(v_3793, 0x7fffffc0u);
        const float3 v_3795 = v_raw_buf_50372.Load<float3>(v_3794);
        const float v_3796 = v_3795.y;
        const float v_3797 = v_3795.z;
        const float v_3798 = v_3795.x;
        const uint v_3799 = 2832u + v_2204;
        const uint v_3800 = v_3799 + v_shift_50356;
        const bool v_3801 = (v_3800 < v_shift_50356);
        const uint v_3802 = v_3801 ? v_3799 : v_3800;
        const uint v_3803 = min(v_3802, 0x7fffffc0u);
        const float3 v_3804 = v_raw_buf_50372.Load<float3>(v_3803);
        const float v_3805 = v_3804.y;
        const float v_3806 = v_3804.z;
        const float v_3807 = v_3804.x;
        const uint v_3808 = 2960u + v_2204;
        const uint v_3809 = v_3808 + v_shift_50356;
        const bool v_3810 = (v_3809 < v_shift_50356);
        const uint v_3811 = v_3810 ? v_3808 : v_3809;
        const uint v_3812 = min(v_3811, 0x7fffffc0u);
        const float3 v_3813 = v_raw_buf_50372.Load<float3>(v_3812);
        const float v_3814 = v_3813.y;
        const float v_3815 = v_3813.z;
        const float v_3816 = v_3813.x;
        const uint v_3818 = (v_3732 >> 2u);
        const uint v_3819 = (1u & v_3818);
        const bool v_3820 = (1u == v_3819);
        const float v_3821 = v_3820 ? 1.0f : 0.0f;
        const float v_3823 = mad(v_3821, -2.0f, 1.0f);
        const float v_3825 = mad(v_3823, v_3198, v_3821);
        const uint v_3827 = (v_3739 >> 2u);
        const uint v_3828 = (1u & v_3827);
        const bool v_3829 = (1u == v_3828);
        const float v_3830 = v_3829 ? 1.0f : 0.0f;
        const float v_3832 = mad(v_3830, -2.0f, 1.0f);
        const float v_3834 = mad(v_3832, v_3199, v_3830);
        const uint v_3836 = (v_3746 >> 2u);
        const uint v_3837 = (1u & v_3836);
        const bool v_3838 = (1u == v_3837);
        const float v_3839 = v_3838 ? 1.0f : 0.0f;
        const float v_3841 = mad(v_3839, -2.0f, 1.0f);
        const float v_3843 = mad(v_3841, v_3200, v_3839);
        const float v_3844 = v_3834 * v_3775;
        const float v_3845 = v_3843 * v_3782;
        const uint v_3847 = (v_3753 >> 2u);
        const uint v_3848 = (1u & v_3847);
        const bool v_3849 = (1u == v_3848);
        const float v_3850 = v_3849 ? 1.0f : 0.0f;
        const float v_3852 = mad(v_3850, -2.0f, 1.0f);
        const float v_3854 = mad(v_3852, v_3201, v_3850);
        const float v_3855 = v_3854 * v_3789;
        const uint v_3856 = asuint(v_3761);
        const uint v_3857 = asuint(v_3759);
        const uint v_3858 = (v_3857 & 255u);
        const float v_3859 = (float)v_3858;
        const uint v_3860 = (v_3857 >> 8u);
        const uint v_3861 = (v_3860 & 255u);
        const float v_3862 = (float)v_3861;
        const float v_3863 = v_3825 * v_3768;
        const uint v_3864 = (v_3857 >> 16u);
        const uint v_3865 = (v_3864 & 255u);
        const float v_3866 = (float)v_3865;
        float v_3890 = 0.0f;
        float v_3891 = 0.0f;
        float v_3892 = 0.0f;
        float v_3893 = 0.0f;
        float v_3894 = 0.0f;
        float v_3895 = 0.0f;
        if (v_3229)
        {
            const uint v_3871 = (v_3856 & 255u);
            const float v_3872 = (float)v_3871;
            const float v_3873 = v_3859 - v_3872;
            const float v_3874 = v_2404 + v_2404;
            const float v_3875 = mad(v_3873, v_3874, v_3872);
            const uint v_3877 = (v_3856 >> 8u);
            const uint v_3878 = (v_3877 & 255u);
            const float v_3879 = (float)v_3878;
            const float v_3880 = v_3862 - v_3879;
            const float v_3881 = mad(v_3880, v_3874, v_3879);
            const uint v_3883 = (v_3856 >> 16u);
            const uint v_3884 = (v_3883 & 255u);
            const float v_3885 = (float)v_3884;
            const float v_3886 = v_3866 - v_3885;
            const float v_3887 = mad(v_3886, v_3874, v_3885);
            v_3890 = v_3887;
            v_3891 = v_3881;
            v_3892 = v_3873;
            v_3893 = v_3880;
            v_3894 = v_3886;
            v_3895 = v_3875;
        }
        else
        {
            v_3890 = v_3761;
            v_3891 = v_3760;
            v_3892 = v_3859;
            v_3893 = v_3862;
            v_3894 = v_3866;
            v_3895 = v_3768;
        }
        const uint v_f2i_50491 = asuint(v_3891);
        float v_3918 = 0.0f;
        float v_3919 = 0.0f;
        float v_3920 = 0.0f;
        if (v_3229)
        {
            v_3918 = v_3890;
            v_3919 = v_3891;
            v_3920 = v_3895;
        }
        else
        {
            const float v_3897 = v_2404 + -0.5f;
            const float v_3898 = v_3897 * 2.0f;
            const uint v_3899 = (v_f2i_50491 >> 16u);
            const uint v_3900 = (v_3899 & 255u);
            const float v_3901 = (float)v_3900;
            const float v_3902 = v_3901 - v_3894;
            const float v_3903 = mad(v_3902, v_3898, v_3894);
            const uint v_3904 = (v_f2i_50491 >> 8u);
            const uint v_3905 = (v_3904 & 255u);
            const float v_3906 = (float)v_3905;
            const float v_3907 = v_3906 - v_3893;
            const float v_3908 = mad(v_3907, v_3898, v_3893);
            const uint v_3909 = (v_f2i_50491 & 255u);
            const float v_3910 = (float)v_3909;
            const float v_3911 = v_3910 - v_3892;
            const float v_3912 = mad(v_3911, v_3898, v_3892);
            v_3918 = v_3903;
            v_3919 = v_3908;
            v_3920 = v_3912;
        }
        const uint v_3921 = (v_3857 >> 24u);
        const uint v_3922 = (v_3921 & 255u);
        const float v_3923 = (float)v_3922;
        const float v_3924 = asfloat(0x3b808081u) * v_3923;
        const float v_3925 = v_3863 * v_3924;
        const float v_3927 = asfloat(0x3b808081u) * v_3918;
        const float v_3928 = v_3927 * v_3925;
        const float v_3929 = -v_3863;
        const float v_3930 = mad(v_3929, v_3924, 1.0f);
        const float v_3931 = mad(v_3930, v_3307, v_3928);
        const float v_3933 = asfloat(0x3b808081u) * v_3920;
        const float v_3934 = v_3925 * v_3933;
        const float v_3935 = mad(v_3930, v_3300, v_3934);
        const uint v_3936 = asuint(v_3796);
        const uint v_3937 = (v_3936 & 255u);
        const float v_3938 = (float)v_3937;
        const uint v_3939 = (v_3936 >> 8u);
        const uint v_3940 = (v_3939 & 255u);
        const float v_3941 = (float)v_3940;
        const uint v_3942 = (v_3936 >> 16u);
        const uint v_3943 = (v_3942 & 255u);
        const float v_3944 = (float)v_3943;
        const float v_3946 = asfloat(0x3b808081u) * v_3919;
        const float v_3947 = v_3946 * v_3925;
        const float v_3948 = mad(v_3930, v_3304, v_3947);
        float v_3975 = 0.0f;
        float v_3976 = 0.0f;
        float v_3977 = 0.0f;
        float v_3978 = 0.0f;
        float v_3979 = 0.0f;
        float v_3980 = 0.0f;
        if (v_3229)
        {
            const uint v_3954 = asuint(v_3798);
            const uint v_3955 = (v_3954 >> 8u);
            const uint v_3956 = (v_3955 & 255u);
            const float v_3957 = (float)v_3956;
            const float v_3958 = v_3941 - v_3957;
            const float v_3959 = v_2404 + v_2404;
            const float v_3960 = mad(v_3958, v_3959, v_3957);
            const uint v_3961 = (v_3954 & 255u);
            const float v_3962 = (float)v_3961;
            const float v_3963 = v_3938 - v_3962;
            const float v_3965 = mad(v_3963, v_3959, v_3962);
            const uint v_3968 = (v_3954 >> 16u);
            const uint v_3969 = (v_3968 & 255u);
            const float v_3970 = (float)v_3969;
            const float v_3971 = v_3944 - v_3970;
            const float v_3972 = mad(v_3971, v_3959, v_3970);
            v_3975 = v_3972;
            v_3976 = v_3960;
            v_3977 = v_3965;
            v_3978 = v_3963;
            v_3979 = v_3958;
            v_3980 = v_3971;
        }
        else
        {
            v_3975 = v_3304;
            v_3976 = v_3300;
            v_3977 = v_3796;
            v_3978 = v_3797;
            v_3979 = v_3941;
            v_3980 = v_3938;
        }
        const uint v_f2i_50496 = asuint(v_3978);
        float v_4003 = 0.0f;
        float v_4004 = 0.0f;
        float v_4005 = 0.0f;
        if (v_3229)
        {
            v_4003 = v_3975;
            v_4004 = v_3976;
            v_4005 = v_3977;
        }
        else
        {
            const float v_3982 = v_2404 + -0.5f;
            const float v_3983 = v_3982 * 2.0f;
            const uint v_3984 = (v_f2i_50496 >> 16u);
            const uint v_3985 = (v_3984 & 255u);
            const float v_3986 = (float)v_3985;
            const float v_3987 = v_3986 - v_3944;
            const float v_3988 = mad(v_3987, v_3983, v_3944);
            const uint v_3989 = (v_f2i_50496 >> 8u);
            const uint v_3990 = (v_3989 & 255u);
            const float v_3991 = (float)v_3990;
            const float v_3992 = v_3991 - v_3979;
            const float v_3993 = mad(v_3992, v_3983, v_3979);
            const uint v_3994 = (v_f2i_50496 & 255u);
            const float v_3995 = (float)v_3994;
            const float v_3996 = v_3995 - v_3980;
            const float v_3997 = mad(v_3996, v_3983, v_3980);
            v_4003 = v_3988;
            v_4004 = v_3993;
            v_4005 = v_3997;
        }
        const uint v_4006 = (v_3936 >> 24u);
        const uint v_4007 = (v_4006 & 255u);
        const float v_4008 = (float)v_4007;
        const float v_4009 = asfloat(0x3b808081u) * v_4008;
        const float v_4010 = v_3844 * v_4009;
        const float v_4012 = asfloat(0x3b808081u) * v_4005;
        const float v_4013 = v_4010 * v_4012;
        const float v_4014 = -v_3844;
        const float v_4015 = mad(v_4014, v_4009, 1.0f);
        const float v_4016 = mad(v_4015, v_3935, v_4013);
        const float v_4018 = asfloat(0x3b808081u) * v_4004;
        const float v_4019 = v_4018 * v_4010;
        const float v_4020 = mad(v_4015, v_3948, v_4019);
        const uint v_4021 = asuint(v_3805);
        const uint v_4022 = (v_4021 & 255u);
        const float v_4023 = (float)v_4022;
        const uint v_4024 = (v_4021 >> 8u);
        const uint v_4025 = (v_4024 & 255u);
        const float v_4026 = (float)v_4025;
        const uint v_4027 = (v_4021 >> 16u);
        const uint v_4028 = (v_4027 & 255u);
        const float v_4029 = (float)v_4028;
        const uint v_4030 = asuint(v_3807);
        const float v_4032 = asfloat(0x3b808081u) * v_4003;
        const float v_4033 = v_4032 * v_4010;
        const float v_4034 = mad(v_4015, v_3931, v_4033);
        float v_4058 = 0.0f;
        float v_4059 = 0.0f;
        float v_4060 = 0.0f;
        float v_4061 = 0.0f;
        float v_4062 = 0.0f;
        float v_4063 = 0.0f;
        if (v_3229)
        {
            const uint v_4039 = (v_4030 & 255u);
            const float v_4040 = (float)v_4039;
            const float v_4041 = v_4023 - v_4040;
            const float v_4042 = v_2404 + v_2404;
            const float v_4043 = mad(v_4041, v_4042, v_4040);
            const uint v_4045 = (v_4030 >> 8u);
            const uint v_4046 = (v_4045 & 255u);
            const float v_4047 = (float)v_4046;
            const float v_4048 = v_4026 - v_4047;
            const float v_4049 = mad(v_4048, v_4042, v_4047);
            const uint v_4051 = (v_4030 >> 16u);
            const uint v_4052 = (v_4051 & 255u);
            const float v_4053 = (float)v_4052;
            const float v_4054 = v_4029 - v_4053;
            const float v_4055 = mad(v_4054, v_4042, v_4053);
            v_4058 = v_4055;
            v_4059 = v_4049;
            v_4060 = v_4048;
            v_4061 = v_4041;
            v_4062 = v_4054;
            v_4063 = v_4043;
        }
        else
        {
            v_4058 = v_3807;
            v_4059 = v_3806;
            v_4060 = v_4026;
            v_4061 = v_4023;
            v_4062 = v_4029;
            v_4063 = v_4010;
        }
        const uint v_f2i_50498 = asuint(v_4059);
        float v_4086 = 0.0f;
        float v_4087 = 0.0f;
        float v_4088 = 0.0f;
        if (v_3229)
        {
            v_4086 = v_4058;
            v_4087 = v_4059;
            v_4088 = v_4063;
        }
        else
        {
            const float v_4065 = v_2404 + -0.5f;
            const float v_4066 = v_4065 * 2.0f;
            const uint v_4067 = (v_f2i_50498 >> 16u);
            const uint v_4068 = (v_4067 & 255u);
            const float v_4069 = (float)v_4068;
            const float v_4070 = v_4069 - v_4062;
            const float v_4071 = mad(v_4070, v_4066, v_4062);
            const uint v_4072 = (v_f2i_50498 >> 8u);
            const uint v_4073 = (v_4072 & 255u);
            const float v_4074 = (float)v_4073;
            const float v_4075 = v_4074 - v_4060;
            const float v_4076 = mad(v_4075, v_4066, v_4060);
            const uint v_4077 = (v_f2i_50498 & 255u);
            const float v_4078 = (float)v_4077;
            const float v_4079 = v_4078 - v_4061;
            const float v_4080 = mad(v_4079, v_4066, v_4061);
            v_4086 = v_4071;
            v_4087 = v_4076;
            v_4088 = v_4080;
        }
        const uint v_4089 = (v_4021 >> 24u);
        const uint v_4090 = (v_4089 & 255u);
        const float v_4091 = (float)v_4090;
        const float v_4092 = asfloat(0x3b808081u) * v_4091;
        const float v_4093 = v_3845 * v_4092;
        const float v_4095 = asfloat(0x3b808081u) * v_4087;
        const float v_4096 = v_4095 * v_4093;
        const float v_4097 = -v_3845;
        const float v_4098 = mad(v_4097, v_4092, 1.0f);
        const float v_4099 = mad(v_4098, v_4020, v_4096);
        const float v_4101 = asfloat(0x3b808081u) * v_4086;
        const float v_4102 = v_4101 * v_4093;
        const float v_4103 = mad(v_4098, v_4034, v_4102);
        const float v_4105 = asfloat(0x3b808081u) * v_4088;
        const float v_4106 = v_4093 * v_4105;
        const float v_4107 = mad(v_4098, v_4016, v_4106);
        const uint v_4108 = asuint(v_3814);
        const uint v_4109 = (v_4108 & 255u);
        const float v_4110 = (float)v_4109;
        const uint v_4111 = (v_4108 >> 8u);
        const uint v_4112 = (v_4111 & 255u);
        const float v_4113 = (float)v_4112;
        const uint v_4114 = (v_4108 >> 16u);
        const uint v_4115 = (v_4114 & 255u);
        const float v_4116 = (float)v_4115;
        const uint v_4117 = asuint(v_3816);
        float v_4141 = 0.0f;
        float v_4142 = 0.0f;
        float v_4143 = 0.0f;
        float v_4144 = 0.0f;
        float v_4145 = 0.0f;
        if (v_3229)
        {
            const float v_4122 = v_2404 + v_2404;
            const uint v_4123 = (v_4117 & 255u);
            const float v_4124 = (float)v_4123;
            const float v_4125 = v_4110 - v_4124;
            const float v_4126 = mad(v_4125, v_4122, v_4124);
            const uint v_4127 = (v_4117 >> 8u);
            const uint v_4128 = (v_4127 & 255u);
            const float v_4129 = (float)v_4128;
            const float v_4130 = v_4113 - v_4129;
            const float v_4131 = mad(v_4130, v_4122, v_4129);
            const uint v_4134 = (v_4117 >> 16u);
            const uint v_4135 = (v_4134 & 255u);
            const float v_4136 = (float)v_4135;
            const float v_4137 = v_4116 - v_4136;
            const float v_4138 = mad(v_4137, v_4122, v_4136);
            v_4141 = v_4138;
            v_4142 = v_4131;
            v_4143 = v_4126;
            v_4144 = v_4130;
            v_4145 = v_4137;
        }
        else
        {
            v_4141 = v_3816;
            v_4142 = v_3815;
            v_4143 = v_4016;
            v_4144 = v_4110;
            v_4145 = v_4116;
        }
        const uint v_f2i_50501 = asuint(v_4142);
        float v_4168 = 0.0f;
        float v_4169 = 0.0f;
        float v_4170 = 0.0f;
        if (v_3229)
        {
            v_4168 = v_4141;
            v_4169 = v_4142;
            v_4170 = v_4143;
        }
        else
        {
            const float v_4147 = v_2404 + -0.5f;
            const float v_4148 = v_4147 * 2.0f;
            const uint v_4149 = (v_f2i_50501 >> 16u);
            const uint v_4150 = (v_4149 & 255u);
            const float v_4151 = (float)v_4150;
            const float v_4152 = v_4151 - v_4145;
            const float v_4153 = mad(v_4152, v_4148, v_4145);
            const uint v_4154 = (v_f2i_50501 >> 8u);
            const uint v_4155 = (v_4154 & 255u);
            const float v_4156 = (float)v_4155;
            const float v_4157 = v_4156 - v_4113;
            const float v_4158 = mad(v_4157, v_4148, v_4113);
            const uint v_4159 = (v_f2i_50501 & 255u);
            const float v_4160 = (float)v_4159;
            const float v_4161 = v_4160 - v_4144;
            const float v_4162 = mad(v_4161, v_4148, v_4144);
            v_4168 = v_4153;
            v_4169 = v_4158;
            v_4170 = v_4162;
        }
        const uint v_4171 = (v_4108 >> 24u);
        const uint v_4172 = (v_4171 & 255u);
        const float v_4173 = (float)v_4172;
        const float v_4174 = asfloat(0x3b808081u) * v_4173;
        const float v_4175 = v_3855 * v_4174;
        const float v_4177 = asfloat(0x3b808081u) * v_4170;
        const float v_4178 = v_4175 * v_4177;
        const float v_4179 = -v_3855;
        const float v_4180 = mad(v_4179, v_4174, 1.0f);
        const float v_4181 = mad(v_4180, v_4107, v_4178);
        const float v_4183 = asfloat(0x3b808081u) * v_4169;
        const float v_4184 = v_4183 * v_4175;
        const float v_4185 = mad(v_4180, v_4099, v_4184);
        const float v_4187 = asfloat(0x3b808081u) * v_4168;
        const float v_4188 = v_4187 * v_4175;
        const float v_4189 = mad(v_4180, v_4103, v_4188);
        v_4196 = v_4185;
        v_4197 = v_4189;
        v_4198 = v_4181;
        v_4199 = v_3948;
        v_4200 = v_3931;
    }
    else
    {
        const uint v_3319 = v_3301 + v_shift_50356;
        const bool v_3320 = (v_3319 < v_shift_50356);
        const uint v_3321 = v_3320 ? v_3301 : v_3319;
        const uint v_3322 = min(v_3321, 0x7fffffc0u);
        const float3 v_3323 = v_raw_buf_50372.Load<float3>(v_3322);
        const float v_3324 = v_3323.y;
        const float v_3325 = v_3323.z;
        const float v_3326 = v_3323.x;
        const uint v_3327 = asuint(v_3326);
        const uint v_3328 = asuint(v_3324);
        const bool v_3329 = (0x00ffffffu < v_3328);
        uint v_3642 = 0u;
        uint v_3643 = 0u;
        float v_3644 = 0.0f;
        float v_3645 = 0.0f;
        float v_3646 = 0.0f;
        if (v_3329)
        {
            const float v_3333 = v_3199 + v_3199;
            const float v_3334 = asfloat(v_2204);
            const float v_3335 = v_3229 ? v_3333 : v_3334;
            const float v_3336 = 1.0f - v_3199;
            const float v_3337 = asfloat(v_3301);
            const float v_3338 = v_3229 ? v_3337 : v_3336;
            const float v_3339 = v_2404 * v_3335;
            const float v_3340 = 1.0f - v_2404;
            const float v_3341 = v_3229 ? v_3339 : v_3340;
            const float v_3342 = -2.0f * v_3341;
            const float v_3343 = v_3229 ? v_3339 : v_3342;
            const float v_3344 = mad(v_3343, v_3338, 1.0f);
            const float v_3345 = v_3229 ? v_3339 : v_3344;
            const bool v_3346 = (0.5f > v_3345);
            const uint v_3347 = (v_3328 & 255u);
            const float v_3348 = (float)v_3347;
            const uint v_3349 = (v_3328 >> 8u);
            const uint v_3350 = (v_3349 & 255u);
            const float v_3351 = (float)v_3350;
            const uint v_3352 = (v_3328 >> 16u);
            const uint v_3353 = (v_3352 & 255u);
            const float v_3354 = (float)v_3353;
            float v_3378 = 0.0f;
            float v_3379 = 0.0f;
            float v_3380 = 0.0f;
            float v_3381 = 0.0f;
            float v_3382 = 0.0f;
            float v_3383 = 0.0f;
            float v_3384 = 0.0f;
            if (v_3346)
            {
                const float v_3358 = v_3345 + v_3345;
                const uint v_3360 = (v_3327 & 255u);
                const float v_3361 = (float)v_3360;
                const float v_3362 = v_3348 - v_3361;
                const float v_3363 = mad(v_3362, v_3358, v_3361);
                const uint v_3365 = (v_3327 >> 8u);
                const uint v_3366 = (v_3365 & 255u);
                const float v_3367 = (float)v_3366;
                const float v_3368 = v_3351 - v_3367;
                const float v_3369 = mad(v_3368, v_3358, v_3367);
                const uint v_3371 = (v_3327 >> 16u);
                const uint v_3372 = (v_3371 & 255u);
                const float v_3373 = (float)v_3372;
                const float v_3374 = v_3354 - v_3373;
                const float v_3375 = mad(v_3374, v_3358, v_3373);
                v_3378 = v_3362;
                v_3379 = v_3375;
                v_3380 = v_3369;
                v_3381 = v_3358;
                v_3382 = v_3368;
                v_3383 = v_3374;
                v_3384 = v_3363;
            }
            else
            {
                v_3378 = v_3348;
                v_3379 = v_3326;
                v_3380 = v_3324;
                v_3381 = v_3325;
                v_3382 = v_3351;
                v_3383 = v_3354;
                v_3384 = 0.0f;
            }
            const uint v_f2i_50479 = asuint(v_3381);
            float v_3407 = 0.0f;
            float v_3408 = 0.0f;
            float v_3409 = 0.0f;
            if (v_3346)
            {
                v_3407 = v_3379;
                v_3408 = v_3380;
                v_3409 = v_3384;
            }
            else
            {
                const float v_3386 = v_3345 + -0.5f;
                const float v_3387 = v_3386 * 2.0f;
                const uint v_3388 = (v_f2i_50479 >> 16u);
                const uint v_3389 = (v_3388 & 255u);
                const float v_3390 = (float)v_3389;
                const float v_3391 = v_3390 - v_3383;
                const float v_3392 = mad(v_3391, v_3387, v_3383);
                const uint v_3393 = (v_f2i_50479 >> 8u);
                const uint v_3394 = (v_3393 & 255u);
                const float v_3395 = (float)v_3394;
                const float v_3396 = v_3395 - v_3382;
                const float v_3397 = mad(v_3396, v_3387, v_3382);
                const uint v_3398 = (v_f2i_50479 & 255u);
                const float v_3399 = (float)v_3398;
                const float v_3400 = v_3399 - v_3378;
                const float v_3401 = mad(v_3400, v_3387, v_3378);
                v_3407 = v_3392;
                v_3408 = v_3397;
                v_3409 = v_3401;
            }
            const uint v_3420 = 2704u + v_2204;
            const uint v_3421 = v_3420 + v_shift_50356;
            const bool v_3422 = (v_3421 < v_shift_50356);
            const uint v_3423 = v_3422 ? v_3420 : v_3421;
            const uint v_3424 = min(v_3423, 0x7fffffc0u);
            const float3 v_3425 = v_raw_buf_50372.Load<float3>(v_3424);
            const float v_3426 = v_3425.y;
            const float v_3427 = v_3425.z;
            const float v_3428 = v_3425.x;
            const uint v_3429 = (v_3328 >> 24u);
            const uint v_3430 = (v_3429 & 255u);
            const float v_3431 = (float)v_3430;
            const float v_3432 = asfloat(0x3b808081u) * v_3431;
            const float v_3434 = mad(asfloat(0xbb808081u), v_3431, 1.0f);
            const float v_3435 = v_3434 * v_3200;
            const float v_3437 = asfloat(0x3b808081u) * v_3407;
            const float v_3438 = mad(v_3437, v_3432, v_3435);
            const float v_3440 = asfloat(0x3b808081u) * v_3409;
            const float v_3441 = v_3440 * v_3432;
            const float v_3443 = mad(v_3434, v_3198, v_3441);
            const float v_3445 = asfloat(0x3b808081u) * v_3408;
            const float v_3446 = v_3445 * v_3432;
            const float v_3448 = mad(v_3434, v_3199, v_3446);
            const uint v_3449 = asuint(v_3428);
            const uint v_3450 = asuint(v_3426);
            const uint v_3451 = (v_3450 & 255u);
            const float v_3452 = (float)v_3451;
            const uint v_3453 = (v_3450 >> 8u);
            const uint v_3454 = (v_3453 & 255u);
            const float v_3455 = (float)v_3454;
            const uint v_3456 = (v_3450 >> 16u);
            const uint v_3457 = (v_3456 & 255u);
            const float v_3458 = (float)v_3457;
            float v_3482 = 0.0f;
            float v_3483 = 0.0f;
            float v_3484 = 0.0f;
            float v_3485 = 0.0f;
            float v_3486 = 0.0f;
            float v_3487 = 0.0f;
            float v_3488 = 0.0f;
            if (v_3346)
            {
                const float v_3462 = v_3345 + v_3345;
                const uint v_3464 = (v_3449 & 255u);
                const float v_3465 = (float)v_3464;
                const float v_3466 = v_3452 - v_3465;
                const float v_3467 = mad(v_3466, v_3462, v_3465);
                const uint v_3469 = (v_3449 >> 8u);
                const uint v_3470 = (v_3469 & 255u);
                const float v_3471 = (float)v_3470;
                const float v_3472 = v_3455 - v_3471;
                const float v_3473 = mad(v_3472, v_3462, v_3471);
                const uint v_3475 = (v_3449 >> 16u);
                const uint v_3476 = (v_3475 & 255u);
                const float v_3477 = (float)v_3476;
                const float v_3478 = v_3458 - v_3477;
                const float v_3479 = mad(v_3478, v_3462, v_3477);
                v_3482 = v_3479;
                v_3483 = v_3473;
                v_3484 = v_3462;
                v_3485 = v_3466;
                v_3486 = v_3478;
                v_3487 = v_3472;
                v_3488 = v_3467;
            }
            else
            {
                v_3482 = v_3428;
                v_3483 = v_3426;
                v_3484 = v_3427;
                v_3485 = v_3452;
                v_3486 = v_3458;
                v_3487 = v_3455;
                v_3488 = 0.0f;
            }
            const uint v_f2i_50483 = asuint(v_3484);
            float v_3511 = 0.0f;
            float v_3512 = 0.0f;
            float v_3513 = 0.0f;
            if (v_3346)
            {
                v_3511 = v_3482;
                v_3512 = v_3483;
                v_3513 = v_3488;
            }
            else
            {
                const float v_3490 = v_3345 + -0.5f;
                const float v_3491 = v_3490 * 2.0f;
                const uint v_3492 = (v_f2i_50483 >> 16u);
                const uint v_3493 = (v_3492 & 255u);
                const float v_3494 = (float)v_3493;
                const float v_3495 = v_3494 - v_3486;
                const float v_3496 = mad(v_3495, v_3491, v_3486);
                const uint v_3497 = (v_f2i_50483 >> 8u);
                const uint v_3498 = (v_3497 & 255u);
                const float v_3499 = (float)v_3498;
                const float v_3500 = v_3499 - v_3487;
                const float v_3501 = mad(v_3500, v_3491, v_3487);
                const uint v_3502 = (v_f2i_50483 & 255u);
                const float v_3503 = (float)v_3502;
                const float v_3504 = v_3503 - v_3485;
                const float v_3505 = mad(v_3504, v_3491, v_3485);
                v_3511 = v_3496;
                v_3512 = v_3501;
                v_3513 = v_3505;
            }
            const uint v_3515 = (v_3450 >> 24u);
            const uint v_3516 = (v_3515 & 255u);
            const float v_3517 = (float)v_3516;
            const float v_3518 = asfloat(0x3b808081u) * v_3517;
            const float v_3519 = v_3518 * v_3198;
            const float v_3521 = asfloat(0x3b808081u) * v_3512;
            const float v_3522 = v_3521 * v_3519;
            const float v_3523 = -v_3518;
            const float v_3524 = mad(v_3523, v_3198, 1.0f);
            const float v_3525 = mad(v_3524, v_3448, v_3522);
            const float v_3527 = asfloat(0x3b808081u) * v_3513;
            const float v_3528 = v_3519 * v_3527;
            const float v_3529 = mad(v_3524, v_3443, v_3528);
            const float v_3531 = asfloat(0x3b808081u) * v_3511;
            const float v_3532 = v_3531 * v_3519;
            const float v_3533 = mad(v_3524, v_3438, v_3532);
            const uint v_3544 = 2832u + v_2204;
            const uint v_3545 = v_3544 + v_shift_50356;
            const bool v_3546 = (v_3545 < v_shift_50356);
            const uint v_3547 = v_3546 ? v_3544 : v_3545;
            const uint v_3548 = min(v_3547, 0x7fffffc0u);
            const float3 v_3549 = v_raw_buf_50372.Load<float3>(v_3548);
            const float v_3550 = v_3549.y;
            const float v_3551 = v_3549.z;
            const float v_3552 = v_3549.x;
            const uint v_3553 = asuint(v_3552);
            const uint v_3554 = asuint(v_3550);
            const uint v_3555 = (v_3554 & 255u);
            const float v_3556 = (float)v_3555;
            const uint v_3557 = (v_3554 >> 8u);
            const uint v_3558 = (v_3557 & 255u);
            const float v_3559 = (float)v_3558;
            const uint v_3560 = (v_3554 >> 16u);
            const uint v_3561 = (v_3560 & 255u);
            const float v_3562 = (float)v_3561;
            float v_3585 = 0.0f;
            float v_3586 = 0.0f;
            float v_3587 = 0.0f;
            float v_3588 = 0.0f;
            float v_3589 = 0.0f;
            float v_3590 = 0.0f;
            float v_3591 = 0.0f;
            if (v_3346)
            {
                const uint v_3566 = (v_3553 & 255u);
                const float v_3567 = (float)v_3566;
                const float v_3568 = v_3556 - v_3567;
                const float v_3569 = v_3345 + v_3345;
                const float v_3570 = mad(v_3568, v_3569, v_3567);
                const uint v_3572 = (v_3553 >> 8u);
                const uint v_3573 = (v_3572 & 255u);
                const float v_3574 = (float)v_3573;
                const float v_3575 = v_3559 - v_3574;
                const float v_3576 = mad(v_3575, v_3569, v_3574);
                const uint v_3578 = (v_3553 >> 16u);
                const uint v_3579 = (v_3578 & 255u);
                const float v_3580 = (float)v_3579;
                const float v_3581 = v_3562 - v_3580;
                const float v_3582 = mad(v_3581, v_3569, v_3580);
                v_3585 = v_3569;
                v_3586 = v_3568;
                v_3587 = v_3575;
                v_3588 = v_3582;
                v_3589 = v_3576;
                v_3590 = v_3570;
                v_3591 = v_3581;
            }
            else
            {
                v_3585 = v_3345;
                v_3586 = v_3556;
                v_3587 = v_3559;
                v_3588 = v_3552;
                v_3589 = v_3550;
                v_3590 = v_3551;
                v_3591 = v_3562;
            }
            const uint v_f2i_50487 = asuint(v_3590);
            float v_3614 = 0.0f;
            float v_3615 = 0.0f;
            float v_3616 = 0.0f;
            if (v_3346)
            {
                v_3614 = v_3588;
                v_3615 = v_3589;
                v_3616 = v_3590;
            }
            else
            {
                const float v_3593 = v_3585 + -0.5f;
                const float v_3594 = v_3593 * 2.0f;
                const uint v_3595 = (v_f2i_50487 >> 16u);
                const uint v_3596 = (v_3595 & 255u);
                const float v_3597 = (float)v_3596;
                const float v_3598 = v_3597 - v_3591;
                const float v_3599 = mad(v_3598, v_3594, v_3591);
                const uint v_3600 = (v_f2i_50487 >> 8u);
                const uint v_3601 = (v_3600 & 255u);
                const float v_3602 = (float)v_3601;
                const float v_3603 = v_3602 - v_3587;
                const float v_3604 = mad(v_3603, v_3594, v_3587);
                const uint v_3605 = (v_f2i_50487 & 255u);
                const float v_3606 = (float)v_3605;
                const float v_3607 = v_3606 - v_3586;
                const float v_3608 = mad(v_3607, v_3594, v_3586);
                v_3614 = v_3599;
                v_3615 = v_3604;
                v_3616 = v_3608;
            }
            const uint v_3618 = (v_3554 >> 24u);
            const uint v_3619 = (v_3618 & 255u);
            const float v_3620 = (float)v_3619;
            const float v_3621 = asfloat(0x3b808081u) * v_3620;
            const float v_3622 = v_3621 * v_3200;
            const float v_3624 = asfloat(0x3b808081u) * v_3616;
            const float v_3625 = v_3622 * v_3624;
            const float v_3626 = -v_3621;
            const float v_3627 = mad(v_3626, v_3200, 1.0f);
            const float v_3628 = mad(v_3627, v_3529, v_3625);
            const float v_3630 = asfloat(0x3b808081u) * v_3615;
            const float v_3631 = v_3630 * v_3622;
            const float v_3632 = mad(v_3627, v_3525, v_3631);
            const float v_3634 = asfloat(0x3b808081u) * v_3614;
            const float v_3635 = v_3634 * v_3622;
            const float v_3636 = mad(v_3627, v_3533, v_3635);
            const uint v_3637 = asuint(v_3628);
            const uint v_3638 = asuint(v_3632);
            v_3642 = v_3637;
            v_3643 = v_3638;
            v_3644 = v_3622;
            v_3645 = v_3636;
            v_3646 = v_3524;
        }
        else
        {
            v_3642 = v_2204;
            v_3643 = v_3301;
            v_3644 = v_3293;
            v_3645 = v_3326;
            v_3646 = 0.0f;
        }
        uint v_3677 = 0u;
        uint v_3678 = 0u;
        float v_3679 = 0.0f;
        if (v_3329)
        {
            v_3677 = v_3642;
            v_3678 = v_3643;
            v_3679 = v_3645;
        }
        else
        {
            const float v_3648 = v_2404 + v_2404;
            const float v_3649 = v_3229 ? v_3648 : v_3644;
            const float v_3651 = v_3649 * v_3198;
            const float v_3652 = 1.0f - v_3198;
            const float v_3653 = v_3229 ? v_3651 : v_3652;
            const float v_3654 = 1.0f - v_2404;
            const float v_3655 = v_3654 * 2.0f;
            const float v_3656 = v_3229 ? v_3648 : v_3655;
            const float v_3657 = -v_3656;
            const float v_3658 = mad(v_3657, v_3653, 1.0f);
            const float v_3659 = v_3229 ? v_3651 : v_3658;
            const float v_3661 = v_3649 * v_3199;
            const float v_3662 = 1.0f - v_3199;
            const float v_3663 = v_3229 ? v_3661 : v_3662;
            const float v_3664 = mad(v_3657, v_3663, 1.0f);
            const float v_3665 = v_3229 ? v_3661 : v_3664;
            const float v_3667 = v_3649 * v_3200;
            const float v_3668 = 1.0f - v_3200;
            const float v_3669 = v_3229 ? v_3667 : v_3668;
            const float v_3670 = mad(v_3657, v_3669, 1.0f);
            const float v_3671 = v_3229 ? v_3667 : v_3670;
            const uint v_3672 = asuint(v_3659);
            const uint v_3673 = asuint(v_3665);
            v_3677 = v_3672;
            v_3678 = v_3673;
            v_3679 = v_3671;
        }
        const uint v_3690 = 924u + v_2204;
        const uint v_3691 = v_3690 + v_shift_50356;
        const bool v_3692 = (v_3691 < v_shift_50356);
        const uint v_3693 = v_3692 ? v_3690 : v_3691;
        const uint v_3694 = min(v_3693, 0x7fffffc0u);
        const float v_3695 = v_raw_buf_50372.Load<float>(v_3694);
        const float v_3696 = v_3695;
        const float v_3698 = v_3696 * v_3201;
        const float v_3699 = -v_3696;
        const float v_3700 = mad(v_3699, v_3201, 1.0f);
        const float v_3701 = saturate(v_3700);
        const float v_3702 = asfloat(v_3677);
        const float v_3703 = saturate(v_3698);
        const float v_3704 = v_3703 * v_3702;
        const float v_3705 = mad(v_3701, v_3300, v_3704);
        const float v_3706 = asfloat(v_3678);
        const float v_3707 = v_3703 * v_3706;
        const float v_3708 = mad(v_3701, v_3304, v_3707);
        const float v_3710 = v_3703 * v_3679;
        const float v_3711 = mad(v_3701, v_3307, v_3710);
        v_4196 = v_3708;
        v_4197 = v_3711;
        v_4198 = v_3705;
        v_4199 = v_3646;
        v_4200 = 0.0f;
    }
    const uint v_4211 = 2448u + v_2204;
    const uint v_4212 = v_4211 + v_shift_50356;
    const bool v_4213 = (v_4212 < v_shift_50356);
    const uint v_4214 = v_4213 ? v_4211 : v_4212;
    const uint v_4215 = min(v_4214, 0x7fffffc0u);
    const float3 v_4216 = v_raw_buf_50372.Load<float3>(v_4215);
    const float v_4217 = v_4216.y;
    const float v_4218 = v_4216.z;
    const float v_4219 = v_4216.x;
    const uint v_4220 = asuint(v_4217);
    const bool v_4221 = (0u != v_4220);
    const bool v_4222 = (v_3227 > 0.0f);
    const bool v_4223 = !v_4222;
    const bool v_4224 = v_4221 ? v_4223 : true;
    float v_5208 = 0.0f;
    float v_5209 = 0.0f;
    float v_5210 = 0.0f;
    if (v_4224)
    {
        v_5208 = v_4196;
        v_5209 = v_4197;
        v_5210 = v_4198;
    }
    else
    {
        const uint v_4226 = (v_4220 & 255u);
        const float v_4227 = (float)v_4226;
        const uint v_4228 = (v_4220 >> 8u);
        const uint v_4229 = (v_4228 & 255u);
        const float v_4230 = (float)v_4229;
        const uint v_4231 = (v_4220 >> 16u);
        const uint v_4232 = (v_4231 & 255u);
        const float v_4233 = (float)v_4232;
        const uint v_4234 = asuint(v_4219);
        float v_4257 = 0.0f;
        float v_4258 = 0.0f;
        float v_4259 = 0.0f;
        float v_4260 = 0.0f;
        float v_4261 = 0.0f;
        float v_4262 = 0.0f;
        if (v_3229)
        {
            const uint v_4238 = (v_4234 & 255u);
            const float v_4239 = (float)v_4238;
            const float v_4240 = v_4227 - v_4239;
            const float v_4241 = v_2404 + v_2404;
            const float v_4242 = mad(v_4240, v_4241, v_4239);
            const uint v_4244 = (v_4234 >> 8u);
            const uint v_4245 = (v_4244 & 255u);
            const float v_4246 = (float)v_4245;
            const float v_4247 = v_4230 - v_4246;
            const float v_4248 = mad(v_4247, v_4241, v_4246);
            const uint v_4250 = (v_4234 >> 16u);
            const uint v_4251 = (v_4250 & 255u);
            const float v_4252 = (float)v_4251;
            const float v_4253 = v_4233 - v_4252;
            const float v_4254 = mad(v_4253, v_4241, v_4252);
            v_4257 = v_4240;
            v_4258 = v_4247;
            v_4259 = v_4253;
            v_4260 = v_4254;
            v_4261 = v_4248;
            v_4262 = v_4242;
        }
        else
        {
            v_4257 = v_4227;
            v_4258 = v_4230;
            v_4259 = v_4233;
            v_4260 = v_4219;
            v_4261 = v_4217;
            v_4262 = v_4218;
        }
        const uint v_f2i_50509 = asuint(v_4262);
        float v_4285 = 0.0f;
        float v_4286 = 0.0f;
        float v_4287 = 0.0f;
        if (v_3229)
        {
            v_4285 = v_4260;
            v_4286 = v_4261;
            v_4287 = v_4262;
        }
        else
        {
            const float v_4264 = v_2404 + -0.5f;
            const float v_4265 = v_4264 * 2.0f;
            const uint v_4266 = (v_f2i_50509 >> 16u);
            const uint v_4267 = (v_4266 & 255u);
            const float v_4268 = (float)v_4267;
            const float v_4269 = v_4268 - v_4259;
            const float v_4270 = mad(v_4269, v_4265, v_4259);
            const uint v_4271 = (v_f2i_50509 >> 8u);
            const uint v_4272 = (v_4271 & 255u);
            const float v_4273 = (float)v_4272;
            const float v_4274 = v_4273 - v_4258;
            const float v_4275 = mad(v_4274, v_4265, v_4258);
            const uint v_4276 = (v_f2i_50509 & 255u);
            const float v_4277 = (float)v_4276;
            const float v_4278 = v_4277 - v_4257;
            const float v_4279 = mad(v_4278, v_4265, v_4257);
            v_4285 = v_4270;
            v_4286 = v_4275;
            v_4287 = v_4279;
        }
        const float v_4289 = asfloat(0x3b808081u) * v_4287;
        const uint v_4290 = (v_4220 >> 24u);
        const uint v_4291 = (v_4290 & 255u);
        const float v_4292 = (float)v_4291;
        const float v_4293 = asfloat(0x3b808081u) * v_4292;
        const float v_4294 = mad(asfloat(0xbb808081u), v_4292, 1.0f);
        const float v_4295 = v_4294 * v_2404;
        const float v_4296 = mad(v_4289, v_4293, v_4295);
        const float v_4298 = asfloat(0x3b808081u) * v_4286;
        const float v_4299 = mad(v_4298, v_4293, v_4295);
        const float v_4301 = asfloat(0x3b808081u) * v_4285;
        const float v_4302 = mad(v_4301, v_4293, v_4295);
        float v_5190 = 0.0f;
        float v_5191 = 0.0f;
        float v_5192 = 0.0f;
        if (v_2408)
        {
            const uint v_4716 = 796u + v_2204;
            const uint v_4717 = v_4716 + v_shift_50356;
            const bool v_4718 = (v_4717 < v_shift_50356);
            const uint v_4719 = v_4718 ? v_4716 : v_4717;
            const uint v_4720 = min(v_4719, 0x7fffffc0u);
            const uint v_4721 = v_raw_buf_50372.Load(v_4720);
            const uint v_4722 = v_4721;
            const uint v_4723 = 1052u + v_2204;
            const uint v_4724 = v_4723 + v_shift_50356;
            const bool v_4725 = (v_4724 < v_shift_50356);
            const uint v_4726 = v_4725 ? v_4723 : v_4724;
            const uint v_4727 = min(v_4726, 0x7fffffc0u);
            const uint v_4728 = v_raw_buf_50372.Load(v_4727);
            const uint v_4729 = v_4728;
            const uint v_4730 = 1308u + v_2204;
            const uint v_4731 = v_4730 + v_shift_50356;
            const bool v_4732 = (v_4731 < v_shift_50356);
            const uint v_4733 = v_4732 ? v_4730 : v_4731;
            const uint v_4734 = min(v_4733, 0x7fffffc0u);
            const uint v_4735 = v_raw_buf_50372.Load(v_4734);
            const uint v_4736 = v_4735;
            const uint v_4737 = 1564u + v_2204;
            const uint v_4738 = v_4737 + v_shift_50356;
            const bool v_4739 = (v_4738 < v_shift_50356);
            const uint v_4740 = v_4739 ? v_4737 : v_4738;
            const uint v_4741 = min(v_4740, 0x7fffffc0u);
            const uint v_4742 = v_raw_buf_50372.Load(v_4741);
            const uint v_4743 = v_4742;
            const uint v_4744 = 3088u + v_2204;
            const uint v_4745 = v_4744 + v_shift_50356;
            const bool v_4746 = (v_4745 < v_shift_50356);
            const uint v_4747 = v_4746 ? v_4744 : v_4745;
            const uint v_4748 = min(v_4747, 0x7fffffc0u);
            const float3 v_4749 = v_raw_buf_50372.Load<float3>(v_4748);
            const float v_4750 = v_4749.y;
            const float v_4751 = v_4749.z;
            const float v_4752 = v_4749.x;
            const uint v_4753 = 924u + v_2204;
            const uint v_4754 = v_4753 + v_shift_50356;
            const bool v_4755 = (v_4754 < v_shift_50356);
            const uint v_4756 = v_4755 ? v_4753 : v_4754;
            const uint v_4757 = min(v_4756, 0x7fffffc0u);
            const float v_4758 = v_raw_buf_50372.Load<float>(v_4757);
            const float v_4759 = v_4758;
            const uint v_4760 = 1180u + v_2204;
            const uint v_4761 = v_4760 + v_shift_50356;
            const bool v_4762 = (v_4761 < v_shift_50356);
            const uint v_4763 = v_4762 ? v_4760 : v_4761;
            const uint v_4764 = min(v_4763, 0x7fffffc0u);
            const float v_4765 = v_raw_buf_50372.Load<float>(v_4764);
            const float v_4766 = v_4765;
            const uint v_4767 = 1436u + v_2204;
            const uint v_4768 = v_4767 + v_shift_50356;
            const bool v_4769 = (v_4768 < v_shift_50356);
            const uint v_4770 = v_4769 ? v_4767 : v_4768;
            const uint v_4771 = min(v_4770, 0x7fffffc0u);
            const float v_4772 = v_raw_buf_50372.Load<float>(v_4771);
            const float v_4773 = v_4772;
            const uint v_4774 = 1692u + v_2204;
            const uint v_4775 = v_4774 + v_shift_50356;
            const bool v_4776 = (v_4775 < v_shift_50356);
            const uint v_4777 = v_4776 ? v_4774 : v_4775;
            const uint v_4778 = min(v_4777, 0x7fffffc0u);
            const float v_4779 = v_raw_buf_50372.Load<float>(v_4778);
            const float v_4780 = v_4779;
            const uint v_4781 = 3216u + v_2204;
            const uint v_4782 = v_4781 + v_shift_50356;
            const bool v_4783 = (v_4782 < v_shift_50356);
            const uint v_4784 = v_4783 ? v_4781 : v_4782;
            const uint v_4785 = min(v_4784, 0x7fffffc0u);
            const float3 v_4786 = v_raw_buf_50372.Load<float3>(v_4785);
            const float v_4787 = v_4786.y;
            const float v_4788 = v_4786.z;
            const float v_4789 = v_4786.x;
            const uint v_4790 = 3344u + v_2204;
            const uint v_4791 = v_4790 + v_shift_50356;
            const bool v_4792 = (v_4791 < v_shift_50356);
            const uint v_4793 = v_4792 ? v_4790 : v_4791;
            const uint v_4794 = min(v_4793, 0x7fffffc0u);
            const float3 v_4795 = v_raw_buf_50372.Load<float3>(v_4794);
            const float v_4796 = v_4795.y;
            const float v_4797 = v_4795.z;
            const float v_4798 = v_4795.x;
            const uint v_4799 = 3472u + v_2204;
            const uint v_4800 = v_4799 + v_shift_50356;
            const bool v_4801 = (v_4800 < v_shift_50356);
            const uint v_4802 = v_4801 ? v_4799 : v_4800;
            const uint v_4803 = min(v_4802, 0x7fffffc0u);
            const float3 v_4804 = v_raw_buf_50372.Load<float3>(v_4803);
            const float v_4805 = v_4804.y;
            const float v_4806 = v_4804.z;
            const float v_4807 = v_4804.x;
            const bool v_4808 = (v_3227 > 0.0f);
            const bool v_4809 = (v_4221 && v_4808);
            const uint v_4811 = (v_4722 >> 2u);
            const uint v_4812 = (1u & v_4811);
            const bool v_4813 = (1u == v_4812);
            const bool v_4814 = (v_4813 && v_4809);
            const float v_4815 = v_4814 ? 1.0f : 0.0f;
            const float v_4817 = mad(v_4815, -2.0f, 1.0f);
            const float v_4819 = mad(v_4817, v_3198, v_4815);
            const uint v_4821 = (v_4729 >> 2u);
            const uint v_4822 = (1u & v_4821);
            const bool v_4823 = (1u == v_4822);
            const bool v_4824 = (v_4823 && v_4809);
            const float v_4825 = v_4824 ? 1.0f : 0.0f;
            const float v_4827 = mad(v_4825, -2.0f, 1.0f);
            const float v_4829 = mad(v_4827, v_3199, v_4825);
            const uint v_4831 = (v_4736 >> 2u);
            const uint v_4832 = (1u & v_4831);
            const bool v_4833 = (1u == v_4832);
            const bool v_4834 = (v_4833 && v_4809);
            const float v_4835 = v_4834 ? 1.0f : 0.0f;
            const float v_4837 = mad(v_4835, -2.0f, 1.0f);
            const float v_4839 = mad(v_4837, v_3200, v_4835);
            const float v_4840 = v_4829 * v_4766;
            const float v_4841 = v_4839 * v_4773;
            const uint v_4843 = (v_4743 >> 2u);
            const uint v_4844 = (1u & v_4843);
            const bool v_4845 = (1u == v_4844);
            const bool v_4846 = (v_4845 && v_4809);
            const float v_4847 = v_4846 ? 1.0f : 0.0f;
            const float v_4849 = mad(v_4847, -2.0f, 1.0f);
            const float v_4851 = mad(v_4849, v_3201, v_4847);
            const float v_4852 = v_4819 * v_4759;
            const uint v_4853 = asuint(v_4752);
            const uint v_4854 = asuint(v_4750);
            const uint v_4855 = (v_4854 & 255u);
            const float v_4856 = (float)v_4855;
            const uint v_4857 = (v_4854 >> 8u);
            const uint v_4858 = (v_4857 & 255u);
            const float v_4859 = (float)v_4858;
            const uint v_4860 = (v_4854 >> 16u);
            const uint v_4861 = (v_4860 & 255u);
            const float v_4862 = (float)v_4861;
            const float v_4863 = v_4851 * v_4780;
            float v_4887 = 0.0f;
            float v_4888 = 0.0f;
            float v_4889 = 0.0f;
            float v_4890 = 0.0f;
            float v_4891 = 0.0f;
            float v_4892 = 0.0f;
            if (v_3229)
            {
                const uint v_4868 = (v_4853 & 255u);
                const float v_4869 = (float)v_4868;
                const float v_4870 = v_4856 - v_4869;
                const float v_4871 = v_2404 + v_2404;
                const float v_4872 = mad(v_4870, v_4871, v_4869);
                const uint v_4874 = (v_4853 >> 8u);
                const uint v_4875 = (v_4874 & 255u);
                const float v_4876 = (float)v_4875;
                const float v_4877 = v_4859 - v_4876;
                const float v_4878 = mad(v_4877, v_4871, v_4876);
                const uint v_4880 = (v_4853 >> 16u);
                const uint v_4881 = (v_4880 & 255u);
                const float v_4882 = (float)v_4881;
                const float v_4883 = v_4862 - v_4882;
                const float v_4884 = mad(v_4883, v_4871, v_4882);
                v_4887 = v_4884;
                v_4888 = v_4878;
                v_4889 = v_4870;
                v_4890 = v_4877;
                v_4891 = v_4883;
                v_4892 = v_4872;
            }
            else
            {
                v_4887 = v_4752;
                v_4888 = v_4751;
                v_4889 = v_4856;
                v_4890 = v_4859;
                v_4891 = v_4862;
                v_4892 = v_4851;
            }
            const uint v_f2i_50521 = asuint(v_4888);
            float v_4915 = 0.0f;
            float v_4916 = 0.0f;
            float v_4917 = 0.0f;
            if (v_3229)
            {
                v_4915 = v_4887;
                v_4916 = v_4888;
                v_4917 = v_4892;
            }
            else
            {
                const float v_4894 = v_2404 + -0.5f;
                const float v_4895 = v_4894 * 2.0f;
                const uint v_4896 = (v_f2i_50521 >> 16u);
                const uint v_4897 = (v_4896 & 255u);
                const float v_4898 = (float)v_4897;
                const float v_4899 = v_4898 - v_4891;
                const float v_4900 = mad(v_4899, v_4895, v_4891);
                const uint v_4901 = (v_f2i_50521 >> 8u);
                const uint v_4902 = (v_4901 & 255u);
                const float v_4903 = (float)v_4902;
                const float v_4904 = v_4903 - v_4890;
                const float v_4905 = mad(v_4904, v_4895, v_4890);
                const uint v_4906 = (v_f2i_50521 & 255u);
                const float v_4907 = (float)v_4906;
                const float v_4908 = v_4907 - v_4889;
                const float v_4909 = mad(v_4908, v_4895, v_4889);
                v_4915 = v_4900;
                v_4916 = v_4905;
                v_4917 = v_4909;
            }
            const uint v_4918 = (v_4854 >> 24u);
            const uint v_4919 = (v_4918 & 255u);
            const float v_4920 = (float)v_4919;
            const float v_4921 = asfloat(0x3b808081u) * v_4920;
            const float v_4922 = v_4852 * v_4921;
            const float v_4924 = asfloat(0x3b808081u) * v_4915;
            const float v_4925 = v_4924 * v_4922;
            const float v_4926 = -v_4852;
            const float v_4927 = mad(v_4926, v_4921, 1.0f);
            const float v_4928 = mad(v_4927, v_4302, v_4925);
            const float v_4930 = asfloat(0x3b808081u) * v_4917;
            const float v_4931 = v_4922 * v_4930;
            const float v_4932 = mad(v_4927, v_4296, v_4931);
            const uint v_4933 = asuint(v_4787);
            const uint v_4934 = (v_4933 & 255u);
            const float v_4935 = (float)v_4934;
            const uint v_4936 = (v_4933 >> 8u);
            const uint v_4937 = (v_4936 & 255u);
            const float v_4938 = (float)v_4937;
            const uint v_4939 = (v_4933 >> 16u);
            const uint v_4940 = (v_4939 & 255u);
            const float v_4941 = (float)v_4940;
            const float v_4943 = asfloat(0x3b808081u) * v_4916;
            const float v_4944 = v_4943 * v_4922;
            const float v_4945 = mad(v_4927, v_4299, v_4944);
            float v_4972 = 0.0f;
            float v_4973 = 0.0f;
            float v_4974 = 0.0f;
            float v_4975 = 0.0f;
            float v_4976 = 0.0f;
            float v_4977 = 0.0f;
            if (v_3229)
            {
                const uint v_4951 = asuint(v_4789);
                const uint v_4952 = (v_4951 >> 8u);
                const uint v_4953 = (v_4952 & 255u);
                const float v_4954 = (float)v_4953;
                const float v_4955 = v_4938 - v_4954;
                const float v_4956 = v_2404 + v_2404;
                const float v_4957 = mad(v_4955, v_4956, v_4954);
                const uint v_4958 = (v_4951 & 255u);
                const float v_4959 = (float)v_4958;
                const float v_4960 = v_4935 - v_4959;
                const float v_4962 = mad(v_4960, v_4956, v_4959);
                const uint v_4965 = (v_4951 >> 16u);
                const uint v_4966 = (v_4965 & 255u);
                const float v_4967 = (float)v_4966;
                const float v_4968 = v_4941 - v_4967;
                const float v_4969 = mad(v_4968, v_4956, v_4967);
                v_4972 = v_4969;
                v_4973 = v_4957;
                v_4974 = v_4962;
                v_4975 = v_4960;
                v_4976 = v_4955;
                v_4977 = v_4968;
            }
            else
            {
                v_4972 = v_4299;
                v_4973 = v_4296;
                v_4974 = v_4787;
                v_4975 = v_4788;
                v_4976 = v_4935;
                v_4977 = v_4938;
            }
            const uint v_f2i_50526 = asuint(v_4975);
            float v_5000 = 0.0f;
            float v_5001 = 0.0f;
            float v_5002 = 0.0f;
            if (v_3229)
            {
                v_5000 = v_4972;
                v_5001 = v_4973;
                v_5002 = v_4974;
            }
            else
            {
                const float v_4979 = v_2404 + -0.5f;
                const float v_4980 = v_4979 * 2.0f;
                const uint v_4981 = (v_f2i_50526 >> 16u);
                const uint v_4982 = (v_4981 & 255u);
                const float v_4983 = (float)v_4982;
                const float v_4984 = v_4983 - v_4941;
                const float v_4985 = mad(v_4984, v_4980, v_4941);
                const uint v_4986 = (v_f2i_50526 >> 8u);
                const uint v_4987 = (v_4986 & 255u);
                const float v_4988 = (float)v_4987;
                const float v_4989 = v_4988 - v_4977;
                const float v_4990 = mad(v_4989, v_4980, v_4977);
                const uint v_4991 = (v_f2i_50526 & 255u);
                const float v_4992 = (float)v_4991;
                const float v_4993 = v_4992 - v_4976;
                const float v_4994 = mad(v_4993, v_4980, v_4976);
                v_5000 = v_4985;
                v_5001 = v_4990;
                v_5002 = v_4994;
            }
            const uint v_5003 = (v_4933 >> 24u);
            const uint v_5004 = (v_5003 & 255u);
            const float v_5005 = (float)v_5004;
            const float v_5006 = asfloat(0x3b808081u) * v_5005;
            const float v_5007 = v_4840 * v_5006;
            const float v_5009 = asfloat(0x3b808081u) * v_5002;
            const float v_5010 = v_5007 * v_5009;
            const float v_5011 = -v_4840;
            const float v_5012 = mad(v_5011, v_5006, 1.0f);
            const float v_5013 = mad(v_5012, v_4932, v_5010);
            const float v_5015 = asfloat(0x3b808081u) * v_5001;
            const float v_5016 = v_5015 * v_5007;
            const float v_5017 = mad(v_5012, v_4945, v_5016);
            const float v_5019 = asfloat(0x3b808081u) * v_5000;
            const float v_5020 = v_5019 * v_5007;
            const float v_5021 = mad(v_5012, v_4928, v_5020);
            const uint v_5022 = asuint(v_4796);
            const uint v_5023 = (v_5022 & 255u);
            const float v_5024 = (float)v_5023;
            const uint v_5025 = (v_5022 >> 8u);
            const uint v_5026 = (v_5025 & 255u);
            const float v_5027 = (float)v_5026;
            const uint v_5028 = (v_5022 >> 16u);
            const uint v_5029 = (v_5028 & 255u);
            const float v_5030 = (float)v_5029;
            const uint v_5031 = asuint(v_4798);
            float v_5054 = 0.0f;
            float v_5055 = 0.0f;
            float v_5056 = 0.0f;
            float v_5057 = 0.0f;
            float v_5058 = 0.0f;
            float v_5059 = 0.0f;
            if (v_3229)
            {
                const uint v_5035 = (v_5031 & 255u);
                const float v_5036 = (float)v_5035;
                const float v_5037 = v_5024 - v_5036;
                const float v_5038 = v_2404 + v_2404;
                const float v_5039 = mad(v_5037, v_5038, v_5036);
                const uint v_5041 = (v_5031 >> 8u);
                const uint v_5042 = (v_5041 & 255u);
                const float v_5043 = (float)v_5042;
                const float v_5044 = v_5027 - v_5043;
                const float v_5045 = mad(v_5044, v_5038, v_5043);
                const uint v_5047 = (v_5031 >> 16u);
                const uint v_5048 = (v_5047 & 255u);
                const float v_5049 = (float)v_5048;
                const float v_5050 = v_5030 - v_5049;
                const float v_5051 = mad(v_5050, v_5038, v_5049);
                v_5054 = v_5037;
                v_5055 = v_5051;
                v_5056 = v_5045;
                v_5057 = v_5039;
                v_5058 = v_5044;
                v_5059 = v_5050;
            }
            else
            {
                v_5054 = v_5024;
                v_5055 = v_4798;
                v_5056 = v_4796;
                v_5057 = v_4797;
                v_5058 = v_5027;
                v_5059 = v_5030;
            }
            const uint v_f2i_50529 = asuint(v_5057);
            float v_5082 = 0.0f;
            float v_5083 = 0.0f;
            float v_5084 = 0.0f;
            if (v_3229)
            {
                v_5082 = v_5055;
                v_5083 = v_5056;
                v_5084 = v_5057;
            }
            else
            {
                const float v_5061 = v_2404 + -0.5f;
                const float v_5062 = v_5061 * 2.0f;
                const uint v_5063 = (v_f2i_50529 >> 16u);
                const uint v_5064 = (v_5063 & 255u);
                const float v_5065 = (float)v_5064;
                const float v_5066 = v_5065 - v_5059;
                const float v_5067 = mad(v_5066, v_5062, v_5059);
                const uint v_5068 = (v_f2i_50529 >> 8u);
                const uint v_5069 = (v_5068 & 255u);
                const float v_5070 = (float)v_5069;
                const float v_5071 = v_5070 - v_5058;
                const float v_5072 = mad(v_5071, v_5062, v_5058);
                const uint v_5073 = (v_f2i_50529 & 255u);
                const float v_5074 = (float)v_5073;
                const float v_5075 = v_5074 - v_5054;
                const float v_5076 = mad(v_5075, v_5062, v_5054);
                v_5082 = v_5067;
                v_5083 = v_5072;
                v_5084 = v_5076;
            }
            const uint v_5085 = (v_5022 >> 24u);
            const uint v_5086 = (v_5085 & 255u);
            const float v_5087 = (float)v_5086;
            const float v_5088 = asfloat(0x3b808081u) * v_5087;
            const float v_5089 = v_4841 * v_5088;
            const float v_5091 = asfloat(0x3b808081u) * v_5084;
            const float v_5092 = v_5089 * v_5091;
            const float v_5093 = -v_4841;
            const float v_5094 = mad(v_5093, v_5088, 1.0f);
            const float v_5095 = mad(v_5094, v_5013, v_5092);
            const float v_5097 = asfloat(0x3b808081u) * v_5083;
            const float v_5098 = v_5097 * v_5089;
            const float v_5099 = mad(v_5094, v_5017, v_5098);
            const uint v_5100 = asuint(v_4805);
            const uint v_5101 = (v_5100 & 255u);
            const float v_5102 = (float)v_5101;
            const uint v_5103 = (v_5100 >> 8u);
            const uint v_5104 = (v_5103 & 255u);
            const float v_5105 = (float)v_5104;
            const uint v_5106 = (v_5100 >> 16u);
            const uint v_5107 = (v_5106 & 255u);
            const float v_5108 = (float)v_5107;
            const float v_5110 = asfloat(0x3b808081u) * v_5082;
            const float v_5111 = v_5110 * v_5089;
            const float v_5112 = mad(v_5094, v_5021, v_5111);
            float v_5139 = 0.0f;
            float v_5140 = 0.0f;
            float v_5141 = 0.0f;
            float v_5142 = 0.0f;
            float v_5143 = 0.0f;
            float v_5144 = 0.0f;
            if (v_3229)
            {
                const uint v_5118 = asuint(v_4807);
                const uint v_5119 = (v_5118 & 255u);
                const float v_5120 = (float)v_5119;
                const float v_5121 = v_5102 - v_5120;
                const float v_5122 = v_2404 + v_2404;
                const float v_5123 = mad(v_5121, v_5122, v_5120);
                const uint v_5124 = (v_5118 >> 8u);
                const uint v_5125 = (v_5124 & 255u);
                const float v_5126 = (float)v_5125;
                const float v_5127 = v_5105 - v_5126;
                const float v_5129 = mad(v_5127, v_5122, v_5126);
                const uint v_5132 = (v_5118 >> 16u);
                const uint v_5133 = (v_5132 & 255u);
                const float v_5134 = (float)v_5133;
                const float v_5135 = v_5108 - v_5134;
                const float v_5136 = mad(v_5135, v_5122, v_5134);
                v_5139 = v_5122;
                v_5140 = v_5136;
                v_5141 = v_5129;
                v_5142 = v_5123;
                v_5143 = v_5127;
                v_5144 = v_5135;
            }
            else
            {
                v_5139 = v_2404;
                v_5140 = v_5017;
                v_5141 = v_5021;
                v_5142 = v_4805;
                v_5143 = v_4806;
                v_5144 = v_5102;
            }
            const uint v_f2i_50533 = asuint(v_5143);
            float v_5167 = 0.0f;
            float v_5168 = 0.0f;
            float v_5169 = 0.0f;
            if (v_3229)
            {
                v_5167 = v_5140;
                v_5168 = v_5141;
                v_5169 = v_5142;
            }
            else
            {
                const float v_5146 = v_5139 + -0.5f;
                const float v_5147 = v_5146 * 2.0f;
                const uint v_5148 = (v_f2i_50533 >> 16u);
                const uint v_5149 = (v_5148 & 255u);
                const float v_5150 = (float)v_5149;
                const float v_5151 = v_5150 - v_5108;
                const float v_5152 = mad(v_5151, v_5147, v_5108);
                const uint v_5153 = (v_f2i_50533 >> 8u);
                const uint v_5154 = (v_5153 & 255u);
                const float v_5155 = (float)v_5154;
                const float v_5156 = v_5155 - v_5105;
                const float v_5157 = mad(v_5156, v_5147, v_5105);
                const uint v_5158 = (v_f2i_50533 & 255u);
                const float v_5159 = (float)v_5158;
                const float v_5160 = v_5159 - v_5144;
                const float v_5161 = mad(v_5160, v_5147, v_5144);
                v_5167 = v_5152;
                v_5168 = v_5157;
                v_5169 = v_5161;
            }
            const uint v_5170 = (v_5100 >> 24u);
            const uint v_5171 = (v_5170 & 255u);
            const float v_5172 = (float)v_5171;
            const float v_5173 = asfloat(0x3b808081u) * v_5172;
            const float v_5174 = v_4863 * v_5173;
            const float v_5176 = asfloat(0x3b808081u) * v_5169;
            const float v_5177 = v_5174 * v_5176;
            const float v_5178 = -v_4863;
            const float v_5179 = mad(v_5178, v_5173, 1.0f);
            const float v_5180 = mad(v_5179, v_5095, v_5177);
            const float v_5182 = asfloat(0x3b808081u) * v_5168;
            const float v_5183 = v_5182 * v_5174;
            const float v_5184 = mad(v_5179, v_5099, v_5183);
            const float v_5186 = asfloat(0x3b808081u) * v_5167;
            const float v_5187 = v_5186 * v_5174;
            const float v_5188 = mad(v_5179, v_5112, v_5187);
            v_5190 = v_5180;
            v_5191 = v_5184;
            v_5192 = v_5188;
        }
        else
        {
            const uint v_4314 = 3088u + v_2204;
            const uint v_4315 = v_4314 + v_shift_50356;
            const bool v_4316 = (v_4315 < v_shift_50356);
            const uint v_4317 = v_4316 ? v_4314 : v_4315;
            const uint v_4318 = min(v_4317, 0x7fffffc0u);
            const float3 v_4319 = v_raw_buf_50372.Load<float3>(v_4318);
            const float v_4320 = v_4319.y;
            const float v_4321 = v_4319.z;
            const float v_4322 = v_4319.x;
            const uint v_4323 = asuint(v_4322);
            const uint v_4324 = asuint(v_4320);
            const bool v_4325 = (0x00ffffffu < v_4324);
            float v_4634 = 0.0f;
            uint v_4635 = 0u;
            float v_4636 = 0.0f;
            if (v_4325)
            {
                const float v_4330 = v_3199 + v_3199;
                const float v_4331 = asfloat(v_2204);
                const float v_4332 = v_3229 ? v_4330 : v_4331;
                const float v_4333 = v_2404 * v_4332;
                const float v_4334 = 1.0f - v_3199;
                const float v_4335 = v_3229 ? v_4333 : v_4334;
                const float v_4336 = 1.0f - v_2404;
                const float v_4337 = v_3229 ? v_2404 : v_4336;
                const float v_4338 = -2.0f * v_4337;
                const float v_4339 = v_3229 ? v_2404 : v_4338;
                const float v_4340 = mad(v_4339, v_4335, 1.0f);
                const float v_4341 = v_3229 ? v_4333 : v_4340;
                const bool v_4342 = (0.5f > v_4341);
                const uint v_4343 = (v_4324 & 255u);
                const float v_4344 = (float)v_4343;
                const uint v_4345 = (v_4324 >> 8u);
                const uint v_4346 = (v_4345 & 255u);
                const float v_4347 = (float)v_4346;
                const uint v_4348 = (v_4324 >> 16u);
                const uint v_4349 = (v_4348 & 255u);
                const float v_4350 = (float)v_4349;
                float v_4373 = 0.0f;
                float v_4374 = 0.0f;
                float v_4375 = 0.0f;
                float v_4376 = 0.0f;
                float v_4377 = 0.0f;
                float v_4378 = 0.0f;
                if (v_4342)
                {
                    const uint v_4354 = (v_4323 & 255u);
                    const float v_4355 = (float)v_4354;
                    const float v_4356 = v_4344 - v_4355;
                    const float v_4357 = v_4341 + v_4341;
                    const float v_4358 = mad(v_4356, v_4357, v_4355);
                    const uint v_4360 = (v_4323 >> 8u);
                    const uint v_4361 = (v_4360 & 255u);
                    const float v_4362 = (float)v_4361;
                    const float v_4363 = v_4347 - v_4362;
                    const float v_4364 = mad(v_4363, v_4357, v_4362);
                    const uint v_4366 = (v_4323 >> 16u);
                    const uint v_4367 = (v_4366 & 255u);
                    const float v_4368 = (float)v_4367;
                    const float v_4369 = v_4350 - v_4368;
                    const float v_4370 = mad(v_4369, v_4357, v_4368);
                    v_4373 = v_4370;
                    v_4374 = v_4364;
                    v_4375 = v_4358;
                    v_4376 = v_4356;
                    v_4377 = v_4363;
                    v_4378 = v_4369;
                }
                else
                {
                    v_4373 = v_4322;
                    v_4374 = v_4320;
                    v_4375 = v_4321;
                    v_4376 = v_4344;
                    v_4377 = v_4347;
                    v_4378 = v_4350;
                }
                const uint v_f2i_50512 = asuint(v_4375);
                float v_4401 = 0.0f;
                float v_4402 = 0.0f;
                float v_4403 = 0.0f;
                if (v_4342)
                {
                    v_4401 = v_4373;
                    v_4402 = v_4374;
                    v_4403 = v_4375;
                }
                else
                {
                    const float v_4380 = v_4341 + -0.5f;
                    const float v_4381 = v_4380 * 2.0f;
                    const uint v_4382 = (v_f2i_50512 >> 16u);
                    const uint v_4383 = (v_4382 & 255u);
                    const float v_4384 = (float)v_4383;
                    const float v_4385 = v_4384 - v_4378;
                    const float v_4386 = mad(v_4385, v_4381, v_4378);
                    const uint v_4387 = (v_f2i_50512 >> 8u);
                    const uint v_4388 = (v_4387 & 255u);
                    const float v_4389 = (float)v_4388;
                    const float v_4390 = v_4389 - v_4377;
                    const float v_4391 = mad(v_4390, v_4381, v_4377);
                    const uint v_4392 = (v_f2i_50512 & 255u);
                    const float v_4393 = (float)v_4392;
                    const float v_4394 = v_4393 - v_4376;
                    const float v_4395 = mad(v_4394, v_4381, v_4376);
                    v_4401 = v_4386;
                    v_4402 = v_4391;
                    v_4403 = v_4395;
                }
                const uint v_4414 = 3216u + v_2204;
                const uint v_4415 = v_4414 + v_shift_50356;
                const bool v_4416 = (v_4415 < v_shift_50356);
                const uint v_4417 = v_4416 ? v_4414 : v_4415;
                const uint v_4418 = min(v_4417, 0x7fffffc0u);
                const float3 v_4419 = v_raw_buf_50372.Load<float3>(v_4418);
                const float v_4420 = v_4419.y;
                const float v_4421 = v_4419.z;
                const float v_4422 = v_4419.x;
                const uint v_4423 = (v_4324 >> 24u);
                const uint v_4424 = (v_4423 & 255u);
                const float v_4425 = (float)v_4424;
                const float v_4426 = asfloat(0x3b808081u) * v_4425;
                const float v_4428 = asfloat(0x3b808081u) * v_4403;
                const float v_4429 = v_4428 * v_4426;
                const float v_4430 = mad(asfloat(0xbb808081u), v_4425, 1.0f);
                const float v_4432 = mad(v_4430, v_3198, v_4429);
                const float v_4434 = asfloat(0x3b808081u) * v_4402;
                const float v_4435 = v_4434 * v_4426;
                const float v_4437 = mad(v_4430, v_3199, v_4435);
                const float v_4439 = v_4430 * v_3200;
                const float v_4441 = asfloat(0x3b808081u) * v_4401;
                const float v_4442 = mad(v_4441, v_4426, v_4439);
                const uint v_4443 = asuint(v_4422);
                const uint v_4444 = asuint(v_4420);
                const uint v_4445 = (v_4444 & 255u);
                const float v_4446 = (float)v_4445;
                const uint v_4447 = (v_4444 >> 8u);
                const uint v_4448 = (v_4447 & 255u);
                const float v_4449 = (float)v_4448;
                const uint v_4450 = (v_4444 >> 16u);
                const uint v_4451 = (v_4450 & 255u);
                const float v_4452 = (float)v_4451;
                float v_4476 = 0.0f;
                float v_4477 = 0.0f;
                float v_4478 = 0.0f;
                float v_4479 = 0.0f;
                float v_4480 = 0.0f;
                float v_4481 = 0.0f;
                if (v_4342)
                {
                    const uint v_4456 = (v_4443 >> 8u);
                    const uint v_4457 = (v_4456 & 255u);
                    const float v_4458 = (float)v_4457;
                    const float v_4459 = v_4449 - v_4458;
                    const float v_4460 = v_4341 + v_4341;
                    const float v_4461 = mad(v_4459, v_4460, v_4458);
                    const uint v_4462 = (v_4443 & 255u);
                    const float v_4463 = (float)v_4462;
                    const float v_4464 = v_4446 - v_4463;
                    const float v_4466 = mad(v_4464, v_4460, v_4463);
                    const uint v_4469 = (v_4443 >> 16u);
                    const uint v_4470 = (v_4469 & 255u);
                    const float v_4471 = (float)v_4470;
                    const float v_4472 = v_4452 - v_4471;
                    const float v_4473 = mad(v_4472, v_4460, v_4471);
                    v_4476 = v_4459;
                    v_4477 = v_4473;
                    v_4478 = v_4464;
                    v_4479 = v_4472;
                    v_4480 = v_4461;
                    v_4481 = v_4466;
                }
                else
                {
                    v_4476 = v_4449;
                    v_4477 = v_4422;
                    v_4478 = v_4421;
                    v_4479 = v_4446;
                    v_4480 = v_4199;
                    v_4481 = v_4200;
                }
                const uint v_f2i_50514 = asuint(v_4478);
                float v_4504 = 0.0f;
                float v_4505 = 0.0f;
                float v_4506 = 0.0f;
                if (v_4342)
                {
                    v_4504 = v_4477;
                    v_4505 = v_4480;
                    v_4506 = v_4481;
                }
                else
                {
                    const float v_4483 = v_4341 + -0.5f;
                    const float v_4484 = v_4483 * 2.0f;
                    const uint v_4485 = (v_f2i_50514 >> 16u);
                    const uint v_4486 = (v_4485 & 255u);
                    const float v_4487 = (float)v_4486;
                    const float v_4488 = v_4487 - v_4452;
                    const float v_4489 = mad(v_4488, v_4484, v_4452);
                    const uint v_4490 = (v_f2i_50514 >> 8u);
                    const uint v_4491 = (v_4490 & 255u);
                    const float v_4492 = (float)v_4491;
                    const float v_4493 = v_4492 - v_4476;
                    const float v_4494 = mad(v_4493, v_4484, v_4476);
                    const uint v_4495 = (v_f2i_50514 & 255u);
                    const float v_4496 = (float)v_4495;
                    const float v_4497 = v_4496 - v_4479;
                    const float v_4498 = mad(v_4497, v_4484, v_4479);
                    v_4504 = v_4489;
                    v_4505 = v_4494;
                    v_4506 = v_4498;
                }
                const uint v_4517 = 3344u + v_2204;
                const uint v_4518 = v_4517 + v_shift_50356;
                const bool v_4519 = (v_4518 < v_shift_50356);
                const uint v_4520 = v_4519 ? v_4517 : v_4518;
                const uint v_4521 = min(v_4520, 0x7fffffc0u);
                const float3 v_4522 = v_raw_buf_50372.Load<float3>(v_4521);
                const float v_4523 = v_4522.y;
                const float v_4524 = v_4522.z;
                const float v_4525 = v_4522.x;
                const uint v_4526 = (v_4444 >> 24u);
                const uint v_4527 = (v_4526 & 255u);
                const float v_4528 = (float)v_4527;
                const float v_4529 = asfloat(0x3b808081u) * v_4528;
                const float v_4530 = -v_4529;
                const float v_4532 = mad(v_4530, v_3198, 1.0f);
                const float v_4534 = asfloat(0x3b808081u) * v_4504;
                const float v_4535 = v_4529 * v_3198;
                const float v_4536 = v_4534 * v_4535;
                const float v_4537 = mad(v_4532, v_4442, v_4536);
                const float v_4539 = asfloat(0x3b808081u) * v_4506;
                const float v_4540 = v_4535 * v_4539;
                const float v_4541 = mad(v_4532, v_4432, v_4540);
                const float v_4543 = asfloat(0x3b808081u) * v_4505;
                const float v_4544 = v_4543 * v_4535;
                const float v_4545 = mad(v_4532, v_4437, v_4544);
                const uint v_4546 = asuint(v_4525);
                const uint v_4547 = asuint(v_4523);
                const uint v_4548 = (v_4547 & 255u);
                const float v_4549 = (float)v_4548;
                const uint v_4550 = (v_4547 >> 8u);
                const uint v_4551 = (v_4550 & 255u);
                const float v_4552 = (float)v_4551;
                const uint v_4553 = (v_4547 >> 16u);
                const uint v_4554 = (v_4553 & 255u);
                const float v_4555 = (float)v_4554;
                float v_4578 = 0.0f;
                float v_4579 = 0.0f;
                float v_4580 = 0.0f;
                float v_4581 = 0.0f;
                float v_4582 = 0.0f;
                float v_4583 = 0.0f;
                float v_4584 = 0.0f;
                if (v_4342)
                {
                    const uint v_4559 = (v_4546 & 255u);
                    const float v_4560 = (float)v_4559;
                    const float v_4561 = v_4549 - v_4560;
                    const float v_4562 = v_4341 + v_4341;
                    const float v_4563 = mad(v_4561, v_4562, v_4560);
                    const uint v_4565 = (v_4546 >> 8u);
                    const uint v_4566 = (v_4565 & 255u);
                    const float v_4567 = (float)v_4566;
                    const float v_4568 = v_4552 - v_4567;
                    const float v_4569 = mad(v_4568, v_4562, v_4567);
                    const uint v_4571 = (v_4546 >> 16u);
                    const uint v_4572 = (v_4571 & 255u);
                    const float v_4573 = (float)v_4572;
                    const float v_4574 = v_4555 - v_4573;
                    const float v_4575 = mad(v_4574, v_4562, v_4573);
                    v_4578 = v_4562;
                    v_4579 = v_4561;
                    v_4580 = v_4568;
                    v_4581 = v_4575;
                    v_4582 = v_4569;
                    v_4583 = v_4563;
                    v_4584 = v_4574;
                }
                else
                {
                    v_4578 = v_4341;
                    v_4579 = v_4549;
                    v_4580 = v_4552;
                    v_4581 = v_4525;
                    v_4582 = v_4523;
                    v_4583 = v_4524;
                    v_4584 = v_4555;
                }
                const uint v_f2i_50517 = asuint(v_4583);
                float v_4607 = 0.0f;
                float v_4608 = 0.0f;
                float v_4609 = 0.0f;
                if (v_4342)
                {
                    v_4607 = v_4581;
                    v_4608 = v_4582;
                    v_4609 = v_4583;
                }
                else
                {
                    const float v_4586 = v_4578 + -0.5f;
                    const float v_4587 = v_4586 * 2.0f;
                    const uint v_4588 = (v_f2i_50517 >> 16u);
                    const uint v_4589 = (v_4588 & 255u);
                    const float v_4590 = (float)v_4589;
                    const float v_4591 = v_4590 - v_4584;
                    const float v_4592 = mad(v_4591, v_4587, v_4584);
                    const uint v_4593 = (v_f2i_50517 >> 8u);
                    const uint v_4594 = (v_4593 & 255u);
                    const float v_4595 = (float)v_4594;
                    const float v_4596 = v_4595 - v_4580;
                    const float v_4597 = mad(v_4596, v_4587, v_4580);
                    const uint v_4598 = (v_f2i_50517 & 255u);
                    const float v_4599 = (float)v_4598;
                    const float v_4600 = v_4599 - v_4579;
                    const float v_4601 = mad(v_4600, v_4587, v_4579);
                    v_4607 = v_4592;
                    v_4608 = v_4597;
                    v_4609 = v_4601;
                }
                const uint v_4611 = (v_4547 >> 24u);
                const uint v_4612 = (v_4611 & 255u);
                const float v_4613 = (float)v_4612;
                const float v_4614 = asfloat(0x3b808081u) * v_4613;
                const float v_4615 = v_4614 * v_3200;
                const float v_4617 = asfloat(0x3b808081u) * v_4609;
                const float v_4618 = v_4615 * v_4617;
                const float v_4619 = -v_4614;
                const float v_4620 = mad(v_4619, v_3200, 1.0f);
                const float v_4621 = mad(v_4620, v_4541, v_4618);
                const float v_4623 = asfloat(0x3b808081u) * v_4608;
                const float v_4624 = v_4623 * v_4615;
                const float v_4625 = mad(v_4620, v_4545, v_4624);
                const float v_4627 = asfloat(0x3b808081u) * v_4607;
                const float v_4628 = v_4627 * v_4615;
                const float v_4629 = mad(v_4620, v_4537, v_4628);
                const uint v_4631 = asuint(v_4625);
                v_4634 = v_4621;
                v_4635 = v_4631;
                v_4636 = v_4629;
            }
            else
            {
                v_4634 = v_2404;
                v_4635 = v_2204;
                v_4636 = v_4322;
            }
            float v_4670 = 0.0f;
            uint v_4671 = 0u;
            float v_4672 = 0.0f;
            if (v_4325)
            {
                v_4670 = v_4634;
                v_4671 = v_4635;
                v_4672 = v_4636;
            }
            else
            {
                const float v_4639 = v_4634 + v_4634;
                const float v_4641 = v_3229 ? v_4639 : v_4636;
                const float v_4643 = v_4641 * v_3200;
                const float v_4645 = v_4641 * v_3198;
                const float v_4646 = v_3229 ? v_4645 : v_4634;
                const float v_4647 = 1.0f - v_4646;
                const float v_4648 = v_4647 * 2.0f;
                const float v_4649 = v_3229 ? v_4643 : v_4648;
                const float v_4650 = -v_4649;
                const float v_4651 = 1.0f - v_3198;
                const float v_4652 = v_3229 ? v_3198 : v_4651;
                const float v_4653 = mad(v_4650, v_4652, 1.0f);
                const float v_4654 = v_3229 ? v_4645 : v_4653;
                const float v_4656 = v_4641 * v_3199;
                const float v_4657 = 1.0f - v_3199;
                const float v_4658 = v_3229 ? v_3199 : v_4657;
                const float v_4659 = mad(v_4650, v_4658, 1.0f);
                const float v_4660 = v_3229 ? v_4656 : v_4659;
                const float v_4661 = 1.0f - v_3200;
                const float v_4662 = v_3229 ? v_3200 : v_4661;
                const float v_4663 = mad(v_4650, v_4662, 1.0f);
                const float v_4664 = v_3229 ? v_4643 : v_4663;
                const uint v_4666 = asuint(v_4660);
                v_4670 = v_4654;
                v_4671 = v_4666;
                v_4672 = v_4664;
            }
            const uint v_4683 = 924u + v_2204;
            const uint v_4684 = v_4683 + v_shift_50356;
            const bool v_4685 = (v_4684 < v_shift_50356);
            const uint v_4686 = v_4685 ? v_4683 : v_4684;
            const uint v_4687 = min(v_4686, 0x7fffffc0u);
            const float v_4688 = v_raw_buf_50372.Load<float>(v_4687);
            const float v_4689 = v_4688;
            const float v_4691 = v_4689 * v_3201;
            const float v_4692 = -v_4689;
            const float v_4693 = mad(v_4692, v_3201, 1.0f);
            const float v_4694 = saturate(v_4693);
            const float v_4696 = saturate(v_4691);
            const float v_4697 = v_4696 * v_4670;
            const float v_4698 = mad(v_4694, v_4296, v_4697);
            const float v_4699 = asfloat(v_4671);
            const float v_4700 = v_4696 * v_4699;
            const float v_4701 = mad(v_4694, v_4299, v_4700);
            const float v_4703 = v_4696 * v_4672;
            const float v_4704 = mad(v_4694, v_4302, v_4703);
            v_5190 = v_4698;
            v_5191 = v_4701;
            v_5192 = v_4704;
        }
        const float v_5193 = v_3227 * v_2237;
        const float v_5195 = v_5190 - v_4198;
        const float v_5196 = mad(v_5195, v_5193, v_4198);
        const float v_5198 = v_5191 - v_4196;
        const float v_5199 = mad(v_5198, v_5193, v_4196);
        const float v_5201 = v_5192 - v_4197;
        const float v_5202 = mad(v_5201, v_5193, v_4197);
        v_5208 = v_5199;
        v_5209 = v_5202;
        v_5210 = v_5196;
    }
    SamplerState v_hs75_50385 = SamplerDescriptorHeap[75u];
    const uint v_5220 = v_cbv_base_50366 + 32u;
    const uint v_5221 = min(v_5220, 0x7fffffc0u);
    const uint4 v_5222 = v_cbv_buf_50365.Load4(v_5221);
    const uint v_5223 = v_5222.y;
    const uint v_5224 = v_5222.z;
    const uint v_5225 = v_5222.w;
    const uint v_5226 = v_5222.x;
    const uint v_5244 = (v_2089 << 5u);
    const uint v_5245 = (v_5244 >> 5u);
    const uint v_htex_cl_50400 = min(v_5245, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50401 = ResourceDescriptorHeap[v_htex_cl_50400];
    const float4 v_5250 = v_htex_h_50401.Sample(v_hs75_50385, float2(v_236, v_235));
    const float v_5251 = v_5250.y;
    const float v_5252 = v_5250.x;
    const bool v_5253 = (asint(v_5226) < asint(0u));
    float v_5526 = 0.0f;
    float v_5527 = 0.0f;
    if (v_5253)
    {
        v_5526 = v_5252;
        v_5527 = v_5251;
    }
    else
    {
        const uint v_trim_off_50466 = v_cbv_base_50366 + 8u;
        const uint v_trim_cl_50467 = min(v_trim_off_50466, 0x7fffffc0u);
        const uint v_5265 = v_cbv_buf_50365.Load(v_trim_cl_50467);
        const uint v_5266 = v_5265;
        const uint v_5273 = (v_5266 & 65280u);
        const bool v_5274 = (v_5273 == 0u);
        if (v_5274)
        {
            v_5526 = v_5252;
            v_5527 = v_5251;
        }
        else
        {
            const uint v_5276 = (v_5223 << 5u);
            const uint v_5277 = (v_5276 >> 5u);
            const uint v_htex_cl_50402 = min(v_5277, TITLE_LIMIT);
            Texture2DArray<float4> v_htex_h_50403 = ResourceDescriptorHeap[v_htex_cl_50402];
            const float v_5280 = input.tc18.w;
            const float v_5281 = input.tc18.z;
            const float4 v_5284 = v_htex_h_50403.Sample(v_s1_50382, float3(v_5281, v_5280, 0.0f));
            const float v_5285 = v_5284.y;
            const float v_5286 = v_5284.z;
            const float v_5287 = v_5284.x;
            const bool v_5288 = (0.0f < v_5287);
            const bool v_5289 = (0.0f < v_5285);
            const bool v_5290 = !v_5289;
            const bool v_5291 = v_5288 ? false : v_5290;
            const bool v_5292 = (0.0f < v_5286);
            const bool v_5293 = v_5292 ? false : v_5291;
            float v_5494 = 0.0f;
            float v_5495 = 0.0f;
            float v_5496 = 0.0f;
            if (v_5293)
            {
                v_5494 = 0.0f;
                v_5495 = 0.0f;
                v_5496 = 0.0f;
            }
            else
            {
                const uint v_tw_64_50337 = table_word(u_t1, 64u);
                ByteAddressBuffer v_raw_buf_50374 = ResourceDescriptorHeap[min(v_tw_64_50337, NULL_SLOT)];
                const uint v_shift_50358 = raw_shift(v_tw_64_50337);
                const uint v_5295 = (v_5224 << 5u);
                const uint v_5296 = (v_5295 >> 5u);
                const uint v_htex_cl_50404 = min(v_5296, TITLE_LIMIT);
                Texture2DArray<float4> v_htex_h_50405 = ResourceDescriptorHeap[v_htex_cl_50404];
                const float4 v_5301 = v_htex_h_50405.SampleLevel(v_s0_50381, float3(v_5281, v_5280, 0.0f), 0.0f);
                const float v_5302 = v_5301.y;
                const float v_5303 = v_5301.z;
                const float v_5304 = v_5301.x;
                const uint v_5305 = (v_5266 >> 8u);
                const uint v_5306 = (v_5305 & 255u);
                const uint v_5307 = v_5306 + 0xffffffffu;
                const float v_5308 = mad(255.0f, v_5302, -1.0f);
                const uint v_5309 = asuint((int)v_5308);
                const bool v_5310 = (asint(v_5307) < asint(v_5309));
                const uint v_5311 = v_5310 ? v_5307 : v_5309;
                const float v_5312 = mad(255.0f, v_5304, -1.0f);
                const uint v_5313 = asuint((int)v_5312);
                const bool v_5314 = (asint(v_5307) < asint(v_5313));
                const uint v_5315 = v_5314 ? v_5307 : v_5313;
                const float v_5316 = mad(255.0f, v_5303, -1.0f);
                const uint v_5317 = asuint((int)v_5316);
                const bool v_5318 = (asint(v_5307) < asint(v_5317));
                const uint v_5319 = v_5318 ? v_5307 : v_5317;
                const bool v_5342 = (asint(0u) > asint(v_5315));
                const uint v_5343 = v_5342 ? 0u : v_5315;
                const uint v_5344 = v_5343 * 4u;
                const uint v_5345 = v_5344 + v_shift_50358;
                const bool v_5346 = (v_5345 < v_shift_50358);
                const uint v_5347 = v_5346 ? v_5344 : v_5345;
                const uint v_5350 = min(v_5347, 0x7fffffc0u);
                const uint v_5351 = v_raw_buf_50374.Load(v_5350);
                const uint v_5352 = v_5351;
                const bool v_5353 = (asint(0u) > asint(v_5311));
                const uint v_5354 = v_5353 ? 0u : v_5311;
                const uint v_5355 = v_5354 * 4u;
                const uint v_5356 = v_5355 + v_shift_50358;
                const bool v_5357 = (v_5356 < v_shift_50358);
                const uint v_5358 = v_5357 ? v_5355 : v_5356;
                const uint v_5359 = min(v_5358, 0x7fffffc0u);
                const uint v_5360 = v_raw_buf_50374.Load(v_5359);
                const uint v_5361 = v_5360;
                const bool v_5362 = (asint(0u) > asint(v_5319));
                const uint v_5363 = v_5362 ? 0u : v_5319;
                const uint v_5364 = v_5363 * 4u;
                const uint v_5365 = v_5364 + v_shift_50358;
                const bool v_5366 = (v_5365 < v_shift_50358);
                const uint v_5367 = v_5366 ? v_5364 : v_5365;
                const uint v_5368 = min(v_5367, 0x7fffffc0u);
                const uint v_5369 = v_raw_buf_50374.Load(v_5368);
                const uint v_5370 = v_5369;
                const bool v_5371 = (0.0f < v_5285);
                const bool v_5372 = (0.0f < v_5287);
                const bool v_5373 = (v_5372 || v_5371);
                const bool v_5374 = (0.0f < v_5286);
                const bool v_5375 = (v_5374 || v_5373);
                const uint v_5376 = (v_5354 >> 1u);
                const uint v_5377 = v_5306 + v_5376;
                const uint v_5378 = v_5377 * 4u;
                const uint v_5379 = v_5378 + v_shift_50358;
                const bool v_5380 = (v_5379 < v_shift_50358);
                const uint v_5381 = v_5380 ? v_5378 : v_5379;
                const uint v_5382 = min(v_5381, 0x7fffffc0u);
                const uint v_5383 = v_raw_buf_50374.Load(v_5382);
                const uint v_5384 = v_5383;
                const uint v_5385 = (v_5343 >> 1u);
                const uint v_5386 = v_5306 + v_5385;
                const uint v_5387 = v_5386 * 4u;
                const uint v_5388 = v_5387 + v_shift_50358;
                const bool v_5389 = (v_5388 < v_shift_50358);
                const uint v_5390 = v_5389 ? v_5387 : v_5388;
                const uint v_5391 = min(v_5390, 0x7fffffc0u);
                const uint v_5392 = v_raw_buf_50374.Load(v_5391);
                const uint v_5393 = v_5392;
                const uint v_5394 = (v_5363 >> 1u);
                const uint v_5395 = v_5306 + v_5394;
                const uint v_5396 = v_5395 * 4u;
                const uint v_5397 = v_5396 + v_shift_50358;
                const bool v_5398 = (v_5397 < v_shift_50358);
                const uint v_5399 = v_5398 ? v_5396 : v_5397;
                const uint v_5400 = min(v_5399, 0x7fffffc0u);
                const uint v_5401 = v_raw_buf_50374.Load(v_5400);
                const uint v_5402 = v_5401;
                const bool v_5403 = (v_5342 && v_5375);
                const float v_5404 = v_5403 ? 0.0f : 1.0f;
                const float v_5406 = v_5404 * v_5287;
                const bool v_5407 = (v_5353 && v_5375);
                const float v_5408 = v_5407 ? 0.0f : 1.0f;
                const float v_5410 = v_5408 * v_5285;
                const bool v_5411 = (v_5362 && v_5375);
                const float v_5412 = v_5411 ? 0.0f : 1.0f;
                const float v_5414 = v_5412 * v_5286;
                const uint v_5415 = (v_5354 << 4u);
                const uint v_5416 = (16u & v_5415);
                const uint v_5417 = (8u | v_5416);
                const uint v_5418 = (v_5417 & 31u);
                const uint v_5420 = (v_5384 >> v_5418);
                const uint v_5421 = (v_5420 & 255u);
                const float v_5422 = (float)v_5421;
                const float v_5423 = mad(v_5410, asfloat(0xbb808081u), -0.0f);
                const float v_5424 = mad(v_5423, v_5422, 1.0f);
                const uint v_5426 = (v_5343 << 4u);
                const uint v_5427 = (16u & v_5426);
                const uint v_5428 = (8u | v_5427);
                const uint v_5429 = (v_5428 & 31u);
                const uint v_5430 = (v_5393 >> v_5429);
                const uint v_5431 = (v_5430 & 255u);
                const float v_5432 = (float)v_5431;
                const float v_5433 = mad(v_5406, asfloat(0xbb808081u), -0.0f);
                const float v_5434 = mad(v_5433, v_5432, 1.0f);
                const uint v_5435 = (v_5363 << 4u);
                const uint v_5436 = (16u & v_5435);
                const uint v_5437 = (8u | v_5436);
                const uint v_5438 = (v_5437 & 31u);
                const uint v_5440 = (v_5402 >> v_5438);
                const uint v_5441 = (v_5440 & 255u);
                const float v_5442 = (float)v_5441;
                const float v_5443 = mad(v_5414, asfloat(0xbb808081u), -0.0f);
                const float v_5444 = mad(v_5443, v_5442, 1.0f);
                const uint v_5445 = (v_5393 >> v_5427);
                const uint v_5446 = (v_5445 & 255u);
                const float v_5447 = (float)v_5446;
                const float v_5448 = asfloat(0x3b808081u) * v_5447;
                const uint v_5449 = (v_5384 >> v_5416);
                const uint v_5450 = (v_5449 & 255u);
                const float v_5451 = (float)v_5450;
                const float v_5452 = asfloat(0x3b808081u) * v_5451;
                const float v_5453 = v_5452 * v_5410;
                const float v_5454 = mad(v_5448, v_5406, v_5453);
                const float v_5455 = v_5424 * v_5410;
                const uint v_5457 = (v_5361 & 255u);
                const float v_5458 = (float)v_5457;
                const float v_5459 = asfloat(0x3b808081u) * v_5455;
                const float v_5460 = v_5459 * v_5458;
                const float v_5461 = v_5434 * v_5406;
                const uint v_5463 = (v_5352 & 255u);
                const float v_5464 = (float)v_5463;
                const float v_5465 = asfloat(0x3b808081u) * v_5461;
                const float v_5466 = mad(v_5465, v_5464, v_5460);
                const uint v_5467 = (v_5352 >> 8u);
                const uint v_5468 = (v_5467 & 255u);
                const float v_5469 = (float)v_5468;
                const uint v_5470 = (v_5361 >> 8u);
                const uint v_5471 = (v_5470 & 255u);
                const float v_5472 = (float)v_5471;
                const float v_5473 = v_5459 * v_5472;
                const float v_5474 = mad(v_5465, v_5469, v_5473);
                const uint v_5475 = (v_5402 >> v_5436);
                const uint v_5476 = (v_5475 & 255u);
                const float v_5477 = (float)v_5476;
                const float v_5478 = asfloat(0x3b808081u) * v_5477;
                const float v_5479 = mad(v_5478, v_5414, v_5454);
                const float v_5480 = v_5444 * v_5414;
                const uint v_5482 = (v_5370 & 255u);
                const float v_5483 = (float)v_5482;
                const float v_5484 = asfloat(0x3b808081u) * v_5480;
                const float v_5485 = mad(v_5484, v_5483, v_5466);
                const uint v_5486 = (v_5370 >> 8u);
                const uint v_5487 = (v_5486 & 255u);
                const float v_5488 = (float)v_5487;
                const float v_5489 = mad(v_5484, v_5488, v_5474);
                const float v_5490 = saturate(v_5485);
                const float v_5491 = saturate(v_5489);
                v_5494 = v_5491;
                v_5495 = v_5479;
                v_5496 = v_5490;
            }
            const uint v_5497 = (v_5225 << 5u);
            const uint v_5498 = (v_5497 >> 5u);
            const uint v_htex_cl_50406 = min(v_5498, TITLE_LIMIT);
            Texture2DArray<float4> v_htex_h_50407 = ResourceDescriptorHeap[v_htex_cl_50406];
            const float4 v_5503 = v_htex_h_50407.Sample(v_s1_50382, float3(v_5281, v_5280, 0.0f));
            const float v_5504 = v_5503.y;
            const float v_5505 = v_5503.x;
            const float4 v_5506 = v_htex_h_50407.Sample(v_s1_50382, float3(v_5281, v_5280, 1.0f));
            const float v_5507 = v_5506.y;
            const float v_5508 = v_5506.x;
            const float v_5509 = -0.5f + v_5251;
            const float v_5510 = 1.0f - v_5495;
            const float v_5511 = saturate(v_5510);
            const float v_5512 = mad(v_5511, v_5509, 0.5f);
            const float v_5513 = -0.5f + v_5504;
            const float v_5514 = mad(v_5513, v_5496, v_5512);
            const float v_5515 = -0.5f + v_5505;
            const float v_5516 = -0.5f + v_5252;
            const float v_5517 = mad(v_5511, v_5516, 0.5f);
            const float v_5518 = mad(v_5515, v_5496, v_5517);
            const float v_5519 = -0.5f + v_5508;
            const float v_5520 = mad(v_5519, v_5494, v_5518);
            const float v_5521 = -0.5f + v_5507;
            const float v_5522 = mad(v_5521, v_5494, v_5514);
            v_5526 = v_5520;
            v_5527 = v_5522;
        }
    }
    const uint v_tw_768_50342 = table_word(u_t0, 768u);
    ByteAddressBuffer v_raw_buf_50377 = ResourceDescriptorHeap[min(v_tw_768_50342, NULL_SLOT)];
    const uint v_shift_50361 = raw_shift(v_tw_768_50342);
    const uint v_tw_5760_50341 = table_word(u_t0, 5760u);
    Texture2D<float4> v_tbl_tex_50411 = ResourceDescriptorHeap[min(v_tw_5760_50341, NULL_SLOT)];
    const uint v_tw_0_50340 = table_word(u_t1, 0u);
    ByteAddressBuffer v_raw_buf_50376 = ResourceDescriptorHeap[min(v_tw_0_50340, NULL_SLOT)];
    const uint v_shift_50360 = raw_shift(v_tw_0_50340);
    const uint v_tw_4576_50339 = table_word(u_t0, 4576u);
    Texture2D<float4> v_tbl_tex_50410 = ResourceDescriptorHeap[min(v_tw_4576_50339, NULL_SLOT)];
    const uint v_tw_2624_50338 = table_word(u_t0, 2624u);
    ByteAddressBuffer v_raw_buf_50375 = ResourceDescriptorHeap[min(v_tw_2624_50338, NULL_SLOT)];
    const uint v_shift_50359 = raw_shift(v_tw_2624_50338);
    const bool v_5529 = (v_2151 < 1.0f);
    const bool v_5530 = (v_2151 > 1.0f);
    const bool v_5531 = (v_5529 || v_5530);
    const float v_5532 = mad(v_5527, 2.0f, -1.0f);
    const float v_5533 = -v_5532;
    const float v_5534 = mad(v_5533, v_5532, 1.0f);
    const float v_5535 = mad(v_5526, 2.0f, -1.0f);
    const float v_5536 = -v_5535;
    const float v_5537 = mad(v_5536, v_5535, v_5534);
    const float v_5539 = v_2151 * v_5535;
    const float v_5541 = v_5531 ? v_5539 : v_5535;
    const float v_5543 = v_2151 * v_5532;
    const float v_5545 = v_5531 ? v_5543 : v_5532;
    const uint v_5556 = 1940u + v_2204;
    const uint v_5557 = v_5556 + v_shift_50356;
    const bool v_5558 = (v_5557 < v_shift_50356);
    const uint v_5559 = v_5558 ? v_5556 : v_5557;
    const uint v_5560 = min(v_5559, 0x7fffffc0u);
    const uint v_5561 = v_raw_buf_50372.Load(v_5560);
    const uint v_5562 = v_5561;
    const float v_5563 = input.tc1.y;
    const float v_5564 = v_5563 * v_5563;
    const float v_5565 = input.tc1.x;
    const float v_5566 = mad(v_5565, v_5565, v_5564);
    const float v_5567 = input.tc1.z;
    const float v_5568 = mad(v_5567, v_5567, v_5566);
    const float v_5569 = rsqrt(v_5568);
    const float v_5570 = v_5569 * v_5563;
    const float v_5571 = max(asfloat(0x38d1b717u), v_5537);
    const float v_5572 = sqrt(v_5571);
    const float v_5574 = input.tc5.y;
    const float v_5575 = v_5574 * v_5574;
    const float v_5576 = input.tc5.x;
    const float v_5577 = mad(v_5576, v_5576, v_5575);
    const float v_5578 = input.tc5.z;
    const float v_5579 = mad(v_5578, v_5578, v_5577);
    const float v_5580 = rsqrt(v_5579);
    const float v_5581 = v_5580 * v_5574;
    const float v_5582 = v_5581 * v_5541;
    const float v_5583 = mad(v_5572, v_5570, v_5582);
    const float v_5585 = input.tc6.y;
    const float v_5586 = v_5585 * v_5585;
    const float v_5587 = input.tc6.x;
    const float v_5588 = mad(v_5587, v_5587, v_5586);
    const float v_5589 = input.tc6.z;
    const float v_5590 = mad(v_5589, v_5589, v_5588);
    const float v_5591 = rsqrt(v_5590);
    const float v_5592 = v_5591 * v_5585;
    const float v_5593 = mad(v_5592, v_5545, v_5583);
    const float v_5594 = v_5580 * v_5576;
    const float v_5595 = v_5594 * v_5541;
    const float v_5596 = v_5569 * v_5565;
    const float v_5597 = mad(v_5572, v_5596, v_5595);
    const float v_5598 = v_5591 * v_5587;
    const float v_5599 = mad(v_5598, v_5545, v_5597);
    const float v_5600 = v_5591 * v_5589;
    const float v_5601 = v_5580 * v_5578;
    const float v_5602 = v_5601 * v_5541;
    const float v_5603 = v_5569 * v_5567;
    const float v_5604 = mad(v_5572, v_5603, v_5602);
    const float v_5605 = mad(v_5600, v_5545, v_5604);
    const float v_5606 = v_5593 * v_5593;
    const float v_5607 = mad(v_5599, v_5599, v_5606);
    const float v_5608 = mad(v_5605, v_5605, v_5607);
    const float v_5609 = rsqrt(v_5608);
    const float v_5610 = v_5599 * v_5609;
    const float v_5611 = v_5593 * v_5609;
    const float v_5612 = v_5611 * v_5570;
    const float v_5613 = mad(v_5610, v_5596, v_5612);
    const float v_5614 = v_5605 * v_5609;
    const float v_5615 = mad(v_5614, v_5603, v_5613);
    const float v_5616 = input.tc19.y;
    const float v_5617 = v_5611 * v_5616;
    const float v_5618 = input.tc19.x;
    const float v_5619 = mad(v_5610, v_5618, v_5617);
    const float v_5620 = input.tc19.z;
    const float v_5621 = mad(v_5614, v_5620, v_5619);
    const float v_5622 = input.tc13.z;
    const float v_5623 = input.tc13.y;
    const float v_5624 = v_5611 * v_5623;
    const float v_5625 = input.tc13.x;
    const float v_5626 = mad(v_5610, v_5625, v_5624);
    const float v_5627 = mad(v_5614, v_5622, v_5626);
    const uint v_5630 = (v_5562 << 5u);
    const uint v_5631 = (v_5630 >> 5u);
    const uint v_htex_cl_50408 = min(v_5631, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50409 = ResourceDescriptorHeap[NonUniformResourceIndex(v_htex_cl_50408)];
    const float4 v_5636 = v_htex_h_50409.Sample(v_hs75_50385, float2(v_2066, v_2067));
    const float v_5637 = v_5636.y;
    const float v_5638 = v_5636.x;
    uint4 v_5653 = uint4(0u, 0u, 0u, 0u); v_raw_buf_50375.GetDimensions(v_5653.x);
    const uint v_5654 = v_5653.x;
    uint4 v_5676 = uint4(0u, 0u, 0u, 0u); v_tbl_tex_50410.GetDimensions(0u, v_5676.x, v_5676.y, v_5676.w);
    const uint v_5677 = v_5676.w;
    const uint v_5678 = v_5676.x;
    const uint v_5679 = max(v_5654, v_shift_50359);
    const uint v_5680 = v_5679 - v_shift_50359;
    const uint v_5691 = 272u + v_2204;
    const uint v_5692 = v_5691 + v_shift_50356;
    const bool v_5693 = (v_5692 < v_shift_50356);
    const uint v_5694 = v_5693 ? v_5691 : v_5692;
    const uint v_5695 = min(v_5694, 0x7fffffc0u);
    const float v_5696 = v_raw_buf_50372.Load<float>(v_5695);
    const float v_5697 = v_5696;
    const uint v_5698 = 528u + v_2204;
    const uint v_5699 = v_5698 + v_shift_50356;
    const bool v_5700 = (v_5699 < v_shift_50356);
    const uint v_5701 = v_5700 ? v_5698 : v_5699;
    const uint v_5702 = min(v_5701, 0x7fffffc0u);
    const float2 v_5703 = v_raw_buf_50372.Load<float2>(v_5702);
    const float v_5704 = v_5703.y;
    const float v_5705 = v_5703.x;
    const uint v_5706 = 656u + v_2204;
    const uint v_5707 = v_5706 + v_shift_50356;
    const bool v_5708 = (v_5707 < v_shift_50356);
    const uint v_5709 = v_5708 ? v_5706 : v_5707;
    const uint v_5710 = min(v_5709, 0x7fffffc0u);
    const float2 v_5711 = v_raw_buf_50372.Load<float2>(v_5710);
    const float v_5712 = v_5711.y;
    const float v_5713 = v_5711.x;
    const float v_5714 = input.tc18.y;
    const float v_5715 = input.tc18.x;
    const float4 v_5718 = v_tbl_tex_50410.Sample(v_hs82_50384, float2(v_5715, v_5714));
    const float v_5719 = v_5718.y;
    const float v_5720 = v_5718.z;
    const float v_5721 = v_5718.w;
    const float v_5722 = v_5718.x;
    const uint v_5723 = v_103 + 3820u;
    const uint v_5724 = v_5723 + v_shift_50356;
    const bool v_5725 = (v_5724 < v_shift_50356);
    const uint v_5726 = v_5725 ? v_5723 : v_5724;
    const uint v_5727 = min(v_5726, 0x7fffffc0u);
    const float4 v_5728 = v_raw_buf_50372.Load<float4>(v_5727);
    const float v_5729 = v_5728.x;
    const float v_5736 = v_5728.y;
    const float v_5743 = v_5728.z;
    const float v_5750 = v_5728.w;
    const uint v_5772 = 72u + v_shift_50360;
    const uint v_5778 = v_raw_buf_50376.Load(v_5772);
    const uint v_5779 = v_5778;
    const float4 v_5792 = v_tbl_tex_50411.Sample(v_hs75_50385, float2(v_5715, v_5714));
    const float v_5793 = v_5792.y;
    const float v_5794 = v_5792.z;
    const float v_5795 = v_5792.x;
    const uint v_5797 = (v_5779 << 2u);
    const uint v_5799 = (v_224 & 65535u);
    const uint v_5800 = (v_5799 << 8u);
    const uint v_5801 = v_5800 + v_5797;
    const uint v_5802 = v_5801 + v_shift_50359;
    const bool v_5803 = (v_5802 < v_shift_50359);
    const uint v_5804 = v_5803 ? v_5801 : v_5802;
    const uint v_5807 = min(v_5804, 0x7fffffc0u);
    const float v_5808 = v_raw_buf_50375.Load<float>(v_5807);
    const float v_5809 = v_5808;
    const float v_5810 = v_5713 * v_5704;
    const float v_5811 = -v_5810;
    const float v_5812 = mad(v_5712, v_5705, v_5811);
    const bool v_5813 = (0.0f > v_5812);
    const float v_5814 = -v_5704;
    const float v_5815 = v_5813 ? v_5814 : v_5704;
    const float v_5816 = -v_5705;
    const float v_5817 = v_5813 ? v_5816 : v_5705;
    const float v_5818 = mad(v_5638, 2.0f, -1.0f);
    const float v_5819 = v_5712 * v_5712;
    const float v_5820 = mad(v_5815, v_5815, v_5819);
    const float v_5821 = rsqrt(v_5820);
    const float v_5822 = v_5821 * v_5818;
    const float v_5823 = v_5822 * v_5815;
    const float v_5824 = mad(v_5637, 2.0f, -1.0f);
    const float v_5825 = v_5821 * v_5712;
    const float v_5826 = mad(v_5825, v_5824, v_5823);
    const float v_5827 = v_5713 * v_5713;
    const float v_5828 = mad(v_5817, v_5817, v_5827);
    const float v_5829 = rsqrt(v_5828);
    const float v_5830 = v_5829 * v_5818;
    const float v_5831 = v_5830 * v_5817;
    const float v_5832 = v_5829 * v_5713;
    const float v_5833 = mad(v_5832, v_5824, v_5831);
    const float v_5834 = v_5697 * v_5833;
    const float v_5835 = -v_5834;
    const float v_5836 = v_5697 * v_5826;
    const float v_5837 = v_5621 * v_5836;
    const float v_5838 = -v_5837;
    const float v_5839 = mad(v_5627, v_5835, v_5838);
    const float v_5840 = 1.0f + v_5615;
    const float v_5841 = v_5839 + v_5840;
    const float v_5842 = -v_5841;
    const float v_5843 = mad(v_5794, 2.0f, v_5842);
    const float v_5844 = v_5841 * v_5627;
    const float v_5845 = rcp(v_5840);
    const float v_5846 = v_5844 * v_5845;
    const float v_5847 = mad(v_5697, v_5833, v_5846);
    const float v_5848 = v_5841 * v_5621;
    const float v_5849 = v_5848 * v_5845;
    const float v_5850 = mad(v_5697, v_5826, v_5849);
    const float v_5851 = v_5743 * v_5721;
    const float v_5852 = -1.0f + v_5841;
    const float v_5853 = mad(v_5843, v_5851, v_5852);
    const float v_5854 = -1.0f - v_5847;
    const float v_5855 = mad(2.0f, v_5795, v_5854);
    const float v_5856 = -1.0f - v_5850;
    const float v_5857 = mad(2.0f, v_5793, v_5856);
    const float v_5858 = mad(v_5855, v_5851, v_5847);
    const float v_5859 = mad(v_5857, v_5851, v_5850);
    const uint v_5860 = asuint(v_5809);
    const bool v_5861 = (asint(v_5860) < asint(0u));
    float v_5937 = 0.0f;
    uint v_5938 = 0u;
    uint v_5939 = 0u;
    float v_5940 = 0.0f;
    uint v_5941 = 0u;
    if (v_5861)
    {
        const uint v_5931 = v_5677 - 1u;
        const uint v_5932 = (v_5931 << 16u);
        const uint v_5933 = (0x90000facu | v_5932);
        const uint v_5934 = v_5678 - 1u;
        const uint v_5935 = (v_5934 << 30u);
        v_5937 = 0.0f;
        v_5938 = v_5935;
        v_5939 = v_5933;
        v_5940 = 0.0f;
        v_5941 = 0u;
    }
    else
    {
        const uint v_5885 = v_5860 * 100u;
        const uint v_5886 = v_5885 + v_shift_50361;
        const bool v_5887 = (v_5886 < v_shift_50361);
        const uint v_5888 = v_5887 ? v_5885 : v_5886;
        const uint v_5889 = min(v_5888, 0x7fffffc0u);
        const float3 v_5892 = v_raw_buf_50377.Load<float3>(v_5889);
        const float v_5893 = v_5892.x;
        const float v_5900 = v_5892.y;
        const float v_5907 = v_5892.z;
        const uint v_5908 = v_5885 + 32u;
        const uint v_5909 = v_5908 + v_shift_50361;
        const bool v_5910 = (v_5909 < v_shift_50361);
        const uint v_5911 = v_5910 ? v_5908 : v_5909;
        const uint v_5912 = min(v_5911, 0x7fffffc0u);
        const uint v_5913 = v_raw_buf_50377.Load(v_5912);
        const uint v_5914 = v_5913;
        const uint v_5915 = v_5885 + 80u;
        const uint v_5916 = v_5915 + v_shift_50361;
        const bool v_5917 = (v_5916 < v_shift_50361);
        const uint v_5918 = v_5917 ? v_5915 : v_5916;
        const uint v_5919 = min(v_5918, 0x7fffffc0u);
        const float v_5920 = v_raw_buf_50377.Load<float>(v_5919);
        const float v_5921 = v_5920;
        const uint v_5922 = asuint(v_5900);
        const uint v_5925 = asuint(v_5893);
        const uint v_5926 = asuint(v_5907);
        const uint v_5927 = (v_5926 | v_5925);
        const bool v_5928 = (v_5927 != 0u);
        const uint v_5929 = v_5928 ? 0xffffffffu : 0u;
        v_5937 = v_5893;
        v_5938 = v_5922;
        v_5939 = v_5914;
        v_5940 = v_5921;
        v_5941 = v_5929;
    }
    const uint v_f2i_50535 = asuint(v_5940);
    const uint v_f2i_50534 = asuint(v_5937);
    SamplerState v_s2_50383 = s2;
    const bool v_5942 = (v_5938 == 0u);
    const bool v_5943 = (0xffffffffu == v_5941);
    const bool v_5944 = !v_5943;
    const bool v_5945 = (v_5942 || v_5944);
    const float v_5949 = input.tc2.y;
    const float v_5950 = input.tc2.x;
    float v_6047 = 0.0f;
    float v_6048 = 0.0f;
    float v_6049 = 0.0f;
    if (v_5945)
    {
        v_6047 = v_5853;
        v_6048 = v_5859;
        v_6049 = v_5858;
    }
    else
    {
        const uint v_5952 = (v_f2i_50535 & 0x00100000u);
        const bool v_5953 = (v_5952 == 0u);
        float v_5969 = 0.0f;
        if (v_5953)
        {
            const uint v_5960 = (v_f2i_50534 << 5u);
            const uint v_5961 = (v_5960 >> 5u);
            const uint v_htex_cl_50412 = min(v_5961, TITLE_LIMIT);
            Texture2D<float4> v_htex_h_50413 = ResourceDescriptorHeap[v_htex_cl_50412];
            const float4 v_5966 = v_htex_h_50413.Sample(v_s2_50383, float2(v_5950, v_5949));
            const float v_5967 = v_5966.w;
            v_5969 = v_5967;
        }
        else
        {
            const uint v_5955 = (v_f2i_50534 >> 24u);
            const uint v_5956 = (v_5955 & 255u);
            const float v_5957 = (float)v_5956;
            const float v_5958 = asfloat(0x3b808081u) * v_5957;
            v_5969 = v_5958;
        }
        const uint v_5970 = (v_5939 >> 24u);
        const uint v_5971 = (v_5970 & 255u);
        const float v_5972 = (float)v_5971;
        const float v_5973 = asfloat(0x3b808081u) * v_5969;
        const float v_5974 = v_5973 * v_5972;
        const bool v_5975 = (0.0f < v_5974);
        float v_6042 = 0.0f;
        float v_6043 = 0.0f;
        float v_6044 = 0.0f;
        if (v_5975)
        {
            const uint v_5978 = (v_f2i_50535 & 0x00200000u);
            const bool v_5979 = (v_5978 == 0u);
            float v_5999 = 0.0f;
            float v_6000 = 0.0f;
            if (v_5979)
            {
                const uint v_5989 = (v_5938 << 5u);
                const uint v_5990 = (v_5989 >> 5u);
                const uint v_htex_cl_50414 = min(v_5990, TITLE_LIMIT);
                Texture2D<float4> v_htex_h_50415 = ResourceDescriptorHeap[v_htex_cl_50414];
                const float4 v_5995 = v_htex_h_50415.Sample(v_s2_50383, float2(v_5950, v_5949));
                const float v_5996 = v_5995.y;
                const float v_5997 = v_5995.x;
                v_5999 = v_5997;
                v_6000 = v_5996;
            }
            else
            {
                const uint v_5981 = (v_5938 & 255u);
                const float v_5982 = (float)v_5981;
                const float v_5983 = asfloat(0x3b808081u) * v_5982;
                const uint v_5984 = (v_5938 >> 8u);
                const uint v_5985 = (v_5984 & 255u);
                const float v_5986 = (float)v_5985;
                const float v_5987 = asfloat(0x3b808081u) * v_5986;
                v_5999 = v_5983;
                v_6000 = v_5987;
            }
            const float v_6001 = mad(v_6000, 2.0f, -1.0f);
            const float v_6002 = -v_6001;
            const float v_6003 = mad(v_6002, v_6001, 1.0f);
            const float v_6004 = mad(v_5999, 2.0f, -1.0f);
            const float v_6005 = -v_6004;
            const float v_6006 = mad(v_6005, v_6004, v_6003);
            const uint v_6007 = (v_f2i_50535 & 512u);
            const bool v_6008 = (v_6007 == 0u);
            const float v_6009 = max(asfloat(0x38d1b717u), v_6006);
            const float v_6010 = sqrt(v_6009);
            float v_6021 = 0.0f;
            float v_6022 = 0.0f;
            float v_6023 = 0.0f;
            if (v_6008)
            {
                v_6021 = v_5853;
                v_6022 = v_5859;
                v_6023 = v_5858;
            }
            else
            {
                const float v_6012 = v_6004 - v_5858;
                const float v_6013 = mad(v_6012, v_5974, v_5858);
                const float v_6014 = v_6001 - v_5859;
                const float v_6015 = mad(v_6014, v_5974, v_5859);
                const float v_6016 = v_6010 - v_5853;
                const float v_6017 = mad(v_6016, v_5974, v_5853);
                v_6021 = v_6017;
                v_6022 = v_6015;
                v_6023 = v_6013;
            }
            const uint v_6024 = (v_f2i_50535 & 32768u);
            const bool v_6025 = (v_6024 == 0u);
            if (v_6025)
            {
                const float v_6037 = mad(v_6004, v_5974, v_6023);
                const float v_6038 = mad(v_6001, v_5974, v_6022);
                v_6042 = v_6021;
                v_6043 = v_6038;
                v_6044 = v_6037;
            }
            else
            {
                const float v_6027 = v_6010 - v_5615;
                const float v_6028 = mad(v_6027, v_5974, v_5615);
                const float v_6030 = v_6004 - v_5627;
                const float v_6031 = mad(v_6030, v_5974, v_5627);
                const float v_6033 = v_6001 - v_5621;
                const float v_6034 = mad(v_6033, v_5974, v_5621);
                v_6042 = v_6028;
                v_6043 = v_6034;
                v_6044 = v_6031;
            }
        }
        else
        {
            v_6042 = v_5853;
            v_6043 = v_5859;
            v_6044 = v_5858;
        }
        v_6047 = v_6042;
        v_6048 = v_6043;
        v_6049 = v_6044;
    }
    const bool v_6050 = (asint(v_5860) > asint(0xffffffffu));
    float v_6122 = 0.0f;
    uint v_6123 = 0u;
    uint v_6124 = 0u;
    float v_6125 = 0.0f;
    uint v_6126 = 0u;
    if (v_6050)
    {
        const uint v_6075 = v_5860 + 1u;
        const uint v_6076 = v_6075 * 100u;
        const uint v_6077 = v_6076 + v_shift_50361;
        const bool v_6078 = (v_6077 < v_shift_50361);
        const uint v_6079 = v_6078 ? v_6076 : v_6077;
        const uint v_6080 = min(v_6079, 0x7fffffc0u);
        const float3 v_6083 = v_raw_buf_50377.Load<float3>(v_6080);
        const float v_6084 = v_6083.x;
        const float v_6091 = v_6083.y;
        const float v_6098 = v_6083.z;
        const uint v_6099 = v_6076 + 32u;
        const uint v_6100 = v_6099 + v_shift_50361;
        const bool v_6101 = (v_6100 < v_shift_50361);
        const uint v_6102 = v_6101 ? v_6099 : v_6100;
        const uint v_6103 = min(v_6102, 0x7fffffc0u);
        const uint v_6104 = v_raw_buf_50377.Load(v_6103);
        const uint v_6105 = v_6104;
        const uint v_6106 = v_6076 + 80u;
        const uint v_6107 = v_6106 + v_shift_50361;
        const bool v_6108 = (v_6107 < v_shift_50361);
        const uint v_6109 = v_6108 ? v_6106 : v_6107;
        const uint v_6110 = min(v_6109, 0x7fffffc0u);
        const float v_6111 = v_raw_buf_50377.Load<float>(v_6110);
        const float v_6112 = v_6111;
        const uint v_6113 = asuint(v_6091);
        const uint v_6116 = asuint(v_6084);
        const uint v_6117 = asuint(v_6098);
        const uint v_6118 = (v_6117 | v_6116);
        const bool v_6119 = (v_6118 != 0u);
        const uint v_6120 = v_6119 ? 0xffffffffu : 0u;
        v_6122 = v_6084;
        v_6123 = v_6113;
        v_6124 = v_6105;
        v_6125 = v_6112;
        v_6126 = v_6120;
    }
    else
    {
        v_6122 = v_5937;
        v_6123 = v_5938;
        v_6124 = v_5939;
        v_6125 = v_5940;
        v_6126 = 0u;
    }
    const uint v_f2i_50603 = asuint(v_6125);
    const uint v_f2i_50602 = asuint(v_6122);
    const bool v_6127 = (v_6123 == 0u);
    const bool v_6128 = (0xffffffffu == v_6126);
    const bool v_6129 = !v_6128;
    const bool v_6130 = (v_6127 || v_6129);
    const float v_6131 = input.tc2.w;
    const float v_6132 = input.tc2.z;
    float v_6236 = 0.0f;
    float v_6237 = 0.0f;
    float v_6238 = 0.0f;
    if (v_6130)
    {
        v_6236 = v_6047;
        v_6237 = v_6048;
        v_6238 = v_6049;
    }
    else
    {
        const uint v_6134 = (v_f2i_50603 & 0x00100000u);
        const bool v_6135 = (v_6134 == 0u);
        float v_6151 = 0.0f;
        if (v_6135)
        {
            const uint v_6142 = (v_f2i_50602 << 5u);
            const uint v_6143 = (v_6142 >> 5u);
            const uint v_htex_cl_50416 = min(v_6143, TITLE_LIMIT);
            Texture2D<float4> v_htex_h_50417 = ResourceDescriptorHeap[v_htex_cl_50416];
            const float4 v_6148 = v_htex_h_50417.Sample(v_s2_50383, float2(v_6132, v_6131));
            const float v_6149 = v_6148.w;
            v_6151 = v_6149;
        }
        else
        {
            const uint v_6137 = (v_f2i_50602 >> 24u);
            const uint v_6138 = (v_6137 & 255u);
            const float v_6139 = (float)v_6138;
            const float v_6140 = asfloat(0x3b808081u) * v_6139;
            v_6151 = v_6140;
        }
        const uint v_6152 = (v_6124 >> 24u);
        const uint v_6153 = (v_6152 & 255u);
        const float v_6154 = (float)v_6153;
        const float v_6155 = asfloat(0x3b808081u) * v_6151;
        const float v_6156 = v_6155 * v_6154;
        const bool v_6157 = (0.0f < v_6156);
        float v_6231 = 0.0f;
        float v_6232 = 0.0f;
        float v_6233 = 0.0f;
        if (v_6157)
        {
            const uint v_6160 = (v_f2i_50603 & 0x00200000u);
            const bool v_6161 = (v_6160 == 0u);
            float v_6181 = 0.0f;
            float v_6182 = 0.0f;
            if (v_6161)
            {
                const uint v_6171 = (v_6123 << 5u);
                const uint v_6172 = (v_6171 >> 5u);
                const uint v_htex_cl_50418 = min(v_6172, TITLE_LIMIT);
                Texture2D<float4> v_htex_h_50419 = ResourceDescriptorHeap[v_htex_cl_50418];
                const float4 v_6177 = v_htex_h_50419.Sample(v_s2_50383, float2(v_6132, v_6131));
                const float v_6178 = v_6177.y;
                const float v_6179 = v_6177.x;
                v_6181 = v_6179;
                v_6182 = v_6178;
            }
            else
            {
                const uint v_6163 = (v_6123 & 255u);
                const float v_6164 = (float)v_6163;
                const float v_6165 = asfloat(0x3b808081u) * v_6164;
                const uint v_6166 = (v_6123 >> 8u);
                const uint v_6167 = (v_6166 & 255u);
                const float v_6168 = (float)v_6167;
                const float v_6169 = asfloat(0x3b808081u) * v_6168;
                v_6181 = v_6165;
                v_6182 = v_6169;
            }
            const float v_6183 = mad(v_6182, 2.0f, -1.0f);
            const float v_6184 = -v_6183;
            const float v_6185 = mad(v_6184, v_6183, 1.0f);
            const float v_6186 = mad(v_6181, 2.0f, -1.0f);
            const float v_6187 = -v_6186;
            const float v_6188 = mad(v_6187, v_6186, v_6185);
            const uint v_6189 = (v_f2i_50603 & 512u);
            const bool v_6190 = (v_6189 == 0u);
            const float v_6191 = max(asfloat(0x38d1b717u), v_6188);
            const float v_6192 = sqrt(v_6191);
            float v_6208 = 0.0f;
            float v_6209 = 0.0f;
            float v_6210 = 0.0f;
            if (v_6190)
            {
                v_6208 = v_6047;
                v_6209 = v_6048;
                v_6210 = v_6049;
            }
            else
            {
                const float v_6195 = v_6186 - v_6049;
                const float v_6196 = mad(v_6195, v_6156, v_6049);
                const float v_6198 = v_6183 - v_6048;
                const float v_6199 = mad(v_6198, v_6156, v_6048);
                const float v_6201 = v_6192 - v_6047;
                const float v_6202 = mad(v_6201, v_6156, v_6047);
                v_6208 = v_6202;
                v_6209 = v_6199;
                v_6210 = v_6196;
            }
            const uint v_6211 = (v_f2i_50603 & 32768u);
            const bool v_6212 = (v_6211 == 0u);
            if (v_6212)
            {
                const float v_6225 = mad(v_6186, v_6156, v_6210);
                const float v_6227 = mad(v_6183, v_6156, v_6209);
                v_6231 = v_6208;
                v_6232 = v_6227;
                v_6233 = v_6225;
            }
            else
            {
                const float v_6214 = v_6192 - v_5615;
                const float v_6215 = mad(v_6214, v_6156, v_5615);
                const float v_6216 = v_6183 - v_5621;
                const float v_6217 = mad(v_6216, v_6156, v_5621);
                const float v_6218 = v_6186 - v_5627;
                const float v_6219 = mad(v_6218, v_6156, v_5627);
                v_6231 = v_6215;
                v_6232 = v_6217;
                v_6233 = v_6219;
            }
        }
        else
        {
            v_6231 = v_6047;
            v_6232 = v_6048;
            v_6233 = v_6049;
        }
        v_6236 = v_6231;
        v_6237 = v_6232;
        v_6238 = v_6233;
    }
    const float v_6240 = v_6238 * v_5623;
    const float v_6242 = mad(v_6237, v_5616, v_6240);
    const float v_6244 = mad(v_6236, v_5570, v_6242);
    const float v_6245 = v_6238 * v_5625;
    const float v_6246 = mad(v_6237, v_5618, v_6245);
    const float v_6247 = mad(v_6236, v_5596, v_6246);
    const uint v_6258 = 276u + v_2204;
    const uint v_6259 = v_6258 + v_shift_50356;
    const bool v_6260 = (v_6259 < v_shift_50356);
    const uint v_6261 = v_6260 ? v_6258 : v_6259;
    const uint v_6262 = min(v_6261, 0x7fffffc0u);
    const float v_6263 = v_raw_buf_50372.Load<float>(v_6262);
    const float v_6264 = v_6263;
    const uint v_6266 = (v_2103 << 5u);
    const uint v_6267 = (v_6266 >> 5u);
    const uint v_htex_cl_50420 = min(v_6267, TITLE_LIMIT);
    Texture2D<float4> v_htex_h_50421 = ResourceDescriptorHeap[v_htex_cl_50420];
    const float4 v_6272 = v_htex_h_50421.Sample(v_hs82_50384, float2(v_236, v_235));
    const float v_6273 = v_6272.y;
    const float v_6274 = v_6272.z;
    const float v_6275 = v_6272.w;
    const float v_6276 = v_6272.x;
    const uint v_6277 = v_103 + 3836u;
    const uint v_6278 = v_6277 + v_shift_50356;
    const bool v_6279 = (v_6278 < v_shift_50356);
    const uint v_6280 = v_6279 ? v_6277 : v_6278;
    const uint v_6281 = min(v_6280, 0x7fffffc0u);
    const float v_6282 = v_raw_buf_50372.Load<float>(v_6281);
    const float v_6283 = v_6282;
    const float v_6284 = v_6238 * v_5622;
    const float v_6285 = mad(v_6237, v_5620, v_6284);
    const float v_6287 = mad(v_6236, v_5603, v_6285);
    const bool v_6288 = (0.0f < v_6264);
    const bool v_6289 = (0.0f > v_6264);
    const bool v_6290 = (v_6288 || v_6289);
    const float v_6291 = asfloat(0xbefcfcfdu) + v_6275;
    const float v_6292 = mad(v_6283, v_6291, asfloat(0x3efcfcfdu));
    const float v_6293 = v_6283 * v_6291;
    float v_6428 = 0.0f;
    float v_6429 = 0.0f;
    float v_6430 = 0.0f;
    float v_6431 = 0.0f;
    float v_6432 = 0.0f;
    float v_6433 = 0.0f;
    float v_6434 = 0.0f;
    float v_6435 = 0.0f;
    float v_6436 = 0.0f;
    if (v_6290)
    {
        const bool v_6301 = (0.5f > v_2235);
        const float v_6302 = 1.0f - v_2235;
        const float v_6305 = v_6301 ? v_2235 : v_6302;
        const uint v_6316 = 148u + v_2204;
        const uint v_6317 = v_6316 + v_shift_50356;
        const bool v_6318 = (v_6317 < v_shift_50356);
        const uint v_6319 = v_6318 ? v_6316 : v_6317;
        const uint v_6320 = min(v_6319, 0x7fffffc0u);
        const float v_6321 = v_raw_buf_50372.Load<float>(v_6320);
        const float v_6322 = v_6321;
        const uint v_6323 = v_103 + 3608u;
        const uint v_6324 = v_6323 + v_shift_50356;
        const bool v_6325 = (v_6324 < v_shift_50356);
        const uint v_6326 = v_6325 ? v_6323 : v_6324;
        const uint v_6327 = min(v_6326, 0x7fffffc0u);
        const float v_6328 = v_raw_buf_50372.Load<float>(v_6327);
        const float v_6329 = v_6328;
        const float v_6331 = v_6305 + v_6305;
        const float v_6332 = log2(v_6331);
        const float v_6333 = v_6332 * v_6322;
        const float v_6334 = exp2(v_6333);
        const float v_6335 = 0.5f * v_6334;
        const float v_6337 = mad(v_6334, -0.5f, 1.0f);
        const float v_6339 = v_6301 ? v_6335 : v_6337;
        const bool v_6341 = (asfloat(0x3d25aee6u) < v_6339);
        const float v_6342 = asfloat(0x3d6147aeu) + v_6339;
        const float v_6343 = v_6341 ? v_6342 : v_6337;
        const float v_6344 = asfloat(0x3f72a76fu) * v_6343;
        const float v_6345 = v_6341 ? v_6344 : v_6337;
        const float v_6346 = log2(v_6345);
        const float v_6347 = v_6341 ? v_6346 : v_6337;
        const float v_6348 = asfloat(0x4019999au) * v_6347;
        const float v_6349 = v_6341 ? v_6348 : v_6337;
        const float v_6350 = v_6341 ? v_6342 : v_6302;
        const float v_6351 = asfloat(0x3f72a76fu) * v_6350;
        const float v_6352 = v_6341 ? v_6351 : v_6302;
        const float v_6353 = log2(v_6352);
        const float v_6354 = v_6341 ? v_6353 : v_6302;
        const float v_6355 = asfloat(0x4019999au) * v_6354;
        const float v_6356 = v_6341 ? v_6355 : v_6302;
        const float v_6357 = v_6341 ? v_6342 : v_6339;
        const float v_6358 = asfloat(0x3f72a76fu) * v_6357;
        const float v_6359 = v_6341 ? v_6358 : v_6339;
        const float v_6360 = log2(v_6359);
        const float v_6361 = v_6341 ? v_6360 : v_6339;
        const float v_6362 = asfloat(0x4019999au) * v_6361;
        const float v_6363 = v_6341 ? v_6362 : v_6339;
        const float v_6364 = exp2(v_6363);
        const float v_6365 = v_6341 ? v_6364 : v_6339;
        const float v_6366 = asfloat(0x3d9e8391u) * v_6365;
        const float v_6367 = v_6341 ? v_6364 : v_6366;
        const float v_6368 = exp2(v_6349);
        const float v_6369 = asfloat(0x3d9e8391u) * v_6339;
        const float v_6370 = v_6341 ? v_6368 : v_6369;
        const float v_6371 = 1.0f - v_6370;
        const float v_6373 = 1.0f - v_5210;
        const float v_6374 = v_6371 * v_6373;
        const float v_6375 = 1.0f - v_6367;
        const float v_6377 = 1.0f - v_5209;
        const float v_6378 = v_6375 * v_6377;
        const float v_6379 = v_6370 * v_5210;
        const float v_6380 = rcp(v_6329);
        const float v_6381 = v_6379 * v_6380;
        const bool v_6383 = (v_6329 > v_5210);
        const float v_6384 = -v_6374;
        const float v_6385 = 1.0f - v_6329;
        const float v_6386 = rcp(v_6385);
        const float v_6387 = mad(v_6384, v_6386, 1.0f);
        const float v_6389 = v_6383 ? v_6381 : v_6387;
        const float v_6390 = exp2(v_6356);
        const float v_6391 = v_6341 ? v_6390 : v_6369;
        const float v_6392 = 1.0f - v_6391;
        const float v_6394 = 1.0f - v_5208;
        const float v_6395 = v_6392 * v_6394;
        const float v_6396 = -v_6395;
        const float v_6397 = mad(v_6396, v_6386, 1.0f);
        const float v_6398 = v_6391 * v_5208;
        const float v_6399 = v_6398 * v_6380;
        const bool v_6402 = (v_6329 > v_5208);
        const float v_6403 = v_6402 ? v_6399 : v_6397;
        const float v_6405 = v_6389 - v_5210;
        const float v_6406 = mad(v_6405, v_6264, v_5210);
        const float v_6407 = v_6367 * v_5209;
        const float v_6408 = v_6407 * v_6380;
        const float v_6410 = -v_6378;
        const float v_6411 = mad(v_6410, v_6386, 1.0f);
        const bool v_6413 = (v_6329 > v_5209);
        const float v_6414 = v_6413 ? v_6408 : v_6411;
        const float v_6416 = v_6403 - v_5208;
        const float v_6417 = mad(v_6416, v_6264, v_5208);
        const float v_6419 = v_6414 - v_5209;
        const float v_6420 = mad(v_6419, v_6264, v_5209);
        v_6428 = v_6417;
        v_6429 = v_6420;
        v_6430 = v_6406;
        v_6431 = v_6411;
        v_6432 = v_6380;
        v_6433 = v_6387;
        v_6434 = v_6397;
        v_6435 = v_6378;
        v_6436 = v_6394;
    }
    else
    {
        v_6428 = v_5208;
        v_6429 = v_5209;
        v_6430 = v_5210;
        v_6431 = v_6291;
        v_6432 = v_6236;
        v_6433 = v_5625;
        v_6434 = v_5618;
        v_6435 = v_5620;
        v_6436 = v_5622;
    }
    const uint v_6447 = 280u + v_2204;
    const uint v_6448 = v_6447 + v_shift_50356;
    const bool v_6449 = (v_6448 < v_shift_50356);
    const uint v_6450 = v_6449 ? v_6447 : v_6448;
    const uint v_6451 = min(v_6450, 0x7fffffc0u);
    const float v_6452 = v_raw_buf_50372.Load<float>(v_6451);
    const float v_6453 = v_6452;
    const bool v_6454 = (0.0f < v_6453);
    const bool v_6455 = (0.0f > v_6453);
    const bool v_6456 = (v_6454 || v_6455);
    float v_6498 = 0.0f;
    float v_6499 = 0.0f;
    float v_6500 = 0.0f;
    if (v_6456)
    {
        const uint v_6469 = v_103 + 3612u;
        const uint v_6470 = v_6469 + v_shift_50356;
        const bool v_6471 = (v_6470 < v_shift_50356);
        const uint v_6472 = v_6471 ? v_6469 : v_6470;
        const uint v_6473 = min(v_6472, 0x7fffffc0u);
        const float v_6474 = v_raw_buf_50372.Load<float>(v_6473);
        const float v_6475 = v_6474;
        const float v_6477 = mad(2.0f, v_2236, v_6430);
        const float v_6478 = mad(v_6475, -2.0f, v_6477);
        const float v_6479 = saturate(v_6478);
        const float v_6480 = v_6479 - v_6430;
        const float v_6481 = mad(v_6480, v_6453, v_6430);
        const float v_6483 = mad(2.0f, v_2236, v_6428);
        const float v_6484 = mad(v_6475, -2.0f, v_6483);
        const float v_6485 = saturate(v_6484);
        const float v_6486 = v_6485 - v_6428;
        const float v_6487 = mad(v_6486, v_6453, v_6428);
        const float v_6489 = mad(2.0f, v_2236, v_6429);
        const float v_6490 = mad(v_6475, -2.0f, v_6489);
        const float v_6491 = saturate(v_6490);
        const float v_6492 = v_6491 - v_6429;
        const float v_6493 = mad(v_6492, v_6453, v_6429);
        v_6498 = v_6487;
        v_6499 = v_6493;
        v_6500 = v_6481;
    }
    else
    {
        v_6498 = v_6428;
        v_6499 = v_6429;
        v_6500 = v_6430;
    }
    const bool v_6501 = (v_5743 <= 0.0f);
    float v_6873 = 0.0f;
    float v_6874 = 0.0f;
    float v_6875 = 0.0f;
    float v_6876 = 0.0f;
    if (v_6501)
    {
        v_6873 = v_6498;
        v_6874 = v_6499;
        v_6875 = v_6500;
        v_6876 = v_5743;
    }
    else
    {
        const bool v_6503 = (0.0f < v_5851);
        float v_6866 = 0.0f;
        float v_6867 = 0.0f;
        float v_6868 = 0.0f;
        if (v_6503)
        {
            const uint v_6516 = v_103 + 3776u;
            const uint v_6517 = v_6516 + v_shift_50356;
            const bool v_6518 = (v_6517 < v_shift_50356);
            const uint v_6519 = v_6518 ? v_6516 : v_6517;
            const uint v_6520 = min(v_6519, 0x7fffffc0u);
            const uint3 v_6521 = v_raw_buf_50372.Load3(v_6520);
            const uint v_6522 = v_6521.x;
            const uint v_6529 = v_6521.y;
            const uint v_6536 = v_6521.z;
            const bool v_6538 = (v_6529 < 0x01000000u);
            if (v_6538)
            {
                v_6866 = v_6498;
                v_6867 = v_6499;
                v_6868 = v_6500;
            }
            else
            {
                const bool v_6540 = (0.5f > v_5719);
                const uint v_6541 = (v_6529 & 255u);
                const float v_6542 = (float)v_6541;
                const uint v_6543 = (v_6529 >> 8u);
                const uint v_6544 = (v_6543 & 255u);
                const float v_6545 = (float)v_6544;
                const uint v_6546 = (v_6529 >> 16u);
                const uint v_6547 = (v_6546 & 255u);
                const float v_6548 = (float)v_6547;
                float v_6572 = 0.0f;
                float v_6573 = 0.0f;
                float v_6574 = 0.0f;
                float v_6575 = 0.0f;
                float v_6576 = 0.0f;
                float v_6577 = 0.0f;
                float v_6578 = 0.0f;
                if (v_6540)
                {
                    const float v_6551 = v_5719 + v_5719;
                    const uint v_6554 = (v_6522 & 255u);
                    const float v_6555 = (float)v_6554;
                    const float v_6556 = v_6542 - v_6555;
                    const float v_6557 = mad(v_6556, v_6551, v_6555);
                    const uint v_6559 = (v_6522 >> 8u);
                    const uint v_6560 = (v_6559 & 255u);
                    const float v_6561 = (float)v_6560;
                    const float v_6562 = v_6545 - v_6561;
                    const float v_6563 = mad(v_6562, v_6551, v_6561);
                    const uint v_6565 = (v_6522 >> 16u);
                    const uint v_6566 = (v_6565 & 255u);
                    const float v_6567 = (float)v_6566;
                    const float v_6568 = v_6548 - v_6567;
                    const float v_6569 = mad(v_6568, v_6551, v_6567);
                    v_6572 = v_6556;
                    v_6573 = v_6562;
                    v_6574 = v_6568;
                    v_6575 = v_6569;
                    v_6576 = v_6563;
                    v_6577 = v_6557;
                    v_6578 = v_6551;
                }
                else
                {
                    v_6572 = v_6542;
                    v_6573 = v_6545;
                    v_6574 = v_6548;
                    v_6575 = v_6431;
                    v_6576 = v_6432;
                    v_6577 = v_6433;
                    v_6578 = v_6434;
                }
                float v_6603 = 0.0f;
                float v_6604 = 0.0f;
                float v_6605 = 0.0f;
                float v_6606 = 0.0f;
                if (v_6540)
                {
                    v_6603 = v_6575;
                    v_6604 = v_6576;
                    v_6605 = v_6577;
                    v_6606 = v_6578;
                }
                else
                {
                    const float v_6580 = v_5719 + -0.5f;
                    const float v_6581 = v_6580 * 2.0f;
                    const uint v_6583 = (v_6536 >> 16u);
                    const uint v_6584 = (v_6583 & 255u);
                    const float v_6585 = (float)v_6584;
                    const float v_6586 = v_6585 - v_6574;
                    const float v_6587 = mad(v_6586, v_6581, v_6574);
                    const uint v_6588 = (v_6536 >> 8u);
                    const uint v_6589 = (v_6588 & 255u);
                    const float v_6590 = (float)v_6589;
                    const float v_6591 = v_6590 - v_6573;
                    const float v_6592 = mad(v_6591, v_6581, v_6573);
                    const uint v_6593 = (v_6536 & 255u);
                    const float v_6594 = (float)v_6593;
                    const float v_6595 = v_6594 - v_6572;
                    const float v_6596 = mad(v_6595, v_6581, v_6572);
                    v_6603 = v_6587;
                    v_6604 = v_6592;
                    v_6605 = v_6596;
                    v_6606 = v_6581;
                }
                const float v_6608 = asfloat(0x3b808081u) * v_6605;
                const uint v_6609 = (v_6529 >> 24u);
                const uint v_6610 = (v_6609 & 255u);
                const float v_6611 = (float)v_6610;
                const float v_6612 = asfloat(0x3b808081u) * v_6611;
                const float v_6613 = mad(asfloat(0xbb808081u), v_6611, 1.0f);
                const float v_6614 = v_6613 * v_5719;
                const float v_6615 = mad(v_6608, v_6612, v_6614);
                const float v_6617 = asfloat(0x3b808081u) * v_6604;
                const float v_6618 = mad(v_6617, v_6612, v_6614);
                const float v_6620 = asfloat(0x3b808081u) * v_6603;
                const float v_6621 = mad(v_6620, v_6612, v_6614);
                const uint v_6632 = v_103 + 3792u;
                const uint v_6633 = v_6632 + v_shift_50356;
                const bool v_6634 = (v_6633 < v_shift_50356);
                const uint v_6635 = v_6634 ? v_6632 : v_6633;
                const uint v_6636 = min(v_6635, 0x7fffffc0u);
                const uint3 v_6637 = v_raw_buf_50372.Load3(v_6636);
                const uint v_6638 = v_6637.x;
                const uint v_6645 = v_6637.y;
                const uint v_6652 = v_6637.z;
                const uint v_6654 = (v_6645 & 255u);
                const float v_6655 = (float)v_6654;
                const uint v_6656 = (v_6645 >> 8u);
                const uint v_6657 = (v_6656 & 255u);
                const float v_6658 = (float)v_6657;
                const uint v_6659 = (v_6645 >> 16u);
                const uint v_6660 = (v_6659 & 255u);
                const float v_6661 = (float)v_6660;
                float v_6684 = 0.0f;
                float v_6685 = 0.0f;
                float v_6686 = 0.0f;
                float v_6687 = 0.0f;
                float v_6688 = 0.0f;
                float v_6689 = 0.0f;
                if (v_6540)
                {
                    const uint v_6665 = (v_6638 & 255u);
                    const float v_6666 = (float)v_6665;
                    const float v_6667 = v_6655 - v_6666;
                    const float v_6668 = v_5719 + v_5719;
                    const float v_6669 = mad(v_6667, v_6668, v_6666);
                    const uint v_6671 = (v_6638 >> 8u);
                    const uint v_6672 = (v_6671 & 255u);
                    const float v_6673 = (float)v_6672;
                    const float v_6674 = v_6658 - v_6673;
                    const float v_6675 = mad(v_6674, v_6668, v_6673);
                    const uint v_6677 = (v_6638 >> 16u);
                    const uint v_6678 = (v_6677 & 255u);
                    const float v_6679 = (float)v_6678;
                    const float v_6680 = v_6661 - v_6679;
                    const float v_6681 = mad(v_6680, v_6668, v_6679);
                    v_6684 = v_6667;
                    v_6685 = v_6680;
                    v_6686 = v_6674;
                    v_6687 = v_6681;
                    v_6688 = v_6675;
                    v_6689 = v_6669;
                }
                else
                {
                    v_6684 = v_6655;
                    v_6685 = v_6661;
                    v_6686 = v_6658;
                    v_6687 = v_6606;
                    v_6688 = v_6435;
                    v_6689 = v_6436;
                }
                float v_6713 = 0.0f;
                float v_6714 = 0.0f;
                float v_6715 = 0.0f;
                if (v_6540)
                {
                    v_6713 = v_6687;
                    v_6714 = v_6688;
                    v_6715 = v_6689;
                }
                else
                {
                    const float v_6691 = v_5719 + -0.5f;
                    const float v_6692 = v_6691 * 2.0f;
                    const uint v_6694 = (v_6652 >> 16u);
                    const uint v_6695 = (v_6694 & 255u);
                    const float v_6696 = (float)v_6695;
                    const float v_6697 = v_6696 - v_6685;
                    const float v_6698 = mad(v_6697, v_6692, v_6685);
                    const uint v_6699 = (v_6652 >> 8u);
                    const uint v_6700 = (v_6699 & 255u);
                    const float v_6701 = (float)v_6700;
                    const float v_6702 = v_6701 - v_6686;
                    const float v_6703 = mad(v_6702, v_6692, v_6686);
                    const uint v_6704 = (v_6652 & 255u);
                    const float v_6705 = (float)v_6704;
                    const float v_6706 = v_6705 - v_6684;
                    const float v_6707 = mad(v_6706, v_6692, v_6684);
                    v_6713 = v_6698;
                    v_6714 = v_6703;
                    v_6715 = v_6707;
                }
                const uint v_6716 = (v_6645 >> 24u);
                const uint v_6717 = (v_6716 & 255u);
                const float v_6718 = (float)v_6717;
                const float v_6719 = asfloat(0x3b808081u) * v_6718;
                const float v_6720 = v_6719 * v_5722;
                const float v_6722 = asfloat(0x3b808081u) * v_6715;
                const float v_6723 = v_6720 * v_6722;
                const float v_6724 = -v_6719;
                const float v_6725 = mad(v_6724, v_5722, 1.0f);
                const float v_6726 = mad(v_6725, v_6615, v_6723);
                const float v_6728 = asfloat(0x3b808081u) * v_6714;
                const float v_6729 = v_6728 * v_6720;
                const float v_6730 = mad(v_6725, v_6618, v_6729);
                const float v_6732 = asfloat(0x3b808081u) * v_6713;
                const float v_6733 = v_6732 * v_6720;
                const float v_6734 = mad(v_6725, v_6621, v_6733);
                const uint v_6745 = v_103 + 3808u;
                const uint v_6746 = v_6745 + v_shift_50356;
                const bool v_6747 = (v_6746 < v_shift_50356);
                const uint v_6748 = v_6747 ? v_6745 : v_6746;
                const uint v_6749 = min(v_6748, 0x7fffffc0u);
                const uint3 v_6750 = v_raw_buf_50372.Load3(v_6749);
                const uint v_6751 = v_6750.x;
                const uint v_6758 = v_6750.y;
                const uint v_6765 = v_6750.z;
                const uint v_6767 = (v_6758 & 255u);
                const float v_6768 = (float)v_6767;
                const uint v_6769 = (v_6758 >> 8u);
                const uint v_6770 = (v_6769 & 255u);
                const float v_6771 = (float)v_6770;
                const uint v_6772 = (v_6758 >> 16u);
                const uint v_6773 = (v_6772 & 255u);
                const float v_6774 = (float)v_6773;
                float v_6799 = 0.0f;
                float v_6800 = 0.0f;
                float v_6801 = 0.0f;
                float v_6802 = 0.0f;
                float v_6803 = 0.0f;
                float v_6804 = 0.0f;
                float v_6805 = 0.0f;
                if (v_6540)
                {
                    const uint v_6780 = (v_6751 & 255u);
                    const float v_6781 = (float)v_6780;
                    const float v_6782 = v_6768 - v_6781;
                    const float v_6783 = v_5719 + v_5719;
                    const float v_6784 = mad(v_6782, v_6783, v_6781);
                    const uint v_6786 = (v_6751 >> 8u);
                    const uint v_6787 = (v_6786 & 255u);
                    const float v_6788 = (float)v_6787;
                    const float v_6789 = v_6771 - v_6788;
                    const float v_6790 = mad(v_6789, v_6783, v_6788);
                    const uint v_6792 = (v_6751 >> 16u);
                    const uint v_6793 = (v_6792 & 255u);
                    const float v_6794 = (float)v_6793;
                    const float v_6795 = v_6774 - v_6794;
                    const float v_6796 = mad(v_6795, v_6783, v_6794);
                    v_6799 = v_6782;
                    v_6800 = v_6789;
                    v_6801 = v_6783;
                    v_6802 = v_6795;
                    v_6803 = v_6796;
                    v_6804 = v_6790;
                    v_6805 = v_6784;
                }
                else
                {
                    v_6799 = v_6768;
                    v_6800 = v_6771;
                    v_6801 = v_5719;
                    v_6802 = v_6774;
                    v_6803 = v_6728;
                    v_6804 = v_6732;
                    v_6805 = v_6714;
                }
                float v_6829 = 0.0f;
                float v_6830 = 0.0f;
                float v_6831 = 0.0f;
                if (v_6540)
                {
                    v_6829 = v_6803;
                    v_6830 = v_6804;
                    v_6831 = v_6805;
                }
                else
                {
                    const float v_6807 = v_6801 + -0.5f;
                    const float v_6808 = v_6807 * 2.0f;
                    const uint v_6810 = (v_6765 >> 16u);
                    const uint v_6811 = (v_6810 & 255u);
                    const float v_6812 = (float)v_6811;
                    const float v_6813 = v_6812 - v_6802;
                    const float v_6814 = mad(v_6813, v_6808, v_6802);
                    const uint v_6815 = (v_6765 >> 8u);
                    const uint v_6816 = (v_6815 & 255u);
                    const float v_6817 = (float)v_6816;
                    const float v_6818 = v_6817 - v_6800;
                    const float v_6819 = mad(v_6818, v_6808, v_6800);
                    const uint v_6820 = (v_6765 & 255u);
                    const float v_6821 = (float)v_6820;
                    const float v_6822 = v_6821 - v_6799;
                    const float v_6823 = mad(v_6822, v_6808, v_6799);
                    v_6829 = v_6814;
                    v_6830 = v_6819;
                    v_6831 = v_6823;
                }
                const uint v_6832 = (v_6758 >> 24u);
                const uint v_6833 = (v_6832 & 255u);
                const float v_6834 = (float)v_6833;
                const float v_6835 = asfloat(0x3b808081u) * v_6834;
                const float v_6836 = v_6835 * v_5720;
                const float v_6838 = asfloat(0x3b808081u) * v_6831;
                const float v_6839 = v_6836 * v_6838;
                const float v_6840 = -v_6835;
                const float v_6841 = mad(v_6840, v_5720, 1.0f);
                const float v_6842 = mad(v_6841, v_6726, v_6839);
                const float v_6844 = asfloat(0x3b808081u) * v_6830;
                const float v_6845 = v_6844 * v_6836;
                const float v_6846 = mad(v_6841, v_6730, v_6845);
                const float v_6848 = asfloat(0x3b808081u) * v_6829;
                const float v_6849 = v_6848 * v_6836;
                const float v_6850 = mad(v_6841, v_6734, v_6849);
                const float v_6852 = 1.0f - v_5851;
                const float v_6853 = v_6852 * v_6500;
                const float v_6854 = mad(v_6842, v_5851, v_6853);
                const float v_6856 = v_6852 * v_6498;
                const float v_6857 = mad(v_6846, v_5851, v_6856);
                const float v_6859 = v_6852 * v_6499;
                const float v_6860 = mad(v_6850, v_5851, v_6859);
                v_6866 = v_6857;
                v_6867 = v_6860;
                v_6868 = v_6854;
            }
        }
        else
        {
            v_6866 = v_6498;
            v_6867 = v_6499;
            v_6868 = v_6500;
        }
        v_6873 = v_6866;
        v_6874 = v_6867;
        v_6875 = v_6868;
        v_6876 = v_5851;
    }
    const uint v_6887 = v_103 + 3644u;
    const uint v_6888 = v_6887 + v_shift_50356;
    const bool v_6889 = (v_6888 < v_shift_50356);
    const uint v_6890 = v_6889 ? v_6887 : v_6888;
    const uint v_6891 = min(v_6890, 0x7fffffc0u);
    const uint v_6892 = v_raw_buf_50372.Load(v_6891);
    const uint v_6893 = v_6892;
    const uint v_6894 = v_103 + 3632u;
    const uint v_6895 = v_6894 + v_shift_50356;
    const bool v_6896 = (v_6895 < v_shift_50356);
    const uint v_6897 = v_6896 ? v_6894 : v_6895;
    const uint v_6898 = min(v_6897, 0x7fffffc0u);
    const float v_6899 = v_raw_buf_50372.Load<float>(v_6898);
    const float v_6900 = v_6899;
    const uint v_6902 = (v_6893 & 255u);
    const float v_6903 = (float)v_6902;
    const float v_6904 = v_6900 * v_6276;
    const uint v_6905 = (v_6893 >> 16u);
    const uint v_6906 = (v_6905 & 255u);
    const float v_6907 = (float)v_6906;
    const float v_6908 = asfloat(0x3b808081u) * v_6907;
    const bool v_6909 = (v_6904 > v_6908);
    uint v_6992 = 0u;
    float v_6993 = 0.0f;
    float v_6994 = 0.0f;
    float v_6995 = 0.0f;
    float v_6996 = 0.0f;
    float v_6997 = 0.0f;
    if (v_6909)
    {
        const uint v_6914 = (v_6893 >> 8u);
        const uint v_6915 = (v_6914 & 255u);
        const float v_6916 = (float)v_6915;
        const float v_6917 = v_6916 - v_6903;
        const float v_6918 = mad(asfloat(0xbb808081u), v_6903, v_6276);
        const uint v_6929 = v_103 + 3636u;
        const uint v_6930 = v_6929 + v_shift_50356;
        const bool v_6931 = (v_6930 < v_shift_50356);
        const uint v_6932 = v_6931 ? v_6929 : v_6930;
        const uint v_6933 = min(v_6932, 0x7fffffc0u);
        const uint2 v_6934 = v_raw_buf_50372.Load2(v_6933);
        const uint v_6935 = v_6934.x;
        const uint v_6942 = v_6934.y;
        const float v_6943 = asfloat(0x3b808081u) * v_6917;
        const float v_6944 = rcp(v_6943);
        const float v_6945 = v_6918 * v_6944;
        const float v_6946 = saturate(v_6945);
        const float v_6947 = mad(-2.0f, v_6946, asfloat(0x40400000u));
        const float v_6948 = v_6946 * v_6946;
        const float v_6949 = v_6948 * v_6947;
        const uint v_6951 = (v_6935 & 255u);
        const float v_6952 = (float)v_6951;
        const uint v_6954 = (v_6942 & 255u);
        const float v_6955 = (float)v_6954;
        const float v_6956 = v_6955 - v_6952;
        const float v_6957 = mad(v_6949, v_6956, v_6952);
        const uint v_6958 = (v_6935 >> 8u);
        const uint v_6959 = (v_6958 & 255u);
        const float v_6960 = (float)v_6959;
        const uint v_6961 = (v_6942 >> 8u);
        const uint v_6962 = (v_6961 & 255u);
        const float v_6963 = (float)v_6962;
        const float v_6964 = v_6963 - v_6960;
        const float v_6965 = mad(v_6949, v_6964, v_6960);
        const uint v_6966 = (v_6935 >> 16u);
        const uint v_6967 = (v_6966 & 255u);
        const float v_6968 = (float)v_6967;
        const uint v_6969 = (v_6942 >> 16u);
        const uint v_6970 = (v_6969 & 255u);
        const float v_6971 = (float)v_6970;
        const float v_6972 = v_6971 - v_6968;
        const float v_6973 = mad(v_6949, v_6972, v_6968);
        const float v_6975 = -v_6875;
        const float v_6976 = mad(asfloat(0x3b808081u), v_6957, v_6975);
        const float v_6978 = -v_6873;
        const float v_6979 = mad(asfloat(0x3b808081u), v_6965, v_6978);
        const float v_6981 = -v_6874;
        const float v_6982 = mad(asfloat(0x3b808081u), v_6973, v_6981);
        const float v_6983 = mad(v_6982, v_6904, v_6874);
        const float v_6986 = mad(v_6976, v_6904, v_6875);
        const float v_6988 = mad(v_6979, v_6904, v_6873);
        v_6992 = v_6929;
        v_6993 = v_6988;
        v_6994 = v_6983;
        v_6995 = v_6986;
        v_6996 = v_6976;
        v_6997 = v_6979;
    }
    else
    {
        v_6992 = v_6893;
        v_6993 = v_6873;
        v_6994 = v_6874;
        v_6995 = v_6875;
        v_6996 = v_6903;
        v_6997 = v_6908;
    }
    const bool v_6998 = (v_5736 == 0.0f);
    uint v_7041 = 0u;
    float v_7042 = 0.0f;
    float v_7043 = 0.0f;
    float v_7044 = 0.0f;
    float v_7045 = 0.0f;
    if (v_6998)
    {
        v_7041 = 0u;
        v_7042 = v_2396;
        v_7043 = v_6904;
        v_7044 = v_6996;
        v_7045 = v_6997;
    }
    else
    {
        const float v_7000 = 1.0f - v_6273;
        const float v_7001 = 1.0f - v_2396;
        const float v_7002 = v_7000 * v_7001;
        const uint v_7013 = v_103 + 3604u;
        const uint v_7014 = v_7013 + v_shift_50356;
        const bool v_7015 = (v_7014 < v_shift_50356);
        const uint v_7016 = v_7015 ? v_7013 : v_7014;
        const uint v_7017 = min(v_7016, 0x7fffffc0u);
        const float v_7018 = v_raw_buf_50372.Load<float>(v_7017);
        const float v_7019 = v_7018;
        const float v_7020 = 1.0f - v_7019;
        const float v_7021 = rcp(v_7020);
        const float v_7022 = -v_7002;
        const float v_7023 = mad(v_7022, v_7021, 1.0f);
        const bool v_7024 = (v_7019 > v_2396);
        const float v_7026 = rcp(v_7019);
        const float v_7027 = v_6273 * v_2396;
        const float v_7028 = v_7027 * v_7026;
        const float v_7030 = v_7024 ? v_7028 : v_7023;
        const float v_7032 = v_7030 - v_2396;
        const float v_7033 = mad(v_5736, v_7032, v_2396);
        v_7041 = v_7013;
        v_7042 = v_7033;
        v_7043 = v_7032;
        v_7044 = v_7028;
        v_7045 = v_7027;
    }
    uint v_7576 = 0u;
    uint v_7577 = 0u;
    float v_7578 = 0.0f;
    uint v_7579 = 0u;
    float v_7580 = 0.0f;
    float v_7581 = 0.0f;
    uint v_7582 = 0u;
    float v_7583 = 0.0f;
    float v_7584 = 0.0f;
    float v_7585 = 0.0f;
    float v_7586 = 0.0f;
    float v_7587 = 0.0f;
    if (v_2408)
    {
        const uint v_7061 = v_2406 + v_shift_50356;
        const bool v_7062 = (v_7061 < v_shift_50356);
        const uint v_7063 = v_7062 ? v_2406 : v_7061;
        const uint v_7064 = min(v_7063, 0x7fffffc0u);
        const uint v_7065 = v_raw_buf_50372.Load(v_7064);
        const uint v_7066 = v_7065;
        const uint v_7067 = 2192u + v_2204;
        const uint v_7068 = v_7067 + v_shift_50356;
        const bool v_7069 = (v_7068 < v_shift_50356);
        const uint v_7070 = v_7069 ? v_7067 : v_7068;
        const uint v_7071 = min(v_7070, 0x7fffffc0u);
        const uint4 v_7072 = v_raw_buf_50372.Load4(v_7071);
        const uint v_7073 = v_7072.y;
        const uint v_7074 = v_7072.z;
        const uint v_7075 = v_7072.w;
        const uint v_7076 = v_7072.x;
        const uint v_7078 = (v_7066 << 5u);
        const uint v_7080 = (v_7076 << 4u);
        const uint v_wf_tshr_50054 = (v_7078 >> 5u);
        const uint v_wf_tidx_50055 = min(v_wf_tshr_50054, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50422 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50055)];
        const uint v_wf_sshr_50058 = (v_7080 >> 4u);
        const uint v_wf_sidx_50059 = min(v_wf_sshr_50058, 2047u);
        SamplerState v_wf_smp_h_50453 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50059)];
        const float4 v_wf_smp_50062 = v_wf_tex_50422.Sample(v_wf_smp_h_50453, float2(v_240, v_239));
        const float v_wf_ch_50063 = v_wf_smp_50062.x;
        const uint v_7143 = 2068u + v_2204;
        const uint v_7144 = v_7143 + v_shift_50356;
        const bool v_7145 = (v_7144 < v_shift_50356);
        const uint v_7146 = v_7145 ? v_7143 : v_7144;
        const uint v_7147 = min(v_7146, 0x7fffffc0u);
        const uint3 v_7148 = v_raw_buf_50372.Load3(v_7147);
        const uint v_7149 = v_7148.y;
        const uint v_7150 = v_7148.z;
        const uint v_7151 = v_7148.x;
        const uint v_7153 = (v_7151 << 5u);
        const uint v_7155 = (v_7073 << 4u);
        const uint v_wf_tshr_50064 = (v_7153 >> 5u);
        const uint v_wf_tidx_50065 = min(v_wf_tshr_50064, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50423 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50065)];
        const uint v_wf_sshr_50068 = (v_7155 >> 4u);
        const uint v_wf_sidx_50069 = min(v_wf_sshr_50068, 2047u);
        SamplerState v_wf_smp_h_50454 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50069)];
        const float4 v_wf_smp_50072 = v_wf_tex_50423.Sample(v_wf_smp_h_50454, float2(v_238, v_237));
        const float v_wf_ch_50073 = v_wf_smp_50072.x;
        const uint v_7210 = (v_7149 << 5u);
        const uint v_7212 = (v_7074 << 4u);
        const uint v_wf_tshr_50074 = (v_7210 >> 5u);
        const uint v_wf_tidx_50075 = min(v_wf_tshr_50074, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50424 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50075)];
        const uint v_wf_sshr_50078 = (v_7212 >> 4u);
        const uint v_wf_sidx_50079 = min(v_wf_sshr_50078, 2047u);
        SamplerState v_wf_smp_h_50455 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50079)];
        const float4 v_wf_smp_50082 = v_wf_tex_50424.Sample(v_wf_smp_h_50455, float2(v_244, v_243));
        const float v_wf_ch_50083 = v_wf_smp_50082.x;
        const uint v_7267 = (v_7150 << 5u);
        const uint v_7269 = (v_7075 << 4u);
        const uint v_wf_tshr_50084 = (v_7267 >> 5u);
        const uint v_wf_tidx_50085 = min(v_wf_tshr_50084, TITLE_LIMIT);
        Texture2D<float4> v_wf_tex_50425 = ResourceDescriptorHeap[NonUniformResourceIndex(v_wf_tidx_50085)];
        const uint v_wf_sshr_50088 = (v_7269 >> 4u);
        const uint v_wf_sidx_50089 = min(v_wf_sshr_50088, 2047u);
        SamplerState v_wf_smp_h_50456 = SamplerDescriptorHeap[NonUniformResourceIndex(v_wf_sidx_50089)];
        const float4 v_wf_smp_50092 = v_wf_tex_50425.Sample(v_wf_smp_h_50456, float2(v_242, v_241));
        const float v_wf_ch_50093 = v_wf_smp_50092.x;
        const uint v_7332 = 796u + v_2204;
        const uint v_7333 = v_7332 + v_shift_50356;
        const bool v_7334 = (v_7333 < v_shift_50356);
        const uint v_7335 = v_7334 ? v_7332 : v_7333;
        const uint v_7336 = min(v_7335, 0x7fffffc0u);
        const uint v_7337 = v_raw_buf_50372.Load(v_7336);
        const uint v_7338 = v_7337;
        const uint v_7339 = 1052u + v_2204;
        const uint v_7340 = v_7339 + v_shift_50356;
        const bool v_7341 = (v_7340 < v_shift_50356);
        const uint v_7342 = v_7341 ? v_7339 : v_7340;
        const uint v_7343 = min(v_7342, 0x7fffffc0u);
        const uint v_7344 = v_raw_buf_50372.Load(v_7343);
        const uint v_7345 = v_7344;
        const uint v_7346 = 1308u + v_2204;
        const uint v_7347 = v_7346 + v_shift_50356;
        const bool v_7348 = (v_7347 < v_shift_50356);
        const uint v_7349 = v_7348 ? v_7346 : v_7347;
        const uint v_7350 = min(v_7349, 0x7fffffc0u);
        const uint v_7351 = v_raw_buf_50372.Load(v_7350);
        const uint v_7352 = v_7351;
        const uint v_7353 = 1564u + v_2204;
        const uint v_7354 = v_7353 + v_shift_50356;
        const bool v_7355 = (v_7354 < v_shift_50356);
        const uint v_7356 = v_7355 ? v_7353 : v_7354;
        const uint v_7357 = min(v_7356, 0x7fffffc0u);
        const uint v_7358 = v_raw_buf_50372.Load(v_7357);
        const uint v_7359 = v_7358;
        const uint v_7360 = 2588u + v_2204;
        const uint v_7361 = v_7360 + v_shift_50356;
        const bool v_7362 = (v_7361 < v_shift_50356);
        const uint v_7363 = v_7362 ? v_7360 : v_7361;
        const uint v_7364 = min(v_7363, 0x7fffffc0u);
        const uint v_7365 = v_raw_buf_50372.Load(v_7364);
        const uint v_7366 = v_7365;
        const uint v_7368 = (v_7366 & 255u);
        const float v_7369 = (float)v_7368;
        const float v_7371 = -v_7042;
        const float v_7372 = mad(asfloat(0x3b808081u), v_7369, v_7371);
        const uint v_7373 = 3100u + v_2204;
        const uint v_7374 = v_7373 + v_shift_50356;
        const bool v_7375 = (v_7374 < v_shift_50356);
        const uint v_7376 = v_7375 ? v_7373 : v_7374;
        const uint v_7377 = min(v_7376, 0x7fffffc0u);
        const uint v_7378 = v_raw_buf_50372.Load(v_7377);
        const uint v_7379 = v_7378;
        const uint v_7380 = 3228u + v_2204;
        const uint v_7381 = v_7380 + v_shift_50356;
        const bool v_7382 = (v_7381 < v_shift_50356);
        const uint v_7383 = v_7382 ? v_7380 : v_7381;
        const uint v_7384 = min(v_7383, 0x7fffffc0u);
        const uint v_7385 = v_raw_buf_50372.Load(v_7384);
        const uint v_7386 = v_7385;
        const uint v_7387 = (v_7366 >> 8u);
        const uint v_7388 = (v_7387 & 255u);
        const float v_7389 = (float)v_7388;
        const float v_7390 = asfloat(0x3b808081u) * v_7389;
        const float v_7391 = v_7390 * v_7372;
        const uint v_7392 = (v_7366 >> 16u);
        const uint v_7393 = (v_7392 & 255u);
        const float v_7394 = (float)v_7393;
        const float v_7396 = -v_2339;
        const float v_7397 = mad(asfloat(0x3b808081u), v_7394, v_7396);
        const uint v_7399 = (v_7338 >> 2u);
        const uint v_7400 = (1u & v_7399);
        const bool v_7401 = (1u == v_7400);
        const float v_7402 = v_7401 ? 1.0f : 0.0f;
        const float v_7404 = mad(v_7402, -2.0f, 1.0f);
        const float v_7406 = mad(v_7404, v_wf_ch_50063, v_7402);
        const uint v_7408 = (v_7345 >> 2u);
        const uint v_7409 = (1u & v_7408);
        const bool v_7410 = (1u == v_7409);
        const float v_7411 = v_7410 ? 1.0f : 0.0f;
        const float v_7413 = mad(v_7411, -2.0f, 1.0f);
        const float v_7415 = mad(v_7413, v_wf_ch_50073, v_7411);
        const uint v_7416 = 2844u + v_2204;
        const uint v_7417 = v_7416 + v_shift_50356;
        const bool v_7418 = (v_7417 < v_shift_50356);
        const uint v_7419 = v_7418 ? v_7416 : v_7417;
        const uint v_7420 = min(v_7419, 0x7fffffc0u);
        const uint v_7421 = v_raw_buf_50372.Load(v_7420);
        const uint v_7422 = v_7421;
        const uint v_7423 = 2716u + v_2204;
        const uint v_7424 = v_7423 + v_shift_50356;
        const bool v_7425 = (v_7424 < v_shift_50356);
        const uint v_7426 = v_7425 ? v_7423 : v_7424;
        const uint v_7427 = min(v_7426, 0x7fffffc0u);
        const uint v_7428 = v_raw_buf_50372.Load(v_7427);
        const uint v_7429 = v_7428;
        const uint v_7430 = 3356u + v_2204;
        const uint v_7431 = v_7430 + v_shift_50356;
        const bool v_7432 = (v_7431 < v_shift_50356);
        const uint v_7433 = v_7432 ? v_7430 : v_7431;
        const uint v_7434 = min(v_7433, 0x7fffffc0u);
        const uint v_7435 = v_raw_buf_50372.Load(v_7434);
        const uint v_7436 = v_7435;
        const uint v_7437 = 3484u + v_2204;
        const uint v_7438 = v_7437 + v_shift_50356;
        const bool v_7439 = (v_7438 < v_shift_50356);
        const uint v_7440 = v_7439 ? v_7437 : v_7438;
        const uint v_7441 = min(v_7440, 0x7fffffc0u);
        const uint v_7442 = v_raw_buf_50372.Load(v_7441);
        const uint v_7443 = v_7442;
        const float v_7444 = mad(v_7391, v_7406, v_7042);
        const float v_7445 = -v_6293;
        const float v_7446 = mad(v_7406, -0.5f, v_7445);
        const uint v_7448 = (v_7379 & 255u);
        const float v_7449 = (float)v_7448;
        const float v_7450 = asfloat(0x3b808081u) * v_7449;
        const float v_7451 = mad(v_7450, v_7446, v_6292);
        const uint v_7452 = 2972u + v_2204;
        const uint v_7453 = v_7452 + v_shift_50356;
        const bool v_7454 = (v_7453 < v_shift_50356);
        const uint v_7455 = v_7454 ? v_7452 : v_7453;
        const uint v_7456 = min(v_7455, 0x7fffffc0u);
        const uint v_7457 = v_raw_buf_50372.Load(v_7456);
        const uint v_7458 = v_7457;
        const uint v_7460 = (v_7352 >> 2u);
        const uint v_7461 = (1u & v_7460);
        const bool v_7462 = (1u == v_7461);
        const float v_7463 = v_7462 ? 1.0f : 0.0f;
        const float v_7465 = mad(v_7463, -2.0f, 1.0f);
        const float v_7467 = mad(v_7465, v_wf_ch_50083, v_7463);
        const uint v_7468 = (v_7366 >> 24u);
        const uint v_7469 = (v_7468 & 255u);
        const float v_7470 = (float)v_7469;
        const float v_7471 = asfloat(0x3b808081u) * v_7470;
        const float v_7472 = v_7471 * v_7406;
        const float v_7473 = mad(v_7472, v_7397, v_2339);
        const uint v_7475 = (v_7386 & 255u);
        const float v_7476 = (float)v_7475;
        const float v_7477 = mad(v_7415, -0.5f, asfloat(0x3efcfcfdu));
        const float v_7478 = v_7477 - v_7451;
        const float v_7479 = asfloat(0x3b808081u) * v_7478;
        const float v_7480 = mad(v_7479, v_7476, v_7451);
        const uint v_7482 = (v_7429 & 255u);
        const float v_7483 = (float)v_7482;
        const float v_7484 = -v_7444;
        const float v_7485 = mad(asfloat(0x3b808081u), v_7483, v_7484);
        const uint v_7486 = (v_7429 >> 16u);
        const uint v_7487 = (v_7486 & 255u);
        const float v_7488 = (float)v_7487;
        const float v_7489 = -v_7473;
        const float v_7490 = mad(asfloat(0x3b808081u), v_7488, v_7489);
        const uint v_7492 = (v_7359 >> 2u);
        const uint v_7493 = (1u & v_7492);
        const bool v_7494 = (1u == v_7493);
        const float v_7495 = v_7494 ? 1.0f : 0.0f;
        const float v_7497 = mad(v_7495, -2.0f, 1.0f);
        const float v_7499 = mad(v_7497, v_wf_ch_50093, v_7495);
        const uint v_7500 = (v_7429 >> 8u);
        const uint v_7501 = (v_7500 & 255u);
        const float v_7502 = (float)v_7501;
        const float v_7503 = asfloat(0x3b808081u) * v_7415;
        const float v_7504 = v_7503 * v_7502;
        const float v_7505 = mad(v_7504, v_7485, v_7444);
        const uint v_7506 = (v_7429 >> 24u);
        const uint v_7507 = (v_7506 & 255u);
        const float v_7508 = (float)v_7507;
        const float v_7509 = v_7503 * v_7508;
        const float v_7510 = mad(v_7509, v_7490, v_7473);
        const uint v_7512 = (v_7436 & 255u);
        const float v_7513 = (float)v_7512;
        const float v_7514 = mad(v_7467, -0.5f, asfloat(0x3efcfcfdu));
        const float v_7515 = v_7514 - v_7480;
        const float v_7516 = asfloat(0x3b808081u) * v_7515;
        const float v_7517 = mad(v_7516, v_7513, v_7480);
        const uint v_7519 = (v_7422 >> 24u);
        const uint v_7520 = (v_7519 & 255u);
        const float v_7521 = (float)v_7520;
        const float v_7522 = asfloat(0x3b808081u) * v_7467;
        const float v_7523 = v_7522 * v_7521;
        const uint v_7524 = (v_7422 >> 16u);
        const uint v_7525 = (v_7524 & 255u);
        const float v_7526 = (float)v_7525;
        const float v_7527 = -v_7510;
        const float v_7528 = mad(asfloat(0x3b808081u), v_7526, v_7527);
        const float v_7529 = mad(v_7523, v_7528, v_7510);
        const uint v_7530 = (v_7422 >> 8u);
        const uint v_7531 = (v_7530 & 255u);
        const float v_7532 = (float)v_7531;
        const float v_7533 = v_7522 * v_7532;
        const uint v_7534 = (v_7422 & 255u);
        const float v_7535 = (float)v_7534;
        const float v_7536 = -v_7505;
        const float v_7537 = mad(asfloat(0x3b808081u), v_7535, v_7536);
        const float v_7538 = mad(v_7533, v_7537, v_7505);
        const uint v_7540 = (v_7443 & 255u);
        const float v_7541 = (float)v_7540;
        const float v_7542 = mad(v_7499, -0.5f, asfloat(0x3efcfcfdu));
        const float v_7543 = v_7542 - v_7517;
        const float v_7544 = asfloat(0x3b808081u) * v_7543;
        const float v_7545 = mad(v_7544, v_7541, v_7517);
        const uint v_7547 = (v_7458 >> 16u);
        const uint v_7548 = (v_7547 & 255u);
        const float v_7549 = (float)v_7548;
        const float v_7550 = -v_7529;
        const float v_7551 = mad(asfloat(0x3b808081u), v_7549, v_7550);
        const uint v_7552 = (v_7458 & 255u);
        const float v_7553 = (float)v_7552;
        const float v_7554 = -v_7538;
        const float v_7555 = mad(asfloat(0x3b808081u), v_7553, v_7554);
        const uint v_7556 = (v_7458 >> 8u);
        const uint v_7557 = (v_7556 & 255u);
        const float v_7558 = (float)v_7557;
        const float v_7559 = asfloat(0x3b808081u) * v_7499;
        const float v_7560 = v_7559 * v_7558;
        const float v_7561 = mad(v_7560, v_7555, v_7538);
        const uint v_7562 = (v_7458 >> 24u);
        const uint v_7563 = (v_7562 & 255u);
        const float v_7564 = (float)v_7563;
        const float v_7565 = v_7559 * v_7564;
        const float v_7566 = mad(v_7565, v_7551, v_7529);
        const uint v_7572 = asuint(v_7558);
        v_7576 = 0u;
        v_7577 = 0u;
        v_7578 = 0.0f;
        v_7579 = 0u;
        v_7580 = v_7566;
        v_7581 = v_7561;
        v_7582 = v_7572;
        v_7583 = v_7545;
        v_7584 = v_7559;
        v_7585 = v_7526;
        v_7586 = v_7535;
        v_7587 = v_7532;
    }
    else
    {
        const uint v_7049 = v_5680 / 256u;
        v_7576 = v_7041;
        v_7577 = v_6992;
        v_7578 = v_6125;
        v_7579 = v_7049;
        v_7580 = v_2339;
        v_7581 = v_7042;
        v_7582 = v_2406;
        v_7583 = v_6292;
        v_7584 = v_7043;
        v_7585 = v_7044;
        v_7586 = v_6293;
        v_7587 = v_7045;
    }
    uint4 v_7591 = uint4(0u, 0u, 0u, 0u); v_raw_buf_50372.GetDimensions(v_7591.x);
    const uint v_7592 = v_7591.x;
    const bool v_7603 = (v_5750 < 0.0f);
    const bool v_7604 = (v_5750 > 0.0f);
    const bool v_7605 = (v_7603 || v_7604);
    const uint v_7606 = 3648u + v_2204;
    const uint v_7607 = v_7606 + v_shift_50356;
    const bool v_7608 = (v_7607 < v_shift_50356);
    const uint v_7609 = v_7608 ? v_7606 : v_7607;
    const uint v_7610 = min(v_7609, 0x7fffffc0u);
    const float v_7611 = v_raw_buf_50372.Load<float>(v_7610);
    const float v_7612 = v_7611;
    const uint v_7613 = 20u + v_2204;
    const uint v_7614 = v_7613 + v_shift_50356;
    const bool v_7615 = (v_7614 < v_shift_50356);
    const uint v_7616 = v_7615 ? v_7613 : v_7614;
    const uint v_7617 = min(v_7616, 0x7fffffc0u);
    const float v_7618 = v_raw_buf_50372.Load<float>(v_7617);
    const float v_7619 = v_7618;
    const float v_7620 = v_7612 * v_6274;
    const float v_7621 = v_5750 * v_7620;
    const float v_7623 = saturate(v_2399);
    const float v_7625 = v_7605 ? v_7621 : v_7623;
    const uint v_7626 = max(v_7592, v_shift_50356);
    const uint v_7627 = v_7626 - v_shift_50356;
    const bool v_7629 = (0.0f < v_6876);
    uint v_7682 = 0u;
    uint v_7683 = 0u;
    uint v_7684 = 0u;
    uint v_7685 = 0u;
    uint v_7686 = 0u;
    float v_7687 = 0.0f;
    uint v_7688 = 0u;
    float v_7689 = 0.0f;
    float v_7690 = 0.0f;
    float v_7691 = 0.0f;
    float v_7692 = 0.0f;
    if (v_7629)
    {
        const uint v_tw_5120_50343 = table_word(u_t0, 5120u);
        Texture2D<float4> v_tbl_tex_50426 = ResourceDescriptorHeap[min(v_tw_5120_50343, NULL_SLOT)];
        uint4 v_7642 = uint4(0u, 0u, 0u, 0u); v_tbl_tex_50426.GetDimensions(0u, v_7642.x, v_7642.y, v_7642.w);
        const uint v_7643 = v_7642.y;
        const uint v_7644 = v_7642.w;
        const uint v_7645 = v_7642.x;
        const uint v_7646 = v_7645 - 1u;
        const uint v_7647 = (v_7646 >> 2u);
        const uint v_7648 = (v_7647 & 16383u);
        const uint v_7649 = v_7643 - 1u;
        const uint v_7650 = (v_7649 << 14u);
        const uint v_7651 = (v_7648 | v_7650);
        const float4 v_7654 = v_tbl_tex_50426.Sample(v_hs82_50384, float2(v_5715, v_5714));
        const float v_7655 = v_7654.y;
        const float v_7656 = v_7654.z;
        const float v_7657 = v_7654.x;
        const float v_7659 = asfloat(0x3efcfcfdu) - v_7583;
        const float v_7661 = mad(v_7659, v_6876, v_7583);
        const float v_7663 = -v_2313;
        const float v_7664 = mad(v_7656, v_2313, v_7663);
        const float v_7665 = 1.0f - v_6876;
        const float v_7667 = v_7581 * v_7665;
        const float v_7668 = mad(v_7655, v_6876, v_7667);
        const float v_7670 = v_7580 * v_7665;
        const float v_7671 = mad(v_7657, v_6876, v_7670);
        const float v_7672 = mad(v_7664, v_6876, v_2313);
        const uint v_7673 = (v_7646 << 30u);
        const uint v_7674 = v_7644 - 1u;
        const uint v_7675 = (v_7674 << 16u);
        const uint v_7676 = (0x90000facu | v_7675);
        v_7682 = v_7673;
        v_7683 = v_7651;
        v_7684 = v_7676;
        v_7685 = 0u;
        v_7686 = 0u;
        v_7687 = 0.0f;
        v_7688 = 0u;
        v_7689 = v_7671;
        v_7690 = v_7668;
        v_7691 = v_7672;
        v_7692 = v_7661;
    }
    else
    {
        v_7682 = 0u;
        v_7683 = v_7627;
        v_7684 = 0u;
        v_7685 = v_7576;
        v_7686 = v_7577;
        v_7687 = v_7578;
        v_7688 = v_7579;
        v_7689 = v_7580;
        v_7690 = v_7581;
        v_7691 = v_2313;
        v_7692 = v_7583;
    }
    const bool v_7693 = (asint(v_5860) > asint(0xffffffffu));
    float v_7844 = 0.0f;
    uint v_7845 = 0u;
    uint v_7846 = 0u;
    uint v_7847 = 0u;
    uint v_7848 = 0u;
    float v_7849 = 0.0f;
    uint v_7850 = 0u;
    float v_7851 = 0.0f;
    float v_7852 = 0.0f;
    float v_7853 = 0.0f;
    float v_7854 = 0.0f;
    uint v_7855 = 0u;
    float v_7856 = 0.0f;
    float v_7857 = 0.0f;
    float v_7858 = 0.0f;
    uint v_7859 = 0u;
    if (v_7693)
    {
        const uint v_7718 = v_5860 * 100u;
        const uint v_7719 = v_7718 + v_shift_50361;
        const bool v_7720 = (v_7719 < v_shift_50361);
        const uint v_7721 = v_7720 ? v_7718 : v_7719;
        const uint v_7722 = min(v_7721, 0x7fffffc0u);
        const float v_7725 = v_raw_buf_50377.Load<float>(v_7722);
        const float v_7726 = v_7725;
        const uint v_7727 = v_7718 + 8u;
        const uint v_7728 = v_7727 + v_shift_50361;
        const bool v_7729 = (v_7728 < v_shift_50361);
        const uint v_7730 = v_7729 ? v_7727 : v_7728;
        const uint v_7731 = min(v_7730, 0x7fffffc0u);
        const float v_7732 = v_raw_buf_50377.Load<float>(v_7731);
        const float v_7733 = v_7732;
        const uint v_7734 = v_7718 + 32u;
        const uint v_7735 = v_7734 + v_shift_50361;
        const bool v_7736 = (v_7735 < v_shift_50361);
        const uint v_7737 = v_7736 ? v_7734 : v_7735;
        const uint v_7738 = min(v_7737, 0x7fffffc0u);
        const float v_7739 = v_raw_buf_50377.Load<float>(v_7738);
        const float v_7740 = v_7739;
        const uint v_7741 = v_7718 + 52u;
        const uint v_7742 = v_7741 + v_shift_50361;
        const bool v_7743 = (v_7742 < v_shift_50361);
        const uint v_7744 = v_7743 ? v_7741 : v_7742;
        const uint v_7745 = min(v_7744, 0x7fffffc0u);
        const float4 v_7746 = v_raw_buf_50377.Load<float4>(v_7745);
        const float v_7747 = v_7746.x;
        const float v_7754 = v_7746.y;
        const float v_7761 = v_7746.z;
        const float v_7768 = v_7746.w;
        const uint v_7769 = v_7718 + 68u;
        const uint v_7770 = v_7769 + v_shift_50361;
        const bool v_7771 = (v_7770 < v_shift_50361);
        const uint v_7772 = v_7771 ? v_7769 : v_7770;
        const uint v_7773 = min(v_7772, 0x7fffffc0u);
        const float4 v_7774 = v_raw_buf_50377.Load<float4>(v_7773);
        const float v_7775 = v_7774.x;
        const float v_7782 = v_7774.y;
        const float v_7789 = v_7774.z;
        const float v_7796 = v_7774.w;
        const uint v_7797 = v_7718 + 84u;
        const uint v_7798 = v_7797 + v_shift_50361;
        const bool v_7799 = (v_7798 < v_shift_50361);
        const uint v_7800 = v_7799 ? v_7797 : v_7798;
        const uint v_7801 = min(v_7800, 0x7fffffc0u);
        const float4 v_7802 = v_raw_buf_50377.Load<float4>(v_7801);
        const float v_7803 = v_7802.x;
        const float v_7810 = v_7802.y;
        const float v_7817 = v_7802.z;
        const float v_7824 = v_7802.w;
        const uint v_7827 = asuint(v_7754);
        const uint v_7828 = asuint(v_7761);
        const uint v_7829 = asuint(v_7768);
        const uint v_7830 = asuint(v_7775);
        const uint v_7832 = asuint(v_7789);
        const uint v_7836 = asuint(v_7817);
        const uint v_7838 = asuint(v_7726);
        const uint v_7839 = asuint(v_7733);
        const uint v_7840 = (v_7839 | v_7838);
        const bool v_7841 = (v_7840 != 0u);
        const uint v_7842 = v_7841 ? 0xffffffffu : 0u;
        v_7844 = v_7747;
        v_7845 = v_7827;
        v_7846 = v_7828;
        v_7847 = v_7829;
        v_7848 = v_7830;
        v_7849 = v_7782;
        v_7850 = v_7832;
        v_7851 = v_7796;
        v_7852 = v_7726;
        v_7853 = v_7803;
        v_7854 = v_7810;
        v_7855 = v_7836;
        v_7856 = v_7824;
        v_7857 = v_7733;
        v_7858 = v_7740;
        v_7859 = v_7842;
    }
    else
    {
        v_7844 = 0.0f;
        v_7845 = v_7682;
        v_7846 = v_7683;
        v_7847 = v_7684;
        v_7848 = v_7685;
        v_7849 = 0.0f;
        v_7850 = v_7686;
        v_7851 = 0.0f;
        v_7852 = 0.0f;
        v_7853 = v_7687;
        v_7854 = 0.0f;
        v_7855 = v_7688;
        v_7856 = 0.0f;
        v_7857 = v_3196;
        v_7858 = v_3197;
        v_7859 = 0u;
    }
    const uint v_f2i_50698 = asuint(v_7853);
    const uint v_f2i_50617 = asuint(v_7858);
    const uint v_f2i_50616 = asuint(v_7857);
    const uint v_f2i_50559 = asuint(v_7856);
    const uint v_f2i_50558 = asuint(v_7854);
    const uint v_f2i_50557 = asuint(v_7852);
    const uint v_f2i_50556 = asuint(v_7851);
    const uint v_f2i_50555 = asuint(v_7849);
    const uint v_f2i_50554 = asuint(v_7844);
    SamplerState v_hs80_50386 = SamplerDescriptorHeap[80u];
    const bool v_7860 = (0xffffffffu == v_7859);
    uint v_8457 = 0u;
    uint v_8458 = 0u;
    uint v_8459 = 0u;
    uint v_8460 = 0u;
    uint v_8461 = 0u;
    float v_8462 = 0.0f;
    uint v_8463 = 0u;
    float v_8464 = 0.0f;
    float v_8465 = 0.0f;
    float v_8466 = 0.0f;
    uint v_8467 = 0u;
    float v_8468 = 0.0f;
    float v_8469 = 0.0f;
    float v_8470 = 0.0f;
    float v_8471 = 0.0f;
    float v_8472 = 0.0f;
    float v_8473 = 0.0f;
    float v_8474 = 0.0f;
    float v_8475 = 0.0f;
    uint v_8476 = 0u;
    float v_8477 = 0.0f;
    float v_8478 = 0.0f;
    float v_8479 = 0.0f;
    if (v_7860)
    {
        const uint v_7863 = (v_f2i_50559 & 255u);
        const bool v_7864 = (255u == v_7863);
        const bool v_7865 = (v_7863 == v_232);
        const bool v_7866 = !v_7865;
        const bool v_7867 = v_7864 ? false : v_7866;
        uint v_8433 = 0u;
        uint v_8434 = 0u;
        uint v_8435 = 0u;
        uint v_8436 = 0u;
        uint v_8437 = 0u;
        float v_8438 = 0.0f;
        uint v_8439 = 0u;
        float v_8440 = 0.0f;
        float v_8441 = 0.0f;
        float v_8442 = 0.0f;
        uint v_8443 = 0u;
        float v_8444 = 0.0f;
        float v_8445 = 0.0f;
        float v_8446 = 0.0f;
        float v_8447 = 0.0f;
        float v_8448 = 0.0f;
        float v_8449 = 0.0f;
        float v_8450 = 0.0f;
        float v_8451 = 0.0f;
        uint v_8452 = 0u;
        float v_8453 = 0.0f;
        float v_8454 = 0.0f;
        float v_8455 = 0.0f;
        if (v_7867)
        {
            v_8433 = v_f2i_50554;
            v_8434 = v_7845;
            v_8435 = v_7846;
            v_8436 = v_7847;
            v_8437 = v_7848;
            v_8438 = v_7849;
            v_8439 = v_7850;
            v_8440 = v_7851;
            v_8441 = v_7853;
            v_8442 = v_7854;
            v_8443 = v_7855;
            v_8444 = v_7856;
            v_8445 = v_7689;
            v_8446 = v_7690;
            v_8447 = v_7691;
            v_8448 = v_6993;
            v_8449 = v_6994;
            v_8450 = v_6995;
            v_8451 = v_7623;
            v_8452 = v_7582;
            v_8453 = v_7692;
            v_8454 = v_7584;
            v_8455 = v_7585;
        }
        else
        {
            const bool v_7869 = (v_f2i_50557 == 0u);
            float v_8345 = 0.0f;
            uint v_8346 = 0u;
            float v_8347 = 0.0f;
            float v_8348 = 0.0f;
            float v_8349 = 0.0f;
            float v_8350 = 0.0f;
            float v_8351 = 0.0f;
            uint v_8352 = 0u;
            float v_8353 = 0.0f;
            float v_8354 = 0.0f;
            if (v_7869)
            {
                v_8345 = v_7844;
                v_8346 = v_7845;
                v_8347 = 0.0f;
                v_8348 = v_6993;
                v_8349 = v_6994;
                v_8350 = v_6995;
                v_8351 = v_7623;
                v_8352 = v_7582;
                v_8353 = v_7584;
                v_8354 = v_7585;
            }
            else
            {
                const uint v_7871 = (v_f2i_50556 & 0x00100000u);
                const bool v_7872 = (v_7871 == 0u);
                float v_7908 = 0.0f;
                float v_7909 = 0.0f;
                float v_7910 = 0.0f;
                float v_7911 = 0.0f;
                if (v_7872)
                {
                    const uint v_7893 = (v_f2i_50557 << 5u);
                    const uint v_7894 = (v_7893 >> 5u);
                    const uint v_htex_cl_50427 = min(v_7894, TITLE_LIMIT);
                    Texture2D<float4> v_htex_h_50428 = ResourceDescriptorHeap[v_htex_cl_50427];
                    const float4 v_7899 = v_htex_h_50428.Sample(v_hs80_50386, float2(v_5950, v_5949));
                    const float v_7900 = v_7899.y;
                    const float v_7901 = v_7899.z;
                    const float v_7902 = v_7899.w;
                    const float v_7903 = v_7899.x;
                    v_7908 = v_7903;
                    v_7909 = v_7900;
                    v_7910 = v_7901;
                    v_7911 = v_7902;
                }
                else
                {
                    const uint v_7874 = (v_f2i_50557 >> 16u);
                    const uint v_7875 = (v_7874 & 255u);
                    const float v_7876 = (float)v_7875;
                    const float v_7877 = asfloat(0x3b808081u) * v_7876;
                    const uint v_7879 = (v_f2i_50557 >> 24u);
                    const uint v_7880 = (v_7879 & 255u);
                    const float v_7881 = (float)v_7880;
                    const float v_7882 = asfloat(0x3b808081u) * v_7881;
                    const uint v_7883 = (v_f2i_50557 & 255u);
                    const float v_7884 = (float)v_7883;
                    const float v_7885 = asfloat(0x3b808081u) * v_7884;
                    const uint v_7887 = (v_f2i_50557 >> 8u);
                    const uint v_7888 = (v_7887 & 255u);
                    const float v_7889 = (float)v_7888;
                    const float v_7890 = asfloat(0x3b808081u) * v_7889;
                    v_7908 = v_7885;
                    v_7909 = v_7890;
                    v_7910 = v_7877;
                    v_7911 = v_7882;
                }
                const uint v_7912 = (v_f2i_50617 >> 24u);
                const uint v_7913 = (v_7912 & 255u);
                const float v_7914 = (float)v_7913;
                const float v_7915 = asfloat(0x3b808081u) * v_7911;
                const float v_7916 = v_7915 * v_7914;
                const uint v_7917 = (v_f2i_50556 & 4096u);
                const bool v_7918 = (v_7917 != 0u);
                if (v_7918)
                {
                    v_8345 = v_7844;
                    v_8346 = v_7845;
                    v_8347 = v_7916;
                    v_8348 = v_6993;
                    v_8349 = v_6994;
                    v_8350 = v_6995;
                    v_8351 = v_7623;
                    v_8352 = v_7582;
                    v_8353 = v_7584;
                    v_8354 = v_7585;
                }
                else
                {
                    const bool v_7921 = (v_7845 < 0x01000000u);
                    float v_8011 = 0.0f;
                    float v_8012 = 0.0f;
                    float v_8013 = 0.0f;
                    float v_8014 = 0.0f;
                    float v_8015 = 0.0f;
                    float v_8016 = 0.0f;
                    float v_8017 = 0.0f;
                    float v_8018 = 0.0f;
                    if (v_7921)
                    {
                        v_8011 = 0.0f;
                        v_8012 = 0.0f;
                        v_8013 = 0.0f;
                        v_8014 = 0.0f;
                        v_8015 = v_7908;
                        v_8016 = v_7910;
                        v_8017 = v_7909;
                        v_8018 = v_7585;
                    }
                    else
                    {
                        const uint v_7923 = (v_7845 & 255u);
                        const float v_7924 = (float)v_7923;
                        const uint v_7925 = (v_7845 >> 8u);
                        const uint v_7926 = (v_7925 & 255u);
                        const float v_7927 = (float)v_7926;
                        const uint v_7928 = (v_7845 >> 16u);
                        const uint v_7929 = (v_7928 & 255u);
                        const float v_7930 = (float)v_7929;
                        const bool v_7932 = (0.5f > v_7909);
                        const bool v_7933 = v_7932 ? false : true;
                        float v_7957 = 0.0f;
                        float v_7958 = 0.0f;
                        float v_7959 = 0.0f;
                        float v_7960 = 0.0f;
                        float v_7961 = 0.0f;
                        float v_7962 = 0.0f;
                        float v_7963 = 0.0f;
                        if (v_7933)
                        {
                            v_7957 = v_7927;
                            v_7958 = v_7924;
                            v_7959 = v_7930;
                            v_7960 = v_7908;
                            v_7961 = v_7910;
                            v_7962 = v_7909;
                            v_7963 = v_7585;
                        }
                        else
                        {
                            const float v_7936 = v_7909 + v_7909;
                            const uint v_7938 = (v_f2i_50554 & 255u);
                            const float v_7939 = (float)v_7938;
                            const float v_7940 = v_7924 - v_7939;
                            const float v_7941 = mad(v_7940, v_7936, v_7939);
                            const uint v_7943 = (v_f2i_50554 >> 8u);
                            const uint v_7944 = (v_7943 & 255u);
                            const float v_7945 = (float)v_7944;
                            const float v_7946 = v_7927 - v_7945;
                            const float v_7947 = mad(v_7946, v_7936, v_7945);
                            const uint v_7949 = (v_f2i_50554 >> 16u);
                            const uint v_7950 = (v_7949 & 255u);
                            const float v_7951 = (float)v_7950;
                            const float v_7952 = v_7930 - v_7951;
                            const float v_7953 = mad(v_7952, v_7936, v_7951);
                            v_7957 = v_7946;
                            v_7958 = v_7940;
                            v_7959 = v_7952;
                            v_7960 = v_7941;
                            v_7961 = v_7947;
                            v_7962 = v_7953;
                            v_7963 = v_7936;
                        }
                        const bool v_7964 = (0.5f > v_7909);
                        float v_7989 = 0.0f;
                        float v_7990 = 0.0f;
                        float v_7991 = 0.0f;
                        float v_7992 = 0.0f;
                        if (v_7964)
                        {
                            v_7989 = v_7960;
                            v_7990 = v_7961;
                            v_7991 = v_7962;
                            v_7992 = v_7963;
                        }
                        else
                        {
                            const float v_7967 = v_7909 + -0.5f;
                            const float v_7968 = v_7967 * 2.0f;
                            const uint v_7969 = (v_7846 >> 16u);
                            const uint v_7970 = (v_7969 & 255u);
                            const float v_7971 = (float)v_7970;
                            const float v_7972 = v_7971 - v_7959;
                            const float v_7973 = mad(v_7972, v_7968, v_7959);
                            const uint v_7974 = (v_7846 >> 8u);
                            const uint v_7975 = (v_7974 & 255u);
                            const float v_7976 = (float)v_7975;
                            const float v_7977 = v_7976 - v_7957;
                            const float v_7978 = mad(v_7977, v_7968, v_7957);
                            const uint v_7979 = (v_7846 & 255u);
                            const float v_7980 = (float)v_7979;
                            const float v_7981 = v_7980 - v_7958;
                            const float v_7982 = mad(v_7981, v_7968, v_7958);
                            v_7989 = v_7982;
                            v_7990 = v_7978;
                            v_7991 = v_7973;
                            v_7992 = v_7968;
                        }
                        const float v_7994 = asfloat(0x3b808081u) * v_7991;
                        const uint v_7995 = (v_7845 >> 24u);
                        const uint v_7996 = (v_7995 & 255u);
                        const float v_7997 = (float)v_7996;
                        const float v_7998 = asfloat(0x3b808081u) * v_7997;
                        const float v_7999 = v_7994 * v_7998;
                        const float v_8002 = asfloat(0x3b808081u) * v_7990;
                        const float v_8003 = v_8002 * v_7998;
                        const float v_8006 = asfloat(0x3b808081u) * v_7989;
                        const float v_8007 = v_8006 * v_7998;
                        v_8011 = v_7999;
                        v_8012 = v_7916;
                        v_8013 = v_8003;
                        v_8014 = v_8007;
                        v_8015 = v_8007;
                        v_8016 = v_7999;
                        v_8017 = v_8003;
                        v_8018 = v_7992;
                    }
                    const bool v_8019 = (v_f2i_50555 < 0x01000000u);
                    float v_8231 = 0.0f;
                    float v_8232 = 0.0f;
                    float v_8233 = 0.0f;
                    float v_8234 = 0.0f;
                    float v_8235 = 0.0f;
                    bool run_8126 = false;
                    float v_8127 = 0.0f;
                    float v_8128 = 0.0f;
                    float v_8129 = 0.0f;
                    float v_8130 = 0.0f;
                    float v_8131 = 0.0f;
                    float v_8132 = 0.0f;
                    float v_8133 = 0.0f;
                    if (v_8019)
                    {
                        const bool v_8124 = (v_f2i_50558 < 0x01000000u);
                        if (v_8124)
                        {
                            v_8231 = v_7916;
                            v_8232 = v_8015;
                            v_8233 = v_8016;
                            v_8234 = v_8017;
                            v_8235 = v_8018;
                        }
                        else
                        {
                            v_8127 = v_8011;
                            v_8128 = v_8012;
                            v_8129 = v_8013;
                            v_8130 = v_8014;
                            v_8131 = v_8018;
                            v_8132 = v_6876;
                            v_8133 = v_7586;
                            run_8126 = true;
                        }
                    }
                    else
                    {
                        const uint v_8021 = (v_f2i_50555 & 255u);
                        const float v_8022 = (float)v_8021;
                        const uint v_8023 = (v_f2i_50555 >> 8u);
                        const uint v_8024 = (v_8023 & 255u);
                        const float v_8025 = (float)v_8024;
                        const uint v_8026 = (v_f2i_50555 >> 16u);
                        const uint v_8027 = (v_8026 & 255u);
                        const float v_8028 = (float)v_8027;
                        const bool v_8030 = (0.5f > v_7909);
                        const bool v_8031 = v_8030 ? false : true;
                        float v_8054 = 0.0f;
                        float v_8055 = 0.0f;
                        float v_8056 = 0.0f;
                        float v_8057 = 0.0f;
                        float v_8058 = 0.0f;
                        float v_8059 = 0.0f;
                        if (v_8031)
                        {
                            v_8054 = v_8025;
                            v_8055 = v_8022;
                            v_8056 = v_8028;
                            v_8057 = v_6876;
                            v_8058 = v_7586;
                            v_8059 = v_7587;
                        }
                        else
                        {
                            const uint v_8033 = (v_7848 & 255u);
                            const float v_8034 = (float)v_8033;
                            const float v_8035 = v_8022 - v_8034;
                            const float v_8037 = v_7909 + v_7909;
                            const float v_8038 = mad(v_8035, v_8037, v_8034);
                            const uint v_8040 = (v_7848 >> 8u);
                            const uint v_8041 = (v_8040 & 255u);
                            const float v_8042 = (float)v_8041;
                            const float v_8043 = v_8025 - v_8042;
                            const float v_8044 = mad(v_8043, v_8037, v_8042);
                            const uint v_8046 = (v_7848 >> 16u);
                            const uint v_8047 = (v_8046 & 255u);
                            const float v_8048 = (float)v_8047;
                            const float v_8049 = v_8028 - v_8048;
                            const float v_8050 = mad(v_8049, v_8037, v_8048);
                            v_8054 = v_8043;
                            v_8055 = v_8035;
                            v_8056 = v_8049;
                            v_8057 = v_8038;
                            v_8058 = v_8044;
                            v_8059 = v_8050;
                        }
                        const bool v_8060 = (0.5f > v_7909);
                        float v_8084 = 0.0f;
                        float v_8085 = 0.0f;
                        float v_8086 = 0.0f;
                        if (v_8060)
                        {
                            v_8084 = v_8057;
                            v_8085 = v_8058;
                            v_8086 = v_8059;
                        }
                        else
                        {
                            const float v_8063 = v_7909 + -0.5f;
                            const float v_8064 = v_8063 * 2.0f;
                            const uint v_8065 = (v_7850 >> 16u);
                            const uint v_8066 = (v_8065 & 255u);
                            const float v_8067 = (float)v_8066;
                            const float v_8068 = v_8067 - v_8056;
                            const float v_8069 = mad(v_8068, v_8064, v_8056);
                            const uint v_8070 = (v_7850 >> 8u);
                            const uint v_8071 = (v_8070 & 255u);
                            const float v_8072 = (float)v_8071;
                            const float v_8073 = v_8072 - v_8054;
                            const float v_8074 = mad(v_8073, v_8064, v_8054);
                            const uint v_8075 = (v_7850 & 255u);
                            const float v_8076 = (float)v_8075;
                            const float v_8077 = v_8076 - v_8055;
                            const float v_8078 = mad(v_8077, v_8064, v_8055);
                            v_8084 = v_8078;
                            v_8085 = v_8074;
                            v_8086 = v_8069;
                        }
                        const float v_8088 = asfloat(0x3b808081u) * v_8086;
                        const uint v_8090 = (v_f2i_50555 >> 24u);
                        const uint v_8091 = (v_8090 & 255u);
                        const float v_8092 = (float)v_8091;
                        const float v_8093 = asfloat(0x3b808081u) * v_8092;
                        const float v_8094 = v_8093 * v_7908;
                        const float v_8095 = v_8088 * v_8094;
                        const float v_8097 = -v_8093;
                        const float v_8098 = mad(v_8097, v_7908, 1.0f);
                        const float v_8099 = mad(v_8098, v_8011, v_8095);
                        const float v_8101 = asfloat(0x3b808081u) * v_8085;
                        const float v_8102 = v_8101 * v_8094;
                        const float v_8104 = mad(v_8098, v_8013, v_8102);
                        const float v_8106 = asfloat(0x3b808081u) * v_8084;
                        const float v_8107 = v_8094 * v_8106;
                        const float v_8109 = mad(v_8098, v_8014, v_8107);
                        const float v_8111 = max(v_8012, v_7908);
                        const float v_8113 = min(v_8111, v_7916);
                        const bool v_8118 = (v_f2i_50558 < 0x01000000u);
                        if (v_8118)
                        {
                            v_8231 = v_8113;
                            v_8232 = v_8109;
                            v_8233 = v_8099;
                            v_8234 = v_8104;
                            v_8235 = v_8094;
                        }
                        else
                        {
                            v_8127 = v_8099;
                            v_8128 = v_8113;
                            v_8129 = v_8104;
                            v_8130 = v_8109;
                            v_8131 = v_8094;
                            v_8132 = v_8106;
                            v_8133 = v_8098;
                            run_8126 = true;
                        }
                    }
                    if (run_8126)
                    {
                        const uint v_8134 = (v_f2i_50558 & 255u);
                        const float v_8135 = (float)v_8134;
                        const uint v_8136 = (v_f2i_50558 >> 8u);
                        const uint v_8137 = (v_8136 & 255u);
                        const float v_8138 = (float)v_8137;
                        const uint v_8139 = (v_f2i_50558 >> 16u);
                        const uint v_8140 = (v_8139 & 255u);
                        const float v_8141 = (float)v_8140;
                        const bool v_8143 = (0.5f > v_7909);
                        const bool v_8144 = v_8143 ? false : true;
                        float v_8166 = 0.0f;
                        float v_8167 = 0.0f;
                        float v_8168 = 0.0f;
                        float v_8169 = 0.0f;
                        float v_8170 = 0.0f;
                        float v_8171 = 0.0f;
                        if (v_8144)
                        {
                            v_8166 = v_8135;
                            v_8167 = v_8138;
                            v_8168 = v_8141;
                            v_8169 = v_8131;
                            v_8170 = v_8132;
                            v_8171 = v_8133;
                        }
                        else
                        {
                            const uint v_8146 = (v_f2i_50698 & 255u);
                            const float v_8147 = (float)v_8146;
                            const float v_8148 = v_8135 - v_8147;
                            const float v_8149 = v_7909 + v_7909;
                            const float v_8150 = mad(v_8148, v_8149, v_8147);
                            const uint v_8152 = (v_f2i_50698 >> 8u);
                            const uint v_8153 = (v_8152 & 255u);
                            const float v_8154 = (float)v_8153;
                            const float v_8155 = v_8138 - v_8154;
                            const float v_8156 = mad(v_8155, v_8149, v_8154);
                            const uint v_8158 = (v_f2i_50698 >> 16u);
                            const uint v_8159 = (v_8158 & 255u);
                            const float v_8160 = (float)v_8159;
                            const float v_8161 = v_8141 - v_8160;
                            const float v_8162 = mad(v_8161, v_8149, v_8160);
                            v_8166 = v_8148;
                            v_8167 = v_8155;
                            v_8168 = v_8161;
                            v_8169 = v_8162;
                            v_8170 = v_8156;
                            v_8171 = v_8150;
                        }
                        const bool v_8172 = (0.5f > v_7909);
                        float v_8195 = 0.0f;
                        float v_8196 = 0.0f;
                        float v_8197 = 0.0f;
                        if (v_8172)
                        {
                            v_8195 = v_8169;
                            v_8196 = v_8170;
                            v_8197 = v_8171;
                        }
                        else
                        {
                            const float v_8174 = v_7909 + -0.5f;
                            const float v_8175 = v_8174 * 2.0f;
                            const uint v_8176 = (v_7855 >> 16u);
                            const uint v_8177 = (v_8176 & 255u);
                            const float v_8178 = (float)v_8177;
                            const float v_8179 = v_8178 - v_8168;
                            const float v_8180 = mad(v_8179, v_8175, v_8168);
                            const uint v_8181 = (v_7855 >> 8u);
                            const uint v_8182 = (v_8181 & 255u);
                            const float v_8183 = (float)v_8182;
                            const float v_8184 = v_8183 - v_8167;
                            const float v_8185 = mad(v_8184, v_8175, v_8167);
                            const uint v_8186 = (v_7855 & 255u);
                            const float v_8187 = (float)v_8186;
                            const float v_8188 = v_8187 - v_8166;
                            const float v_8189 = mad(v_8188, v_8175, v_8166);
                            v_8195 = v_8180;
                            v_8196 = v_8185;
                            v_8197 = v_8189;
                        }
                        const uint v_8198 = (v_f2i_50558 >> 24u);
                        const uint v_8199 = (v_8198 & 255u);
                        const float v_8200 = (float)v_8199;
                        const float v_8201 = asfloat(0x3b808081u) * v_8200;
                        const float v_8202 = -v_8201;
                        const float v_8204 = mad(v_8202, v_7910, 1.0f);
                        const float v_8206 = asfloat(0x3b808081u) * v_8197;
                        const float v_8207 = v_8201 * v_7910;
                        const float v_8208 = v_8207 * v_8206;
                        const float v_8210 = mad(v_8204, v_8130, v_8208);
                        const float v_8212 = asfloat(0x3b808081u) * v_8196;
                        const float v_8213 = v_8212 * v_8207;
                        const float v_8215 = mad(v_8204, v_8129, v_8213);
                        const float v_8218 = asfloat(0x3b808081u) * v_8195;
                        const float v_8219 = v_8218 * v_8207;
                        const float v_8220 = mad(v_8204, v_8127, v_8219);
                        const float v_8222 = max(v_8128, v_7910);
                        const float v_8223 = min(v_8222, v_7916);
                        v_8231 = v_8223;
                        v_8232 = v_8210;
                        v_8233 = v_8220;
                        v_8234 = v_8215;
                        v_8235 = v_8218;
                    }
                    const float v_8236 = asfloat(v_7847);
                    const bool v_8237 = (v_8236 == 1.0f);
                    const bool v_8238 = (v_7864 || v_7865);
                    const bool v_8239 = (v_8237 && v_8238);
                    float v_8295 = 0.0f;
                    float v_8296 = 0.0f;
                    float v_8297 = 0.0f;
                    if (v_8239)
                    {
                        v_8295 = v_8232;
                        v_8296 = v_8233;
                        v_8297 = v_8234;
                    }
                    else
                    {
                        const float v_8243 = min(v_8234, v_8233);
                        const bool v_8244 = (v_7864 || v_7865);
                        const bool v_8245 = (v_8234 < v_8233);
                        const bool v_8246 = (v_8245 && v_8244);
                        const uint v_8247 = v_8246 ? 0xbf800000u : 0u;
                        const uint v_8248 = v_8246 ? 0x3f2aaaabu : 0xbeaaaaabu;
                        const float v_8249 = max(v_8234, v_8233);
                        const bool v_8251 = (v_8232 < v_8249);
                        const bool v_8252 = (v_8251 && v_8244);
                        const uint v_8253 = v_8252 ? v_8248 : v_8247;
                        const float v_8254 = max(v_8232, v_8249);
                        const float v_8255 = min(v_8232, v_8249);
                        const float v_8256 = min(v_8255, v_8243);
                        const float v_8257 = v_8254 - v_8256;
                        const float v_8258 = mad(asfloat(0x40c00000u), v_8257, asfloat(0x2edbe6ffu));
                        const float v_8259 = rcp(v_8258);
                        const float v_8260 = asfloat(v_8253);
                        const float v_8261 = v_8255 - v_8243;
                        const float v_8262 = mad(v_8261, v_8259, v_8260);
                        const float v_8263 = asfloat(v_7847);
                        const float v_8264 = asfloat(0x2edbe6ffu) + v_8254;
                        const float v_8265 = rcp(v_8264);
                        const float v_8266 = v_8257 * v_8265;
                        const float v_8267 = v_8263 * v_8266;
                        const float v_8268 = abs(v_8262);
                        const float v_8269 = mad(v_8268, asfloat(0x40c00000u), asfloat(0xc0400000u));
                        const float v_8270 = abs(v_8269);
                        const float v_8271 = v_8270 + -1.0f;
                        const float v_8272 = saturate(v_8271);
                        const float v_8273 = -1.0f + v_8272;
                        const float v_8274 = mad(v_8273, v_8267, 1.0f);
                        const float v_8275 = v_8274 * v_8254;
                        const float v_8277 = mad(asfloat(0x40c00000u), v_8268, -2.0f);
                        const float v_8278 = abs(v_8277);
                        const float v_8279 = 2.0f - v_8278;
                        const float v_8280 = saturate(v_8279);
                        const float v_8281 = -1.0f + v_8280;
                        const float v_8282 = mad(v_8281, v_8267, 1.0f);
                        const float v_8283 = v_8282 * v_8254;
                        const float v_8285 = mad(asfloat(0x40c00000u), v_8268, asfloat(0xc0800000u));
                        const float v_8286 = abs(v_8285);
                        const float v_8287 = 2.0f - v_8286;
                        const float v_8288 = saturate(v_8287);
                        const float v_8289 = -1.0f + v_8288;
                        const float v_8290 = mad(v_8289, v_8267, 1.0f);
                        const float v_8291 = v_8290 * v_8254;
                        v_8295 = v_8275;
                        v_8296 = v_8291;
                        v_8297 = v_8283;
                    }
                    const uint v_f2i_50684 = asuint(v_8296);
                    const uint v_8299 = (v_f2i_50559 >> 8u);
                    const uint v_8300 = (v_8299 & 255u);
                    const float v_8301 = (float)v_8300;
                    const float v_8302 = asfloat(0x3b808081u) * v_8301;
                    const float v_8303 = mad(asfloat(0xbb808081u), v_8301, 1.0f);
                    const float v_8304 = mad(v_8302, v_6995, v_8303);
                    const float v_8306 = v_8295 * v_8304;
                    const float v_8308 = mad(v_8302, v_6993, v_8303);
                    const float v_8310 = v_8297 * v_8308;
                    const float v_8313 = mad(v_8302, v_6994, v_8303);
                    const float v_8314 = v_8296 * v_8313;
                    const uint v_8315 = (v_f2i_50556 & 65536u);
                    const bool v_8316 = (v_8315 == 0u);
                    const bool v_8317 = (v_7864 || v_7865);
                    const bool v_8318 = (v_8316 && v_8317);
                    const float v_8321 = v_8306 * v_8231;
                    const float v_8323 = v_8318 ? v_8321 : v_8306;
                    const float v_8325 = v_8310 * v_8231;
                    const float v_8327 = v_8318 ? v_8325 : v_8310;
                    const float v_8329 = v_8314 * v_8231;
                    const float v_8331 = v_8318 ? v_8329 : v_8314;
                    const float v_8332 = 1.0f - v_8231;
                    const float v_8334 = mad(v_8332, v_6995, v_8323);
                    const float v_8336 = mad(v_8332, v_6993, v_8327);
                    const float v_8338 = mad(v_8332, v_6994, v_8331);
                    v_8345 = 0.0f;
                    v_8346 = 0u;
                    v_8347 = v_8231;
                    v_8348 = v_8336;
                    v_8349 = v_8338;
                    v_8350 = v_8334;
                    v_8351 = v_8295;
                    v_8352 = v_f2i_50684;
                    v_8353 = v_8297;
                    v_8354 = v_8235;
                }
            }
            const uint v_f2i_50628 = asuint(v_8345);
            const bool v_8355 = (v_f2i_50616 == 0u);
            if (v_8355)
            {
                v_8433 = v_f2i_50628;
                v_8434 = v_8346;
                v_8435 = v_7846;
                v_8436 = v_7847;
                v_8437 = v_7848;
                v_8438 = v_7849;
                v_8439 = v_7850;
                v_8440 = v_7851;
                v_8441 = v_7853;
                v_8442 = v_7854;
                v_8443 = v_7855;
                v_8444 = v_7856;
                v_8445 = v_7689;
                v_8446 = v_7690;
                v_8447 = v_7691;
                v_8448 = v_8348;
                v_8449 = v_8349;
                v_8450 = v_8350;
                v_8451 = v_8351;
                v_8452 = v_8352;
                v_8453 = v_7692;
                v_8454 = v_8353;
                v_8455 = v_8354;
            }
            else
            {
                const uint v_8357 = (v_f2i_50556 & 0x00400000u);
                const bool v_8358 = (v_8357 == 0u);
                uint v_8397 = 0u;
                uint v_8398 = 0u;
                uint v_8399 = 0u;
                uint v_8400 = 0u;
                uint v_8401 = 0u;
                float v_8402 = 0.0f;
                uint v_8403 = 0u;
                float v_8404 = 0.0f;
                float v_8405 = 0.0f;
                float v_8406 = 0.0f;
                uint v_8407 = 0u;
                float v_8408 = 0.0f;
                float v_8409 = 0.0f;
                float v_8410 = 0.0f;
                float v_8411 = 0.0f;
                if (v_8358)
                {
                    const uint v_8372 = (v_f2i_50616 << 5u);
                    const uint v_8373 = (v_8372 >> 5u);
                    const uint v_htex_cl_50429 = min(v_8373, TITLE_LIMIT);
                    Texture2D<float4> v_htex_h_50430 = ResourceDescriptorHeap[v_htex_cl_50429];
                    uint4 v_8376 = uint4(0u, 0u, 0u, 0u); v_htex_h_50430.GetDimensions(0u, v_8376.x, v_8376.y, v_8376.w);
                    const uint v_8377 = v_8376.y;
                    const uint v_8378 = v_8376.w;
                    const uint v_8379 = v_8376.x;
                    const uint v_8380 = v_8379 - 1u;
                    const uint v_8381 = (v_8380 >> 2u);
                    const uint v_8382 = (v_8381 & 16383u);
                    const uint v_8383 = v_8377 - 1u;
                    const uint v_8384 = (v_8383 << 14u);
                    const uint v_8385 = (v_8382 | v_8384);
                    const float4 v_8388 = v_htex_h_50430.Sample(v_s2_50383, float2(v_5950, v_5949));
                    const float v_8389 = v_8388.y;
                    const float v_8390 = v_8388.z;
                    const float v_8391 = v_8388.x;
                    const uint v_8392 = (v_8380 << 30u);
                    const uint v_8393 = v_8378 - 1u;
                    const uint v_8394 = (v_8393 << 16u);
                    const uint v_8395 = (0x90000facu | v_8394);
                    v_8397 = 0u;
                    v_8398 = v_8392;
                    v_8399 = v_8385;
                    v_8400 = v_8395;
                    v_8401 = 0u;
                    v_8402 = 0.0f;
                    v_8403 = 0u;
                    v_8404 = 0.0f;
                    v_8405 = asfloat(0x00000092u);
                    v_8406 = asfloat(0x00c00000u);
                    v_8407 = 0x18500000u;
                    v_8408 = 0.0f;
                    v_8409 = v_8391;
                    v_8410 = v_8389;
                    v_8411 = v_8390;
                }
                else
                {
                    const uint v_8360 = (v_f2i_50616 & 255u);
                    const float v_8361 = (float)v_8360;
                    const float v_8362 = asfloat(0x3b808081u) * v_8361;
                    const uint v_8363 = (v_f2i_50616 >> 8u);
                    const uint v_8364 = (v_8363 & 255u);
                    const float v_8365 = (float)v_8364;
                    const float v_8366 = asfloat(0x3b808081u) * v_8365;
                    const uint v_8367 = (v_f2i_50616 >> 16u);
                    const uint v_8368 = (v_8367 & 255u);
                    const float v_8369 = (float)v_8368;
                    const float v_8370 = asfloat(0x3b808081u) * v_8369;
                    v_8397 = v_8357;
                    v_8398 = v_8346;
                    v_8399 = v_7846;
                    v_8400 = v_7847;
                    v_8401 = v_7848;
                    v_8402 = v_7849;
                    v_8403 = v_7850;
                    v_8404 = v_7851;
                    v_8405 = v_7853;
                    v_8406 = v_7854;
                    v_8407 = v_7855;
                    v_8408 = v_7856;
                    v_8409 = v_8362;
                    v_8410 = v_8366;
                    v_8411 = v_8370;
                }
                const bool v_8412 = (v_7864 || v_7865);
                const bool v_8414 = (asfloat(0x3dcccccdu) >= v_8347);
                const bool v_8415 = (v_8414 && v_8412);
                const float v_8416 = v_8415 ? v_7692 : asfloat(0x3efcfcfdu);
                const float v_8418 = 1.0f - v_8347;
                const float v_8419 = v_8418 * v_7689;
                const float v_8420 = mad(v_8409, v_8347, v_8419);
                const float v_8422 = v_8418 * v_7690;
                const float v_8423 = mad(v_8410, v_8347, v_8422);
                const float v_8425 = v_8418 * v_7691;
                const float v_8426 = mad(v_8411, v_8347, v_8425);
                v_8433 = v_8397;
                v_8434 = v_8398;
                v_8435 = v_8399;
                v_8436 = v_8400;
                v_8437 = v_8401;
                v_8438 = v_8402;
                v_8439 = v_8403;
                v_8440 = v_8404;
                v_8441 = v_8405;
                v_8442 = v_8406;
                v_8443 = v_8407;
                v_8444 = v_8408;
                v_8445 = v_8420;
                v_8446 = v_8423;
                v_8447 = v_8426;
                v_8448 = v_8348;
                v_8449 = v_8349;
                v_8450 = v_8350;
                v_8451 = v_8351;
                v_8452 = v_8352;
                v_8453 = v_8416;
                v_8454 = v_8353;
                v_8455 = v_8354;
            }
        }
        v_8457 = v_8433;
        v_8458 = v_8434;
        v_8459 = v_8435;
        v_8460 = v_8436;
        v_8461 = v_8437;
        v_8462 = v_8438;
        v_8463 = v_8439;
        v_8464 = v_8440;
        v_8465 = v_8441;
        v_8466 = v_8442;
        v_8467 = v_8443;
        v_8468 = v_8444;
        v_8469 = v_8445;
        v_8470 = v_8446;
        v_8471 = v_8447;
        v_8472 = v_8448;
        v_8473 = v_8449;
        v_8474 = v_8450;
        v_8475 = v_8451;
        v_8476 = v_8452;
        v_8477 = v_8453;
        v_8478 = v_8454;
        v_8479 = v_8455;
    }
    else
    {
        v_8457 = v_f2i_50554;
        v_8458 = v_7845;
        v_8459 = v_7846;
        v_8460 = v_7847;
        v_8461 = v_7848;
        v_8462 = v_7849;
        v_8463 = v_7850;
        v_8464 = v_7851;
        v_8465 = v_7853;
        v_8466 = v_7854;
        v_8467 = v_7855;
        v_8468 = v_7856;
        v_8469 = v_7689;
        v_8470 = v_7690;
        v_8471 = v_7691;
        v_8472 = v_6993;
        v_8473 = v_6994;
        v_8474 = v_6995;
        v_8475 = v_7623;
        v_8476 = v_7582;
        v_8477 = v_7692;
        v_8478 = v_7584;
        v_8479 = v_7585;
    }
    const bool v_8480 = (asint(v_5860) > asint(0xffffffffu));
    uint v_8632 = 0u;
    uint v_8633 = 0u;
    uint v_8634 = 0u;
    uint v_8635 = 0u;
    uint v_8636 = 0u;
    float v_8637 = 0.0f;
    uint v_8638 = 0u;
    float v_8639 = 0.0f;
    float v_8640 = 0.0f;
    float v_8641 = 0.0f;
    float v_8642 = 0.0f;
    float v_8643 = 0.0f;
    uint v_8644 = 0u;
    float v_8645 = 0.0f;
    float v_8646 = 0.0f;
    uint v_8647 = 0u;
    if (v_8480)
    {
        const uint v_8505 = v_5860 + 1u;
        const uint v_8506 = v_8505 * 100u;
        const uint v_8507 = v_8506 + v_shift_50361;
        const bool v_8508 = (v_8507 < v_shift_50361);
        const uint v_8509 = v_8508 ? v_8506 : v_8507;
        const uint v_8510 = min(v_8509, 0x7fffffc0u);
        const float v_8513 = v_raw_buf_50377.Load<float>(v_8510);
        const float v_8514 = v_8513;
        const uint v_8515 = v_8506 + 8u;
        const uint v_8516 = v_8515 + v_shift_50361;
        const bool v_8517 = (v_8516 < v_shift_50361);
        const uint v_8518 = v_8517 ? v_8515 : v_8516;
        const uint v_8519 = min(v_8518, 0x7fffffc0u);
        const float v_8520 = v_raw_buf_50377.Load<float>(v_8519);
        const float v_8521 = v_8520;
        const uint v_8522 = v_8506 + 32u;
        const uint v_8523 = v_8522 + v_shift_50361;
        const bool v_8524 = (v_8523 < v_shift_50361);
        const uint v_8525 = v_8524 ? v_8522 : v_8523;
        const uint v_8526 = min(v_8525, 0x7fffffc0u);
        const float v_8527 = v_raw_buf_50377.Load<float>(v_8526);
        const float v_8528 = v_8527;
        const uint v_8529 = v_8506 + 52u;
        const uint v_8530 = v_8529 + v_shift_50361;
        const bool v_8531 = (v_8530 < v_shift_50361);
        const uint v_8532 = v_8531 ? v_8529 : v_8530;
        const uint v_8533 = min(v_8532, 0x7fffffc0u);
        const uint4 v_8534 = v_raw_buf_50377.Load4(v_8533);
        const uint v_8535 = v_8534.x;
        const uint v_8542 = v_8534.y;
        const uint v_8549 = v_8534.z;
        const uint v_8556 = v_8534.w;
        const uint v_8557 = v_8506 + 68u;
        const uint v_8558 = v_8557 + v_shift_50361;
        const bool v_8559 = (v_8558 < v_shift_50361);
        const uint v_8560 = v_8559 ? v_8557 : v_8558;
        const uint v_8561 = min(v_8560, 0x7fffffc0u);
        const float4 v_8562 = v_raw_buf_50377.Load<float4>(v_8561);
        const float v_8563 = v_8562.x;
        const float v_8570 = v_8562.y;
        const float v_8577 = v_8562.z;
        const float v_8584 = v_8562.w;
        const uint v_8585 = v_8506 + 84u;
        const uint v_8586 = v_8585 + v_shift_50361;
        const bool v_8587 = (v_8586 < v_shift_50361);
        const uint v_8588 = v_8587 ? v_8585 : v_8586;
        const uint v_8589 = min(v_8588, 0x7fffffc0u);
        const float4 v_8590 = v_raw_buf_50377.Load<float4>(v_8589);
        const float v_8591 = v_8590.x;
        const float v_8598 = v_8590.y;
        const float v_8605 = v_8590.z;
        const float v_8612 = v_8590.w;
        const uint v_8618 = asuint(v_8563);
        const uint v_8620 = asuint(v_8577);
        const uint v_8624 = asuint(v_8605);
        const uint v_8626 = asuint(v_8514);
        const uint v_8627 = asuint(v_8521);
        const uint v_8628 = (v_8627 | v_8626);
        const bool v_8629 = (v_8628 != 0u);
        const uint v_8630 = v_8629 ? 0xffffffffu : 0u;
        v_8632 = v_8535;
        v_8633 = v_8542;
        v_8634 = v_8549;
        v_8635 = v_8556;
        v_8636 = v_8618;
        v_8637 = v_8570;
        v_8638 = v_8620;
        v_8639 = v_8584;
        v_8640 = v_8528;
        v_8641 = v_8514;
        v_8642 = v_8591;
        v_8643 = v_8598;
        v_8644 = v_8624;
        v_8645 = v_8612;
        v_8646 = v_8521;
        v_8647 = v_8630;
    }
    else
    {
        v_8632 = v_8457;
        v_8633 = v_8458;
        v_8634 = v_8459;
        v_8635 = v_8460;
        v_8636 = v_8461;
        v_8637 = v_8462;
        v_8638 = v_8463;
        v_8639 = v_8464;
        v_8640 = 0.0f;
        v_8641 = 0.0f;
        v_8642 = v_8465;
        v_8643 = v_8466;
        v_8644 = v_8467;
        v_8645 = v_8468;
        v_8646 = v_5809;
        v_8647 = 0u;
    }
    const uint v_f2i_50750 = asuint(v_8642);
    const uint v_f2i_50708 = asuint(v_8645);
    const uint v_f2i_50707 = asuint(v_8643);
    const uint v_f2i_50706 = asuint(v_8639);
    const uint v_f2i_50705 = asuint(v_8637);
    const uint v_f2i_50570 = asuint(v_8646);
    const uint v_f2i_50569 = asuint(v_8641);
    const uint v_f2i_50568 = asuint(v_8640);
    const bool v_8648 = (0xffffffffu == v_8647);
    float v_9194 = 0.0f;
    float v_9195 = 0.0f;
    float v_9196 = 0.0f;
    float v_9197 = 0.0f;
    float v_9198 = 0.0f;
    float v_9199 = 0.0f;
    float v_9200 = 0.0f;
    if (v_8648)
    {
        const uint v_8651 = (v_f2i_50708 & 255u);
        const bool v_8652 = (255u == v_8651);
        const bool v_8653 = (v_8651 == v_232);
        const bool v_8654 = !v_8653;
        const bool v_8655 = v_8652 ? false : v_8654;
        float v_9186 = 0.0f;
        float v_9187 = 0.0f;
        float v_9188 = 0.0f;
        float v_9189 = 0.0f;
        float v_9190 = 0.0f;
        float v_9191 = 0.0f;
        float v_9192 = 0.0f;
        if (v_8655)
        {
            v_9186 = v_8469;
            v_9187 = v_8470;
            v_9188 = v_8471;
            v_9189 = v_8472;
            v_9190 = v_8473;
            v_9191 = v_8474;
            v_9192 = v_8477;
        }
        else
        {
            const bool v_8657 = (v_f2i_50569 == 0u);
            float v_9130 = 0.0f;
            float v_9131 = 0.0f;
            float v_9132 = 0.0f;
            float v_9133 = 0.0f;
            if (v_8657)
            {
                v_9130 = 0.0f;
                v_9131 = v_8472;
                v_9132 = v_8473;
                v_9133 = v_8474;
            }
            else
            {
                const uint v_8659 = (v_f2i_50706 & 0x00100000u);
                const bool v_8660 = (v_8659 == 0u);
                float v_8696 = 0.0f;
                float v_8697 = 0.0f;
                float v_8698 = 0.0f;
                float v_8699 = 0.0f;
                if (v_8660)
                {
                    const uint v_8681 = (v_f2i_50569 << 5u);
                    const uint v_8682 = (v_8681 >> 5u);
                    const uint v_htex_cl_50431 = min(v_8682, TITLE_LIMIT);
                    Texture2D<float4> v_htex_h_50432 = ResourceDescriptorHeap[v_htex_cl_50431];
                    const float4 v_8687 = v_htex_h_50432.Sample(v_hs80_50386, float2(v_6132, v_6131));
                    const float v_8688 = v_8687.y;
                    const float v_8689 = v_8687.z;
                    const float v_8690 = v_8687.w;
                    const float v_8691 = v_8687.x;
                    v_8696 = v_8691;
                    v_8697 = v_8688;
                    v_8698 = v_8689;
                    v_8699 = v_8690;
                }
                else
                {
                    const uint v_8662 = (v_f2i_50569 >> 8u);
                    const uint v_8663 = (v_8662 & 255u);
                    const float v_8664 = (float)v_8663;
                    const float v_8665 = asfloat(0x3b808081u) * v_8664;
                    const uint v_8667 = (v_f2i_50569 >> 16u);
                    const uint v_8668 = (v_8667 & 255u);
                    const float v_8669 = (float)v_8668;
                    const float v_8670 = asfloat(0x3b808081u) * v_8669;
                    const uint v_8672 = (v_f2i_50569 >> 24u);
                    const uint v_8673 = (v_8672 & 255u);
                    const float v_8674 = (float)v_8673;
                    const float v_8675 = asfloat(0x3b808081u) * v_8674;
                    const uint v_8676 = (v_f2i_50569 & 255u);
                    const float v_8677 = (float)v_8676;
                    const float v_8678 = asfloat(0x3b808081u) * v_8677;
                    v_8696 = v_8678;
                    v_8697 = v_8665;
                    v_8698 = v_8670;
                    v_8699 = v_8675;
                }
                const uint v_8700 = (v_f2i_50568 >> 24u);
                const uint v_8701 = (v_8700 & 255u);
                const float v_8702 = (float)v_8701;
                const float v_8703 = asfloat(0x3b808081u) * v_8699;
                const float v_8704 = v_8703 * v_8702;
                const uint v_8705 = (v_f2i_50706 & 4096u);
                const bool v_8706 = (v_8705 != 0u);
                if (v_8706)
                {
                    v_9130 = v_8704;
                    v_9131 = v_8472;
                    v_9132 = v_8473;
                    v_9133 = v_8474;
                }
                else
                {
                    const bool v_8709 = (v_8633 < 0x01000000u);
                    float v_8799 = 0.0f;
                    float v_8800 = 0.0f;
                    float v_8801 = 0.0f;
                    float v_8802 = 0.0f;
                    float v_8803 = 0.0f;
                    float v_8804 = 0.0f;
                    float v_8805 = 0.0f;
                    float v_8806 = 0.0f;
                    if (v_8709)
                    {
                        v_8799 = 0.0f;
                        v_8800 = 0.0f;
                        v_8801 = 0.0f;
                        v_8802 = 0.0f;
                        v_8803 = v_8696;
                        v_8804 = v_8698;
                        v_8805 = v_8697;
                        v_8806 = v_8475;
                    }
                    else
                    {
                        const uint v_8711 = (v_8633 & 255u);
                        const float v_8712 = (float)v_8711;
                        const uint v_8713 = (v_8633 >> 8u);
                        const uint v_8714 = (v_8713 & 255u);
                        const float v_8715 = (float)v_8714;
                        const uint v_8716 = (v_8633 >> 16u);
                        const uint v_8717 = (v_8716 & 255u);
                        const float v_8718 = (float)v_8717;
                        const bool v_8720 = (0.5f > v_8697);
                        const bool v_8721 = v_8720 ? false : true;
                        float v_8745 = 0.0f;
                        float v_8746 = 0.0f;
                        float v_8747 = 0.0f;
                        float v_8748 = 0.0f;
                        float v_8749 = 0.0f;
                        float v_8750 = 0.0f;
                        float v_8751 = 0.0f;
                        if (v_8721)
                        {
                            v_8745 = v_8712;
                            v_8746 = v_8718;
                            v_8747 = v_8715;
                            v_8748 = v_8696;
                            v_8749 = v_8698;
                            v_8750 = v_8697;
                            v_8751 = v_8475;
                        }
                        else
                        {
                            const float v_8724 = v_8697 + v_8697;
                            const uint v_8726 = (v_8632 & 255u);
                            const float v_8727 = (float)v_8726;
                            const float v_8728 = v_8712 - v_8727;
                            const float v_8729 = mad(v_8728, v_8724, v_8727);
                            const uint v_8731 = (v_8632 >> 8u);
                            const uint v_8732 = (v_8731 & 255u);
                            const float v_8733 = (float)v_8732;
                            const float v_8734 = v_8715 - v_8733;
                            const float v_8735 = mad(v_8734, v_8724, v_8733);
                            const uint v_8737 = (v_8632 >> 16u);
                            const uint v_8738 = (v_8737 & 255u);
                            const float v_8739 = (float)v_8738;
                            const float v_8740 = v_8718 - v_8739;
                            const float v_8741 = mad(v_8740, v_8724, v_8739);
                            v_8745 = v_8728;
                            v_8746 = v_8740;
                            v_8747 = v_8734;
                            v_8748 = v_8729;
                            v_8749 = v_8735;
                            v_8750 = v_8741;
                            v_8751 = v_8724;
                        }
                        const bool v_8752 = (0.5f > v_8697);
                        float v_8777 = 0.0f;
                        float v_8778 = 0.0f;
                        float v_8779 = 0.0f;
                        float v_8780 = 0.0f;
                        if (v_8752)
                        {
                            v_8777 = v_8748;
                            v_8778 = v_8749;
                            v_8779 = v_8750;
                            v_8780 = v_8751;
                        }
                        else
                        {
                            const float v_8755 = v_8697 + -0.5f;
                            const float v_8756 = v_8755 * 2.0f;
                            const uint v_8757 = (v_8634 >> 16u);
                            const uint v_8758 = (v_8757 & 255u);
                            const float v_8759 = (float)v_8758;
                            const float v_8760 = v_8759 - v_8746;
                            const float v_8761 = mad(v_8760, v_8756, v_8746);
                            const uint v_8762 = (v_8634 >> 8u);
                            const uint v_8763 = (v_8762 & 255u);
                            const float v_8764 = (float)v_8763;
                            const float v_8765 = v_8764 - v_8747;
                            const float v_8766 = mad(v_8765, v_8756, v_8747);
                            const uint v_8767 = (v_8634 & 255u);
                            const float v_8768 = (float)v_8767;
                            const float v_8769 = v_8768 - v_8745;
                            const float v_8770 = mad(v_8769, v_8756, v_8745);
                            v_8777 = v_8770;
                            v_8778 = v_8766;
                            v_8779 = v_8761;
                            v_8780 = v_8756;
                        }
                        const float v_8782 = asfloat(0x3b808081u) * v_8779;
                        const uint v_8783 = (v_8633 >> 24u);
                        const uint v_8784 = (v_8783 & 255u);
                        const float v_8785 = (float)v_8784;
                        const float v_8786 = asfloat(0x3b808081u) * v_8785;
                        const float v_8787 = v_8782 * v_8786;
                        const float v_8790 = asfloat(0x3b808081u) * v_8778;
                        const float v_8791 = v_8790 * v_8786;
                        const float v_8794 = asfloat(0x3b808081u) * v_8777;
                        const float v_8795 = v_8794 * v_8786;
                        v_8799 = v_8787;
                        v_8800 = v_8704;
                        v_8801 = v_8791;
                        v_8802 = v_8795;
                        v_8803 = v_8795;
                        v_8804 = v_8787;
                        v_8805 = v_8791;
                        v_8806 = v_8780;
                    }
                    const bool v_8807 = (v_f2i_50705 < 0x01000000u);
                    float v_9018 = 0.0f;
                    float v_9019 = 0.0f;
                    float v_9020 = 0.0f;
                    float v_9021 = 0.0f;
                    bool run_8914 = false;
                    float v_8915 = 0.0f;
                    float v_8916 = 0.0f;
                    float v_8917 = 0.0f;
                    float v_8918 = 0.0f;
                    float v_8919 = 0.0f;
                    uint v_8920 = 0u;
                    float v_8921 = 0.0f;
                    if (v_8807)
                    {
                        const bool v_8912 = (v_f2i_50707 < 0x01000000u);
                        if (v_8912)
                        {
                            v_9018 = v_8704;
                            v_9019 = v_8803;
                            v_9020 = v_8804;
                            v_9021 = v_8805;
                        }
                        else
                        {
                            v_8915 = v_8799;
                            v_8916 = v_8800;
                            v_8917 = v_8801;
                            v_8918 = v_8802;
                            v_8919 = v_8806;
                            v_8920 = v_8476;
                            v_8921 = v_8478;
                            run_8914 = true;
                        }
                    }
                    else
                    {
                        const uint v_8809 = (v_f2i_50705 & 255u);
                        const float v_8810 = (float)v_8809;
                        const uint v_8811 = (v_f2i_50705 >> 8u);
                        const uint v_8812 = (v_8811 & 255u);
                        const float v_8813 = (float)v_8812;
                        const uint v_8814 = (v_f2i_50705 >> 16u);
                        const uint v_8815 = (v_8814 & 255u);
                        const float v_8816 = (float)v_8815;
                        const bool v_8818 = (0.5f > v_8697);
                        const bool v_8819 = v_8818 ? false : true;
                        float v_8842 = 0.0f;
                        float v_8843 = 0.0f;
                        float v_8844 = 0.0f;
                        uint v_8845 = 0u;
                        float v_8846 = 0.0f;
                        float v_8847 = 0.0f;
                        if (v_8819)
                        {
                            v_8842 = v_8810;
                            v_8843 = v_8816;
                            v_8844 = v_8813;
                            v_8845 = v_8476;
                            v_8846 = v_8478;
                            v_8847 = v_8479;
                        }
                        else
                        {
                            const uint v_8821 = (v_8636 & 255u);
                            const float v_8822 = (float)v_8821;
                            const float v_8823 = v_8810 - v_8822;
                            const float v_8825 = v_8697 + v_8697;
                            const float v_8826 = mad(v_8823, v_8825, v_8822);
                            const uint v_8827 = asuint(v_8826);
                            const uint v_8828 = (v_8636 >> 8u);
                            const uint v_8829 = (v_8828 & 255u);
                            const float v_8830 = (float)v_8829;
                            const float v_8831 = v_8813 - v_8830;
                            const float v_8832 = mad(v_8831, v_8825, v_8830);
                            const uint v_8834 = (v_8636 >> 16u);
                            const uint v_8835 = (v_8834 & 255u);
                            const float v_8836 = (float)v_8835;
                            const float v_8837 = v_8816 - v_8836;
                            const float v_8838 = mad(v_8837, v_8825, v_8836);
                            v_8842 = v_8823;
                            v_8843 = v_8837;
                            v_8844 = v_8831;
                            v_8845 = v_8827;
                            v_8846 = v_8832;
                            v_8847 = v_8838;
                        }
                        const bool v_8848 = (0.5f > v_8697);
                        uint v_8872 = 0u;
                        float v_8873 = 0.0f;
                        float v_8874 = 0.0f;
                        if (v_8848)
                        {
                            v_8872 = v_8845;
                            v_8873 = v_8846;
                            v_8874 = v_8847;
                        }
                        else
                        {
                            const float v_8851 = v_8697 + -0.5f;
                            const float v_8852 = v_8851 * 2.0f;
                            const uint v_8853 = (v_8638 >> 16u);
                            const uint v_8854 = (v_8853 & 255u);
                            const float v_8855 = (float)v_8854;
                            const float v_8856 = v_8855 - v_8843;
                            const float v_8857 = mad(v_8856, v_8852, v_8843);
                            const uint v_8858 = (v_8638 >> 8u);
                            const uint v_8859 = (v_8858 & 255u);
                            const float v_8860 = (float)v_8859;
                            const float v_8861 = v_8860 - v_8844;
                            const float v_8862 = mad(v_8861, v_8852, v_8844);
                            const uint v_8863 = (v_8638 & 255u);
                            const float v_8864 = (float)v_8863;
                            const float v_8865 = v_8864 - v_8842;
                            const float v_8866 = mad(v_8865, v_8852, v_8842);
                            const uint v_8869 = asuint(v_8866);
                            v_8872 = v_8869;
                            v_8873 = v_8862;
                            v_8874 = v_8857;
                        }
                        const float v_8876 = asfloat(0x3b808081u) * v_8874;
                        const uint v_8878 = (v_f2i_50705 >> 24u);
                        const uint v_8879 = (v_8878 & 255u);
                        const float v_8880 = (float)v_8879;
                        const float v_8881 = asfloat(0x3b808081u) * v_8880;
                        const float v_8882 = v_8881 * v_8696;
                        const float v_8883 = v_8876 * v_8882;
                        const float v_8885 = -v_8881;
                        const float v_8886 = mad(v_8885, v_8696, 1.0f);
                        const float v_8887 = mad(v_8886, v_8799, v_8883);
                        const float v_8889 = asfloat(0x3b808081u) * v_8873;
                        const float v_8890 = v_8889 * v_8882;
                        const float v_8892 = mad(v_8886, v_8801, v_8890);
                        const float v_8893 = asfloat(v_8872);
                        const float v_8894 = asfloat(0x3b808081u) * v_8893;
                        const float v_8895 = v_8882 * v_8894;
                        const float v_8897 = mad(v_8886, v_8802, v_8895);
                        const float v_8899 = max(v_8800, v_8696);
                        const float v_8900 = min(v_8899, v_8704);
                        const bool v_8905 = (v_f2i_50707 < 0x01000000u);
                        if (v_8905)
                        {
                            v_9018 = v_8900;
                            v_9019 = v_8897;
                            v_9020 = v_8887;
                            v_9021 = v_8892;
                        }
                        else
                        {
                            const uint v_8909 = asuint(v_8894);
                            v_8915 = v_8887;
                            v_8916 = v_8900;
                            v_8917 = v_8892;
                            v_8918 = v_8897;
                            v_8919 = v_8882;
                            v_8920 = v_8909;
                            v_8921 = v_8886;
                            run_8914 = true;
                        }
                    }
                    if (run_8914)
                    {
                        const uint v_8922 = (v_f2i_50707 & 255u);
                        const float v_8923 = (float)v_8922;
                        const uint v_8924 = (v_f2i_50707 >> 8u);
                        const uint v_8925 = (v_8924 & 255u);
                        const float v_8926 = (float)v_8925;
                        const uint v_8927 = (v_f2i_50707 >> 16u);
                        const uint v_8928 = (v_8927 & 255u);
                        const float v_8929 = (float)v_8928;
                        const bool v_8931 = (0.5f > v_8697);
                        const bool v_8932 = v_8931 ? false : true;
                        float v_8954 = 0.0f;
                        float v_8955 = 0.0f;
                        float v_8956 = 0.0f;
                        float v_8957 = 0.0f;
                        uint v_8958 = 0u;
                        float v_8959 = 0.0f;
                        if (v_8932)
                        {
                            v_8954 = v_8923;
                            v_8955 = v_8926;
                            v_8956 = v_8929;
                            v_8957 = v_8919;
                            v_8958 = v_8920;
                            v_8959 = v_8921;
                        }
                        else
                        {
                            const uint v_8934 = (v_f2i_50750 & 255u);
                            const float v_8935 = (float)v_8934;
                            const float v_8936 = v_8923 - v_8935;
                            const float v_8937 = v_8697 + v_8697;
                            const float v_8938 = mad(v_8936, v_8937, v_8935);
                            const uint v_8940 = (v_f2i_50750 >> 8u);
                            const uint v_8941 = (v_8940 & 255u);
                            const float v_8942 = (float)v_8941;
                            const float v_8943 = v_8926 - v_8942;
                            const float v_8944 = mad(v_8943, v_8937, v_8942);
                            const uint v_8945 = asuint(v_8944);
                            const uint v_8946 = (v_f2i_50750 >> 16u);
                            const uint v_8947 = (v_8946 & 255u);
                            const float v_8948 = (float)v_8947;
                            const float v_8949 = v_8929 - v_8948;
                            const float v_8950 = mad(v_8949, v_8937, v_8948);
                            v_8954 = v_8936;
                            v_8955 = v_8943;
                            v_8956 = v_8949;
                            v_8957 = v_8950;
                            v_8958 = v_8945;
                            v_8959 = v_8938;
                        }
                        const bool v_8960 = (0.5f > v_8697);
                        float v_8983 = 0.0f;
                        uint v_8984 = 0u;
                        float v_8985 = 0.0f;
                        if (v_8960)
                        {
                            v_8983 = v_8957;
                            v_8984 = v_8958;
                            v_8985 = v_8959;
                        }
                        else
                        {
                            const float v_8962 = v_8697 + -0.5f;
                            const float v_8963 = v_8962 * 2.0f;
                            const uint v_8964 = (v_8644 >> 16u);
                            const uint v_8965 = (v_8964 & 255u);
                            const float v_8966 = (float)v_8965;
                            const float v_8967 = v_8966 - v_8956;
                            const float v_8968 = mad(v_8967, v_8963, v_8956);
                            const uint v_8969 = (v_8644 >> 8u);
                            const uint v_8970 = (v_8969 & 255u);
                            const float v_8971 = (float)v_8970;
                            const float v_8972 = v_8971 - v_8955;
                            const float v_8973 = mad(v_8972, v_8963, v_8955);
                            const uint v_8974 = (v_8644 & 255u);
                            const float v_8975 = (float)v_8974;
                            const float v_8976 = v_8975 - v_8954;
                            const float v_8977 = mad(v_8976, v_8963, v_8954);
                            const uint v_8979 = asuint(v_8973);
                            v_8983 = v_8968;
                            v_8984 = v_8979;
                            v_8985 = v_8977;
                        }
                        const uint v_8986 = (v_f2i_50707 >> 24u);
                        const uint v_8987 = (v_8986 & 255u);
                        const float v_8988 = (float)v_8987;
                        const float v_8989 = asfloat(0x3b808081u) * v_8988;
                        const float v_8990 = -v_8989;
                        const float v_8992 = mad(v_8990, v_8698, 1.0f);
                        const float v_8994 = asfloat(0x3b808081u) * v_8985;
                        const float v_8995 = v_8989 * v_8698;
                        const float v_8996 = v_8995 * v_8994;
                        const float v_8998 = mad(v_8992, v_8918, v_8996);
                        const float v_8999 = asfloat(v_8984);
                        const float v_9000 = asfloat(0x3b808081u) * v_8999;
                        const float v_9001 = v_9000 * v_8995;
                        const float v_9003 = mad(v_8992, v_8917, v_9001);
                        const float v_9006 = asfloat(0x3b808081u) * v_8983;
                        const float v_9007 = v_9006 * v_8995;
                        const float v_9008 = mad(v_8992, v_8915, v_9007);
                        const float v_9010 = max(v_8916, v_8698);
                        const float v_9011 = min(v_9010, v_8704);
                        v_9018 = v_9011;
                        v_9019 = v_8998;
                        v_9020 = v_9008;
                        v_9021 = v_9003;
                    }
                    const float v_9022 = asfloat(v_8635);
                    const bool v_9023 = (v_9022 == 1.0f);
                    const bool v_9024 = (v_8652 || v_8653);
                    const bool v_9025 = (v_9023 && v_9024);
                    float v_9080 = 0.0f;
                    float v_9081 = 0.0f;
                    float v_9082 = 0.0f;
                    if (v_9025)
                    {
                        v_9080 = v_9019;
                        v_9081 = v_9020;
                        v_9082 = v_9021;
                    }
                    else
                    {
                        const float v_9029 = min(v_9021, v_9020);
                        const bool v_9030 = (v_8652 || v_8653);
                        const bool v_9031 = (v_9021 < v_9020);
                        const bool v_9032 = (v_9031 && v_9030);
                        const uint v_9033 = v_9032 ? 0xbf800000u : 0u;
                        const uint v_9034 = v_9032 ? 0x3f2aaaabu : 0xbeaaaaabu;
                        const float v_9035 = max(v_9021, v_9020);
                        const bool v_9037 = (v_9019 < v_9035);
                        const bool v_9038 = (v_9037 && v_9030);
                        const uint v_9039 = v_9038 ? v_9034 : v_9033;
                        const float v_9040 = max(v_9019, v_9035);
                        const float v_9041 = min(v_9019, v_9035);
                        const float v_9042 = min(v_9041, v_9029);
                        const float v_9043 = v_9040 - v_9042;
                        const float v_9044 = mad(asfloat(0x40c00000u), v_9043, asfloat(0x2edbe6ffu));
                        const float v_9045 = rcp(v_9044);
                        const float v_9046 = asfloat(v_9039);
                        const float v_9047 = v_9041 - v_9029;
                        const float v_9048 = mad(v_9047, v_9045, v_9046);
                        const float v_9049 = asfloat(0x2edbe6ffu) + v_9040;
                        const float v_9050 = rcp(v_9049);
                        const float v_9051 = v_9043 * v_9050;
                        const float v_9052 = v_9022 * v_9051;
                        const float v_9053 = abs(v_9048);
                        const float v_9054 = mad(v_9053, asfloat(0x40c00000u), asfloat(0xc0400000u));
                        const float v_9055 = abs(v_9054);
                        const float v_9056 = v_9055 + -1.0f;
                        const float v_9057 = saturate(v_9056);
                        const float v_9058 = -1.0f + v_9057;
                        const float v_9059 = mad(v_9058, v_9052, 1.0f);
                        const float v_9060 = v_9059 * v_9040;
                        const float v_9062 = mad(asfloat(0x40c00000u), v_9053, -2.0f);
                        const float v_9063 = abs(v_9062);
                        const float v_9064 = 2.0f - v_9063;
                        const float v_9065 = saturate(v_9064);
                        const float v_9066 = -1.0f + v_9065;
                        const float v_9067 = mad(v_9066, v_9052, 1.0f);
                        const float v_9068 = v_9067 * v_9040;
                        const float v_9070 = mad(asfloat(0x40c00000u), v_9053, asfloat(0xc0800000u));
                        const float v_9071 = abs(v_9070);
                        const float v_9072 = 2.0f - v_9071;
                        const float v_9073 = saturate(v_9072);
                        const float v_9074 = -1.0f + v_9073;
                        const float v_9075 = mad(v_9074, v_9052, 1.0f);
                        const float v_9076 = v_9075 * v_9040;
                        v_9080 = v_9060;
                        v_9081 = v_9076;
                        v_9082 = v_9068;
                    }
                    const uint v_9084 = (v_f2i_50708 >> 8u);
                    const uint v_9085 = (v_9084 & 255u);
                    const float v_9086 = (float)v_9085;
                    const float v_9087 = asfloat(0x3b808081u) * v_9086;
                    const float v_9088 = mad(asfloat(0xbb808081u), v_9086, 1.0f);
                    const float v_9089 = mad(v_9087, v_8474, v_9088);
                    const float v_9091 = v_9080 * v_9089;
                    const float v_9093 = mad(v_9087, v_8472, v_9088);
                    const float v_9095 = v_9082 * v_9093;
                    const float v_9098 = mad(v_9087, v_8473, v_9088);
                    const float v_9099 = v_9081 * v_9098;
                    const uint v_9100 = (v_f2i_50706 & 65536u);
                    const bool v_9101 = (v_9100 == 0u);
                    const bool v_9102 = (v_8652 || v_8653);
                    const bool v_9103 = (v_9101 && v_9102);
                    const float v_9106 = v_9091 * v_9018;
                    const float v_9108 = v_9103 ? v_9106 : v_9091;
                    const float v_9110 = v_9095 * v_9018;
                    const float v_9112 = v_9103 ? v_9110 : v_9095;
                    const float v_9114 = v_9099 * v_9018;
                    const float v_9116 = v_9103 ? v_9114 : v_9099;
                    const float v_9117 = 1.0f - v_9018;
                    const float v_9119 = mad(v_9117, v_8474, v_9108);
                    const float v_9121 = mad(v_9117, v_8472, v_9112);
                    const float v_9123 = mad(v_9117, v_8473, v_9116);
                    v_9130 = v_9018;
                    v_9131 = v_9121;
                    v_9132 = v_9123;
                    v_9133 = v_9119;
                }
            }
            const bool v_9134 = (v_f2i_50570 == 0u);
            if (v_9134)
            {
                v_9186 = v_8469;
                v_9187 = v_8470;
                v_9188 = v_8471;
                v_9189 = v_9131;
                v_9190 = v_9132;
                v_9191 = v_9133;
                v_9192 = v_8477;
            }
            else
            {
                const uint v_9136 = (v_f2i_50706 & 0x00400000u);
                const bool v_9137 = (v_9136 == 0u);
                float v_9162 = 0.0f;
                float v_9163 = 0.0f;
                float v_9164 = 0.0f;
                if (v_9137)
                {
                    const uint v_9151 = (v_f2i_50570 << 5u);
                    const uint v_9152 = (v_9151 >> 5u);
                    const uint v_htex_cl_50433 = min(v_9152, TITLE_LIMIT);
                    Texture2D<float4> v_htex_h_50434 = ResourceDescriptorHeap[v_htex_cl_50433];
                    const float4 v_9157 = v_htex_h_50434.Sample(v_s2_50383, float2(v_6132, v_6131));
                    const float v_9158 = v_9157.y;
                    const float v_9159 = v_9157.z;
                    const float v_9160 = v_9157.x;
                    v_9162 = v_9160;
                    v_9163 = v_9158;
                    v_9164 = v_9159;
                }
                else
                {
                    const uint v_9139 = (v_f2i_50570 >> 16u);
                    const uint v_9140 = (v_9139 & 255u);
                    const float v_9141 = (float)v_9140;
                    const float v_9142 = asfloat(0x3b808081u) * v_9141;
                    const uint v_9143 = (v_f2i_50570 & 255u);
                    const float v_9144 = (float)v_9143;
                    const float v_9145 = asfloat(0x3b808081u) * v_9144;
                    const uint v_9146 = (v_f2i_50570 >> 8u);
                    const uint v_9147 = (v_9146 & 255u);
                    const float v_9148 = (float)v_9147;
                    const float v_9149 = asfloat(0x3b808081u) * v_9148;
                    v_9162 = v_9145;
                    v_9163 = v_9149;
                    v_9164 = v_9142;
                }
                const bool v_9165 = (v_8652 || v_8653);
                const bool v_9167 = (asfloat(0x3dcccccdu) >= v_9130);
                const bool v_9168 = (v_9167 && v_9165);
                const float v_9169 = v_9168 ? v_8477 : asfloat(0x3efcfcfdu);
                const float v_9171 = 1.0f - v_9130;
                const float v_9172 = v_9171 * v_8469;
                const float v_9173 = mad(v_9162, v_9130, v_9172);
                const float v_9175 = v_9171 * v_8470;
                const float v_9176 = mad(v_9163, v_9130, v_9175);
                const float v_9178 = v_9171 * v_8471;
                const float v_9179 = mad(v_9164, v_9130, v_9178);
                v_9186 = v_9173;
                v_9187 = v_9176;
                v_9188 = v_9179;
                v_9189 = v_9131;
                v_9190 = v_9132;
                v_9191 = v_9133;
                v_9192 = v_9169;
            }
        }
        v_9194 = v_9186;
        v_9195 = v_9187;
        v_9196 = v_9188;
        v_9197 = v_9189;
        v_9198 = v_9190;
        v_9199 = v_9191;
        v_9200 = v_9192;
    }
    else
    {
        v_9194 = v_8469;
        v_9195 = v_8470;
        v_9196 = v_8471;
        v_9197 = v_8472;
        v_9198 = v_8473;
        v_9199 = v_8474;
        v_9200 = v_8477;
    }
    const uint v_tw_32_50344 = table_word(u_t0, 32u);
    ByteAddressBuffer v_raw_buf_50378 = ResourceDescriptorHeap[min(v_tw_32_50344, NULL_SLOT)];
    const uint v_shift_50362 = raw_shift(v_tw_32_50344);
    const uint v_9223 = (v_186 >> 16u);
    const uint v_9224 = v_9223 * 416u;
    const uint v_9225 = v_9224 + 364u;
    const uint v_9226 = v_9225 + v_shift_50362;
    const bool v_9227 = (v_9226 < v_shift_50362);
    const uint v_9228 = v_9227 ? v_9225 : v_9226;
    const uint v_9229 = min(v_9228, 0x7fffffc0u);
    const uint v_9233 = v_raw_buf_50378.Load(v_9229);
    const uint v_9234 = v_9233;
    const uint v_9236 = (v_9234 & 2u);
    const bool v_9237 = (v_9236 == 0u);
    float v_9753 = 0.0f;
    float v_9754 = 0.0f;
    float v_9755 = 0.0f;
    float v_9756 = 0.0f;
    float v_9757 = 0.0f;
    float v_9758 = 0.0f;
    float v_9759 = 0.0f;
    float v_9760 = 0.0f;
    float v_9761 = 0.0f;
    if (v_9237)
    {
        v_9753 = v_9195;
        v_9754 = 0.0f;
        v_9755 = 0.0f;
        v_9756 = v_9196;
        v_9757 = 0.0f;
        v_9758 = 0.0f;
        v_9759 = v_9197;
        v_9760 = v_9198;
        v_9761 = v_9199;
    }
    else
    {
        const uint v_tw_4352_50345 = table_word(u_t0, 4352u);
        Texture2D<float4> v_tbl_tex_50435 = ResourceDescriptorHeap[min(v_tw_4352_50345, NULL_SLOT)];
        const float v_9250 = v_2251 * v_236;
        const float v_9252 = v_2250 * v_235;
        const float4 v_9255 = v_tbl_tex_50435.Sample(v_s1_50382, float2(v_9250, v_9252));
        const float v_9256 = v_9255.y;
        const float v_9257 = v_9255.z;
        const float v_9258 = v_9255.x;
        const float v_9259 = input.tc3.w;
        const bool v_9260 = (0.0f < v_9259);
        float v_9398 = 0.0f;
        float v_9399 = 0.0f;
        float v_9400 = 0.0f;
        float v_9401 = 0.0f;
        float v_9402 = 0.0f;
        float v_9403 = 0.0f;
        float v_9404 = 0.0f;
        float v_9405 = 0.0f;
        float v_9406 = 0.0f;
        if (v_9260)
        {
            const uint v_9273 = v_9224 + 20u;
            const uint v_9274 = v_9273 + v_shift_50362;
            const bool v_9275 = (v_9274 < v_shift_50362);
            const uint v_9276 = v_9275 ? v_9273 : v_9274;
            const uint v_9277 = min(v_9276, 0x7fffffc0u);
            const float3 v_9278 = v_raw_buf_50378.Load<float3>(v_9277);
            const float v_9279 = v_9278.x;
            const float v_9286 = v_9278.y;
            const float v_9293 = v_9278.z;
            const uint v_9294 = v_9224 + 260u;
            const uint v_9295 = v_9294 + v_shift_50362;
            const bool v_9296 = (v_9295 < v_shift_50362);
            const uint v_9297 = v_9296 ? v_9294 : v_9295;
            const uint v_9298 = min(v_9297, 0x7fffffc0u);
            const float2 v_9299 = v_raw_buf_50378.Load<float2>(v_9298);
            const float v_9300 = v_9299.x;
            const float v_9307 = v_9299.y;
            const uint v_9308 = v_9224 + 228u;
            const uint v_9309 = v_9308 + v_shift_50362;
            const bool v_9310 = (v_9309 < v_shift_50362);
            const uint v_9311 = v_9310 ? v_9308 : v_9309;
            const uint v_9312 = min(v_9311, 0x7fffffc0u);
            const float2 v_9313 = v_raw_buf_50378.Load<float2>(v_9312);
            const float v_9314 = v_9313.x;
            const float v_9321 = v_9313.y;
            const float v_9322 = mad(v_9256, 2.0f, -1.0f);
            const float v_9323 = v_9300 * v_9322;
            const float v_9324 = -v_9323;
            const float v_9325 = mad(v_9324, v_9323, 1.0f);
            const float v_9326 = mad(v_9258, 2.0f, -1.0f);
            const float v_9327 = v_9300 * v_9326;
            const float v_9328 = -v_9327;
            const float v_9329 = mad(v_9328, v_9327, v_9325);
            const float v_9333 = asfloat(0x3f372474u) * v_9197;
            const float v_9334 = mad(asfloat(0x3e59999au), v_9199, v_9333);
            const float v_9335 = mad(asfloat(0x3d93a92au), v_9198, v_9334);
            const float v_9336 = max(asfloat(0x358637bdu), v_9335);
            const float v_9337 = rcp(v_9336);
            const float v_9338 = asfloat(0x3f372474u) * v_9286;
            const float v_9339 = mad(asfloat(0x3e59999au), v_9279, v_9338);
            const float v_9340 = mad(asfloat(0x3d93a92au), v_9293, v_9339);
            const float v_9341 = v_9340 * v_9259;
            const float v_9342 = v_9341 * v_9337;
            const float v_9343 = -v_9340;
            const float v_9344 = mad(v_9259, v_9343, v_9335);
            const float v_9345 = asfloat(0x41200000u) * v_9344;
            const float v_9346 = saturate(v_9345);
            const float v_9347 = 0.5f * v_9259;
            const float v_9348 = v_9347 * v_9346;
            const float v_9349 = saturate(v_9335);
            const float v_9350 = mad(v_9349, 2.0f, 1.0f);
            const float v_9351 = v_9348 * v_9350;
            const float v_9352 = v_9321 - v_9314;
            const float v_9354 = v_9314 - v_9195;
            const float v_9355 = mad(v_9352, v_9257, v_9354);
            const float v_9356 = saturate(v_9342);
            const float v_9357 = -1.0f + v_9356;
            const float v_9358 = saturate(v_9351);
            const float v_9359 = mad(v_9357, v_9358, 1.0f);
            const float v_9360 = -v_9359;
            const float v_9361 = mad(v_9360, v_9199, v_9279);
            const float v_9362 = v_9359 * v_9199;
            const float v_9363 = mad(v_9361, v_9259, v_9362);
            const float v_9364 = mad(v_9360, v_9197, v_9286);
            const float v_9365 = v_9359 * v_9197;
            const float v_9366 = mad(v_9364, v_9259, v_9365);
            const float v_9367 = v_9359 * v_9198;
            const float v_9368 = mad(v_9360, v_9198, v_9293);
            const float v_9369 = mad(v_9368, v_9259, v_9367);
            const float v_9370 = saturate(v_9259);
            const float v_9371 = -v_9370;
            const float v_9373 = mad(v_9371, v_9196, v_9196);
            const float v_9374 = mad(v_9370, v_9355, v_9195);
            const float v_9375 = v_9323 * v_5585;
            const float v_9376 = mad(v_9327, v_5574, v_9375);
            const float v_9377 = max(asfloat(0x38d1b717u), v_9329);
            const float v_9378 = sqrt(v_9377);
            const float v_9379 = v_9323 * v_5589;
            const float v_9380 = mad(v_9327, v_5578, v_9379);
            const float v_9381 = mad(v_9378, v_5567, v_9380);
            const float v_9382 = v_9307 * v_9259;
            const float v_9385 = saturate(v_9382);
            const float v_9391 = mad(v_9378, v_5563, v_9376);
            const float v_9393 = v_9323 * v_5587;
            const float v_9394 = mad(v_9327, v_5576, v_9393);
            const float v_9395 = mad(v_9378, v_5565, v_9394);
            v_9398 = v_9374;
            v_9399 = v_9381;
            v_9400 = v_9391;
            v_9401 = v_9373;
            v_9402 = v_9395;
            v_9403 = v_9385;
            v_9404 = v_9366;
            v_9405 = v_9369;
            v_9406 = v_9363;
        }
        else
        {
            v_9398 = v_9195;
            v_9399 = 0.0f;
            v_9400 = 0.0f;
            v_9401 = v_9196;
            v_9402 = 0.0f;
            v_9403 = 0.0f;
            v_9404 = v_9197;
            v_9405 = v_9198;
            v_9406 = v_9199;
        }
        const uint v_9417 = v_9224 + 196u;
        const uint v_9418 = v_9417 + v_shift_50362;
        const bool v_9419 = (v_9418 < v_shift_50362);
        const uint v_9420 = v_9419 ? v_9417 : v_9418;
        const uint v_9421 = min(v_9420, 0x7fffffc0u);
        const float3 v_9422 = v_raw_buf_50378.Load<float3>(v_9421);
        const float v_9423 = v_9422.x;
        const float v_9430 = v_9422.y;
        const float v_9437 = v_9422.z;
        const float v_9438 = input.tc8;
        const float v_9439 = v_9430 * v_9438;
        const float v_9440 = input.tc7;
        const float v_9441 = mad(v_9423, v_9440, v_9439);
        const float v_9442 = asfloat(0x42c80000u) * v_9438;
        const float v_9443 = saturate(v_9442);
        const float v_9444 = mad(v_9437, v_9443, v_9441);
        const bool v_9445 = (0.0f < v_9444);
        const bool v_9446 = (0.0f > v_9444);
        const bool v_9447 = (v_9445 || v_9446);
        float v_9559 = 0.0f;
        if (v_9447)
        {
            const uint v_tw_3872_50346 = table_word(u_t0, 3872u);
            Texture2D<float4> v_tbl_tex_50436 = ResourceDescriptorHeap[min(v_tw_3872_50346, NULL_SLOT)];
            const float4 v_9462 = v_tbl_tex_50436.Sample(v_s1_50382, float2(v_9250, v_9252));
            const float v_9463 = v_9462.y;
            const float v_9464 = v_9462.z;
            const float v_9465 = v_9462.w;
            const float v_9466 = v_9462.x;
            const uint v_9477 = v_9224 + 176u;
            const uint v_9478 = v_9477 + v_shift_50362;
            const bool v_9479 = (v_9478 < v_shift_50362);
            const uint v_9480 = v_9479 ? v_9477 : v_9478;
            const uint v_9481 = min(v_9480, 0x7fffffc0u);
            const float v_9482 = v_raw_buf_50378.Load<float>(v_9481);
            const float v_9483 = v_9482;
            const uint v_9484 = (uint)v_9483;
            const bool v_9488 = (v_9484 == 1u);
            const float v_9491 = v_9488 ? v_9463 : v_9466;
            const bool v_9492 = (v_9484 == 2u);
            const float v_9494 = v_9492 ? v_9464 : v_9491;
            const bool v_9495 = (v_9484 == 3u);
            const float v_9497 = v_9495 ? v_9465 : v_9494;
            const uint v_9498 = v_9224 + 292u;
            const uint v_9499 = v_9498 + v_shift_50362;
            const bool v_9500 = (v_9499 < v_shift_50362);
            const uint v_9501 = v_9500 ? v_9498 : v_9499;
            const uint v_9502 = min(v_9501, 0x7fffffc0u);
            const float4 v_9503 = v_raw_buf_50378.Load<float4>(v_9502);
            const float v_9504 = v_9503.x;
            const float v_9511 = v_9503.y;
            const float v_9518 = v_9503.z;
            const float v_9525 = v_9503.w;
            const float v_9527 = -0.125f + v_9497;
            const float v_9528 = asfloat(0x3f91eb85u) * v_9527;
            const float v_9529 = saturate(v_9528);
            const float v_9530 = -v_9529;
            const float v_9531 = mad(v_9530, v_9423, 1.0f);
            const float v_9532 = -v_9531;
            const float v_9533 = mad(v_9531, v_9531, v_9532);
            const float v_9534 = mad(v_9530, v_9430, 1.0f);
            const float v_9535 = -v_9534;
            const float v_9536 = mad(v_9534, v_9534, v_9535);
            const float v_9537 = v_9511 * v_9536;
            const float v_9538 = v_9504 * v_9533;
            const float v_9539 = -v_9538;
            const float v_9540 = mad(v_9529, v_9423, v_9539);
            const float v_9541 = -v_9537;
            const float v_9542 = mad(v_9529, v_9430, v_9541);
            const float v_9543 = v_9437 * v_9529;
            const float v_9544 = mad(v_9540, v_9440, v_9543);
            const float v_9545 = mad(v_9530, v_9437, 1.0f);
            const float v_9546 = -v_9545;
            const float v_9547 = mad(v_9545, v_9545, v_9546);
            const float v_9548 = mad(v_9542, v_9438, v_9544);
            const float v_9549 = -v_9504;
            const float v_9550 = mad(v_9549, v_9547, v_9548);
            const float v_9551 = rcp(v_9518);
            const float v_9552 = saturate(v_9550);
            const float v_9553 = v_9551 * v_9552;
            const float v_9554 = saturate(v_9553);
            const bool v_9556 = (v_9525 < v_9554);
            const float v_9557 = v_9556 ? v_9554 : 0.0f;
            v_9559 = v_9557;
        }
        else
        {
            v_9559 = 0.0f;
        }
        const bool v_9561 = (0.0f < v_9559);
        const bool v_9562 = (0.0f > v_9559);
        const bool v_9563 = (v_9561 || v_9562);
        float v_9742 = 0.0f;
        float v_9743 = 0.0f;
        float v_9744 = 0.0f;
        float v_9745 = 0.0f;
        float v_9746 = 0.0f;
        float v_9747 = 0.0f;
        float v_9748 = 0.0f;
        float v_9749 = 0.0f;
        float v_9750 = 0.0f;
        if (v_9563)
        {
            const uint v_9576 = v_9224 + 164u;
            const uint v_9577 = v_9576 + v_shift_50362;
            const bool v_9578 = (v_9577 < v_shift_50362);
            const uint v_9579 = v_9578 ? v_9576 : v_9577;
            const uint v_9580 = min(v_9579, 0x7fffffc0u);
            const float3 v_9581 = v_raw_buf_50378.Load<float3>(v_9580);
            const float v_9582 = v_9581.x;
            const float v_9589 = v_9581.y;
            const float v_9596 = v_9581.z;
            const uint v_9597 = v_9224 + 260u;
            const uint v_9598 = v_9597 + v_shift_50362;
            const bool v_9599 = (v_9598 < v_shift_50362);
            const uint v_9600 = v_9599 ? v_9597 : v_9598;
            const uint v_9601 = min(v_9600, 0x7fffffc0u);
            const float2 v_9602 = v_raw_buf_50378.Load<float2>(v_9601);
            const float v_9603 = v_9602.x;
            const float v_9610 = v_9602.y;
            const uint v_9611 = v_9224 + 228u;
            const uint v_9612 = v_9611 + v_shift_50362;
            const bool v_9613 = (v_9612 < v_shift_50362);
            const uint v_9614 = v_9613 ? v_9611 : v_9612;
            const uint v_9615 = min(v_9614, 0x7fffffc0u);
            const float3 v_9616 = v_raw_buf_50378.Load<float3>(v_9615);
            const float v_9617 = v_9616.x;
            const float v_9624 = v_9616.y;
            const float v_9631 = v_9616.z;
            const float v_9632 = mad(v_9256, 2.0f, -1.0f);
            const float v_9633 = v_9603 * v_9632;
            const float v_9634 = -v_9633;
            const float v_9635 = mad(v_9634, v_9633, 1.0f);
            const float v_9636 = mad(v_9258, 2.0f, -1.0f);
            const float v_9637 = v_9603 * v_9636;
            const float v_9638 = -v_9637;
            const float v_9639 = mad(v_9638, v_9637, v_9635);
            const float v_9640 = v_9633 * v_5589;
            const float v_9641 = mad(v_9637, v_5578, v_9640);
            const float v_9645 = asfloat(0x3f372474u) * v_9404;
            const float v_9646 = mad(asfloat(0x3e59999au), v_9406, v_9645);
            const float v_9647 = mad(asfloat(0x3d93a92au), v_9405, v_9646);
            const float v_9648 = max(asfloat(0x358637bdu), v_9647);
            const float v_9649 = rcp(v_9648);
            const float v_9650 = asfloat(0x3f372474u) * v_9589;
            const float v_9651 = mad(asfloat(0x3e59999au), v_9582, v_9650);
            const float v_9652 = mad(asfloat(0x3d93a92au), v_9596, v_9651);
            const float v_9653 = v_9652 * v_9559;
            const float v_9654 = v_9653 * v_9649;
            const float v_9655 = -v_9652;
            const float v_9656 = mad(v_9559, v_9655, v_9647);
            const float v_9657 = asfloat(0x41200000u) * v_9656;
            const float v_9658 = saturate(v_9657);
            const float v_9659 = 0.5f * v_9559;
            const float v_9660 = v_9659 * v_9658;
            const float v_9661 = saturate(v_9647);
            const float v_9662 = mad(v_9661, 2.0f, 1.0f);
            const float v_9663 = v_9660 * v_9662;
            const float v_9665 = v_9617 - v_9398;
            const float v_9666 = v_9624 - v_9617;
            const float v_9667 = mad(v_9666, v_9257, v_9665);
            const float v_9668 = saturate(v_9654);
            const float v_9669 = -1.0f + v_9668;
            const float v_9670 = saturate(v_9663);
            const float v_9671 = mad(v_9669, v_9670, 1.0f);
            const float v_9672 = v_9633 * v_5585;
            const float v_9673 = mad(v_9637, v_5574, v_9672);
            const float v_9674 = v_9633 * v_5587;
            const float v_9675 = mad(v_9637, v_5576, v_9674);
            const float v_9676 = -v_9671;
            const float v_9677 = mad(v_9676, v_9406, v_9582);
            const float v_9678 = v_9631 * v_9559;
            const float v_9679 = saturate(v_9678);
            const float v_9680 = mad(v_9679, v_9667, v_9398);
            const float v_9681 = -v_9679;
            const float v_9683 = mad(v_9681, v_9401, v_9401);
            const float v_9684 = v_9671 * v_9405;
            const float v_9685 = mad(v_9676, v_9405, v_9596);
            const float v_9686 = mad(v_9685, v_9559, v_9684);
            const float v_9687 = v_9671 * v_9404;
            const float v_9688 = mad(v_9676, v_9404, v_9589);
            const float v_9689 = mad(v_9688, v_9559, v_9687);
            const float v_9690 = v_9671 * v_9406;
            const float v_9691 = mad(v_9677, v_9559, v_9690);
            const bool v_9693 = (0.0f < v_9403);
            const bool v_9694 = (0.0f > v_9403);
            const bool v_9695 = (v_9693 || v_9694);
            const float v_9696 = max(asfloat(0x38d1b717u), v_9639);
            const float v_9697 = sqrt(v_9696);
            const float v_9698 = mad(v_9697, v_5567, v_9641);
            const float v_9699 = v_9610 * v_9559;
            const float v_9700 = saturate(v_9699);
            const float v_9701 = v_9700 + v_9403;
            const float v_9702 = mad(v_9697, v_5563, v_9673);
            const float v_9703 = mad(v_9697, v_5565, v_9675);
            float v_9731 = 0.0f;
            float v_9732 = 0.0f;
            float v_9733 = 0.0f;
            if (v_9695)
            {
                const float v_9709 = rcp(v_9701);
                const float v_9710 = v_9700 * v_9709;
                const float v_9712 = v_9702 - v_9400;
                const float v_9713 = mad(v_9710, v_9712, v_9400);
                const float v_9715 = v_9703 - v_9402;
                const float v_9716 = mad(v_9710, v_9715, v_9402);
                const float v_9718 = v_9698 - v_9399;
                const float v_9719 = mad(v_9710, v_9718, v_9399);
                const float v_9720 = v_9713 * v_9713;
                const float v_9721 = mad(v_9716, v_9716, v_9720);
                const float v_9722 = mad(v_9719, v_9719, v_9721);
                const float v_9723 = rsqrt(v_9722);
                const float v_9724 = v_9716 * v_9723;
                const float v_9726 = v_9713 * v_9723;
                const float v_9728 = v_9719 * v_9723;
                v_9731 = v_9724;
                v_9732 = v_9728;
                v_9733 = v_9726;
            }
            else
            {
                v_9731 = v_9703;
                v_9732 = v_9698;
                v_9733 = v_9702;
            }
            const float v_9734 = saturate(v_9701);
            v_9742 = v_9680;
            v_9743 = v_9732;
            v_9744 = v_9733;
            v_9745 = v_9683;
            v_9746 = v_9731;
            v_9747 = v_9734;
            v_9748 = v_9689;
            v_9749 = v_9686;
            v_9750 = v_9691;
        }
        else
        {
            v_9742 = v_9398;
            v_9743 = v_9399;
            v_9744 = v_9400;
            v_9745 = v_9401;
            v_9746 = v_9402;
            v_9747 = v_9403;
            v_9748 = v_9404;
            v_9749 = v_9405;
            v_9750 = v_9406;
        }
        v_9753 = v_9742;
        v_9754 = v_9743;
        v_9755 = v_9744;
        v_9756 = v_9745;
        v_9757 = v_9746;
        v_9758 = v_9747;
        v_9759 = v_9748;
        v_9760 = v_9749;
        v_9761 = v_9750;
    }
    const uint v_tw_1760_50347 = table_word(u_t0, 1760u);
    ByteAddressBuffer v_raw_buf_50379 = ResourceDescriptorHeap[min(v_tw_1760_50347, NULL_SLOT)];
    const uint v_shift_50363 = raw_shift(v_tw_1760_50347);
    const float v_9763 = v_9755 - v_6244;
    const float v_9765 = mad(v_9758, v_9763, v_6244);
    const float v_9767 = v_9757 - v_6247;
    const float v_9768 = mad(v_9758, v_9767, v_6247);
    const float v_9770 = v_9754 - v_6287;
    const float v_9771 = mad(v_9758, v_9770, v_6287);
    const uint v_9782 = v_9224 + v_shift_50362;
    const bool v_9783 = (v_9782 < v_shift_50362);
    const uint v_9784 = v_9783 ? v_9224 : v_9782;
    const uint v_9785 = min(v_9784, 0x7fffffc0u);
    const float4 v_9786 = v_raw_buf_50378.Load<float4>(v_9785);
    const float v_9787 = v_9786.x;
    const float v_9794 = v_9786.y;
    const float v_9801 = v_9786.z;
    const float v_9808 = v_9786.w;
    const float v_9809 = v_9765 * v_9765;
    const float v_9810 = mad(v_9768, v_9768, v_9809);
    const float v_9811 = mad(v_9771, v_9771, v_9810);
    const float v_9812 = rsqrt(v_9811);
    const float v_9813 = v_9768 * v_9812;
    const float v_9814 = v_9765 * v_9812;
    const uint v_9815 = asuint(v_9787);
    const uint v_9816 = (v_9815 & 1u);
    const bool v_9817 = (v_9816 == 0u);
    const float v_9818 = v_9771 * v_9812;
    float v_10069 = 0.0f;
    float v_10070 = 0.0f;
    float v_10071 = 0.0f;
    if (v_9817)
    {
        v_10069 = v_9759;
        v_10070 = v_9760;
        v_10071 = v_9761;
    }
    else
    {
        const uint v_9841 = 1492u + v_shift_50363;
        const uint2 v_9848 = v_raw_buf_50379.Load2(v_9841);
        const uint v_9849 = v_9848.x;
        const uint v_9855 = v_9848.y;
        const float v_9856 = input.tc12.z;
        const float v_9857 = v_9856 - v_9794;
        const float v_9858 = abs(v_9857);
        const uint v_9860 = (v_9855 >> 16u);
        const uint v_9861 = (v_9860 & 32767u);
        const float v_9862 = (float)asint(v_9861);
        const float v_9863 = asfloat(0x364cce67u) * v_9862;
        const uint v_9864 = (v_9855 & 65535u);
        const float v_9865 = (float)asint(v_9864);
        const float v_9866 = asfloat(0x35cccd9au) * v_9865;
        const float v_9867 = max(v_9863, v_9866);
        const float v_9868 = v_9858 - v_9867;
        const bool v_9869 = (0.0f > v_9868);
        const float v_9870 = v_9869 ? 1.0f : 0.0f;
        const uint v_9872 = (v_9815 & 0xfffffffeu);
        const float v_9873 = asfloat(v_9872);
        const float v_9874 = v_9856 - v_9873;
        const float v_9875 = abs(v_9874);
        const float v_9876 = v_9875 - v_9867;
        const bool v_9877 = (0.0f > v_9876);
        const float v_9878 = v_9877 ? 1.0f : 0.0f;
        const float v_9880 = v_9870 + v_9878;
        const bool v_9881 = (0.0f < v_9880);
        float v_10064 = 0.0f;
        float v_10065 = 0.0f;
        float v_10066 = 0.0f;
        if (v_9881)
        {
            const uint v_tw_3520_50348 = table_word(u_t0, 3520u);
            Texture2D<float4> v_tbl_tex_50437 = ResourceDescriptorHeap[min(v_tw_3520_50348, NULL_SLOT)];
            uint4 v_9894 = uint4(0u, 0u, 0u, 0u); v_tbl_tex_50437.GetDimensions(0u, v_9894.x, v_9894.y, v_9894.w);
            const uint v_9895 = v_9894.y;
            const uint v_9896 = v_9894.w;
            const uint v_9897 = v_9894.x;
            const uint v_9898 = v_9897 - 1u;
            const uint v_9899 = (v_9898 >> 2u);
            const uint v_9900 = (v_9899 & 16383u);
            const uint v_9901 = v_9895 - 1u;
            const uint v_9902 = (v_9901 << 14u);
            const uint v_9903 = (v_9900 | v_9902);
            const uint v_9904 = (v_9898 << 30u);
            const uint v_9905 = (v_9904 >> 30u);
            const uint v_9906 = (v_9903 << 2u);
            const uint v_9907 = (v_9905 | v_9906);
            const uint v_9908 = (v_9903 >> 14u);
            const uint v_9909 = (v_9908 & 65535u);
            const uint v_9910 = v_9909 + 1u;
            const uint v_9911 = v_9896 - 1u;
            const uint v_9912 = (v_9911 << 16u);
            const uint v_9913 = (0x90000facu | v_9912);
            const uint v_9914 = (v_9913 >> 12u);
            const uint v_9915 = (v_9914 & 15u);
            const uint v_9916 = (v_9910 >> v_9915);
            const float v_9917 = input.tc12.y;
            const float v_9918 = asfloat(0x42c80000u) * v_9917;
            const float v_9919 = (float)asint(v_9916);
            const float v_9920 = rcp(v_9919);
            const float v_9921 = v_9918 * v_9920;
            const float v_9922 = input.tc12.x;
            const float v_9923 = asfloat(0x42c80000u) * v_9922;
            const uint v_9924 = (v_9907 & 65535u);
            const uint v_9925 = v_9924 + 1u;
            const uint v_9926 = (v_9925 >> v_9915);
            const float v_9927 = (float)asint(v_9926);
            const float v_9928 = rcp(v_9927);
            const float v_9929 = v_9923 * v_9928;
            const float4 v_9932 = v_tbl_tex_50437.SampleLevel(v_s1_50382, float2(v_9929, v_9921), 0.0f);
            const float v_9933 = v_9932.x;
            const float v_9934 = asfloat(0xbc23d70au) + v_9856;
            const float v_9935 = mad(asfloat(0x3ca3d70au), v_9933, v_9934);
            const float v_9936 = v_9801 - v_9808;
            const bool v_9937 = (0.0f >= v_9936);
            const uint v_9939 = (v_9849 & 65535u);
            const float v_9940 = (float)asint(v_9939);
            const float v_9941 = asfloat(0x37800080u) * v_9940;
            const uint v_9942 = (v_9849 >> 16u);
            const uint v_9943 = (v_9942 & 32767u);
            const float v_9944 = (float)asint(v_9943);
            const float v_9945 = asfloat(0x38000100u) * v_9944;
            float v_9973 = 0.0f;
            if (v_9937)
            {
                v_9973 = 0.0f;
            }
            else
            {
                const float v_9947 = v_9863 - v_9866;
                const float v_9948 = v_9935 - v_9873;
                const bool v_9949 = (0.0f < v_9948);
                const float v_9950 = v_9949 ? 0.0f : 1.0f;
                const float v_9952 = mad(v_9950, v_9947, v_9866);
                const float v_9953 = v_9936 - v_9945;
                const float v_9954 = rcp(v_9941);
                const float v_9955 = v_9953 * v_9954;
                const float v_9956 = rcp(v_9952);
                const float v_9957 = abs(v_9948);
                const float v_9958 = v_9957 * v_9956;
                const float v_9959 = min(v_9955, 0.0f);
                const float v_9960 = max(v_9955, 0.0f);
                const float v_9961 = min(v_9960, 1.0f);
                const float v_9962 = max(v_9959, v_9961);
                const float v_9963 = min(v_9958, 0.0f);
                const float v_9964 = max(v_9958, 0.0f);
                const float v_9965 = min(v_9964, 1.0f);
                const float v_9966 = max(v_9963, v_9965);
                const float v_9967 = 1.0f - v_9966;
                const float v_9968 = v_9967 * v_9967;
                const float v_9969 = v_9968 * v_9962;
                const float v_9970 = v_9969 * v_9967;
                v_9973 = v_9970;
            }
            const bool v_9974 = (v_9794 >= 1.0f);
            float v_10002 = 0.0f;
            if (v_9974)
            {
                v_10002 = 0.0f;
            }
            else
            {
                const float v_9976 = v_9935 - v_9794;
                const float v_9977 = v_9808 - v_9945;
                const float v_9978 = rcp(v_9941);
                const float v_9979 = v_9977 * v_9978;
                const float v_9980 = v_9863 - v_9866;
                const bool v_9981 = (0.0f < v_9976);
                const float v_9982 = v_9981 ? 0.0f : 1.0f;
                const float v_9984 = mad(v_9982, v_9980, v_9866);
                const float v_9985 = min(v_9979, 0.0f);
                const float v_9986 = max(v_9979, 0.0f);
                const float v_9987 = min(v_9986, 1.0f);
                const float v_9988 = max(v_9985, v_9987);
                const float v_9989 = rcp(v_9984);
                const float v_9990 = abs(v_9976);
                const float v_9991 = v_9990 * v_9989;
                const float v_9992 = min(v_9991, 0.0f);
                const float v_9993 = max(v_9991, 0.0f);
                const float v_9994 = min(v_9993, 1.0f);
                const float v_9995 = max(v_9992, v_9994);
                const float v_9996 = 1.0f - v_9995;
                const float v_9997 = v_9996 * v_9996;
                const float v_9998 = v_9997 * v_9988;
                const float v_9999 = v_9998 * v_9996;
                v_10002 = v_9999;
            }
            const float v_10003 = max(v_9973, v_10002);
            const uint v_10014 = v_9224 + 104u;
            const uint v_10015 = v_10014 + v_shift_50362;
            const bool v_10016 = (v_10015 < v_shift_50362);
            const uint v_10017 = v_10016 ? v_10014 : v_10015;
            const uint v_10018 = min(v_10017, 0x7fffffc0u);
            const float v_10019 = v_raw_buf_50378.Load<float>(v_10018);
            const float v_10020 = v_10019;
            const uint v_10031 = 884u + v_shift_50363;
            const float3 v_10035 = v_raw_buf_50379.Load<float3>(v_10031);
            const float v_10036 = v_10035.x;
            const float v_10042 = v_10035.y;
            const float v_10048 = v_10035.z;
            const float v_10049 = asfloat(0x3dcccccdu) * v_10003;
            const float v_10050 = v_10020 * v_10049;
            const float v_10052 = v_10036 - v_9761;
            const float v_10053 = mad(v_10052, v_10050, v_9761);
            const float v_10055 = v_10042 - v_9759;
            const float v_10056 = mad(v_10055, v_10050, v_9759);
            const float v_10058 = v_10048 - v_9760;
            const float v_10059 = mad(v_10058, v_10050, v_9760);
            v_10064 = v_10056;
            v_10065 = v_10059;
            v_10066 = v_10053;
        }
        else
        {
            v_10064 = v_9759;
            v_10065 = v_9760;
            v_10066 = v_9761;
        }
        v_10069 = v_10064;
        v_10070 = v_10065;
        v_10071 = v_10066;
    }
    const bool v_10073 = (v_5729 < v_9756);
    uint v_10155 = 0u;
    float v_10156 = 0.0f;
    float v_10157 = 0.0f;
    float v_10158 = 0.0f;
    float v_10159 = 0.0f;
    float v_10160 = 0.0f;
    float v_10161 = 0.0f;
    float v_10162 = 0.0f;
    if (v_10073)
    {
        const uint v_10077 = (4u | v_2062);
        const uint v_10078 = v_103 + v_10077;
        const uint v_10079 = (8u | v_2062);
        const uint v_10080 = v_103 + v_10079;
        const uint v_10091 = 3648u + v_10078;
        const uint v_10092 = v_10091 + v_shift_50356;
        const bool v_10093 = (v_10092 < v_shift_50356);
        const uint v_10094 = v_10093 ? v_10091 : v_10092;
        const uint v_10095 = min(v_10094, 0x7fffffc0u);
        const uint v_10096 = v_raw_buf_50372.Load(v_10095);
        const uint v_10097 = v_10096;
        const uint v_10098 = 3648u + v_10080;
        const uint v_10099 = v_10098 + v_shift_50356;
        const bool v_10100 = (v_10099 < v_shift_50356);
        const uint v_10101 = v_10100 ? v_10098 : v_10099;
        const uint v_10102 = min(v_10101, 0x7fffffc0u);
        const uint v_10103 = v_raw_buf_50372.Load(v_10102);
        const uint v_10104 = v_10103;
        const uint v_10106 = (v_10097 & 255u);
        const float v_10107 = (float)v_10106;
        const float v_10109 = sqrt(v_10071);
        const float v_10110 = -v_10109;
        const float v_10111 = mad(asfloat(0x3b808081u), v_10107, v_10110);
        const uint v_10112 = (v_10097 >> 8u);
        const uint v_10113 = (v_10112 & 255u);
        const float v_10114 = (float)v_10113;
        const float v_10116 = sqrt(v_10069);
        const float v_10117 = -v_10116;
        const float v_10118 = mad(asfloat(0x3b808081u), v_10114, v_10117);
        const uint v_10119 = (v_10097 >> 16u);
        const uint v_10120 = (v_10119 & 255u);
        const float v_10121 = (float)v_10120;
        const float v_10123 = sqrt(v_10070);
        const float v_10124 = -v_10123;
        const float v_10125 = mad(asfloat(0x3b808081u), v_10121, v_10124);
        const uint v_10127 = (v_10104 >> 8u);
        const uint v_10128 = (v_10127 & 255u);
        const float v_10129 = (float)v_10128;
        const float v_10130 = asfloat(0x3b808081u) * v_10129;
        const float v_10131 = mad(v_10111, v_10130, v_10109);
        const float v_10132 = mad(v_10118, v_10130, v_10116);
        const float v_10133 = mad(v_10125, v_10130, v_10123);
        const float v_10134 = v_10131 * v_9756;
        const uint v_10135 = (v_10104 >> 16u);
        const uint v_10136 = (v_10135 & 255u);
        const float v_10137 = (float)v_10136;
        const float v_10138 = asfloat(0x3b808081u) * v_10137;
        const float v_10139 = v_10138 * v_10071;
        const uint v_10140 = (v_10104 & 255u);
        const float v_10141 = (float)v_10140;
        const float v_10142 = asfloat(0x3b808081u) * v_10141;
        const float v_10145 = v_10138 * v_10069;
        const float v_10148 = v_10138 * v_10070;
        const float v_10150 = v_10132 * v_9756;
        const float v_10152 = v_10133 * v_9756;
        v_10155 = 8u;
        v_10156 = v_10142;
        v_10157 = v_10152;
        v_10158 = v_10150;
        v_10159 = v_10134;
        v_10160 = v_10145;
        v_10161 = v_10148;
        v_10162 = v_10139;
    }
    else
    {
        v_10155 = 0u;
        v_10156 = v_2386;
        v_10157 = 0.0f;
        v_10158 = 0.0f;
        v_10159 = 0.0f;
        v_10160 = v_10069;
        v_10161 = v_10070;
        v_10162 = v_10071;
    }
    const uint v_10173 = v_9224 + 32u;
    const uint v_10174 = v_10173 + v_shift_50362;
    const bool v_10175 = (v_10174 < v_shift_50362);
    const uint v_10176 = v_10175 ? v_10173 : v_10174;
    const uint v_10177 = min(v_10176, 0x7fffffc0u);
    const float v_10178 = v_raw_buf_50378.Load<float>(v_10177);
    const float v_10179 = v_10178;
    const uint v_10201 = 312u + v_shift_50363;
    const float4 v_10208 = v_raw_buf_50379.Load<float4>(v_10201);
    const float v_10209 = v_10208.x;
    const float v_10215 = v_10208.y;
    const float v_10221 = v_10208.z;
    const float v_10227 = v_10208.w;
    const float v_10228 = v_10215 - v_10209;
    const float v_10229 = rcp(v_10228);
    const uint v_10230 = asuint(v_10229);
    const uint v_10231 = (v_10230 >> 23u);
    const uint v_10232 = (v_10231 & 255u);
    const bool v_10233 = (v_10232 == 0u);
    const uint v_10234 = (v_10230 & 0x007fffffu);
    const bool v_10235 = (v_10234 == 0u);
    const uint v_10236 = v_10235 ? 6u : 7u;
    const uint v_10237 = v_10233 ? v_10236 : 8u;
    const bool v_10238 = (v_10232 == 255u);
    const uint v_10239 = v_10238 ? 9u : v_10237;
    const uint v_10240 = 11u - v_10239;
    const uint v_10241 = (v_10230 >> 31u);
    const bool v_10242 = (v_10241 != 0u);
    const uint v_10243 = v_10242 ? v_10240 : v_10239;
    const bool v_10244 = !v_10235;
    const bool v_10245 = (v_10244 && v_10238);
    const uint v_10246 = (v_10230 & 0x00400000u);
    const bool v_10247 = (v_10246 != 0u);
    const uint v_10248 = v_10247 ? 1u : 0u;
    const uint v_10249 = v_10245 ? v_10248 : v_10243;
    const uint v_10250 = (0x7fffffffu & v_10230);
    const uint v_10251 = (516u >> v_10249);
    const uint v_10252 = (v_10251 & 1u);
    const bool v_10253 = (v_10252 != 0u);
    const uint v_10254 = v_10253 ? v_10250 : v_10230;
    const float v_10255 = asfloat(v_10254);
    const float v_10256 = input.pos.w;
    const float v_10257 = v_10256 - v_10209;
    const float v_10258 = v_10255 * v_10257;
    const float v_10260 = v_10179 * v_10162;
    const bool v_10261 = (v_10221 > 0.0f);
    const float v_10262 = abs(v_10221);
    const float v_10263 = sqrt(v_10262);
    const float v_10264 = 1.0f - v_10263;
    const float v_10266 = v_10179 * v_10160;
    const float v_10268 = v_10179 * v_10161;
    float v_10273 = 0.0f;
    if (v_10261)
    {
        const float v_10271 = rcp(v_10264);
        v_10273 = v_10271;
    }
    else
    {
        v_10273 = v_10264;
    }
    const float v_10274 = saturate(v_10258);
    const float v_10275 = v_10227 - v_10274;
    const float v_10276 = v_10275 * v_10273;
    const float v_10277 = v_10276 + v_10274;
    const bool v_10278 = (v_10227 > v_10274);
    const float v_10279 = v_10278 ? v_10277 : v_10276;
    const float v_10280 = rcp(v_10279);
    const float v_10281 = v_10278 ? v_10280 : v_10276;
    const float v_10282 = v_10227 * v_10274;
    const float v_10283 = v_10278 ? v_10282 : v_10274;
    const float v_10284 = v_10283 * v_10281;
    const float v_10285 = v_10278 ? v_10284 : v_10276;
    const float v_10286 = asfloat(0x3f800008u) - v_10283;
    const float v_10287 = v_10278 ? v_10275 : v_10286;
    const float v_10288 = v_10287 - v_10285;
    const float v_10289 = 1.0f - v_10227;
    const float v_10290 = v_10278 ? v_10275 : v_10289;
    const float v_10291 = -1.0f + v_10283;
    const float v_10292 = v_10278 ? v_10282 : v_10291;
    const float v_10293 = v_10290 * v_10292;
    const float v_10294 = v_10278 ? v_10282 : v_10293;
    const float v_10295 = v_10278 ? v_10284 : v_10288;
    const float v_10296 = rcp(v_10295);
    const float v_10297 = v_10278 ? v_10284 : v_10296;
    const float v_10298 = mad(v_10294, v_10297, 1.0f);
    const float v_10299 = v_10278 ? v_10284 : v_10298;
    const uint v_10316 = 304u + v_shift_50363;
    const float2 v_10320 = v_raw_buf_50379.Load<float2>(v_10316);
    const float v_10315 = v_10320.y;
    const float v_10321 = v_10320.x;
    const float v_10322 = input.tc4.y;
    const float v_10323 = v_10322 * v_10322;
    const float v_10324 = input.tc4.x;
    const float v_10325 = mad(v_10324, v_10324, v_10323);
    const float v_10326 = input.tc4.z;
    const float v_10327 = mad(v_10326, v_10326, v_10325);
    const float v_10328 = rsqrt(v_10327);
    const float v_10329 = v_10322 * v_10328;
    const float v_10330 = v_5563 * v_10329;
    const float v_10331 = v_10324 * v_10328;
    const float v_10332 = -v_10331;
    const float v_10333 = -v_10330;
    const float v_10334 = mad(v_5565, v_10332, v_10333);
    const float v_10335 = -v_5567;
    const float v_10336 = v_10326 * v_10328;
    const float v_10337 = mad(v_10335, v_10336, v_10334);
    const float v_10338 = v_10315 - v_10321;
    const float v_10339 = saturate(v_10299);
    const float v_10340 = mad(v_10338, v_10339, v_10321);
    const float v_10342 = asfloat(0xbefcfcfdu) + v_9200;
    const float v_10343 = v_10340 * v_10342;
    const float v_10344 = input.tc1.w;
    const bool v_10345 = (1.0f > v_10344);
    float v_10574 = 0.0f;
    if (v_10345)
    {
        const uint v_10358 = v_9224 + 408u;
        const uint v_10359 = v_10358 + v_shift_50362;
        const bool v_10360 = (v_10359 < v_shift_50362);
        const uint v_10361 = v_10360 ? v_10358 : v_10359;
        const uint v_10362 = min(v_10361, 0x7fffffc0u);
        const uint v_10363 = v_raw_buf_50378.Load(v_10362);
        const uint v_10364 = v_10363;
        const uint v_10366 = (v_10364 >> 16u);
        const uint v_10367 = (v_10366 & 65535u);
        const float v_10368 = f16tof32(v_10367);
        const bool v_10369 = (asfloat(0x3a83126fu) >= v_10368);
        if (v_10369)
        {
            v_10574 = v_10344;
        }
        else
        {
            const uint v_10381 = 532u + v_shift_50357;
            const uint v_10385 = v_raw_buf_50373.Load(v_10381);
            const uint v_10386 = v_10385;
            const uint v_10388 = (v_10386 & 4u);
            const bool v_10389 = (v_10388 == 0u);
            float v_10569 = 0.0f;
            if (v_10389)
            {
                v_10569 = 0.0f;
            }
            else
            {
                const uint v_10401 = 492u + v_shift_50357;
                const uint v_10405 = v_raw_buf_50373.Load(v_10401);
                const uint v_10406 = v_10405;
                const uint v_10408 = (v_10406 >> 16u);
                const float v_10409 = f16tof32(v_10408);
                const float v_10410 = -v_10409;
                const float v_10411 = mad(v_10410, v_10409, v_10327);
                const float v_10412 = mad(v_10409, 1.0f, 1.0f);
                const float v_10413 = mad(v_10409, v_10409, 0.0f);
                const float v_10414 = -v_10413;
                const float v_10415 = mad(v_10412, v_10412, v_10414);
                const float v_10416 = rcp(v_10415);
                const uint v_10417 = asuint(v_10416);
                const uint v_10418 = (v_10417 >> 23u);
                const uint v_10419 = (v_10418 & 255u);
                const bool v_10420 = (v_10419 == 0u);
                const uint v_10421 = (v_10417 & 0x007fffffu);
                const bool v_10422 = (v_10421 == 0u);
                const uint v_10423 = v_10422 ? 6u : 7u;
                const uint v_10424 = v_10420 ? v_10423 : 8u;
                const bool v_10425 = (v_10419 == 255u);
                const uint v_10426 = v_10425 ? 9u : v_10424;
                const uint v_10427 = 11u - v_10426;
                const uint v_10428 = (v_10417 >> 31u);
                const bool v_10429 = (v_10428 != 0u);
                const uint v_10430 = v_10429 ? v_10427 : v_10426;
                const bool v_10431 = !v_10422;
                const bool v_10432 = (v_10431 && v_10425);
                const uint v_10433 = (v_10417 & 0x00400000u);
                const bool v_10434 = (v_10433 != 0u);
                const uint v_10435 = v_10434 ? 1u : 0u;
                const uint v_10436 = v_10432 ? v_10435 : v_10430;
                const uint v_10437 = (0x7fffffffu & v_10417);
                const uint v_10438 = (516u >> v_10436);
                const uint v_10439 = (v_10438 & 1u);
                const bool v_10440 = (v_10439 != 0u);
                const uint v_10441 = v_10440 ? v_10437 : v_10417;
                const float v_10442 = asfloat(v_10441);
                const float v_10443 = -v_10442;
                const float v_10444 = mad(v_10443, v_10411, 1.0f);
                const float v_10445 = saturate(v_10444);
                const bool v_10446 = (asfloat(0x3a83126fu) < v_10445);
                float v_10566 = 0.0f;
                if (v_10446)
                {
                    const uint v_10459 = 480u + v_shift_50357;
                    const uint2 v_10463 = v_raw_buf_50373.Load2(v_10459);
                    const uint v_10464 = v_10463.x;
                    const uint v_10470 = v_10463.y;
                    const uint v_10481 = 1812u + v_shift_50363;
                    const uint v_10485 = v_raw_buf_50379.Load(v_10481);
                    const uint v_10486 = v_10485;
                    const float v_10488 = f16tof32(v_10464);
                    const uint v_10490 = (v_10470 >> 16u);
                    const float v_10491 = f16tof32(v_10490);
                    const float v_10492 = mad(v_10488, v_236, v_10491);
                    const bool v_10494 = (v_10486 == v_69);
                    const float v_10495 = mad(v_10488, v_235, v_10491);
                    float v_10531 = 0.0f;
                    if (v_10494)
                    {
                        const uint v_tw_4512_50350 = table_word(u_t0, 4512u);
                        Texture2D<float4> v_tbl_tex_50439 = ResourceDescriptorHeap[min(v_tw_4512_50350, NULL_SLOT)];
                        const float4 v_10528 = v_tbl_tex_50439.SampleLevel(v_s1_50382, float2(v_10492, v_10495), 0.0f);
                        const float v_10529 = v_10528.x;
                        v_10531 = v_10529;
                    }
                    else
                    {
                        const uint v_tw_3392_50349 = table_word(u_t0, 3392u);
                        Texture2D<float4> v_tbl_tex_50438 = ResourceDescriptorHeap[min(v_tw_3392_50349, NULL_SLOT)];
                        const float4 v_10509 = v_tbl_tex_50438.SampleLevel(v_s1_50382, float2(v_10492, v_10495), 0.0f);
                        const float v_10510 = v_10509.w;
                        const float v_10511 = v_10509.x;
                        const float v_10512 = v_10511 - v_10510;
                        const float v_10513 = f16tof32(v_10364);
                        const float v_10514 = mad(v_10513, v_10512, v_10510);
                        v_10531 = v_10514;
                    }
                    const float v_10532 = f16tof32(v_10366);
                    const float v_10533 = mad(v_10445, v_10532, 0.0f);
                    const float v_10534 = v_10533 * v_10531;
                    const uint v_10545 = 504u + v_shift_50357;
                    const uint v_10549 = v_raw_buf_50373.Load(v_10545);
                    const uint v_10550 = v_10549;
                    const uint v_10552 = (v_10550 >> 16u);
                    const float v_10553 = f16tof32(v_10552);
                    const float v_10554 = -v_10553;
                    const float v_10555 = mad(asfloat(0x3f010101u), 1.0f, v_10554);
                    const float v_10556 = mad(v_10555, v_10368, asfloat(0xbd4ccccdu));
                    const float v_10557 = asfloat(0x41a00000u) * v_10556;
                    const float v_10558 = saturate(v_10557);
                    const float v_10559 = v_10534 * v_10558;
                    const float v_10560 = 0.5f + v_5567;
                    const float v_10561 = asfloat(0x41200001u) * v_10560;
                    const float v_10562 = saturate(v_10561);
                    const float v_10563 = v_10559 * v_10562;
                    v_10566 = v_10563;
                }
                else
                {
                    v_10566 = 0.0f;
                }
                v_10569 = v_10566;
            }
            const float v_10571 = max(v_10569, v_10344);
            v_10574 = v_10571;
        }
    }
    else
    {
        v_10574 = v_10344;
    }
    const uint v_10585 = 1488u + v_shift_50363;
    const float v_10589 = v_raw_buf_50379.Load<float>(v_10585);
    const float v_10590 = v_10589;
    const float v_10591 = min(1.0f, v_10574);
    const float v_10592 = asfloat(0x40200000u) * v_10591;
    const float v_10593 = saturate(v_10592);
    const float v_10594 = mad(v_10593, asfloat(0xbe6b851fu), asfloat(0x3eb851ecu));
    const float v_10595 = mad(v_10594, v_10593, asfloat(0x3f11eb85u));
    const float v_10596 = v_10595 * v_10593;
    const float v_10597 = v_10590 * v_10596;
    const bool v_10598 = (0.0f < v_10597);
    float v_10893 = 0.0f;
    float v_10894 = 0.0f;
    float v_10895 = 0.0f;
    if (v_10598)
    {
        const uint v_trim_off_50468 = v_cbv_base_50366 + 8u;
        const uint v_trim_cl_50469 = min(v_trim_off_50468, 0x7fffffc0u);
        const uint v_10611 = v_cbv_buf_50365.Load(v_trim_cl_50469);
        const uint v_10612 = v_10611;
        const uint v_10619 = (v_10612 & 0x04000000u);
        const bool v_10620 = (v_10619 == 0u);
        const float v_10622 = v_c8_ev_50274 + 1.0f;
        const float v_10623 = saturate(v_10622);
        if (v_10620)
        {
            const float v_10786 = -v_10343;
            const float v_10787 = max(v_10786, 0.0f);
            const float v_10788 = v_10321 * -0.5f;
            const float v_10789 = rcp(v_10788);
            const float v_10790 = mad(v_10787, v_10789, 1.0f);
            const uint v_10801 = 440u + v_shift_50357;
            const uint2 v_10805 = v_raw_buf_50373.Load2(v_10801);
            const uint v_10806 = v_10805.x;
            const uint v_10812 = v_10805.y;
            const uint v_10813 = 376u + v_shift_50357;
            const uint v_10817 = v_raw_buf_50373.Load(v_10813);
            const uint v_10818 = v_10817;
            const uint v_10819 = 416u + v_shift_50357;
            const float2 v_10823 = v_raw_buf_50373.Load<float2>(v_10819);
            const float v_10824 = v_10823.x;
            const float v_10830 = v_10823.y;
            const float v_10831 = asfloat(0x3fa00000u) * v_10790;
            const float v_10832 = saturate(v_10831);
            const float v_10834 = f16tof32(v_10818);
            const float v_10835 = -v_10834;
            const float v_10836 = mad(1.0f, 1.0f, v_10835);
            const float v_10837 = mad(v_10836, v_10832, v_10834);
            const float v_10838 = v_10837 * v_10597;
            const uint v_10840 = (v_10806 >> 16u);
            const float v_10841 = f16tof32(v_10840);
            const float v_10842 = -v_10841;
            const float v_10843 = mad(v_10830, 1.0f, v_10842);
            const float v_10844 = asfloat(0x3f372474u) * v_10266;
            const float v_10845 = mad(asfloat(0x3e59999au), v_10260, v_10844);
            const float v_10846 = mad(asfloat(0x3d93a92au), v_10268, v_10845);
            const float v_10847 = v_10824 - v_10830;
            const float v_10848 = mad(v_10846, v_10847, v_10843);
            const uint v_10850 = (v_10812 >> 16u);
            const float v_10851 = f16tof32(v_10850);
            const float v_10852 = f16tof32(v_10812);
            const float v_10853 = -v_10852;
            const float v_10854 = mad(v_10851, 1.0f, v_10853);
            const float v_10855 = rcp(v_10854);
            const uint v_10856 = asuint(v_10855);
            const uint v_10857 = (v_10856 >> 23u);
            const uint v_10858 = (v_10857 & 255u);
            const bool v_10859 = (v_10858 == 0u);
            const uint v_10860 = (v_10856 & 0x007fffffu);
            const bool v_10861 = (v_10860 == 0u);
            const uint v_10862 = v_10861 ? 6u : 7u;
            const uint v_10863 = v_10859 ? v_10862 : 8u;
            const bool v_10864 = (v_10858 == 255u);
            const uint v_10865 = v_10864 ? 9u : v_10863;
            const uint v_10866 = 11u - v_10865;
            const uint v_10867 = (v_10856 >> 31u);
            const bool v_10868 = (v_10867 != 0u);
            const uint v_10869 = v_10868 ? v_10866 : v_10865;
            const bool v_10870 = !v_10861;
            const bool v_10871 = (v_10870 && v_10864);
            const uint v_10872 = (v_10856 & 0x00400000u);
            const bool v_10873 = (v_10872 != 0u);
            const uint v_10874 = v_10873 ? 1u : 0u;
            const uint v_10875 = v_10871 ? v_10874 : v_10869;
            const float v_10876 = saturate(v_10838);
            const float v_10877 = mad(v_10876, 1.0f, v_10853);
            const float v_10878 = mad(v_10841, 1.0f, -1.0f);
            const float v_10879 = mad(v_10848, v_10623, v_10878);
            const uint v_10880 = (0x7fffffffu & v_10856);
            const uint v_10881 = (516u >> v_10875);
            const uint v_10882 = (v_10881 & 1u);
            const bool v_10883 = (v_10882 != 0u);
            const uint v_10884 = v_10883 ? v_10880 : v_10856;
            const float v_10885 = asfloat(v_10884);
            const float v_10886 = v_10885 * v_10877;
            const float v_10887 = saturate(v_10886);
            const float v_10888 = mad(v_10887, v_10879, 1.0f);
            const float v_10889 = v_10888 * v_10260;
            const float v_10890 = v_10888 * v_10266;
            const float v_10891 = v_10888 * v_10268;
            v_10893 = v_10890;
            v_10894 = v_10889;
            v_10895 = v_10891;
        }
        else
        {
            const uint v_10635 = v_9224 + 128u;
            const uint v_10636 = v_10635 + v_shift_50362;
            const bool v_10637 = (v_10636 < v_shift_50362);
            const uint v_10638 = v_10637 ? v_10635 : v_10636;
            const uint v_10639 = min(v_10638, 0x7fffffc0u);
            const uint v_10640 = v_raw_buf_50378.Load(v_10639);
            const uint v_10641 = v_10640;
            const float v_10642 = asfloat(0xbdcccccdu) + v_10591;
            const float v_10643 = asfloat(0x3faaaaa8u) * v_10642;
            const float v_10644 = saturate(v_10643);
            const float v_10645 = mad(v_10644, 0.25f, asfloat(0xbf828f5cu));
            const float v_10646 = mad(v_10645, v_10644, asfloat(0x3fc00000u));
            const float v_10647 = v_10646 * v_10644;
            const uint v_10658 = 452u + v_shift_50357;
            const float4 v_10662 = v_raw_buf_50373.Load<float4>(v_10658);
            const float v_10663 = v_10662.x;
            const float v_10669 = v_10662.y;
            const float v_10675 = v_10662.z;
            const float v_10681 = v_10662.w;
            const uint v_10683 = (v_10641 & 255u);
            const float v_10684 = (float)v_10683;
            const float v_10685 = asfloat(0x3b808081u) * v_10684;
            const bool v_10686 = (asfloat(0x3d25aee6u) < v_10685);
            float v_10695 = 0.0f;
            if (v_10686)
            {
                const float v_10690 = mad(v_10684, asfloat(0x3b739b0bu), asfloat(0x3d55891au));
                const float v_10691 = log2(v_10690);
                const float v_10692 = asfloat(0x4019999au) * v_10691;
                const float v_10693 = exp2(v_10692);
                v_10695 = v_10693;
            }
            else
            {
                const float v_10688 = asfloat(0x399f22b4u) * v_10684;
                v_10695 = v_10688;
            }
            const uint v_10696 = (v_10641 >> 8u);
            const uint v_10697 = (v_10696 & 255u);
            const float v_10698 = (float)v_10697;
            const float v_10699 = asfloat(0x3b808081u) * v_10698;
            const bool v_10700 = (asfloat(0x3d25aee6u) < v_10699);
            float v_10709 = 0.0f;
            if (v_10700)
            {
                const float v_10704 = mad(v_10698, asfloat(0x3b739b0bu), asfloat(0x3d55891au));
                const float v_10705 = log2(v_10704);
                const float v_10706 = asfloat(0x4019999au) * v_10705;
                const float v_10707 = exp2(v_10706);
                v_10709 = v_10707;
            }
            else
            {
                const float v_10702 = asfloat(0x399f22b4u) * v_10698;
                v_10709 = v_10702;
            }
            const uint v_10710 = (v_10641 >> 16u);
            const uint v_10711 = (v_10710 & 255u);
            const float v_10712 = (float)v_10711;
            const float v_10713 = asfloat(0x3b808081u) * v_10712;
            const bool v_10714 = (asfloat(0x3d25aee6u) < v_10713);
            float v_10723 = 0.0f;
            if (v_10714)
            {
                const float v_10718 = mad(v_10712, asfloat(0x3b739b0bu), asfloat(0x3d55891au));
                const float v_10719 = log2(v_10718);
                const float v_10720 = asfloat(0x4019999au) * v_10719;
                const float v_10721 = exp2(v_10720);
                v_10723 = v_10721;
            }
            else
            {
                const float v_10716 = asfloat(0x399f22b4u) * v_10712;
                v_10723 = v_10716;
            }
            const uint v_tw_5408_50351 = table_word(u_t0, 5408u);
            Texture2D<float4> v_tbl_tex_50440 = ResourceDescriptorHeap[min(v_tw_5408_50351, NULL_SLOT)];
            const float4 v_10736 = v_tbl_tex_50440.Sample(v_s2_50383, float2(v_236, v_235));
            const float v_10737 = v_10736.x;
            const float v_10738 = v_10663 - v_10669;
            const float v_10739 = v_10669 + -1.0f;
            const float v_10740 = asfloat(0x3f372474u) * v_10266;
            const float v_10741 = mad(asfloat(0x3e59999au), v_10260, v_10740);
            const float v_10742 = mad(asfloat(0x3d93a92au), v_10268, v_10741);
            const float v_10743 = mad(v_10742, v_10738, v_10739);
            const float v_10744 = v_10743 * v_10623;
            const float v_10745 = v_10675 - v_10681;
            const float v_10746 = rcp(v_10745);
            const uint v_10747 = asuint(v_10746);
            const uint v_10748 = (v_10747 >> 23u);
            const uint v_10749 = (v_10748 & 255u);
            const bool v_10750 = (v_10749 == 0u);
            const uint v_10751 = (v_10747 & 0x007fffffu);
            const bool v_10752 = (v_10751 == 0u);
            const uint v_10753 = v_10752 ? 6u : 7u;
            const uint v_10754 = v_10750 ? v_10753 : 8u;
            const bool v_10755 = (v_10749 == 255u);
            const uint v_10756 = v_10755 ? 9u : v_10754;
            const uint v_10757 = 11u - v_10756;
            const uint v_10758 = (v_10747 >> 31u);
            const bool v_10759 = (v_10758 != 0u);
            const uint v_10760 = v_10759 ? v_10757 : v_10756;
            const bool v_10761 = !v_10752;
            const bool v_10762 = (v_10761 && v_10755);
            const uint v_10763 = (v_10747 & 0x00400000u);
            const bool v_10764 = (v_10763 != 0u);
            const uint v_10765 = v_10764 ? 1u : 0u;
            const uint v_10766 = v_10762 ? v_10765 : v_10760;
            const uint v_10767 = (0x7fffffffu & v_10747);
            const uint v_10768 = (516u >> v_10766);
            const uint v_10769 = (v_10768 & 1u);
            const bool v_10770 = (v_10769 != 0u);
            const uint v_10771 = v_10770 ? v_10767 : v_10747;
            const float v_10772 = v_10647 - v_10681;
            const float v_10773 = asfloat(v_10771);
            const float v_10774 = v_10773 * v_10772;
            const float v_10775 = saturate(v_10774);
            const float v_10776 = mad(v_10744, v_10775, 1.0f);
            const float v_10777 = 1.0f - v_10737;
            const float v_10778 = v_10776 * v_10777;
            const float v_10779 = v_10266 - v_10709;
            const float v_10780 = mad(v_10778, v_10779, v_10709);
            const float v_10781 = v_10268 - v_10723;
            const float v_10782 = mad(v_10778, v_10781, v_10723);
            const float v_10783 = v_10260 - v_10695;
            const float v_10784 = mad(v_10778, v_10783, v_10695);
            v_10893 = v_10780;
            v_10894 = v_10784;
            v_10895 = v_10782;
        }
    }
    else
    {
        v_10893 = v_10266;
        v_10894 = v_10260;
        v_10895 = v_10268;
    }
    const uint v_tw_128_50352 = table_word(u_t1, 128u);
    ByteAddressBuffer v_raw_buf_50380 = ResourceDescriptorHeap[min(v_tw_128_50352, NULL_SLOT)];
    const uint v_shift_50364 = raw_shift(v_tw_128_50352);
    const uint v_10906 = v_9224 + 372u;
    const uint v_10907 = v_10906 + v_shift_50362;
    const bool v_10908 = (v_10907 < v_shift_50362);
    const uint v_10909 = v_10908 ? v_10906 : v_10907;
    const uint v_10910 = min(v_10909, 0x7fffffc0u);
    const uint v_10911 = v_raw_buf_50378.Load(v_10910);
    const uint v_10912 = v_10911;
    const uint v_10923 = 504u + v_shift_50357;
    const uint v_10927 = v_raw_buf_50373.Load(v_10923);
    const uint v_10928 = v_10927;
    const uint v_10939 = 1520u + v_shift_50363;
    const uint v_10943 = v_raw_buf_50379.Load(v_10939);
    const uint v_10944 = v_10943;
    const uint v_10967 = 68u + v_shift_50364;
    const float2 v_10973 = v_raw_buf_50380.Load<float2>(v_10967);
    const float v_10974 = v_10973.x;
    const float v_10980 = v_10973.y;
    const uint v_10982 = (v_10928 >> 16u);
    const float v_10983 = f16tof32(v_10982);
    const float v_10984 = -v_10983;
    const float v_10985 = mad(asfloat(0x3f010101u), 1.0f, v_10984);
    const float v_10986 = v_10985 * v_10591;
    const float v_10989 = input.pos.x;
    const uint v_10991 = v_10944 + 19u;
    const uint v_10992 = (v_10991 & 63u);
    const float v_10993 = (float)v_10992;
    const float v_10994 = mad(asfloat(0x40b2d2d8u), v_10993, v_10989);
    const float v_10995 = input.pos.y;
    const float v_10996 = mad(asfloat(0x40b2d2d8u), v_10993, v_10995);
    const float v_10997 = asfloat(0x3bbf4590u) * v_10996;
    const float v_10998 = mad(asfloat(0x3d897143u), v_10994, v_10997);
    const float v_10999 = frac(v_10998);
    const bool v_11000 = (v_10999 >= 1.0f);
    const float v_11001 = v_11000 ? asfloat(0x3f7fffffu) : v_10999;
    const float v_11004 = asfloat(0x4253ee82u) * v_11001;
    const float v_11005 = frac(v_11004);
    const bool v_11006 = (v_11005 >= 1.0f);
    const float v_11007 = v_11006 ? asfloat(0x3f7fffffu) : v_11005;
    const float v_11008 = input.tc14;
    const float v_11009 = input.tc16;
    const float v_11010 = rcp(v_11009);
    const float v_11011 = v_11008 * v_11010;
    const float v_11012 = input.tc15;
    const float v_11013 = v_11012 * v_11010;
    const float v_11015 = QuadReadAcrossX(v_7625);
    const float v_11018 = v_11015 + v_7625;
    const float v_11020 = QuadReadAcrossY(v_11018);
    const float v_11022 = v_11018 + v_11020;
    const bool v_11023 = (0.0f < v_11022);
    const bool v_11030 = (v_137 <= 0.0f);
    float v_11101 = 0.0f;
    float v_11102 = 0.0f;
    if (v_11030)
    {
        v_11101 = v_9753;
        v_11102 = v_10156;
    }
    else
    {
        const float v_11033 = QuadReadLaneAt(v_9814, 0u);
        const float v_11034 = QuadReadLaneAt(v_9814, 1u);
        const float v_11035 = QuadReadLaneAt(v_9814, 2u);
        const float v_11037 = QuadReadLaneAt(v_9813, 0u);
        const float v_11038 = QuadReadLaneAt(v_9813, 1u);
        const float v_11039 = QuadReadLaneAt(v_9813, 2u);
        const float v_11041 = QuadReadLaneAt(v_9818, 0u);
        const float v_11042 = QuadReadLaneAt(v_9818, 1u);
        const float v_11043 = QuadReadLaneAt(v_9818, 2u);
        const float v_11046 = v_11034 - v_11033;
        const float v_11048 = v_11035 - v_11033;
        const uint v_11059 = 1568u + v_shift_50363;
        const float v_11063 = v_raw_buf_50379.Load<float>(v_11059);
        const float v_11064 = v_11063;
        const float v_11067 = v_11038 - v_11037;
        const float v_11068 = v_11046 * v_11046;
        const float v_11069 = mad(v_11067, v_11067, v_11068);
        const float v_11070 = v_11048 * v_11048;
        const float v_11072 = v_11039 - v_11037;
        const float v_11073 = mad(v_11072, v_11072, v_11070);
        const float v_11076 = v_11042 - v_11041;
        const float v_11077 = mad(v_11076, v_11076, v_11069);
        const float v_11079 = v_11043 - v_11041;
        const float v_11080 = mad(v_11079, v_11079, v_11073);
        const float v_11081 = v_11080 + v_11077;
        const float v_11082 = v_137 * asfloat(0x3e22f983u);
        const float v_11083 = v_11082 * v_11081;
        const float v_11084 = v_11064 + 1.0f;
        const float v_11085 = v_11083 * v_11084;
        const bool v_11086 = (8u == v_10155);
        const float v_11087 = min(asfloat(0x3e3851ecu), v_11085);
        const float v_11088 = sqrt(v_11087);
        const float v_11090 = v_11088 + v_10156;
        const float v_11091 = saturate(v_11090);
        const float v_11092 = v_11086 ? v_11091 : v_10156;
        const float v_11094 = v_11088 + v_9753;
        const float v_11095 = saturate(v_11094);
        const float v_11096 = v_11086 ? v_9753 : v_11095;
        v_11101 = v_11096;
        v_11102 = v_11092;
    }
    const float v_11103 = abs(v_9814);
    const float v_11104 = abs(v_9813);
    const float v_11105 = v_11103 + v_11104;
    const float v_11106 = v_11011 - v_10989;
    const float v_11107 = v_11013 - v_10995;
    const float v_11108 = abs(v_9818);
    const float v_11109 = v_11105 + v_11108;
    const float v_11110 = max(asfloat(0x3e31ceafu), v_10337);
    const float v_11111 = asfloat(0x40384a12u) * v_11110;
    const float v_11112 = v_11111 * v_10315;
    const uint v_11123 = 1728u + v_shift_50363;
    const float2 v_11127 = v_raw_buf_50379.Load<float2>(v_11123);
    const float v_11128 = v_11127.x;
    const float v_11134 = v_11127.y;
    const float v_11135 = rcp(v_11109);
    const float v_11136 = -v_11135;
    const float v_11137 = v_9818 * v_11136;
    const float v_11138 = rcp(v_11112);
    const float v_11139 = v_10343 * v_11138;
    const bool v_11140 = (0u == v_10155);
    const float v_11142 = mad(v_c8_ev_50274, 0.5f, 0.5f);
    const float v_11144 = v_11140 ? v_11142 : 0.0f;
    const uint v_11145 = v_11023 ? 1u : 0u;
    const bool v_11146 = (0u != v_11145);
    const float v_11147 = v_11146 ? v_7625 : v_11144;
    const float v_11148 = mad(v_10974, 0.5f, v_11106);
    const float v_11149 = v_11134 - v_11128;
    const float v_11150 = rcp(v_11149);
    const uint v_11151 = asuint(v_11150);
    const uint v_11152 = (v_11151 >> 23u);
    const uint v_11153 = (v_11152 & 255u);
    const bool v_11154 = (v_11153 == 0u);
    const uint v_11155 = (v_11151 & 0x007fffffu);
    const bool v_11156 = (v_11155 == 0u);
    const uint v_11157 = v_11156 ? 6u : 7u;
    const uint v_11158 = v_11154 ? v_11157 : 8u;
    const bool v_11159 = (v_11153 == 255u);
    const uint v_11160 = v_11159 ? 9u : v_11158;
    const uint v_11161 = 11u - v_11160;
    const uint v_11162 = (v_11151 >> 31u);
    const bool v_11163 = (v_11162 != 0u);
    const uint v_11164 = v_11163 ? v_11161 : v_11160;
    const bool v_11165 = !v_11156;
    const bool v_11166 = (v_11165 && v_11159);
    const uint v_11167 = (v_11151 & 0x00400000u);
    const bool v_11168 = (v_11167 != 0u);
    const uint v_11169 = v_11168 ? 1u : 0u;
    const uint v_11170 = v_11166 ? v_11169 : v_11164;
    const uint v_11171 = (0x7fffffffu & v_11151);
    const uint v_11172 = (516u >> v_11170);
    const uint v_11173 = (v_11172 & 1u);
    const bool v_11174 = (v_11173 != 0u);
    const uint v_11175 = v_11174 ? v_11171 : v_11151;
    const float v_11176 = mad(v_10980, 0.5f, v_11107);
    const float v_11177 = asfloat(v_11175);
    const float v_11178 = max(v_10894, v_10893);
    const float v_11179 = max(v_11178, v_10895);
    const float v_11180 = v_11179 - v_11128;
    const float v_11181 = v_11177 * v_11180;
    const bool v_11182 = (8u == v_10155);
    const uint v_11183 = v_11146 ? 5u : 0u;
    const uint v_11184 = v_11182 ? 7u : v_11183;
    const bool v_11185 = (0u == v_11184);
    const bool v_11186 = (0u != v_10155);
    const bool v_11187 = (v_11185 && v_11186);
    const float v_11188 = v_11187 ? 0.5f : v_11147;
    const float v_11189 = v_9813 * v_11135;
    const bool v_11190 = (0.0f <= v_11189);
    const float v_11191 = saturate(v_11137);
    const float v_11192 = -v_11191;
    const float v_11193 = v_11190 ? v_11191 : v_11192;
    const float v_11194 = mad(v_9813, v_11135, v_11193);
    const float v_11195 = v_9814 * v_11135;
    const bool v_11196 = (0.0f <= v_11195);
    const float v_11197 = v_11196 ? v_11191 : v_11192;
    const float v_11198 = mad(v_9814, v_11135, v_11197);
    const uint v_11199 = asuint(v_11139);
    const uint v_11200 = (0x80000000u & v_11199);
    const float v_11201 = abs(v_11139);
    const float v_11202 = sqrt(v_11201);
    const uint v_11203 = asuint(v_11202);
    const uint v_11204 = (0x7fffffffu & v_11203);
    const uint v_11205 = (v_11200 | v_11204);
    const float v_11207 = 1.0f - v_9194;
    const float v_11208 = saturate(v_11207);
    const float v_11209 = v_11208 * v_10894;
    out_s.rt0.x = v_11209;
    const float v_11210 = v_11208 * v_10893;
    out_s.rt0.y = v_11210;
    const float v_11211 = v_11208 * v_10895;
    out_s.rt0.z = v_11211;
    const bool v_11213 = (v_10912 != 0u);
    const uint v_11214 = v_11213 ? 32u : 0u;
    const uint v_11215 = (v_11214 | v_11184);
    const float v_11216 = (float)v_11215;
    const float v_11217 = asfloat(0x3b808081u) * v_11216;
    out_s.rt0.w = v_11217;
    const float v_11219 = 1.0f - v_11101;
    out_s.rt1.x = v_11219;
    const float v_11220 = mad(asfloat(0x44fff000u), v_11194, asfloat(0x44fff000u));
    const uint v_11221 = (uint)v_11220;
    const uint v_11222 = (v_11221 & 255u);
    const float v_11223 = (float)v_11222;
    const float v_11224 = asfloat(0x3b808081u) * v_11223;
    out_s.rt1.y = v_11224;
    const float v_11225 = mad(asfloat(0x44fff000u), v_11198, asfloat(0x44fff000u));
    const uint v_11226 = (uint)v_11225;
    const uint v_11227 = (v_11226 << 12u);
    const uint v_11228 = (v_11227 | v_11221);
    const uint v_11229 = (v_11228 >> 8u);
    const uint v_11230 = (v_11229 & 255u);
    const float v_11231 = (float)v_11230;
    const float v_11232 = asfloat(0x3b808081u) * v_11231;
    out_s.rt1.z = v_11232;
    const uint v_11233 = (v_11228 >> 16u);
    const uint v_11234 = (v_11233 & 255u);
    const float v_11235 = (float)v_11234;
    const float v_11236 = asfloat(0x3b808081u) * v_11235;
    out_s.rt1.w = v_11236;
    const float v_11237 = saturate(v_11181);
    const float v_11238 = -v_11237;
    const float v_11239 = mad(asfloat(0x3d23d70au), v_7619, asfloat(0x3d23d70au));
    const float v_11240 = saturate(v_11239);
    const float v_11241 = mad(v_11238, v_11240, v_10894);
    const float v_11242 = -v_11241;
    const float v_11243 = mad(v_11238, v_11240, 1.0f);
    const float v_11244 = mad(v_9194, v_11242, v_11243);
    const float v_11245 = sqrt(v_11244);
    const float v_11246 = 1.0f - v_11245;
    const float v_11247 = sqrt(v_11246);
    out_s.rt2.x = v_11247;
    const float v_11248 = mad(v_11238, v_11240, v_10893);
    const float v_11249 = -v_11248;
    const float v_11250 = mad(v_9194, v_11249, v_11243);
    const float v_11251 = sqrt(v_11250);
    const float v_11252 = 1.0f - v_11251;
    const float v_11253 = sqrt(v_11252);
    out_s.rt2.y = v_11253;
    const float v_11254 = mad(v_11238, v_11240, v_10895);
    const float v_11255 = -v_11254;
    const float v_11256 = mad(v_11255, v_9194, v_11243);
    const float v_11257 = sqrt(v_11256);
    const float v_11258 = 1.0f - v_11257;
    const float v_11259 = sqrt(v_11258);
    out_s.rt2.z = v_11259;
    out_s.rt2.w = v_11188;
    const float v_11261 = mad(v_11007, asfloat(0x3c008081u), asfloat(0xbb808081u));
    const float v_11262 = asfloat(v_11205);
    const float v_11263 = mad(v_11262, 0.5f, 0.5f);
    const float v_11264 = saturate(v_11263);
    const float v_11265 = v_11264 + v_11261;
    const float v_11266 = saturate(v_11265);
    out_s.rt3.x = v_11266;
    const float v_11267 = v_11261 + v_10986;
    const float v_11268 = saturate(v_11267);
    out_s.rt3.y = v_11268;
    const uint v_11269 = (v_69 & 255u);
    const float v_11270 = (float)v_11269;
    const float v_11271 = asfloat(0x3b808081u) * v_11270;
    out_s.rt3.z = v_11271;
    const uint v_11272 = (v_69 >> 8u);
    const uint v_11273 = (v_11272 & 255u);
    const float v_11274 = (float)v_11273;
    const float v_11275 = asfloat(0x3b808081u) * v_11274;
    out_s.rt3.w = v_11275;
    out_s.rt4.x = v_11148;
    out_s.rt4.y = v_11176;
    const float v_11276 = v_11182 ? v_10159 : 0.0f;
    out_s.rt5.x = v_11276;
    const float v_11278 = v_11182 ? v_10158 : 0.0f;
    out_s.rt5.y = v_11278;
    const float v_11280 = v_11182 ? v_10157 : 0.0f;
    out_s.rt5.z = v_11280;
    const float v_11282 = v_11182 ? v_11102 : 0.0f;
    out_s.rt5.w = v_11282;
    return out_s;
}
