use std::ops::Range;

use crate::session::*;

const fn bar_beat(bar: u8) -> f64 {
    (bar as f64 - 1.0) * 4.0
}

pub(crate) fn channels() -> Vec<Channel> {
    use ChannelId::*;
    use DeviceId::*;

    vec![
        channel(
            Vocal,
            &[Eq, Comp],
            &[(Reverb, -12.0), (Delay, -18.0)],
            0.0,
            -2.4,
            Some(-6.2),
            &[(17, 33), (41, 61)],
        ),
        Channel {
            instrument: Some(Instrument::BuiltIn("Studio Grand")),
            ..channel(
                Piano,
                &[Eq],
                &[(Reverb, -16.0)],
                -8.0,
                -6.0,
                Some(-9.4),
                &[(17, 33), (35, 39), (41, 65)],
            )
        },
        channel(
            Strings,
            &[],
            &[(Reverb, -10.0)],
            12.0,
            -8.2,
            None,
            &[(25, 33), (41, 61)],
        ),
        channel(
            Bass,
            &[Comp],
            &[],
            0.0,
            -4.5,
            Some(-7.8),
            &[(17, 33), (41, 59)],
        ),
        channel(
            Drums,
            &[Glue],
            &[(Reverb, -22.0)],
            0.0,
            -3.0,
            Some(-2.1),
            &[(17, 33), (41, 57)],
        ),
        channel(
            Guitar,
            &[Eq],
            &[(Reverb, -18.0), (Delay, -20.0)],
            18.0,
            -7.5,
            Some(-14.2),
            &[(17, 33), (39, 57), (59, 63)],
        ),
        channel(
            Pad,
            &[Eq],
            &[(Reverb, -14.0)],
            -16.0,
            -11.0,
            Some(-16.0),
            &[(17, 34), (37, 65)],
        ),
        channel(
            Harmony,
            &[Eq],
            &[(Reverb, -12.0)],
            -14.0,
            -7.5,
            None,
            &[(25, 28), (29, 33), (41, 44), (45, 52), (53, 57)],
        ),
        channel(Reverb, &[Plate], &[], 0.0, -6.0, Some(-18.4), &[]),
        channel(Delay, &[Tape], &[], 0.0, -8.0, Some(-19.5), &[]),
        channel(Master, &[Limiter], &[], 0.0, 0.0, Some(-1.4), &[]),
    ]
}

fn channel(
    id: ChannelId,
    inserts: &'static [DeviceId],
    sends: &'static [(ChannelId, f32)],
    pan: f32,
    gain_db: f32,
    peak_dbfs: Option<f32>,
    overview_bars: &[(u8, u8)],
) -> Channel {
    Channel {
        id,
        play_overlaps: false,
        tempo_mode: crate::session::timing::AudioTempo::Fixed,
        name: match id {
            ChannelId::Vocal => "Vocal",
            ChannelId::Piano => "Piano",
            ChannelId::Strings => "Strings",
            ChannelId::Bass => "Bass",
            ChannelId::Drums => "Drums",
            ChannelId::Guitar => "Guitar",
            ChannelId::Pad => "Pad",
            ChannelId::Harmony => "Harmony",
            ChannelId::Reverb => "Reverb",
            ChannelId::Delay => "Delay",
            ChannelId::Master => "Master",
            ChannelId::Mastering => "Mastering",
            ChannelId::Track(_) | ChannelId::Fx(_) | ChannelId::Group(_) => {
                unreachable!("demo channels use fixed IDs")
            }
        }
        .into(),
        inserts: inserts.into(),
        sends: sends.into(),
        output: ChannelId::Master,
        pan,
        gain_db,
        peak_dbfs,
        instrument: None,
        overview: overview_bars
            .iter()
            .map(|&(start, end)| (bar_beat(start), bar_beat(end)))
            .collect(),
    }
}

