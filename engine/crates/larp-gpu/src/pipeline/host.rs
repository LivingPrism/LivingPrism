//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`larp_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::sync::{Arc, LazyLock, OnceLock, RwLock};

use larp_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::{Shader, Translated};
use crate::host::host;

#[path = "compiler_guard.rs"]
pub(crate) mod compiler_guard;

#[cfg(test)]
#[path = "host/tests.rs"]
mod tests;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    /// The title's depth format was a 16-bit one, which the host keeps in a
    /// 24-bit stand-in ([`scale_depth_bias`]).
    dsv_was_d16: bool,
    samples: DXGI_SAMPLE_DESC,
}

// SAFETY: `inputs`'s `SemanticName` pointers reference the `CString` heap buffers owned by
// `names`; after construction the state is only read.
unsafe impl Send for GraphicsState {}
// SAFETY: as above.
unsafe impl Sync for GraphicsState {}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            dsv_was_d16: false,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        }
    }
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

/// `LARP_D16_BIAS=0` hands the host the console's 16-bit depth bias unscaled,
/// as before (on by default). From VIctory Bogdy (ByBogdy/victory-bogdy
/// engine V2.3, GPL-3.0).
fn d16_bias_fix() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_D16_BIAS").is_ok_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

/// A title's constant depth bias as the host takes it. On a UNORM depth
/// buffer D3D12 applies `DepthBias * 2^-bits`: the console's 16-bit depth
/// formats (118 to 120) have 24-bit stand-ins on the host
/// (`crate::resource::pc_format`), where the same bias is 2^8 times too
/// small (shadow acne), so it is scaled by 256. The slope-scaled bias and
/// the clamp are in depth units and stay as they are.
///
/// The pipeline's description (its key and blob name) keeps the title's
/// value: a blob made before carries the unscaled bias, which the host
/// refuses for the scaled description, and the pipeline is made again and
/// its entry replaced once (`super::blobs::pipeline`).
fn scale_depth_bias(bias: i32, dsv_was_d16: bool) -> i32 {
    if dsv_was_d16 {
        bias.saturating_mul(256)
    } else {
        bias
    }
}

impl GraphicsState {
    /// The title's rasterizer state as the host takes it ([`scale_depth_bias`]).
    fn host_rasterizer(&self) -> D3D12_RASTERIZER_DESC {
        D3D12_RASTERIZER_DESC {
            DepthBias: scale_depth_bias(self.rasterizer.DepthBias, self.dsv_was_d16),
            ..self.rasterizer
        }
    }

    /// Whether a draw can set the quad sample mask with this pipeline (the
    /// title's dithered fade-in, `super::quad_pipeline`): depth-tested,
    /// depth format 20, triangles, one sample. Every quad mask variant seen
    /// in a catalog was of such a pipeline, but most pipelines of that kind
    /// never get one asked for.
    pub(crate) fn takes_quad_mask(&self) -> bool {
        self.depth.DepthEnable.as_bool() && self.depth_format.0 == 20 && self.topology.0 == 3 && self.samples.Count == 1
    }

    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers). Whether it took anything from it.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) -> bool {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return false;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(crate::resource::pc_format(
                            f.0 as u32,
                        )) as i32;
                    }
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.dsv_was_d16 = matches!(f, 118..=120) && d16_bias_fix();
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => return false,
            }
        }
        true
    }

    /// Installs input layout elements directly from owned semantic names and
    /// `[semantic_index, format, input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`
    /// records (matching `read(12, ...)` without an intermediate copy).
    pub(crate) fn set_input_layout(
        &mut self,
        names: Vec<CString>,
        fields: impl IntoIterator<Item = [u32; 6]>,
    ) {
        self.names = names;
        self.inputs = self
            .names
            .iter()
            .zip(fields)
            .map(|(name, f)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: f[0],
                Format: DXGI_FORMAT(crate::resource::pc_format(f[1]) as i32),
                InputSlot: f[2],
                AlignedByteOffset: f[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(f[4] as i32),
                InstanceDataStepRate: f[5],
            })
            .collect();
    }

    /// Everything the state holds, as text: part of a pipeline's name in
    /// its blob on disk and of the key a title pipeline has across runs.
    pub(crate) fn describe(&self) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex, e.Format.0, e.InputSlot, e.AlignedByteOffset, e.InputSlotClass.0, e.InstanceDataStepRate
                )
            })
            .collect();
        let bounds = if self.depth_bounds {
            " depth-bounds"
        } else {
            ""
        };
        format!(
            "{:?} {} {:?} {:?}{bounds} {inputs:?} {} {} {:?} {} {:?}",
            self.blend,
            self.sample_mask,
            self.rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    fn depth1(&self) -> D3D12_DEPTH_STENCIL_DESC1 {
        let d = &self.depth;
        D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: self.depth_bounds.into(),
        }
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                // Saturating: a catalog record can name an offset near
                // u32::MAX, which wrapped (or panicked in debug) here.
                next[slot] = offset.saturating_add(bytes);
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

/// How a `RECTANGLES` (`TOPO(19)`) pipeline turns each 3-vertex console
/// rectangle into two triangles on the host.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RectMode {
    /// Not a rectangle pipeline, or falls back to CPU vertex-buffer expansion.
    None,
    /// Completed in a host geometry stage (`larp_shader::emit::rect_list_gs`):
    /// draws go out as 3 vertices per rectangle.
    GeometryShader,
    /// Completed directly in a zero-GS vertex shader replacement: no GS stage
    /// is attached and `draw` / `indirect` expand counts `3 -> 6` vertices per
    /// rectangle into a native `TRIANGLELIST`.
    ExpandTriangles,
}

/// Vertex shader hashes whose replacement (`shaders/replace/<hash>.vertex.hlsl`)
/// expands each console 3-vertex rectangle into 6 triangle-list vertices without
/// a geometry shader, reading only system values (`SV_VertexID`/`SV_InstanceID`).
/// Sorted for binary search.
const ZERO_GS_RECT_VS: &[&str] = &[
    "1d7b30217b395cd8", // tiled-lighting TOPO(19) VS
    "23f70fe3863757dc", // tiled-lighting TOPO(19) VS
    "25ebc92075b62822", // tiled-lighting TOPO(19) VS
    "72c739b61097456d", // tiled-lighting TOPO(19) VS
    "e732a8b4bea4c0dd", // VS_TileGridDefaultPass (DoF composite)
];

/// Parsed DXBC `ISG1`/`OSG1` signature element for zero-GS compatibility checks.
struct DxbcSigElem<'a> {
    name: &'a [u8],
    index: u32,
    sys_val: u32,
    mask: u8,
    rw_mask: u8,
}

/// Parses a DXBC `ISG1`/`OSG1` part into its signature elements.
fn parse_dxbc_sig(part: &[u8]) -> Option<Vec<DxbcSigElem<'_>>> {
    let u32_at = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = part.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(bytes))
    };
    let count = u32_at(0)? as usize;
    let base = u32_at(4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base.checked_add(32usize.checked_mul(i)?)?;
        let name_at = u32_at(at + 4)? as usize;
        let name = part.get(name_at..)?.split(|&b| b == 0).next()?;
        out.push(DxbcSigElem {
            name,
            index: u32_at(at + 8)?,
            sys_val: u32_at(at + 12)?,
            mask: *part.get(at + 24)?,
            rw_mask: *part.get(at + 25)?,
        });
    }
    Some(out)
}

/// How a vertex+pixel pipeline treats a `ZERO_GS_RECT_VS` vertex shader.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ZeroGsRectPlan {
    /// Normal pipeline (not a replaced zero-GS rectangle vertex shader).
    Standard,
    /// `TOPO(19)` rectangle pipeline using the 6-vertex replacement VS directly
    /// with `RectMode::ExpandTriangles` and no `rect_list_gs`.
    ExpandTriangles,
    /// A 6-vertex `ZERO_GS_RECT_VS` replacement is active, but this pipeline
    /// cannot use zero-GS expansion (e.g. non-`RECTANGLES` topology or a PS
    /// needing `SV_PrimitiveID`/`SV_Barycentrics`/extra inputs): MUST bind the
    /// unreplaced 3-vertex translated VS so `rect_list_gs` / 3-vertex draws
    /// never pair with 6-vertex replacement bytecode.
    FallbackUnreplacedVs,
}

fn is_zero_gs_rect_vs(vs_hash: &str) -> bool {
    ZERO_GS_RECT_VS.binary_search(&vs_hash).is_ok()
}

fn resolve_zero_gs_rect_plan(
    topology: Option<i32>,
    vs_hash: &str,
    vs_replaced: bool,
    vs_dxil: &[u8],
    ps_dxil: Option<&[u8]>,
) -> ZeroGsRectPlan {
    if !vs_replaced || !is_zero_gs_rect_vs(vs_hash) {
        return ZeroGsRectPlan::Standard;
    }
    if topology == Some(RECTANGLES) && zero_gs_rect_eligible(vs_hash, vs_replaced, vs_dxil, ps_dxil) {
        ZeroGsRectPlan::ExpandTriangles
    } else {
        ZeroGsRectPlan::FallbackUnreplacedVs
    }
}

/// Whether a `RECTANGLES` (`TOPO(19)`) pipeline can bypass `rect_list_gs` and
/// run in `RectMode::ExpandTriangles`:
/// - the vertex shader is in [`ZERO_GS_RECT_VS`] and its replacement is active;
/// - the replacement VS reads zero vertex-buffer inputs (`ISG1` has only
///   system values) and exports `SV_Position`;
/// - the pixel shader (if present) does not require `SV_PrimitiveID`,
///   `SV_Barycentrics`, or `AttributeAtVertex` (`SFI0` bit 17 = `0x2_0000`),
///   and every non-system-value input it reads is exported by the VS.
fn zero_gs_rect_eligible(vs_hash: &str, vs_replaced: bool, vs_dxil: &[u8], ps_dxil: Option<&[u8]>) -> bool {
    if !vs_replaced || !is_zero_gs_rect_vs(vs_hash) {
        return false;
    }
    let Ok(vs) = larp_shader::Container::parse(vs_dxil) else {
        return false;
    };
    // Confirm the replacement VS reads no IA vertex buffer inputs.
    if let Some(isg) = vs.part(larp_shader::FourCC::ISG1) {
        let Some(inputs) = parse_dxbc_sig(isg.data) else {
            return false;
        };
        if inputs.iter().any(|e| e.sys_val == 0) {
            return false;
        }
    }
    let Some(osg) = vs.part(larp_shader::FourCC::OSG1).and_then(|p| parse_dxbc_sig(p.data)) else {
        return false;
    };
    // D3D_NAME_POSITION == 1.
    if !osg.iter().any(|e| e.sys_val == 1) {
        return false;
    }
    let Some(ps_bytes) = ps_dxil else {
        return true;
    };
    let Ok(ps) = larp_shader::Container::parse(ps_bytes) else {
        return false;
    };
    // D3D_SHADER_REQUIRES_BARYCENTRICS (covers SV_Barycentrics and AttributeAtVertex).
    const D3D_SHADER_REQUIRES_BARYCENTRICS: u32 = 0x2_0000;
    if let Some(sfi) = ps.part(larp_shader::FourCC::SFI0) {
        let Some(flags) = sfi.data.get(0..4).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else {
            return false;
        };
        if flags & D3D_SHADER_REQUIRES_BARYCENTRICS != 0 {
            return false;
        }
    }
    if let Some(isg) = ps.part(larp_shader::FourCC::ISG1) {
        let Some(inputs) = parse_dxbc_sig(isg.data) else {
            return false;
        };
        for inp in inputs {
            // Reject SV_PrimitiveID (7) and SV_Barycentrics (23): splitting one
            // rectangle into two triangles changes primitive ID and barycentrics.
            if inp.sys_val == 7 || inp.sys_val == 23 {
                return false;
            }
            if inp.sys_val == 0 && inp.rw_mask != 0 {
                let matched = osg.iter().any(|o| {
                    o.sys_val == 0
                        && o.index == inp.index
                        && o.name.eq_ignore_ascii_case(inp.name)
                        && (o.mask & inp.mask) == inp.mask
                });
                if !matched {
                    return false;
                }
            }
        }
    }
    true
}

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    /// Root UAVs: one-view tables.
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// The program walks structures by the sites table
    /// (`larp_shader::emit::sites::listed`) and binds no host structure
    /// view: what `crate::rt::walks_bound` is told of at each bind.
    pub(crate) walks_listed: bool,
    /// Its replacement picks structures from the view heap
    /// (`crate::shader_replace::heap_structures`): each bind keeps what the
    /// heap's structure slots show (`crate::rt::heap_structures`).
    pub(crate) heap_structures: bool,
    /// The stage runs its program's quad mask variant (`Shader::quad_translated`).
    pub(crate) quad: bool,
    /// The stage runs its program's depth-only mesh variant (`Shader::mesh_depth_translated`).
    pub(crate) depth_only: bool,
    /// The stage runs its program's unreplaced translation (`Shader::unreplaced_translated`)
    /// because a 6-vertex zero-GS rectangle replacement was ineligible for this pipeline.
    pub(crate) unreplaced: bool,
    /// What a bind reads of the stage's program ([`Plan`]).
    pub(crate) plan: Plan,
}

