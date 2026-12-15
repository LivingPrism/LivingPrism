use std::cell::RefCell;
use std::fs;

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

use super::*;

const PSO: &str = "0123456789abcdef0123456789abcdef";
const A: WindowsIdentity = WindowsIdentity {
    adapter: [0xA1; 32],
    driver: 10,
    d3d12core: 0x1122_3344_5566_7788,
    pix: false,
};
const BLOB_A: &[u8] = b"driver blob made by A";
const BLOB_B: &[u8] = b"driver blob made by B";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // The clock alone is not enough: tests that start on other threads
        // in the same tick got one folder, and the first to end deleted it
        // under the others (a blob read back as compiled). The count makes
        // each name this process's own.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("larp-pso-test-{}-{nonce}-{seq}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tests run on many threads, and each `Scratch` has to be its own: two
/// tests that start in the same clock tick must not share (and then delete)
/// one folder.
#[test]
fn scratch_folders_made_at_once_on_many_threads_are_all_different() {
    const THREADS: usize = 16;
    for _ in 0..50 {
        let start = std::sync::Barrier::new(THREADS);
        let paths: Vec<PathBuf> = std::thread::scope(|s| {
            let made: Vec<_> = (0..THREADS)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let scratch = Scratch::new();
                        let path = scratch.0.clone();
                        std::mem::forget(scratch);
                        path
                    })
                })
                .collect();
            made.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        for path in &unique {
            let _ = fs::remove_dir_all(path);
        }
        assert_eq!(unique.len(), paths.len(), "two scratch folders got one name");
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Call<T> {
    Accepted(T),
    Rejected(T),
    Compiled,
}

#[derive(Default)]
struct Driver(RefCell<Vec<Call<Vec<u8>>>>);

impl Driver {
    fn request(&self, store: &Store, own: &[u8], warmup: bool) -> bool {
        let (result, skipped) = unless_on_disk(warmup, || {
            pipeline_in(
                Some(store),
                PSO,
                "graphics",
                |cached| {
                    let mut calls = self.0.borrow_mut();
                    match cached {
                        Some(cached) if cached == own => {
                            calls.push(Call::Accepted(cached.to_vec()))
                        }
                        Some(cached) => {
                            calls.push(Call::Rejected(cached.to_vec()));
                            return Err(E_INVALIDARG.into());
                        }
                        None => calls.push(Call::Compiled),
                    }
                    Ok(Arc::<[u8]>::from(own))
                },
                |pso| Ok(pso.clone()),
            )
        });
        if skipped {
            assert_eq!(result.unwrap_err().code(), E_ABORT);
        } else {
            assert_eq!(&*result.unwrap(), own);
        }
        skipped
    }

    fn assert_calls(&self, expected: &[Call<&[u8]>]) {
        let calls = self.0.take();
        let actual: Vec<_> = calls
            .iter()
            .map(|call| match call {
                Call::Accepted(blob) => Call::Accepted(blob.as_slice()),
                Call::Rejected(blob) => Call::Rejected(blob.as_slice()),
                Call::Compiled => Call::Compiled,
            })
            .collect();
        assert_eq!(actual, expected);
    }
}

/// The in-process retention cap tests give their stores: the default's,
/// whatever `LARP_PIPELINE_BLOBS_MEMORY_MB` says in the environment.
const CAP: u64 = RETAINED_MB_DEFAULT << 20;

fn disk(root: &Path, identity: WindowsIdentity) -> Store {
    Store::new(root, Scope::NativeWindows(Some(identity)), CAP)
}

fn shard_file(store: &Store, name: &str) -> PathBuf {
    let dir = store.entries.as_deref().unwrap();
    pak_shard_path(dir, pak_shard_index(&pak_key(name)))
}

