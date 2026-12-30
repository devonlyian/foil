//! Signed seconds/quarters clocks made of pieces whose BPM is linear in the quarter position.

use std::sync::Arc;

use super::BeatAnchor;
use crate::time::{MIDI_PPQ, TempoMap, TempoRate};

#[derive(Clone, Copy, Debug)]
pub(super) struct Piece {
    pub(super) q: f64,
    t: f64,
    pub(super) bpm: f64,
    slope: f64,
}

impl Piece {
    /// Positions before the piece, only possible for the first one, keep its starting tempo.
    pub(super) fn bpm_at(self, q: f64) -> f64 {
        self.bpm + self.slope * (q - self.q).max(0.)
    }
}

/// Never empty. The first and last pieces extend without bound.
#[derive(Debug)]
pub(super) struct Curve(Arc<[Piece]>);

impl Curve {
    pub(super) fn of_map(map: &TempoMap) -> Self {
        Self(
            map.linear_segments()
                .map(|(q, t, bpm, slope)| Piece {
                    q,
                    t: t.seconds(),
                    bpm,
                    slope,
                })
                .collect(),
        )
    }

    pub(super) fn constant(rate: TempoRate) -> Self {
        Self(Arc::new([Piece {
            q: 0.,
            t: 0.,
            bpm: rate.bpm(),
            slope: 0.,
        }]))
    }

    /// `anchors` are validated: at least two, strictly increasing.
    pub(super) fn grid(anchors: &[BeatAnchor]) -> Self {
        Self(
            anchors
                .windows(2)
                .map(|pair| {
                    let q = pair[0].pulse() as f64 / MIDI_PPQ as f64;
                    let t = pair[0].source().seconds();
                    let quarters = pair[1].pulse() as f64 / MIDI_PPQ as f64 - q;
                    Piece {
                        q,
                        t,
                        bpm: 60. * quarters / (pair[1].source().seconds() - t),
                        slope: 0.,
                    }
                })
                .collect(),
        )
    }

    pub(super) fn pieces(&self) -> &[Piece] {
        &self.0
    }

    pub(super) fn index_at_quarter(&self, q: f64) -> usize {
        self.0.partition_point(|p| p.q <= q).saturating_sub(1)
    }

    pub(super) fn quarter(&self, t: f64) -> f64 {
        let p = self.0[self.0.partition_point(|p| p.t <= t).saturating_sub(1)];
        let dt = t - p.t;
        p.q + if p.slope == 0. || dt < 0. {
            dt * p.bpm / 60.
        } else {
            p.bpm * libm::expm1(p.slope * dt / 60.) / p.slope
        }
    }

    pub(super) fn seconds(&self, q: f64) -> f64 {
        let p = self.0[self.index_at_quarter(q)];
        let dq = q - p.q;
        p.t + if p.slope == 0. || dq < 0. {
            dq * 60. / p.bpm
        } else {
            60. * libm::log1p(p.slope * dq / p.bpm) / p.slope
        }
    }
}