/// What a bind of a stage reads of its program alone, laid out once when
/// the host pipeline is made (`crate::draw`'s `bind` and `table_lists`).
pub(crate) struct Plan {
    /// It reads its view tables through lists (`t<SLOT_TABLES>`).
    pub(crate) lists: bool,
    /// It reads title memory by address (`t<SLOT_MEMORY>`); it traces a
    /// host structure (a structure view's root SRV).
    pub(crate) memory: bool,
    pub(crate) structures: bool,
    /// The root SRV slots whose raw view's early bytes the shader adds
    /// (`USER_VIEW_BIAS`), one bit per slot.
    pub(crate) biased: [u64; 4],
    /// The user-data entry that holds structure view k's title address:
    /// (root parameter, dword).
    pub(crate) structure_user: [Option<(u8, u32)>; larp_shader::emit::sites::RTAS_VIEWS as usize],
    /// The used-resource entries read through tables.
    pub(crate) table_used: Vec<larp_shader::UsedResource>,
    /// The tables whose user-data dword the stage reads or whose entries it
    /// names, by root parameter in order.
    pub(crate) tables: Vec<TablePlan>,
}

/// One table of a [`Plan`].
pub(crate) struct TablePlan {
    pub(crate) slot: u8,
    /// Its used-resource entries.
    pub(crate) used: Vec<larp_shader::UsedResource>,
    /// The kind the stage names entry k as (its first used-resource entry
    /// there), for k up to the highest entry it names.
    pub(crate) named: Vec<Option<larp_shader::ResourceType>>,
    /// The entries it names, a bit each (entry k: bit k % 64 of word
    /// k / 64): what a bind tests a list's owed entries against.
    pub(crate) named_bits: Vec<u64>,
    /// The views it picks by a root constant (`root_indexed_views`).
    pub(crate) indexed: Vec<larp_shader::resource::RootIndexedView>,
    /// The entries the shader moves halves through (`half_views`), in order,
    /// each once; and their dwords as the shader gives them.
    pub(crate) halves: Vec<u32>,
    pub(crate) half_dwords: Vec<u32>,
    /// The entries whose dword the shader takes as a view's slot alone
    /// (`slot_views`), as bits (entry k is bit k % 64 of word k / 64);
    /// `every_slot`: every entry of the table. At the others a buffer
    /// view's bytes may be named by their place.
    pub(crate) slot_bits: Vec<u64>,
    pub(crate) every_slot: bool,
    /// The constant views in the table the shader reads (`constant_reads`):
    /// dword of the view, end of its reads at fixed offsets, reads at
    /// computed ones. Diagnostics builds.
    #[cfg(feature = "diagnostics")]
    pub(crate) constant_reads: Vec<(u32, u32, u32)>,
}

impl Plan {
    fn of(t: &Translated) -> Plan {
        use larp_shader::RootType;
        use larp_shader::emit::{SLOT_MEMORY, SLOT_TABLES, USER_VIEW_BIAS, sites};
        let host = &t.host;
        let mut biased = [0u64; 4];
        for u in host.user_data.iter().filter(|u| u.root == RootType::Other(USER_VIEW_BIAS)) {
            biased[usize::from(u.slot / 64)] |= 1 << (u.slot % 64);
        }
        let mut structure_user = [None; sites::RTAS_VIEWS as usize];
        for (k, user) in structure_user.iter_mut().enumerate() {
            *user = host
                .user_data
                .iter()
                .find(|u| u.root == RootType::Other(sites::USER_RTAS + k as u32))
                .map(|u| (u.slot, u.dword));
        }
        let table_used: Vec<_> = t.used.iter().filter(|u| u.root == RootType::Table).copied().collect();
        let mut slots: Vec<u8> = host
            .user_data
            .iter()
            .filter(|u| u.root == RootType::Table)
            .map(|u| u.slot)
            .chain(table_used.iter().map(|u| u.slot))
            .collect();
        slots.sort_unstable();
        slots.dedup();
        let tables = slots
            .into_iter()
            .map(|slot| {
                let used: Vec<_> = table_used.iter().filter(|u| u.slot == slot).copied().collect();
                let mut named = Vec::new();
                for u in &used {
                    let k = (u.table_offset_dwords / 8) as usize;
                    if named.len() <= k {
                        named.resize(k + 1, None);
                    }
                    named[k].get_or_insert(u.kind);
                }
                let mut named_bits = vec![0u64; named.len().div_ceil(64)];
                for (k, _) in named.iter().enumerate().filter(|(_, kind)| kind.is_some()) {
                    named_bits[k / 64] |= 1 << (k % 64);
                }
                let half_dwords: Vec<u32> = host.half_views.iter().filter(|h| h.0 == slot).map(|h| h.1).collect();
                let mut halves: Vec<u32> = half_dwords.iter().map(|d| d / 8).collect();
                halves.sort_unstable();
                halves.dedup();
                TablePlan {
                    slot,
                    used,
                    named,
                    named_bits,
                    indexed: host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect(),
                    halves,
                    half_dwords,
                    slot_bits: {
                        let mut bits = Vec::new();
                        for v in host.slot_views.iter().filter(|v| v.0 == slot && v.1 != larp_shader::emit::EVERY_ENTRY) {
                            let at = v.1 as usize / 64;
                            if bits.len() <= at {
                                bits.resize(at + 1, 0u64);
                            }
                            bits[at] |= 1 << (v.1 % 64);
                        }
                        bits
                    },
                    every_slot: host.slot_views.contains(&(slot, larp_shader::emit::EVERY_ENTRY)),
                    #[cfg(feature = "diagnostics")]
                    constant_reads: host
                        .constant_reads
                        .iter()
                        .filter(|r| r.0 == slot)
                        .map(|&(_, dword, end, computed)| (dword, end, computed))
                        .collect(),
                }
            })
            .collect();
        Plan {
            lists: host.root_srvs.contains(&SLOT_TABLES),
            memory: host.root_srvs.contains(&SLOT_MEMORY),
            structures: host.root_srvs.iter().any(|&s| sites::is_rtas_slot(s)),
            biased,
            structure_user,
            table_used,
            tables,
        }
    }

    /// Whether the shader adds the early bytes of root SRV `slot`'s raw view.
    pub(crate) fn biased(&self, slot: u8) -> bool {
        self.biased[usize::from(slot / 64)] & 1 << (slot % 64) != 0
    }
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        if self.quad {
            self.shader.quad_translated()
        } else if self.depth_only {
            self.shader.mesh_depth_translated()
        } else if self.unreplaced {
            self.shader.unreplaced_translated()
        } else {
            self.shader.translated()
        }
        .expect("host pipelines are made from translated shaders")
    }
}

/// Parses `LARP_MESH_DEPTH_ONLY` (default ON; `0`/`off`/`false`/`no` disables).
fn parse_mesh_depth_only_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn mesh_depth_only_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_mesh_depth_only_enabled(std::env::var("LARP_MESH_DEPTH_ONLY").ok().as_deref());
        if !on {
            tracing::info!("pipelines: MeshDepthOnly depth-only mesh variant disabled (LARP_MESH_DEPTH_ONLY=0)");
        }
        on
    })
}

#[inline]
fn should_use_mesh_depth_only_with(
    enabled: bool,
    has_mesh: bool,
    has_pixel: bool,
    has_quad_stage: bool,
    mesh_replaced: bool,
) -> bool {
    enabled && has_mesh && !has_pixel && !has_quad_stage && !mesh_replaced
}

/// Whether a graphics pipeline should select [`larp_shader::emit::TranslateVariant::MeshDepthOnly`]
/// for its mesh stage: requires `LARP_MESH_DEPTH_ONLY` enabled (default ON), a mesh shader,
/// no pixel shader, no synthetic quad-mask pixel stage, and an unreplaced mesh translation.
#[inline]
fn should_use_mesh_depth_only(
    has_mesh: bool,
    has_pixel: bool,
    has_quad_stage: bool,
    mesh_replaced: bool,
) -> bool {
    should_use_mesh_depth_only_with(
        mesh_depth_only_enabled(),
        has_mesh,
        has_pixel,
        has_quad_stage,
        mesh_replaced,
    )
}

pub(crate) struct HostPipeline {
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    /// Pre-cast `IUnknown` handles so `State::bind` skips COM `QueryInterface` per switch
    /// (GPL-3.0-or-later, ported from Project-Kovak / upstream #4234).
    pub(crate) pso_unk: Option<windows::core::IUnknown>,
    pub(crate) root_unk: Option<windows::core::IUnknown>,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// How a `RECTANGLES` (`TOPO(19)`) pipeline completes its console rectangles.
    pub(crate) rects: RectMode,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: String,
    /// Its depth, stencil, cull and blend state in short, for the frame
    /// listing (empty for compute).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(crate) state: String,
    /// The title's sample count and sample mask for it (1 and all enabled for
    /// compute): what the quad sample mask is compared with
    /// (`crate::draw::State::quad_class`).
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// A quad mask variant (`super::quad_pipeline`) of a title pipeline with
    /// no pixel stage, which it was given (`super::quad_mask_stage`).
    pub(crate) quad_stage: bool,
    /// What the card's time spent in it goes under (`crate::cardzones::pipeline`): made at its
    /// first mark and kept for the run.
    pub(crate) card_name: std::sync::OnceLock<&'static str>,
}

/// How [`with_rect_fallback`] ended.
#[derive(Debug)]
enum Fallback<T> {
    /// Made, with the rectangle geometry stage if the `bool`.
    Made(T, bool),
    /// Its blob is on disk: not made now (`super::blobs::unless_on_disk`),
    /// and not refused.
    PassedOver,
    /// The host refused it.
    Refused(windows::core::Error),
}