/// How long the writer may take to finish a store's entries before the
/// test calls it hung. Only a guard against a hang: the writer is one
/// thread below normal priority behind every test's entries, which a
/// loaded runner has taken more than 5 s to reach, so no test asserts how
/// soon an entry is written.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// Waits until the writer has finished with every entry `store` gave it
/// (it takes each off `store.pending` once written, or once its write
/// failed), then asserts that the entry on disk is `blob`.
fn await_persistence(store: &Store, blob: &[u8]) {
    let shard = shard_file(store, PSO);
    let began = Instant::now();
    while !store.pending.lock().unwrap().is_empty() {
        assert!(
            began.elapsed() < HANG_GUARD,
            "the writer still had {shard:?} after {HANG_GUARD:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shard.is_file(), "shard file did not reach disk: {shard:?}");
    match read(store, PSO) {
        Found::Blob(actual) => assert_eq!(&*actual, blob, "persisted blob mismatch in {shard:?}"),
        Found::Absent => panic!("entry absent after writer drained: {shard:?}"),
        Found::Damaged => panic!("entry damaged after writer drained: {shard:?}"),
    }
}

#[test]
fn resident_warmup_materializes_a_graphics_blob_that_default_warmup_skips() {
    use super::super::make::Pending;

    let scratch = Scratch::new();
    let driver = Driver::default();
    let first_run = disk(&scratch.0, A);
    assert!(!driver.request(&first_run, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&first_run, BLOB_A);
    drop(first_run);

    let store = disk(&scratch.0, A);
    let default = Pending::new(Vec::new(), None);
    assert!(driver.request(&store, BLOB_A, default.needs_blob_only(false)));
    driver.assert_calls(&[]);
    assert!(default.release_if_unasked(false));

    let resident = Pending::new(Vec::new(), None);
    assert!(!driver.request(&store, BLOB_A, resident.needs_blob_only(true)));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert!(!resident.release_if_unasked(true));
}

fn a_b_a(identity_b: WindowsIdentity) {
    let scratch = Scratch::new();
    let driver = Driver::default();

    let a = disk(&scratch.0, A);
    assert!(
        !driver.request(&a, BLOB_A, true),
        "A's initial warmup must miss"
    );
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let b = disk(&scratch.0, identity_b);
    assert!(
        !b.on_disk(PSO),
        "A's on-disk blob must not be a warmup hit for B"
    );
    assert!(!driver.request(&b, BLOB_B, true));
    driver.assert_calls(&[Call::Compiled]);
    await_persistence(&b, BLOB_B);
    drop(b);

    // Reopen with empty in-memory queues. Both entries must survive on disk.
    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    for (store, blob) in [(&a, BLOB_A), (&b, BLOB_B)] {
        assert!(
            driver.request(store, blob, true),
            "warmup must find this configuration's file"
        );
        driver.assert_calls(&[]);
        assert!(!driver.request(store, blob, false));
        driver.assert_calls(&[Call::Accepted(blob)]);
    }
}

#[test]
fn adapter_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        adapter: [0xB2; 32],
        ..A
    });
}

#[test]
fn driver_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { driver: 20, ..A });
}

#[test]
fn pix_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity { pix: true, ..A });
}

#[test]
fn d3d12core_change_preserves_both_blob_sets() {
    a_b_a(WindowsIdentity {
        d3d12core: 0x8877_6655_4433_2211,
        ..A
    });
}

#[test]
fn legacy_windows_blobs_are_ignored_and_incomplete_identity_reuses_only_memory() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let legacy_blobs = [
        ("blobs", b"legacy default blob".as_slice()),
        ("blobs-pix", b"legacy PIX blob".as_slice()),
    ];
    for (folder, blob) in legacy_blobs {
        write(&scratch.0.join(folder), PSO, blob, false);
    }

    let memory = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(memory.entries.is_none());
    assert!(!driver.request(&memory, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(driver.request(&memory, BLOB_A, true));
    assert!(!driver.request(&memory, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    drop(memory);

    let next_process = Store::new(&scratch.0, Scope::NativeWindows(None), CAP);
    assert!(!next_process.on_disk(PSO));
    assert_eq!(
        fs::read_dir(&scratch.0).unwrap().count(),
        legacy_blobs.len()
    );
    assert!(!driver.request(&next_process, BLOB_B, false));
    driver.assert_calls(&[Call::Compiled]);

    for pix in [false, true] {
        let store = disk(&scratch.0, WindowsIdentity { pix, ..A });
        assert!(!driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, BLOB_A);
    }
    for (folder, blob) in legacy_blobs {
        assert_eq!(
            fs::read(path_of(&scratch.0.join(folder), PSO)).unwrap(),
            [header(blob).as_slice(), blob].concat()
        );
    }
}

#[test]
fn corrupt_or_refused_blob_is_repaired_once_and_other_scope_stays_warm() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let identity_b = WindowsIdentity { driver: 20, ..A };
    for (identity, blob) in [(A, BLOB_A), (identity_b, BLOB_B)] {
        let store = disk(&scratch.0, identity);
        driver.request(&store, blob, false);
        driver.assert_calls(&[Call::Compiled]);
        await_persistence(&store, blob);
    }

    let a = disk(&scratch.0, A);
    assert!(
        a.on_disk(PSO),
        "prewarm index sees the persisted entry before runtime corruption"
    );
    let path = shard_file(&a, PSO);
    let mut broken = fs::read(&path).unwrap();
    broken[PAK_RECORD_HEADER] ^= 1;
    fs::write(&path, broken).unwrap();
    assert!(
        a.on_disk(PSO),
        "cached index still sees entry until seek_read verifies checksum"
    );
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Compiled]); // The failed checksum stopped the driver call.
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);

    let incompatible = b"intact blob the test driver will reject";
    write_backend(a.entries.as_deref().unwrap(), &a.backend, PSO, incompatible, true);
    driver.request(&a, BLOB_A, false);
    driver.assert_calls(&[Call::Rejected(incompatible), Call::Compiled]);
    await_persistence(&a, BLOB_A);
    drop(a);

    let a = disk(&scratch.0, A);
    let b = disk(&scratch.0, identity_b);
    driver.request(&a, BLOB_A, false);
    driver.request(&b, BLOB_B, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A), Call::Accepted(BLOB_B)]);
}