pub(crate) fn clips() -> Vec<Clip> {
    vec![
        audio(
            ClipId::Take3,
            ChannelId::Vocal,
            "Take 3",
            5..9,
            |waveform| {
                waveform.voice(&[
                    (16.125, 17.375, 0.64),
                    (17.5, 18.25, 0.81),
                    (18.25, 19.875, 0.57),
                    (20.125, 21.0, 0.71),
                    (21.125, 23.625, 0.83),
                    (24.0, 24.75, 0.45),
                    (24.875, 26.125, 0.7),
                    (26.125, 27.0, 0.52),
                    (27.25, 28.625, 0.92),
                    (28.75, 29.5, 0.65),
                    (29.625, 31.75, 0.73),
                ]);
            },
        ),
        audio(
            ClipId::Take4,
            ChannelId::Vocal,
            "Take 4",
            9..17,
            |waveform| {
                waveform.voice(&[
                    (32.0, 33.625, 0.78),
                    (33.75, 39.25, 0.9),
                    (39.5, 40.625, 0.58),
                    (41.0, 47.625, 0.85),
                    (48.0, 49.25, 0.76),
                    (49.25, 55.25, 0.96),
                    (55.625, 57.0, 0.72),
                    (57.25, 63.75, 0.83),
                ]);
            },
        ),
        Clip {
            volume: vec![
                (0.0, -1.5),
                (6.0, -1.5),
                (12.0, -0.5),
                (16.0, -1.0),
                (23.5, -2.0),
                (24.0, -1.0),
                (31.5, -1.0),
                (32.0, 0.0),
                (42.0, 0.7),
                (48.0, 0.0),
                (58.0, 0.5),
                (64.0, -1.0),
            ],
            ..midi(
                ClipId::Piano,
                ChannelId::Piano,
                "Piano",
                1..17,
                piano_notes(),
            )
        },
        midi(
            ClipId::Strings,
            ChannelId::Strings,
            "Strings",
            9..17,
            strings_notes(),
        ),
        midi(ClipId::Bass, ChannelId::Bass, "Bass", 5..17, bass_notes()),
        midi(
            ClipId::Drums,
            ChannelId::Drums,
            "Drums",
            5..17,
            drum_notes(),
        ),
        audio(ClipId::Guitar, ChannelId::Guitar, "Guitar", 1..17, guitar),
        midi(ClipId::Pad, ChannelId::Pad, "Pad", 1..17, pad_notes()),
        audio(
            ClipId::Harmony,
            ChannelId::Harmony,
            "Harmony",
            9..17,
            |waveform| {
                waveform.voice(&[
                    (33.5, 35.0, 0.43),
                    (35.25, 37.5, 0.57),
                    (41.0, 42.25, 0.41),
                    (42.375, 44.75, 0.52),
                    (49.5, 50.25, 0.47),
                    (50.5, 53.25, 0.59),
                    (57.0, 58.75, 0.48),
                    (59.0, 62.75, 0.54),
                ]);
            },
        ),
    ]
}

fn midi(
    id: ClipId,
    channel: ChannelId,
    name: &'static str,
    bars: Range<u8>,
    mut notes: Vec<Note>,
) -> Clip {
    notes.sort_unstable_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    Clip {
        id,
        channel,
        name: name.into(),
        span: ClipSpan::Demo(bar_beat(bars.start)..bar_beat(bars.end)),
        material: Material::DemoMidi(notes),
        volume: Vec::new(),
        muted: false,
    }
}

fn audio(
    id: ClipId,
    channel: ChannelId,
    name: &'static str,
    bars: Range<u8>,
    draw: impl FnOnce(&mut Waveform),
) -> Clip {
    let start = bar_beat(bars.start);
    let end = bar_beat(bars.end);
    let mut waveform = Waveform {
        start,
        peaks: vec![(0.0, 0.0); ((end - start) * BINS_PER_BEAT) as usize],
    };
    draw(&mut waveform);
    Clip {
        id,
        channel,
        name: name.into(),
        span: ClipSpan::Demo(start..end),
        material: Material::Audio(waveform.peaks),
        volume: Vec::new(),
        muted: false,
    }
}

const BINS_PER_BEAT: f64 = 16.0;

struct Waveform {
    start: f64,
    peaks: Vec<(f32, f32)>,
}

#[derive(Clone, Copy)]
enum Articulation {
    Voice,
    Pick,
    Strum,
}

impl Waveform {
    fn voice(&mut self, syllables: &[(f64, f64, f32)]) {
        for &(start, end, strength) in syllables {
            self.stroke(start, end, strength, Articulation::Voice);
        }
    }

