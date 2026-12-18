struct PointwiseParams {
    width: u32,
    height: u32,
    op: u32,
    flags: u32,
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
    v4: vec4<f32>,
    v5: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> src_tile: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst_tile: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> params: PointwiseParams;
@group(0) @binding(3) var<storage, read> extra_data: array<vec4<f32>>;

const OP_EXPOSURE: u32 = 0u;
const OP_BLACK_WHITE: u32 = 1u;
const OP_SHADOW_HIGHLIGHT: u32 = 2u;
const OP_TEMPERATURE_TINT: u32 = 3u;
const OP_RGB_GAIN: u32 = 4u;
const OP_BRIGHTNESS: u32 = 5u;
const OP_CONTRAST: u32 = 6u;
const OP_GAMMA: u32 = 7u;
const OP_HUE_SATURATION: u32 = 8u;
const OP_VIBRANCE: u32 = 9u;
const OP_LEVELS: u32 = 10u;
const OP_CURVES: u32 = 11u;
const OP_CUBE_LUT: u32 = 12u;
const OP_VIGNETTE: u32 = 13u;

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

fn smooth_step_f(a: f32, b: f32, v: f32) -> f32 {
    let t = clamp((v - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn tone_weights(c: vec3<f32>) -> vec3<f32> {
    let y = max(dot(c, vec3<f32>(0.2627, 0.6780, 0.0593)), 0.0);
    let q = clamp(encode_srgb(y), 0.0, 1.0);
    return vec3<f32>(1.0, 1.0 - smooth_step_f(0.15, 0.65, q), smooth_step_f(0.35, 0.85, q));
}

fn power_signed(v: f32, gamma: f32) -> f32 {
    return sign_nz(v) * safe_pow(abs(v), 1.0 / gamma);
}

fn apply_level_channel(v: f32, ch_a: vec4<f32>, ch_b: vec4<f32>) -> f32 {
    // ch_a = (input_black, input_white, gamma, output_black), ch_b.x = output_white
    let u = (v - ch_a.x) / (ch_a.y - ch_a.x);
    return ch_a.w + power_signed(u, ch_a.z) * (ch_b.x - ch_a.w);
}

fn eval_spline(curve_index: u32, v: f32) -> f32 {
    let hdr = extra_data[curve_index];
    let offset = u32(hdr.x);
    let count = u32(hdr.y);
    let first = extra_data[offset];
    if v <= first.x {
        return first.y + (v - first.x) * first.z;
    }
    let last_idx = offset + count - 1u;
    let last = extra_data[last_idx];
    if v >= last.x {
        return last.y + (v - last.x) * last.z;
    }
    var lo: u32 = 0u;
    var hi: u32 = count - 1u;
    loop {
        if lo + 1u >= hi {
            break;
        }
        let mid = (lo + hi) >> 1u;
        if extra_data[offset + mid].x <= v {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let n0 = extra_data[offset + lo];
    let n1 = extra_data[offset + lo + 1u];
    let h = n1.x - n0.x;
    let t = (v - n0.x) / h;
    let t2 = t * t;
    let t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * n0.y
        + (t3 - 2.0 * t2 + t) * h * n0.z
        + (-2.0 * t3 + 3.0 * t2) * n1.y
        + (t3 - t2) * h * n1.z;
}

fn lut_cell_base(v: f32, count: u32) -> u32 {
    let scaled = v * f32(count - 1u);
    return u32(clamp(floor(scaled), 0.0, f32(count - 2u)));
}

fn lut_cell_frac(v: f32, count: u32, base: u32) -> f32 {
    return v * f32(count - 1u) - f32(base);
}

fn eval_cube_lut(c_in: vec3<f32>) -> vec3<f32> {
    let dmin = params.v0.xyz;
    let dmax = params.v1.xyz;
    let edge = u32(params.v0.w);
    let shaper_len = u32(params.v1.w);
    var c = (c_in - dmin) / (dmax - dmin);
    if shaper_len > 0u {
        let bx = lut_cell_base(c.x, shaper_len);
        let fx = lut_cell_frac(c.x, shaper_len, bx);
        let by = lut_cell_base(c.y, shaper_len);
        let fy = lut_cell_frac(c.y, shaper_len, by);
        let bz = lut_cell_base(c.z, shaper_len);
        let fz = lut_cell_frac(c.z, shaper_len, bz);
        c = vec3<f32>(
            extra_data[bx].x + fx * (extra_data[bx + 1u].x - extra_data[bx].x),
            extra_data[by].y + fy * (extra_data[by + 1u].y - extra_data[by].y),
            extra_data[bz].z + fz * (extra_data[bz + 1u].z - extra_data[bz].z),
        );
    }
    let bx = lut_cell_base(c.x, edge);
    let by = lut_cell_base(c.y, edge);
    let bz = lut_cell_base(c.z, edge);
    let fx = lut_cell_frac(c.x, edge, bx);
    let fy = lut_cell_frac(c.y, edge, by);
    let fz = lut_cell_frac(c.z, edge, bz);

    // Stable descending sort of (0: fx, 1: fy, 2: fz)
    var a0: u32 = 0u;
    var a1: u32 = 1u;
    var a2: u32 = 2u;
    var f0: f32 = fx;
    var f1: f32 = fy;
    var f2: f32 = fz;
    if f1 > f0 {
        let ta = a0; a0 = a1; a1 = ta;
        let tf = f0; f0 = f1; f1 = tf;
    }
    if f2 > f1 {
        let ta = a1; a1 = a2; a2 = ta;
        let tf = f1; f1 = f2; f2 = tf;
        if f1 > f0 {
            let ta2 = a0; a0 = a1; a1 = ta2;
            let tf2 = f0; f0 = f1; f1 = tf2;
        }
    }

    var p = vec3<u32>(bx, by, bz);
    let base_off = shaper_len;
    var prev = extra_data[base_off + (p.z * edge + p.y) * edge + p.x].xyz;
    var out = prev;

    // Step 0
    if a0 == 0u { p.x += 1u; } else if a0 == 1u { p.y += 1u; } else { p.z += 1u; }
    var nxt = extra_data[base_off + (p.z * edge + p.y) * edge + p.x].xyz;
    out += f0 * (nxt - prev);
    prev = nxt;

    // Step 1
    if a1 == 0u { p.x += 1u; } else if a1 == 1u { p.y += 1u; } else { p.z += 1u; }
    nxt = extra_data[base_off + (p.z * edge + p.y) * edge + p.x].xyz;
    out += f1 * (nxt - prev);
    prev = nxt;

    // Step 2
    if a2 == 0u { p.x += 1u; } else if a2 == 1u { p.y += 1u; } else { p.z += 1u; }
    nxt = extra_data[base_off + (p.z * edge + p.y) * edge + p.x].xyz;
    out += f2 * (nxt - prev);

    return out;
}

@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= params.width || gid.y >= params.height {
        return;
    }
    let idx = gid.y * 256u + gid.x;
    let p = src_tile[idx];
    let c = p.xyz;
    var out = c;

    switch params.op {
        case OP_EXPOSURE: {
            out = c * exp2(params.v0.x);
        }
        case OP_BLACK_WHITE: {
            out = (c - vec3<f32>(params.v0.x)) / (params.v0.y - params.v0.x);
        }
        case OP_SHADOW_HIGHLIGHT: {
            let w = tone_weights(c);
            let gain = exp2(params.v0.x * w.y + params.v0.y * w.z);
            out = c * gain;
        }
        case OP_TEMPERATURE_TINT: {
            out = vec3<f32>(
                dot(params.v0.xyz, c),
                dot(params.v1.xyz, c),
                dot(params.v2.xyz, c),
            );
        }
        case OP_RGB_GAIN: {
            out = c * params.v0.xyz;
        }
        case OP_BRIGHTNESS: {
            let d = to_display(c) + vec3<f32>(params.v0.x);
            out = to_working(d);
        }
        case OP_CONTRAST: {
            let d = vec3<f32>(0.5) + params.v0.x * (to_display(c) - vec3<f32>(0.5));
            out = to_working(d);
        }
        case OP_GAMMA: {
            let d = to_display(c);
            let g = params.v0.x;
            out = to_working(vec3<f32>(
                power_signed(d.x, g),
                power_signed(d.y, g),
                power_signed(d.z, g),
            ));
        }
        case OP_HUE_SATURATION: {
            let d = to_display(c);
            let hi = max(max(d.x, d.y), d.z);
            let lo = min(min(d.x, d.y), d.z);
            let chroma0 = hi - lo;
            var hue = 0.0;
            if chroma0 != 0.0 {
                if hi == d.x {
                    hue = (d.y - d.z) / chroma0;
                } else if hi == d.y {
                    hue = (d.z - d.x) / chroma0 + 2.0;
                } else {
                    hue = (d.x - d.y) / chroma0 + 4.0;
                }
            }
            var h = (hue + params.v0.x / 60.0) % 6.0;
            if h < 0.0 {
                h += 6.0;
            }
            let chroma = chroma0 * params.v0.y;
            var h2 = h % 2.0;
            if h2 < 0.0 {
                h2 += 2.0;
            }
            let x = chroma * (1.0 - abs(h2 - 1.0));
            let sector = u32(h);
            var rgb = vec3<f32>(chroma, 0.0, x);
            if sector == 0u {
                rgb = vec3<f32>(chroma, x, 0.0);
            } else if sector == 1u {
                rgb = vec3<f32>(x, chroma, 0.0);
            } else if sector == 2u {
                rgb = vec3<f32>(0.0, chroma, x);
            } else if sector == 3u {
                rgb = vec3<f32>(0.0, x, chroma);
            } else if sector == 4u {
                rgb = vec3<f32>(x, 0.0, chroma);
            }
            out = to_working(rgb + vec3<f32>(hi - chroma));
        }
        case OP_VIBRANCE: {
            let d = to_display(c);
            let hi = max(max(d.x, d.y), d.z);
            let lo = min(min(d.x, d.y), d.z);
            let chroma = hi - lo;
            let gain = 1.0 + params.v0.x * (1.0 - clamp(chroma, 0.0, 1.0));
            let y = dot(d, vec3<f32>(0.2126, 0.7152, 0.0722));
            out = to_working(vec3<f32>(y) + gain * (d - vec3<f32>(y)));
        }
        case OP_LEVELS: {
            let d = to_display(c);
            let m0 = extra_data[0];
            let m1 = extra_data[1];
            let r0 = extra_data[2];
            let r1 = extra_data[3];
            let g0 = extra_data[4];
            let g1 = extra_data[5];
            let b0 = extra_data[6];
            let b1 = extra_data[7];
            let res = vec3<f32>(
                apply_level_channel(apply_level_channel(d.x, m0, m1), r0, r1),
                apply_level_channel(apply_level_channel(d.y, m0, m1), g0, g1),
                apply_level_channel(apply_level_channel(d.z, m0, m1), b0, b1),
            );
            out = to_working(res);
        }
        case OP_CURVES: {
            let w = tone_weights(c);
            var d = to_display(c);
            for (var scope: u32 = 0u; scope < 3u; scope += 1u) {
                let weight = select(select(w.x, w.y, scope == 1u), w.z, scope == 2u);
                if weight == 0.0 {
                    continue;
                }
                let before = d;
                let base = scope * 4u;
                let y = dot(d, vec3<f32>(0.2126, 0.7152, 0.0722));
                let delta = eval_spline(base, y) - y;
                var cur = d + vec3<f32>(delta);
                cur = vec3<f32>(
                    eval_spline(base + 1u, cur.x),
                    eval_spline(base + 2u, cur.y),
                    eval_spline(base + 3u, cur.z),
                );
                d = mix(before, cur, weight);
            }
            out = to_working(d);
        }
        case OP_CUBE_LUT: {
            let is_display = params.flags != 0u;
            let inp = select(c, to_display(c), is_display);
            let mapped = eval_cube_lut(inp);
            out = select(mapped, to_working(mapped), is_display);
        }
        case OP_VIGNETTE: {
            if p.w == 0.0 {
                dst_tile[idx] = p;
                return;
            }
            let x = params.v0.w + f32(gid.x) + 0.5;
            let y = params.v1.w + f32(gid.y) + 0.5;
            let denom = params.v2.x * x + params.v2.y * y + params.v2.z;
            let qx = (params.v0.x * x + params.v0.y * y + params.v0.z) / denom;
            let qy = (params.v1.x * x + params.v1.y * y + params.v1.z) / denom;
            let dx = (qx / params.v2.w - params.v3.x) / params.v3.z;
            let dy = (qy / params.v4.z - params.v3.y) / params.v3.w;
            let dist = sqrt(dx * dx + dy * dy);
            let soft = params.v4.x;
            let t = clamp((dist - (1.0 - soft)) / soft, 0.0, 1.0);
            let gain = exp2(params.v4.y * t * t * (3.0 - 2.0 * t));
            out = c * gain;
        }
        default: {}
    }

    dst_tile[idx] = vec4<f32>(out, p.w);
}
