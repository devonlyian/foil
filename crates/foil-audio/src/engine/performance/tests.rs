//! Live on a manual output, judged by the PCM it really plays.
//!
//! Each song's backing is a rising ramp of its own sign and the microphone is a constant, so
//! every output sample says which source frame, which preset and which rack produced it.

use std::{fs::File, path::Path};

use foil_project::{
    session::{
        Session,
        effects::BuiltInEffect,
        live::{
            Analysis, LiveMedia, LiveSong, MediaDigest, MediaKind, PitchRange, PitchScale,
            PitchSettings, ScaleKind, Scene, SongPreset, TalkPreset, Vibrato, VibratoShape,
            VocalPreset,
        },
    },
    time::Time,
};

use super::*;
use crate::{
    BufferChoice, InputChoice, InputRoute, ManualOutput, OutputChoice,
    live::{
        LiveCommand, LiveHandle, LivePlayback, LiveStatus, PreparedSong, PreparedTalk,
        prepare_backing,
    },
    plugin::Cancellation,
};

#[path = "tests/pitch.rs"]
mod pitch;

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
const SONG_FRAMES: u64 = 48_000;
/// The microphone signal.
const MIC: f32 = 0.2;
const VOICE_A: f32 = 0.1;
const VOICE_B: f32 = 0.05;
/// The talk preset's +6 dB.
const VOICE_TALK: f32 = 0.399_052_47;
/// -0.5 dBTP.
const CEILING: f32 = 0.945;
/// Longer than the 10 ms ramps and the 20 ms stop fade.
const SETTLE: usize = 16;

fn ns(frame: u64) -> u64 {
    frame * 1_000_000_000 / u64::from(RATE)
}

fn time(frame: u64) -> Time {
    Time::from_frames(frame, RATE).unwrap()
}

/// The backing sample at `frame` of a song with the given sign.
fn ramp(sign: f32, frame: u64) -> f32 {
    sign * (0.1 + 0.3 * frame as f32 / SONG_FRAMES as f32)
}

struct Fixture {
    song: LiveSong,
    path: std::path::PathBuf,
}

/// A stereo backing of `SONG_FRAMES` with the same sample on both sides.
fn write_backing(path: &Path, sample: impl Fn(u64) -> f32) {
    let mut writer = foil_dsp::wav::WavWriter::new(
        File::create(path).unwrap(),
        foil_dsp::wav::WavSpec {
            sample_rate_hz: RATE,
            sample_format: foil_dsp::wav::SampleFormat::Float32,
            frame_count: SONG_FRAMES,
        },
    )
    .unwrap();
    let frames: Vec<_> = (0..SONG_FRAMES).map(|at| [sample(at); 2]).collect();
    writer.write_frames(&frames).unwrap();
    writer.finish().unwrap();
}

/// A song whose start scene has its own microphone level.
fn fixture(directory: &Path, sign: f32, mic_db: f32) -> Fixture {
    let path = directory.join(if sign > 0.0 { "a.wav" } else { "b.wav" });
    write_backing(&path, |at| ramp(sign, at));

    // Prepared audio is shared by digest, so files with different content need different ones.
    let digest = MediaDigest([if sign > 0.0 { 0xa1 } else { 0xb2 }; 32]);
    let media = LiveMedia::new(
        digest,
        MediaKind::Wav,
        RATE,
        SONG_FRAMES,
        Analysis::default(),
    )
    .unwrap();
    let mut scene = Scene::new("Start").unwrap();
    scene.mic_db = mic_db;
    let preset = SongPreset::new(
        Vec::new(),
        BuiltInEffect::Reverb.unit(),
        BuiltInEffect::Delay.unit(),
        scene.id,
        vec![scene],
    )
    .unwrap();
    Fixture {
        song: LiveSong::new("Song", media).unwrap().with_preset(preset),
        path,
    }
}

fn talk() -> PreparedTalk {
    let preset = VocalPreset::Talk(TalkPreset::new(Vec::new(), 6.0).unwrap());
    PreparedTalk::prepare(&preset, RATE, BLOCK, true, &Cancellation::default()).unwrap()
}

fn backing(fixture: &Fixture) -> Box<crate::live::PreparedBacking> {
    Box::new(
        prepare_backing(
            File::open(&fixture.path).unwrap(),
            &fixture.song,
            RATE,
            &|| false,
        )
        .unwrap(),
    )
}

