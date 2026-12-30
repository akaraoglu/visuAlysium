//! Synchronous recovery service driven by the caller's existing idle timer.
//! Only sealed committed captures enter the queue. No daemon or command replay.
use crate::{native::*, FormatError};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;
use visualysium_core::*;

fn invalid(s: &'static str) -> FormatError {
    FormatError::InvalidData(s)
}
fn save_error(e: SaveError) -> FormatError {
    FormatError::Io(e.to_string())
}
trait RecoveryFault {
    fn at(&self, point: &'static str) -> std::io::Result<()>;
}
struct NoFault;
impl RecoveryFault for NoFault {
    fn at(&self, _: &'static str) -> std::io::Result<()> {
        Ok(())
    }
}
fn private_dir(path: &Path) -> Result<(), FormatError> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = std::fs::symlink_metadata(path)?;
    #[cfg(unix)]
    if !meta.is_dir()
        || meta.permissions().mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(invalid("recovery directory must be private and owned"));
    }
    #[cfg(not(unix))]
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(invalid("recovery directory must be private and owned"));
    }
    Ok(())
}

fn configure_private_nofollow(opts: &mut OpenOptions) {
    #[cfg(unix)]
    {
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(not(unix))]
    let _ = opts;
}

fn reject_symlink(path: &Path) -> Result<(), FormatError> {
    #[cfg(not(unix))]
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(invalid("recovery path must not be a symlink"));
        }
    }
    #[cfg(unix)]
    let _ = path;
    Ok(())
}