    fn stroke(&mut self, start: f64, end: f64, strength: f32, articulation: Articulation) {
        let (attack_beats, phase_rate) = match articulation {
            Articulation::Voice => (0.14, 29.0),
            Articulation::Pick => (0.045, 47.0),
            Articulation::Strum => (0.075, 39.0),
        };
        let first = ((start - self.start) * BINS_PER_BEAT).floor() as usize;
        let last = ((end - self.start) * BINS_PER_BEAT).ceil() as usize;
        for (offset, (min, max)) in self.peaks[first..last].iter_mut().enumerate() {
            let beat = self.start + ((first + offset) as f64 + 0.5) / BINS_PER_BEAT;
            let elapsed = beat - start;
            if elapsed <= 0.0 || beat >= end {
                continue;
            }
            let progress = elapsed / (end - start);
            let attack = (elapsed / attack_beats).min(1.0);
            let phase = beat * phase_rate;
            let decay = match articulation {
                Articulation::Voice => {
                    let release = 1.0 - ((progress - 0.78) / 0.22).max(0.0);
                    release * (0.89 + 0.11 * (elapsed * 9.1).sin())
                }
                Articulation::Pick => (1.0 - progress).powi(3),
                Articulation::Strum => (1.0 - progress).powi(2),
            };
            // These are illustrative peak envelopes, not sampled audio. Separate crest
            // curves preserve uneven positive and negative lobes without random noise.
            let level = strength * (attack * decay) as f32;
            let crest = level * (0.82 + 0.18 * phase.sin() as f32);
            let trough = -level * (0.76 + 0.22 * (phase * 1.13 + 1.22).sin() as f32);
            *min = min.min(trough);
            *max = max.max(crest);
        }
    }
}

fn guitar(waveform: &mut Waveform) {
    let picked = [
        [0.69, 0.46, 0.53, 0.37, 0.62, 0.39, 0.49, 0.32],
        [0.53, 0.43, 0.62, 0.00, 0.55, 0.45, 0.41, 0.49],
        [0.61, 0.32, 0.48, 0.44, 0.69, 0.42, 0.35, 0.00],
        [0.57, 0.46, 0.41, 0.56, 0.48, 0.37, 0.56, 0.43],
        [0.65, 0.38, 0.47, 0.41, 0.58, 0.32, 0.43, 0.29],
        [0.56, 0.52, 0.44, 0.00, 0.63, 0.37, 0.40, 0.48],
        [0.58, 0.36, 0.52, 0.42, 0.60, 0.00, 0.51, 0.36],
        [0.63, 0.39, 0.48, 0.52, 0.69, 0.47, 0.57, 0.00],
    ];
    for (bar, accents) in (1..).zip(picked) {
        for (eighth, strength) in accents
            .into_iter()
            .enumerate()
            .filter(|&(_, strength)| strength > 0.0)
        {
            let beat = bar_beat(bar) + eighth as f64 * 0.5;
            waveform.stroke(
                beat,
                beat + if eighth == 0 { 0.8 } else { 0.46 },
                strength,
                Articulation::Pick,
            );
        }
    }

    let strums: [&[(f64, f64, f32)]; 8] = [
        &[(0.0, 2.0, 0.94), (2.0, 1.5, 0.81), (3.5, 0.5, 0.49)],
        &[(0.0, 1.5, 0.84), (1.5, 1.0, 0.56), (2.5, 1.5, 0.77)],
        &[(0.0, 2.5, 0.87), (2.5, 1.25, 0.69)],
        &[(0.0, 1.0, 0.85), (1.25, 0.75, 0.59), (2.0, 2.0, 0.79)],
        &[(0.0, 2.25, 0.96), (2.5, 1.5, 0.82)],
        &[(0.0, 1.25, 0.78), (1.5, 1.25, 0.67), (3.0, 0.75, 0.64)],
        &[(0.0, 2.0, 0.89), (2.0, 1.75, 0.82)],
        &[(0.0, 1.5, 0.85), (1.75, 0.75, 0.58), (2.5, 1.5, 0.95)],
    ];
    for (bar, chord) in (9..).zip(strums) {
        for &(offset, duration, strength) in chord {
            let beat = bar_beat(bar) + offset;
            waveform.stroke(beat, beat + duration, strength, Articulation::Strum);
        }
    }
}

