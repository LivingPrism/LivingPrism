//! Bounded free-block walk guard for the title's 16-bit pool range allocator
//! (`pool_walk`, Kelvaroq S2, GPL-3.0-or-later).
//!
//! Prevents in-world watchdog freezes when a corrupted free list (a cycle, an
//! out-of-bounds node link, a detached node still reachable from a neighbour,
//! or a `head`/`sentinel` index past `0x7FFF` where the title's sign-extended
//! `i16` vs `u16` sentinel comparison never terminates) spins a task worker
//! indefinitely.
//!
//! Build-verified against retail 1.0.2.1 (`RETAIL_BUILD`) and prologue-verified
//! via `larp_loader::detour` before patching a single byte. Default ON; set
//! `LARP_POOL_WALK_GUARD=0` or `LARP_POOL_WALK_GUARD=off` to disable.

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

const NODE_BYTES: usize = 20;
const SIZE_AT: usize = 0xC;

#[derive(Debug, Clone, Copy)]
struct GuestFn {
    rva: usize,
    entry: &'static [u8],
    rip_relative: &'static [usize],
}

#[derive(Debug, Clone, Copy)]
struct FreeListSites {
    from_head: GuestFn,
    from_tail: GuestFn,
    nodes: usize,
    count: usize,
    head: usize,
    sentinel: usize,
    blocks: usize,
}

