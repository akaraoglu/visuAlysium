use std::{
    io::{Cursor, Read},
    sync::Arc,
};
use visualysium_core::ops::OperationKind;
use visualysium_core::*;
use visualysium_formats::native::*;

fn document() -> (Document, MemoryBlobStore) {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let original = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(b"independent original bytes"),
            1024,
            &CancelToken::default(),
        )
        .unwrap();
    let frame = LinearFrame::new(
        3,
        1,
        vec![-0.25, 2., 0.5, 0., 0.125, 0.25, 0.75, 1., 0., 0., 0., 0.5],
        &ResourceLimits::default(),
    )
    .unwrap();
    let record = stage_frame(
        &frame,
        Some(original),
        "native test".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(record.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    (doc, store)
}
struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("vlys-native-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn real_container_preserves_history_names_cursor_original_bits_and_render() {
    let (mut doc, store) = document();
    let named = doc
        .name_snapshot(doc.revision(), "original".into())
        .unwrap();
    let layer = doc.snapshot().state.roots()[0];
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer,
            at: 0,
            operation: Operation::new(OperationKind::Exposure { ev: 1. }).unwrap(),
        },
    )
    .unwrap();
    doc.undo().unwrap();
    let capture = doc.capture_project().unwrap();
    let expected = canonical_bytes(&capture).unwrap();
    let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
    let before = renderer
        .render(capture.current(), &CancelToken::default())
        .unwrap();
    let dir = Temp::new();
    let path = dir.0.join("complete.vlys");
    let receipt = save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(receipt.project_state, capture.project_hash());
    drop(doc);
    drop(capture);
    drop(renderer);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        &*expected
    );
    assert!(!loaded.document.project_dirty().unwrap());
    let renderer = Renderer::new(RendererConfig::default(), sink.shared(), None).unwrap();
    let after = renderer
        .render(&loaded.document.snapshot(), &CancelToken::default())
        .unwrap();
    assert_eq!(before.pixels(), after.pixels());
    assert_eq!(after.pixels()[0].to_bits(), (-0.25f32).to_bits());
    assert_eq!(after.pixels()[1].to_bits(), 2f32.to_bits());
    let snapshot = loaded.document.snapshot();
    let source = snapshot.sources.records().next().unwrap();
    let mut original = Vec::new();
    sink.open(source.original().unwrap())
        .unwrap()
        .read_to_end(&mut original)
        .unwrap();
    assert_eq!(original, b"independent original bytes");
    loaded.document.redo().unwrap();
    assert_ne!(loaded.document.snapshot().state_id, snapshot.state_id);
    loaded
        .document
        .restore_snapshot(loaded.document.revision(), named)
        .unwrap();
    assert_eq!(loaded.document.snapshot().state_id, snapshot.state_id);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
    archive.validate_header_consistency().unwrap();
    assert_eq!(archive.by_index(0).unwrap().name().unwrap(), "mimetype");
    let mut preview = Vec::new();
    archive
        .by_name("preview/merged.png")
        .unwrap()
        .read_to_end(&mut preview)
        .unwrap();
    let mut reader = png::Decoder::new(Cursor::new(preview)).read_info().unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    assert_eq!(pixels.len(), 12);
    assert_eq!(pixels[3], 0);
    assert_eq!(pixels[7], 255);
}

