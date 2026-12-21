use std::{array, sync::LazyLock};

use foil_project::{session::automation::Envelope, time::MIDI_PPQ};

use super::{MixBlock, Page, TrackCoeffs, TrackMix, compensated_frame, gain, track_coeffs};

const GAIN_MIN: f32 = -48.;
const GAIN_STEPS_PER_DB: usize = 32;
const GAIN_LEN: usize = 54 * GAIN_STEPS_PER_DB + 1;
const PAN_MIN: f32 = -100.;
const PAN_STEPS_PER_PERCENT: usize = 4;
const PAN_LEN: usize = 200 * PAN_STEPS_PER_PERCENT + 1;
const UNITY_PAN: TrackCoeffs = [1.; 4];

pub(super) struct AutomationTables {
    gain: [f32; GAIN_LEN],
    pan: [TrackCoeffs; PAN_LEN],
}

impl AutomationTables {
    // Force initialization on the control thread; the callback only borrows the tables.
    pub(super) fn get() -> &'static Self {
        static TABLES: LazyLock<AutomationTables> = LazyLock::new(|| {
            let center = track_coeffs(TrackMix::default());
            AutomationTables {
                gain: array::from_fn(|i| gain(GAIN_MIN + i as f32 / GAIN_STEPS_PER_DB as f32)),
                pan: array::from_fn(|i| {
                    let coeffs = track_coeffs(TrackMix {
                        pan_percent: PAN_MIN + i as f32 / PAN_STEPS_PER_PERCENT as f32,
                        ..TrackMix::default()
                    });
                    // The base mono coefficients already include the equal-power center pan.
                    array::from_fn(|channel| coeffs[channel] / center[channel])
                }),
            }
        });
        LazyLock::force(&TABLES)
    }

    fn gain(&self, db: f32) -> f32 {
        let (i, t) = segment::<GAIN_LEN>((db - GAIN_MIN) * GAIN_STEPS_PER_DB as f32);
        lerp(self.gain[i], self.gain[i + 1], t)
    }

    fn pan(&self, percent: f32) -> TrackCoeffs {
        let (i, t) = segment::<PAN_LEN>((percent - PAN_MIN) * PAN_STEPS_PER_PERCENT as f32);
        array::from_fn(|channel| lerp(self.pan[i][channel], self.pan[i + 1][channel], t))
    }
}

fn segment<const N: usize>(position: f32) -> (usize, f32) {
    let i = (position as usize).min(N - 2);
    (i, position - i as f32)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[derive(Clone, Copy)]
pub(super) enum AutomationClock<'a> {
    Moving {
        page: &'a Page,
        anchor: u64,
        advanced: u64,
        direct_delay: Option<u64>,
    },
    Held {
        frame: u64,
    },
}

impl AutomationClock<'_> {
    fn frame_at(self, index: usize, source_latency: u64) -> u64 {
        match self {
            Self::Moving {
                page,
                anchor,
                advanced,
                direct_delay,
            } => compensated_frame(
                page,
                anchor,
                advanced + index as u64,
                direct_delay.unwrap_or(source_latency),
            ),
            Self::Held { frame } => frame,
        }
    }
}

struct CurveCursor<'a> {
    envelope: &'a Envelope,
    left: usize,
}

impl<'a> CurveCursor<'a> {
    fn new(envelope: &'a Envelope) -> Self {
        Self { envelope, left: 0 }
    }

    fn value(&mut self, pulse: f64, jump: bool) -> f32 {
        let points = self.envelope.points();
        if jump {
            self.left = points
                .partition_point(|point| point.pulse() as f64 <= pulse)
                .saturating_sub(1);
        } else {
            while points
                .get(self.left + 1)
                .is_some_and(|next| next.pulse() as f64 <= pulse)
            {
                self.left += 1;
            }
        }
        self.envelope.value_from(self.left, pulse)
    }
}