/// A graphics pipeline by `make(with_gs)`: with the rectangle geometry
/// stage if `gs`, once more without it (after `retrying`) if the host
/// refused that. A creation `passed_over` says was passed over, the first
/// or the one without the geometry stage, is neither tried again nor
/// refused.
fn with_rect_fallback<T>(
    gs: bool,
    mut make: impl FnMut(bool) -> windows::core::Result<T>,
    passed_over: impl Fn() -> bool,
    retrying: impl FnOnce(),
) -> Fallback<T> {
    let made = make(gs);
    if made.is_err() && passed_over() {
        return Fallback::PassedOver;
    }
    let (made, gs) = match made {
        Err(_) if gs => {
            retrying();
            (make(false), false)
        }
        made => (made, gs),
    };
    match made {
        Ok(pso) => Fallback::Made(pso, gs),
        Err(_) if passed_over() => Fallback::PassedOver,
        Err(e) => Fallback::Refused(e),
    }
}

/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "host pipeline: none for this pipeline, {reason}");
    }
    None
}

impl HostPipeline {
    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader. With `quad`, the quad mask
    /// variant of the graphics one (`super::quad_pipeline`).
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>, quad: bool) -> Option<HostPipeline> {
        let _zone = larp_tracy::zone!("host pipeline", "{shaders:?}");
        // For the report when the host device is removed: what this thread
        // has on disk from here on.
        super::blobs::label(format!("{shaders:?}"));
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        if quad && compute.is_some() {
            return refuse("a quad mask variant of a compute pipeline", shaders);
        }
        // The variant's pixel stage where the pipeline has none.
        let quad_stage = match (quad, find("pixel"), mesh.or(find("vertex"))) {
            (true, None, Some(first)) => Some(super::quad_mask_stage(first)?),
            _ => None,
        };
        // Depth-only / shadow-only mesh pipeline (no pixel stage, no synthetic
        // quad pixel stage, and mesh shader is not replaced): strip non-system
        // vertex/primitive attributes when the depth-only variant translates.
        let mesh_depth_only = mesh.is_some_and(|ms| {
            ms.translated().is_some_and(|t| {
                should_use_mesh_depth_only(true, find("pixel").is_some(), quad_stage.is_some(), t.replaced)
            }) && ms.mesh_depth_translated().is_some()
        });
        use larp_shader::emit::TranslateVariant;
        // Each stage, and its translation variant (Normal, QuadMasked, or MeshDepthOnly).
        let mut stages: Vec<(Arc<Shader>, D3D12_SHADER_VISIBILITY, TranslateVariant)> =
            if let Some(cs) = compute {
                vec![(Arc::clone(cs), D3D12_SHADER_VISIBILITY_ALL, TranslateVariant::Normal)]
            } else {
                let first = match (mesh, find("vertex")) {
                    (Some(ms), _) => (
                        Arc::clone(ms),
                        D3D12_SHADER_VISIBILITY_MESH,
                        if mesh_depth_only {
                            TranslateVariant::MeshDepthOnly
                        } else {
                            TranslateVariant::Normal
                        },
                    ),
                    (None, Some(vs)) => {
                        (Arc::clone(vs), D3D12_SHADER_VISIBILITY_VERTEX, TranslateVariant::Normal)
                    }
                    (None, None) => return refuse("no vertex or mesh shader", shaders),
                };
                let mut stages = vec![first];
                let ps_variant = if quad {
                    TranslateVariant::QuadMasked
                } else {
                    TranslateVariant::Normal
                };
                stages.extend(
                    find("pixel").map(|ps| (Arc::clone(ps), D3D12_SHADER_VISIBILITY_PIXEL, ps_variant)),
                );
                stages.extend(
                    quad_stage
                        .as_ref()
                        .map(|ps| (Arc::clone(ps), D3D12_SHADER_VISIBILITY_PIXEL, TranslateVariant::Normal)),
                );
                stages
            };
        if mesh.is_some() && !host()?.mesh_shaders() {
            return refuse("the host GPU has no mesh shaders (or no shader model 6.6)", shaders);
        }
        // Mesh output pruning (`LARP_MESH_OUTPUT_PRUNE`): if a mesh shader's
        // output payload exceeds D3D12's 32 KiB limit, re-translate the MS+PS
        // pair without arbitrary-semantic outputs that the PS never reads.
        let mut active_prune = None;
        if mesh.is_some()
            && !mesh_depth_only
            && quad_stage.is_none()
            && stages.len() == 2
            && stages[1].1 == D3D12_SHADER_VISIBILITY_PIXEL
            && let Some((pruned_ms, pruned_ps, prune)) =
                mesh_prune::pair(&stages[0].0, &stages[1].0, quad)
        {
            stages[0].0 = pruned_ms;
            stages[1].0 = pruned_ps;
            active_prune = Some(prune);
        }
        // FP16 export clamping (`LARP_FP16_EXPORT_CLAMP`): clamp pixel shader
        // color exports targeting 16-bit float / R11G11B10 / R9G9B9E5 render
        // targets to finite half range (preventing NaN/Inf bloom fireflies).
        if quad_stage.is_none()
            && let Some(g) = g
        {
            let mask = fp16_exports::targets(g);
            if mask != 0
                && let Some((ps_slot, _, ps_variant)) = stages
                    .iter_mut()
                    .find(|(_, v, _)| *v == D3D12_SHADER_VISIBILITY_PIXEL)
            {
                let is_quad = *ps_variant == TranslateVariant::QuadMasked;
                if let Some(clamped_ps) =
                    fp16_exports::variant(&*ps_slot, mask, is_quad, active_prune.as_ref())
                {
                    *ps_slot = clamped_ps;
                }
            }
        }
        fn translation(s: &Shader, variant: TranslateVariant, unreplaced: bool) -> Option<&Translated> {
            if unreplaced {
                s.unreplaced_translated()
            } else {
                match variant {
                    TranslateVariant::Normal => s.translated(),
                    TranslateVariant::QuadMasked => s.quad_translated(),
                    TranslateVariant::MeshDepthOnly => s.mesh_depth_translated(),
                }
            }
        }
        let mut dxils: Vec<Option<Arc<[u8]>>> = Vec::with_capacity(stages.len());
        for (s, _, variant) in &stages {
            translation(s, *variant, false)?;
            dxils.push(Some(s.dxil_bytes(*variant, false)?));
        }
        let rect_plan = if compute.is_none() && mesh.is_none() {
            match stages.first() {
                Some((vs_shader, _, vs_variant)) => {
                    let vs_t = translation(vs_shader, *vs_variant, false)?;
                    let ps_dxil = dxils.get(1).and_then(|o| o.as_deref());
                    resolve_zero_gs_rect_plan(
                        g.map(|g| g.topology.0),
                        &vs_shader.hash,
                        vs_t.replaced,
                        dxils[0].as_deref().unwrap_or(&[]),
                        ps_dxil,
                    )
                }
                None => ZeroGsRectPlan::Standard,
            }
        } else {
            ZeroGsRectPlan::Standard
        };
        let zero_gs_rect = rect_plan == ZeroGsRectPlan::ExpandTriangles;
        let vs_unreplaced = rect_plan == ZeroGsRectPlan::FallbackUnreplacedVs;
        if vs_unreplaced {
            let Some((vs_shader, _, _)) = stages.first() else {
                return None;
            };
            if vs_shader.unreplaced_translated().is_none() {
                return refuse(
                    "zero-GS rectangle replacement incompatible with pipeline and unreplaced translation unavailable",
                    shaders,
                );
            }
            dxils[0] = Some(vs_shader.dxil_bytes(TranslateVariant::Normal, true)?);
            tracing::debug!(
                ?shaders,
                topology = g.map(|g| g.topology.0),
                "host pipeline: zero-GS rectangle replacement ineligible, using unreplaced translated VS"
            );
        }
        let host = host()?;
        // The adapter does not change for the process: ask DXGI once, not
        // once per pipeline.
        static IS_AMD: OnceLock<bool> = OnceLock::new();
        let is_amd = *IS_AMD.get_or_init(|| host.is_amd());

        // The root signature the translated shaders' bindings define.
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        // The ranges table parameters point at, alive until the root
        // signature is made.
        let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
        let mut samplers = Vec::new();
        let mut bound = Vec::new();
        // Where the driver keeps the static samplers (`super::samplers`).
        let mut places = Vec::new();
        // On AMD, place every stage's user-data root constants ahead of all
        // root views so hot per-draw constants stay in the first user-data
        // SGPRs instead of spilling behind another stage's descriptors.
        let user_data = if constants_first(is_amd) {
            let wanted = stages
                .iter()
                .enumerate()
                .map(|(k, (shader, visibility, variant))| {
                    Some((
                        translation(shader, *variant, k == 0 && vs_unreplaced)?
                            .host
                            .user_data_dwords(),
                        *visibility,
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            hoist_user_data(&mut params, &wanted)
        } else {
            vec![None; stages.len()]
        };
        for (k, (shader, visibility, variant)) in stages.iter().enumerate() {
            let visibility = *visibility;
            let variant = *variant;
            let unreplaced = k == 0 && vs_unreplaced;
            let translated = translation(shader, variant, unreplaced)?;
            let t = &translated.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: user_data[k],
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                walks_listed: !t.root_srvs.iter().any(|&s| larp_shader::emit::sites::is_rtas_slot(s))
                    && u64::from_str_radix(&shader.hash, 16).is_ok_and(larp_shader::emit::sites::listed),
                heap_structures: crate::shader_replace::heap_structures(&shader.hash),
                quad: variant == TranslateVariant::QuadMasked,
                depth_only: variant == TranslateVariant::MeshDepthOnly,
                unreplaced,
                plan: Plan::of(translated),
            };
            let dwords = t.user_data_dwords();
            if dwords > 0 && stage.user_data.is_none() {
                stage.user_data = Some((params.len() as u32, dwords));
                params.push(user_data_param(dwords, visibility));
            }
            for (slots, kind, out) in [
                (
                    &t.root_cbvs,
                    D3D12_ROOT_PARAMETER_TYPE_CBV,
                    &mut stage.root_cbvs,
                ),
                (
                    &t.root_srvs,
                    D3D12_ROOT_PARAMETER_TYPE_SRV,
                    &mut stage.root_srvs,
                ),
                (
                    &t.root_uavs,
                    D3D12_ROOT_PARAMETER_TYPE_UAV,
                    &mut stage.root_uavs,
                ),
            ] {
                for &slot in slots {
                    let uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
                    // A one-view table: the title's root UAVs, a view of
                    // the buffer's host copy whose size bounds the shader's
                    // writes, and our table lists (`SLOT_TABLES`), which the
                    // view of the scratch chunk bounds. Everything else is a
                    // root descriptor: the title's root SRVs and constant
                    // views, at their bytes in the host copy
                    // (`crate::draw`), and ours (the tables of strides and
                    // of raw view shifts, the directory of title memory by
                    // address and its fault notes, ray tracing's).
                    let tabled = if uav {
                        !(slot == larp_shader::emit::SLOT_FAULTS
                            || slot == larp_shader::emit::sites::SLOT_RT_COUNTS
                            || crate::rt::is_positions_slot(slot))
                    } else {
                        kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == larp_shader::emit::SLOT_TABLES
                    };
                    if tabled {
                        ranges.push(Box::new(D3D12_DESCRIPTOR_RANGE1 {
                            RangeType: if uav {
                                D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                            } else {
                                D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                            },
                            NumDescriptors: 1,
                            BaseShaderRegister: u32::from(slot),
                            RegisterSpace: ROOT_CBV_SPACE,
                            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                                | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                            OffsetInDescriptorsFromTableStart: 0,
                        }));
                        let range: *const D3D12_DESCRIPTOR_RANGE1 = &**ranges.last()?;
                        out.push((slot, params.len() as u32));
                        params.push(D3D12_ROOT_PARAMETER1 {
                            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                    NumDescriptorRanges: 1,
                                    pDescriptorRanges: range,
                                },
                            },
                            ShaderVisibility: visibility,
                        });
                        continue;
                    }
                    out.push((slot, params.len() as u32));
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: root_descriptor_flags(kind, slot),
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
            }
            places.extend(super::samplers::places(&host.device, &t.static_samplers));
            for (n, s) in t.static_samplers.iter().enumerate() {
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(s.filter as i32),
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                    MipLODBias: s.mip_lod_bias,
                    MaxAnisotropy: s.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                    MinLOD: s.min_lod,
                    MaxLOD: s.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: SAMPLER_SPACE,
                    ShaderVisibility: visibility,
                });
            }
            bound.push(stage);
        }
        if is_amd {
            note_root_cost(&params);
        }
        let deny = if !deny_unused_stages(is_amd) {
            D3D12_ROOT_SIGNATURE_FLAG_NONE
        } else {
            let has_pixel = stages
                .iter()
                .any(|(_, v, _)| *v == D3D12_SHADER_VISIBILITY_PIXEL);
            let rect_gs_possible = g.is_some_and(|s| s.topology.0 == RECTANGLES) && !zero_gs_rect;
            denied_stages_for(compute.is_some(), mesh.is_some(), has_pixel, rect_gs_possible)
        };
        let allow_input_layout = compute.is_none() && !zero_gs_rect;
        let (root, mut root_blob) = match root_signature(&host.device, &params, &samplers, allow_input_layout, deny) {
            Ok(root) => root,
            Err(e) => {
                tracing::warn!(error = %e, ?shaders, "host root signature: refused");
                return None;
            }
        };
        // Only names the cached blobs from here on.
        root_blob.extend(places);
        let code = |i: usize| {
            dxils.get(i).and_then(|o| o.as_deref()).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |b| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: b.as_ptr().cast(),
                    BytecodeLength: b.len(),
                },
            )
        };
        // The same code as bytes for the pipeline's name on disk, borrowed from
        // the `Arc<[u8]>` kept alive across creation (`LARP_SHED_DXIL`).
        let dxil = |i: usize| code_slice(dxils.get(i).and_then(|o| o.as_deref()));
        if compute.is_some() {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::blobs::name("compute", &root_blob, &[dxil(0)], "");
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let made = super::blobs::pipeline(
                &name,
                "compute",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                |attempt| unsafe {
                    let desc = with_cached(&desc, attempt.cached, |d, c| d.CachedPSO = c);
                    attempt.create(larp_shader::emit::host::PipelineDesc::Compute(&host.device, &desc))
                },
            );
            let pso = match made {
                Ok(pso) => pso,
                Err(_) if super::blobs::passed_over() => return None,
                Err(e) => {
                    let Some(other) = wave_pin::again(&stages[0].0, dxil(0), &host.device, &e) else {
                        tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                        host.log_messages();
                        return None;
                    };
                    let retry_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        // SAFETY: a borrowed pointer the description never releases.
                        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: other.dxil.as_ptr().cast(),
                            BytecodeLength: other.dxil.len(),
                        },
                        ..Default::default()
                    };
                    let retry_name = super::blobs::name("compute", &root_blob, &[other.dxil.as_slice()], "");
                    let retry_made = super::blobs::pipeline(
                        &retry_name,
                        "compute",
                        // SAFETY: `retry_desc` and `other.dxil` outlive the call.
                        |attempt| unsafe {
                            let desc = with_cached(&retry_desc, attempt.cached, |d, c| d.CachedPSO = c);
                            attempt.create(larp_shader::emit::host::PipelineDesc::Compute(&host.device, &desc))
                        },
                    );
                    if retry_made.is_err() && super::blobs::passed_over() {
                        return None;
                    }
                    let Some(pso) = wave_pin::made(&stages[0].0, retry_made) else {
                        host.log_messages();
                        return None;
                    };
                    pso
                }
            };
            tracing::trace!(?shaders, "host pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            use windows::core::Interface;
            let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
            let root_unk = root.cast::<windows::core::IUnknown>().ok();
            return Some(HostPipeline {
                compute: true,
                mesh: false,
                pso,
                root,
                pso_unk,
                root_unk,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                state: String::new(),
                samples: 1,
                sample_mask: u32::MAX,
                quad_stage: false,
                card_name: std::sync::OnceLock::new(),
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let depth_bounds = if g.depth_bounds {
            if host.depth_bounds() {
                true
            } else {
                static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    tracing::warn!(
                        "depth bounds test: a pipeline enables it and the host GPU does not support it, its draws pass \
                         at every depth"
                    );
                }
                false
            }
        } else {
            false
        };
        // The variant's sample mask: all enabled, the quad mask in its place.
        let sample_mask = if quad { u32::MAX } else { g.sample_mask };
        let state = if quad { format!("{} quad mask", g.describe()) } else { g.describe() };
        if mesh.is_some() {
            // "triangles": the stream names its topology (`mesh_pipeline`).
            let name = super::blobs::name("mesh triangles", &root_blob, &[dxil(0), dxil(1)], &state);
            // Before the host compiles it: a crash in the driver's compiler
            // leaves this line without the "made" line after it.
            tracing::trace!(?shaders, "host pipeline: creating");
            let pso = match mesh_pipeline(&host.device, &root, code(0), code(1), g, sample_mask, depth_bounds, &name) {
                Ok(pso) => pso,
                // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
                Err(_) if super::blobs::passed_over() => return None,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host mesh pipeline: refused");
                    host.log_messages();
                    return None;
                }
            };
            tracing::trace!(?shaders, "host mesh pipeline: made");
            crate::host::name(&pso, || format!("{shaders:?}"));
            use windows::core::Interface;
            let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
            let root_unk = root.cast::<windows::core::IUnknown>().ok();
            return Some(HostPipeline {
                compute: false,
                mesh: true,
                pso,
                root,
                pso_unk,
                root_unk,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rects: RectMode::None,
                state: String::new(),
                samples: g.samples.Count.max(1),
                sample_mask: g.sample_mask,
                quad_stage: quad_stage.is_some(),
                card_name: std::sync::OnceLock::new(),
            });
        }

        // A pipeline the title makes for rectangles gets a geometry stage
        // that completes each one from the three vertices the vertex
        // shader made — unless a zero-GS vertex replacement is active and
        // expands each rectangle directly into two CCW triangles (`3 -> 6`
        // vertices), eliminating GS overhead.
        let mut rect_gs = None;
        if g.topology.0 == RECTANGLES && !zero_gs_rect {
            let ps_dxil = dxils.get(1).and_then(|o| o.as_deref());
            let vs_dxil = dxils[0].as_deref()?;
            match larp_shader::emit::rect_list_gs(vs_dxil, ps_dxil) {
                Ok(gs) => rect_gs = Some(gs),
                Err(e) => tracing::warn!(error = %e, ?shaders, "rectangle geometry stage: not made, the draws fall back"),
            }
        } else if zero_gs_rect {
            tracing::debug!(?shaders, "host pipeline: zero-GS TOPO(19) rectangle expansion active");
        }
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(0),
            PS: code(1),
            GS: rect_gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: sample_mask,
            RasterizerState: g.host_rasterizer(),
            DepthStencilState: g.depth,
            InputLayout: if zero_gs_rect {
                D3D12_INPUT_LAYOUT_DESC::default()
            } else {
                D3D12_INPUT_LAYOUT_DESC {
                    pInputElementDescs: g.inputs.as_ptr(),
                    NumElements: g.inputs.len() as u32,
                }
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        // A pipeline with the geometry stage or zero-GS rectangle expansion
        // has a name of its own on disk; the others keep theirs.
        let name = |gs: Option<&Vec<u8>>| match gs {
            Some(gs) => super::blobs::name("graphics rectangles", &root_blob, &[dxil(0), dxil(1), &gs[..]], &state),
            None if zero_gs_rect => {
                super::blobs::name("graphics rectangles zero-gs", &root_blob, &[dxil(0), dxil(1)], &state)
            }
            None => super::blobs::name("graphics", &root_blob, &[dxil(0), dxil(1)], &state),
        };
        let make = |desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC, name: &str| {
            if depth_bounds {
                return graphics_depth_bounds_pipeline(&host.device, &root, desc, g.depth1(), name);
            }
            super::blobs::pipeline(
                name,
                "graphics",
                // SAFETY: the description points at live data; the cached
                // blob outlives the call.
                |attempt| unsafe {
                    let desc = with_cached(desc, attempt.cached, |d, c| d.CachedPSO = c);
                    attempt.create(larp_shader::emit::host::PipelineDesc::Graphics(&host.device, &desc))
                },
            )
        };
        // Before the host compiles it: a crash in the driver's compiler
        // leaves this line without the "made" line after it.
        tracing::trace!(?shaders, "host pipeline: creating");
        let made = with_rect_fallback(
            rect_gs.is_some(),
            |with_gs| {
                if !with_gs {
                    desc.GS = D3D12_SHADER_BYTECODE::default();
                }
                make(&desc, &name(rect_gs.as_ref().filter(|_| with_gs)))
            },
            super::blobs::passed_over,
            || {
                tracing::warn!(?shaders, "host pipeline: refused with the rectangle geometry stage, made again without it");
                host.log_messages();
            },
        );
        let pso = match made {
            Fallback::Made(pso, with_gs) => {
                if !with_gs {
                    rect_gs = None;
                }
                pso
            }
            // Its blob is on disk: not made now (`super::blobs::unless_on_disk`).
            Fallback::PassedOver => return None,
            Fallback::Refused(e) => {
                tracing::warn!(error = %e, ?shaders, "host pipeline: refused");
                host.log_messages();
                return None;
            }
        };
        tracing::trace!(?shaders, "host pipeline: made");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::trace!(
            ?shaders,
            depth = ?g.depth,
            depth_bounds,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host pipeline: graphics state"
        );
        use windows::core::Interface;
        let pso_unk = pso.cast::<windows::core::IUnknown>().ok();
        let root_unk = root.cast::<windows::core::IUnknown>().ok();
        Some(HostPipeline {
            compute: false,
            mesh: false,
            pso,
            root,
            pso_unk,
            root_unk,
            stages: bound,
            name: format!("{shaders:?}"),
            slots: if zero_gs_rect { 0 } else { g.slots() },
            inputs: if zero_gs_rect { Vec::new() } else { g.elements() },
            rects: if zero_gs_rect {
                RectMode::ExpandTriangles
            } else if rect_gs.is_some() {
                RectMode::GeometryShader
            } else {
                RectMode::None
            },
            samples: g.samples.Count.max(1),
            sample_mask: g.sample_mask,
            quad_stage: quad_stage.is_some(),
            card_name: std::sync::OnceLock::new(),
            state: {
                let (d, r, b) = (&g.depth, &g.rasterizer, &g.blend.RenderTarget[0]);
                let face = |f: &D3D12_DEPTH_STENCILOP_DESC| {
                    format!(
                        "fail {} depth-fail {} pass {} func {}",
                        f.StencilFailOp.0, f.StencilDepthFailOp.0, f.StencilPassOp.0, f.StencilFunc.0
                    )
                };
                let bounds = if depth_bounds { " bounds true" } else { "" };
                format!(
                    "depth {} write {} func {}{bounds}; stencil {} read {:#x} write {:#x} front [{}] back [{}]; cull {} front-ccw {}; blend {} src {} dst {} op {} mask {:#x}",
                    d.DepthEnable.as_bool(),
                    d.DepthWriteMask.0,
                    d.DepthFunc.0,
                    d.StencilEnable.as_bool(),
                    d.StencilReadMask,
                    d.StencilWriteMask,
                    face(&d.FrontFace),
                    face(&d.BackFace),
                    r.CullMode.0,
                    r.FrontCounterClockwise.as_bool(),
                    b.BlendEnable.as_bool(),
                    b.SrcBlend.0,
                    b.DestBlend.0,
                    b.BlendOp.0,
                    b.RenderTargetWriteMask
                )
            },
        })
    }
}