#[test]
fn capture_excludes_preview_and_unused_staging_and_preserves_optional_fields() {
    let (mut doc, store) = document();
    let frame = LinearFrame::new(1, 1, vec![1.; 4], &ResourceLimits::default()).unwrap();
    let unused = stage_frame(
        &frame,
        None,
        "unused".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    doc.install_source(unused).unwrap();
    let capture = doc.capture_project().unwrap();
    let tx = doc.begin(doc.revision(), "transient".into()).unwrap();
    doc.update(
        tx,
        EditCommand::SetLayer {
            layer: capture.current().state.roots()[0],
            patch: LayerPatch {
                name: Some("never persisted".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let dir = Temp::new();
    let path = dir.0.join("captured.vlys");
    let mut opts = SaveOptions::default();
    let fields = std::collections::BTreeMap::from([(
        "vendor_note".into(),
        serde_json::json!({"unicode": "ö☀", "v": [1, 2]}),
    )]);
    opts.optional_fields = OptionalFields::copy_in(&fields, &store.resources()).unwrap();
    save_native(
        &doc.capture_project().unwrap(),
        &path,
        &opts,
        &CancelToken::default(),
    )
    .unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        loaded.document.snapshot().state_id,
        capture.current().state_id
    );
    assert_eq!(loaded.document.snapshot().sources.records().len(), 1);
    assert_eq!(loaded.optional_fields(), &*opts.optional_fields);
    let second = dir.0.join("again.vlys");
    save_native(
        &loaded.document.capture_project().unwrap(),
        &second,
        &loaded.save_options(),
        &CancelToken::default(),
    )
    .unwrap();
    let again = load_native(
        &second,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(again.optional_fields(), &*opts.optional_fields);
}

#[test]
fn loaded_optional_settings_share_storage_until_the_last_owner_in_either_drop_order() {
    let (doc, store) = document();
    let dir = Temp::new();
    let path = dir.0.join("optional.vlys");
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::json!({"nested": [{"bytes": "q".repeat(262144)}, [null, true, "ö☀"]]}),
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
    for loaded_first in [false, true] {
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
        let alias = retained.clone();
        let charged = resources.cpu.used();
        let original = loaded.optional_fields()["future_vendor"]["nested"][0]["bytes"]
            .as_str()
            .unwrap();
        let bytes = alias.optional_fields["future_vendor"]["nested"][0]["bytes"]
            .as_str()
            .unwrap();
        // Both handles refer to the same physical string, not two uncharged copies.
        assert!(std::ptr::eq(original.as_ptr(), bytes.as_ptr()));
        assert!(std::ptr::eq(
            loaded.optional_fields(),
            &*retained.optional_fields
        ));
        assert_eq!(resources.cpu.used(), charged);
        assert_eq!(&*alias.optional_fields, &fields);
        let survivor = if loaded_first {
            drop(loaded);
            drop(retained);
            alias
        } else {
            drop(alias);
            drop(loaded);
            retained
        };
        sink.collect(&[]).unwrap();
        assert!(resources.cpu.used() >= 262144);
        assert_eq!(resources.scratch.used(), 0);
        assert_eq!(&*survivor.optional_fields, &fields);
        drop(survivor);
        sink.collect(&[]).unwrap();
        assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    }
}

#[test]
fn captured_request_keeps_loaded_optional_values_after_settings_disappear() {
    let (doc, store) = document();
    let dir = Temp::new();
    let path = dir.0.join("initial.vlys");
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::json!({"bytes": "q".repeat(262144), "array": [{"a": ["ö", 42]}]}),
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
    let capture = loaded.document.capture_project().unwrap();
    let saved = dir.0.join("captured.vlys");
    let mut coordinator = SaveCoordinator::default();
    let charged = resources.cpu.used();
    let request = coordinator.request(&capture, &saved, &retained).unwrap();
    assert_eq!(resources.cpu.used(), charged);
    drop(capture);
    drop(retained);
    drop(loaded);
    sink.collect(&[]).unwrap();
    assert!(resources.cpu.used() >= 262144);
    let receipt = request.execute(&CancelToken::default()).unwrap();
    drop(receipt);
    sink.collect(&[]).unwrap();
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    let again = load_native(
        &saved,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(again.optional_fields(), &fields);
    drop(again);
    sink.collect(&[]).unwrap();
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
}

#[test]
fn optional_copy_admits_nested_capacities_before_copy_and_releases_last_alias() {
    // Excess capacity matters even when the logical strings and arrays are small.
    let mut string = String::with_capacity(262144);
    string.push_str("retained");
    let mut array = Vec::with_capacity(4096);
    array.push(serde_json::Value::String(string));
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::Value::Object(serde_json::Map::from_iter([(
            "nested".into(),
            serde_json::Value::Array(array),
        )])),
    )]);
    let resources = limits::Resources::new(1024, 1 << 20, 1, 1).unwrap();
    assert!(OptionalFields::copy_in(&fields, &resources).is_err());
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    let resources = limits::Resources::new(4 << 20, 1 << 20, 1, 1).unwrap();
    let owner = OptionalFields::copy_in(&fields, &resources).unwrap();
    let charge = resources.cpu.used();
    assert!(charge >= 262144 + 4096 * std::mem::size_of::<serde_json::Value>());
    let separate = OptionalFields::copy_in(&fields, &resources).unwrap();
    assert_eq!(resources.cpu.used(), 2 * charge);
    assert_ne!(
        owner["future_vendor"]["nested"][0]
            .as_str()
            .unwrap()
            .as_ptr(),
        separate["future_vendor"]["nested"][0]
            .as_str()
            .unwrap()
            .as_ptr()
    );
    drop(separate);
    assert_eq!(resources.cpu.used(), charge);
    let alias = owner.clone();
    assert_eq!(resources.cpu.used(), charge);
    assert!(std::ptr::eq(&*owner, &*alias));
    drop(owner);
    assert_eq!(resources.cpu.used(), charge);
    assert_eq!(&*alias, &fields);
    drop(alias);
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    let lowered = limits::Resources::new(charge, 1 << 20, 1, 1).unwrap();
    let admitted = OptionalFields::copy_in(&fields, &lowered).unwrap();
    assert!(OptionalFields::copy_in(&fields, &lowered).is_err());
    assert_eq!(lowered.cpu.used(), charge);
    assert_eq!(&*admitted, &fields);
    drop(admitted);
    assert_eq!((lowered.cpu.used(), lowered.scratch.used()), (0, 0));
}

#[test]
fn highly_compressible_original_roundtrips_with_own_reader_limits() {
    let (doc, store) = document();
    let snapshot = doc.snapshot();
    let original = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![0; 2 << 20]),
            2 << 20,
            &CancelToken::default(),
        )
        .unwrap();
    let previous = snapshot.sources.records().next().unwrap();
    let record = SourceRecord::new(
        Some(original),
        previous.width(),
        previous.height(),
        previous.channels(),
        previous.tiles().to_vec(),
        "compressible".into(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(record.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let dir = Temp::new();
    let path = dir.0.join("compressible.vlys");
    save_native(
        &doc.capture_project().unwrap(),
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
}

#[test]
fn versioned_fixture_preserves_all_operations_blends_and_all_four_current_layer_kinds() {
    use std::collections::BTreeMap;
    #[derive(serde::Deserialize)]
    struct Fixture {
        schema: String,
        operations: Vec<OperationKind>,
        blends: Vec<BlendMode>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../results/T013-evidence/operations-v1.json"
    ))
    .unwrap();
    assert_eq!(fixture.schema, "visualysium-operation-fixture-1");
    assert_eq!(fixture.operations.len(), 18);
    assert_eq!(fixture.blends.len(), 16);
    let (base, store) = document();
    let base_snapshot = base.snapshot();
    let source = base_snapshot.state.source();
    let mut layers = Vec::new();
    let mut roots = Vec::new();
    for (index, blend) in fixture.blends.into_iter().enumerate() {
        let mut layer = Layer::raster(format!("blend-{index}"), source);
        layer.blend = blend;
        layer.opacity = 0.625;
        layer.visible = index == 0;
        layer.locked = index % 2 == 0;
        if index == 0 {
            if let LayerKind::Raster { ops, .. } = &mut layer.kind {
                for kind in &fixture.operations {
                    let mut operation = Operation::new(kind.clone()).unwrap();
                    operation.enabled = false;
                    ops.push(operation);
                }
            }
        }
        roots.push(layer.id);
        layers.push(layer);
    }
    let text = TextSpec {
        text: "Fallback ö".into(),
        runs: vec![TextRun {
            start: 0,
            end: 11,
            family: "AbsentFont".into(),
            style: "Book".into(),
            weight: 450,
            stretch: 1.1,
            size_px: 17.,
            colour: [0.1, 0.2, 0.3, 0.75],
            language: "fi".into(),
            direction: TextDirection::LeftToRight,
            font: FontIdentity {
                postscript_name: "AbsentFont-Book".into(),
                file_hash: Some(ContentHash([9; 32])),
            },
        }],
        alignment: TextAlignment::Center,
        line_spacing: 1.2,
        layout_width: 33.,
        transform: Homography::default(),
        engine: "fixture-text".into(),
        engine_version: "1".into(),
        fallback_hash: source.0,
    };
    let mut text_layer = Layer::raster("text fallback".into(), source);
    text_layer.kind = LayerKind::Text {
        spec: text,
        fallback: source,
    };
    text_layer.visible = false;
    roots.push(text_layer.id);
    layers.push(text_layer);
    let mut metadata = Metadata::default();
    metadata
        .fields
        .insert("copyright".into(), "Independent fixture ©".into());
    let state = DocumentState::new(
        CanvasSpec::new(3, 1).unwrap(),
        roots,
        layers,
        None,
        ProfileSet::default(),
        metadata,
        &base_snapshot.sources,
    )
    .unwrap();
    let mut doc = Document::new(
        state,
        base_snapshot.sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    let mut group = Layer::raster("isolated group".into(), source);
    group.kind = LayerKind::Group { children: vec![] };
    let group_id = group.id;
    doc.apply(
        doc.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 0,
            layer: Box::new(group),
        },
    )
    .unwrap();
    let mut adjustment = Layer::raster("adjustment".into(), source);
    adjustment.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Brightness { amount: 0.1 }).unwrap()],
    };
    let adjustment_id = adjustment.id;
    doc.apply(
        doc.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 1,
            layer: Box::new(adjustment),
        },
    )
    .unwrap();
    let full_root = doc.snapshot().state_id;
    doc.name_snapshot(doc.revision(), "all typed layer kinds".into())
        .unwrap();
    let capture = doc.capture_project().unwrap();
    let expected = canonical_bytes(&capture).unwrap();
    let dir = Temp::new();
    let path = dir.0.join("typed.vlys");
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    drop(doc);
    drop(base);
    drop(base_snapshot);
    drop(capture);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert_eq!(
        &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        &*expected
    );
    loaded.document.undo().unwrap();
    loaded.document.undo().unwrap();
    assert!(loaded
        .document
        .snapshot()
        .state
        .layer(adjustment_id)
        .is_err());
    loaded.document.redo().unwrap();
    loaded.document.redo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, full_root);
    let restored = loaded.document.snapshot();
    assert!(matches!(
        restored.state.layer(group_id).unwrap().kind,
        LayerKind::Group { .. }
    ));
    assert!(matches!(
        restored.state.layer(adjustment_id).unwrap().kind,
        LayerKind::Adjustment { .. }
    ));
    // No font file was required by its identity fingerprint.
    assert!(sink.open(ContentHash([9; 32])).is_err());
    let state: serde_json::Value =
        serde_json::from_slice(&canonical_bytes(&*restored.state).unwrap()).unwrap();
    let mut counts = BTreeMap::new();
    for layer in state["layers"].as_object().unwrap().values() {
        let name = layer["kind"].as_object().unwrap().keys().next().unwrap();
        *counts.entry(name.clone()).or_insert(0) += 1;
    }
    assert_eq!(counts.get("Raster"), Some(&16));
    assert_eq!(counts.get("Text"), Some(&1));
    assert_eq!(counts.get("Group"), Some(&1));
    assert_eq!(counts.get("Adjustment"), Some(&1));
}