fn note(pitch: u8, start: f64, duration: f64, velocity: u8) -> Note {
    Note {
        pitch,
        start,
        duration,
        velocity,
    }
}

// Events within a bar: MIDI pitch, beat offset, duration in beats, velocity.
type BarNote = (u8, f64, f64, u8);

fn score(first_bar: u8, bars: &[&[BarNote]]) -> Vec<Note> {
    let mut notes = Vec::with_capacity(bars.iter().map(|bar| bar.len()).sum());
    for (bar, events) in (first_bar..).zip(bars) {
        let start = bar_beat(bar);
        notes.extend(events.iter().map(|&(pitch, offset, duration, velocity)| {
            note(pitch, start + offset, duration, velocity)
        }));
    }
    notes
}

fn piano_notes() -> Vec<Note> {
    score(
        1,
        &[
            &[
                (58, 0.0, 2.75, 77),
                (65, 0.5, 1.25, 65),
                (74, 1.5, 0.75, 76),
                (70, 2.5, 1.25, 67),
            ],
            &[
                (55, 0.0, 3.5, 74),
                (62, 0.25, 1.5, 67),
                (70, 1.25, 0.75, 74),
                (67, 2.0, 1.75, 69),
            ],
            &[
                (55, 0.0, 2.75, 79),
                (63, 0.5, 1.75, 68),
                (70, 1.0, 1.0, 77),
                (75, 2.5, 1.25, 72),
            ],
            &[
                (57, 0.0, 3.75, 78),
                (65, 0.0, 1.5, 72),
                (72, 0.75, 1.5, 74),
                (77, 2.5, 1.0, 79),
            ],
            &[
                (62, 0.0, 1.0, 88),
                (58, 0.0, 2.75, 83),
                (65, 0.5, 1.0, 71),
                (70, 1.5, 0.75, 80),
                (74, 2.75, 1.0, 74),
            ],
            &[
                (58, 0.0, 3.25, 81),
                (67, 0.25, 1.25, 80),
                (74, 1.5, 1.0, 83),
                (70, 2.75, 0.75, 68),
            ],
            &[
                (51, 0.0, 3.5, 80),
                (58, 0.5, 1.0, 73),
                (67, 1.0, 1.5, 78),
                (75, 2.25, 1.5, 80),
            ],
            &[
                (53, 0.0, 2.75, 84),
                (60, 0.5, 1.0, 71),
                (69, 1.25, 0.75, 80),
                (72, 2.0, 1.75, 83),
                (77, 3.5, 0.5, 85),
            ],
            &[
                (53, 0.0, 3.75, 88),
                (62, 0.0, 2.25, 81),
                (70, 0.5, 1.5, 86),
                (77, 1.5, 0.75, 91),
                (74, 2.5, 1.5, 85),
            ],
            &[
                (55, 0.0, 3.5, 84),
                (62, 0.25, 1.75, 75),
                (70, 0.75, 1.25, 86),
                (74, 1.75, 1.0, 89),
                (79, 3.0, 0.75, 80),
            ],
            &[
                (58, 0.0, 3.75, 82),
                (63, 0.0, 1.5, 80),
                (67, 0.5, 1.75, 83),
                (75, 2.0, 1.25, 87),
                (79, 3.0, 0.75, 90),
            ],
            &[
                (57, 0.0, 2.25, 89),
                (65, 0.5, 1.5, 81),
                (72, 0.5, 2.0, 88),
                (77, 2.25, 1.0, 91),
                (69, 3.25, 0.5, 76),
            ],
            &[
                (58, 0.0, 3.5, 92),
                (65, 0.0, 2.75, 83),
                (74, 0.0, 1.75, 90),
                (77, 1.75, 1.0, 94),
                (70, 2.75, 1.0, 84),
            ],
            &[
                (62, 0.0, 3.25, 87),
                (67, 0.5, 0.75, 81),
                (70, 1.0, 1.0, 88),
                (79, 2.25, 1.5, 93),
                (74, 3.25, 0.5, 83),
            ],
            &[
                (55, 0.0, 3.75, 86),
                (58, 0.0, 2.5, 80),
                (75, 0.5, 2.25, 89),
                (70, 2.25, 0.75, 83),
                (79, 3.0, 0.75, 87),
            ],
            &[
                (53, 0.0, 3.75, 88),
                (60, 0.0, 3.5, 83),
                (69, 0.25, 2.25, 89),
                (77, 1.0, 2.75, 93),
                (72, 2.75, 1.25, 82),
            ],
        ],
    )
}

