//! Public consumer of core/formats, without GTK, desktop or GPU dependencies.
use std::{fs, path::PathBuf, process::Command};
use visualysium_core::{CoreError, LimitKind, ResourceLimits};
use visualysium_formats::{
    native_capabilities, probe_header, probe_icc_roundtrip, FormatError, HeaderKind, NativeLibrary,
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn input(name: &str) -> Vec<u8> {
    fs::read(root().join("fixtures").join(name)).unwrap()
}
fn limits(n: usize) -> ResourceLimits {
    ResourceLimits::new(100_000_000, 1_600_000_000, n).unwrap()
}

#[test]
fn independent_consumer_opens_real_camera_and_container_headers() {
    // Success proves native open/close only; pixel acceptance is in pixels.rs.
    for (kind, path) in [
        (HeaderKind::Raw, "raw/nikon-d70s-bayer.nef"),
        (HeaderKind::Raw, "raw/fujifilm-xe1-xtrans.raf"),
        (HeaderKind::Heif, "images/ramp10.heic"),
        (HeaderKind::Heif, "images/ramp10.avif"),
        (HeaderKind::Metadata, "images/ramp16.png"),
        (HeaderKind::Metadata, "images/ramp16.tiff"),
    ] {
        let data = input(path);
        for _ in 0..3 {
            probe_header(kind, &data, &limits(data.len()))
                .unwrap_or_else(|e| panic!("{path}: {e}"));
        }
        // An otherwise valid file must fail before parsing if its input budget is short.
        assert_eq!(
            probe_header(kind, &data, &limits(data.len() - 1)),
            Err(FormatError::Core(CoreError::ResourceLimit(
                LimitKind::InputBytes
            ))),
            "{path}"
        );
    }
}

#[test]
fn malformed_input_retains_native_library_error_and_does_not_poison_next_open() {
    for (kind, library, path) in [
        (
            HeaderKind::Raw,
            NativeLibrary::LibRaw,
            "raw/nikon-d70s-bayer.nef",
        ),
        (HeaderKind::Heif, NativeLibrary::Heif, "images/ramp10.avif"),
        (
            HeaderKind::Metadata,
            NativeLibrary::Metadata,
            "images/ramp16.png",
        ),
    ] {
        let valid = input(path);
        assert!(
            matches!(probe_header(kind, b"definitely not an image", &limits(valid.len())), Err(FormatError::Native { library: actual, code }) if actual == library && code != 0)
        );
        probe_header(kind, &valid, &limits(valid.len())).unwrap();
        assert!(matches!(
            probe_header(kind, &[], &limits(valid.len())),
            Err(FormatError::Core(CoreError::InvalidParameter(_)))
        ));
    }
}

#[test]
fn high_depth_fixture_sizes_use_separate_checked_core_budgets() {
    let limits = ResourceLimits::new(512, 4096, 4328).unwrap();
    assert_eq!(
        limits.check_input(input("images/ramp16.tiff").len()),
        Ok(())
    );
    assert_eq!(limits.image_bytes(32, 16, 4, 2), Ok(4096));
    assert_eq!(
        limits.image_bytes(32, 16, 4, 4),
        Err(CoreError::ResourceLimit(LimitKind::BufferBytes))
    );
    assert_eq!(
        limits.image_bytes(33, 16, 4, 2),
        Err(CoreError::ResourceLimit(LimitKind::Pixels))
    );
    assert_eq!(
        ResourceLimits::new(u64::MAX, usize::MAX, usize::MAX)
            .unwrap()
            .image_bytes(u32::MAX, u32::MAX, usize::MAX, 4),
        Err(CoreError::SizeOverflow)
    );
    assert!(matches!(
        ResourceLimits::new(1, 0, 1),
        Err(CoreError::InvalidParameter(_))
    ));
}

#[test]
fn native_linkage_and_profile_ownership_work_in_a_headless_consumer() {
    let c = native_capabilities().unwrap();
    assert!(!c.libraw_version.is_empty() && !c.heif_version.is_empty());
    assert!(c.libraw_camera_count > 0);
    assert!(c.metadata_version >= 1402 && c.lcms_version >= 2140);
    // Registrations are diagnostic, never pixel decode evidence.
    println!("registrations (not decode evidence): {c:?}");
    for _ in 0..8 {
        probe_icc_roundtrip().unwrap();
    }
}

#[test]
fn production_workspace_has_four_members_and_headless_libraries_do_not_link_gtk() {
    let output = Command::new(env!("CARGO"))
        .current_dir(root())
        .args([
            "metadata",
            "--no-deps",
            "--locked",
            "--offline",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let members = metadata["workspace_members"].as_array().unwrap();
    assert_eq!(members.len(), 4);
    for name in [
        "visualysium-core",
        "visualysium-formats",
        "visualysium-gpu",
        "visualysium-desktop",
    ] {
        assert!(members.iter().any(|m| m.as_str().unwrap().contains(name)));
    }
    for package in ["visualysium-core", "visualysium-formats"] {
        let tree = Command::new(env!("CARGO"))
            .current_dir(root())
            .args([
                "tree",
                "-p",
                package,
                "-e",
                "normal",
                "--locked",
                "--offline",
                "--prefix",
                "none",
            ])
            .output()
            .unwrap();
        assert!(
            tree.status.success(),
            "{}",
            String::from_utf8_lossy(&tree.stderr)
        );
        let text = String::from_utf8(tree.stdout).unwrap();
        for dependency in text.lines() {
            let name = dependency.split_whitespace().next().unwrap();
            assert!(
                ![
                    "gtk",
                    "gdk",
                    "gsk",
                    "pango",
                    "libadwaita",
                    "wgpu",
                    "visualysium-gpu",
                    "visualysium-desktop"
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix)),
                "GUI/GPU dependency in headless normal graph: {dependency}"
            );
        }
    }
}
