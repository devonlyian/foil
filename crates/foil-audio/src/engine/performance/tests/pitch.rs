//! The built-in pitch stage on a manual output: a sung sine goes in and the frequency of what
//! is played says which scene, key and path it took.

use std::f64::consts::TAU;

use foil_project::session::live::{KeyMode, PitchEngine, SongKey};

use super::*;
use crate::live::{LiveAudioError, LiveMix, PitchStatus};

/// The backing is a sine far above the voice. Its period divides the song and every repeat.
const MR_PERIOD: u64 = 48;
const MR_LEVEL: f32 = 0.2;
/// The sung note, about 40 cents under A4.
const SUNG: f64 = 430.0;
const A4: f64 = 440.0;
const G_SHARP4: f64 = 415.304_7;
/// Frames the master limiter delays the whole mix by; the backing has no other delay.
const LIMITER: u64 = 107;
/// The pitch stage's fixed delay.
const PITCH: usize = 768;
/// Blocks before a changed correction is judged, about 250 ms.
const GLIDE: usize = 94;
/// Blocks over which a frequency is read, about half a second.
const WINDOW: usize = 188;

const C_MAJOR: SongKey = SongKey {
    root: 0,
    mode: KeyMode::Major,
    estimated: true,
};

/// Every note pulled at once and completely.
fn hard(scale: PitchScale) -> PitchSettings {
    PitchSettings {
        enabled: true,
        scale,
        ..PitchSettings::default()
    }
    .sound(true)
}

fn major(root: u8) -> PitchScale {
    PitchScale::Manual {
        root,
        scale: ScaleKind::Major,
    }
}

fn mr(frame: u64) -> f32 {
    MR_LEVEL * (TAU * (frame % MR_PERIOD) as f64 / MR_PERIOD as f64).sin() as f32
}

fn song(
    directory: &Path,
    key: Option<SongKey>,
    semitones: i8,
    engine: PitchEngine,
    pitch: PitchSettings,
) -> Fixture {
    let path = directory.join("mr.wav");
    write_backing(&path, mr);
    let analysis = Analysis {
        key,
        ..Analysis::default()
    };
    let media = LiveMedia::new(
        MediaDigest([0xc3; 32]),
        MediaKind::Wav,
        RATE,
        SONG_FRAMES,
        analysis,
    )
    .unwrap();
    let mut scene = Scene::new("Start").unwrap();
    scene.mic_db = -6.020_6;
    scene.pitch = pitch;
    let preset = SongPreset::new(
        Vec::new(),
        BuiltInEffect::Reverb.unit(),
        BuiltInEffect::Delay.unit(),
        scene.id,
        vec![scene],
    )
    .unwrap()
    .with_pitch(engine)
    .unwrap();
    let song = LiveSong::new("Song", media)
        .unwrap()
        .with_preset(preset)
        .with_semitones(semitones)
        .unwrap();
    Fixture { song, path }
}

/// Frequency from the interpolated rising zero crossings.
#[track_caller]
fn frequency(samples: &[f32]) -> f64 {
    let mut first = None;
    let mut last = 0.0;
    let mut periods = 0;
    for (at, pair) in samples.windows(2).enumerate() {
        let [before, after] = [f64::from(pair[0]), f64::from(pair[1])];
        if before < 0.0 && after >= 0.0 {
            last = at as f64 + before / (before - after);
            match first {
                None => first = Some(last),
                Some(_) => periods += 1,
            }
        }
    }
    assert!(periods > 20, "no steady tone: {periods} periods");
    f64::from(periods) * f64::from(RATE) / (last - first.unwrap())
}

#[track_caller]
fn assert_note(samples: &[f32], hz: f64) {
    let measured = frequency(samples);
    let cents = 1200.0 * (measured / hz).log2();
    assert!(
        cents.abs() < 5.0,
        "{measured} Hz is {cents} cents off {hz} Hz"
    );
}

struct Singer {
    rig: Rig,
    hz: f64,
    level: f32,
    open: bool,
    /// Whether the backing is heard and is to be taken out of what is played.
    backing: bool,
}

impl Singer {
    /// A rig with one pitched song cued as generation 1 and its microphone off.
    fn new(key: Option<SongKey>, semitones: i8, pitch: PitchSettings) -> Self {
        Self::with_engine(key, semitones, PitchEngine::BuiltIn, pitch)
    }

