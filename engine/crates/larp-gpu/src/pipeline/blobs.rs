//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, and the graphics state), and handed
//! back at creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is
//! written once, when it is made, and nothing written is written again.
//!
//! The host's pipeline library, which this replaced, is written whole at
//! every save: 5.35 GB with the pipelines of earlier translations in it,
//! over 79 s under Proton, and a run that ended before a save did lost all
//! it had compiled (two runs compiled the same 2,500 one after
//! the other).
//!
//! - An entry's name is split into its first two hex digits and the rest.
//!   Native Windows uses a directory for the adapter, driver and PIX mode,
//!   or keeps blobs in process if that identity is unavailable.
//!   Each file has a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by a sharded pool of writer threads fed by
//!   per-shard channels (preserving per-key ordering), at normal priority while
//!   bulk compilation holds the title and below normal during play, to a unique
//!   temporary name and renamed when complete: a file under an entry's name is
//!   always whole. The one lock shared with creation is the map of blobs still
//!   queued, held for a lookup, an insert or a removal and never over a disk
//!   call. What the queue holds when the process is killed is lost and compiled
//!   again by the next run.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`): vkd3d-proton's `d3d12_cached_pipeline_state_validate`.
//!   The pipeline is then created without it, the code counted, and the
//!   entry replaced.
//!   Under vkd3d-proton each such host has a folder of its own
//!   ([`vkd3d_host`]), so only a blob it finds damaged is refused there.
//! - Under vkd3d-proton a pipeline made without a library has a
//!   `VkPipelineCache` of its own, and its blob holds that cache's data and
//!   the pipeline's SPIR-V, while vkd3d-proton keeps no cache of its own
//!   ([`prepare_host`]); with its own cache a blob holds no driver data.
//! - The list of the title's creations (`created`) is appended to by the
//!   writer (at most every 20 s, from the sweep), and at the end.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

#[cfg(test)]
#[path = "blobs/hardware_test.rs"]
mod hardware_test;
#[cfg(test)]
#[path = "blobs/tests.rs"]
mod tests;

/// The cache's folder for pipelines: driver blob directories under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// The persistent properties of the device used to create native blobs.
#[derive(Clone, Copy)]
pub(crate) struct WindowsIdentity {
    pub(crate) adapter: [u8; 32],
    pub(crate) driver: u64,
    /// First 64 bits of the blake3 hash of the loaded `D3D12Core.dll` binary
    /// (`0` if not loaded/unreadable) so Agility SDK updates automatically get
    /// a clean PSO blob directory (Darner #1079).
    pub(crate) d3d12core: u64,
    pub(crate) pix: bool,
}

static WINDOWS_IDENTITY: OnceLock<Option<WindowsIdentity>> = OnceLock::new();

/// Called once the native device and its capture mode have been selected.
pub(crate) fn set_windows_identity(identity: Option<WindowsIdentity>) {
    let _ = WINDOWS_IDENTITY.set(identity);
}

enum Scope<'a> {
    NativeWindows(Option<WindowsIdentity>),
    Wine { pix: bool, vkd3d: Option<&'a str> },
}

type Pending = Mutex<HashMap<String, Arc<[u8]>>>;

/// Fast non-cryptographic hasher for 32-byte BLAKE3-derived keys in [`PakStore`].
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let chunks = bytes.chunks_exact(8);
        let rem = chunks.remainder();
        for chunk in chunks {
            let w = u64::from_le_bytes(chunk.try_into().unwrap());
            h = (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        for &b in rem {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<KeyHasher>>;

/// On-disk storage backend for a scoped [`Store`].
#[derive(Clone)]
enum Backend {
    /// Native Windows v3 16-shard append-only `.pak` store (`shard-0.pak`..`shard-f.pak`):
    /// zero `.tmp` files, zero `rename`, zero Windows Defender per-file scan storm.
    Pak(Arc<OnceLock<PakStore>>),
    /// Legacy per-file `00..ff` store preserved for Wine / vkd3d-proton caches.
    Legacy(Arc<OnceLock<DiskIndex>>),
}

struct Store {
    entries: Option<PathBuf>,
    /// Entries awaiting the writer, or retained for this process when the
    /// native device's identity could not be established.
    pending: Arc<Pending>,
    /// Lazily initialized on-disk backend (`Pak` for NativeWindows v3,
    /// `Legacy` for Wine).
    backend: Backend,
    /// What `pending` retains for this process, with no `entries`
    /// ([`retain`]): untouched while there is a writer. Always locked after
    /// `pending`.
    retained: Mutex<Retained>,
    /// The most bytes `retained` holds ([`retain`]): [`retained_cap_now`]
    /// for the run's store, given outright by tests so that none of them
    /// depends on `LARP_PIPELINE_BLOBS_MEMORY_MB` in the environment.
    retained_cap: u64,
}

/// The blobs retained in process with no folder for them ([`retain`]):
/// their names oldest first with their sizes, and the sum of those.
#[derive(Default)]
struct Retained {
    order: VecDeque<(String, usize)>,
    bytes: u64,
}

/// What [`retain`] holds at most when `LARP_PIPELINE_BLOBS_MEMORY_MB` is not set.
const RETAINED_MB_DEFAULT: u64 = 1024;

/// What the blobs retained in process may take, in bytes
/// (`LARP_PIPELINE_BLOBS_MEMORY_MB`, [`RETAINED_MB_DEFAULT`] if unset or
/// not a number; 0 retains none). Unbounded, a run of 94,000 pipelines
/// kept 4.9 GB of blobs it would mostly never read again.
fn retained_cap(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(RETAINED_MB_DEFAULT)
        .saturating_mul(1 << 20)
}

fn retained_cap_now() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| retained_cap(std::env::var("LARP_PIPELINE_BLOBS_MEMORY_MB").ok().as_deref()))
}

/// Retains `blob` under `name` in `map` for this process, the oldest
/// evicted first to keep at most `cap` bytes of blobs; one already under
/// `name` (a refused blob replaced) leaves first, so each name is counted
/// once. A blob larger than `cap` is not retained (and with `cap` 0 none
/// is): it is made again when asked for.
fn retain(map: &mut HashMap<String, Arc<[u8]>>, retained: &mut Retained, name: &str, blob: Arc<[u8]>, cap: u64) {
    if map.remove(name).is_some()
        && let Some(at) = retained.order.iter().position(|(n, _)| n == name)
        && let Some((_, len)) = retained.order.remove(at)
    {
        retained.bytes -= len as u64;
    }
    let len = blob.len();
    if cap == 0 || len as u64 > cap {
        return;
    }
    map.insert(name.to_owned(), blob);
    retained.order.push_back((name.to_owned(), len));
    retained.bytes += len as u64;
    while retained.bytes > cap {
        let Some((oldest, len)) = retained.order.pop_front() else { break };
        map.remove(&oldest);
        retained.bytes -= len as u64;
    }
}

impl Store {
    fn new(root: &Path, scope: Scope<'_>, retained_cap: u64) -> Self {
        let (entries, backend) = match scope {
            Scope::NativeWindows(Some(identity)) => {
                let adapter = blake3::Hash::from_bytes(identity.adapter);
                let mode = if identity.pix { "pix" } else { "plain" };
                (
                    Some(root.join(format!(
                        "blobs-windows-v3-{adapter}-{:016x}-{:016x}-{mode}",
                        identity.driver, identity.d3d12core
                    ))),
                    Backend::Pak(Arc::new(OnceLock::new())),
                )
            }
            Scope::NativeWindows(None) => (None, Backend::Pak(Arc::new(OnceLock::new()))),
            Scope::Wine { pix: true, .. } => (
                Some(root.join("blobs-pix")),
                Backend::Legacy(Arc::new(OnceLock::new())),
            ),
            Scope::Wine { pix: false, vkd3d: Some(host) } => (
                Some(root.join(format!("blobs-{host}"))),
                Backend::Legacy(Arc::new(OnceLock::new())),
            ),
            Scope::Wine { pix: false, vkd3d: None } => (
                Some(root.join("blobs")),
                Backend::Legacy(Arc::new(OnceLock::new())),
            ),
        };
        Self {
            entries,
            pending: Arc::default(),
            backend,
            retained: Mutex::default(),
            retained_cap,
        }
    }

    fn on_disk(&self, name: &str) -> bool {
        if self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains_key(name) {
            return true;
        }
        let Some(dir) = &self.entries else {
            return false;
        };
        match &self.backend {
            Backend::Pak(cell) => {
                let key = pak_key(name);
                cell.get_or_init(|| PakStore::open(dir)).contains(&key)
            }
            Backend::Legacy(disk_index) => {
                if let Some(key) = parse_hex::<16>(name) {
                    return disk_index.get_or_init(|| DiskIndex::scan(dir)).contains(&key);
                }
                std::fs::metadata(path_of(dir, name)).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
            }
        }
    }

    fn invalidate_indexed(&self, name: &str) {
        match &self.backend {
            Backend::Pak(cell) => {
                if let Some(pak) = cell.get() {
                    pak.invalidate(&pak_key(name));
                }
            }
            Backend::Legacy(disk_index) => {
                if let (Some(index), Some(key)) = (disk_index.get(), parse_hex::<16>(name)) {
                    index.remove(&key);
                }
            }
        }
    }
}

/// Number of append-only `.pak` shards (`shard-0.pak`..`shard-f.pak`).
const PAK_SHARDS: usize = 16;
/// On-disk record magic for v3 append-only `.pak` blob records.
const PAK_MAGIC: &[u8; 4] = b"LPB3";
/// Record header: `[magic: 4B][key: 32B][len: u32 LE][checksum: u32 LE]`.
const PAK_RECORD_HEADER: usize = 4 + 32 + 4 + 4;
/// Upper sanity bound on a single blob record during startup scan (256 MiB).
const PAK_MAX_RECORD_LEN: u32 = 256 << 20;

/// Converts a pipeline blob name into its 32-byte `.pak` key.
/// Standard 32-hex pipeline names place their 16 decoded bytes in `key[..16]`
/// (64-hex in `key[..32]`), and arbitrary strings use their 32-byte BLAKE3
/// digest; in every case `key[0] & 0x0F` distributes uniformly over `0..16`.
fn pak_key(name: &str) -> [u8; 32] {
    if let Some(raw) = parse_hex::<32>(name) {
        return raw;
    }
    if let Some(half) = parse_hex::<16>(name) {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(&half);
        return key;
    }
    *blake3::hash(name.as_bytes()).as_bytes()
}

#[inline]
fn pak_shard_index(key: &[u8; 32]) -> usize {
    usize::from(key[0] & 0x0F)
}

fn pak_shard_path(dir: &Path, shard_idx: usize) -> PathBuf {
    dir.join(format!("shard-{shard_idx:x}.pak"))
}

/// Truncated 32-bit BLAKE3 checksum covering `key`, `len`, and `payload`.
fn pak_checksum(key: &[u8; 32], payload: &[u8]) -> u32 {
    let mut h = blake3::Hasher::new();
    h.update(key);
    h.update(&(payload.len() as u32).to_le_bytes());
    h.update(payload);
    u32::from_le_bytes(h.finalize().as_bytes()[..4].try_into().unwrap())
}

#[cfg(windows)]
fn read_at_exact(file: &File, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short seek_read from pipeline blob shard",
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

#[cfg(unix)]
fn read_at_exact(file: &File, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "short read_at from pipeline blob shard",
            ));
        }
        offset += n as u64;
        buf = &mut buf[n..];
    }
    Ok(())
}

