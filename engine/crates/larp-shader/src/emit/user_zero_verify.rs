//! Verifies that a compiled DXIL container's `b0 space0` (`UserData`) loads
//! obey the NVIDIA `#2811` `USER_ZERO` discipline:
//!
//! - Every `dx.op.cbufferLoadLegacy.*` / `dx.op.cbufferLoad.*` on `b0 space0`
//!   must use a dynamic row index derived from the `USER_ZERO` dword at
//!   constant row `0`, lane `0` (`ud[0].x`), with ZERO constant-indexed loads
//!   at any non-zero row and ZERO reads of lanes `1..=3` of constant row `0`.
//!
//! Works on arbitrary DXC-emitted SM 6.6 bitcode (including `BLOCKINFO`,
//! `DEFINE_ABBREV`, abbreviated records, `Blob`/`Array`/`Char6` operands, and
//! local `CONSTANTS_BLOCK`s).

use std::collections::HashMap;

use crate::dxbc::{Container, FourCC};
use crate::dxil::DxilProgram;

/// Summary of `b0 space0` (`UserData`) cbuffer loads found in a DXIL container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserZeroReport {
    /// Whether the shader creates any handle for `b0 space0` (`CBV` reg 0, space 0).
    pub b0_bound: bool,
    /// Number of constant-row-0 loads of `b0 space0` feeding `ud[0].x` (`USER_ZERO`).
    pub user_zero_loads: usize,
    /// Number of dynamic-row `cbufferLoadLegacy` calls on `b0 space0` derived from `USER_ZERO`.
    pub dynamic_b0_loads: usize,
}

/// Verifies that `container_bytes` is a valid DXBC/DXIL container whose `b0 space0`
/// reads (if any) are 100% protected by `USER_ZERO` at dword 0 (`ud[0].x`).
pub fn verify_nvidia_user_zero_dxil(container_bytes: &[u8]) -> Result<UserZeroReport, String> {
    let container =
        Container::parse(container_bytes).map_err(|e| format!("invalid DXBC container: {e}"))?;
    let part = container
        .part(FourCC::DXIL)
        .ok_or_else(|| "missing DXIL part".to_owned())?;
    let program =
        DxilProgram::parse(part.data).map_err(|e| format!("invalid DXIL program: {e}"))?;
    verify_bitcode(program.bitcode)
}

// LLVM 3.7 standard block IDs (`include/llvm/Bitcode/BitCodes.h` & `LLVMBitCodes.h`).
const BLOCKINFO_BLOCK: u64 = 0;
const MODULE_BLOCK: u64 = 8;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const TYPE_BLOCK_ID_NEW: u64 = 17;

// Standard abbrev IDs.
const END_BLOCK: u64 = 0;
const ENTER_SUBBLOCK: u64 = 1;
const DEFINE_ABBREV: u64 = 2;
const UNABBREV_RECORD: u64 = 3;

// BLOCKINFO record codes.
const BLOCKINFO_CODE_SETBID: u64 = 1;

// TYPE_BLOCK_ID_NEW codes.
const TYPE_CODE_NUMENTRY: u64 = 1;
const TYPE_CODE_VOID: u64 = 2;
const TYPE_CODE_POINTER: u64 = 8;
const TYPE_CODE_FUNCTION_OLD: u64 = 9;
const TYPE_CODE_FUNCTION: u64 = 21;
const TYPE_CODE_STRUCT_NAME: u64 = 19;

// MODULE_BLOCK codes.
const MODULE_CODE_GLOBALVAR: u64 = 7;
const MODULE_CODE_FUNCTION: u64 = 8;
const MODULE_CODE_ALIAS_OLD: u64 = 9;
const MODULE_CODE_ALIAS: u64 = 14;

// CONSTANTS_BLOCK codes.
const CST_CODE_SETTYPE: u64 = 1;
const CST_CODE_NULL: u64 = 2;
const CST_CODE_INTEGER: u64 = 4;
const CST_CODE_AGGREGATE: u64 = 7;

// VALUE_SYMTAB_BLOCK codes.
const VST_CODE_ENTRY: u64 = 1;

// FUNCTION_BLOCK codes.
const FUNC_CODE_DECLAREBLOCKS: u64 = 1;
const FUNC_CODE_INST_BINOP: u64 = 2;
const FUNC_CODE_INST_CAST: u64 = 3;
const FUNC_CODE_INST_SELECT: u64 = 5;
const FUNC_CODE_INST_RET: u64 = 10;
const FUNC_CODE_INST_BR: u64 = 11;
const FUNC_CODE_INST_SWITCH: u64 = 12;
const FUNC_CODE_INST_INVOKE: u64 = 13;
const FUNC_CODE_INST_UNREACHABLE: u64 = 14;
const FUNC_CODE_INST_PHI: u64 = 16;
const FUNC_CODE_INST_STORE_OLD: u64 = 24;
const FUNC_CODE_INST_EXTRACTVAL: u64 = 26;
const FUNC_CODE_INST_VSELECT: u64 = 29;
const FUNC_CODE_INST_INDIRECTBR: u64 = 31;
const FUNC_CODE_DEBUG_LOC_AGAIN: u64 = 33;
const FUNC_CODE_INST_CALL: u64 = 34;
const FUNC_CODE_DEBUG_LOC: u64 = 35;
const FUNC_CODE_INST_FENCE: u64 = 36;
const FUNC_CODE_INST_RESUME: u64 = 39;
const FUNC_CODE_INST_STOREATOMIC_OLD: u64 = 42;
const FUNC_CODE_INST_STORE: u64 = 44;
const FUNC_CODE_INST_STOREATOMIC: u64 = 45;