fn prepared(fixture: &Fixture, generation: u64) -> Box<PreparedSong> {
    Box::new(
        PreparedSong::prepare(
            &fixture.song,
            generation,
            RATE,
            BLOCK,
            true,
            &[],
            &Cancellation::default(),
        )
        .unwrap(),
    )
}

struct Rig {
    engine: AudioEngine,
    device: ManualOutput,
    handle: LiveHandle,
    a: Fixture,
    b: Fixture,
    /// The manual clock, in frames.
    at: u64,
    mic: Option<f32>,
    _directory: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let a = fixture(directory.path(), 1.0, -6.020_6);
        let b = fixture(directory.path(), -1.0, -12.041_2);
        let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
        let output = output_choice(&mut engine, BufferChoice::Fixed(BLOCK as u32));
        let handle = engine.enter_live(output, talk()).unwrap();
        device.pump();
        Self {
            engine,
            device,
            handle,
            a,
            b,
            at: 1024,
            mic: None,
            _directory: directory,
        }
    }

    fn submit(&mut self, command: LiveCommand) {
        self.handle.submit(command).unwrap();
        self.device.pump();
    }

    /// Selects a song the way a click does: its rack and, when ready, its backing.
    fn cue(&mut self, second: bool, generation: u64) {
        let fixture = if second { &self.b } else { &self.a };
        let mut song = prepared(fixture, generation);
        song.set_backing(*backing(fixture)).unwrap();
        self.submit(LiveCommand::Cue(song));
    }

    fn mic_on(&mut self) {
        let device = self.engine.poll().input_catalog.devices[0].id.clone();
        let choice = InputChoice::new(device, 1, BufferChoice::Fixed(BLOCK as u32));
        self.submit(LiveCommand::SetMic(Some((choice, InputRoute::Mono(0)))));
        self.mic = Some(MIC);
        // The monitor starts from two queued capture blocks.
        for behind in [2, 1] {
            self.capture(self.at - behind * BLOCK as u64);
        }
    }

    fn capture(&mut self, at: u64) {
        if let Some(level) = self.mic {
            self.device.capture_at(&[level; BLOCK], 1, ns(at));
        }
    }

    /// One callback, then the control and disk work it allows. Returns the left channel.
    fn step(&mut self) -> [f32; BLOCK] {
        self.capture(self.at);
        let mut out = [0.0; BLOCK * 2];
        self.device.render_at(&mut out, 2, ns(self.at));
        self.at += BLOCK as u64;
        self.device.pump();
        self.device.pump_effects();
        let mut left = [0.0; BLOCK];
        for (sample, frame) in left.iter_mut().zip(out.as_chunks::<2>().0) {
            assert_eq!(frame[0], frame[1], "both channels carry the same mix");
            *sample = frame[0];
        }
        left
    }

    fn run(&mut self, blocks: usize) -> [f32; BLOCK] {
        let mut last = [0.0; BLOCK];
        for _ in 0..blocks {
            last = self.step();
        }
        last
    }

    fn status(&mut self) -> LiveStatus {
        self.engine.poll().live.expect("Live owns the output")
    }

    /// A block of a steadily playing song: the ramp at the confirmed position, behind the master
    /// limiter, plus a constant voice.
    #[track_caller]
    fn expect_playing(&mut self, sign: f32, voice: f32) -> u64 {
        let out = self.step();
        let status = self.status();
        assert_eq!(status.state, LivePlayback::Playing);
        let first = status
            .position_frames
            .checked_sub((BLOCK + status.latency_frames) as u64)
            .expect("past the start");
        for (offset, &sample) in out.iter().enumerate() {
            let expected = ramp(sign, first + offset as u64) + voice;
            assert!(
                (sample - expected).abs() < 2e-4,
                "frame {}: {sample} != {expected}",
                first + offset as u64,
            );
        }
        status.position_frames
    }
}

fn output_choice(engine: &mut AudioEngine, buffer: BufferChoice) -> OutputChoice {
    OutputChoice {
        id: engine.poll().catalog.devices[0].id.clone(),
        rate_hz: RATE,
        buffer,
    }
}

#[track_caller]
fn assert_level(out: &[f32], level: f32) {
    assert!(
        out.iter().all(|sample| (sample - level).abs() < 2e-4),
        "expected {level}, got {:?}..",
        &out[..4],
    );
}