struct ActiveFader<'a> {
    clock: AutomationClock<'a>,
    tables: &'static AutomationTables,
    source_latency: u64,
    pulses_per_frame: f64,
    gain: Option<CurveCursor<'a>>,
    pan: Option<CurveCursor<'a>>,
    last: Option<(u64, TrackCoeffs, f32)>,
}

impl ActiveFader<'_> {
    fn ratios(&mut self, index: usize) -> (TrackCoeffs, f32) {
        let frame = self.clock.frame_at(index, self.source_latency);
        if let Some((last, pan, gain)) = self.last
            && last == frame
        {
            return (pan, gain);
        }
        let jump = self
            .last
            .is_none_or(|(last, _, _)| last.checked_add(1) != Some(frame));
        let pulse = frame as f64 * self.pulses_per_frame;
        let pan = self
            .pan
            .as_mut()
            .map_or(UNITY_PAN, |curve| self.tables.pan(curve.value(pulse, jump)));
        let gain = self
            .gain
            .as_mut()
            .map_or(1., |curve| self.tables.gain(curve.value(pulse, jump)));
        self.last = Some((frame, pan, gain));
        (pan, gain)
    }
}

pub(super) struct FaderCursor<'a> {
    active: Option<ActiveFader<'a>>,
}

impl<'a> FaderCursor<'a> {
    pub(super) fn new(
        block: &MixBlock<'a>,
        slot: usize,
        rate_hz: u32,
        source_latency: u64,
    ) -> Self {
        let active = block.controls.automation.get(slot).and_then(|automation| {
            let gain = automation.gain.as_ref().map(CurveCursor::new);
            let pan = automation.pan.as_ref().map(CurveCursor::new);
            if gain.is_none() && pan.is_none() {
                return None;
            }
            Some(ActiveFader {
                clock: block.clock,
                tables: block
                    .controls
                    .tables
                    .expect("automation tables are prepared"),
                source_latency,
                pulses_per_frame: f64::from(block.bpm) * MIDI_PPQ as f64
                    / (60. * f64::from(rate_hz)),
                gain,
                pan,
                last: None,
            })
        });
        Self { active }
    }

