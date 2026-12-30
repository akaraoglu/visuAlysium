// Compositing, coverage, mip downsample, and direct viewport display packing kernels.

struct BlendParams {
    width: u32,
    height: u32,
    stage: u32,
    blend_mode: u32,
    opacity: f32,
    has_mask: u32,
    _pad0: u32,
    _pad1: u32,
};

@group(0) @binding(0) var<storage, read> in_a: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> in_b: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> in_mask: array<f32>;
@group(0) @binding(3) var<storage, read_write> out_tile: array<vec4<f32>>;
@group(0) @binding(4) var<uniform> bp: BlendParams;

const STAGE_TRANSPARENT: u32 = 0u;
const STAGE_COVERAGE: u32 = 1u;
const STAGE_COMPOSITE: u32 = 2u;
const STAGE_CLIP_COLOUR: u32 = 3u;
const STAGE_ADJUSTMENT: u32 = 4u;

const BLEND_NORMAL: u32 = 0u;
const BLEND_MULTIPLY: u32 = 1u;
const BLEND_SCREEN: u32 = 2u;
const BLEND_OVERLAY: u32 = 3u;
const BLEND_DARKEN: u32 = 4u;
const BLEND_LIGHTEN: u32 = 5u;
const BLEND_COLOUR_DODGE: u32 = 6u;
const BLEND_COLOUR_BURN: u32 = 7u;
const BLEND_HARD_LIGHT: u32 = 8u;
const BLEND_SOFT_LIGHT: u32 = 9u;
const BLEND_DIFFERENCE: u32 = 10u;
const BLEND_EXCLUSION: u32 = 11u;
const BLEND_HUE: u32 = 12u;
const BLEND_SATURATION: u32 = 13u;
const BLEND_COLOUR: u32 = 14u;
const BLEND_LUMINOSITY: u32 = 15u;

fn sign_nz(v: f32) -> f32 {
    return select(-1.0, 1.0, v >= 0.0);
}

fn safe_pow(x: f32, p: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    return pow(x, p);
}

fn encode_srgb(v: f32) -> f32 {
    let a = abs(v);
    let m = select(1.055 * safe_pow(a, 1.0 / 2.4) - 0.055, 12.92 * a, a <= 0.0031308);
    return sign_nz(v) * m;
}

fn decode_srgb(v: f32) -> f32 {
    let a = abs(v);
    let m = select(safe_pow((a + 0.055) / 1.055, 2.4), a / 12.92, a <= 0.04045);
    return sign_nz(v) * m;
}

fn to_display(c: vec3<f32>) -> vec3<f32> {
    let lin = vec3<f32>(
        dot(c, vec3<f32>(1.6604910021, -0.5876411388, -0.0728498633)),
        dot(c, vec3<f32>(-0.1245504745, 1.1328998971, -0.0083494226)),
        dot(c, vec3<f32>(-0.0181507634, -0.1005788980, 1.1187296614)),
    );
    return vec3<f32>(encode_srgb(lin.x), encode_srgb(lin.y), encode_srgb(lin.z));
}

fn to_working(d: vec3<f32>) -> vec3<f32> {
    let lin = vec3<f32>(decode_srgb(d.x), decode_srgb(d.y), decode_srgb(d.z));
    return vec3<f32>(
        dot(lin, vec3<f32>(0.6274038959, 0.3292830384, 0.0433130657)),
        dot(lin, vec3<f32>(0.0690972894, 0.9195403951, 0.0113623156)),
        dot(lin, vec3<f32>(0.0163914389, 0.0880133079, 0.8955952532)),
    );
}

fn blend_lum(c: vec3<f32>) -> f32 {
    return 0.3 * c.x + 0.59 * c.y + 0.11 * c.z;
}

fn blend_sat(c: vec3<f32>) -> f32 {
    return max(max(c.x, c.y), c.z) - min(min(c.x, c.y), c.z);
}

