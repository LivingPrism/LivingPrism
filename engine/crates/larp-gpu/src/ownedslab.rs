//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// [`HEAP`] on a UMA host (system memory the PC also needs).
const HEAP_UMA: u64 = 4 << 20;
/// The largest copy placed: one heap holds 16 of them at least (4 on UMA).
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;
/// Tighter slack for small-VRAM cards (`cardmem::tight_budget`) or UMA APUs,
/// avoiding pinning extra slab heaps when memory is tight.
const TIGHT_SLACK: u64 = 16 << 20;

fn heap_bytes(uma: bool) -> u64 {
    if uma { HEAP_UMA } else { HEAP }
}

fn slack_bytes(uma: bool, tight: bool) -> u64 {
    if uma || tight { TIGHT_SLACK } else { SLACK }
}

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
    /// The heap's bytes as counted into `Counts::kept`, so they are given
    /// back as counted.
    heap: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.heap, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit_in(next: u64, size: u64, heap: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= heap).then_some((at, end))
}

#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_in(next, size, HEAP)
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive, `kept` bytes of heaps kept, `heap`, and `slack`.
fn may_grow_with_slack(live: u64, kept: u64, size: u64, heap: u64, slack: u64) -> bool {
    kept.saturating_add(heap)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(slack)
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    /// The bytes of `heap`.
    size: u64,
    next: u64,
    book: Arc<Book>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

/// What a placement gave: the heap, offset, and lifetime guard (`None`: commit
/// on its own), plus any replaced heap to drop after unlocking `SLABS` so an
/// `ID3D12Heap` release never blocks other placements
/// (ported from `larpcity/larp` #6276 / `VictoryX-dev/Revive` #110, GPL-3.0-or-later).
struct Placing<H> {
    placed: Option<(H, u64, Placed)>,
    gone: Option<H>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    #[cfg(test)]
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        self.place_with(size, true, HEAP, SLACK, make)
    }

    #[cfg(test)]
    fn place_with(
        &mut self,
        size: u64,
        allow_grow: bool,
        heap_size: u64,
        slack: u64,
        make: impl FnOnce() -> Option<H>,
    ) -> Option<(H, u64, Placed)> {
        self.place_with_gone(size, allow_grow, heap_size, slack, make).placed
    }

    fn place_with_gone(
        &mut self,
        size: u64,
        allow_grow: bool,
        heap_size: u64,
        slack: u64,
        make: impl FnOnce() -> Option<H>,
    ) -> Placing<H> {
        let mut out = Placing { placed: None, gone: None };
        if size == 0 || size > LARGEST {
            return out;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit_in(n.next, bytes, n.size)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: n.book.clone(),
                bytes,
            };
            out.placed = Some((n.heap.clone(), at, placed));
            return out;
        }
        // The last heap is let go here: the copies in it hold it. Its book
        // goes now (an atomic); the heap is dropped by the caller after unlock.
        out.gone = self.now.take().map(|n| n.heap);
        if !allow_grow || !may_grow_with_slack(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, heap_size, slack) {
            return out;
        }
        let Some((at, end)) = fit_in(0, bytes, heap_size) else { return out };
        let Some(heap) = make() else { return out };
        counts.kept.fetch_add(heap_size, Relaxed);
        let book = Arc::new(Book { counts, heap: heap_size });
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            size: heap_size,
            next: end,
            book,
        });
        out.placed = Some((heap, at, placed));
        out
    }
}

static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &COUNTS,
    now: None,
});

/// A heap and an offset in it, never placed before, for a buffer of
/// `size` bytes, and the place to keep with the copy; `None` for a copy to
/// commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !on() {
        return None;
    }
    let uma = crate::host::uma_opt();
    let tight = crate::cardmem::tight_budget();
    let allow_grow = !(tight && crate::cardmem::figures().is_some_and(|f| f.used >= f.target()));
    let heap = heap_bytes(uma);
    let slack = slack_bytes(uma, tight);
    let p = SLABS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .place_with_gone(size, allow_grow, heap, slack, || make(heap));
    // Drop any replaced ID3D12Heap outside SLABS so driver release never stalls placements.
    drop(p.gone);
    p.placed
}