const SITES_1_0_2_1: FreeListSites = FreeListSites {
    // push rsi; sub rsp, 20h
    from_head: GuestFn {
        rva: 0x262_6830,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    // push rsi; sub rsp, 20h
    from_tail: GuestFn {
        rva: 0x262_6930,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    nodes: 0x908_F020,
    count: 0x908_F01C,
    head: 0x908_F030,
    sentinel: 0x908_F032,
    blocks: 0x908_F040,
};

fn sites(blake3_hex: &str) -> Option<FreeListSites> {
    RETAIL_BUILD
        .eq_ignore_ascii_case(blake3_hex)
        .then_some(SITES_1_0_2_1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Node {
    links: [u16; 4],
    size: u32,
}

impl Node {
    const FREE_NEXT: usize = 2;
    const FREE_PREVIOUS: usize = 3;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    FromHead,
    FromTail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Walk {
    Ends(Option<u16>),
    Outside { from: u16, link: u16 },
    Endless { steps: u32, last: u16 },
    Broken { node: u16, link: u16 },
}

/// Simulates the title's free-block walk bounded strictly by `count` steps,
/// matching the title's sign-extended `i16` sentinel check so `> 0x7FFF`
/// end-nodes and list cycles are caught before the title spins forever.
fn walk(
    head: u16,
    sentinel: u16,
    count: u32,
    size: u32,
    direction: Direction,
    node: impl Fn(u16) -> Node,
) -> Walk {
    let (start, end, along) = match direction {
        Direction::FromHead => (head, sentinel, Node::FREE_NEXT),
        Direction::FromTail => (sentinel, head, Node::FREE_PREVIOUS),
    };
    let inside = |i: u16| u32::from(i) < count;
    if !inside(start) {
        return Walk::Outside {
            from: start,
            link: start,
        };
    }
    let mut at = node(start).links[along];
    if at == end {
        return Walk::Ends(None);
    }
    let mut from = start;
    for _ in 0..count {
        if !inside(at) {
            return Walk::Outside { from, link: at };
        }
        let n = node(at);
        if n.size >= size {
            return match n.links.iter().find(|&&l| l > 0x7FFF || !inside(l)) {
                Some(&link) => Walk::Broken { node: at, link },
                None => Walk::Ends(Some(at)),
            };
        }
        let next = n.links[along];
        if i32::from(next as i16) == i32::from(end) {
            return Walk::Ends(None);
        }
        (from, at) = (at, next);
    }
    Walk::Endless {
        steps: count,
        last: at,
    }
}

static FROM_HEAD: AtomicUsize = AtomicUsize::new(0);
static FROM_TAIL: AtomicUsize = AtomicUsize::new(0);
static SITES: OnceLock<(FreeListSites, usize)> = OnceLock::new();
static REFUSED: AtomicU64 = AtomicU64::new(0);

const REFUSED_SAID: u64 = 16;
const REFUSED_PER_LINE: u64 = 1024;

type Fit = extern "system" fn(usize, usize) -> usize;

unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: caller guarantees `address` points to readable title memory.
    unsafe { (address as *const T).read_unaligned() }
}

unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: caller guarantees `address` points to a readable title global.
    unsafe { (address as *const T).read_volatile() }
}

struct Stop {
    walk: Walk,
    head: u16,
    sentinel: u16,
    count: u32,
    blocks: u32,
}

unsafe fn refused(
    s: &FreeListSites,
    image: usize,
    direction: Direction,
    size: u32,
) -> Option<Stop> {
    // SAFETY: `s` is verified for this exact build mapped at `image`.
    unsafe {
        let nodes: usize = global(image + s.nodes);
        if nodes < 0x1_0000 {
            return None;
        }
        let count: u32 = global(image + s.count);
        let head: u16 = global(image + s.head);
        let sentinel: u16 = global(image + s.sentinel);
        let node = |i: u16| {
            let at = nodes + usize::from(i) * NODE_BYTES;
            Node {
                links: load(at),
                size: load(at + SIZE_AT),
            }
        };
        let result = walk(head, sentinel, count, size, direction, node);
        if let Walk::Ends(_) = result {
            return None;
        }
        Some(Stop {
            walk: result,
            head,
            sentinel,
            count,
            blocks: global(image + s.blocks),
        })
    }
}

fn said(stop: &Stop, direction: Direction, size: u32) {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n > REFUSED_SAID && !n.is_multiple_of(REFUSED_PER_LINE) {
        return;
    }
    let side = match direction {
        Direction::FromHead => "from the head",
        Direction::FromTail => "from the sentinel",
    };
    let end_past = stop.sentinel > 0x7FFF || stop.head > 0x7FFF;
    let why = match stop.walk {
        Walk::Outside { from, link } => {
            format!("would never end: node {from:#x} links to node {link:#x}, outside the array")
        }
        Walk::Endless { steps, last } if end_past => format!(
            "would never end: no block large enough and no end after {steps} nodes, the last {last:#x}; \
             an end node past 0x7fff, which the title's comparison never sees"
        ),
        Walk::Endless { steps, last } => format!(
            "would never end: no block large enough and no end after {steps} nodes, the last {last:#x}; \
             a cycle in the list"
        ),
        Walk::Broken { node, link } => format!(
            "found node {node:#x}, whose link {link:#x} it would write through outside the array: a \
             block already taken out of the list, still reached from a neighbour"
        ),
        Walk::Ends(_) => return,
    };
    tracing::warn!(
        "pool walk: the title's walk {side} of a pool's free blocks for a block of {size} {why} (head \
         {:#x}, sentinel {:#x}, {} nodes, {} blocks): the allocation is refused, as for a full pool \
         (refusal {n}; LARP_POOL_WALK_GUARD=0 leaves it as it was)",
        stop.head,
        stop.sentinel,
        stop.count,
        stop.blocks,
    );
}

fn fit(direction: Direction, original: &AtomicUsize, node: usize, size: usize) -> usize {
    // SAFETY: installed detour saved the original function with `Fit` ABI.
    let original: Fit = unsafe { std::mem::transmute::<usize, Fit>(original.load(Ordering::Acquire)) };
    let asked = size as u32;
    // SAFETY: `SITES` is populated only for the verified build mapped at `image`.
    if let Some((s, image)) = SITES.get()
        && let Some(stop) = unsafe { refused(s, *image, direction, asked) }
    {
        said(&stop, direction, asked);
        return 0;
    }
    original(node, size)
}

extern "system" fn fit_from_head(node: usize, size: usize) -> usize {
    fit(Direction::FromHead, &FROM_HEAD, node, size)
}

extern "system" fn fit_from_tail(node: usize, size: usize) -> usize {
    fit(Direction::FromTail, &FROM_TAIL, node, size)
}

fn wanted(value: Option<&OsStr>) -> bool {
    !value.and_then(OsStr::to_str).is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Installs the bounded free-block walk guards on verified retail 1.0.2.1 builds.
/// Leaves any other binary or mismatched prologue completely untouched.
pub fn install(blake3_hex: &str, base: usize) {
    const WITHOUT: &str =
        "a broken list of free blocks spins a task worker until the title's watchdog stops the game";
    if !wanted(std::env::var_os("LARP_POOL_WALK_GUARD").as_deref()) {
        tracing::info!(
            "hook: the pool's free block walks left as they were (LARP_POOL_WALK_GUARD=0): {WITHOUT}"
        );
        return;
    }
    let Some(s) = sites(blake3_hex) else {
        tracing::debug!("hook: none for this build (pool free-block walk guard): {WITHOUT}");
        return;
    };
    let entries = [
        (s.from_head, fit_from_head as *const () as usize, &FROM_HEAD),
        (s.from_tail, fit_from_tail as *const () as usize, &FROM_TAIL),
    ];
    // Pre-verify BOTH prologues before detouring either so a partial match
    // leaves the image untouched.
    // SAFETY: `base` is the mapped image for `RETAIL_BUILD` and no title thread runs yet.
    if let Some((f, ..)) = entries.iter().find(|(f, ..)| {
        let actual = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        actual != f.entry
    }) {
        tracing::warn!(
            "hook: pool free-block walk at title+{:#x} does not match expected prologue; skipping both guards",
            f.rva
        );
        return;
    }
    let _ = SITES.set((s, base));
    for (f, hook, original) in entries {
        // SAFETY: exact build hash and prologue verified above; no title threads running yet.
        match unsafe {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original)
        } {
            Ok(()) => tracing::info!(
                "hook: pool free-block walk guard at title+{:#x} (bounded by node count, LARP_POOL_WALK_GUARD=0 off)",
                f.rva
            ),
            Err(e) => tracing::warn!(
                "hook: pool free-block walk guard at title+{:#x} not placed: {e}; {WITHOUT}",
                f.rva
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(next: u16, prev: u16, size: u32) -> Node {
        Node {
            links: [0, 0, next, prev],
            size,
        }
    }

    #[test]
    fn bounded_walk_finds_fit_or_reaches_sentinel_cleanly() {
        // Layout: head=4 -> 1(size=16) -> 2(size=64) -> sentinel=5
        let nodes = [
            node(0, 0, 0),
            node(2, 4, 16),
            node(5, 1, 64),
            node(0, 0, 0),
            node(1, 5, 0), // head (4)
            node(4, 2, 0), // sentinel (5)
        ];
        let get = |i: u16| nodes[usize::from(i)];
        assert_eq!(walk(4, 5, 6, 32, Direction::FromHead, get), Walk::Ends(Some(2)));
        assert_eq!(walk(4, 5, 6, 128, Direction::FromHead, get), Walk::Ends(None));
        assert_eq!(walk(4, 5, 6, 16, Direction::FromTail, get), Walk::Ends(Some(2)));
        assert_eq!(walk(4, 5, 6, 128, Direction::FromTail, get), Walk::Ends(None));
        // Empty list: head links straight to sentinel.
        let empty = [node(1, 1, 0), node(0, 0, 0)];
        assert_eq!(
            walk(0, 1, 2, 8, Direction::FromHead, |i| empty[usize::from(i)]),
            Walk::Ends(None)
        );
    }

    #[test]
    fn bounded_walk_stops_cycles_out_of_bounds_broken_and_signed_sentinel_overflow() {
        // 1. Cycle between nodes 1 and 2 (neither large enough for 100).
        let cyclic = [
            node(0, 0, 0),
            node(2, 4, 16),
            node(1, 1, 32), // cycle back to 1
            node(0, 0, 0),
            node(1, 5, 0), // head=4
            node(4, 2, 0), // sentinel=5
        ];
        assert_eq!(
            walk(4, 5, 6, 100, Direction::FromHead, |i| cyclic[usize::from(i)]),
            Walk::Endless { steps: 6, last: 1 }
        );

        // 2. Out-of-bounds link.
        let oob = [
            node(0, 0, 0),
            node(99, 2, 8),
            node(1, 3, 0), // head=2
            node(2, 1, 0), // sentinel=3
        ];
        assert_eq!(
            walk(2, 3, 4, 32, Direction::FromHead, |i| oob[usize::from(i)]),
            Walk::Outside { from: 1, link: 99 }
        );

        // 3. Out-of-bounds head itself.
        assert_eq!(
            walk(10, 11, 4, 8, Direction::FromHead, |_| node(0, 0, 0)),
            Walk::Outside { from: 10, link: 10 }
        );

        // 4. Matched node with dangling 0xFFFF link -> Broken.
        let broken = [
            node(0, 0, 0),
            Node { links: [0xFFFF, 0, 3, 2], size: 64 },
            node(1, 3, 0), // head=2
            node(2, 1, 0), // sentinel=3
        ];
        assert_eq!(
            walk(2, 3, 4, 32, Direction::FromHead, |i| broken[usize::from(i)]),
            Walk::Broken {
                node: 1,
                link: 0xFFFF,
            }
        );

        // 5. Sentinel past 0x7FFF: `next as i16` sign-extends negative while `end`
        //    is positive u16, so the title's comparison fails and loops past `count`.
        let head = 0x8000u16;
        let sentinel = 0x8001u16;
        let count = 0x8002u32;
        let walk_res = walk(head, sentinel, count, 64, Direction::FromHead, |i| match i {
            0x8000 => node(1, sentinel, 0),
            1 => node(sentinel, head, 16),
            0x8001 => node(1, 1, 0), // loops back if sentinel comparison misses
            _ => node(sentinel, head, 0),
        });
        assert!(matches!(walk_res, Walk::Endless { steps: 0x8002, .. }));
    }

    #[test]
    fn retail_sites_match_range_allocator_globals_and_kill_switch() {
        assert!(sites("0000000000000000").is_none());
        let s = sites(RETAIL_BUILD).expect("retail 1.0.2.1 sites");
        let ra = larp_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.range_allocator)
            .expect("retail range_allocator");
        assert_eq!(s.count, ra.capacity);
        assert_eq!(s.head, ra.head_a);
        assert_eq!(s.sentinel, ra.head_b);
        assert_eq!(s.nodes, ra.capacity + 4);
        assert!((5..=19).contains(&s.from_head.entry.len()));
        assert!((5..=19).contains(&s.from_tail.entry.len()));
        assert!(s.from_head.rip_relative.is_empty());
        assert!(s.from_tail.rip_relative.is_empty());

        assert!(wanted(None));
        assert!(wanted(Some(OsStr::new("1"))));
        for off in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert!(!wanted(Some(OsStr::new(off))), "{off:?}");
        }
    }
}