#[derive(Clone, Debug)]
enum AbbrevOp {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array(Box<AbbrevOp>),
    Char6,
    Blob,
}

#[derive(Clone, Debug)]
struct Abbrev(Vec<AbbrevOp>);

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn total_bits(&self) -> usize {
        self.data.len() * 8
    }

    fn read_bits(&mut self, count: u32) -> Result<u64, String> {
        if count == 0 {
            return Ok(0);
        }
        if count > 64 {
            return Err(format!("bitcode read_bits({count}) > 64"));
        }
        if self.bit_pos + (count as usize) > self.total_bits() {
            return Err("unexpected end of LLVM bitcode stream".to_owned());
        }
        let mut out = 0u64;
        let mut remaining = count as usize;
        let mut shift = 0usize;
        while remaining > 0 {
            let byte_idx = self.bit_pos / 8;
            let bit_in_byte = self.bit_pos % 8;
            let take = remaining.min(8 - bit_in_byte);
            let mask = ((1u16 << take) - 1) as u8;
            let bits = (self.data[byte_idx] >> bit_in_byte) & mask;
            out |= u64::from(bits) << shift;
            self.bit_pos += take;
            shift += take;
            remaining -= take;
        }
        Ok(out)
    }

    fn read_vbr(&mut self, width: u32) -> Result<u64, String> {
        if width < 2 || width > 32 {
            return Err(format!("invalid VBR width {width}"));
        }
        let data_bits = width - 1;
        let cont_mask = 1u64 << data_bits;
        let data_mask = cont_mask - 1;
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let chunk = self.read_bits(width)?;
            if shift < 64 {
                out |= (chunk & data_mask).wrapping_shl(shift);
            }
            if chunk & cont_mask == 0 {
                return Ok(out);
            }
            shift = shift.saturating_add(data_bits);
            if shift > 70 {
                return Err("VBR integer overflow in bitcode".to_owned());
            }
        }
    }

    fn align32(&mut self) -> Result<(), String> {
        let rem = self.bit_pos % 32;
        if rem != 0 {
            let skip = 32 - rem;
            if self.bit_pos + skip > self.total_bits() {
                return Err("bitcode align32 past end of stream".to_owned());
            }
            self.bit_pos += skip;
        }
        Ok(())
    }

    fn skip_words(&mut self, words: u64) -> Result<(), String> {
        let bits = usize::try_from(words)
            .ok()
            .and_then(|w| w.checked_mul(32))
            .ok_or_else(|| "bitcode block length overflow".to_owned())?;
        if self.bit_pos + bits > self.total_bits() {
            return Err("bitcode subblock extends past end of stream".to_owned());
        }
        self.bit_pos += bits;
        Ok(())
    }

    fn read_abbrev_def(&mut self) -> Result<Abbrev, String> {
        let num_ops = self.read_vbr(5)? as usize;
        let mut ops = Vec::with_capacity(num_ops);
        let mut i = 0;
        while i < num_ops {
            let op = self.read_abbrev_op(&mut i, num_ops)?;
            ops.push(op);
        }
        Ok(Abbrev(ops))
    }

    fn read_abbrev_op(&mut self, i: &mut usize, num_ops: usize) -> Result<AbbrevOp, String> {
        *i += 1;
        let is_lit = self.read_bits(1)?;
        if is_lit == 1 {
            return Ok(AbbrevOp::Literal(self.read_vbr(8)?));
        }
        let enc = self.read_bits(3)?;
        match enc {
            1 => Ok(AbbrevOp::Fixed(self.read_vbr(5)? as u32)),
            2 => Ok(AbbrevOp::Vbr(self.read_vbr(5)? as u32)),
            3 => {
                if *i >= num_ops {
                    return Err("Array abbrev operand missing element encoding".to_owned());
                }
                let elem = self.read_abbrev_op(i, num_ops)?;
                Ok(AbbrevOp::Array(Box::new(elem)))
            }
            4 => Ok(AbbrevOp::Char6),
            5 => Ok(AbbrevOp::Blob),
            other => Err(format!("unknown LLVM abbrev encoding {other}")),
        }
    }

    fn decode_abbrev_scalar(&mut self, op: &AbbrevOp) -> Result<u64, String> {
        match op {
            AbbrevOp::Literal(v) => Ok(*v),
            AbbrevOp::Fixed(w) => self.read_bits(*w),
            AbbrevOp::Vbr(w) => self.read_vbr(*w),
            AbbrevOp::Char6 => {
                let v = self.read_bits(6)? as u8;
                let ch = match v {
                    0..=25 => b'a' + v,
                    26..=51 => b'A' + (v - 26),
                    52..=61 => b'0' + (v - 52),
                    62 => b'.',
                    63 => b'_',
                    _ => unreachable!(),
                };
                Ok(u64::from(ch))
            }
            AbbrevOp::Array(_) | AbbrevOp::Blob => {
                Err("nested Array/Blob abbrev operand is invalid".to_owned())
            }
        }
    }

    fn read_abbrev_record(&mut self, abbrev: &Abbrev, out: &mut Vec<u64>) -> Result<u64, String> {
        out.clear();
        for op in &abbrev.0 {
            match op {
                AbbrevOp::Array(elem) => {
                    let len = self.read_vbr(6)? as usize;
                    for _ in 0..len {
                        out.push(self.decode_abbrev_scalar(elem)?);
                    }
                }
                AbbrevOp::Blob => {
                    let len = self.read_vbr(6)? as usize;
                    self.align32()?;
                    let byte_pos = self.bit_pos / 8;
                    let end = byte_pos
                        .checked_add(len)
                        .filter(|&e| e <= self.data.len())
                        .ok_or_else(|| "bitcode Blob extends past end of stream".to_owned())?;
                    out.extend(self.data[byte_pos..end].iter().map(|&b| u64::from(b)));
                    self.bit_pos = end * 8;
                    self.align32()?;
                }
                scalar => out.push(self.decode_abbrev_scalar(scalar)?),
            }
        }
        if out.is_empty() {
            return Err("empty abbreviated record".to_owned());
        }
        let code = out.remove(0);
        Ok(code)
    }

    fn read_unabbrev_record(&mut self, out: &mut Vec<u64>) -> Result<u64, String> {
        let code = self.read_vbr(6)?;
        let num_ops = self.read_vbr(6)? as usize;
        out.clear();
        out.reserve(num_ops);
        for _ in 0..num_ops {
            out.push(self.read_vbr(6)?);
        }
        Ok(code)
    }
}

