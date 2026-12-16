//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). An arena made by a thread that another
//! thread's arena overtook meanwhile is a spare. Idle spares go back
//! after the load ([`Staging::trim`]).
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena (32 MiB, was 16: upstream #6738).
const ARENA: u64 = 32 << 20;
/// An upload of more than this gets a buffer of its own (16 MiB, was 4:
/// upstream #6738). A buffer of its own is a creation on the host, which
/// took 30-190 ms on AMD; uploads of 4-16 MiB are cut from the arenas,
/// which are kept and reused, instead.
const ARENA_PIECE_MOST: u64 = 16 << 20;
/// Maximum number of idle spare arenas retained per [`Staging`] after each sweep (#1403).
const MAX_IDLE_ARENAS: usize = 4;
/// Default idle retention window for spare upload arenas (5 s, keeping `GPU_UPLOAD`
/// VRAM arenas from staying pinned across idle stretches; `LARP_STAGING_IDLE_MS` overrides).
const IDLE_MS: u64 = 5_000;

fn parse_idle_ms(raw: Option<&str>) -> u64 {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| ms.clamp(1_000, 600_000))
        .unwrap_or(IDLE_MS)
}

fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| parse_idle_ms(std::env::var("LARP_STAGING_IDLE_MS").ok().as_deref()))
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena {
    buffer: ID3D12Resource,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    usage: Usage,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired_with(&mut self, finished: u64, now: u64, limit_ms: u64) -> bool {
        self.reusable(finished) && now.saturating_sub(*self.idle_since.get_or_insert(now)) >= limit_ms
    }

    #[cfg(test)]
    fn expired(&mut self, finished: u64, now: u64) -> bool {
        self.expired_with(finished, now, idle_ms())
    }
}

/// Picks indices of spare arenas to release: first every expired spare, then
/// the oldest-idle reusable spares beyond [`MAX_IDLE_ARENAS`]. Never touches
/// `current` or non-reusable in-flight arenas.
fn trim_spare_indices<'a>(
    usages: impl IntoIterator<Item = (usize, Option<&'a mut Usage>)>,
    current: Option<usize>,
    finished: u64,
    now: u64,
    limit_ms: u64,
) -> Vec<usize> {
    let mut release = Vec::new();
    let mut kept_idle: Vec<(u64, usize)> = Vec::new();
    for (i, slot) in usages {
        if Some(i) == current {
            continue;
        }
        let Some(usage) = slot else {
            continue;
        };
        if usage.expired_with(finished, now, limit_ms) {
            release.push(i);
        } else if usage.reusable(finished) {
            kept_idle.push((usage.idle_since.unwrap_or(now), i));
        }
    }
    if kept_idle.len() > MAX_IDLE_ARENAS {
        kept_idle.sort_unstable();
        let excess = kept_idle.len() - MAX_IDLE_ARENAS;
        release.extend(kept_idle.into_iter().take(excess).map(|(_, i)| i));
    }
    release
}

/// A user's arenas.
pub(crate) struct Staging {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl Send for Staging {}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, made }
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let want = |own| Want { len, own, name, made };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self
                .arenas
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].as_mut().unwrap().used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena { buffer: made.buffer, data: made.data, used: 0, usage: Usage::default() });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| self.arenas[i].as_ref().unwrap().used + piece <= ARENA)
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        // SAFETY: inside the arena's mapping (`ARENA` bytes).
        Piece { buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        if let Some(i) = arena {
            let usage = &mut self.arenas[i].as_mut().unwrap().usage;
            usage.waiting = usage.waiting.saturating_sub(1);
            usage.sent_in = usage.sent_in.max(number);
        }
    }

    /// Takes spare arenas no upload has used for a while, and caps remaining
    /// idle spare arenas to [`MAX_IDLE_ARENAS`]. Keep the current arena ready
    /// for the next cut. The caller drops the returned buffers outside its lock.
    pub(crate) fn trim(&mut self, finished: u64, now: u64) -> Vec<ID3D12Resource> {
        let to_release = trim_spare_indices(
            self.arenas.iter_mut().enumerate().map(|(i, slot)| (i, slot.as_mut().map(|a| &mut a.usage))),
            self.current,
            finished,
            now,
            idle_ms(),
        );
        let mut released = Vec::with_capacity(to_release.len());
        for i in to_release {
            if let Some(arena) = self.arenas[i].take() {
                released.push(arena.buffer);
            }
        }
        released
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
}