struct PakWriter {
    file: Option<File>,
    write_offset: u64,
}

struct PakShard {
    path: PathBuf,
    writer: Mutex<PakWriter>,
    reader: RwLock<Option<Arc<File>>>,
    index: RwLock<FastMap<[u8; 32], (u64, u32)>>,
}

impl PakShard {
    /// Scans an existing `.pak` shard file from byte 0, populating its index
    /// and truncating any torn or corrupt trailing record cleanly back to
    /// `last_good_offset`. Transient OS read errors stop scanning without
    /// truncating valid data.
    fn scan_file(path: &Path, file: File) -> (File, u64, FastMap<[u8; 32], (u64, u32)>) {
        let mut index: FastMap<[u8; 32], (u64, u32)> = FastMap::default();
        let file_len = file.metadata().map_or(0, |m| m.len());
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut pos = 0u64;
        let mut last_good_offset = 0u64;
        let mut needs_truncate = false;
        let mut transient_io_err = false;
        let mut hdr = [0u8; PAK_RECORD_HEADER];
        let mut scratch = vec![0u8; 64 * 1024];

        loop {
            if pos >= file_len {
                break;
            }
            let mut got = 0usize;
            while got < PAK_RECORD_HEADER {
                match reader.read(&mut hdr[got..]) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        tracing::warn!(
                            path = %path.display(),
                            offset = pos,
                            ?error,
                            "pipeline blobs: transient read error scanning .pak shard; leaving shard untruncated"
                        );
                        transient_io_err = true;
                        break;
                    }
                }
            }
            if transient_io_err {
                break;
            }
            if got == 0 {
                break;
            }
            if got < PAK_RECORD_HEADER {
                needs_truncate = true;
                break;
            }
            if &hdr[..4] != PAK_MAGIC {
                needs_truncate = true;
                break;
            }
            let key: [u8; 32] = hdr[4..36].try_into().unwrap();
            let len = u32::from_le_bytes(hdr[36..40].try_into().unwrap());
            let stored_crc = u32::from_le_bytes(hdr[40..44].try_into().unwrap());
            let record_end = pos
                .checked_add(PAK_RECORD_HEADER as u64)
                .and_then(|o| o.checked_add(u64::from(len)));
            let Some(record_end) = record_end else {
                needs_truncate = true;
                break;
            };
            if len == 0 || len > PAK_MAX_RECORD_LEN || record_end > file_len {
                needs_truncate = true;
                break;
            }

            // Stream payload through blake3 without per-record allocation.
            let mut hasher = blake3::Hasher::new();
            hasher.update(&key);
            hasher.update(&len.to_le_bytes());
            let mut left = len as usize;
            let mut truncated_payload = false;
            while left > 0 {
                let want = left.min(scratch.len());
                match reader.read(&mut scratch[..want]) {
                    Ok(0) => {
                        truncated_payload = true;
                        break;
                    }
                    Ok(n) => {
                        hasher.update(&scratch[..n]);
                        left -= n;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        tracing::warn!(
                            path = %path.display(),
                            offset = pos,
                            ?error,
                            "pipeline blobs: transient payload read error scanning .pak shard; leaving shard untruncated"
                        );
                        transient_io_err = true;
                        break;
                    }
                }
            }
            if transient_io_err {
                break;
            }
            if truncated_payload {
                needs_truncate = true;
                break;
            }

