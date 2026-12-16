//! Direct zero-CMD `bin\larp.exe` launcher lifecycle, Shell helpers, and native Win32 folder picker.
//!
//! Spawns `bin\larp.exe` directly with `CREATE_NO_WINDOW` (`0x08000000`) using exact `launch.ps1`
//! environment, argument, and `logs\play.log` semantics — zero `cmd.exe` or `powershell.exe`
//! console windows ever appear on screen or on the taskbar.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, RPC_E_CHANGED_MODE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, INFINITE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
    ILCreateFromPathW, ILFree, IShellItem, SEE_MASK_NOCLOSEPROCESS, SHCreateItemFromParsingName,
    SHELLEXECUTEINFOW, SHOpenFolderAndSelectItems, SIGDN_FILESYSPATH, ShellExecuteExW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetWindowThreadProcessId, IsWindow, MSG, MsgWaitForMultipleObjects,
    PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT, SW_SHOWNORMAL, SetForegroundWindow,
    TranslateMessage, WM_QUIT,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::{
    WorkspacePaths, find_engine_exe, read_config_text_or_empty_if_missing, read_game_dir,
};
use crate::diagnostics::{ElevatedLaunchOutcome, is_uac_cancelled_error};
use crate::hardware::GpuVendor;
use crate::recommender::ConsoleProfile;

/// Win32 process creation flag suppressing any console window for child CLI executables.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Automatic safe resident shader cap (`LARP_MAX_RESIDENT_MB=250`) injected on lower-VRAM
/// (`< 12 GiB` or unknown VRAM) NVIDIA GPUs with `<= 512 MiB` (or unverified/default) DRS
/// `0x001ABC0F` shader heap so non-admin NVIDIA users never hit 30-min `0x887A0005` crashes.
pub const NVIDIA_LOW_HEAP_RESIDENT_CAP_MB: &str = "250";

/// Softened resident shader cap (`LARP_MAX_RESIDENT_MB=400`) injected on `>= 12 GiB` NVIDIA
/// GPUs (RTX 4070 / 4080 / 4090 / 5070 Ti / 5080 / 5090) when DRS `0x001ABC0F` is `<= 512 MiB`
/// or unverified — stays safely below the 512 MiB driver heap while avoiding 250 MiB PSO thrash.
pub const NVIDIA_HIGH_VRAM_RESIDENT_CAP_MB: &str = "400";

/// Minimum DXGI dedicated VRAM (in MiB) treated as a `>= 12 GiB` NVIDIA card
/// (accounts for WDDM/DXGI OS reservation on 12 GiB GPUs reporting ~11,800–12,288 MiB,
/// while staying strictly above 8 GiB / 10 GiB cards).
pub const NVIDIA_HIGH_VRAM_THRESHOLD_MB: u64 = 11_500;

/// Recommended NVIDIA driver shader-heap size (`0x001ABC0F`) applied via `nv-profile --mb 2048`.
pub const NVIDIA_RECOMMENDED_SHADER_HEAP_MB: u32 = 2048;

/// Workspace marker recording that the user declined the one-time pre-launch NVIDIA
/// 2048 MiB shader-heap prompt so the launcher never nags in an infinite loop.
pub const NVIDIA_HEAP_DECLINED_MARKER: &str = ".nv-heap-prompt-declined";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaunchContext {
    pub launcher_is_ar: bool,
    pub gpu_vendor: GpuVendor,
    pub gpu_vram_mb: u64,
    pub nv_shader_heap_mb: Option<u32>,
}

impl Default for LaunchContext {
    fn default() -> Self {
        Self {
            launcher_is_ar: false,
            gpu_vendor: GpuVendor::Other(0),
            gpu_vram_mb: 0,
            nv_shader_heap_mb: None,
        }
    }
}

/// Returns `true` ONLY on NVIDIA GPUs where the DRS `0x001ABC0F` shader heap is `<= 512 MiB`
/// or unverified (`None`). NEVER returns `true` on AMD/Intel or on NVIDIA GPUs with `>= 1024 MiB`.
pub fn should_inject_nvidia_resident_cap(
    vendor: GpuVendor,
    nv_shader_heap_mb: Option<u32>,
) -> bool {
    vendor == GpuVendor::Nvidia && nv_shader_heap_mb.is_none_or(|mb| mb <= 512)
}

/// Select the safe fallback `LARP_MAX_RESIDENT_MB` value when NVIDIA DRS `0x001ABC0F` is
/// `<= 512 MiB` or unverified (`None`):
/// - `>= 12 GiB` (`>= 11_500 MiB`) NVIDIA GPUs -> `Some("400")`
/// - `< 12 GiB` (e.g. `<= 8 GiB`, `10 GiB`, or unknown `0 MiB`) NVIDIA GPUs -> `Some("250")`
/// - Non-NVIDIA GPUs or NVIDIA GPUs with `> 512 MiB` verified DRS heap -> `None`
pub fn nvidia_resident_cap_fallback_mb(
    vendor: GpuVendor,
    nv_shader_heap_mb: Option<u32>,
    gpu_vram_mb: u64,
) -> Option<&'static str> {
    if !should_inject_nvidia_resident_cap(vendor, nv_shader_heap_mb) {
        return None;
    }
    if gpu_vram_mb >= NVIDIA_HIGH_VRAM_THRESHOLD_MB {
        Some(NVIDIA_HIGH_VRAM_RESIDENT_CAP_MB)
    } else {
        Some(NVIDIA_LOW_HEAP_RESIDENT_CAP_MB)
    }
}

/// Deterministic pre-launch decision for the one-time NVIDIA 2048 MiB shader-heap profile setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaHeapPrelaunchAction {
    /// AMD / Intel / non-NVIDIA GPUs: 100% no-op (zero probe, zero UAC, zero overhead).
    NotApplicable,
    /// NVIDIA DRS `0x001ABC0F` is already `>= 2048 MiB`: launch directly at full speed.
    AlreadyConfigured(u32),
    /// NVIDIA shader heap is `< 2048 MiB` (or unset/default 512 MiB) and the user has NOT
    /// declined yet: offer a one-time UAC setup for `nv-profile --mb 2048`.
    OfferOneTimeUacSetup { current_mb: Option<u32> },
    /// User previously declined the prompt/UAC: never nag again; launch directly with
    /// `LARP_MAX_RESIDENT_MB=250` fallback whenever `<= 512 MiB` or unverified.
    SkipDeclined {
        current_mb: Option<u32>,
        inject_resident_cap: bool,
    },
}

/// Decide the pre-launch NVIDIA 2048 MiB shader-heap action without side effects.
pub fn decide_nvidia_heap_prelaunch(
    vendor: GpuVendor,
    nv_shader_heap_mb: Option<u32>,
    already_declined: bool,
) -> NvidiaHeapPrelaunchAction {
    if vendor != GpuVendor::Nvidia {
        return NvidiaHeapPrelaunchAction::NotApplicable;
    }
    if let Some(mb) = nv_shader_heap_mb
        && mb >= NVIDIA_RECOMMENDED_SHADER_HEAP_MB
    {
        return NvidiaHeapPrelaunchAction::AlreadyConfigured(mb);
    }
    if already_declined {
        return NvidiaHeapPrelaunchAction::SkipDeclined {
            current_mb: nv_shader_heap_mb,
            inject_resident_cap: should_inject_nvidia_resident_cap(vendor, nv_shader_heap_mb),
        };
    }
    NvidiaHeapPrelaunchAction::OfferOneTimeUacSetup {
        current_mb: nv_shader_heap_mb,
    }
}

/// Path to the workspace decline marker for the one-time NVIDIA 2048 MiB heap prompt.
pub fn nvidia_heap_declined_marker_path(root: &Path) -> PathBuf {
    root.join(NVIDIA_HEAP_DECLINED_MARKER)
}

/// Read-only check whether the user already declined the pre-launch NVIDIA 2048 MiB heap prompt.
pub fn is_nvidia_heap_prompt_declined(root: &Path) -> bool {
    let path = nvidia_heap_declined_marker_path(root);
    !crate::uninstall::is_reparse_point(&path) && path.is_file()
}

/// Atomically persist the user's decline of the one-time NVIDIA 2048 MiB heap prompt
/// (reparse-safe, never writes outside `root`).
pub fn mark_nvidia_heap_prompt_declined(root: &Path) -> Result<(), String> {
    if crate::uninstall::is_reparse_point(root) {
        return Err(format!(
            "Refusing to write NVIDIA heap decline marker inside reparse point: {}",
            root.display()
        ));
    }
    let path = nvidia_heap_declined_marker_path(root);
    if crate::uninstall::is_reparse_point(&path) {
        return Err(format!(
            "Refusing to overwrite symlink/reparse point marker: {}",
            path.display()
        ));
    }
    crate::config::atomic_write_bytes(&path, b"declined=1\r\n").map_err(|e| e.to_string())
}

