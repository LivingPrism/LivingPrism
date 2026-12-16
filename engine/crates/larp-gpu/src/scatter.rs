//! GPU compute scatter upload for fragmented fed-heap updates (`LARP_FEED_SCATTER`).
//!
//! Instead of recording hundreds or thousands of small `CopyBufferRegion` commands
//! on the copy queue for scattered fed-heap updates, a single compute shader pass
//! (`cs_5_1`, 64 lanes/group, up to 4 KiB per group) scatters disjoint spans from
//! upload buffers into the UAV-capable fed heap on a dedicated `COMPUTE` queue.
//!
//! Safety & correctness invariants:
//! - Input spans MUST be strictly byte-disjoint (guaranteed by `copy_stream::prepare`).
//! - Full aligned 4-byte dwords use direct `dest.Store(word, value)`; partial
//!   leading/trailing edge bytes use atomic `InterlockedAnd` + `InterlockedOr`
//!   over strictly disjoint bit masks, which commute race-free across threadgroups.
//! - Any span exceeding `MAX_SPAN_END` (`0xFFFF_FC00`) or any runtime/shader/slot
//!   failure falls back seamlessly to standard `CopyBufferRegion` on the copy queue.
//!
//! Kill-switch: `LARP_FEED_SCATTER=0` (default ON).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

/// Bytes processed by one compute threadgroup (64 lanes x 64 bytes/lane).
pub(crate) const CHUNK: u64 = 4096;

/// Maximum allowed end byte offset (`dst + len` / `src + len`) for 32-bit
/// scatter shader addressing (`<= u32::MAX - 512`). Leaves headroom below
/// 4 GiB so aligned 4-byte loads/stores and shader offsets can never wrap `u32`.
pub(crate) const MAX_SPAN_END: u64 = 0xFFFF_FC00;

/// D3D12 maximum `Dispatch` group count per dimension (`D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION`).
const GROUPS_MOST: u32 = 65_535;

fn parse_feed_scatter(val: Option<&str>) -> bool {
    let Some(raw) = val.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    !matches!(
        raw.to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Whether fragmented fed-heap uploads route through the compute scatter queue
/// (`LARP_FEED_SCATTER`, default ON).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_feed_scatter(std::env::var("LARP_FEED_SCATTER").ok().as_deref());
        if !on {
            tracing::info!("scatter: compute scatter upload disabled (LARP_FEED_SCATTER=0)");
        }
        on
    })
}

/// One 16-byte scatter descriptor row consumed by `StructuredBuffer<uint4> table`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Row {
    pub(crate) dst: u32,
    pub(crate) src: u32,
    pub(crate) len: u32,
    pub(crate) pad: u32,
}

/// Splits a copy `[src, src + len) -> [dst, dst + len)` into `<= CHUNK`-byte
/// scatter [`Row`]s. Returns `false` if either end overflows or exceeds
/// [`MAX_SPAN_END`] so the caller falls back cleanly to `CopyBufferRegion`.
pub(crate) fn rows(dst: u64, src: u64, len: u64, out: &mut Vec<Row>) -> bool {
    let Some(dst_end) = dst.checked_add(len) else {
        return false;
    };
    let Some(src_end) = src.checked_add(len) else {
        return false;
    };
    if dst_end > MAX_SPAN_END || src_end > MAX_SPAN_END {
        return false;
    }
    let mut at = 0u64;
    while at < len {
        let n = (len - at).min(CHUNK);
        out.push(Row {
            dst: (dst + at) as u32,
            src: (src + at) as u32,
            len: n as u32,
            pad: 0,
        });
        at += n;
    }
    true
}

pub(crate) const HLSL: &str = r#"
cbuffer Range : register(b0) {
    uint first;
    uint count;
};
ByteAddressBuffer source : register(t0);
StructuredBuffer<uint4> table : register(t1);
RWByteAddressBuffer dest : register(u0);

uint source_byte(uint at) {
    return (source.Load(at & ~3u) >> ((at & 3u) * 8u)) & 0xffu;
}

