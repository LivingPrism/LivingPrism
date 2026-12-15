use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{Context, Result};

use crate::Converter;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        Self::from_parts(converter.id(), converter.version(), input)
    }

    pub fn from_parts(id: &str, version: u32, input: &[u8]) -> Self {
        Self::from_parts_slices(id, version, &[input])
    }

    pub fn from_parts_slices(id: &str, version: u32, parts: &[&[u8]]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(id.as_bytes());
        h.update(&[0]);
        h.update(&version.to_le_bytes());
        for part in parts {
            h.update(part);
        }
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        larp_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Cache { root })
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Returns the cached output for `input`, converting it first if needed.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let found = is_usable(&path);
        drop(looking);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        Ok(self.convert_miss(converter, input, &path)?.0)
    }

    /// Reads a cached entry in a single syscall, returning `None` if absent,
    /// unreadable, or zero-length (torn).
    pub fn read_bytes(&self, path: &Path) -> Option<Vec<u8>> {
        let bytes = std::fs::read(path).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    }

    /// Atomically writes `output` to `path` via a unique temporary file and
    /// rename. When `replace` is `false`, returns `Ok(())` immediately if a
    /// non-empty file already exists at `path` (or was published concurrently).
    pub fn write_atomic(&self, path: &Path, output: &[u8], replace: bool) -> Result<()> {
        let flight = Flight::new(path);
        let _guard = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if !replace && is_usable(path) {
            return Ok(());
        }
        if is_empty_file(path) {
            let _ = std::fs::remove_file(path);
        }
        let _ = write_atomic_unlocked(path, output, replace)?;
        Ok(())
    }

    /// Returns the cached output path and bytes for `input`, converting it
    /// first if needed without re-reading the newly written file on a miss.
    pub fn get_or_convert_bytes(
        &self,
        converter: &dyn Converter,
        input: &[u8],
    ) -> Result<(PathBuf, Vec<u8>)> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let hit = self.read_bytes(&path);
        drop(looking);
        if let Some(bytes) = hit {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok((path, bytes));
        }
        let (path, bytes) = self.convert_miss(converter, input, &path)?;
        match bytes {
            Some(bytes) => Ok((path, bytes)),
            None => {
                let bytes = std::fs::read(&path)
                    .with_context(|| format!("reading {}", path.display()))?;
                Ok((path, bytes))
            }
        }
    }

    fn convert_miss(
        &self,
        converter: &dyn Converter,
        input: &[u8],
        path: &Path,
    ) -> Result<(PathBuf, Option<Vec<u8>>)> {
        // Skip the registry on hits; coalesce only concurrent misses for this path.
        let flight = Flight::new(path);
        let _guard = flight.lock().lock().unwrap_or_else(|e| e.into_inner());
        if is_usable(path) {
            return Ok((path.to_path_buf(), None));
        }
        // A zero-length entry can only be torn: converter output is renamed
        // into place after a full write, and is never empty. Drop it so the
        // rename below publishes fresh output instead of the empty file
        // serving as a hit forever.
        if is_empty_file(path) {
            let _ = std::fs::remove_file(path);
        }
        let output = converter
            .convert(input)
            .with_context(|| format!("converter {} v{}", converter.id(), converter.version()))?;
        let published_by_us = write_atomic_unlocked(path, &output, false)?;
        if published_by_us {
            Ok((path.to_path_buf(), Some(output)))
        } else {
            Ok((path.to_path_buf(), None))
        }
    }
}

/// Writes `output` to a unique temporary file beside `path` and atomically
/// renames it into place. Returns `Ok(true)` if this call published `output`,
/// or `Ok(false)` if a concurrent process published a usable file when
/// `replace` is `false`.
fn write_atomic_unlocked(path: &Path, output: &[u8], replace: bool) -> Result<bool> {
    let _zone = larp_tracy::zone!("cache: write");
    let dir = path.parent().expect("hashed path has a parent");
    ensure_dir(dir)?;
    // Write-then-rename so readers never see partial output. A stale
    // `.tmp-*` leftover from a previously crashed process must not
    // poison the conversion: retry with a fresh name on AlreadyExists.
    // If a cached parent directory was removed externally, recreate it
    // once before failing.
    let mut recreated = false;
    let tmp;
    let mut file = loop {
        let candidate = tempfile_in(dir);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                tmp = candidate;
                break file;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !recreated => {
                recreated = true;
                forget_dir(dir);
                ensure_dir(dir)?;
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    };
    // Avoid per-file FlushFileBuffers (`sync_all`): on a cold start writing
    // ~19,000 shaders that serializes NVMe queues for tens of seconds.
    // Atomic write-then-rename prevents partial reads, and corrupted or
    // empty entries on a sudden power loss are self-healed on next read.
    let written = file.write_all(output);
    drop(file);
    let published = written.and_then(|()| std::fs::rename(&tmp, path));
    if published.is_err() {
        let _ = std::fs::remove_file(&tmp);
        // A concurrent process may have published the same key while we
        // converted. If the destination now exists and we are not replacing a
        // corrupt entry, treat it as a hit.
        if !replace && is_usable(path) {
            return Ok(false);
        }
    }
    published?;
    Ok(true)
}

/// Whether `path` holds usable cache output: an existing non-empty file.
/// A zero-length file is torn output (entries are published by renaming a
/// fully written temp file, and converter output is never empty), so it
/// must not satisfy a hit.
fn is_usable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn is_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
}

