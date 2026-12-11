//! Independent formula oracles: approved primaries, IEC sRGB and +1 EV.
use sha2::{Digest, Sha256};

pub fn content_hash(domain: &[u8], bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update((domain.len() as u64).to_le_bytes());
    h.update(domain);
    h.update(bytes);
    format!("ContentHash({:?})", <[u8; 32]>::from(h.finalize()))
}

pub fn exposure(width: usize) -> Vec<f32> {
    let count = width * 7;
    (0..count)
        .flat_map(|i| {
            let x = i as f32 / (count - 1) as f32;
            [
                (-4.0 + x * 20.0) * 2.0,
                x * 2.0,
                (16.0 - x * 20.0) * 2.0,
                [0.0, 1e-9, 0.01, 0.5, 1.0][i % 5],
            ]
        })
        .collect()
}

fn solve(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> [f64; 3] {
    for i in 0..3 {
        let d = a[i][i];
        for value in a[i].iter_mut().skip(i) {
            *value /= d;
        }
        b[i] /= d;
        for k in 0..3 {
            if k != i {
                let d = a[k][i];
                let pivot = a[i];
                for (value, pivot_value) in a[k].iter_mut().zip(pivot).skip(i) {
                    *value -= d * pivot_value;
                }
                b[k] -= d * b[i];
            }
        }
    }
    b
}

fn xyz(p: [[f64; 2]; 3]) -> [[f64; 3]; 3] {
    let mut m = [[0.; 3]; 3];
    for c in 0..3 {
        m[0][c] = p[c][0] / p[c][1];
        m[1][c] = 1.;
        m[2][c] = (1. - p[c][0] - p[c][1]) / p[c][1];
    }
    let s = solve(m, [0.3127 / 0.329, 1., (1. - 0.3127 - 0.329) / 0.329]);
    for row in &mut m {
        for c in 0..3 {
            row[c] *= s[c];
        }
    }
    m
}

pub fn display(p: &[f32]) -> [u8; 4] {
    let source = xyz([[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]]);
    let target = xyz([[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]]);
    let v = source.map(|row| (0..3).map(|c| row[c] * p[c] as f64).sum());
    let linear = solve(target, v);
    let alpha = p[3] as f64;
    let mut out = [0; 4];
    for c in 0..3 {
        let v = linear[c];
        let encoded = if v.abs() <= 0.0031308 {
            12.92 * v
        } else {
            v.signum() * (1.055 * v.abs().powf(1. / 2.4) - 0.055)
        };
        out[c] = (encoded.clamp(0., 1.) * alpha * 255.).round_ties_even() as u8;
    }
    out[3] = (alpha * 255.).round_ties_even() as u8;
    out
}

pub fn near(actual: &[u8], expected: &[u8], tolerance: u8) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(a.abs_diff(*e) <= tolerance, "byte {i}: {a} vs {e}");
        if i % 4 == 3 {
            assert_eq!(a, e, "alpha byte {i}");
        }
    }
}
