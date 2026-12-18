use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use visualysium_core::*;
use visualysium_formats::{native::*, recovery::*};

fn document() -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let frame =
        LinearFrame::new(1, 1, vec![0.2, 0.4, 0.6, 1.], &ResourceLimits::default()).unwrap();
    let r = stage_frame(
        &frame,
        None,
        "generated".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![r.clone()], store.shared()).unwrap());
    (
        Document::new(
            DocumentState::from_source(r.id(), &sources).unwrap(),
            sources,
            HistoryLimits::default(),
        )
        .unwrap(),
        store,
    )
}
fn edit(doc: &mut Document, label: &str) {
    doc.apply(
        doc.revision(),
        EditCommand::SetLayer {
            layer: doc.snapshot().state.roots()[0],
            patch: LayerPatch {
                name: Some(label.into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
}
struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("vlys-recovery-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recovery_settings_retain_loaded_optional_owner_and_roundtrip_after_wrappers_drop() {
    let (doc, store) = document();
    let dir = Temp::new();
    let path = dir.0.join("optional.vlys");
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::json!({"nested": [{"bytes": "r".repeat(262144)}, [true, "ö☀"]]}),
    )]);
    let options = SaveOptions {
        optional_fields: OptionalFields::copy_in(&fields, &store.resources()).unwrap(),
        ..Default::default()
    };
    save_native(
        &doc.capture_project().unwrap(),
        &path,
        &options,
        &CancelToken::default(),
    )
    .unwrap();
    let resources = limits::Resources::new(16 << 20, 128 << 20, 1, 1).unwrap();
    let sink = MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    let retained = loaded.save_options();
    let recovery = Temp::new();
    let mut session = RecoverySession::open_private(&recovery.0, retained.clone()).unwrap();
    drop(retained);
    drop(loaded);
    sink.collect(&[]).unwrap();
    assert!(resources.cpu.used() >= 262144);
    assert_eq!(resources.scratch.used(), 0);
    session.replay(&store, &CancelToken::default()).unwrap();
    session
        .queue(&doc.capture_project().unwrap(), Instant::now())
        .unwrap();
    session
        .flush(Instant::now(), &CancelToken::default())
        .unwrap();
    assert!(resources.cpu.used() >= 262144);
    drop(session);
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    let mut reopened = RecoverySession::open_private(&recovery.0, SaveOptions::default()).unwrap();
    let replay = reopened.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(replay.project.as_ref().unwrap().optional_fields(), &fields);
    drop(replay);
    drop(reopened);
    sink.collect(&[]).unwrap();
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
}

#[test]
fn idle_schedule_durable_acknowledgement_and_restart_ignore_incomplete_tail() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    assert!(RecoverySession::open_private(&dir.0, SaveOptions::default()).is_err());
    session.replay(&store, &CancelToken::default()).unwrap();
    edit(&mut doc, "committed");
    let capture = doc.capture_project().unwrap();
    let now = Instant::now();
    session.queue(&capture, now).unwrap();
    assert!(!session.due(now + Duration::from_secs(1)));
    assert!(session.due(now + Duration::from_secs(2)));
    assert_eq!(
        session
            .flush_due(now + Duration::from_secs(2), &CancelToken::default())
            .unwrap(),
        Some(doc.revision())
    );
    let expected = capture.project_hash();
    drop(session);
    drop(capture);
    drop(doc);
    drop(store);
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.0.join("journal"))
        .unwrap()
        .write_all(&[8, 0])
        .unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut reopened = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    let replay = reopened.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(replay.status, ReplayStatus::IncompleteTail);
    assert_eq!(
        replay.project.unwrap().document.project_hash().unwrap(),
        expected
    );
    assert!(replay.recovered_through.is_some());
}

#[test]
fn gaussian_current_is_durable_self_contained_and_restores_undo_redo_after_restart() {
    let (mut doc, store) = document();
    let original = doc.snapshot().state_id;
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(ops::OperationKind::GaussianBlur { sigma_px: 1. }).unwrap(),
        },
    )
    .unwrap();
    let current = doc.snapshot().state_id;
    let expected = canonical_bytes(&doc.capture_project().unwrap()).unwrap();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    session
        .queue(&doc.capture_project().unwrap(), Instant::now())
        .unwrap();
    assert_eq!(
        session
            .flush(Instant::now(), &CancelToken::default())
            .unwrap(),
        Some(doc.revision())
    );
    drop(session);
    drop(doc);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    let replay = session.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(replay.status, ReplayStatus::Complete);
    let mut loaded = replay.project.unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        *expected
    );
    loaded.document.undo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, original);
    loaded.document.redo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, current);
}

