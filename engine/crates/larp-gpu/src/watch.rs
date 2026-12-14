//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`larp-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! A system call writing into a guarded block fails (none is known to).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it, with 4 KiB sub-page bitmasks when `LARP_DIRTY_4K`
/// is active).
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

const FOUND_RETAIN: usize = 16_384;
const FOUND_MAX: usize = AHEAD_MAX * (PAGE / KERNEL_PAGE);
const FOUND_STALE_ASKS: u32 = 256;

/// Per-block (64 KiB) epoch table (or `LARP_EPOCH_SHIFT` up to 30).
/// Incremented for only the block(s) touched whenever a guarded block is
/// opened, remapped, written through a journal update, or aliased.
/// Zero-initialized so the 8 MiB table lives in `.bss` (0 bytes on disk)
/// instead of `.data`.
const REGION_BUCKETS: usize = 1 << 20; // 64 GiB of 64 KiB blocks before two share a bucket
static REGION_EPOCHS: [AtomicU64; REGION_BUCKETS] =
    [const { AtomicU64::new(0) }; REGION_BUCKETS];

#[inline]
fn region_shift() -> usize {
    static SHIFT: OnceLock<usize> = OnceLock::new();
    *SHIFT.get_or_init(|| {
        std::env::var("LARP_EPOCH_SHIFT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(16, |s| s.clamp(16, 30))
    })
}

#[inline]
fn bump_region_epochs(start: usize, end: usize) {
    if start >= end {
        return;
    }
    let shift = region_shift();
    let first = start >> shift;
    let last = (end - 1) >> shift;
    let count = last - first + 1;
    if count >= REGION_BUCKETS {
        for slot in &REGION_EPOCHS {
            slot.fetch_add(1, Ordering::Release);
        }
    } else {
        for r in first..=last {
            REGION_EPOCHS[r & (REGION_BUCKETS - 1)].fetch_add(1, Ordering::Release);
        }
    }
}

/// Hash of the per-block write/remap epochs across `[start, end)`.
#[inline]
pub(crate) fn region_epoch(start: usize, end: usize) -> u64 {
    if start >= end {
        return 0;
    }
    let shift = region_shift();
    let first = start >> shift;
    let last = (end - 1) >> shift;
    let count = last - first + 1;
    let mut hash = 0x517c_c1b7_2722_0a95u64;
    if count >= REGION_BUCKETS {
        for slot in &REGION_EPOCHS {
            hash = hash
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(slot.load(Ordering::Acquire));
        }
    } else {
        for r in first..=last {
            hash = hash
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .wrapping_add(REGION_EPOCHS[r & (REGION_BUCKETS - 1)].load(Ordering::Acquire));
        }
    }
    hash
}

/// Monotonic asking counter; 0 means "never".
static ASKED: AtomicU64 = AtomicU64::new(0);

/// Serializes `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` with recording its
/// cleared pages into [`JOURNALS`] so concurrent askers cannot miss a reset,
/// striped by 64 MiB address stripe so disjoint allocations run in parallel.
const WW_STRIPE_SHIFT: usize = 26;
const WW_SHARDS: usize = 64;
const JOURNAL_PAGE_STRIPE_SHIFT: usize = WW_STRIPE_SHIFT - 16; // 1024 * 64 KiB = 64 MiB
const JOURNAL_SHARDS: usize = WW_SHARDS;
static WRITE_WATCH_LOCKS: [Mutex<()>; WW_SHARDS] = [const { Mutex::new(()) }; WW_SHARDS];
static JOURNALS: [RwLock<crate::shadow::cold_skip::Written>; JOURNAL_SHARDS] =
    [const { RwLock::new(crate::shadow::cold_skip::Written::new()) }; JOURNAL_SHARDS];
/// With `LARP_DIRTY_4K`: `(last_ask, prev_ask, mask_4k)` per 64 KiB page for
/// writes reported by `GetWriteWatch`, sharded identically to [`JOURNALS`].
static SUB_JOURNALS: [RwLock<BTreeMap<usize, (u64, u64, u16)>>; JOURNAL_SHARDS] =
    [const { RwLock::new(BTreeMap::new()) }; JOURNAL_SHARDS];
/// In-flight guarded write notes between `guard()` releasing `GUARDS` and
/// `journal_record_and_read_into()` updating `JOURNALS`, per journal shard.
static PENDING_JOURNAL_NOTES: [AtomicUsize; JOURNAL_SHARDS] =
    [const { AtomicUsize::new(0) }; JOURNAL_SHARDS];

#[cfg(test)]
thread_local! {
    static DIRTY4K_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn dirty4k_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// Whether refreshes of stale write-watched pages copy only the 4 KiB sub-pages
/// reported by `GetWriteWatch` (`LARP_DIRTY_4K=0` disables; on by default).
pub(crate) fn dirty4k() -> bool {
    #[cfg(test)]
    if let Some(enabled) = DIRTY4K_HERE.get() {
        return enabled;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_DIRTY_4K").ok();
        dirty4k_enabled(raw.as_deref())
    })
}

/// Populates `out` (cleared first) with `(page, last_ask, prev_ask, mask_4k)`
/// entries in page order for `[start, end)` when `LARP_DIRTY_4K` is enabled.
pub(crate) fn subpages_into(start: usize, end: usize, out: &mut Vec<(usize, u64, u64, u16)>) {
    out.clear();
    if !dirty4k() || start >= end {
        return;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if first >= last {
        return;
    }
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    if s0 == s1 {
        let sub = SUB_JOURNALS[journal_shard(first)]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        out.extend(sub.range(first..last).map(|(&p, &(a, b, m))| (p, a, b, m)));
        return;
    }
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let sub = SUB_JOURNALS[stripe & (JOURNAL_SHARDS - 1)]
            .read()
            .unwrap_or_else(|e| e.into_inner());
        out.extend(sub.range(lo..hi).map(|(&p, &(a, b, m))| (p, a, b, m)));
    }
}

/// Returns `(page, last_ask, prev_ask, mask_4k)` entries in page order for
/// `[start, end)` when `LARP_DIRTY_4K` is enabled.
#[allow(dead_code)]
pub(crate) fn subpages(start: usize, end: usize) -> Vec<(usize, u64, u64, u16)> {
    let mut out = Vec::new();
    subpages_into(start, end, &mut out);
    out
}

#[inline]
fn journal_shard(page: usize) -> usize {
    (page >> JOURNAL_PAGE_STRIPE_SHIFT) & (JOURNAL_SHARDS - 1)
}

fn journal_shard_read(shard: usize) -> std::sync::RwLockReadGuard<'static, crate::shadow::cold_skip::Written> {
    let lock = &JOURNALS[shard];
    let g = match lock.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, shard as u64);
            let g = lock.read().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(1);
    g
}

fn journal_shard_write(shard: usize) -> std::sync::RwLockWriteGuard<'static, crate::shadow::cold_skip::Written> {
    let lock = &JOURNALS[shard];
    let g = match lock.try_write() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::JournalLock, shard as u64);
            let g = lock.write().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[1].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[3].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(1);
    g
}

#[cfg(test)]
fn journal_read_range(first: usize, last: usize) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    journal_read_range_into(first, last, None, &mut out);
    out
}

fn journal_read_range_into(
    first: usize,
    last: usize,
    mut marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) {
    if first >= last {
        return;
    }
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    if s0 == s1 {
        let j = journal_shard_read(journal_shard(first));
        j.extend_noted(first, last, marks, out);
        return;
    }
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let j = journal_shard_read(stripe & (JOURNAL_SHARDS - 1));
        j.extend_noted(lo, hi, marks.as_deref_mut(), out);
    }
}

#[cfg(test)]
fn journal_record_and_read(
    pages: &[(usize, u16)],
    now: u64,
    first: usize,
    last: usize,
    kernel_sub: bool,
) -> Vec<(usize, u64)> {
    let mut out = Vec::new();
    journal_record_and_read_into(pages, now, first, last, kernel_sub, None, &mut out);
    out
}

fn record_sub_entry(
    sub: &mut BTreeMap<usize, (u64, u64, u16)>,
    page: usize,
    now: u64,
    before: u64,
    mask: u16,
) {
    if before > now {
        // Out-of-order write: JOURNALS kept `before`, so never regress `entry.0`
        // and conservatively force a full-page copy.
        if let Some(entry) = sub.get_mut(&page) {
            entry.0 = entry.0.max(before);
            entry.2 = u16::MAX;
        } else {
            sub.insert(page, (before, 0, u16::MAX));
        }
    } else if before == now {
        if let Some(entry) = sub.get_mut(&page) {
            if entry.0 == now {
                entry.2 |= mask;
            } else if entry.0 > now {
                entry.2 = u16::MAX;
            }
        }
    } else if let Some(entry) = sub.get_mut(&page)
        && entry.0 > now
    {
        // A newer asking already landed in SUB_JOURNALS out of order: keep its
        // timestamp and conservatively promote to whole-page copy.
        entry.2 = u16::MAX;
    } else {
        sub.insert(page, (now, before, mask));
    }
}

/// Promotes or resets sub-page tracking on non-kernel whole-page writes so a
/// dirty byte can never be skipped by a stale 4 KiB bitmask.
fn promote_sub_whole(
    sub: &mut BTreeMap<usize, (u64, u64, u16)>,
    page: usize,
    now: u64,
    before: u64,
) {
    if let Some(entry) = sub.get_mut(&page) {
        if entry.0 > now {
            entry.2 = u16::MAX;
        } else {
            let prev = if entry.0 == now { entry.1 } else { before };
            *entry = (now.max(before), prev, u16::MAX);
        }
    }
}

fn journal_record_and_read_into(
    pages: &[(usize, u16)],
    now: u64,
    first: usize,
    last: usize,
    kernel_sub: bool,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) {
    let d4k = dirty4k();
    let track_sub = kernel_sub && d4k;
    let clear_sub = !kernel_sub && d4k;
    if pages.is_empty() {
        if first < last {
            journal_read_range_into(first, last, marks, out);
        }
        return;
    }
    let single = if first < last {
        let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
        let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
        (s0 == s1 && pages.iter().all(|&(p, _)| (p >> JOURNAL_PAGE_STRIPE_SHIFT) == s0)).then_some(s0)
    } else {
        let s0 = pages[0].0 >> JOURNAL_PAGE_STRIPE_SHIFT;
        pages
            .iter()
            .all(|&(p, _)| (p >> JOURNAL_PAGE_STRIPE_SHIFT) == s0)
            .then_some(s0)
    };
    if let Some(s0) = single {
        let shard = s0 & (JOURNAL_SHARDS - 1);
        let mut prevs: Vec<(usize, u64, u16)> = Vec::new();
        {
            let mut j = journal_shard_write(shard);
            for &(page, mask) in pages {
                let before = j.insert(page, now).unwrap_or(0);
                bump_region_epochs(page * PAGE, (page + 1) * PAGE);
                if d4k {
                    prevs.push((page, before, mask));
                }
            }
            if first < last {
                j.extend_noted(first, last, marks, out);
            }
        }
        if track_sub && !prevs.is_empty() {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            for (page, before, mask) in prevs {
                record_sub_entry(&mut sub, page, now, before, mask);
            }
        } else if clear_sub && !prevs.is_empty() {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            for (page, before, _) in prevs {
                promote_sub_whole(&mut sub, page, now, before);
            }
        }
        return;
    }
    let mut i = 0;
    while i < pages.len() {
        let stripe = pages[i].0 >> JOURNAL_PAGE_STRIPE_SHIFT;
        let shard = stripe & (JOURNAL_SHARDS - 1);
        let mut prevs: Vec<(usize, u64, u16)> = Vec::new();
        {
            let mut j = journal_shard_write(shard);
            while i < pages.len() && (pages[i].0 >> JOURNAL_PAGE_STRIPE_SHIFT) == stripe {
                let (page, mask) = pages[i];
                let before = j.insert(page, now).unwrap_or(0);
                bump_region_epochs(page * PAGE, (page + 1) * PAGE);
                if d4k {
                    prevs.push((page, before, mask));
                }
                i += 1;
            }
        }
        if track_sub && !prevs.is_empty() {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            for (page, before, mask) in prevs {
                record_sub_entry(&mut sub, page, now, before, mask);
            }
        } else if clear_sub && !prevs.is_empty() {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            for (page, before, _) in prevs {
                promote_sub_whole(&mut sub, page, now, before);
            }
        }
    }
    if first < last {
        journal_read_range_into(first, last, marks, out);
    }
}

fn journal_record_range(first: usize, last: usize, now: u64) {
    if first >= last {
        return;
    }
    let clear_sub = dirty4k();
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let shard = stripe & (JOURNAL_SHARDS - 1);
        let mut prevs: Vec<(usize, u64)> = Vec::new();
        {
            let mut j = journal_shard_write(shard);
            for page in lo..hi {
                let before = j.insert(page, now).unwrap_or(0);
                if clear_sub {
                    prevs.push((page, before));
                }
            }
            bump_region_epochs(lo * PAGE, hi * PAGE);
        }
        if clear_sub && !prevs.is_empty() {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            for (page, before) in prevs {
                promote_sub_whole(&mut sub, page, now, before);
            }
        }
    }
}

#[cfg(test)]
fn journal_clear_range(first: usize, last: usize) {
    if first >= last {
        return;
    }
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let shard = stripe & (JOURNAL_SHARDS - 1);
        {
            let mut j = journal_shard_write(shard);
            j.clear_range(lo, hi);
        }
        {
            let mut sub = SUB_JOURNALS[shard].write().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<usize> = sub.range(lo..hi).map(|(&p, _)| p).collect();
            for p in keys {
                sub.remove(&p);
            }
        }
    }
}

