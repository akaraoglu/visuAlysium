//! I0 requirements: immutable, licensed originals and real high-depth containers.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fs, path::PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn manifest() -> Value {
    serde_json::from_slice(&fs::read(root().join("fixtures/manifest.json")).unwrap()).unwrap()
}
fn bytes(path: &str) -> Vec<u8> {
    fs::read(root().join(path)).unwrap_or_else(|e| panic!("required fixture {path}: {e}"))
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[test]
fn required_inputs_are_regular_immutable_files_with_provenance() {
    let m = manifest();
    assert_eq!(m["schema_version"], 1);
    let rows = m["fixtures"].as_array().unwrap();
    let required = [
        "fixtures/raw/nikon-d70s-bayer.nef",
        "fixtures/raw/fujifilm-xe1-xtrans.raf",
        "fixtures/images/ramp16.tiff",
        "fixtures/images/ramp16.png",
        "fixtures/images/signed-float.exr",
        "fixtures/images/ramp10.heic",
        "fixtures/images/ramp10.avif",
        "fixtures/icc/linear-rec2020.icc",
        "fixtures/fonts/DejaVuSans.ttf",
        "fixtures/fonts/copyright",
    ];
    let mut seen = HashSet::new();
    for row in rows {
        let path = row["path"].as_str().unwrap();
        assert!(required.contains(&path), "unreviewed fixture row: {path}");
        assert!(seen.insert(path), "duplicate fixture {path}");
        let metadata = fs::symlink_metadata(root().join(path)).unwrap();
        assert!(
            metadata.file_type().is_file(),
            "regular file required: {path}"
        );
        let data = bytes(path);
        assert!(!data.is_empty());
        assert_eq!(row["bytes"].as_u64().unwrap(), data.len() as u64, "{path}");
        assert_eq!(row["sha256"].as_str().unwrap(), digest(&data), "{path}");
        for field in ["origin", "license", "source", "container"] {
            assert!(!row[field].as_str().unwrap().is_empty(), "{path}: {field}");
        }
        for field in ["tool", "method"] {
            assert!(!row["reference"][field].as_str().unwrap().is_empty());
        }
        if let Some(license) = row["license_file"].as_str() {
            assert!(required.contains(&license));
            assert!(!bytes(license).is_empty());
        }
    }
    for path in required {
        assert!(seen.contains(path), "missing required input: {path}");
    }
}

#[test]
fn original_cameras_match_published_cc0_catalogue_and_distinct_cfas() {
    let m = manifest();
    for (name, make, model, cfa, hash, size, filters, width, height) in [
        (
            "nikon-d70s-bayer.nef",
            "Nikon",
            "D70s",
            "Bayer",
            "6c46f9854033e7623ebbb5de8c951df6762ca44f05d45035ccc5cb7e9f4e5692",
            5_193_213,
            505_290_270,
            3039,
            2014,
        ),
        (
            "fujifilm-xe1-xtrans.raf",
            "Fujifilm",
            "X-E1",
            "X-Trans",
            "0fa01fa1a674bcfa40f659225b4e66c5bedf15d2f78407ca1966dc8f38cd0e9f",
            26_146_816,
            9,
            4952,
            3288,
        ),
    ] {
        let path = format!("fixtures/raw/{name}");
        let row = m["fixtures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == path)
            .unwrap();
        // Hashes are from the published catalogue supplied in the approved handoff.
        assert_eq!(digest(&bytes(&path)), hash);
        assert_eq!(row["published_sha256"], hash);
        assert_eq!(row["bytes"], size);
        assert_eq!(row["origin"], "original-camera");
        assert_eq!(row["license"], "CC0-1.0");
        assert!(row["source"]
            .as_str()
            .unwrap()
            .starts_with("https://raw.pixls.us/getfile.php/"));
        let catalogue = row["catalogue_row"].as_array().unwrap();
        assert_eq!(catalogue[0], make);
        assert_eq!(catalogue[1], model);
        assert!(catalogue[5]
            .as_str()
            .unwrap()
            .contains("creativecommons.org/publicdomain/zero/1.0/"));
        assert!(catalogue[7].as_str().unwrap().contains(hash));
        assert_eq!(row["camera"]["make"], make);
        assert_eq!(row["camera"]["model"], model);
        assert_eq!(row["camera"]["cfa"], cfa);
        assert_eq!(row["camera"]["filters"], filters);
        assert!(!row["camera"]["firmware"].as_str().unwrap().is_empty());
        assert_eq!(row["depth"], 12);
        assert_eq!(row["width"], width);
        assert_eq!(row["height"], height);
        assert_eq!(row["alpha"], "none");
        assert_eq!(row["reference"]["properties"]["version"], "0.21.2-Release");
        let properties = &row["reference"]["properties"];
        assert!(
            properties["mosaic_distinct_codes"]
                .as_str()
                .unwrap()
                .parse::<u32>()
                .unwrap()
                > 256
        );
        assert!(
            properties["mosaic_max"]
                .as_str()
                .unwrap()
                .parse::<u32>()
                .unwrap()
                <= 4095
        );
    }
}

fn u16le(b: &[u8]) -> u16 {
    u16::from_le_bytes(b[..2].try_into().unwrap())
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn tiff_tag(b: &[u8], tag: u16) -> Vec<u32> {
    let ifd = u32le(&b[4..]) as usize;
    for e in b[ifd + 2..]
        .chunks_exact(12)
        .take(u16le(&b[ifd..]) as usize)
    {
        if u16le(e) != tag {
            continue;
        }
        let size = match u16le(&e[2..]) {
            3 => 2,
            4 => 4,
            t => panic!("unsupported fixture TIFF type {t}"),
        };
        let n = u32le(&e[4..]) as usize;
        let data = if n * size <= 4 {
            &e[8..]
        } else {
            &b[u32le(&e[8..]) as usize..]
        };
        return data
            .chunks_exact(size)
            .take(n)
            .map(|s| if size == 2 { u16le(s) as u32 } else { u32le(s) })
            .collect();
    }
    panic!("missing fixture TIFF tag {tag}");
}

#[test]
fn tiff16_contains_exact_off_eight_bit_grid_samples_and_straight_alpha() {
    let b = bytes("fixtures/images/ramp16.tiff");
    assert_eq!(&b[..4], b"II*\0");
    for (tag, value) in [
        (256, vec![32]),
        (257, vec![16]),
        (258, vec![16; 4]),
        (259, vec![1]),
        (262, vec![2]),
        (277, vec![4]),
        (338, vec![2]),
    ] {
        assert_eq!(tiff_tag(&b, tag), value, "TIFF tag {tag}");
    }
    let offsets = tiff_tag(&b, 273);
    let counts = tiff_tag(&b, 279);
    assert_eq!(offsets.len(), counts.len());
    let raw: Vec<u8> = offsets
        .iter()
        .zip(counts)
        .flat_map(|(o, n)| b[*o as usize..(*o + n) as usize].iter().copied())
        .collect();
    assert_eq!(raw.len(), 32 * 16 * 8);
    let mut red = HashSet::new();
    for (i, p) in raw.chunks_exact(8).enumerate() {
        let i = i as u32;
        let expected = [
            127 * i,
            65535 - 127 * i,
            (313 * i) % 65536,
            (197 * i) % 65536,
        ];
        for (actual, expected) in p.chunks_exact(2).zip(expected) {
            assert_eq!(u16le(actual) as u32, expected);
        }
        red.insert(u16le(p));
    }
    assert_eq!(
        red.len(),
        512,
        "fixture must detect an intermediate 8-bit path"
    );
    assert!(red.iter().any(|v| v % 257 != 0));
}

fn cstring(b: &[u8], p: &mut usize) -> String {
    let end = *p + b[*p..].iter().position(|x| *x == 0).unwrap();
    let s = std::str::from_utf8(&b[*p..end]).unwrap().to_owned();
    *p = end + 1;
    s
}

#[test]
fn exr_is_float_with_exact_signed_extended_pixels_and_alpha() {
    let b = bytes("fixtures/images/signed-float.exr");
    assert_eq!(&b[..4], &[0x76, 0x2f, 0x31, 0x01]);
    assert_eq!(u32le(&b[4..]), 2, "single-part scanline EXR v2");
    let mut p = 8;
    let mut channels = Vec::new();
    let mut dimensions = false;
    let mut uncompressed = false;
    loop {
        let name = cstring(&b, &mut p);
        if name.is_empty() {
            break;
        }
        let kind = cstring(&b, &mut p);
        let n = u32le(&b[p..]) as usize;
        p += 4;
        let value = &b[p..p + n];
        p += n;
        match name.as_str() {
            "channels" => {
                assert_eq!(kind, "chlist");
                let mut cp = 0;
                loop {
                    let ch = cstring(value, &mut cp);
                    if ch.is_empty() {
                        break;
                    }
                    assert_eq!(u32le(&value[cp..]), 2, "FLOAT, not HALF");
                    assert_eq!(u32le(&value[cp + 8..]), 1);
                    assert_eq!(u32le(&value[cp + 12..]), 1);
                    cp += 16;
                    channels.push(ch);
                }
            }
            "dataWindow" => {
                assert_eq!(value, &[0, 0, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 3, 0, 0, 0]);
                dimensions = true;
            }
            "compression" => {
                assert_eq!(value, &[0]);
                uncompressed = true;
            }
            _ => {}
        }
    }
    assert!(dimensions && uncompressed);
    let mut sorted = channels.clone();
    sorted.sort();
    assert_eq!(sorted, ["A", "B", "G", "R"]);
    for y in 0..4 {
        let offset = u64::from_le_bytes(b[p + y * 8..p + y * 8 + 8].try_into().unwrap()) as usize;
        assert_eq!(u32le(&b[offset..]) as usize, y);
        assert_eq!(u32le(&b[offset + 4..]), 128);
        let line = &b[offset + 8..offset + 136];
        for (c, ch) in channels.iter().enumerate() {
            for x in 0..8 {
                let actual = f32::from_le_bytes(
                    line[(c * 8 + x) * 4..(c * 8 + x + 1) * 4]
                        .try_into()
                        .unwrap(),
                );
                let expected = match ch.as_str() {
                    "R" => (x as f32 - 2.0) / 4.0,
                    "G" => x as f32 / 4.0,
                    "B" => 2.0 - x as f32 / 4.0,
                    "A" => (x % 4) as f32 / 4.0,
                    _ => unreachable!(),
                };
                assert_eq!(actual.to_bits(), expected.to_bits(), "{ch} ({x},{y})");
            }
        }
    }
}

#[test]
fn other_container_headers_agree_with_independent_reference_properties() {
    let png = bytes("fixtures/images/ramp16.png");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 32);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 16);
    assert_eq!(&png[24..26], &[16, 6]);
    let m = manifest();
    for (path, brand) in [
        ("fixtures/images/ramp10.heic", b"heic"),
        ("fixtures/images/ramp10.avif", b"avif"),
    ] {
        let b = bytes(path);
        assert_eq!(&b[4..8], b"ftyp");
        assert_eq!(&b[8..12], brand);
        let r = m["fixtures"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == path)
            .unwrap();
        assert_eq!(r["depth"], 10);
        assert_eq!(r["width"], 32);
        assert_eq!(r["height"], 16);
        let info = r["reference"]["info"].as_str().unwrap();
        for property in [
            "32x16",
            "bit depth: 10",
            "alpha channel: yes",
            "color profile: nclx",
        ] {
            assert!(info.contains(property));
        }
    }
    let icc = bytes("fixtures/icc/linear-rec2020.icc");
    assert_eq!(
        u32::from_be_bytes(icc[..4].try_into().unwrap()) as usize,
        icc.len()
    );
    assert_eq!(&icc[16..24], b"RGB XYZ ");
    assert_eq!(&icc[36..40], b"acsp");
    let font = bytes("fixtures/fonts/DejaVuSans.ttf");
    assert_eq!(&font[..4], &[0, 1, 0, 0]);
    let license = String::from_utf8(bytes("fixtures/fonts/copyright")).unwrap();
    assert!(license.contains("Permission is hereby granted"));
    assert!(license.contains("DejaVu changes are in public domain"));
}