/// Remove any persisted NVIDIA heap prompt decline marker (e.g. once 2048 MiB is verified).
pub fn clear_nvidia_heap_prompt_declined(root: &Path) {
    let path = nvidia_heap_declined_marker_path(root);
    if !crate::uninstall::is_reparse_point(&path) && path.is_file() {
        let _ = fs::remove_file(&path);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchOptions {
    pub frame_rate: String,
    pub stream_budget: String,
    pub fsr_fg_version: String,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            frame_rate: "default".to_string(),
            stream_budget: "default".to_string(),
            fsr_fg_version: "default".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectLaunchPlan {
    pub exe_path: PathBuf,
    pub work_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub data_dir: PathBuf,
    pub log_path: PathBuf,
    pub err_log_path: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub env_remove_patterns: Vec<String>,
    pub clear_larp_env_prefix: bool,
    pub creation_flags: u32,
}

pub struct SpawnedGame {
    pub child: Child,
    pub log_path: PathBuf,
    pub err_log_path: PathBuf,
}

/// Parse `options.ini` matching `bin\launch.ps1` semantics:
/// `;` or `#` starts a comment, unknown keys are skipped non-fatally,
/// and omitted keys keep defaults (`frame_rate=default`, `stream_budget=default`, `fsr_fg_version=default`)
/// so `settings.ini` `frame_rate = 120` / `240` is respected unless `options.ini` overrides it.
pub fn parse_options_ini(content: &str) -> Result<LaunchOptions, String> {
    let mut opt = LaunchOptions::default();
    let text = content.strip_prefix('\u{FEFF}').unwrap_or(content);

    for raw_line in text.lines() {
        let stripped = raw_line.split([';', '#']).next().unwrap_or("").trim();
        if stripped.is_empty() {
            continue;
        }
        let Some((k_raw, v_raw)) = stripped.split_once('=') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = v_raw.trim().to_ascii_lowercase();
        match key.as_str() {
            "frame_rate" => opt.frame_rate = val,
            "stream_budget" => opt.stream_budget = val,
            "fsr_fg_version" => opt.fsr_fg_version = val,
            _ => {}
        }
    }

    if !matches!(
        opt.frame_rate.as_str(),
        "default" | "30" | "40" | "60" | "120" | "240"
    ) {
        return Err(format!(
            "options.ini: frame_rate must be default, 30, 40, 60, 120 or 240, not '{}'",
            opt.frame_rate
        ));
    }
    if !is_valid_stream_budget(&opt.stream_budget) {
        return Err(format!(
            "options.ini: stream_budget must be default or a positive MB number, not '{}'",
            opt.stream_budget
        ));
    }
    if !is_valid_fsr_fg_version(&opt.fsr_fg_version) {
        return Err(format!(
            "options.ini: fsr_fg_version must be default or a version (e.g. 3.1), not '{}'",
            opt.fsr_fg_version
        ));
    }
    Ok(opt)
}

fn is_valid_stream_budget(val: &str) -> bool {
    if val == "default" {
        return true;
    }
    let bytes = val.as_bytes();
    (1..=7).contains(&bytes.len())
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes.iter().all(u8::is_ascii_digit)
}

fn is_valid_fsr_fg_version(val: &str) -> bool {
    if val == "default" {
        return true;
    }
    let parts: Vec<&str> = val.split('.').collect();
    (1..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ps1EnvOp {
    Set(String, String),
    Remove(String),
    RemovePattern(String),
}

/// Parse all active `$env:NAME = ...` assignments and `Remove-Item`/`del`/`rm`/`ri`/`Clear-Item`
/// `Env:...` operations in `user.ps1` cleanly in execution order (100% UTF-8-safe).
///
/// Supports single-quoted (`''` escapes), double-quoted (backtick escapes), bare values,
/// `#` comments, blank lines, semicolon-chained statements, `$null` / empty-string deletion,
/// and all valid ASCII env var names (`LARP_*`, `DARNER_RR`, `RUST_LOG`, etc.).
pub fn parse_user_ps1_larp_ops(content: &str) -> Vec<Ps1EnvOp> {
    let text = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut ops = Vec::new();

    for raw_line in text.lines() {
        let active_line = strip_ps1_line_comment(raw_line);
        for stmt in split_ps1_statements(active_line) {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(op) = parse_single_ps1_env_assignment(trimmed) {
                ops.push(op);
            } else {
                parse_ps1_remove_env_cmd(trimmed, &mut ops);
            }
        }
    }
    ops
}

/// Convenience helper returning final effective `(KEY, VALUE)` pairs from `user.ps1`
/// (case-insensitive last-assignment-wins, excluding keys cleared via `$null`, `''`, or `Remove-Item`).
pub fn parse_user_ps1_larp_env(content: &str) -> Vec<(String, String)> {
    let mut env = Vec::new();
    let mut env_remove = Vec::new();
    let mut env_remove_patterns = Vec::new();
    apply_ps1_env_ops(
        &mut env,
        &mut env_remove,
        &mut env_remove_patterns,
        &parse_user_ps1_larp_ops(content),
    );
    env
}

fn apply_ps1_env_ops(
    env: &mut Vec<(String, String)>,
    env_remove: &mut Vec<String>,
    env_remove_patterns: &mut Vec<String>,
    ops: &[Ps1EnvOp],
) {
    for op in ops {
        match op {
            Ps1EnvOp::Set(k, v) => {
                upsert_env(env, k, v);
                env_remove.retain(|rk| !rk.eq_ignore_ascii_case(k));
            }
            Ps1EnvOp::Remove(k) => {
                env.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
                if !env_remove.iter().any(|rk| rk.eq_ignore_ascii_case(k)) {
                    env_remove.push(k.clone());
                }
            }
            Ps1EnvOp::RemovePattern(pat) => {
                env.retain(|(ek, _)| !wildcard_match_ascii_ci(pat, ek));
                if !env_remove_patterns
                    .iter()
                    .any(|rp| rp.eq_ignore_ascii_case(pat))
                {
                    env_remove_patterns.push(pat.clone());
                }
            }
        }
    }
}

fn upsert_env(env: &mut Vec<(String, String)>, key: &str, val: &str) {
    if let Some((_, existing)) = env.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
        *existing = val.to_string();
    } else {
        env.push((key.to_string(), val.to_string()));
    }
}

fn find_env_ci<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Strictly UTF-8-safe comment stripper using `char_indices()`.
fn strip_ps1_line_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut iter = line.char_indices();
    while let Some((idx, ch)) = iter.next() {
        match ch {
            '`' if in_double => {
                let _ = iter.next();
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Strictly UTF-8-safe statement splitter on unquoted `;` using `char_indices()`.
fn split_ps1_statements(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut start = 0usize;
    let mut iter = line.char_indices();
    while let Some((idx, ch)) = iter.next() {
        match ch {
            '`' if in_double => {
                let _ = iter.next();
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ';' if !in_single && !in_double => {
                parts.push(&line[start..idx]);
                start = idx + ';'.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&line[start..]);
    parts
}

fn is_valid_env_var_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn is_valid_env_pattern(pat: &str) -> bool {
    let bytes = pat.as_bytes();
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'*')
}

fn parse_single_ps1_env_assignment(stmt: &str) -> Option<Ps1EnvOp> {
    if !stmt
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"$env:"))
    {
        return None;
    }
    let after_env = &stmt[5..];
    let (lhs, rhs) = after_env.split_once('=')?;
    let var_name = lhs.trim();
    if !is_valid_env_var_name(var_name) {
        return None;
    }

    let val_raw = rhs.trim();
    if val_raw.is_empty() || val_raw.eq_ignore_ascii_case("$null") {
        return Some(Ps1EnvOp::Remove(var_name.to_string()));
    }

    let value = if val_raw.len() >= 2 && val_raw.starts_with('\'') && val_raw.ends_with('\'') {
        val_raw[1..val_raw.len() - 1].replace("''", "'")
    } else if val_raw.len() >= 2 && val_raw.starts_with('"') && val_raw.ends_with('"') {
        unescape_ps1_double_quoted(&val_raw[1..val_raw.len() - 1])
    } else {
        val_raw.to_string()
    };

    // Windows / PowerShell deletes an env variable when assigned an empty string (`''` / `""`).
    if value.is_empty() {
        Some(Ps1EnvOp::Remove(var_name.to_string()))
    } else {
        Some(Ps1EnvOp::Set(var_name.to_string(), value))
    }
}

fn parse_ps1_remove_env_cmd(stmt: &str, out: &mut Vec<Ps1EnvOp>) {
    let tokens = tokenize_ps1_args(stmt);
    let Some(cmd) = tokens.first() else {
        return;
    };
    let is_remove = cmd.eq_ignore_ascii_case("remove-item")
        || cmd.eq_ignore_ascii_case("del")
        || cmd.eq_ignore_ascii_case("rm")
        || cmd.eq_ignore_ascii_case("ri")
        || cmd.eq_ignore_ascii_case("clear-item");
    if !is_remove {
        return;
    }

    let mut idx = 1usize;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok.eq_ignore_ascii_case("-path") || tok.eq_ignore_ascii_case("-literalpath") {
            if let Some(target) = tokens.get(idx + 1) {
                push_env_remove_target(target, out);
            }
            idx += 2;
            continue;
        }
        if tok.eq_ignore_ascii_case("-erroraction")
            || tok.eq_ignore_ascii_case("-ea")
            || tok.eq_ignore_ascii_case("-warningaction")
        {
            idx += 2;
            continue;
        }
        if tok.starts_with('-') {
            idx += 1;
            continue;
        }
        push_env_remove_target(tok, out);
        idx += 1;
    }
}

fn push_env_remove_target(raw_target: &str, out: &mut Vec<Ps1EnvOp>) {
    for part in raw_target.split(',') {
        let target = part.trim();
        if !target
            .as_bytes()
            .get(..4)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"env:"))
        {
            continue;
        }
        let spec = target[4..].trim_start_matches(['\\', '/']);
        if spec.contains('*') {
            if is_valid_env_pattern(spec) {
                out.push(Ps1EnvOp::RemovePattern(spec.to_string()));
            }
        } else if is_valid_env_var_name(spec) {
            out.push(Ps1EnvOp::Remove(spec.to_string()));
        }
    }
}

fn tokenize_ps1_args(stmt: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = stmt.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    let _ = chars.next();
                    cur.push('\'');
                } else {
                    in_single = false;
                }
            } else {
                cur.push(ch);
            }
        } else if in_double {
            if ch == '`' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if ch == '"' {
                in_double = false;
            } else {
                cur.push(ch);
            }
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else if ch == '\'' {
            in_single = true;
        } else if ch == '"' {
            in_double = true;
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn wildcard_match_ascii_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<u8> = pattern.bytes().map(|b| b.to_ascii_uppercase()).collect();
    let t: Vec<u8> = text.bytes().map(|b| b.to_ascii_uppercase()).collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn unescape_ps1_double_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '`'
            && let Some(next) = chars.next()
        {
            match next {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Build the complete direct engine launch plan matching `bin\launch.ps1` semantics
/// across BOTH Portable (`bin\`) and Managed (`runtime\`) workspaces, strictly read-only.
pub fn build_direct_larp_launch_plan(
    root: &Path,
    profile: ConsoleProfile,
) -> Result<DirectLaunchPlan, String> {
    build_direct_larp_launch_plan_with_lang(root, profile, false)
}

/// Build the complete direct engine launch plan with explicit launcher UI language context.
/// Sets `LARP_MENU_LANG=ar` when `ArabicVice` is enabled OR `launcher_is_ar` is true (else `en`),
/// applied BEFORE `user.ps1` so any explicit user `$env:LARP_MENU_LANG` override takes precedence.
pub fn build_direct_larp_launch_plan_with_lang(
    root: &Path,
    profile: ConsoleProfile,
    launcher_is_ar: bool,
) -> Result<DirectLaunchPlan, String> {
    build_direct_larp_launch_plan_with_context(
        root,
        profile,
        LaunchContext {
            launcher_is_ar,
            ..LaunchContext::default()
        },
    )
}

/// Build the complete direct engine launch plan with full UI language and GPU/NVIDIA heap context.
/// Injects `LARP_MAX_RESIDENT_MB=400` (`>= 12 GiB` VRAM) or `250` (`< 12 GiB` / unknown VRAM) ONLY
/// on NVIDIA GPUs with `<= 512 MiB` (or unverified) shader heap BEFORE applying `user.ps1` overrides.
pub fn build_direct_larp_launch_plan_with_context(
    root: &Path,
    profile: ConsoleProfile,
    ctx: LaunchContext,
) -> Result<DirectLaunchPlan, String> {
    let ws = WorkspacePaths::from_root(root);
    let rt_dir = ws.runtime_dir;
    let exe_path = find_engine_exe(&rt_dir).ok_or_else(|| {
        format!(
            "LivingPrism Engine not found in {} (expected LivingPrismEngine.exe or larp.exe)",
            rt_dir.display()
        )
    })?;

    let game_dir = read_game_dir(root)
        .ok_or_else(|| "game-dir.txt is missing or empty — select the game folder first".to_string())?;
    let title_exe = game_dir.join("game_scarlett_master.exe");
    if !title_exe.is_file() {
        return Err(format!(
            "Game executable not found: {}",
            title_exe.display()
        ));
    }

    let options_path = root.join("options.ini");
    let opt = if options_path.is_file() {
        let text = read_config_text_or_empty_if_missing(&options_path)
            .map_err(|e| format!("Failed reading options.ini: {e}"))?;
        parse_options_ini(&text)?
    } else {
        LaunchOptions::default()
    };

    let default_cache_dir = ws.cache_dir;
    let default_data_dir = ws.data_dir;
    let logs_dir = ws.logs_dir;
    let log_path = logs_dir.join("play.log");
    let err_log_path = logs_dir.join("play.log.err");

    // Exact argument vector matching `bin\launch.ps1`:
    //   run <title_exe> --execute [--console series-s] [--stream-budget <N>] -- -skipToIIS
    let mut args = vec![
        "run".to_string(),
        title_exe.to_string_lossy().into_owned(),
        "--execute".to_string(),
    ];
    if profile == ConsoleProfile::SeriesS {
        args.push("--console".to_string());
        args.push("series-s".to_string());
    }
    if opt.stream_budget != "default" {
        args.push("--stream-budget".to_string());
        args.push(opt.stream_budget.clone());
    }
    args.push("--".to_string());
    args.push("-skipToIIS".to_string());

    // Exact baseline LARP_* environment matching `bin\launch.ps1:44-53`.
    let mut env: Vec<(String, String)> = Vec::new();
    let mut env_remove: Vec<String> = Vec::new();
    let mut env_remove_patterns: Vec<String> = Vec::new();

    upsert_env(
        &mut env,
        "LARP_CACHE_DIR",
        &default_cache_dir.to_string_lossy(),
    );
    upsert_env(
        &mut env,
        "LARP_DATA_DIR",
        &default_data_dir.to_string_lossy(),
    );
    if opt.frame_rate != "default" {
        upsert_env(&mut env, "LARP_FRAME_RATE", &opt.frame_rate);
    }
    upsert_env(
        &mut env,
        "LARP_DLSS_PATH",
        &rt_dir.join("dlss").to_string_lossy(),
    );
    upsert_env(
        &mut env,
        "LARP_FSR_PATH",
        &rt_dir.join("fsr").to_string_lossy(),
    );
    upsert_env(
        &mut env,
        "LARP_XESS_PATH",
        &rt_dir.join("xess").to_string_lossy(),
    );
    upsert_env(&mut env, "LARP_DS_TRIGGERS", "1");
    upsert_env(&mut env, "LARP_PROMPTS", "auto");
    if opt.fsr_fg_version != "default" {
        upsert_env(&mut env, "LARP_FSR_FG_VERSION", &opt.fsr_fg_version);
    }
    let addons = crate::config::inspect_addons(root);
    // When ArabicVice is installed and explicitly turned OFF, force `LARP_MENU_LANG=en` even if
    // the launcher UI is Arabic so the player NEVER gets mixed Arabic menus + English game text!
    let menu_lang = if addons.arabic_vice_enabled
        || (!addons.arabic_vice_installed && ctx.launcher_is_ar)
    {
        "ar"
    } else {
        "en"
    };
    upsert_env(&mut env, "LARP_MENU_LANG", menu_lang);

    if let Some(cap_mb) = nvidia_resident_cap_fallback_mb(
        ctx.gpu_vendor,
        ctx.nv_shader_heap_mb,
        ctx.gpu_vram_mb,
    ) {
        upsert_env(&mut env, "LARP_MAX_RESIDENT_MB", cap_mb);
    }

    // Apply per-user overrides from `user.ps1` if present (`launch.ps1:55-56`).
    let user_ps1_path = root.join("user.ps1");
    if user_ps1_path.is_file() {
        let ps1_text = read_config_text_or_empty_if_missing(&user_ps1_path)
            .map_err(|e| format!("Failed reading user.ps1: {e}"))?;
        let ops = parse_user_ps1_larp_ops(&ps1_text);
        apply_ps1_env_ops(&mut env, &mut env_remove, &mut env_remove_patterns, &ops);
    }

    // Refresh cache/data directories from effective post-`user.ps1` environment (`launch.ps1:59`).
    let cache_dir = find_env_ci(&env, "LARP_CACHE_DIR")
        .map(PathBuf::from)
        .unwrap_or(default_cache_dir);
    let data_dir = find_env_ci(&env, "LARP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or(default_data_dir);

    Ok(DirectLaunchPlan {
        exe_path,
        work_dir: root.to_path_buf(),
        cache_dir,
        data_dir,
        log_path,
        err_log_path,
        args,
        env,
        env_remove,
        env_remove_patterns,
        clear_larp_env_prefix: true,
        creation_flags: CREATE_NO_WINDOW,
    })
}

/// Spawn `bin\larp.exe` directly with `CREATE_NO_WINDOW` (`0x08000000`), redirecting
/// stdout -> `logs\play.log` and stderr -> `logs\play.log.err`.
/// Zero `cmd.exe` or `powershell.exe` console windows are ever created.
pub fn spawn_game_launcher(root: &Path, profile: ConsoleProfile) -> Result<SpawnedGame, String> {
    spawn_game_launcher_with_lang(root, profile, false)
}

/// Spawn `LivingPrismEngine.exe` / `larp.exe` directly with explicit launcher language context
/// for `LARP_MENU_LANG` (still respecting any explicit override in `user.ps1`).
pub fn spawn_game_launcher_with_lang(
    root: &Path,
    profile: ConsoleProfile,
    launcher_is_ar: bool,
) -> Result<SpawnedGame, String> {
    spawn_game_launcher_with_context(
        root,
        profile,
        LaunchContext {
            launcher_is_ar,
            ..LaunchContext::default()
        },
    )
}

/// Spawn `LivingPrismEngine.exe` / `larp.exe` directly with full language + NVIDIA heap context.
pub fn spawn_game_launcher_with_context(
    root: &Path,
    profile: ConsoleProfile,
    ctx: LaunchContext,
) -> Result<SpawnedGame, String> {
    let _ = crate::config::backfill_missing_sync_interval(root);
    let _ = crate::config::migrate_legacy_managed_settings(root);
    let plan = build_direct_larp_launch_plan_with_context(root, profile, ctx)?;

    fs::create_dir_all(&plan.cache_dir)
        .map_err(|e| format!("Failed creating {}: {e}", plan.cache_dir.display()))?;
    fs::create_dir_all(&plan.data_dir)
        .map_err(|e| format!("Failed creating {}: {e}", plan.data_dir.display()))?;
    if let Some(logs_dir) = plan.log_path.parent() {
        fs::create_dir_all(logs_dir)
            .map_err(|e| format!("Failed creating {}: {e}", logs_dir.display()))?;
    }

    let stdout_file = File::create(&plan.log_path)
        .map_err(|e| format!("Failed creating {}: {e}", plan.log_path.display()))?;
    let stderr_file = File::create(&plan.err_log_path)
        .map_err(|e| format!("Failed creating {}: {e}", plan.err_log_path.display()))?;

    let mut cmd = Command::new(&plan.exe_path);
    cmd.args(&plan.args)
        .current_dir(&plan.work_dir)
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .creation_flags(plan.creation_flags);

    if plan.clear_larp_env_prefix || !plan.env_remove_patterns.is_empty() {
        for (k, _) in std::env::vars_os() {
            let ks = k.to_string_lossy();
            let remove_larp = plan.clear_larp_env_prefix
                && ks
                    .as_bytes()
                    .get(..5)
                    .is_some_and(|b| b.eq_ignore_ascii_case(b"LARP_"));
            let remove_pat = plan
                .env_remove_patterns
                .iter()
                .any(|pat| wildcard_match_ascii_ci(pat, &ks));
            if remove_larp || remove_pat {
                cmd.env_remove(&k);
            }
        }
    }
    for k in &plan.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &plan.env {
        cmd.env(k, v);
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            drop(cmd);
            let _ = fs::remove_file(&plan.err_log_path);
            return Err(format!("Failed to start {}: {e}", plan.exe_path.display()));
        }
    };

    Ok(SpawnedGame {
        child,
        log_path: plan.log_path,
        err_log_path: plan.err_log_path,
    })
}

/// Merge `logs\play.log.err` into `logs\play.log` and delete `play.log.err` on process exit
/// (matching `bin\launch.ps1:77-78` exactly).
pub fn finalize_game_logs(log_path: &Path, err_log_path: &Path) {
    if let Ok(err_bytes) = fs::read(err_log_path) {
        if !err_bytes.is_empty()
            && let Ok(mut out) = OpenOptions::new().create(true).append(true).open(log_path)
        {
            let _ = out.write_all(&err_bytes);
        }
        let _ = fs::remove_file(err_log_path);
    }
}

/// Open an external HTTPS URL in the user's default browser via `ShellExecuteW`.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err("Refusing non-HTTPS URL".to_string());
    }
    let h_url = HSTRING::from(url);
    let ret = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(h_url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        Err(format!("ShellExecuteW failed with code {}", ret.0 as isize))
    } else {
        Ok(())
    }
}

fn normalize_prefix_for_ci(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest
            .as_bytes()
            .get(..4)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"unc\\"))
        {
            format!(r"\\{}", &rest[4..])
        } else {
            rest.to_string()
        }
    } else {
        s.to_string()
    }
}

fn components_eq_ci(a: &Component<'_>, b: &Component<'_>) -> bool {
    match (a, b) {
        (Component::RootDir, Component::RootDir) => true,
        (Component::Normal(sa), Component::Normal(sb)) => {
            sa == sb
                || sa
                    .to_str()
                    .zip(sb.to_str())
                    .is_some_and(|(x, y)| x.eq_ignore_ascii_case(y))
        }
        (Component::Prefix(pa), Component::Prefix(pb)) => {
            let na = normalize_prefix_for_ci(&pa.as_os_str().to_string_lossy());
            let nb = normalize_prefix_for_ci(&pb.as_os_str().to_string_lossy());
            na.eq_ignore_ascii_case(&nb)
        }
        _ => false,
    }
}

/// Returns `true` strictly when `root`, `target`, and every intermediate component from `root`
/// to `target` contain zero symlink/junction/non-cloud reparse points and zero `..` traversals.
fn has_no_reparse_ancestors(root: &Path, target: &Path) -> bool {
    let root_norm = crate::uninstall::normalize_for_reparse_query(root);
    let target_norm = crate::uninstall::normalize_for_reparse_query(target);
    if crate::uninstall::is_link_reparse_point(&root_norm)
        || crate::uninstall::is_link_reparse_point(&target_norm)
    {
        return false;
    }

    if let Ok(rel) = target_norm.strip_prefix(&root_norm) {
        let mut cur = root_norm;
        for comp in rel.components() {
            match comp {
                Component::CurDir => continue,
                Component::Normal(seg) => {
                    cur.push(seg);
                    if crate::uninstall::is_link_reparse_point(&cur) {
                        return false;
                    }
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return false;
                }
            }
        }
        return true;
    }

    let root_comps: Vec<Component<'_>> = root_norm
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    let target_comps: Vec<Component<'_>> = target_norm
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if root_comps.is_empty() || target_comps.len() < root_comps.len() {
        return false;
    }
    if !root_comps
        .iter()
        .zip(target_comps.iter())
        .all(|(rc, tc)| components_eq_ci(rc, tc))
    {
        return false;
    }

    let mut cur: PathBuf = target_comps[..root_comps.len()].iter().copied().collect();
    if crate::uninstall::is_link_reparse_point(&cur) {
        return false;
    }
    for comp in target_comps[root_comps.len()..].iter().copied() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                cur.push(seg);
                if crate::uninstall::is_link_reparse_point(&cur) {
                    return false;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// Convert a `fs::canonicalize` verbatim Windows path (`\\?\C:\...` or `\\?\UNC\server\share\...`)
/// into a standard Win32 Shell path (`C:\...` or `\\server\share\...`) derived strictly from the
/// verified canonical path so Win32 Shell APIs (`ShellExecuteW`, `ILCreateFromPathW`) never reject
/// `\\?\` extended-length prefixes. Preserves `canon` unchanged for non-drive verbatim namespaces
/// (e.g. `\\?\Volume{...}\`) or paths `>= MAX_PATH` (`260` UTF-16 code units).
fn canonical_path_for_win32_shell(canon: &Path) -> PathBuf {
    let wide: Vec<u16> = canon.as_os_str().encode_wide().collect();
    if wide.len() < 7
        || wide[0] != u16::from(b'\\')
        || wide[1] != u16::from(b'\\')
        || wide[2] != u16::from(b'?')
        || wide[3] != u16::from(b'\\')
    {
        return canon.to_path_buf();
    }

    let stripped: Vec<u16> = if wide.len() >= 9
        && (wide[4] == u16::from(b'U') || wide[4] == u16::from(b'u'))
        && (wide[5] == u16::from(b'N') || wide[5] == u16::from(b'n'))
        && (wide[6] == u16::from(b'C') || wide[6] == u16::from(b'c'))
        && wide[7] == u16::from(b'\\')
    {
        let mut unc = Vec::with_capacity(wide.len() - 6);
        unc.push(u16::from(b'\\'));
        unc.push(u16::from(b'\\'));
        unc.extend_from_slice(&wide[8..]);
        unc
    } else if u8::try_from(wide[4]).is_ok_and(|b| b.is_ascii_alphabetic())
        && wide[5] == u16::from(b':')
        && wide[6] == u16::from(b'\\')
    {
        wide[4..].to_vec()
    } else {
        return canon.to_path_buf();
    };

    if stripped.len() >= 260 {
        return canon.to_path_buf();
    }
    PathBuf::from(OsString::from_wide(&stripped))
}

/// Strictly validate that `target` is an existing regular, non-reparse file with an allowlisted
/// extension inside `root`, using fail-closed `fs::canonicalize` on both `root` and `target` and
/// verifying zero reparse points on `root`, `target`, or any intermediate path component.
///
/// Returns the canonicalized `PathBuf` (`file_canon`) on success so callers pass ONLY the
/// verified canonical path to Win32 Shell APIs (`ShellExecuteW`, `ILCreateFromPathW`).
pub fn validate_shell_file_in_root(
    root: &Path,
    target: &Path,
    allowed_exts: &[&str],
) -> Result<PathBuf, String> {
    if crate::uninstall::is_link_reparse_point(root) {
        return Err(format!(
            "Refusing symlink/junction workspace root: {}",
            root.display()
        ));
    }
    if crate::uninstall::is_link_reparse_point(target) {
        return Err(format!(
            "Refusing symlink/junction target file: {}",
            target.display()
        ));
    }
    if !fs::symlink_metadata(target).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "Target is not an existing regular file: {}",
            target.display()
        ));
    }

    let has_allowed_ext = |p: &Path| -> bool {
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if name.contains(':') {
            return false;
        }
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| allowed_exts.iter().any(|ok| ext.eq_ignore_ascii_case(ok)))
    };

    if !has_allowed_ext(target) {
        return Err(format!(
            "Target file extension is not allowlisted: {}",
            target.display()
        ));
    }

    let (Ok(root_canon), Ok(file_canon)) = (fs::canonicalize(root), fs::canonicalize(target))
    else {
        return Err(format!(
            "Failed canonicalizing path inside workspace: {}",
            target.display()
        ));
    };

    if crate::uninstall::is_link_reparse_point(&root_canon)
        || crate::uninstall::is_link_reparse_point(&file_canon)
    {
        return Err(format!(
            "Refusing canonicalized reparse target: {}",
            file_canon.display()
        ));
    }

    if !file_canon.starts_with(&root_canon) || file_canon == root_canon {
        return Err(format!(
            "Target escapes workspace root: {}",
            file_canon.display()
        ));
    }

    if !has_no_reparse_ancestors(&root_canon, &file_canon)
        || (!has_no_reparse_ancestors(root, target)
            && !has_no_reparse_ancestors(&root_canon, target))
    {
        return Err(format!(
            "Refusing path traversing symlink/junction or parent directory: {}",
            target.display()
        ));
    }

    if !fs::symlink_metadata(&file_canon).is_ok_and(|m| m.is_file()) || !has_allowed_ext(&file_canon)
    {
        return Err(format!(
            "Canonicalized target is not a valid allowlisted regular file: {}",
            file_canon.display()
        ));
    }

    Ok(file_canon)
}

