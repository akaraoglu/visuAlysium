use std::io::Cursor;
use visualysium_core::{CancelToken, ResourceLimits};
use visualysium_formats::{
    cache_path_digest, decode_for_viewing, decode_thumbnail_jpeg, encode_thumbnail_jpeg,
    thumbnail_srgb8,
};

fn solid_jpeg(dimensions: [u32; 2], pixel: [u8; 4]) -> Vec<u8> {
    let rgba = pixel.repeat((dimensions[0] * dimensions[1]) as usize);
    encode_thumbnail_jpeg(
        &rgba,
        dimensions,
        &ResourceLimits::default(),
        &CancelToken::default(),
    )
    .unwrap()
    .to_vec()
}

fn exif_with_child(main: &[u8], child: &[u8], orientation: u16) -> Vec<u8> {
    jpeg_with_exif(main, &exif_tiff(child, orientation, true, None))
}

fn exif_tiff(child: &[u8], orientation: u16, little: bool, duplicate: Option<u16>) -> Vec<u8> {
    let short = if little {
        u16::to_le_bytes
    } else {
        u16::to_be_bytes
    };
    let long = if little {
        u32::to_le_bytes
    } else {
        u32::to_be_bytes
    };
    let mut tiff = Vec::from(if little { b"II*\0" } else { b"MM\0*" });
    tiff.extend(long(8));
    tiff.extend(short(1));
    tiff.extend(short(274));
    tiff.extend(short(3));
    tiff.extend(long(1));
    tiff.extend(short(orientation));
    tiff.extend(short(0));
    if child.is_empty() {
        tiff.extend(long(0));
        return tiff;
    }
    tiff.extend(long(26));
    let entries = 2 + u16::from(duplicate.is_some());
    let offset = 26 + 2 + 12 * u32::from(entries) + 4;
    tiff.extend(short(entries));
    for tag in [Some(0x0201), Some(0x0202), duplicate]
        .into_iter()
        .flatten()
    {
        tiff.extend(short(tag));
        tiff.extend(short(4));
        tiff.extend(long(1));
        tiff.extend(long(if tag == 0x0201 {
            offset
        } else {
            child.len() as u32
        }));
    }
    tiff.extend(long(0));
    assert_eq!(tiff.len(), offset as usize);
    tiff.extend(child);
    tiff
}

fn jpeg_with_exif(main: &[u8], tiff: &[u8]) -> Vec<u8> {
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
    jpeg.extend(u16::try_from(tiff.len() + 8).unwrap().to_be_bytes());
    jpeg.extend(b"Exif\0\0");
    jpeg.extend(tiff);
    jpeg.extend_from_slice(&main[2..]);
    jpeg
}

#[test]
fn embedded_jpeg_pixels_follow_all_eight_exif_orientations() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let main = solid_jpeg([384, 192], [64, 64, 64, 255]);
    let (a, b, c, d) = (32, 80, 144, 208);
    let mut rgba = Vec::new();
    for row in 0..96 {
        let (left, right) = if row < 48 { (a, b) } else { (c, d) };
        rgba.extend([left, left, left, 255].repeat(96));
        rgba.extend([right, right, right, 255].repeat(96));
    }
    let child = encode_thumbnail_jpeg(&rgba, [192, 96], &limits, &cancel).unwrap();
    for (index, corners) in [
        [a, b, c, d],
        [b, a, d, c],
        [d, c, b, a],
        [c, d, a, b],
        [a, c, b, d],
        [c, a, d, b],
        [d, b, c, a],
        [b, d, a, c],
    ]
    .into_iter()
    .enumerate()
    {
        let orientation = index as u16 + 1;
        let jpeg = exif_with_child(&main, &child, orientation);
        let thumb = thumbnail_srgb8(&mut Cursor::new(jpeg), 256, &limits, &cancel).unwrap();
        assert_eq!(
            thumb.detail, "Embedded JPEG preview",
            "orientation {orientation}"
        );
        let (source, dims) = if orientation < 5 {
            ([384, 192], [192, 96])
        } else {
            ([192, 384], [96, 192])
        };
        assert_eq!(thumb.source_dimensions, source);
        assert_eq!(thumb.pixels.dimensions, dims);
        let [width, height] = dims.map(|n| n as usize);
        for ((x, y), expected) in [
            (0, 0),
            (width - 1, 0),
            (0, height - 1),
            (width - 1, height - 1),
        ]
        .into_iter()
        .zip(corners)
        {
            let offset = 4 * (y * width + x);
            assert_eq!(
                &thumb.pixels.rgba[offset..offset + 4],
                &[expected, expected, expected, 255],
                "orientation {orientation}, pixel ({x},{y})"
            );
        }
    }
}

