//! Retiming a tempo map so that musical positions arrive at given song times.

use super::{
    MIDI_PPQ, SUPPORTED_SAMPLE_RATES_HZ, TICKS_PER_SECOND, TempoMap, TempoPoint, TempoRate, Time,
    TimeError, Transition,
};

/// One output frame at the highest supported rate.
const TOLERANCE: u64 =
    TICKS_PER_SECOND / SUPPORTED_SAMPLE_RATES_HZ[SUPPORTED_SAMPLE_RATES_HZ.len() - 1] as u64;

const MAX_BEATS: usize = 65_536;

impl TempoMap {
    /// Moves the start of `bar` to `to` by rescaling the tempo after the preceding point.
    ///
    /// With `insert` the rescaled span ends at `bar`, where the previous tempo resumes;
    /// without it the span runs to the next existing point.
    pub fn scale_bar(&self, bar: u64, to: Time, insert: bool) -> Result<Self, TimeError> {
        let pulse = self.bar_start(bar)?;
        let index = self
            .points()
            .partition_point(|point| point.pulse() < pulse)
            .checked_sub(1)
            .ok_or(TimeError::InvalidMeter)?;
        if self.time_at_pulse(pulse)? == to {
            return Ok(self.clone());
        }
        let cut = insert
            && self
                .points()
                .get(index + 1)
                .is_none_or(|next| next.pulse() > pulse);
        let mut points = Vec::with_capacity(self.points().len() + usize::from(cut));
        points.extend_from_slice(self.points());
        if cut {
            let (head, tail) = self.split(index, pulse)?;
            points[index] = head;
            points.insert(index + 1, tail);
        }
        self.rescale(&mut points, index, pulse, to)?;
        let map = Self::new(points, self.meters().to_vec())?;
        map.check_arrival(pulse, to)?;
        Ok(map)
    }

    /// Adds an editable point inside an existing span without redrawing the surrounding curve.
    pub fn split_at_pulse(&self, pulse: u64) -> Result<Self, TimeError> {
        let Err(index) = self.points().binary_search_by_key(&pulse, |p| p.pulse()) else {
            return Err(TimeError::InvalidTempo);
        };
        // The origin always precedes a new point.
        let (head, tail) = self.split(index - 1, pulse)?;
        let mut points = Vec::with_capacity(self.points().len() + 1);
        points.extend_from_slice(&self.points()[..index - 1]);
        points.extend([head, tail]);
        points.extend_from_slice(&self.points()[index..]);
        Self::new(points, self.meters().to_vec())
    }

    /// Makes consecutive meter beats, starting with the downbeat of `first_bar`, arrive at
    /// the song times in `beats`. The tempo after the last beat keeps its shape.
    pub(crate) fn extracted(&self, first_bar: u64, beats: &[Time]) -> Result<Self, TimeError> {
        if beats.len() > MAX_BEATS {
            return Err(TimeError::MapLimit);
        }
        let [first, _, ..] = *beats else {
            return Err(TimeError::InvalidTempo);
        };
        let start = self.bar_start(first_bar)?;
        let mut pulses = Vec::with_capacity(beats.len());
        let mut pulse = start;
        pulses.push(pulse);
        for _ in 1..beats.len() {
            pulse = pulse
                .checked_add(self.meter_at(pulse).beat_pulses())
                .ok_or(TimeError::Overflow)?;
            pulses.push(pulse);
        }
        if self.is_constant()
            && pulses
                .iter()
                .zip(beats)
                .all(|(&pulse, &time)| self.time_at_pulse(pulse) == Ok(time))
        {
            return Ok(self.clone());
        }
        let before = self.points().partition_point(|point| point.pulse() < start);
        let after = self
            .points()
            .partition_point(|point| point.pulse() <= pulse);
        // The origin is at pulse 0, so a point always covers the last beat.
        let covering = after - 1;
        let tail = if self.points()[covering].pulse() == pulse {
            self.points()[covering]
        } else {
            self.split(covering, pulse)?.1
        };

        let mut points = Vec::with_capacity(before + beats.len() + self.points().len() - after);
        points.extend_from_slice(&self.points()[..before]);
        if let Some(index) = before.checked_sub(1) {
            if self
                .points()
                .get(before)
                .is_none_or(|next| next.pulse() > start)
            {
                points[index] = self.split(index, start)?.0;
            }
            self.rescale(&mut points, index, start, first)?;
        } else if first.ticks() > TOLERANCE {
            // The first bar starts the song, so its downbeat cannot move.
            return Err(TimeError::InvalidTempo);
        }
        for (pair, times) in pulses.windows(2).zip(beats.windows(2)) {
            let ticks = times[1]
                .ticks()
                .checked_sub(times[0].ticks())
                .filter(|&ticks| ticks > 0)
                .ok_or(TimeError::InvalidTempo)?;
            let quarters = (pair[1] - pair[0]) as f64 / MIDI_PPQ as f64;
            let rate =
                TempoRate::from_bpm(60. * quarters * TICKS_PER_SECOND as f64 / ticks as f64)?;
            points.push(TempoPoint::new(pair[0], rate, Transition::Hold));
        }
        points.push(tail);
        points.extend_from_slice(&self.points()[after..]);
        let map = Self::new(points, self.meters().to_vec())?;
        for (&pulse, &time) in pulses.iter().zip(beats) {
            map.check_arrival(pulse, time)?;
        }
        Ok(map)
    }

