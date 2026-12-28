//! Disposable v1 Browse records. Directory descriptors anchor Linux cache I/O.
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(target_os = "linux")]
use std::{
    os::fd::AsRawFd,
    path::Component,
    sync::{Arc, Mutex, OnceLock},
};
use visualysium_core::{CancelToken, ResourceLimits};
use visualysium_formats::{
    cache_path_digest, decode_thumbnail_jpeg, encode_thumbnail_jpeg, Srgb8Fit, ThumbnailSrgb8,
};

const HEADER: usize = 88;
pub(crate) const PIPELINE: u32 = 1;
const DETAIL: usize = 1024;
const MAX_BYTES: u64 = 256 << 20;
const MAX_FILES: usize = 100_000;
static TEMP: AtomicU64 = AtomicU64::new(0);
static WRITES: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);
static EVICTING: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
static CURRENT_UID: OnceLock<Option<u32>> = OnceLock::new();

#[cfg(target_os = "linux")]
struct DirCache {
    root_path: PathBuf,
    root_fd: Arc<File>,
    shards: [Option<Arc<File>>; 256],
}

#[cfg(target_os = "linux")]
static DIR_CACHE: Mutex<Option<DirCache>> = Mutex::new(None);

#[cfg(target_os = "linux")]
type ShardHandle = Arc<File>;
#[cfg(not(target_os = "linux"))]
type ShardHandle = PathBuf;

#[derive(Clone, Copy)]
pub(super) struct Stamp {
    pub modified: i64,
    pub size: u64,
}

impl Stamp {
    pub fn new(modified: SystemTime, size: u64) -> Option<Self> {
        let nanos = match modified.duration_since(UNIX_EPOCH) {
            Ok(value) => i128::try_from(value.as_nanos()).ok()?,
            Err(error) => -i128::try_from(error.duration().as_nanos()).ok()?,
        };
        Some(Self {
            modified: nanos.try_into().ok()?,
            size,
        })
    }
}

fn root_path() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("VISUALYSIUM_THUMB_CACHE_DIR").or_else(|| {
        #[cfg(unix)]
        let base = absolute("XDG_CACHE_HOME").or_else(|| Some(absolute("HOME")?.join(".cache")))?;
        #[cfg(not(unix))]
        let base = absolute("XDG_CACHE_HOME").unwrap_or_else(gtk::glib::user_cache_dir);
        Some(base.join("visualysium/thumbnails/v1"))
    })
}

#[cfg(target_os = "linux")]
fn dir_at(path: &Path, create: bool) -> io::Result<File> {
    let open = || {
        OpenOptions::new()
            .read(true)
            .custom_flags(0o400000 | 0o200000)
            .open(path)
    };
    match open() {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match DirBuilder::new().mode(0o700).create(path) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            open()
        }
        result => result,
    }
}

#[cfg(target_os = "linux")]
fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "linux")]
fn current_uid() -> Option<u32> {
    *CURRENT_UID.get_or_init(|| fs::metadata("/proc/self").ok().map(|meta| meta.uid()))
}

#[cfg(target_os = "linux")]
fn private(dir: File) -> Option<File> {
    let meta = dir.metadata().ok()?;
    let user = current_uid()?;
    (meta.uid() == user && meta.mode() & 0o077 == 0).then_some(dir)
}

#[cfg(target_os = "linux")]
fn open_root(root: &Path, create: bool) -> Option<File> {
    let mut components = root.components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut dir = dir_at(Path::new("/"), false).ok()?;
    for component in components {
        let Component::Normal(name) = component else {
            return None;
        };
        dir = dir_at(&fd_path(&dir).join(name), create).ok()?;
    }
    private(dir)
}

#[cfg(not(target_os = "linux"))]
fn ensure_cache_dir(path: &Path, create: bool) -> Option<PathBuf> {
    if create {
        let mut builder = DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(path).ok()?;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    #[cfg(unix)]
    if meta.mode() & 0o077 != 0 {
        return None;
    }
    Some(path.to_path_buf())
}

fn shard_base_path(dir: &ShardHandle) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        fd_path(dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        dir.clone()
    }
}

