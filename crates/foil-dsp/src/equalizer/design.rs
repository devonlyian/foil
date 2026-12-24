//! Coefficient design for one equalizer band.
//!
//! Poles are the analog prototype poles mapped with `exp(s·w0)`; numerators are fitted so the
//! digital magnitude follows the analog one. Every section is returned as a TPT state-variable
//! filter, which tolerates coefficient changes while running.

use std::f64::consts::{FRAC_1_SQRT_2, PI};

use rustfft::num_complex::Complex64;

use super::{Band, Shape};

/// Most sections one band can use (a 96 dB/oct cut).
const MAX_SECTIONS: usize = 8;

/// One TPT state-variable section: `y = m0·hp + m1·bp + m2·lp`.
#[derive(Clone, Copy, Default)]
pub(super) struct Coefficients {
    pub(super) g: f64,
    pub(super) k: f64,
    pub(super) m0: f64,
    pub(super) m1: f64,
    pub(super) m2: f64,
}

/// Writes the band's serial sections and returns how many are used.
pub(super) fn design(band: &Band, rate_hz: u32, sections: &mut [Coefficients; 8]) -> usize {
    let rate = f64::from(rate_hz);
    let frequency = band.frequency.min(0.49 * rate);
    let w0 = 2.0 * PI * frequency / rate;
    let gain = band.gain_db;
    let shelf_q = band.q * FRAC_1_SQRT_2;

    let biquad = match band.shape {
        Shape::Bell => bell(w0, frequency, rate, gain, band.q),
        Shape::LowShelf => low_shelf(w0, gain, shelf_q),
        Shape::HighShelf => high_shelf(w0, gain, shelf_q),
        Shape::Notch => notch(w0, band.q),
        Shape::BandPass => band_pass(w0, band.q),
        Shape::Tilt => {
            sections[0] = low_shelf(w0, -gain, 0.5).realize();
            sections[1] = high_shelf(w0, gain, 0.5).realize();
            return 2;
        }
        Shape::LowCut | Shape::HighCut => {
            let count = usize::from(band.sections).clamp(1, MAX_SECTIONS);
            for (index, section) in sections[..count].iter_mut().enumerate() {
                let angle = (2 * index + 1) as f64 * PI / (4 * count) as f64;
                let mut q = 0.5 / angle.sin();
                // The first Butterworth section has the highest Q and carries the user's.
                if index == 0 {
                    q *= band.q;
                }
                let biquad = if band.shape == Shape::LowCut {
                    low_cut(w0, q)
                } else {
                    high_cut(w0, q)
                };
                *section = biquad.realize();
            }
            return count;
        }
    };
    sections[0] = biquad.realize();
    1
}

/// The band's magnitude at `hz`, computed from the coefficients that process the audio.
pub fn response_db(band: &Band, rate_hz: u32, hz: f64) -> f64 {
    section_responses(band, rate_hz, hz, |sections| {
        // The floor keeps exact zeros (notch, cuts at DC) finite for drawing.
        sections
            .map(|response| 10.0 * response.norm_sqr().max(1e-30).log10())
            .sum()
    })
}

/// The band's complex response at `hz`, computed from the coefficients that process the audio.
pub fn response(band: &Band, rate_hz: u32, hz: f64) -> Complex64 {
    section_responses(band, rate_hz, hz, |sections| sections.product())
}

/// Hands the response of each of the band's serial sections at `hz` to `combine`.
fn section_responses<T>(
    band: &Band,
    rate_hz: u32,
    hz: f64,
    combine: impl FnOnce(&mut dyn Iterator<Item = Complex64>) -> T,
) -> T {
    let mut sections = [Coefficients::default(); MAX_SECTIONS];
    let count = design(band, rate_hz, &mut sections);
    let rate = f64::from(rate_hz);
    let warped = (PI * hz.clamp(0.0, 0.5 * rate) / rate).tan();
    combine(&mut sections[..count].iter().map(|section| {
        let t = warped / section.g;
        Complex64::new(section.m2 - section.m0 * t * t, section.m1 * t)
            / Complex64::new(1.0 - t * t, section.k * t)
    }))
}