    /// Cuts the transition of `points()[index]` at `pulse`, which lies after that point and
    /// before the next, into the shortened point and a new point at `pulse`.
    fn split(&self, index: usize, pulse: u64) -> Result<(TempoPoint, TempoPoint), TimeError> {
        let point = self.points()[index];
        let rate = TempoRate::from_bpm(self.bpm_at_pulse(pulse))?;
        let (head, tail) = match point.transition() {
            Transition::Hold => (Transition::Hold, Transition::Hold),
            Transition::Ramp { bend: 0, end } => (
                Transition::Ramp {
                    bend: 0,
                    end: Some(rate),
                },
                Transition::Ramp { bend: 0, end },
            ),
            transition => {
                let next = self.points()[index + 1];
                let (bend, from, to, end) = match transition {
                    Transition::Section {
                        bend,
                        from_ppb,
                        to_ppb,
                        end,
                    } => (bend, from_ppb, to_ppb, end),
                    Transition::Ramp { bend, end } => {
                        (bend, 0, 1_000_000_000, end.unwrap_or(next.rate()))
                    }
                    Transition::Hold => unreachable!("handled above"),
                };
                let span = u128::from(next.pulse() - point.pulse());
                let offset = u128::from(pulse - point.pulse()) * u128::from(to - from);
                // At most `to - from`, so it fits.
                let at = from + ((offset + span / 2) / span) as u32;
                (
                    Transition::Section {
                        bend,
                        from_ppb: from,
                        to_ppb: at,
                        end: rate,
                    },
                    Transition::Section {
                        bend,
                        from_ppb: at,
                        to_ppb: to,
                        end,
                    },
                )
            }
        };
        Ok((
            TempoPoint::new(point.pulse(), point.rate(), head),
            TempoPoint::new(pulse, rate, tail),
        ))
    }

    /// Multiplies the tempo of `points[index]`, a span reaching at least `pulse`, so that
    /// `pulse` arrives at `to`. The span before it keeps its own arrival tempo.
    fn rescale(
        &self,
        points: &mut [TempoPoint],
        index: usize,
        pulse: u64,
        to: Time,
    ) -> Result<(), TimeError> {
        let point = points[index];
        let start = self.time_at_pulse(point.pulse())?.ticks();
        let original = self.time_at_pulse(pulse)?.ticks();
        let target = to
            .ticks()
            .checked_sub(start)
            .filter(|&ticks| ticks > 0)
            .ok_or(TimeError::InvalidTempo)?;
        let factor = (original - start) as f64 / target as f64;
        let scale = |rate: TempoRate| TempoRate::from_bpm(rate.bpm() * factor);

        if let Some(previous) = index.checked_sub(1).map(|i| &mut points[i])
            && let Transition::Ramp { bend, end: None } = previous.transition()
        {
            *previous = TempoPoint::new(
                previous.pulse(),
                previous.rate(),
                Transition::Ramp {
                    bend,
                    end: Some(point.rate()),
                },
            );
        }
        let transition = match point.transition() {
            Transition::Hold => Transition::Hold,
            Transition::Ramp { bend, end } => {
                // An open end belongs to a ramp that was not cut, so the next point exists.
                let end = end.unwrap_or_else(|| self.points()[index + 1].rate());
                Transition::Ramp {
                    bend,
                    end: Some(scale(end)?),
                }
            }
            Transition::Section {
                bend,
                from_ppb,
                to_ppb,
                end,
            } => Transition::Section {
                bend,
                from_ppb,
                to_ppb,
                end: scale(end)?,
            },
        };
        points[index] = TempoPoint::new(point.pulse(), scale(point.rate())?, transition);
        Ok(())
    }

