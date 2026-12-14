use crate::CoreError;
use std::sync::{Arc, LazyLock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RgbSpace {
    LinearRec2020,
    LinearRec709,
    Srgb,
}

/// Row-major matrix multiplied by column RGB; alpha bypasses colour transforms.
pub fn to_working(rgb: [f32; 3], space: RgbSpace) -> [f32; 3] {
    if space == RgbSpace::LinearRec2020 {
        return rgb;
    }
    let rgb = rgb.map(|v| {
        if space == RgbSpace::Srgb {
            srgb_decode(v)
        } else {
            v
        }
    });
    matrix(
        rgb,
        [
            [0.6274038959, 0.3292830384, 0.0433130657],
            [0.0690972894, 0.9195403951, 0.0113623156],
            [0.0163914389, 0.0880133079, 0.8955952532],
        ],
    )
}
pub fn from_working(rgb: [f32; 3], space: RgbSpace) -> [f32; 3] {
    if space == RgbSpace::LinearRec2020 {
        return rgb;
    }
    let rgb = matrix(
        rgb,
        [
            [1.6604910021, -0.5876411388, -0.0728498633],
            [-0.1245504745, 1.1328998971, -0.0083494226],
            [-0.0181507634, -0.1005788980, 1.1187296614],
        ],
    );
    rgb.map(|v| {
        if space == RgbSpace::Srgb {
            srgb_encode(v)
        } else {
            v
        }
    })
}
fn matrix(v: [f32; 3], m: [[f64; 3]; 3]) -> [f32; 3] {
    m.map(|row| {
        row.iter()
            .zip(v)
            .map(|(a, b)| a * f64::from(b))
            .sum::<f64>() as f32
    })
}
pub fn srgb_decode(v: f32) -> f32 {
    let x = v.abs();
    v.signum()
        * if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
}
pub fn srgb_encode(v: f32) -> f32 {
    let x = v.abs();
    v.signum()
        * if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        }
}

/// Encode straight linear sRGB as premultiplied sRGB display bytes.
pub fn display_srgb8(rgb: [f32; 3], alpha: f32) -> [u8; 4] {
    if alpha == 1.0 {
        let [r, g, b] = rgb.map(opaque_srgb_code);
        return [r, g, b, 255];
    }
    let [r, g, b] =
        rgb.map(|v| (srgb_encode(v).clamp(0.0, 1.0) * alpha * 255.0).round_ties_even() as u8);
    [r, g, b, (alpha * 255.0).round_ties_even() as u8]
}

const SRGB_BINS: usize = 16384;
static OPAQUE_SRGB: LazyLock<[Option<u8>; SRGB_BINS]> = LazyLock::new(|| {
    std::array::from_fn(|bin| {
        let low = srgb_code(bin as f32 / SRGB_BINS as f32);
        let high = srgb_code((bin + 1) as f32 / SRGB_BINS as f32);
        // This monotonic interval maps to one byte. Compute boundary bins exactly.
        (low == high).then_some(low)
    })
});

fn opaque_srgb_code(value: f32) -> u8 {
    let index = (value * SRGB_BINS as f32) as usize;
    if index >= SRGB_BINS {
        255
    } else {
        OPAQUE_SRGB[index].unwrap_or_else(|| srgb_code(value))
    }
}

fn srgb_code(value: f32) -> u8 {
    (srgb_encode(value).clamp(0.0, 1.0) * 255.0).round_ties_even() as u8
}

