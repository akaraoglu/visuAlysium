use super::{numerics::Spline, Curve};

/// Sample a tone curve in its encoded domain, extending the endpoint tangents.
pub fn sample_curve(curve: &Curve, x: f32) -> f32 {
    if x.is_nan() {
        return x;
    }
    if let [point] = curve.nodes.as_slice() {
        return point[1];
    }
    if !curve.is_valid() {
        return x;
    }
    Spline::new(curve).at(f64::from(x)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ops::OperationKind, srgb_decode, srgb_encode, LinearFrame, ResourceLimits};

    #[test]
    fn sampling_matches_curves_render_at_interior_and_extrapolated_inputs() {
        let limits = ResourceLimits::default();
        for curve in [
            Curve {
                nodes: vec![[0.25, 0.25], [0.75, 0.75]],
            },
            Curve {
                nodes: vec![[0.25, 0.3], [0.5, 0.65], [0.75, 0.7]],
            },
        ] {
            let mut scopes = Box::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| Curve::default())
            }));
            scopes[0][0] = curve.clone();
            let operation = OperationKind::Curves { scopes };
            for x in [0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875] {
                let gray = srgb_decode(x);
                let input = LinearFrame::new(1, 1, vec![gray, gray, gray, 1.], &limits).unwrap();
                let rendered = operation.apply(&input, &limits).unwrap();
                let expected = srgb_encode(rendered.pixels()[0]);
                let sampled = sample_curve(&curve, x);
                assert!(
                    (sampled - expected).abs() < 1e-6,
                    "{x}: {sampled} vs {expected}"
                );
            }
        }
    }
}