#[allow(dead_code)]
enum WwGuard {
    One(std::sync::MutexGuard<'static, ()>),
    Many(Vec<std::sync::MutexGuard<'static, ()>>),
}

fn ww_shard_indices(start: usize, end: usize) -> Vec<usize> {
    if start >= end {
        return vec![(start >> WW_STRIPE_SHIFT) & (WW_SHARDS - 1)];
    }
    let first = start >> WW_STRIPE_SHIFT;
    let last = (end - 1) >> WW_STRIPE_SHIFT;
    if last - first + 1 >= WW_SHARDS {
        return (0..WW_SHARDS).collect();
    }
    let mut shards: Vec<usize> = (first..=last).map(|s| s & (WW_SHARDS - 1)).collect();
    shards.sort_unstable();
    shards.dedup();
    shards
}

fn lock_write_watch(start: usize, end: usize) -> WwGuard {
    if start >= end {
        let shard = (start >> WW_STRIPE_SHIFT) & (WW_SHARDS - 1);
        return WwGuard::One(WRITE_WATCH_LOCKS[shard].lock().unwrap_or_else(|e| e.into_inner()));
    }
    let first = start >> WW_STRIPE_SHIFT;
    let last = (end - 1) >> WW_STRIPE_SHIFT;
    if first == last {
        let shard = first & (WW_SHARDS - 1);
        return WwGuard::One(WRITE_WATCH_LOCKS[shard].lock().unwrap_or_else(|e| e.into_inner()));
    }
    let guards = ww_shard_indices(start, end)
        .into_iter()
        .map(|shard| WRITE_WATCH_LOCKS[shard].lock().unwrap_or_else(|e| e.into_inner()))
        .collect();
    WwGuard::Many(guards)
}

struct Ahead {
    /// Sorted, non-overlapping `(first_page, last_page)` intervals asked ahead.
    ranges: Vec<(usize, usize)>,
    /// The asking standing for `ranges`.
    asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ranges` stays, until [`ask_once_end`].
    kept: bool,
}

static AHEAD: RwLock<Ahead> = RwLock::new(Ahead {
    ranges: Vec::new(),
    asked: 0,
    kept: false,
});

/// Mirrors `Ahead::ranges` non-empty so callers skip `AHEAD` when inactive.
static AHEAD_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Mirrors `Ahead::kept` so callers can skip redundant `ask_ahead` /
/// `ask_ahead_done` work without acquiring `GUARDS` or `AHEAD`.
static KEPT: AtomicBool = AtomicBool::new(false);

/// Count of [`ask_once`] calls currently in flight between [`ask_once_begin`]
/// and [`ask_once_finish`]: [`writes_fresh`] answers are not fresh meanwhile
/// ([`fresh_answer`]).
static ONCE_IN_FLIGHT: AtomicU32 = AtomicU32::new(0);

/// Whether a submission-wide `ask_once` is currently active.
pub(crate) fn kept() -> bool {
    KEPT.load(Ordering::Acquire)
}

/// Sorts and merges overlapping or adjacent `[first, last)` page runs in
/// `ahead` so `ahead_covers` can answer queries in O(log K) via binary search.
fn normalize_ahead(ahead: &mut Vec<(usize, usize)>) {
    if ahead.len() <= 1 {
        return;
    }
    ahead.sort_unstable();
    let mut write = 0usize;
    for read in 1..ahead.len() {
        let (start, end) = ahead[read];
        if start <= ahead[write].1 {
            ahead[write].1 = ahead[write].1.max(end);
        } else {
            write += 1;
            ahead[write] = (start, end);
        }
    }
    ahead.truncate(write + 1);
}

/// Inserts `[first, last)` into an already-normalized (sorted, disjoint,
/// non-adjacent) `ahead` vector, merging any overlapping or adjacent runs in
/// place so `ahead_covers` remains valid immediately after every insert.
fn insert_ahead_run(ahead: &mut Vec<(usize, usize)>, mut first: usize, mut last: usize) {
    if first >= last {
        return;
    }
    let lo = ahead.partition_point(|&(_, b)| b < first);
    let mut hi = lo;
    while hi < ahead.len() && ahead[hi].0 <= last {
        first = first.min(ahead[hi].0);
        last = last.max(ahead[hi].1);
        hi += 1;
    }
    if lo == hi {
        ahead.insert(lo, (first, last));
    } else {
        ahead[lo] = (first, last);
        if hi > lo + 1 {
            ahead.drain(lo + 1..hi);
        }
    }
}

/// Whether the normalized (sorted, disjoint) page runs in `ahead` cover
/// `[first, last)`.
#[inline]
fn ahead_covers(ahead: &[(usize, usize)], first: usize, last: usize) -> bool {
    let i = ahead.partition_point(|&(a, _)| a <= first);
    i > 0 && first <= last && last <= ahead[i - 1].1
}

/// Asks about any non-view byte ranges in `ranges` not yet covered by `ahead`
/// (already normalized), merging each successful ask into `ahead` immediately
/// so later ranges covered by the union of earlier asks in the same batch do
/// not trigger redundant kernel calls. Returns the raw `(first, last)` page
/// pairs passed to `ask` for `calls::covering` diagnostics.
fn ask_once_uncovered(
    ahead: &mut Vec<(usize, usize)>,
    ranges: &[(usize, usize)],
    mut is_known_view: impl FnMut(usize) -> bool,
    mut ask: impl FnMut(usize, usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut added = Vec::new();
    for &(start, end) in ranges {
        if start >= end {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if ahead_covers(ahead, first, last) {
            continue;
        }
        if is_known_view(first) {
            continue;
        }
        if ask(first, last) {
            added.push((first, last));
            insert_ahead_run(ahead, first, last);
        }
    }
    added
}

fn trim_found(found: &mut Vec<usize>, stale: &mut u32) {
    if found.capacity() > FOUND_RETAIN {
        *stale += 1;
        if *stale >= FOUND_STALE_ASKS {
            found.truncate(FOUND_RETAIN);
            found.shrink_to(FOUND_RETAIN);
            *stale = 0;
        }
    } else {
        *stale = 0;
    }
    if found.len() > FOUND_MAX {
        found.truncate(FOUND_RETAIN);
        found.shrink_to(FOUND_RETAIN);
    }
}

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in one run). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    if kept() {
        return;
    }
    let _zone = larp_tracy::zone!("write watch: ask ahead");
    let covered = ask_ahead_ranges(ranges, false);
    if covered.is_empty() {
        return;
    }
    let final_now = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    if ahead.kept {
        return;
    }
    ahead.ranges = covered;
    ahead.asked = final_now;
    AHEAD_ACTIVE.store(!ahead.ranges.is_empty(), Ordering::Release);
    #[cfg(feature = "diagnostics")]
    calls::covering(&ahead.ranges, ranges);
}

fn ask_ahead_ranges(ranges: &[(usize, usize)], allow_singletons: bool) -> Vec<(usize, usize)> {
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1)
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    // Known views would fail the asking of every run they are in: left to
    // `writes`, which guards them.
    {
        let before = pieces.len();
        pieces.retain(|p| !known_view(p.0 * PAGE));
        for _ in pieces.len()..before {
            crate::vmcalls::spared();
        }
    }
    if pieces.is_empty() || (!allow_singletons && pieces.len() < 2) {
        return Vec::new();
    }
    pieces.sort_unstable();
    let mut covered = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= last + AHEAD_GAP
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        if k - i >= 2 {
            ask_run(&pieces[i..k], &mut covered);
        } else if allow_singletons
            && !ahead_covers(&covered, first, last)
            && ask_kernel(first, last)
        {
            insert_ahead_run(&mut covered, first, last);
        }
        i = k;
    }
    normalize_ahead(&mut covered);
    covered
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in one run the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    if us >= 1000 {
        SLOW[0].fetch_add(1, Ordering::Relaxed);
        SLOW[1].fetch_add(us, Ordering::Relaxed);
    }
    SLOW[2].fetch_max(us, Ordering::Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, Ordering::Relaxed))
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if kept() || !AHEAD_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    if !ahead.kept {
        ahead.ranges.clear();
        AHEAD_ACTIVE.store(false, Ordering::Release);
    }
}

/// A submission asks the kernel once, before its first refresh, about
/// every range its lists refresh: asks about `ranges` as [`ask_ahead`]
/// does, and lets that asking stand until [`ask_once_end`].
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    let _zone = larp_tracy::zone!("write watch: one asking");
    let marked = ask_once_begin(ranges);
    ask_once_finish(ranges, marked);
}

fn ask_once_begin(ranges: &[(usize, usize)]) -> bool {
    ask_once_end();
    ONCE_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    let covered = ask_ahead_ranges(ranges, false);
    if covered.is_empty() {
        return true;
    }
    let final_now = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    ahead.ranges = covered;
    ahead.asked = final_now;
    AHEAD_ACTIVE.store(!ahead.ranges.is_empty(), Ordering::Release);
    #[cfg(feature = "diagnostics")]
    calls::covering(&ahead.ranges, ranges);
    true
}

fn ask_once_finish(ranges: &[(usize, usize)], marked: bool) {
    let mut covered = {
        let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
        ahead.ranges.clone()
    };
    let added = ask_once_uncovered(
        &mut covered,
        ranges,
        |first| {
            if known_view(first * PAGE) {
                crate::vmcalls::spared();
                true
            } else {
                false
            }
        },
        ask_kernel,
    );
    let final_now = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    ahead.ranges = covered;
    ahead.asked = final_now;
    ahead.kept = !ahead.ranges.is_empty();
    KEPT.store(ahead.kept, Ordering::Release);
    AHEAD_ACTIVE.store(ahead.kept, Ordering::Release);
    if marked {
        ONCE_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
    }
    drop(ahead);
    #[cfg(feature = "diagnostics")]
    if !added.is_empty() {
        calls::covering(&added, ranges);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = added;
}

fn fresh_answer(once_in_flight: u32) -> bool {
    once_in_flight == 0
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if !kept() && !AHEAD_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    ahead.kept = false;
    KEPT.store(false, Ordering::Release);
    AHEAD_ACTIVE.store(false, Ordering::Release);
    ahead.ranges.clear();
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    if !kept() || len == 0 {
        return;
    }
    let mut ahead = AHEAD.write().unwrap_or_else(|e| e.into_inner());
    if !ahead.kept {
        return;
    }
    let now = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
    ahead.asked = now;
    journal_record_range(at / PAGE, at.saturating_add(len).div_ceil(PAGE), now);
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`].
fn ask_run(pieces: &[(usize, usize)], covered: &mut Vec<(usize, usize)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if ask_kernel(first, last) {
        covered.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, covered);
    ask_run(b, covered);
}

/// Runs `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` for page range `[first, last)`
/// while caller holds `lock_write_watch(first * PAGE, last * PAGE)`.
fn query_write_watch_locked(
    first: usize,
    last: usize,
    site: u8,
) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    if first >= last {
        return Some(Vec::new());
    }
    let needed = (last - first) * (PAGE / KERNEL_PAGE);
    if needed == 0 {
        return Some(Vec::new());
    }
    thread_local! {
        static FOUND: std::cell::RefCell<(Vec<usize>, u32)> =
            const { std::cell::RefCell::new((Vec::new(), 0)) };
    }
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let max_pages = last - first;
    let (failed, pages) = FOUND.with(|cell| {
        let (found, stale) = &mut *cell.borrow_mut();
        if found.len() < needed {
            found.resize(needed, 0);
            *stale = 0;
        }
        let mut count = needed;
        let mut granularity = 0u32;
        // SAFETY: `found` holds at least `count` entries.
        let failed = crate::vmcalls::timed(
            || unsafe {
                crate::record_stats::watch();
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    (first * PAGE) as *const _,
                    (last - first) * PAGE,
                    found.as_mut_ptr().cast(),
                    &mut count,
                    &mut granularity,
                )
            },
            |r| if *r == 0 { crate::vmcalls::Vm::Watch } else { crate::vmcalls::Vm::WatchFailed },
        ) != 0;
        #[cfg(feature = "diagnostics")]
        calls::note(site, first, last, failed);
        #[cfg(not(feature = "diagnostics"))]
        let _ = site;
        if failed {
            trim_found(found, stale);
            return (true, Vec::new());
        }
        let gran = granularity as usize;
        let mut dedup: Vec<(usize, u16)> = Vec::with_capacity(count.min(max_pages));
        for &at in &found[..count] {
            let page = at / PAGE;
            let bit = if gran >= PAGE {
                u16::MAX
            } else {
                1u16 << ((at % PAGE) / KERNEL_PAGE)
            };
            match dedup.last_mut() {
                Some((prev_page, mask)) if *prev_page == page => *mask |= bit,
                _ => dedup.push((page, bit)),
            }
        }
        trim_found(found, stale);
        (false, dedup)
    });
    if failed {
        return None;
    }
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        let us = started.elapsed().as_micros() as u64;
        add(C::Watches, 1);
        add(C::WatchUs, us);
        slow(us);
    }
    Some(pages)
}

/// Asks the kernel for the written pages of pages `[first, last)` and notes
/// them in the journal under a fresh monotonic asking timestamp; false (and
/// nothing changed) if the range is not write-watched memory of one
/// reservation.
fn ask_kernel(first: usize, last: usize) -> bool {
    let _zone = larp_tracy::zone!("write watch: GetWriteWatch over the asked run");
    let ww = lock_write_watch(first * PAGE, last * PAGE);
    let Some(pages) = query_write_watch_locked(first, last, 0) else {
        return false;
    };
    if !pages.is_empty() {
        let now = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
        let mut sink = Vec::new();
        journal_record_and_read_into(&pages, now, 0, 0, true, None, &mut sink);
    }
    drop(ww);
    true
}

/// Zero-allocation fast check for clean write-watched spans covered by
/// [`ask_once`]: returns `Some(current_region_epoch)` iff `[start, end)` is
/// covered by `AHEAD` and either its region epoch still matches `clean_epoch`
/// or no `JOURNALS` entry in `[first, last)` is newer than `last_asked`.
pub(crate) fn clean_ahead_or_journal(
    start: usize,
    end: usize,
    last_asked: u64,
    clean_epoch: Option<u64>,
) -> Option<u64> {
    if !AHEAD_ACTIVE.load(Ordering::Acquire) || start >= end {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if first >= last {
        return None;
    }
    let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
    if !ahead_covers(&ahead.ranges, first, last) {
        return None;
    }
    drop(ahead);
    let ep = region_epoch(start, end);
    if clean_epoch == Some(ep) {
        return Some(ep);
    }
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let j = journal_shard_read(stripe & (JOURNAL_SHARDS - 1));
        if j.range(lo..hi).any(|(_, &w)| w > last_asked) {
            return None;
        }
    }
    Some(ep)
}

/// Zero-allocation helper for [`asked_any`]: checks whether any page written in
/// `[first, last)` matches `pred` when `ahead` covers the range.
#[cfg(test)]
fn asked_any_in(
    ahead: &[(usize, usize)],
    written: &crate::shadow::cold_skip::Written,
    first: usize,
    last: usize,
    mut pred: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    if ahead_covers(ahead, first, last) {
        Some(written.range(first..last).any(|(&p, &w)| pred(p, w)))
    } else {
        None
    }
}