/// The host's cached pipeline in `cached` (none: an empty one), as a
/// description or a stream gives it at creation (`pipeline::blobs`).
fn cached_pso(cached: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    cached.map_or(D3D12_CACHED_PIPELINE_STATE::default(), |bytes| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: bytes.as_ptr().cast(),
        CachedBlobSizeInBytes: bytes.len(),
    })
}

/// A copy of `desc` with `cached` set in it by `set` (`pipeline::blobs`).
/// Bit for bit, and never dropped: the description's root signature is a
/// borrowed pointer that neither copy releases.
fn with_cached<D>(
    desc: &D,
    cached: Option<&[u8]>,
    set: impl FnOnce(&mut D, D3D12_CACHED_PIPELINE_STATE),
) -> std::mem::ManuallyDrop<D> {
    // SAFETY: a plain description; the copy is never dropped (above).
    let mut copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(desc) });
    set(&mut copy, cached_pso(cached));
    copy
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

fn stream_pipeline<S>(
    device: &ID3D12Device,
    stream: &mut S,
    name: &str,
    kind: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    /// The stream with a cached pipeline after its subobjects
    /// (`pipeline::blobs`).
    #[repr(C)]
    struct Cached<S> {
        stream: std::mem::ManuallyDrop<S>,
        cached: Sub<D3D12_CACHED_PIPELINE_STATE>,
    }
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of::<S>(),
        pPipelineStateSubobjectStream: std::ptr::from_mut(stream).cast(),
    };
    let cast;
    let device = match device2(device) {
        Some(device) => device,
        None => {
            cast = device.cast::<ID3D12Device2>()?;
            &cast
        }
    };
    super::blobs::pipeline(
        name,
        kind,
        |attempt| match attempt.cached {
            // SAFETY: the stream holds whole subobjects pointing at live data.
            None => unsafe {
                attempt.create(larp_shader::emit::host::PipelineDesc::Stream(device, &desc))
            },
            Some(_) => {
                let mut with = Cached {
                    // SAFETY: subobjects of plain data and borrowed
                    // pointers, copied bit for bit and never dropped.
                    stream: std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&*stream) }),
                    cached: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO, cached_pso(attempt.cached)),
                };
                let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of::<Cached<S>>(),
                    pPipelineStateSubobjectStream: std::ptr::from_mut(&mut with).cast(),
                };
                // SAFETY: as above; the cached blob outlives the call.
                unsafe {
                    attempt.create(larp_shader::emit::host::PipelineDesc::Stream(device, &desc))
                }
            }
        },
    )
}

