use super::{Grid, MIDI_PPQ, TICKS_PER_SECOND, TempoMap, Time};
use gpui_kit::{Bounds, DefiniteLength, Pixels, relative};

const PPQ: f64 = MIDI_PPQ as f64;

impl Grid {
    fn neighbors(self, pulse: i128, map: &TempoMap) -> (i128, i128) {
        let step = i128::from(self.pulses());
        if pulse < 0 {
            let left = pulse.div_euclid(step) * step;
            return (left, left + step);
        }
        let p = pulse.min(i128::from(u64::MAX)) as u64;
        let position = map.position(p);
        let meter = map.meter_at(p);
        let offset = i128::from(position.beat() - 1) * i128::from(meter.beat_pulses())
            + i128::from(position.offset());
        let left = pulse - offset % step;
        (
            left,
            (left + step).min(pulse - offset + i128::from(meter.bar_pulses())),
        )
    }

    pub(crate) fn snap_pulse(self, absolute: i128, map: &TempoMap) -> i128 {
        let (left, right) = self.neighbors(absolute, map);
        if absolute - left < right - absolute {
            left
        } else {
            right
        }
    }
    pub(crate) fn next_pulse(self, absolute: i128, later: bool, map: &TempoMap) -> i128 {
        if later {
            self.neighbors(absolute, map).1
        } else {
            self.neighbors(absolute - 1, map).0
        }
    }
    pub(crate) fn snap_beat(self, beat: f64, map: &TempoMap) -> f64 {
        let pulse = beat * PPQ;
        let (left, right) = self.neighbors(pulse.floor() as i128, map);
        let nearest = if pulse - (left as f64) < right as f64 - pulse {
            left
        } else {
            right
        };
        nearest as f64 / PPQ
    }
    pub(crate) fn next_beat(self, beat: f64, later: bool, map: &TempoMap) -> f64 {
        let p = beat * PPQ;
        let tolerance = 1e-6 * self.pulses() as f64;
        let at = if later {
            (p + tolerance).floor()
        } else {
            (p - tolerance).ceil()
        };
        self.next_pulse(at as i128, later, map) as f64 / PPQ
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AxisScale {
    #[default]
    Beats,
    Time,
}

#[derive(Clone, Debug)]
pub(crate) struct TimeAxis {
    pub(super) first: f64,
    pub(super) span: f64,
    pub(super) width: f32,
    map: TempoMap,
    scale: AxisScale,
    origin: f64,
    extent: f64,
}

fn seconds(map: &TempoMap, beat: f64) -> f64 {
    if beat < 0. {
        beat * 60. / map.initial_rate().bpm()
    } else {
        map.time_at(beat)
            .map_or(Time::from_ticks(u64::MAX).seconds(), Time::seconds)
    }
}

#[derive(Clone, Copy)]
enum TickUnit {
    Bars,
    Beats,
    Notes(u64),
}

impl TimeAxis {
    pub(crate) fn new(first: f64, span: f64, width: f32, map: &TempoMap, scale: AxisScale) -> Self {
        let (origin, extent) = match scale {
            AxisScale::Beats => (first, span),
            AxisScale::Time => {
                let start = seconds(map, first);
                (start, seconds(map, first + span) - start)
            }
        };
        Self {
            first,
            span,
            width,
            map: map.clone(),
            scale,
            origin,
            extent,
        }
    }
    /// Solve for the left edge that keeps the anchor at the same screen fraction.
    pub(crate) fn zoom_first(&self, anchor: f64, span: f64) -> f64 {
        let ratio = (anchor - self.first()) / self.span();
        if self.scale() == AxisScale::Beats || self.map().is_constant() {
            return anchor - ratio * span;
        }
        let t = seconds(&self.map, anchor);
        let fraction = (t - self.origin) / self.extent;
        let (mut lo, mut hi) = (anchor - span, anchor);
        for _ in 0..48 {
            let mid = (lo + hi) * 0.5;
            let start = seconds(&self.map, mid);
            let end = seconds(&self.map, mid + span);
            if start + (end - start) * fraction < t {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) * 0.5
    }

    pub(crate) fn first(&self) -> f64 {
        self.first
    }
    pub(crate) fn last(&self) -> f64 {
        self.first + self.span
    }
    pub(crate) fn span(&self) -> f64 {
        self.span
    }
    pub(crate) fn width(&self) -> f32 {
        self.width
    }
    pub(crate) fn map(&self) -> &TempoMap {
        &self.map
    }
    pub(crate) fn scale(&self) -> AxisScale {
        self.scale
    }
    pub(crate) fn x(&self, beat: f64) -> f32 {
        let value = match self.scale {
            AxisScale::Beats => beat,
            AxisScale::Time => seconds(&self.map, beat),
        };
        ((value - self.origin) * f64::from(self.width) / self.extent) as f32
    }
    pub(crate) fn beat_at(&self, x: f32) -> f64 {
        let value = self.origin + f64::from(x) * self.extent / f64::from(self.width);
        match self.scale {
            AxisScale::Beats => value,
            AxisScale::Time if value < 0. => value * self.map.initial_rate().bpm() / 60.,
            AxisScale::Time => self.map.beat_at(Time::from_ticks(
                (value * TICKS_PER_SECOND as f64).round() as u64,
            )),
        }
    }
    pub(super) fn contains(&self, beat: f64) -> bool {
        (self.first..self.last()).contains(&beat)
    }
    pub(super) fn intersects(&self, start: f64, end: f64) -> bool {
        start < self.last() && end > self.first
    }
    pub(crate) fn interval(&self, start: f64, end: f64) -> (DefiniteLength, DefiniteLength) {
        let x = self.x(start);
        (
            relative(x / self.width),
            relative((self.x(end) - x) / self.width),
        )
    }
    pub(crate) fn for_bounds(&self, bounds: Bounds<Pixels>) -> Self {
        Self {
            width: bounds.size.width.into(),
            ..self.clone()
        }
    }
    pub(crate) fn grid_step(&self, mut step: f64, min_space: f64) -> f64 {
        let width = f64::from(self.width.max(1.));
        let needed = if self.scale == AxisScale::Time && !self.map.is_constant() {
            // The fastest visible passage packs the most beats into a unit.
            min_space * self.extent / width * self.fastest_bpm() / 60.
        } else {
            min_space * self.span / width
        };
        while step < needed {
            step *= 2.;
        }
        step
    }
    fn fastest_bpm(&self) -> f64 {
        let (first, last) = (self.first, self.last());
        let mut pieces = self
            .map
            .linear_segments()
            .take_while(|&(beat, ..)| beat < last)
            .peekable();
        let mut fastest = 0_f64;
        while let Some((beat, _, bpm, slope)) = pieces.next() {
            let end = pieces.peek().map_or(last, |next| next.0);
            if end > first {
                let at = |quarter: f64| bpm + slope * (quarter - beat);
                fastest = fastest.max(at(beat.max(first))).max(at(end));
            }
        }
        fastest
    }
    pub(crate) fn grid_ticks(&self, step: f64) -> impl Iterator<Item = f64> + '_ {
        self.ticks(TickUnit::Notes((step * PPQ).round().max(1.) as u64), 0.)
    }
    pub(crate) fn bar_ticks(&self, min_space: f64) -> impl Iterator<Item = f64> + '_ {
        self.ticks(TickUnit::Bars, min_space)
    }
    pub(crate) fn beat_ticks(&self, min_space: f64) -> impl Iterator<Item = f64> + '_ {
        self.ticks(TickUnit::Beats, min_space)
    }