#[test]
fn wine_preserves_existing_blob_paths_and_reads() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let build = "0123456789abcdef";
    for (pix, vkd3d, folder) in [
        (false, None, "blobs"),
        (false, Some(build), "blobs-0123456789abcdef"),
        (true, Some(build), "blobs-pix"),
    ] {
        let legacy = scratch.0.join(folder);
        write(&legacy, PSO, BLOB_A, false);
        let store = Store::new(&scratch.0, Scope::Wine { pix, vkd3d }, CAP);
        assert_eq!(store.entries.as_deref(), Some(legacy.as_path()));
        assert!(driver.request(&store, BLOB_A, true));
        driver.assert_calls(&[]);
        driver.request(&store, BLOB_A, false);
        driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    }
}

fn retained_names(retained: &Retained) -> Vec<&str> {
    retained.order.iter().map(|(name, _)| name.as_str()).collect()
}

/// The ledger matches the map: the same names, and bytes the sum of both.
fn assert_ledger(map: &HashMap<String, Arc<[u8]>>, retained: &Retained) {
    let mut names = retained_names(retained);
    names.sort_unstable();
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(names, keys);
    let ledger: u64 = retained.order.iter().map(|(_, len)| *len as u64).sum();
    let held: u64 = map.values().map(|blob| blob.len() as u64).sum();
    assert_eq!(retained.bytes, ledger);
    assert_eq!(retained.bytes, held);
}

fn blob(len: usize) -> Arc<[u8]> {
    vec![0xAB; len].into()
}

#[test]
fn retained_blobs_evict_oldest_first_within_the_cap() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "b"]);
    assert_eq!(retained.bytes, 8);
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["b", "c"]);
    assert!(!map.contains_key("a"));
    assert_ledger(&map, &retained);
    // Exactly at the cap stays.
    retain(&mut map, &mut retained, "d", blob(2), 10);
    assert_eq!(retained_names(&retained), ["b", "c", "d"]);
    assert_eq!(retained.bytes, 10);
    // One that needs two evicted.
    retain(&mut map, &mut retained, "e", blob(7), 10);
    assert_eq!(retained_names(&retained), ["d", "e"]);
    assert_eq!(retained.bytes, 9);
    assert_ledger(&map, &retained);
}

#[test]
fn a_retained_blob_replaced_is_counted_once_and_as_the_newest() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "b", blob(4), 10);
    let replacement = blob(3);
    retain(&mut map, &mut retained, "a", replacement.clone(), 10);
    assert_eq!(retained_names(&retained), ["b", "a"]);
    assert_eq!(retained.bytes, 7);
    assert!(Arc::ptr_eq(&map["a"], &replacement));
    assert_ledger(&map, &retained);
    // The oldest is now "b", not the replaced "a".
    retain(&mut map, &mut retained, "c", blob(4), 10);
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_ledger(&map, &retained);
    // The same name again and again never drifts.
    for len in [1, 5, 2, 6] {
        retain(&mut map, &mut retained, "c", blob(len), 10);
        assert_ledger(&map, &retained);
    }
    assert_eq!(retained_names(&retained), ["a", "c"]);
    assert_eq!(retained.bytes, 9);
}