/// The host device's `ID3D12Device2`, asked of it once rather than at each
/// stream pipeline (mesh pipelines and those with the depth bounds test).
/// Shared between threads: D3D12 devices are free-threaded (as `make`'s
/// `Pending` relies on), and the binding marks the interface `Send + Sync`.
struct Device2(ID3D12Device2);

/// The `ID3D12Device2` of `device` if it is the device the first stream
/// pipeline was made on and has one; `None` for any other (a test's second
/// device), whose caller asks it afresh. The kept interface holds a
/// reference on that device, so its address is never reused by another.
fn device2(device: &ID3D12Device) -> Option<&'static ID3D12Device2> {
    use windows::core::Interface;
    static DEVICE2: OnceLock<(usize, Option<Device2>)> = OnceLock::new();
    let raw = device.as_raw() as usize;
    let (saved, device2) = DEVICE2.get_or_init(|| (raw, device.cast::<ID3D12Device2>().ok().map(Device2)));
    if *saved == raw { device2.as_ref().map(|d| &d.0) } else { None }
}

/// A graphics pipeline enabling the depth bounds test: `D3D12_GRAPHICS_PIPELINE_STATE_DESC`
/// has no field for `DepthBoundsTestEnable`, so it is created and loaded as a
/// pipeline-state stream with `DEPTH_STENCIL1`.
fn graphics_depth_bounds_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    d: &D3D12_GRAPHICS_PIPELINE_STATE_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC1,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream {
        root: Sub<*mut std::ffi::c_void>,
        vs: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D3D12_DEPTH_STENCIL_DESC1>,
        input: Sub<D3D12_INPUT_LAYOUT_DESC>,
        strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    #[repr(C)]
    struct StreamGs {
        base: Stream,
        gs: Sub<D3D12_SHADER_BYTECODE>,
    }
    let targets = D3D12_RT_FORMAT_ARRAY {
        RTFormats: d.RTVFormats,
        NumRenderTargets: d.NumRenderTargets,
    };
    let base = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, d.VS),
        ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, d.PS),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, d.BlendState),
        mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, d.SampleMask),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, d.RasterizerState),
        depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
        input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, d.InputLayout),
        strip_cut: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, d.IBStripCutValue),
        topology: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, d.PrimitiveTopologyType),
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, d.DSVFormat),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, d.SampleDesc),
    };
    if d.GS.pShaderBytecode.is_null() {
        let mut stream = base;
        stream_pipeline(device, &mut stream, name, "graphics")
    } else {
        let mut stream = StreamGs {
            base,
            gs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS, d.GS),
        };
        stream_pipeline(device, &mut stream, name, "graphics")
    }
}

/// A mesh pipeline from the title's graphics state: the pipeline-state
/// stream form (no input layout).
///
/// The stream names a triangle topology, which D3D12 does not need for a
/// mesh shader but the debug layer wants to agree with the shader (1323).
/// The translation makes triangle mesh shaders only (`mesh_prologue`
/// refuses others).
fn mesh_pipeline(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    sample_mask: u32,
    depth_bounds: bool,
    name: &str,
) -> windows::core::Result<ID3D12PipelineState> {
    use windows::core::Interface;
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        ms: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
    }
    let build = |depth: Sub<_>| {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.host_rasterizer()),
            depth,
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    };
    if depth_bounds {
        let mut stream = Stream {
            root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
            ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, sample_mask),
            raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.host_rasterizer()),
            depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, g.depth1()),
            targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
            dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
            samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
            topology: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            ),
        };
        stream_pipeline(device, &mut stream, name, "mesh")
    } else {
        build(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth))
    }
}

/// The bytes of a stage's shader code (none for an absent stage): what
/// [`HostPipeline::new`] passes to `blobs::name`.
fn code_slice(bytes: Option<&[u8]>) -> &[u8] {
    bytes.unwrap_or(&[])
}

/// Root-descriptor flags for a non-tabled root parameter:
/// - Provably read-only layer metadata root SRVs (`SLOT_STRIDES`, `SLOT_SHIFTS`)
///   use `DATA_STATIC_WHILE_SET_AT_EXECUTE` (their entries cannot mutate while an
///   executing command list reads them without racing the descriptor heap itself),
///   letting drivers (notably AMD `amdxc64`) cache metadata loads in scalar cache
///   without volatile coherence overhead.
/// - Title root CBVs (`D3D12_ROOT_PARAMETER_TYPE_CBV`) stay `DATA_VOLATILE`
///   because 256B-aligned title CBVs can bind GPU-owned `shadow.buffer` memory
///   written by compute/copies while graphics root CBVs stay bound across `Sent`
///   deduplication.
/// - `SLOT_MEMORY` stays `DATA_VOLATILE` because `memory.rs` mutates the shared
///   CPU-mapped directory buffer concurrently while earlier lists run.
/// - Title root SRVs, ray-tracing TLAS SRVs (`SLOT_RTAS + k`), and all UAVs
///   stay `DATA_VOLATILE`.
fn root_descriptor_flags(
    kind: D3D12_ROOT_PARAMETER_TYPE,
    slot: u8,
) -> D3D12_ROOT_DESCRIPTOR_FLAGS {
    match kind {
        D3D12_ROOT_PARAMETER_TYPE_SRV
            if matches!(
                slot,
                larp_shader::emit::SLOT_STRIDES | larp_shader::emit::SLOT_SHIFTS
            ) =>
        {
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        }
        _ => D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
    }
}

fn user_data_param(dwords: u32, visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: USER_DATA_SPACE,
                Num32BitValues: dwords,
            },
        },
        ShaderVisibility: visibility,
    }
}

/// Pushes one user-data root constants parameter per stage of `stages`
/// (`(dwords, visibility)`, none where `dwords == 0`) onto `params`, before
/// any root view, and returns each stage's `(root index, dwords)`.
pub(crate) fn hoist_user_data(
    params: &mut Vec<D3D12_ROOT_PARAMETER1>,
    stages: &[(u32, D3D12_SHADER_VISIBILITY)],
) -> Vec<Option<(u32, u32)>> {
    stages
        .iter()
        .map(|&(dwords, visibility)| {
            (dwords > 0).then(|| {
                let at = params.len() as u32;
                params.push(user_data_param(dwords, visibility));
                (at, dwords)
            })
        })
        .collect()
}

/// Parses an environment switch that defaults ON (`0`/`off`/`false`/`no` disables).
pub(crate) fn parse_bool_default_on(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

/// `LARP_AMD_ROOTS` (default ON; `0`/`off`/`false`/`no` disables):
/// prioritizes 32-bit root constants at parameter index 0 on AMD (keeping hot
/// per-draw constants in the first user-data SGPRs) and denies absent stage
/// root access (including GS on non-rectangle / mesh / compute pipelines and
/// all graphics stages on compute pipelines).
fn amd_roots_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bool_default_on(std::env::var("LARP_AMD_ROOTS").ok().as_deref()))
}

/// On AMD (`is_amd()`), place every stage's user-data root constants ahead of
/// any stage's root views. Kill-switches `LARP_AMD_ROOTS=0` or
/// `LARP_ROOT_CONSTANTS_FIRST=0` disable this for comparison. Never enabled when `!is_amd`.
fn constants_first(is_amd: bool) -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    is_amd
        && amd_roots_enabled()
        && !*DISABLED.get_or_init(|| std::env::var_os("LARP_ROOT_CONSTANTS_FIRST").is_some_and(|v| v == "0"))
}