/// Strictly resolve the safe, canonicalized directory for `open_logs_folder(root)`:
/// - Rejects any symlink/junction on `root` itself or a missing/non-directory `root`.
/// - If `<root>\logs` is a symlink/junction/reparse point, fails closed with `Err`.
/// - If `<root>\logs` is a regular directory inside `root`, returns its canonicalized `PathBuf`.
/// - If `<root>\logs` does not exist yet (or is a regular non-reparse non-dir), returns `root_canon`.
pub fn resolve_safe_logs_folder(root: &Path) -> Result<PathBuf, String> {
    let root_norm = crate::uninstall::normalize_for_reparse_query(root);
    if crate::uninstall::is_link_reparse_point(&root_norm) {
        return Err(format!(
            "Refusing to open symlink/junction workspace root: {}",
            root.display()
        ));
    }
    if !fs::symlink_metadata(&root_norm).is_ok_and(|m| m.is_dir()) {
        return Err(format!(
            "Workspace root is missing or not a directory: {}",
            root.display()
        ));
    }
    let root_canon = fs::canonicalize(&root_norm)
        .map_err(|e| format!("Failed canonicalizing workspace root {}: {e}", root.display()))?;
    if crate::uninstall::is_link_reparse_point(&root_canon)
        || !fs::symlink_metadata(&root_canon).is_ok_and(|m| m.is_dir())
    {
        return Err(format!(
            "Refusing invalid or reparse canonical workspace root: {}",
            root_canon.display()
        ));
    }

    let logs = root.join("logs");
    if crate::uninstall::is_link_reparse_point(&logs) {
        return Err(format!(
            "Refusing to open symlink/junction logs folder: {}",
            logs.display()
        ));
    }
    match fs::symlink_metadata(&logs) {
        Ok(meta) if meta.is_dir() => {
            let logs_canon = fs::canonicalize(&logs).map_err(|e| {
                format!("Failed canonicalizing logs folder {}: {e}", logs.display())
            })?;
            if crate::uninstall::is_link_reparse_point(&logs_canon)
                || !logs_canon.starts_with(&root_canon)
                || logs_canon == root_canon
                || !has_no_reparse_ancestors(&root_canon, &logs_canon)
                || !fs::symlink_metadata(&logs_canon).is_ok_and(|m| m.is_dir())
            {
                return Err(format!(
                    "Refusing unsafe or escaping logs folder: {}",
                    logs.display()
                ));
            }
            Ok(logs_canon)
        }
        Ok(_) => Ok(root_canon),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(root_canon),
        Err(e) => Err(format!(
            "Failed inspecting logs folder {}: {e}",
            logs.display()
        )),
    }
}

