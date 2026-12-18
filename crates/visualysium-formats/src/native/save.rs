use super::*;
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

fn open_read_nofollow(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "symlink destination is unsupported",
        ));
    }
    opts.open(path)
}

fn open_private_temp(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).read(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    opts.open(path)
}

fn preserve_private_mode(file: &File, destination: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(destination) {
        // Preserve restrictive access without ever making the new file broader
        // than the owner's intended destination mode.
        file.set_permissions(std::fs::Permissions::from_mode(
            meta.permissions().mode() & 0o600,
        ))?;
        file.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = (file, destination);
    Ok(())
}

pub(crate) fn sync_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

fn metadata_stamp(meta: &std::fs::Metadata) -> (u64, u64, i64, i64, i64, i64) {
    #[cfg(unix)]
    {
        (
            meta.dev(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    }
    #[cfg(not(unix))]
    {
        use std::time::UNIX_EPOCH;
        let (secs, nanos) = meta
            .modified()
            .ok()
            .map(|t| match t.duration_since(UNIX_EPOCH) {
                Ok(d) => (d.as_secs() as i64, d.subsec_nanos() as i64),
                Err(e) => {
                    let d = e.duration();
                    (-(d.as_secs() as i64), -(d.subsec_nanos() as i64))
                }
            })
            .unwrap_or((0, 0));
        (0, 0, secs, nanos, 0, 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub device: u64,
    pub inode: u64,
    pub length: u64,
    pub modified_seconds: i64,
    pub modified_nanoseconds: i64,
    pub checksum: ContentHash,
}
impl FileFingerprint {
    pub fn inspect(path: &Path) -> Result<Option<Self>, FormatError> {
        Self::inspect_cancel(path, &CancelToken::default())
    }
    pub(crate) fn inspect_cancel(
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Option<Self>, FormatError> {
        cancel.check()?;
        let mut file = match open_read_nofollow(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        Self::from_open_file(&mut file, cancel).map(Some)
    }
    pub(super) fn from_open_file(
        file: &mut File,
        cancel: &CancelToken,
    ) -> Result<Self, FormatError> {
        file.rewind()?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(invalid("destination is not a regular file"));
        }
        let mut hash = Sha256::new();
        let mut buf = [0; 65536];
        let mut length = 0u64;
        loop {
            cancel.check()?;
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            length = length
                .checked_add(n as u64)
                .ok_or(CoreError::SizeOverflow)?;
            if length > before.len() {
                return Err(invalid("destination grew during fingerprint"));
            }
            hash.update(&buf[..n]);
        }
        let after = file.metadata()?;
        let before_stamp = metadata_stamp(&before);
        let after_stamp = metadata_stamp(&after);
        if before_stamp != after_stamp || before.len() != after.len() {
            return Err(invalid("destination changed during fingerprint"));
        }
        file.rewind()?;
        Ok(Self {
            device: after_stamp.0,
            inode: after_stamp.1,
            length: after.len(),
            modified_seconds: after_stamp.2,
            modified_nanoseconds: after_stamp.3,
            checksum: ContentHash(hash.finalize().into()),
        })
    }
}
#[derive(Debug, Clone)]
pub struct SaveOptions {
    pub limits: NativeLimits,
    pub disk_quota: u64,
    pub optional_fields: OptionalFields,
    /// A previous load/save preimage, when known. Changes made before this
    /// request began must also be preserved.
    pub expected_fingerprint: Option<FileFingerprint>,
}
impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            limits: NativeLimits::default(),
            disk_quota: 64 << 30,
            optional_fields: OptionalFields::default(),
            expected_fingerprint: None,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    Durable,
}

#[derive(Clone)]
pub struct SaveReceipt {
    pub save_id: Uuid,
    pub document: DocumentId,
    pub revision: Revision,
    pub state: StateId,
    pub project_state: ContentHash,
    pub generation: u64,
    pub destination: PathBuf,
    pub destination_fingerprint: FileFingerprint,
    pub durability: Durability,
    capture: ProjectSnapshot,
    coordinator: Option<(Uuid, u64)>,
    sealed_destination: PathBuf,
}
impl std::fmt::Debug for SaveReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveReceipt")
            .field("save_id", &self.save_id)
            .field("revision", &self.revision)
            .field("generation", &self.generation)
            .field("durability", &self.durability)
            .finish_non_exhaustive()
    }
}
#[derive(Debug)]
pub enum SaveError {
    BeforeReplace(FormatError),
    DestinationChanged {
        retained_temp: PathBuf,
    },
    UnknownOutcome {
        save_id: Uuid,
        project_state: ContentHash,
        destination: PathBuf,
        previous: Box<Option<FileFingerprint>>,
        cause: Box<FormatError>,
        pending: Box<UncertainSave>,
    },
}
/// Opaque captured receipt; published only after an uncertain outcome is verified.
pub struct UncertainSave(SaveReceipt);
impl std::fmt::Debug for UncertainSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UncertainSave")
    }
}
impl SaveError {
    pub fn verified_receipt(
        &self,
        options: &LoadOptions,
        sink: &dyn BlobStore,
    ) -> Result<Option<SaveReceipt>, FormatError> {
        if inspect_unknown(self, options, sink)? != UnknownInspection::NewDurable {
            return Ok(None);
        }
        let Self::UnknownOutcome { pending, .. } = self else {
            unreachable!()
        };
        let mut receipt = pending.0.clone();
        let loaded = load_native(
            &receipt.sealed_destination,
            options,
            sink,
            &CancelToken::default(),
        )?;
        if loaded.save_id != receipt.save_id
            || loaded.document.capture_project()?.index_hash() != receipt.capture.index_hash()
            || FileFingerprint::inspect(&receipt.sealed_destination)?
                != Some(loaded.destination_fingerprint.clone())
        {
            return Err(invalid("verified destination changed"));
        }
        File::open(&receipt.sealed_destination)?.sync_all()?;
        sync_directory(receipt.sealed_destination.parent().expect("parent"))?;
        receipt.destination_fingerprint = loaded.destination_fingerprint;
        Ok(Some(receipt))
    }
}
impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeReplace(e) => write!(f, "save before replacement: {e}"),
            Self::DestinationChanged { .. } => f.write_str("save destination changed"),
            Self::UnknownOutcome { save_id, .. } => write!(f, "save {save_id} outcome unknown"),
        }
    }
}
impl std::error::Error for SaveError {}
impl From<FormatError> for SaveError {
    fn from(e: FormatError) -> Self {
        Self::BeforeReplace(e)
    }
}
impl From<std::io::Error> for SaveError {
    fn from(e: std::io::Error) -> Self {
        Self::BeforeReplace(e.into())
    }
}
impl From<CoreError> for SaveError {
    fn from(e: CoreError) -> Self {
        Self::BeforeReplace(e.into())
    }
}

