//! Traversal-speed and VRAM-footprint build flag policies for host ray-tracing
//! acceleration structures (`LARP_RT_FAST_TRACE`, `LARP_RT_MINIMIZE`).
//!
//! Adapted from Kelvaroq `raytracing/structures/trace_preference.rs`
//! (GPL-3.0-or-later) while preserving LivingPrism's `FastTraceMode` options.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
};

pub(super) const ALLOW_UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_UPDATE.0 as u32;
pub(super) const ALLOW_COMPACTION: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0 as u32;
pub(super) const PREFER_FAST_TRACE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
pub(super) const PREFER_FAST_BUILD: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_BUILD.0 as u32;
pub(super) const MINIMIZE_MEMORY: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_MINIMIZE_MEMORY.0 as u32;
pub(super) const PERFORM_UPDATE: u32 = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PERFORM_UPDATE.0 as u32;

const TITLE_FLAGS: u32 = 0x3F;

/// Traversal preference mode for `LARP_RT_FAST_TRACE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastTraceMode {
    Off,
    /// `PREFER_FAST_TRACE` on TLAS (`top`) only (default, per VODKA v0.5.0 `#66`
    /// and Kelvaroq `TopLevels` to avoid static BLAS size inflation, `C_LARGER` /
    /// `C_SCRATCH_SHORT` refusals, and indoor RT shadow holes).
    TlasOnly,
    /// `PREFER_FAST_TRACE` on static BLAS only (`LARP_RT_FAST_TRACE=blas`).
    BlasOnly,
    /// `PREFER_FAST_TRACE` on both TLAS and static non-`ALLOW_UPDATE` BLASes
    /// (opt-in via `LARP_RT_FAST_TRACE=static` or `all`; dynamic `ALLOW_UPDATE`
    /// BLASes keep the title's `PREFER_FAST_BUILD`).
    All,
}

pub(super) fn parse_fast_trace_mode(value: Option<&str>) -> FastTraceMode {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => FastTraceMode::Off,
        Some("all" | "static") => FastTraceMode::All,
        Some("blas") => FastTraceMode::BlasOnly,
        Some("" | "1" | "on" | "tlas" | "top") | None => FastTraceMode::TlasOnly,
        _ => FastTraceMode::TlasOnly,
    }
}

pub(super) fn fast_trace_mode() -> FastTraceMode {
    static MODE: OnceLock<FastTraceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_fast_trace_mode(std::env::var("LARP_RT_FAST_TRACE").ok().as_deref());
        tracing::info!(
            ?mode,
            "host ray tracing: PREFER_FAST_TRACE policy (LARP_RT_FAST_TRACE: default tlas, static/all, blas, 0 off)"
        );
        mode
    })
}

pub(super) fn apply_fast_trace_flags(mode: FastTraceMode, top: bool, flags: u32) -> u32 {
    let apply = match mode {
        FastTraceMode::Off => false,
        FastTraceMode::TlasOnly => top,
        FastTraceMode::BlasOnly => !top && flags & ALLOW_UPDATE == 0,
        FastTraceMode::All => top || flags & ALLOW_UPDATE == 0,
    };
    if apply {
        (flags & !PREFER_FAST_BUILD) | PREFER_FAST_TRACE
    } else {
        flags
    }
}

/// Auto-enable BLAS `MINIMIZE_MEMORY` when GPU VRAM budget is strictly under 9 GiB
/// (6–8 GiB cards & handhelds); >= 9 GiB GPUs stay untouched for maximum ray-trace speed.
pub(super) const MINIMIZE_UNDER: u64 = 9 << 30;

pub(super) fn minimize_for(setting: Option<&str>, room: Option<u64>) -> bool {
    match setting.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => room.is_some_and(|room| room > 0 && room < MINIMIZE_UNDER),
    }
}

fn room() -> Option<u64> {
    crate::cardmem::figures()
        .map(|f| f.budget)
        .filter(|&b| b > 0)
        .or_else(|| {
            crate::host::host_if_initialized()
                .map(|h| h.effective_gpu_memory())
                .filter(|&b| b > 0)
        })
}

pub(super) fn minimize() -> bool {
    static ONCE: OnceLock<bool> = OnceLock::new();
    *ONCE.get_or_init(|| {
        let setting = std::env::var("LARP_RT_MINIMIZE").ok();
        let room = room();
        let on = minimize_for(setting.as_deref(), room);
        tracing::info!(
            on,
            room_mb = room.unwrap_or(0) >> 20,
            under_mb = MINIMIZE_UNDER >> 20,
            "host ray tracing: bottom levels {} (LARP_RT_MINIMIZE: auto under 9 GiB VRAM, 1 always, 0 never)",
            if on { "built with MINIMIZE_MEMORY" } else { "built with the title's memory flags" }
        );
        on
    })
}

pub(super) fn with_memory(top: bool, flags: u32, minimize: bool) -> u32 {
    if minimize && !top { flags | MINIMIZE_MEMORY } else { flags }
}

/// Computes consistent host build flags across prebuild, full build, and in-place update.
pub(super) fn host_flags(top: bool, title: u32) -> u32 {
    let preferred = apply_fast_trace_flags(fast_trace_mode(), top, title);
    let host = with_memory(top, preferred, minimize());
    note(top, title, host);
    host
}

static SEEN: AtomicU64 = AtomicU64::new(0);