    pub(super) fn next(&mut self, index: usize, base: TrackCoeffs) -> (TrackCoeffs, [f32; 4], f32) {
        let Some(active) = &mut self.active else {
            return (base, UNITY_PAN, 1.);
        };
        let (pan, gain) = active.ratios(index);
        let post = array::from_fn(|channel| base[channel] * pan[channel] * gain);
        (post, pan, gain)
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use foil_project::session::{
        Command, Param, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
    };

    use super::*;
    use crate::{MixState, TrackAutomation, render::Coefficients};

    const RATE: u32 = 48_000;
    const SOURCE_LATENCY: u64 = 128;

    fn page(transport_loop: Option<Range<u64>>) -> Page {
        Page {
            epoch: 0,
            audition: false,
            first: 0,
            next: 0,
            len: 0,
            eof: false,
            loop_range: None,
            tempo_bpm: Some(120),
            song_end: 0,
            transport_loop,
            controls: None,
            retired_controls: None,
            routing: None,
            retired_routing: None,
            layout_change: None,
            samples: Vec::new(),
            auxiliary_samples: Vec::new(),
            spans: Vec::new(),
            span_starts: [0; crate::MAX_TRACKS + 1],
        }
    }

    fn controls() -> Coefficients {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let channel = session.channels()[0].id();
        let gain = Param::Gain(channel);
        let pan = Param::Pan(channel);
        for (param, start, end) in [(gain, -12., 0.), (pan, -100., 100.)] {
            for (pulse, value) in [(0, start), (2 * MIDI_PPQ, end)] {
                let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
                let edit = AutomationEdit::new(&session, param, AutomationOp::Insert(point));
                session.execute(Command::Automation(edit)).unwrap();
            }
        }
        Coefficients::new(&MixState {
            tracks: vec![TrackMix::default()],
            automation: vec![TrackAutomation {
                gain: session.envelope(gain).cloned(),
                pan: session.envelope(pan).cloned(),
            }],
            tempo_bpm: Some(120),
            ..MixState::default()
        })
    }

    fn block<'a>(controls: &'a Coefficients, clock: AutomationClock<'a>) -> MixBlock<'a> {
        MixBlock {
            page: None,
            clock,
            controls,
            live: None,
            midi: None,
            suppressed: [0; 2],
            click: None,
            bpm: 120,
            position: 0,
            recording: false,
        }
    }

    fn assert_fader_at(cursor: &mut FaderCursor<'_>, index: usize, song_frame: u64) {
        let base = track_coeffs(TrackMix::default());
        let (post, _, _) = cursor.next(index, base);
        let t = (song_frame as f32 / RATE as f32).min(1.);
        let gain = 10.0_f32.powf((-12. + 12. * t) / 20.);
        let pan = 2. * t - 1.;
        let expected = [
            gain * (1. - pan.max(0.)),
            gain * (1. + pan.min(0.)),
            gain * (t * std::f32::consts::FRAC_PI_2).cos(),
            gain * (t * std::f32::consts::FRAC_PI_2).sin(),
        ];
        for (out, expected) in post.into_iter().zip(expected) {
            assert!(
                (out - expected).abs() < 1e-5,
                "{out} != {expected} at {song_frame}"
            );
        }
    }

    #[test]
    fn automation_fader_uses_source_insert_latency_and_absolute_range_frames() {
        let page = page(None);
        let controls = controls();
        let block = block(
            &controls,
            AutomationClock::Moving {
                page: &page,
                anchor: 0,
                advanced: 24_000,
                direct_delay: None,
            },
        );
        let mut cursor = FaderCursor::new(&block, 0, RATE, SOURCE_LATENCY);
        assert_fader_at(&mut cursor, 0, 23_872);
        for index in 123..=132 {
            assert_fader_at(&mut cursor, index, 23_872 + index as u64);
        }
    }

    #[test]
    fn automation_fader_wraps_short_loops_after_the_latency_shift() {
        let page = page(Some(23_900..24_100));
        let controls = controls();
        let block = block(
            &controls,
            AutomationClock::Moving {
                page: &page,
                anchor: 23_800,
                advanced: 126,
                direct_delay: None,
            },
        );
        let mut cursor = FaderCursor::new(&block, 0, RATE, SOURCE_LATENCY);
        for index in 0..750 {
            let raw = 23_800 + (index as u64).saturating_sub(2);
            let expected = if raw < 24_100 {
                raw
            } else {
                23_900 + (raw - 24_100) % 200
            };
            assert_fader_at(&mut cursor, index, expected);
        }
    }

    #[test]
    fn automation_fader_holds_stationary_and_uses_playback_delay_for_direct_monitor() {
        let page = page(None);
        let controls = controls();
        let direct = block(
            &controls,
            AutomationClock::Moving {
                page: &page,
                anchor: 20_000,
                advanced: 4_256,
                direct_delay: Some(256),
            },
        );
        let held = block(&controls, AutomationClock::Held { frame: 48_000 });
        let mut direct = FaderCursor::new(&direct, 0, RATE, SOURCE_LATENCY);
        let mut held = FaderCursor::new(&held, 0, RATE, SOURCE_LATENCY);
        for index in [0, 1, 127, 255] {
            assert_fader_at(&mut direct, index, 24_000 + index as u64);
            assert_fader_at(&mut held, index, 48_000);
        }
    }

    #[test]
    fn automation_fader_pan_ends_are_silent_on_the_opposite_channel() {
        let controls = controls();
        let left = block(&controls, AutomationClock::Held { frame: 0 });
        let right = block(&controls, AutomationClock::Held { frame: 48_000 });
        let base = track_coeffs(TrackMix::default());
        let (left, _, _) = FaderCursor::new(&left, 0, RATE, 0).next(0, base);
        let (right, _, _) = FaderCursor::new(&right, 0, RATE, 0).next(0, base);
        assert_eq!([left[1], left[3], right[0], right[2]], [0.; 4]);
    }
}