#[test]
fn a_blob_over_the_cap_is_not_retained_and_drops_the_one_it_replaces() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 10);
    retain(&mut map, &mut retained, "big", blob(11), 10);
    assert_eq!(retained_names(&retained), ["a"]);
    assert!(!map.contains_key("big"));
    // A refused blob's replacement too large: the refused one goes as well.
    retain(&mut map, &mut retained, "a", blob(11), 10);
    assert!(map.is_empty());
    assert_eq!(retained.bytes, 0);
    assert_ledger(&map, &retained);
}

#[test]
fn a_cap_of_zero_retains_nothing() {
    let (mut map, mut retained) = (HashMap::new(), Retained::default());
    retain(&mut map, &mut retained, "a", blob(4), 0);
    retain(&mut map, &mut retained, "empty", blob(0), 0);
    assert!(map.is_empty());
    assert!(retained.order.is_empty());
    assert_eq!(retained.bytes, 0);
}

/// The cap a store is given is the one it keeps to, whatever the
/// environment says (`retained_cap_now` is read only for the run's store):
/// with 0, a store without a folder reuses nothing, and with room, the same
/// store reuses its blob.
#[test]
fn a_process_store_keeps_to_the_cap_it_is_given() {
    let scratch = Scratch::new();
    let driver = Driver::default();
    let none = Store::new(&scratch.0, Scope::NativeWindows(None), 0);
    assert!(none.entries.is_none());
    for _ in 0..2 {
        assert!(!driver.request(&none, BLOB_A, true), "nothing retained to pass over for");
        driver.assert_calls(&[Call::Compiled]);
        assert!(!none.on_disk(PSO));
    }
    assert!(none.pending.lock().unwrap().is_empty());

    let room = Store::new(&scratch.0, Scope::NativeWindows(None), BLOB_A.len() as u64);
    assert!(!driver.request(&room, BLOB_A, true));
    driver.assert_calls(&[Call::Compiled]);
    assert!(room.on_disk(PSO));
    assert!(driver.request(&room, BLOB_A, true), "retained: passed over");
    assert!(!driver.request(&room, BLOB_A, false));
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
}

#[test]
fn retained_cap_reads_megabytes_with_a_default() {
    assert_eq!(retained_cap(None), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some("not a number")), RETAINED_MB_DEFAULT << 20);
    assert_eq!(retained_cap(Some(" 16 ")), 16 << 20);
    assert_eq!(retained_cap(Some("0")), 0);
    assert_eq!(retained_cap(Some(&u64::MAX.to_string())), u64::MAX);
}

#[test]
fn pipeline_blobs_switch_turns_off_only_on_zero_or_off() {
    assert!(blobs_switch(None));
    assert!(blobs_switch(Some("1")));
    assert!(blobs_switch(Some("")));
    assert!(!blobs_switch(Some("0")));
    assert!(!blobs_switch(Some(" 0 ")));
    assert!(!blobs_switch(Some("OFF")));
}

#[test]
fn prepare_host_skips_vkd3d_app_cache_when_blobs_are_off() {
    assert_eq!(vkd3d_app_cache_config(true, true, false, ""), None);
    assert_eq!(vkd3d_app_cache_config(true, true, false, "no_descriptor_heap"), None);
    assert_eq!(vkd3d_app_cache_config(false, true, true, ""), None);
    assert_eq!(vkd3d_app_cache_config(true, false, true, ""), None);
    assert_eq!(vkd3d_app_cache_config(true, true, true, ""), Some(APP_CACHE.to_owned()));
    assert_eq!(
        vkd3d_app_cache_config(true, true, true, "no_descriptor_heap"),
        Some(format!("no_descriptor_heap,{APP_CACHE}"))
    );
    assert_eq!(vkd3d_app_cache_config(true, true, true, "no_descriptor_heap,pipeline_library_app_cache"), None);
}

/// The only user of [`in_play`] among the tests, so no other test writes
/// these counters.
#[test]
fn in_play_splits_creations_from_their_blob_and_compiled() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let driver = Driver::default();
    let (before_from_blob, before_compiled) = in_play_counts();

    // No entry yet: compiled without one, its blob kept for the next.
    in_play(|| driver.request(&store, BLOB_A, false));
    // The kept blob: created from it.
    in_play(|| driver.request(&store, BLOB_A, false));
    driver.assert_calls(&[Call::Compiled, Call::Accepted(BLOB_A)]);

    let (from_blob, compiled) = in_play_counts();
    assert_eq!(compiled.n, before_compiled.n + 1);
    assert_eq!(from_blob.n, before_from_blob.n + 1);
    assert!(compiled.total_ms >= before_compiled.total_ms);
    assert!(from_blob.total_ms >= before_from_blob.total_ms);

    // Outside `in_play` a creation is not counted.
    driver.request(&store, BLOB_A, false);
    driver.assert_calls(&[Call::Accepted(BLOB_A)]);
    assert_eq!(in_play_counts(), (from_blob, compiled));
}