fn pad_notes() -> Vec<Note> {
    // Common tones cross bar lines rather than retrigger on chord changes.
    [
        (70, 0.0, 11.75, 49),
        (77, 0.0, 3.875, 43),
        (74, 2.75, 5.0, 42),
        (67, 4.0, 7.875, 47),
        (75, 8.0, 4.0, 45),
        (69, 12.0, 3.875, 49),
        (72, 12.0, 4.0, 46),
        (77, 12.25, 7.5, 42),
        (70, 16.0, 11.875, 51),
        (74, 17.0, 6.75, 46),
        (67, 20.0, 7.875, 48),
        (75, 24.25, 3.75, 49),
        (72, 28.0, 4.0, 45),
        (69, 28.5, 3.5, 43),
        (77, 28.0, 7.875, 47),
        (70, 32.0, 11.875, 54),
        (74, 32.0, 7.75, 48),
        (67, 36.0, 8.0, 51),
        (75, 41.0, 3.0, 45),
        (72, 44.0, 4.0, 49),
        (69, 44.25, 3.5, 46),
        (77, 44.0, 7.875, 50),
        (70, 48.0, 11.75, 56),
        (74, 49.0, 7.0, 47),
        (67, 52.0, 7.875, 53),
        (75, 56.5, 3.5, 45),
        (72, 60.0, 4.0, 52),
        (69, 60.0, 3.875, 48),
        (77, 61.0, 3.0, 44),
    ]
    .into_iter()
    .map(|(pitch, start, duration, velocity)| note(pitch, start, duration, velocity))
    .collect()
}

fn strings_notes() -> Vec<Note> {
    score(
        9,
        &[
            &[
                (65, 0.0, 3.875, 69),
                (74, 0.25, 3.5, 64),
                (82, 1.0, 2.75, 67),
            ],
            &[
                (67, 0.0, 3.75, 70),
                (74, 0.0, 3.875, 66),
                (79, 0.5, 3.5, 62),
            ],
            &[
                (67, 0.0, 4.0, 67),
                (75, 0.125, 3.75, 72),
                (82, 1.25, 2.75, 68),
            ],
            &[
                (65, 0.0, 3.75, 71),
                (72, 0.25, 3.75, 68),
                (81, 0.0, 3.875, 74),
            ],
            &[
                (70, 0.0, 3.875, 77),
                (77, 0.0, 3.75, 72),
                (86, 0.25, 3.625, 76),
            ],
            &[(70, 0.0, 3.75, 73), (79, 0.5, 3.5, 75), (86, 0.0, 3.5, 69)],
            &[
                (67, 0.0, 3.75, 70),
                (79, 0.0, 3.875, 75),
                (82, 0.0, 3.875, 73),
            ],
            &[
                (69, 0.0, 4.0, 74),
                (77, 0.25, 3.75, 74),
                (84, 0.0, 3.875, 78),
            ],
        ],
    )
}

fn bass_notes() -> Vec<Note> {
    let roots = [34, 31, 39, 29];
    // Different attacks and releases in each bar; the note choices follow the chord roots.
    let groove = [
        (90, 82, 1.75, 1.25),
        (87, 84, 1.5, 1.5),
        (91, 85, 1.875, 1.25),
        (89, 88, 1.625, 1.0),
        (101, 89, 1.75, 1.75),
        (97, 90, 1.875, 1.5),
        (94, 93, 1.5, 1.875),
        (96, 90, 1.625, 1.25),
        (103, 94, 1.875, 1.625),
        (99, 89, 1.75, 1.5),
        (97, 94, 1.625, 1.75),
        (100, 96, 1.875, 2.0),
    ];
    let mut notes = Vec::with_capacity(groove.len() * 2 + 2);
    for (index, (downbeat, third, first_length, second_length)) in groove.into_iter().enumerate() {
        let beat = bar_beat(5) + index as f64 * 4.0;
        let root = roots[index % roots.len()];
        notes.push(note(root, beat, first_length, downbeat));
        notes.push(note(root, beat + 2.0, second_length, third));
    }
    notes.extend([note(33, 31.5, 0.5, 72), note(36, 47.5, 0.5, 80)]);
    notes
}