            let computed = u32::from_le_bytes(hasher.finalize().as_bytes()[..4].try_into().unwrap());
            if computed == stored_crc {
                index.insert(key, (pos, len));
                pos = record_end;
                last_good_offset = pos;
            } else if record_end == file_len {
                // Corrupt final record: truncate tail cleanly back to `last_good_offset`.
                needs_truncate = true;
                break;
            } else {
                // Corrupt middle record: drop any prior mapping for `key` and keep scanning
                // intact subsequent records if `record_end` begins with `PAK_MAGIC`;
                // otherwise treat everything from `last_good_offset` onward as corrupt tail.
                index.remove(&key);
                let mut peek = [0u8; 4];
                let next_is_magic = reader.read_exact(&mut peek).is_ok() && &peek == PAK_MAGIC;
                if next_is_magic && reader.seek(SeekFrom::Start(record_end)).is_ok() {
                    pos = record_end;
                    last_good_offset = pos;
                } else {
                    needs_truncate = true;
                    break;
                }
            }
        }

        let mut file = reader.into_inner();
        let write_offset = if transient_io_err {
            file_len
        } else {
            if needs_truncate && last_good_offset < file_len {
                tracing::warn!(
                    path = %path.display(),
                    from_bytes = file_len,
                    to_bytes = last_good_offset,
                    "pipeline blobs: truncated torn or corrupt trailing record in .pak shard"
                );
                let _ = file.set_len(last_good_offset);
            }
            last_good_offset
        };
        let _ = file.seek(SeekFrom::Start(write_offset));
        (file, write_offset, index)
    }

    fn open(path: PathBuf) -> Self {
        let mut opened = None;
        for attempt in 0..3 {
            match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(f) => {
                    opened = Some(f);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => {
                    if attempt == 2 {
                        tracing::warn!(
                            path = %path.display(),
                            ?error,
                            "pipeline blobs: could not open existing .pak shard at startup; will scan on lazy open"
                        );
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(15 * (attempt + 1)));
                    }
                }
            }
        }
        let Some(file) = opened else {
            return Self {
                path,
                writer: Mutex::new(PakWriter {
                    file: None,
                    write_offset: 0,
                }),
                reader: RwLock::new(None),
                index: RwLock::new(FastMap::default()),
            };
        };

        let (file, write_offset, index) = Self::scan_file(&path, file);
        let read_handle = File::open(&path).ok().map(Arc::new);

        Self {
            path,
            writer: Mutex::new(PakWriter {
                file: Some(file),
                write_offset,
            }),
            reader: RwLock::new(read_handle),
            index: RwLock::new(index),
        }
    }

    fn contains(&self, key: &[u8; 32]) -> bool {
        self.index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(key)
    }

    fn invalidate(&self, key: &[u8; 32]) {
        self.index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }

    fn read(&self, key: &[u8; 32]) -> Found {
        let Some((offset, len)) = self
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
        else {
            return Found::Absent;
        };
        let Some(reader) = self
            .reader
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        else {
            return Found::Absent;
        };
        let total = PAK_RECORD_HEADER.saturating_add(len as usize);
        let mut buf = vec![0u8; total];
        if read_at_exact(&reader, offset, &mut buf).is_err() {
            return Found::Damaged;
        }
        if &buf[..4] != PAK_MAGIC {
            return Found::Damaged;
        }
        let stored_key = &buf[4..36];
        let stored_len = u32::from_le_bytes(buf[36..40].try_into().unwrap());
        let stored_crc = u32::from_le_bytes(buf[40..44].try_into().unwrap());
        let payload = &buf[PAK_RECORD_HEADER..];
        if stored_key != key || stored_len != len || pak_checksum(key, payload) != stored_crc {
            return Found::Damaged;
        }
        Found::Blob(Arc::from(payload))
    }

    /// Appends a record to this shard. Returns `Ok(Some(record_bytes))` when
    /// written, or `Ok(None)` when skipped because `key` is already indexed and
    /// `replace == false`.
    fn append(&self, dir: &Path, key: [u8; 32], blob: &[u8], replace: bool) -> std::io::Result<Option<u64>> {
        if !replace && self.contains(&key) {
            return Ok(None);
        }
        let len = u32::try_from(blob.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "pipeline blob exceeds u32 length")
        })?;
        if len == 0 || len > PAK_MAX_RECORD_LEN {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "pipeline blob length out of bounds",
            ));
        }

        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if !replace && self.contains(&key) {
            return Ok(None);
        }
        if w.file.is_none() {
            ensure_parent_dir(dir)?;
            let file = match OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&self.path)
            {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    created_dirs()
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(dir);
                    ensure_parent_dir(dir)?;
                    OpenOptions::new()
                        .create(true)
                        .read(true)
                        .write(true)
                        .open(&self.path)?
                }
                result => result?,
            };
            let existing_len = file.metadata().map_or(0, |m| m.len());
            let (file, write_offset) = if existing_len > 0 {
                // Existing shard was unavailable at startup (e.g. transient AV lock):
                // scan & truncate any torn tail before appending so we never write
                // behind an unverified tail or lose prior indexed entries.
                let (file, offset, recovered_index) = Self::scan_file(&self.path, file);
                if !recovered_index.is_empty() {
                    let mut idx = self.index.write().unwrap_or_else(|e| e.into_inner());
                    for (k, v) in recovered_index {
                        idx.entry(k).or_insert(v);
                    }
                }
                (file, offset)
            } else {
                (file, 0)
            };
            let read_handle = File::open(&self.path)?;
            *self.reader.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read_handle));
            w.write_offset = write_offset;
            w.file = Some(file);
            if !replace && self.contains(&key) {
                return Ok(None);
            }
        }

        let checksum = pak_checksum(&key, blob);
        let record_offset = w.write_offset;
        let record_bytes = (PAK_RECORD_HEADER + blob.len()) as u64;
        let file = w.file.as_mut().expect("opened shard file");

        thread_local! {
            static PAK_WRITE_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        let written = PAK_WRITE_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            buf.clear();
            buf.reserve(PAK_RECORD_HEADER + blob.len());
            buf.extend_from_slice(PAK_MAGIC);
            buf.extend_from_slice(&key);
            buf.extend_from_slice(&len.to_le_bytes());
            buf.extend_from_slice(&checksum.to_le_bytes());
            buf.extend_from_slice(blob);
            let res = file.seek(SeekFrom::Start(record_offset)).and_then(|_| file.write_all(&buf));
            buf.clear();
            if buf.capacity() > (4 << 20) {
                buf.shrink_to(1 << 20);
            }
            res
        });
        if let Err(e) = written {
            let _ = file.set_len(record_offset);
            let _ = file.seek(SeekFrom::Start(record_offset));
            return Err(e);
        }
        w.write_offset = record_offset + record_bytes;
        self.index
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (record_offset, len));
        Ok(Some(record_bytes))
    }
}

/// 16-shard append-only `.pak` store for Native Windows v3 pipeline blobs.
struct PakStore {
    shards: [PakShard; PAK_SHARDS],
}

