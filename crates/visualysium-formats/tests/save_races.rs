use std::{io::Cursor, sync::Arc};
use visualysium_core::*;
use visualysium_formats::native::*;

fn document() -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    let frame =
        LinearFrame::new(1, 1, vec![0.25, 0.5, 0.75, 1.], &ResourceLimits::default()).unwrap();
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
        let p = std::env::temp_dir().join(format!("vlys-races-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn stale_capture_and_out_of_order_save_as_receipts_do_not_clear_new_edits() {
    let (mut doc, _) = document();
    let dir = Temp::new();
    let mut coordinator = SaveCoordinator::default();
    let early = doc.capture_project().unwrap();
    let old = coordinator
        .request(&early, &dir.0.join("old.vlys"), &SaveOptions::default())
        .unwrap();
    edit(&mut doc, "later");
    let latest = doc.capture_project().unwrap();
    let new = coordinator
        .request(&latest, &dir.0.join("new.vlys"), &SaveOptions::default())
        .unwrap();
    let new_receipt = new.execute(&CancelToken::default()).unwrap();
    edit(&mut doc, "newer still");
    assert!(coordinator.acknowledge(&mut doc, &new_receipt).unwrap());
    assert!(doc.document_dirty());
    assert!(doc.project_dirty().unwrap());
    let old_receipt = old.execute(&CancelToken::default()).unwrap();
    assert!(!coordinator.acknowledge(&mut doc, &old_receipt).unwrap());
    assert_eq!(coordinator.active_path().unwrap(), dir.0.join("new.vlys"));
    assert_eq!(new_receipt.state, latest.current().state_id);
    assert_ne!(new_receipt.state, doc.snapshot().state_id);
}

#[test]
fn same_destination_requests_detect_the_actual_preimage_and_external_changes() {
    let (mut doc, store) = document();
    let dir = Temp::new();
    let path = dir.0.join("project.vlys");
    let mut coordinator = SaveCoordinator::default();
    let first = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap();
    edit(&mut doc, "second");
    let second = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap();
    first.execute(&CancelToken::default()).unwrap();
    let error = second.execute(&CancelToken::default()).unwrap_err();
    let SaveError::DestinationChanged { retained_temp } = error else {
        panic!("{error:?}")
    };
    assert!(retained_temp.exists());
    let offered = load_native(
        &retained_temp,
        &LoadOptions::default(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        offered.document.snapshot().state_id,
        doc.snapshot().state_id
    );
    let request = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap();
    std::fs::write(&path, b"external change").unwrap();
    assert!(matches!(
        request.execute(&CancelToken::default()),
        Err(SaveError::DestinationChanged { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"external change");
}

#[test]
fn cancellation_and_quota_preserve_destination_and_clean_temps() {
    let (doc, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("old.vlys");
    std::fs::write(&path, b"old destination").unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        save_native(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
            &cancel
        ),
        Err(SaveError::BeforeReplace(_))
    ));
    let options = SaveOptions {
        disk_quota: 1,
        ..Default::default()
    };
    assert!(save_native(
        &doc.capture_project().unwrap(),
        &path,
        &options,
        &CancelToken::default()
    )
    .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"old destination");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    // Export/storage activity never enters the native receipt baseline.
    let store = MemoryBlobStore::memory(1024).unwrap();
    store
        .put(
            BlobKind::Original,
            &mut Cursor::new(b"export"),
            6,
            &CancelToken::default(),
        )
        .unwrap();
}

#[test]
fn two_threads_serialized_per_destination_never_publish_partial_native_files() {
    let (doc, store) = document();
    let dir = Temp::new();
    let path = dir.0.join("concurrent.vlys");
    let capture = doc.capture_project().unwrap();
    let mut coordinator = SaveCoordinator::default();
    let a = coordinator
        .request(&capture, &path, &SaveOptions::default())
        .unwrap();
    let b = coordinator
        .request(&capture, &path, &SaveOptions::default())
        .unwrap();
    let a = std::thread::spawn(move || a.execute(&CancelToken::default()));
    let b = std::thread::spawn(move || b.execute(&CancelToken::default()));
    let outcomes = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|r| matches!(r, Err(SaveError::DestinationChanged { .. })))
            .count(),
        1
    );
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        loaded.document.project_hash().unwrap(),
        capture.project_hash()
    );
}

#[test]
fn acknowledged_destination_is_protected_against_changes_between_saves() {
    let (mut doc, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("project.vlys");
    let mut coordinator = SaveCoordinator::default();
    assert!(coordinator.needs_save(&doc).unwrap());
    let receipt = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap()
        .execute(&CancelToken::default())
        .unwrap();
    assert!(coordinator.acknowledge(&mut doc, &receipt).unwrap());
    assert!(!coordinator.needs_save(&doc).unwrap());
    std::fs::write(&path, b"external replacement between saves").unwrap();
    edit(&mut doc, "new committed state");
    let request = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap();
    assert!(matches!(
        request.execute(&CancelToken::default()),
        Err(SaveError::DestinationChanged { .. })
    ));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"external replacement between saves"
    );
    assert!(coordinator.needs_save(&doc).unwrap());
}