fn drum_notes() -> Vec<Note> {
    let hats = [
        [73, 50, 62, 46, 67, 52, 61, 56],
        [69, 49, 64, 56, 72, 43, 60, 54],
        [76, 51, 63, 46, 68, 54, 58, 52],
        [70, 48, 65, 54, 73, 50, 0, 0],
        [86, 56, 69, 57, 79, 63, 67, 72],
        [81, 58, 72, 54, 75, 60, 62, 61],
        [82, 52, 73, 56, 79, 58, 68, 64],
        [79, 57, 70, 62, 74, 53, 69, 66],
        [88, 58, 73, 55, 83, 61, 70, 73],
        [84, 54, 70, 56, 79, 59, 73, 63],
        [83, 59, 72, 64, 81, 56, 68, 69],
        [85, 60, 74, 57, 81, 0, 0, 0],
    ];
    let backbeat = [
        [98, 90, 92, 91],
        [96, 88, 91, 90],
        [97, 93, 94, 89],
        [99, 92, 91, 94],
        [109, 99, 103, 101],
        [105, 96, 101, 100],
        [106, 99, 102, 97],
        [107, 98, 104, 100],
        [112, 103, 106, 104],
        [106, 99, 102, 101],
        [108, 104, 103, 100],
        [110, 102, 107, 105],
    ];
    let fills = [
        (31.25, 50, 77),
        (31.5, 47, 88),
        (31.75, 45, 97),
        (62.5, 38, 64),
        (62.75, 50, 89),
        (63.25, 47, 94),
        (63.5, 45, 103),
        (63.75, 41, 106),
    ];
    let mut notes = Vec::with_capacity(hats.len() * 12 + fills.len());
    for (bar, (eighths, backbeat)) in (5..).zip(hats.into_iter().zip(backbeat)) {
        let beat = bar_beat(bar);
        for (offset, (pitch, velocity)) in [36, 38, 36, 38].into_iter().zip(backbeat).enumerate() {
            notes.push(note(pitch, beat + offset as f64, 0.125, velocity));
        }
        for (eighth, velocity) in eighths
            .into_iter()
            .enumerate()
            .filter(|&(_, velocity)| velocity != 0)
        {
            let open = matches!(
                (bar, eighth),
                (7, 7) | (9, 7) | (11, 3) | (12, 7) | (13, 7) | (15, 5)
            );
            notes.push(note(
                if open { 46 } else { 42 },
                beat + eighth as f64 * 0.5,
                if open { 0.375 } else { 0.1 },
                velocity,
            ));
        }
    }
    notes.extend(
        fills
            .into_iter()
            .map(|(start, pitch, velocity)| note(pitch, start, 0.125, velocity)),
    );
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(clips: &[Clip], id: ClipId) -> &Clip {
        clips.iter().find(|clip| clip.id == id).expect("demo clip")
    }

    fn notes(clip: &Clip) -> &[Note] {
        let Material::DemoMidi(notes) = &clip.material else {
            panic!("expected a MIDI clip")
        };
        notes
    }

    fn waveform(clip: &Clip, start: f64, end: f64) -> &[(f32, f32)] {
        let Material::Audio(peaks) = &clip.material else {
            panic!("expected an audio clip")
        };
        let beats = clip.beat_range(&crate::time::TempoMap::demo());
        let first = ((start - beats.start) * BINS_PER_BEAT) as usize;
        let last = ((end - beats.start) * BINS_PER_BEAT) as usize;
        &peaks[first..last]
    }

    #[test]
    fn overview_leaves_room_for_detail_and_keeps_the_break_sparse() {
        let channels = channels();
        let clips = clips();
        let detailed_entry = |id| {
            clips
                .iter()
                .find(|clip| clip.channel == id)
                .map(|clip| clip.beat_range(&crate::time::TempoMap::demo()).start)
        };
        assert_eq!(detailed_entry(ChannelId::Vocal), Some(16.0));
        assert_eq!(detailed_entry(ChannelId::Bass), Some(16.0));
        assert_eq!(detailed_entry(ChannelId::Strings), Some(32.0));
        assert_eq!(detailed_entry(ChannelId::Harmony), Some(32.0));
        let active_at = |beat| {
            channels
                .iter()
                .filter(|channel| {
                    channel
                        .overview
                        .iter()
                        .any(|&(start, end)| start <= beat && beat < end)
                })
                .count()
        };
        assert_eq!(active_at(63.75), 0);
        assert_eq!(active_at(99.0), 8);
        assert!(active_at(147.0) < active_at(163.0));
        assert!(active_at(247.0) < active_at(163.0));
        assert_eq!(active_at(255.75), 2);
        assert_eq!(active_at(256.0), 0);
    }

    #[test]
    fn envelope_preserves_breaths_responses_and_sustained_takes() {
        let clips = clips();
        let take = clip(&clips, ClipId::Take3);
        let chorus = clip(&clips, ClipId::Take4);
        let harmony = clip(&clips, ClipId::Harmony);
        for (start, end) in [(23.625, 24.0), (31.75, 32.0)] {
            assert!(
                waveform(take, start, end)
                    .iter()
                    .all(|&bin| bin == (0.0, 0.0))
            );
        }
        assert!(
            waveform(chorus, 34.0, 38.75)
                .iter()
                .all(|&(lo, hi)| lo < -0.1 && hi > 0.1)
        );
        assert!(
            waveform(harmony, 38.0, 41.0)
                .iter()
                .all(|&bin| bin == (0.0, 0.0))
        );
        assert!(
            waveform(harmony, 41.25, 42.0)
                .iter()
                .all(|&(lo, hi)| lo < 0.0 && hi > 0.0)
        );

        let guitar = clip(&clips, ClipId::Guitar);
        let peak = |start, end| {
            waveform(guitar, start, end)
                .iter()
                .map(|&(_, hi)| hi)
                .fold(0.0, f32::max)
        };
        assert!(peak(32.25, 32.5) > peak(0.25, 0.5) * 2.0);
        assert_ne!(waveform(guitar, 0.0, 4.0), waveform(guitar, 4.0, 8.0));
    }

    #[test]
    fn score_uses_absolute_beats_and_keeps_piano_velocity_separate_from_volume() {
        let clips = clips();
        let piano = clip(&clips, ClipId::Piano);
        assert!(notes(piano).iter().any(|note| {
            note.pitch == 62 && note.start == 16.0 && note.duration == 1.0 && note.velocity == 88
        }));
        assert!(piano.volume.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(
            piano
                .volume
                .iter()
                .any(|&(beat, db)| beat == 32.0 && db == 0.0)
        );
        for clip in &clips {
            if let Material::DemoMidi(notes) = &clip.material {
                let beats = clip.beat_range(&crate::time::TempoMap::demo());
                assert!(notes.iter().all(|note| {
                    note.start >= beats.start
                        && note.duration > 0.0
                        && note.start + note.duration <= beats.end
                }));
            }
        }
        assert!(
            notes(clip(&clips, ClipId::Pad))
                .iter()
                .any(|note| note.start < 4.0 && note.start + note.duration > 8.0)
        );
        let bass = notes(clip(&clips, ClipId::Bass));
        for pickup in [31.5, 47.5] {
            assert!(
                bass.iter()
                    .any(|note| note.start == pickup && note.start + note.duration == pickup + 0.5)
            );
        }
        let drums = notes(clip(&clips, ClipId::Drums));
        for fill in [31.0..32.0, 63.0..64.0] {
            assert!(
                drums
                    .iter()
                    .filter(|note| fill.contains(&note.start)
                        && (41..=50).contains(&note.pitch)
                        && !matches!(note.pitch, 42 | 46))
                    .count()
                    >= 3
            );
        }
    }
}
