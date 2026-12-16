//! Parallel BVH build overlap and interval hazard tracking (`LARP_RT_BUILD_OVERLAP`).
//!
//! Adapted from Kelvaroq `raytracing/structures/build_overlap.rs` (GPL-3.0-or-later)
//! and unified with LivingPrism's scoped UAV barriers so disjoint same-level BVH
//! builds execute in parallel on the GPU while any level switch (`BLAS <-> TLAS`)
//! or destination / GPU-scratch / guest-scratch interval overlap inserts a barrier.

use std::collections::BTreeMap;
use std::sync::OnceLock;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether parallel BVH build overlap is enabled (`LARP_RT_BUILD_OVERLAP`,
/// default ON; `0`/`off`/`false`/`no` disables overlap and forces legacy
/// scratch slicing and per-build barriers).
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = wanted(std::env::var("LARP_RT_BUILD_OVERLAP").ok().as_deref());
        tracing::info!(
            on,
            "host ray tracing: parallel BVH build overlap (LARP_RT_BUILD_OVERLAP)"
        );
        on
    })
}

pub(super) fn wanted(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Computes the byte span of a title-supplied scratch slice at `at` (with `left`
/// bytes remaining in its backing buffer and `all` scratch addresses in the call).
///
/// With overlap enabled, each build receives its `requested` size clamped to
/// `left` (preventing false `C_SCRATCH_SHORT` refusals when two builds in one
/// batch reuse or overlap the title's scratch ring; [`BuildBatch`] inserts a
/// UAV barrier whenever active write intervals actually collide).
/// With overlap disabled (`LARP_RT_BUILD_OVERLAP=0`), falls back to legacy
/// `next - at` slicing.
pub(super) fn guest_bytes(at: u64, left: u64, all: &[u64], requested: u64, overlap: bool) -> u64 {
    if overlap {
        requested.min(left)
    } else {
        all.iter()
            .filter(|&&s| s > at)
            .min()
            .map_or(left, |&next| (next - at).min(left))
    }
}

/// Scratch backing for one BVH build: either a slice of the title's transient
/// GPU scratch buffer or an offset inside the layer's pooled scratch buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scratch {
    Guest { at: u64, gpu: u64 },
    Engine { offset: u64 },
}

impl Scratch {
    #[inline]
    pub(super) fn gpu(self, base: u64) -> u64 {
        match self {
            Scratch::Guest { gpu, .. } => gpu,
            Scratch::Engine { offset } => base + offset,
        }
    }

    #[inline]
    pub(super) fn guest_at(self) -> Option<u64> {
        match self {
            Scratch::Guest { at, .. } => Some(at),
            Scratch::Engine { .. } => None,
        }
    }

    #[inline]
    pub(super) fn is_guest(self) -> bool {
        matches!(self, Scratch::Guest { .. })
    }
}

/// Disjoint half-open `[start, end)` interval set maintained in merged canonical
/// order so overlap checks are exact in `O(log n)` with zero nested-interval gaps.
#[derive(Default)]
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn overlaps(&self, at: u64, bytes: u64) -> bool {
        bytes != 0
            && self
                .0
                .range(..at.saturating_add(bytes))
                .next_back()
                .is_some_and(|(_, &end)| end > at)
    }

    fn insert(&mut self, at: u64, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut start = at;
        let mut end = at.saturating_add(bytes);
        if let Some((&prev_start, &prev_end)) = self.0.range(..=start).next_back()
            && prev_end >= start
        {
            start = prev_start;
            end = end.max(prev_end);
            self.0.remove(&prev_start);
        }
        while let Some((&next_start, &next_end)) = self.0.range(start..=end).next() {
            end = end.max(next_end);
            self.0.remove(&next_start);
        }
        self.0.insert(start, end);
    }
}

/// Why a UAV barrier must precede a build in the current batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BarrierReason {
    None,
    /// Switched between bottom-level and top-level builds (protects BLAS->TLAS
    /// RAW and TLAS->BLAS in-place update WAR hazards).
    LevelSwitch,
    /// Destination, GPU scratch, or guest scratch intervals collided with an
    /// active in-flight build in the current parallel group.
    Overlap,
}