/// `LARP_OWNED_SLAB=0` (or `off`/`false`/`no`): every such copy committed
/// on its own, as before (rdna2-hybrid valve for A/B; read once).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_OWNED_SLAB").is_ok_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
        });
        tracing::info!(on, "owned copies: small ones placed in shared heaps (LARP_OWNED_SLAB)");
        on
    })
}

fn make(heap_size: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || "host copies of memory the GPU owns".to_owned());
    tracing::debug!(
        live_mb = COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (COUNTS.kept.load(Relaxed) + heap_size) >> 20,
        "host copies: a heap made for copies of memory the GPU owns"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }

    #[test]
    fn over_target_reuses_current_slab_without_growing_a_new_one() {
        let c = counts();
        let mut slabs = Slabs::<u32> { counts: c, now: None };
        let a = slabs.place_with(LARGEST, true, HEAP, TIGHT_SLACK, || Some(1)).unwrap();
        // Existing slab still has space even when growth is disallowed.
        let b = slabs.place_with(LARGEST, false, HEAP, TIGHT_SLACK, || unreachable!()).unwrap();
        assert_eq!((a.0, b.0), (1, 1));
        // Fill the rest of the first slab, then verify no new slab is created.
        let mut rest = Vec::new();
        for _ in 0..((HEAP / LARGEST) - 2) {
            rest.push(slabs.place_with(LARGEST, false, HEAP, TIGHT_SLACK, || unreachable!()).unwrap());
        }
        assert!(slabs.place_with(LARGEST, false, HEAP, TIGHT_SLACK, || unreachable!()).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);
        drop((a, b, rest));
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn heaps_and_slack_are_smaller_on_uma_only() {
        assert_eq!((heap_bytes(true), slack_bytes(true, false)), (4 << 20, 16 << 20));
        assert_eq!((heap_bytes(false), slack_bytes(false, false)), (16 << 20, 64 << 20));
        assert_eq!((heap_bytes(false), slack_bytes(false, true)), (16 << 20, 16 << 20));
        assert!(LARGEST <= heap_bytes(true) / 4);
        assert!(LARGEST <= heap_bytes(false) / 16);
    }

    #[test]
    fn replaced_heap_is_returned_for_off_lock_drop() {
        use std::sync::atomic::AtomicBool;

        struct DropSignal(Arc<AtomicBool>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                self.0.store(true, Relaxed);
            }
        }

        #[derive(Clone)]
        struct GuardHeap(#[allow(dead_code)] Arc<DropSignal>);

        let c = counts();
        let mut slabs = Slabs::<GuardHeap> { counts: c, now: None };
        let dropped_first = Arc::new(AtomicBool::new(false));
        let first_heap = GuardHeap(Arc::new(DropSignal(dropped_first.clone())));
        let p1 = slabs.place_with_gone(LARGEST, true, LARGEST, SLACK, || Some(first_heap));
        assert!(p1.gone.is_none());
        // Drop the caller's placement so only `slabs.now` holds `first_heap`.
        drop(p1.placed);
        assert!(!dropped_first.load(Relaxed));

        // Next placement rolls over to a new heap and returns `first_heap` in `gone`
        // without dropping it inside `place_with_gone`.
        let dropped_second = Arc::new(AtomicBool::new(false));
        let p2 = slabs.place_with_gone(LARGEST, true, LARGEST, SLACK, || {
            Some(GuardHeap(Arc::new(DropSignal(dropped_second.clone()))))
        });
        assert!(p2.placed.is_some());
        assert!(p2.gone.is_some());
        assert!(
            !dropped_first.load(Relaxed),
            "replaced heap must stay alive until caller drops `gone` outside the lock"
        );
        drop(p2.gone);
        assert!(dropped_first.load(Relaxed));
    }
}