    fn with_engine(
        key: Option<SongKey>,
        semitones: i8,
        engine: PitchEngine,
        pitch: PitchSettings,
    ) -> Self {
        let mut rig = Rig::new();
        rig.a = song(rig._directory.path(), key, semitones, engine, pitch);
        rig.cue(false, 1);
        Self {
            rig,
            hz: SUNG,
            level: MIC,
            open: false,
            backing: true,
        }
    }

    /// The start scene's levels with other pitch settings, as a scene recall sends them.
    fn mix(&self, generation: u64, pitch: PitchSettings) -> LiveMix {
        let preset = self.rig.a.song.preset();
        let scene = preset.scene(preset.initial_scene()).unwrap();
        LiveMix {
            pitch,
            ..LiveMix::scene(generation, preset, scene)
        }
    }

    fn recall(&mut self, pitch: PitchSettings) {
        let mix = self.mix(1, pitch);
        self.rig.submit(LiveCommand::Mix(mix));
    }

    fn choice(&mut self) -> InputChoice {
        let device = self.rig.engine.poll().input_catalog.devices[0].id.clone();
        InputChoice::new(device, 1, BufferChoice::Fixed(BLOCK as u32))
    }

    fn mic_on(&mut self) {
        let choice = self.choice();
        self.rig
            .submit(LiveCommand::SetMic(Some((choice, InputRoute::Mono(0)))));
        self.open = true;
        self.prime();
    }

    /// The monitor starts from two queued capture blocks.
    fn prime(&mut self) {
        for behind in [2, 1] {
            self.capture(self.rig.at - behind * BLOCK as u64);
        }
    }

    fn capture(&mut self, at: u64) {
        if self.open {
            let samples: [f32; BLOCK] = std::array::from_fn(|index| {
                let frame = (at + index as u64) as f64;
                self.level * (TAU * self.hz * frame / f64::from(RATE)).sin() as f32
            });
            self.rig.device.capture_at(&samples, 1, ns(at));
        }
    }

    /// One block of the voice alone: what was played without the backing at the position the
    /// status confirms.
    fn step(&mut self) -> [f32; BLOCK] {
        self.capture(self.rig.at);
        let mut out = self.rig.step();
        if self.backing {
            let status = self.rig.status();
            if status.state == LivePlayback::Playing {
                let first = status
                    .position_frames
                    .wrapping_add(SONG_FRAMES)
                    .wrapping_sub(BLOCK as u64 + LIMITER);
                for (offset, sample) in out.iter_mut().enumerate() {
                    *sample -= mr(first + offset as u64);
                }
            }
        }
        out
    }

    fn sing(&mut self, blocks: usize) -> Vec<f32> {
        let mut heard = Vec::with_capacity(blocks * BLOCK);
        for _ in 0..blocks {
            heard.extend(self.step());
        }
        heard
    }

    /// The voice once it has had time to reach a new target.
    fn settled(&mut self) -> Vec<f32> {
        self.sing(GLIDE);
        self.sing(WINDOW)
    }

    fn status(&mut self) -> LiveStatus {
        self.rig.status()
    }

    fn pitch_status(&mut self) -> PitchStatus {
        self.status().pitch
    }

    #[track_caller]
    fn expect_correcting(&mut self, target: i32, cents: f64) {
        match self.pitch_status() {
            PitchStatus::Correcting(reading) => {
                assert!((reading.hz - SUNG).abs() < 2.0, "{reading:?}");
                assert_eq!(reading.target, target, "{reading:?}");
                assert!((reading.cents - cents).abs() < 5.0, "{reading:?}");
                assert!(!reading.bypassed);
            }
            status => panic!("not correcting: {status:?}"),
        }
    }

    #[track_caller]
    fn expect_no_reading(&mut self) {
        let status = self.pitch_status();
        assert!(!matches!(status, PitchStatus::Correcting(_)), "{status:?}");
    }
}

#[test]
fn live_pitch_scene_recall_changes_the_voice_and_never_the_backing() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    assert_eq!(singer.status().latency_frames, PITCH + LIMITER as usize);
    singer.mic_on();
    singer.rig.submit(LiveCommand::Play);
    let heard = singer.settled();
    assert_note(&heard, A4);
    // A backing out of place would leave far more than the voice behind.
    assert!(heard.iter().all(|sample| sample.abs() < 0.13));
    singer.expect_correcting(69, 39.8);

    // B major has no A.
    singer.recall(hard(major(11)));
    assert_note(&singer.settled(), G_SHARP4);
    singer.expect_correcting(68, -60.2);

    let off = PitchSettings {
        enabled: false,
        ..hard(major(11))
    };
    singer.recall(off);
    let dry = singer.settled();
    assert_note(&dry, SUNG);
    assert!(dry.iter().all(|sample| sample.abs() < 0.13));
    singer.expect_no_reading();
    // The delay stays whatever the scene asks.
    assert_eq!(singer.status().latency_frames, PITCH + LIMITER as usize);

    singer.recall(hard(PitchScale::Chromatic));
    assert_note(&singer.settled(), A4);
}