#[cfg(feature = "diagnostics")]
static OVERLAP_BARRIERS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static LEVEL_BARRIERS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(super) fn note_barrier(reason: BarrierReason) {
    match reason {
        BarrierReason::None => {}
        BarrierReason::LevelSwitch => {
            LEVEL_BARRIERS.fetch_add(1, Ordering::Relaxed);
        }
        BarrierReason::Overlap => {
            OVERLAP_BARRIERS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(not(feature = "diagnostics"))]
#[inline]
pub(super) fn note_barrier(_reason: BarrierReason) {}

#[cfg(feature = "diagnostics")]
pub(super) fn take_counts() -> (u64, u64) {
    (
        LEVEL_BARRIERS.swap(0, Ordering::Relaxed),
        OVERLAP_BARRIERS.swap(0, Ordering::Relaxed),
    )
}

/// Builds at one level can overlap while destination, GPU scratch, and guest
/// scratch ranges are all disjoint. Switching levels or hitting any overlapping
/// interval flushes the active wave with a UAV barrier.
#[derive(Default)]
pub(super) struct BuildBatch {
    top: Option<bool>,
    gpu: Ranges,
    guest: Ranges,
}

impl BuildBatch {
    /// Adds a build and reports whether a UAV barrier must precede it (and why).
    pub(super) fn push_build(
        &mut self,
        top: bool,
        dest: u64,
        result_size: u64,
        scratch_gpu: u64,
        scratch_size: u64,
        guest_scratch: Option<u64>,
    ) -> BarrierReason {
        let dest_bytes = result_size.max(1);
        let scratch_bytes = scratch_size.max(1);
        let level_switch = self.top.is_some_and(|old| old != top);
        let range_overlap = !level_switch
            && (self.gpu.overlaps(dest, dest_bytes)
                || self.gpu.overlaps(scratch_gpu, scratch_bytes)
                || guest_scratch.is_some_and(|at| self.guest.overlaps(at, scratch_bytes)));
        if level_switch || range_overlap {
            self.gpu = Ranges::default();
            self.guest = Ranges::default();
        }
        self.top = Some(top);
        self.gpu.insert(dest, dest_bytes);
        self.gpu.insert(scratch_gpu, scratch_bytes);
        if let Some(at) = guest_scratch {
            self.guest.insert(at, scratch_bytes);
        }
        if level_switch {
            BarrierReason::LevelSwitch
        } else if range_overlap {
            BarrierReason::Overlap
        } else {
            BarrierReason::None
        }
    }

    #[cfg(test)]
    pub(super) fn push(&mut self, top: bool, dest: u64, result_size: u64, scratch: u64, scratch_size: u64) -> bool {
        self.push_build(top, dest, result_size, scratch, scratch_size, None) != BarrierReason::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_switch_defaults_on_and_honors_opt_out() {
        assert!(wanted(None));
        assert!(wanted(Some("")));
        assert!(wanted(Some("1")));
        assert!(wanted(Some("on")));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!wanted(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn guest_bytes_allows_overlapping_scratch_when_enabled_and_slices_when_disabled() {
        let all = [0x1000, 0x1200, 0x2000];
        // With overlap ON, build at 0x1000 requesting 0x1000 bytes is NOT truncated to 0x200.
        assert_eq!(guest_bytes(0x1000, 0x4000, &all, 0x1000, true), 0x1000);
        // Clamped to remaining buffer capacity `left`.
        assert_eq!(guest_bytes(0x1000, 0x0800, &all, 0x1000, true), 0x0800);
        // With overlap OFF, legacy `next - at` slicing applies.
        assert_eq!(guest_bytes(0x1000, 0x4000, &all, 0x1000, false), 0x0200);
        assert_eq!(guest_bytes(0x2000, 0x4000, &all, 0x1000, false), 0x4000);
    }

    #[test]
    fn build_batch_detects_guest_scratch_and_dest_vs_scratch_collisions_and_nested_ranges() {
        let mut batch = BuildBatch::default();
        // Two disjoint BLASes overlap in parallel.
        assert_eq!(batch.push_build(false, 0x1000, 0x400, 0x8000, 0x400, Some(0x10000)), BarrierReason::None);
        assert_eq!(batch.push_build(false, 0x1400, 0x400, 0x8400, 0x400, Some(0x10400)), BarrierReason::None);
        // Guest scratch collision triggers Overlap even when GPU addresses differ.
        assert_eq!(batch.push_build(false, 0x2000, 0x400, 0x9000, 0x400, Some(0x10200)), BarrierReason::Overlap);
        // Cross collision: new build's scratch hits active build's destination.
        assert_eq!(batch.push_build(false, 0x3000, 0x400, 0x2100, 0x400, None), BarrierReason::Overlap);
        // Level switch triggers LevelSwitch.
        assert_eq!(batch.push_build(true, 0x4000, 0x400, 0xA000, 0x400, None), BarrierReason::LevelSwitch);

        // Disjoint interval merging keeps nested insertions sound.
        let mut r = Ranges::default();
        r.insert(100, 400); // [100, 500)
        r.insert(200, 100); // [200, 300) nested inside [100, 500)
        assert!(r.overlaps(350, 50));
        assert!(!r.overlaps(500, 50));
        assert!(!r.overlaps(50, 50));
    }
}