/// `(b0 + b1 z⁻¹ + b2 z⁻²) / (1 + a1 z⁻¹ + a2 z⁻²)`.
#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    /// Swaps poles and zeros; every designed section is minimum phase, so this stays stable.
    fn inverse(self) -> Self {
        let [b0, b1, b2] = self.b;
        let [a1, a2] = self.a;
        Self {
            b: [1.0 / b0, a1 / b0, a2 / b0],
            a: [b1 / b0, b2 / b0],
        }
    }

    fn scaled(self, gain: f64) -> Self {
        Self {
            b: self.b.map(|b| b * gain),
            ..self
        }
    }

    fn realize(self) -> Coefficients {
        let [b0, b1, b2] = self.b;
        let [a1, a2] = self.a;
        let at_dc = 1.0 + a1 + a2;
        let at_nyquist = 1.0 - a1 + a2;
        let g = (at_dc / at_nyquist).sqrt();
        Coefficients {
            g,
            k: 2.0 * (1.0 - a2) / (at_nyquist * g),
            m0: (b0 - b1 + b2) / at_nyquist,
            m1: 2.0 * (b0 - b2) / (at_nyquist * g),
            m2: (b0 + b1 + b2) / at_dc,
        }
    }
}

/// Digital `[a1, a2]` for the analog poles of `s² + damping·s + stiffness`.
fn poles(w0: f64, damping: f64, stiffness: f64) -> [f64; 2] {
    let sigma = 0.5 * damping;
    let discriminant = sigma * sigma - stiffness;
    if discriminant < 0.0 {
        let radius = (-sigma * w0).exp();
        [
            -2.0 * radius * ((-discriminant).sqrt() * w0).cos(),
            radius * radius,
        ]
    } else {
        let root = discriminant.sqrt();
        let p1 = ((root - sigma) * w0).exp();
        let p2 = ((-root - sigma) * w0).exp();
        [-(p1 + p2), p1 * p2]
    }
}

/// `[φ0, φ1, φ2]`, the basis in which a biquad's squared magnitude is linear.
fn basis(w: f64) -> [f64; 3] {
    let phi1 = (0.5 * w).sin().powi(2);
    let phi0 = 1.0 - phi1;
    [phi0, phi1, 4.0 * phi0 * phi1]
}

fn denominator_terms([a1, a2]: [f64; 2]) -> [f64; 3] {
    [(1.0 + a1 + a2).powi(2), (1.0 - a1 + a2).powi(2), -4.0 * a2]
}

fn dot(x: [f64; 3], y: [f64; 3]) -> f64 {
    x[0] * y[0] + x[1] * y[1] + x[2] * y[2]
}

/// The minimum-phase numerator with squared-magnitude terms `[B0, B1, B2]`.
fn numerator([at_dc, at_nyquist, cross]: [f64; 3]) -> [f64; 3] {
    let dc = at_dc.max(0.0).sqrt();
    let nyquist = at_nyquist.max(0.0).sqrt();
    let w = 0.5 * (dc + nyquist);
    let b0 = 0.5 * (w + (w * w + cross).max(0.0).sqrt());
    [b0, 0.5 * (dc - nyquist), -cross / (4.0 * b0)]
}

/// Peaking filter. Cuts are the exact inverse of the matching boost.
fn bell(w0: f64, frequency: f64, rate: f64, gain_db: f64, q: f64) -> Biquad {
    let amplitude = 10f64.powf(gain_db.abs() / 40.0);
    let damping = 1.0 / (amplitude * q);
    let a = poles(w0, damping, 1.0);
    let terms = denominator_terms(a);

    // Match the analog magnitude at DC, the center and a high anchor.
    let top = f64::min(20_000.0, 0.5 * rate);
    let anchor = if (frequency - top).abs() <= top / 40.0 {
        0.75 * top
    } else {
        top
    };
    let at_dc = terms[0];
    let rows = [frequency, anchor].map(|hz| {
        // Analog squared magnitude at `x = hz / frequency`.
        let x = hz / frequency;
        let real = (1.0 - x * x).powi(2);
        let target = (real + (x * amplitude / q).powi(2)) / (real + (x * damping).powi(2));
        let phi = basis(2.0 * PI * hz / rate);
        [phi[1], phi[2], target * dot(terms, phi) - at_dc * phi[0]]
    });
    let [[p, q1, r], [s, t, u]] = rows;
    let determinant = p * t - q1 * s;
    let b = numerator([
        at_dc,
        (r * t - q1 * u) / determinant,
        (p * u - r * s) / determinant,
    ]);

    let boost = Biquad { b, a };
    if gain_db < 0.0 {
        boost.inverse()
    } else {
        boost
    }
}