#[test]
fn live_pitch_follows_the_songs_key_moved_by_its_transpose() {
    for (semitones, hz) in [(0, A4), (-1, G_SHARP4), (2, A4)] {
        let mut singer = Singer::new(Some(C_MAJOR), semitones, hard(PitchScale::FollowSong));
        singer.mic_on();
        assert_note(&singer.settled(), hz);
    }
    // A scene's own key is of the original recording and moves as well.
    let mut singer = Singer::new(None, -1, hard(major(0)));
    singer.mic_on();
    assert_note(&singer.settled(), G_SHARP4);
}

#[test]
fn live_pitch_without_a_key_passes_the_voice_and_fails_the_soundcheck() {
    let mut singer = Singer::new(None, 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    assert_note(&singer.settled(), SUNG);
    assert_eq!(singer.pitch_status(), PitchStatus::NoKey);
    assert_eq!(singer.status().latency_frames, PITCH + LIMITER as usize);
    singer
        .rig
        .submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    singer.sing(SETTLE);
    assert!(singer.status().health.check.unwrap().interrupted);

    singer.recall(hard(PitchScale::Chromatic));
    assert_note(&singer.settled(), A4);
    singer
        .rig
        .submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    singer.sing(SETTLE);
    assert!(!singer.status().health.check.unwrap().interrupted);

    singer.recall(hard(major(11)));
    singer.sing(SETTLE);
    assert!(singer.status().health.check.unwrap().interrupted);
}

#[test]
fn live_pitch_survives_the_backing_repeating_stopping_and_ending() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    let mut muted = singer.mix(1, hard(PitchScale::FollowSong));
    muted.backing_muted = true;
    singer.rig.submit(LiveCommand::Mix(muted));
    singer.backing = false;
    singer.mic_on();
    singer.sing(GLIDE);

    singer.rig.submit(LiveCommand::Seek(time(9_600)));
    singer
        .rig
        .submit(LiveCommand::Loop(Some(time(9_600)..time(14_400))));
    singer.rig.submit(LiveCommand::Play);
    assert_note(&singer.sing(WINDOW), A4);
    let position = singer.status().position_frames;
    assert!((9_600..14_400).contains(&position), "{position}");

    singer.rig.submit(LiveCommand::Stop);
    assert_note(&singer.sing(WINDOW), A4);
    assert_eq!(singer.status().position_frames, 0);

    singer.rig.submit(LiveCommand::Loop(None));
    singer.rig.submit(LiveCommand::Play);
    // Across the end of the song.
    assert_note(&singer.sing(SONG_FRAMES as usize / BLOCK + SETTLE), A4);
    assert_eq!(singer.status().state, LivePlayback::Ready);
}

#[test]
fn live_pitch_leaves_talk_and_bypassed_effects_uncorrected() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    assert_note(&singer.settled(), A4);

    let mut no_fx = singer.mix(1, hard(PitchScale::FollowSong));
    no_fx.fx = false;
    singer.rig.submit(LiveCommand::Mix(no_fx));
    assert_note(&singer.settled(), SUNG);
    singer.expect_no_reading();
    assert_eq!(singer.status().latency_frames, PITCH + LIMITER as usize);
    singer.recall(hard(PitchScale::FollowSong));
    assert_note(&singer.settled(), A4);

    singer.rig.handle.set_talk(true);
    let talk = singer.settled();
    assert_note(&talk, SUNG);
    assert!(talk.iter().any(|sample| sample.abs() > VOICE_TALK * 0.95));
    singer.expect_no_reading();
    assert_eq!(singer.status().latency_frames, LIMITER as usize);

    // A scene changed under Talk only changes what Talk returns to.
    singer.recall(hard(major(11)));
    assert_note(&singer.sing(WINDOW), SUNG);
    singer.rig.handle.set_talk(false);
    for _ in 0..GLIDE {
        let block = singer.step();
        assert!(
            block.iter().any(|sample| sample.abs() > 0.03),
            "the voice dropped out on the way back"
        );
    }
    assert_note(&singer.sing(WINDOW), G_SHARP4);
}