#[test]
fn disk_index_parallel_scan_indexes_buckets_ignores_short_files_and_supports_invalidation() {
    let scratch = Scratch::new();
    let store = Store::new(&scratch.0, Scope::Wine { pix: false, vkd3d: None }, CAP);
    let dir = store.entries.as_deref().unwrap();
    let Backend::Legacy(disk_index) = &store.backend else {
        panic!("Wine store must use Legacy DiskIndex backend");
    };

    // Populate 24 valid 32-hex entries across 12 distinct buckets (exercises the 8-thread scan).
    let keys: Vec<String> = (0u8..24)
        .map(|i| format!("{:02x}{:030x}", (i % 12) * 17, u128::from(i) + 0x100))
        .collect();
    for (i, key) in keys.iter().enumerate() {
        let payload = format!("blob-payload-{i}");
        write(dir, key, payload.as_bytes(), false);
    }

    // Truncated file (<= HEADER), temp file in a valid bucket, and non-hex directory must be ignored.
    let truncated_key = "fe000000000000000000000000000001";
    let truncated_path = path_of(dir, truncated_key);
    fs::create_dir_all(truncated_path.parent().unwrap()).unwrap();
    fs::write(&truncated_path, [0u8; HEADER]).unwrap();
    fs::write(dir.join("00").join("stray.123.tmp"), vec![0u8; HEADER + 32]).unwrap();
    fs::create_dir_all(dir.join("nothex")).unwrap();
    fs::write(dir.join("nothex").join("ignored"), vec![0u8; HEADER + 32]).unwrap();

    // Lazy init: not scanned before the first `on_disk` lookup.
    assert!(disk_index.get().is_none());
    for key in &keys {
        assert!(store.on_disk(key), "indexed key {key} must report on_disk");
    }
    assert!(disk_index.get().is_some());
    assert!(!store.on_disk(truncated_key), "header-only file must not be indexed");
    assert!(!store.on_disk("ff000000000000000000000000000099"));

    // Per-store isolation: a different scope does not see store's DiskIndex.
    let other = Store::new(&scratch.0, Scope::Wine { pix: true, vkd3d: None }, CAP);
    assert!(!other.on_disk(&keys[0]));

    // If a file vanishes or becomes corrupt after scanning, `invalidate_indexed` evicts it.
    fs::remove_file(path_of(dir, &keys[0])).unwrap();
    assert!(store.on_disk(&keys[0]), "cached DiskIndex serves lookup without re-stat");
    store.invalidate_indexed(&keys[0]);
    assert!(!store.on_disk(&keys[0]), "invalidation must clear stale key from DiskIndex");

    // Writing a new entry after initialization updates the live DiskIndex immediately.
    let fresh_key = "ab000000000000000000000000000042";
    assert!(!store.on_disk(fresh_key));
    write_indexed(dir, Some(disk_index), fresh_key, b"fresh-payload", false);
    assert!(store.on_disk(fresh_key));
    assert_eq!(parse_hex::<1>("nothex"), None);
    assert_eq!(parse_hex::<1>("a"), None);
    assert_eq!(parse_hex::<1>("ab"), Some([0xab]));
}