fn decode_signed_vbr(v: u64) -> i64 {
    if (v & 1) == 0 {
        (v >> 1) as i64
    } else if v != 1 {
        -((v >> 1) as i64)
    } else {
        i64::MIN
    }
}

#[derive(Clone, Copy, Debug)]
enum TypeInfo {
    Void,
    Pointer(usize),
    Function { ret_ty: usize, params: usize },
    Other,
}

#[derive(Clone, Debug)]
enum ValInfo {
    /// Compile-time integer constant (`CST_CODE_INTEGER` or `CST_CODE_NULL`).
    ConstInt(i64),
    /// Aggregate constant holding operand value IDs (e.g., `dx.types.ResBind`).
    ConstAgg(Vec<usize>),
    /// Module-level function value with its function type index.
    Func { fn_ty: usize },
    /// Handle referencing `b0 space0` (`CBV` register 0, space 0).
    B0Handle,
    /// Result of `dx.op.cbufferLoadLegacy(b0, 0)` (constant row 0 for `USER_ZERO`).
    UserZeroLoad,
    /// Scalar extracted from lane 0 (`ud[0].x`) of `UserZeroLoad`, or a value
    /// dynamically derived from it (e.g., `add i32 %uz, <row>`).
    UserZeroDerived,
    /// Any other value.
    Other,
}

#[derive(Clone, Copy, Debug)]
struct FuncDecl {
    fn_ty: usize,
    is_proto: bool,
}

struct ModuleState {
    blockinfo: HashMap<u64, Vec<Abbrev>>,
    types: Vec<TypeInfo>,
    global_vals: Vec<ValInfo>,
    funcs: Vec<FuncDecl>,
    val_names: HashMap<usize, String>,
    next_def_fn: usize,
    b0_bound: bool,
    user_zero_loads: usize,
    dynamic_b0_loads: usize,
}

impl ModuleState {
    fn new() -> Self {
        Self {
            blockinfo: HashMap::new(),
            types: Vec::new(),
            global_vals: Vec::new(),
            funcs: Vec::new(),
            val_names: HashMap::new(),
            next_def_fn: 0,
            b0_bound: false,
            user_zero_loads: 0,
            dynamic_b0_loads: 0,
        }
    }

    fn fn_ret_is_void(&self, mut fn_ty: usize) -> bool {
        for _ in 0..32 {
            match self.types.get(fn_ty) {
                Some(&TypeInfo::Function { ret_ty, .. }) => {
                    return matches!(self.types.get(ret_ty), Some(TypeInfo::Void));
                }
                Some(&TypeInfo::Pointer(inner)) => fn_ty = inner,
                _ => return false,
            }
        }
        false
    }

    fn fn_param_count(&self, mut fn_ty: usize) -> usize {
        for _ in 0..32 {
            match self.types.get(fn_ty) {
                Some(&TypeInfo::Function { params, .. }) => return params,
                Some(&TypeInfo::Pointer(inner)) => fn_ty = inner,
                _ => return 0,
            }
        }
        0
    }
}