/// Zero-allocation check of whether any page written in `[start, end)` matches
/// `pred` when the submission's ahead asking covers the range. Returns `None`
/// if the kernel would have to be asked.
pub(crate) fn asked_any(
    start: usize,
    end: usize,
    mut pred: impl FnMut(usize, u64) -> bool,
) -> Option<bool> {
    if !AHEAD_ACTIVE.load(Ordering::Acquire) || start >= end {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if first >= last {
        return Some(false);
    }
    let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
    if !ahead_covers(&ahead.ranges, first, last) {
        return None;
    }
    drop(ahead);
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let j = journal_shard_read(stripe & (JOURNAL_SHARDS - 1));
        if j.range(lo..hi).any(|(&p, &w)| pred(p, w)) {
            return Some(true);
        }
    }
    Some(false)
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
#[allow(dead_code)]
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    if !AHEAD_ACTIVE.load(Ordering::Acquire) || start >= end {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if first >= last {
        return None;
    }
    let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
    if ahead_covers(&ahead.ranges, first, last) {
        let asked = ahead.asked;
        drop(ahead);
        let mut out = Vec::new();
        journal_read_range_into(first, last, None, &mut out);
        return Some((asked, out));
    }
    None
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is neither write-watched nor
/// view memory, which is guarded.
#[allow(dead_code)]
pub(crate) fn writes(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    writes_fresh(start, end).map(|(now, written, _)| (now, written))
}

/// [`writes`], and whether the answer is of an asking made now (`true`)
/// rather than of the asking made ahead for the submission being prepared
/// ([`ask_once`]), which does not see what was written after it. An asking
/// made now while an [`ask_once`] is in flight is not fresh either
/// ([`fresh_answer`]).
pub(crate) fn writes_fresh(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>, bool)> {
    let mut out = Vec::new();
    let (now, fresh) = writes_marked_into_fresh(start, end, true, None, &mut out)?;
    Some((now, out, fresh))
}

/// As [`writes`], writing into caller-owned reusable `out` (cleared first) to
/// avoid per-call `Vec` allocation on hot refresh paths.
pub(crate) fn writes_into(start: usize, end: usize, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    writes_marked_into_opt(start, end, true, None, out)
}

/// As [`writes_into`], with explicit control over falling back to guarded
/// `MEM_MAPPED` views (`guarded`) and optional `LARP_COLD_SKIP` chunk marks.
pub(crate) fn writes_marked_into_opt(
    start: usize,
    end: usize,
    guarded: bool,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    writes_marked_into_fresh(start, end, guarded, marks, out).map(|(now, _)| now)
}

/// As [`writes_into`], and when `marks` is `Some`, appends covering
/// `(chunk, mark)` entries from [`crate::shadow::cold_skip::Written`] taken
/// under the same shard lock snapshot as `out` (`LARP_COLD_SKIP`).
#[allow(dead_code)]
pub(crate) fn writes_marked_into(
    start: usize,
    end: usize,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    writes_marked_into_opt(start, end, true, marks, out)
}

fn writes_marked_into_fresh(
    start: usize,
    end: usize,
    guarded: bool,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<(u64, bool)> {
    let _zone = larp_tracy::zone_fine!("write watch: writes in a range");
    out.clear();
    if start >= end {
        return Some((
            ASKED.load(Ordering::Acquire),
            fresh_answer(ONCE_IN_FLIGHT.load(Ordering::Acquire)),
        ));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let (bfirst, blast) = (first * PAGE / BLOCK, (last * PAGE).div_ceil(BLOCK));
    // Lock-free fast path for known clean published guarded view spans.
    // Sample `ASKED` BEFORE checking `PUBLISHED.all` (`SeqCst`) so `now` is
    // strictly ordered before any concurrent unpublish + write asking.
    if guarded && light_refresh() {
        let now = ASKED.load(Ordering::SeqCst);
        if now != 0 && PUBLISHED.all(bfirst, blast) {
            journal_read_range_into(first, last, marks, out);
            return Some((now, fresh_answer(ONCE_IN_FLIGHT.load(Ordering::Acquire))));
        }
    }
    // Fast read-only path: when asked ahead for the submission, parallel
    // refresh threads share the journal without serializing on write-watch locks.
    if AHEAD_ACTIVE.load(Ordering::Acquire) && first < last {
        let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
        if ahead_covers(&ahead.ranges, first, last) {
            let asked = ahead.asked;
            drop(ahead);
            journal_read_range_into(first, last, marks, out);
            return Some((asked, false));
        }
    }
    // A known view: the kernel asking would fail.
    if guarded && known_view(first * PAGE) {
        crate::vmcalls::spared();
        let now = writes_guarded_marked_into(start, end, marks, out)?;
        return Some((now, fresh_answer(ONCE_IN_FLIGHT.load(Ordering::Acquire))));
    }
    let ww = lock_write_watch(first * PAGE, last * PAGE);
    if AHEAD_ACTIVE.load(Ordering::Acquire) && first < last {
        let ahead = AHEAD.read().unwrap_or_else(|e| e.into_inner());
        if ahead_covers(&ahead.ranges, first, last) {
            let asked = ahead.asked;
            drop(ahead);
            drop(ww);
            journal_read_range_into(first, last, marks, out);
            return Some((asked, false));
        }
    }
    let Some(pages) = query_write_watch_locked(first, last, 1) else {
        drop(ww);
        if !guarded {
            return None;
        }
        let now = writes_guarded_marked_into(start, end, marks, out)?;
        return Some((now, fresh_answer(ONCE_IN_FLIGHT.load(Ordering::Acquire))));
    };
    #[cfg(feature = "diagnostics")]
    calls::covered(first, last, start, end);
    let now = ASKED.fetch_add(1, Ordering::SeqCst) + 1;
    let fresh = fresh_answer(ONCE_IN_FLIGHT.load(Ordering::Acquire));
    if pages.is_empty() {
        drop(ww);
        journal_read_range_into(first, last, marks, out);
        return Some((now, fresh));
    }
    journal_record_and_read_into(&pages, now, first, last, true, marks, out);
    drop(ww);
    Some((now, fresh))
}

/// Zero-allocation fast check for clean guarded spans: returns
/// `Some(current_region_epoch)` iff `[start, end)` is completely published
/// clean under `GUARDS` and either its region epoch still matches `clean_epoch`
/// or no `JOURNALS` entry in `[first, last)` is newer than `last_asked`.
pub(crate) fn clean_guarded_or_journal(
    start: usize,
    end: usize,
    last_asked: u64,
    clean_epoch: Option<u64>,
) -> Option<u64> {
    if start >= end || !light_refresh() {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let (bfirst, blast) = (first * PAGE / BLOCK, (last * PAGE).div_ceil(BLOCK));
    if !PUBLISHED.all(bfirst, blast) {
        return None;
    }
    let ep = region_epoch(start, end);
    if clean_epoch == Some(ep) {
        return Some(ep);
    }
    let s0 = first >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    for stripe in s0..=s1 {
        let lo = first.max(stripe << JOURNAL_PAGE_STRIPE_SHIFT);
        let hi = last.min((stripe + 1) << JOURNAL_PAGE_STRIPE_SHIFT);
        let j = journal_shard_read(stripe & (JOURNAL_SHARDS - 1));
        if j.range(lo..hi).any(|(_, &w)| w > last_asked) {
            return None;
        }
    }
    Some(ep)
}

/// [`writes`] for memory already known to be guarded `MEM_MAPPED` view
/// memory: skips the `GetWriteWatch` syscall (which always fails on views),
/// writing into caller-owned reusable `out` (cleared first).
pub(crate) fn writes_guarded_marked_into(
    start: usize,
    end: usize,
    marks: Option<&mut Vec<(usize, u64)>>,
    out: &mut Vec<(usize, u64)>,
) -> Option<u64> {
    out.clear();
    if start >= end {
        return Some(ASKED.load(Ordering::Acquire));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let (bfirst, blast) = (first * PAGE / BLOCK, (last * PAGE).div_ceil(BLOCK));
    if light_refresh() {
        let now = ASKED.load(Ordering::SeqCst);
        if now != 0 && PUBLISHED.all(bfirst, blast) {
            journal_read_range_into(first, last, marks, out);
            return Some(now);
        }
    }
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let (guarded, pending_note) = guard(first * PAGE, last * PAGE)?;
    #[cfg(feature = "diagnostics")]
    {
        use crate::copystat::{C, add};
        let guard_us = started.elapsed().as_micros() as u64;
        add(C::GuardUs, guard_us);
        add(C::Watches, 1);
        add(C::WatchUs, guard_us);
    }
    let now = if guarded.is_empty() {
        drop(pending_note);
        wait_pending_journal_notes(first, last);
        let now = ASKED.fetch_add(1, Ordering::SeqCst) + 1;
        journal_read_range_into(first, last, marks, out);
        now
    } else {
        let now = ASKED.fetch_add(1, Ordering::SeqCst) + 1;
        let whole: Vec<(usize, u16)> = guarded.into_iter().map(|p| (p, u16::MAX)).collect();
        let mut sink = Vec::new();
        journal_record_and_read_into(&whole, now, 0, 0, false, None, &mut sink);
        drop(pending_note);
        wait_pending_journal_notes(first, last);
        journal_read_range_into(first, last, marks, out);
        now
    };
    publish_clean(bfirst, blast);
    Some(now)
}

#[cfg(test)]
fn writes_guarded_marked(
    start: usize,
    end: usize,
    marks: Option<&mut Vec<(usize, u64)>>,
) -> Option<(u64, Vec<(usize, u64)>)> {
    let mut out = Vec::new();
    let now = writes_guarded_marked_into(start, end, marks, &mut out)?;
    Some((now, out))
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Blocks per [`BLOCK_LOCKS`] stripe (`16 * 64 KiB = 1 MiB`), and stripes
/// protecting off-lock `VirtualProtect` calls.
const STRIPE_BLOCKS: usize = 16;
const BLOCK_STRIPES: usize = 64;
static BLOCK_LOCKS: [Mutex<()>; BLOCK_STRIPES] = [const { Mutex::new(()) }; BLOCK_STRIPES];
/// Number of off-lock `VirtualProtect(PAGE_READWRITE)` calls in flight per stripe.
static OFF_LOCK_OPEN: [AtomicUsize; BLOCK_STRIPES] = [const { AtomicUsize::new(0) }; BLOCK_STRIPES];
/// Incremented whenever [`views_mapped`] runs so off-lock arming re-checks for new aliases.
static VIEW_EPOCH: AtomicU64 = AtomicU64::new(0);

#[inline]
fn block_stripe(block: usize) -> usize {
    (block / STRIPE_BLOCKS) & (BLOCK_STRIPES - 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackoffAction {
    Spin,
    Yield,
    Sleep(std::time::Duration),
}

const BACKOFF_SPIN_LIMIT: u32 = 64;
const BACKOFF_YIELD_LIMIT: u32 = 256;
const BACKOFF_SLEEP: std::time::Duration = std::time::Duration::from_micros(50);

/// Picks the next wait backoff action: spin up to 64 steps, yield up to 256
/// steps, then sleep 50 us per step to prevent CPU-saturation livelock.
fn backoff_action(step: u32) -> BackoffAction {
    if step < BACKOFF_SPIN_LIMIT {
        BackoffAction::Spin
    } else if step < BACKOFF_SPIN_LIMIT + BACKOFF_YIELD_LIMIT {
        BackoffAction::Yield
    } else {
        BackoffAction::Sleep(BACKOFF_SLEEP)
    }
}

/// Waits until `ready()` becomes `true` using [`backoff_action`].
fn wait_until(mut ready: impl FnMut() -> bool) {
    let mut step = 0u32;
    while !ready() {
        match backoff_action(step) {
            BackoffAction::Spin => std::hint::spin_loop(),
            BackoffAction::Yield => std::thread::yield_now(),
            BackoffAction::Sleep(d) => std::thread::sleep(d),
        }
        step = step.saturating_add(1);
    }
}

/// Waits until all off-lock `VirtualProtect(PAGE_READWRITE)` calls in flight
/// on stripes overlapping `[from, to)` blocks have finished.
fn wait_off_lock_open_range(from: usize, to: usize) {
    if from >= to {
        return;
    }
    let s0 = from / STRIPE_BLOCKS;
    let s1 = (to - 1) / STRIPE_BLOCKS;
    if s1 - s0 + 1 >= BLOCK_STRIPES {
        for slot in &OFF_LOCK_OPEN {
            wait_until(|| slot.load(Ordering::Acquire) == 0);
        }
        return;
    }
    for s in s0..=s1 {
        let slot = &OFF_LOCK_OPEN[s & (BLOCK_STRIPES - 1)];
        wait_until(|| slot.load(Ordering::Acquire) == 0);
    }
}

#[allow(dead_code)]
enum BlockStripeGuard {
    One(std::sync::MutexGuard<'static, ()>),
    Many(Vec<std::sync::MutexGuard<'static, ()>>),
}

fn lock_block_stripes(start: usize, end: usize) -> BlockStripeGuard {
    if start >= end {
        return BlockStripeGuard::Many(Vec::new());
    }
    let b0 = start / BLOCK;
    let b1 = (end - 1) / BLOCK;
    let s0 = b0 / STRIPE_BLOCKS;
    let s1 = b1 / STRIPE_BLOCKS;
    if s0 == s1 {
        let stripe = s0 & (BLOCK_STRIPES - 1);
        return BlockStripeGuard::One(BLOCK_LOCKS[stripe].lock().unwrap_or_else(|e| e.into_inner()));
    }
    if s1 - s0 + 1 >= BLOCK_STRIPES {
        return BlockStripeGuard::Many(
            BLOCK_LOCKS
                .iter()
                .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
                .collect(),
        );
    }
    let mut stripes: Vec<usize> = (s0..=s1).map(|s| s & (BLOCK_STRIPES - 1)).collect();
    stripes.sort_unstable();
    stripes.dedup();
    BlockStripeGuard::Many(
        stripes
            .into_iter()
            .map(|s| BLOCK_LOCKS[s].lock().unwrap_or_else(|e| e.into_inner()))
            .collect(),
    )
}

fn lock_block_stripe_list(stripes: &mut Vec<usize>) -> Vec<std::sync::MutexGuard<'static, ()>> {
    stripes.sort_unstable();
    stripes.dedup();
    stripes
        .iter()
        .map(|&s| BLOCK_LOCKS[s].lock().unwrap_or_else(|e| e.into_inner()))
        .collect()
}

struct Guards {
    /// Blocks we made read-only.
    protected: BTreeSet<usize>,
    /// Of those, the ones not written since a copy took them.
    clean: BTreeSet<usize>,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: BTreeSet<usize>,
    /// Disjoint `[lo, hi)` block intervals already covered by guards; cleared
    /// on remap by [`unguarded`].
    covered: BTreeMap<usize, usize>,
    /// Blocks in `covered` that are open/dirty (not in `clean` and not in `absent`),
    /// so covered fast paths walk only dirty blocks.
    dirty: BTreeSet<usize>,
    /// Incremented whenever [`unguarded`] invalidates covered ranges.
    remap_epoch: u64,
    /// Other addresses of guarded blocks' bytes, made read-only with them:
    /// alias block -> the guarded blocks whose bytes it shows.
    alias: BTreeMap<usize, BTreeSet<usize>>,
    /// Guarded block -> its alias blocks (the reverse of `alias`).
    alias_of: BTreeMap<usize, BTreeSet<usize>>,
    /// Blocks found to be view memory by a guarding,
    /// kept until the runtime maps or unmaps them ([`title_memory_remapped`]).
    views: BTreeSet<usize>,
    /// When each guarded block was last made read-only, kept only with
    /// [`hot`] on: a write fault soon after makes the block hot.
    guarded_at: BTreeMap<usize, std::time::Instant>,
    /// Hot blocks -> until when they rest unguarded ([`hot`]).
    hot: BTreeMap<usize, std::time::Instant>,
}

impl Guards {
    /// Whether every block in `[first, last)` lies within a covered interval.
    fn is_covered(&self, first: usize, last: usize) -> bool {
        if first >= last {
            return true;
        }
        self.covered
            .range(..=first)
            .next_back()
            .is_some_and(|(_, &hi)| hi >= last)
    }

    /// Records `[first, last)` in `covered`, coalescing overlapping or adjacent intervals.
    fn mark_covered(&mut self, first: usize, last: usize) {
        use std::ops::Bound::{Excluded, Included};
        if first >= last {
            return;
        }
        let mut lo = first;
        let mut hi = last;
        let mut to_remove = Vec::new();
        if let Some((&k, &v)) = self.covered.range(..=first).next_back()
            && v >= first
        {
            lo = k;
            hi = hi.max(v);
            to_remove.push(k);
        }
        for (&k, &v) in self.covered.range((Excluded(first), Included(last))) {
            hi = hi.max(v);
            to_remove.push(k);
        }
        for k in to_remove {
            self.covered.remove(&k);
        }
        self.covered.insert(lo, hi);
    }

    /// Subtracts `[first, last)` from `covered` and clears `dirty` entries in that span.
    fn uncover(&mut self, first: usize, last: usize) {
        if first >= last {
            return;
        }
        let dirty: Vec<usize> = self.dirty.range(first..last).copied().collect();
        for b in dirty {
            self.dirty.remove(&b);
        }
        let mut to_remove = Vec::new();
        let mut to_insert = Vec::new();
        if let Some((&k, &v)) = self.covered.range(..first).next_back()
            && v > first
        {
            to_remove.push(k);
            to_insert.push((k, first));
            if v > last {
                to_insert.push((last, v));
            }
        }
        for (&k, &v) in self.covered.range(first..last) {
            to_remove.push(k);
            if v > last {
                to_insert.push((last, v));
            }
        }
        for k in to_remove {
            self.covered.remove(&k);
        }
        for (k, v) in to_insert {
            self.covered.insert(k, v);
        }
    }
}

/// How long a block the title writes again soon after it was guarded is
/// left open (`LARP_GUARD_HOT=<ms>`; 20 under Wine unless set, off
/// elsewhere; `0`: off).
fn hot() -> Option<std::time::Duration> {
    static HOT: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *HOT.get_or_init(|| {
        let given = std::env::var("LARP_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok());
        let ms = match given {
            Some(ms) => ms,
            None if crate::host::on_wine() => 20.0,
            None => 0.0,
        };
        let keep = (ms > 0.0 && ms.is_finite()).then(|| std::time::Duration::from_secs_f64(ms.min(10_000.0) / 1000.0));
        tracing::info!(ms = keep.map_or(0.0, |d| d.as_secs_f64() * 1000.0), "guards: hot blocks rest unguarded");
        keep
    })
}

static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: BTreeSet::new(),
    clean: BTreeSet::new(),
    absent: BTreeSet::new(),
    covered: BTreeMap::new(),
    dirty: BTreeSet::new(),
    remap_epoch: 0,
    alias: BTreeMap::new(),
    alias_of: BTreeMap::new(),
    views: BTreeSet::new(),
    guarded_at: BTreeMap::new(),
    hot: BTreeMap::new(),
});

const BITS_WORDS: usize = 1 << 10;
const BITS_PIECES: usize = 1 << 15;
type BitsPiece = [AtomicU64; BITS_WORDS];

struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; BITS_PIECES]);

impl Bits {
    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; BITS_PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let index = word / BITS_WORDS;
        if index >= BITS_PIECES {
            return None;
        }
        let ptr = self.0[index].load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: once published in `self.0[index]`, pieces stay allocated for process lifetime.
        Some(unsafe { &*ptr })
    }

    fn set(&self, block: usize) {
        let word = block / 64;
        let index = word / BITS_WORDS;
        if index >= BITS_PIECES {
            return;
        }
        if self.0[index].load(Ordering::Acquire).is_null() {
            let made = Box::into_raw(Box::new([const { AtomicU64::new(0) }; BITS_WORDS]));
            if self.0[index]
                .compare_exchange(std::ptr::null_mut(), made, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                // SAFETY: `made` was just allocated here and never published.
                drop(unsafe { Box::from_raw(made) });
            }
        }
        if let Some(piece) = self.piece(word) {
            piece[word % BITS_WORDS].fetch_or(1u64 << (block % 64), Ordering::SeqCst);
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            piece[word % BITS_WORDS].fetch_and(!(1u64 << (block % 64)), Ordering::SeqCst);
        }
    }

    fn clear_range(&self, first: usize, last: usize) {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            if let Some(piece) = self.piece(word) {
                piece[word % BITS_WORDS].fetch_and(!mask, Ordering::SeqCst);
            }
            block = until;
        }
    }

    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % BITS_WORDS].load(Ordering::SeqCst) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// Lock-free bitmap of 64 KiB blocks that are clean under [`GUARDS`] and have
/// all prior writes recorded in [`JOURNALS`].
static PUBLISHED: Bits = Bits::new();

#[cfg(test)]
thread_local! {
    pub(crate) static LIGHT_REFRESH_HERE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

fn light_refresh_enabled(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

fn light_refresh() -> bool {
    #[cfg(test)]
    if let Some(enabled) = LIGHT_REFRESH_HERE.get() {
        return enabled;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("LARP_LIGHT_REFRESH").ok();
        light_refresh_enabled(raw.as_deref())
    })
}

struct PendingNote(Vec<usize>);

impl PendingNote {
    fn acquire_for_blocks(written: &[usize], to_arm: &[usize]) -> Option<Self> {
        if written.is_empty() && to_arm.is_empty() {
            return None;
        }
        let shards: Vec<usize> = written
            .iter()
            .chain(to_arm.iter())
            .map(|&b| journal_shard(b * BLOCK / PAGE))
            .collect();
        Self::from_shards(shards)
    }

    fn acquire_for_pages(pages: &[usize]) -> Option<Self> {
        if pages.is_empty() {
            return None;
        }
        let shards: Vec<usize> = pages.iter().map(|&p| journal_shard(p)).collect();
        Self::from_shards(shards)
    }

    fn from_shards(mut shards: Vec<usize>) -> Option<Self> {
        if shards.is_empty() {
            return None;
        }
        shards.sort_unstable();
        shards.dedup();
        for &shard in &shards {
            PENDING_JOURNAL_NOTES[shard].fetch_add(1, Ordering::SeqCst);
        }
        Some(Self(shards))
    }
}

impl Drop for PendingNote {
    fn drop(&mut self) {
        for &shard in &self.0 {
            PENDING_JOURNAL_NOTES[shard].fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn pending_journal_notes_zero(first_page: usize, last_page: usize) -> bool {
    if first_page >= last_page {
        return true;
    }
    let s0 = first_page >> JOURNAL_PAGE_STRIPE_SHIFT;
    let s1 = (last_page - 1) >> JOURNAL_PAGE_STRIPE_SHIFT;
    if s1 - s0 + 1 >= JOURNAL_SHARDS {
        return PENDING_JOURNAL_NOTES
            .iter()
            .all(|n| n.load(Ordering::SeqCst) == 0);
    }
    (s0..=s1).all(|s| PENDING_JOURNAL_NOTES[s & (JOURNAL_SHARDS - 1)].load(Ordering::SeqCst) == 0)
}

fn wait_pending_journal_notes(first_page: usize, last_page: usize) {
    wait_until(|| pending_journal_notes_zero(first_page, last_page));
}

fn publish_clean(first: usize, last: usize) {
    if !light_refresh() || first >= last {
        return;
    }
    let g = guards_read();
    if !g.is_covered(first, last)
        || g.dirty.range(first..last).next().is_some()
        || (!g.absent.is_empty() && g.absent.range(first..last).next().is_some())
    {
        return;
    }
    if !pending_journal_notes_zero(first * BLOCK / PAGE, last * BLOCK / PAGE) {
        return;
    }
    let mut block = first;
    while block < last {
        let chunk_end = ((block / 64 + 1) * 64).min(last);
        if PUBLISHED.all(block, chunk_end) {
            block = chunk_end;
            continue;
        }
        for b in block..chunk_end {
            if g.clean.contains(&b) {
                PUBLISHED.set(b);
            }
        }
        block = chunk_end;
    }
}

/// A page shown at more addresses than this is guarded at the address a
/// copy took alone (the fork larp-amd's bound, c6dc4d8c).
pub(crate) const MANY_VIEWS: usize = 64;

/// Diagnostics, since the start: blocks found to have other views when
/// they were guarded (those views were made read-only), guarded blocks
/// noted written because a view of their bytes was mapped
/// ([`views_mapped`]), and pages left to one view because they have more
/// than [`MANY_VIEWS`].
pub(crate) static ALIASES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Whether the block containing `at` is known view memory: memory found to be
/// a view stays known as one until the runtime changes its mapping.
fn known_view(at: usize) -> bool {
    let block = at / BLOCK;
    if light_refresh() && PUBLISHED.all(block, block + 1) {
        return true;
    }
    let g = guards_read();
    g.is_covered(block, block + 1)
        || g.views.contains(&block)
        || g.protected.contains(&block)
        || g.absent.contains(&block)
}

fn guards_read() -> std::sync::RwLockReadGuard<'static, Guards> {
    let g = match GUARDS.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::GuardsLock, 0);
            let g = GUARDS.read().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[0].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[2].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(0);
    g
}

fn guards_mut() -> std::sync::RwLockWriteGuard<'static, Guards> {
    let g = match GUARDS.try_write() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let started = std::time::Instant::now();
            let _noted = crate::stall::doing(crate::stall::Doing::GuardsLock, 0);
            let g = GUARDS.write().unwrap_or_else(|e| e.into_inner());
            let us = started.elapsed().as_micros() as u64;
            LOCK_WAITS[0].fetch_add(us, Ordering::Relaxed);
            if us >= 100 {
                LOCK_WAITS[2].fetch_add(1, Ordering::Relaxed);
            }
            g
        }
    };
    crate::stall::took(0);
    g
}

/// Diagnostics, since the last frame-rate line: the time threads waited
/// for the guards' lock and the journal's (microseconds), and the waits of
/// 100 us or more.
pub(crate) static LOCK_WAITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// For [`crate::stall`]: whether the guards' lock and the journal's are
/// held now, and what can be seen without waiting (reads in place and
/// changes of mapping).
pub(crate) fn locks_state() -> (bool, bool, String) {
    let mut text = String::new();
    let guards_held = matches!(GUARDS.try_write(), Err(std::sync::TryLockError::WouldBlock));
    let journal_held = JOURNALS
        .iter()
        .any(|j| matches!(j.try_write(), Err(std::sync::TryLockError::WouldBlock)));
    match SPANS.try_lock() {
        Ok(s) => {
            text += &format!(
                "reads in place {} (first {:x?}), changes of mapping {:x?}, threads waiting {}",
                s.reads.len(),
                s.reads.iter().take(6).collect::<Vec<_>>(),
                s.changes.iter().take(6).collect::<Vec<_>>(),
                s.waiting
            );
        }
        Err(_) => text += "the spans' lock held",
    }
    (guards_held, journal_held, text)
}

/// First block in `[first, last)` absent from `set`, or `last` if every block
/// in `[first, last)` is present. Allocates nothing and stops at the first gap.
#[inline]
fn first_missing(set: &BTreeSet<usize>, first: usize, last: usize) -> usize {
    if first >= last {
        return last;
    }
    let mut expected = first;
    for &b in set.range(first..last) {
        if b != expected {
            break;
        }
        expected += 1;
    }
    expected
}

/// Maximal contiguous runs `[d_start, d_end)` of blocks in `[first, last)`
/// that are absent from `set`. Returns an empty `Vec` (zero heap allocation)
/// when every block in `[first, last)` is present.
fn missing_runs(set: &BTreeSet<usize>, first: usize, last: usize) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    if first >= last {
        return runs;
    }
    let mut expected = first;
    for &b in set.range(first..last) {
        if b > expected {
            runs.push((expected, b));
        }
        expected = b + 1;
    }
    if expected < last {
        runs.push((expected, last));
    }
    runs
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them, plus an in-flight journal note guard.
/// `None` if the memory is not a view.
fn guard(start: usize, end: usize) -> Option<(Vec<usize>, Option<PendingNote>)> {
    let _zone = larp_tracy::zone_fine!("guards: guard a range");
    let first = start / BLOCK;
    let last = end.div_ceil(BLOCK);
    {
        let g = guards_read();
        if g.is_covered(first, last)
            && g.dirty.range(first..last).next().is_none()
            && (g.absent.is_empty() || g.absent.range(first..last).next().is_none())
        {
            return Some((Vec::new(), None));
        }
    }
    let known = {
        let g = guards_read();
        g.is_covered(first, first + 1)
            || g.protected.contains(&first)
            || g.absent.contains(&first)
            || g.views.contains(&first)
    };
    if !known && !is_view(start, end) {
        return None;
    }
    {
        let mut g = guards_mut();
        if !g.views.contains(&first) {
            g.views.extend(first..last);
        }
    }
    Some(guard_view(start, end))
}

/// [`guard`] for memory known to be a view.
fn guard_view(start: usize, end: usize) -> (Vec<usize>, Option<PendingNote>) {
    let _zone = larp_tracy::zone_fine!("guards: guard a view");
    // Always install VEH with NO guard locks held (on_write takes BLOCK_LOCKS -> GUARDS).
    install();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Shared read-lock fast path: covered spans with no dirty/absent blocks
    // complete without exclusive lock contention or heap allocation.
    {
        let g = guards_read();
        if g.is_covered(first, last)
            && g.dirty.range(first..last).next().is_none()
            && (g.absent.is_empty() || g.absent.range(first..last).next().is_none())
        {
            return (Vec::new(), None);
        }
    }
    let mut g = guards_mut();
    if g.is_covered(first, last) {
        // Re-check any absent blocks in case ordinary allocations committed there.
        if !g.absent.is_empty() {
            let mut newly_committed = Vec::new();
            let mut uncommitted_until = first;
            for &block in g.absent.range(first..last) {
                if block >= uncommitted_until {
                    uncommitted_until = uncommitted_end(block);
                }
                if block >= uncommitted_until {
                    newly_committed.push(block);
                }
            }
            for block in newly_committed {
                g.absent.remove(&block);
                g.dirty.insert(block);
            }
        }
        thread_local! {
            static DIRTY_SCRATCH: std::cell::RefCell<Vec<usize>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut written_blocks = Vec::new();
        let mut to_arm = Vec::new();
        DIRTY_SCRATCH.with(|cell| {
            let mut dirty = cell.borrow_mut();
            dirty.clear();
            dirty.extend(g.dirty.range(first..last).copied());
            for &block in dirty.iter() {
                if g.absent.contains(&block) || g.clean.contains(&block) {
                    g.dirty.remove(&block);
                } else if g.protected.contains(&block) {
                    // Written through the runtime, still read-only.
                    g.clean.insert(block);
                    g.dirty.remove(&block);
                    written_blocks.push(block);
                    protect_aliases(&mut g, block, block + 1);
                } else if !g.hot.is_empty() && still_hot(&mut g, block) {
                    written_blocks.push(block);
                    bump_region_epochs(block * BLOCK, (block + 1) * BLOCK);
                } else {
                    to_arm.push(block);
                }
            }
        });
        if written_blocks.is_empty() && to_arm.is_empty() {
            return (Vec::new(), None);
        }
        let pending = PendingNote::acquire_for_blocks(&written_blocks, &to_arm);
        let mut written: Vec<usize> = written_blocks
            .into_iter()
            .flat_map(|b| b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE)
            .collect();
        if !to_arm.is_empty() {
            arm_blocks(g, to_arm, &mut written);
        }
        return (written, pending);
    }

    // First-time slow path: establish clean/protected/absent/dirty status for [first, last).
    let mut written = Vec::new();
    let dirty_runs = missing_runs(&g.clean, first, last);
    if !dirty_runs.is_empty() {
        let mut uncommitted_until = first;
        for (d_start, d_end) in dirty_runs {
            let mut run: Option<usize> = None;
            for block in d_start..d_end {
                let mut open = true;
                if g.absent.contains(&block) {
                    if block >= uncommitted_until {
                        uncommitted_until = uncommitted_end(block);
                    }
                    open = block >= uncommitted_until;
                    if open {
                        g.absent.remove(&block);
                    }
                }
                if open {
                    written.extend(block * BLOCK / PAGE..(block + 1) * BLOCK / PAGE);
                    if g.protected.contains(&block) {
                        g.clean.insert(block);
                        g.dirty.remove(&block);
                        protect_aliases(&mut g, block, block + 1);
                    } else if !g.hot.is_empty() && still_hot(&mut g, block) {
                        g.dirty.insert(block);
                        bump_region_epochs(block * BLOCK, (block + 1) * BLOCK);
                    } else {
                        run.get_or_insert(block);
                        continue;
                    }
                }
                if let Some(from) = run.take() {
                    protect(&mut g, from, block);
                }
            }
            if let Some(from) = run.take() {
                protect(&mut g, from, d_end);
            }
        }
    }
    g.mark_covered(first, last);
    let pending = PendingNote::acquire_for_pages(&written);
    drop(g);
    (written, pending)
}

fn arm_blocks(
    mut g: std::sync::RwLockWriteGuard<'static, Guards>,
    to_arm: Vec<usize>,
    written: &mut Vec<usize>,
) {
    let on_wine = crate::host::on_wine();
    let mut single_runs: Vec<(usize, usize)> = Vec::new();
    let mut aliased_blocks: Vec<usize> = Vec::new();
    for block in to_arm {
        let is_aliased = on_wine
            || g.alias.contains_key(&block)
            || g.alias_of.contains_key(&block)
            || !crate::titleviews::aliases_of_block(block * BLOCK).is_empty();
        if is_aliased {
            aliased_blocks.push(block);
        } else {
            match single_runs.last_mut() {
                Some((_, r_to))
                    if *r_to == block && block_stripe(*r_to - 1) == block_stripe(block) =>
                {
                    *r_to = block + 1;
                }
                _ => single_runs.push((block, block + 1)),
            }
        }
    }
    for b in aliased_blocks {
        protect(&mut g, b, b + 1);
        if !g.absent.contains(&b) {
            written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
        }
    }
    if !single_runs.is_empty() {
        let epoch = g.remap_epoch;
        let snap_view = VIEW_EPOCH.load(Ordering::Acquire);
        drop(g);
        arm_stripes_off_lock(&single_runs, epoch, snap_view, written);
    }
}

/// Re-arms unaliased dirty block runs `[r_from, r_to)` per [`BLOCK_LOCKS`]
/// stripe with `GUARDS` unlocked across `VirtualProtect`.
fn arm_stripes_off_lock(
    runs: &[(usize, usize)],
    epoch: u64,
    snap_view: u64,
    written: &mut Vec<usize>,
) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let now = hot().map(|_| std::time::Instant::now());
    for &(r_from, r_to) in runs {
        let stripe_idx = block_stripe(r_from);
        let _stripe = BLOCK_LOCKS[stripe_idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut protected_blocks = Vec::new();
        let mut absent_blocks = Vec::new();
        let mut failed_blocks = Vec::new();
        let mut old = 0;
        let ok = crate::vmcalls::timed(
            // SAFETY: title view memory; protected by `_stripe` off `GUARDS`.
            || unsafe {
                VirtualProtect(
                    (r_from * BLOCK) as *const _,
                    (r_to - r_from) * BLOCK,
                    PAGE_READONLY,
                    &mut old,
                )
            },
            |_| crate::vmcalls::Vm::Protect,
        ) != 0;
        if ok {
            protected_blocks.extend(r_from..r_to);
        } else {
            for b in r_from..r_to {
                if set_block(b, PAGE_READONLY) {
                    protected_blocks.push(b);
                } else if b < uncommitted_end(b) {
                    absent_blocks.push(b);
                } else {
                    failed_blocks.push(b);
                }
            }
        }
        let mut to_undo = Vec::new();
        {
            let mut g = guards_mut();
            let valid_epoch =
                g.remap_epoch == epoch && VIEW_EPOCH.load(Ordering::Acquire) == snap_view;
            for b in absent_blocks {
                if valid_epoch && g.is_covered(b, b + 1) && g.dirty.contains(&b) {
                    g.absent.insert(b);
                    g.dirty.remove(&b);
                    PUBLISHED.clear(b);
                }
            }
            for b in failed_blocks {
                written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
            }
            for b in protected_blocks {
                if valid_epoch
                    && g.is_covered(b, b + 1)
                    && g.dirty.contains(&b)
                    && !g.clean.contains(&b)
                    && !g.absent.contains(&b)
                    && !g.protected.contains(&b)
                {
                    g.protected.insert(b);
                    g.clean.insert(b);
                    g.dirty.remove(&b);
                    if let Some(now) = now {
                        g.guarded_at.insert(b, now);
                    }
                    written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
                } else {
                    written.extend(b * BLOCK / PAGE..(b + 1) * BLOCK / PAGE);
                    if !g.protected.contains(&b) && !g.alias.contains_key(&b) {
                        bump_region_epochs(b * BLOCK, (b + 1) * BLOCK);
                        to_undo.push(b);
                    }
                }
            }
            if !to_undo.is_empty() {
                OFF_LOCK_OPEN[stripe_idx].fetch_add(1, Ordering::SeqCst);
            }
        }
        if !to_undo.is_empty() {
            for b in to_undo {
                set_block(b, PAGE_READWRITE);
            }
            OFF_LOCK_OPEN[stripe_idx].fetch_sub(1, Ordering::Release);
        }
    }
}

/// Whether `block` rests unguarded ([`hot`]) now; a rest that ended is
/// forgotten.
fn still_hot(g: &mut Guards, block: usize) -> bool {
    match g.hot.get(&block) {
        Some(&until) if std::time::Instant::now() < until => true,
        Some(_) => {
            g.hot.remove(&block);
            false
        }
        None => false,
    }
}

/// A title write fault opened `block` ([`install`]'s handler): if it was
/// guarded less than [`hot`]'s time ago, it rests unguarded that long.
fn faulted(g: &mut Guards, block: usize) {
    let Some(keep) = hot() else { return };
    if let Some(at) = g.guarded_at.remove(&block) {
        let now = std::time::Instant::now();
        if now.duration_since(at) < keep {
            g.hot.insert(block, now + keep);
        }
    }
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = crate::vmcalls::timed(
            || unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) },
            |_| crate::vmcalls::Vm::Query,
        );
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours).
        if info.State == MEM_COMMIT {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// What a piece of a run to guard is, as the system tells it. In order: of
/// two that share a block, the later one here names the block.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Piece {
    /// Nothing committed there. [`protect_run`] notes it absent.
    Hole,
    /// A mapped view: ours to guard.
    View,
    /// Committed and no view: other memory's (a thread's stack, a heap).
    Other,
}

/// What a region with this state and type is to the guards.
fn piece_of(state: u32, kind: u32) -> Piece {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_MAPPED};
    if state != MEM_COMMIT {
        Piece::Hole
    } else if kind == MEM_MAPPED {
        Piece::View
    } else {
        Piece::Other
    }
}

/// Blocks `[from, to)` in runs of one kind, in order, from the system's
/// `regions` there (first byte, end, kind). Regions end on 4 KiB pages and
/// blocks are 64 KiB: a block two regions share is the kind that is later
/// in [`Piece`], so a block with any page of other memory in it is not
/// touched. Blocks no region names are holes.
fn block_runs(from: usize, to: usize, regions: &[(usize, usize, Piece)]) -> Vec<(usize, usize, Piece)> {
    let mut kinds = vec![Piece::Hole; to.saturating_sub(from)];
    for &(start, end, kind) in regions {
        let (a, b) = ((start / BLOCK).max(from), end.div_ceil(BLOCK).min(to));
        for block in a..b {
            kinds[block - from] = kinds[block - from].max(kind);
        }
    }
    let mut out: Vec<(usize, usize, Piece)> = Vec::new();
    for (i, &kind) in kinds.iter().enumerate() {
        match out.last_mut() {
            Some(last) if last.2 == kind => last.1 = from + i + 1,
            _ => out.push((from + i, from + i + 1, kind)),
        }
    }
    out
}

/// Blocks `[from, to)` in runs of one kind ([`block_runs`]): one question
/// to the system for each of its regions there. Where it gives no answer
/// the rest counts as other memory: left alone.
fn pieces(from: usize, to: usize) -> Vec<(usize, usize, Piece)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut regions: Vec<(usize, usize, Piece)> = Vec::new();
    let (mut at, end) = (from * BLOCK, to * BLOCK);
    while at < end {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = crate::vmcalls::timed(
            || unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) },
            |_| crate::vmcalls::Vm::Query,
        );
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize).min(end);
        if n == 0 || next <= at {
            regions.push((at, end, Piece::Other));
            break;
        }
        regions.push((at, next, piece_of(info.State, info.Type)));
        at = next;
    }
    block_runs(from, to, &regions)
}