#[test]
fn sharded_writer_count_queue_cap_and_save_priority() {
    assert_eq!(writer_count(1), 2);
    assert_eq!(writer_count(4), 2);
    assert_eq!(writer_count(8), 2);
    assert_eq!(writer_count(12), 3);
    assert_eq!(writer_count(16), 4);
    assert_eq!(writer_count(32), 4);

    assert_eq!(queue_cap_for(None), QUEUE_CAP_LOW_RAM);
    assert_eq!(queue_cap_for(Some(15)), QUEUE_CAP_LOW_RAM);
    assert_eq!(queue_cap_for(Some(16)), QUEUE_CAP_LOW_RAM);
    assert_eq!(queue_cap_for(Some(23)), QUEUE_CAP_HIGH_RAM);
    assert_eq!(queue_cap_for(Some(31)), QUEUE_CAP_HIGH_RAM);
    assert_eq!(queue_cap_for(Some(64)), QUEUE_CAP_HIGH_RAM);

    // Lightweight 2 s debounce saves only lists; full 20 s cadence flushes the warm manifest.
    assert_eq!(plan_save_soon(1_000, 0, 0, true, true, true), SavePlan::None);
    assert_eq!(plan_save_soon(2_000, 0, 0, true, true, true), SavePlan::Lightweight);
    assert_eq!(plan_save_soon(19_000, 0, 17_000, true, true, true), SavePlan::Lightweight);
    assert_eq!(plan_save_soon(19_000, 0, 18_000, true, true, true), SavePlan::None);
    assert_eq!(plan_save_soon(20_000, 0, 19_000, true, true, false), SavePlan::Full);
    assert_eq!(plan_save_soon(20_000, 0, 0, false, false, true), SavePlan::Full);
    assert_eq!(plan_save_soon(20_000, 0, 0, false, false, false), SavePlan::None);

    // Sharding is deterministic per key and bounded to writer count.
    let s1 = shard(PSO, 4);
    assert!(s1 < 4);
    assert_eq!(shard(PSO, 4), s1);

    // `run_writer` runs `save` ahead of queued entries when `CREATED_WANTED` is set.
    let (tx, rx) = channel();
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    tx.send(Job::Entry {
        dir: store.entries.clone().unwrap(),
        pending: store.pending.clone(),
        backend: store.backend.clone(),
        name: PSO.to_owned(),
        blob: Arc::from(BLOB_A),
        replace: false,
    })
    .unwrap();
    tx.send(Job::Created).unwrap();
    drop(tx);
    let wanted = AtomicBool::new(true);
    let order = RefCell::new(Vec::new());
    run_writer(
        rx,
        &wanted,
        || {},
        |_, _, _, _, _, _| order.borrow_mut().push("entry"),
        || order.borrow_mut().push("save"),
    );
    assert_eq!(*order.borrow(), ["save", "entry"]);
    assert!(!wanted.load(Relaxed));

    // Failed enqueue rolls back pending map and queue counters cleanly.
    let failed = keep_with(&store, PSO, Arc::from(BLOB_B), false, |_| false);
    assert!(!failed);
    assert!(!store.pending.lock().unwrap().contains_key(PSO));
}

#[test]
fn pak_v3_directory_includes_d3d12core_and_uses_shard_files_without_tmp_or_buckets() {
    let scratch = Scratch::new();
    let id1 = WindowsIdentity { d3d12core: 0xaaaa_bbbb_cccc_dddd, ..A };
    let id2 = WindowsIdentity { d3d12core: 0x1111_2222_3333_4444, ..A };
    let s1 = disk(&scratch.0, id1);
    let s2 = disk(&scratch.0, id2);
    let dir1 = s1.entries.as_deref().unwrap();
    let dir2 = s2.entries.as_deref().unwrap();
    let name1 = dir1.file_name().unwrap().to_str().unwrap();
    let name2 = dir2.file_name().unwrap().to_str().unwrap();
    assert!(name1.starts_with("blobs-windows-v3-"));
    assert!(name1.contains("aaaabbbbccccdddd"));
    assert!(name2.contains("1111222233334444"));
    assert_ne!(dir1, dir2);

    let driver = Driver::default();
    driver.request(&s1, BLOB_A, false);
    await_persistence(&s1, BLOB_A);
    assert!(!s2.on_disk(PSO), "distinct d3d12core hash must isolate .pak store");

    // Verify ONLY `shard-{x}.pak` exists in `dir1` (zero `.tmp` files, zero `00..ff` subdirs).
    let entries: Vec<_> = fs::read_dir(dir1).unwrap().map(|e| e.unwrap()).collect();
    assert_eq!(entries.len(), 1);
    let file_name = entries[0].file_name();
    let file_name = file_name.to_str().unwrap();
    assert!(entries[0].file_type().unwrap().is_file());
    assert!(
        file_name.starts_with("shard-") && file_name.ends_with(".pak"),
        "expected shard-*.pak, got {file_name}"
    );
}