#[test]
fn exif_ifd1_rejection_matches_authoritative_jpeg_in_both_byte_orders() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let main = solid_jpeg([400, 200], [64, 64, 64, 255]);
    let child = solid_jpeg([160, 80], [192, 192, 192, 255]);
    let below = solid_jpeg([159, 80], [192, 192, 192, 255]);
    for little in [true, false] {
        let long = if little {
            u32::to_le_bytes
        } else {
            u32::to_be_bytes
        };
        let thumbnail = |tiff: &[u8]| {
            thumbnail_srgb8(
                &mut Cursor::new(jpeg_with_exif(&main, tiff)),
                256,
                &limits,
                &cancel,
            )
            .unwrap()
        };
        let authoritative = thumbnail(&exif_tiff(&[], 6, little, None));
        let valid = exif_tiff(&child, 6, little, None);
        let mut overlap = valid.clone();
        overlap[22..26].copy_from_slice(&long(20));
        let mut data_overlap = valid.clone();
        data_overlap[36..40].copy_from_slice(&long(55));
        let conflicting = jpeg_with_exif(&child, &exif_tiff(&[], 8, little, None));
        for (case, tiff) in [
            ("truncated directory", valid[..55].to_vec()),
            ("IFD0/IFD1 overlap", overlap),
            ("IFD1/JPEG data overlap", data_overlap),
            (
                "duplicate JPEG offset",
                exif_tiff(&child, 6, little, Some(0x0201)),
            ),
            (
                "duplicate JPEG length",
                exif_tiff(&child, 6, little, Some(0x0202)),
            ),
            (
                "child orientation conflict",
                exif_tiff(&conflicting, 6, little, None),
            ),
            ("159 px", exif_tiff(&below, 6, little, None)),
        ] {
            let got = thumbnail(&tiff);
            assert_ne!(
                got.detail, "Embedded JPEG preview",
                "{case}, little={little}"
            );
            assert_eq!(
                got.source_dimensions, authoritative.source_dimensions,
                "{case}"
            );
            assert_eq!(
                got.pixels.dimensions, authoritative.pixels.dimensions,
                "{case}"
            );
            assert_eq!(got.pixels.rgba, authoritative.pixels.rgba, "{case}");
        }
        let agreeing = jpeg_with_exif(&child, &exif_tiff(&[], 6, little, None));
        for tiff in [valid, exif_tiff(&agreeing, 6, little, None)] {
            let got = thumbnail(&tiff);
            assert_eq!(
                got.detail, "Embedded JPEG preview",
                "160 px, little={little}"
            );
            assert_eq!(got.source_dimensions, authoritative.source_dimensions);
            assert_eq!(got.pixels.dimensions, [80, 160]);
            assert_eq!(&got.pixels.rgba[..4], &[192, 192, 192, 255]);
        }
    }
}

#[test]
fn cache_codec_is_baseline_420_bounded_and_opaque() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let dimensions = [19, 9];
    let jpeg = solid_jpeg(dimensions, [126, 126, 126, 255]);
    let sof = jpeg
        .windows(2)
        .position(|marker| marker == [0xff, 0xc0])
        .unwrap();
    assert_eq!(
        [jpeg[sof + 11], jpeg[sof + 14], jpeg[sof + 17]],
        [0x22, 0x11, 0x11]
    );
    let dqt = jpeg
        .windows(2)
        .position(|marker| marker == [0xff, 0xdb])
        .unwrap();
    assert_eq!(jpeg[dqt + 5], 6); // Q82 scales the first standard luma coefficient (16) to 6.
    assert!(!jpeg.windows(4).any(|value| value == b"Exif"));
    let decoded = decode_thumbnail_jpeg(&jpeg, dimensions, &limits, &cancel).unwrap();
    assert_eq!(decoded.dimensions, dimensions);
    assert!(decoded
        .rgba
        .chunks_exact(4)
        .all(|p| p == [126, 126, 126, 255]));
    assert!(decode_thumbnail_jpeg(&jpeg, [9, 19], &limits, &cancel).is_err());
    assert!(decode_thumbnail_jpeg(&jpeg[..jpeg.len() - 2], dimensions, &limits, &cancel).is_err());
    assert!(encode_thumbnail_jpeg(&[0, 0, 0, 127], [1, 1], &limits, &cancel).is_err());
    assert_eq!(cache_path_digest(b"abc")[..4], [0xba, 0x78, 0x16, 0xbf]);
    cancel.cancel();
    assert!(decode_thumbnail_jpeg(&jpeg, dimensions, &limits, &cancel).is_err());
}