    fn check_arrival(&self, pulse: u64, time: Time) -> Result<(), TimeError> {
        if self.time_at_pulse(pulse)?.ticks().abs_diff(time.ticks()) > TOLERANCE {
            return Err(TimeError::InvalidTempo);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::MeterChange;

    fn point(pulse: u64, bpm: f64, transition: Transition) -> TempoPoint {
        TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), transition)
    }

    fn seconds(value: f64) -> Time {
        Time::from_ticks((value * TICKS_PER_SECOND as f64).round() as u64)
    }

    fn at(map: &TempoMap, pulse: u64) -> i128 {
        i128::from(map.time_at_pulse(pulse).unwrap().ticks())
    }

    /// Every span between probes lasts `ratio(from)` times as long as before.
    fn assert_spans(before: &TempoMap, after: &TempoMap, pulses: std::ops::Range<u64>, ratio: f64) {
        let start = pulses.start;
        for pulse in pulses.clone().step_by(240).chain([pulses.end]) {
            let expected = (at(before, pulse) - at(before, start)) as f64 * ratio;
            let actual = (at(after, pulse) - at(after, start)) as f64;
            assert!(
                (actual - expected).abs() <= TOLERANCE as f64,
                "pulse {pulse}: {actual} != {expected}"
            );
        }
    }

    #[test]
    fn tempo_map_fits_fifth_bar_with_and_without_an_anchor() {
        let map = TempoMap::audio();
        let anchored = map.scale_bar(5, seconds(10.), true).unwrap();
        assert_eq!(
            anchored.points(),
            [
                point(0, 96., Transition::Hold),
                point(15_360, 120., Transition::Hold)
            ]
        );
        assert_eq!(anchored.time_at_pulse(15_360), Ok(seconds(10.)));
        assert_eq!(
            map.scale_bar(5, seconds(10.), false).unwrap().points(),
            [point(0, 96., Transition::Hold)]
        );
    }