fn open_cache_read(dir: &ShardHandle, name: &str) -> io::Result<File> {
    let path = shard_base_path(dir).join(name);
    #[cfg(target_os = "linux")]
    {
        OpenOptions::new()
            .read(true)
            .custom_flags(0o400000 | 0o4000)
            .open(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        if fs::symlink_metadata(&path)?.file_type().is_symlink() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "symlink"));
        }
        OpenOptions::new().read(true).open(path)
    }
}

fn create_cache_temp(temp: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(temp)
}

#[derive(Clone)]
pub(super) struct Cache {
    root: PathBuf,
    digest: [u8; 32],
    name: String,
}

enum WriterMsg {
    Write {
        cache: Cache,
        stamp: Stamp,
        edge: u32,
        source_dimensions: [u32; 2],
        dimensions: [u32; 2],
        detail: String,
        rgba: Vec<u8>,
    },
    Flush(std::sync::mpsc::SyncSender<()>),
}

fn writer_channel() -> &'static std::sync::mpsc::SyncSender<WriterMsg> {
    static WRITER: std::sync::OnceLock<std::sync::mpsc::SyncSender<WriterMsg>> =
        std::sync::OnceLock::new();
    WRITER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<WriterMsg>(256);
        let _ = std::thread::Builder::new()
            .name("visualysium-thumb-writer".into())
            .spawn(move || {
                let limits = ResourceLimits::default();
                let cancel = CancelToken::default();
                while let Ok(msg) = rx.recv() {
                    match msg {
                        WriterMsg::Write {
                            cache,
                            stamp,
                            edge,
                            source_dimensions,
                            dimensions,
                            detail,
                            rgba,
                        } => {
                            cache.write_raw(
                                stamp,
                                edge,
                                source_dimensions,
                                dimensions,
                                &detail,
                                &rgba,
                                &limits,
                                &cancel,
                                || true,
                            );
                        }
                        WriterMsg::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                }
            });
        tx
    })
}

pub(crate) fn flush_writes() {
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    if writer_channel().send(WriterMsg::Flush(done_tx)).is_ok() {
        let _ = done_rx.recv_timeout(Duration::from_millis(500));
    }
}

impl Cache {
    pub fn new(canonical: &Path) -> Option<Self> {
        Some(Self::at(root_path()?, canonical))
    }

    fn at(root: PathBuf, canonical: &Path) -> Self {
        let digest = cache_path_digest(canonical.as_os_str().as_encoded_bytes());
        let name = digest
            .iter()
            .fold(String::with_capacity(68), |mut hex, byte| {
                use std::fmt::Write;
                let _ = write!(hex, "{byte:02x}");
                hex
            })
            + ".vyt";
        Self { root, digest, name }
    }

    #[cfg(target_os = "linux")]
    fn shard(&self, create: bool) -> Option<ShardHandle> {
        let shard_idx = self.digest[0] as usize;
        // Fast path: reuse verified root and shard dirfds keyed by `root_path`
        // so thumbnail bursts avoid walking `/` -> shard + `stat("/proc/self")`
        // on every lookup while keeping test cache dirs isolated.
        let cached_root = {
            let guard = DIR_CACHE.lock().ok()?;
            match guard.as_ref() {
                Some(cache) if cache.root_path == self.root => {
                    if let Some(shard) = &cache.shards[shard_idx] {
                        return Some(shard.clone());
                    }
                    Some(cache.root_fd.clone())
                }
                _ => None,
            }
        };
        let root_fd = match cached_root {
            Some(fd) => fd,
            None => {
                let opened = Arc::new(open_root(&self.root, create)?);
                if let Ok(mut guard) = DIR_CACHE.lock() {
                    if guard
                        .as_ref()
                        .is_none_or(|cache| cache.root_path != self.root)
                    {
                        *guard = Some(DirCache {
                            root_path: self.root.clone(),
                            root_fd: opened.clone(),
                            shards: std::array::from_fn(|_| None),
                        });
                    }
                }
                opened
            }
        };
        let shard_fd = Arc::new(private(
            dir_at(&fd_path(&root_fd).join(&self.name[..2]), create).ok()?,
        )?);
        if let Ok(mut guard) = DIR_CACHE.lock() {
            if let Some(cache) = guard.as_mut().filter(|c| c.root_path == self.root) {
                cache.shards[shard_idx] = Some(shard_fd.clone());
            }
        }
        Some(shard_fd)
    }