#[test]
fn continuous_edits_flush_by_thirty_seconds_and_checkpoint_survives_lost_input() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    for second in 0..=30 {
        edit(&mut doc, &format!("revision {second}"));
        session
            .queue(
                &doc.capture_project().unwrap(),
                now + Duration::from_secs(second),
            )
            .unwrap();
        assert_eq!(session.due(now + Duration::from_secs(second)), second == 30);
    }
    session
        .flush(now + Duration::from_secs(301), &CancelToken::default())
        .unwrap();
    assert!(dir.0.join("checkpoint.json").exists());
    assert_eq!(std::fs::metadata(dir.0.join("journal")).unwrap().len(), 0);
    let hash = doc.project_hash().unwrap();
    drop(session);
    drop(doc);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    let replay = session.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(replay.status, ReplayStatus::Complete);
    assert_eq!(
        replay.project.unwrap().document.project_hash().unwrap(),
        hash
    );
}

#[test]
fn bad_checksum_stops_at_last_acknowledged_state_and_does_not_allow_append() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    let initial = doc.project_hash().unwrap();
    edit(&mut doc, "second");
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    drop(session);
    let path = dir.0.join("journal");
    let mut bytes = std::fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    let replay = session.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(replay.status, ReplayStatus::CorruptSequence);
    assert_eq!(
        replay.project.unwrap().document.project_hash().unwrap(),
        initial
    );
    assert!(session.queue(&doc.capture_project().unwrap(), now).is_err());
}

#[test]
fn old_native_receipt_cannot_prune_later_pending_recovery() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let recovery = dir.0.join("session");
    let mut session = RecoverySession::open_private(&recovery, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    let capture = doc.capture_project().unwrap();
    session.queue(&capture, now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    let receipt = save_native(
        &capture,
        &dir.0.join("project.vlys"),
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    edit(&mut doc, "later");
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    assert!(!session.prune_saved(&receipt, now).unwrap());
    session.flush(now, &CancelToken::default()).unwrap();
    assert!(!session.prune_saved(&receipt, now).unwrap());
}

#[test]
fn hundred_records_publish_checkpoint_before_reclaiming_old_native_roots() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    for index in 0..100 {
        edit(&mut doc, &format!("committed {index}"));
        session.queue(&doc.capture_project().unwrap(), now).unwrap();
        session.flush(now, &CancelToken::default()).unwrap();
    }
    assert!(dir.0.join("checkpoint.json").exists());
    assert_eq!(std::fs::metadata(dir.0.join("journal")).unwrap().len(), 0);
    let natives = std::fs::read_dir(&dir.0)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "vlys")
        })
        .count();
    assert_eq!(natives, 1);
    drop(session);
    drop(doc);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    let replay = session.replay(&sink, &CancelToken::default()).unwrap();
    assert!(replay.requires_save_as);
    let snapshot = replay.project.unwrap().document.snapshot();
    assert_eq!(
        snapshot
            .state
            .layer(snapshot.state.roots()[0])
            .unwrap()
            .name,
        "committed 99"
    );
    drop(session);
    let checkpoint_path = dir.0.join("checkpoint.json");
    let mut checkpoint: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&checkpoint_path).unwrap()).unwrap();
    checkpoint["record"]["sequence"] = 999.into();
    std::fs::write(&checkpoint_path, serde_json::to_vec(&checkpoint).unwrap()).unwrap();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    assert!(session.replay(&sink, &CancelToken::default()).is_err());
    assert!(checkpoint_path.exists());
}

#[test]
fn valid_checksum_cannot_hide_a_sequence_gap_or_wrong_parent() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let mut session = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    let previous = doc.project_hash().unwrap();
    edit(&mut doc, "second");
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    drop(session);
    let original = std::fs::read(dir.0.join("journal")).unwrap();
    let n = u32::from_le_bytes(original[..4].try_into().unwrap()) as usize;
    let offset = 4 + n + 32;
    let n = u32::from_le_bytes(original[offset..offset + 4].try_into().unwrap()) as usize;
    for field in ["sequence", "parent"] {
        let mut record: serde_json::Value =
            serde_json::from_slice(&original[offset + 4..offset + 4 + n]).unwrap();
        record[field] = if field == "sequence" {
            9.into()
        } else {
            "0".repeat(64).into()
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        let mut journal = original[..offset].to_vec();
        journal.extend((bytes.len() as u32).to_le_bytes());
        journal.extend(&bytes);
        journal.extend(ContentHash::bytes(&bytes).0);
        std::fs::write(dir.0.join("journal"), journal).unwrap();
        let sink = MemoryBlobStore::memory(64 << 20).unwrap();
        let mut reopened = RecoverySession::open_private(&dir.0, SaveOptions::default()).unwrap();
        let replay = reopened.replay(&sink, &CancelToken::default()).unwrap();
        assert_eq!(replay.status, ReplayStatus::CorruptSequence);
        assert_eq!(
            replay.project.unwrap().document.project_hash().unwrap(),
            previous
        );
    }
}