/// [`protect_run`] for the blocks of `[from, to)` that are a view or a
/// hole; committed memory that is no view is left as it is.
fn protect_views(g: &mut Guards, from: usize, to: usize) {
    for (a, b, kind) in pieces(from, to) {
        if kind == Piece::Other {
            static SAID: AtomicU32 = AtomicU32::new(0);
            if SAID.fetch_add(1, Ordering::Relaxed) < 4 {
                tracing::warn!(
                    "write watch: {:#x}..{:#x} is committed and no view, left unguarded (in a run to guard {:#x}..{:#x}; said 4 times)",
                    a * BLOCK,
                    b * BLOCK,
                    from * BLOCK,
                    to * BLOCK,
                );
            }
            for block in a..b {
                g.dirty.insert(block);
                PUBLISHED.clear(block);
            }
            continue;
        }
        protect_run(g, a, b);
    }
}

/// Makes blocks `[from, to)` read-only ([`protect_run`]). Under Wine the
/// system is asked first what is there ([`protect_views`]): an address the
/// title gave back can be another allocation's by the time its range is
/// guarded again (a thread's stack was seen there), and a read-only stack
/// ends the process at the thread's next push.
fn protect(g: &mut Guards, from: usize, to: usize) {
    if crate::host::on_wine() {
        protect_views(g, from, to);
    } else {
        protect_run(g, from, to);
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent.
fn protect_run(g: &mut Guards, from: usize, to: usize) {
    let _zone = larp_tracy::zone!("guards: protect blocks");
    wait_off_lock_open_range(from, to);
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        // SAFETY: title view memory; only its protection changes.
        crate::vmcalls::timed(
            || unsafe {
                VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, PAGE_READONLY, &mut old)
            },
            |_| crate::vmcalls::Vm::Protect,
        ) != 0
    };
    let now = hot().map(|_| std::time::Instant::now());
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.extend(from..to);
        g.clean.extend(from..to);
        for b in from..to {
            g.dirty.remove(&b);
        }
        if let Some(now) = now {
            g.guarded_at.extend((from..to).map(|b| (b, now)));
        }
    };
    if set(from, to) {
        note(g, from, to);
    } else {
        for block in from..to {
            if set(block, block + 1) {
                note(g, block, block + 1);
            } else if block < uncommitted_end(block) {
                g.absent.insert(block);
                g.dirty.remove(&block);
                PUBLISHED.clear(block);
            } else {
                g.dirty.insert(block);
                PUBLISHED.clear(block);
            }
        }
    }
    protect_aliases(g, from, to);
}

