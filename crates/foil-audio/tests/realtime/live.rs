//! The Live callbacks, through the public API: selection, Talk, the end of a song, another
//! selection and Panic, without heap traffic on either callback. The built-in pitch corrector is
//! driven through voiced, unvoiced, modulated, bypassed, reset and replaced racks.

use std::{fs::File, path::Path};

use foil_audio::{
    AudioEngine, BufferChoice, InputChoice, InputRoute, ManualOutput, OutputChoice,
    live::{
        LiveCommand, LiveHandle, LiveMix, LivePlayback, PitchStatus, PreparedSong, PreparedTalk,
        prepare_backing,
    },
    plugin::Cancellation,
};
use foil_project::session::live::{
    Analysis, LiveMedia, LiveSong, MediaDigest, MediaKind, PitchEngine, PitchScale, PitchSettings,
    TalkPreset, VibratoShape, VocalPreset,
};

use super::{RATE, measure, ns};

const BLOCK: usize = 128;
const SONG_FRAMES: u64 = 24_000;

/// A prepared song over a constant backing with the default preset and the given corrector.
fn cue(
    directory: &Path,
    level: f32,
    generation: u64,
    pitch: PitchEngine,
) -> (Box<PreparedSong>, LiveSong) {
    let path = directory.join(format!("{generation}.wav"));
    let mut writer = foil_dsp::wav::WavWriter::new(
        File::create(&path).unwrap(),
        foil_dsp::wav::WavSpec {
            sample_rate_hz: RATE,
            sample_format: foil_dsp::wav::SampleFormat::Float32,
            frame_count: SONG_FRAMES,
        },
    )
    .unwrap();
    writer
        .write_frames(&vec![[level; 2]; SONG_FRAMES as usize])
        .unwrap();
    writer.finish().unwrap();
    // Prepared audio is shared by digest, so each content has its own.
    let media = LiveMedia::new(
        MediaDigest([generation as u8 + 0x40; 32]),
        MediaKind::Wav,
        RATE,
        SONG_FRAMES,
        Analysis::default(),
    )
    .unwrap();
    let song = LiveSong::new("Song", media).unwrap();
    let preset = song.preset().clone().with_pitch(pitch).unwrap();
    let song = song.with_preset(preset);
    let cancel = Cancellation::default();
    let mut prepared =
        PreparedSong::prepare(&song, generation, RATE, BLOCK, true, &[], &cancel).unwrap();
    let backing = prepare_backing(File::open(&path).unwrap(), &song, RATE, &|| false).unwrap();
    prepared.set_backing(backing).unwrap();
    (Box::new(prepared), song)
}

/// Runs `blocks` measured callbacks and returns the last output, with the workers in between.
#[track_caller]
fn run(device: &mut ManualOutput, clock: &mut u64, blocks: usize) -> [f32; BLOCK * 2] {
    sing(device, clock, blocks, |_| 0.2)
}

/// [`run`] with the microphone signal given by device frame.
#[track_caller]
fn sing(
    device: &mut ManualOutput,
    clock: &mut u64,
    blocks: usize,
    mut voice: impl FnMut(u64) -> f32,
) -> [f32; BLOCK * 2] {
    let mut input = [0.0; BLOCK];
    let mut out = [0.0; BLOCK * 2];
    for _ in 0..blocks {
        for (frame, sample) in (*clock..).zip(&mut input) {
            *sample = voice(frame);
        }
        let at = ns(*clock);
        measure("live input", BLOCK, || device.capture_at(&input, 1, at));
        measure("live output", BLOCK, || device.render_at(&mut out, 2, at));
        *clock += BLOCK as u64;
        device.pump();
        device.pump_effects();
    }
    out
}