#[test]
fn live_soundcheck_observes_ten_seconds_without_starting_or_changing_transport() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    assert_eq!(
        (rig.device.input_starts(), rig.device.output_starts()),
        (0, 0)
    );
    assert!(rig.status().health.check.unwrap().interrupted);

    rig.mic_on();
    rig.run(SETTLE);
    let start = rig.status();
    assert!(start.measured_latency.is_some());
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    assert_level(&rig.run(SETTLE), VOICE_A);
    assert_eq!(rig.status().position_frames, 0);
    rig.submit(LiveCommand::Loop(Some(time(0)..time(SONG_FRAMES))));
    rig.submit(LiveCommand::Play);
    let blocks = RATE as usize * 10 / BLOCK;
    rig.run(blocks - SETTLE - 1);
    assert!(rig.status().health.check.unwrap().running());
    rig.step();
    let status = rig.status();
    let report = status.health.check.unwrap();
    assert!(report.complete() && !report.interrupted);
    assert_eq!(report.elapsed, Duration::from_secs(10));
    // The two timestamps are independently rounded to integer nanoseconds.
    assert!(
        report
            .max_latency
            .unwrap()
            .abs_diff(start.measured_latency.unwrap())
            <= Duration::from_nanos(1)
    );
    assert!(!report.missing_timing);
    assert!((report.mic_peak - MIC).abs() < 0.001);
    assert!(report.backing_peak > 0.39 && report.output_peak > 0.49);
    assert!((report.voice_peak - VOICE_A).abs() < 0.001);
    assert_eq!(report.voice_quiet, Duration::ZERO);
    assert!(report.backing_quiet < Duration::from_millis(50));
    assert_eq!(report.interruptions.monitor, 0);
    assert_eq!(report.interruptions.discarded_frames, 0);
    assert!(status.health.load_percent.is_some());
    assert_eq!(status.state, LivePlayback::Playing);
    assert_eq!(
        (rig.device.input_starts(), rig.device.output_starts()),
        (1, 1)
    );
    rig.handle.set_mic_gain(-3.);
    rig.step();
    assert!(rig.status().health.check.unwrap().interrupted);
    rig.submit(LiveCommand::Soundcheck(None));
    assert!(rig.status().health.check.is_none());
    assert_eq!(rig.status().state, LivePlayback::Playing);
}

#[test]
fn live_check_counts_new_monitor_gaps_and_never_approves_a_changed_chain() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Endurance)));
    rig.mic = None;
    rig.run(SETTLE);
    let stalled = rig.status();
    let report = stalled.health.check.unwrap();
    assert!(report.missing_timing && report.running());
    assert!(stalled.health.recent_interruption);
    assert_eq!(report.interruptions.monitor, 1);
    assert_eq!(report.length.seconds(), 600);
    rig.mic = Some(MIC);
    rig.run(SETTLE);
    assert_eq!(rig.status().interruptions().monitor, 1);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    rig.run(SETTLE);
    assert_eq!(rig.status().health.check.unwrap().interruptions.monitor, 0);
    rig.handle.set_talk(true);
    assert_level(&rig.run(SETTLE), VOICE_TALK);
    assert!(rig.status().health.check.unwrap().interrupted);
    rig.handle.set_talk(false);
    rig.run(SETTLE);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    rig.cue(true, 2);
    rig.run(SETTLE);
    assert!(rig.status().health.check.unwrap().interrupted);
    rig.submit(LiveCommand::SetMic(None));
    assert_eq!(rig.status().measured_latency, None);
}

#[test]
fn live_device_gaps_invalidate_timing_and_only_warn_for_three_seconds_of_audio() {
    let mut before = LiveStatus {
        rate_hz: RATE,
        ..LiveStatus::default()
    };
    let mut until = 0;
    for input in [true, false] {
        let mut status = before.clone();
        status.measured_latency = Some(Duration::from_millis(24));
        if input {
            status.input_xruns += 1;
        } else {
            status.xruns += 1;
        }
        status.note_interruptions(&before, &mut until);
        assert!(status.measured_latency.is_none() && status.missing_timing);
        assert!(status.health.recent_interruption);
        before = status.clone();
        status.health.rendered_frames += 3 * u64::from(RATE) - 1;
        status.note_interruptions(&before, &mut until);
        assert!(status.health.recent_interruption);
        status.health.rendered_frames += 1;
        status.note_interruptions(&before, &mut until);
        assert!(!status.health.recent_interruption);
        assert_eq!(status.interruptions(), before.interruptions());
        before = status;
    }
}