fn verify_bitcode(bitcode: &[u8]) -> Result<UserZeroReport, String> {
    if bitcode.get(0..4) != Some(&[0x42, 0x43, 0xC0, 0xDE]) {
        return Err("missing LLVM bitcode magic".to_owned());
    }
    let mut reader = BitReader::new(&bitcode[4..]);
    let mut state = ModuleState::new();
    let mut rec = Vec::new();
    let mut saw_module = false;

    while reader.bit_pos < reader.total_bits() {
        let abbrev_id = reader.read_bits(2)?;
        match abbrev_id {
            ENTER_SUBBLOCK => {
                let block_id = reader.read_vbr(8)?;
                let new_width = reader.read_vbr(4)? as u32;
                reader.align32()?;
                let len_words = reader.read_bits(32)?;
                if block_id == MODULE_BLOCK {
                    saw_module = true;
                    parse_module_block(&mut reader, new_width, &mut state, &mut rec)?;
                } else {
                    reader.skip_words(len_words)?;
                }
            }
            END_BLOCK => {
                reader.align32()?;
                break;
            }
            _ => return Err(format!("unexpected top-level abbrev id {abbrev_id}")),
        }
    }

    if !saw_module {
        return Err("DXIL bitcode missing MODULE_BLOCK".to_owned());
    }
    if state.b0_bound {
        if state.user_zero_loads == 0 {
            return Err("shader binds b0 space0 without loading USER_ZERO from ud[0].x".to_owned());
        }
        if state.dynamic_b0_loads == 0 {
            return Err(
                "shader binds b0 space0 without any dynamic USER_ZERO-indexed cbufferLoadLegacy"
                    .to_owned(),
            );
        }
    }
    Ok(UserZeroReport {
        b0_bound: state.b0_bound,
        user_zero_loads: state.user_zero_loads,
        dynamic_b0_loads: state.dynamic_b0_loads,
    })
}

fn read_block_abbrevs(state: &ModuleState, block_id: u64) -> Vec<Abbrev> {
    state.blockinfo.get(&block_id).cloned().unwrap_or_default()
}

fn parse_blockinfo(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &mut ModuleState,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut cur_bid: Option<u64> = None;
    loop {
        let id = reader.read_bits(abbrev_width)?;
        match id {
            END_BLOCK => {
                reader.align32()?;
                return Ok(());
            }
            ENTER_SUBBLOCK => {
                let _bid = reader.read_vbr(8)?;
                let _w = reader.read_vbr(4)?;
                reader.align32()?;
                let len = reader.read_bits(32)?;
                reader.skip_words(len)?;
            }
            DEFINE_ABBREV => {
                let abbrev = reader.read_abbrev_def()?;
                if let Some(bid) = cur_bid {
                    state.blockinfo.entry(bid).or_default().push(abbrev);
                }
            }
            UNABBREV_RECORD => {
                let code = reader.read_unabbrev_record(rec)?;
                if code == BLOCKINFO_CODE_SETBID && !rec.is_empty() {
                    cur_bid = Some(rec[0]);
                }
            }
            other => return Err(format!("unexpected abbrev {other} inside BLOCKINFO")),
        }
    }
}

fn parse_type_block(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &mut ModuleState,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut abbrevs = read_block_abbrevs(state, TYPE_BLOCK_ID_NEW);
    loop {
        let id = reader.read_bits(abbrev_width)?;
        let code = match id {
            END_BLOCK => {
                reader.align32()?;
                return Ok(());
            }
            ENTER_SUBBLOCK => {
                let _bid = reader.read_vbr(8)?;
                let _w = reader.read_vbr(4)?;
                reader.align32()?;
                let len = reader.read_bits(32)?;
                reader.skip_words(len)?;
                continue;
            }
            DEFINE_ABBREV => {
                abbrevs.push(reader.read_abbrev_def()?);
                continue;
            }
            UNABBREV_RECORD => reader.read_unabbrev_record(rec)?,
            aid => {
                let abbrev = abbrevs
                    .get((aid - 4) as usize)
                    .ok_or_else(|| format!("unknown TYPE_BLOCK abbrev {aid}"))?;
                reader.read_abbrev_record(abbrev, rec)?
            }
        };
        match code {
            TYPE_CODE_NUMENTRY | TYPE_CODE_STRUCT_NAME => {}
            TYPE_CODE_VOID => state.types.push(TypeInfo::Void),
            TYPE_CODE_POINTER => {
                let pointee = rec.first().copied().unwrap_or(0) as usize;
                state.types.push(TypeInfo::Pointer(pointee));
            }
            TYPE_CODE_FUNCTION => {
                // [isvararg, rettype, param0, param1, ...]
                let ret_ty = rec.get(1).copied().unwrap_or(0) as usize;
                let params = rec.len().saturating_sub(2);
                state.types.push(TypeInfo::Function { ret_ty, params });
            }
            TYPE_CODE_FUNCTION_OLD => {
                // [isvararg, ignored_attr, rettype, param0, ...]
                let ret_ty = rec.get(2).copied().unwrap_or(0) as usize;
                let params = rec.len().saturating_sub(3);
                state.types.push(TypeInfo::Function { ret_ty, params });
            }
            _ => state.types.push(TypeInfo::Other),
        }
    }
}

