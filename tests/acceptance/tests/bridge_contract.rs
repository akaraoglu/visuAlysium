//! Public byte-layout and display-conversion checks runnable without a display/GPU.
#[path = "support/bridge_reference.rs"]
pub(crate) mod reference;
use visualysium_core::{from_working, LinearFrame, ResourceLimits, RgbSpace};
use visualysium_desktop::canvas::DisplayFrame;
use visualysium_gpu::readback::RgbaLayout;

#[test]
fn aligned_rows_strip_only_zero_padding_and_preserve_channel_order() {
    for (width, stride) in [(1, 256), (63, 256), (64, 256), (65, 512), (257, 1280)] {
        let layout = RgbaLayout::new(width, 7, 8960).unwrap();
        assert_eq!(layout.stride, stride);
        assert_eq!(layout.size, stride as u64 * 7);
        let mut padded = vec![0; layout.size as usize];
        let expected: Vec<u8> = (0..width * 7)
            .flat_map(|i| [i as u8, (i >> 8) as u8, 19, 255])
            .collect();
        for (y, row) in padded.chunks_exact_mut(stride as usize).enumerate() {
            let start = y * width as usize * 4;
            row[..width as usize * 4].copy_from_slice(&expected[start..start + width as usize * 4]);
        }
        assert_eq!(layout.strip(&padded).unwrap(), expected);
        assert!(layout.strip(&padded[..padded.len() - 1]).is_err());
        if width * 4 < stride {
            padded[width as usize * 4] = 1;
            assert!(layout.strip(&padded).is_err());
            assert!(DisplayFrame::new(width, 7, stride as usize, padded).is_err());
        }
    }
    for (w, h, budget) in [
        (0, 1, 256),
        (1, 0, 256),
        (65, 7, 3583),
        (u32::MAX, 1, u64::MAX),
    ] {
        assert!(RgbaLayout::new(w, h, budget).is_err());
    }
}

#[test]
fn display_conversion_keeps_extended_straight_source_and_rejects_bad_frames() {
    let limits = ResourceLimits::new(1799, 65536, 65536).unwrap();
    let samples = reference::exposure(257);
    let tile = LinearFrame::new(257, 7, samples.clone(), &limits).unwrap();
    DisplayFrame::from_tile(&tile).unwrap();
    assert_eq!(tile.pixels(), samples);
    for p in samples.chunks_exact(4) {
        let rgb = from_working([p[0], p[1], p[2]], RgbSpace::Srgb);
        let actual = [
            (rgb[0].clamp(0., 1.) * p[3] * 255.).round_ties_even() as u8,
            (rgb[1].clamp(0., 1.) * p[3] * 255.).round_ties_even() as u8,
            (rgb[2].clamp(0., 1.) * p[3] * 255.).round_ties_even() as u8,
            (p[3] * 255.).round_ties_even() as u8,
        ];
        reference::near(&actual, &reference::display(p), 1);
    }
    assert!(samples.iter().any(|v| *v < 0.));
    assert!(samples.iter().any(|v| *v > 1.));
    for (w, h, stride, bytes) in [
        (0, 1, 4, vec![0; 4]),
        (2, 1, 4, vec![0; 4]),
        (1, 1, 4, vec![255, 0, 0, 128]),
        (1, 1, 8, vec![0, 0, 0, 0, 1, 0, 0, 0]),
        (1, 1, 4, vec![0; 3]),
    ] {
        assert!(DisplayFrame::new(w, h, stride, bytes).is_err());
    }
    // Anchor the independently derived transform at unambiguous neutral endpoints.
    reference::near(&reference::display(&[0., 0., 0., 0.5]), &[0, 0, 0, 128], 0);
    reference::near(&reference::display(&[1., 1., 1., 1.]), &[255; 4], 0);
    assert_ne!(
        reference::content_hash(b"P0c-f32", &[0; 4]),
        reference::content_hash(b"P0c-rgba8", &[0; 4])
    );
}

#[test]
fn display_bytes_remain_charged_until_the_owned_frame_drops() {
    let resources = visualysium_core::limits::Resources::default();
    let baseline = resources.ui.used();
    let frame = DisplayFrame::new(257, 1, 1028, vec![0; 1028]).unwrap();
    assert_eq!(resources.ui.used(), baseline + 1028);
    assert_eq!(frame.as_ref(), &[0; 1028]);
    drop(frame);
    assert_eq!(resources.ui.used(), baseline);
}