#[test]
fn live_check_remembers_a_missing_timestamp_between_two_control_polls() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    let mut out = [0.; BLOCK * 2];
    for block in 0..SETTLE {
        rig.capture(rig.at);
        if block == 1 {
            rig.device.render(&mut out, 2);
        } else {
            rig.device.render_at(&mut out, 2, ns(rig.at));
        }
        rig.at += BLOCK as u64;
    }
    rig.device.pump();
    let recovered = rig.status();
    assert!(recovered.measured_latency.is_some());
    assert!(recovered.health.check.unwrap().missing_timing);
}

#[test]
fn live_check_detects_an_intermittent_vocal_even_if_it_returns_before_the_end() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Loop(Some(time(0)..time(SONG_FRAMES))));
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
    let second = RATE as usize / BLOCK;
    rig.run(second);
    rig.mic = Some(0.);
    rig.run(4 * second);
    rig.mic = Some(MIC);
    rig.run(5 * second);
    let report = rig.status().health.check.unwrap();
    assert!(report.complete() && !report.interrupted);
    assert!(report.voice_peak > 0.09);
    assert!(report.voice_quiet.abs_diff(Duration::from_secs(4)) < Duration::from_millis(20));
    assert_eq!(report.output_quiet, Duration::ZERO);
    assert_eq!(report.backing_quiet, Duration::ZERO);
}

#[test]
fn live_check_never_survives_reopening_or_rerouting_a_mic_between_polls() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    let device = rig.engine.poll().input_catalog.devices[1].id.clone();
    for (channel, frames) in [(0, 128), (1, 128), (1, 256)] {
        rig.submit(LiveCommand::Soundcheck(Some(CheckLength::Quick)));
        assert!(rig.status().health.check.unwrap().running());
        let choice = InputChoice::new(device.clone(), 3, BufferChoice::Fixed(frames));
        rig.handle.submit(LiveCommand::SetMic(None)).unwrap();
        rig.submit(LiveCommand::SetMic(Some((
            choice.clone(),
            InputRoute::Mono(channel),
        ))));
        let status = rig.status();
        assert_eq!(status.input.unwrap().choice(), &choice);
        assert_eq!(status.input_route, Some(InputRoute::Mono(channel)));
        assert!(status.health.check.unwrap().interrupted);
    }
}

#[test]
fn live_endurance_keeps_the_original_measurements_after_a_late_change() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    let mut status = rig.status();
    let expected = status.processing_latency();
    let mut check = Observation::start(CheckLength::Endurance, &status, 7);
    let second = u64::from(RATE);
    status.health.rendered_frames += 599 * second;
    assert!(check.observe(&status, 40., 7).running());
    status.health.rendered_frames += second;
    let done = check.observe(&status, 50., 7);
    assert!(done.complete() && !done.interrupted);
    status.latency_frames += BLOCK;
    let stale = check.observe(&status, 80., 7);
    assert!(stale.interrupted);
    assert_eq!(stale.processing_latency, expected);
    assert_eq!(stale.peak_percent, 50.);
}

#[test]
fn live_entering_and_cueing_open_no_device() {
    let mut rig = Rig::new();
    let (outputs, inputs) = (rig.device.output_starts(), rig.device.input_starts());
    rig.cue(false, 1);
    assert_level(&rig.run(SETTLE), 0.0);
    assert_eq!(rig.device.output_starts(), outputs);
    assert_eq!(rig.device.input_starts(), inputs);
}

#[test]
fn live_talk_needs_no_song_and_releases_to_silence() {
    let mut rig = Rig::new();
    let inputs = rig.device.input_starts();
    rig.handle.set_talk(true);
    rig.run(SETTLE);
    // Talk alone never opens the microphone.
    assert_eq!(rig.device.input_starts(), inputs);
    rig.mic_on();
    assert_level(&rig.run(SETTLE), VOICE_TALK);
    rig.handle.set_talk(false);
    assert_level(&rig.run(SETTLE), 0.0);
    assert_eq!(rig.device.input_starts(), inputs + 1);
}

#[test]
fn live_cue_applies_the_song_preset_and_waits_for_play() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    // Far longer than any preparation: the backing never starts by itself.
    assert_level(&rig.run(100), VOICE_A);
    let status = rig.status();
    assert_eq!(status.song, Some(rig.a.song.id()));
    assert_eq!(status.state, LivePlayback::Ready);
    assert_eq!(status.position_frames, 0);
    assert_eq!(status.duration_frames, SONG_FRAMES);

    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let first = rig.expect_playing(1.0, VOICE_A);
    let second = rig.expect_playing(1.0, VOICE_A);
    assert_eq!(second - first, BLOCK as u64);
}

