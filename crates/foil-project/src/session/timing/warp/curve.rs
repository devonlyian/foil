//! Signed seconds/quarters clocks made of pieces whose BPM is linear in the quarter position.
//! A clock is a view over a source's own table, so placing audio copies none of it.

use super::{BeatAnchor, FileTiming};
use crate::time::{MIDI_PPQ, Segment, TempoMap};

#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub(super) q: f64,
    /// Seconds at `q`, unrounded.
    t: f64,
    /// Seconds of the tick that stands for `q` exactly.
    tick: f64,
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
#[derive(Clone, Copy)]
pub(super) enum Curve<'a> {
    Map(&'a [Segment]),
    Constant(f64),
    /// Validated: at least two, strictly increasing.
    Grid(&'a [BeatAnchor]),
}

impl<'a> Curve<'a> {
    pub(super) fn of_map(map: &'a TempoMap) -> Self {
        Self::Map(map.segments())
    }

    /// The clock of the audio; a recorded one is its map's, read from the song start.
    pub(super) fn of_file(timing: &'a FileTiming) -> Self {
        match timing {
            FileTiming::Constant(rate) => Self::Constant(rate.bpm()),
            FileTiming::Grid(anchors) => Self::Grid(anchors),
            FileTiming::Recorded { map, .. } => Self::of_map(map),
        }
    }

    fn len(self) -> usize {
        match self {
            Self::Map(segments) => segments.len(),
            Self::Constant(_) => 1,
            Self::Grid(anchors) => anchors.len() - 1,
        }
    }

    fn piece(self, index: usize) -> Piece {
        match self {
            Self::Map(segments) => {
                let segment = &segments[index];
                Piece {
                    q: segment.beat,
                    t: segment.seconds,
                    tick: segment.time.seconds(),
                    bpm: segment.bpm,
                    slope: segment.slope,
                }
            }
            Self::Constant(bpm) => Piece {
                q: 0.,
                t: 0.,
                tick: 0.,
                bpm,
                slope: 0.,
            },
            Self::Grid(anchors) => {
                let [start, end] = [anchors[index], anchors[index + 1]];
                let q = start.pulse() as f64 / MIDI_PPQ as f64;
                let t = start.source().seconds();
                let quarters = end.pulse() as f64 / MIDI_PPQ as f64 - q;
                Piece {
                    q,
                    t,
                    tick: t,
                    bpm: 60. * quarters / (end.source().seconds() - t),
                    slope: 0.,
                }
            }
        }
    }

    pub(super) fn get(self, index: usize) -> Option<Piece> {
        (index < self.len()).then(|| self.piece(index))
    }

    pub(super) fn pieces(self) -> impl Iterator<Item = Piece> + 'a {
        (0..self.len()).map(move |index| self.piece(index))
    }

    /// Index of the first piece at or after `from` that fails `before`, which holds for a prefix.
    pub(super) fn partition_point(self, from: usize, before: impl Fn(Piece) -> bool) -> usize {
        let (mut low, mut high) = (from, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if before(self.piece(middle)) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    pub(super) fn index_at_quarter(self, q: f64) -> usize {
        self.partition_point(0, |p| p.q <= q).saturating_sub(1)
    }

    pub(super) fn quarter(self, t: f64) -> f64 {
        let p = self.piece(self.partition_point(0, |p| p.tick <= t).saturating_sub(1));
        if t == p.tick {
            return p.q;
        }
        let dt = t - p.t;
        p.q + if p.slope == 0. || dt < 0. {
            dt * p.bpm / 60.
        } else {
            p.bpm * libm::expm1(p.slope * dt / 60.) / p.slope
        }
    }

    pub(super) fn seconds(self, q: f64) -> f64 {
        let p = self.piece(self.index_at_quarter(q));
        let dq = q - p.q;
        p.t + if p.slope == 0. || dq < 0. {
            dq * 60. / p.bpm
        } else {
            60. * libm::log1p(p.slope * dq / p.bpm) / p.slope
        }
    }
}
