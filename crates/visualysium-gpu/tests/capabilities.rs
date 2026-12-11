use visualysium_gpu::readback::RgbaLayout;
#[test]
fn exposure_shader_validates_with_the_pinned_wgpu_parser() {
    let module =
        wgpu::naga::front::wgsl::parse_str(include_str!("../shaders/colour.wgsl")).unwrap();
    wgpu::naga::valid::Validator::new(
        wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .unwrap();
}

#[test]
fn final_byte_layout_accounts_padding_in_budget() {
    let layout = RgbaLayout::new(65, 7, 3584).unwrap();
    assert_eq!(layout.stride, 512);
    assert_eq!(layout.size, 3584);
    assert!(RgbaLayout::new(65, 7, 3583).is_err());
    assert_eq!(layout.strip(&vec![0; 3584]).unwrap().len(), 65 * 7 * 4);
    assert!(layout.strip(&vec![0; 3583]).is_err());
}