#[test]
fn live_pitch_talk_over_a_song_change_returns_to_the_new_key() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    assert_note(&singer.settled(), A4);
    singer.rig.handle.set_talk(true);
    singer.sing(GLIDE);
    singer.rig.a = song(
        singer.rig._directory.path(),
        Some(C_MAJOR),
        -1,
        PitchEngine::BuiltIn,
        hard(PitchScale::FollowSong),
    );
    singer.rig.cue(false, 2);
    assert_note(&singer.settled(), SUNG);
    singer.rig.handle.set_talk(false);
    singer.sing(SETTLE);
    assert_note(&singer.settled(), G_SHARP4);
    assert_eq!(singer.status().generation, 2);
}

#[test]
fn live_pitch_forgets_the_voice_when_the_mic_reopens_within_one_block() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    assert_note(&singer.settled(), A4);

    let choice = singer.choice();
    singer.rig.handle.submit(LiveCommand::SetMic(None)).unwrap();
    singer
        .rig
        .handle
        .submit(LiveCommand::SetMic(Some((choice, InputRoute::Mono(0)))))
        .unwrap();
    singer.level = 0.0;
    singer.rig.device.pump();
    singer.prime();
    // The limiter may still hold the last frames; the rack's history must not come back.
    singer.sing(2);
    assert!(singer.sing(GLIDE).iter().all(|sample| sample.abs() < 1e-4));
    singer.expect_no_reading();

    singer.level = MIC;
    assert_note(&singer.settled(), A4);
    singer.rig.submit(LiveCommand::SetMic(None));
    singer.open = false;
    singer.sing(SETTLE);
    singer.expect_no_reading();
}

#[test]
fn live_pitch_takes_the_newest_scene_past_a_full_queue_and_no_older_one() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    singer.sing(GLIDE);
    let mut accepted = 0;
    while singer.rig.handle.submit(LiveCommand::Pause).is_ok() {
        accepted += 1;
        assert!(accepted <= 64, "the command queue is unbounded");
    }
    let chromatic = singer.mix(1, hard(PitchScale::Chromatic));
    let flat = singer.mix(1, hard(major(11)));
    singer
        .rig
        .handle
        .submit(LiveCommand::Mix(chromatic))
        .unwrap();
    singer.rig.submit(LiveCommand::Mix(flat));
    assert_note(&singer.settled(), G_SHARP4);

    let mut invalid = flat;
    invalid.pitch.amount = 101;
    assert!(matches!(
        singer.rig.handle.submit(LiveCommand::Mix(invalid)),
        Err(LiveAudioError::Invalid)
    ));
    assert_note(&singer.sing(WINDOW), G_SHARP4);

    singer.rig.cue(false, 2);
    singer.sing(SETTLE);
    singer.rig.submit(LiveCommand::Mix(flat));
    assert_note(&singer.settled(), A4);
}

#[test]
fn live_pitch_panic_silences_the_correction_at_once() {
    let mut singer = Singer::new(Some(C_MAJOR), 0, hard(PitchScale::FollowSong));
    singer.mic_on();
    singer.rig.submit(LiveCommand::Play);
    assert_note(&singer.settled(), A4);
    singer.backing = false;
    singer.rig.engine.panic_output();
    assert_level(&singer.step(), 0.0);
    assert!(!singer.rig.handle.is_alive());
    singer.rig.engine.resume_output();
    singer.rig.device.pump();
    assert!(singer.sing(SETTLE).iter().all(|&sample| sample == 0.0));
}

#[test]
fn live_pitch_delay_is_part_of_the_measured_latency_and_gaps_still_invalidate_it() {
    let measured = |engine| {
        let mut singer =
            Singer::with_engine(Some(C_MAJOR), 0, engine, hard(PitchScale::FollowSong));
        singer.mic_on();
        singer.sing(GLIDE);
        let latency = singer.status().measured_latency.unwrap();
        (singer, latency)
    };
    let (_, without) = measured(PitchEngine::None);
    let (mut singer, with) = measured(PitchEngine::BuiltIn);
    assert!(
        with.abs_diff(without + Duration::from_millis(16)) < Duration::from_micros(2),
        "{with:?} after {without:?}",
    );

    singer
        .rig
        .submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    let mut out = [0.0; BLOCK * 2];
    for block in 0..SETTLE {
        let at = singer.rig.at;
        singer.capture(at);
        if block == 1 {
            // A block whose playback time the device does not know.
            singer.rig.device.render(&mut out, 2);
        } else {
            singer.rig.device.render_at(&mut out, 2, ns(at));
        }
        singer.rig.at += BLOCK as u64;
    }
    singer.rig.device.pump();
    let recovered = singer.status();
    assert!(recovered.health.check.unwrap().missing_timing);
    assert!(recovered.measured_latency.unwrap().abs_diff(with) < Duration::from_micros(50));
}