/// Open the runtime `logs` directory (or runtime root if `logs` does not exist yet).
/// Strictly canonicalizes fail-closed and rejects symlink/junction `root` or `logs/` directories.
pub fn open_logs_folder(root: &Path) -> Result<(), String> {
    let target_canon = resolve_safe_logs_folder(root)?;
    let shell_path = canonical_path_for_win32_shell(&target_canon);
    let h_path = HSTRING::from(shell_path.as_os_str());
    let ret = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(h_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (ret.0 as isize) <= 32 {
        Err(format!("Failed to open logs folder ({})", ret.0 as isize))
    } else {
        Ok(())
    }
}

/// Safely open a specific crash report / log text file inside `root` (or fall back to `open_logs_folder`).
/// Strictly verifies a non-reparse regular file with `.log` or `.txt` extension inside `root` using
/// fail-closed `fs::canonicalize` and full reparse-ancestor validation (CWE-78/CWE-22/CWE-59 safe).
pub fn open_report_or_logs(root: &Path, report: Option<&Path>) -> Result<(), String> {
    if let Some(p) = report
        && let Ok(file_canon) = validate_shell_file_in_root(root, p, &["log", "txt"])
    {
        let shell_path = canonical_path_for_win32_shell(&file_canon);
        let h_path = HSTRING::from(shell_path.as_os_str());
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(h_path.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if (ret.0 as isize) > 32 {
            return Ok(());
        }
    }
    open_logs_folder(root)
}

/// Reveal and select a freshly created support bundle ZIP (or log/report file) in Windows Explorer,
/// falling back cleanly to `open_logs_folder(root)` if Shell selection is unavailable.
/// Strictly verifies a non-reparse regular `.zip`/`.log`/`.txt` file inside `root` using
/// fail-closed `fs::canonicalize` and full reparse-ancestor validation (CWE-78/CWE-22/CWE-59 safe).
pub fn reveal_file_in_explorer(root: &Path, file_path: &Path) -> Result<(), String> {
    if let Ok(file_canon) = validate_shell_file_in_root(root, file_path, &["zip", "log", "txt"]) {
        let hr_com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let _com_guard = FolderDialogComGuard(hr_com.is_ok());
        let shell_path = canonical_path_for_win32_shell(&file_canon);
        let h_path = HSTRING::from(shell_path.as_os_str());
        let pidl = unsafe { ILCreateFromPathW(&h_path) };
        if !pidl.is_null() {
            let res = unsafe { SHOpenFolderAndSelectItems(pidl, None, 0) };
            unsafe { ILFree(Some(pidl)) };
            if res.is_ok() {
                return Ok(());
            }
        }
    }
    open_logs_folder(root)
}

/// Parse the reported NVIDIA driver shader-heap size in MiB (e.g. `512 MiB`, `1024 MiB`,
/// `2048 MiB`, `2048 MB`, `2 GiB`, or `0x001ABC0F` hex/byte values) from
/// `LivingPrismEngine.exe nv-profile` stdout/stderr.
///
/// Safety guards:
/// - If any `0x001ABC0F` / `heap` / `profile` / `drs` line explicitly reports `"not set"` or
///   `"not found"`, returns `None` immediately (never falls through to VRAM/RAM lines!).
/// - Excludes lines mentioning VRAM / RAM / dedicated adapter memory from the Pass 2 fallback.
/// - Strips from `"recommended"` or `"--mb"` onward before extracting sizes (`64..=65536` MiB).
pub fn parse_nvidia_shader_heap_mb(output: &str) -> Option<u32> {
    fn is_ignored_line(low: &str) -> bool {
        low.contains("usage:")
            || low.contains("error:")
            || low.contains("failed")
            || low.contains("not found")
            || low.contains("not set")
    }

    fn is_heap_subject_line(low: &str) -> bool {
        low.contains("0x001abc0f")
            || low.contains("0x1abc0f")
            || low.contains("heap")
            || low.contains("profile")
            || low.contains("drs")
    }

    fn contains_ascii_word(haystack: &str, word: &str) -> bool {
        let hb = haystack.as_bytes();
        let wb = word.as_bytes();
        if wb.is_empty() || wb.len() > hb.len() {
            return false;
        }
        let mut start = 0usize;
        while let Some(rel) = haystack[start..].find(word) {
            let idx = start + rel;
            let left_ok = idx == 0 || !hb[idx - 1].is_ascii_alphanumeric();
            let right_idx = idx + wb.len();
            let right_ok = right_idx == hb.len() || !hb[right_idx].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
            start = idx + 1;
        }
        false
    }

    fn is_hardware_memory_line(low: &str) -> bool {
        low.contains("vram")
            || low.contains("dedicated")
            || low.contains("adapter")
            || contains_ascii_word(low, "ram")
    }

    fn strip_hint_suffix(line: &str) -> &str {
        let low = line.to_ascii_lowercase();
        let cut = ["recommended", "--mb"]
            .iter()
            .filter_map(|needle| low.find(needle))
            .min();
        match cut {
            Some(idx) => &line[..idx],
            None => line,
        }
    }

    fn extract_first_mb(line: &str) -> Option<u32> {
        let active = strip_hint_suffix(line);
        let bytes = active.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if !bytes[i].is_ascii_digit() {
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let end = i;
            if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
                continue;
            }
            let mut u = end;
            while u < bytes.len() && (bytes[u] == b' ' || bytes[u] == b'\t') {
                u += 1;
            }
            let rem = &bytes[u..];
            let (unit_len, is_gb) = if rem.len() >= 3 && rem[..3].eq_ignore_ascii_case(b"mib") {
                (3, false)
            } else if rem.len() >= 2 && rem[..2].eq_ignore_ascii_case(b"mb") {
                (2, false)
            } else if rem.len() >= 3 && rem[..3].eq_ignore_ascii_case(b"gib") {
                (3, true)
            } else if rem.len() >= 2 && rem[..2].eq_ignore_ascii_case(b"gb") {
                (2, true)
            } else {
                (0, false)
            };
            if unit_len == 0 {
                continue;
            }
            if rem
                .get(unit_len)
                .is_some_and(u8::is_ascii_alphanumeric)
            {
                continue;
            }
            if let Ok(val) = active[start..end].parse::<u32>() {
                if is_gb {
                    if (1..=64).contains(&val) {
                        return Some(val * 1024);
                    }
                } else if (64..=65_536).contains(&val) {
                    return Some(val);
                }
            }
        }
        None
    }

    /// Parse raw hex (`0x20000000` -> `512 MiB`) or decimal byte counts (`536870912` -> `512 MiB`)
    /// appearing AFTER a `0x001ABC0F` / `0x1ABC0F` DRS setting identifier.
    fn extract_drs_bytes_as_mb(line: &str) -> Option<u32> {
        let active = strip_hint_suffix(line);
        let low = active.to_ascii_lowercase();
        let after_key = if let Some(pos) = low.find("0x001abc0f") {
            &active[pos + "0x001abc0f".len()..]
        } else {
            let pos = low.find("0x1abc0f")?;
            &active[pos + "0x1abc0f".len()..]
        };
        const MIN_BYTES: u64 = 64 * 1024 * 1024;
        const MAX_BYTES: u64 = 65_536 * 1024 * 1024;
        for raw_tok in after_key.split(|c: char| !(c.is_ascii_alphanumeric())) {
            if raw_tok.is_empty() {
                continue;
            }
            let bytes_opt = if let Some(hex) = raw_tok
                .strip_prefix("0x")
                .or_else(|| raw_tok.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16).ok()
            } else if raw_tok.bytes().all(|b| b.is_ascii_digit()) {
                raw_tok.parse::<u64>().ok()
            } else {
                None
            };
            if let Some(b) = bytes_opt
                && (MIN_BYTES..=MAX_BYTES).contains(&b)
            {
                let mb = (b / (1024 * 1024)) as u32;
                if (64..=65_536).contains(&mb) {
                    return Some(mb);
                }
            }
        }
        None
    }

    // Pass 0 (fail-closed): if the tool explicitly reports the DRS/heap profile is unset/missing,
    // immediately return `None` so Pass 2 can NEVER misread an unrelated VRAM/RAM line!
    for line in output.lines() {
        let low = line.to_ascii_lowercase();
        if is_heap_subject_line(&low) && (low.contains("not set") || low.contains("not found")) {
            return None;
        }
    }

    // Pass 1a: strictly prefer lines explicitly referencing shader heap / DRS 0x001ABC0F / profile.
    // When `"shader heap"` appears on the line (e.g. `profile "Larp (shader heap)", ... (lookup "E:\16GB\..."), shader heap 2048 MiB`),
    // inspect the slice after the LAST `"shader heap"` first so folder names containing `16GB`/`512MB`
    // inside `(lookup "...")` can never hijack the reported heap size.
    for line in output.lines() {
        let low = line.to_ascii_lowercase();
        if is_ignored_line(&low) || !is_heap_subject_line(&low) {
            continue;
        }
        if let Some(pos) = low.rfind("shader heap") {
            let tail = &line[pos..];
            if let Some(mb) = extract_first_mb(tail) {
                return Some(mb);
            }
            if let Some(mb) = extract_drs_bytes_as_mb(tail) {
                return Some(mb);
            }
        }
        if let Some(mb) = extract_first_mb(line) {
            return Some(mb);
        }
        if let Some(mb) = extract_drs_bytes_as_mb(line) {
            return Some(mb);
        }
    }

    // Pass 1b: secondary preference for non-hardware-memory lines mentioning `current` or `size`.
    for line in output.lines() {
        let low = line.to_ascii_lowercase();
        if is_ignored_line(&low) || is_hardware_memory_line(&low) {
            continue;
        }
        if low.contains("current") || low.contains("size") {
            if let Some(mb) = extract_first_mb(line) {
                return Some(mb);
            }
            if let Some(mb) = extract_drs_bytes_as_mb(line) {
                return Some(mb);
            }
        }
    }

    // Pass 2: fallback to first `<N> MiB` / `<N> GiB` on any non-error, non-VRAM/RAM line.
    for line in output.lines() {
        let low = line.to_ascii_lowercase();
        if is_ignored_line(&low) || is_hardware_memory_line(&low) {
            continue;
        }
        if let Some(mb) = extract_first_mb(line) {
            return Some(mb);
        }
    }
    None
}

