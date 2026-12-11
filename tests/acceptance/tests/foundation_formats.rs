//! Retained native buffers and importer/source ownership share explicit resources.
use std::{
    io::{Cursor, Read},
    path::PathBuf,
};
use visualysium_core::*;
use visualysium_formats::{heif, icc, metadata::MetadataPolicy, *};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
#[test]
fn native_tiff_heif_and_icc_buffers_hold_shared_charges_and_release_on_failure() {
    let resources =
        limits::Resources::new(16 * 1_048_576, 64 * 1_048_576, 1_048_576, 1024).unwrap();
    let limits = ResourceLimits::default().with_resources(resources.clone());
    let tiff = std::fs::read(root().join("fixtures/images/ramp16.tiff")).unwrap();
    let (w, h, samples) = decode_tiff16(&tiff, &limits).unwrap();
    assert_eq!((w, h), (32, 16));
    let held = resources.cpu.used();
    assert!(held >= samples.len() * 2);
    assert_eq!(resources.scratch.used(), 0);
    let encoded = encode_tiff16(w, h, &samples, &limits).unwrap();
    assert!(resources.cpu.used() >= held + encoded.len());
    drop(samples);
    assert!(resources.cpu.used() >= encoded.len());
    drop(encoded);
    assert_eq!(resources.cpu.used(), 0);
    let avif = std::fs::read(root().join("fixtures/images/ramp10.avif")).unwrap();
    let (frame, obs) = heif::decode(&avif, &limits).unwrap();
    assert_eq!((obs.width, obs.height), (32, 16));
    assert!(resources.cpu.used() >= frame.pixels().len() * 4);
    let alias = frame.clone();
    drop(frame);
    assert!(resources.cpu.used() >= 32 * 16 * 16);
    drop(alias);
    assert_eq!(resources.cpu.used(), 0);
    assert_eq!(resources.scratch.used(), 0);
    let profile = icc::rgb_profile_in(RgbSpace::LinearRec2020, &resources).unwrap();
    let baseline = resources.cpu.used();
    let spec = ColourTransformSpec {
        input: profile.to_vec().into(),
        output: profile.to_vec().into(),
        proof: None,
        intent: RenderingIntent::Relative,
        proof_intent: RenderingIntent::Relative,
        black_point_compensation: false,
    };
    let output = icc::transform_float_in(&spec, &[[-1., 0.25, 2.]], &resources).unwrap();
    assert!(resources.cpu.used() >= baseline + 12);
    for (a, e) in output[0].iter().zip([-1., 0.25, 2.]) {
        assert!((*a - e).abs() < 1e-5);
    }
    drop(output);
    assert_eq!(resources.cpu.used(), baseline);
    assert!(icc::transform_float_in(&spec, &[[f32::NAN, 0., 0.]], &resources).is_err());
    assert_eq!(resources.cpu.used(), baseline);
    assert_eq!(resources.scratch.used(), 0);
    drop(profile);
    assert_eq!(resources.cpu.used(), 0);
    let tiny =
        ResourceLimits::default().with_resources(limits::Resources::new(16, 1024, 1, 1).unwrap());
    assert!(decode_tiff16(&tiff, &tiny).is_err());
    assert_eq!(tiny.resources().cpu.used(), 0);
    assert_eq!(tiny.resources().scratch.used(), 0);
}
#[test]
fn importer_binds_original_profile_decode_settings_and_warnings_in_one_pool() {
    for name in ["ramp16.tiff", "signed-float.exr", "ramp10.avif"] {
        let resources =
            limits::Resources::new(16 * 1_048_576, 64 * 1_048_576, 1_048_576, 1024).unwrap();
        let limits = ResourceLimits::default().with_resources(resources.clone());
        let store =
            MemoryBlobStore::with_resources(resources.clone(), 8 * 1_048_576, 0, None).unwrap();
        let bytes = std::fs::read(root().join("fixtures/images").join(name)).unwrap();
        let options = ImportOptions {
            limits,
            profile_policy: ProfilePolicy::HonorEmbedded,
            raw: Default::default(),
            metadata: MetadataPolicy::Keep,
            strict_nonfinite: true,
        };
        let imported = import(
            &mut Cursor::new(&bytes),
            &options,
            &store,
            &CancelToken::default(),
        )
        .unwrap();
        let source = imported.initial.source();
        let record = imported.sources.record(source).unwrap();
        let provenance = record.typed_provenance();
        assert_eq!(provenance.orientation, 1);
        assert_eq!(provenance.warnings, imported.warnings);
        assert!(!provenance.engine.is_empty());
        assert!(!provenance.engine_version.is_empty());
        assert!(!provenance.decode.as_ref().unwrap().parameters.is_empty());
        assert!(provenance.decode.as_ref().unwrap().version > 0);
        let mut original = vec![];
        store
            .open(record.original().unwrap())
            .unwrap()
            .read_to_end(&mut original)
            .unwrap();
        assert_eq!(original, bytes);
        let mut profile = vec![];
        store
            .open(provenance.input_profile.unwrap())
            .unwrap()
            .read_to_end(&mut profile)
            .unwrap();
        validate_icc_profile(&profile).unwrap();
        let state = imported.initial;
        let detached = state.state_id().unwrap();
        let d = Document::new(state, imported.sources, HistoryLimits::default()).unwrap();
        assert_eq!(d.snapshot().state_id, detached);
        let frame = d
            .snapshot()
            .sources
            .assemble(source, &options.limits, &CancelToken::default())
            .unwrap();
        let held = resources.cpu.used();
        drop(d);
        assert!(resources.cpu.used() >= frame.pixels().len() * 4);
        assert!(resources.cpu.used() < held);
        drop(frame);
        drop(store);
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
    }
}