impl PakStore {
    fn open(dir: &Path) -> Self {
        let paths: Vec<PathBuf> = (0..PAK_SHARDS).map(|i| pak_shard_path(dir, i)).collect();
        let slots: [Mutex<Option<PakShard>>; PAK_SHARDS] = std::array::from_fn(|_| Mutex::new(None));
        let next = AtomicUsize::new(0);
        let worker = || {
            while let Some(i) = {
                let idx = next.fetch_add(1, Relaxed);
                (idx < PAK_SHARDS).then_some(idx)
            } {
                let shard = PakShard::open(paths[i].clone());
                *slots[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(shard);
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..8 {
                let _ = std::thread::Builder::new()
                    .name("larp-pak-scan".into())
                    .spawn_scoped(scope, &worker);
            }
            worker();
        });
        let shards = std::array::from_fn(|i| {
            slots[i]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .expect("scanned shard")
        });
        Self { shards }
    }

    fn contains(&self, key: &[u8; 32]) -> bool {
        self.shards[pak_shard_index(key)].contains(key)
    }

    fn invalidate(&self, key: &[u8; 32]) {
        self.shards[pak_shard_index(key)].invalidate(key);
    }

    fn read(&self, key: &[u8; 32]) -> Found {
        self.shards[pak_shard_index(key)].read(key)
    }

    fn append(&self, dir: &Path, key: [u8; 32], blob: &[u8], replace: bool) -> std::io::Result<Option<u64>> {
        self.shards[pak_shard_index(&key)].append(dir, key, blob, replace)
    }
}

fn hex_pair(pair: &[u8; 2]) -> Option<u8> {
    let digit = |b: u8| char::from(b).to_digit(16).map(|n| n as u8);
    Some((digit(pair[0])? << 4) | digit(pair[1])?)
}

fn parse_hex<const N: usize>(hex: &str) -> Option<[u8; N]> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if pairs.len() != N || !remainder.is_empty() {
        return None;
    }
    let mut bytes = [0u8; N];
    for (byte, pair) in bytes.iter_mut().zip(pairs) {
        *byte = hex_pair(pair)?;
    }
    Some(bytes)
}

/// The 256 two-hex-digit pipeline key prefix buckets for one scoped [`Store`].
/// The scan records candidate files (`is_file && len > HEADER`) from directory
/// metadata using up to 8 scoped worker threads; a normal load still verifies
/// the header and blake3 payload hash.
struct DiskIndex([RwLock<HashSet<[u8; 16]>>; 256]);

impl DiskIndex {
    fn scan(dir: &Path) -> Self {
        let index = Self(std::array::from_fn(|_| RwLock::new(HashSet::new())));
        let Ok(entries) = std::fs::read_dir(dir) else {
            return index;
        };
        let buckets: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                if !entry.file_type().ok()?.is_dir() {
                    return None;
                }
                let [prefix] = parse_hex::<1>(entry.file_name().to_str()?)?;
                Some((prefix, entry.path()))
            })
            .collect();

        let next = AtomicUsize::new(0);
        let scan_buckets = || {
            while let Some((prefix, path)) = buckets.get(next.fetch_add(1, Relaxed)) {
                let Ok(entries) = std::fs::read_dir(path) else {
                    continue;
                };
                let keys: Vec<_> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name();
                        let suffix: [u8; 15] = parse_hex(name.to_str()?)?;
                        if !entry
                            .metadata()
                            .is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
                        {
                            return None;
                        }
                        let mut key = [0u8; 16];
                        key[0] = *prefix;
                        key[1..].copy_from_slice(&suffix);
                        Some(key)
                    })
                    .collect();
                index.0[usize::from(*prefix)]
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(keys);
            }
        };
        std::thread::scope(|scope| {
            for _ in 1..buckets.len().min(8) {
                let _ = std::thread::Builder::new()
                    .name("larp-blob-scan".into())
                    .spawn_scoped(scope, &scan_buckets);
            }
            scan_buckets();
        });
        index
    }

    fn contains(&self, key: &[u8; 16]) -> bool {
        self.0[usize::from(key[0])]
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    fn insert(&self, key: [u8; 16]) {
        self.0[usize::from(key[0])]
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key);
    }

    fn remove(&self, key: &[u8; 16]) {
        self.0[usize::from(key[0])]
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    let dir = DIR.get()?;
    if !blobs_on() {
        return None;
    }
    let native = if crate::host::on_wine() { None } else { Some(WINDOWS_IDENTITY.get()?) };
    Some(STORE.get_or_init(|| {
        let scope = match native {
            Some(identity) => Scope::NativeWindows(*identity),
            None => {
                let pix = crate::pix::capturing();
                let vkd3d = if pix { None } else { vkd3d_host() };
                Scope::Wine { pix, vkd3d }
            }
        };
        let store = Store::new(dir, scope, retained_cap_now());
        if let Some(entries) = &store.entries {
            tracing::debug!(folder = %entries.display(), "pipeline blobs: scoped entries");
        } else {
            tracing::warn!("pipeline blobs: the native adapter or driver identity is unavailable, blobs are kept in this process");
        }
        store
    }))
}

/// Whether compiled pipelines are kept on disk and loaded from there
/// (`LARP_PIPELINE_BLOBS=0` turns that off). Off, every pipeline is made
/// without a blob and none is kept, while the lists of the title's
/// creations are still read and written. Under Wine with Mesa RADV on
/// RDNA2, pipelines made from their blobs drew corrupted geometry and hung
/// the GPU where the same pipelines made anew did not (#732).
fn blobs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = blobs_switch(std::env::var("LARP_PIPELINE_BLOBS").ok().as_deref());
        if !on {
            tracing::info!("pipeline blobs: off (LARP_PIPELINE_BLOBS=0), every pipeline is made anew");
        }
        on
    })
}

/// `LARP_PIPELINE_BLOBS`: `0` or `off` turns the blobs off; unset or any
/// other value keeps them.
fn blobs_switch(value: Option<&str>) -> bool {
    !value.map(str::trim).is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Under vkd3d-proton, what it takes a cached blob by, as 16 hex digits:
/// a hash of the blob header's version, vendor and device, its build, its
/// shader interface key and the driver's cache UUID
/// (`struct vkd3d_pipeline_blob`, `d3d12_cached_pipeline_state_validate`:
/// a blob that differs in one of them is refused), read from the blob of
/// a pipeline of our own (`crate::indirect::own_pipeline`). `None` on
/// Windows, where a blob's layout is the driver's own, and if that
/// pipeline or its blob is not to be had.
///
/// The entries of each such host are in a folder of their own, so a run
/// of one neither is refused the other's nor writes its own over them:
/// the interface key differs by `VKD3D_CONFIG` (`fault`,
/// `descriptor_qa_checks`) and by the extensions left to vkd3d-proton
/// (`VKD3D_DISABLE_EXTENSIONS`), the UUID by driver version. In one folder,
/// 818 compute pipelines of one run were refused the blobs an earlier run
/// of another interface key had written under their names, and compiled
/// for 5 s each at the load.
fn vkd3d_host() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        if !crate::host::on_wine() {
            return None;
        }
        let Some(pso) = crate::indirect::own_pipeline() else {
            tracing::warn!("pipeline blobs: no pipeline of ours to read the host from, the entries are in `blobs`");
            return None;
        };
        // SAFETY: a live pipeline; the header is copied out before the blob is let go.
        let header = unsafe { pso.GetCachedBlob() }.ok().and_then(|blob| {
            // SAFETY: the blob's own bytes, alive until it is released.
            let bytes =
                unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            // Version, vendor, device (12 bytes), a checksum of the
            // contents (4), then build, interface key and UUID (32).
            (bytes.len() >= 48).then(|| [&bytes[..12], &bytes[16..48]].concat())
        });
        let Some(header) = header else {
            tracing::warn!("pipeline blobs: no cached blob of our own pipeline to read the host from, the entries are in `blobs`");
            return None;
        };
        // FNV-1a, 64 bits.
        let hash = header.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let word = |at: usize| u64::from_le_bytes(header[at..at + 8].try_into().unwrap_or_default());
        let host = format!("{hash:016x}");
        tracing::info!(
            folder = %format!("blobs-{host}"),
            build = %format!("{:x}", word(12)),
            interface_key = %format!("{:x}", word(20)),
            cache_uuid = %header[28..44].iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)"
        );
        Some(host)
    })
    .as_deref()
}