#[test]
fn jpeg_thumbnail_honors_orientation_and_rewinds_on_rejection() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let main = solid_jpeg([400, 200], [60, 60, 60, 255]);
    let good = solid_jpeg([200, 100], [160, 160, 160, 255]);
    let bad = solid_jpeg([200, 120], [160, 160, 160, 255]);
    for (child, edge, expected, dimensions) in [
        (&good, 256, true, [100, 200]),
        (&bad, 256, false, [128, 256]),
        (&good, 300, false, [150, 300]),
    ] {
        let mut bytes = b"skip-me".to_vec();
        bytes.extend(exif_with_child(&main, child, 6));
        let mut cursor = Cursor::new(bytes);
        cursor.set_position(7);
        let thumb = thumbnail_srgb8(&mut cursor, edge, &limits, &cancel).unwrap();
        assert_eq!(thumb.source_dimensions, [200, 400]);
        assert_eq!(thumb.pixels.dimensions, dimensions);
        assert_eq!(thumb.detail == "Embedded JPEG preview", expected);
        assert!(thumb.pixels.rgba.chunks_exact(4).all(|pixel| {
            pixel[0].abs_diff(if expected { 160 } else { 60 }) <= 1 && pixel[3] == 255
        }));
    }
}

#[test]
fn embedded_jpeg_rotates_pixels_and_reads_only_the_prefix() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    let main = solid_jpeg([400, 200], [60, 60, 60, 255]);
    let mut rgba = Vec::new();
    for _ in 0..100 {
        rgba.extend([32, 32, 32, 255].repeat(100));
        rgba.extend([192, 192, 192, 255].repeat(100));
    }
    let child = encode_thumbnail_jpeg(&rgba, [200, 100], &limits, &cancel).unwrap();
    let mut source = exif_with_child(&main, &child, 6);
    source.resize(200_000, 0);
    let mut input = Cursor::new(source);
    let thumbnail = thumbnail_srgb8(&mut input, 256, &limits, &cancel).unwrap();
    assert_eq!(input.position(), 131_072);
    assert_eq!(thumbnail.pixels.dimensions, [100, 200]);
    assert_eq!(&thumbnail.pixels.rgba[..4], &[32, 32, 32, 255]);
    assert_eq!(
        &thumbnail.pixels.rgba[199 * 100 * 4..][..4],
        &[192, 192, 192, 255]
    );
}

#[test]
fn png_and_tiff_thumbnail_match_direct_fit() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    for bytes in [
        include_bytes!("data/common-raster/grayalpha8.png").as_slice(),
        include_bytes!("data/common-raster/rgb8.tiff").as_slice(),
    ] {
        let thumb = thumbnail_srgb8(&mut Cursor::new(bytes), 2, &limits, &cancel).unwrap();
        let viewing = decode_for_viewing(&mut Cursor::new(bytes), Some(2), &limits, &cancel)
            .unwrap()
            .unwrap();
        let fit = viewing.fit_srgb8(2, &limits, &cancel).unwrap().unwrap();
        assert_eq!(thumb.source_dimensions, viewing.dimensions);
        assert_eq!(thumb.pixels.dimensions, fit.dimensions);
        assert_eq!(thumb.pixels.rgba, fit.rgba);
    }
}

#[test]
fn camera_thumbnails_remain_read_only() {
    let limits = ResourceLimits::default();
    let cancel = CancelToken::default();
    for (bytes, visible) in [
        (
            include_bytes!("../../../fixtures/raw/fujifilm-xe1-xtrans.raf").as_slice(),
            [4952, 3288],
        ),
        (
            include_bytes!("../../../fixtures/raw/nikon-d70s-bayer.nef").as_slice(),
            [3039, 2014],
        ),
    ] {
        let thumbnail = thumbnail_srgb8(&mut Cursor::new(bytes), 256, &limits, &cancel).unwrap();
        let viewing = decode_for_viewing(&mut Cursor::new(bytes), Some(256), &limits, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(thumbnail.source_dimensions, visible);
        assert_eq!(thumbnail.detail, "Camera JPEG preview");
        assert_eq!(viewing.preview_detail(), Some("Camera JPEG preview"));
        assert!(!viewing.is_full_resolution());
        assert!(!viewing.supports_srgb8_detail());
        assert_eq!(
            thumbnail.pixels.rgba,
            viewing
                .fit_srgb8(256, &limits, &cancel)
                .unwrap()
                .unwrap()
                .rgba
        );
    }
}
