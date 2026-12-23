//! Constant and slope-scaled bias of a post-clip triangle. Metal's encoder
//! applies the same signed offset to both the depth test and the written depth.
//! The float-format unit follows the primitive exponent (also exercised by
//! Dawn's Metal DepthBiasTests); it is not one full unit of window depth.
use super::{depth_fmt, Clip, ResultT};

pub(in crate::metal) fn validate(bias: [f32; 3], format: u64) -> ResultT<()> {
    if !bias.iter().all(|x| x.is_finite()) {
        Err("non-finite-depth-bias")
    } else if (bias[0] != 0. || bias[1] != 0.) && !depth_fmt(format) {
        Err("depth-bias-needs-supported-depth-target")
    } else {
        Ok(())
    }
}

fn depth_step(format: u64, max_z: f64) -> ResultT<f64> {
    match format {
        250 => Ok(1. / 65_535.),
        255 => Ok(1. / 16_777_215.),
        252 | 260 => {
            // Difference to the next float is 2^(floor(log2(z))-23) for
            // normal IEEE binary32 depths. This also handles zero/subnormals.
            let z = max_z.clamp(0., 1.) as f32;
            Ok(f64::from(f32::from_bits(z.to_bits() + 1)) - f64::from(z))
        }
        _ => Err("depth-bias-needs-supported-depth-target"),
    }
}

// One offset for the whole clipped polygon. Picking a separate max exponent
// for each triangle in our fan would cause a discontinuity at its diagonals.
pub(super) fn polygon(
    poly: &[Clip],
    vp: [f64; 6],
    format: u64,
    [constant, scale, limit]: [f32; 3],
) -> ResultT<Option<f64>> {
    let point = |v: &Clip| {
        let [x, y, z, w] = v.p;
        // The viewport XY translation cancels in all derivatives.
        [
            x / w * (0.5 * vp[2]),
            y / w * (-0.5 * vp[3]),
            vp[4] + (z / w) * (vp[5] - vp[4]),
        ]
    };
    let a = point(&poly[0]);
    let mut max_z = a[2];
    let mut best = 0.;
    let mut gradient = [0.; 2];
    let mut b = point(&poly[1]);
    max_z = max_z.max(b[2]);
    for v in &poly[2..] {
        let c = point(v);
        max_z = max_z.max(c[2]);
        let [x1, y1, z1] = std::array::from_fn(|i| b[i] - a[i]);
        let [x2, y2, z2] = std::array::from_fn(|i| c[i] - a[i]);
        let det = x1 * y2 - x2 * y1;
        // Use the largest projected fan triangle for numerical stability.
        if det.abs() > best {
            best = det.abs();
            gradient = [(z1 * y2 - z2 * y1) / det, (x1 * z2 - x2 * z1) / det];
        }
        b = c;
    }
    if best == 0. {
        return Ok(None);
    }
    let slope = gradient[0].abs().max(gradient[1].abs());
    let offset = f64::from(constant) * depth_step(format, max_z)? + f64::from(scale) * slope;
    // Positive clamp bounds positive bias; a negative clamp bounds negative
    // bias. The opposite sign is deliberately unrestricted. Zero disables it.
    let offset = if limit > 0. {
        offset.min(f64::from(limit))
    } else if limit < 0. {
        offset.max(f64::from(limit))
    } else {
        offset
    };
    let offset = offset as f32;
    if offset.is_finite() {
        Ok(Some(f64::from(offset)))
    } else {
        Err("unrepresentable-depth-bias")
    }
}