#[test]
fn reads_independently_authored_v1_container_and_hash_vectors() {
    use std::io::Write;
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../results/T013-evidence/independent-v1.json"
    ))
    .unwrap();
    let decode = |key: &str| {
        let text = fixture[key].as_str().unwrap();
        (0..text.len())
            .step_by(2)
            .map(|n| u8::from_str_radix(&text[n..n + 2], 16).unwrap())
            .collect::<Vec<_>>()
    };
    let dir = Temp::new();
    let path = dir.0.join("independent.vlys");
    let mut archive = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);
    archive.start_file("mimetype", opts).unwrap();
    archive
        .write_all(b"application/x-visualysium-project")
        .unwrap();
    archive.start_file("manifest.json", opts).unwrap();
    archive
        .write_all(&serde_json::to_vec(&fixture["manifest"]).unwrap())
        .unwrap();
    archive
        .start_file(
            "blobs/sha256/bd669af2c58e0e0514054fb764d4cb7df06a1491ec8071a9e3bcb203cbd0591d",
            opts,
        )
        .unwrap();
    archive
        .write_all(&serde_json::to_vec(&fixture["state"]).unwrap())
        .unwrap();
    archive
        .start_file(
            "blobs/sha256/e4b1e7c8d772574a4e647ab9f3dd7515f7efaeda9b7daf9015d3d28f12354777",
            opts,
        )
        .unwrap();
    archive.write_all(&decode("tile_hex")).unwrap();
    archive.start_file("preview/merged.png", opts).unwrap();
    archive.write_all(&decode("png_hex")).unwrap();
    archive.finish().unwrap();
    let sink = MemoryBlobStore::memory(32 << 20).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    let capture = loaded.document.capture_project().unwrap();
    let expected_project: ContentHash = serde_json::from_str(
        "\"529e91f5bfeb2961127b0084e89742554dcdb723acc8eccd72adb3be43434a0e\"",
    )
    .unwrap();
    assert_eq!(capture.project_hash(), expected_project);
    let frame = Renderer::new(RendererConfig::default(), sink.shared(), None)
        .unwrap()
        .render(capture.current(), &CancelToken::default())
        .unwrap();
    assert_eq!(frame.pixels(), &[0., 0., 0., 1.]);
    let rewrite = dir.0.join("rewritten.vlys");
    save_native(
        &capture,
        &rewrite,
        &loaded.save_options(),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        load_native(
            &rewrite,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default()
        )
        .unwrap()
        .document
        .project_hash()
        .unwrap(),
        expected_project
    );
}