#[cfg(test)]
#[test]
fn opaque_display_matches_scalar_srgb_quantization() {
    for i in -64..=(SRGB_BINS * 16 + 64) as i32 {
        let value = i as f32 / (SRGB_BINS * 16) as f32;
        assert_eq!(opaque_srgb_code(value), srgb_code(value), "{value}");
    }
    for code in 0..255 {
        let threshold = srgb_decode((code as f32 + 0.5) / 255.0).to_bits();
        for bits in threshold - 8..=threshold + 8 {
            let value = f32::from_bits(bits);
            assert_eq!(opaque_srgb_code(value), srgb_code(value), "{value}");
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderingIntent {
    Perceptual = 0,
    Relative = 1,
    Saturation = 2,
    Absolute = 3,
}
#[derive(Debug, Clone)]
pub struct ColourTransformSpec {
    pub input: Arc<[u8]>,
    pub output: Arc<[u8]>,
    pub proof: Option<Arc<[u8]>>,
    pub intent: RenderingIntent,
    pub proof_intent: RenderingIntent,
    pub black_point_compensation: bool,
}
/// A sealed profile allocation. Clones retain both bytes and their charge.
#[derive(Debug, Clone)]
pub struct ColourProfile(Arc<crate::limits::OwnedBuffer<u8>>);
impl std::ops::Deref for ColourProfile {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}
impl ColourProfile {
    fn copy_in(bytes: &[u8], resources: &crate::limits::Resources) -> Result<Self, CoreError> {
        let reservation = resources.cpu.reserve(bytes.len())?;
        Ok(Self(Arc::new(crate::limits::OwnedBuffer::new(
            bytes.to_vec(),
            reservation,
        )?)))
    }
}
#[derive(Debug, Clone)]
pub struct OwnedColourTransformSpec {
    pub input: ColourProfile,
    pub output: ColourProfile,
    pub proof: Option<ColourProfile>,
    pub intent: RenderingIntent,
    pub proof_intent: RenderingIntent,
    pub black_point_compensation: bool,
}
/// Immutable bounded SDR table. Final export uses the formats worker-local float transform.
#[derive(Debug, Clone)]
pub struct ColourPipeline {
    samples: Arc<Vec<[f32; 3]>>,
    spec: OwnedColourTransformSpec,
    hash: crate::ContentHash,
    _reservation: Option<Arc<crate::limits::Reservation>>,
}
impl ColourPipeline {
    pub fn working() -> Arc<Self> {
        static WORKING: std::sync::OnceLock<Arc<ColourPipeline>> = std::sync::OnceLock::new();
        WORKING
            .get_or_init(|| {
                Arc::new(Self {
                    samples: Arc::new(Vec::new()),
                    spec: OwnedColourTransformSpec {
                        input: ColourProfile::copy_in(&[], &crate::limits::Resources::default())
                            .expect("empty"),
                        output: ColourProfile::copy_in(&[], &crate::limits::Resources::default())
                            .expect("empty"),
                        proof: None,
                        intent: RenderingIntent::Relative,
                        proof_intent: RenderingIntent::Relative,
                        black_point_compensation: false,
                    },
                    hash: crate::ContentHash::digest(
                        b"colour-pipeline-v1",
                        b"linear-rec2020-reference",
                    ),
                    _reservation: None,
                })
            })
            .clone()
    }
    pub fn hash(&self) -> crate::ContentHash {
        self.hash
    }
    pub fn spec(&self) -> &OwnedColourTransformSpec {
        &self.spec
    }
    pub fn new(samples: Vec<[f32; 3]>, spec: ColourTransformSpec) -> Result<Self, CoreError> {
        Self::new_in(samples, spec, &crate::limits::Resources::default())
    }
    pub fn new_in(
        samples: Vec<[f32; 3]>,
        spec: ColourTransformSpec,
        resources: &crate::limits::Resources,
    ) -> Result<Self, CoreError> {
        if samples.len() != 65 * 65 * 65 || samples.iter().flatten().any(|v| !v.is_finite()) {
            return Err(CoreError::InvalidParameter("colour LUT"));
        }
        for profile in [Some(&spec.input), Some(&spec.output), spec.proof.as_ref()]
            .into_iter()
            .flatten()
        {
            validate_icc_profile(profile)?;
        }
        let size = samples
            .capacity()
            .checked_mul(12)
            .ok_or(CoreError::SizeOverflow)?;
        let reservation = resources.cpu.reserve(size)?;
        use sha2::{Digest, Sha256};
        let mut identity = Sha256::new();
        identity.update(b"colour-pipeline-v1");
        for profile in [Some(&spec.input), Some(&spec.output), spec.proof.as_ref()] {
            identity.update((profile.map_or(0, |p| p.len()) as u64).to_le_bytes());
            if let Some(profile) = profile {
                identity.update(profile);
            }
        }
        identity.update([
            spec.intent as u8,
            spec.proof_intent as u8,
            u8::from(spec.black_point_compensation),
        ]);
        for value in samples.iter().flatten() {
            identity.update((if *value == 0. { 0. } else { *value }).to_le_bytes());
        }
        let owned_spec = OwnedColourTransformSpec {
            input: ColourProfile::copy_in(&spec.input, resources)?,
            output: ColourProfile::copy_in(&spec.output, resources)?,
            proof: spec
                .proof
                .as_ref()
                .map(|p| ColourProfile::copy_in(p, resources))
                .transpose()?,
            intent: spec.intent,
            proof_intent: spec.proof_intent,
            black_point_compensation: spec.black_point_compensation,
        };
        Ok(Self {
            samples: Arc::new(samples),
            spec: owned_spec,
            hash: crate::ContentHash(identity.finalize().into()),
            _reservation: Some(Arc::new(reservation)),
        })
    }
    /// Tetrahedral interpolation; extended input must use a matrix or float profile route.
    pub fn evaluate(&self, rgb: [f32; 3]) -> Result<[f32; 3], CoreError> {
        if self.samples.is_empty() {
            return if rgb.iter().all(|v| v.is_finite()) {
                Ok(rgb)
            } else {
                Err(CoreError::InvalidParameter("colour input"))
            };
        }
        if rgb
            .iter()
            .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
        {
            return Err(CoreError::InvalidParameter("bounded colour LUT input"));
        }
        let v = rgb.map(|v| v * 64.0);
        let base = v.map(|v| (v.floor() as usize).min(63));
        let f = std::array::from_fn::<_, 3, _>(|i| v[i] - base[i] as f32);
        let mut axes = [0, 1, 2];
        axes.sort_by(|a, b| f[*b].total_cmp(&f[*a]));
        let at = |p: [usize; 3]| self.samples[(p[2] * 65 + p[1]) * 65 + p[0]];
        let mut p = base;
        let mut previous = at(p);
        let mut out = previous;
        for axis in axes {
            p[axis] += 1;
            let next = at(p);
            for c in 0..3 {
                out[c] += f[axis] * (next[c] - previous[c]);
            }
            previous = next;
        }
        Ok(out)
    }
}
pub fn validate_icc_profile(profile: &[u8]) -> Result<(), CoreError> {
    if profile.len() < 128
        || profile.len() > 16 * 1024 * 1024
        || &profile[36..40] != b"acsp"
        || u32::from_be_bytes(profile[..4].try_into().expect("ICC header")) as usize
            != profile.len()
    {
        return Err(CoreError::InvalidParameter("ICC profile header/length"));
    }
    Ok(())
}