/// Fast, bounded probe running `<engine_exe> nv-profile` (`CREATE_NO_WINDOW`, 3-second timeout)
/// to read the active NVIDIA driver shader-heap size (`512` / `1024` / `2048` MiB).
/// Strictly read-only, rejects symlink/junction binaries, requires exit code 0, and kills on timeout.
pub fn probe_nvidia_shader_heap_mb(engine_exe: &Path) -> Option<u32> {
    if !engine_exe.is_file() || crate::uninstall::is_link_reparse_point(engine_exe) {
        return None;
    }
    let mut child = Command::new(engine_exe)
        .arg("nv-profile")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;

    const MAX_CAPTURE_BYTES: u64 = 64 * 1024;
    let out_handle = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = out.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
            buf
        })
    });
    let err_handle = child.stderr.take().map(|err| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.take(MAX_CAPTURE_BYTES).read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut exit_status = None;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(st)) => {
                exit_status = Some(st);
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => break,
        }
    }
    let Some(status) = exit_status else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };

    let mut combined = String::new();
    if let Some(h) = out_handle
        && let Ok(bytes) = h.join()
    {
        combined.push_str(&String::from_utf8_lossy(&bytes));
    }
    if let Some(h) = err_handle
        && let Ok(bytes) = h.join()
    {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&bytes));
    }

    if !status.success() {
        return None;
    }

    parse_nvidia_shader_heap_mb(&combined)
}