fn parse_constants_block(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &ModuleState,
    vals: &mut Vec<ValInfo>,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut abbrevs = read_block_abbrevs(state, CONSTANTS_BLOCK);
    loop {
        let id = reader.read_bits(abbrev_width)?;
        let code = match id {
            END_BLOCK => {
                reader.align32()?;
                return Ok(());
            }
            ENTER_SUBBLOCK => {
                let _bid = reader.read_vbr(8)?;
                let _w = reader.read_vbr(4)?;
                reader.align32()?;
                let len = reader.read_bits(32)?;
                reader.skip_words(len)?;
                continue;
            }
            DEFINE_ABBREV => {
                abbrevs.push(reader.read_abbrev_def()?);
                continue;
            }
            UNABBREV_RECORD => reader.read_unabbrev_record(rec)?,
            aid => {
                let abbrev = abbrevs
                    .get((aid - 4) as usize)
                    .ok_or_else(|| format!("unknown CONSTANTS_BLOCK abbrev {aid}"))?;
                reader.read_abbrev_record(abbrev, rec)?
            }
        };
        match code {
            CST_CODE_SETTYPE => {}
            CST_CODE_NULL => vals.push(ValInfo::ConstInt(0)),
            CST_CODE_INTEGER => {
                let v = rec.first().copied().unwrap_or(0);
                vals.push(ValInfo::ConstInt(decode_signed_vbr(v)));
            }
            CST_CODE_AGGREGATE => {
                vals.push(ValInfo::ConstAgg(rec.iter().map(|&v| v as usize).collect()));
            }
            _ => vals.push(ValInfo::Other),
        }
    }
}

fn parse_symtab_block(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &mut ModuleState,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut abbrevs = read_block_abbrevs(state, VALUE_SYMTAB_BLOCK);
    loop {
        let id = reader.read_bits(abbrev_width)?;
        let code = match id {
            END_BLOCK => {
                reader.align32()?;
                return Ok(());
            }
            ENTER_SUBBLOCK => {
                let _bid = reader.read_vbr(8)?;
                let _w = reader.read_vbr(4)?;
                reader.align32()?;
                let len = reader.read_bits(32)?;
                reader.skip_words(len)?;
                continue;
            }
            DEFINE_ABBREV => {
                abbrevs.push(reader.read_abbrev_def()?);
                continue;
            }
            UNABBREV_RECORD => reader.read_unabbrev_record(rec)?,
            aid => {
                let abbrev = abbrevs
                    .get((aid - 4) as usize)
                    .ok_or_else(|| format!("unknown VALUE_SYMTAB_BLOCK abbrev {aid}"))?;
                reader.read_abbrev_record(abbrev, rec)?
            }
        };
        if code == VST_CODE_ENTRY && !rec.is_empty() {
            let vid = rec[0] as usize;
            let bytes: Vec<u8> = rec[1..].iter().map(|&b| b as u8).collect();
            if let Ok(name) = String::from_utf8(bytes) {
                state.val_names.insert(vid, name);
            }
        }
    }
}