/// The runtime mapped a view at `[at, at + len)` of bytes that other views
/// show (`crate::titleviews::title_memory_view`): it is read-write, so a guarded
/// block at another address of the same bytes can be written through it
/// unseen. Such blocks are noted written (no protection changes: they stay
/// read-only, and their next check reports them and guards the new view).
pub(crate) fn views_mapped(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    VIEW_EPOCH.fetch_add(1, Ordering::Release);
    // The guards' lock, then the views' (the order `protect_aliases`
    // takes them in). With no block noted clean there is none to note
    // written: a frame reset maps some 28,000 views, of 5 to 33 or more
    // blocks each, whose aliases are not looked up then.
    let mut g = guards_mut();
    if g.clean.is_empty() {
        return;
    }
    let g = &mut *g;
    crate::titleviews::aliases_of_range(at, len, MANY_VIEWS, |a| {
        let block = a / BLOCK;
        if g.protected.contains(&block) && g.clean.remove(&block) {
            PUBLISHED.clear(block);
            g.dirty.insert(block);
            bump_region_epochs(block * BLOCK, (block + 1) * BLOCK);
            ALIASES[1].fetch_add(1, Ordering::Relaxed);
        }
    });
}

/// Whether every block of `[at, at + len)` is one we made read-only
/// ourselves ([`protect`]) and that has not been remapped since.
///
/// 0 if it is; else why not: 1 the guards' lock is held, 2 some block is
/// view memory the guards know but not read-only by us now (open for writing,
/// absent, an alias), 3 some block is memory the guards do not keep.
pub(crate) fn read_only_why(at: usize, len: usize) -> u8 {
    if len == 0 {
        return 3;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let g = match GUARDS.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return 1,
    };
    if first_missing(&g.protected, first, last) == last {
        return 0;
    }
    let known = |b: &usize| {
        g.protected.contains(b)
            || g.absent.contains(b)
            || g.views.contains(b)
            || g.is_covered(*b, *b + 1)
            || g.alias.contains_key(b)
            || g.alias_of.contains_key(b)
    };
    if (first..last).all(|b| known(&b)) { 2 } else { 3 }
}

/// Sets one block's protection; true if it was set.
fn set_block(block: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    // SAFETY: title view memory; only its protection changes.
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

/// Makes the other addresses of the guarded blocks among `[from, to)`
/// read-only too (see [`Guards::alias`]), so that a write through any of
/// them faults and marks the block written.
fn protect_aliases(g: &mut Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::PAGE_READONLY;
    for block in from..to {
        if !g.protected.contains(&block) {
            continue;
        }
        let aliases = crate::titleviews::aliases_of_block(block * BLOCK);
        if aliases.len() >= MANY_VIEWS {
            ALIASES[2].fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if !aliases.is_empty() && !g.alias_of.contains_key(&block) {
            ALIASES[0].fetch_add(1, Ordering::Relaxed);
        }
        for alias in aliases {
            let a = alias / BLOCK;
            // Read-only already: guarded itself, or an alias of another.
            let read_only = g.protected.contains(&a) || g.alias.contains_key(&a);
            if !read_only {
                wait_off_lock_open_range(a, a + 1);
                if !set_block(a, PAGE_READONLY) {
                    continue;
                }
                PUBLISHED.clear(a);
            }
            g.alias.entry(a).or_default().insert(block);
            g.alias_of.entry(block).or_default().insert(a);
        }
    }
}

/// Forgets the alias links of guarded block `block`, giving write access
/// back to aliases that guard nothing else (and are not guarded blocks).
/// The number of aliases whose protection changed.
fn release_aliases(g: &mut Guards, block: usize) -> usize {
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    let mut opened = 0;
    for a in g.alias_of.remove(&block).unwrap_or_default() {
        let Some(shown) = g.alias.get_mut(&a) else { continue };
        shown.remove(&block);
        if shown.is_empty() {
            g.alias.remove(&a);
            if !g.protected.contains(&a) {
                PUBLISHED.clear(a);
                opened += usize::from(set_block(a, PAGE_READWRITE));
            }
        }
    }
    opened
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = crate::vmcalls::timed(
        || unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) },
        |_| crate::vmcalls::Vm::Query,
    );
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; true if any was guarded.
fn open(g: &mut Guards, start: usize, end: usize) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Zero-allocation fast path for single-block writes when no aliases exist.
    if first + 1 == last && g.alias.is_empty() {
        if g.protected.remove(&first) {
            PUBLISHED.clear(first);
            g.clean.remove(&first);
            g.dirty.insert(first);
            bump_region_epochs(first * BLOCK, (first + 1) * BLOCK);
            set_block(first, windows_sys::Win32::System::Memory::PAGE_READWRITE);
            return true;
        }
        return false;
    }
    let mut to_open = Vec::new();
    let opened = open_into(g, start, end, &mut to_open);
    open_blocks(to_open);
    opened
}

/// Before our writes into title memory at `ranges` (address, length), all
/// their guarded blocks are given write access back together, one
/// protection change per run of adjoining blocks across all of them; the
/// `writing` of each that follows then finds nothing to open.
pub(crate) fn opening(ranges: impl Iterator<Item = (usize, usize)>) {
    let ranges: Vec<(usize, usize)> = ranges.collect();
    for &(at, len) in &ranges {
        crate::finals::written(at, len, true);
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut stripes: Vec<usize> = Vec::new();
    for (at, len) in ranges {
        let end = at.saturating_add(len);
        if at < end {
            let s0 = (at / BLOCK) / STRIPE_BLOCKS;
            let s1 = ((end - 1) / BLOCK) / STRIPE_BLOCKS;
            if s1 - s0 + 1 >= BLOCK_STRIPES {
                stripes.extend(0..BLOCK_STRIPES);
            } else {
                stripes.extend((s0..=s1).map(|s| s & (BLOCK_STRIPES - 1)));
            }
        }
        spans.push((at, end));
    }
    let _stripes = lock_block_stripe_list(&mut stripes);
    let mut g = guards_mut();
    let mut to_open = Vec::new();
    for (a, b) in spans {
        open_into(&mut g, a, b, &mut to_open);
    }
    open_blocks(to_open);
}

/// [`open`]'s notes; the blocks to give write access back to are put in
/// `to_open`.
fn open_into(g: &mut Guards, start: usize, end: usize, to_open: &mut Vec<usize>) -> bool {
    if start >= end || (g.protected.is_empty() && g.alias.is_empty()) {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // Single-block fast path when `first` is not itself an alias.
    if first + 1 == last && (g.alias.is_empty() || !g.alias.contains_key(&first)) {
        if g.protected.remove(&first) {
            PUBLISHED.clear(first);
            g.clean.remove(&first);
            g.dirty.insert(first);
            bump_region_epochs(first * BLOCK, (first + 1) * BLOCK);
            to_open.push(first);
            let _ = release_aliases(g, first);
            return true;
        }
        return false;
    }
    let range = first..last;
    let blocks: Vec<usize> = g.protected.range(range.clone()).copied().collect();
    let shown: Vec<usize> = if g.alias.is_empty() {
        Vec::new()
    } else {
        g.alias.range(range).flat_map(|(_, s)| s.iter().copied()).collect()
    };
    let mut opened = false;
    for block in blocks.into_iter().chain(shown) {
        if g.protected.remove(&block) {
            PUBLISHED.clear(block);
            g.clean.remove(&block);
            g.dirty.insert(block);
            bump_region_epochs(block * BLOCK, (block + 1) * BLOCK);
            to_open.push(block);
            opened = true;
        }
        opened |= release_aliases(g, block) > 0;
    }
    opened
}

/// Gives write access back to `to_open` (blocks [`open_into`] took off the
/// guards), one protection change per run of adjoining blocks.
fn open_blocks(mut to_open: Vec<usize>) {
    let _zone = larp_tracy::zone!("guards: open blocks");
    use windows_sys::Win32::System::Memory::PAGE_READWRITE;
    if !to_open.is_empty() {
        to_open.sort_unstable();
        to_open.dedup();
        let mut i = 0;
        while i < to_open.len() {
            let mut k = i + 1;
            while k < to_open.len() && to_open[k] == to_open[k - 1] + 1 {
                k += 1;
            }
            if !set_blocks(to_open[i], to_open[k - 1] + 1, PAGE_READWRITE) {
                for &block in &to_open[i..k] {
                    set_block(block, PAGE_READWRITE);
                }
            }
            i = k;
        }
    }
}

/// Sets blocks `[from, to)`'s protection in one call; true if it was set.
fn set_blocks(from: usize, to: usize, protection: u32) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    let mut old = 0;
    // SAFETY: title view memory; only its protection changes.
    crate::vmcalls::timed(
        || unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, protection, &mut old) },
        |_| crate::vmcalls::Vm::Protect,
    ) != 0
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks
/// ([`write_begins`]). The consumers are told ([`write_told`]) when what it
/// returns is dropped, so it is held until the bytes are in, whole or in
/// part.
#[must_use]
pub(crate) fn writing(at: usize, len: usize) -> Writing {
    write_begins(at, len);
    Writing(at, len)
}

/// Our write into title memory that [`writing`] opened: dropped once the
/// bytes are in.
pub(crate) struct Writing(usize, usize);

impl Drop for Writing {
    fn drop(&mut self) {
        write_told(self.0, self.1);
    }
}

/// What has to come before a write of ours into title memory `[at, at +
/// len)`: what is final there stops being so, and its guarded blocks are
/// opened. It tells no consumer of the bytes: [`write_told`] does, once they are
/// in.
fn write_begins(at: usize, len: usize) {
    crate::finals::written(at, len, false);
    let end = at.saturating_add(len);
    let _stripes = lock_block_stripes(at, end);
    let mut g = guards_mut();
    open(&mut g, at, end);
    #[cfg(feature = "diagnostics")]
    unobserve(at, end);
}

/// A write of ours into title memory `[at, at + len)` is done (after
/// [`write_begins`]): the consumers that take the bytes at their own pace
/// are told.
fn write_told(at: usize, len: usize) {
    crate::texevents::ours(at, len);
}

/// [`writing`] and then our own write `write` into title memory `[at, at +
/// len)` (`crate::host::write_mapped` of what shaders wrote), with the
/// guards' lock held from the opening until the bytes are in.
pub(crate) fn our_write<R>(at: usize, len: usize, write: impl FnOnce() -> R) -> R {
    our_write_with(at, len, write, write_told)
}

fn our_write_with<R>(
    at: usize,
    len: usize,
    write: impl FnOnce() -> R,
    notify: impl FnOnce(usize, usize),
) -> R {
    crate::finals::written(at, len, true);
    crate::bufobj::layer_writes(at, len);
    let end = at.saturating_add(len);
    let _stripes = lock_block_stripes(at, end);
    let mut g = guards_mut();
    open(&mut g, at, end);
    #[cfg(feature = "diagnostics")]
    unobserve(at, end);
    let r = write();
    drop(g);
    drop(_stripes);
    // Notify texture consumers only after `write()` finishes and `GUARDS`/`BLOCK_LOCKS` are released.
    notify(at, len);
    crate::heapfeed::layer_wrote(at, len);
    r
}

/// Before the runtime writes title memory `[at, at + len)`: the guarded
/// blocks are opened and nothing is told yet. [`kernel_wrote`] follows when
/// the bytes are in.
pub fn kernel_write_begins(at: usize, len: usize) {
    write_begins(at, len);
}

/// After [`kernel_write_begins`]: the runtime's write into title memory
/// `[at, at + len)` is done, whole or in part.
pub fn kernel_wrote(at: usize, len: usize) {
    write_told(at, len);
}

/// Reads of title memory in place under way, and changes of its mapping,
/// by the bytes they touch.
struct Spans {
    next: u64,
    reads: Vec<(u64, usize, usize)>,
    changes: Vec<(u64, usize, usize, bool)>,
    waiting: usize,
}

static SPANS: Mutex<Spans> = Mutex::new(Spans {
    next: 0,
    reads: Vec::new(),
    changes: Vec::new(),
    waiting: 0,
});

/// Told when a read or a change ends while a thread waits.
static SPANS_LEFT: std::sync::Condvar = std::sync::Condvar::new();

fn spans() -> std::sync::MutexGuard<'static, Spans> {
    SPANS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until a read or a change ends.
fn spans_wait(
    mut s: std::sync::MutexGuard<'static, Spans>,
    what: crate::stall::Doing,
    at: usize,
) -> std::sync::MutexGuard<'static, Spans> {
    let _noted = crate::stall::doing(what, at as u64);
    s.waiting += 1;
    let mut s = SPANS_LEFT.wait(s).unwrap_or_else(|e| e.into_inner());
    s.waiting -= 1;
    s
}

/// Whether `[a, b)` and `[c, d)` share a byte.
fn meet(a: usize, b: usize, c: usize, d: usize) -> bool {
    a < d && c < b
}

impl Spans {
    fn read(&mut self, at: usize, end: usize) -> Span {
        self.next += 1;
        self.reads.push((self.next, at, end));
        Span(self.next, false)
    }
}

/// A read's or a change's place in [`SPANS`] (its number, and whether a
/// change), given up when dropped.
struct Span(u64, bool);