/// Live with a selected song and an open mono microphone, primed for measured callbacks.
fn open(
    first: Box<PreparedSong>,
) -> (
    AudioEngine,
    ManualOutput,
    LiveHandle,
    (InputChoice, InputRoute),
    u64,
) {
    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    let cancel = Cancellation::default();
    let preset = VocalPreset::Talk(TalkPreset::default());
    let talk = PreparedTalk::prepare(&preset, RATE, BLOCK, true, &cancel).unwrap();
    let output = OutputChoice {
        id: engine.poll().catalog.devices[0].id.clone(),
        rate_hz: RATE,
        buffer: BufferChoice::Fixed(BLOCK as u32),
    };
    let mut handle = engine.enter_live(output, talk).unwrap();
    handle.submit(LiveCommand::Cue(first)).unwrap();
    let input = engine.poll().input_catalog.devices[0].id.clone();
    let choice = InputChoice::new(input, 1, BufferChoice::Fixed(BLOCK as u32));
    let mic = (choice, InputRoute::Mono(0));
    handle
        .submit(LiveCommand::SetMic(Some(mic.clone())))
        .unwrap();
    device.pump();
    let clock = 1024;
    for behind in [256, 128] {
        device.capture_at(&[0.2; BLOCK], 1, ns(clock - behind));
    }
    (engine, device, handle, mic, clock)
}

#[test]
fn live_callbacks_do_not_allocate_reallocate_or_free() {
    let directory = tempfile::tempdir().unwrap();
    let (first, first_song) = cue(directory.path(), 0.25, 1, PitchEngine::None);
    let (mut engine, mut device, mut handle, _, mut clock) = open(first);

    // Install the rack and backing, then start.
    run(&mut device, &mut clock, 16);
    handle
        .submit(LiveCommand::Soundcheck(Some(
            foil_audio::live::CheckLength::Quick,
        )))
        .unwrap();
    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    let status = engine.poll().live.unwrap();
    assert_eq!(status.song, Some(first_song.id()));
    assert!(status.health.check.unwrap().running());
    assert!(status.measured_latency.is_some());
    assert_eq!(status.state, LivePlayback::Playing);

    for on in [true, false] {
        handle.set_talk(on);
        run(&mut device, &mut clock, 16);
    }
    // The end of the song recycles every page.
    run(&mut device, &mut clock, SONG_FRAMES as usize / BLOCK + 16);
    assert_eq!(engine.poll().live.unwrap().state, LivePlayback::Ready);

    // A replacement while playing retires the old rack and deck.
    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    let (second, second_song) = cue(directory.path(), -0.25, 2, PitchEngine::None);
    handle.submit(LiveCommand::Cue(second)).unwrap();
    device.pump();
    run(&mut device, &mut clock, 32);
    let status = engine.poll().live.unwrap();
    assert_eq!(status.song, Some(second_song.id()));
    assert_eq!(status.state, LivePlayback::Ready);

    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    run(&mut device, &mut clock, 16);
    handle.submit(LiveCommand::Stop).unwrap();
    run(&mut device, &mut clock, 16);
    handle.submit(LiveCommand::SetMic(None)).unwrap();
    run(&mut device, &mut clock, 16);

    engine.panic_output();
    assert!(
        run(&mut device, &mut clock, 1)
            .iter()
            .all(|&sample| sample == 0.0)
    );
}

/// A sung tone with harmonics, 39 cents flat of A4, so hard chromatic correction has work.
fn voiced(frame: u64) -> f32 {
    let phase = frame as f32 * std::f32::consts::TAU * 430.0 / RATE as f32;
    0.2 * phase.sin() + 0.1 * (2.0 * phase).sin() + 0.05 * (3.0 * phase).sin()
}

/// Deterministic broadband noise, standing in for breath and consonants.
fn unvoiced(frame: u64) -> f32 {
    let mut x = (frame as u32).wrapping_mul(0x9e37_79b9) ^ 0x5bf0_3635;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    (x as f32 / u32::MAX as f32 - 0.5) * 0.3
}

#[track_caller]
fn recall(device: &mut ManualOutput, handle: &mut LiveHandle, mix: LiveMix) {
    handle.submit(LiveCommand::Mix(mix)).unwrap();
    device.pump();
}

fn mix_of(song: &LiveSong, generation: u64, pitch: PitchSettings) -> LiveMix {
    let preset = song.preset();
    let scene = preset.scene(preset.initial_scene()).unwrap();
    let mut mix = LiveMix::scene(generation, preset, scene);
    mix.pitch = pitch;
    mix
}