/// The `+|gain|` low shelf, fitted at DC, the corner and Nyquist.
fn low_shelf_boost(w0: f64, gain_db: f64, q: f64) -> Biquad {
    let amplitude = 10f64.powf(gain_db.abs() / 40.0);
    let damping = 1.0 / (amplitude.sqrt() * q);
    let a = poles(w0, damping, 1.0 / amplitude);
    let terms = denominator_terms(a);

    // |A(A − x² + jx√A/Q) / (1 − Ax² + jx√A/Q)|² at `x = w / w0`.
    let target = |x: f64| {
        let imaginary = x * x * amplitude / (q * q);
        amplitude * amplitude * ((amplitude - x * x).powi(2) + imaginary)
            / ((1.0 - amplitude * x * x).powi(2) + imaginary)
    };
    let at_dc = terms[0] * target(0.0);
    let at_nyquist = terms[1] * target(PI / w0);
    let phi = basis(w0);
    let cross = (target(1.0) * dot(terms, phi) - at_dc * phi[0] - at_nyquist * phi[1]) / phi[2];

    Biquad {
        b: numerator([at_dc, at_nyquist, cross]),
        a,
    }
}

fn low_shelf(w0: f64, gain_db: f64, q: f64) -> Biquad {
    let boost = low_shelf_boost(w0, gain_db, q);
    if gain_db < 0.0 {
        boost.inverse()
    } else {
        boost
    }
}

/// A high shelf is a broadband gain combined with the opposite low shelf.
fn high_shelf(w0: f64, gain_db: f64, q: f64) -> Biquad {
    let boost = low_shelf_boost(w0, gain_db, q);
    let gain = 10f64.powf(gain_db / 20.0);
    if gain_db < 0.0 {
        boost.scaled(gain)
    } else {
        boost.inverse().scaled(gain)
    }
}

/// Second-order low-pass with unity DC gain and gain `q` at the corner.
fn high_cut(w0: f64, q: f64) -> Biquad {
    let a = poles(w0, 1.0 / q, 1.0);
    let terms = denominator_terms(a);
    let phi = basis(w0);
    let at_nyquist = (q * q * dot(terms, phi) - terms[0] * phi[0]) / phi[1];
    Biquad {
        b: numerator([terms[0], at_nyquist, 0.0]),
        a,
    }
}

/// Second-order high-pass with gain `q` at the corner.
fn low_cut(w0: f64, q: f64) -> Biquad {
    let a = poles(w0, 1.0 / q, 1.0);
    let phi = basis(w0);
    let k = q * dot(denominator_terms(a), phi).sqrt() / (4.0 * phi[1]);
    Biquad {
        b: [k, -2.0 * k, k],
        a,
    }
}

/// Zeros on the unit circle at the corner, unity DC gain.
fn notch(w0: f64, q: f64) -> Biquad {
    let a = poles(w0, 1.0 / q, 1.0);
    let k = (1.0 + a[0] + a[1]) / (4.0 * basis(w0)[1]);
    Biquad {
        b: [k, -2.0 * k * w0.cos(), k],
        a,
    }
}

/// Zeros at DC and Nyquist, unity gain at the center.
fn band_pass(w0: f64, q: f64) -> Biquad {
    let a = poles(w0, 1.0 / q, 1.0);
    let k = dot(denominator_terms(a), basis(w0)).sqrt() / (2.0 * w0.sin());
    Biquad { b: [k, 0.0, -k], a }
}