impl Drop for Span {
    fn drop(&mut self) {
        let mut s = spans();
        if self.1 {
            s.changes.retain(|c| c.0 != self.0);
        } else if let Some(i) = s.reads.iter().position(|r| r.0 == self.0) {
            s.reads.swap_remove(i);
        }
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// Since the last frame-rate line: changes of title memory's mapping, the
/// microseconds they waited for reads in place, and those they were under
/// way.
pub(crate) static REMAPS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// View mapping and gap-fault diagnostics counters.
pub(crate) static VIEW_CALLS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
/// The lowest and the end of the highest address a change of mapping ever
/// held: a fault outside is not a gap's.
static CHANGED: [AtomicUsize; 2] =
    [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];

/// Why a view of title memory ended short of the pages asked for
/// ([`title_memory_view_short`]).
#[derive(Clone, Copy)]
pub enum ViewShort {
    Section,
    Place,
    Placeholders,
    Joined,
}

/// A view of title memory ended short `n` times (or pages) for `why`.
pub fn title_memory_view_short(why: ViewShort, n: usize) {
    let i = match why {
        ViewShort::Section => 8,
        ViewShort::Place => 9,
        ViewShort::Placeholders => 10,
        ViewShort::Joined => 11,
    };
    VIEW_CALLS[i].fetch_add(n as u64, Ordering::Relaxed);
}
/// The runtime's views of title memory alive now.
pub(crate) static VIEWS_ALIVE: AtomicU64 = AtomicU64::new(0);

/// The runtime mapped (`map`) or took away a view of `pages` pages of
/// title memory, and `alive` views are mapped now.
pub fn title_memory_view_call(map: bool, pages: usize, alive: usize) {
    let i = if map { 0 } else { 2 };
    VIEW_CALLS[i].fetch_add(1, Ordering::Relaxed);
    VIEW_CALLS[i + 1].fetch_add(pages as u64, Ordering::Relaxed);
    VIEWS_ALIVE.store(alive as u64, Ordering::Relaxed);
}

/// The runtime took a view away for a part of it only and maps `again`
/// pages of it again where they were.
pub fn title_memory_view_cut(again: usize) {
    VIEW_CALLS[4].fetch_add(1, Ordering::Relaxed);
    VIEW_CALLS[5].fetch_add(again as u64, Ordering::Relaxed);
}

thread_local! {
    /// The changes of mapping this thread has under way or waits to make.
    static CHANGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Handles transient faults during view unmap/remap gaps.
fn install_gap() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_gap(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if CHANGING.get() != 0 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        const READ: usize = 0;
        const WRITE: usize = 1;
        if (what != READ && what != WRITE)
            || at < CHANGED[0].load(Ordering::Relaxed)
            || at >= CHANGED[1].load(Ordering::Relaxed)
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let held = |s: &Spans| s.changes.iter().any(|c| c.1 <= at && at < c.2);
        let mut s = spans();
        if held(&s) {
            while held(&s) {
                s = spans_wait(s, crate::stall::Doing::Handler, at);
            }
            drop(s);
            VIEW_CALLS[6].fetch_add(1, Ordering::Relaxed);
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        let again = accessible(at, what == WRITE);
        drop(s);
        if again {
            VIEW_CALLS[7].fetch_add(1, Ordering::Relaxed);
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only reads the spans and waits on them.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_gap));
    });
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping {
    _held: Span,
    since: std::time::Instant,
}

impl Drop for Remapping {
    fn drop(&mut self) {
        REMAPS[2].fetch_add(self.since.elapsed().as_micros() as u64, Ordering::Relaxed);
        CHANGING.set(CHANGING.get().saturating_sub(1));
    }
}

/// The runtime is about to map, unmap or move physical pages of title
/// memory `[at, at + len)`: until what it returns is dropped, no read of
/// those bytes in place is under way and none begins.
pub fn title_memory_remapping(at: usize, len: usize) -> Remapping {
    install_gap();
    CHANGED[0].fetch_min(at, Ordering::Relaxed);
    CHANGED[1].fetch_max(at.saturating_add(len), Ordering::Relaxed);
    CHANGING.set(CHANGING.get() + 1);
    let started = std::time::Instant::now();
    let held = {
        let end = at.saturating_add(len);
        let mut s = spans();
        s.next += 1;
        let id = s.next;
        s.changes.push((id, at, end, false));
        while s.reads.iter().any(|r| meet(r.1, r.2, at, end))
            || s.changes.iter().any(|c| c.3 && meet(c.1, c.2, at, end))
        {
            s = spans_wait(s, crate::stall::Doing::ChangeWait, at);
        }
        if let Some(c) = s.changes.iter_mut().find(|c| c.0 == id) {
            c.3 = true;
        }
        Span(id, true)
    };
    REMAPS[0].fetch_add(1, Ordering::Relaxed);
    REMAPS[1].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    Remapping {
        _held: held,
        since: std::time::Instant::now(),
    }
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] Span);

/// For reading title memory `[at, at + len)` in place: until what it
/// returns is dropped, the runtime changes no mapping of those bytes.
pub fn title_memory_reading(at: usize, len: usize) -> Reading {
    let end = at.saturating_add(len);
    let mut s = spans();
    while s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        s = spans_wait(s, crate::stall::Doing::ReadingWait, at);
    }
    Reading(s.read(at, end))
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping of those bytes (or waits to).
pub fn title_memory_reading_now(at: usize, len: usize) -> Option<Reading> {
    let end = at.saturating_add(len);
    let mut s = spans();
    if s.changes.iter().any(|c| meet(c.1, c.2, at, end)) {
        return None;
    }
    Some(Reading(s.read(at, end)))
}

/// The runtime mapped or unmapped title memory `[at, at + len)`: what it
/// shows is new and read-write, so it is no longer guarded (nor known
/// unmapped).
pub fn title_memory_remapped(at: usize, len: usize) {
    crate::finals::remapped(at, len);
    crate::resource::note_title_memory_unmapped(at, len);
    #[cfg(feature = "diagnostics")]
    let _counted = crate::vmcalls::remapped(len);
    unguarded(at, len);
}

/// The runtime takes the view over title memory `[at, at + len)` away and
/// maps the same pages again at the same addresses, as a part of another
/// view. Called before the view goes.
pub fn title_memory_view_again(at: usize, len: usize) {
    unguarded(at, len);
}

/// [`title_memory_remapped`] and [`title_memory_view_again`]: the views
/// told of `[at, at + len)` are forgotten and its guards given up.
fn unguarded(at: usize, len: usize) {
    crate::titleviews::views_gone(at, len);
    if len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let (first, last) = (at / BLOCK, end.div_ceil(BLOCK));
    let range = first..last;
    let _stripes = lock_block_stripes(at, end);
    let mut g = guards_mut();
    // Taken under `GUARDS` to preserve the global `GUARDS -> OBSERVED` lock order.
    #[cfg(feature = "diagnostics")]
    if crate::writers::observing() {
        OBSERVED.lock().unwrap_or_else(|e| e.into_inner()).retain(|block, _| !range.contains(block));
    }
    PUBLISHED.clear_range(first, last);
    bump_region_epochs(at, end);
    g.uncover(first, last);
    g.remap_epoch = g.remap_epoch.wrapping_add(1);
    // Single-block fast path (common for `XMemMapPhysicalPagesScatter`
    // single-page remaps): zero `Vec` allocations under `GUARDS`.
    if first + 1 == last {
        g.absent.remove(&first);
        g.views.remove(&first);
        if !g.hot.is_empty() {
            g.hot.remove(&first);
        }
        if !g.guarded_at.is_empty() {
            g.guarded_at.remove(&first);
        }
        if g.protected.remove(&first) {
            g.clean.remove(&first);
            let _opened = release_aliases(&mut g, first);
            #[cfg(feature = "diagnostics")]
            crate::vmcalls::aliases_released(_opened);
        }
        if !g.alias.is_empty()
            && let Some(shown) = g.alias.remove(&first)
        {
            for block in shown {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&first);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
        return;
    }
    if !g.absent.is_empty() {
        let absent: Vec<usize> = g.absent.range(range.clone()).copied().collect();
        for block in absent {
            g.absent.remove(&block);
        }
    }
    if !g.views.is_empty() {
        let views: Vec<usize> = g.views.range(range.clone()).copied().collect();
        for block in views {
            g.views.remove(&block);
        }
    }
    if !g.hot.is_empty() || !g.guarded_at.is_empty() {
        let gone: Vec<usize> = g.hot.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.hot.remove(&block);
        }
        let gone: Vec<usize> = g.guarded_at.range(range.clone()).map(|(&b, _)| b).collect();
        for block in gone {
            g.guarded_at.remove(&block);
        }
    }
    if !g.protected.is_empty() {
        let blocks: Vec<usize> = g.protected.range(range.clone()).copied().collect();
        for block in blocks {
            g.protected.remove(&block);
            g.clean.remove(&block);
            let _opened = release_aliases(&mut g, block);
            #[cfg(feature = "diagnostics")]
            crate::vmcalls::aliases_released(_opened);
        }
    }
    if !g.alias.is_empty() {
        let aliases: Vec<usize> = g.alias.range(range).map(|(&a, _)| a).collect();
        for a in aliases {
            for block in g.alias.remove(&a).unwrap_or_default() {
                if let Some(set) = g.alias_of.get_mut(&block) {
                    set.remove(&a);
                    if set.is_empty() {
                        g.alias_of.remove(&block);
                    }
                }
            }
        }
    }
}

/// Opens a single unaliased guarded `block`, releasing `GUARDS` before calling
/// `VirtualProtect` while caller holds `BLOCK_LOCKS[stripe_idx]`.
fn open_unaliased_block(
    mut g: std::sync::RwLockWriteGuard<'static, Guards>,
    block: usize,
    stripe_idx: usize,
) {
    PUBLISHED.clear(block);
    g.clean.remove(&block);
    g.dirty.insert(block);
    faulted(&mut g, block);
    bump_region_epochs(block * BLOCK, (block + 1) * BLOCK);
    OFF_LOCK_OPEN[stripe_idx].fetch_add(1, Ordering::SeqCst);
    drop(g);
    let _ = set_block(block, windows_sys::Win32::System::Memory::PAGE_READWRITE);
    OFF_LOCK_OPEN[stripe_idx].fetch_sub(1, Ordering::Release);
}

/// Opens a guarded block at `at` (or returns `true` if another thread already
/// made it read-write). Returns `(handled, guard_fault, observed_fault)`.
fn try_open_guarded_inner(at: usize) -> (bool, bool, bool) {
    let block = at / BLOCK;
    let stripe_idx = block_stripe(block);
    // Preserve `BLOCK_LOCKS -> GUARDS` across re-check, VirtualProtect, and writable().
    let _stripe = BLOCK_LOCKS[stripe_idx]
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    #[allow(unused_mut)]
    let mut observed_any = false;
    for _ in 0..2 {
        let mut g = guards_mut();
        #[cfg(feature = "diagnostics")]
        {
            observed_any |= unobserve(at, at + 1);
        }
        let is_aliased = g.alias.contains_key(&block) || g.alias_of.contains_key(&block);
        if is_aliased {
            if open(&mut g, at, at + 1) {
                faulted(&mut g, block);
                return (true, true, observed_any);
            }
            drop(g);
            if observed_any {
                return (true, false, true);
            }
            if writable(at) {
                return (true, false, false);
            }
            return (false, false, false);
        }
        if g.protected.remove(&block) {
            open_unaliased_block(g, block, stripe_idx);
            return (true, true, observed_any);
        }
        drop(g);
        if observed_any {
            return (true, false, true);
        }
        if writable(at) {
            return (true, false, false);
        }
    }
    (false, false, false)
}

#[cfg(test)]
pub(crate) fn try_open_guarded(at: usize) -> bool {
    let (handled, guard_fault, _) = try_open_guarded_inner(at);
    #[cfg(feature = "diagnostics")]
    if guard_fault {
        crate::copystat::add(crate::copystat::C::GuardFaults, 1);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = guard_fault;
    handled
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const WRITE: usize = 1;
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let at = r.ExceptionInformation[1];
        let _noted = crate::stall::doing(crate::stall::Doing::Handler, at as u64);
        let (handled, guard_fault, observed_fault) = try_open_guarded_inner(at);
        #[cfg(feature = "diagnostics")]
        {
            if guard_fault {
                crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                *FAULTED.lock().unwrap_or_else(|e| e.into_inner()).entry(at / BLOCK).or_insert(0) += 1;
            }
            if guard_fault || observed_fault {
                // SAFETY: the system passes the faulting thread's context.
                crate::writers::fault(unsafe { (*info).ContextRecord }, at);
            }
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (guard_fault, observed_fault);
        if handled {
            EXCEPTION_CONTINUE_EXECUTION
        } else {
            EXCEPTION_CONTINUE_SEARCH
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// Diagnostics, with `crate::writers::observing`: blocks of write-watched
/// memory made read-only after a refresh took them, with the protection
/// they had, only so that the first write to each is a fault whose writer
/// can be named.
#[cfg(feature = "diagnostics")]
static OBSERVED: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());

/// A refresh asked about title memory `[start, end)`: with
/// `crate::writers::observing`, its blocks that are not view memory are made
/// read-only until their next write.
#[cfg(feature = "diagnostics")]
pub(crate) fn observe(start: usize, end: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if !crate::writers::observing() || start >= end {
        return;
    }
    let g = guards_read();
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    for block in start / BLOCK..end.div_ceil(BLOCK) {
        if g.protected.contains(&block) || g.absent.contains(&block) || g.views.contains(&block) || observed.contains_key(&block) {
            continue;
        }
        wait_off_lock_open_range(block, block + 1);
        let mut old = 0;
        // SAFETY: title memory; only its protection changes.
        if unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } == 0 {
            continue;
        }
        if old == PAGE_READWRITE {
            observed.insert(block, old);
        } else {
            // SAFETY: as above.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
    }
}

/// Gives the blocks of `[start, end)` made read-only by [`observe`] their
/// protection back; whether any was.
#[cfg(feature = "diagnostics")]
fn unobserve(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::VirtualProtect;
    if !crate::writers::observing() {
        return false;
    }
    let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
    let blocks: Vec<(usize, u32)> = observed.range(start / BLOCK..end.div_ceil(BLOCK)).map(|(&b, &p)| (b, p)).collect();
    for &(block, protection) in &blocks {
        observed.remove(&block);
        let mut old = 0;
        // SAFETY: title memory; only its protection changes.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, protection, &mut old) };
    }
    !blocks.is_empty()
}

/// Diagnostics: guard faults taken per block since the start.
#[cfg(feature = "diagnostics")]
static FAULTED: Mutex<BTreeMap<usize, u64>> = Mutex::new(BTreeMap::new());

/// Whether `at` is committed memory that can be read now, or written with
/// `write` (read-only memory is another handler's: a guard's).
fn accessible(at: usize, write: bool) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READONLY, PAGE_READWRITE,
        VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    let can = match info.Protect {
        PAGE_READWRITE | PAGE_EXECUTE_READWRITE => true,
        PAGE_READONLY | PAGE_EXECUTE_READ => !write,
        _ => false,
    };
    n != 0 && info.State == MEM_COMMIT && can
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// Diagnostics: every call of the kernel's write watch by the page range it
/// asked about, so the calls a report counts are named: each range by the
/// host copies' spans asked in it and the creation each lies in.
#[cfg(feature = "diagnostics")]
pub(crate) mod calls {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::Mutex;

    use super::PAGE;

    /// (site, first page, last page, failed) -> calls since the last report.
    static CALLS: Mutex<Option<HashMap<(u8, usize, usize, bool), u64>>> = Mutex::new(None);

    /// (first page, last page) -> the spans `(start, end)` of the host
    /// copies asked about in that range since the last report (at most
    /// [`SPANS`]), and whether others were left out.
    type Covered = HashMap<(usize, usize), (BTreeSet<(usize, usize)>, bool)>;
    static COVERED: Mutex<Option<Covered>> = Mutex::new(None);

    const SPANS: usize = 4;

    pub(super) fn note(site: u8, first: usize, last: usize, failed: bool) {
        let mut map = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(HashMap::new).entry((site, first, last, failed)).or_insert(0) += 1;
    }

    pub(super) fn covered(first: usize, last: usize, start: usize, end: usize) {
        let mut map = COVERED.lock().unwrap_or_else(|e| e.into_inner());
        let (spans, more) = map.get_or_insert_with(HashMap::new).entry((first, last)).or_default();
        if spans.len() < SPANS || spans.contains(&(start, end)) {
            spans.insert((start, end));
        } else {
            *more = true;
        }
    }

    pub(super) fn covering(ahead: &[(usize, usize)], ranges: &[(usize, usize)]) {
        for &(start, end) in ranges {
            if start >= end {
                continue;
            }
            let (first, last) = (start / PAGE, end.div_ceil(PAGE));
            if let Some(&(a, b)) = ahead.iter().find(|&&(a, b)| a <= first && last <= b) {
                covered(a, b, start, end);
            }
        }
    }

    fn span_words(start: usize, end: usize) -> String {
        let at = format!("{start:#x}+{:#x}", end - start);
        match crate::bufobj::seen::holding(start) {
            Some(d) if d.start == start && d.len == end - start => format!("{at}, the creation of {}", d.words()),
            Some(d) => format!("{at}, in the creation of {}", d.words()),
            None => format!("{at}, in no creation"),
        }
    }

    pub(crate) fn report(frames: f64) {
        let Some(map) = CALLS.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
        let covered = COVERED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let total: u64 = map.values().sum();
        let mut rows: Vec<_> = map.into_iter().collect();
        rows.sort_by_key(|&(k, n)| (std::cmp::Reverse(n), k));
        let distinct = rows.len();
        let words: Vec<String> = rows
            .iter()
            .take(16)
            .map(|&((site, first, last, failed), n)| {
                let (start, len) = (first * PAGE, (last - first) * PAGE);
                let copies = match covered.get(&(first, last)) {
                    Some((spans, more)) if !spans.is_empty() => format!(
                        "copies {}{}",
                        spans.iter().map(|&(a, b)| span_words(a, b)).collect::<Vec<_>>().join(" | "),
                        if *more { " | and others" } else { "" },
                    ),
                    _ => "no copy named".to_owned(),
                };
                format!(
                    "{:.2} a frame {start:#x}+{len:#x} {} ({}{}; {copies})",
                    n as f64 / frames,
                    if site == 0 { "in the submission's one asking" } else { "by a refresh alone" },
                    crate::regions::describe(crate::regions::base_of(start)),
                    if failed { ", refused by the kernel" } else { "" },
                )
            })
            .collect();
        tracing::debug!(
            "  write watch calls by the range asked, per frame {:.1} over {distinct} distinct ranges; the most asked: {}",
            total as f64 / frames,
            words.join("; "),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
    };

    /// Serializes tests that touch global `AHEAD` state or install/exercise `MEM_MAPPED` views.
    static WATCH_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct MappedView {
        mapping: windows_sys::Win32::Foundation::HANDLE,
        base: usize,
        len: usize,
    }

    impl MappedView {
        fn new(blocks: usize) -> Self {
            let len = blocks * BLOCK;
            // SAFETY: creates an anonymous page-file-backed section and maps a read-write view.
            unsafe {
                let mapping = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    len as u32,
                    std::ptr::null(),
                );
                assert!(!mapping.is_null(), "CreateFileMappingW failed");
                let view = MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, len);
                assert!(!view.Value.is_null(), "MapViewOfFile failed");
                Self {
                    mapping,
                    base: view.Value as usize,
                    len,
                }
            }
        }
    }

    impl Drop for MappedView {
        fn drop(&mut self) {
            unguarded(self.base, self.len);
            let first = self.base / PAGE;
            let last = (self.base + self.len).div_ceil(PAGE);
            journal_clear_range(first, last);
            // SAFETY: handle and view came from CreateFileMappingW / MapViewOfFile.
            unsafe {
                UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.base as *mut _,
                });
                CloseHandle(self.mapping);
            }
        }
    }

    fn empty_guards() -> Guards {
        Guards {
            protected: BTreeSet::new(),
            clean: BTreeSet::new(),
            absent: BTreeSet::new(),
            covered: BTreeMap::new(),
            dirty: BTreeSet::new(),
            remap_epoch: 0,
            alias: BTreeMap::new(),
            alias_of: BTreeMap::new(),
            views: BTreeSet::new(),
            guarded_at: BTreeMap::new(),
            hot: BTreeMap::new(),
        }
    }

    #[test]
    fn dirty4k_and_light_refresh_switches_default_on_and_allow_disable() {
        assert!(dirty4k_enabled(None));
        assert!(dirty4k_enabled(Some("1")));
        assert!(dirty4k_enabled(Some("on")));
        assert!(!dirty4k_enabled(Some("0")));
        assert!(!dirty4k_enabled(Some("off")));
        assert!(!dirty4k_enabled(Some("false")));
        assert!(!dirty4k_enabled(Some("NO")));

        assert!(light_refresh_enabled(None));
        assert!(light_refresh_enabled(Some("1")));
        assert!(!light_refresh_enabled(Some("0")));
        assert!(!light_refresh_enabled(Some("off")));
    }

    #[test]
    fn normalize_ahead_and_ahead_covers_match_page_union() {
        let mut ahead = Vec::new();
        normalize_ahead(&mut ahead);
        assert!(ahead.is_empty());
        assert!(!ahead_covers(&ahead, 0, 1));
        assert!(!ahead_covers(&ahead, 0, 0));

        let mut ahead = vec![(20, 30), (5, 10), (10, 15), (7, 12), (25, 40), (50, 55)];
        normalize_ahead(&mut ahead);
        assert_eq!(ahead, vec![(5, 15), (20, 40), (50, 55)]);

        assert!(ahead_covers(&ahead, 5, 15));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 20, 40));
        assert!(ahead_covers(&ahead, 50, 55));
        assert!(!ahead_covers(&ahead, 4, 10));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 15, 20));
        assert!(!ahead_covers(&ahead, 54, 56));
        assert!(ahead_covers(&ahead, 5, 5));
        assert!(ahead_covers(&ahead, 15, 15));
        assert!(!ahead_covers(&ahead, 16, 16));
        assert!(!ahead_covers(&ahead, 0, 0));
        assert!(!ahead_covers(&ahead, 12, 8));
        assert!(!ahead_covers(&ahead, 20, 19));
        assert!(!ahead_covers(&ahead, 4, 5));
        assert!(!ahead_covers(&ahead, 15, 16));
        assert!(!ahead_covers(&ahead, 4, 6));
        assert!(!ahead_covers(&ahead, 14, 16));
        assert!(!ahead_covers(&ahead, 19, 21));
        assert!(!ahead_covers(&ahead, 39, 41));
        assert!(ahead_covers(&ahead, 8, 12));
        assert!(ahead_covers(&ahead, 5, 15));
        assert!(!ahead_covers(&ahead, 14, 21));

        let max = usize::MAX;
        let mut hi = vec![(max - 20, max - 10), (max - 10, max), (max - 15, max - 5)];
        normalize_ahead(&mut hi);
        assert_eq!(hi, vec![(max - 20, max)]);
        assert!(ahead_covers(&hi, max - 20, max));
        assert!(ahead_covers(&hi, max - 1, max));
        assert!(ahead_covers(&hi, max, max));
        assert!(!ahead_covers(&hi, max - 21, max));
        assert!(!ahead_covers(&hi, max, max - 1));
        let mut hi_set: BTreeSet<usize> = (max - 4..max).collect();
        assert_eq!(first_missing(&hi_set, max - 4, max), max);
        assert_eq!(missing_runs(&hi_set, max - 4, max), Vec::new());
        hi_set.remove(&(max - 2));
        assert_eq!(first_missing(&hi_set, max - 4, max), max - 2);
        assert_eq!(missing_runs(&hi_set, max - 4, max), vec![(max - 2, max - 1)]);
        assert_eq!(first_missing(&hi_set, max, max), max);
        assert_eq!(missing_runs(&hi_set, max, max), Vec::new());

        let mut seed = 0x5EED_CAFE_1234_5678u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut covered = [false; 128];
            let mut raw = Vec::new();
            let mut incremental = Vec::new();
            let count = (next() % 16) as usize;
            for _ in 0..count {
                let a = (next() % 120) as usize;
                let len = 1 + (next() % 16) as usize;
                let b = (a + len).min(128);
                raw.push((a, b));
                insert_ahead_run(&mut incremental, a, b);
                for slot in &mut covered[a..b] {
                    *slot = true;
                }
            }
            let mut norm = raw;
            normalize_ahead(&mut norm);
            assert_eq!(incremental, norm);
            for w in norm.windows(2) {
                assert!(w[0].0 < w[0].1);
                assert!(w[0].1 < w[1].0);
            }
            for _ in 0..64 {
                let a = (next() % 128) as usize;
                let b = (a + 1 + (next() % 20) as usize).min(128);
                let expected = covered[a..b].iter().all(|&c| c);
                assert_eq!(ahead_covers(&norm, a, b), expected, "norm={norm:?} query=({a},{b})");
            }
        }
    }

    #[test]
    fn ask_once_uncovered_normalizes_incrementally_and_counts_kernel_asks() {
        let p = |page: usize| page * PAGE;

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(20)), (p(20), p(30)), (p(15), p(25))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 20), (20, 30)]);

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(p(10), p(22)), (p(18), p(30)), (p(12), p(28))],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(ahead, vec![(10, 30)]);
        assert_eq!(asks, 2);
        assert_eq!(added, vec![(10, 22), (18, 30)]);

        let mut ahead = vec![(100, 110)];
        let mut asks = 0usize;
        let mut views = 0usize;
        let added = ask_once_uncovered(
            &mut ahead,
            &[
                (p(50), p(50)),
                (p(60), p(55)),
                (p(102), p(108)),
                (p(40), p(50)),
                (p(42), p(48)),
                (p(10), p(20)),
                (p(70), p(75)),
                (p(110), p(120)),
                (p(105), p(115)),
                (p(200), p(210)),
            ],
            |first| {
                if first == 70 {
                    views += 1;
                    true
                } else {
                    false
                }
            },
            |first, _last| {
                asks += 1;
                first != 200
            },
        );
        assert_eq!(ahead, vec![(10, 20), (40, 50), (100, 120)]);
        assert_eq!(views, 1);
        assert_eq!(asks, 4);
        assert_eq!(added, vec![(40, 50), (10, 20), (110, 120)]);

        let mut ahead = Vec::new();
        let mut asks = 0usize;
        let top_start = usize::MAX - 2 * PAGE + 1;
        let added = ask_once_uncovered(
            &mut ahead,
            &[(top_start, usize::MAX)],
            |_| false,
            |_, _| {
                asks += 1;
                true
            },
        );
        assert_eq!(asks, 1);
        let expected_pair = (top_start / PAGE, usize::MAX.div_ceil(PAGE));
        assert_eq!(ahead, vec![expected_pair]);
        assert_eq!(added, vec![expected_pair]);
        assert!(ahead_covers(&ahead, expected_pair.0, expected_pair.1));
    }

    #[test]
    fn only_committed_memory_that_is_no_view_is_other_memory() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_FREE, MEM_MAPPED, MEM_PRIVATE, MEM_RESERVE};
        assert_eq!(piece_of(MEM_COMMIT, MEM_MAPPED), Piece::View);
        assert_eq!(piece_of(MEM_COMMIT, MEM_PRIVATE), Piece::Other);
        assert_eq!(piece_of(MEM_RESERVE, MEM_MAPPED), Piece::Hole);
        assert_eq!(piece_of(MEM_RESERVE, MEM_PRIVATE), Piece::Hole);
        assert_eq!(piece_of(MEM_FREE, 0), Piece::Hole);
    }

    #[test]
    fn a_block_with_a_page_of_other_memory_in_it_is_other_memory() {
        let b = BLOCK;
        let regions = [(10 * b, 12 * b, Piece::View), (12 * b, 14 * b, Piece::Other), (14 * b, 16 * b, Piece::View)];
        assert_eq!(block_runs(10, 16, &regions), [(10, 12, Piece::View), (12, 14, Piece::Other), (14, 16, Piece::View)]);
        let regions = [(10 * b, 11 * b + 4096, Piece::View), (11 * b + 4096, 13 * b, Piece::Other)];
        assert_eq!(block_runs(10, 13, &regions), [(10, 11, Piece::View), (11, 13, Piece::Other)]);
        let regions = [(10 * b, 10 * b + 4096, Piece::Hole), (10 * b + 4096, 11 * b, Piece::View)];
        assert_eq!(block_runs(10, 12, &regions), [(10, 11, Piece::View), (11, 12, Piece::Hole)]);
        assert_eq!(block_runs(10, 12, &[(0, 100 * b, Piece::View)]), [(10, 12, Piece::View)]);
        assert_eq!(block_runs(10, 10, &[]), []);
    }

    #[test]
    fn a_run_from_a_view_into_other_memory_guards_the_view_alone() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFileEx, PAGE_READONLY, VirtualAlloc, VirtualFree, VirtualQuery,
        };
        let half = 4 * BLOCK;
        let protection = |at: usize| {
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
            info.Protect
        };
        unsafe {
            let mapping =
                CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, half as u32, std::ptr::null());
            assert!(!mapping.is_null());
            let mut placed = None;
            for _ in 0..64 {
                let base = VirtualAlloc(std::ptr::null(), 2 * half, MEM_RESERVE, PAGE_READWRITE) as usize;
                assert_ne!(base, 0);
                VirtualFree(base as *mut _, 0, MEM_RELEASE);
                let view = MapViewOfFileEx(mapping, FILE_MAP_ALL_ACCESS, 0, 0, half, base as *const _);
                if view.Value.is_null() {
                    continue;
                }
                let other = VirtualAlloc((base + half) as *const _, half, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                if other.is_null() {
                    UnmapViewOfFile(view);
                    continue;
                }
                placed = Some(base);
                break;
            }
            let base = placed.expect("a view with an allocation right behind it");
            let first = base / BLOCK;
            assert_eq!(pieces(first, first + 8), [(first, first + 4, Piece::View), (first + 4, first + 8, Piece::Other)]);

            let mut g = empty_guards();
            protect_views(&mut g, first, first + 8);
            assert_eq!(g.protected.iter().copied().collect::<Vec<_>>(), (first..first + 4).collect::<Vec<_>>());
            assert_eq!(g.clean, g.protected);
            assert!(g.absent.is_empty());
            assert_eq!(protection(base), PAGE_READONLY);
            assert_eq!(protection(base + half), PAGE_READWRITE);
            ((base + half) as *mut u8).write_volatile(1);

            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut _ });
            VirtualFree((base + half) as *mut _, 0, MEM_RELEASE);
            CloseHandle(mapping);
        }
    }

    #[test]
    fn first_missing_and_missing_runs_match_reference() {
        let full: BTreeSet<usize> = (100..200).collect();
        assert_eq!(first_missing(&full, 100, 200), 200);
        let runs = missing_runs(&full, 100, 200);
        assert!(runs.is_empty());
        assert_eq!(runs.capacity(), 0);

        assert_eq!(first_missing(&full, 150, 150), 150);
        assert_eq!(first_missing(&full, 160, 150), 150);
        assert_eq!(missing_runs(&full, 150, 150).capacity(), 0);
        assert_eq!(missing_runs(&full, 160, 150).capacity(), 0);

        let mut seed = 0xDEAD_BEEF_9876_5432u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut set = BTreeSet::new();
            let density = (next() % 101) as usize;
            for b in 0..128usize {
                if ((next() % 100) as usize) < density {
                    set.insert(b);
                }
            }
            let first = (next() % 128) as usize;
            let last = first + (next() % (129 - first) as u64) as usize;
            let expected_first = (first..last).find(|b| !set.contains(b)).unwrap_or(last);
            assert_eq!(first_missing(&set, first, last), expected_first);

            let runs = missing_runs(&set, first, last);
            let mut expanded = Vec::new();
            for &(a, b) in &runs {
                assert!(a < b);
                expanded.extend(a..b);
            }
            for w in runs.windows(2) {
                assert!(w[0].1 < w[1].0, "runs must be non-adjacent: {runs:?}");
            }
            let expected_missing: Vec<usize> = (first..last).filter(|b| !set.contains(b)).collect();
            assert_eq!(expanded, expected_missing);
            if expected_missing.is_empty() {
                assert_eq!(runs.capacity(), 0);
            }
        }
    }

    #[test]
    fn open_into_single_block_and_multi_block_match() {
        let mut g = empty_guards();
        let mut to_open = Vec::new();
        assert!(!open_into(&mut g, 4 * BLOCK, 5 * BLOCK, &mut to_open));
        assert!(to_open.is_empty());

        g.protected.extend([4, 5, 6]);
        g.clean.extend([4, 5, 6]);
        assert!(open_into(&mut g, 5 * BLOCK + 128, 5 * BLOCK + 129, &mut to_open));
        assert_eq!(to_open, vec![5]);
        assert!(!g.protected.contains(&5));
        assert!(!g.clean.contains(&5));
        assert!(g.dirty.contains(&5));
        assert!(g.protected.contains(&4) && g.protected.contains(&6));

        to_open.clear();
        assert!(!open_into(&mut g, 5 * BLOCK, 5 * BLOCK + 1, &mut to_open));
        assert!(to_open.is_empty());

        g.protected.insert(10);
        g.clean.insert(10);
        g.protected.insert(20);
        g.clean.insert(20);
        g.alias.entry(20).or_default().insert(10);
        g.alias_of.entry(10).or_default().insert(20);
        to_open.clear();
        assert!(open_into(&mut g, 20 * BLOCK, 20 * BLOCK + 1, &mut to_open));
        assert!(to_open.contains(&20));
        assert!(to_open.contains(&10));
        assert!(!g.protected.contains(&10));
        assert!(!g.protected.contains(&20));
        assert!(g.alias.is_empty());
        assert!(g.alias_of.is_empty());
    }

    #[test]
    fn asked_any_and_our_write_with_unlock_before_notify() {
        let mut written = crate::shadow::cold_skip::Written::new();
        written.insert(12, 5);
        written.insert(15, 7);
        let ahead = [(10, 20)];

        assert_eq!(asked_any_in(&ahead, &written, 10, 20, |_, w| w > 6), Some(true));
        assert_eq!(asked_any_in(&ahead, &written, 10, 14, |_, w| w > 6), Some(false));
        assert_eq!(asked_any_in(&ahead, &written, 18, 25, |_, _| true), None);

        let log = std::cell::RefCell::new(Vec::new());
        let ret = our_write_with(
            0x20000,
            0x1000,
            || {
                log.borrow_mut().push("write");
                42
            },
            |at, len| {
                assert_eq!((at, len), (0x20000, 0x1000));
                assert!(GUARDS.try_write().is_ok(), "GUARDS must be unlocked before notify");
                log.borrow_mut().push("notify");
            },
        );
        assert_eq!(ret, 42);
        assert_eq!(*log.borrow(), ["write", "notify"]);
    }

    #[test]
    fn an_answer_is_fresh_only_with_no_ask_once_in_flight() {
        assert!(fresh_answer(0));
        assert!(!fresh_answer(1));
        assert!(!fresh_answer(2));
    }

    #[test]
    fn a_writes_answer_between_an_ask_onces_askings_is_not_fresh() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const SIZE: usize = 32 << 20;
        // SAFETY: a reservation of our own, written only below and freed at the end.
        let base = unsafe {
            VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(base, 0);
        let alone = (base + (20 << 20), base + (20 << 20) + 4 * PAGE);
        let ranges = [(base, base + PAGE), (base + 2 * PAGE, base + 3 * PAGE), alone];
        let written_page = (alone.0 + PAGE) / PAGE;

        let (n0, _, fresh) = writes_fresh(alone.0, alone.1).expect("write-watched");
        assert!(fresh);
        let marked = ask_once_begin(&ranges);
        assert!(marked, "two ranges close together are asked ahead");
        let a = AHEAD.read().unwrap_or_else(|e| e.into_inner()).asked;
        assert!(n0 < a);
        let (n, _, fresh) = writes_fresh(alone.0, alone.1).expect("write-watched");
        assert!(a < n);
        assert!(!fresh, "an answer while an ask_once is in flight must not be fresh");
        // SAFETY: committed read-write memory of the reservation above.
        unsafe { ((alone.0 + PAGE) as *mut u8).write_volatile(1) };
        ask_once_finish(&ranges, marked);
        let (ahead_asked, pages) = asked(alone.0, alone.1).expect("held by the standing asking");
        let w = pages.iter().find(|&&(p, _)| p == written_page).map(|&(_, w)| w);
        assert!(w.is_some_and(|w| w > n && w <= ahead_asked), "w={w:?} n={n} ahead_asked={ahead_asked}");
        assert_eq!(ONCE_IN_FLIGHT.load(Ordering::Acquire), 0);
        assert!(!writes_fresh(alone.0, alone.1).expect("write-watched").2);
        ask_once_end();
        assert!(writes_fresh(alone.0, alone.1).expect("write-watched").2);
        journal_clear_range(base / PAGE, (base + SIZE).div_ceil(PAGE));
        // SAFETY: the reservation above, no longer used.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn journal_striping_records_and_reads_across_64mib_boundary() {
        let base_page = 0x20_0000usize;
        let boundary = ((base_page >> JOURNAL_PAGE_STRIPE_SHIFT) + 1) << JOURNAL_PAGE_STRIPE_SHIFT;
        let first = boundary - 2;
        let last = boundary + 3;
        journal_clear_range(first, last);
        let pages = [(first, 0x0001u16), (boundary - 1, 0x0010), (boundary, 0x0100), (last - 1, 0x8000)];
        let read = journal_record_and_read(&pages, 77, first, last, true);
        assert_eq!(
            read,
            vec![(first, 77), (boundary - 1, 77), (boundary, 77), (last - 1, 77)]
        );
        let read2 = journal_read_range(first, last);
        assert_eq!(read2, read);
        let subs = subpages(first * PAGE, last * PAGE);
        assert_eq!(
            subs,
            vec![
                (first, 77, 0, 0x0001),
                (boundary - 1, 77, 0, 0x0010),
                (boundary, 77, 0, 0x0100),
                (last - 1, 77, 0, 0x8000),
            ]
        );
        journal_clear_range(first, last);
    }

    #[test]
    fn subpages_accumulate_promote_and_respect_dirty4k_disable() {
        let first = 0x30_0000usize;
        let last = first + 2;
        journal_clear_range(first, last);
        DIRTY4K_HERE.set(Some(true));
        assert!(dirty4k());

        let _ = journal_record_and_read(&[(first, 0x0002)], 10, first, last, true);
        let _ = journal_record_and_read(&[(first, 0x0040)], 10, first, last, true);
        assert_eq!(subpages(first * PAGE, last * PAGE), vec![(first, 10, 0, 0x0042)]);

        let _ = journal_record_and_read(&[(first, 0x0008)], 11, first, last, true);
        assert_eq!(subpages(first * PAGE, last * PAGE), vec![(first, 11, 10, 0x0008)]);

        // Non-kernel range write promotes mask to u16::MAX.
        journal_record_range(first, last, 12);
        assert_eq!(subpages(first * PAGE, last * PAGE), vec![(first, 12, 11, u16::MAX)]);

        // Non-kernel `kernel_sub = false` record promotes existing entry to u16::MAX.
        let _ = journal_record_and_read(&[(first + 1, 0x0001)], 13, first, last, true);
        let _ = journal_record_and_read(&[(first + 1, 0x0004)], 14, first, last, false);
        assert_eq!(
            subpages(first * PAGE, last * PAGE),
            vec![(first, 12, 11, u16::MAX), (first + 1, 14, 13, u16::MAX)]
        );

        // LARP_DIRTY_4K=0 fallback returns empty subpages so caller falls back to full 64 KiB page.
        DIRTY4K_HERE.set(Some(false));
        assert!(!dirty4k());
        assert!(subpages(first * PAGE, last * PAGE).is_empty());
        DIRTY4K_HERE.set(None);

        journal_clear_range(first, last);
    }

    #[test]
    fn clean_ahead_or_journal_tracks_region_epochs_and_invalidates_on_write() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let first = 0x40_0000usize;
        let last = first + 4;
        journal_clear_range(first, last);

        let mut intervals = vec![(first + 2, first + 4), (first, first + 2), (first + 10, first + 12)];
        normalize_ahead(&mut intervals);
        assert_eq!(intervals, vec![(first, first + 4), (first + 10, first + 12)]);

        let prev = {
            let mut a = AHEAD.write().unwrap_or_else(|e| e.into_inner());
            let old = (
                std::mem::replace(&mut a.ranges, intervals),
                a.asked,
                a.kept,
                AHEAD_ACTIVE.load(Ordering::Acquire),
            );
            a.asked = 50;
            a.kept = false;
            AHEAD_ACTIVE.store(true, Ordering::Release);
            old
        };

        let _ = journal_record_and_read(&[(first + 1, 0x0001)], 40, first, last, true);
        let ep = clean_ahead_or_journal(first * PAGE, last * PAGE, 45, None)
            .expect("no write newer than 45 should hit fast path");
        assert_eq!(clean_ahead_or_journal(first * PAGE, last * PAGE, 45, Some(ep)), Some(ep));
        let _ = journal_record_and_read(&[(first + 2, 0x0001)], 46, first, last, true);
        assert!(clean_ahead_or_journal(first * PAGE, last * PAGE, 45, Some(ep)).is_none());

        {
            let mut a = AHEAD.write().unwrap_or_else(|e| e.into_inner());
            a.ranges = prev.0;
            a.asked = prev.1;
            a.kept = prev.2;
            AHEAD_ACTIVE.store(prev.3, Ordering::Release);
        }
        journal_clear_range(first, last);
    }

    #[test]
    fn clean_guarded_and_concurrent_veh_unaliased_writes_do_not_race() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LIGHT_REFRESH_HERE.set(Some(true));
        let view = MappedView::new(3);
        let start = view.base;
        let end = start + view.len;

        let (ask1, w1) = writes_guarded_marked(start, end, None).expect("MEM_MAPPED view");
        assert_eq!(w1.len(), 3);
        assert!(PUBLISHED.all(start / BLOCK, end / BLOCK));
        let ep = clean_guarded_or_journal(start, end, ask1, None)
            .expect("clean guarded range must satisfy clean_guarded_or_journal");
        assert_eq!(clean_guarded_or_journal(start, end, ask1, Some(ep)), Some(ep));

        for round in 0..8usize {
            let barrier = Arc::new(Barrier::new(8));
            let mut handles = Vec::with_capacity(8);
            for tid in 0..8usize {
                let b = Arc::clone(&barrier);
                let addr0 = start + (tid * 64);
                let addr2 = start + 2 * BLOCK + (tid * 64);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    // SAFETY: writes into mapped RW/guarded view handled by our installed VEH.
                    unsafe {
                        std::ptr::write_volatile(addr0 as *mut u64, (round as u64) << 16 | tid as u64);
                        std::ptr::write_volatile(addr2 as *mut u64, (round as u64) << 16 | tid as u64);
                    }
                    assert!(writable(addr0));
                    assert!(writable(addr2));
                }));
            }
            for h in handles {
                h.join().expect("VEH thread panicked or faulted unhandled");
            }

            assert!(clean_guarded_or_journal(start, end, ask1, Some(ep)).is_none());
            let (ask_round, w_round) = writes_guarded_marked(start, end, None).expect("view");
            let pages: Vec<usize> = w_round.into_iter().filter(|&(_, a)| a == ask_round).map(|(p, _)| p).collect();
            assert_eq!(pages, vec![start / PAGE, start / PAGE + 2]);
            assert!(PUBLISHED.all(start / BLOCK, end / BLOCK));
        }

        let fault_addr = start + BLOCK + 128;
        unsafe {
            std::ptr::write_volatile(fault_addr as *mut u8, 1);
        }
        let _ = writes_guarded_marked(start, end, None).expect("view");
        let barrier = Arc::new(Barrier::new(6));
        let mut handles = Vec::with_capacity(6);
        for _ in 0..6 {
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                assert!(try_open_guarded(fault_addr));
                assert!(writable(fault_addr));
            }));
        }
        for h in handles {
            h.join().expect("concurrent try_open_guarded failed");
        }

        LIGHT_REFRESH_HERE.set(None);
    }

    #[test]
    fn arm_stripes_off_lock_does_not_undo_already_protected_or_aliased_block() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LIGHT_REFRESH_HERE.set(Some(true));
        let view = MappedView::new(2);
        let b0 = view.base / BLOCK;
        let b1 = b0 + 1;
        let p0 = view.base / PAGE;

        let _ = writes_guarded_marked(view.base, view.base + view.len, None).expect("MEM_MAPPED view");
        assert!(!writable(view.base) && accessible(view.base, false));
        assert!(!writable(b1 * BLOCK) && accessible(b1 * BLOCK, false));

        let (epoch, snap_view) = {
            let g = guards_read();
            assert!(g.protected.contains(&b0) && g.clean.contains(&b0));
            (g.remap_epoch, VIEW_EPOCH.load(Ordering::Acquire))
        };

        let mut written = Vec::new();
        arm_stripes_off_lock(&[(b0, b0 + 1)], epoch, snap_view, &mut written);
        assert_eq!(written, vec![p0]);
        assert!(!writable(view.base) && accessible(view.base, false));
        assert!(PUBLISHED.all(b0, b0 + 1));

        {
            let mut g = guards_mut();
            g.protected.remove(&b1);
            g.clean.remove(&b1);
            g.dirty.remove(&b1);
            g.alias.entry(b1).or_default().insert(b0);
            g.alias_of.entry(b0).or_default().insert(b1);
        }
        written.clear();
        arm_stripes_off_lock(&[(b1, b1 + 1)], epoch, snap_view, &mut written);
        assert_eq!(written, vec![b1 * BLOCK / PAGE]);
        assert!(!writable(b1 * BLOCK) && accessible(b1 * BLOCK, false));
        {
            let mut g = guards_mut();
            g.alias.remove(&b1);
            if let Some(set) = g.alias_of.get_mut(&b0) {
                set.remove(&b1);
                if set.is_empty() {
                    g.alias_of.remove(&b0);
                }
            }
            g.protected.insert(b1);
            g.clean.insert(b1);
        }

        assert!(try_open_guarded(view.base));
        assert!(writable(view.base));
        written.clear();
        arm_stripes_off_lock(&[(b0, b0 + 1)], epoch.wrapping_sub(1), snap_view, &mut written);
        assert!(writable(view.base));

        for _ in 0..8 {
            assert!(try_open_guarded(view.base) || writable(view.base));
            {
                let mut g = guards_mut();
                g.protected.remove(&b0);
                g.clean.remove(&b0);
                g.dirty.insert(b0);
            }
            let (ep, sv) = (guards_read().remap_epoch, VIEW_EPOCH.load(Ordering::Acquire));
            let barrier = Arc::new(Barrier::new(4));
            let mut handles = Vec::with_capacity(4);
            for _ in 0..4 {
                let b = Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    let mut w = Vec::new();
                    arm_stripes_off_lock(&[(b0, b0 + 1)], ep, sv, &mut w);
                }));
            }
            for h in handles {
                h.join().expect("concurrent arm_stripes_off_lock thread panicked");
            }
            assert!(!writable(view.base) && accessible(view.base, false));
            let g = guards_read();
            assert!(g.protected.contains(&b0) && g.clean.contains(&b0));
        }

        LIGHT_REFRESH_HERE.set(None);
    }

    #[test]
    fn writes_guarded_marked_waits_for_pending_journal_notes() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LIGHT_REFRESH_HERE.set(Some(false));
        let view = MappedView::new(2);
        let b0 = view.base / BLOCK;
        let b1 = b0 + 1;
        let p0 = view.base / PAGE;
        let p1 = p0 + 1;
        let end = view.base + view.len;

        let _ = writes_guarded_marked(view.base, end, None).expect("MEM_MAPPED view");

        let note = PendingNote::acquire_for_pages(&[p0]).expect("pending note");
        let started = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let started_t = Arc::clone(&started);
        let done_t = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            LIGHT_REFRESH_HERE.set(Some(false));
            started_t.store(true, Ordering::Release);
            let res = writes_guarded_marked(view.base, view.base + BLOCK, None).expect("view");
            done_t.store(true, Ordering::Release);
            LIGHT_REFRESH_HERE.set(None);
            res
        });

        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!done.load(Ordering::Acquire));

        let write_ask1 = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = journal_record_and_read(&[(p0, u16::MAX)], write_ask1, 0, 0, false);
        drop(note);

        let (ask_after1, out1) = handle.join().expect("worker panicked");
        assert!(done.load(Ordering::Acquire));
        assert!(ask_after1 > write_ask1);
        assert!(out1.contains(&(p0, write_ask1)));

        assert!(try_open_guarded(b1 * BLOCK));
        let note2 = PendingNote::acquire_for_pages(&[p0]).expect("pending note 2");
        let started2 = Arc::new(AtomicBool::new(false));
        let done2 = Arc::new(AtomicBool::new(false));
        let started2_t = Arc::clone(&started2);
        let done2_t = Arc::clone(&done2);
        let handle2 = std::thread::spawn(move || {
            LIGHT_REFRESH_HERE.set(Some(false));
            started2_t.store(true, Ordering::Release);
            let res = writes_guarded_marked(view.base, end, None).expect("view");
            done2_t.store(true, Ordering::Release);
            LIGHT_REFRESH_HERE.set(None);
            res
        });

        while !started2.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!done2.load(Ordering::Acquire));

        let write_ask2 = ASKED.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = journal_record_and_read(&[(p0, u16::MAX)], write_ask2, 0, 0, false);
        drop(note2);

        let (ask_after2, out2) = handle2.join().expect("worker 2 panicked");
        assert!(done2.load(Ordering::Acquire));
        assert!(out2.contains(&(p0, write_ask2)));
        assert!(out2.contains(&(p1, ask_after2)));

        LIGHT_REFRESH_HERE.set(None);
    }

    #[test]
    fn wait_off_lock_open_range_drains_active_stripes() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let block = 100usize;
        let stripe = block_stripe(block);
        let other_block = block + STRIPE_BLOCKS;

        OFF_LOCK_OPEN[stripe].fetch_add(1, Ordering::SeqCst);
        wait_off_lock_open_range(other_block, other_block + 1);

        let started = Arc::new(AtomicBool::new(false));
        let drained = Arc::new(AtomicBool::new(false));
        let started_t = Arc::clone(&started);
        let drained_t = Arc::clone(&drained);
        let h1 = std::thread::spawn(move || {
            started_t.store(true, Ordering::Release);
            wait_off_lock_open_range(block, block + 1);
            drained_t.store(true, Ordering::Release);
        });
        while !started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!drained.load(Ordering::Acquire));
        OFF_LOCK_OPEN[stripe].fetch_sub(1, Ordering::Release);
        h1.join().expect("drain thread panicked");
        assert!(drained.load(Ordering::Acquire));

        let view = MappedView::new(1);
        let vb = view.base / BLOCK;
        let vs = block_stripe(vb);
        OFF_LOCK_OPEN[vs].fetch_add(1, Ordering::SeqCst);
        let p_started = Arc::new(AtomicBool::new(false));
        let p_done = Arc::new(AtomicBool::new(false));
        let p_started_t = Arc::clone(&p_started);
        let p_done_t = Arc::clone(&p_done);
        let h_prot = std::thread::spawn(move || {
            p_started_t.store(true, Ordering::Release);
            let mut g = guards_mut();
            protect(&mut g, vb, vb + 1);
            p_done_t.store(true, Ordering::Release);
        });
        while !p_started.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!p_done.load(Ordering::Acquire));
        let _ = set_block(vb, PAGE_READWRITE);
        OFF_LOCK_OPEN[vs].fetch_sub(1, Ordering::Release);
        h_prot.join().expect("protect thread panicked");
        assert!(p_done.load(Ordering::Acquire));
        assert!(!writable(view.base) && accessible(view.base, false));
    }

    #[test]
    fn wait_backoff_transitions_from_spin_to_yield_to_sleep() {
        assert_eq!(backoff_action(0), BackoffAction::Spin);
        assert_eq!(backoff_action(BACKOFF_SPIN_LIMIT - 1), BackoffAction::Spin);
        assert_eq!(backoff_action(BACKOFF_SPIN_LIMIT), BackoffAction::Yield);
        assert_eq!(
            backoff_action(BACKOFF_SPIN_LIMIT + BACKOFF_YIELD_LIMIT - 1),
            BackoffAction::Yield
        );
        assert_eq!(
            backoff_action(BACKOFF_SPIN_LIMIT + BACKOFF_YIELD_LIMIT),
            BackoffAction::Sleep(BACKOFF_SLEEP)
        );
        assert_eq!(backoff_action(u32::MAX), BackoffAction::Sleep(BACKOFF_SLEEP));

        let ready = Arc::new(AtomicBool::new(false));
        let ready_t = Arc::clone(&ready);
        let h = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            ready_t.store(true, Ordering::Release);
        });
        let mut polls = 0u32;
        wait_until(|| {
            polls += 1;
            ready.load(Ordering::Acquire)
        });
        h.join().expect("backoff helper thread panicked");
        assert!(polls >= 1);
    }

    #[test]
    fn out_of_order_journal_and_sub_writes_never_regress_or_drop_dirty_bits() {
        // Direct unit check on monotonic SUB_JOURNALS helpers.
        let mut sub = BTreeMap::new();
        record_sub_entry(&mut sub, 7, 20, 0, 0x0002);
        assert_eq!(sub.get(&7), Some(&(20, 0, 0x0002)));

        // Out-of-order older write (`now = 15 < before = 20`) keeps 20 and promotes to u16::MAX.
        record_sub_entry(&mut sub, 7, 15, 20, 0x0010);
        assert_eq!(sub.get(&7), Some(&(20, 0, u16::MAX)));

        // Out-of-order SUB_JOURNALS update where `entry.0 = 30 > now = 25` (with `before = 20 < 25`)
        // must keep 30 and promote mask to u16::MAX.
        record_sub_entry(&mut sub, 8, 30, 20, 0x0004);
        record_sub_entry(&mut sub, 8, 25, 20, 0x0008);
        assert_eq!(sub.get(&8), Some(&(30, 20, u16::MAX)));

        // Out-of-order `promote_sub_whole` (`entry.0 = 30 > now = 22`) keeps 30 and promotes to u16::MAX.
        record_sub_entry(&mut sub, 9, 30, 10, 0x0001);
        promote_sub_whole(&mut sub, 9, 22, 10);
        assert_eq!(sub.get(&9), Some(&(30, 10, u16::MAX)));

        // End-to-end through `journal_record_and_read`: older asking never regresses JOURNALS
        // or SUB_JOURNALS and still bumps REGION_EPOCHS.
        let page = 0x50_0000usize;
        journal_clear_range(page, page + 1);
        DIRTY4K_HERE.set(Some(true));
        let _ = journal_record_and_read(&[(page, 0x0002)], 50, page, page + 1, true);
        let ep_before = region_epoch(page * PAGE, (page + 1) * PAGE);
        let out = journal_record_and_read(&[(page, 0x0008)], 45, page, page + 1, true);
        assert_eq!(out, vec![(page, 50)]);
        assert_ne!(region_epoch(page * PAGE, (page + 1) * PAGE), ep_before);
        assert_eq!(subpages(page * PAGE, (page + 1) * PAGE), vec![(page, 50, 0, u16::MAX)]);
        DIRTY4K_HERE.set(None);
        journal_clear_range(page, page + 1);
    }

    #[test]
    fn published_fast_path_samples_asked_without_incrementing_or_overtaking_writes() {
        let _guard = WATCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        LIGHT_REFRESH_HERE.set(Some(true));
        let view = MappedView::new(1);
        let start = view.base;
        let end = start + view.len;

        // First call guards and publishes the view, establishing ASKED > 0.
        let (ask1, _) = writes_guarded_marked(start, end, None).expect("MEM_MAPPED view");
        assert!(ask1 > 0);
        assert!(PUBLISHED.all(start / BLOCK, end / BLOCK));

        // Clean PUBLISHED fast path reads ASKED without incrementing it (zero RMW contention),
        // and any subsequent real asking strictly exceeds it.
        let before = ASKED.load(Ordering::SeqCst);
        let (fast_guarded, _) = writes_guarded_marked(start, end, None).expect("fast guarded");
        assert_eq!(fast_guarded, before);
        assert_eq!(ASKED.load(Ordering::SeqCst), before);

        let (fast_writes, _, _) = writes_fresh(start, end).expect("fast writes");
        assert_eq!(fast_writes, before);
        assert_eq!(ASKED.load(Ordering::SeqCst), before);

        // If ASKED were 0 while PUBLISHED is set, fast path must NOT return 0 (falls through to slow path).
        let saved = ASKED.swap(0, Ordering::SeqCst);
        let (nonzero, _) = writes_guarded_marked(start, end, None).expect("slow fallback when ASKED == 0");
        assert!(nonzero > 0);
        ASKED.fetch_max(saved.max(nonzero), Ordering::SeqCst);

        // A later fault + slow-path ask strictly exceeds any previously sampled fast-path `now`.
        let sampled = ASKED.load(Ordering::SeqCst);
        assert!(try_open_guarded(start));
        let (after_fault, _) = writes_guarded_marked(start, end, None).expect("post-fault ask");
        assert!(after_fault > sampled);

        LIGHT_REFRESH_HERE.set(None);
    }
}