type FlightMap = HashMap<PathBuf, Arc<Mutex<()>>>;

fn flights() -> &'static Mutex<FlightMap> {
    static FLIGHTS: OnceLock<Mutex<FlightMap>> = OnceLock::new();
    FLIGHTS.get_or_init(Mutex::default)
}

struct Flight<'a> {
    path: &'a Path,
    lock: Option<Arc<Mutex<()>>>,
}

impl<'a> Flight<'a> {
    fn new(path: &'a Path) -> Self {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        let lock = match active.get(path) {
            Some(lock) => Arc::clone(lock),
            None => Arc::clone(active.entry(path.to_path_buf()).or_default()),
        };
        Self {
            path,
            lock: Some(lock),
        }
    }

    fn lock(&self) -> &Mutex<()> {
        self.lock.as_deref().expect("live flight")
    }
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut active = flights().lock().unwrap_or_else(|e| e.into_inner());
        // Release our Arc under the registry lock, otherwise two departing callers
        // could both see a remaining caller and neither remove the entry.
        drop(self.lock.take());
        if active
            .get(self.path)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            active.remove(self.path);
        }
    }
}

fn created_dirs() -> &'static RwLock<HashSet<PathBuf>> {
    static CREATED_DIRS: OnceLock<RwLock<HashSet<PathBuf>>> = OnceLock::new();
    CREATED_DIRS.get_or_init(|| RwLock::new(HashSet::new()))
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if created_dirs()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(dir)
    {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    created_dirs()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dir.to_path_buf());
    Ok(())
}

fn forget_dir(dir: &Path) {
    created_dirs()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(dir);
}