/// Set `D3D12_ROOT_SIGNATURE_FLAG_DENY_*_SHADER_ROOT_ACCESS` for stages absent
/// from the pipeline on both AMD and NVIDIA (so NVIDIA also benefits from
/// tighter driver root-argument binding). Kill-switches `LARP_AMD_ROOTS=0` or
/// `LARP_ROOT_DENY_UNUSED=0` disable this for comparison.
fn deny_unused_stages(_is_amd: bool) -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    amd_roots_enabled()
        && !*DISABLED.get_or_init(|| std::env::var_os("LARP_ROOT_DENY_UNUSED").is_some_and(|v| v == "0"))
}

/// Root dwords one AMD graphics stage can take before the driver spills the
/// rest of its root arguments to memory: an estimate of the user-data SGPRs
/// left after the ones the driver keeps for itself (heap bases, spill table
/// pointer), not a documented limit. It only drives the debug note in
/// `note_root_cost`.
const ROOT_DWORD_BUDGET: u32 = 13;

/// `(total_dwords, max_stage_dwords)` across `params` using D3D12 root cost
/// rules (constants = `Num32BitValues`, descriptor table = 1, root view = 2).
pub(crate) fn root_cost(params: &[D3D12_ROOT_PARAMETER1]) -> (u32, u32) {
    let mut total = 0u32;
    let mut all = 0u32;
    let mut vs = 0u32;
    let mut ms = 0u32;
    let mut ps = 0u32;
    for p in params {
        // SAFETY: `ParameterType` selects the active union field.
        let cost = unsafe {
            match p.ParameterType {
                D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => p.Anonymous.Constants.Num32BitValues,
                D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
                _ => 2,
            }
        };
        total += cost;
        match p.ShaderVisibility {
            D3D12_SHADER_VISIBILITY_ALL => all += cost,
            D3D12_SHADER_VISIBILITY_VERTEX => vs += cost,
            D3D12_SHADER_VISIBILITY_MESH => ms += cost,
            D3D12_SHADER_VISIBILITY_PIXEL => ps += cost,
            // Translated pipelines give geometry, hull, domain and
            // amplification no root parameter of their own, so the
            // per-stage maximum leaves them out; they still count in `total`.
            _ => {}
        }
    }
    let most = all + vs.max(ms).max(ps);
    (total, most)
}

fn note_root_cost(params: &[D3D12_ROOT_PARAMETER1]) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PIPELINES: AtomicU64 = AtomicU64::new(0);
    static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
    let n = PIPELINES.fetch_add(1, Ordering::Relaxed) + 1;
    let (total, most) = root_cost(params);
    if most > ROOT_DWORD_BUDGET {
        let over = OVER_BUDGET.fetch_add(1, Ordering::Relaxed) + 1;
        if over.is_power_of_two() {
            tracing::debug!(
                total_dwords = total,
                max_stage_dwords = most,
                budget = ROOT_DWORD_BUDGET,
                over_budget = over,
                pipelines = n,
                "amd root signature exceeds 13-dword user-data budget"
            );
        }
    }
}

/// The stages a graphics root signature denies root access to: those no
/// translated pipeline runs (hull, domain, amplification), plus any of vertex,
/// mesh, and pixel absent from `visible`. Geometry access is kept because
/// `rect_list_gs` may be attached after the root signature is created.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn denied_stages(visible: &[D3D12_SHADER_VISIBILITY]) -> D3D12_ROOT_SIGNATURE_FLAGS {
    let mut deny = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
    for (stage, flag) in [
        (D3D12_SHADER_VISIBILITY_VERTEX, D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_MESH, D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS),
        (D3D12_SHADER_VISIBILITY_PIXEL, D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS),
    ] {
        if !visible.contains(&stage) {
            deny |= flag;
        }
    }
    deny
}

/// Full absent-stage root-access denial (`LARP_AMD_ROOTS`):
/// denies hull, domain, and amplification always; vertex on compute or mesh;
/// mesh whenever `!mesh`; pixel whenever `!pixel`; and geometry whenever
/// `!rectangles || mesh || compute` (only actual `rect_list_gs` pipelines keep GS).
pub(crate) fn denied_stages_for(
    compute: bool,
    mesh: bool,
    pixel: bool,
    rectangles: bool,
) -> D3D12_ROOT_SIGNATURE_FLAGS {
    let mut deny = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;
    if compute || mesh {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS;
    }
    if !mesh {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS;
    }
    if !pixel {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS;
    }
    if !rectangles || mesh || compute {
        deny |= D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS;
    }
    deny
}

/// Builds a pipeline-local derived `Shader` (used by `mesh_prune` and
/// `fp16_exports`) whose `dxil` stays pinned in memory (`persisted_in_cache: false`)
/// so `shed_dxil` never evicts it and `dxil_bytes` serves it directly without
/// re-loading the base container's default variant.
fn derived_shader(
    base: &Shader,
    host_shader: larp_shader::emit::HostShader,
    base_t: &Translated,
    quad: bool,
) -> Arc<Shader> {
    let mut t = Translated {
        host: host_shader,
        used: base_t.used.clone(),
        stores: base_t.stores,
        stores_by_address: base_t.stores_by_address,
        stores_images: base_t.stores_images,
        threads: base_t.threads,
        replaced: false,
        persisted_in_cache: false,
        dxil: std::sync::Mutex::new(None),
    };
    t.store_dxil();
    let translated = OnceLock::new();
    let quad_slot = OnceLock::new();
    if quad {
        let _ = quad_slot.set(Some(t));
    } else {
        let _ = translated.set(Some(t));
    }
    Arc::new(Shader {
        stage: base.stage,
        hash: base.hash.clone(),
        cull: base.cull,
        container: Arc::clone(&base.container),
        translated,
        unreplaced: OnceLock::new(),
        quad: quad_slot,
        mesh_depth: OnceLock::new(),
    })
}

mod mesh_prune {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Mutex};

    use larp_shader::emit::{
        OutputPrune, TranslateVariant, inputs_unlinked, mesh_output_limit, mesh_output_prune,
        mesh_output_size, rows_differ, unread_outputs,
    };

    use super::{Shader, Translated, derived_shader};

    #[allow(dead_code)]
    pub(crate) static MESH_PRUNED: [AtomicU64; 3] = [
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ];

    type PairKey = (String, String, bool);
    type PairVal = Option<(Arc<Shader>, Arc<Shader>, Arc<OutputPrune>)>;

    static PAIRS: Mutex<Option<HashMap<PairKey, PairVal>>> = Mutex::new(None);

    pub(super) fn pair(
        ms: &Arc<Shader>,
        ps: &Arc<Shader>,
        quad: bool,
    ) -> Option<(Arc<Shader>, Arc<Shader>, Arc<OutputPrune>)> {
        if !mesh_output_prune() || ms.container.is_empty() || ps.container.is_empty() {
            return None;
        }
        let mt = ms.translated()?;
        let ps_variant = if quad {
            TranslateVariant::QuadMasked
        } else {
            TranslateVariant::Normal
        };
        let pt = if quad {
            ps.quad_translated()?
        } else {
            ps.translated()?
        };
        if mt.replaced || pt.replaced {
            return None;
        }
        let ms_dxil = ms.dxil_bytes(TranslateVariant::Normal, false)?;
        let before = mesh_output_size(&ms_dxil)?;
        if before <= mesh_output_limit() {
            return None;
        }
        let key = (ms.hash.clone(), ps.hash.clone(), quad);
        if let Some(cached) = PAIRS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|m| m.get(&key))
        {
            return cached.clone();
        }
        let ps_dxil = ps.dxil_bytes(ps_variant, false)?;
        let made = prune(ms, ps, mt, pt, &ms_dxil, &ps_dxil, quad, before);
        let mut pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        pairs
            .get_or_insert_with(HashMap::new)
            .entry(key)
            .or_insert(made)
            .clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn prune(
        ms: &Arc<Shader>,
        ps: &Arc<Shader>,
        mt: &Translated,
        pt: &Translated,
        ms_dxil: &[u8],
        ps_dxil: &[u8],
        quad: bool,
        before: u64,
    ) -> Option<(Arc<Shader>, Arc<Shader>, Arc<OutputPrune>)> {
        let kept = |why: &str| {
            MESH_PRUNED[2].fetch_add(1, Relaxed);
            tracing::warn!(
                mesh = %ms.hash,
                pixel = %ps.hash,
                bytes = before,
                "mesh outputs past D3D12's 32 KiB, the pair left as it was: {why}"
            );
            None
        };
        let Some(prune) = unread_outputs(&ms.container, ms_dxil, ps_dxil) else {
            return kept("its pixel program reads every output that may be left out");
        };
        let prune = Arc::new(prune);
        let Ok((new_ms_host, _)) = crate::shader_cache::host_shader_pruned(&ms.container, false, &prune) else {
            return kept("mesh translation without the outputs failed");
        };
        let Ok((new_ps_host, _)) = crate::shader_cache::host_shader_pruned(&ps.container, quad, &prune) else {
            return kept("pixel translation without the outputs failed");
        };
        if worse(ms_dxil, ps_dxil, &new_ms_host.dxil, &new_ps_host.dxil) {
            return kept("the pair without the outputs links worse");
        }
        let after = mesh_output_size(&new_ms_host.dxil).unwrap_or(u64::MAX);
        if after >= before {
            return kept("the outputs it may leave out are not in the mesh program's");
        }
        let fits = after <= mesh_output_limit();
        MESH_PRUNED[0].fetch_add(1, Relaxed);
        MESH_PRUNED[1].fetch_add(u64::from(fits), Relaxed);
        tracing::info!(
            mesh = %ms.hash,
            pixel = %ps.hash,
            before,
            after,
            fits,
            left_out = %prune.describe(),
            "mesh outputs past D3D12's 32 KiB: translated for this pixel program without the outputs it does not read"
        );
        let new_ms = derived_shader(ms, new_ms_host, mt, false);
        let new_ps = derived_shader(ps, new_ps_host, pt, quad);
        Some((new_ms, new_ps, prune))
    }

    fn worse(was_ms: &[u8], was_ps: &[u8], ms: &[u8], ps: &[u8]) -> bool {
        let unlinked = |m: &[u8], p: &[u8]| inputs_unlinked(m, p).unwrap_or(u32::MAX);
        rows_differ(ms, ps) > rows_differ(was_ms, was_ps)
            || unlinked(ms, ps) > unlinked(was_ms, was_ps)
    }
}

pub(super) mod fp16_exports {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    use larp_shader::emit::OutputPrune;
    use windows::Win32::Graphics::Direct3D12::D3D12_RT_FORMAT_ARRAY;
    use windows::Win32::Graphics::Dxgi::Common::*;