/// Appends the title's creations and lightweight drawn/quad lists on disk
/// (`super::created::save`) without rewriting the full warm manifest.
fn save_created_lists() {
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved"),
        _ => {}
    }
    match super::make::save_dispatched_compute() {
        Some(Ok(new)) if new > 0 => {
            tracing::debug!(new, "pipeline dispatched compute: listed for the next start")
        }
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline dispatched compute: list not saved"),
        _ => {}
    }
}

/// Flushes the warm manifest (`warm-manifest-v1.bin`) if new entries were noted.
fn flush_warm_manifest() {
    match super::manifest::flush() {
        Some(Ok(entries)) => tracing::debug!(entries, "pipeline warm manifest: saved for the next start"),
        Some(Err(e)) => tracing::warn!(error = %e, "pipeline warm manifest: not saved"),
        None => {}
    }
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`) and flushes the warm manifest (`manifest::flush`).
pub(crate) fn save_created() {
    save_created_lists();
    flush_warm_manifest();
}

/// The option of vkd3d-proton's `VKD3D_CONFIG` that has it keep compiled
/// pipelines in the application's library.
const APP_CACHE: &str = "pipeline_library_app_cache";

/// Called before the host device is made: under Wine (vkd3d-proton), with
/// pipelines kept on disk, asks vkd3d-proton to keep no cache of its own,
/// so that a pipeline's cached blob holds what it is made from.
///
/// vkd3d-proton keeps a shader cache of its own (`vkd3d-proton.cache` in
/// the working folder) and then gives the application a library of names
/// only: it enforces `global_pipeline_cache` (`device_workarounds.c`,
/// "shader_cache is used, global_pipeline_cache is enforced"), with which
/// `CreatePipelineLibrary` stores neither the SPIR-V nor the driver's
/// compiled pipeline (`d3d12_device_CreatePipelineLibrary`). Its own cache
/// on an NVIDIA card holds shader module identifiers only (2,407 entries of
/// 200 bytes in one), which answer only while the driver's cache
/// still has the pipeline; else the DXIL is converted and compiled again.
/// Measured offline under Proton on the RTX 5090 with the driver's cache
/// off, 11 compute pipelines, made by one process and loaded by the next:
/// as before, a library of 1,816 bytes and every load as slow as a compile
/// (1.7-2.6 s for the 300 KB programs); with this option, 4.2 MB and each
/// load 1-23 ms. A pipeline made without a library then has a
/// `VkPipelineCache` of its own, and its cached blob holds that cache's
/// data and the pipeline's SPIR-V (`vkd3d_serialize_pipeline_state`).
/// vkd3d-proton reads `VKD3D_CONFIG` once, when the first
/// device is made, from this process's environment.
fn vkd3d_app_cache_config(has_dir: bool, on_wine: bool, blobs_enabled: bool, existing: &str) -> Option<String> {
    if !has_dir || !on_wine || !blobs_enabled {
        return None;
    }
    if existing.split([',', ';']).any(|o| o.trim() == APP_CACHE) {
        return None;
    }
    Some(if existing.trim().is_empty() { APP_CACHE.to_owned() } else { format!("{existing},{APP_CACHE}") })
}

pub(crate) fn prepare_host() {
    if DIR.get().is_none() || !crate::host::on_wine() {
        return;
    }
    let existing = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    let Some(config) = vkd3d_app_cache_config(true, true, blobs_on(), &existing) else {
        return;
    };
    // SAFETY: on Windows the standard library sets the variable under its
    // own lock with SetEnvironmentVariableW, which is safe to call while
    // other threads run; nothing holds a pointer into the environment.
    unsafe { std::env::set_var("VKD3D_CONFIG", &config) };
    tracing::info!(
        config,
        "vkd3d-proton: keeps compiled pipelines in their cached blobs, not in a cache of its own"
    );
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
pub(super) fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64, #[allow(dead_code)] larp_tracy::Zone);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    let zone = larp_tracy::Zone::at(match what {
        "load" => larp_tracy::location!("pipeline: load"),
        _ => larp_tracy::location!("pipeline: create"),
    });
    zone.text(format_args!("{label}"));
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since, zone)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

/// A pipeline's name on disk: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    h.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name`], 32 hex
/// digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
    /// This thread is making a pipeline a title thread waited for
    /// ([`in_play`]).
    static IN_PLAY_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The name of the pipeline [`pipeline`] was last asked for on this
    /// thread ([`take_last_name`]).
    static LAST_NAME: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// The byte length of the driver blob last loaded or extracted on this
    /// thread ([`take_last_blob_bytes`]), used by `super::make` to account for
    /// resident graphics-pipeline memory when `LARP_MAX_RESIDENT_MB` is set.
    static LAST_BLOB_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The name on disk of the pipeline [`pipeline`] was last asked for on this
/// thread, made, loaded or passed over, taken (so `None` until it is asked
/// for another): what `super::manifest` keeps against a title pipeline's key.
pub(crate) fn take_last_name() -> Option<String> {
    LAST_NAME.with(|name| name.borrow_mut().take())
}

/// The byte length of the cached driver blob last loaded or extracted on this
/// thread (`0` if none was recorded).
pub(super) fn take_last_blob_bytes() -> u64 {
    LAST_BLOB_BYTES.replace(0)
}

/// The folder this run's blobs are kept in: `None` with the blobs off
/// ([`blobs_on`]), without a cache folder, or with blobs kept in process.
pub(crate) fn entries_dir() -> Option<&'static Path> {
    store()?.entries.as_deref()
}

/// Whether the blob named `name` is queued for the writer or on disk
/// ([`Store::on_disk`]): what [`unless_on_disk`] passes a pipeline over for.
pub(crate) fn on_disk(name: &str) -> bool {
    store().is_some_and(|store| store.on_disk(name))
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// pipeline [`pipeline`] is asked for on this thread
/// meanwhile is not created if its entry is on disk or queued for the
/// writer ([`Store::on_disk`]); `make` then sees the creation fail, and says
/// nothing of it ([`passed_over`]). For a pipeline made at the menu for
/// its blob alone (`super::make`): at a start after the first, every one.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    WARMING.set((warming, false));
    let made = make();
    let (_, passed) = WARMING.replace((false, false));
    (made, passed)
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

/// Runs `f` counting the pipelines it creates as in play: made by a title
/// thread that waited for them ([`super::make::wait_for`]).
pub(crate) fn in_play<R>(f: impl FnOnce() -> R) -> R {
    /// Puts the thread's earlier state back, also if `f` unwinds.
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_PLAY_NOW.with(|now| now.set(self.0));
        }
    }
    let _restore = Restore(IN_PLAY_NOW.with(|now| now.replace(true)));
    f()
}

/// Counts a creation towards the in-play split when this thread is in
/// [`in_play`]: with its blob or compiled without one, and the time in the
/// driver's creation call.
fn note_in_play(from_blob: bool, driver: Duration) {
    if !IN_PLAY_NOW.with(std::cell::Cell::get) {
        return;
    }
    let counts = if from_blob {
        &COUNTS.in_play_from_blob
    } else {
        &COUNTS.in_play_compiled
    };
    counts.add(driver);
}

