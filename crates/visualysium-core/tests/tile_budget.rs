use std::{
    io::{Cursor, Read, Seek, SeekFrom, Write},
    sync::Arc,
};
use visualysium_core::*;
#[test]
fn spill_integrity_pinning_independent_readers_and_quota() {
    let store = MemoryBlobStore::spill(std::env::temp_dir().as_path(), 32, 64).unwrap();
    let a = store
        .put(
            BlobKind::Original,
            &mut Cursor::new([1; 32]),
            32,
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(
        store.flush(),
        Err(CoreError::ResourceLimit(LimitKind::Spill))
    );
    assert!(store.open(a).is_ok());
    assert_eq!(
        store.disk_bytes(),
        0,
        "a 64-byte quota cannot publish a payload plus index"
    );
    let directory = store.directory().unwrap();
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
    // Integrity/pinning uses a separate store; the tiny quota rejection above is retained.
    let store = MemoryBlobStore::spill(std::env::temp_dir().as_path(), 32, 4096).unwrap();
    let cancel = CancelToken::default();
    let a = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![1; 32]),
            32,
            &cancel,
        )
        .unwrap();
    let lease = store.pin(&[a]).unwrap();
    let b = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![2; 32]),
            32,
            &cancel,
        )
        .unwrap();
    assert_eq!(store.spill_bytes(), 32);
    assert_eq!(store.resident_bytes(), 32);
    assert_eq!(store.collect(&[b]).unwrap(), 0);
    let mut first = store.open(a).unwrap();
    let mut second = store.open(a).unwrap();
    first.seek(SeekFrom::Start(7)).unwrap();
    assert_eq!(second.stream_position().unwrap(), 0);
    let mut bytes = vec![];
    second.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, vec![1; 32]);
    drop(first);
    drop(second);
    drop(lease);
    assert_eq!(store.collect(&[b]).unwrap(), 1);
    let c = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![3; 32]),
            32,
            &cancel,
        )
        .unwrap();
    let _d = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![4; 32]),
            32,
            &cancel,
        )
        .unwrap();
    let before = store.resident_bytes();
    assert_eq!(
        store
            .put(
                BlobKind::Original,
                &mut Cursor::new(vec![5; 4097]),
                4097,
                &cancel
            )
            .unwrap_err(),
        CoreError::ResourceLimit(LimitKind::Spill)
    );
    assert_eq!(store.resident_bytes(), before);
    let path = store
        .directory()
        .unwrap()
        .join(c.0.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.write_all(&[9]).unwrap();
    drop(f);
    assert!(matches!(
        store.open(c),
        Err(CoreError::StorageFailure(StorageError::Corrupt))
    ));
    let directory = store.directory().unwrap();
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}
#[test]
fn aggregate_reservations_release_and_refuse_partial_holds() {
    let pool = limits::ResourcePool::new(1024).unwrap();
    let a = pool.reserve(700).unwrap();
    assert!(pool.reserve(400).is_err());
    assert_eq!(pool.used(), 700);
    drop(a);
    assert_eq!(pool.used(), 0);
    let _b = pool.reserve(1024).unwrap();
    assert_eq!(pool.peak(), 1024);
}
#[test]
fn large_original_streams_without_resident_copy_and_cancel_does_not_publish() {
    let store = MemoryBlobStore::spill(std::env::temp_dir().as_path(), 32, 1024 * 1024).unwrap();
    let bytes = vec![42u8; 65536];
    let cancel = CancelToken::default();
    let hash = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(&bytes),
            bytes.len() as u64,
            &cancel,
        )
        .unwrap();
    assert_eq!(hash, ContentHash::digest(b"original-v1", &bytes));
    assert_eq!(store.resident_bytes(), 0);
    assert_eq!(store.spill_bytes(), 65536);
    let mut read = vec![];
    store.open(hash).unwrap().read_to_end(&mut read).unwrap();
    assert_eq!(read, bytes);
    cancel.cancel();
    let before = store.spill_bytes();
    assert_eq!(
        store
            .put(
                BlobKind::Original,
                &mut Cursor::new(&bytes),
                bytes.len() as u64,
                &cancel
            )
            .unwrap_err(),
        CoreError::Cancelled
    );
    assert_eq!(store.spill_bytes(), before);
    let directory = store.directory().unwrap();
    drop(store);
    std::fs::remove_dir_all(directory).unwrap();
}
#[test]
fn tiled_100mp_layered_history_under_small_resident_budget() {
    let resources =
        limits::Resources::new(12 * 1_048_576, 32 * 1_048_576, 1_048_576, 1_048_576).unwrap();
    let store = MemoryBlobStore::spill_in(
        std::env::temp_dir().as_path(),
        3 * 1_048_576,
        128 * 1_048_576,
        resources.clone(),
    )
    .unwrap();
    let cancel = CancelToken::default();
    let mut index = vec![];
    // Generate a 100MP source tilewise, with 64 repeated patterns and exact
    // independent edge tiles. No monolithic image or oracle is allocated.
    for y in 0..40 {
        for x in 0..40 {
            let coord = TileCoord { x, y, mip: 0 };
            let (w, h) = tile_extent(10000, 10000, coord).unwrap();
            let v = ((x + y * 40) % 64) as f32 / 64.;
            let pixels = (0..w * h).flat_map(|_| [-v, 2. + v, 0.5, 0.75]).collect();
            let tile = LinearTile::new(w, h, pixels, &ResourceLimits::default()).unwrap();
            let bytes = tile.encode();
            let hash = store
                .put(
                    BlobKind::LinearPixels,
                    &mut Cursor::new(&bytes),
                    bytes.len() as u64,
                    &cancel,
                )
                .unwrap();
            assert_eq!(hash, tile.hash());
            index.push(TileEntry {
                coord,
                hash,
                width: w as u16,
                height: h as u16,
                channels: 4,
                byte_length: bytes.len() as u32,
            });
        }
    }
    let record = SourceRecord::new(
        None,
        10000,
        10000,
        4,
        index,
        "100MP generated tilewise".into(),
    )
    .unwrap();
    let hashes: Vec<_> = record.tiles().iter().map(|t| t.hash).collect();
    let source = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let first = Layer::raster("first".into(), source);
    let second = Layer::raster("second".into(), source);
    let layer = second.id;
    let state = DocumentState::new(
        CanvasSpec::new(10000, 10000).unwrap(),
        vec![first.id, second.id],
        vec![first, second],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    let old = doc.snapshot();
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer,
            at: 0,
            operation: Operation::new(ops::OperationKind::Exposure { ev: 1. }).unwrap(),
        },
    )
    .unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.snapshot().state_id, old.state_id);
    let before_capture = resources.cpu.used();
    let capture = doc.capture_project().unwrap();
    assert!(resources.cpu.used() - before_capture < 64 * 1024);
    assert_eq!(capture.roots().count(), 3);
    serde_json::to_writer(std::io::sink(), &capture).unwrap();
    assert_eq!(store.collect(&[]).unwrap(), 0);
    let renderer = Renderer::new(
        RendererConfig {
            cpu_resident: 8 * 1_048_576,
            threads: 1,
            ..Default::default()
        },
        store.shared(),
        None,
    )
    .unwrap();
    let r = renderer
        .submit(RenderRequest {
            snapshot: doc.snapshot(),
            preview: None,
            view_epoch: 1,
            roi: RectI {
                x: 9984,
                y: 9984,
                width: 16,
                height: 16,
            },
            mip: 0,
            purpose: RenderPurpose::Export,
            quality: Quality::Full,
            colour: ColourPipeline::working(),
            cancel: cancel.clone(),
        })
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(r.pixels.tiles.len(), 1);
    for (i, t) in old
        .sources
        .record(source)
        .unwrap()
        .tiles()
        .iter()
        .enumerate()
    {
        let mut bytes = vec![];
        store.open(t.hash).unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(ContentHash::bytes(&bytes), hashes[i]);
    }
    assert!(store.resident_bytes() <= 3 * 1_048_576);
    assert!(renderer.resident_peak() <= 8 * 1_048_576);
    assert!(resources.cpu.peak() <= 12 * 1_048_576);
    assert!(resources.cpu.used() > store.resident_bytes());
    println!(
        "100MP shared ownership; source resident={} spill={} render peak={} tiles={}",
        store.resident_bytes(),
        store.spill_bytes(),
        renderer.resident_peak(),
        hashes.len()
    );
    println!(
        "shared CPU used={} peak={}",
        resources.cpu.used(),
        resources.cpu.peak()
    );
    let directory = store.directory().unwrap();
    drop(r);
    drop(renderer);
    drop(doc);
    drop(old);
    assert_eq!(
        store.collect(&[]).unwrap(),
        0,
        "capture alone pins current and retained history"
    );
    drop(capture);
    drop(store);
    assert_eq!(resources.cpu.used(), 0);
    std::fs::remove_dir_all(directory).unwrap();
}
