use crate::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Cursor, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
pub trait ReadSeekSend: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeekSend for T {}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum BlobKind {
    Original,
    LinearPixels,
    State,
}
impl BlobKind {
    fn hash(self, bytes: &[u8]) -> Result<ContentHash, CoreError> {
        match self {
            Self::Original => Ok(ContentHash::digest(b"original-v1", bytes)),
            Self::State => Ok(ContentHash::digest(b"state-page-v1", bytes)),
            Self::LinearPixels => {
                crate::document::validate_tile_bytes(bytes)?;
                Ok(ContentHash::bytes(bytes))
            }
        }
    }
}
#[derive(Clone)]
pub struct BlobLease {
    inner: Arc<LeaseInner>,
}
struct LeaseInner {
    roots: Vec<ContentHash>,
    store: Arc<Mutex<StoreState>>,
    _reservation: limits::Reservation,
}
impl BlobLease {
    pub fn roots(&self) -> &[ContentHash] {
        &self.inner.roots
    }
}
impl Drop for LeaseInner {
    fn drop(&mut self) {
        if let Ok(mut s) = self.store.lock() {
            for h in &self.roots {
                if let Some(n) = s.pins.get_mut(h) {
                    *n -= 1;
                    if *n == 0 {
                        s.pins.remove(h);
                    }
                }
            }
        }
    }
}
pub trait BlobStore: Send + Sync {
    fn resources(&self) -> crate::limits::Resources;
    fn shared(&self) -> Arc<dyn BlobStore>;
    fn put(
        &self,
        kind: BlobKind,
        input: &mut dyn Read,
        limit: u64,
        cancel: &CancelToken,
    ) -> Result<ContentHash, CoreError>;
    fn open(&self, hash: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError>;
    fn pin(&self, roots: &[ContentHash]) -> Result<BlobLease, CoreError>;
}
struct Entry {
    _bookkeeping: limits::Reservation,
    kind: BlobKind,
    reservation: Option<crate::limits::Reservation>,
    bytes: Option<Arc<[u8]>>,
    path: Option<PathBuf>,
    length: usize,
    checksum: [u8; 32],
    last: u64,
}
struct StoreState {
    resources: crate::limits::Resources,
    entries: BTreeMap<ContentHash, Entry>,
    pins: BTreeMap<ContentHash, usize>,
    resident: usize,
    resident_limit: usize,
    spill: usize,
    spill_limit: usize,
    index_bytes: usize,
    uncertain: bool,
    directory: Option<PathBuf>,
    clock: u64,
}
/// Bounded store. Authoritative entries are only dropped by explicit reachability collection.
#[derive(Clone)]
pub struct MemoryBlobStore(Arc<Mutex<StoreState>>);

// Private mutable, ephemeral pages. Managed stores use arithmetic file offsets
// and two resident pages, independent of the logical canvas size.
const WORK_PAGE: usize = 65536;
struct WorkPage {
    bytes: Vec<u8>,
    dirty: bool,
    _cpu: limits::Reservation,
    _scratch: limits::Reservation,
}
pub(crate) struct ScratchPages {
    store: MemoryBlobStore,
    file: Option<File>,
    #[cfg(not(unix))]
    scratch_path: Option<PathBuf>,
    pages: BTreeMap<usize, WorkPage>,
    length: usize,
    maximum: usize,
    _metadata: limits::Reservation,
}

#[cfg(target_os = "linux")]
fn open_scratch_file(dir: &Path) -> Result<(File, Option<PathBuf>), CoreError> {
    // No directory entry exists, even if the process dies before Drop.
    // The handle owns reclamation; the store still owns quota admission.
    rustix::fs::open(
        dir,
        rustix::fs::OFlags::TMPFILE
            | rustix::fs::OFlags::RDWR
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::EXCL,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .map(|fd| (File::from(fd), None))
    .map_err(|e| io_error(e.into()))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn open_scratch_file(dir: &Path) -> Result<(File, Option<PathBuf>), CoreError> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(format!(".scratch-{}", uuid::Uuid::new_v4()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(io_error)?;
    let _ = std::fs::remove_file(&path);
    Ok((file, None))
}

#[cfg(not(unix))]
fn open_scratch_file(dir: &Path) -> Result<(File, Option<PathBuf>), CoreError> {
    let path = dir.join(format!(".scratch-{}", uuid::Uuid::new_v4()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(io_error)?;
    Ok((file, Some(path)))
}

impl MemoryBlobStore {
    pub(crate) fn scratch_pages(&self, maximum: usize) -> Result<ScratchPages, CoreError> {
        let maximum = maximum
            .checked_add(WORK_PAGE - 1)
            .ok_or(CoreError::SizeOverflow)?
            / WORK_PAGE
            * WORK_PAGE;
        let s = self
            .0
            .lock()
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        ensure_certain(&s)?;
        let metadata = s.resources.cpu.reserve(2048)?;
        let opened = s
            .directory
            .as_ref()
            .map(|dir| open_scratch_file(dir))
            .transpose()?;
        let (file, scratch_path) = match opened {
            Some((file, path)) => (Some(file), path),
            None => (None, None),
        };
        #[cfg(unix)]
        let _ = scratch_path;
        Ok(ScratchPages {
            store: self.clone(),
            file,
            #[cfg(not(unix))]
            scratch_path,
            pages: BTreeMap::new(),
            length: 0,
            maximum,
            _metadata: metadata,
        })
    }
}
impl ScratchPages {
    fn page(&mut self, index: usize, cancel: &CancelToken) -> Result<&mut WorkPage, CoreError> {
        cancel.check()?;
        let end = index
            .checked_add(1)
            .and_then(|n| n.checked_mul(WORK_PAGE))
            .ok_or(CoreError::SizeOverflow)?;
        if end > self.maximum {
            return Err(CoreError::SizeOverflow);
        }
        if !self.pages.contains_key(&index) {
            if let (Some(f), 2) = (&mut self.file, self.pages.len()) {
                let old = *self.pages.keys().next().expect("cached page");
                let page = self.pages.get(&old).expect("cached page");
                if page.dirty {
                    f.seek(std::io::SeekFrom::Start((old * WORK_PAGE) as u64))
                        .map_err(io_error)?;
                    f.write_all(&page.bytes).map_err(io_error)?;
                }
                self.pages.remove(&old);
                self.store.0.lock().expect("store").resident -= WORK_PAGE;
            }
            let mut s = self
                .store
                .0
                .lock()
                .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
            ensure_certain(&s)?;
            MemoryBlobStore::make_room(&mut s, WORK_PAGE)?;
            let cpu = s.resources.cpu.reserve(WORK_PAGE + 256)?;
            let scratch = s.resources.scratch.reserve(WORK_PAGE)?;
            if let Some(f) = &mut self.file {
                if end > self.length {
                    let growth = end - self.length;
                    if s.spill
                        .checked_add(s.index_bytes)
                        .and_then(|n| n.checked_add(growth))
                        .is_none_or(|n| n > s.spill_limit)
                    {
                        return Err(CoreError::ResourceLimit(LimitKind::Spill));
                    }
                    f.set_len(end as u64).map_err(io_error)?;
                    s.spill += growth;
                    self.length = end;
                }
            }
            let mut bytes = vec![0; WORK_PAGE];
            if let Some(f) = &mut self.file {
                f.seek(std::io::SeekFrom::Start((index * WORK_PAGE) as u64))
                    .map_err(io_error)?;
                f.read_exact(&mut bytes).map_err(io_error)?;
            }
            s.resident += WORK_PAGE;
            self.pages.insert(
                index,
                WorkPage {
                    bytes,
                    dirty: false,
                    _cpu: cpu,
                    _scratch: scratch,
                },
            );
        }
        Ok(self.pages.get_mut(&index).expect("admitted page"))
    }
    pub(crate) fn read<const N: usize>(
        &mut self,
        offset: usize,
        cancel: &CancelToken,
    ) -> Result<[u8; N], CoreError> {
        let at = offset % WORK_PAGE;
        if at + N > WORK_PAGE {
            return Err(CoreError::InvalidParameter("scratch alignment"));
        }
        Ok(self.page(offset / WORK_PAGE, cancel)?.bytes[at..at + N]
            .try_into()
            .expect("fixed read"))
    }
    pub(crate) fn write(
        &mut self,
        offset: usize,
        bytes: &[u8],
        cancel: &CancelToken,
    ) -> Result<(), CoreError> {
        let at = offset % WORK_PAGE;
        if at + bytes.len() > WORK_PAGE {
            return Err(CoreError::InvalidParameter("scratch alignment"));
        }
        let page = self.page(offset / WORK_PAGE, cancel)?;
        page.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        page.dirty = true;
        Ok(())
    }
}
impl Drop for ScratchPages {
    fn drop(&mut self) {
        let mut s = self.store.0.lock().expect("store");
        s.resident -= self.pages.len() * WORK_PAGE;
        if let Some(file) = self.file.take() {
            drop(file);
            s.spill -= self.length;
        }
        #[cfg(not(unix))]
        if let Some(path) = self.scratch_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod scratch_selection_tests {
    use super::*;
    #[test]
    fn abandoned_scratch_preserves_durable_reopen() {
        const CHILD_DIRECTORY: &str = "VISUALYSIUM_SCRATCH_CRASH_DIRECTORY";
        if let Some(directory) = std::env::var_os(CHILD_DIRECTORY) {
            let store = MemoryBlobStore::reopen(Path::new(&directory), 196608, 1048576).unwrap();
            let durable_bytes = store.spill_bytes();
            let mut pages = store.clone().scratch_pages(196608).unwrap();
            let cancel = CancelToken::default();
            for i in 0..3 {
                pages.write(i * WORK_PAGE, &[i as u8 + 1], &cancel).unwrap();
            }
            // Reopening must also leave another owner's active scratch intact.
            let active_reopen =
                MemoryBlobStore::reopen(Path::new(&directory), 196608, store.disk_bytes()).unwrap();
            drop(active_reopen);
            for i in 0..3 {
                assert_eq!(
                    pages.read::<1>(i * WORK_PAGE, &cancel).unwrap(),
                    [i as u8 + 1]
                );
            }
            assert_eq!(store.spill_bytes(), durable_bytes + 3 * WORK_PAGE);
            // Close OS handles without running ScratchPages or store destructors.
            std::process::exit(0);
        }
        let store = MemoryBlobStore::spill(Path::new("/tmp"), 196608, 1048576).unwrap();
        let hash = store
            .put(
                BlobKind::Original,
                &mut Cursor::new([17u8; 8192]),
                8192,
                &CancelToken::default(),
            )
            .unwrap();
        store.flush().unwrap();
        let directory = store.directory().unwrap();
        let index = std::fs::read(directory.join("index.json")).unwrap();
        let blob = std::fs::read(directory.join(hash_name(hash))).unwrap();
        let durable_bytes = store.disk_bytes();
        drop(store);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "storage::scratch_selection_tests::abandoned_scratch_preserves_durable_reopen",
                "--nocapture",
            ])
            .env(CHILD_DIRECTORY, &directory)
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        let reopened = MemoryBlobStore::reopen(&directory, 196608, durable_bytes).unwrap();
        let mut bytes = Vec::new();
        reopened
            .open(hash)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, [17u8; 8192]);
        assert_eq!(reopened.disk_bytes(), durable_bytes);
        assert_eq!(std::fs::read(directory.join("index.json")).unwrap(), index);
        assert_eq!(
            std::fs::read(directory.join(hash_name(hash))).unwrap(),
            blob
        );
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        drop(reopened);
        for name in [
            "staging-interrupted",
            "scratch-00000000-0000-4000-8000-000000000001",
        ] {
            let unknown = directory.join(name);
            std::fs::write(&unknown, [23u8; 16]).unwrap();
            assert!(matches!(
                MemoryBlobStore::reopen(&directory, 196608, 1048576),
                Err(CoreError::StorageFailure(StorageError::Corrupt))
            ));
            assert_eq!(std::fs::read(&unknown).unwrap(), [23u8; 16]);
            std::fs::remove_file(unknown).unwrap();
        }
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn scratch_creation_failure_releases_admission() {
        let store = MemoryBlobStore::spill(Path::new("/tmp"), 196608, 196608).unwrap();
        let baseline = store.resources().cpu.used();
        std::fs::remove_dir(store.directory().unwrap()).unwrap();
        assert!(matches!(
            store.scratch_pages(WORK_PAGE),
            Err(CoreError::StorageFailure(StorageError::Io))
        ));
        assert_eq!(store.resources().cpu.used(), baseline);
        assert_eq!(store.spill_bytes(), 0);
        assert_eq!(store.resident_bytes(), 0);
    }
    #[test]
    fn scratch_shares_immutable_quota_and_cancel_and_failure_release_admission() {
        let s = MemoryBlobStore::spill(std::path::Path::new("/tmp"), 196608, 196608).unwrap();
        let cancel = CancelToken::default();
        let baseline = s.resources().cpu.used();
        {
            let mut pages = s.scratch_pages(262144).unwrap();
            for i in 0..3 {
                pages.write(i * 65536, &[i as u8 + 1], &cancel).unwrap();
            }
            assert_eq!(s.spill_bytes(), 196608);
            for i in 0..3 {
                assert_eq!(pages.read::<1>(i * 65536, &cancel).unwrap(), [i as u8 + 1]);
            }
            assert_eq!(
                pages.write(196608, &[1], &cancel),
                Err(CoreError::ResourceLimit(LimitKind::Spill))
            );
            let canceled = CancelToken::default();
            canceled.cancel();
            assert_eq!(pages.read::<1>(0, &canceled), Err(CoreError::Cancelled));
            // The same quota also admits immutable payloads and index publication.
            let hash = s
                .put(
                    BlobKind::Original,
                    &mut Cursor::new([1u8; 8192]),
                    8192,
                    &cancel,
                )
                .unwrap();
            assert!(matches!(
                s.flush(),
                Err(CoreError::ResourceLimit(LimitKind::Spill))
            ));
            assert!(s.open(hash).is_ok());
        }
        assert_eq!(s.spill_bytes(), 0);
        s.collect(&[]).unwrap();
        assert_eq!(s.resources().cpu.used(), baseline);
    }
}
impl Default for MemoryBlobStore {
    fn default() -> Self {
        Self::memory(2 * 1024 * 1024 * 1024).expect("default store")
    }
}
impl MemoryBlobStore {
    pub fn with_resources(
        resources: crate::limits::Resources,
        resident_limit: usize,
        spill_limit: usize,
        directory: Option<PathBuf>,
    ) -> Result<Self, CoreError> {
        let store = Self::create(resident_limit, spill_limit, directory)?;
        store.0.lock().expect("store").resources = resources;
        Ok(store)
    }
    pub fn memory(resident_limit: usize) -> Result<Self, CoreError> {
        Self::create(resident_limit, 0, None)
    }
    pub fn spill(
        parent: &Path,
        resident_limit: usize,
        spill_limit: usize,
    ) -> Result<Self, CoreError> {
        let dir = parent.join(format!("visualysium-{}", uuid::Uuid::new_v4()));
        create_private_dir(&dir).map_err(io_error)?;
        Self::create(resident_limit, spill_limit, Some(dir))
    }
    pub fn spill_in(
        parent: &Path,
        resident_limit: usize,
        spill_limit: usize,
        resources: crate::limits::Resources,
    ) -> Result<Self, CoreError> {
        let store = Self::spill(parent, resident_limit, spill_limit)?;
        store.0.lock().expect("store").resources = resources;
        Ok(store)
    }
    fn create(
        resident_limit: usize,
        spill_limit: usize,
        directory: Option<PathBuf>,
    ) -> Result<Self, CoreError> {
        if resident_limit == 0 {
            return Err(CoreError::InvalidParameter("resident budget"));
        }
        Ok(Self(Arc::new(Mutex::new(StoreState {
            resources: crate::limits::Resources::default(),
            entries: BTreeMap::new(),
            pins: BTreeMap::new(),
            resident: 0,
            resident_limit,
            spill: 0,
            spill_limit,
            index_bytes: 0,
            uncertain: false,
            directory,
            clock: 0,
        }))))
    }
    pub fn resident_bytes(&self) -> usize {
        self.0.lock().expect("store").resident
    }
    pub fn spill_bytes(&self) -> usize {
        self.0.lock().expect("store").spill
    }
    /// Payload plus the published index. Temporary publication also fits this quota.
    pub fn disk_bytes(&self) -> usize {
        let s = self.0.lock().expect("store");
        s.spill + s.index_bytes
    }
    pub fn directory(&self) -> Option<PathBuf> {
        self.0.lock().expect("store").directory.clone()
    }
    /// Reopen only the published index; every blob is verified before exposure.
    pub fn reopen(
        directory: &Path,
        resident_limit: usize,
        spill_limit: usize,
    ) -> Result<Self, CoreError> {
        let index_length = usize::try_from(
            std::fs::metadata(directory.join("index.json"))
                .map_err(io_error)?
                .len(),
        )
        .map_err(|_| CoreError::SizeOverflow)?;
        if index_length > 64 * 1024 * 1024 || index_length > spill_limit {
            return Err(CoreError::ResourceLimit(LimitKind::Structure));
        }
        let resources = limits::Resources::default();
        let _index_charge = resources
            .scratch
            .reserve(index_length.checked_mul(4).ok_or(CoreError::SizeOverflow)?)?;
        let bytes = std::fs::read(directory.join("index.json")).map_err(io_error)?;
        let index: DiskIndex = serde_json::from_slice(&bytes)
            .map_err(|_| CoreError::StorageFailure(StorageError::Corrupt))?;
        let (index, garbage) = match index {
            DiskIndex::Legacy(entries) => (entries, Vec::new()),
            DiskIndex::Recovery { entries, garbage } => (entries, garbage),
        };
        let store = Self::create(resident_limit, spill_limit, Some(directory.to_owned()))?;
        {
            let mut s = store.0.lock().expect("store");
            s.index_bytes = index_length;
            for e in index {
                let path = directory.join(hash_name(e.hash));
                verify_file(&path, e.length, e.checksum)?;
                let mut file = File::open(&path).map_err(io_error)?;
                let mut typed = Sha256::new();
                if !matches!(e.kind, BlobKind::LinearPixels) {
                    let tag: &[u8] = if matches!(e.kind, BlobKind::Original) {
                        b"original-v1"
                    } else {
                        b"state-page-v1"
                    };
                    typed.update((tag.len() as u64).to_le_bytes());
                    typed.update(tag);
                }
                let mut chunk = [0; 8192];
                loop {
                    let n = file.read(&mut chunk).map_err(io_error)?;
                    if n == 0 {
                        break;
                    }
                    typed.update(&chunk[..n]);
                }
                if ContentHash(typed.finalize().into()) != e.hash || s.entries.contains_key(&e.hash)
                {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
                if matches!(e.kind, BlobKind::LinearPixels) {
                    if e.length > 1_048_592 {
                        return Err(CoreError::StorageFailure(StorageError::Corrupt));
                    }
                    let _charge = s.resources.scratch.reserve(e.length)?;
                    crate::document::validate_tile_bytes(&std::fs::read(&path).map_err(io_error)?)?;
                }
                s.spill = s
                    .spill
                    .checked_add(e.length)
                    .ok_or(CoreError::SizeOverflow)?;
                if s.spill
                    .checked_add(s.index_bytes)
                    .is_none_or(|n| n > s.spill_limit)
                {
                    return Err(CoreError::ResourceLimit(LimitKind::Spill));
                }
                let bookkeeping = s.resources.cpu.reserve(entry_bytes(&path))?;
                s.entries.insert(
                    e.hash,
                    Entry {
                        _bookkeeping: bookkeeping,
                        kind: e.kind,
                        reservation: None,
                        bytes: None,
                        path: Some(path),
                        length: e.length,
                        checksum: e.checksum,
                        last: 0,
                    },
                );
            }
            let mut excluded = BTreeSet::new();
            for e in &garbage {
                if s.entries.contains_key(&e.hash) || !excluded.insert(e.hash) {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
                let path = directory.join(hash_name(e.hash));
                if path.try_exists().map_err(io_error)? {
                    verify_file(&path, e.length, e.checksum)?;
                }
            }
            // Only explicitly indexed collection leftovers are recoverable.
            // Arbitrary files still reject the entire reopen.
            for file in std::fs::read_dir(directory).map_err(io_error)? {
                let path = file.map_err(io_error)?.path();
                if path != directory.join("index.json")
                    && !s.entries.values().any(|e| e.path.as_ref() == Some(&path))
                    && !garbage
                        .iter()
                        .any(|e| path == directory.join(hash_name(e.hash)))
                {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
            }
            for e in &garbage {
                match std::fs::remove_file(directory.join(hash_name(e.hash))) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(e)),
                }
            }
            File::open(directory)
                .and_then(|d| d.sync_all())
                .map_err(io_error)?;
        }
        Ok(store)
    }
    pub fn flush(&self) -> Result<(), CoreError> {
        let mut s = self.0.lock().expect("store");
        ensure_certain(&s)?;
        let keys: Vec<_> = s.entries.keys().copied().collect();
        for key in keys {
            persist(&mut s, key)?;
        }
        Ok(())
    }
    pub fn collect(&self, reachable: &[ContentHash]) -> Result<usize, CoreError> {
        let mut s = self
            .0
            .lock()
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        ensure_certain(&s)?;
        let _scratch = s.resources.scratch.reserve(
            s.entries
                .len()
                .checked_mul(128)
                .and_then(|n| n.checked_add(reachable.len().checked_mul(96)?))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let reachable: BTreeSet<_> = reachable.iter().copied().collect();
        let garbage: Vec<_> = s
            .entries
            .keys()
            .filter(|h| !reachable.contains(h) && s.pins.get(h).copied().unwrap_or(0) == 0)
            .copied()
            .collect();
        // Publish removal before unlinking; readers are pins and never enter garbage.
        write_index(&mut s, None, &garbage)?;
        for h in &garbage {
            if let Some(p) = &s.entries[h].path {
                storage_fault("unlink")?;
                match std::fs::remove_file(p) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(io_error(e)),
                }
            }
            let e = s.entries.remove(h).expect("entry");
            if e.bytes.is_some() {
                s.resident -= e.length;
            }
            if e.path.is_some() {
                s.spill -= e.length;
            }
        }
        Ok(garbage.len())
    }
    fn make_room(s: &mut StoreState, needed: usize) -> Result<(), CoreError> {
        if needed > s.resident_limit {
            return Err(CoreError::ResourceLimit(LimitKind::BufferBytes));
        }
        while s
            .resident
            .checked_add(needed)
            .is_none_or(|n| n > s.resident_limit)
        {
            let key = s
                .entries
                .iter()
                .filter(|(_, e)| e.bytes.as_ref().is_some_and(|b| Arc::strong_count(b) == 1))
                .min_by_key(|(_, e)| e.last)
                .map(|(h, _)| *h)
                .ok_or(CoreError::ResourceLimit(LimitKind::BufferBytes))?;
            persist(s, key)?;
            let e = s.entries.get_mut(&key).expect("entry");
            e.bytes = None;
            e.reservation = None;
            s.resident -= e.length;
        }
        Ok(())
    }
}
fn io_error(e: std::io::Error) -> CoreError {
    CoreError::StorageFailure(match e.kind() {
        std::io::ErrorKind::PermissionDenied => StorageError::Permission,
        std::io::ErrorKind::StorageFull => StorageError::DiskFull,
        _ => StorageError::Io,
    })
}
fn ensure_certain(s: &StoreState) -> Result<(), CoreError> {
    if s.uncertain {
        Err(CoreError::StorageFailure(StorageError::DurabilityUnknown))
    } else {
        Ok(())
    }
}
fn entry_bytes(path: &Path) -> usize {
    // Entry, tree node, hash, allocator headers and path capacity.
    512 + path.as_os_str().len()
}
#[cfg(test)]
thread_local! { static IO_FAULT: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) }; }
fn storage_fault(_point: &'static str) -> Result<(), CoreError> {
    #[cfg(test)]
    if IO_FAULT.with(|fault| {
        let mut fault = fault.borrow_mut();
        if *fault == Some(_point) {
            *fault = None;
            true
        } else {
            false
        }
    }) {
        return Err(CoreError::StorageFailure(StorageError::Io));
    }
    Ok(())
}
struct LeasedReader {
    reader: Box<dyn ReadSeekSend>,
    _lease: BlobLease,
}
impl Read for LeasedReader {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(bytes)
    }
}
impl Seek for LeasedReader {
    fn seek(&mut self, at: std::io::SeekFrom) -> std::io::Result<u64> {
        self.reader.seek(at)
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct DiskEntry {
    hash: ContentHash,
    kind: BlobKind,
    length: usize,
    checksum: [u8; 32],
}
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum DiskIndex {
    Legacy(Vec<DiskEntry>),
    Recovery {
        entries: Vec<DiskEntry>,
        garbage: Vec<DiskEntry>,
    },
}
fn hash_name(hash: ContentHash) -> String {
    hash.0.iter().map(|b| format!("{b:02x}")).collect()
}
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

#[cfg(unix)]
fn preflight(directory: &Path, bytes: usize) -> Result<(), CoreError> {
    let stats =
        rustix::fs::statvfs(directory).map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
    let available = stats
        .f_bavail
        .checked_mul(stats.f_frsize)
        .ok_or(CoreError::SizeOverflow)?;
    if bytes as u64 > available {
        return Err(CoreError::StorageFailure(StorageError::DiskFull));
    }
    Ok(())
}

#[cfg(not(unix))]
fn preflight(_directory: &Path, _bytes: usize) -> Result<(), CoreError> {
    Ok(())
}
fn verify_file(path: &Path, expected: usize, checksum: [u8; 32]) -> Result<(), CoreError> {
    let mut file = File::open(path).map_err(io_error)?;
    let mut hash = Sha256::new();
    let mut length = 0usize;
    let mut chunk = [0; 8192];
    loop {
        let n = file.read(&mut chunk).map_err(io_error)?;
        if n == 0 {
            break;
        }
        length = length.checked_add(n).ok_or(CoreError::SizeOverflow)?;
        if length > expected {
            return Err(CoreError::StorageFailure(StorageError::Corrupt));
        }
        hash.update(&chunk[..n]);
    }
    if length != expected || <[u8; 32]>::from(hash.finalize()) != checksum {
        return Err(CoreError::StorageFailure(StorageError::Corrupt));
    }
    Ok(())
}
fn write_index(
    s: &mut StoreState,
    extra: Option<DiskEntry>,
    removed: &[ContentHash],
) -> Result<(), CoreError> {
    let Some(directory) = &s.directory else {
        return Ok(());
    };
    let directory = directory.clone();
    let _scratch = s.resources.scratch.reserve(
        s.entries
            .len()
            .checked_add(1)
            .and_then(|n| n.checked_mul(2048))
            .ok_or(CoreError::SizeOverflow)?,
    )?;
    let mut index = s
        .entries
        .iter()
        .filter(|(h, e)| e.path.is_some() && !removed.contains(h))
        .map(|(h, e)| DiskEntry {
            hash: *h,
            kind: e.kind,
            length: e.length,
            checksum: e.checksum,
        })
        .collect::<Vec<_>>();
    if let Some(entry) = extra {
        index.push(entry);
    }
    let garbage = removed
        .iter()
        .filter_map(|h| {
            let e = &s.entries[h];
            e.path.as_ref().map(|_| DiskEntry {
                hash: *h,
                kind: e.kind,
                length: e.length,
                checksum: e.checksum,
            })
        })
        .collect();
    let bytes = serde_json::to_vec(&DiskIndex::Recovery {
        entries: index,
        garbage,
    })
    .map_err(|_| CoreError::StorageFailure(StorageError::Corrupt))?;
    if s.spill
        .checked_add(s.index_bytes)
        .and_then(|n| n.checked_add(bytes.len()))
        .is_none_or(|n| n > s.spill_limit)
    {
        return Err(CoreError::ResourceLimit(LimitKind::Spill));
    }
    preflight(&directory, bytes.len())?;
    let temporary = directory.join(format!("index-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(io_error)?;
        storage_fault("index_write")?;
        file.write_all(&bytes).map_err(io_error)?;
        storage_fault("index_sync")?;
        file.sync_all().map_err(io_error)?;
        // Sync the blob directory before publishing references to its files.
        File::open(&directory)
            .and_then(|d| d.sync_all())
            .map_err(io_error)?;
        storage_fault("index_rename")?;
        std::fs::rename(&temporary, directory.join("index.json")).map_err(io_error)?;
        s.index_bytes = bytes.len();
        if storage_fault("directory_sync")
            .and_then(|()| {
                File::open(&directory)
                    .and_then(|d| d.sync_all())
                    .map_err(io_error)
            })
            .is_err()
        {
            s.uncertain = true;
            return Err(CoreError::StorageFailure(StorageError::DurabilityUnknown));
        }
        Ok(())
    })();
    cleanup_temporary(s, &temporary)?;
    result
}
fn persist(s: &mut StoreState, key: ContentHash) -> Result<(), CoreError> {
    ensure_certain(s)?;
    let e = s.entries.get(&key).expect("entry");
    if e.path.is_some() {
        return Ok(());
    }
    let directory = s
        .directory
        .as_ref()
        .ok_or(CoreError::ResourceLimit(LimitKind::BufferBytes))?
        .clone();
    let length = e.length;
    let checksum = e.checksum;
    let kind = e.kind;
    let bytes = e.bytes.clone().expect("resident");
    if s.spill
        .checked_add(s.index_bytes)
        .and_then(|n| n.checked_add(e.length))
        .is_none_or(|n| n > s.spill_limit)
    {
        return Err(CoreError::ResourceLimit(LimitKind::Spill));
    }
    preflight(&directory, length)?;
    let temporary = directory.join(format!("staging-{}", uuid::Uuid::new_v4()));
    let path = directory.join(hash_name(key));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(io_error)?;
        storage_fault("blob_write")?;
        file.write_all(&bytes).map_err(io_error)?;
        storage_fault("blob_sync")?;
        file.sync_all().map_err(io_error)?;
        storage_fault("blob_verify")?;
        verify_file(&temporary, length, checksum)?;
        storage_fault("blob_rename")?;
        std::fs::rename(&temporary, &path).map_err(io_error)?;
        // Charge the renamed payload before index publication, including failures.
        s.spill += length;
        if let Err(error) = write_index(
            s,
            Some(DiskEntry {
                hash: key,
                kind,
                length,
                checksum,
            }),
            &[],
        ) {
            if error == CoreError::StorageFailure(StorageError::DurabilityUnknown) {
                s.entries.get_mut(&key).expect("entry").path = Some(path.clone());
            } else if std::fs::remove_file(&path).is_ok() {
                s.spill -= length;
            } else {
                s.uncertain = true;
            }
            return Err(error);
        }
        Ok(())
    })();
    cleanup_temporary(s, &temporary)?;
    result?;
    let e = s.entries.get_mut(&key).expect("entry");
    e.path = Some(path);
    Ok(())
}
fn cleanup_temporary(s: &mut StoreState, path: &Path) -> Result<(), CoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => {
            let length = usize::try_from(std::fs::metadata(path).map_err(io_error)?.len())
                .map_err(|_| CoreError::SizeOverflow)?;
            s.spill = s.spill.checked_add(length).ok_or(CoreError::SizeOverflow)?;
            s.uncertain = true;
            Err(io_error(e))
        }
    }
}
impl BlobStore for MemoryBlobStore {
    fn resources(&self) -> crate::limits::Resources {
        self.0.lock().expect("store").resources.clone()
    }
    fn shared(&self) -> Arc<dyn BlobStore> {
        Arc::new(self.clone())
    }
    fn put(
        &self,
        kind: BlobKind,
        input: &mut dyn Read,
        limit: u64,
        cancel: &CancelToken,
    ) -> Result<ContentHash, CoreError> {
        let mut s = self
            .0
            .lock()
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        ensure_certain(&s)?;
        let bookkeeping = s
            .resources
            .cpu
            .reserve(entry_bytes(s.directory.as_deref().unwrap_or(Path::new(""))) + 64)?;
        if matches!(kind, BlobKind::Original | BlobKind::State)
            && limit > s.resident_limit as u64
            && s.directory.is_some()
        {
            let _scratch = s.resources.scratch.reserve(8192)?;
            let directory = s.directory.clone().expect("spill directory");
            let temporary = directory.join(format!("staging-{}", uuid::Uuid::new_v4()));
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)
                .map_err(io_error)?;
            let result = (|| {
                let mut typed = Sha256::new();
                let tag: &[u8] = if matches!(kind, BlobKind::Original) {
                    b"original-v1"
                } else {
                    b"state-page-v1"
                };
                typed.update((tag.len() as u64).to_le_bytes());
                typed.update(tag);
                let mut checksum = Sha256::new();
                let mut length = 0usize;
                let mut chunk = [0; 8192];
                loop {
                    cancel.check()?;
                    let n = input.read(&mut chunk).map_err(io_error)?;
                    if n == 0 {
                        break;
                    }
                    length = length.checked_add(n).ok_or(CoreError::SizeOverflow)?;
                    if length as u64 > limit {
                        return Err(CoreError::ResourceLimit(LimitKind::InputBytes));
                    }
                    if s.spill
                        .checked_add(s.index_bytes)
                        .and_then(|n| n.checked_add(length))
                        .is_none_or(|n| n > s.spill_limit)
                    {
                        return Err(CoreError::ResourceLimit(LimitKind::Spill));
                    }
                    preflight(&directory, n)?;
                    file.write_all(&chunk[..n]).map_err(io_error)?;
                    typed.update(&chunk[..n]);
                    checksum.update(&chunk[..n]);
                }
                cancel.check()?;
                file.sync_all().map_err(io_error)?;
                let hash = ContentHash(typed.finalize().into());
                let checksum: [u8; 32] = checksum.finalize().into();
                if s.entries.contains_key(&hash) {
                    return Ok((hash, None));
                }
                let mut verify = File::open(&temporary).map_err(io_error)?;
                let mut observed = Sha256::new();
                let mut chunk = [0; 8192];
                let mut count = 0;
                loop {
                    let n = verify.read(&mut chunk).map_err(io_error)?;
                    if n == 0 {
                        break;
                    }
                    count += n;
                    observed.update(&chunk[..n]);
                }
                if count != length || <[u8; 32]>::from(observed.finalize()) != checksum {
                    return Err(CoreError::StorageFailure(StorageError::Corrupt));
                }
                let path = directory.join(
                    hash.0
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                );
                std::fs::rename(&temporary, &path).map_err(io_error)?;
                let disk = DiskEntry {
                    hash,
                    kind,
                    length,
                    checksum,
                };
                s.spill += length;
                if let Err(error) = write_index(&mut s, Some(disk), &[]) {
                    if error == CoreError::StorageFailure(StorageError::DurabilityUnknown) {
                        return Ok((hash, Some((path, length, checksum, Some(error)))));
                    }
                    if std::fs::remove_file(&path).is_ok() {
                        s.spill -= length;
                    } else {
                        s.uncertain = true;
                    }
                    return Err(error);
                }
                Ok((hash, Some((path, length, checksum, None))))
            })();
            cleanup_temporary(&mut s, &temporary)?;
            let (hash, entry) = result?;
            let mut publication_error = None;
            if let Some((path, length, checksum, error)) = entry {
                s.clock += 1;
                let last = s.clock;
                publication_error = error;
                s.entries.insert(
                    hash,
                    Entry {
                        _bookkeeping: bookkeeping,
                        kind,
                        reservation: None,
                        bytes: None,
                        path: Some(path),
                        length,
                        checksum,
                        last,
                    },
                );
            }
            if let Some(error) = publication_error {
                return Err(error);
            }
            return Ok(hash);
        }
        let capacity = usize::try_from(limit)
            .map_err(|_| CoreError::SizeOverflow)?
            .min(s.resident_limit);
        Self::make_room(&mut s, capacity)?;
        let _incoming = s.resources.cpu.reserve(capacity)?;
        let mut bytes = Vec::with_capacity(capacity);
        let mut chunk = [0; 8192];
        loop {
            cancel.check()?;
            let n = input.read(&mut chunk).map_err(io_error)?;
            if n == 0 {
                break;
            }
            let size = bytes.len().checked_add(n).ok_or(CoreError::SizeOverflow)?;
            if size as u64 > limit {
                return Err(CoreError::ResourceLimit(LimitKind::InputBytes));
            }
            // Account incoming bytes before retaining them, together with existing entries.
            Self::make_room(&mut s, size)?;
            bytes.extend_from_slice(&chunk[..n]);
        }
        cancel.check()?;
        let hash = kind.hash(&bytes)?;
        if s.entries.contains_key(&hash) {
            return Ok(hash);
        }
        Self::make_room(&mut s, bytes.len())?;
        s.clock += 1;
        let last = s.clock;
        let length = bytes.len();
        // Vec -> Arc<[u8]> copies into a new allocation. Keep the incoming
        // capacity charged until that conversion has released the Vec.
        let reservation = s.resources.cpu.reserve(length)?;
        s.resident += length;
        s.entries.insert(
            hash,
            Entry {
                _bookkeeping: bookkeeping,
                kind,
                reservation: Some(reservation),
                checksum: Sha256::digest(&bytes).into(),
                bytes: Some(bytes.into()),
                path: None,
                length,
                last,
            },
        );
        Ok(hash)
    }
    fn open(&self, hash: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError> {
        let lease = self.pin(&[hash])?;
        let mut s = self
            .0
            .lock()
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        s.clock += 1;
        let clock = s.clock;
        let e = s
            .entries
            .get_mut(&hash)
            .ok_or(CoreError::StorageFailure(StorageError::Missing))?;
        e.last = clock;
        if let Some(bytes) = &e.bytes {
            return Ok(Box::new(LeasedReader {
                reader: Box::new(Cursor::new(bytes.clone())),
                _lease: lease,
            }));
        }
        let mut file = File::open(
            e.path
                .as_ref()
                .ok_or(CoreError::StorageFailure(StorageError::Missing))?,
        )
        .map_err(io_error)?;
        let mut hasher = Sha256::new();
        let mut chunk = [0; 8192];
        let mut length = 0;
        loop {
            let n = file.read(&mut chunk).map_err(io_error)?;
            if n == 0 {
                break;
            }
            length += n;
            hasher.update(&chunk[..n]);
        }
        if length != e.length || <[u8; 32]>::from(hasher.finalize()) != e.checksum {
            return Err(CoreError::StorageFailure(StorageError::Corrupt));
        }
        file.rewind().map_err(io_error)?;
        Ok(Box::new(LeasedReader {
            reader: Box::new(file),
            _lease: lease,
        }))
    }
    fn pin(&self, roots: &[ContentHash]) -> Result<BlobLease, CoreError> {
        let resources = self.resources();
        let reservation = resources.cpu.reserve(
            roots
                .len()
                .checked_mul(160)
                .and_then(|n| n.checked_add(128))
                .ok_or(CoreError::SizeOverflow)?,
        )?;
        let roots: Vec<_> = roots
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut s = self
            .0
            .lock()
            .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
        if roots.iter().any(|h| !s.entries.contains_key(h)) {
            return Err(CoreError::StorageFailure(StorageError::Missing));
        }
        for h in &roots {
            *s.pins.entry(*h).or_default() += 1;
        }
        Ok(BlobLease {
            inner: Arc::new(LeaseInner {
                roots,
                store: self.0.clone(),
                _reservation: reservation,
            }),
        })
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    fn put(store: &MemoryBlobStore, value: u8) -> Result<ContentHash, CoreError> {
        store.put(
            BlobKind::Original,
            &mut Cursor::new([value; 32]),
            32,
            &CancelToken::default(),
        )
    }
    fn read(store: &MemoryBlobStore, hash: ContentHash) -> Vec<u8> {
        let mut bytes = Vec::new();
        store.open(hash).unwrap().read_to_end(&mut bytes).unwrap();
        bytes
    }
    #[test]
    fn faults_at_publication_boundaries_preserve_valid_roots() {
        for point in [
            "blob_write",
            "blob_sync",
            "blob_verify",
            "blob_rename",
            "index_write",
            "index_sync",
            "index_rename",
            "directory_sync",
        ] {
            let store = MemoryBlobStore::spill(&std::env::temp_dir(), 64, 16384).unwrap();
            let a = put(&store, 1).unwrap();
            store.flush().unwrap();
            let b = put(&store, 2).unwrap();
            IO_FAULT.with(|fault| *fault.borrow_mut() = Some(point));
            let error = store.flush().unwrap_err();
            assert_eq!(read(&store, a), [1; 32], "{point}");
            assert_eq!(read(&store, b), [2; 32], "{point}");
            let directory = store.directory().unwrap();
            let reopened = MemoryBlobStore::reopen(&directory, 64, 16384).unwrap();
            assert_eq!(read(&reopened, a), [1; 32], "{point}");
            if point == "directory_sync" {
                assert_eq!(
                    error,
                    CoreError::StorageFailure(StorageError::DurabilityUnknown)
                );
                assert_eq!(read(&reopened, b), [2; 32]);
                assert_eq!(store.flush().unwrap_err(), error);
            } else {
                assert_eq!(error, CoreError::StorageFailure(StorageError::Io));
                assert!(reopened.open(b).is_err());
                store.flush().unwrap();
            }
            assert!(store.disk_bytes() <= 16384);
            drop(reopened);
            drop(store);
            std::fs::remove_dir_all(directory).unwrap();
        }
    }
    #[test]
    fn unlink_failure_and_crash_orphans_are_explicit() {
        let store = MemoryBlobStore::spill(&std::env::temp_dir(), 64, 16384).unwrap();
        let a = put(&store, 1).unwrap();
        store.flush().unwrap();
        IO_FAULT.with(|fault| *fault.borrow_mut() = Some("unlink"));
        assert!(store.collect(&[]).is_err());
        assert_eq!(read(&store, a), [1; 32]);
        let directory = store.directory().unwrap();
        let recovered = MemoryBlobStore::reopen(&directory, 64, 16384).unwrap();
        assert!(recovered.open(a).is_err());
        drop(recovered);
        assert_eq!(store.collect(&[]).unwrap(), 1);
        let reopened = MemoryBlobStore::reopen(&directory, 64, 16384).unwrap();
        assert!(reopened.open(a).is_err());
        drop(reopened);
        std::fs::write(directory.join("staging-interrupted"), [7; 100]).unwrap();
        assert!(matches!(
            MemoryBlobStore::reopen(&directory, 64, 16384),
            Err(CoreError::StorageFailure(StorageError::Corrupt))
        ));
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn index_and_old_index_coexistence_are_inside_quota() {
        let store = MemoryBlobStore::spill(&std::env::temp_dir(), 32, 64).unwrap();
        let a = put(&store, 1).unwrap();
        assert_eq!(
            store.flush(),
            Err(CoreError::ResourceLimit(LimitKind::Spill))
        );
        assert_eq!(store.disk_bytes(), 0);
        assert_eq!(read(&store, a), [1; 32]);
        let directory = store.directory().unwrap();
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }
    #[test]
    fn collection_rename_then_directory_sync_failure_has_verified_recovery() {
        let store = MemoryBlobStore::spill(&std::env::temp_dir(), 64, 16384).unwrap();
        let a = put(&store, 1).unwrap();
        let b = put(&store, 2).unwrap();
        store.flush().unwrap();
        IO_FAULT.with(|fault| *fault.borrow_mut() = Some("directory_sync"));
        let error = CoreError::StorageFailure(StorageError::DurabilityUnknown);
        assert_eq!(store.collect(&[a]), Err(error.clone()));
        assert_eq!(read(&store, a), [1; 32]);
        assert_eq!(read(&store, b), [2; 32]);
        assert_eq!(store.flush(), Err(error));
        let directory = store.directory().unwrap();
        drop(store);
        let reopened = MemoryBlobStore::reopen(&directory, 64, 16384).unwrap();
        assert_eq!(read(&reopened, a), [1; 32]);
        assert!(reopened.open(b).is_err());
        assert!(!directory.join(hash_name(b)).exists());
        reopened.flush().unwrap();
        drop(reopened);
        let reopened = MemoryBlobStore::reopen(&directory, 64, 16384).unwrap();
        assert_eq!(read(&reopened, a), [1; 32]);
        drop(reopened);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