#[test]
fn public_profile_clones_and_spare_lut_capacity_retain_their_own_charges() {
    let resources = limits::Resources::new(16 << 20, 64 << 20, 1, 1).unwrap();
    let profile = icc::rgb_profile_in(RgbSpace::LinearRec2020, &resources).unwrap();
    let length = profile.len();
    // The native encoder retains spare Vec capacity; its existing charge is
    // deliberately larger than the borrowed serialized profile length.
    let native_charge = resources.cpu.used();
    let spec = ColourTransformSpec {
        input: profile.to_vec().into(),
        output: profile.to_vec().into(),
        proof: Some(profile.to_vec().into()),
        intent: RenderingIntent::Relative,
        proof_intent: RenderingIntent::Absolute,
        black_point_compensation: true,
    };
    let mut samples = Vec::with_capacity(65 * 65 * 65 + 8192);
    samples.resize(65 * 65 * 65, [0.; 3]);
    let capacity = samples.capacity() * std::mem::size_of::<[f32; 3]>();
    let pipeline = ColourPipeline::new_in(samples, spec, &resources).unwrap();
    assert_eq!(resources.cpu.used(), native_charge + capacity + 3 * length);
    let spec = pipeline.spec().clone();
    let proof = spec.proof.as_ref().unwrap().clone();
    drop(pipeline);
    assert_eq!(resources.cpu.used(), native_charge + 3 * length);
    drop(profile);
    assert_eq!(resources.cpu.used(), 3 * length);
    drop(spec);
    assert_eq!(resources.cpu.used(), length);
    validate_icc_profile(&proof).unwrap();
    drop(proof);
    assert_eq!(resources.cpu.used(), 0);
}

#[test]
fn real_public_import_cancels_before_occupied_decode_permits_are_released() {
    use std::{
        io::{Seek, SeekFrom},
        sync::mpsc,
        time::Duration,
    };
    struct ObservedInput(Cursor<Vec<u8>>, Option<mpsc::SyncSender<()>>);
    impl Read for ObservedInput {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buffer)?;
            if n == 0 {
                if let Some(sender) = self.1.take() {
                    sender.send(()).unwrap();
                }
            }
            Ok(n)
        }
    }
    impl Seek for ObservedInput {
        fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(position)
        }
    }
    for name in [
        "images/ramp16.tiff",
        "images/signed-float.exr",
        "images/ramp10.avif",
        "raw/nikon-d70s-bayer.nef",
    ] {
        let resources = limits::Resources::new(64 << 20, 128 << 20, 1, 1).unwrap();
        let store = MemoryBlobStore::with_resources(resources.clone(), 32 << 20, 0, None).unwrap();
        let permits = [
            resources.decode.acquire().unwrap(),
            resources.decode.acquire().unwrap(),
        ];
        let cancel = CancelToken::default();
        let worker_cancel = cancel.clone();
        let (ready, observed) = mpsc::sync_channel(1);
        let (done, outcome) = mpsc::sync_channel(1);
        let bytes = std::fs::read(root().join("fixtures").join(name)).unwrap();
        let worker = std::thread::spawn(move || {
            let mut input = ObservedInput(Cursor::new(bytes), Some(ready));
            let options = ImportOptions {
                limits: ResourceLimits::default(),
                profile_policy: ProfilePolicy::HonorEmbedded,
                raw: Default::default(),
                metadata: MetadataPolicy::Keep,
                strict_nonfinite: true,
            };
            done.send(import(&mut input, &options, &store, &worker_cancel).map(|_| ()))
                .unwrap();
        });
        observed.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(matches!(
            outcome.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        cancel.cancel();
        let result = outcome.recv_timeout(Duration::from_secs(1));
        // Observe completion before freeing a permit; release even on a failure to
        // permit a bounded join and report the actual failed cancellation oracle.
        drop(permits);
        worker.join().unwrap();
        assert_eq!(
            result.unwrap(),
            Err(FormatError::Core(CoreError::Cancelled)),
            "{name}"
        );
        assert_eq!(resources.cpu.used(), 0);
        assert_eq!(resources.scratch.used(), 0);
    }
}