    fn ticks(&self, unit: TickUnit, min_space: f64) -> impl Iterator<Item = f64> + '_ {
        let map = &self.map;
        let low = (self.first * PPQ).ceil() as u64;
        let high = (self.last() * PPQ).ceil() as u64;
        let first_bar = map.position(low).bar();
        let first_meter = map
            .meters()
            .partition_point(|meter| meter.bar() <= first_bar)
            - 1;
        let mut cursor = low;
        let mut ix = first_meter;
        let mut last_x = f32::NEG_INFINITY;
        // Lattice spacing is measured in f32 and may fall a rounding short.
        let crowded = min_space - 0.01;
        std::iter::from_fn(move || {
            while cursor < high {
                let meter = map.meters()[ix];
                let origin = map.bar_start(meter.bar()).ok()?;
                let change = map
                    .meters()
                    .get(ix + 1)
                    .and_then(|next| map.bar_start(next.bar()).ok());
                let end = change.unwrap_or(high).min(high);
                let bar = meter.bar_pulses();
                let base = match unit {
                    TickUnit::Bars => bar,
                    TickUnit::Beats => meter.beat_pulses(),
                    TickUnit::Notes(step) => step,
                };
                // Skip dense spans geometrically; start a fresh lattice at each meter change.
                let mut stride = bar;
                let at = cursor as f64 / PPQ;
                let x = self.x(at);
                while stride < end - cursor
                    && f64::from(self.x((cursor + stride) as f64 / PPQ) - x) < min_space
                {
                    stride = stride.saturating_mul(2);
                }
                let start = origin + (cursor - origin) / stride * stride;
                let tick = if stride > bar || base >= bar {
                    let stride = if base > MIDI_PPQ * 4 {
                        stride.max(base.div_ceil(bar).saturating_mul(bar))
                    } else {
                        stride
                    };
                    origin.checked_add((cursor - origin).div_ceil(stride).checked_mul(stride)?)?
                } else {
                    let mut step = base;
                    while step < bar
                        && f64::from(self.x((cursor + step) as f64 / PPQ) - x) < min_space
                    {
                        step = step.saturating_mul(2);
                    }
                    start.checked_add(
                        (cursor - start)
                            .div_ceil(step)
                            .saturating_mul(step)
                            .min(bar),
                    )?
                };
                if tick >= end {
                    cursor = end;
                    ix += 1;
                    continue;
                }
                cursor = tick + 1;
                if cursor == end {
                    ix += 1;
                }
                let at = tick as f64 / PPQ;
                if min_space > 0. {
                    let x = self.x(at);
                    // A meter change outranks the ticks that would crowd it.
                    let before_change = change
                        .is_some_and(|change| f64::from(self.x(change as f64 / PPQ) - x) < crowded);
                    if before_change || f64::from(x - last_x) < crowded {
                        continue;
                    }
                    last_x = x;
                }
                return Some(at);
            }
            None
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foil_project::time::{MeterChange, TempoPoint, TempoRate, Transition};

    fn song() -> TempoMap {
        let point =
            |p, bpm| TempoPoint::new(p, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
        TempoMap::new(
            vec![point(0, 120.), point(7680, 60.)],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 5, 32).unwrap(),
            ],
        )
        .unwrap()
    }

    #[test]
    fn tempo_map_axis_projects_elapsed_time_in_both_directions() {
        let map = song();
        for (scale, ratio) in [(AxisScale::Beats, 2.), (AxisScale::Time, 1.)] {
            let axis = TimeAxis::new(6., 3., 600., &map, scale);
            let mid = axis.x(8.);
            assert!((mid / (axis.x(9.) - mid) - ratio).abs() < 1e-6);
            for q in [-2., 0., 6., 7., 8., 8.5, 9.] {
                assert!((axis.beat_at(axis.x(q)) - q).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn tempo_map_zoom_preserves_anchor_across_a_jump() {
        let map = song();
        let axis = TimeAxis::new(4., 8., 1000., &map, AxisScale::Time);
        for anchor in [7., 8., 8.75] {
            let zoom = TimeAxis::new(
                axis.zoom_first(anchor, 3.),
                3.,
                axis.width(),
                &map,
                axis.scale(),
            );
            assert!((axis.x(anchor) - zoom.x(anchor)).abs() < 0.001);
        }
    }

    #[test]
    fn tempo_map_review_beat_ticks_keep_their_spacing_inside_wide_bars() {
        let map = TempoMap::audio();
        let axis = TimeAxis::new(0., 8., 80., &map, AxisScale::Beats);
        assert_eq!(axis.beat_ticks(12.).collect::<Vec<_>>(), [0., 2., 4., 6.]);
    }

    #[test]
    fn tempo_map_review_ticks_keep_their_spacing_through_a_fast_passage() {
        let point =
            |p, bpm| TempoPoint::new(p, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
        let map = TempoMap::new(
            vec![point(0, 60.), point(7680, 480.)],
            vec![MeterChange::new(1, 4, 4).unwrap()],
        )
        .unwrap();
        // Sixteen seconds: a slow bar is 100 units wide, a fast one 12.5.
        let axis = TimeAxis::new(0., 72., 400., &map, AxisScale::Time);
        assert_eq!(
            axis.bar_ticks(48.).collect::<Vec<_>>(),
            [0., 4., 8., 32., 48., 64.]
        );
        let step = axis.grid_step(1., 8.);
        let lines: Vec<_> = axis.grid_ticks(step).map(|beat| axis.x(beat)).collect();
        assert!(lines.windows(2).all(|pair| pair[1] - pair[0] >= 8.));
    }

    #[test]
    fn tempo_map_review_meter_changes_outrank_the_bar_labels_they_would_crowd() {
        let map = TempoMap::new(
            TempoMap::audio().points().to_vec(),
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(6, 3, 4).unwrap(),
            ],
        )
        .unwrap();
        // Bar 5 starts 20 units before the change at bar 6.
        let axis = TimeAxis::new(0., 40., 200., &map, AxisScale::Beats);
        assert_eq!(axis.bar_ticks(48.).collect::<Vec<_>>(), [0., 20., 32.]);
    }

    #[test]
    fn tempo_map_snap_includes_the_short_final_cell() {
        let map = song();
        let grid = Grid::Sixteenth;
        assert_eq!(grid.snap_pulse(8220, &map), 8280);
        assert_eq!(grid.next_pulse(8280, false, &map), 8160);
        assert_eq!(grid.next_pulse(8280, true, &map), 8520);
        let axis = TimeAxis::new(8., 1., 500., &map, AxisScale::Beats);
        assert_eq!(
            axis.grid_ticks(grid.beats()).collect::<Vec<_>>(),
            [8., 8.25, 8.5, 8.625, 8.875]
        );
        assert_eq!(axis.bar_ticks(1.).collect::<Vec<_>>(), [8., 8.625]);
    }
}