#[test]
fn live_talk_keeps_the_backing_continuous_and_the_end_keeps_the_song() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let before = rig.expect_playing(1.0, VOICE_A);
    let (outputs, inputs) = (rig.device.output_starts(), rig.device.input_starts());

    rig.handle.set_talk(true);
    rig.run(SETTLE);
    let during = rig.expect_playing(1.0, VOICE_TALK);
    assert_eq!(during - before, ((SETTLE + 1) * BLOCK) as u64);
    rig.handle.set_talk(false);
    rig.run(SETTLE);
    let after = rig.expect_playing(1.0, VOICE_A);
    assert_eq!(after - during, ((SETTLE + 1) * BLOCK) as u64);

    // Well past the end: no restart and no other song.
    assert_level(&rig.run(SONG_FRAMES as usize / BLOCK + 100), VOICE_A);
    let status = rig.status();
    assert_eq!(status.state, LivePlayback::Ready);
    assert_eq!(status.position_frames, 0);
    assert_eq!(status.song, Some(rig.a.song.id()));
    assert_eq!(rig.device.output_starts(), outputs);
    assert_eq!(rig.device.input_starts(), inputs);

    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let position = rig.expect_playing(1.0, VOICE_A);
    assert!(position <= ((SETTLE + 2) * BLOCK) as u64, "restarts from 0");
}

#[test]
fn live_selecting_another_song_stops_the_backing_and_swaps_the_voice() {
    for finished in [false, true] {
        let mut rig = Rig::new();
        rig.cue(false, 1);
        rig.mic_on();
        rig.submit(LiveCommand::Play);
        if finished {
            rig.run(SONG_FRAMES as usize / BLOCK + SETTLE);
        } else {
            rig.run(SETTLE);
        }
        let inputs = rig.device.input_starts();

        rig.cue(true, 2);
        rig.run(SETTLE);
        for _ in 0..50 {
            assert_level(&rig.step(), VOICE_B);
        }
        let status = rig.status();
        assert_eq!(status.song, Some(rig.b.song.id()));
        assert_eq!(status.state, LivePlayback::Ready);
        assert_eq!(status.position_frames, 0);
        assert_eq!(rig.device.input_starts(), inputs);

        rig.submit(LiveCommand::Play);
        rig.run(SETTLE);
        rig.expect_playing(-1.0, VOICE_B);
    }
}

#[test]
fn live_talk_survives_a_selection_and_releases_to_the_new_preset() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.handle.set_talk(true);
    rig.run(SETTLE);
    rig.cue(true, 2);
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    rig.expect_playing(-1.0, VOICE_TALK);
    rig.handle.set_talk(false);
    // Every sample of the crossfade is Talk and the new song only: 10 ms down for Talk, and
    // the song's input and output ramps together. Any of the first song's voice would show.
    let fade = (RATE / 100) as usize;
    let mut released = 0;
    for _ in 0..SETTLE {
        let out = rig.step();
        let status = rig.status();
        let latency = status.latency_frames;
        let first = status.position_frames - (BLOCK + latency) as u64;
        for (offset, sample) in out.iter().enumerate() {
            let voice = sample - ramp(-1.0, first + offset as u64);
            let expected = match (released + offset).checked_sub(latency) {
                None => VOICE_TALK,
                Some(frame) => {
                    let k = ((frame + 1) as f32 / fade as f32).min(1.0);
                    VOICE_TALK * (1.0 - k) + VOICE_B * k * k
                }
            };
            assert!(
                (voice - expected).abs() < 5e-4,
                "{} frames after release: {voice} != {expected}",
                released + offset,
            );
        }
        released += BLOCK;
    }
    rig.expect_playing(-1.0, VOICE_B);
}