fn note(top: bool, title: u32, host: u32) {
    let bit = 1u64 << ((u32::from(top) << 5) | (title & TITLE_FLAGS & !PERFORM_UPDATE));
    if SEEN.load(Ordering::Relaxed) & bit != 0 || SEEN.fetch_or(bit, Ordering::Relaxed) & bit != 0 {
        return;
    }
    tracing::info!(
        "host ray tracing: the title builds {} levels with flags {:#04x} ({}); the host builds them with {:#04x} ({})",
        if top { "top" } else { "bottom" },
        title & !PERFORM_UPDATE,
        named(title & !PERFORM_UPDATE),
        host & !PERFORM_UPDATE,
        named(host & !PERFORM_UPDATE),
    );
}

fn named(flags: u32) -> String {
    let names = [
        (ALLOW_UPDATE, "ALLOW_UPDATE"),
        (ALLOW_COMPACTION, "ALLOW_COMPACTION"),
        (PREFER_FAST_TRACE, "PREFER_FAST_TRACE"),
        (PREFER_FAST_BUILD, "PREFER_FAST_BUILD"),
        (MINIMIZE_MEMORY, "MINIMIZE_MEMORY"),
        (PERFORM_UPDATE, "PERFORM_UPDATE"),
    ];
    let set: Vec<&str> = names.iter().filter(|(f, _)| flags & f != 0).map(|(_, n)| *n).collect();
    if set.is_empty() { "none".to_owned() } else { set.join(" | ") }
}

const SAMPLED: usize = 0;
const RESULT_TITLE: usize = 1;
const RESULT_HOST: usize = 2;
const SCRATCH_TITLE: usize = 3;
const SCRATCH_HOST: usize = 4;

static SIZES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const SAMPLES: u64 = 4096;

pub(super) fn sampling() -> bool {
    SIZES[SAMPLED].load(Ordering::Relaxed) < SAMPLES
}

pub(super) fn sample(title: (u64, u64), host: (u64, u64)) {
    let n = SIZES[SAMPLED].fetch_add(1, Ordering::Relaxed) + 1;
    if n > SAMPLES {
        return;
    }
    SIZES[RESULT_TITLE].fetch_add(title.0, Ordering::Relaxed);
    SIZES[RESULT_HOST].fetch_add(host.0, Ordering::Relaxed);
    SIZES[SCRATCH_TITLE].fetch_add(title.1, Ordering::Relaxed);
    SIZES[SCRATCH_HOST].fetch_add(host.1, Ordering::Relaxed);
    if matches!(n, 64 | 256 | 1024 | SAMPLES) {
        let at = |i: usize| SIZES[i].load(Ordering::Relaxed);
        let ratio = |a: u64, b: u64| if a == 0 { 1.0 } else { b as f64 / a as f64 };
        tracing::info!(
            "host ray tracing: first {n} flag-adjusted prebuilds size {:.2} MB of structures and \
             {:.2} MB of scratch with title flags, {:.2} MB ({:.3}x) and {:.2} MB ({:.3}x) with host flags",
            at(RESULT_TITLE) as f64 / 1_048_576.0,
            at(SCRATCH_TITLE) as f64 / 1_048_576.0,
            at(RESULT_HOST) as f64 / 1_048_576.0,
            ratio(at(RESULT_TITLE), at(RESULT_HOST)),
            at(SCRATCH_HOST) as f64 / 1_048_576.0,
            ratio(at(SCRATCH_TITLE), at(SCRATCH_HOST)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_trace_accepts_static_and_top_aliases() {
        assert_eq!(parse_fast_trace_mode(Some("static")), FastTraceMode::All);
        assert_eq!(parse_fast_trace_mode(Some(" STATIC ")), FastTraceMode::All);
        assert_eq!(parse_fast_trace_mode(Some("top")), FastTraceMode::TlasOnly);
    }

    #[test]
    fn minimize_memory_auto_gates_at_9_gib_and_never_touches_tlas() {
        let under = Some(8 << 30);
        let at_edge = Some(MINIMIZE_UNDER);
        let roomy = Some(16 << 30);

        // Auto mode: ON strictly below 9 GiB, OFF at/above 9 GiB or unknown.
        assert!(minimize_for(None, under));
        assert!(minimize_for(Some("auto"), under));
        assert!(!minimize_for(None, at_edge));
        assert!(!minimize_for(None, roomy));
        assert!(!minimize_for(None, Some(0)));
        assert!(!minimize_for(None, None));

        // Explicit overrides win regardless of GPU VRAM.
        for on in ["1", "on", "ON", "true", "yes"] {
            assert!(minimize_for(Some(on), roomy), "{on}");
            assert!(minimize_for(Some(on), None), "{on}");
        }
        for off in ["0", "off", "OFF", "false", "no"] {
            assert!(!minimize_for(Some(off), under), "{off}");
        }

        // Only BLASes receive MINIMIZE_MEMORY; TLASes never do.
        let base = PREFER_FAST_TRACE | ALLOW_COMPACTION;
        assert_eq!(with_memory(false, base, true), base | MINIMIZE_MEMORY);
        assert_eq!(with_memory(false, base, false), base);
        assert_eq!(with_memory(true, base, true), base);
        assert_eq!(with_memory(true, base, false), base);
    }

    #[test]
    fn flag_name_formatting_is_readable() {
        assert_eq!(named(0), "none");
        assert_eq!(
            named(ALLOW_COMPACTION | PREFER_FAST_TRACE | MINIMIZE_MEMORY),
            "ALLOW_COMPACTION | PREFER_FAST_TRACE | MINIMIZE_MEMORY"
        );
    }
}