fn set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let lo = min(min(c.x, c.y), c.z);
    let rng = blend_sat(c);
    if rng == 0.0 {
        return vec3<f32>(0.0);
    }
    return (c - vec3<f32>(lo)) * (s / rng);
}

fn set_lum(c_in: vec3<f32>, l: f32) -> vec3<f32> {
    var c = c_in + vec3<f32>(l - blend_lum(c_in));
    let lo = min(min(c.x, c.y), c.z);
    if lo < 0.0 {
        if l == lo {
            c = vec3<f32>(l);
        } else {
            c = vec3<f32>(l) + (c - vec3<f32>(l)) * (l / (l - lo));
        }
    }
    let hi = max(max(c.x, c.y), c.z);
    if hi > 1.0 {
        if hi == l {
            c = vec3<f32>(l);
        } else {
            c = vec3<f32>(l) + (c - vec3<f32>(l)) * ((1.0 - l) / (hi - l));
        }
    }
    return c;
}

fn overlay_ch(b: f32, s: f32) -> f32 {
    return select(1.0 - 2.0 * (1.0 - b) * (1.0 - s), 2.0 * b * s, b <= 0.5);
}

fn soft_light_ch(b: f32, s: f32) -> f32 {
    if s <= 0.5 {
        return b - (1.0 - 2.0 * s) * b * (1.0 - b);
    }
    let d = select(sqrt(max(b, 0.0)), ((16.0 * b - 12.0) * b + 4.0) * b, b <= 0.25);
    return b + (2.0 * s - 1.0) * (d - b);
}