    use super::{GraphicsState, Shader, derived_shader, parse_bool_default_on};

    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = parse_bool_default_on(std::env::var("LARP_FP16_EXPORT_CLAMP").ok().as_deref());
            tracing::info!(
                on,
                "pixel programs: exports to 16-bit float targets clamped to finite half range \
                 (65504, not infinities); LARP_FP16_EXPORT_CLAMP=0 disables"
            );
            on
        })
    }

    fn half_float(format: DXGI_FORMAT) -> bool {
        matches!(
            format,
            DXGI_FORMAT_R16G16B16A16_FLOAT
                | DXGI_FORMAT_R16G16_FLOAT
                | DXGI_FORMAT_R16_FLOAT
                | DXGI_FORMAT_R11G11B10_FLOAT
                | DXGI_FORMAT_R9G9B9E5_SHAREDEXP
        )
    }

    pub(crate) fn half_targets(targets: &D3D12_RT_FORMAT_ARRAY) -> u8 {
        let count = (targets.NumRenderTargets as usize).min(8);
        (0..count)
            .filter(|&n| half_float(targets.RTFormats[n]))
            .fold(0u8, |mask, n| mask | (1u8 << n))
    }

    pub(super) fn targets(g: &GraphicsState) -> u8 {
        if on() { half_targets(&g.targets) } else { 0 }
    }

    type VariantKey = (String, bool, Option<Vec<u8>>, u8);
    static VARIANTS: Mutex<Option<HashMap<VariantKey, Option<Arc<Shader>>>>> = Mutex::new(None);

    pub(super) fn variant(
        ps: &Arc<Shader>,
        mask: u8,
        quad: bool,
        prune: Option<&Arc<OutputPrune>>,
    ) -> Option<Arc<Shader>> {
        if mask == 0 || ps.stage != "pixel" || ps.container.is_empty() {
            return None;
        }
        let base_t = if quad {
            ps.quad_translated()?
        } else {
            ps.translated()?
        };
        if base_t.replaced {
            return None;
        }
        let key = (ps.hash.clone(), quad, prune.map(|p| p.key()), mask);
        if let Some(cached) = VARIANTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|v| v.get(&key))
        {
            return cached.clone();
        }
        let made = match crate::shader_cache::host_shader_fp16(&ps.container, quad, prune, mask) {
            Ok((host_shader, _)) => Some(derived_shader(ps, host_shader, base_t, quad)),
            Err(e) => {
                tracing::warn!(
                    pixel = %ps.hash,
                    targets = format_args!("{mask:#04x}"),
                    error = %e,
                    "pixel programs: FP16 export-clamped variant did not translate; keeping default translation"
                );
                None
            }
        };
        let mut variants = VARIANTS.lock().unwrap_or_else(|e| e.into_inner());
        variants
            .get_or_insert_with(HashMap::new)
            .entry(key)
            .or_insert(made)
            .clone()
    }
}

pub(super) mod wave_pin {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_shader::emit::{HostShader, pinned_wave};
    use windows::Win32::Graphics::Direct3D12::*;

    use super::{Shader, parse_bool_default_on};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Retry {
        Unpinned,
        Lanes32,
        Nothing(&'static str),
    }

    pub(crate) fn retry_plan(pinned: u32, waves: Option<(u32, u32)>) -> Retry {
        let Some((min, max)) = waves else {
            return Retry::Nothing("the host does not say the sizes of its waves");
        };
        if (min, max) == (pinned, pinned) {
            Retry::Unpinned
        } else if pinned == 64 && (min..=max).contains(&32) {
            Retry::Lanes32
        } else if !(min..=max).contains(&pinned) {
            Retry::Nothing(
                "the host runs no waves of that size, and the program has no exact form of the sizes it runs",
            )
        } else {
            Retry::Nothing(
                "the host runs waves of other sizes too, and the program has no exact form of another size",
            )
        }
    }

    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            parse_bool_default_on(std::env::var("LARP_WAVE_PIN_RETRY").ok().as_deref())
        })
    }

    static TRIED: AtomicU64 = AtomicU64::new(0);
    static MADE: AtomicU64 = AtomicU64::new(0);
    static LOST: AtomicU64 = AtomicU64::new(0);

    fn host_waves(device: &ID3D12Device) -> Option<(u32, u32)> {
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: `D3D12_FEATURE_DATA_D3D12_OPTIONS1` matches `D3D12_FEATURE_D3D12_OPTIONS1`.
        unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut o1).cast(),
                size_of_val(&o1) as u32,
            )
        }
        .ok()
        .map(|()| (o1.WaveLaneCountMin, o1.WaveLaneCountMax))
    }

    fn binds_alike(a: &HostShader, b: &HostShader) -> bool {
        a.stage == b.stage
            && a.user_data == b.user_data
            && a.samplers == b.samplers
            && a.static_samplers == b.static_samplers
            && a.root_cbvs == b.root_cbvs
            && a.root_srvs == b.root_srvs
            && a.root_uavs == b.root_uavs
            && a.root_indexed_views == b.root_indexed_views
            && a.half_views == b.half_views
            && a.constant_reads == b.constant_reads
            && a.slot_views == b.slot_views
    }

    pub(super) fn again(
        cs: &Shader,
        cur_dxil: &[u8],
        device: &ID3D12Device,
        first: &windows::core::Error,
    ) -> Option<HostShader> {
        if !on() || cs.container.is_empty() {
            return None;
        }
        let t = cs.translated()?;
        let pinned = pinned_wave(cur_dxil)?;
        let tried = TRIED.fetch_add(1, Relaxed) + 1;
        let waves = host_waves(device);
        let lost = |why: &str| {
            let lost = LOST.fetch_add(1, Relaxed) + 1;
            tracing::warn!(
                hash = %cs.hash,
                pinned,
                host_waves = ?waves,
                first = %first,
                tried,
                lost,
                "host pipeline: refused with its program pinned to waves of {pinned} lanes, not made again: {why}; \
                 its dispatches are dropped (LARP_WAVE_PIN_RETRY)"
            );
            None
        };
        if t.replaced {
            return lost("its code is a replacement's, of which there is no other form");
        }
        let (form, unpinned) = match retry_plan(pinned, waves) {
            Retry::Nothing(why) => return lost(why),
            Retry::Unpinned => ("without the pin", true),
            Retry::Lanes32 => ("in the forms of 32-lane waves", false),
        };
        let other = match crate::shader_cache::host_shader_wave_retry(&cs.container, unpinned) {
            Ok((other, _)) => other,
            Err(e) => return lost(&format!("its translation {form} failed: {e}")),
        };
        if other.dxil == cur_dxil {
            return lost(&format!("its translation {form} is the same code"));
        }
        if !binds_alike(&t.host, &other) {
            return lost(&format!("its translation {form} binds otherwise"));
        }
        tracing::info!(
            hash = %cs.hash,
            pinned,
            host_waves = ?waves,
            asks = ?pinned_wave(&other.dxil),
            first = %first,
            "host pipeline: refused with its program pinned to waves of {pinned} lanes, made again {form} (exact)"
        );
        Some(other)
    }

    pub(super) fn made(
        cs: &Shader,
        made: windows::core::Result<ID3D12PipelineState>,
    ) -> Option<ID3D12PipelineState> {
        match made {
            Ok(pso) => {
                let n = MADE.fetch_add(1, Relaxed) + 1;
                tracing::info!(
                    hash = %cs.hash,
                    made = n,
                    tried = TRIED.load(Relaxed),
                    "host pipeline: made again from the other form"
                );
                Some(pso)
            }
            Err(e) => {
                let lost = LOST.fetch_add(1, Relaxed) + 1;
                tracing::warn!(
                    hash = %cs.hash,
                    error = %e,
                    lost,
                    tried = TRIED.load(Relaxed),
                    "host pipeline: refused again from the other form of its program, its dispatches are dropped"
                );
                None
            }
        }
    }
}

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    allow_input_layout: bool,
    deny: D3D12_ROOT_SIGNATURE_FLAGS,
) -> windows::core::Result<(ID3D12RootSignature, Vec<u8>)> {
    let input = if allow_input_layout {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED
                    | deny,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("host root signature: not serialized: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok((cached_root(device, bytes)?, bytes.to_vec()))
    }
}

/// A root signature shared by every host pipeline whose serialized root
/// signature is the same. Made once, never changed after, and only read:
/// D3D12 root signatures are free-threaded immutable objects (as `make`'s
/// `Pending` relies on), and the binding marks the interface `Send + Sync`.
struct SharedRoot(ID3D12RootSignature);

/// The root signature `device` makes of the serialized `bytes`, made once
/// per device and bytes: many title pipelines translate to the same few
/// root signatures, and the host makes each anew otherwise. A failure is
/// not kept. Keyed by the device's address as well, so a second device (a
/// test's) never gets the first one's; the host itself makes one device for
/// the run (`crate::host::host`).
///
/// Keying by the raw address is sound although the map holds no reference
/// to the device itself: every root signature kept under an address is a
/// child of that device, and a D3D12 device child holds a reference on the
/// device that made it (`ID3D12DeviceChild::GetDevice` hands it back). The
/// entries are never removed, so a device with an entry here stays alive
/// for the process, and its address can never be freed and reused by
/// another device that would then be served the first one's root signatures.
fn cached_root(device: &ID3D12Device, bytes: &[u8]) -> windows::core::Result<ID3D12RootSignature> {
    use windows::core::Interface;
    type Roots = HashMap<usize, HashMap<Vec<u8>, SharedRoot>>;
    static ROOTS: LazyLock<RwLock<Roots>> = LazyLock::new(Default::default);
    let raw = device.as_raw() as usize;
    if let Some(root) = ROOTS.read().unwrap_or_else(|e| e.into_inner()).get(&raw).and_then(|roots| roots.get(bytes)) {
        return Ok(root.0.clone());
    }
    // Made outside the lock: the driver may take a while.
    // SAFETY: `bytes` is a whole serialized root signature.
    let made: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, bytes)? };
    let mut roots = ROOTS.write().unwrap_or_else(|e| e.into_inner());
    // Another thread may have made the same one meanwhile: every caller
    // takes the one kept first.
    let kept = roots.entry(raw).or_default().entry(bytes.to_vec()).or_insert(SharedRoot(made));
    Ok(kept.0.clone())
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn borrowed_code_names_blobs_as_copied_code_did() {
        let vs: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        let ps: Vec<u8> = (0..777u32).map(|i| (i * 7 % 13) as u8).collect();
        // The copies the names were made of before: a stage's bytes out of
        // its description, none for an absent stage.
        let copied = |code: Option<&[u8]>| -> Vec<u8> {
            let desc = code.map_or(D3D12_SHADER_BYTECODE::default(), |c| D3D12_SHADER_BYTECODE {
                pShaderBytecode: c.as_ptr().cast(),
                BytecodeLength: c.len(),
            });
            if desc.pShaderBytecode.is_null() {
                return Vec::new();
            }
            // SAFETY: points at `code`, alive here.
            unsafe { std::slice::from_raw_parts(desc.pShaderBytecode.cast::<u8>(), desc.BytecodeLength) }.to_vec()
        };
        let root = [9u8, 8, 7];
        let gs = [5u8; 33];
        for (kind, code, state) in [
            ("compute", vec![Some(&vs[..])], ""),
            ("graphics", vec![Some(&vs[..]), Some(&ps[..])], "state"),
            ("graphics", vec![Some(&vs[..]), None], "state"),
            ("mesh triangles", vec![Some(&ps[..]), Some(&vs[..])], "mesh state"),
        ] {
            let borrowed: Vec<&[u8]> = code.iter().map(|c| c.unwrap_or(&[])).collect();
            let copies: Vec<Vec<u8>> = code.iter().map(|&c| copied(c)).collect();
            let copies: Vec<&[u8]> = copies.iter().map(|c| &c[..]).collect();
            assert_eq!(
                super::super::blobs::name(kind, &root, &borrowed, state),
                super::super::blobs::name(kind, &root, &copies, state),
                "{kind}"
            );
            let mut with_gs = borrowed.clone();
            with_gs.push(&gs);
            let mut copies_gs = copies.clone();
            copies_gs.push(&gs);
            assert_eq!(
                super::super::blobs::name(kind, &root, &with_gs, state),
                super::super::blobs::name(kind, &root, &copies_gs, state),
            );
        }
        assert!(code_slice(None).is_empty());
    }

    /// A serialized root signature with `constants` root constants.
    fn serialized_root(constants: u32) -> Vec<u8> {
        let param = D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: constants },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: 1, pParameters: &param, ..Default::default() },
            },
        };
        let mut blob: Option<ID3DBlob> = None;
        // SAFETY: the description points at `param`, alive here.
        unsafe {
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).expect("serialized");
            let blob = blob.expect("blob");
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
        }
    }

    #[test]
    #[ignore = "requires a D3D12 hardware adapter and WARP"]
    fn root_signatures_and_device2_are_kept_per_device() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        use windows::core::Interface;
        let device = |adapter: Option<&windows::core::IUnknown>| {
            let mut device: Option<ID3D12Device> = None;
            // SAFETY: a plain device creation.
            unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("device");
            device.expect("device")
        };
        let hardware = device(None);
        // SAFETY: plain DXGI calls.
        let warp: IDXGIAdapter = unsafe { CreateDXGIFactory1::<IDXGIFactory4>().expect("factory").EnumWarpAdapter() }
            .expect("WARP");
        let warp = device(Some(&warp.cast().expect("IUnknown")));
        // vkd3d-proton (larp under Wine) hands back the hardware device for
        // the WARP adapter, so there is no second device to compare with.
        let two_devices = hardware.as_raw() != warp.as_raw();
        if !two_devices {
            eprintln!("WARP gave the hardware device itself; the cross-device checks are skipped");
        }

        let (four, eight) = (serialized_root(4), serialized_root(8));
        let a = cached_root(&hardware, &four).expect("made");
        let b = cached_root(&hardware, &four).expect("kept");
        assert_eq!(a.as_raw(), b.as_raw(), "one root signature per device and bytes");
        assert_ne!(a.as_raw(), cached_root(&hardware, &eight).expect("made").as_raw());
        if two_devices {
            let w = cached_root(&warp, &four).expect("made on WARP");
            assert_ne!(a.as_raw(), w.as_raw(), "another device makes its own");
            assert_eq!(
                w.as_raw(),
                cached_root(&warp, &four).expect("kept").as_raw()
            );
        }
        assert!(cached_root(&hardware, b"not a root signature").is_err());
        assert!(cached_root(&hardware, b"not a root signature").is_err(), "a failure is not kept");

        let first = device2(&hardware).expect("ID3D12Device2");
        assert!(std::ptr::eq(first, device2(&hardware).expect("kept")));
        if two_devices {
            assert!(device2(&warp).is_none(), "another device asks afresh");
        }
    }
}

