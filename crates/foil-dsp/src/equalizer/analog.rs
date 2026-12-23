//! Magnitude of the analog prototypes, the target of the linear-phase filter.
//!
//! Evaluated once per FFT bin while audio runs, so nothing here allocates and the
//! gains stay linear until a caller asks for decibels.

use std::f64::consts::{FRAC_1_SQRT_2, LN_10, PI};

use super::{BANDS, Band, Placement, Shape};

/// The band's analog magnitude at `hz`, from DC upwards.
pub fn analog_db(band: &Band, hz: f64) -> f64 {
    // The floor keeps exact zeros (notch, cuts at DC) finite for drawing.
    10.0 * power(band, hz).max(1e-30).log10()
}

/// The `[LL, LR, RL, RR]` magnitude matrix of all bands at `hz`, applied in band order.
pub(super) fn matrix(bands: &[Option<Band>; BANDS], hz: f64) -> [f64; 4] {
    let mut left = [1.0, 0.0];
    let mut right = [0.0, 1.0];
    // Stereo bands are scalars, which commute with the rest and share one square root.
    let mut stereo = 1.0;
    for band in bands.iter().flatten() {
        let power = power(band, hz);
        if band.placement == Placement::Stereo {
            stereo *= power;
            continue;
        }
        let gain = power.sqrt();
        match band.placement {
            Placement::Left => left = left.map(|v| v * gain),
            Placement::Right => right = right.map(|v| v * gain),
            placement => {
                let sign = if placement == Placement::Mid {
                    1.0
                } else {
                    -1.0
                };
                for (l, r) in left.iter_mut().zip(&mut right) {
                    let delta = (gain - 1.0) * 0.5 * (*l + sign * *r);
                    *l += delta;
                    *r += sign * delta;
                }
            }
        }
    }
    let gain = stereo.sqrt();
    [left[0], left[1], right[0], right[1]].map(|v| v * gain)
}

/// `|real + j·imaginary|²`.
fn norm(real: f64, imaginary: f64) -> f64 {
    real * real + imaginary * imaginary
}

/// Squared magnitude of one band.
fn power(band: &Band, hz: f64) -> f64 {
    let x = hz / band.frequency;
    let x2 = x * x;
    let q = band.q;
    match band.shape {
        Shape::Bell => {
            let amplitude = (band.gain_db * (LN_10 / 40.0)).exp();
            norm(1.0 - x2, x * amplitude / q) / norm(1.0 - x2, x / (amplitude * q))
        }
        Shape::LowShelf => {
            let (numerator, denominator, amplitude) = shelf(x, band.gain_db, q * FRAC_1_SQRT_2);
            amplitude * amplitude * numerator / denominator
        }
        // A broadband gain of A² over the low shelf of the same gain.
        Shape::HighShelf => {
            let (numerator, denominator, amplitude) = shelf(x, band.gain_db, q * FRAC_1_SQRT_2);
            amplitude * amplitude * denominator / numerator
        }
        // A low shelf of -gain into a high shelf of +gain; the broadband gains cancel.
        Shape::Tilt => {
            let (numerator, denominator, _) = shelf(x, band.gain_db, 0.5);
            (denominator / numerator).powi(2)
        }
        Shape::Notch => (1.0 - x2).powi(2) / norm(1.0 - x2, x / q),
        Shape::BandPass => (x / q).powi(2) / norm(1.0 - x2, x / q),
        Shape::LowCut | Shape::HighCut => {
            let count = usize::from(band.sections).clamp(1, 8);
            let numerator = if band.shape == Shape::LowCut {
                x2 * x2
            } else {
                1.0
            };
            // Butterworth damping is 2·sin((2i+1)·step); rotate instead of calling sin per section.
            let (mut sin, mut cos) = (PI / (4 * count) as f64).sin_cos();
            let (turn_sin, turn_cos) = (2.0 * sin * cos, 1.0 - 2.0 * sin * sin);
            let mut power = 1.0;
            for index in 0..count {
                let mut damping = 2.0 * sin;
                // The first section has the highest Q and carries the user's.
                if index == 0 {
                    damping /= q;
                }
                power *= numerator / norm(1.0 - x2, x * damping);
                (sin, cos) = (
                    sin * turn_cos + cos * turn_sin,
                    cos * turn_cos - sin * turn_sin,
                );
            }
            power
        }
    }
}

/// `|N|²`, `|D|²` and `A` of the low shelf `A·N/D` at `x = hz / corner`.
fn shelf(x: f64, gain_db: f64, q: f64) -> (f64, f64, f64) {
    let root = (gain_db * (LN_10 / 80.0)).exp();
    let amplitude = root * root;
    let imaginary = x * root / q;
    (
        norm(amplitude - x * x, imaginary),
        norm(1.0 - amplitude * x * x, imaginary),
        amplitude,
    )
}