#[test]
fn pak_crash_truncation_recovers_torn_header_and_torn_payload_tails() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("pak-crash-trunc");
    let pak = PakStore::open(&dir);

    // 3 keys landing in the exact same shard (low nibble 0x5).
    let k1 = pak_key("05000000000000000000000000000001");
    let k2 = pak_key("15000000000000000000000000000002");
    let k3 = pak_key("25000000000000000000000000000003");
    let k4 = pak_key("35000000000000000000000000000004");
    assert_eq!(pak_shard_index(&k1), 5);
    assert_eq!(pak_shard_index(&k2), 5);
    assert_eq!(pak_shard_index(&k3), 5);
    assert_eq!(pak_shard_index(&k4), 5);

    pak.append(&dir, k1, b"blob-one", false).unwrap();
    pak.append(&dir, k2, b"blob-two-longer", false).unwrap();
    pak.append(&dir, k3, b"blob-three", false).unwrap();
    drop(pak);

    let shard_path = pak_shard_path(&dir, 5);
    let good_len = fs::metadata(&shard_path).unwrap().len();

    // Case 1: Append a truncated 12-byte partial header (simulating hard kill mid-header).
    {
        let mut f = OpenOptions::new().append(true).open(&shard_path).unwrap();
        f.write_all(&[b'L', b'P', b'B', b'3', 1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    }
    assert!(fs::metadata(&shard_path).unwrap().len() > good_len);
    let reopened = PakStore::open(&dir);
    assert_eq!(
        fs::metadata(&shard_path).unwrap().len(),
        good_len,
        "startup scan must truncate partial header tail cleanly"
    );
    assert!(matches!(reopened.read(&k1), Found::Blob(b) if &*b == b"blob-one"));
    assert!(matches!(reopened.read(&k2), Found::Blob(b) if &*b == b"blob-two-longer"));
    assert!(matches!(reopened.read(&k3), Found::Blob(b) if &*b == b"blob-three"));
    drop(reopened);

    // Case 2: Append a full valid header claiming 100 payload bytes, but only 20 payload bytes written.
    {
        let mut f = OpenOptions::new().append(true).open(&shard_path).unwrap();
        let fake_payload = vec![0xCDu8; 100];
        let crc = pak_checksum(&k4, &fake_payload);
        f.write_all(PAK_MAGIC).unwrap();
        f.write_all(&k4).unwrap();
        f.write_all(&100u32.to_le_bytes()).unwrap();
        f.write_all(&crc.to_le_bytes()).unwrap();
        f.write_all(&fake_payload[..20]).unwrap();
    }
    let reopened = PakStore::open(&dir);
    assert_eq!(
        fs::metadata(&shard_path).unwrap().len(),
        good_len,
        "startup scan must truncate partial payload tail cleanly"
    );
    assert!(!reopened.contains(&k4));
    assert!(matches!(reopened.read(&k3), Found::Blob(b) if &*b == b"blob-three"));

    // Subsequent append after truncation lands cleanly at `good_len` and persists.
    reopened.append(&dir, k4, b"blob-four-after-recovery", false).unwrap();
    drop(reopened);
    let final_open = PakStore::open(&dir);
    assert!(matches!(final_open.read(&k4), Found::Blob(b) if &*b == b"blob-four-after-recovery"));
}

#[test]
fn pak_corrupt_record_recovery_handles_tail_and_middle_corruption() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("pak-corrupt");
    let pak = PakStore::open(&dir);

    let k1 = pak_key("0a000000000000000000000000000001");
    let k2 = pak_key("1a000000000000000000000000000002");
    let k3 = pak_key("2a000000000000000000000000000003");
    pak.append(&dir, k1, b"first-valid-blob", false).unwrap();
    pak.append(&dir, k2, b"second-valid-blob", false).unwrap();
    let len_after_two = fs::metadata(pak_shard_path(&dir, 0xA)).unwrap().len();
    pak.append(&dir, k3, b"third-will-corrupt", false).unwrap();
    drop(pak);

    let shard_path = pak_shard_path(&dir, 0xA);

    // 1. Corrupt a byte in the trailing record's payload -> truncated cleanly on startup scan.
    let mut bytes = fs::read(&shard_path).unwrap();
    let last_idx = bytes.len() - 1;
    bytes[last_idx] ^= 0xFF;
    fs::write(&shard_path, &bytes).unwrap();

    let reopened = PakStore::open(&dir);
    assert_eq!(
        fs::metadata(&shard_path).unwrap().len(),
        len_after_two,
        "corrupt trailing record must be truncated back to last_good_offset"
    );
    assert!(matches!(reopened.read(&k1), Found::Blob(b) if &*b == b"first-valid-blob"));
    assert!(matches!(reopened.read(&k2), Found::Blob(b) if &*b == b"second-valid-blob"));
    assert!(matches!(reopened.read(&k3), Found::Absent));
    drop(reopened);

    // 2. Corrupt a byte in the FIRST (middle) record while record 2 remains intact.
    let mut bytes = fs::read(&shard_path).unwrap();
    bytes[PAK_RECORD_HEADER] ^= 0xFF;
    fs::write(&shard_path, &bytes).unwrap();

    let reopened = PakStore::open(&dir);
    assert!(matches!(reopened.read(&k1), Found::Absent), "corrupt middle record must not be indexed");
    assert!(
        matches!(reopened.read(&k2), Found::Blob(b) if &*b == b"second-valid-blob"),
        "intact record following corrupt middle record must survive"
    );
    // Re-appending `k1` repairs it permanently across restarts.
    reopened.append(&dir, k1, b"first-repaired-blob", true).unwrap();
    drop(reopened);

    let final_open = PakStore::open(&dir);
    assert!(matches!(final_open.read(&k1), Found::Blob(b) if &*b == b"first-repaired-blob"));
    assert!(matches!(final_open.read(&k2), Found::Blob(b) if &*b == b"second-valid-blob"));
}