#[test]
fn profiles_metadata_selection_masks_clips_transforms_raw_provenance_and_cow_are_self_contained() {
    use std::collections::BTreeMap;
    let (base, store) = document();
    let snapshot = base.snapshot();
    let mut records = snapshot.sources.records().cloned().collect::<Vec<_>>();
    let profile_bytes =
        visualysium_formats::icc::rgb_profile_in(RgbSpace::LinearRec2020, &store.resources())
            .unwrap();
    let profile = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(&*profile_bytes),
            profile_bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let source = records
        .remove(0)
        .with_provenance(SourceProvenance {
            engine: "LibRaw".into(),
            engine_version: "0.21.2-fixture".into(),
            decode: Some(DecodeSettings {
                format: "RAW".into(),
                version: 1,
                parameters: b"{\"white_balance\":\"camera\",\"highlight\":3}".to_vec(),
            }),
            input_profile: Some(profile),
            orientation: 1,
            warnings: vec!["fixture provenance".into()],
        })
        .unwrap();
    let mask_tile =
        LinearTile::with_channels(3, 1, 1, &[0., 0.5, 1.], &ResourceLimits::default()).unwrap();
    let mask_bytes = mask_tile.encode();
    let mask_hash = store
        .put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&mask_bytes),
            mask_bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let mask = SourceRecord::new(
        None,
        3,
        1,
        1,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash: mask_hash,
            width: 3,
            height: 1,
            channels: 1,
            byte_length: mask_bytes.len() as u32,
        }],
        "generated mask".into(),
    )
    .unwrap();
    let sources =
        Arc::new(SourceStore::new(vec![source.clone(), mask.clone()], store.shared()).unwrap());
    let overlay_tile = LinearTile::new(
        3,
        1,
        vec![0.9, 0.8, 0.7, 1., 0.5, 0.4, 0.3, 0.5, -1., 2., 3., 0.],
        &ResourceLimits::default(),
    )
    .unwrap();
    let overlay_bytes = overlay_tile.encode();
    let overlay_hash = store
        .put(
            BlobKind::LinearPixels,
            &mut Cursor::new(&overlay_bytes),
            overlay_bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap();
    let metadata_blob = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(b"exact inert XMP"),
            15,
            &CancelToken::default(),
        )
        .unwrap();
    let mut first = Layer::raster("overlay base".into(), source.id());
    if let LayerKind::Raster { edits, .. } = &mut first.kind {
        *edits = TileOverlay(BTreeMap::from([(
            TileCoord { x: 0, y: 0, mip: 0 },
            overlay_hash,
        )]));
    }
    let mut second = Layer::raster("masked clipped transformed".into(), source.id());
    second.visible = false;
    second.clipped_to = Some(first.id);
    second.transform = Homography::new([1., 0., 0.5, 0., 1., 0.25, 0., 0., 1.]).unwrap();
    second.mask = Some(MaskRef {
        source: mask.id(),
        enabled: true,
        mask_to_owner: Homography::default(),
    });
    let first_id = first.id;
    let second_id = second.id;
    let state = DocumentState::new(
        CanvasSpec {
            width: 3,
            height: 1,
            dpi_x: 144.,
            dpi_y: 150.,
        },
        vec![first.id, second.id],
        vec![first, second],
        Some(MaskRef {
            source: mask.id(),
            enabled: true,
            mask_to_owner: Homography::default(),
        }),
        ProfileSet {
            input: Some(profile),
            output: Some(profile),
            proof: Some(profile),
        },
        Metadata {
            fields: BTreeMap::from([("namespace:field".into(), "ö text".into())]),
            original_exif: Some(metadata_blob),
            original_iptc: None,
            original_xmp: Some(metadata_blob),
        },
        &sources,
    )
    .unwrap();
    let doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    let capture = doc.capture_project().unwrap();
    let state_bytes = canonical_bytes(&*capture.current().state).unwrap();
    let dir = Temp::new();
    let path = dir.0.join("all-fields.vlys");
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    drop(capture);
    drop(doc);
    drop(base);
    drop(snapshot);
    drop(store);
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    let snap = loaded.document.snapshot();
    assert_eq!(&*canonical_bytes(&*snap.state).unwrap(), &*state_bytes);
    assert_eq!(
        snap.sources
            .record(source.id())
            .unwrap()
            .typed_provenance()
            .decode
            .as_ref()
            .unwrap()
            .parameters,
        b"{\"white_balance\":\"camera\",\"highlight\":3}"
    );
    assert_eq!(
        snap.state.layer(second_id).unwrap().clipped_to,
        Some(first_id)
    );
    assert_eq!(snap.state.canvas().dpi_x, 144.);
    let mut bytes = Vec::new();
    sink.open(overlay_hash)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, overlay_bytes);
    bytes.clear();
    sink.open(mask_hash)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, mask_bytes);
}