#[test]
fn live_only_the_latest_cue_and_its_backing_apply() {
    let mut rig = Rig::new();
    rig.mic_on();
    let first = prepared(&rig.a, 1);
    let second = prepared(&rig.b, 2);
    let third = prepared(&rig.a, 3);
    for song in [first, second, third] {
        rig.handle.submit(LiveCommand::Cue(song)).unwrap();
    }
    // Play while the backing is still being prepared is not remembered.
    rig.submit(LiveCommand::Play);
    assert_level(&rig.run(SETTLE), VOICE_A);
    let status = rig.status();
    assert_eq!((status.song, status.generation), (Some(rig.a.song.id()), 3));
    assert_eq!(status.state, LivePlayback::Empty);

    let stale = backing(&rig.b);
    rig.submit(LiveCommand::AttachBacking {
        generation: 2,
        backing: stale,
    });
    assert_level(&rig.run(SETTLE), VOICE_A);
    assert_eq!(rig.status().state, LivePlayback::Empty);

    let current = backing(&rig.a);
    rig.submit(LiveCommand::AttachBacking {
        generation: 3,
        backing: current,
    });
    assert_level(&rig.run(SETTLE), VOICE_A);
    assert_eq!(rig.status().state, LivePlayback::Ready);
}

#[test]
fn live_stop_cancels_a_queued_play() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    rig.handle.submit(LiveCommand::Play).unwrap();
    rig.handle.submit(LiveCommand::Stop).unwrap();
    rig.device.pump();
    assert_level(&rig.run(SETTLE), VOICE_A);
    assert_eq!(rig.status().state, LivePlayback::Ready);
}

#[test]
fn live_full_queue_still_takes_stop_and_mic_off() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let mut accepted = 0;
    while rig.handle.submit(LiveCommand::Pause).is_ok() {
        accepted += 1;
        assert!(accepted <= 64, "the command queue is unbounded");
    }
    rig.handle.submit(LiveCommand::Stop).unwrap();
    rig.handle.submit(LiveCommand::SetMic(None)).unwrap();
    rig.mic = None;
    rig.device.pump();
    assert_level(&rig.run(SETTLE), 0.0);
    let status = rig.status();
    assert!(!status.mic_on);
    assert_eq!(status.position_frames, 0);
}

#[test]
fn live_a_cue_is_reported_before_any_device_opens() {
    let mut rig = Rig::new();
    let (outputs, inputs) = (rig.device.output_starts(), rig.device.input_starts());
    rig.cue(false, 1);
    let status = rig.status();
    assert_eq!((status.song, status.generation), (Some(rig.a.song.id()), 1));
    assert_eq!(
        (status.state, status.duration_frames),
        (LivePlayback::Ready, SONG_FRAMES)
    );
    assert!(status.output.is_none());

    rig.cue(true, 2);
    let status = rig.status();
    assert_eq!((status.song, status.generation), (Some(rig.b.song.id()), 2));
    assert_eq!(status.state, LivePlayback::Ready);

    rig.submit(LiveCommand::Seek(time(9_600)));
    let status = rig.status();
    assert_eq!(
        (status.state, status.position_frames),
        (LivePlayback::Paused, 9_600)
    );
    rig.submit(LiveCommand::Stop);
    assert_eq!(rig.status().position_frames, 0);

    rig.handle.set_talk(true);
    rig.device.pump();
    assert!(rig.status().talk);
    rig.handle.set_talk(false);
    rig.device.pump();
    let status = rig.status();
    assert!(!status.talk && !status.talk_held);

    rig.submit(LiveCommand::ClearSong);
    let status = rig.status();
    assert_eq!((status.song, status.state), (None, LivePlayback::Empty));
    assert_eq!(rig.device.output_starts(), outputs);
    assert_eq!(rig.device.input_starts(), inputs);
}

#[test]
fn live_a_cue_must_be_newer_than_the_last() {
    let mut rig = Rig::new();
    rig.cue(false, 2);
    for generation in [2, 1] {
        let song = prepared(&rig.b, generation);
        assert!(rig.handle.submit(LiveCommand::Cue(song)).is_err());
    }
    rig.device.pump();
    let status = rig.status();
    assert_eq!((status.song, status.generation), (Some(rig.a.song.id()), 2));
}