/// RAII wrapper around an elevated Win32 process handle returned by `ShellExecuteExW`.
/// Safely transferable across threads and guaranteed to call `CloseHandle` on drop.
pub struct ElevatedProcessHandle(HANDLE);

// SAFETY: Win32 kernel process `HANDLE` values are process-wide and safely moved across threads
// for `WaitForSingleObject` and `CloseHandle`.
unsafe impl Send for ElevatedProcessHandle {}

impl ElevatedProcessHandle {
    /// Wrap a raw Win32 process handle returned by `ShellExecuteExW`.
    pub(crate) fn from_raw(handle: HANDLE) -> Self {
        Self(handle)
    }

    /// Wait up to `timeout_ms` for the elevated process to exit.
    /// Returns `true` once the process has signaled/exited (or wait errored), `false` if still running.
    pub fn wait_slice(&self, timeout_ms: u32) -> bool {
        let res = unsafe { WaitForSingleObject(self.0, timeout_ms) };
        res != WAIT_TIMEOUT
    }

    /// Wait up to `max_wait` in 50 ms slices for the elevated process to finish.
    pub fn wait_bounded(&self, max_wait: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            if self.wait_slice(50) {
                return true;
            }
        }
        self.wait_slice(0)
    }
}

impl Drop for ElevatedProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// Build the exact `nv-profile --mb 2048` CLI argument list for `<engine_exe>`, always covering
/// BOTH `LivingPrismEngine.exe` AND `larp.exe` plus the active `engine_exe` filename if renamed
/// (matching `larpcity/larp#6808` so renamed/upgraded EXEs never silently fall back to 512 MiB).
pub fn build_nvidia_profile_install_args(engine_exe: &Path) -> Vec<String> {
    let mut exe_targets: Vec<String> = vec![
        "LivingPrismEngine.exe".to_string(),
        "larp.exe".to_string(),
    ];
    if let Some(file_name) = engine_exe.file_name().and_then(|n| n.to_str()) {
        let trimmed = file_name.trim();
        let safe_name = !trimmed.is_empty()
            && !trimmed
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\');
        if safe_name
            && !exe_targets
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            exe_targets.push(trimmed.to_string());
        }
    }

    let mut args = vec![
        "nv-profile".to_string(),
        "--mb".to_string(),
        NVIDIA_RECOMMENDED_SHADER_HEAP_MB.to_string(),
    ];
    for target in exe_targets {
        args.push("--exe".to_string());
        args.push(target);
    }
    args
}

