use std::{
    io::{Cursor, Read, Write},
    sync::Arc,
};
use visualysium_core::*;
use visualysium_formats::native::*;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("vlys-limits-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn baseline(path: &std::path::Path) {
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    let frame =
        LinearFrame::new(1, 1, vec![0.1, 0.2, 0.3, 1.], &ResourceLimits::default()).unwrap();
    let r = stage_frame(
        &frame,
        None,
        "archive fixture".into(),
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
    save_native(
        &doc.capture_project().unwrap(),
        path,
        &SaveOptions::default(),
        &CancelToken::default(),
    )
    .unwrap();
}
fn entries(path: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut e = archive.by_index(i).unwrap();
            let name = e.name().unwrap().into_owned();
            let mut bytes = Vec::new();
            e.read_to_end(&mut bytes).unwrap();
            (name, bytes)
        })
        .collect()
}
fn write_entries(path: &std::path::Path, entries: &[(String, Vec<u8>)], method: CompressionMethod) {
    let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
    for (i, (name, bytes)) in entries.iter().enumerate() {
        let opts = SimpleFileOptions::default().compression_method(if i == 0 {
            CompressionMethod::Stored
        } else {
            method
        });
        zip.start_file(name, opts).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}
fn rejected(path: &std::path::Path, options: &LoadOptions) {
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    assert!(
        load_native(path, options, &store, &CancelToken::default()).is_err(),
        "{}",
        path.display()
    );
}
#[test]
fn malformed_names_versions_references_and_integrity_never_publish_a_document() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let base = entries(&good);
    for case in 0..13 {
        let mut all = base.clone();
        match case {
            0 => all[0].1 = b"application/zip".to_vec(),
            1 => all.swap(0, 1),
            2 => all.push(("../outside".into(), vec![0])),
            3 => all.push(("/absolute".into(), vec![0])),
            4 => all.push(("C:\\evil".into(), vec![0])),
            5 => all.push(("blobs/sha256/NOT-A-HASH".into(), vec![0])),
            6 => {
                all[2].1[0] ^= 1;
            }
            7 => {
                all.remove(2);
            }
            8 => all.push(("preview/unlisted.png".into(), vec![0])),
            9..=12 => {
                let mut value: serde_json::Value = serde_json::from_slice(&all[1].1).unwrap();
                match case {
                    9 => value["schema"]["major"] = 2.into(),
                    10 => value["required_features"]
                        .as_array_mut()
                        .unwrap()
                        .push("unknown-rendering".into()),
                    11 => value["project"]["index_hash"] = "0".repeat(64).into(),
                    12 => value["blobs"][0]["length"] = 123456.into(),
                    _ => unreachable!(),
                }
                all[1].1 = serde_json::to_vec(&value).unwrap();
            }
            _ => unreachable!(),
        }
        let path = dir.0.join(format!("case-{case}.vlys"));
        write_entries(&path, &all, CompressionMethod::Stored);
        rejected(&path, &LoadOptions::default());
    }
}
#[test]
fn lower_limits_and_excessive_deflate_ratio_are_enforced() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    for case in 0..5 {
        let mut opts = LoadOptions::default();
        match case {
            0 => opts.limits.entries = 1,
            1 => opts.limits.central_directory = 10,
            2 => opts.limits.manifest = 10,
            3 => opts.limits.aggregate = 20,
            4 => opts.limits.input = 20,
            _ => unreachable!(),
        }
        rejected(&good, &opts);
    }
    let mut all = entries(&good);
    all.push((format!("blobs/sha256/{}", "f".repeat(64)), vec![0; 2 << 20]));
    let ratio = dir.0.join("ratio.vlys");
    write_entries(&ratio, &all, CompressionMethod::Deflated);
    rejected(&ratio, &LoadOptions::default());
    // Deflate itself remains compatible for ordinary small entries.
    let compatible = dir.0.join("deflated.vlys");
    write_entries(&compatible, &entries(&good), CompressionMethod::Deflated);
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    load_native(
        &compatible,
        &LoadOptions::default(),
        &store,
        &CancelToken::default(),
    )
    .unwrap();
}
#[test]
fn duplicate_local_central_overlap_crc_and_zip64_arithmetic_are_rejected() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let original = std::fs::read(&good).unwrap();
    let centrals: Vec<_> = original
        .windows(4)
        .enumerate()
        .filter_map(|(i, b)| (b == b"PK\x01\x02").then_some(i))
        .collect();
    for case in 0..7 {
        let mut bytes = original.clone();
        match case {
            0 => {
                bytes[30] = b'X';
            } // local name differs from central
            1 => {
                // local and central type advertise a symlink
                let c = centrals[2];
                bytes[c + 5] = 3;
                bytes[c + 38..c + 42].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
            }
            2 => {
                // two central records name the same immutable blob
                let a = centrals[2] + 46;
                let b = centrals[3] + 46;
                let name = bytes[a..a + 77].to_vec();
                bytes[b..b + 77].copy_from_slice(&name);
            }
            3 => {
                // corrupt payload with unchanged CRC
                let archive = ZipArchive::new(Cursor::new(bytes.clone())).unwrap();
                let mut archive = archive;
                let start = archive.by_index(2).unwrap().data_start().unwrap() as usize;
                bytes[start] ^= 128;
            }
            4 => {
                let e = bytes.len() - 22;
                bytes[e + 16..e + 20].copy_from_slice(&u32::MAX.to_le_bytes());
            }
            5 => {
                let c = centrals[2];
                bytes[c + 42..c + 46].copy_from_slice(&0u32.to_le_bytes());
            }
            6 => {
                let e = bytes.len() - 22;
                bytes[e + 10..e + 12].copy_from_slice(&65535u16.to_le_bytes());
                bytes[e + 8..e + 10].copy_from_slice(&65535u16.to_le_bytes());
            }
            _ => unreachable!(),
        }
        let path = dir.0.join(format!("structure-{case}.vlys"));
        std::fs::write(&path, bytes).unwrap();
        rejected(&path, &LoadOptions::default());
    }
}