static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn tempfile_in(dir: &Path) -> PathBuf {
    use std::sync::atomic::Ordering;
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".tmp-{}-{n}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, Condvar};
    use std::time::Duration;

    struct TestDir(Cache);

    impl TestDir {
        fn new() -> Self {
            let root = tempfile_in(&std::env::temp_dir());
            std::fs::create_dir(&root).unwrap();
            Self(Cache { root })
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.root);
        }
    }

    struct TestConverter<F>(F);

    impl<F: Fn(&[u8]) -> Result<Vec<u8>> + Send + Sync> Converter for TestConverter<F> {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, input: &[u8]) -> Result<Vec<u8>> {
            (self.0)(input)
        }
    }

    #[test]
    fn one_cold_conversion_for_concurrent_requests() {
        const WORKERS: usize = 16;
        let dir = TestDir::new();
        let cache = &dir.0;
        let start = Barrier::new(WORKERS);
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(50));
            Ok(input.iter().rev().copied().collect())
        });
        std::thread::scope(|scope| {
            for _ in 0..WORKERS {
                let (start, converter) = (&start, &converter);
                scope.spawn(move || {
                    start.wait();
                    let path = cache.get_or_convert(converter, b"test").unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), b"tset");
                });
            }
        });
        let warm = cache.get_or_convert(&converter, b"test").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"tset");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!flights().lock().unwrap().contains_key(&warm));
    }

    #[test]
    fn different_keys_can_convert_in_parallel() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let entered = (Mutex::new(0usize), Condvar::new());
        let converter = TestConverter(|input: &[u8]| {
            let (count, ready) = &entered;
            let mut count = count.lock().unwrap();
            *count += 1;
            ready.notify_all();
            let (_count, deadline) = ready
                .wait_timeout_while(count, Duration::from_secs(3), |n| *n < 2)
                .unwrap();
            assert!(!deadline.timed_out(), "independent keys were serialized");
            Ok(input.to_vec())
        });
        std::thread::scope(|scope| {
            for input in [b"one", b"two"] {
                let converter = &converter;
                scope.spawn(move || {
                    let path = cache.get_or_convert(converter, input).unwrap();
                    assert_eq!(std::fs::read(path).unwrap(), input);
                });
            }
        });
    }

    struct KeyHelper;

    impl Converter for KeyHelper {
        fn id(&self) -> &'static str {
            "test.cache"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _input: &[u8]) -> Result<Vec<u8>> {
            unreachable!("KeyHelper only computes cache keys")
        }
    }

    #[test]
    fn concurrent_publisher_final_file_is_accepted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let published = b"published-by-concurrent-process".to_vec();
        let published_for_closure = published.clone();
        // Stands in for a concurrent process that published the same key and
        // still holds the file open without sharing, so our rename cannot
        // replace it and fails even though the destination exists.
        let holder: Arc<Mutex<Option<std::fs::File>>> = Arc::new(Mutex::new(None));
        #[cfg(windows)]
        let holder_for_closure = Arc::clone(&holder);
        let converter = TestConverter(move |input: &[u8]| {
            let key = CacheKey::new(&KeyHelper, input);
            let dest = cache.path_for(&key);
            std::fs::create_dir_all(dest.parent().expect("hashed path has a parent")).unwrap();
            std::fs::write(&dest, &published_for_closure).unwrap();
            // Compile-time gate: `std::os::windows` does not exist on other
            // targets, so a runtime `cfg!(windows)` would not compile there.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .share_mode(0)
                    .open(&dest)
                    .unwrap();
                *holder_for_closure.lock().unwrap() = Some(file);
            }
            Ok(published_for_closure.clone())
        });
        let path = cache.get_or_convert(&converter, b"race").unwrap();
        drop(holder.lock().unwrap().take());
        assert_eq!(std::fs::read(&path).unwrap(), published);
    }

    #[test]
    fn stale_tmp_file_does_not_poison_conversion() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let key = CacheKey::new(&converter, b"stale-tmp");
        let path = cache.path_for(&key);
        let out_dir = path.parent().unwrap();
        std::fs::create_dir_all(out_dir).unwrap();
        // Occupy the next batch of temp names this process would generate so
        // the write path is guaranteed to hit a stale `.tmp-*` file.
        let base = TMP_COUNTER.load(Ordering::Relaxed);
        for i in base..base + 64 {
            let stale = out_dir.join(format!(".tmp-{}-{i}", std::process::id()));
            std::fs::write(&stale, b"junk").unwrap();
        }
        let published = cache
            .get_or_convert(&converter, b"stale-tmp")
            .expect("stale .tmp file must not fail the conversion");
        assert_eq!(std::fs::read(&published).unwrap(), b"stale-tmp");
    }

    #[test]
    fn failed_conversion_can_be_retried() {
        let dir = TestDir::new();
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            anyhow::ensure!(calls.fetch_add(1, Ordering::Relaxed) != 0, "first attempt");
            Ok(input.to_vec())
        });
        assert!(dir.0.get_or_convert(&converter, b"retry").is_err());
        let path = dir.0.get_or_convert(&converter, b"retry").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"retry");
        assert!(!flights().lock().unwrap().contains_key(&path));
    }

    #[test]
    fn zero_length_entry_is_reconverted() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let calls = AtomicUsize::new(0);
        let converter = TestConverter(|input: &[u8]| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(input.iter().rev().copied().collect())
        });
        let key = CacheKey::new(&converter, b"torn");
        let path = cache.path_for(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        let published = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&published).unwrap(), b"nrot");
        assert_eq!(
            calls.load(Ordering::Relaxed),
            1,
            "empty entry must reconvert"
        );
        // The repaired entry now hits without reconverting again.
        let warm = cache.get_or_convert(&converter, b"torn").unwrap();
        assert_eq!(std::fs::read(&warm).unwrap(), b"nrot");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cached_parent_dir_recovers_if_removed_externally() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let first = cache.get_or_convert(&converter, b"dir-recovery").unwrap();
        let parent = first.parent().unwrap().to_path_buf();
        // Remove the bucket directory after `CREATED_DIRS` cached it.
        std::fs::remove_dir_all(&parent).unwrap();
        let (second, bytes) = cache
            .get_or_convert_bytes(&converter, b"dir-recovery")
            .expect("must recreate deleted bucket directory and publish");
        assert_eq!(second, first);
        assert_eq!(bytes, b"dir-recovery");
        assert_eq!(std::fs::read(&second).unwrap(), b"dir-recovery");
    }

    #[test]
    fn key_from_parts_slices_matches_converter_key_and_write_atomic_replaces() {
        let dir = TestDir::new();
        let cache = &dir.0;
        let converter = TestConverter(|input: &[u8]| Ok(input.to_vec()));
        let combined = b"hello-world-slices";
        let k1 = CacheKey::new(&converter, combined);
        let k2 = CacheKey::from_parts("test.cache", 1, combined);
        let k3 = CacheKey::from_parts_slices("test.cache", 1, &[b"hello-", b"world-", b"slices"]);
        assert_eq!(k1, k2);
        assert_eq!(k1, k3);

        let path = cache.path_for(&k3);
        assert_eq!(cache.read_bytes(&path), None);
        cache.write_atomic(&path, b"first-payload", false).unwrap();
        assert_eq!(cache.read_bytes(&path).as_deref(), Some(b"first-payload".as_slice()));

        // Without `replace`, existing usable entry is preserved.
        cache.write_atomic(&path, b"ignored-payload", false).unwrap();
        assert_eq!(cache.read_bytes(&path).as_deref(), Some(b"first-payload".as_slice()));

        // With `replace = true`, corrupt/stale entry is atomically overwritten.
        cache.write_atomic(&path, b"repaired-payload", true).unwrap();
        assert_eq!(cache.read_bytes(&path).as_deref(), Some(b"repaired-payload".as_slice()));
    }
}
