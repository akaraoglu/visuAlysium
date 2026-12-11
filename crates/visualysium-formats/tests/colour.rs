use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
};
use visualysium_core::*;
use visualysium_formats::{compile_colour, icc::transform_float};
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
#[test]
fn lcms_float_proof_reference_and_immutable_tetrahedral_lut() {
    let binary = std::env::temp_dir().join(format!("t007-colour-{}", std::process::id()));
    let profile = binary.with_extension("icc");
    let flags = Command::new("pkg-config")
        .args(["--cflags", "--libs", "lcms2"])
        .output()
        .unwrap();
    assert!(flags.status.success());
    let built = Command::new("c++")
        .arg("-std=c++17")
        .arg(root().join("crates/visualysium-formats/native/reference_colour.cpp"))
        .args(String::from_utf8(flags.stdout).unwrap().split_whitespace())
        .arg("-o")
        .arg(&binary)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let source_path = root().join("fixtures/icc/linear-rec2020.icc");
    let source: Arc<[u8]> = std::fs::read(&source_path).unwrap().into();
    let mut samples = vec![
        [-0.25, 0.0, 2.0],
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        [0.18, 0.18, 0.18],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    for i in 0..257 {
        samples.push([
            ((i * 37) % 257) as f32 / 256.0,
            ((i * 71) % 257) as f32 / 256.0,
            ((i * 131) % 257) as f32 / 256.0,
        ]);
    }
    for proof in [false, true] {
        for intent in [RenderingIntent::Relative, RenderingIntent::Absolute] {
            let mut child = Command::new(&binary)
                .arg(&source_path)
                .arg(&profile)
                .arg(if proof { "1" } else { "0" })
                .arg((intent as u32).to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            {
                let mut input = child.stdin.take().unwrap();
                for rgb in &samples {
                    for v in rgb {
                        input.write_all(&v.to_ne_bytes()).unwrap();
                    }
                }
            }
            let reference = child.wait_with_output().unwrap();
            assert!(reference.status.success());
            assert_eq!(reference.stdout.len(), samples.len() * 12);
            let srgb: Arc<[u8]> = std::fs::read(&profile).unwrap().into();
            let spec = ColourTransformSpec {
                input: source.clone(),
                output: srgb.clone(),
                proof: proof.then_some(srgb),
                intent,
                proof_intent: RenderingIntent::Absolute,
                black_point_compensation: true,
            };
            let actual = transform_float(&spec, &samples).unwrap();
            let mut max = 0.0f32;
            for (a, b) in actual
                .iter()
                .flatten()
                .zip(reference.stdout.chunks_exact(4))
            {
                let b = f32::from_ne_bytes(b.try_into().unwrap());
                max = max.max((*a - b).abs());
            }
            assert!(max <= 1e-6, "{max}");
            if !proof && matches!(intent, RenderingIntent::Relative) {
                let gray = actual[3];
                let expected = srgb_encode(0.18);
                for v in gray {
                    assert!((v - expected).abs() < 0.001, "gray {v} vs {expected}");
                }
                let lut = compile_colour(&spec).unwrap();
                let mut error = 0.0f32;
                for (rgb, expected) in samples.iter().skip(7).zip(actual.iter().skip(7)) {
                    let got = lut.evaluate(*rgb).unwrap();
                    for c in 0..3 {
                        error = error.max((got[c] - expected[c]).abs());
                    }
                }
                let actual = samples
                    .iter()
                    .skip(7)
                    .map(|rgb| lut.evaluate(*rgb).unwrap())
                    .collect::<Vec<_>>();
                let (mean, max) = visualysium_formats::icc::compare_delta_e(
                    &spec.output,
                    &actual,
                    &transform_float(&spec, &samples[7..]).unwrap(),
                )
                .unwrap();
                assert!(mean <= 1.0 && max <= 2.0);
                println!("65^3 tetrahedral LUT max channel error={error}; fixture DeltaE00 mean={mean} max={max}; compile also validates 1024 samples");
                assert!(lut.evaluate([-0.01, 0.0, 1.0]).is_err());
            }
            println!("LCMS 2.14 Rec2020 D65 linear fixture -> standard sRGB D65 via ICC D50 PCS, intent={intent:?}, proof={proof}, proof intent=absolute BPC=true; {} samples exact vs direct reference, max abs error={max}",samples.len());
        }
    }
    std::fs::remove_file(binary).unwrap();
    std::fs::remove_file(profile).unwrap();
}
