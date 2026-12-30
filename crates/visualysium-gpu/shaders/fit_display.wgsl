@group(0) @binding(0) var<storage, read> source: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> display: array<u32>;

fn srgb(v: f32) -> f32 {
    let x = clamp(v, 0.0, 1.0);
    if x == 1.0 {
        return 1.0;
    }
    if x <= 0.0031308 {
        return 12.92 * x;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn byte(value: f32) -> u32 {
    let scaled = clamp(value, 0.0, 1.0) * 255.0;
    let lower = floor(scaled);
    let code = u32(lower);
    let fraction = scaled - lower;
    return code + select(0u, 1u, fraction > 0.5 || (fraction == 0.5 && (code & 1u) == 1u));
}

@compute @workgroup_size(128)
fn pack_fit(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let index = invocation.x;
    if index >= arrayLength(&source) {
        return;
    }
    let p = source[index];
    let r = dot(p.rgb, vec3<f32>(1.6604910021, -0.5876411388, -0.0728498633));
    let g = dot(p.rgb, vec3<f32>(-0.1245504745, 1.1328998971, -0.0083494226));
    let b = dot(p.rgb, vec3<f32>(-0.0181507634, -0.1005788980, 1.1187296614));
    display[index] = byte(srgb(b) * p.a)
        | (byte(srgb(g) * p.a) << 8u)
        | (byte(srgb(r) * p.a) << 16u)
        | (byte(p.a) << 24u);
}