    #[cfg(not(target_os = "linux"))]
    fn shard(&self, create: bool) -> Option<ShardHandle> {
        let root = ensure_cache_dir(&self.root, create)?;
        ensure_cache_dir(&root.join(&self.name[..2]), create)
    }

    pub fn read(
        &self,
        stamp: Stamp,
        edge: u32,
        limits: &ResourceLimits,
        cancel: &CancelToken,
    ) -> Option<ThumbnailSrgb8> {
        if WRITES.load(Relaxed) > 0 {
            self.schedule(false);
        }
        let dir = self.shard(false)?;
        let mut file = open_cache_read(&dir, &self.name).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        let mut header = [0; HEADER];
        file.read_exact(&mut header).ok()?;
        let number = |at| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        if header[..6] != *b"VYTH\x01\0"
            || header[7] != 0
            || number(8) != PIPELINE
            || number(12) != edge
            || header[16..24] != stamp.modified.to_le_bytes()
            || header[24..32] != stamp.size.to_le_bytes()
            || header[56..] != self.digest
        {
            return None;
        }
        let source_dimensions = [number(32), number(36)];
        let dimensions = [number(40), number(44)];
        let pixel_bytes = geometry(source_dimensions, dimensions, edge, limits)?;
        let detail_len = number(48) as usize;
        let payload_len = number(52) as usize;
        if detail_len > DETAIL
            || meta.len() != (HEADER + detail_len) as u64 + payload_len as u64
            || !match header[6] {
                1 => (1..=pixel_bytes + 65_536).contains(&payload_len),
                2 => payload_len == pixel_bytes,
                _ => false,
            }
        {
            return None;
        }
        let mut detail = vec![0; detail_len];
        file.read_exact(&mut detail).ok()?;
        let detail = String::from_utf8(detail).ok()?;
        cancel.check().ok()?;
        let pixels = if header[6] == 1 {
            let _charge = limits.resources().scratch.reserve(payload_len).ok()?;
            let mut jpeg = vec![0; payload_len];
            file.read_exact(&mut jpeg).ok()?;
            if !jpeg.ends_with(&[0xff, 0xd9]) {
                return None;
            }
            decode_thumbnail_jpeg(&jpeg, dimensions, limits, cancel).ok()?
        } else {
            let reservation = limits.resources().ui.reserve(pixel_bytes).ok()?;
            let mut rgba = vec![0; pixel_bytes];
            file.read_exact(&mut rgba).ok()?;
            if !rgba.chunks_exact(4).any(|p| p[3] < 255)
                || rgba
                    .chunks_exact(4)
                    .any(|p| p[..3].iter().any(|c| *c > p[3]))
            {
                return None;
            }
            Srgb8Fit {
                dimensions,
                rgba,
                reservation,
            }
        };
        if file.read(&mut [0]).ok()? != 0 {
            return None;
        }
        cancel.check().ok()?;
        Some(ThumbnailSrgb8 {
            pixels,
            source_dimensions,
            detail,
        })
    }

    #[cfg(test)]
    pub fn write(
        &self,
        stamp: Stamp,
        edge: u32,
        image: &ThumbnailSrgb8,
        limits: &ResourceLimits,
        cancel: &CancelToken,
        valid: impl FnOnce() -> bool,
    ) {
        self.write_raw(
            stamp,
            edge,
            image.source_dimensions,
            image.pixels.dimensions,
            &image.detail,
            &image.pixels.rgba,
            limits,
            cancel,
            valid,
        );
    }

