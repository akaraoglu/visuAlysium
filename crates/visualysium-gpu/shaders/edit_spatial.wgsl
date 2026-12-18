// Spatial, geometry, and mask-sampling compute kernels.

struct StitchParams {
    tile_w: u32,
    tile_h: u32,
    dst_x: u32,
    dst_y: u32,
    region_w: u32,
    region_h: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<storage, read> stitch_src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> stitch_dst: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> stitch_p: StitchParams;

@compute @workgroup_size(16, 16)
fn stitch_rgba(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= stitch_p.tile_w || gid.y >= stitch_p.tile_h {
        return;
    }
    let dx = stitch_p.dst_x + gid.x;
    let dy = stitch_p.dst_y + gid.y;
    if dx >= stitch_p.region_w || dy >= stitch_p.region_h {
        return;
    }
    stitch_dst[dy * stitch_p.region_w + dx] = stitch_src[gid.y * 256u + gid.x];
}

@group(0) @binding(0) var<storage, read> stitch_mask_src: array<f32>;
@group(0) @binding(1) var<storage, read_write> stitch_mask_dst: array<f32>;
@group(0) @binding(2) var<uniform> stitch_mask_p: StitchParams;

@compute @workgroup_size(16, 16)
fn stitch_mask(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= stitch_mask_p.tile_w || gid.y >= stitch_mask_p.tile_h {
        return;
    }
    let dx = stitch_mask_p.dst_x + gid.x;
    let dy = stitch_mask_p.dst_y + gid.y;
    if dx >= stitch_mask_p.region_w || dy >= stitch_mask_p.region_h {
        return;
    }
    stitch_mask_dst[dy * stitch_mask_p.region_w + dx] = stitch_mask_src[gid.y * 256u + gid.x];
}

struct SpatialParams {
    out_w: u32,
    out_h: u32,
    region_w: u32,
    region_h: u32,
    // Signed integer offsets stored as i32
    out_x: i32,
    out_y: i32,
    region_x: i32,
    region_y: i32,
    extent_x: i32,
    extent_y: i32,
    extent_x1: i32,
    extent_y1: i32,
    radius: i32,
    mode: u32,
    exact: u32,
    _pad: u32,
    // Float parameters (sigma/amount/threshold/strength OR inverse homography rows)
    f0: vec4<f32>,
    f1: vec4<f32>,
    f2: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> sp_src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> sp_aux: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> sp_dst: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> sp: SpatialParams;
@group(0) @binding(4) var<storage, read> weights_buf: array<f32>;

fn read_clamped(px: i32, py: i32) -> vec4<f32> {
    let cx = clamp(px, sp.extent_x, sp.extent_x1 - 1);
    let cy = clamp(py, sp.extent_y, sp.extent_y1 - 1);
    let rx = u32(clamp(cx - sp.region_x, 0, i32(sp.region_w) - 1));
    let ry = u32(clamp(cy - sp.region_y, 0, i32(sp.region_h) - 1));
    return sp_src[ry * sp.region_w + rx];
}

fn read_finite(px: i32, py: i32) -> vec4<f32> {
    if px < sp.extent_x || py < sp.extent_y || px >= sp.extent_x1 || py >= sp.extent_y1 {
        return vec4<f32>(0.0);
    }
    let rx = px - sp.region_x;
    let ry = py - sp.region_y;
    if rx < 0 || ry < 0 || rx >= i32(sp.region_w) || ry >= i32(sp.region_h) {
        return vec4<f32>(0.0);
    }
    return sp_src[u32(ry) * sp.region_w + u32(rx)];
}

// Pass 1 of GaussianBlur / Unsharp: horizontal premultiplied convolution over
// rows covering [out_y - radius, out_y + out_h + radius) for columns [out_x, out_x + out_w).
// Output buffer sp_dst has dimensions out_w * (out_h + 2 * radius).
@compute @workgroup_size(16, 16)
fn blur_h(@builtin(global_invocation_id) gid: vec3<u32>) {
    let r = sp.radius;
    let tmp_h = sp.out_h + u32(2 * r);
    if gid.x >= sp.out_w || gid.y >= tmp_h {
        return;
    }
    let px = sp.out_x + i32(gid.x);
    let py = sp.out_y - r + i32(gid.y);
    var sum = vec4<f32>(0.0);
    for (var dx: i32 = -r; dx <= r; dx += 1) {
        let p = read_clamped(px + dx, py);
        let w = weights_buf[u32(dx + r)];
        sum += vec4<f32>(p.rgb * (p.a * w), p.a * w);
    }
    sp_dst[gid.y * sp.out_w + gid.x] = sum;
}

// Pass 2 of GaussianBlur: vertical convolution from sp_aux (tmp_h * out_w) -> sp_dst (256-strided tile)
@compute @workgroup_size(16, 16)
fn blur_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= sp.out_w || gid.y >= sp.out_h {
        return;
    }
    let r = sp.radius;
    var sum = vec4<f32>(0.0);
    for (var dy: i32 = -r; dy <= r; dy += 1) {
        let row = u32(i32(gid.y) + r + dy);
        let p = sp_aux[row * sp.out_w + gid.x];
        let w = weights_buf[u32(dy + r)];
        sum += p * w;
    }
    let alpha = clamp(sum.a, 0.0, 1.0);
    var out = vec4<f32>(0.0);
    if alpha > 1e-8 {
        out = vec4<f32>(sum.rgb / alpha, alpha);
    }
    sp_dst[gid.y * 256u + gid.x] = out;
}

// Pass 2 of Unsharp: vertical blur from sp_aux + original center from sp_src -> sp_dst (256-strided tile)
@compute @workgroup_size(16, 16)
fn unsharp_v(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= sp.out_w || gid.y >= sp.out_h {
        return;
    }
    let px = sp.out_x + i32(gid.x);
    let py = sp.out_y + i32(gid.y);
    let center = read_clamped(px, py);
    if center.a == 0.0 {
        sp_dst[gid.y * 256u + gid.x] = vec4<f32>(0.0);
        return;
    }
    let r = sp.radius;
    var sum = vec4<f32>(0.0);
    for (var dy: i32 = -r; dy <= r; dy += 1) {
        let row = u32(i32(gid.y) + r + dy);
        let p = sp_aux[row * sp.out_w + gid.x];
        let w = weights_buf[u32(dy + r)];
        sum += p * w;
    }
    var blur_rgb = vec3<f32>(0.0);
    if sum.a > 1e-8 {
        blur_rgb = sum.rgb / sum.a;
    }
    let luma_w = vec3<f32>(0.2627, 0.6780, 0.0593);
    let delta = dot(luma_w, center.rgb) - dot(luma_w, blur_rgb);
    var out_rgb = center.rgb;
    if abs(delta) >= sp.f0.y {
        out_rgb = center.rgb + sp.f0.x * (center.rgb - blur_rgb);
    }
    sp_dst[gid.y * 256u + gid.x] = vec4<f32>(out_rgb, center.a);
}

// BilateralDenoise: sp_src -> sp_dst (256-strided tile)
// f0 = (inv_two_spatial_sq, inv_two_range_sq, strength, 0.0)
@compute @workgroup_size(16, 16)
fn bilateral(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= sp.out_w || gid.y >= sp.out_h {
        return;
    }
    let px = sp.out_x + i32(gid.x);
    let py = sp.out_y + i32(gid.y);
    let center = read_clamped(px, py);
    if center.a == 0.0 {
        sp_dst[gid.y * 256u + gid.x] = vec4<f32>(0.0);
        return;
    }
    let r = sp.radius;
    var sum_rgb = vec3<f32>(0.0);
    var sum_w: f32 = 0.0;
    for (var dy: i32 = -r; dy <= r; dy += 1) {
        for (var dx: i32 = -r; dx <= r; dx += 1) {
            let p = read_clamped(px + dx, py + dy);
            if p.a == 0.0 {
                continue;
            }
            let diff = p.rgb - center.rgb;
            let dist_sq = dot(diff, diff);
            let sp_sq = f32(dx * dx + dy * dy);
            let w = exp(-sp_sq * sp.f0.x - dist_sq * sp.f0.y) * p.a;
            sum_rgb += w * p.rgb;
            sum_w += w;
        }
    }
    var filtered = vec3<f32>(0.0);
    if sum_w > 1e-8 {
        filtered = sum_rgb / sum_w;
    }
    let out_rgb = center.rgb + sp.f0.z * (filtered - center.rgb);
    sp_dst[gid.y * 256u + gid.x] = vec4<f32>(out_rgb, center.a);
}

const PI: f32 = 3.14159265358979323846;

fn sample_weight(mode: u32, t: f32) -> f32 {
    if mode == 0u {
        // Nearest: [-0.5, 0.5)
        return select(0.0, 1.0, t >= -0.5 && t < 0.5);
    }
    if mode == 1u {
        // Bilinear
        return max(1.0 - abs(t), 0.0);
    }
    // Lanczos3
    let a = abs(t);
    if a < 1e-7 {
        return 1.0;
    }
    if a >= 3.0 {
        return 0.0;
    }
    let p = PI * t;
    let p3 = p / 3.0;
    return (sin(p) / p) * (sin(p3) / p3);
}

// Resample / Transform: inverse homography in (f0.xyz, f1.xyz, f2.xyz)
// sp_src -> sp_dst (256-strided tile)
@compute @workgroup_size(16, 16)
fn resample(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= sp.out_w || gid.y >= sp.out_h {
        return;
    }
    let x = f32(sp.out_x + i32(gid.x)) + 0.5;
    let y = f32(sp.out_y + i32(gid.y)) + 0.5;
    let d = sp.f2.x * x + sp.f2.y * y + sp.f2.z;
    if d == 0.0 {
        sp_dst[gid.y * 256u + gid.x] = vec4<f32>(0.0);
        return;
    }
    let sx = (sp.f0.x * x + sp.f0.y * y + sp.f0.z) / d;
    let sy = (sp.f1.x * x + sp.f1.y * y + sp.f1.z) / d;
    if sp.exact != 0u {
        sp_dst[gid.y * 256u + gid.x] = read_finite(i32(floor(sx)), i32(floor(sy)));
        return;
    }
    let ax = max(abs((sp.f0.x - sx * sp.f2.x) / d) + abs((sp.f0.y - sx * sp.f2.y) / d), 1.0);
    let ay = max(abs((sp.f1.x - sy * sp.f2.x) / d) + abs((sp.f1.y - sy * sp.f2.y) / d), 1.0);
    let radius = select(select(0.5, 1.0, sp.mode == 1u), 3.0, sp.mode == 2u);
    let x0 = i32(ceil(sx - radius * ax - 0.5));
    let x1 = i32(floor(sx + radius * ax - 0.5)) + 1;
    let y0 = i32(ceil(sy - radius * ay - 0.5));
    let y1 = i32(floor(sy + radius * ay - 0.5)) + 1;

    var sum_rgb = vec3<f32>(0.0);
    var sum_a: f32 = 0.0;
    var sum_w: f32 = 0.0;
    for (var py: i32 = y0; py < y1; py += 1) {
        let wy = sample_weight(sp.mode, (sy - (f32(py) + 0.5)) / ay);
        if wy == 0.0 {
            continue;
        }
        for (var px: i32 = x0; px < x1; px += 1) {
            let w = wy * sample_weight(sp.mode, (sx - (f32(px) + 0.5)) / ax);
            if w == 0.0 {
                continue;
            }
            sum_w += w;
            let p = read_finite(px, py);
            let wa = w * p.a;
            sum_rgb += wa * p.rgb;
            sum_a += wa;
        }
    }
    if sum_w == 0.0 {
        sp_dst[gid.y * 256u + gid.x] = vec4<f32>(0.0);
        return;
    }
    let alpha = clamp(sum_a / sum_w, 0.0, 1.0);
    var out = vec4<f32>(0.0);
    if alpha > 1e-8 {
        out = vec4<f32>((sum_rgb / sum_w) / alpha, alpha);
    }
    sp_dst[gid.y * 256u + gid.x] = out;
}

@group(0) @binding(0) var<storage, read> mask_src_region: array<f32>;
@group(0) @binding(1) var<storage, read_write> mask_dst_tile: array<f32>;
@group(0) @binding(2) var<uniform> mp: SpatialParams;

fn read_mask_finite(px: i32, py: i32) -> f32 {
    if px < mp.extent_x || py < mp.extent_y || px >= mp.extent_x1 || py >= mp.extent_y1 {
        return 0.0;
    }
    let rx = px - mp.region_x;
    let ry = py - mp.region_y;
    if rx < 0 || ry < 0 || rx >= i32(mp.region_w) || ry >= i32(mp.region_h) {
        return 0.0;
    }
    return mask_src_region[u32(ry) * mp.region_w + u32(rx)];
}

@compute @workgroup_size(16, 16)
fn mask_sample(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= mp.out_w || gid.y >= mp.out_h {
        return;
    }
    let x = f32(mp.out_x + i32(gid.x)) + 0.5;
    let y = f32(mp.out_y + i32(gid.y)) + 0.5;
    let d = mp.f2.x * x + mp.f2.y * y + mp.f2.z;
    if d == 0.0 {
        mask_dst_tile[gid.y * 256u + gid.x] = 0.0;
        return;
    }
    let sx = (mp.f0.x * x + mp.f0.y * y + mp.f0.z) / d;
    let sy = (mp.f1.x * x + mp.f1.y * y + mp.f1.z) / d;
    let left = i32(floor(sx - 0.5));
    let top = i32(floor(sy - 0.5));
    let fx = (sx - 0.5) - f32(left);
    let fy = (sy - 0.5) - f32(top);
    let m00 = read_mask_finite(left, top) * (1.0 - fx) * (1.0 - fy);
    let m10 = read_mask_finite(left + 1, top) * fx * (1.0 - fy);
    let m01 = read_mask_finite(left, top + 1) * (1.0 - fx) * fy;
    let m11 = read_mask_finite(left + 1, top + 1) * fx * fy;
    mask_dst_tile[gid.y * 256u + gid.x] = clamp(m00 + m10 + m01 + m11, 0.0, 1.0);
}