/// Enables native Windows `GPU_UPLOAD` staging arenas on adapters with `>= 14 GiB`
/// dedicated VRAM (`LARP_GPU_UPLOAD_STAGING`, default ON; set `0`/`off`/`false` to disable).
fn gpu_upload_staging_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_GPU_UPLOAD_STAGING").map_or(true, |v| {
            let v = v.trim();
            !(v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"))
        })
    })
}

/// Minimum dedicated VRAM (14 GiB) required to place staging arenas in native Windows
/// `GPU_UPLOAD` memory, keeping 8–12 GiB adapters free from VRAM pressure.
const NATIVE_GPU_UPLOAD_MIN_VRAM: u64 = 14 << 30;

/// Allocates CPU-written, GPU-read staging memory.
///
/// Under Wine/Proton (`on_wine == true`) or on native Windows when `GPU_UPLOAD`
/// is supported on adapters with `>= 14 GiB` dedicated VRAM (and not disabled via
/// `LARP_GPU_UPLOAD_STAGING=0`), prefers a card-mapped buffer
/// (`D3D12_HEAP_TYPE_GPU_UPLOAD` / ReBAR) while local card memory stays within
/// the placeable budget (`within_budget() == true`, i.e. `cardmem::may_place`),
/// falling back cleanly to a standard `UPLOAD` buffer when unavailable or when
/// `CreateCommittedResource` fails.
fn allocate_staging<T>(
    on_wine: bool,
    native_gpu_upload_ok: bool,
    within_budget: impl FnOnce() -> bool,
    try_card: impl FnOnce() -> Option<T>,
    try_upload: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if (on_wine || native_gpu_upload_ok) && within_budget() {
        try_card().or_else(try_upload)
    } else {
        try_upload()
    }
}