#[test]
fn pak_concurrent_reads_and_writes_across_all_16_shards() {
    let scratch = Scratch::new();
    let dir = scratch.0.join("pak-concurrent");
    let pak = Arc::new(PakStore::open(&dir));
    const THREADS: usize = 8;
    const PER_THREAD: usize = 32;

    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let pak = Arc::clone(&pak);
            let dir = &dir;
            scope.spawn(move || {
                for i in 0..PER_THREAD {
                    let shard_nibble = (t * PER_THREAD + i) % PAK_SHARDS;
                    let name = format!("{:02x}{:014x}{:016x}", shard_nibble, t, i);
                    let key = pak_key(&name);
                    let payload = format!("thread-{t}-entry-{i}-payload").into_bytes();
                    pak.append(dir, key, &payload, false).unwrap();
                    // Immediate concurrent lock-free seek_read must match byte-for-byte.
                    match pak.read(&key) {
                        Found::Blob(got) => assert_eq!(&*got, payload.as_slice()),
                        other => panic!("unexpected read result for {name}: {}", matches!(other, Found::Damaged)),
                    }
                }
            });
        }
    });
    drop(pak);

    // Every single one of the 16 shard files must exist on disk.
    for s in 0..PAK_SHARDS {
        assert!(pak_shard_path(&dir, s).is_file(), "shard-{s:x}.pak missing");
    }

    // Reopen from scratch and verify all 256 entries survive startup scan + seek_read.
    let reopened = PakStore::open(&dir);
    for t in 0..THREADS {
        for i in 0..PER_THREAD {
            let shard_nibble = (t * PER_THREAD + i) % PAK_SHARDS;
            let name = format!("{:02x}{:014x}{:016x}", shard_nibble, t, i);
            let key = pak_key(&name);
            let expected = format!("thread-{t}-entry-{i}-payload");
            assert!(reopened.contains(&key));
            assert!(matches!(reopened.read(&key), Found::Blob(got) if &*got == expected.as_bytes()));
        }
    }
}

#[test]
fn compute_warming_skips_when_blob_is_already_on_disk() {
    let scratch = Scratch::new();
    let store = disk(&scratch.0, A);
    let calls = RefCell::new(Vec::new());
    let run = |warmup: bool| {
        unless_on_disk(warmup, || {
            pipeline_in(
                Some(&store),
                PSO,
                "compute",
                |cached| {
                    calls.borrow_mut().push(cached.is_some());
                    Ok(Arc::<[u8]>::from(BLOB_A))
                },
                |pso| Ok(pso.clone()),
            )
        })
    };
    // Cold warmup compiles compute PSO and persists its blob.
    let (res, skipped) = run(true);
    assert!(!skipped);
    assert_eq!(&*res.unwrap(), BLOB_A);
    assert_eq!(calls.take(), [false]);
    await_persistence(&store, BLOB_A);

    // Warm deferred compute (`warming = true`) passes over cleanly once blob is on disk.
    let (res, skipped) = run(true);
    assert!(skipped);
    assert_eq!(res.unwrap_err().code(), E_ABORT);
    assert!(calls.take().is_empty());

    // First actual dispatch (`warming = false`) loads synchronously from the `.pak` blob.
    let (res, skipped) = run(false);
    assert!(!skipped);
    assert_eq!(&*res.unwrap(), BLOB_A);
    assert_eq!(calls.take(), [true]);
}