/// What [`read`] found for a pipeline.
enum Found {
    /// The host's blob.
    Blob(Arc<[u8]>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(store: &Store, name: &str) -> Found {
    if let Some(blob) = store.pending.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
        return Found::Blob(blob.clone());
    }
    let Some(dir) = &store.entries else { return Found::Absent };
    let _zone = larp_tracy::zone!("pipeline blob: read");
    let began = Instant::now();
    let found = match &store.backend {
        Backend::Pak(cell) => {
            let key = pak_key(name);
            cell.get_or_init(|| PakStore::open(dir)).read(&key)
        }
        Backend::Legacy(_) => {
            let bytes = std::fs::read(path_of(dir, name));
            match bytes {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
                Err(_) => Found::Damaged,
                Ok(bytes) => {
                    let whole = bytes.len() > HEADER
                        && &bytes[..8] == TAG
                        && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default())
                            == (bytes.len() - HEADER) as u64
                        && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
                    if whole { Found::Blob(Arc::from(&bytes[HEADER..])) } else { Found::Damaged }
                }
            }
        }
    };
    COUNTS.read.add(began.elapsed());
    found
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    /// Entries in the writer's queue now, the most at once, and entries
    /// skipped because the bounded queue did not drain within patience.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    queue_skipped: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// Creation by a title thread that waited for it ([`in_play`]): with its
    /// blob, and compiled without one.
    in_play_from_blob: Timed,
    in_play_compiled: Timed,
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    queue_skipped: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    in_play_from_blob: Timed::new(),
    in_play_compiled: Timed::new(),
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// In-play creations of one kind (with a blob or compiled without one), with
/// the time in the driver's creation call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InPlay {
    pub(crate) n: u64,
    pub(crate) total_ms: f64,
    pub(crate) longest_ms: f64,
}

/// In-play creations from their blob and compiled without one ([`in_play`]).
pub(crate) fn in_play_counts() -> (InPlay, InPlay) {
    let one = |timed: &Timed| InPlay {
        n: timed.n(),
        total_ms: timed.0[1].load(Relaxed) as f64 / 1e3,
        longest_ms: timed.0[2].load(Relaxed) as f64 / 1e3,
    };
    (one(&COUNTS.in_play_from_blob), one(&COUNTS.in_play_compiled))
}

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`])
/// and nothing asked for them: counted by `super::make` once released, so one
/// a draw asked for meanwhile, and that is made after all, is not counted.
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// Both a cached load and a fresh compilation can enter the driver compiler.
/// Keep the guard inside the attempt so a refused load still takes the usual
/// fresh path and only a successful creation can replace its blob
/// (GPL-3.0-or-later, ported from Project-Kovak / vodka-rdna bbd26617).
pub(super) struct Attempt<'a> {
    name: &'a str,
    pub(super) cached: Option<&'a [u8]>,
}

impl Attempt<'_> {
    /// The descriptor and everything it references must outlive this call.
    pub(super) unsafe fn create(
        &self,
        desc: larp_shader::emit::host::PipelineDesc<'_>,
    ) -> windows::core::Result<ID3D12PipelineState> {
        let mode = if self.cached.is_some() { "load" } else { "make" };
        // SAFETY: the caller supplies a live descriptor for this attempt.
        unsafe { super::host::compiler_guard::create(desc, self.name, mode) }
    }
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by a fresh attempt,
/// its blob then queued for the writer. Returned at once in every case.
pub(super) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Attempt<'_>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    pipeline_in(
        store(),
        name,
        kind,
        |cached| create(Attempt { name, cached }),
        cached_blob,
    )
}

fn pipeline_in<T>(
    store: Option<&Store>,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    cached_blob: impl FnOnce(&T) -> windows::core::Result<Arc<[u8]>>,
) -> windows::core::Result<T> {
    LAST_NAME.with(|last| *last.borrow_mut() = Some(name.to_owned()));
    if WARMING.get().0 && store.is_some_and(|store| store.on_disk(name)) {
        WARMING.set((true, true));
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let kind = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    let began = Instant::now();
    let (found, replace) = match store.map_or(Found::Absent, |store| read(store, name)) {
        Found::Blob(blob) => {
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(&blob))
            };
            match made {
                Ok(pso) => {
                    let driver = created.elapsed();
                    COUNTS.with_blob[kind].add(driver);
                    note_in_play(true, driver);
                    LAST_BLOB_BYTES.set(blob.len() as u64);
                    COUNTS.blob_bytes[kind].fetch_add(blob.len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pso);
                }
                Err(e) => {
                    if let Some(store) = store {
                        store.invalidate_indexed(name);
                    }
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            if let Some(store) = store {
                store.invalidate_indexed(name);
            }
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            if let Some(store) = store {
                store.invalidate_indexed(name);
            }
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
        }
    };
    let created = Instant::now();
    let pso = {
        let _call = call("make", name);
        create(None)?
    };
    let driver = created.elapsed();
    COUNTS.without[kind].add(driver);
    note_in_play(false, driver);
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let Some(store) = store else { return Ok(pso) };
    let asked = Instant::now();
    let getting = larp_tracy::zone!("pipeline blob: get from the host");
    let blob = cached_blob(&pso);
    drop(getting);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => {
            LAST_BLOB_BYTES.set(blob.len() as u64);
            keep(store, name, blob, replace);
        }
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run");
            }
        }
    }
    Ok(pso)
}

fn cached_blob(pso: &ID3D12PipelineState) -> windows::core::Result<Arc<[u8]>> {
    // SAFETY: a live pipeline; the blob is copied out before it is released.
    let blob = unsafe { pso.GetCachedBlob()? };
    let size = unsafe { blob.GetBufferSize() };
    if size == 0 {
        return Ok(Arc::from([]));
    }
    // SAFETY: the nonempty blob owns these bytes until it is released.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), size) };
    Ok(Arc::from(bytes))
}

/// What the writer is given.
enum Job {
    /// An entry: written unless one is there already, or over it
    /// (`replace`: the one there was refused or damaged).
    Entry {
        dir: PathBuf,
        pending: Arc<Pending>,
        backend: Backend,
        name: String,
        blob: Arc<[u8]>,
        replace: bool,
    },
    /// Wakes a writer to save the list of the title's creations, and say
    /// the counts' line after it ([`CREATED_WANTED`], [`run_writer`]).
    Created,
}

/// Set by [`save_soon`]: the next writer to take a job appends the list of
/// the title's creations first, ahead of entries queued before it.
static CREATED_WANTED: AtomicBool = AtomicBool::new(false);
/// Set by [`save_soon`] on the full 20 s cadence so lightweight 2 s drawn/quad
/// saves during live play do NOT rewrite and `sync_data` `warm-manifest-v1.bin`.
static MANIFEST_WANTED: AtomicBool = AtomicBool::new(false);
static FLUSH: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
static CREATED_DIRS: OnceLock<RwLock<HashSet<PathBuf>>> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn writer_count(logical: usize) -> usize {
    (logical / 4).clamp(2, 4)
}

fn shard(name: &str, count: usize) -> usize {
    pak_shard_index(&pak_key(name)) % count
}

fn created_dirs() -> &'static RwLock<HashSet<PathBuf>> {
    CREATED_DIRS.get_or_init(|| RwLock::new(HashSet::new()))
}

fn ensure_parent_dir(parent: &Path) -> std::io::Result<()> {
    let cache = created_dirs();
    if !cache
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(parent)
    {
        std::fs::create_dir_all(parent)?;
        cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(parent.to_path_buf());
    }
    Ok(())
}

fn notify_flush_if_drained(previous_queue: u64) {
    if previous_queue == 1 {
        let (lock, done) = &FLUSH;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }
}

/// A writer's loop: runs `save` once across all writers as soon as `created`
/// is flagged, ahead of any queued entries; [`Job::Created`] wakes an idle
/// writer if none is currently busy.
fn run_writer(
    jobs: Receiver<Job>,
    created: &AtomicBool,
    mut before_job: impl FnMut(),
    mut entry: impl FnMut(PathBuf, Arc<Pending>, Backend, String, Arc<[u8]>, bool),
    mut save: impl FnMut(),
) {
    for job in jobs {
        before_job();
        if created.swap(false, AcqRel) {
            save();
        }
        if let Job::Entry {
            dir,
            pending,
            backend,
            name,
            blob,
            replace,
        } = job
        {
            entry(dir, pending, backend, name, blob, replace);
        }
    }
}

/// Bounds total serialized pipeline blob bytes queued for the background writer
/// pool so burst compilation cannot inflate commit charge (`VODKA v0.5.3` `#129`).
struct ByteGate {
    bytes: Mutex<u64>,
    room: Condvar,
}

