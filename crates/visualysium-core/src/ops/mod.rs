use crate::{CoreError, LinearFrame, ResourceLimits};
use serde::{Deserialize, Serialize};

pub(crate) mod blend;
mod numerics;
mod pointwise;
pub(crate) mod spatial;
pub(crate) use numerics::Prepared;
pub use numerics::{curve_spline_table, temperature_matrix};
pub use pointwise::sample_curve;
pub use spatial::reconstruction_inverse;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelChannel {
    pub input_black: f32,
    pub input_white: f32,
    pub gamma: f32,
    pub output_black: f32,
    pub output_white: f32,
}
impl Default for LevelChannel {
    fn default() -> Self {
        Self {
            input_black: 0.,
            input_white: 1.,
            gamma: 1.,
            output_black: 0.,
            output_white: 1.,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Curve {
    pub nodes: Vec<[f32; 2]>,
}
impl Curve {
    fn is_valid(&self) -> bool {
        (2..=64).contains(&self.nodes.len())
            && self
                .nodes
                .iter()
                .all(|p| range(p[0], 0., 1.) && range(p[1], -4., 4.))
            && self.nodes.windows(2).all(|p| p[0][0] < p[1][0])
    }
}
impl Default for Curve {
    fn default() -> Self {
        Self {
            nodes: vec![[0., 0.], [1., 1.]],
        }
    }
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Sampling {
    Nearest,
    Bilinear,
    Lanczos3,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum LutDomain {
    LinearWorking,
    ExtendedDisplay,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum OperationKind {
    Exposure {
        ev: f32,
    },
    Brightness {
        amount: f32,
    },
    Contrast {
        gain: f32,
    },
    Gamma {
        gamma: f32,
    },
    ShadowHighlight {
        shadow_ev: f32,
        highlight_ev: f32,
    },
    BlackWhite {
        black: f32,
        white: f32,
    },
    TemperatureTint {
        kelvin: f32,
        tint: f32,
        baseline_kelvin: f32,
        baseline_tint: f32,
    },
    RgbGain {
        gains: [f32; 3],
    },
    HueSaturation {
        degrees: f32,
        saturation: f32,
    },
    Vibrance {
        amount: f32,
    },
    Levels {
        channels: [LevelChannel; 4],
    },
    Curves {
        scopes: Box<[[Curve; 4]; 3]>,
    },
    GaussianBlur {
        sigma_px: f32,
    },
    Unsharp {
        amount: f32,
        sigma_px: f32,
        threshold: f32,
    },
    BilateralDenoise {
        spatial_px: f32,
        range: f32,
        strength: f32,
    },
    Vignette {
        center: [f32; 2],
        radii: [f32; 2],
        softness: f32,
        ev: f32,
    },
    CubeLut {
        edge: u16,
        shaper: Option<Vec<[f32; 3]>>,
        entries: Vec<[f32; 3]>,
        min: [f32; 3],
        max: [f32; 3],
        domain: LutDomain,
    },
    Resample {
        transform: crate::Homography,
        sampling: Sampling,
    },
}
fn range(v: f32, lo: f32, hi: f32) -> bool {
    v.is_finite() && (lo..=hi).contains(&v)
}
impl OperationKind {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Exposure { .. } => "Exposure",
            Self::Brightness { .. } => "Brightness",
            Self::Contrast { .. } => "Contrast",
            Self::Gamma { .. } => "Gamma",
            Self::ShadowHighlight { .. } => "ShadowHighlight",
            Self::BlackWhite { .. } => "BlackWhite",
            Self::TemperatureTint { .. } => "TemperatureTint",
            Self::RgbGain { .. } => "RgbGain",
            Self::HueSaturation { .. } => "HueSaturation",
            Self::Vibrance { .. } => "Vibrance",
            Self::Levels { .. } => "Levels",
            Self::Curves { .. } => "Curves",
            Self::GaussianBlur { .. } => "GaussianBlur",
            Self::Unsharp { .. } => "Unsharp",
            Self::BilateralDenoise { .. } => "BilateralDenoise",
            Self::Vignette { .. } => "Vignette",
            Self::CubeLut { .. } => "CubeLut",
            Self::Resample { .. } => "Resample",
        }
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        let valid = match self {
            Self::Exposure { ev } => range(*ev, -20., 20.),
            Self::Brightness { amount } | Self::Vibrance { amount } => range(*amount, -1., 1.),
            Self::Contrast { gain } => range(*gain, 0., 4.),
            Self::Gamma { gamma } => range(*gamma, 0.05, 10.),
            Self::ShadowHighlight {
                shadow_ev,
                highlight_ev,
            } => range(*shadow_ev, -2., 2.) && range(*highlight_ev, -2., 2.),
            Self::BlackWhite { black, white } => {
                range(*black, -16., 16.) && range(*white, -16., 16.) && white - black >= 1e-5
            }
            Self::TemperatureTint {
                kelvin,
                tint,
                baseline_kelvin,
                baseline_tint,
            } => {
                range(*kelvin, 2000., 25000.)
                    && range(*tint, -0.1, 0.1)
                    && range(*baseline_kelvin, 2000., 25000.)
                    && range(*baseline_tint, -0.1, 0.1)
                    && numerics::white(*kelvin as f64, *tint as f64).is_ok()
                    && numerics::white(*baseline_kelvin as f64, *baseline_tint as f64).is_ok()
            }
            Self::RgbGain { gains } => gains.iter().all(|v| range(*v, 0., 16.)),
            Self::HueSaturation {
                degrees,
                saturation,
            } => range(*degrees, -180., 180.) && range(*saturation, 0., 4.),
            Self::Levels { channels } => channels.iter().all(|c| {
                [c.input_black, c.input_white, c.output_black, c.output_white]
                    .iter()
                    .all(|v| range(*v, -4., 4.))
                    && c.input_white - c.input_black >= 1e-5
                    && range(c.gamma, 0.05, 10.)
            }),
            Self::Curves { scopes } => scopes.iter().flatten().all(Curve::is_valid),
            Self::GaussianBlur { sigma_px } => range(*sigma_px, 0., 128.),
            Self::Unsharp {
                amount,
                sigma_px,
                threshold,
            } => range(*amount, 0., 5.) && range(*sigma_px, 0.1, 32.) && range(*threshold, 0., 1.),
            Self::BilateralDenoise {
                spatial_px,
                range: r,
                strength,
            } => range(*spatial_px, 0.1, 16.) && range(*r, 1e-4, 4.) && range(*strength, 0., 1.),
            Self::Vignette {
                center,
                radii,
                softness,
                ev,
            } => {
                center.iter().all(|v| range(*v, 0., 1.))
                    && radii.iter().all(|v| range(*v, 1e-4, 2.))
                    && range(*softness, 0.001, 1.)
                    && range(*ev, -8., 8.)
            }
            Self::CubeLut {
                edge,
                shaper,
                entries,
                min,
                max,
                ..
            } => {
                (2..=128).contains(edge)
                    && entries.len() == usize::from(*edge).pow(3)
                    && min
                        .iter()
                        .zip(max)
                        .all(|(a, b)| a.is_finite() && b.is_finite() && b > a)
                    && entries.iter().flatten().all(|v| v.is_finite())
                    && shaper.as_ref().is_none_or(|s| {
                        (2..=65536).contains(&s.len()) && s.iter().flatten().all(|v| v.is_finite())
                    })
            }
            Self::Resample { transform, .. } => transform.validate().is_ok(),
        };
        if valid {
            Ok(())
        } else {
            Err(CoreError::InvalidParameter(self.tag()))
        }
    }
    pub fn halo(&self) -> u32 {
        match self {
            Self::GaussianBlur { sigma_px } | Self::Unsharp { sigma_px, .. } => {
                (3. * f64::from(*sigma_px)).ceil() as u32
            }
            Self::BilateralDenoise { spatial_px, .. } => {
                (3. * f64::from(*spatial_px)).ceil() as u32
            }
            _ => 0,
        }
    }
    pub fn apply(
        &self,
        input: &LinearFrame,
        limits: &ResourceLimits,
    ) -> Result<LinearFrame, CoreError> {
        self.validate()?;
        let _scratch = limits
            .resources()
            .scratch
            .reserve(spatial::scratch_bytes(self, input.width()))?;
        let output = limits.resources().cpu.reserve(limits.image_bytes(
            input.width(),
            input.height(),
            4,
            4,
        )?)?;
        let mut pixels = input.pixels().to_vec();
        if spatial::is_spatial(self) {
            let extent = crate::RectI {
                x: 0,
                y: 0,
                width: input.width(),
                height: input.height(),
            };
            let canvas = crate::CanvasSpec::new(input.width(), input.height())?;
            if let Self::Resample { transform, .. } = self {
                transform.validate_bounds(input.width(), input.height())?;
                let Self::Resample { sampling, .. } = self else {
                    unreachable!()
                };
                let sampler = spatial::Reconstruction::new(*transform, *sampling)?;
                for y in 0..input.height() {
                    for x in 0..input.width() {
                        if let Some(s) = sampler.support(x as f64 + 0.5, y as f64 + 0.5)? {
                            s.check_work(limits)?;
                        }
                    }
                }
            }
            let cancel = crate::CancelToken::default();
            for bx in (0..input.width()).step_by(256) {
                let block = crate::RectI {
                    x: bx as i64,
                    width: (input.width() - bx).min(256),
                    ..extent
                };
                let mut evaluator = spatial::Evaluator::new(
                    self,
                    extent,
                    block,
                    crate::Homography::default(),
                    &canvas,
                )?;
                let mut read =
                    |x: i64, y: i64| {
                        Ok(input.pixels()
                            [((y as usize * input.width() as usize + x as usize) * 4)..][..4]
                            .try_into()
                            .expect("RGBA"))
                    };
                for y in 0..input.height() {
                    for x in bx..bx + block.width {
                        let p = evaluator.pixel(x as i64, y as i64, &cancel, &mut read)?;
                        let at = (y as usize * input.width() as usize + x as usize) * 4;
                        pixels[at..at + 4].copy_from_slice(&p);
                    }
                }
            }
            return LinearFrame::new(input.width(), input.height(), pixels, limits)?
                .reserved(output);
        }
        let kernel = Prepared::new(self)?;
        for p in pixels.chunks_exact_mut(4) {
            let out = kernel.pixel([p[0], p[1], p[2], p[3]])?;
            p.copy_from_slice(&out);
        }
        LinearFrame::new(input.width(), input.height(), pixels, limits)?.reserved(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exposure_preserves_signed_extended_and_alpha_and_rejects_overflow() {
        let limits = ResourceLimits::new(1, 16, 16).unwrap();
        let tile = LinearFrame::new(1, 1, vec![-4., 16., 0.5, 0.25], &limits).unwrap();
        assert_eq!(
            OperationKind::Exposure { ev: 1. }
                .apply(&tile, &limits)
                .unwrap()
                .pixels(),
            &[-8., 32., 1., 0.25]
        );
        let tile = LinearFrame::new(1, 1, vec![f32::MAX, 0., 0., 1.], &limits).unwrap();
        assert_eq!(
            OperationKind::Exposure { ev: 1. }
                .apply(&tile, &limits)
                .unwrap_err(),
            CoreError::NumericFailure
        );
    }
}