fn default_state_dir() -> Result<PathBuf, FormatError> {
    if let Some(p) = std::env::var_os("XDG_STATE_HOME").filter(|p| Path::new(p).is_absolute()) {
        return Ok(PathBuf::from(p));
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(p) = std::env::var_os("LOCALAPPDATA").filter(|p| Path::new(p).is_absolute()) {
            return Ok(PathBuf::from(p));
        }
        return Err(invalid("state directory unavailable"));
    }
    #[cfg(target_os = "macos")]
    {
        return Ok(PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| invalid("state directory unavailable"))?,
        )
        .join("Library/Application Support"));
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Ok(PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| invalid("state directory unavailable"))?,
        )
        .join(".local/state"))
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u16,
    sequence: u64,
    parent: Option<ContentHash>,
    result: ContentHash,
    document: DocumentId,
    revision: Revision,
    generation: u64,
    file: Uuid,
    summary: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    record: Record,
    checksum: ContentHash,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayStatus {
    Complete,
    IncompleteTail,
    CorruptSequence,
}
pub struct RecoveredProject {
    pub project: Option<LoadedProject>,
    pub recovered_through: Option<Revision>,
    pub status: ReplayStatus,
    /// Recovery always opens as a new tab requiring an explicit native save.
    pub requires_save_as: bool,
}
/// A live OS advisory lock survives crashes without a stale create-new sentinel.
pub struct RecoverySession {
    directory: PathBuf,
    _lock: File,
    sequence: u64,
    last: Option<Record>,
    pending: Option<ProjectSnapshot>,
    first_pending: Option<Instant>,
    last_edit: Option<Instant>,
    checkpoint_at: Instant,
    records_since_checkpoint: usize,
    uncertain: bool,
    options: SaveOptions,
    retained: Vec<Uuid>,
}
impl RecoverySession {
    /// Creates a fresh session under the standard private state recovery tree.
    pub fn create(document: DocumentId, options: SaveOptions) -> Result<Self, FormatError> {
        let state = default_state_dir()?;
        std::fs::create_dir_all(&state)?;
        let app = state.join("visualysium");
        private_dir(&app)?;
        let root = app.join("recovery");
        private_dir(&root)?;
        let document_name =
            serde_json::to_string(&document).map_err(|_| invalid("document identity"))?;
        let doc = root.join(document_name.trim_matches('"'));
        private_dir(&doc)?;
        let directory = doc.join(Uuid::new_v4().to_string());
        Self::open_private(&directory, options)
    }
    /// Opens one known session. `directory` itself must be 0700 and owned.
    /// This explicit path seam also supports a caller-selected private state root.
    pub fn open_private(directory: &Path, options: SaveOptions) -> Result<Self, FormatError> {
        private_dir(directory)?;
        let lock_path = directory.join("session.lock");
        reject_symlink(&lock_path)?;
        let mut lock_opts = OpenOptions::new();
        lock_opts
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        configure_private_nofollow(&mut lock_opts);
        let lock = lock_opts.open(&lock_path)?;
        lock.try_lock()
            .map_err(|_| invalid("recovery session locked"))?;
        let now = Instant::now();
        Ok(Self {
            directory: directory.to_owned(),
            _lock: lock,
            sequence: 0,
            last: None,
            pending: None,
            first_pending: None,
            last_edit: None,
            checkpoint_at: now,
            records_since_checkpoint: 0,
            uncertain: true,
            options,
            retained: Vec::new(),
        })
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    /// Replay is required on every open before any append, including an empty session.
    pub fn replay(
        &mut self,
        sink: &dyn BlobStore,
        cancel: &CancelToken,
    ) -> Result<RecoveredProject, FormatError> {
        let mut last: Option<Record> = None;
        self.retained.clear();
        let checkpoint_path = self.directory.join("checkpoint.json");
        if checkpoint_path.exists() {
            let bytes = bounded_file(&checkpoint_path, 65536)?;
            let checkpoint: Checkpoint =
                serde_json::from_slice(&bytes).map_err(|_| invalid("recovery checkpoint"))?;
            let body = serde_json::to_vec(&checkpoint.record)
                .map_err(|_| invalid("checkpoint checksum"))?;
            if ContentHash::digest(b"recovery-checkpoint-v1", &body) != checkpoint.checksum {
                return Err(invalid("recovery checkpoint checksum"));
            }
            let record = checkpoint.record;
            validate_record(&record)?;
            self.retained.push(record.file);
            last = Some(record);
        }
        let checkpoint_sequence = last.as_ref().map_or(0, |r| r.sequence);
        let checkpoint_result = last.as_ref().map(|r| r.result);
        let mut journal_previous: Option<Record> = None;
        let mut since_checkpoint = 0;
        let mut project = match &last {
            Some(r) => Some(self.load_record(r, sink, cancel)?),
            None => None,
        };
        let journal_path = self.directory.join("journal");
        let mut status = ReplayStatus::Complete;
        let mut valid_offset = 0;
        if journal_path.exists() {
            let mut journal = File::open(&journal_path)?;
            if journal.metadata()?.len() > self.options.disk_quota {
                return Err(invalid("recovery journal quota"));
            }
            loop {
                cancel.check()?;
                let start = journal.stream_position()?;
                let mut length = [0; 4];
                let n = journal.read(&mut length)?;
                if n == 0 {
                    break;
                }
                if n != 4 {
                    status = ReplayStatus::IncompleteTail;
                    break;
                }
                let n = u32::from_le_bytes(length) as usize;
                if n == 0 || n > 65536 {
                    status = ReplayStatus::CorruptSequence;
                    break;
                }
                let mut bytes = vec![0; n];
                let mut hash = [0; 32];
                if journal.read_exact(&mut bytes).is_err() || journal.read_exact(&mut hash).is_err()
                {
                    status = ReplayStatus::IncompleteTail;
                    break;
                }
                if ContentHash::bytes(&bytes).0 != hash {
                    status = ReplayStatus::CorruptSequence;
                    break;
                }
                let record: Record = match serde_json::from_slice(&bytes) {
                    Ok(r) => r,
                    Err(_) => {
                        status = ReplayStatus::CorruptSequence;
                        break;
                    }
                };
                if validate_record(&record).is_err() {
                    status = ReplayStatus::CorruptSequence;
                    break;
                }
                if let Some(previous) = &journal_previous {
                    if record.sequence != previous.sequence + 1
                        || record.parent != Some(previous.result)
                        || record.document != previous.document
                        || record.generation <= previous.generation
                        || record.revision <= previous.revision
                    {
                        status = ReplayStatus::CorruptSequence;
                        break;
                    }
                } else if record.sequence != 1 && record.sequence != checkpoint_sequence + 1 {
                    status = ReplayStatus::CorruptSequence;
                    break;
                }
                if record.sequence <= checkpoint_sequence {
                    // Checkpoint publication can precede journal reclamation.
                    if record.sequence == checkpoint_sequence
                        && Some(record.result) != checkpoint_result
                    {
                        status = ReplayStatus::CorruptSequence;
                        break;
                    }
                    self.retained.push(record.file);
                    journal_previous = Some(record);
                    valid_offset = journal.stream_position()?;
                    continue;
                }
                if record.sequence != last.as_ref().map_or(1, |l| l.sequence + 1)
                    || record.parent != last.as_ref().map(|l| l.result)
                    || last.as_ref().is_some_and(|l| {
                        record.document != l.document
                            || record.generation <= l.generation
                            || record.revision <= l.revision
                    })
                {
                    status = ReplayStatus::CorruptSequence;
                    break;
                }
                match self.load_record(&record, sink, cancel) {
                    Ok(p) => project = Some(p),
                    Err(FormatError::Core(CoreError::Cancelled)) => {
                        return Err(CoreError::Cancelled.into());
                    }
                    Err(_) => {
                        status = ReplayStatus::CorruptSequence;
                        break;
                    }
                }
                self.retained.push(record.file);
                journal_previous = Some(record.clone());
                last = Some(record);
                since_checkpoint += 1;
                valid_offset = journal.stream_position()?;
                if valid_offset <= start {
                    return Err(invalid("recovery journal arithmetic"));
                }
            }
        }
        self.sequence = last.as_ref().map_or(0, |r| r.sequence);
        self.records_since_checkpoint = since_checkpoint;
        self.last = last;
        if let (Some(pending), Some(last)) = (&self.pending, &self.last) {
            if pending.current().document != last.document {
                self.uncertain = true;
                return Err(invalid("recovery pending identity differs from replay"));
            }
            if pending.generation() <= last.generation {
                self.pending = None;
                self.first_pending = None;
                self.last_edit = None;
            }
        }
        // A corrupt chain needs explicit repair/discard. An incomplete tail is
        // safe to truncate only after its verified prefix is known.
        self.uncertain = status == ReplayStatus::CorruptSequence;
        if status == ReplayStatus::IncompleteTail {
            let file = OpenOptions::new().write(true).open(&journal_path)?;
            file.set_len(valid_offset)?;
            file.sync_all()?;
        }
        Ok(RecoveredProject {
            recovered_through: self.last.as_ref().map(|r| r.revision),
            project,
            status,
            requires_save_as: true,
        })
    }
    fn load_record(
        &self,
        record: &Record,
        sink: &dyn BlobStore,
        cancel: &CancelToken,
    ) -> Result<LoadedProject, FormatError> {
        let project = load_native(
            &self.directory.join(format!("{}.vlys", record.file)),
            &LoadOptions {
                limits: self.options.limits.clone(),
            },
            sink,
            cancel,
        )?;
        let capture = project.document.capture_project()?;
        if capture.current().document != record.document
            || capture.current().revision != record.revision
            || capture.generation() != record.generation
            || capture.project_hash() != record.result
            || project.save_id != record.file
        {
            return Err(invalid("recovery root binding"));
        }
        Ok(project)
    }
    pub fn queue(&mut self, snapshot: &ProjectSnapshot, now: Instant) -> Result<(), FormatError> {
        if self.uncertain {
            return Err(invalid("recovery requires verified replay"));
        }
        if let Some(last) = &self.last {
            if snapshot.current().document != last.document {
                return Err(invalid("recovery document changed"));
            }
            if snapshot.generation() <= last.generation {
                return Ok(());
            }
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.current().document != snapshot.current().document)
        {
            return Err(invalid("recovery pending document changed"));
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.generation() >= snapshot.generation())
        {
            return Ok(());
        }
        self.pending = Some(snapshot.clone());
        self.first_pending.get_or_insert(now);
        self.last_edit = Some(now);
        Ok(())
    }
    pub fn due(&self, now: Instant) -> bool {
        self.pending.is_some()
            && (self
                .last_edit
                .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(2))
                || self
                    .first_pending
                    .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(30)))
    }
    pub fn flush_due(
        &mut self,
        now: Instant,
        cancel: &CancelToken,
    ) -> Result<Option<Revision>, FormatError> {
        if self.due(now) {
            self.flush(now, cancel)
        } else {
            Ok(None)
        }
    }
    pub fn flush(
        &mut self,
        now: Instant,
        cancel: &CancelToken,
    ) -> Result<Option<Revision>, FormatError> {
        self.flush_inner(now, cancel, &NoFault)
    }
    fn flush_inner(
        &mut self,
        now: Instant,
        cancel: &CancelToken,
        fault: &dyn RecoveryFault,
    ) -> Result<Option<Revision>, FormatError> {
        if self.uncertain {
            return Err(invalid("recovery outcome requires replay"));
        }
        let Some(capture) = self.pending.clone() else {
            return Ok(None);
        };
        // Native publication includes all originals, pages and tiles. Required
        // blobs are durable before the length/checksum journal publication.
        let path = self
            .directory
            .join(format!("pending-{}.vlys", Uuid::new_v4()));
        let used = std::fs::read_dir(&self.directory)?.try_fold(0u64, |sum, entry| {
            let meta = entry?.metadata()?;
            sum.checked_add(meta.len())
                .ok_or_else(|| std::io::Error::other("recovery size overflow"))
        })?;
        let mut save_options = self.options.clone();
        save_options.expected_fingerprint = None;
        save_options.disk_quota = save_options
            .disk_quota
            .saturating_sub(used)
            .saturating_sub(65536);
        let receipt = save_native(&capture, &path, &save_options, cancel).map_err(save_error)?;
        let final_path = self.directory.join(format!("{}.vlys", receipt.save_id));
        std::fs::rename(&path, &final_path)?;
        sync_directory(&self.directory)?;
        fault.at("native-durable")?;
        let record = Record {
            version: 1,
            sequence: self
                .sequence
                .checked_add(1)
                .ok_or(CoreError::SizeOverflow)?,
            parent: self.last.as_ref().map(|r| r.result),
            result: capture.project_hash(),
            document: capture.current().document,
            revision: capture.current().revision,
            generation: capture.generation(),
            file: receipt.save_id,
            summary: "Committed project roots".into(),
        };
        let bytes = canonical_bytes_in(&record, &capture.blobs().resources())?;
        let journal_path = self.directory.join("journal");
        reject_symlink(&journal_path)?;
        let mut journal_opts = OpenOptions::new();
        journal_opts.append(true).create(true);
        configure_private_nofollow(&mut journal_opts);
        let mut journal = journal_opts.open(&journal_path)?;
        self.uncertain = true;
        journal.write_all(&(bytes.len() as u32).to_le_bytes())?;
        fault.at("journal-length")?;
        journal.write_all(&bytes)?;
        fault.at("journal-body")?;
        journal.write_all(&ContentHash::bytes(&bytes).0)?;
        fault.at("journal-checksum")?;
        journal.sync_all()?;
        fault.at("journal-sync")?;
        sync_directory(&self.directory)?;
        fault.at("journal-directory-sync")?;
        self.sequence = record.sequence;
        self.last = Some(record);
        self.retained.push(receipt.save_id);
        self.pending = None;
        self.first_pending = None;
        self.last_edit = None;
        self.uncertain = false;
        self.records_since_checkpoint += 1;
        if self.records_since_checkpoint >= 100
            || now.saturating_duration_since(self.checkpoint_at) >= Duration::from_secs(300)
        {
            self.checkpoint_inner(now, fault)?;
        }
        Ok(Some(capture.current().revision))
    }
    fn checkpoint(&mut self, now: Instant) -> Result<(), FormatError> {
        self.checkpoint_inner(now, &NoFault)
    }
    fn checkpoint_inner(
        &mut self,
        now: Instant,
        fault: &dyn RecoveryFault,
    ) -> Result<(), FormatError> {
        let Some(record) = &self.last else {
            return Ok(());
        };
        self.uncertain = true;
        let body = serde_json::to_vec(record).map_err(|_| invalid("checkpoint encode"))?;
        let bytes = serde_json::to_vec(&Checkpoint {
            record: record.clone(),
            checksum: ContentHash::digest(b"recovery-checkpoint-v1", &body),
        })
        .map_err(|_| invalid("checkpoint encode"))?;
        let temp = self
            .directory
            .join(format!(".checkpoint-{}", Uuid::new_v4()));
        let mut temp_opts = OpenOptions::new();
        temp_opts.write(true).create_new(true);
        #[cfg(unix)]
        temp_opts.mode(0o600);
        let mut file = temp_opts.open(&temp)?;
        file.write_all(&bytes)?;
        fault.at("checkpoint-written")?;
        file.sync_all()?;
        drop(file);
        fault.at("checkpoint-file-sync")?;
        std::fs::rename(&temp, self.directory.join("checkpoint.json"))?;
        fault.at("checkpoint-renamed")?;
        sync_directory(&self.directory)?;
        fault.at("checkpoint-directory-sync")?;
        // Checkpoint references an already fsynced, self-contained native file.
        // Reclaim only after the checkpoint's rename and directory sync.
        let journal_path = self.directory.join("journal");
        reject_symlink(&journal_path)?;
        let mut journal_opts = OpenOptions::new();
        journal_opts.write(true).create(true).truncate(true);
        configure_private_nofollow(&mut journal_opts);
        let journal = journal_opts.open(&journal_path)?;
        journal.sync_all()?;
        fault.at("journal-reclaimed")?;
        let current = record.file;
        for id in &self.retained {
            if *id != current {
                match std::fs::remove_file(self.directory.join(format!("{id}.vlys"))) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        fault.at("blobs-reclaimed")?;
        sync_directory(&self.directory)?;
        fault.at("reclaim-directory-sync")?;
        self.retained = vec![current];
        self.records_since_checkpoint = 0;
        self.checkpoint_at = now;
        self.uncertain = false;
        Ok(())
    }
    /// Pruning is conservative: a receipt must cover the exact latest root.
    /// Later generations and other destinations/documents never lose recovery.
    pub fn prune_saved(
        &mut self,
        receipt: &SaveReceipt,
        now: Instant,
    ) -> Result<bool, FormatError> {
        if self.uncertain || self.pending.is_some() {
            return Ok(false);
        }
        let Some(last) = &self.last else {
            return Ok(false);
        };
        if !receipt.covers(last.document, last.generation, last.result) {
            return Ok(false);
        }
        // Keep the self-contained checkpoint even if the advisory native path
        // disappears immediately after save. Only covered journal records go.
        self.checkpoint(now)?;
        Ok(true)
    }
}

fn validate_record(record: &Record) -> Result<(), FormatError> {
    if record.version != 1
        || record.sequence == 0
        || record.file.get_version_num() != 4
        || record.summary.len() > 4096
    {
        return Err(invalid("recovery record version or identity"));
    }
    Ok(())
}
fn bounded_file(path: &Path, max: u64) -> Result<Vec<u8>, FormatError> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let file = opts.open(path)?;
    if file.metadata()?.len() > max {
        return Err(invalid("recovery metadata limit"));
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid("recovery metadata grew"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    fn document() -> (Document, MemoryBlobStore) {
        let store = MemoryBlobStore::memory(32 << 20).unwrap();
        let frame =
            LinearFrame::new(1, 1, vec![0.25, 0.5, 0.75, 1.], &ResourceLimits::default()).unwrap();
        let record = stage_frame(
            &frame,
            None,
            "recovery fault".into(),
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
        (
            Document::new(
                DocumentState::from_source(record.id(), &sources).unwrap(),
                sources,
                HistoryLimits::default(),
            )
            .unwrap(),
            store,
        )
    }
    fn edit(doc: &mut Document, name: &str) {
        doc.apply(
            doc.revision(),
            EditCommand::SetLayer {
                layer: doc.snapshot().state.roots()[0],
                patch: LayerPatch {
                    name: Some(name.into()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    }
    struct Crash(String);
    impl RecoveryFault for Crash {
        fn at(&self, point: &'static str) -> std::io::Result<()> {
            if self.0 == point {
                std::process::exit(77);
            }
            Ok(())
        }
    }
    struct Fail(&'static str);
    impl RecoveryFault for Fail {
        fn at(&self, point: &'static str) -> std::io::Result<()> {
            if point == self.0 {
                Err(std::io::Error::other("injected journal failure"))
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn failed_journal_acknowledgement_is_reconciled_before_retry_in_the_same_session() {
        for point in ["journal-length", "journal-sync"] {
            let root = std::env::temp_dir().join(format!("vlys-recovery-io-{}", Uuid::new_v4()));
            let (mut doc, store) = document();
            let mut session = RecoverySession::open_private(&root, SaveOptions::default()).unwrap();
            session.replay(&store, &CancelToken::default()).unwrap();
            let now = Instant::now();
            session.queue(&doc.capture_project().unwrap(), now).unwrap();
            session.flush(now, &CancelToken::default()).unwrap();
            edit(&mut doc, "after I/O failure");
            session.queue(&doc.capture_project().unwrap(), now).unwrap();
            assert!(session
                .flush_inner(now, &CancelToken::default(), &Fail(point))
                .is_err());
            assert!(session.flush(now, &CancelToken::default()).is_err());
            session.replay(&store, &CancelToken::default()).unwrap();
            session.flush(now, &CancelToken::default()).unwrap();
            drop(session);
            let mut session = RecoverySession::open_private(&root, SaveOptions::default()).unwrap();
            let recovered = session.replay(&store, &CancelToken::default()).unwrap();
            assert_eq!(recovered.status, ReplayStatus::Complete);
            assert_eq!(
                recovered.project.unwrap().document.project_hash().unwrap(),
                doc.project_hash().unwrap()
            );
            drop(session);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    #[test]
    fn crash_child() {
        let Ok(directory) = std::env::var("VLYS_TEST_RECOVERY_DIRECTORY") else {
            return;
        };
        let point = std::env::var("VLYS_TEST_RECOVERY_POINT").unwrap();
        let (mut doc, store) = document();
        let mut session =
            RecoverySession::open_private(Path::new(&directory), SaveOptions::default()).unwrap();
        session.replay(&store, &CancelToken::default()).unwrap();
        let now = Instant::now();
        edit(&mut doc, "before");
        session.queue(&doc.capture_project().unwrap(), now).unwrap();
        session.flush(now, &CancelToken::default()).unwrap();
        edit(&mut doc, "after");
        session.queue(&doc.capture_project().unwrap(), now).unwrap();
        let _ = session.flush_inner(
            now + Duration::from_secs(301),
            &CancelToken::default(),
            &Crash(point),
        );
        panic!("recovery crash boundary not reached");
    }
    #[test]
    fn process_exit_at_journal_checkpoint_and_reclamation_boundaries() {
        let root = std::env::temp_dir().join(format!("vlys-recovery-crash-{}", Uuid::new_v4()));
        private_dir(&root).unwrap();
        for point in [
            "native-durable",
            "journal-length",
            "journal-body",
            "journal-checksum",
            "journal-sync",
            "journal-directory-sync",
            "checkpoint-written",
            "checkpoint-file-sync",
            "checkpoint-renamed",
            "checkpoint-directory-sync",
            "journal-reclaimed",
            "blobs-reclaimed",
            "reclaim-directory-sync",
        ] {
            let directory = root.join(point);
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "recovery::tests::crash_child"])
                .env("VLYS_TEST_RECOVERY_DIRECTORY", &directory)
                .env("VLYS_TEST_RECOVERY_POINT", point)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(77),
                "{point}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let store = MemoryBlobStore::memory(32 << 20).unwrap();
            let mut session =
                RecoverySession::open_private(&directory, SaveOptions::default()).unwrap();
            let recovered = session.replay(&store, &CancelToken::default()).unwrap();
            assert_ne!(recovered.status, ReplayStatus::CorruptSequence, "{point}");
            let document = recovered.project.unwrap().document;
            let snapshot = document.snapshot();
            let actual_name = &snapshot
                .state
                .layer(snapshot.state.roots()[0])
                .unwrap()
                .name;
            let expected = if ["native-durable", "journal-length", "journal-body"].contains(&point)
            {
                "before"
            } else {
                "after"
            };
            assert_eq!(actual_name, expected, "{point}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
