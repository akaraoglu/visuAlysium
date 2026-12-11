use std::{collections::HashSet, io::Cursor};
use visualysium_core::{ops::OperationKind, *};
use visualysium_formats::{metadata::MetadataPolicy, raw::RawSettings, *};
fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(root().join("fixtures/images").join(name)).unwrap()
}
fn limits() -> ResourceLimits {
    ResourceLimits::new(100_000_000, 1_600_000_000, 512_000_000).unwrap()
}
fn options() -> ImportOptions {
    ImportOptions {
        limits: limits(),
        profile_policy: ProfilePolicy::Assign(RgbSpace::LinearRec2020),
        raw: RawSettings::default(),
        metadata: MetadataPolicy::Keep,
        strict_nonfinite: true,
    }
}
fn snapshot(doc: ImportedDocument) -> DocumentSnapshot {
    Document::new(doc.initial, doc.sources, HistoryLimits::default())
        .unwrap()
        .snapshot()
}
#[test]
fn tiff16_exact_native_channels_and_real_document_roundtrip() {
    let bytes = fixture("ramp16.tiff");
    let (w, h, pixels) = decode_tiff16(&bytes, &limits()).unwrap();
    assert_eq!((w, h), (32, 16));
    let distinct: HashSet<_> = pixels.iter().step_by(4).copied().collect();
    assert_eq!(distinct.len(), 512);
    assert!(distinct.iter().any(|v| v % 257 != 0));
    for (i, p) in pixels.chunks_exact(4).enumerate() {
        let i = i as u32;
        assert_eq!(
            p,
            [
                127 * i,
                65535 - 127 * i,
                (313 * i) % 65536,
                (197 * i) % 65536
            ]
            .map(|v| v as u16)
        );
    }
    let encoded = encode_tiff16(w, h, &pixels, &limits()).unwrap();
    assert_eq!(decode_tiff16(&encoded, &limits()).unwrap().2, pixels);
    let blobs = MemoryBlobStore::default();
    let doc = import(
        &mut Cursor::new(&bytes),
        &options(),
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    let record = doc.sources.record(doc.initial.source()).unwrap();
    let mut original = Vec::new();
    std::io::Read::read_to_end(
        &mut blobs.open(record.original().unwrap()).unwrap(),
        &mut original,
    )
    .unwrap();
    assert_eq!(original, bytes);
    let snapshot = snapshot(doc);
    let mut output = Cursor::new(Vec::new());
    export(
        &snapshot,
        &mut output,
        &ExportSettings {
            format: ExportFormat::Tiff16 {
                space: RgbSpace::LinearRec2020,
            },
            metadata: MetadataPolicy::default(),
            limits: limits(),
        },
        &Renderer::cpu(limits()),
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(
        decode_tiff16(output.get_ref(), &limits()).unwrap().2,
        pixels
    );
    let mut honor = options();
    honor.profile_policy = ProfilePolicy::HonorEmbedded;
    let embedded = import(
        &mut Cursor::new(output.get_ref()),
        &honor,
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    assert!(embedded.provenance.detail.contains("embedded ICC"));
    let converted = embedded
        .sources
        .assemble(
            embedded.initial.source(),
            &limits(),
            &CancelToken::default(),
        )
        .unwrap();
    for (a, b) in snapshot
        .sources
        .assemble(snapshot.state.source(), &limits(), &CancelToken::default())
        .unwrap()
        .pixels()
        .chunks_exact(4)
        .zip(converted.pixels().chunks_exact(4))
    {
        assert_eq!(a[3], b[3]);
        for c in 0..3 {
            assert!((a[c] - b[c]).abs() < 1e-5);
        }
    }
    println!("TIFF16: 32x16 RGBA straight; 512 red codes; all 2048 u16 channels exact before profile conversion and document roundtrip");
}
#[test]
fn float_exr_bits_alpha_exposure_and_unsupported_features() {
    let bytes = fixture("signed-float.exr");
    let blobs = MemoryBlobStore::default();
    let doc = import(
        &mut Cursor::new(&bytes),
        &options(),
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    let source = doc
        .sources
        .assemble(doc.initial.source(), &limits(), &CancelToken::default())
        .unwrap();
    assert_eq!((source.width(), source.height()), (8, 4));
    for (y, row) in source.pixels().chunks_exact(32).enumerate() {
        for (x, p) in row.chunks_exact(4).enumerate() {
            let expected = [
                (x as f32 - 2.0) / 4.0,
                x as f32 / 4.0,
                2.0 - x as f32 / 4.0,
                (x % 4) as f32 / 4.0,
            ];
            assert_eq!(
                p.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                expected.map(f32::to_bits),
                "{x},{y}"
            );
        }
    }
    let snapshot = snapshot(doc);
    let mut out = Cursor::new(Vec::new());
    let settings = ExportSettings {
        format: ExportFormat::ExrFloat,
        metadata: MetadataPolicy::default(),
        limits: limits(),
    };
    export(
        &snapshot,
        &mut out,
        &settings,
        &Renderer::cpu(limits()),
        &CancelToken::default(),
    )
    .unwrap();
    let mut opt = options();
    opt.profile_policy = ProfilePolicy::HonorEmbedded;
    let back = import(
        &mut Cursor::new(out.get_ref()),
        &opt,
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    let back = back
        .sources
        .assemble(back.initial.source(), &limits(), &CancelToken::default())
        .unwrap();
    assert_eq!(source.pixels(), back.pixels());
    let mut document = Document::new(
        snapshot
            .state
            .try_clone_in(&snapshot.sources.blobs().resources())
            .unwrap(),
        snapshot.sources.clone(),
        HistoryLimits::default(),
    )
    .unwrap();
    document
        .apply(
            document.revision(),
            EditCommand::SetOperation {
                layer: snapshot.state.roots()[0],
                at: 0,
                operation: Operation::new(OperationKind::Exposure { ev: 1.0 }).unwrap(),
            },
        )
        .unwrap();
    let edited = document.snapshot();
    let result = Renderer::cpu(limits())
        .render(&edited, &CancelToken::default())
        .unwrap();
    for (a, b) in source
        .pixels()
        .chunks_exact(4)
        .zip(result.pixels().chunks_exact(4))
    {
        for c in 0..3 {
            assert_eq!(b[c], a[c] * 2.0);
        }
        assert_eq!(a[3].to_bits(), b[3].to_bits());
    }
    for flag in [0x800u32, 0x1000] {
        let mut bad = bytes.clone();
        bad[4..8].copy_from_slice(&(2 | flag).to_le_bytes());
        assert!(matches!(
            import(
                &mut Cursor::new(bad),
                &options(),
                &blobs,
                &CancelToken::default()
            ),
            Err(FormatError::Unsupported("EXR deep or multipart"))
        ));
    }
    println!("EXR FLOAT: 8x4 signed/extended RGBA exact 128 f32 samples, alpha/hidden RGB retained; +1 EV doubles RGB only");
}
#[test]
fn nonfinite_exr_disclosure_survives_in_snapshot_source() {
    use exr::prelude::*;
    let image = Image::from_channels(
        (1, 1),
        SpecificChannels::rgba(|_| (f32::NAN, 0.0f32, 0.0f32, 1.0f32)),
    );
    let mut encoded = Cursor::new(Vec::new());
    image
        .write()
        .non_parallel()
        .to_buffered(&mut encoded)
        .unwrap();
    let blobs = MemoryBlobStore::default();
    let mut opt = options();
    opt.profile_policy = ProfilePolicy::HonorEmbedded;
    assert!(matches!(
        import(
            &mut Cursor::new(encoded.get_ref()),
            &opt,
            &blobs,
            &CancelToken::default()
        ),
        Err(FormatError::InvalidData("nonfinite RGB"))
    ));
    opt.strict_nonfinite = false;
    let doc = import(
        &mut Cursor::new(encoded.get_ref()),
        &opt,
        &blobs,
        &CancelToken::default(),
    )
    .unwrap();
    assert_eq!(doc.provenance.replaced_nonfinite, 1);
    let detail = doc.provenance.detail.clone();
    let warnings = doc.warnings.clone();
    let snapshot = snapshot(doc);
    let stored = snapshot.sources.record(snapshot.state.source()).unwrap();
    assert_eq!(
        snapshot
            .sources
            .assemble(snapshot.state.source(), &limits(), &CancelToken::default())
            .unwrap()
            .pixels(),
        &[0.0, 0.0, 0.0, 1.0]
    );
    assert_eq!(stored.provenance(), detail);
    for warning in warnings {
        assert!(stored.provenance().contains(&warning));
    }
    assert!(stored.provenance().contains("replaced_nonfinite=1"));
    assert!(stored
        .provenance()
        .contains("replaced 1 nonfinite RGB samples with zero"));
    assert!(stored.provenance().contains("strict_nonfinite=false"));
    assert!(stored.provenance().contains("HonorEmbedded"));
    assert!(stored
        .provenance()
        .contains("untagged EXR assumed linear Rec709"));
    assert!(stored
        .provenance()
        .contains("finite signed/extended values retained"));
}
#[test]
fn exr_metadata_payload_and_preview_preflight() {
    let blobs = MemoryBlobStore::default();
    let mut opt = options();
    opt.limits = ResourceLimits::new(1024, 1024, 16384).unwrap();
    for (kind, payload) in [
        (
            "preview",
            [1024u32.to_le_bytes(), 1024u32.to_le_bytes()].concat(),
        ),
        (
            "preview",
            [
                16u32.to_le_bytes().to_vec(),
                32u32.to_le_bytes().to_vec(),
                vec![0; 2048],
            ]
            .concat(),
        ),
        ("custom", vec![0; 1025]),
    ] {
        let complete = kind == "custom" || payload.len() > 8;
        let mut bytes = fixture("signed-float.exr");
        let mut attribute = b"bounded-test\0".to_vec();
        attribute.extend(kind.as_bytes());
        attribute.push(0);
        attribute.extend((payload.len() as i32).to_le_bytes());
        attribute.extend(payload);
        bytes.splice(8..8, attribute);
        if complete {
            // The dependency accepts complete attributes larger than our 1024-byte
            // buffer ceiling, before image dimension validation in the caller.
            assert!(exr::meta::MetaData::read_from_buffered(Cursor::new(&bytes), true).is_ok());
        }
        assert!(
            matches!(
                import(
                    &mut Cursor::new(bytes),
                    &opt,
                    &blobs,
                    &CancelToken::default()
                ),
                Err(FormatError::Core(CoreError::ResourceLimit(
                    LimitKind::BufferBytes
                )))
            ),
            "{kind}"
        );
    }
    // A tiny preview with missing pixels is rejected before exr's soft allocation.
    let mut bytes = fixture("signed-float.exr");
    let mut attribute = b"bounded-test\0preview\0".to_vec();
    attribute.extend(8i32.to_le_bytes());
    attribute.extend(2u32.to_le_bytes());
    attribute.extend(2u32.to_le_bytes());
    bytes.splice(8..8, attribute);
    assert!(matches!(
        import(
            &mut Cursor::new(bytes),
            &opt,
            &blobs,
            &CancelToken::default()
        ),
        Err(FormatError::InvalidData("EXR metadata framing"))
    ));
}
#[test]
fn actual_heic_avif_decode_and_required_encode_rows() {
    for name in ["ramp10.heic", "ramp10.avif"] {
        let (tile, obs) = heif::decode(&fixture(name), &limits()).unwrap();
        assert_eq!(
            (obs.width, obs.height, obs.depth, obs.alpha),
            (32, 16, 10, true)
        );
        assert_eq!((obs.primaries, obs.transfer, obs.matrix), (1, 13, 6));
        let red: HashSet<_> = tile
            .pixels()
            .chunks_exact(4)
            .map(|p| p[0].to_bits())
            .collect();
        assert!(red.len() > 1);
        assert!(obs.off_eight_bit_grid > 0);
        assert!(tile
            .pixels()
            .chunks_exact(4)
            .any(|p| p[3] > 0.0 && p[3] < 1.0));
        println!(
            "decoded {name}: {obs:?}; {} distinct working red values",
            red.len()
        );
        for av1 in [false, true] {
            for depth in [8, 10] {
                let (encoded, encoder) = heif::encode(&tile, av1, depth, &limits()).unwrap();
                let (back, got) = heif::decode(&encoded, &limits()).unwrap();
                assert_eq!(
                    (got.width, got.height, got.depth, got.alpha),
                    (32, 16, depth, true)
                );
                let error = tile
                    .pixels()
                    .chunks_exact(4)
                    .zip(back.pixels().chunks_exact(4))
                    .map(|(a, b)| (a[3] - b[3]).abs())
                    .fold(0.0f32, f32::max);
                assert!(
                    error <= 2.0 / ((1u32 << depth) - 1) as f32,
                    "alpha error {error}"
                );
                println!("encoded av1={av1} depth={depth} encoder={encoder}, {} bytes; decoded {got:?}; max alpha error={error}",encoded.len());
            }
        }
    }
}
#[test]
fn rejects_budgets_cancel_malformed_and_invalid_domains() {
    let bytes = fixture("ramp16.tiff");
    let blobs = MemoryBlobStore::default();
    let mut opt = options();
    opt.limits = ResourceLimits::new(1, 16, bytes.len()).unwrap();
    assert!(matches!(
        import(
            &mut Cursor::new(&bytes),
            &opt,
            &blobs,
            &CancelToken::default()
        ),
        Err(FormatError::Core(CoreError::ResourceLimit(
            LimitKind::Pixels
        )))
    ));
    let cancel = CancelToken::default();
    cancel.cancel();
    assert!(matches!(
        import(&mut Cursor::new(bytes), &options(), &blobs, &cancel),
        Err(FormatError::Core(CoreError::Cancelled))
    ));
    assert!(LinearTile::new(1, 1, vec![0.0, 0.0, 0.0, f32::NAN], &limits()).is_err());
    assert!(LinearTile::new(1, 1, vec![f32::INFINITY, 0.0, 0.0, 1.0], &limits()).is_err());
    assert!(decode_tiff16(b"broken", &limits()).is_err());
    assert!(heif::decode(b"broken", &limits()).is_err());
}