/// Format [`build_nvidia_profile_install_args`] as a Win32 `ShellExecuteExW` parameter string,
/// quoting arguments containing whitespace or quotes per `CommandLineToArgvW` rules.
pub fn format_nvidia_profile_install_params(engine_exe: &Path) -> String {
    build_nvidia_profile_install_args(engine_exe)
        .into_iter()
        .map(|arg| quote_win32_cmdline_arg(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_win32_cmdline_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || c == '"') {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Request UAC elevation via `ShellExecuteExW("runas", SEE_MASK_NOCLOSEPROCESS)` to invoke
/// `<engine_exe> nv-profile --mb 2048 --exe LivingPrismEngine.exe --exe larp.exe [...]`,
/// explicitly distinguishing user UAC cancellation (`ERROR_CANCELLED`) from real failures
/// (reparse points, missing binary, ShellExecute error).
pub fn launch_nvidia_shader_heap_2048_elevated(
    root: &Path,
) -> Result<ElevatedLaunchOutcome, String> {
    let ws = WorkspacePaths::from_root(root);
    if crate::uninstall::is_reparse_point(&ws.root)
        || crate::uninstall::is_reparse_point(&ws.runtime_dir)
    {
        return Err(format!(
            "Refusing elevated execution inside symlink/reparse point: {}",
            ws.root.display()
        ));
    }
    let exe = ws.engine_exe().ok_or_else(|| {
        "LivingPrism Engine executable not found; unpack or install the engine first.".to_string()
    })?;
    if crate::uninstall::is_reparse_point(&exe) {
        return Err(format!(
            "Refusing elevated execution of symlink/reparse point binary: {}",
            exe.display()
        ));
    }
    let h_exe = HSTRING::from(exe.as_os_str());
    let h_dir = HSTRING::from(ws.root.as_os_str());
    let params = format_nvidia_profile_install_params(&exe);
    let h_params = HSTRING::from(params.as_str());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(h_exe.as_ptr()),
        lpParameters: PCWSTR(h_params.as_ptr()),
        lpDirectory: PCWSTR(h_dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        if is_uac_cancelled_error(&e) {
            return Ok(ElevatedLaunchOutcome::UserCancelled);
        }
        return Err(format!(
            "Failed launching elevated NVIDIA 2048 MB shader-heap profile ({e})"
        ));
    }
    if sei.hProcess.is_invalid() {
        Ok(ElevatedLaunchOutcome::Started(None))
    } else {
        Ok(ElevatedLaunchOutcome::Started(Some(ElevatedProcessHandle(
            sei.hProcess,
        ))))
    }
}

/// Request UAC elevation via `ShellExecuteExW("runas")` to invoke `<engine_exe> nv-profile --mb 2048`
/// so NVIDIA GPUs receive 2048 MiB driver shader-heap headroom in one click without CMD.
pub fn apply_nvidia_shader_heap_2048(root: &Path) -> Result<(), String> {
    match launch_nvidia_shader_heap_2048_elevated(root)? {
        ElevatedLaunchOutcome::Started(_) => Ok(()),
        ElevatedLaunchOutcome::UserCancelled => {
            Err("UAC elevation cancelled by user".to_string())
        }
    }
}

struct FolderDialogComGuard(bool);

impl Drop for FolderDialogComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct OwnedWin32Event(HANDLE);

// SAFETY: Win32 manual-reset event `HANDLE` values are process-wide kernel objects safe to
// signal (`SetEvent`) and wait on (`MsgWaitForMultipleObjects`) across threads; `CloseHandle`
// runs only once the final `Arc<OwnedWin32Event>` drops.
unsafe impl Send for OwnedWin32Event {}
unsafe impl Sync for OwnedWin32Event {}

impl Drop for OwnedWin32Event {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct SignalEventOnDrop(Arc<OwnedWin32Event>);

impl Drop for SignalEventOnDrop {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(self.0.0) };
    }
}

struct OwnerModalGuard(HWND);

impl OwnerModalGuard {
    fn lock(owner: HWND) -> Self {
        let _ = unsafe { EnableWindow(owner, false) };
        Self(owner)
    }
}

impl Drop for OwnerModalGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() && unsafe { IsWindow(Some(self.0)) }.as_bool() {
            let _ = unsafe { EnableWindow(self.0, true) };
            let _ = unsafe { SetForegroundWindow(self.0) };
        }
    }
}

fn show_folder_dialog_sta(
    owner: HWND,
    initial_dir: Option<&Path>,
    title: &str,
) -> Option<PathBuf> {
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let mut opts = unsafe { dialog.GetOptions() }.ok()?;
    opts |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
    unsafe { dialog.SetOptions(opts) }.ok()?;
    let h_title = HSTRING::from(title);
    let _ = unsafe { dialog.SetTitle(&h_title) };

    if let Some(dir) = initial_dir
        && dir.is_dir()
    {
        let h_dir = HSTRING::from(dir.as_os_str());
        if let Ok(item) =
            unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&h_dir, None) }
        {
            let _ = unsafe { dialog.SetFolder(&item) };
        }
    }

    let owner_opt = if owner.0.is_null() { None } else { Some(owner) };
    if unsafe { dialog.Show(owner_opt) }.is_err() {
        return None;
    }
    let item = unsafe { dialog.GetResult() }.ok()?;
    let pwstr = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    let chosen = unsafe { pwstr.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(pwstr.0 as *const _)) };
    chosen.map(PathBuf::from)
}

