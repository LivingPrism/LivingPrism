#include "view_heap_layout.hlsli"
// f8425d3c03df62a0.compute: compute_graph_ops CS_MatMulAlignedOperation, hand-written with native fp16
// (adapted from VictoryArch, GPL-3.0-or-later: Wave32 16x16 native half4 TGSM GEMM;
// SASS 7528 -> 568, regs 128 -> 47, card time 273.4 us -> 17.4 us).
ByteAddressBuffer _21 : register(t252, space1);
cbuffer _26_28 : register(b0, space0)
{
    float4 _28_m0[2] : packoffset(c0);
};

static uint _115;
groupshared uint2 sA[1024];   // A tile: [row 0..63][k/4 0..15], half4 as uint2
groupshared uint2 sB[1024];   // B tile: [k 0..63][column/4 0..15]

uint heapIndex(uint tableBase, uint entry)
{
    return min(_21.Load<uint>(min((((tableBase + entry * 32u) >> 5u) << 2u), 2147483584u)), NULL_SLOT);
}

half4 h4(uint4 v) { return asfloat16(uint16_t4(v)); }
uint2 pk(uint4 v) { return uint2((v.x & 0xffffu) | (v.y << 16u), (v.z & 0xffffu) | (v.w << 16u)); }
half4 uh(uint2 p) { return asfloat16(uint16_t4(uint16_t(p.x), uint16_t(p.x >> 16u), uint16_t(p.y), uint16_t(p.y >> 16u))); }

// one 4-k step for 4 columns, the console's order: acc = (fma(a0, b0, a1*b1) + fma(a2, b2, a3*b3)) + acc
half4 step4(float4 a, float4 b0, float4 b1, float4 b2, float4 b3, half4 acc)
{
    precise float4 p1 = a.y * b1;                    // exact in f32
    precise float4 p3 = a.w * b3;
    precise float4 lo = a.x * b0 + (float4)(half4)p1; // a.x * b0 exact; one f32 rounding = f32 fma
    precise float4 hi = a.z * b2 + (float4)(half4)p3;
    precise float4 s = (float4)(half4)lo + (float4)(half4)hi;
    precise float4 t = (float4)(half4)s + (float4)acc;
    return (half4)t;
}

[numthreads(16, 16, 1)]
void main(uint3 gid : SV_GroupID, uint3 lid : SV_GroupThreadID)
{
    uint tb = asuint(_28_m0[1u]).x;
    uint rv = _21.Load<uint>(min((((tb + 96u) >> 5u) << 2u), 2147483584u));
    bool nul = (rv >> 31u) != 0u;
    uint ro = nul ? (rv << 4u) : 0u;
    uint rh = min(nul ? HEAP_VIEW_SLOT : rv, NULL_SLOT);
    ByteAddressBuffer rec = ResourceDescriptorHeap[rh];
    uint4 dims = rec.Load4(((ro + 16u) >> 2u) * 4);
    uint M = dims.x, K = dims.y, N = dims.z;
    uint kb0 = dims.w << 8u;
    uint kend = min(kb0 + 256u, K);
    uint offC = rec.Load<uint>((ro >> 2u) * 4) << 3u;
    uint offA = rec.Load<uint>(((ro >> 2u) + 1u) * 4) << 3u;
    uint offB = rec.Load<uint>(((ro >> 2u) + 2u) * 4) << 3u;

    uint lx = lid.x, ly = lid.y;
    uint m0 = (gid.x << 6u) + (ly << 2u);   // this thread's 4 rows
    uint n0 = (gid.y << 6u) + (lx << 2u);   // this thread's 4 columns

    half4 acc0 = 0, acc1 = 0, acc2 = 0, acc3 = 0;
    if (kb0 < kend)
    {
        RWBuffer<uint4> Av = ResourceDescriptorHeap[heapIndex(tb, 2u)];
        RWBuffer<uint4> Bv = ResourceDescriptorHeap[heapIndex(tb, 0u)];
        for (uint kb = kb0; kb < kend; kb += 64u)
        {
            // A: rows m0+j, k kb+lx*4..+3 -> sA[(ly*4+j)*16 + lx]
            uint ka = kb + (lx << 2u);
            [unroll] for (uint j = 0u; j < 4u; j++)
            {
                uint r = m0 + j;
                uint2 v = 0u;
                if (!((K <= ka) || (M <= r)))
                    v = pk(Av[min((ka + K * r + offA) >> 2u, 134217727u)]);
                sA[(((ly << 2u) + j) << 4u) + lx] = v;
            }
            // B: k rows kb+ly*4+j, columns n0..n0+3 -> sB[(ly*4+j)*16 + lx]
            [unroll] for (uint j2 = 0u; j2 < 4u; j2++)
            {
                uint k = kb + (ly << 2u) + j2;
                uint2 v = 0u;
                if (!((K <= k) || (N <= n0)))
                    v = pk(Bv[min((k * N + n0 + offB) >> 2u, 134217727u)]);
                sB[(((ly << 2u) + j2) << 4u) + lx] = v;
            }
            GroupMemoryBarrierWithGroupSync();
            [loop] for (uint kq = 0u; kq < 16u; kq++)
            {
                uint kk = kq << 2u;
                float4 b0 = uh(sB[((kk + 0u) << 4u) + lx]);
                float4 b1 = uh(sB[((kk + 1u) << 4u) + lx]);
                float4 b2 = uh(sB[((kk + 2u) << 4u) + lx]);
                float4 b3 = uh(sB[((kk + 3u) << 4u) + lx]);
                acc0 = step4(uh(sA[(((ly << 2u) + 0u) << 4u) + kq]), b0, b1, b2, b3, acc0);
                acc1 = step4(uh(sA[(((ly << 2u) + 1u) << 4u) + kq]), b0, b1, b2, b3, acc1);
                acc2 = step4(uh(sA[(((ly << 2u) + 2u) << 4u) + kq]), b0, b1, b2, b3, acc2);
                acc3 = step4(uh(sA[(((ly << 2u) + 3u) << 4u) + kq]), b0, b1, b2, b3, acc3);
            }
            GroupMemoryBarrierWithGroupSync();
        }
    }

    if (N <= n0)
        return;
    RWBuffer<uint4> Cv = ResourceDescriptorHeap[heapIndex(tb, 1u)];
    half4 acc[4] = { acc0, acc1, acc2, acc3 };
    [unroll] for (uint i = 0u; i < 4u; i++)
    {
        uint r = m0 + i;
        if (r < M)
        {
            uint ci = min((offC + (N * r + n0)) >> 2u, 134217727u);
            precise float4 cs = (float4)h4(Cv[ci]) + (float4)acc[i];
            half4 c = (half4)cs;
            Cv[ci] = uint4(asuint16(c));
        }
    }
}