[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    if (group.x >= count) {
        return;
    }
    uint4 row = table[first + group.x];
    if (row.z == 0u) {
        return;
    }
    uint to = row.x;
    uint end = row.x + row.z;
    // The source byte of destination byte b is b + skew (modulo 2^32).
    uint skew = row.y - row.x;
    uint base = to & ~3u;
    uint span = end - base;
    for (uint rel = lane * 4u; rel < span; rel += 256u) {
        uint word = base + rel;
        uint lo = max(word, to);
        uint hi = base + min(rel + 4u, span);
        uint value = 0u;
        uint mask = 0u;
        if (lo == word && (hi - word) == 4u && (skew & 3u) == 0u) {
            value = source.Load(word + skew);
            mask = 0xffffffffu;
        } else {
            for (uint b = lo; b < hi; b++) {
                uint shift = (b - word) * 8u;
                value |= source_byte(b + skew) << shift;
                mask |= 0xffu << shift;
            }
        }
        if (mask == 0xffffffffu) {
            dest.Store(word, value);
        } else {
            uint was;
            dest.InterlockedAnd(word, ~mask, was);
            dest.InterlockedOr(word, value, was);
        }
    }
}
"#;

pub(crate) struct Scatter {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: `ID3D12RootSignature` and `ID3D12PipelineState` are immutable COM
// interfaces safe to use across threads.
unsafe impl Send for Scatter {}
// SAFETY: as above.
unsafe impl Sync for Scatter {}

impl Scatter {
    pub(crate) fn make(device: &ID3D12Device) -> windows::core::Result<Scatter> {
        let view = |kind: D3D12_ROOT_PARAMETER_TYPE, register: u32| D3D12_ROOT_PARAMETER {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR {
                    ShaderRegister: register,
                    RegisterSpace: 0,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 2,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            view(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
            view(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
            view(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        ];
        let root = crate::host::root_signature_from_params(device, &params)?;
        let code = crate::host::compile(HLSL, s!("main"), s!("cs_5_1"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: borrows `root` for the duration of `CreateComputePipelineState`
            // without leaking a COM refcount (`pRootSignature` is `ManuallyDrop`).
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: valid device, root signature, and compiled `cs_5_1` bytecode.
        let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&desc)? };
        Ok(Scatter { root, pso })
    }

    /// Records scatter dispatches for `groups` (`(source_upload, first_row, row_count)`)
    /// writing into UAV-capable `dest`.
    ///
    /// # Safety
    /// `list` must be open on a `COMPUTE` (or `DIRECT`) queue; `dest` must be
    /// UAV-capable and 4-byte-aligned in size; all buffers and `table` must stay
    /// live until the command list completes; all rows must be byte-disjoint in
    /// `dest` and within each source buffer's 4-byte-aligned bounds.
    pub(crate) unsafe fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        dest: &ID3D12Resource,
        table: u64,
        groups: &[(&ID3D12Resource, u32, u32)],
    ) {
        unsafe {
            if let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() {
                let barrier = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                };
                list7.Barrier(&[D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 {
                        pGlobalBarriers: &barrier,
                    },
                }]);
            } else {
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    ..Default::default()
                }]);
            }
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRootShaderResourceView(2, table);
            list.SetComputeRootUnorderedAccessView(3, dest.GetGPUVirtualAddress());
            for &(source, first, count) in groups {
                list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
                let mut done = 0u32;
                while done < count {
                    let n = (count - done).min(GROUPS_MOST);
                    let range = [first + done, n];
                    list.SetComputeRoot32BitConstants(0, 2, range.as_ptr().cast(), 0);
                    list.Dispatch(n, 1, 1);
                    done += n;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_feed_scatter_defaults_on_and_honors_kill_switch() {
        assert!(parse_feed_scatter(None));
        assert!(parse_feed_scatter(Some("")));
        assert!(parse_feed_scatter(Some("1")));
        assert!(parse_feed_scatter(Some("on")));
        assert!(!parse_feed_scatter(Some("0")));
        assert!(!parse_feed_scatter(Some("off")));
        assert!(!parse_feed_scatter(Some("false")));
        assert!(!parse_feed_scatter(Some("no")));
    }

    #[test]
    fn rows_splits_large_copies_into_chunk_sized_pieces_and_rejects_overflow() {
        let mut out = Vec::new();
        assert!(rows(100, 200, CHUNK * 2 + 17, &mut out));
        assert_eq!(
            out,
            vec![
                Row { dst: 100, src: 200, len: CHUNK as u32, pad: 0 },
                Row {
                    dst: 100 + CHUNK as u32,
                    src: 200 + CHUNK as u32,
                    len: CHUNK as u32,
                    pad: 0
                },
                Row {
                    dst: 100 + 2 * CHUNK as u32,
                    src: 200 + 2 * CHUNK as u32,
                    len: 17,
                    pad: 0
                },
            ]
        );
        assert_eq!(size_of::<Row>(), 16);

        let mut overflow = Vec::new();
        assert!(!rows(u64::from(u32::MAX) - 3, 0, 8, &mut overflow));
        assert!(!rows(0, u64::from(u32::MAX) - 3, 8, &mut overflow));
        assert!(!rows(u64::MAX - 3, 0, 8, &mut overflow));
        assert!(!rows(0, u64::MAX - 3, 8, &mut overflow));
        assert!(overflow.is_empty());
    }

    #[test]
    fn rows_accepts_max_span_end_and_rejects_near_4gib_wrap_zone() {
        assert!(MAX_SPAN_END <= u64::from(u32::MAX) - 512);

        // Ending right at MAX_SPAN_END (0xFFFF_FC00) succeeds for both dst and src.
        let mut ok_dst = Vec::new();
        assert!(rows(MAX_SPAN_END - 64, 0, 64, &mut ok_dst));
        assert_eq!(
            ok_dst,
            vec![Row {
                dst: (MAX_SPAN_END - 64) as u32,
                src: 0,
                len: 64,
                pad: 0,
            }]
        );

        let mut ok_src = Vec::new();
        assert!(rows(0, MAX_SPAN_END - 64, 64, &mut ok_src));
        assert_eq!(
            ok_src,
            vec![Row {
                dst: 0,
                src: (MAX_SPAN_END - 64) as u32,
                len: 64,
                pad: 0,
            }]
        );

        // Any span ending past MAX_SPAN_END (e.g. 0xFFFF_FC01, 0xFFFF_FF80, 0xFFFF_FFFF)
        // is cleanly rejected so 32-bit GPU addressing never approaches wraparound.
        let mut rejected = Vec::new();
        assert!(!rows(MAX_SPAN_END - 64, 0, 65, &mut rejected));
        assert!(!rows(0, MAX_SPAN_END - 64, 65, &mut rejected));
        assert!(!rows(0xFFFF_FF00, 0, 0x80, &mut rejected)); // end == 0xFFFF_FF80
        assert!(!rows(0, 0xFFFF_FF00, 0x80, &mut rejected)); // end == 0xFFFF_FF80
        assert!(!rows(0xFFFF_FFC0, 0, 0x3F, &mut rejected)); // end == 0xFFFF_FFFF
        assert!(!rows(0, 0xFFFF_FFC0, 0x3F, &mut rejected)); // end == 0xFFFF_FFFF
        assert!(rejected.is_empty());

        // HLSL iterates via relative offset `rel < span` so `u32` loop counter never wraps.
        assert!(HLSL.contains("uint base = to & ~3u;"));
        assert!(HLSL.contains("uint span = end - base;"));
        assert!(HLSL.contains("for (uint rel = lane * 4u; rel < span; rel += 256u)"));
    }

    #[test]
    fn row_zero_length_emits_no_rows() {
        let mut out = Vec::new();
        assert!(rows(64, 64, 0, &mut out));
        assert!(out.is_empty());
    }
}