#[test]
fn save_readback_does_not_need_room_to_restage_a_pinned_original() {
    let store = MemoryBlobStore::memory(1 << 20).unwrap();
    let original = store
        .put(
            BlobKind::Original,
            &mut Cursor::new(vec![17; 900_000]),
            900_000,
            &CancelToken::default(),
        )
        .unwrap();
    let frame = LinearFrame::new(1, 1, vec![0., 0., 0., 1.], &ResourceLimits::default()).unwrap();
    let r = stage_frame(
        &frame,
        Some(original),
        "near resident ceiling".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![r.clone()], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(r.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let dir = Temp::new();
    save_native(
        &doc.capture_project().unwrap(),
        &dir.0.join("project.vlys"),
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    assert!(store.resident_bytes() < 1 << 20);
}

#[test]
fn isolated_empty_group_has_preview_and_preserves_all_typed_state() {
    let (mut doc, _) = document();
    let mut group = Layer::raster("valid group".into(), doc.snapshot().state.source());
    group.kind = LayerKind::Group { children: vec![] };
    doc.apply(
        doc.revision(),
        EditCommand::InsertLayer {
            parent: None,
            at: 1,
            layer: Box::new(group),
        },
    )
    .unwrap();
    let capture = doc.capture_project().unwrap();
    let before = canonical_bytes(&capture).unwrap();
    let dir = Temp::new();
    let path = dir.0.join("project.vlys");
    std::fs::write(&path, b"existing destination").unwrap();
    save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(loaded.preview_available);
    assert!(matches!(loaded.preview_status, PreviewStatus::Available));
    assert_eq!(
        *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        *before
    );
    let mut archive = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
    assert!(archive.by_name("preview/merged.png").is_ok());
    let mut manifest = String::new();
    archive
        .by_name("manifest.json")
        .unwrap()
        .read_to_string(&mut manifest)
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["preview"], "merged-srgb8-v1");
    assert_eq!(
        *canonical_bytes(&doc.capture_project().unwrap()).unwrap(),
        *before
    );
}

#[test]
fn actual_current_all_operation_and_blend_variants_preserve_exact_roots_and_undo_redo() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        operations: Vec<OperationKind>,
        blends: Vec<BlendMode>,
    }
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../results/T013-evidence/operations-v1.json"
    ))
    .unwrap();
    let dir = Temp::new();
    let mut supported = 0;
    let mut unavailable = 0;
    for case in 0..34 {
        let (mut doc, _store) = document();
        let original = doc.snapshot().state_id;
        let layer = doc.snapshot().state.roots()[0];
        if case < 18 {
            doc.apply(
                doc.revision(),
                EditCommand::SetOperation {
                    layer,
                    at: 0,
                    operation: Operation::new(fixture.operations[case].clone()).unwrap(),
                },
            )
            .unwrap();
        } else {
            doc.apply(
                doc.revision(),
                EditCommand::SetLayer {
                    layer,
                    patch: LayerPatch {
                        blend: Some(fixture.blends[case - 18]),
                        ..Default::default()
                    },
                },
            )
            .unwrap();
        }
        let current = doc.snapshot().state_id;
        let named = doc
            .name_snapshot(doc.revision(), format!("current-{case}"))
            .unwrap();
        let capture = doc.capture_project().unwrap();
        let expected = canonical_bytes(&capture).unwrap();
        let path = dir.0.join(format!("current-{case}.vlys"));
        save_native(
            &capture,
            &path,
            &SaveOptions::default(),
            &CancelToken::default(),
        )
        .unwrap();
        let sink = MemoryBlobStore::memory(64 << 20).unwrap();
        let mut loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        let is_supported = true;
        assert_eq!(loaded.preview_available, is_supported, "case {case}");
        if is_supported {
            supported += 1
        } else {
            unavailable += 1
        }
        assert_eq!(
            *canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
            *expected,
            "case {case}"
        );
        loaded.document.undo().unwrap();
        loaded.document.undo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, original);
        loaded.document.redo().unwrap();
        loaded.document.redo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, current);
        loaded
            .document
            .restore_snapshot(loaded.document.revision(), named)
            .unwrap();
        assert_eq!(loaded.document.snapshot().state_id, current);
    }
    assert_eq!((supported, unavailable), (34, 0));
}

#[test]
fn actual_numeric_preview_failure_preserves_destination_instead_of_omitting_png() {
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    let frame =
        LinearFrame::new(1, 1, vec![f32::MAX, 0., 0., 1.], &ResourceLimits::default()).unwrap();
    let source = stage_frame(
        &frame,
        None,
        "finite HDR".into(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![source.clone()], store.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(source.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(OperationKind::Exposure { ev: 1. }).unwrap(),
        },
    )
    .unwrap();
    let capture = doc.capture_project().unwrap();
    let expected = canonical_bytes(&capture).unwrap();
    let dir = Temp::new();
    let path = dir.0.join("preserved.vlys");
    std::fs::write(&path, b"old destination").unwrap();
    assert!(matches!(
        save_native(
            &capture,
            &path,
            &SaveOptions::default(),
            &CancelToken::default()
        ),
        Err(SaveError::BeforeReplace(
            visualysium_formats::FormatError::Core(CoreError::NumericFailure)
        ))
    ));
    assert_eq!(std::fs::read(path).unwrap(), b"old destination");
    assert_eq!(
        *canonical_bytes(&doc.capture_project().unwrap()).unwrap(),
        *expected
    );
}