type DestinationLocks = BTreeMap<PathBuf, Weak<Mutex<()>>>;
static LOCKS: OnceLock<Mutex<DestinationLocks>> = OnceLock::new();
pub(crate) fn destination(path: &Path) -> Result<PathBuf, FormatError> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid("save destination name"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(std::fs::canonicalize(parent)?.join(name))
}
pub(crate) fn destination_lock(path: &Path) -> Result<Arc<Mutex<()>>, FormatError> {
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| invalid("save lock"))?;
    locks.retain(|_, l| l.strong_count() > 0);
    Ok(locks
        .entry(path.to_owned())
        .or_default()
        .upgrade()
        .unwrap_or_else(|| {
            let lock = Arc::new(Mutex::new(()));
            locks.insert(path.to_owned(), Arc::downgrade(&lock));
            lock
        }))
}

/// A request captures both the committed roots and the destination preimage.
pub struct SaveRequest {
    capture: ProjectSnapshot,
    destination: PathBuf,
    previous: Option<FileFingerprint>,
    options: SaveOptions,
    order: Option<(Uuid, u64)>,
}
impl SaveRequest {
    pub fn execute(self, cancel: &CancelToken) -> Result<SaveReceipt, SaveError> {
        save_request(self, cancel, &NoFault)
    }
}
/// Main-thread receipt ordering, including Save As to different destinations.
pub struct SaveCoordinator {
    id: Uuid,
    latest: u64,
    active_path: Option<PathBuf>,
    active_fingerprint: Option<FileFingerprint>,
    active_document: Option<DocumentId>,
}
impl Default for SaveCoordinator {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4(),
            latest: 0,
            active_path: None,
            active_fingerprint: None,
            active_document: None,
        }
    }
}
impl SaveCoordinator {
    pub fn for_loaded(project: &LoadedProject, path: &Path) -> Result<Self, FormatError> {
        Ok(Self {
            active_path: Some(destination(path)?),
            active_fingerprint: Some(project.destination_fingerprint.clone()),
            active_document: Some(project.document.snapshot().document),
            ..Default::default()
        })
    }
    pub fn request(
        &mut self,
        snapshot: &ProjectSnapshot,
        path: &Path,
        options: &SaveOptions,
    ) -> Result<SaveRequest, FormatError> {
        let destination = destination(path)?;
        let previous = if self.active_path.as_ref() == Some(&destination) {
            self.active_fingerprint.clone()
        } else {
            options
                .expected_fingerprint
                .clone()
                .or(FileFingerprint::inspect(&destination)?)
        };
        self.latest = self.latest.checked_add(1).ok_or(CoreError::SizeOverflow)?;
        Ok(SaveRequest {
            capture: snapshot.clone(),
            destination,
            previous,
            options: options.clone(),
            order: Some((self.id, self.latest)),
        })
    }
    pub fn acknowledge(
        &mut self,
        document: &mut Document,
        receipt: &SaveReceipt,
    ) -> Result<bool, FormatError> {
        if receipt.coordinator != Some((self.id, self.latest)) {
            return Ok(false);
        }
        // Private sealed capture, rather than caller-editable public fields.
        if document.snapshot().document != receipt.capture.current().document {
            return Err(invalid("receipt document"));
        }
        document.acknowledge_saved(&receipt.capture)?;
        self.active_path = Some(receipt.sealed_destination.clone());
        self.active_fingerprint = Some(receipt.destination_fingerprint.clone());
        self.active_document = Some(receipt.capture.current().document);
        Ok(true)
    }
    pub fn active_path(&self) -> Option<&Path> {
        self.active_path.as_deref()
    }
    /// Untitled/recovered sessions need a native save even when Core's initial
    /// image baseline is equal to the current image.
    pub fn needs_save(&self, document: &Document) -> Result<bool, FormatError> {
        Ok(self.active_path.is_none()
            || self.active_document != Some(document.snapshot().document)
            || document.project_dirty()?)
    }
}
pub fn save_native(
    snapshot: &ProjectSnapshot,
    path: &Path,
    options: &SaveOptions,
    cancel: &CancelToken,
) -> Result<SaveReceipt, SaveError> {
    cancel.check()?;
    let destination = destination(path)?;
    let previous = options
        .expected_fingerprint
        .clone()
        .or(FileFingerprint::inspect_cancel(&destination, cancel)?);
    SaveRequest {
        capture: snapshot.clone(),
        destination,
        previous,
        options: options.clone(),
        order: None,
    }
    .execute(cancel)
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// Fault injection is private, per-operation and absent from public protocols.
trait Fault {
    fn at(&self, point: &'static str) -> std::io::Result<()>;
}
struct NoFault;
impl Fault for NoFault {
    fn at(&self, _: &'static str) -> std::io::Result<()> {
        Ok(())
    }
}

/// Reopen validation must not re-stage pinned multi-gigabyte originals into
/// the live spill store. Verify every archive stream, then resolve its identity
/// against the immutable captured store. No state/store mutation is required.
#[derive(Clone)]
struct VerifyStore(Arc<dyn BlobStore>);
impl BlobStore for VerifyStore {
    fn resources(&self) -> limits::Resources {
        self.0.resources()
    }
    fn shared(&self) -> Arc<dyn BlobStore> {
        Arc::new(self.clone())
    }
    fn open(&self, hash: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError> {
        self.0.open(hash)
    }
    fn pin(&self, roots: &[ContentHash]) -> Result<BlobLease, CoreError> {
        self.0.pin(roots)
    }
    fn put(
        &self,
        kind: BlobKind,
        input: &mut dyn Read,
        limit: u64,
        cancel: &CancelToken,
    ) -> Result<ContentHash, CoreError> {
        let _scratch = self.0.resources().scratch.reserve(65536)?;
        let mut hash = hasher(kind);
        let mut buf = [0; 65536];
        let mut total = 0u64;
        loop {
            cancel.check()?;
            let n = input
                .read(&mut buf)
                .map_err(|_| CoreError::StorageFailure(StorageError::Io))?;
            if n == 0 {
                break;
            }
            total = total.checked_add(n as u64).ok_or(CoreError::SizeOverflow)?;
            if total > limit {
                return Err(CoreError::ResourceLimit(LimitKind::InputBytes));
            }
            hash.update(&buf[..n]);
        }
        let hash = ContentHash(hash.finalize().into());
        self.0.open(hash)?;
        Ok(hash)
    }
}

fn save_request(
    request: SaveRequest,
    cancel: &CancelToken,
    fault: &dyn Fault,
) -> Result<SaveReceipt, SaveError> {
    let SaveRequest {
        capture,
        destination,
        previous,
        options,
        order,
    } = request;
    let lock = destination_lock(&destination)?;
    let _guard = lock.lock().map_err(|_| invalid("destination save lock"))?;
    cancel.check()?;
    let parent = destination.parent().expect("canonical parent");
    let save_id = Uuid::new_v4();
    let temp_path = parent.join(format!(".visualysium-{save_id}.tmp"));
    let mut temp = Temp(temp_path.clone());
    let mut file = open_private_temp(&temp_path)?;
    fault.at("created")?;
    super::archive::write_archive(&mut file, &capture, save_id, &options, cancel)?;
    fault.at("written")?;
    file.flush()?;
    fault.at("flush")?;
    file.sync_all()?;
    fault.at("file-sync")?;
    // Reopen through the complete loader with shared resource admission, using
    // the pinned original store. Existing immutable hashes are deduplicated.
    let loaded = load_native(
        &temp_path,
        &LoadOptions {
            limits: options.limits.clone(),
        },
        &VerifyStore(capture.blobs().clone()),
        cancel,
    )?;
    if loaded.save_id != save_id || loaded.document.project_hash()? != capture.project_hash() {
        return Err(invalid("save readback").into());
    }
    drop(loaded);
    fault.at("validated")?;
    cancel.check()?;
    if FileFingerprint::inspect_cancel(&destination, cancel)? != previous {
        // Explicit Save As offer: keep only this known-valid sibling.
        temp.0 = PathBuf::new();
        return Err(SaveError::DestinationChanged {
            retained_temp: temp_path,
        });
    }
    preserve_private_mode(&file, &destination)?;
    drop(file);
    fault.at("before-rename")?;
    cancel.check()?;
    let written_fingerprint = FileFingerprint::inspect_cancel(&temp_path, cancel)?
        .ok_or_else(|| invalid("save temp disappeared"))?;
    cancel.check()?;
    std::fs::rename(&temp_path, &destination)?;
    let finish = || -> Result<(), FormatError> {
        fault.at("renamed")?;
        sync_directory(parent)?;
        fault.at("directory-sync")?;
        Ok(())
    };
    if let Err(cause) = finish() {
        let pending = Box::new(UncertainSave(SaveReceipt {
            save_id,
            document: capture.current().document,
            revision: capture.current().revision,
            state: capture.current().state_id,
            project_state: capture.project_hash(),
            generation: capture.generation(),
            destination: destination.clone(),
            sealed_destination: destination.clone(),
            destination_fingerprint: written_fingerprint,
            durability: Durability::Durable,
            capture: capture.clone(),
            coordinator: order,
        }));
        return Err(SaveError::UnknownOutcome {
            save_id,
            project_state: capture.project_hash(),
            destination,
            previous: Box::new(previous),
            cause: Box::new(cause),
            pending,
        });
    }
    // Cancellation after rename does not interrupt durability classification.
    Ok(SaveReceipt {
        save_id,
        document: capture.current().document,
        revision: capture.current().revision,
        state: capture.current().state_id,
        project_state: capture.project_hash(),
        generation: capture.generation(),
        sealed_destination: destination.clone(),
        destination,
        destination_fingerprint: written_fingerprint,
        durability: Durability::Durable,
        capture,
        coordinator: order,
    })
}

impl SaveReceipt {
    pub(crate) fn covers(
        &self,
        document: DocumentId,
        generation: u64,
        project: ContentHash,
    ) -> bool {
        self.capture.current().document == document
            && self.capture.generation() == generation
            && self.capture.project_hash() == project
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn capture() -> ProjectSnapshot {
        let store = MemoryBlobStore::memory(32 << 20).unwrap();
        let frame =
            LinearFrame::new(1, 1, vec![0.2, 0.4, 0.6, 1.], &ResourceLimits::default()).unwrap();
        let record = stage_frame(
            &frame,
            None,
            "fault test".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
        Document::new(
            DocumentState::from_source(record.id(), &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap()
        .capture_project()
        .unwrap()
    }
    fn request(capture: &ProjectSnapshot, path: &Path) -> SaveRequest {
        SaveRequest {
            capture: capture.clone(),
            destination: path.to_owned(),
            previous: FileFingerprint::inspect(path).unwrap(),
            options: SaveOptions::default(),
            order: None,
        }
    }
    struct Fail(&'static str);
    impl Fault for Fail {
        fn at(&self, point: &'static str) -> std::io::Result<()> {
            if point == self.0 {
                Err(std::io::Error::other("injected I/O failure"))
            } else {
                Ok(())
            }
        }
    }
    struct CancelAt<'a>(&'static str, &'a CancelToken);
    impl Fault for CancelAt<'_> {
        fn at(&self, point: &'static str) -> std::io::Result<()> {
            if point == self.0 {
                self.1.cancel();
            }
            Ok(())
        }
    }
    #[test]
    fn publication_failures_preserve_old_or_return_inspectable_unknown() {
        let capture = capture();
        let dir = std::env::temp_dir().join(format!("vlys-fault-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("project.vlys");
        for point in [
            "created",
            "written",
            "flush",
            "file-sync",
            "validated",
            "before-rename",
            "renamed",
            "directory-sync",
        ] {
            std::fs::write(&path, b"old bytes").unwrap();
            let error = save_request(
                request(&capture, &path),
                &CancelToken::default(),
                &Fail(point),
            )
            .unwrap_err();
            if ["renamed", "directory-sync"].contains(&point) {
                assert!(
                    matches!(error, SaveError::UnknownOutcome { .. }),
                    "{point}: {error:?}"
                );
                assert_eq!(
                    inspect_unknown(&error, &LoadOptions::default(), &**capture.blobs()).unwrap(),
                    UnknownInspection::NewDurable
                );
                let receipt = error
                    .verified_receipt(&LoadOptions::default(), &**capture.blobs())
                    .unwrap()
                    .unwrap();
                assert_eq!(receipt.project_state, capture.project_hash());
            } else {
                assert!(
                    matches!(error, SaveError::BeforeReplace(_)),
                    "{point}: {error:?}"
                );
                assert_eq!(std::fs::read(&path).unwrap(), b"old bytes", "{point}");
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "{point}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn cancellation_boundary_is_replacement() {
        let capture = capture();
        let dir = std::env::temp_dir().join(format!("vlys-cancel-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("project.vlys");
        for point in [
            "written",
            "file-sync",
            "validated",
            "before-rename",
            "renamed",
        ] {
            std::fs::write(&path, b"old bytes").unwrap();
            let cancel = CancelToken::default();
            let outcome =
                save_request(request(&capture, &path), &cancel, &CancelAt(point, &cancel));
            if point == "renamed" {
                assert!(outcome.is_ok());
            } else {
                assert!(outcome.is_err());
                assert_eq!(std::fs::read(&path).unwrap(), b"old bytes");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    struct Crash(String);
    impl Fault for Crash {
        fn at(&self, point: &'static str) -> std::io::Result<()> {
            if point == self.0 {
                std::process::exit(77);
            }
            Ok(())
        }
    }
    #[test]
    fn crash_child() {
        let Ok(directory) = std::env::var("VLYS_TEST_CRASH_DIRECTORY") else {
            return;
        };
        let point = std::env::var("VLYS_TEST_CRASH_POINT").unwrap();
        let capture = capture();
        let _ = save_request(
            request(&capture, &Path::new(&directory).join("project.vlys")),
            &CancelToken::default(),
            &Crash(point),
        );
        panic!("crash boundary was not reached");
    }
    #[test]
    fn process_exit_at_publication_boundaries_leaves_old_or_valid_new() {
        let dir = std::env::temp_dir().join(format!("vlys-crash-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        for point in [
            "created",
            "written",
            "file-sync",
            "validated",
            "before-rename",
            "renamed",
            "directory-sync",
        ] {
            let case = dir.join(point);
            std::fs::create_dir(&case).unwrap();
            let path = case.join("project.vlys");
            std::fs::write(&path, b"old bytes").unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "native::save::tests::crash_child"])
                .env("VLYS_TEST_CRASH_DIRECTORY", &case)
                .env("VLYS_TEST_CRASH_POINT", point)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(77),
                "{point}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            if ["renamed", "directory-sync"].contains(&point) {
                let store = MemoryBlobStore::memory(32 << 20).unwrap();
                load_native(
                    &path,
                    &LoadOptions::default(),
                    &store,
                    &CancelToken::default(),
                )
                .unwrap();
            } else {
                assert_eq!(std::fs::read(&path).unwrap(), b"old bytes");
                // A complete orphan is offered only by an explicit validated load.
                if point != "created" {
                    for entry in std::fs::read_dir(&case).unwrap() {
                        let orphan = entry.unwrap().path();
                        if orphan.extension().is_some_and(|e| e == "tmp") {
                            let store = MemoryBlobStore::memory(32 << 20).unwrap();
                            load_native(
                                &orphan,
                                &LoadOptions::default(),
                                &store,
                                &CancelToken::default(),
                            )
                            .unwrap();
                        }
                    }
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownInspection {
    NewDurable,
    OldRetained,
    DifferentOrUnknown,
}
/// Inspect and synchronize a replacement before retrying an uncertain save.
pub fn inspect_unknown(
    error: &SaveError,
    options: &LoadOptions,
    sink: &dyn BlobStore,
) -> Result<UnknownInspection, FormatError> {
    let SaveError::UnknownOutcome {
        save_id,
        project_state,
        destination,
        previous,
        pending,
        ..
    } = error
    else {
        return Err(invalid("not an unknown save"));
    };
    if FileFingerprint::inspect(destination)? == **previous {
        return Ok(UnknownInspection::OldRetained);
    }
    if let Ok(loaded) = load_native(destination, options, sink, &CancelToken::default()) {
        if loaded.save_id == *save_id
            && loaded.document.project_hash()? == *project_state
            && loaded.document.capture_project()?.index_hash() == pending.0.capture.index_hash()
            && pending.0.save_id == *save_id
            && pending.0.sealed_destination == *destination
        {
            File::open(destination)?.sync_all()?;
            sync_directory(destination.parent().expect("parent"))?;
            return Ok(UnknownInspection::NewDurable);
        }
    }
    Ok(UnknownInspection::DifferentOrUnknown)
}