#[test]
fn parser_admission_uses_shared_scratch_and_releases_it_on_error() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let resources = limits::Resources::new(32 << 20, 1, 1, 1).unwrap();
    let store = MemoryBlobStore::with_resources(resources.clone(), 32 << 20, 0, None).unwrap();
    assert!(load_native(
        &good,
        &LoadOptions::default(),
        &store,
        &CancelToken::default()
    )
    .is_err());
    assert_eq!(resources.scratch.used(), 0);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn accepts_a_real_zip64_footer_with_checked_absolute_offsets() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let original = std::fs::read(&good).unwrap();
    let offset = original.len() - 22;
    let count = u16::from_le_bytes(original[offset + 10..offset + 12].try_into().unwrap()) as u64;
    let size = u32::from_le_bytes(original[offset + 12..offset + 16].try_into().unwrap()) as u64;
    let start = u32::from_le_bytes(original[offset + 16..offset + 20].try_into().unwrap()) as u64;
    let mut bytes = original[..offset].to_vec();
    bytes.extend(b"PK\x06\x06");
    bytes.extend(44u64.to_le_bytes());
    bytes.extend(45u16.to_le_bytes());
    bytes.extend(45u16.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    bytes.extend(count.to_le_bytes());
    bytes.extend(count.to_le_bytes());
    bytes.extend(size.to_le_bytes());
    bytes.extend(start.to_le_bytes());
    bytes.extend(b"PK\x06\x07");
    bytes.extend(0u32.to_le_bytes());
    bytes.extend((offset as u64).to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    let mut end = original[offset..].to_vec();
    end[8..12].fill(255);
    end[12..20].fill(255);
    bytes.extend(end);
    let path = dir.0.join("zip64.vlys");
    std::fs::write(&path, bytes).unwrap();
    let sink = MemoryBlobStore::memory(32 << 20).unwrap();
    load_native(
        &path,
        &LoadOptions::default(),
        &sink,
        &CancelToken::default(),
    )
    .unwrap();
}

#[test]
fn preview_only_reads_future_schema_feature_and_operation_without_editable_publication() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let base = entries(&good);
    let expected = base
        .iter()
        .find(|(n, _)| n == "preview/merged.png")
        .unwrap()
        .1
        .clone();
    for case in 0..4 {
        let mut all = base.clone();
        let mut manifest: serde_json::Value = serde_json::from_slice(&all[1].1).unwrap();
        match case {
            0 => {
                manifest["schema"]["major"] = 2.into();
                // A future editable envelope need not decode as ProjectIndex
                // or SourceRecord in order to view its compatible PNG.
                manifest["project"] = serde_json::json!({"future_root": "opaque"});
                manifest["sources"] = serde_json::json!({"future_sources": []});
            }
            1 => manifest["required_features"]
                .as_array_mut()
                .unwrap()
                .push("future-feature-v2".into()),
            2 | 3 => {
                let page_at = all
                    .iter()
                    .position(|(_, b)| {
                        serde_json::from_slice::<serde_json::Value>(b)
                            .is_ok_and(|v| v.get("layers").is_some())
                    })
                    .unwrap();
                let mut page: serde_json::Value = serde_json::from_slice(&all[page_at].1).unwrap();
                let layer = page["layers"]
                    .as_object_mut()
                    .unwrap()
                    .values_mut()
                    .next()
                    .unwrap();
                layer["kind"]["Raster"]["ops"] = serde_json::json!([{
                    "id": "00000000-0000-4000-8000-000000000099",
                    "algorithm_version": if case == 2 { 2 } else { 1 },
                    "enabled": true,
                    "kind": if case == 2 { serde_json::json!({"Exposure":{"ev":1.0}}) }
                            else { serde_json::json!({"FutureOperation":{"parameter":42}}) }
                }]);
                let bytes = serde_json::to_vec(&page).unwrap();
                let blob = ContentHash::digest(b"state-page-v1", &bytes);
                let state = ContentHash::digest(b"document-state-v1", &bytes);
                let old_hash = all[page_at]
                    .0
                    .strip_prefix("blobs/sha256/")
                    .unwrap()
                    .to_owned();
                let blob_text = serde_json::to_value(blob).unwrap();
                all[page_at] = (
                    format!("blobs/sha256/{}", blob_text.as_str().unwrap()),
                    bytes.clone(),
                );
                for desc in manifest["blobs"].as_array_mut().unwrap() {
                    if desc["hash"] == old_hash {
                        desc["hash"] = serde_json::to_value(blob).unwrap();
                        desc["length"] = bytes.len().into();
                    }
                }
                let root = &mut manifest["project"]["current"]["root"];
                root["blob"] = serde_json::to_value(blob).unwrap();
                root["state"] = serde_json::to_value(state).unwrap();
                root["length"] = bytes.len().into();
                manifest["project"]["state_hash"] = serde_json::to_value(state).unwrap();
                // This baseline has no history/names. Bind the future state
                // using the documented root tuple, independently of a save.
                let page = serde_json::json!({"state":state,"names":[]});
                let roots = serde_json::to_vec(&serde_json::json!([page, [], 0])).unwrap();
                manifest["project"]["project_hash"] =
                    serde_json::to_value(ContentHash::digest(b"project-roots-v1", &roots)).unwrap();
                let mut index: ProjectIndex =
                    serde_json::from_value(manifest["project"].clone()).unwrap();
                let resources = limits::Resources::new(32 << 20, 32 << 20, 1, 1).unwrap();
                index.index_hash = index.computed_index_hash_in(&resources).unwrap();
                manifest["project"] = serde_json::to_value(index).unwrap();
            }
            _ => unreachable!(),
        }
        all[1].1 = serde_json::to_vec(&manifest).unwrap();
        let path = dir.0.join(format!("future-{case}.vlys"));
        write_entries(&path, &all, CompressionMethod::Deflated);
        let store = MemoryBlobStore::memory(32 << 20).unwrap();
        let preview = load_native_preview(
            &path,
            &LoadOptions::default(),
            &store.resources(),
            &CancelToken::default(),
        )
        .unwrap();
        assert_eq!((preview.width, preview.height), (1, 1));
        assert_eq!(&*preview.png, &expected);
        assert_eq!(
            store.resident_bytes(),
            0,
            "preview-only must not admit source blobs"
        );
        let editable = load_native(
            &path,
            &LoadOptions::default(),
            &store,
            &CancelToken::default(),
        );
        assert!(
            editable.is_err(),
            "case {case} must not publish an editable project"
        );
        if case == 2 {
            assert!(matches!(
                editable.err().unwrap(),
                visualysium_formats::FormatError::Core(CoreError::UnsupportedAlgorithm {
                    version: 2,
                    ..
                })
            ));
        }
    }
}