impl ByteGate {
    const fn new() -> ByteGate {
        ByteGate { bytes: Mutex::new(0), room: Condvar::new() }
    }

    /// Counts `len` bytes once they fit under `cap`, waiting up to `patience`.
    /// A single blob larger than `cap` proceeds once the queue drains to 0 so it
    /// can never wait forever.
    fn acquire(&self, len: u64, cap: u64, patience: Duration) -> bool {
        let deadline = Instant::now() + patience;
        let mut bytes = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *bytes == 0 || bytes.saturating_add(len) <= cap {
                *bytes = bytes.saturating_add(len);
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            bytes = self.room.wait_timeout(bytes, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn release(&self, len: u64) {
        let mut bytes = self.bytes.lock().unwrap_or_else(|e| e.into_inner());
        *bytes = bytes.saturating_sub(len);
        self.room.notify_all();
    }

    fn queued(&self) -> u64 {
        *self.bytes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

static QUEUED_BYTES: ByteGate = ByteGate::new();
const QUEUE_CAP_LOW_RAM: u64 = 256 << 20;
const QUEUE_CAP_HIGH_RAM: u64 = 512 << 20;
const ROOM_PATIENCE: Duration = Duration::from_secs(5);

/// Dynamic writer queue cap: 512 MiB on >= 24 GiB RAM PCs (Windows reports
/// ~23 GiB on 24 GiB systems) to avoid backpressure stalls during cold compile,
/// and 256 MiB on <= 16 GiB PCs to keep commit charge bounded.
fn queue_cap_for(ram_gib: Option<u64>) -> u64 {
    if ram_gib.is_some_and(|gib| gib >= 23) {
        QUEUE_CAP_HIGH_RAM
    } else {
        QUEUE_CAP_LOW_RAM
    }
}

fn queue_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| queue_cap_for(super::make::total_ram_gib()))
}

thread_local! {
    static WAITS_FOR_ROOM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the calling background pipeline worker thread as willing to wait up to
/// [`ROOM_PATIENCE`] for room in the bounded blob writer queue. Foreground draw
/// threads do not wait and skip persisting the blob when the queue is full.
pub(crate) fn waits_for_room() {
    WAITS_FOR_ROOM.set(true);
}

fn room_patience() -> Duration {
    if WAITS_FOR_ROOM.get() { ROOM_PATIENCE } else { Duration::ZERO }
}

/// Publishes the blob for this process and, when scoped, for later runs;
/// with no folder for them, retained in process within a cap ([`retain`]).
fn keep(store: &Store, name: &str, blob: Arc<[u8]>, replace: bool) {
    keep_with(store, name, blob, replace, send);
}

fn keep_with(
    store: &Store,
    name: &str,
    blob: Arc<[u8]>,
    replace: bool,
    enqueue: impl FnOnce(Job) -> bool,
) -> bool {
    let Some(dir) = &store.entries else {
        let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut retained = store.retained.lock().unwrap_or_else(|e| e.into_inner());
        retain(&mut pending, &mut retained, name, blob, store.retained_cap);
        return true;
    };
    let len = blob.len() as u64;
    let cap = queue_cap();
    let patience = room_patience();
    if !QUEUED_BYTES.acquire(len, cap, patience) {
        if COUNTS.queue_skipped.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                queued_mb = QUEUED_BYTES.queued() >> 20,
                cap_mb = cap >> 20,
                waited_ms = patience.as_millis() as u64,
                "pipeline blobs: writer queue full; skipping disk persistence for overflow blob \
                 (skipped pipelines will compile again on the next run; said once)"
            );
        }
        return false;
    }
    let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
    let prev = pending.insert(name.to_owned(), blob.clone());
    COUNTS
        .queue_peak
        .fetch_max(COUNTS.queue.fetch_add(1, AcqRel) + 1, Relaxed);
    let sent = enqueue(Job::Entry {
        dir: dir.clone(),
        pending: store.pending.clone(),
        backend: store.backend.clone(),
        name: name.to_owned(),
        blob: blob.clone(),
        replace,
    });
    if !sent {
        match prev {
            Some(old) => {
                pending.insert(name.to_owned(), old);
            }
            None => {
                pending.remove(name);
            }
        }
        drop(pending);
        QUEUED_BYTES.release(len);
        notify_flush_if_drained(COUNTS.queue.fetch_sub(1, AcqRel));
        return false;
    }
    true
}

/// The entries given to the writer and not written yet.
pub(crate) fn queued_writes() -> u64 {
    COUNTS.queue.load(Relaxed)
}

/// The most entries given to the writer and not written yet at once, since
/// the start.
pub(crate) fn queue_peak() -> u64 {
    COUNTS.queue_peak.load(Relaxed)
}

/// Removes a completed job's blob if a later job has not replaced it.
fn forget(pending: &Pending, name: &str, blob: &Arc<[u8]>) {
    QUEUED_BYTES.release(blob.len() as u64);
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    if pending.get(name).is_some_and(|entry| Arc::ptr_eq(entry, blob)) {
        pending.remove(name);
    }
    drop(pending);
    notify_flush_if_drained(COUNTS.queue.fetch_sub(1, AcqRel));
}

fn set_writer_priority(normal: bool) {
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let priority = if normal {
            THREAD_PRIORITY_NORMAL
        } else {
            THREAD_PRIORITY_BELOW_NORMAL
        };
        let _ = SetThreadPriority(GetCurrentThread(), priority);
    }
}

/// Sends `job` to a writer shard, starting the sharded pool on first use; whether it went.
fn send(job: Job) -> bool {
    static WRITERS: OnceLock<Vec<Mutex<Sender<Job>>>> = OnceLock::new();
    let writers = WRITERS.get_or_init(|| {
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let count = writer_count(logical);
        let mut writers = Vec::with_capacity(count);
        for i in 0..count {
            let (sender, jobs) = channel::<Job>();
            let spawned = std::thread::Builder::new()
                .name(format!("larp-pipeline-blobs-{i}"))
                .spawn(move || {
                    super::make::opt_out_thread_power_throttling();
                    let mut normal = super::make::writer_normal_priority();
                    set_writer_priority(normal);
                    run_writer(
                        jobs,
                        &CREATED_WANTED,
                        || {
                            let want = super::make::writer_normal_priority();
                            if want != normal {
                                set_writer_priority(want);
                                normal = want;
                            }
                        },
                        |dir, pending, backend, name, blob, replace| {
                            write_backend(&dir, &backend, &name, &blob, replace);
                            // Drop `backend` before removing from `pending` so any
                            // waiter (e.g. test cleanup) sees zero open shard handles
                            // once `pending` drains.
                            drop(backend);
                            forget(&pending, &name, &blob);
                        },
                        || {
                            save_created_lists();
                            if MANIFEST_WANTED.swap(false, AcqRel) {
                                flush_warm_manifest();
                                say("a save of the list");
                            }
                        },
                    );
                });
            match spawned {
                Ok(_) => writers.push(Mutex::new(sender)),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        worker = i,
                        "pipeline blobs: writer thread did not start"
                    );
                }
            }
        }
        if writers.is_empty() {
            tracing::warn!("pipeline blobs: no thread to write them, pipelines are not kept");
        }
        writers
    });
    if writers.is_empty() {
        return false;
    }
    let index = match &job {
        Job::Entry { name, .. } => shard(name, writers.len()),
        Job::Created => 0,
    };
    writers[index]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .send(job)
        .is_ok()
}