    #[test]
    fn tempo_map_review_stationary_fit_does_not_detach_ramp_ends() {
        let map = TempoMap::new(
            vec![
                point(
                    0,
                    90.,
                    Transition::Ramp {
                        bend: 50,
                        end: None,
                    },
                ),
                point(3840, 120., Transition::Ramp { bend: 0, end: None }),
                point(11520, 80., Transition::Hold),
            ],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap();
        for bar in [2, 3, 4] {
            let at = map.time_at_pulse(map.bar_start(bar).unwrap()).unwrap();
            for insert in [true, false] {
                assert_eq!(map.scale_bar(bar, at, insert).unwrap(), map);
            }
        }
    }

    #[test]
    fn tempo_map_review_inserting_points_preserves_both_sides_of_a_curve() {
        for bend in [-70, 0, 85] {
            let map = TempoMap::new(
                vec![
                    point(
                        0,
                        90.,
                        Transition::Ramp {
                            bend,
                            end: Some(TempoRate::from_bpm(150.).unwrap()),
                        },
                    ),
                    point(11520, 80., Transition::Hold),
                ],
                TempoMap::audio().meters().to_vec(),
            )
            .unwrap();
            let split = map
                .split_at_pulse(3234)
                .unwrap()
                .split_at_pulse(5977)
                .unwrap();
            assert!(split.split_at_pulse(3234).is_err());
            assert_spans(&map, &split, 0..15_360, 1.);
            for pulse in (0..15_360).step_by(37) {
                assert!((split.bpm_at_pulse(pulse) - map.bpm_at_pulse(pulse)).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn tempo_map_rejects_unreachable_bar_targets() {
        let map = TempoMap::audio()
            .with_point(None, point(7680, 90., Transition::Hold))
            .unwrap();
        for (bar, to) in [
            (0, seconds(1.)),
            (1, seconds(1.)),
            // The preceding point arrives at 4 s.
            (5, seconds(4.)),
            (5, seconds(3.)),
            // Outside the tempo range.
            (5, Time::from_ticks(seconds(4.).ticks() + 1)),
            (5, seconds(100_000.)),
        ] {
            for insert in [true, false] {
                assert!(map.scale_bar(bar, to, insert).is_err(), "{bar}: {to:?}");
            }
        }
    }

    #[test]
    fn tempo_map_repeated_cuts_preserve_the_shape_outside() {
        for bend in [0, 60, -100] {
            let map = TempoMap::new(
                vec![
                    point(0, 100., Transition::Ramp { bend: 0, end: None }),
                    point(3840, 120., Transition::Ramp { bend, end: None }),
                    point(34_560, 60., Transition::Hold),
                    point(42_240, 90., Transition::Hold),
                ],
                TempoMap::audio().meters().to_vec(),
            )
            .unwrap();
            let mut current = map;
            // The later cuts fall inside sections made by the earlier ones.
            for bar in [6, 4, 8] {
                let b = current.bar_start(bar).unwrap();
                let a = current
                    .points()
                    .iter()
                    .rfind(|p| p.pulse() < b)
                    .unwrap()
                    .pulse();
                let target = current.time_at_pulse(b).unwrap().ticks() + seconds(0.25).ticks();
                let next = current
                    .scale_bar(bar, Time::from_ticks(target), true)
                    .unwrap();
                let ratio = (i128::from(target) - at(&current, a)) as f64
                    / (at(&current, b) - at(&current, a)) as f64;
                assert_spans(&current, &next, 0..a, 1.);
                assert_spans(&current, &next, a..b, ratio);
                assert_spans(&current, &next, b..46_080, 1.);
                current = next;
            }
        }
    }

    #[test]
    fn tempo_map_alternate_fit_scales_up_to_the_next_point_only() {
        let map = TempoMap::new(
            vec![
                point(
                    0,
                    120.,
                    Transition::Ramp {
                        bend: 40,
                        end: None,
                    },
                ),
                point(30_720, 60., Transition::Hold),
            ],
            TempoMap::audio().meters().to_vec(),
        )
        .unwrap();
        let b = map.bar_start(5).unwrap();
        let target = Time::from_ticks(map.time_at_pulse(b).unwrap().ticks() * 5 / 4);
        let fitted = map.scale_bar(5, target, false).unwrap();
        assert_eq!(fitted.points().len(), 2);
        assert_eq!(fitted.points()[1], map.points()[1]);
        assert_spans(&map, &fitted, 0..30_720, 1.25);
        assert_spans(&map, &fitted, 30_720..38_400, 1.);
    }

    #[test]
    fn tempo_map_extracts_beats_across_a_meter_change() {
        let map = TempoMap::new(
            vec![
                point(0, 120., Transition::Ramp { bend: 0, end: None }),
                point(19_200, 80., Transition::Hold),
            ],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        // Four quarter beats in bar 2, then eighth beats from bar 3.
        let pulses = [3840, 4800, 5760, 6720, 7680, 8160, 8640, 9120];
        let beats = [2.5, 3.1, 3.6, 4.2, 4.7, 4.95, 5.25, 5.5].map(seconds);
        let extracted = map.extracted(2, &beats).unwrap();
        for (&pulse, &beat) in pulses.iter().zip(&beats) {
            let time = extracted.time_at_pulse(pulse).unwrap();
            assert!(time.ticks().abs_diff(beat.ticks()) <= TOLERANCE, "{pulse}");
        }
        assert_eq!(extracted.meters(), map.meters());
        let ratio = 2.5 / map.time_at_pulse(3840).unwrap().seconds();
        assert_spans(&map, &extracted, 0..3840, ratio);
        assert_spans(&map, &extracted, 9120..23_040, 1.);

        assert!(map.extracted(1, &beats).is_err(), "bar 1 is fixed at 0 s");
        assert!(map.extracted(2, &beats[..1]).is_err());
        assert!(map.extracted(2, &[beats[1], beats[0]]).is_err());
        assert!(map.extracted(2, &[Time::ZERO, beats[0]]).is_err());
    }
}