#[test]
fn live_levels_cross_to_the_control_thread_unchanged() {
    let cell = MixCell::default();
    let mut seen = 0;
    assert_eq!(cell.read(&mut seen), None);
    let mut mix = LiveMix {
        generation: 7,
        mic_db: -3.0,
        mic_muted: true,
        backing_db: -6.0,
        backing_muted: false,
        reverb_send_db: -12.0,
        delay_send_db: -18.0,
        bypass: 0b1010_0001,
        fx: false,
        click: true,
        // No field at its default, so a dropped or crossed word shows.
        pitch: PitchSettings {
            enabled: true,
            scale: PitchScale::Manual {
                root: 11,
                scale: ScaleKind::MelodicMinor,
            },
            include: 0b0000_0000_0010,
            remove: 0b0000_0001_0000,
            bypass: 0b1000_0000_0000,
            range: PitchRange::High,
            tracking: 91,
            reference_tenths_hz: 4421,
            retune_ms: 399,
            amount: 73,
            flex: 61,
            humanize: 47,
            preserve_formants: false,
            throat_percent: 123,
            natural_vibrato: -87,
            ignore_vibrato: false,
            vibrato: Vibrato {
                shape: VibratoShape::Square,
                rate_tenths_hz: 117,
                delay_ms: 1999,
                onset_ms: 1234,
                variation: 99,
                pitch_cents: 98,
                amplitude_percent: 49,
                formant_percent: 19,
            },
        },
    };
    for _ in 0..3 {
        cell.write(&mix);
        assert_eq!(cell.read(&mut seen), Some(mix));
        assert_eq!(cell.read(&mut seen), None);
        mix.mic_muted = !mix.mic_muted;
        mix.backing_muted = !mix.backing_muted;
        mix.fx = !mix.fx;
        mix.click = !mix.click;
        mix.pitch = if mix.pitch.enabled {
            PitchSettings {
                scale: PitchScale::Chromatic,
                ..PitchSettings::default()
            }
        } else {
            PitchSettings {
                enabled: true,
                natural_vibrato: 100,
                ..PitchSettings::default()
            }
        };
    }
}

#[test]
fn live_a_full_queue_keeps_a_cue_and_its_levels_together() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    for _ in 1..LIVE_COMMANDS {
        rig.handle.submit(LiveCommand::Pause).unwrap();
    }
    let song = prepared(&rig.b, 2);
    let old = song.mix();
    let mix = LiveMix {
        mic_db: -20.0,
        ..old
    };
    rig.handle.submit(LiveCommand::Cue(song)).unwrap();
    // The queue is now full: the levels still arrive, and a late change for the old cue
    // does not displace them.
    assert!(rig.handle.submit(LiveCommand::Play).is_err());
    rig.handle.submit(LiveCommand::Mix(mix)).unwrap();
    rig.handle
        .submit(LiveCommand::Mix(LiveMix {
            generation: 1,
            ..old
        }))
        .unwrap();
    let refused = prepared(&rig.a, 3);
    assert!(rig.handle.submit(LiveCommand::Cue(refused)).is_err());
    rig.device.pump();
    assert_level(&rig.run(SETTLE), MIC / 10.0);
    assert_eq!(rig.status().song, Some(rig.b.song.id()));

    // A refused Cue does not use up its generation.
    rig.cue(false, 3);
    assert_level(&rig.run(SETTLE), VOICE_A);
}

#[test]
fn live_stop_cancels_a_play_waiting_for_the_callback() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.run(SETTLE);
    // As many as the callback queue holds, so the Play has to wait behind them.
    for _ in 0..LIVE_COMMANDS {
        rig.handle.submit(LiveCommand::Pause).unwrap();
    }
    rig.device.pump();
    rig.submit(LiveCommand::Play);
    rig.handle.submit(LiveCommand::Stop).unwrap();
    for _ in 0..SETTLE {
        assert_level(&rig.step(), VOICE_A);
    }
    let status = rig.status();
    assert_eq!(
        (status.state, status.position_frames),
        (LivePlayback::Ready, 0)
    );
}

#[test]
fn live_pause_seek_stop_and_loop_move_only_the_backing() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    rig.submit(LiveCommand::Pause);
    assert_level(&rig.run(SETTLE), VOICE_A);
    let paused = rig.status();
    assert_eq!(paused.state, LivePlayback::Paused);
    assert!(paused.position_frames > 0);
    rig.run(SETTLE);
    assert_eq!(rig.status().position_frames, paused.position_frames);

    rig.submit(LiveCommand::Seek(time(24_000)));
    rig.run(SETTLE);
    assert_eq!(rig.status().position_frames, 24_000);
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    assert!(rig.expect_playing(1.0, VOICE_A) > 24_000);

    rig.submit(LiveCommand::Stop);
    assert_level(&rig.run(SETTLE), VOICE_A);
    assert_eq!(rig.status().position_frames, 0);

    // 4800 frames is the shortest repeat.
    rig.submit(LiveCommand::Seek(time(9_600)));
    rig.submit(LiveCommand::Loop(Some(time(9_600)..time(14_400))));
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    for _ in 0..200 {
        let out = rig.step();
        for sample in out {
            let backing = sample - VOICE_A;
            assert!(
                (ramp(1.0, 9_600) - 2e-4..ramp(1.0, 14_400) + 2e-4).contains(&backing),
                "left the repeat: {backing}"
            );
        }
    }
    assert_eq!(rig.status().state, LivePlayback::Playing);
}