fn parse_module_block(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &mut ModuleState,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut abbrevs = read_block_abbrevs(state, MODULE_BLOCK);
    // Function blocks may appear BEFORE the module VALUE_SYMTAB_BLOCK in some
    // LLVM 3.7 streams (e.g. DXC writes FUNCTION_BLOCK before VALUE_SYMTAB_BLOCK).
    // Defer function body verification until MODULE_BLOCK finishes so val_names
    // is guaranteed complete!
    let mut deferred_fns: Vec<(usize, u32, usize)> = Vec::new();
    loop {
        let id = reader.read_bits(abbrev_width)?;
        match id {
            END_BLOCK => {
                reader.align32()?;
                break;
            }
            ENTER_SUBBLOCK => {
                let block_id = reader.read_vbr(8)?;
                let new_width = reader.read_vbr(4)? as u32;
                reader.align32()?;
                let len_words = reader.read_bits(32)?;
                match block_id {
                    BLOCKINFO_BLOCK => parse_blockinfo(reader, new_width, state, rec)?,
                    TYPE_BLOCK_ID_NEW => parse_type_block(reader, new_width, state, rec)?,
                    CONSTANTS_BLOCK => {
                        let mut globals = std::mem::take(&mut state.global_vals);
                        let res = parse_constants_block(reader, new_width, state, &mut globals, rec);
                        state.global_vals = globals;
                        res?;
                    }
                    VALUE_SYMTAB_BLOCK => parse_symtab_block(reader, new_width, state, rec)?,
                    FUNCTION_BLOCK => {
                        let start_bit = reader.bit_pos;
                        let fn_idx = state.next_def_fn;
                        state.next_def_fn += 1;
                        deferred_fns.push((start_bit, new_width, fn_idx));
                        reader.skip_words(len_words)?;
                    }
                    _ => reader.skip_words(len_words)?,
                }
            }
            DEFINE_ABBREV => abbrevs.push(reader.read_abbrev_def()?),
            UNABBREV_RECORD | 4.. => {
                let code = if id == UNABBREV_RECORD {
                    reader.read_unabbrev_record(rec)?
                } else {
                    let abbrev = abbrevs
                        .get((id - 4) as usize)
                        .ok_or_else(|| format!("unknown MODULE_BLOCK abbrev {id}"))?;
                    reader.read_abbrev_record(abbrev, rec)?
                };
                match code {
                    MODULE_CODE_GLOBALVAR | MODULE_CODE_ALIAS_OLD | MODULE_CODE_ALIAS => {
                        state.global_vals.push(ValInfo::Other);
                    }
                    MODULE_CODE_FUNCTION => {
                        // [type, callingconv, isproto, linkage, paramattr, alignment, ...]
                        let ty = rec.first().copied().unwrap_or(0) as usize;
                        let is_proto = rec.get(2).copied().unwrap_or(0) != 0;
                        state.global_vals.push(ValInfo::Func { fn_ty: ty });
                        state.funcs.push(FuncDecl {
                            fn_ty: ty,
                            is_proto,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    let defined_fns: Vec<FuncDecl> = state.funcs.iter().copied().filter(|f| !f.is_proto).collect();
    let saved_pos = reader.bit_pos;
    for (start_bit, fn_width, def_idx) in deferred_fns {
        let decl = defined_fns
            .get(def_idx)
            .copied()
            .ok_or_else(|| format!("FUNCTION_BLOCK #{def_idx} has no matching function declaration"))?;
        reader.bit_pos = start_bit;
        parse_function_block(reader, fn_width, state, decl, rec)?;
    }
    reader.bit_pos = saved_pos;
    Ok(())
}

fn is_b0_space0_resbind(vals: &[ValInfo], v_id: usize) -> bool {
    let Some(ValInfo::ConstAgg(fields)) = vals.get(v_id) else {
        return false;
    };
    if fields.len() != 4 {
        return false;
    }
    let field_i64 = |idx: usize| -> Option<i64> {
        match vals.get(fields[idx]) {
            Some(ValInfo::ConstInt(n)) => Some(*n),
            _ => None,
        }
    };
    // %dx.types.ResBind = { i32 lower, i32 upper, i32 space, i8 class }
    // class: 0 = SRV, 1 = UAV, 2 = CBV, 3 = Sampler.
    let (Some(lower), Some(upper), Some(space), Some(class)) =
        (field_i64(0), field_i64(1), field_i64(2), field_i64(3))
    else {
        return false;
    };
    class == 2 && space == 0 && lower <= 0 && (upper == -1 || upper >= 0)
}

fn resolve_rel(cur_id: usize, rel: u64) -> Option<usize> {
    usize::try_from(rel).ok().and_then(|r| cur_id.checked_sub(r))
}

fn parse_function_block(
    reader: &mut BitReader<'_>,
    abbrev_width: u32,
    state: &mut ModuleState,
    decl: FuncDecl,
    rec: &mut Vec<u64>,
) -> Result<(), String> {
    let mut abbrevs = read_block_abbrevs(state, FUNCTION_BLOCK);
    let mut vals = state.global_vals.clone();
    let param_count = state.fn_param_count(decl.fn_ty);
    for _ in 0..param_count {
        vals.push(ValInfo::Other);
    }

    loop {
        let id = reader.read_bits(abbrev_width)?;
        let code = match id {
            END_BLOCK => {
                reader.align32()?;
                return Ok(());
            }
            ENTER_SUBBLOCK => {
                let block_id = reader.read_vbr(8)?;
                let new_width = reader.read_vbr(4)? as u32;
                reader.align32()?;
                let len_words = reader.read_bits(32)?;
                if block_id == CONSTANTS_BLOCK {
                    parse_constants_block(reader, new_width, state, &mut vals, rec)?;
                } else {
                    reader.skip_words(len_words)?;
                }
                continue;
            }
            DEFINE_ABBREV => {
                abbrevs.push(reader.read_abbrev_def()?);
                continue;
            }
            UNABBREV_RECORD => reader.read_unabbrev_record(rec)?,
            aid => {
                let abbrev = abbrevs
                    .get((aid - 4) as usize)
                    .ok_or_else(|| format!("unknown FUNCTION_BLOCK abbrev {aid}"))?;
                reader.read_abbrev_record(abbrev, rec)?
            }
        };

        let cur_id = vals.len();
        match code {
            // Records that do NOT define an SSA value.
            FUNC_CODE_DECLAREBLOCKS
            | FUNC_CODE_INST_RET
            | FUNC_CODE_INST_BR
            | FUNC_CODE_INST_SWITCH
            | FUNC_CODE_INST_UNREACHABLE
            | FUNC_CODE_INST_STORE_OLD
            | FUNC_CODE_INST_INDIRECTBR
            | FUNC_CODE_DEBUG_LOC_AGAIN
            | FUNC_CODE_DEBUG_LOC
            | FUNC_CODE_INST_FENCE
            | FUNC_CODE_INST_RESUME
            | FUNC_CODE_INST_STOREATOMIC_OLD
            | FUNC_CODE_INST_STORE
            | FUNC_CODE_INST_STOREATOMIC => {}

            FUNC_CODE_INST_BINOP => {
                // [lhs_rel, rhs_rel, opcode, (optional flags)]
                // If an operand is a forward ref (> cur_id), LLVM inserts a type op after it,
                // which cannot happen for integer user_zero arithmetic in DXIL; check bounds safely.
                let lhs = rec.first().and_then(|&r| resolve_rel(cur_id, r));
                let rhs = rec.get(1).and_then(|&r| resolve_rel(cur_id, r));
                let derived = lhs
                    .and_then(|i| vals.get(i))
                    .is_some_and(|v| matches!(v, ValInfo::UserZeroDerived))
                    || rhs
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::UserZeroDerived));
                vals.push(if derived {
                    ValInfo::UserZeroDerived
                } else {
                    ValInfo::Other
                });
            }

            FUNC_CODE_INST_CAST => {
                let src = rec.first().and_then(|&r| resolve_rel(cur_id, r));
                let derived = src
                    .and_then(|i| vals.get(i))
                    .is_some_and(|v| matches!(v, ValInfo::UserZeroDerived));
                vals.push(if derived {
                    ValInfo::UserZeroDerived
                } else {
                    ValInfo::Other
                });
            }

            FUNC_CODE_INST_EXTRACTVAL => {
                // [agg_rel, idx0, ...]
                let agg_id = rec.first().and_then(|&r| resolve_rel(cur_id, r));
                let elem_idx = rec.get(1).copied();
                let mut out = ValInfo::Other;
                if let Some(ValInfo::UserZeroLoad) = agg_id.and_then(|i| vals.get(i)) {
                    match elem_idx {
                        Some(0) => out = ValInfo::UserZeroDerived,
                        Some(lane) => {
                            return Err(format!(
                                "constant-indexed b0 space0 row 0 reads non-USER_ZERO lane {lane} (only lane 0 ud[0].x is allowed)"
                            ));
                        }
                        None => {
                            return Err("malformed extractvalue on b0 space0 row 0".to_owned());
                        }
                    }
                }
                vals.push(out);
            }

            FUNC_CODE_INST_SELECT | FUNC_CODE_INST_VSELECT => {
                // [true_rel, false_rel, cond_rel]
                let t = rec.first().and_then(|&r| resolve_rel(cur_id, r));
                let f = rec.get(1).and_then(|&r| resolve_rel(cur_id, r));
                let t_val = t.and_then(|i| vals.get(i));
                let f_val = f.and_then(|i| vals.get(i));
                let is_b0 = matches!(t_val, Some(ValInfo::B0Handle))
                    || matches!(f_val, Some(ValInfo::B0Handle));
                // Require BOTH arms to be UserZeroDerived so `select cond, %uz_row, 2`
                // cannot smuggle a constant-indexed b0 load past verification.
                let is_uz = matches!(t_val, Some(ValInfo::UserZeroDerived))
                    && matches!(f_val, Some(ValInfo::UserZeroDerived));
                vals.push(if is_b0 {
                    ValInfo::B0Handle
                } else if is_uz {
                    ValInfo::UserZeroDerived
                } else {
                    ValInfo::Other
                });
            }

            FUNC_CODE_INST_PHI => {
                // [type, (val_signed_rel, bb), ...]
                let mut is_b0 = false;
                let mut incoming_count = 0usize;
                let mut all_uz = true;
                let mut k = 1;
                while k + 1 < rec.len() {
                    incoming_count += 1;
                    let delta = decode_signed_vbr(rec[k]);
                    let abs = (cur_id as i64).wrapping_sub(delta);
                    if abs >= 0 && (abs as usize) < vals.len() {
                        match vals[abs as usize] {
                            ValInfo::B0Handle => {
                                is_b0 = true;
                                all_uz = false;
                            }
                            ValInfo::UserZeroDerived => {}
                            _ => all_uz = false,
                        }
                    } else {
                        // Forward ref / out-of-range incoming edge: conservatively non-USER_ZERO.
                        all_uz = false;
                    }
                    k += 2;
                }
                let is_uz = incoming_count > 0 && all_uz;
                vals.push(if is_b0 {
                    ValInfo::B0Handle
                } else if is_uz {
                    ValInfo::UserZeroDerived
                } else {
                    ValInfo::Other
                });
            }

            FUNC_CODE_INST_CALL => {
                // LLVM 3.7: [paramattr, ccinfo, (fmf if ccinfo&1<<17), (fty if ccinfo&1<<15), callee_rel, args...]
                if rec.len() < 3 {
                    return Err("truncated INST_CALL record in DXIL bitcode".to_owned());
                }
                let ccinfo = rec[1];
                let mut idx = 2usize;
                if (ccinfo >> 17) & 1 != 0 {
                    idx += 1;
                }
                let explicit_fty = if (ccinfo >> 15) & 1 != 0 {
                    let fty = rec
                        .get(idx)
                        .copied()
                        .ok_or_else(|| "truncated INST_CALL explicit fty".to_owned())?
                        as usize;
                    idx += 1;
                    Some(fty)
                } else {
                    None
                };
                let callee_rel = *rec
                    .get(idx)
                    .ok_or_else(|| "truncated INST_CALL callee".to_owned())?;
                idx += 1;
                let callee_id = resolve_rel(cur_id, callee_rel)
                    .ok_or_else(|| "forward-ref INST_CALL callee unsupported".to_owned())?;
                let fn_ty = explicit_fty.or_else(|| match vals.get(callee_id) {
                    Some(&ValInfo::Func { fn_ty }) => Some(fn_ty),
                    _ => None,
                });
                let is_void = fn_ty.is_some_and(|ft| state.fn_ret_is_void(ft));
                let callee_name = state
                    .val_names
                    .get(&callee_id)
                    .map(String::as_str)
                    .unwrap_or("");

                // Decode arguments (skipping any inline type operand if a forward ref occurs).
                let mut args: Vec<Option<usize>> = Vec::with_capacity(rec.len().saturating_sub(idx));
                while idx < rec.len() {
                    let rel = rec[idx];
                    idx += 1;
                    if let Some(aid) = resolve_rel(cur_id, rel) {
                        args.push(Some(aid));
                    } else {
                        // Forward reference carries an extra type operand after the relative ID.
                        idx += 1;
                        args.push(None);
                    }
                }

                let mut result_info = ValInfo::Other;
                if callee_name == "dx.op.createHandleFromBinding" {
                    // (i32 217, %dx.types.ResBind bind, i32 index, i1 nonUniform)
                    if let Some(Some(bind_id)) = args.get(1)
                        && is_b0_space0_resbind(&vals, *bind_id)
                    {
                        state.b0_bound = true;
                        result_info = ValInfo::B0Handle;
                    }
                } else if callee_name == "dx.op.createHandle" {
                    // (i32 57, i8 class, i32 rangeId, i32 index, i1 nonUniform)
                    let is_cbv = args
                        .get(1)
                        .and_then(|&o| o)
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::ConstInt(2)));
                    let is_id0 = args
                        .get(2)
                        .and_then(|&o| o)
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::ConstInt(0)));
                    if is_cbv && is_id0 {
                        state.b0_bound = true;
                        result_info = ValInfo::B0Handle;
                    }
                } else if callee_name == "dx.op.annotateHandle" {
                    // (i32 216, %dx.types.Handle res, %dx.types.ResourceProperties props)
                    if args
                        .get(1)
                        .and_then(|&o| o)
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::B0Handle))
                    {
                        result_info = ValInfo::B0Handle;
                    }
                } else if callee_name.starts_with("dx.op.cbufferLoadLegacy.") {
                    // (i32 59, %dx.types.Handle handle, i32 regIndex)
                    let on_b0 = args
                        .get(1)
                        .and_then(|&o| o)
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::B0Handle));
                    if on_b0 {
                        let row_val = args.get(2).and_then(|&o| o).and_then(|i| vals.get(i));
                        match row_val {
                            Some(ValInfo::ConstInt(0)) => {
                                state.user_zero_loads += 1;
                                result_info = ValInfo::UserZeroLoad;
                            }
                            Some(ValInfo::ConstInt(r)) => {
                                return Err(format!(
                                    "constant-indexed {callee_name}(b0, {r}) bypasses NVIDIA #2811 USER_ZERO"
                                ));
                            }
                            Some(ValInfo::UserZeroDerived) => {
                                state.dynamic_b0_loads += 1;
                            }
                            other => {
                                return Err(format!(
                                    "{callee_name} on b0 space0 uses non-USER_ZERO row operand ({other:?})"
                                ));
                            }
                        }
                    }
                } else if callee_name.starts_with("dx.op.cbufferLoad.") {
                    let on_b0 = args
                        .get(1)
                        .and_then(|&o| o)
                        .and_then(|i| vals.get(i))
                        .is_some_and(|v| matches!(v, ValInfo::B0Handle));
                    if on_b0 {
                        return Err(format!(
                            "unexpected {callee_name} on b0 space0; expected dynamic USER_ZERO cbufferLoadLegacy"
                        ));
                    }
                }

                if !is_void {
                    vals.push(result_info);
                }
            }

            FUNC_CODE_INST_INVOKE => {
                // Never emitted in DXIL, but keep value table aligned if seen.
                vals.push(ValInfo::Other);
            }

            // All other instructions define exactly one SSA value.
            _ => vals.push(ValInfo::Other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_truncated_or_non_dxbc_input() {
        assert!(verify_nvidia_user_zero_dxil(b"not dxbc").is_err());
    }

    #[test]
    fn resbind_recognizes_bounded_and_unbounded_b0_space0() {
        let bounded = vec![
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(2),
            ValInfo::ConstAgg(vec![0, 1, 2, 3]),
        ];
        assert!(is_b0_space0_resbind(&bounded, 4));

        // Unbounded CBV array `register(b0, space0)` encodes `upper == -1`.
        let unbounded = vec![
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(-1),
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(2),
            ValInfo::ConstAgg(vec![0, 1, 2, 3]),
        ];
        assert!(is_b0_space0_resbind(&unbounded, 4));

        // Non-zero space or non-b0 lower bound stays false.
        let other_space = vec![
            ValInfo::ConstInt(0),
            ValInfo::ConstInt(-1),
            ValInfo::ConstInt(1),
            ValInfo::ConstInt(2),
            ValInfo::ConstAgg(vec![0, 1, 2, 3]),
        ];
        assert!(!is_b0_space0_resbind(&other_space, 4));
    }

    #[test]
    fn cyclic_pointer_types_terminate_without_stack_overflow() {
        let mut st = ModuleState::new();
        st.types.push(TypeInfo::Pointer(0));
        assert!(!st.fn_ret_is_void(0));
        assert_eq!(st.fn_param_count(0), 0);
    }
}