fn write_backend(dir: &Path, backend: &Backend, name: &str, blob: &[u8], replace: bool) {
    match backend {
        Backend::Pak(cell) => write_pak(dir, cell, name, blob, replace),
        Backend::Legacy(disk_index) => write_indexed(dir, Some(disk_index), name, blob, replace),
    }
}

fn write_pak(dir: &Path, cell: &OnceLock<PakStore>, name: &str, blob: &[u8], replace: bool) {
    let _zone = larp_tracy::zone!("pipeline blob: write");
    let began = Instant::now();
    let pak = cell.get_or_init(|| PakStore::open(dir));
    let key = pak_key(name);
    let result = pak.append(dir, key, blob, replace);
    COUNTS.write.add(began.elapsed());
    match result {
        Ok(Some(bytes)) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add(bytes, Relaxed);
        }
        Ok(None) => {}
        Err(e) => {
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    error = %e,
                    path = %pak_shard_path(dir, pak_shard_index(&key)).display(),
                    "pipeline blobs: an entry was not written to .pak shard"
                );
            }
        }
    }
}

/// Writes the entry named `name` to a unique temporary path beside it, then
/// renames it over the target when whole (legacy per-file layout for Wine).
#[cfg(test)]
fn write(dir: &Path, name: &str, blob: &[u8], replace: bool) {
    write_indexed(dir, None, name, blob, replace);
}

fn write_indexed(
    dir: &Path,
    disk_index: Option<&OnceLock<DiskIndex>>,
    name: &str,
    blob: &[u8],
    replace: bool,
) {
    let _zone = larp_tracy::zone!("pipeline blob: write");
    let path = path_of(dir, name);
    let key = parse_hex::<16>(name);
    if !replace && std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64) {
        if let (Some(index), Some(key)) = (disk_index.and_then(OnceLock::get), key) {
            index.insert(key);
        }
        return;
    }
    let began = Instant::now();
    let seq = TMP_SEQ.fetch_add(1, Relaxed);
    let tmp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut file = if let Some(parent) = path.parent() {
            ensure_parent_dir(parent)?;
            match std::fs::File::create(&tmp) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    created_dirs()
                        .write()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(parent);
                    ensure_parent_dir(parent)?;
                    std::fs::File::create(&tmp)?
                }
                result => result?,
            }
        } else {
            std::fs::File::create(&tmp)?
        };
        use std::io::Write;
        thread_local! {
            static WRITE_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        WRITE_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            buf.clear();
            buf.reserve(HEADER + blob.len());
            buf.extend_from_slice(&header(blob));
            buf.extend_from_slice(blob);
            let result = file.write_all(&buf);
            buf.clear();
            if buf.capacity() > (4 << 20) {
                buf.shrink_to(1 << 20);
            }
            result
        })?;
        drop(file);
        std::fs::rename(&tmp, &path)
    })();
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            if let (Some(index), Some(key)) = (disk_index.and_then(OnceLock::get), key) {
                index.insert(key);
            }
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + blob.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline blobs: an entry was not written");
            }
        }
    }
}

const SAVE_DEBOUNCE_MS: u64 = 20_000;
const LIGHTWEIGHT_SAVE_DEBOUNCE_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SavePlan {
    None,
    /// Fast 2 s append for `drawn-pipelines.txt` / `quad-pipelines.txt` only
    /// (skips full `warm-manifest-v1.bin` rewrite + `sync_data`).
    Lightweight,
    /// Full 20 s save: appends creations + flushes `warm-manifest-v1.bin`.
    Full,
}

fn plan_save_soon(
    now: u64,
    last_full: u64,
    last_light: u64,
    lightweight: bool,
    waiting: bool,
    written_changed: bool,
) -> SavePlan {
    let full_due = now >= last_full.saturating_add(SAVE_DEBOUNCE_MS);
    if full_due && (lightweight || waiting || written_changed) {
        return SavePlan::Full;
    }
    if lightweight && now >= last_light.saturating_add(LIGHTWEIGHT_SAVE_DEBOUNCE_MS) {
        return SavePlan::Lightweight;
    }
    SavePlan::None
}

/// Called once a second by the host's sweep: at most every 20 s for heavy
/// creations/blobs and full `warm-manifest-v1.bin` flush, or every 2 s for
/// lightweight `drawn-pipelines.txt` / `quad-pipelines.txt` appends (without
/// rewriting the warm manifest) so normal exits don't lose recent drawn history.
pub(crate) fn save_soon() {
    static LAST_FULL: AtomicU64 = AtomicU64::new(0);
    static LAST_LIGHT: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let lightweight = super::created::waiting_lightweight() || super::make::waiting_dispatched_compute();
    let written = COUNTS.written.load(Relaxed);
    let plan = plan_save_soon(
        now,
        LAST_FULL.load(Relaxed),
        LAST_LIGHT.load(Relaxed),
        lightweight,
        super::created::waiting(),
        WRITTEN.load(Relaxed) != written,
    );
    match plan {
        SavePlan::None => return,
        SavePlan::Lightweight => {
            LAST_LIGHT.store(now, Relaxed);
        }
        SavePlan::Full => {
            LAST_FULL.store(now, Relaxed);
            LAST_LIGHT.store(now, Relaxed);
            WRITTEN.store(written, Relaxed);
            MANIFEST_WANTED.store(true, Release);
        }
    }
    // Flag ensures the next busy writer saves ahead of queued entries;
    // the job wakes shard 0 if all writers are idle.
    CREATED_WANTED.store(true, Release);
    send(Job::Created);
}

/// At the end (`end_title`): waits up to 2 s for the
/// writers' queues to drain, then says the counts.
pub(crate) fn end() {
    let (lock, done) = &FLUSH;
    let held = lock.lock().unwrap_or_else(|e| e.into_inner());
    drop(
        done.wait_timeout_while(held, Duration::from_secs(2), |_| {
            COUNTS.queue.load(Acquire) > 0
        })
        .unwrap_or_else(|e| e.into_inner()),
    );
    let _ = crate::shader_cache::flush_pending(Duration::from_secs(2));
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS.iter().zip(timed).map(|(kind, t)| format!("{kind} {}", t.text())).collect::<Vec<_>>().join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        queue_skipped = COUNTS.queue_skipped.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}