#[test]
fn live_pitch_callbacks_do_not_allocate_reallocate_or_free() {
    let directory = tempfile::tempdir().unwrap();
    let (first, first_song) = cue(directory.path(), 0.25, 1, PitchEngine::BuiltIn);
    let (mut engine, mut device, mut handle, mic, mut clock) = open(first);
    run(&mut device, &mut clock, 16);

    let mut hard = PitchSettings {
        enabled: true,
        scale: PitchScale::Chromatic,
        ..PitchSettings::default()
    }
    .sound(true);
    recall(&mut device, &mut handle, mix_of(&first_song, 1, hard));
    sing(&mut device, &mut clock, 96, voiced);
    let status = engine.poll().live.unwrap().pitch;
    assert!(matches!(status, PitchStatus::Correcting(_)), "{status:?}");

    sing(&mut device, &mut clock, 32, unvoiced);
    assert_eq!(engine.poll().live.unwrap().pitch, PitchStatus::Tracking);
    sing(&mut device, &mut clock, 32, |_| 0.0);

    // Every generated waveform, with and without formant preservation.
    hard.vibrato.delay_ms = 0;
    hard.vibrato.onset_ms = 0;
    hard.vibrato.variation = 100;
    hard.vibrato.pitch_cents = 100;
    hard.vibrato.amplitude_percent = 50;
    hard.vibrato.formant_percent = 20;
    hard.natural_vibrato = 100;
    for (shape, preserve_formants, throat_percent) in [
        (VibratoShape::Sine, true, 125),
        (VibratoShape::Saw, true, 80),
        (VibratoShape::Square, false, 100),
    ] {
        hard.vibrato.shape = shape;
        hard.preserve_formants = preserve_formants;
        hard.throat_percent = throat_percent;
        recall(&mut device, &mut handle, mix_of(&first_song, 1, hard));
        sing(&mut device, &mut clock, 48, voiced);
    }

    // Bypass, a missing song key, effects off and back.
    let mut off = hard;
    off.enabled = false;
    recall(&mut device, &mut handle, mix_of(&first_song, 1, off));
    sing(&mut device, &mut clock, 16, voiced);
    assert_eq!(engine.poll().live.unwrap().pitch, PitchStatus::Bypassed);
    let mut unknown = hard;
    unknown.scale = PitchScale::FollowSong;
    recall(&mut device, &mut handle, mix_of(&first_song, 1, unknown));
    sing(&mut device, &mut clock, 16, voiced);
    assert_eq!(engine.poll().live.unwrap().pitch, PitchStatus::NoKey);
    let mut dry = mix_of(&first_song, 1, hard);
    dry.fx = false;
    recall(&mut device, &mut handle, dry);
    sing(&mut device, &mut clock, 16, voiced);
    recall(&mut device, &mut handle, mix_of(&first_song, 1, hard));
    sing(&mut device, &mut clock, 32, voiced);

    // Talk and a microphone restart both reset the corrector's history.
    for on in [true, false] {
        handle.set_talk(on);
        sing(&mut device, &mut clock, 48, voiced);
    }
    handle.submit(LiveCommand::SetMic(None)).unwrap();
    handle.submit(LiveCommand::SetMic(Some(mic))).unwrap();
    device.pump();
    sing(&mut device, &mut clock, 48, voiced);

    // Replace a correcting rack with another one, then with one without a corrector.
    handle.submit(LiveCommand::Play).unwrap();
    device.pump();
    sing(&mut device, &mut clock, 16, voiced);
    let (second, second_song) = cue(directory.path(), -0.25, 2, PitchEngine::BuiltIn);
    handle.submit(LiveCommand::Cue(second)).unwrap();
    device.pump();
    sing(&mut device, &mut clock, 32, voiced);
    recall(&mut device, &mut handle, mix_of(&second_song, 2, hard));
    sing(&mut device, &mut clock, 64, voiced);
    let status = engine.poll().live.unwrap();
    assert_eq!(status.song, Some(second_song.id()));
    assert!(
        matches!(status.pitch, PitchStatus::Correcting(_)),
        "{:?}",
        status.pitch
    );
    let (third, _) = cue(directory.path(), 0.25, 3, PitchEngine::None);
    handle.submit(LiveCommand::Cue(third)).unwrap();
    device.pump();
    sing(&mut device, &mut clock, 32, voiced);
    assert_eq!(engine.poll().live.unwrap().pitch, PitchStatus::Off);

    engine.panic_output();
    assert!(
        sing(&mut device, &mut clock, 1, voiced)
            .iter()
            .all(|&sample| sample == 0.0)
    );
}