/// One second of the whole callback with the pitch stage at its busiest. Run alone with
/// optimised DSP; see the verification steps of the pitch plan.
#[test]
#[ignore = "a timing measurement, meaningful only when run alone and optimised"]
fn live_pitch_deadline() {
    const BLOCKS: usize = RATE as usize / BLOCK;
    const WARMUP: usize = BLOCKS;
    let pitch = PitchSettings {
        humanize: 50,
        natural_vibrato: 50,
        vibrato: Vibrato {
            shape: VibratoShape::Sine,
            delay_ms: 0,
            onset_ms: 0,
            variation: 100,
            pitch_cents: 100,
            amplitude_percent: 50,
            formant_percent: 20,
            ..Vibrato::default()
        },
        ignore_vibrato: true,
        ..hard(PitchScale::Chromatic)
    };
    let mut singer = Singer::new(Some(C_MAJOR), 0, pitch);
    singer.mic_on();
    singer.rig.submit(LiveCommand::Play);
    singer
        .rig
        .submit(LiveCommand::Loop(Some(time(0)..time(SONG_FRAMES))));

    // A vibrating harmonic voice, broken by breath noise every third of a second.
    let mut phase = 0.0;
    let mut random = 0x9e37_79b9_u32;
    let mut frame = 0_u32;
    let input: Vec<[f32; BLOCK]> = (0..WARMUP + BLOCKS)
        .map(|_| {
            std::array::from_fn(|_| {
                let seconds = f64::from(frame) / f64::from(RATE);
                frame += 1;
                phase +=
                    TAU * 220.0 * (0.02 * (TAU * 5.5 * seconds).sin()).exp2() / f64::from(RATE);
                if seconds % 0.33 < 0.08 {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    (random as f32 / u32::MAX as f32 - 0.5) * 0.2
                } else {
                    (1..=8)
                        .map(|harmonic| (f64::from(harmonic) * phase).sin() / f64::from(harmonic))
                        .sum::<f64>() as f32
                        * 0.1
                }
            })
        })
        .collect();

    let mut times = Vec::with_capacity(BLOCKS);
    let mut out = [0.0; BLOCK * 2];
    let mut broken = 0;
    let mut before = None;
    for (index, block) in input.iter().enumerate() {
        if index == WARMUP {
            before = Some(singer.status());
        }
        let at = singer.rig.at;
        singer.rig.device.capture_at(block, 1, ns(at));
        let start = Instant::now();
        singer.rig.device.render_at(&mut out, 2, ns(at));
        let elapsed = start.elapsed();
        singer.rig.at += BLOCK as u64;
        singer.rig.device.pump();
        singer.rig.device.pump_effects();
        if index >= WARMUP {
            times.push(elapsed);
            broken += out.iter().filter(|sample| !sample.is_finite()).count();
        }
    }
    let (before, after) = (before.unwrap(), singer.status());

    times.sort_unstable();
    let deadline = Duration::from_secs_f64(BLOCK as f64 / f64::from(RATE));
    let p99 = times[(times.len() * 99).div_ceil(100) - 1];
    let max = times[times.len() - 1];
    let missed = times.iter().filter(|&&time| time > deadline).count();
    let dropouts = after.xruns - before.xruns + after.input_xruns - before.input_xruns
        + after.underruns
        - before.underruns;
    println!(
        "live pitch, {} blocks of {BLOCK} at {RATE} Hz: p99 {p99:?}, max {max:?}, deadline {deadline:?}, \
         missed {missed}, non-finite {broken}, dropouts {dropouts}",
        times.len(),
    );
    assert_eq!(missed, 0);
    assert_eq!(broken, 0);
    assert_eq!(after.non_finite, before.non_finite);
    assert_eq!(dropouts, 0);
    assert!(!after.missing_timing);
}
