//! T014: public-file acceptance. Expectations come from persistence.md and
//! explicit f64 formulas; the Python oracle never calls the production reader.
use sha2::{Digest, Sha256};
use std::{
    io::{Cursor, Read},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use visualysium_core::{ops::*, *};
use visualysium_formats::{native::*, recovery::*};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "vlys-T014-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn python(args: &[&Path]) -> serde_json::Value {
    let output = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(root().join("tests/acceptance/native_archive_oracle.py"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "oracle: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn put(store: &MemoryBlobStore, kind: BlobKind, bytes: &[u8]) -> ContentHash {
    store
        .put(
            kind,
            &mut Cursor::new(bytes),
            bytes.len() as u64,
            &CancelToken::default(),
        )
        .unwrap()
}
fn raw_hash(bytes: &[u8]) -> ContentHash {
    ContentHash(Sha256::digest(bytes).into())
}
fn tile(w: u16, h: u16, channels: u8, sample: &[f32]) -> Vec<u8> {
    let mut b = b"VLYSTILE".to_vec();
    b.extend(1u16.to_le_bytes());
    b.extend(w.to_le_bytes());
    b.extend(h.to_le_bytes());
    b.extend([channels, 1]);
    for _ in 0..u32::from(w) * u32::from(h) {
        for f in sample {
            b.extend(f.to_le_bytes());
        }
    }
    b
}
const PIXELS: [f32; 16] = [
    -0.0, -0.25, 2., 0., 0.125, 0.25, 0.375, 0.5, 0.25, 0.125, 0.0625, 1., 2., -0.125, 0.5, 0.25,
];
fn document() -> (Document, MemoryBlobStore, Vec<u8>) {
    let store = MemoryBlobStore::memory(64 << 20).unwrap();
    let original = b"T014 owned original, hidden RGB and signed zero".to_vec();
    let hash = put(&store, BlobKind::Original, &original);
    let mut bytes = tile(4, 1, 4, &[0.; 4]);
    for (i, f) in PIXELS.iter().enumerate() {
        bytes[16 + i * 4..20 + i * 4].copy_from_slice(&f.to_le_bytes());
    }
    let hash_tile = put(&store, BlobKind::LinearPixels, &bytes);
    assert_eq!(hash_tile, raw_hash(&bytes));
    let record = SourceRecord::new(
        Some(hash),
        4,
        1,
        4,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash: hash_tile,
            width: 4,
            height: 1,
            channels: 4,
            byte_length: bytes.len() as u32,
        }],
        "T014 independent binary fixture".into(),
    )
    .unwrap();
    let sources = Arc::new(SourceStore::new(vec![record.clone()], store.shared()).unwrap());
    let doc = Document::new(
        DocumentState::from_source(record.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    (doc, store, bytes)
}
fn rename(doc: &mut Document, name: &str) {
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
fn exposure(doc: &mut Document, ev: f32) {
    doc.apply(
        doc.revision(),
        EditCommand::SetOperation {
            layer: doc.snapshot().state.roots()[0],
            at: 0,
            operation: Operation::new(OperationKind::Exposure { ev }).unwrap(),
        },
    )
    .unwrap();
}
fn preview_formula(ev: f64) -> Vec<u8> {
    let matrix = [
        [1.6604910021, -0.5876411388, -0.0728498633],
        [-0.1245504745, 1.1328998971, -0.0083494226],
        [-0.0181507634, -0.1005788980, 1.1187296614],
    ];
    PIXELS
        .chunks_exact(4)
        .flat_map(|p| {
            // This is a direct single-raster copy with a point operation, without
            // compositing/filtering. Straight hidden RGB may be copied; its visible
            // premultiplied contribution remains exactly zero.
            let rgb: [f64; 3] = std::array::from_fn(|i| f64::from(p[i]) * ev.exp2());
            let mut rgba = Vec::new();
            for row in matrix {
                let x: f64 = row.iter().zip(rgb).map(|(a, b)| a * b).sum();
                let v = x.signum()
                    * if x.abs() <= 0.0031308 {
                        12.92 * x.abs()
                    } else {
                        1.055 * x.abs().powf(1. / 2.4) - 0.055
                    };
                rgba.push((v.clamp(0., 1.) * 255.).round_ties_even() as u8);
            }
            rgba.push((f64::from(p[3]) * 255.).round_ties_even() as u8);
            rgba
        })
        .collect()
}

#[test]
fn independent_zip_hash_png_captured_history_and_later_undo_redo() {
    let (mut doc, store, expected_tile) = document();
    let base = doc.snapshot().state_id;
    let named = doc
        .name_snapshot(doc.revision(), "T014 base ö".into())
        .unwrap();
    exposure(&mut doc, 1.);
    let exposed = doc.snapshot().state_id;
    doc.undo().unwrap(); // retain a future entry beyond the cursor
    let capture = doc.capture_project().unwrap();
    let project: serde_json::Value =
        serde_json::from_slice(&canonical_bytes(&capture).unwrap()).unwrap();
    let dir = Temp::new();
    let expected = dir.0.join("expected.json");
    std::fs::write(
        &expected,
        serde_json::to_vec(&serde_json::json!({
            "project":project, "preview_rgba":preview_formula(0.)
        }))
        .unwrap(),
    )
    .unwrap();
    let mut coordinator = SaveCoordinator::default();
    let path = dir.0.join("capture.vlys");
    let request = coordinator
        .request(&capture, &path, &SaveOptions::default())
        .unwrap();
    // The public request owns N while the document advances; collection cannot
    // reclaim N's originals, state pages or pixel blobs.
    rename(&mut doc, "N+1 after immutable request");
    exposure(&mut doc, 2.); // mutable current now has visibly different pixels
    store.collect(&[]).unwrap();
    let receipt = std::thread::spawn(move || request.execute(&CancelToken::default()).unwrap())
        .join()
        .unwrap();
    assert!(coordinator.acknowledge(&mut doc, &receipt).unwrap());
    assert!(doc.project_dirty().unwrap());
    assert_eq!(receipt.project_state, capture.project_hash());
    assert_eq!(receipt.state, base);
    assert_eq!(receipt.durability, Durability::Durable);
    assert_eq!(
        Some(receipt.destination_fingerprint.clone()),
        FileFingerprint::inspect(&path).unwrap()
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let oracle = python(&[Path::new("inspect"), &path, &expected]);
    println!("T014 independent archive {}", oracle);
    drop(doc);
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
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap()
        )
        .unwrap(),
        project
    );
    let snap = loaded.document.snapshot();
    let record = snap.sources.records().next().unwrap();
    let mut bytes = Vec::new();
    sink.open(record.tiles()[0].hash)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert_eq!(bytes, expected_tile); // includes signed zero and transparent hidden RGB
    loaded.document.redo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, exposed);
    let frame = Renderer::new(RendererConfig::default(), sink.shared(), None)
        .unwrap()
        .render(&loaded.document.snapshot(), &CancelToken::default())
        .unwrap();
    for (p, original) in frame.pixels().chunks_exact(4).zip(PIXELS.chunks_exact(4)) {
        let expected = [
            f64::from(original[0]) * 2.,
            f64::from(original[1]) * 2.,
            f64::from(original[2]) * 2.,
        ];
        for i in 0..3 {
            // numerics.md compares straight RGB only for covered samples,
            // premultiplied RGB everywhere.
            assert!(((f64::from(p[i]) - expected[i]) * f64::from(p[3])).abs() < 1e-6);
            if p[3] > 1e-8 {
                assert!((f64::from(p[i]) - expected[i]).abs() < 1e-6);
            }
        }
        assert_eq!(p[3].to_bits(), original[3].to_bits());
    }
    loaded.document.undo().unwrap();
    loaded
        .document
        .restore_snapshot(loaded.document.revision(), named)
        .unwrap();
    assert_eq!(loaded.document.snapshot().state_id, base);
}

#[test]
fn independent_malformed_corpus_limits_and_preexisting_roots() {
    let (doc, _, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("good.vlys");
    save_native(
        &doc.capture_project().unwrap(),
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    let corpus = dir.0.join("corpus");
    let cases = python(&[Path::new("corpus"), &path, &corpus]);
    let (existing, sink, _) = document();
    let root_before = existing.project_hash().unwrap();
    let source = existing
        .snapshot()
        .sources
        .records()
        .next()
        .unwrap()
        .clone();
    let baseline_cpu = sink.resources().cpu.used();
    for case in cases.as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let p = corpus.join(format!("{name}.vlys"));
        let result = load_native(&p, &LoadOptions::default(), &sink, &CancelToken::default());
        assert_eq!(
            result.is_ok(),
            case["accepted"].as_bool().unwrap(),
            "{name}: {:?}",
            result.as_ref().err()
        );
        if name == "future-algorithm" {
            assert!(matches!(
                result.as_ref().err(),
                Some(visualysium_formats::FormatError::Core(
                    CoreError::UnsupportedAlgorithm { version: 2, .. }
                ))
            ));
        }
        if case["preview"].as_bool().unwrap() {
            let preview = load_native_preview(
                &p,
                &LoadOptions::default(),
                &sink.resources(),
                &CancelToken::default(),
            )
            .unwrap();
            assert_eq!((preview.width, preview.height), (4, 1));
        }
        assert_eq!(existing.project_hash().unwrap(), root_before);
        drop(result);
        sink.collect(&[]).unwrap();
        assert!(sink.open(source.tiles()[0].hash).is_ok());
        assert!(sink.open(source.original().unwrap()).is_ok());
        assert_eq!(sink.resources().scratch.used(), 0, "{name}");
        assert_eq!(
            sink.resources().cpu.used(),
            baseline_cpu,
            "{name}: failed/finished load leaked a retained owner"
        );
        println!(
            "T014 corpus {name}: {}",
            if case["accepted"] == true {
                "loaded"
            } else {
                "rejected"
            }
        );
    }
    for name in [
        "entries",
        "central",
        "manifest",
        "aggregate",
        "input",
        "entry",
        "original",
        "state",
    ] {
        let mut options = LoadOptions::default();
        match name {
            "entries" => options.limits.entries = 1,
            "central" => options.limits.central_directory = 1,
            "manifest" => options.limits.manifest = 1,
            "aggregate" => options.limits.aggregate = 1,
            "input" => options.limits.input = 1,
            "entry" => options.limits.entry = 1,
            "original" => options.limits.original = 1,
            "state" => options.limits.state_page = 1,
            _ => unreachable!(),
        }
        assert!(
            load_native(&path, &options, &sink, &CancelToken::default()).is_err(),
            "{name}"
        );
        assert_eq!(sink.resources().scratch.used(), 0);
    }
    let resources = limits::Resources::new(32 << 20, 1, 1, 1).unwrap();
    let bounded = MemoryBlobStore::with_resources(resources.clone(), 16 << 20, 0, None).unwrap();
    assert!(load_native(
        &path,
        &LoadOptions::default(),
        &bounded,
        &CancelToken::default()
    )
    .is_err());
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
}

#[test]
fn loaded_save_options_and_its_clone_retain_optional_json_charge() {
    let (doc, store, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("optional.vlys");
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::json!({"bytes":"q".repeat(262144)}),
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
    drop(options);
    drop(doc);
    drop(store);
    for keep_alias in [false, true] {
        let resources = limits::Resources::new(16 << 20, 128 << 20, 1, 1).unwrap();
        let sink = MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
        let loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        let charged = resources.cpu.used();
        assert!(charged >= 262144);
        let retained = loaded.save_options();
        assert_eq!(
            resources.cpu.used(),
            charged,
            "settings must share admission"
        );
        let alias = retained.clone();
        assert_eq!(resources.cpu.used(), charged, "clone must share admission");
        // Only after proving physical identity may the three handles count as
        // one allocation. Both map and contained string must be shared.
        assert!(std::ptr::eq(
            loaded.optional_fields(),
            &*retained.optional_fields
        ));
        assert!(std::ptr::eq(
            loaded.optional_fields(),
            &*alias.optional_fields
        ));
        let original = loaded.optional_fields()["future_vendor"]["bytes"]
            .as_str()
            .unwrap();
        let pointer = original.as_ptr();
        for settings in [&retained, &alias] {
            assert_eq!(
                settings.optional_fields["future_vendor"]["bytes"]
                    .as_str()
                    .unwrap()
                    .as_ptr(),
                pointer
            );
            assert_eq!(&*settings.optional_fields, &fields);
        }
        drop(loaded);
        let survivor = if keep_alias {
            drop(retained);
            alias
        } else {
            drop(alias);
            retained
        };
        sink.collect(&[]).unwrap();
        let bytes = survivor.optional_fields["future_vendor"]["bytes"]
            .as_str()
            .unwrap();
        assert_eq!(bytes.as_ptr(), pointer);
        assert_eq!(bytes.len(), 262144);
        assert!(bytes.bytes().all(|b| b == b'q'));
        assert_eq!(&*survivor.optional_fields, &fields);
        assert!(resources.cpu.used() >= bytes.len());
        assert_eq!(resources.scratch.used(), 0);
        println!(
            "T014 optional JSON keep_alias={keep_alias} shared=true retained={} charged={}",
            bytes.len(),
            resources.cpu.used()
        );
        drop(survivor);
        sink.collect(&[]).unwrap();
        assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    }

    // Independent copy admission uses the actual producing pool. Distinct
    // storage requires a distinct reservation, including while an owner lives.
    let measured = limits::Resources::new(4 << 20, 1 << 20, 1, 1).unwrap();
    let first = OptionalFields::copy_in(&fields, &measured).unwrap();
    let charge = measured.cpu.used();
    let second = OptionalFields::copy_in(&fields, &measured).unwrap();
    assert_eq!(measured.cpu.used(), 2 * charge);
    assert_ne!(
        first["future_vendor"]["bytes"].as_str().unwrap().as_ptr(),
        second["future_vendor"]["bytes"].as_str().unwrap().as_ptr()
    );
    drop(first);
    drop(second);
    assert_eq!((measured.cpu.used(), measured.scratch.used()), (0, 0));
    let lowered = limits::Resources::new(charge, 1 << 20, 1, 1).unwrap();
    let owner = OptionalFields::copy_in(&fields, &lowered).unwrap();
    let pointer = owner["future_vendor"]["bytes"].as_str().unwrap().as_ptr();
    assert!(OptionalFields::copy_in(&fields, &lowered).is_err());
    assert_eq!(lowered.cpu.used(), charge);
    assert_eq!(&*owner, &fields);
    assert_eq!(
        owner["future_vendor"]["bytes"].as_str().unwrap().as_ptr(),
        pointer
    );
    let alias = owner.clone();
    assert_eq!(lowered.cpu.used(), charge);
    drop(owner);
    assert_eq!(&*alias, &fields);
    assert_eq!(lowered.cpu.used(), charge);
    drop(alias);
    assert_eq!((lowered.cpu.used(), lowered.scratch.used()), (0, 0));
}

#[test]
fn optional_json_captured_request_and_recovery_outlive_originating_wrappers() {
    let (doc, store, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("optional.vlys");
    let fields = std::collections::BTreeMap::from([(
        "future_vendor".into(),
        serde_json::json!({"bytes":"q".repeat(262144),"nested":[null,true,{"unicode":"ö☀","n":42}]}),
    )]);
    let options = SaveOptions {
        optional_fields: OptionalFields::copy_in(&fields, &store.resources()).unwrap(),
        ..Default::default()
    };
    let capture = doc.capture_project().unwrap();
    let expected = canonical_bytes(&capture).unwrap().to_vec();
    let optional_expected = dir.0.join("optional-expected.json");
    std::fs::write(&optional_expected, serde_json::to_vec(&fields).unwrap()).unwrap();
    let inspect = |saved: &Path| {
        let oracle = python(&[Path::new("inspect"), saved]);
        assert_eq!(
            oracle["project"],
            serde_json::from_slice::<serde_json::Value>(&expected).unwrap()
        );
        let output = Command::new("python3")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .args([
                "-c",
                "import json,sys,zipfile; expected=json.load(open(sys.argv[2])); manifest=json.loads(zipfile.ZipFile(sys.argv[1]).read('manifest.json')); assert {k:manifest[k] for k in expected} == expected",
            ])
            .arg(saved)
            .arg(&optional_expected)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "independent optional JSON comparison: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    save_native(&capture, &path, &options, &CancelToken::default()).unwrap();
    drop(capture);
    drop(options);
    drop(doc);
    drop(store);
    for recovery in [false, true] {
        let resources = limits::Resources::new(16 << 20, 128 << 20, 1, 1).unwrap();
        let sink = MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
        let loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        let settings = loaded.save_options();
        let capture = loaded.document.capture_project().unwrap();
        let charged = resources.cpu.used();
        let saved = dir.0.join("captured.vlys");
        let private = Temp::new();
        if recovery {
            let mut session = RecoverySession::open_private(&private.0, settings.clone()).unwrap();
            assert_eq!(resources.cpu.used(), charged);
            session.replay(&sink, &CancelToken::default()).unwrap();
            session.queue(&capture, Instant::now()).unwrap();
            drop(capture);
            drop(settings);
            drop(loaded);
            sink.collect(&[]).unwrap();
            assert!(resources.cpu.used() >= 262144);
            assert_eq!(resources.scratch.used(), 0);
            session
                .flush(Instant::now(), &CancelToken::default())
                .unwrap();
            assert!(resources.cpu.used() >= 262144);
            drop(session);
        } else {
            let mut coordinator = SaveCoordinator::default();
            let request = coordinator.request(&capture, &saved, &settings).unwrap();
            assert_eq!(resources.cpu.used(), charged);
            drop(capture);
            drop(settings);
            drop(loaded);
            drop(coordinator);
            sink.collect(&[]).unwrap();
            assert!(resources.cpu.used() >= 262144);
            assert_eq!(resources.scratch.used(), 0);
            let receipt = request.execute(&CancelToken::default()).unwrap();
            assert_eq!(receipt.durability, Durability::Durable);
            drop(receipt);
            inspect(&saved);
        }
        sink.collect(&[]).unwrap();
        assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
        if recovery {
            let mut reopened =
                RecoverySession::open_private(&private.0, SaveOptions::default()).unwrap();
            let replay = reopened.replay(&sink, &CancelToken::default()).unwrap();
            assert_eq!(replay.status, ReplayStatus::Complete);
            assert!(replay.requires_save_as);
            let project = replay.project.as_ref().unwrap();
            assert_eq!(project.optional_fields(), &fields);
            assert_eq!(
                &*canonical_bytes(&project.document.capture_project().unwrap()).unwrap(),
                &expected
            );
            // Exercise resave from the recovered optional owner as well.
            save_native(
                &project.document.capture_project().unwrap(),
                &saved,
                &project.save_options(),
                &CancelToken::default(),
            )
            .unwrap();
            inspect(&saved);
            drop(replay);
            drop(reopened);
        }
        let again = load_native(
            &saved,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(again.optional_fields(), &fields);
        assert_eq!(
            &*canonical_bytes(&again.document.capture_project().unwrap()).unwrap(),
            &expected
        );
        drop(again);
        sink.collect(&[]).unwrap();
        assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
        println!("T014 optional JSON delayed recovery={recovery}: exact project and values, final CPU/scratch zero");
    }
}

#[test]
fn durable_recovery_actual_child_restart_with_private_xdg_and_lost_originals() {
    let dir = Temp::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_writer_child", "--nocapture"])
        .env("VLYS_T014_RECOVERY_ROOT", &dir.0)
        .env("XDG_STATE_HOME", dir.0.join("state"))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(79),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.0.join("expected.json")).unwrap()).unwrap();
    let session_path = PathBuf::from(metadata["session"].as_str().unwrap());
    fn private_tree(path: &Path) {
        for item in std::fs::read_dir(path).unwrap() {
            let p = item.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            assert!(!m.file_type().is_symlink());
            assert_eq!(
                m.permissions().mode() & 0o777,
                if m.is_dir() { 0o700 } else { 0o600 },
                "{}",
                p.display()
            );
            if m.is_dir() {
                private_tree(&p);
            }
        }
    }
    private_tree(&dir.0.join("state").join("visualysium"));
    let sink = MemoryBlobStore::memory(64 << 20).unwrap();
    let mut session = RecoverySession::open_private(&session_path, SaveOptions::default()).unwrap();
    assert!(RecoverySession::open_private(&session_path, SaveOptions::default()).is_err());
    let recovered = session.replay(&sink, &CancelToken::default()).unwrap();
    assert_eq!(recovered.status, ReplayStatus::Complete);
    assert!(recovered.requires_save_as);
    let mut loaded = recovered.project.unwrap();
    let project: serde_json::Value = serde_json::from_slice(
        &canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(project, metadata["project"]);
    assert_eq!(
        serde_json::to_value(recovered.recovered_through).unwrap(),
        project["revision"]
    );
    let before = loaded.document.snapshot().state_id;
    loaded.document.undo().unwrap();
    assert_ne!(loaded.document.snapshot().state_id, before);
    loaded.document.redo().unwrap();
    assert_eq!(loaded.document.snapshot().state_id, before);
    println!(
        "T014 actual child exit=79 recovered revision={} project={}",
        project["revision"], project["project_hash"]
    );
}

#[test]
fn recovery_writer_child() {
    let Some(directory) = std::env::var_os("VLYS_T014_RECOVERY_ROOT") else {
        return;
    };
    let directory = PathBuf::from(directory);
    let (mut doc, store, _) = document();
    let mut session =
        RecoverySession::create(doc.snapshot().document, SaveOptions::default()).unwrap();
    let mut other =
        RecoverySession::create(doc.snapshot().document, SaveOptions::default()).unwrap();
    assert_ne!(session.directory(), other.directory());
    session.replay(&store, &CancelToken::default()).unwrap();
    other.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    for second in 0..=30 {
        rename(&mut doc, &format!("continuous {second}"));
        session
            .queue(
                &doc.capture_project().unwrap(),
                now + Duration::from_secs(second),
            )
            .unwrap();
        assert_eq!(session.due(now + Duration::from_secs(second)), second == 30);
    }
    session
        .flush_due(now + Duration::from_secs(30), &CancelToken::default())
        .unwrap()
        .unwrap();
    exposure(&mut doc, 1.);
    let capture = doc.capture_project().unwrap();
    session
        .queue(&capture, now + Duration::from_secs(31))
        .unwrap();
    assert!(!session.due(now + Duration::from_secs(32)));
    assert!(session.due(now + Duration::from_secs(33)));
    session
        .flush_due(now + Duration::from_secs(33), &CancelToken::default())
        .unwrap()
        .unwrap();
    let path = directory.join("native.vlys");
    let receipt = save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
    assert!(session
        .prune_saved(&receipt, now + Duration::from_secs(34))
        .unwrap());
    rename(&mut doc, "later dirty recovery survives older receipt");
    let later = doc.capture_project().unwrap();
    session
        .queue(&later, now + Duration::from_secs(35))
        .unwrap();
    assert!(!session
        .prune_saved(&receipt, now + Duration::from_secs(36))
        .unwrap());
    session
        .flush(now + Duration::from_secs(37), &CancelToken::default())
        .unwrap();
    assert!(!session
        .prune_saved(&receipt, now + Duration::from_secs(38))
        .unwrap());
    assert!(other.directory().join("session.lock").exists());
    std::fs::remove_file(path).unwrap(); // owned temporary destination only
    std::fs::write(directory.join("expected.json"), serde_json::to_vec(&serde_json::json!({
        "session":session.directory(), "project":serde_json::from_slice::<serde_json::Value>(&canonical_bytes(&later).unwrap()).unwrap()
    })).unwrap()).unwrap();
    std::process::exit(79); // no destructor or graceful recovery shutdown
}

fn typed_fixture() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../fixtures/native/typed-v1.json")).unwrap()
}

#[test]
fn independent_all_operation_and_blend_current_roots_and_available_previews() {
    let fixture = typed_fixture();
    assert_eq!(fixture["operations"].as_array().unwrap().len(), 18);
    assert_eq!(fixture["blends"].as_array().unwrap().len(), 16);
    let dir = Temp::new();
    for case in 0..34 {
        let (mut doc, store, _) = document();
        let initial = doc.snapshot().state_id;
        let layer = doc.snapshot().state.roots()[0];
        if case < 18 {
            doc.apply(
                doc.revision(),
                EditCommand::SetOperation {
                    layer,
                    at: 0,
                    operation: Operation::new(
                        serde_json::from_value(fixture["operations"][case].clone()).unwrap(),
                    )
                    .unwrap(),
                },
            )
            .unwrap();
        } else {
            doc.apply(
                doc.revision(),
                EditCommand::SetLayer {
                    layer,
                    patch: LayerPatch {
                        blend: Some(
                            serde_json::from_value(fixture["blends"][case - 18].clone()).unwrap(),
                        ),
                        ..Default::default()
                    },
                },
            )
            .unwrap();
        }
        let state = doc.snapshot().state_id;
        doc.name_snapshot(doc.revision(), format!("T014 typed current {case}"))
            .unwrap();
        let capture = doc.capture_project().unwrap();
        let expected = canonical_bytes(&capture).unwrap().to_vec();
        let path = dir.0.join(format!("case-{case}.vlys"));
        save_native(
            &capture,
            &path,
            &SaveOptions::default(),
            &CancelToken::default(),
        )
        .unwrap();
        let oracle = python(&[Path::new("inspect"), &path]);
        let preview_dimensions = (
            oracle["preview"]["width"].as_u64(),
            oracle["preview"]["height"].as_u64(),
        );
        assert_eq!(preview_dimensions, (Some(4), Some(1)), "case {case}");
        let sink = MemoryBlobStore::memory(64 << 20).unwrap();
        let mut loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        assert!(loaded.preview_available);
        assert_eq!(loaded.preview_status, PreviewStatus::Available);
        let preview = load_native_preview(
            &path,
            &LoadOptions::default(),
            &sink.resources(),
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!((preview.width, preview.height), (4, 1), "case {case}");
        assert_eq!(
            &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
            &expected
        );
        loaded.document.undo().unwrap(); // snapshot naming is a separate record
        loaded.document.undo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, initial);
        loaded.document.redo().unwrap();
        loaded.document.redo().unwrap();
        assert_eq!(loaded.document.snapshot().state_id, state);
        println!(
            "T014 typed current {case}: project={} archive={}",
            capture
                .project_hash()
                .0
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            oracle["archive_sha256"]
        );
        drop(store);
    }
}

#[test]
fn full_tree_masks_selection_cow_text_fonts_profiles_metadata_and_each_named_page() {
    use std::collections::BTreeMap;
    let (base, store, _) = document();
    let base_snapshot = base.snapshot();
    let original_record = base_snapshot.sources.records().next().unwrap();
    let profile =
        visualysium_formats::icc::rgb_profile_in(RgbSpace::LinearRec2020, &store.resources())
            .unwrap();
    let profile_bytes = profile.to_vec();
    let profile_hash = put(&store, BlobKind::Original, &profile_bytes);
    let record = original_record
        .clone()
        .with_provenance(SourceProvenance {
            engine: "T014 frozen RAW development".into(),
            engine_version: "fixture 1".into(),
            decode: Some(DecodeSettings {
                format: "RAW".into(),
                version: 1,
                parameters: br#"{"camera_wb":true,"highlight":2}"#.to_vec(),
            }),
            input_profile: Some(profile_hash),
            orientation: 1,
            warnings: vec!["immutable normalized fallback".into()],
        })
        .unwrap();
    let mask_bytes = tile(4, 1, 1, &[0.5]);
    let mask_hash = put(&store, BlobKind::LinearPixels, &mask_bytes);
    let mask = SourceRecord::new(
        None,
        4,
        1,
        1,
        vec![TileEntry {
            coord: TileCoord { x: 0, y: 0, mip: 0 },
            hash: mask_hash,
            width: 4,
            height: 1,
            channels: 1,
            byte_length: mask_bytes.len() as u32,
        }],
        "T014 selection mask".into(),
    )
    .unwrap();
    let sources =
        Arc::new(SourceStore::new(vec![record.clone(), mask.clone()], store.shared()).unwrap());
    let metadata = b"T014 exact inert EXIF IPTC XMP; namespace:unknown";
    let metadata_hash = put(&store, BlobKind::Original, metadata);
    let overlay_bytes = tile(4, 1, 4, &[-0.5, 4., -0.0, 0.25]);
    let overlay = put(&store, BlobKind::LinearPixels, &overlay_bytes);
    let fixture = typed_fixture();
    let mut layers = Vec::new();
    let mut roots = Vec::new();
    for (i, mode) in fixture["blends"].as_array().unwrap().iter().enumerate() {
        let mut l = Layer::raster(format!("independent blend {i}"), record.id());
        l.blend = serde_json::from_value(mode.clone()).unwrap();
        l.opacity = 0.75;
        l.visible = i == 0;
        l.locked = i % 2 == 1;
        if i == 0 {
            if let LayerKind::Raster { ops, edits, .. } = &mut l.kind {
                for value in fixture["operations"].as_array().unwrap() {
                    let mut operation =
                        Operation::new(serde_json::from_value(value.clone()).unwrap()).unwrap();
                    operation.enabled = false;
                    ops.push(operation);
                }
                *edits = TileOverlay(BTreeMap::from([(
                    TileCoord { x: 0, y: 0, mip: 0 },
                    overlay,
                )]));
            }
        } else {
            l.clipped_to = Some(roots[0]);
            l.mask = Some(MaskRef {
                source: mask.id(),
                enabled: true,
                mask_to_owner: Homography::default(),
            });
            l.transform = Homography::new([1., 0., 0.25, 0., 1., -0.5, 0., 0., 1.]).unwrap();
        }
        roots.push(l.id);
        layers.push(l);
    }
    let mut text = Layer::raster("text child with absent font".into(), record.id());
    text.kind = LayerKind::Text {
        fallback: record.id(),
        spec: TextSpec {
            text: "T014 ö".into(),
            runs: vec![TextRun {
                start: 0,
                end: 7,
                family: "/missing/T014-font".into(),
                style: "Book".into(),
                weight: 500,
                stretch: 1.25,
                size_px: 19.,
                colour: [0.5, 0.25, 0.125, 0.75],
                language: "fi".into(),
                direction: TextDirection::RightToLeft,
                font: FontIdentity {
                    postscript_name: "Absent-T014".into(),
                    file_hash: Some(ContentHash([14; 32])),
                },
            }],
            alignment: TextAlignment::Right,
            line_spacing: 1.5,
            layout_width: 100.,
            transform: Homography::default(),
            engine: "independent-text".into(),
            engine_version: "1".into(),
            fallback_hash: record.id().0,
        },
    };
    let mut adjustment = Layer::raster("adjustment child".into(), record.id());
    adjustment.kind = LayerKind::Adjustment {
        ops: vec![Operation::new(OperationKind::Brightness { amount: -0.25 }).unwrap()],
    };
    let mut group = Layer::raster("isolated parent".into(), record.id());
    group.kind = LayerKind::Group {
        children: vec![text.id, adjustment.id],
    };
    roots.push(group.id);
    layers.extend([text, adjustment, group]);
    let state = DocumentState::new(
        CanvasSpec {
            width: 4,
            height: 1,
            dpi_x: 144.,
            dpi_y: 96.,
        },
        roots,
        layers,
        Some(MaskRef {
            source: mask.id(),
            enabled: true,
            mask_to_owner: Homography::default(),
        }),
        ProfileSet {
            input: Some(profile_hash),
            output: Some(profile_hash),
            proof: Some(profile_hash),
        },
        Metadata {
            fields: BTreeMap::from([("unknown:namespace".into(), "kept © ö".into())]),
            original_exif: Some(metadata_hash),
            original_iptc: Some(metadata_hash),
            original_xmp: Some(metadata_hash),
        },
        &sources,
    )
    .unwrap();
    let mut doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    doc.name_snapshot(doc.revision(), "tree before rename".into())
        .unwrap();
    rename(&mut doc, "tree after rename");
    doc.name_snapshot(doc.revision(), "tree after rename".into())
        .unwrap();
    doc.undo().unwrap(); // current names differ from the retained after page
    let capture = doc.capture_project().unwrap();
    let expected = canonical_bytes(&capture).unwrap().to_vec();
    let dir = Temp::new();
    let path = dir.0.join("full-tree.vlys");
    let fields = std::collections::BTreeMap::from([(
        "vendor_future".into(),
        serde_json::json!({"text":"T014 ö","v":[1,2]}),
    )]);
    let options = SaveOptions {
        optional_fields: OptionalFields::copy_in(&fields, &store.resources()).unwrap(),
        ..Default::default()
    };
    save_native(&capture, &path, &options, &CancelToken::default()).unwrap();
    for role in ["profile", "metadata"] {
        let mut bounded = LoadOptions::default();
        if role == "profile" {
            bounded.limits.profile = 1;
        } else {
            bounded.limits.metadata = 1;
        }
        let resources = limits::Resources::new(8 << 20, 32 << 20, 1, 1).unwrap();
        let bounded_sink =
            MemoryBlobStore::with_resources(resources.clone(), 4 << 20, 0, None).unwrap();
        assert!(
            load_native(&path, &bounded, &bounded_sink, &CancelToken::default()).is_err(),
            "{role}"
        );
        bounded_sink.collect(&[]).unwrap();
        assert_eq!(
            (resources.cpu.used(), resources.scratch.used()),
            (0, 0),
            "{role}"
        );
    }
    let oracle = python(&[Path::new("inspect"), &path]);
    assert_eq!(
        (
            oracle["preview"]["width"].as_u64(),
            oracle["preview"]["height"].as_u64()
        ),
        (Some(4), Some(1))
    );
    println!("T014 complete typed tree independent oracle {}", oracle);
    drop(capture);
    drop(doc);
    drop(base);
    drop(base_snapshot);
    drop(profile);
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
    assert_eq!(loaded.preview_status, PreviewStatus::Available);
    assert_eq!(
        &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        &expected
    );
    for (hash, bytes) in [
        (profile_hash, profile_bytes),
        (metadata_hash, metadata.to_vec()),
        (mask_hash, mask_bytes),
        (overlay, overlay_bytes),
    ] {
        let mut actual = Vec::new();
        sink.open(hash).unwrap().read_to_end(&mut actual).unwrap();
        assert_eq!(actual, bytes);
    }
    assert!(
        sink.open(ContentHash([14; 32])).is_err(),
        "font identity must not require font bytes"
    );
    loaded.document.redo().unwrap();
    loaded.document.undo().unwrap();
    // Undo/redo restores persisted content, while revision/generation advance.
    let after_cycle = loaded.document.capture_project().unwrap();
    let expected_index: serde_json::Value = serde_json::from_slice(&expected).unwrap();
    assert_eq!(
        serde_json::to_value(after_cycle.project_hash()).unwrap(),
        expected_index["project_hash"]
    );
    let again_path = dir.0.join("again.vlys");
    save_native(
        &loaded.document.capture_project().unwrap(),
        &again_path,
        &loaded.save_options(),
        &CancelToken::default(),
    )
    .unwrap();
    let again = load_native(
        &again_path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(again.optional_fields(), &*options.optional_fields);
}

#[test]
fn actual_sparse_tilewise_100mp_native_save_collect_drop_reopen() {
    let dir = Temp::new();
    // The native convenience renderer uses the current default cache (up to
    // 256 one-MiB tile owners). 384 MiB permits that cache plus source/index
    // ownership, while excluding a monolithic 1.6 GB RGBA f32 frame.
    // 64/128 MiB admission failures are preserved in the diagnostic evidence.
    let resources = limits::Resources::new(384 << 20, 256 << 20, 8 << 20, 1024).unwrap();
    let store = MemoryBlobStore::spill_in(&dir.0, 4 << 20, 128 << 20, resources.clone()).unwrap();
    let original = put(&store, BlobKind::Original, b"T014 sparse 100MP original");
    let mut index = Vec::new();
    for y in 0..40u32 {
        for x in 0..40u32 {
            let w = (10000 - x * 256).min(256) as u16;
            let h = (10000 - y * 256).min(256) as u16;
            let v = ((7 * x + 13 * y) % 32) as f32 / 32.;
            let bytes = tile(w, h, 4, &[-v, 2. + v, 0.25, 0.5]);
            let hash = put(&store, BlobKind::LinearPixels, &bytes);
            assert_eq!(hash, raw_hash(&bytes));
            index.push(TileEntry {
                coord: TileCoord { x, y, mip: 0 },
                hash,
                width: w,
                height: h,
                channels: 4,
                byte_length: bytes.len() as u32,
            });
        }
    }
    let record = SourceRecord::new(
        Some(original),
        10000,
        10000,
        4,
        index.clone(),
        "T014 sparse tilewise".into(),
    )
    .unwrap();
    let source = record.id();
    let sources = Arc::new(SourceStore::new(vec![record], store.shared()).unwrap());
    let bottom = Layer::raster("100MP bottom".into(), source);
    let mut top = Layer::raster("100MP top".into(), source);
    top.opacity = 0.5;
    let state = DocumentState::new(
        CanvasSpec::new(10000, 10000).unwrap(),
        vec![bottom.id, top.id],
        vec![bottom, top],
        None,
        ProfileSet::default(),
        Metadata::default(),
        &sources,
    )
    .unwrap();
    let mut doc = Document::new(state, sources, HistoryLimits::default()).unwrap();
    let named = doc
        .name_snapshot(doc.revision(), "100MP original".into())
        .unwrap();
    rename(&mut doc, "100MP later");
    doc.undo().unwrap();
    let capture = doc.capture_project().unwrap();
    let project = capture.project_hash();
    let state = capture.current().state_id;
    let expected = canonical_bytes(&capture).unwrap().to_vec();
    drop(doc);
    store.collect(&[]).unwrap();
    let path = dir.0.join("100mp.vlys");
    let saved = save_native(
        &capture,
        &path,
        &SaveOptions::default(),
        &CancelToken::default(),
    );
    assert!(
        saved.is_ok(),
        "100MP bounded save {:?}; cpu used={} peak={} scratch used={} peak={}",
        saved.as_ref().err(),
        resources.cpu.used(),
        resources.cpu.peak(),
        resources.scratch.used(),
        resources.scratch.peak()
    );
    assert!(resources.cpu.peak() <= 384 << 20);
    assert!(store.resident_bytes() <= 4 << 20);
    let write_peak = resources.cpu.peak();
    let archive_size = std::fs::metadata(&path).unwrap().len();
    let oracle = python(&[Path::new("inspect"), &path]);
    assert_eq!(
        (
            oracle["preview"]["width"].as_u64(),
            oracle["preview"]["height"].as_u64()
        ),
        (Some(313), Some(313))
    );
    println!(
        "T014 100MP independently inspected archive={} blobs={} zip64_headers={}",
        oracle["archive_sha256"], oracle["blobs"], oracle["zip64_local_headers"]
    );
    drop(saved); // a durable receipt deliberately pins its captured project
    drop(capture);
    drop(store);
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
    let read_resources = limits::Resources::new(384 << 20, 256 << 20, 8 << 20, 1024).unwrap();
    let sink =
        MemoryBlobStore::spill_in(&dir.0, 4 << 20, 128 << 20, read_resources.clone()).unwrap();
    let mut loaded = load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(loaded.document.project_hash().unwrap(), project);
    assert_eq!(loaded.document.snapshot().state_id, state);
    assert_eq!(
        &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
        &expected
    );
    let snapshot = loaded.document.snapshot();
    let record = snapshot.sources.record(source).unwrap();
    assert_eq!(record.original(), Some(original));
    assert_eq!(record.tiles().len(), 1600);
    let mut checked = std::collections::BTreeSet::new();
    // Tile coordinates are semantic identities. SourceRecord canonicalizes its
    // index by TileCoord order; the constructor loop above is row-major.
    let expected_by_coord: std::collections::BTreeMap<_, _> =
        index.iter().map(|entry| (entry.coord, entry)).collect();
    for actual in record.tiles() {
        let expected = expected_by_coord[&actual.coord];
        assert_eq!(actual.hash, expected.hash);
        assert_eq!(actual.coord, expected.coord);
        if checked.insert(actual.hash) {
            let mut bytes = Vec::new();
            sink.open(actual.hash)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(raw_hash(&bytes), actual.hash);
        }
    }
    loaded.document.redo().unwrap();
    loaded
        .document
        .restore_snapshot(loaded.document.revision(), named)
        .unwrap();
    assert_eq!(loaded.document.snapshot().state_id, state);
    assert!(read_resources.cpu.peak() <= 384 << 20);
    println!("T014 actual 100MP save/reopen tiles=1600 unique_tiles={} archive_bytes={} write_cpu_peak={} read_cpu_peak={} read_scratch_peak={} monolithic_float_bytes=1600000000",
        checked.len(), archive_size, write_peak, read_resources.cpu.peak(), read_resources.scratch.peak());
    drop(snapshot);
    drop(loaded);
    drop(sink);
    assert_eq!(
        (read_resources.cpu.used(), read_resources.scratch.used()),
        (0, 0)
    );
}

type PausePoint = (
    ContentHash,
    std::sync::mpsc::SyncSender<()>,
    std::sync::mpsc::Receiver<()>,
);
#[derive(Clone)]
struct PausedStore {
    store: MemoryBlobStore,
    pause: Arc<std::sync::Mutex<Option<PausePoint>>>,
}
impl BlobStore for PausedStore {
    fn resources(&self) -> limits::Resources {
        self.store.resources()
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
        self.store.put(kind, input, limit, cancel)
    }
    fn open(&self, hash: ContentHash) -> Result<Box<dyn ReadSeekSend>, CoreError> {
        let pause = {
            let mut guard = self.pause.lock().unwrap();
            if guard.as_ref().is_some_and(|p| p.0 == hash) {
                guard.take()
            } else {
                None
            }
        };
        if let Some((_, entered, release)) = pause {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        self.store.open(hash)
    }
    fn pin(&self, hashes: &[ContentHash]) -> Result<BlobLease, CoreError> {
        self.store.pin(hashes)
    }
}

#[test]
fn channel_controlled_save_edit_collection_cancel_conflict_and_save_as_order() {
    let dir = Temp::new();
    let (base, store, _) = document();
    let source = base.snapshot().sources.records().next().unwrap().clone();
    let original = source.original().unwrap();
    let paused = PausedStore {
        store: store.clone(),
        pause: Arc::new(std::sync::Mutex::new(None)),
    };
    let sources = Arc::new(SourceStore::new(vec![source.clone()], paused.shared()).unwrap());
    let mut doc = Document::new(
        DocumentState::from_source(source.id(), &sources).unwrap(),
        sources,
        HistoryLimits::default(),
    )
    .unwrap();
    let old = dir.0.join("old.vlys");
    std::fs::write(&old, b"preserved preimage").unwrap();
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o400)).unwrap();
    let mut coordinator = SaveCoordinator::default();
    let capture = doc.capture_project().unwrap();
    let request = coordinator
        .request(&capture, &old, &SaveOptions::default())
        .unwrap();
    let (entered, ready) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    *paused.pause.lock().unwrap() = Some((original, entered, resume));
    let worker = std::thread::spawn(move || request.execute(&CancelToken::default()));
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(std::fs::read(&old).unwrap(), b"preserved preimage");
    let temporary: Vec<_> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "tmp"))
        .collect();
    assert_eq!(temporary.len(), 1);
    assert_eq!(temporary[0].parent(), old.parent());
    assert!(temporary[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with(".visualysium-"));
    assert_eq!(
        std::fs::metadata(&temporary[0])
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    rename(&mut doc, "N+1 while N I/O is blocked");
    exposure(&mut doc, 2.);
    store.collect(&[]).unwrap();
    assert!(store.open(original).is_ok());
    let new_path = dir.0.join("newest-save-as.vlys");
    let newest = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &new_path,
            &SaveOptions::default(),
        )
        .unwrap();
    let new_receipt = newest.execute(&CancelToken::default()).unwrap();
    assert!(coordinator.acknowledge(&mut doc, &new_receipt).unwrap());
    release.send(()).unwrap();
    let old_receipt = worker.join().unwrap().unwrap();
    assert!(!coordinator.acknowledge(&mut doc, &old_receipt).unwrap());
    assert_eq!(coordinator.active_path(), Some(new_path.as_path()));
    assert_eq!(
        std::fs::metadata(&old).unwrap().permissions().mode() & 0o777,
        0o400
    );
    let loaded = load_native(
        &old,
        &LoadOptions::default(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        loaded.document.project_hash().unwrap(),
        capture.project_hash()
    );
    let old_png = python(&[Path::new("inspect"), &old]);
    assert_eq!(
        old_png["preview"]["rgba"],
        serde_json::to_value(preview_formula(0.)).unwrap()
    );
    let new_png = python(&[Path::new("inspect"), &new_path]);
    assert_eq!(
        new_png["preview"]["rgba"],
        serde_json::to_value(preview_formula(2.)).unwrap()
    );
    // An older native capture cannot clear edits committed during the actual save.
    let mut independent = SaveCoordinator::default();
    let stale_path = dir.0.join("stale.vlys");
    let stale = independent
        .request(
            &doc.capture_project().unwrap(),
            &stale_path,
            &SaveOptions::default(),
        )
        .unwrap();
    rename(&mut doc, "later dirty");
    let stale_receipt = stale.execute(&CancelToken::default()).unwrap();
    assert!(independent.acknowledge(&mut doc, &stale_receipt).unwrap());
    assert!(independent.needs_save(&doc).unwrap());
    // Block a new request, change the real destination, then complete streaming.
    let request = independent
        .request(
            &doc.capture_project().unwrap(),
            &stale_path,
            &SaveOptions::default(),
        )
        .unwrap();
    let (entered, ready) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    *paused.pause.lock().unwrap() = Some((original, entered, resume));
    let worker = std::thread::spawn(move || request.execute(&CancelToken::default()));
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    std::fs::write(&stale_path, b"external destination replacement").unwrap();
    release.send(()).unwrap();
    let SaveError::DestinationChanged { retained_temp } = worker.join().unwrap().unwrap_err()
    else {
        panic!("explicit conflict required")
    };
    assert_eq!(
        std::fs::read(&stale_path).unwrap(),
        b"external destination replacement"
    );
    let offered = load_native(
        &retained_temp,
        &LoadOptions::default(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        offered.document.project_hash().unwrap(),
        doc.project_hash().unwrap()
    );
    python(&[Path::new("inspect"), &retained_temp]);
    // Cancellation at a real blocked source I/O seam keeps the original.
    let cancelled_path = dir.0.join("cancel.vlys");
    std::fs::write(&cancelled_path, b"cancel preimage").unwrap();
    let request = independent
        .request(
            &doc.capture_project().unwrap(),
            &cancelled_path,
            &SaveOptions::default(),
        )
        .unwrap();
    let (entered, ready) = std::sync::mpsc::sync_channel(1);
    let (release, resume) = std::sync::mpsc::sync_channel(1);
    *paused.pause.lock().unwrap() = Some((original, entered, resume));
    let cancel = CancelToken::default();
    let worker_cancel = cancel.clone();
    let worker = std::thread::spawn(move || request.execute(&worker_cancel));
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    cancel.cancel();
    release.send(()).unwrap();
    assert!(matches!(
        worker.join().unwrap(),
        Err(SaveError::BeforeReplace(_))
    ));
    assert_eq!(std::fs::read(&cancelled_path).unwrap(), b"cancel preimage");
    println!("T014 channel-controlled I/O: capture pins, concurrent edit/collection, out-of-order Save As, restrictive mode, external conflict/orphan validation, cancellation passed");
}

#[test]
fn real_tiff_and_camera_raw_owned_input_disappears_native_recovery_keeps_originals() {
    use visualysium_formats::{
        import, metadata::MetadataPolicy, FormatId, ImportOptions, ProfilePolicy,
    };
    for name in ["images/ramp16.tiff", "raw/nikon-d70s-bayer.nef"] {
        let dir = Temp::new();
        let input_path = dir.0.join("owned-input");
        std::fs::copy(root().join("fixtures").join(name), &input_path).unwrap();
        let original_bytes = std::fs::read(&input_path).unwrap();
        let store = MemoryBlobStore::memory(512 << 20).unwrap();
        let options = ImportOptions {
            limits: ResourceLimits::default(),
            profile_policy: ProfilePolicy::HonorEmbedded,
            raw: Default::default(),
            metadata: MetadataPolicy::Keep,
            strict_nonfinite: true,
        };
        let imported = import(
            &mut std::fs::File::open(&input_path).unwrap(),
            &options,
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(
            imported.provenance.format,
            if name.ends_with(".nef") {
                FormatId::Raw
            } else {
                FormatId::Tiff16
            }
        );
        let mut doc =
            Document::new(imported.initial, imported.sources, HistoryLimits::default()).unwrap();
        let source = doc.snapshot().sources.records().next().unwrap().clone();
        let original = source.original().unwrap();
        let original_typed = {
            let mut h = Sha256::new();
            h.update((b"original-v1".len() as u64).to_le_bytes());
            h.update(b"original-v1");
            h.update(&original_bytes);
            ContentHash(h.finalize().into())
        };
        assert_eq!(original, original_typed);
        assert!(!source
            .typed_provenance()
            .decode
            .as_ref()
            .unwrap()
            .format
            .is_empty());
        doc.name_snapshot(doc.revision(), "imported original".into())
            .unwrap();
        rename(&mut doc, "retained after input removal");
        let capture = doc.capture_project().unwrap();
        let expected = canonical_bytes(&capture).unwrap().to_vec();
        let path = dir.0.join("imported.vlys");
        save_native(
            &capture,
            &path,
            &SaveOptions::default(),
            &CancelToken::default(),
        )
        .unwrap();
        std::fs::remove_file(&input_path).unwrap(); // only this test's owned copy
        let recovery_path = dir.0.join("session");
        let mut session =
            RecoverySession::open_private(&recovery_path, SaveOptions::default()).unwrap();
        session.replay(&store, &CancelToken::default()).unwrap();
        session.queue(&capture, Instant::now()).unwrap();
        session
            .flush(Instant::now(), &CancelToken::default())
            .unwrap();
        drop(session);
        drop(doc);
        drop(capture);
        drop(store);
        let sink = MemoryBlobStore::memory(512 << 20).unwrap();
        let loaded = load_native(
            &path,
            &LoadOptions::default(),
            &sink,
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!(
            &*canonical_bytes(&loaded.document.capture_project().unwrap()).unwrap(),
            &expected
        );
        let restored = loaded.document.snapshot();
        let actual_source = restored.sources.record(source.id()).unwrap();
        assert_eq!(
            serde_json::to_value(actual_source).unwrap(),
            serde_json::to_value(&source).unwrap()
        );
        let mut bytes = Vec::new();
        sink.open(original)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, original_bytes);
        for entry in actual_source.tiles() {
            bytes.clear();
            sink.open(entry.hash)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            assert_eq!(raw_hash(&bytes), entry.hash);
        }
        drop(restored);
        drop(loaded);
        drop(sink);
        std::fs::remove_file(path).unwrap();
        let sink = MemoryBlobStore::memory(512 << 20).unwrap();
        let mut session =
            RecoverySession::open_private(&recovery_path, SaveOptions::default()).unwrap();
        let recovered = session
            .replay(&sink, &CancelToken::default())
            .unwrap()
            .project
            .unwrap();
        assert_eq!(
            &*canonical_bytes(&recovered.document.capture_project().unwrap()).unwrap(),
            &expected
        );
        bytes.clear();
        sink.open(original)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, original_bytes);
        println!("T014 real {name}: source={} original_bytes={} tiles={} input and native destination absent; exact recovery passed",
            serde_json::to_value(source.id()).unwrap(), original_bytes.len(), source.tiles().len());
    }
}

#[test]
fn recovery_committed_only_partial_tail_checksum_sequence_parent_and_last_valid_revision() {
    use std::io::Write;
    let (mut doc, store, _) = document();
    rename(&mut doc, "committed before transient");
    let before = doc.capture_project().unwrap();
    let tx = doc
        .begin(doc.revision(), "uncommitted drag".into())
        .unwrap();
    doc.update(
        tx,
        EditCommand::SetLayer {
            layer: before.current().state.roots()[0],
            patch: LayerPatch {
                name: Some("must not recover".into()),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let transient_capture = doc.capture_project().unwrap();
    assert_eq!(transient_capture.project_hash(), before.project_hash());
    let dir = Temp::new();
    let session_path = dir.0.join("session");
    let mut session = RecoverySession::open_private(&session_path, SaveOptions::default()).unwrap();
    session.replay(&store, &CancelToken::default()).unwrap();
    let now = Instant::now();
    session.queue(&transient_capture, now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    doc.abort(tx).unwrap();
    rename(&mut doc, "second durable record");
    session.queue(&doc.capture_project().unwrap(), now).unwrap();
    session.flush(now, &CancelToken::default()).unwrap();
    let second = doc.capture_project().unwrap();
    drop(session);
    let journal_path = session_path.join("journal");
    let complete = std::fs::read(&journal_path).unwrap();
    let n = u32::from_le_bytes(complete[..4].try_into().unwrap()) as usize;
    let second_offset = 4 + n + 32;
    let n2 = u32::from_le_bytes(
        complete[second_offset..second_offset + 4]
            .try_into()
            .unwrap(),
    ) as usize;
    for mode in ["partial", "checksum", "sequence", "parent"] {
        let mut modified = complete.clone();
        if mode == "partial" {
            modified.extend([5, 0]); // a third incomplete length, both durable records survive
        } else if mode == "checksum" {
            *modified.last_mut().unwrap() ^= 0x80;
        } else {
            let body = &complete[second_offset + 4..second_offset + 4 + n2];
            // Record JSON's field order is contractual to its SHA checksum;
            // mutate the existing ASCII field in place, preserving every other byte.
            let text = std::str::from_utf8(body).unwrap();
            let changed = if mode == "sequence" {
                text.replace("\"sequence\":2", "\"sequence\":9")
            } else {
                let value: serde_json::Value = serde_json::from_slice(body).unwrap();
                text.replace(value["parent"].as_str().unwrap(), &"0".repeat(64))
            };
            assert_ne!(changed.as_bytes(), body);
            modified.truncate(second_offset);
            modified.extend((changed.len() as u32).to_le_bytes());
            modified.extend(changed.as_bytes());
            modified.extend(Sha256::digest(changed.as_bytes()));
        }
        std::fs::write(&journal_path, &modified).unwrap();
        let sink = MemoryBlobStore::memory(64 << 20).unwrap();
        let mut reopened =
            RecoverySession::open_private(&session_path, SaveOptions::default()).unwrap();
        let replay = reopened.replay(&sink, &CancelToken::default()).unwrap();
        let expected = if mode == "partial" { &second } else { &before };
        assert_eq!(
            replay.status,
            if mode == "partial" {
                ReplayStatus::IncompleteTail
            } else {
                ReplayStatus::CorruptSequence
            }
        );
        assert_eq!(replay.recovered_through, Some(expected.current().revision));
        assert_eq!(
            replay.project.unwrap().document.project_hash().unwrap(),
            expected.project_hash()
        );
        if mode != "partial" {
            assert!(reopened.queue(&second, now).is_err());
        }
        println!(
            "T014 recovery {mode}: exact last valid revision={:?}",
            expected.current().revision
        );
        drop(reopened);
    }
    // Restore and exercise a real append after reopening a complete journal.
    std::fs::File::create(&journal_path)
        .unwrap()
        .write_all(&complete)
        .unwrap();
    let mut reopened =
        RecoverySession::open_private(&session_path, SaveOptions::default()).unwrap();
    reopened.replay(&store, &CancelToken::default()).unwrap();
    rename(&mut doc, "append after actual restart");
    reopened
        .queue(&doc.capture_project().unwrap(), now)
        .unwrap();
    reopened.flush(now, &CancelToken::default()).unwrap();
}

#[test]
fn native_preview_retained_buffer_and_real_export_do_not_change_save_baseline() {
    use visualysium_formats::{export, metadata::MetadataPolicy, ExportFormat, ExportSettings};
    let (mut doc, store, _) = document();
    let dir = Temp::new();
    let path = dir.0.join("native.vlys");
    let mut coordinator = SaveCoordinator::default();
    let receipt = coordinator
        .request(
            &doc.capture_project().unwrap(),
            &path,
            &SaveOptions::default(),
        )
        .unwrap()
        .execute(&CancelToken::default())
        .unwrap();
    coordinator.acknowledge(&mut doc, &receipt).unwrap();
    exposure(&mut doc, 1.);
    let before = doc.capture_project().unwrap();
    let renderer = Renderer::new(RendererConfig::default(), store.shared(), None).unwrap();
    let exported = export(
        before.current(),
        &mut std::fs::File::create(dir.0.join("export.exr")).unwrap(),
        &ExportSettings {
            format: ExportFormat::ExrFloat,
            metadata: MetadataPolicy::StripAll,
            limits: ResourceLimits::default(),
        },
        &renderer,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(exported.bytes > 0);
    assert!(coordinator.needs_save(&doc).unwrap());
    assert!(doc.document_dirty());
    assert_eq!(doc.project_hash().unwrap(), before.project_hash());
    assert_eq!(coordinator.active_path(), Some(path.as_path()));
    let resources = limits::Resources::new(8 << 20, 32 << 20, 1, 1).unwrap();
    let preview = load_native_preview(
        &path,
        &LoadOptions::default(),
        &resources,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!((preview.width, preview.height), (4, 1));
    assert!(resources.cpu.used() + resources.scratch.used() >= preview.png.len());
    assert_eq!(&preview.png[..8], b"\x89PNG\r\n\x1a\n");
    let retained_bytes = preview.png;
    assert!(resources.cpu.used() + resources.scratch.used() >= retained_bytes.len());
    drop(retained_bytes);
    assert_eq!((resources.cpu.used(), resources.scratch.used()), (0, 0));
}