#[test]
fn live_mic_off_and_an_unavailable_input_leave_the_backing() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    rig.device.set_input_open_failure(true);
    rig.mic_on();
    rig.run(SETTLE);
    rig.expect_playing(1.0, 0.0);
    let status = rig.status();
    assert!(!status.mic_on);
    assert!(status.input_error.is_some());

    rig.device.set_input_open_failure(false);
    rig.mic_on();
    rig.run(SETTLE);
    rig.expect_playing(1.0, VOICE_A);
    rig.submit(LiveCommand::SetMic(None));
    rig.mic = None;
    // Talk does not reopen what was turned off.
    rig.handle.set_talk(true);
    rig.run(SETTLE);
    rig.expect_playing(1.0, 0.0);
    assert!(!rig.status().mic_on);
}

#[test]
fn live_master_limiter_holds_the_ceiling_and_drops_non_finite_input() {
    let mut rig = Rig::new();
    rig.handle.set_talk(true);
    rig.mic_on();
    rig.run(SETTLE);
    for level in [8.0, f32::INFINITY, f32::NAN, -8.0, MIC] {
        rig.mic = Some(level);
        for _ in 0..SETTLE {
            for sample in rig.step() {
                assert!(sample.is_finite() && sample.abs() <= CEILING, "{sample}");
            }
        }
    }
}

#[test]
fn live_panic_silences_at_once_and_resume_stays_silent() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    // A command still in flight must not survive the Panic.
    rig.handle.submit(LiveCommand::Play).unwrap();
    rig.engine.panic_output();
    assert_level(&rig.step(), 0.0);
    assert!(!rig.handle.is_alive());
    assert!(rig.handle.submit(LiveCommand::Play).is_err());

    rig.engine.resume_output();
    rig.device.pump();
    assert_level(&rig.run(SETTLE), 0.0);
    assert!(!rig.handle.is_alive());

    rig.engine.leave_live();
    rig.device.pump();
    let inputs = rig.device.input_starts();
    let output = output_choice(&mut rig.engine, BufferChoice::Fixed(BLOCK as u32));
    rig.handle = rig.engine.enter_live(output, talk()).unwrap();
    rig.mic = None;
    rig.device.pump();
    rig.cue(false, 2);
    assert_level(&rig.run(SETTLE), 0.0);
    assert_eq!(rig.device.input_starts(), inputs);
}

#[test]
fn live_output_loss_ends_the_session() {
    let mut rig = Rig::new();
    rig.cue(false, 1);
    rig.mic_on();
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    let outputs = rig.device.output_starts();
    rig.device.disconnect_output();
    rig.device.pump();
    assert!(!rig.handle.is_alive());
    assert_level(&rig.run(SETTLE), 0.0);
    assert_eq!(rig.device.output_starts(), outputs);
    assert!(rig.status().error.is_some());
}

#[test]
fn live_owns_the_output_until_left() {
    let mut rig = Rig::new();
    let project = Session::empty();
    assert!(rig.engine.set_project(&project).is_err());
    assert!(rig.engine.play().is_err());
    let output = output_choice(&mut rig.engine, BufferChoice::Fixed(BLOCK as u32));
    assert!(rig.engine.enter_live(output, talk()).is_err());

    rig.cue(false, 1);
    rig.submit(LiveCommand::Play);
    rig.run(SETTLE);
    rig.engine.leave_live();
    rig.device.pump();
    assert!(!rig.handle.is_alive());
    assert_level(&rig.run(SETTLE), 0.0);
    assert!(rig.engine.poll().live.is_none());
    rig.engine.set_project(&project).unwrap();
}

#[test]
fn live_refuses_panic_and_an_open_ended_buffer() {
    let (mut engine, _device) = AudioEngine::with_manual_output(RATE).unwrap();
    let output = output_choice(&mut engine, BufferChoice::Default);
    assert!(engine.enter_live(output, talk()).is_err());
    let output = output_choice(&mut engine, BufferChoice::Fixed(BLOCK as u32));
    engine.panic_output();
    assert!(engine.enter_live(output, talk()).is_err());
}