#[cfg(test)]
mod quad_mask_tests {
    use super::*;

    /// A state that takes the quad mask: depth test on, depth format 20
    /// (`DXGI_FORMAT_D32_FLOAT_S8X24_UINT`), triangles, one sample.
    fn eligible() -> GraphicsState {
        let mut g = GraphicsState::default();
        g.depth.DepthEnable = true.into();
        g.depth_format = DXGI_FORMAT(20);
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(3);
        g.samples.Count = 1;
        g
    }

    #[test]
    fn takes_quad_mask_accepts_depth_tested_single_sample_triangles() {
        assert!(eligible().takes_quad_mask());
    }

    #[test]
    fn takes_quad_mask_rejects_each_other_case() {
        let mut g = eligible();
        g.depth.DepthEnable = false.into();
        assert!(!g.takes_quad_mask(), "depth test off");

        let mut g = eligible();
        g.depth_format = DXGI_FORMAT(40); // D32_FLOAT
        assert!(!g.takes_quad_mask(), "other depth format");
        g.depth_format = DXGI_FORMAT(0);
        assert!(!g.takes_quad_mask(), "no depth format");

        for topology in [0, 1, 2, 4] {
            let mut g = eligible();
            g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(topology);
            assert!(!g.takes_quad_mask(), "topology type {topology}");
        }

        for count in [2, 4, 8] {
            let mut g = eligible();
            g.samples.Count = count;
            assert!(!g.takes_quad_mask(), "{count} samples");
        }
    }

    #[test]
    fn the_default_state_does_not_take_the_quad_mask() {
        // Topology undefined and no depth format: not prewarmed.
        assert!(!GraphicsState::default().takes_quad_mask());
    }

    #[test]
    fn root_descriptor_flags_marks_only_strides_and_shifts_static_while_set() {
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_STRIDES),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        );
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_SHIFTS),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        );
        // MEMORY, RTAS, CBVs, and UAVs stay DATA_VOLATILE.
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_MEMORY),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::sites::SLOT_RTAS),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_CBV, larp_shader::emit::SLOT_STRIDES),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
        assert_eq!(
            root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, larp_shader::emit::SLOT_STRIDES),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }

    /// Builds a minimal DXBC container holding the given `(fourcc, data)` parts.
    fn dxbc_container(parts: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
        let header_len = 32 + 4 * parts.len();
        let mut offsets = Vec::with_capacity(parts.len());
        let mut body = Vec::new();
        for (fourcc, data) in parts {
            offsets.push((header_len + body.len()) as u32);
            body.extend_from_slice(fourcc);
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(data);
        }
        let total = (header_len + body.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        for off in offsets {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&body);
        out
    }

    /// Builds an `ISG1`/`OSG1` part from `(name, index, sys_val, mask, rw_mask)`.
    fn sig_part(elems: &[(&[u8], u32, u32, u8, u8)]) -> Vec<u8> {
        let base = 8u32;
        let strings_off = base + 32 * elems.len() as u32;
        let mut out = Vec::new();
        out.extend_from_slice(&(elems.len() as u32).to_le_bytes());
        out.extend_from_slice(&base.to_le_bytes());
        let mut string_buf = Vec::new();
        for (i, &(name, index, sys_val, mask, rw_mask)) in elems.iter().enumerate() {
            let name_at = strings_off + string_buf.len() as u32;
            string_buf.extend_from_slice(name);
            string_buf.push(0);
            out.extend_from_slice(&0u32.to_le_bytes()); // stream
            out.extend_from_slice(&name_at.to_le_bytes());
            out.extend_from_slice(&index.to_le_bytes());
            out.extend_from_slice(&sys_val.to_le_bytes());
            out.extend_from_slice(&3u32.to_le_bytes()); // float32
            out.extend_from_slice(&(i as u32).to_le_bytes()); // register
            out.push(mask);
            out.push(rw_mask);
            out.extend_from_slice(&[0u8; 2]);
            out.extend_from_slice(&0u32.to_le_bytes()); // min precision
        }
        out.extend_from_slice(&string_buf);
        out
    }

    #[test]
    fn zero_gs_rect_vs_table_is_sorted() {
        assert!(ZERO_GS_RECT_VS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn zero_gs_rect_eligibility_and_ps_incompatibility_checks() {
        let vs_tile = dxbc_container(&[
            (*b"ISG1", sig_part(&[(b"SV_VertexID", 0, 6, 1, 1), (b"SV_InstanceID", 0, 8, 1, 1)])),
            (*b"OSG1", sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"TEXCOORD", 0, 0, 0x3, 0x3)])),
        ]);
        let vs_with_vb = dxbc_container(&[
            (*b"ISG1", sig_part(&[(b"POSITION", 0, 0, 0x7, 0x3), (b"SV_VertexID", 0, 6, 1, 1)])),
            (*b"OSG1", sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"TEXCOORD", 0, 0, 0x3, 0x3)])),
        ]);
        let ps_uv = dxbc_container(&[(
            *b"ISG1",
            sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"TEXCOORD", 0, 0, 0x3, 0x3)]),
        )]);
        let ps_pos_only = dxbc_container(&[(*b"ISG1", sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf)]))]);
        let ps_prim_id = dxbc_container(&[(
            *b"ISG1",
            sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"SV_PrimitiveID", 0, 7, 1, 1)]),
        )]);
        let ps_bary = dxbc_container(&[(
            *b"ISG1",
            sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"SV_Barycentrics", 0, 23, 0x7, 0x7)]),
        )]);
        let ps_attr_at_vert = dxbc_container(&[
            (*b"ISG1", sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf)])),
            (*b"SFI0", 0x2_0000u64.to_le_bytes().to_vec()),
        ]);
        let ps_missing_attr = dxbc_container(&[(
            *b"ISG1",
            sig_part(&[(b"SV_Position", 0, 1, 0xf, 0xf), (b"TEXCOORD", 1, 0, 0x3, 0x3)]),
        )]);

        assert!(zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_uv)));
        assert!(zero_gs_rect_eligible("25ebc92075b62822", true, &vs_tile, Some(&ps_pos_only)));
        assert!(zero_gs_rect_eligible("1d7b30217b395cd8", true, &vs_tile, None));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", false, &vs_tile, Some(&ps_uv)));
        assert!(!zero_gs_rect_eligible("0000000000000000", true, &vs_tile, Some(&ps_uv)));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_with_vb, Some(&ps_uv)));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_prim_id)));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_bary)));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_attr_at_vert)));
        assert!(!zero_gs_rect_eligible("e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_missing_attr)));

        // P2-3: A 6-vertex `ZERO_GS_RECT_VS` replacement must NEVER fall through to
        // `Standard` (which would pair 6-vertex bytecode with 3-vertex `rect_list_gs`
        // or non-rectangle draws); whenever ineligible it must force `FallbackUnreplacedVs`.
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_uv)),
            ZeroGsRectPlan::ExpandTriangles
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_prim_id)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_bary)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_attr_at_vert)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_missing_attr)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(3), "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_uv)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(None, "e732a8b4bea4c0dd", true, &vs_tile, Some(&ps_uv)),
            ZeroGsRectPlan::FallbackUnreplacedVs
        );
        // Unreplaced VS (e.g. `LARP_SHADER_REPLACE=0`) or non-zero-GS shader uses `Standard`.
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "e732a8b4bea4c0dd", false, &vs_tile, Some(&ps_prim_id)),
            ZeroGsRectPlan::Standard
        );
        assert_eq!(
            resolve_zero_gs_rect_plan(Some(RECTANGLES), "0000000000000000", true, &vs_tile, Some(&ps_uv)),
            ZeroGsRectPlan::Standard
        );
    }

    #[test]
    fn mesh_depth_only_gate_requires_unreplaced_mesh_without_pixel_or_quad_stage() {
        assert!(parse_mesh_depth_only_enabled(None));
        assert!(parse_mesh_depth_only_enabled(Some("")));
        assert!(parse_mesh_depth_only_enabled(Some("1")));
        assert!(parse_mesh_depth_only_enabled(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "FALSE", "no", "No"] {
            assert!(!parse_mesh_depth_only_enabled(Some(off)), "{off:?}");
        }
        assert!(should_use_mesh_depth_only_with(true, true, false, false, false));
        assert!(!should_use_mesh_depth_only_with(false, true, false, false, false), "env toggle disabled");
        assert!(should_use_mesh_depth_only(true, false, false, false));
        assert!(!should_use_mesh_depth_only(false, false, false, false), "non-mesh stage");
        assert!(!should_use_mesh_depth_only(true, true, false, false), "pipeline has pixel stage");
        assert!(!should_use_mesh_depth_only(true, false, true, false), "pipeline has synthetic quad stage");
        assert!(!should_use_mesh_depth_only(true, false, false, true), "mesh shader is replaced");
    }
}