fn dodge_ch(b: f32, s: f32) -> f32 {
    if b == 0.0 { return 0.0; }
    if s >= 1.0 { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}

fn burn_ch(b: f32, s: f32) -> f32 {
    if b == 1.0 { return 1.0; }
    if s <= 0.0 { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn blend_colour(mode: u32, b: vec3<f32>, s: vec3<f32>) -> vec3<f32> {
    if mode == BLEND_NORMAL { return s; }
    if mode == BLEND_MULTIPLY { return b * s; }
    if mode == BLEND_SCREEN { return b + s - b * s; }
    if mode == BLEND_DARKEN { return min(b, s); }
    if mode == BLEND_LIGHTEN { return max(b, s); }
    if mode == BLEND_DIFFERENCE { return abs(b - s); }
    if mode == BLEND_EXCLUSION { return b + s - 2.0 * b * s; }

    let db = clamp(to_display(b), vec3<f32>(0.0), vec3<f32>(1.0));
    let ds = clamp(to_display(s), vec3<f32>(0.0), vec3<f32>(1.0));
    var bounded = ds;
    switch mode {
        case BLEND_HUE: {
            bounded = set_lum(set_sat(ds, blend_sat(db)), blend_lum(db));
        }
        case BLEND_SATURATION: {
            bounded = set_lum(set_sat(db, blend_sat(ds)), blend_lum(db));
        }
        case BLEND_COLOUR: {
            bounded = set_lum(ds, blend_lum(db));
        }
        case BLEND_LUMINOSITY: {
            bounded = set_lum(db, blend_lum(ds));
        }
        case BLEND_OVERLAY: {
            bounded = vec3<f32>(overlay_ch(db.x, ds.x), overlay_ch(db.y, ds.y), overlay_ch(db.z, ds.z));
        }
        case BLEND_HARD_LIGHT: {
            bounded = vec3<f32>(overlay_ch(ds.x, db.x), overlay_ch(ds.y, db.y), overlay_ch(ds.z, db.z));
        }
        case BLEND_SOFT_LIGHT: {
            bounded = vec3<f32>(soft_light_ch(db.x, ds.x), soft_light_ch(db.y, ds.y), soft_light_ch(db.z, ds.z));
        }
        case BLEND_COLOUR_DODGE: {
            bounded = vec3<f32>(dodge_ch(db.x, ds.x), dodge_ch(db.y, ds.y), dodge_ch(db.z, ds.z));
        }
        case BLEND_COLOUR_BURN: {
            bounded = vec3<f32>(burn_ch(db.x, ds.x), burn_ch(db.y, ds.y), burn_ch(db.z, ds.z));
        }
        default: {}
    }
    return to_working(bounded) + s - to_working(ds);
}

@compute @workgroup_size(16, 16)
fn blend_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= bp.width || gid.y >= bp.height {
        return;
    }
    let idx = gid.y * 256u + gid.x;
    if bp.stage == STAGE_TRANSPARENT {
        out_tile[idx] = vec4<f32>(0.0);
        return;
    }
    if bp.stage == STAGE_COVERAGE {
        var p = in_a[idx];
        let m = select(1.0, in_mask[idx], bp.has_mask != 0u);
        p.a = p.a * bp.opacity * m;
        if p.a <= 1e-8 {
            p = vec4<f32>(0.0, 0.0, 0.0, p.a);
        }
        out_tile[idx] = p;
        return;
    }
    let b = in_a[idx];
    let s = in_b[idx];
    if bp.stage == STAGE_ADJUSTMENT {
        let m = select(1.0, in_mask[idx], bp.has_mask != 0u);
        let cov = bp.opacity * m;
        if cov == 0.0 {
            out_tile[idx] = b;
        } else {
            let rgb = mix(b.rgb, s.rgb, cov);
            let out_rgb = select(rgb, vec3<f32>(0.0), b.a <= 1e-8);
            out_tile[idx] = vec4<f32>(out_rgb, b.a);
        }
        return;
    }
    if bp.stage == STAGE_CLIP_COLOUR {
        let bl = blend_colour(bp.blend_mode, b.rgb, s.rgb);
        let rgb = mix(b.rgb, bl, s.a);
        let out_rgb = select(rgb, vec3<f32>(0.0), b.a <= 1e-8);
        out_tile[idx] = vec4<f32>(out_rgb, b.a);
        return;
    }
    // STAGE_COMPOSITE
    if s.a == 0.0 {
        let out_rgb = select(b.rgb, vec3<f32>(0.0), b.a <= 1e-8);
        out_tile[idx] = vec4<f32>(out_rgb, b.a);
        return;
    }
    if b.a == 0.0 || (bp.blend_mode == BLEND_NORMAL && s.a == 1.0) {
        let out_rgb = select(s.rgb, vec3<f32>(0.0), s.a <= 1e-8);
        out_tile[idx] = vec4<f32>(out_rgb, s.a);
        return;
    }
    let alpha = s.a + b.a * (1.0 - s.a);
    let bl = blend_colour(bp.blend_mode, b.rgb, s.rgb);
    var rgb = vec3<f32>(0.0);
    if alpha > 1e-8 {
        rgb = (s.a * (1.0 - b.a) * s.rgb + s.a * b.a * bl + (1.0 - s.a) * b.a * b.rgb) / alpha;
    }
    out_tile[idx] = vec4<f32>(rgb, alpha);
}

// 2x2 area-weighted premultiplied mip reduction from up to 4 child VRAM tiles.
struct MipParams {
    out_w: u32,
    out_h: u32,
    tile_x: u32,
    tile_y: u32,
    canvas_w: u32,
    canvas_h: u32,
    scale: u32,
    _pad: u32,
    child_dims: array<vec4<u32>, 4>,
};

@group(0) @binding(0) var<storage, read> child0: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> child1: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> child2: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> child3: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> mip_dst: array<vec4<f32>>;
@group(0) @binding(5) var<uniform> mip_p: MipParams;

fn read_child(quadrant: u32, cx: u32, cy: u32) -> vec4<f32> {
    let idx = cy * 256u + cx;
    if quadrant == 0u { return child0[idx]; }
    if quadrant == 1u { return child1[idx]; }
    if quadrant == 2u { return child2[idx]; }
    return child3[idx];
}

@compute @workgroup_size(16, 16)
fn mip_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= mip_p.out_w || gid.y >= mip_p.out_h {
        return;
    }
    let q = (gid.y / 128u) * 2u + (gid.x / 128u);
    let dims = mip_p.child_dims[q];
    let cw = dims.x;
    let ch = dims.y;
    let base_x = (gid.x * 2u) % 256u;
    let base_y = (gid.y * 2u) % 256u;
    let scale = mip_p.scale;

    var sum_rgb = vec3<f32>(0.0);
    var sum_a: f32 = 0.0;
    var area: f32 = 0.0;
    for (var dy: u32 = 0u; dy < 2u; dy += 1u) {
        let cy = base_y + dy;
        if cy >= ch {
            continue;
        }
        let py = (mip_p.tile_y * 256u + gid.y) * 2u + dy;
        let wy = min(mip_p.canvas_h - py * scale, scale);
        for (var dx: u32 = 0u; dx < 2u; dx += 1u) {
            let cx = base_x + dx;
            if cx >= cw {
                continue;
            }
            let px = (mip_p.tile_x * 256u + gid.x) * 2u + dx;
            let wx = min(mip_p.canvas_w - px * scale, scale);
            let w = f32(wx) * f32(wy);
            let p = read_child(q, cx, cy);
            sum_rgb += p.rgb * (p.a * w);
            sum_a += p.a * w;
            area += w;
        }
    }
    var out = vec4<f32>(0.0);
    if area > 0.0 {
        let alpha = sum_a / area;
        if alpha > 1e-8 {
            out = vec4<f32>(sum_rgb / sum_a, alpha);
        } else {
            out = vec4<f32>(0.0, 0.0, 0.0, alpha);
        }
    }
    mip_dst[gid.y * 256u + gid.x] = out;
}

// Direct viewport display packer: packs clipped linear-Rec2020 tile pixels into
// premultiplied sRGB bytes inside a single flat viewport buffer.
struct PackParams {
    copy_w: u32,
    copy_h: u32,
    src_x0: u32,
    src_y0: u32,
    dst_x0: u32,
    dst_y0: u32,
    viewport_w: u32,
    bgra: u32,
};

@group(0) @binding(0) var<storage, read> pack_src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> pack_dst: array<u32>;
@group(0) @binding(2) var<uniform> pp: PackParams;

fn srgb_clamped(v: f32) -> f32 {
    let x = clamp(v, 0.0, 1.0);
    if x == 1.0 {
        return 1.0;
    }
    if x <= 0.0031308 {
        return 12.92 * x;
    }
    return 1.055 * pow(x, 1.0 / 2.4) - 0.055;
}

fn byte_even(value: f32) -> u32 {
    let scaled = clamp(value, 0.0, 1.0) * 255.0;
    let lower = floor(scaled);
    let code = u32(lower);
    let fraction = scaled - lower;
    return code + select(0u, 1u, fraction > 0.5 || (fraction == 0.5 && (code & 1u) == 1u));
}

@compute @workgroup_size(16, 16)
fn pack_display_tile(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= pp.copy_w || gid.y >= pp.copy_h {
        return;
    }
    let sx = pp.src_x0 + gid.x;
    let sy = pp.src_y0 + gid.y;
    let p = pack_src[sy * 256u + sx];
    let r = dot(p.rgb, vec3<f32>(1.6604910021, -0.5876411388, -0.0728498633));
    let g = dot(p.rgb, vec3<f32>(-0.1245504745, 1.1328998971, -0.0083494226));
    let b = dot(p.rgb, vec3<f32>(-0.0181507634, -0.1005788980, 1.1187296614));
    let dx = pp.dst_x0 + gid.x;
    let dy = pp.dst_y0 + gid.y;
    let red = byte_even(srgb_clamped(r) * p.a);
    let blue = byte_even(srgb_clamped(b) * p.a);
    let bgra = pp.bgra != 0u;
    pack_dst[dy * pp.viewport_w + dx] = select(red, blue, bgra)
        | (byte_even(srgb_clamped(g) * p.a) << 8u)
        | (select(blue, red, bgra) << 16u)
        | (byte_even(p.a) << 24u);
}