/// Open the native Windows Vista+ `IFileOpenDialog` folder picker with a caller-provided title.
/// Handles `S_OK`, `S_FALSE` (already STA), and `RPC_E_CHANGED_MODE` (already MTA -> dedicated
/// STA helper thread without cross-thread HWND deadlock, pumping UI messages while waiting).
pub fn pick_folder_dialog(owner: HWND, initial_dir: Option<&Path>, title: &str) -> Option<PathBuf> {
    let hr_init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr_init == RPC_E_CHANGED_MODE {
        let init_owned = initial_dir.map(Path::to_path_buf);
        let title_owned = title.to_string();

        let ev_raw = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let ev = Arc::new(OwnedWin32Event(ev_raw));
        let ev_worker = Arc::clone(&ev);

        let owned_by_cur_thread = !owner.0.is_null()
            && unsafe { GetWindowThreadProcessId(owner, None) } == unsafe { GetCurrentThreadId() };
        let _modal_guard = if owned_by_cur_thread {
            Some(OwnerModalGuard::lock(owner))
        } else {
            None
        };

        // NEVER pass a cross-thread `owner` HWND to `IFileOpenDialog::Show` on a helper thread
        // (attaching cross-thread input queues deadlocks modal message loops).
        let handle = std::thread::Builder::new()
            .name("livingprism-pick-folder".to_string())
            .spawn(move || {
                let _signal = SignalEventOnDrop(ev_worker);
                let hr_sta = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                if hr_sta.is_err() {
                    return None;
                }
                let _guard = FolderDialogComGuard(true);
                show_folder_dialog_sta(HWND::default(), init_owned.as_deref(), &title_owned)
            })
            .ok()?;

        if owned_by_cur_thread {
            let handles = [ev.0];
            'wait_loop: loop {
                let wait = unsafe { MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT) };
                if wait == WAIT_OBJECT_0 {
                    break 'wait_loop;
                }
                if wait == windows::Win32::Foundation::WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        if msg.message == WM_QUIT {
                            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
                            break 'wait_loop;
                        }
                        let _ = unsafe { TranslateMessage(&msg) };
                        unsafe { DispatchMessageW(&msg) };
                    }
                } else {
                    break 'wait_loop;
                }
            }
        }

        // Join helper thread before releasing `_modal_guard` (`Arc<OwnedWin32Event>` also guarantees
        // `CloseHandle` cannot run before `SetEvent` even on unwind).
        return handle.join().ok().flatten();
    }
    if hr_init.is_err() {
        return None;
    }
    let _guard = FolderDialogComGuard(true);
    show_folder_dialog_sta(owner, initial_dir, title)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_ntfs_junction(link: &Path, target: &Path) -> bool {
        Command::new("cmd")
            .args(["/D", "/S", "/C"])
            .raw_arg(format!(
                "\"mklink /J \"{}\" \"{}\"\"",
                link.display(),
                target.display()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn p2_6_shell_path_validation_rejects_missing_out_of_root_and_reparse_paths() {
        let base = std::env::temp_dir().join(format!(
            "livingprism_runner_p2_6_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);

        let ws = base.join("ws");
        let ws_logs = ws.join("logs");
        let ws_real_inner = ws.join("real_inner");
        let ws_no_logs = base.join("ws_no_logs");
        let ws_sibling = base.join("ws_evil");
        let outside = base.join("outside");
        let ws_junc_logs = base.join("ws_junc_logs");

        fs::create_dir_all(&ws_logs).unwrap();
        fs::create_dir_all(&ws_real_inner).unwrap();
        fs::create_dir_all(&ws_no_logs).unwrap();
        fs::create_dir_all(&ws_sibling).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&ws_junc_logs).unwrap();

        let valid_log = ws_logs.join("play.log");
        let valid_zip = ws_logs.join("LivingPrism-Support.zip");
        let bad_ext = ws_logs.join("payload.exe");
        let inner_log = ws_real_inner.join("inner.log");
        let sibling_log = ws_sibling.join("play.log");
        let outside_log = outside.join("secret.log");

        fs::write(&valid_log, "ok\n").unwrap();
        fs::write(&valid_zip, "PK\x05\x06").unwrap();
        fs::write(&bad_ext, "MZ").unwrap();
        fs::write(&inner_log, "inner\n").unwrap();
        fs::write(&sibling_log, "sibling\n").unwrap();
        fs::write(&outside_log, "secret\n").unwrap();

        let ws_canon = fs::canonicalize(&ws).unwrap();

        // 1. Legitimate regular files inside `ws` pass and return canonicalized paths inside `ws`.
        let canon_log = validate_shell_file_in_root(&ws, &valid_log, &["log", "txt"])
            .expect("valid .log inside root must pass");
        assert!(canon_log.starts_with(&ws_canon));
        assert_eq!(canon_log, fs::canonicalize(&valid_log).unwrap());

        let canon_zip = validate_shell_file_in_root(&ws, &valid_zip, &["zip", "log", "txt"])
            .expect("valid .zip inside root must pass");
        assert!(canon_zip.starts_with(&ws_canon));
        assert_eq!(canon_zip, fs::canonicalize(&valid_zip).unwrap());

        // Safe logs folder resolves canonicalized `logs/` when present, or `root` when absent.
        assert_eq!(
            resolve_safe_logs_folder(&ws).expect("valid logs dir must resolve"),
            fs::canonicalize(&ws_logs).unwrap()
        );
        assert_eq!(
            resolve_safe_logs_folder(&ws_no_logs).expect("missing logs dir falls back to root"),
            fs::canonicalize(&ws_no_logs).unwrap()
        );

        // Verbatim prefix stripping for Win32 Shell APIs handles drive, UNC, and Volume GUIDs.
        assert_eq!(
            canonical_path_for_win32_shell(Path::new(r"\\?\C:\Users\Test\logs\play.log")),
            PathBuf::from(r"C:\Users\Test\logs\play.log")
        );
        assert_eq!(
            canonical_path_for_win32_shell(Path::new(r"\\?\UNC\server\share\logs\play.log")),
            PathBuf::from(r"\\server\share\logs\play.log")
        );
        assert_eq!(
            canonical_path_for_win32_shell(Path::new(r"\\?\Volume{0000}\logs\play.log")),
            PathBuf::from(r"\\?\Volume{0000}\logs\play.log")
        );

        // 2. Non-existent target or non-existent root must be rejected (fail-closed).
        assert!(
            validate_shell_file_in_root(&ws, &ws_logs.join("missing.log"), &["log", "txt"])
                .is_err(),
            "non-existent file must be rejected"
        );
        assert!(
            validate_shell_file_in_root(&base.join("no_such_root"), &valid_log, &["log", "txt"])
                .is_err(),
            "non-existent root must be rejected"
        );
        assert!(
            resolve_safe_logs_folder(&base.join("no_such_root")).is_err(),
            "non-existent root must fail resolve_safe_logs_folder"
        );

        // 3. Out-of-root, dot-dot traversal, sibling prefix, disallowed extension, and dir targets must be rejected.
        assert!(
            validate_shell_file_in_root(&ws, &outside_log, &["log", "txt"]).is_err(),
            "out-of-root path must be rejected"
        );
        let traversal = ws_logs.join("..").join("..").join("outside").join("secret.log");
        assert!(
            validate_shell_file_in_root(&ws, &traversal, &["log", "txt"]).is_err(),
            "dot-dot escaping traversal must be rejected"
        );
        let in_root_dotdot = ws_logs.join("..").join("logs").join("play.log");
        assert!(
            validate_shell_file_in_root(&ws, &in_root_dotdot, &["log", "txt"]).is_err(),
            "dot-dot component must be rejected even inside root"
        );
        assert!(
            validate_shell_file_in_root(&ws, &sibling_log, &["log", "txt"]).is_err(),
            "sibling prefix directory must be rejected"
        );
        assert!(
            validate_shell_file_in_root(&ws, &bad_ext, &["zip", "log", "txt"]).is_err(),
            "non-allowlisted extension must be rejected"
        );
        assert!(
            validate_shell_file_in_root(&ws, &ws_logs, &["log", "txt"]).is_err(),
            "directory target must be rejected"
        );

        // 4. Symlink / NTFS junction rejection (escaping junction, in-root junction, reparse root, reparse logs/).
        let junc_out = ws.join("junc_out");
        let junc_inner = ws.join("junc_inner");
        let junc_root = base.join("junc_root");
        let junc_logs = ws_junc_logs.join("logs");

        let made_out = create_ntfs_junction(&junc_out, &outside);
        let made_inner = create_ntfs_junction(&junc_inner, &ws_real_inner);
        let made_root = create_ntfs_junction(&junc_root, &ws);
        let made_logs = create_ntfs_junction(&junc_logs, &outside);

        if made_out {
            assert!(
                validate_shell_file_in_root(&ws, &junc_out.join("secret.log"), &["log", "txt"])
                    .is_err(),
                "escaping NTFS junction ancestor must be rejected"
            );
            let _ = fs::remove_dir(&junc_out);
        }
        if made_inner {
            assert!(
                validate_shell_file_in_root(&ws, &junc_inner.join("inner.log"), &["log", "txt"])
                    .is_err(),
                "in-root NTFS junction ancestor must be rejected"
            );
            let _ = fs::remove_dir(&junc_inner);
        }
        if made_root {
            assert!(
                validate_shell_file_in_root(
                    &junc_root,
                    &junc_root.join("logs").join("play.log"),
                    &["log", "txt"],
                )
                .is_err(),
                "junction workspace root must be rejected"
            );
            assert!(
                resolve_safe_logs_folder(&junc_root).is_err(),
                "junction workspace root must be rejected by resolve_safe_logs_folder"
            );
            let _ = fs::remove_dir(&junc_root);
        }
        if made_logs {
            assert!(
                resolve_safe_logs_folder(&ws_junc_logs).is_err(),
                "reparse-point logs/ directory must be rejected"
            );
            // Safe headless check: fails closed BEFORE calling ShellExecuteW / ILCreateFromPathW!
            assert!(
                open_logs_folder(&ws_junc_logs).is_err(),
                "open_logs_folder must fail closed on reparse-point logs/"
            );
            assert!(
                open_report_or_logs(&ws_junc_logs, Some(&junc_logs.join("secret.log"))).is_err(),
                "open_report_or_logs must fail closed when both target and logs/ are reparse points"
            );
            assert!(
                reveal_file_in_explorer(&ws_junc_logs, &junc_logs.join("secret.log")).is_err(),
                "reveal_file_in_explorer must fail closed when both target and logs/ are reparse points"
            );
            let _ = fs::remove_dir(&junc_logs);
        }

        // Optional file symlink check when running with Developer Mode / SeCreateSymbolicLinkPrivilege.
        let sym_file = ws_logs.join("sym_play.log");
        if std::os::windows::fs::symlink_file(&valid_log, &sym_file).is_ok() {
            assert!(
                validate_shell_file_in_root(&ws, &sym_file, &["log", "txt"]).is_err(),
                "symlink target file must be rejected"
            );
            let _ = fs::remove_file(&sym_file);
        }

        let _ = fs::remove_dir_all(&base);
    }
}
