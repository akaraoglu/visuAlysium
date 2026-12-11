use visualysium_core::*;
use visualysium_formats::{decode_tiff16, encode_tiff16, icc};

#[test]
fn native_results_keep_the_session_charge_until_drop() {
    let resources = limits::Resources::new(1_048_576, 16 * 1_048_576, 1, 1).unwrap();
    let limits = ResourceLimits::default().with_resources(resources.clone());
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images/ramp16.tiff");
    let bytes = std::fs::read(path).unwrap();
    let (w, h, samples) = decode_tiff16(&bytes, &limits).unwrap();
    let retained = resources.cpu.used();
    assert!(retained >= samples.len() * 2);
    assert_eq!(resources.scratch.used(), 0);
    let encoded = encode_tiff16(w, h, &samples, &limits).unwrap();
    assert!(resources.cpu.used() >= retained + encoded.len());
    drop(encoded);
    assert_eq!(resources.cpu.used(), retained);
    drop(samples);
    assert_eq!(resources.cpu.used(), 0);
    let profile = icc::rgb_profile_in(RgbSpace::LinearRec2020, &resources).unwrap();
    let spec = ColourTransformSpec {
        input: profile.to_vec().into(),
        output: profile.to_vec().into(),
        proof: None,
        intent: RenderingIntent::Relative,
        proof_intent: RenderingIntent::Relative,
        black_point_compensation: false,
    };
    let before = resources.cpu.used();
    let output = icc::transform_float_in(&spec, &[[0.25, 0.5, 1.]], &resources).unwrap();
    assert!(resources.cpu.used() >= before + 12);
    assert_eq!(resources.scratch.used(), 0);
    drop(output);
    assert_eq!(resources.cpu.used(), before);
    drop(profile);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn importer_profiles_orientation_settings_and_warnings_bind_source_identity() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/images");
    for name in ["ramp16.tiff", "signed-float.exr"] {
        let store = MemoryBlobStore::default();
        let options = visualysium_formats::ImportOptions {
            limits: ResourceLimits::default(),
            profile_policy: visualysium_formats::ProfilePolicy::HonorEmbedded,
            raw: Default::default(),
            metadata: Default::default(),
            strict_nonfinite: true,
        };
        let imported = visualysium_formats::import(
            &mut std::io::Cursor::new(std::fs::read(root.join(name)).unwrap()),
            &options,
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let record = imported.sources.record(imported.initial.source()).unwrap();
        let provenance = record.typed_provenance();
        assert_eq!(provenance.orientation, 1);
        assert_eq!(provenance.warnings, imported.warnings);
        assert!(!provenance.decode.as_ref().unwrap().parameters.is_empty());
        let mut profile = Vec::new();
        std::io::Read::read_to_end(
            &mut store.open(provenance.input_profile.unwrap()).unwrap(),
            &mut profile,
        )
        .unwrap();
        validate_icc_profile(&profile).unwrap();
    }
}

#[test]
fn cloned_pipeline_profiles_are_sealed_owners_and_lut_keeps_spare_capacity_charge() {
    let resources = limits::Resources::new(16 * 1_048_576, 32 * 1_048_576, 1, 1).unwrap();
    let profile = icc::rgb_profile_in(RgbSpace::LinearRec2020, &resources).unwrap();
    let spec = ColourTransformSpec {
        input: profile.to_vec().into(),
        output: profile.to_vec().into(),
        proof: None,
        intent: RenderingIntent::Relative,
        proof_intent: RenderingIntent::Relative,
        black_point_compensation: false,
    };
    let mut samples = Vec::with_capacity(65 * 65 * 65 + 4096);
    samples.resize(65 * 65 * 65, [0.; 3]);
    let bytes = samples.capacity() * std::mem::size_of::<[f32; 3]>();
    let before = resources.cpu.used();
    let pipeline = ColourPipeline::new_in(samples, spec, &resources).unwrap();
    assert_eq!(resources.cpu.used(), before + bytes + 2 * profile.len());
    let retained = pipeline.spec().clone();
    let input = retained.input.clone();
    drop(pipeline);
    assert_eq!(resources.cpu.used(), before + 2 * profile.len());
    validate_icc_profile(&input).unwrap();
    drop(retained);
    assert_eq!(resources.cpu.used(), before + profile.len());
    drop(input);
    assert_eq!(resources.cpu.used(), before);
    drop(profile);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn public_import_cancels_while_each_real_codec_waits_for_shared_decode_permits() {
    use std::io::{Read, Seek};
    use std::sync::mpsc;
    use std::time::Duration;
    struct Input {
        cursor: std::io::Cursor<Vec<u8>>,
        read_done: Option<mpsc::SyncSender<()>>,
    }
    impl Read for Input {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = self.cursor.read(out)?;
            if n == 0 {
                if let Some(sender) = self.read_done.take() {
                    sender.send(()).unwrap();
                }
            }
            Ok(n)
        }
    }
    impl Seek for Input {
        fn seek(&mut self, at: std::io::SeekFrom) -> std::io::Result<u64> {
            self.cursor.seek(at)
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    for path in [
        "images/ramp16.tiff",
        "images/signed-float.exr",
        "images/ramp10.heic",
        "raw/nikon-d70s-bayer.nef",
    ] {
        let resources = limits::Resources::new(64 * 1_048_576, 128 * 1_048_576, 1, 1).unwrap();
        let store =
            MemoryBlobStore::with_resources(resources.clone(), 32 * 1_048_576, 0, None).unwrap();
        let first = resources.decode.acquire().unwrap();
        let second = resources.decode.acquire().unwrap();
        let cancel = CancelToken::default();
        let worker_cancel = cancel.clone();
        let (read_send, read_receive) = mpsc::sync_channel(1);
        let (send, receive) = mpsc::sync_channel(1);
        let mut input = Input {
            cursor: std::io::Cursor::new(std::fs::read(root.join(path)).unwrap()),
            read_done: Some(read_send),
        };
        let worker = std::thread::spawn(move || {
            let options = visualysium_formats::ImportOptions {
                limits: ResourceLimits::default(),
                profile_policy: visualysium_formats::ProfilePolicy::HonorEmbedded,
                raw: Default::default(),
                metadata: Default::default(),
                strict_nonfinite: true,
            };
            let result = visualysium_formats::import(&mut input, &options, &store, &worker_cancel);
            send.send(result.map(|_| ())).unwrap();
        });
        read_receive.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            receive.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        cancel.cancel();
        let result = receive.recv_timeout(Duration::from_secs(1));
        // Release only after observing cancellation; a fresh-token acquire would
        // remain blocked for this entire interval.
        drop(first);
        drop(second);
        worker.join().unwrap();
        assert_eq!(
            result.unwrap(),
            Err(visualysium_formats::FormatError::Core(CoreError::Cancelled)),
            "{path}"
        );
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
        assert!(resources.decode.acquire().is_ok());
    }
}