    pub fn write_async(
        &self,
        stamp: Stamp,
        edge: u32,
        source_dimensions: [u32; 2],
        dimensions: [u32; 2],
        detail: String,
        rgba: Vec<u8>,
    ) {
        if detail.len() > DETAIL {
            return;
        }
        let _ = writer_channel().try_send(WriterMsg::Write {
            cache: self.clone(),
            stamp,
            edge,
            source_dimensions,
            dimensions,
            detail,
            rgba,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn write_raw(
        &self,
        stamp: Stamp,
        edge: u32,
        source_dimensions: [u32; 2],
        dimensions: [u32; 2],
        detail: &str,
        rgba: &[u8],
        limits: &ResourceLimits,
        cancel: &CancelToken,
        valid: impl FnOnce() -> bool,
    ) {
        if detail.len() > DETAIL
            || cancel.check().is_err()
            || geometry(source_dimensions, dimensions, edge, limits) != Some(rgba.len())
        {
            return;
        }
        let Some(dir) = self.shard(true) else { return };
        let opaque = rgba.chunks_exact(4).all(|p| p[3] == 255);
        let jpeg;
        let payload = if opaque {
            let Ok(encoded) = encode_thumbnail_jpeg(rgba, dimensions, limits, cancel) else {
                return;
            };
            jpeg = encoded;
            jpeg.as_ref()
        } else {
            rgba
        };
        let detail_len = detail.len();
        let mut header = [0; HEADER];
        header[..6].copy_from_slice(b"VYTH\x01\0");
        header[6] = if opaque { 1 } else { 2 };
        for (at, value) in [
            (8, PIPELINE),
            (12, edge),
            (32, source_dimensions[0]),
            (36, source_dimensions[1]),
            (40, dimensions[0]),
            (44, dimensions[1]),
            (48, detail_len as u32),
            (52, payload.len() as u32),
        ] {
            header[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        header[16..24].copy_from_slice(&stamp.modified.to_le_bytes());
        header[24..32].copy_from_slice(&stamp.size.to_le_bytes());
        header[56..].copy_from_slice(&self.digest);
        let base = shard_base_path(&dir);
        let sequence = TEMP.fetch_add(1, Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = base.join(format!(
            ".vyt-{:08x}-{sequence:016x}-{nonce:032x}.tmp",
            std::process::id()
        ));
        let Ok(mut file) = create_cache_temp(&temp) else {
            return;
        };
        let written = file
            .write_all(&header)
            .and_then(|()| file.write_all(&detail.as_bytes()[..detail_len]))
            .and_then(|()| file.write_all(payload));
        drop(file);
        if written.is_ok()
            && valid()
            && cancel.check().is_ok()
            && fs::rename(&temp, base.join(&self.name)).is_ok()
        {
            self.schedule(true);
        } else {
            let _ = fs::remove_file(temp);
        }
    }

    fn schedule(&self, wrote: bool) {
        if wrote {
            WRITES.fetch_add(1, Relaxed);
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let last = LAST.load(Relaxed);
        if (last != 0 && (now.saturating_sub(last) < 60 || WRITES.load(Relaxed) < 128))
            || EVICTING.swap(true, Relaxed)
        {
            return;
        }
        let root = self.root.clone();
        if std::thread::Builder::new()
            .name("visualysium-thumb-evict".into())
            .spawn(move || {
                LAST.store(now, Relaxed);
                WRITES.swap(0, Relaxed);
                evict_root(&root, MAX_FILES, MAX_BYTES);
                EVICTING.store(false, Relaxed);
            })
            .is_err()
        {
            EVICTING.store(false, Relaxed);
        }
    }
}

fn geometry(
    source: [u32; 2],
    thumb: [u32; 2],
    edge: u32,
    limits: &ResourceLimits,
) -> Option<usize> {
    limits.image_bytes(source[0], source[1], 1, 1).ok()?;
    if !(1..=2560).contains(&edge)
        || thumb[0] > edge.min(source[0])
        || thumb[1] > edge.min(source[1])
    {
        return None;
    }
    limits.image_bytes(thumb[0], thumb[1], 4, 1).ok()
}

fn evict_root(root: &Path, max_files: usize, max_bytes: u64) {
    #[cfg(target_os = "linux")]
    if let Some(dir) = open_root(root, false) {
        evict(&dir, max_files, max_bytes);
    }
    #[cfg(not(target_os = "linux"))]
    if let Some(dir) = ensure_cache_dir(root, false) {
        evict_path(&dir, max_files, max_bytes);
    }
}

#[cfg(target_os = "linux")]
fn evict(root: &File, max_files: usize, max_bytes: u64) {
    let mut newest = BTreeSet::new();
    let mut bytes = 0u64;
    let now = SystemTime::now();
    let mut shards = Vec::with_capacity(256);
    for index in 0..256 {
        let shard_name = format!("{index:02x}");
        let Some(dir) = dir_at(&fd_path(root).join(&shard_name), false)
            .ok()
            .and_then(private)
        else {
            continue;
        };
        let path = fd_path(&dir);
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        let shard = shards.len();
        shards.push(dir);
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(path.join(&name)) else {
                continue;
            };
            let Ok(time) = meta.modified() else { continue };
            if !meta.is_file() {
                continue;
            }
            let id = identity(&meta);
            if name.len() == 68
                && name.starts_with(&shard_name)
                && name.strip_suffix(".vyt").is_some_and(hex)
            {
                if newest.insert((time, name, shard, id)) {
                    bytes = bytes.saturating_add(meta.len());
                }
                while newest.len() > max_files || bytes > max_bytes {
                    let (_, name, shard, id) = newest.pop_first().expect("over budget");
                    remove_matching(&fd_path(&shards[shard]).join(name), id);
                    bytes -= id.2;
                }
            } else if crash_temp(&name)
                && now
                    .duration_since(time)
                    .is_ok_and(|age| age > Duration::from_secs(86_400))
            {
                remove_matching(&path.join(name), id);
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn evict_path(root: &Path, max_files: usize, max_bytes: u64) {
    let mut newest = BTreeSet::new();
    let mut bytes = 0u64;
    let now = SystemTime::now();
    let mut shards = Vec::with_capacity(256);
    for index in 0..256 {
        let shard_name = format!("{index:02x}");
        let Some(path) = ensure_cache_dir(&root.join(&shard_name), false) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        let shard = shards.len();
        shards.push(path.clone());
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(path.join(&name)) else {
                continue;
            };
            let Ok(time) = meta.modified() else { continue };
            if !meta.is_file() {
                continue;
            }
            let id = identity(&meta);
            if name.len() == 68
                && name.starts_with(&shard_name)
                && name.strip_suffix(".vyt").is_some_and(hex)
            {
                if newest.insert((time, name, shard, id)) {
                    bytes = bytes.saturating_add(meta.len());
                }
                while newest.len() > max_files || bytes > max_bytes {
                    let (_, name, shard, id) = newest.pop_first().expect("over budget");
                    remove_matching(&shards[shard].join(name), id);
                    bytes -= id.2;
                }
            } else if crash_temp(&name)
                && now
                    .duration_since(time)
                    .is_ok_and(|age| age > Duration::from_secs(86_400))
            {
                remove_matching(&path.join(name), id);
            }
        }
    }
}

fn hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn crash_temp(name: &str) -> bool {
    let Some(fields) = name
        .strip_prefix(".vyt-")
        .and_then(|s| s.strip_suffix(".tmp"))
    else {
        return false;
    };
    let mut parts = fields.split('-');
    [8, 16, 32]
        .into_iter()
        .all(|len| parts.next().is_some_and(|s| s.len() == len && hex(s)))
        && parts.next().is_none()
}

type Identity = (u64, u64, u64, i64, i64);

fn identity(meta: &Metadata) -> Identity {
    #[cfg(unix)]
    {
        (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
        )
    }
    #[cfg(not(unix))]
    {
        let (secs, nanos) = meta
            .modified()
            .ok()
            .map(|time| match time.duration_since(UNIX_EPOCH) {
                Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
                Err(e) => {
                    let d = e.duration();
                    (-(d.as_secs() as i64), -(d.subsec_nanos() as i64))
                }
            })
            .unwrap_or((0, 0));
        (0, 0, meta.len(), secs, nanos)
    }
}

fn remove_matching(path: &Path, observed: Identity) {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && identity(&meta) == observed) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    struct TestRoot(PathBuf);
    impl TestRoot {
        fn new() -> Self {
            let mut builder = DirBuilder::new();
            let root = std::env::temp_dir().join(format!(
                "vlys-thumb-test-{}-{}",
                std::process::id(),
                TEMP.fetch_add(1, Relaxed)
            ));
            builder.mode(0o700).create(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn image(pixel: [u8; 4], limits: &ResourceLimits) -> ThumbnailSrgb8 {
        ThumbnailSrgb8 {
            pixels: Srgb8Fit {
                dimensions: [2, 2],
                rgba: pixel.repeat(4),
                reservation: limits.resources().ui.reserve(16).unwrap(),
            },
            source_dimensions: [4, 4],
            detail: "test".into(),
        }
    }

    #[test]
    fn golden_v1_round_trip_rejects_wrong_stamp_edge_version_and_corruption() {
        let root = TestRoot::new();
        let cache = Cache::at(root.0.clone(), Path::new("/p"));
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let stamp = Stamp {
            modified: -2,
            size: 100,
        };
        let translucent = image([4, 3, 2, 10], &limits);
        assert!(cache.read(stamp, 2, &limits, &cancel).is_none());
        cache.write(stamp, 2, &translucent, &limits, &cancel, || true);
        let path = root.0.join(&cache.name[..2]).join(&cache.name);
        let record = fs::read(&path).unwrap();
        assert_eq!(&record[..56], b"VYTH\x01\0\x02\0\x01\0\0\0\x02\0\0\0\xfe\xff\xff\xff\xff\xff\xff\xff\x64\0\0\0\0\0\0\0\x04\0\0\0\x04\0\0\0\x02\0\0\0\x02\0\0\0\x04\0\0\0\x10\0\0\0");
        assert_eq!(&record[56..88], &cache.digest);
        assert_eq!(
            &record[88..],
            b"test\x04\x03\x02\x0a\x04\x03\x02\x0a\x04\x03\x02\x0a\x04\x03\x02\x0a"
        );
        let hit = cache.read(stamp, 2, &limits, &cancel).unwrap();
        assert_eq!(hit.detail, "test");
        assert_eq!(hit.source_dimensions, [4, 4]);
        assert_eq!(hit.pixels.rgba, translucent.pixels.rgba);
        for (stamp, edge) in [
            (
                Stamp {
                    modified: -1,
                    ..stamp
                },
                2,
            ),
            (Stamp { size: 101, ..stamp }, 2),
            (stamp, 3),
        ] {
            assert!(cache.read(stamp, edge, &limits, &cancel).is_none());
        }
        let mut invalid = record.clone();
        invalid[8] = 2;
        fs::write(&path, invalid).unwrap();
        assert!(cache.read(stamp, 2, &limits, &cancel).is_none());
        fs::write(&path, &record[..record.len() - 1]).unwrap();
        assert!(cache.read(stamp, 2, &limits, &cancel).is_none());
        let opaque = image([100, 100, 100, 255], &limits);
        cache.write(stamp, 2, &opaque, &limits, &cancel, || true);
        let jpeg = fs::read(&path).unwrap();
        assert_eq!(jpeg[6], 1);
        assert_eq!(&jpeg[92..94], &[0xff, 0xd8]);
        assert_eq!(
            cache.read(stamp, 2, &limits, &cancel).unwrap().pixels.rgba,
            opaque.pixels.rgba
        );
    }

    #[test]
    fn reader_sees_old_record_until_atomic_commit_and_cancel_keeps_it() {
        let root = TestRoot::new();
        let cache = Cache::at(root.0.clone(), Path::new("/p"));
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let stamp = Stamp {
            modified: 2,
            size: 100,
        };
        let first = image([1, 1, 1, 2], &limits);
        let second = image([2, 2, 2, 3], &limits);
        cache.write(stamp, 2, &first, &limits, &cancel, || true);
        std::thread::scope(|scope| {
            let (staged, ready) = std::sync::mpsc::channel();
            let (commit, gate) = std::sync::mpsc::channel();
            scope.spawn(|| {
                cache.write(stamp, 2, &second, &limits, &cancel, move || {
                    staged.send(()).unwrap();
                    gate.recv().unwrap()
                })
            });
            ready.recv().unwrap();
            assert_eq!(
                cache.read(stamp, 2, &limits, &cancel).unwrap().pixels.rgba,
                first.pixels.rgba
            );
            commit.send(true).unwrap();
        });
        cache.write(stamp, 2, &first, &limits, &cancel, || false);
        assert_eq!(
            cache.read(stamp, 2, &limits, &cancel).unwrap().pixels.rgba,
            second.pixels.rgba
        );
        assert_eq!(
            fs::read_dir(root.0.join(&cache.name[..2])).unwrap().count(),
            1
        );
    }

    #[test]
    fn eviction_converges_and_ignores_unsafe_names_and_live_temps() {
        use std::os::unix::fs::symlink;
        let root = TestRoot::new();
        let dir = open_root(&root.0, false).unwrap();
        let shard = root.0.join("00");
        dir_at(&shard, true).unwrap();
        let names = (0..4)
            .map(|seq| shard.join(format!("{seq:064x}.vyt")))
            .collect::<Vec<_>>();
        for (seq, name) in names.iter().enumerate() {
            let file = File::create(name).unwrap();
            file.set_len(4).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seq as u64 + 1))
                .unwrap();
        }
        let crash = shard.join(format!(".vyt-{:08x}-{:016x}-{:032x}.tmp", 1, 1, 1));
        let live = shard.join(format!(".vyt-{:08x}-{:016x}-{:032x}.tmp", 2, 2, 2));
        File::create(&crash)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        File::create(&live).unwrap();
        let foreign = shard.join("foreign.tmp");
        File::create(&foreign)
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        let linked = shard.join(format!("{:064x}.vyt", 5));
        symlink(&foreign, &linked).unwrap();
        evict(&dir, 3, 8);
        assert!(!names[0].exists() && !names[1].exists());
        assert!(names[2].exists() && names[3].exists());
        evict(&dir, 1, 8);
        assert!(!names[2].exists() && names[3].exists());
        assert!(!crash.exists() && live.exists() && foreign.exists() && linked.is_symlink());
        symlink(&shard, root.0.join("01")).unwrap();
        assert!(dir_at(&root.0.join("01"), false).is_err());
        assert!(open_root(&root.0.join("01"), true).is_none());
    }

    #[test]
    fn cached_dirfds_stay_isolated_across_distinct_roots() {
        let root_a = TestRoot::new();
        let root_b = TestRoot::new();
        let limits = ResourceLimits::default();
        let cancel = CancelToken::default();
        let stamp = Stamp {
            modified: 42,
            size: 128,
        };
        let cache_a = Cache::at(root_a.0.clone(), Path::new("/same/photo.jpg"));
        let cache_b = Cache::at(root_b.0.clone(), Path::new("/same/photo.jpg"));
        cache_a.write(
            stamp,
            2,
            &image([10, 20, 30, 128], &limits),
            &limits,
            &cancel,
            || true,
        );
        assert!(cache_b.read(stamp, 2, &limits, &cancel).is_none());
        cache_b.write(
            stamp,
            2,
            &image([100, 80, 60, 128], &limits),
            &limits,
            &cancel,
            || true,
        );
        let hit_a = cache_a.read(stamp, 2, &limits, &cancel).unwrap();
        let hit_b = cache_b.read(stamp, 2, &limits, &cancel).unwrap();
        assert_eq!(&hit_a.pixels.rgba[..4], &[10, 20, 30, 128]);
        assert_eq!(&hit_b.pixels.rgba[..4], &[100, 80, 60, 128]);
    }
}