#[test]
fn preview_only_rejects_absent_malformed_unavailable_and_resource_or_crc_failures() {
    let dir = Temp::new();
    let good = dir.0.join("good.vlys");
    baseline(&good);
    let base = entries(&good);
    for case in 0..9 {
        let mut all = base.clone();
        let at = all
            .iter()
            .position(|(n, _)| n == "preview/merged.png")
            .unwrap();
        match case {
            0 => {
                all.remove(at);
            }
            1 => all[at].1 = b"not a PNG".to_vec(),
            2 => {
                let mut png = Vec::new();
                let mut encoder = png::Encoder::new(&mut png, 513, 1);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(&vec![0; 513 * 4])
                    .unwrap();
                all[at].1 = png;
            }
            3 => {
                all[at].1.pop();
            }
            4..=6 => {
                let mut m: serde_json::Value = serde_json::from_slice(&all[1].1).unwrap();
                m["preview"] = "unavailable-v1".into();
                if case != 5 {
                    m["preview_unavailable"] = serde_json::json!({
                        "kind":"UnimplementedConfiguration","configuration":"group/adjustment kernel"
                    });
                }
                if case == 6 {
                    m["preview"] = "future-png-v9".into();
                }
                all[1].1 = serde_json::to_vec(&m).unwrap();
                all.remove(at);
            }
            7 => {
                all.push((format!("blobs/sha256/{}", "f".repeat(64)), vec![0; 2 << 20]));
            }
            8 => {}
            _ => unreachable!(),
        }
        let path = dir.0.join(format!("bad-preview-{case}.vlys"));
        write_entries(&path, &all, CompressionMethod::Deflated);
        if case == 8 {
            let mut bytes = std::fs::read(&path).unwrap();
            let mut archive = ZipArchive::new(Cursor::new(&bytes)).unwrap();
            let start = archive.by_index(2).unwrap().data_start().unwrap() as usize;
            drop(archive);
            bytes[start] ^= 128;
            std::fs::write(&path, bytes).unwrap();
        }
        let resources = limits::Resources::new(32 << 20, 64 << 20, 1, 1).unwrap();
        let store = MemoryBlobStore::with_resources(resources, 32 << 20, 0, None).unwrap();
        assert!(
            load_native_preview(
                &path,
                &LoadOptions::default(),
                &store.resources(),
                &CancelToken::default()
            )
            .is_err(),
            "case {case}"
        );
        assert_eq!(store.resident_bytes(), 0);
        assert_eq!(store.resources().scratch.used(), 0);
    }
    let resources = limits::Resources::new(32 << 20, 1, 1, 1).unwrap();
    assert!(load_native_preview(
        &good,
        &LoadOptions::default(),
        &resources,
        &CancelToken::default()
    )
    .is_err());
    let cancel = CancelToken::default();
    cancel.cancel();
    let store = MemoryBlobStore::memory(32 << 20).unwrap();
    assert!(matches!(
        load_native_preview(&good, &LoadOptions::default(), &store.resources(), &cancel),
        Err(visualysium_formats::FormatError::Core(CoreError::Cancelled))
    ));
}