/// DRED debug name for a staging upload buffer (`own` dedicated buffers get a
/// distinct label; arena buffers use the staging pool's `name`).
#[inline]
const fn upload_buffer_name(own: bool, name: &'static str) -> &'static str {
    if own { "upload memory (own buffer)" } else { name }
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let bytes = if self.own { self.len } else { ARENA };
        let on_wine = crate::host::on_wine();
        let native_gpu_upload_ok = !on_wine
            && gpu_upload_staging_enabled()
            && host.card_mapped_supported()
            && host.adapter_memory() >= NATIVE_GPU_UPLOAD_MIN_VRAM;
        let (buffer, data) = allocate_staging(
            on_wine,
            native_gpu_upload_ok,
            || crate::cardmem::may_place(bytes),
            || host.card_mapped_buffer(crate::hostmem::Pool::Upload, bytes),
            || host.upload_buffer(crate::hostmem::Pool::Upload, bytes),
        )?;
        let label = upload_buffer_name(self.own, self.name);
        crate::host::name(&buffer, || label.into());
        (self.made)(!self.own, bytes);
        Some(Made { buffer, data, own: self.own, len: bytes })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let limit = idle_ms();
        let mut usage = Usage { waiting: 1, sent_in: 12, idle_since: None };
        assert!(!usage.expired(12, 0));
        assert!(!usage.expired(12, limit));
        usage.waiting = 0;
        usage.sent_in = 14;
        assert!(!usage.expired(13, 2 * limit));
        let idle_since = 3 * limit;
        assert!(!usage.expired(14, idle_since));
        assert!(!usage.expired(14, idle_since + limit - 1));
        assert!(usage.expired(14, idle_since + limit));
    }

    #[test]
    fn parse_idle_ms_defaults_to_5s_and_clamps() {
        assert_eq!(IDLE_MS, 5_000);
        assert_eq!(parse_idle_ms(None), 5_000);
        assert_eq!(parse_idle_ms(Some("")), 5_000);
        assert_eq!(parse_idle_ms(Some("bogus")), 5_000);
        assert_eq!(parse_idle_ms(Some("0")), 1_000);
        assert_eq!(parse_idle_ms(Some("500")), 1_000);
        assert_eq!(parse_idle_ms(Some("5000")), 5_000);
        assert_eq!(parse_idle_ms(Some(" 60000 ")), 60_000);
        assert_eq!(parse_idle_ms(Some("9999999")), 600_000);
    }

    #[test]
    fn upload_buffer_name_labels_own_buffers_and_arenas() {
        assert_eq!(upload_buffer_name(true, "staging arena"), "upload memory (own buffer)");
        assert_eq!(upload_buffer_name(false, "staging arena"), "staging arena");
    }

    #[test]
    fn trim_caps_idle_spare_arenas_at_max_idle_arenas_preserving_current_and_inflight() {
        // 0: current (never released even if reusable)
        // 1..=6: 6 reusable spares with staggered idle_since (not yet expired at now = 4_000)
        // 7: in-flight spare (sent_in > finished, never released)
        let mut slots = [
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(0) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(3_000) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(1_000) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(3_500) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(2_000) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(2_500) }),
            Some(Usage { waiting: 0, sent_in: 1, idle_since: Some(3_800) }),
            Some(Usage { waiting: 0, sent_in: 99, idle_since: None }),
        ];
        let mut released = trim_spare_indices(
            slots.iter_mut().enumerate().map(|(i, s)| (i, s.as_mut())),
            Some(0),
            10,
            4_000,
            IDLE_MS,
        );
        released.sort_unstable();
        // 6 reusable spares -> 2 oldest-idle (index 2 @ 1000, index 4 @ 2000) evicted, leaving MAX_IDLE_ARENAS (4).
        assert_eq!(released, vec![2, 4]);
    }

    #[test]
    fn allocate_staging_gates_card_mapped_on_wine_and_native_vram_and_falls_back_to_upload() {
        let mut fallback_called = false;
        let got = allocate_staging(
            true,
            false,
            || true,
            || Some("card_mapped"),
            || {
                fallback_called = true;
                Some("upload")
            },
        );
        assert_eq!(got, Some("card_mapped"));
        assert!(!fallback_called, "fallback must not run when card-mapped allocation succeeds");

        let got = allocate_staging(true, false, || true, || None, || Some("upload"));
        assert_eq!(got, Some("upload"));

        let got: Option<&str> = allocate_staging(true, false, || true, || None, || None);
        assert_eq!(got, None);

        // Over local VRAM budget under Wine: must skip card-mapped and stay on host UPLOAD.
        let mut card_called = false;
        let got = allocate_staging(
            true,
            false,
            || false,
            || {
                card_called = true;
                Some("card_mapped")
            },
            || Some("upload"),
        );
        assert_eq!(got, Some("upload"));
        assert!(!card_called, "over-budget Wine path must not try card-mapped allocation");

        // Native Windows with >= 14 GiB + GPU_UPLOAD enabled and within budget: uses card-mapped, falls back cleanly on None.
        assert_eq!(allocate_staging(false, true, || true, || Some("card_mapped"), || Some("upload")), Some("card_mapped"));
        assert_eq!(allocate_staging(false, true, || true, || None, || Some("upload")), Some("upload"));
        assert_eq!(allocate_staging(false, true, || false, || Some("card_mapped"), || Some("upload")), Some("upload"));

        // Native Windows below 14 GiB / no GPU_UPLOAD / kill-switch=0: must neither query budget nor try card-mapped.
        let mut budget_called = false;
        let mut card_called = false;
        let got = allocate_staging(
            false,
            false,
            || {
                budget_called = true;
                true
            },
            || {
                card_called = true;
                Some("card_mapped")
            },
            || Some("upload"),
        );
        assert_eq!(got, Some("upload"));
        assert!(!budget_called, "ineligible native Windows path must not query the budget gate");
        assert!(!card_called, "ineligible native Windows path must not try card-mapped allocation");
    }

    #[test]
    #[ignore = "requires D3D12 upload buffers"]
    fn trimming_a_spare_preserves_the_indices_of_queued_uploads() {
        let mut staging = Staging::new("test upload", |_, _| {});
        let make = || Want { len: ARENA_PIECE_MOST, own: false, name: "test upload", made: |_, _| {} }.make().unwrap();
        let first = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        for _ in 1..ARENA / ARENA_PIECE_MOST {
            let piece = staging.cut(ARENA_PIECE_MOST).ok().unwrap();
            staging.taken(piece.arena, 7);
        }
        let active = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(first.arena, Some(0));
        assert_eq!(active.arena, Some(1));

        assert!(staging.trim(7, IDLE_MS).is_empty());
        staging.taken(first.arena, 8);
        assert!(staging.trim(7, IDLE_MS * 2).is_empty());
        assert!(staging.trim(8, IDLE_MS * 3).is_empty());
        let released = staging.trim(8, IDLE_MS * 4);
        assert_eq!(released.as_slice(), &[first.buffer]);
        assert!(staging.arenas[0].is_none());
        staging.taken(active.arena, 9);
        let _ = staging.cut_with(ARENA_PIECE_MOST, make()).ok().unwrap();
        assert_eq!(staging.arenas.len(), 2);
        assert_eq!(staging.arenas[1].as_ref().unwrap().usage.sent_in, 9);
    }
}
