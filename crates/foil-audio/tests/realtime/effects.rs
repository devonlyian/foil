//! Built-in effects run inside the audio callback and follow edits without a new graph.

use std::{f32::consts::TAU, path::Path, sync::Arc};

use foil_audio::{
    AudioEngine, EffectMonitor, ExportDepth, ExportJob, ExportRange, ExportSettings, ManualOutput,
    probe_wav,
};
use foil_dsp::{
    equalizer::linear_latency,
    loudness::LoudnessMeter,
    wav::{SampleFormat, WavReader, WavSpec, WavWriter},
};
use foil_project::{
    session::{
        ChannelId, Command, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::{BuiltInEffect, EffectParameter},
        routing::{RoutingEdit, RoutingOp},
        timing::{AudioTempo, FileTiming, TimingChange, TimingEdit},
    },
    time::{TempoMap, TempoPoint, TempoRate, Time, Transition},
};

use super::round_trip::export;
use super::stems::{add_return, kick};
use super::{RATE, callback, time};

pub(super) const OUTPUT_GAIN: u64 = 0;
pub(super) const PHASE: u64 = 1;
/// Band 1.
pub(super) const STATE: u64 = 32;
const SHAPE: u64 = 33;
pub(super) const FREQUENCY: u64 = 34;
pub(super) const GAIN: u64 = 35;
pub(super) const Q: u64 = 36;
pub(super) const RANGE: u64 = 39;
pub(super) const DYNAMIC_THRESHOLD: u64 = 40;
const ATTACK: u64 = 41;
const DYNAMIC_RELEASE: u64 = 42;
/// One period of the 50 Hz test tone.
const PERIOD: usize = 960;
const AMPLITUDE: f32 = 0.1;
/// +12 dB as a factor.
const BOOST: f32 = 3.981_072;

fn parameter(address: u64) -> EffectParameter {
    BuiltInEffect::Equalizer.parameter(address).unwrap()
}

fn tone(frame: usize) -> f32 {
    AMPLITUDE * (TAU * (frame % PERIOD) as f32 / PERIOD as f32).sin()
}

/// A session playing `frames` of the tone on one track with a flat EQ.
fn equalized(path: &Path, frames: usize) -> (Session, ChannelId, DeviceId) {
    inserted(path, frames, tone, BuiltInEffect::Equalizer)
}

/// A session playing `frames` of `signal` on one track through `effect` at its defaults.
fn inserted(
    path: &Path,
    frames: usize,
    signal: fn(usize) -> f32,
    effect: BuiltInEffect,
) -> (Session, ChannelId, DeviceId) {
    let mut session = Session::empty();
    import(&mut session, path, frames, signal);
    session.execute(Command::SetTempo(120)).unwrap();
    let track = session.clips()[0].channel();
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: effect.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let device = session.channel(track).unwrap().inserts()[0];
    (session, track, device)
}

/// Writes `signal` to `path` and imports it on a new track at the start of the song.
pub(super) fn import(session: &mut Session, path: &Path, frames: usize, signal: fn(usize) -> f32) {
    let samples: Vec<[f32; 2]> = (0..frames).map(|frame| [signal(frame); 2]).collect();
    let mut writer = WavWriter::new(
        std::fs::File::create(path).unwrap(),
        WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: frames as u64,
        },
    )
    .unwrap();
    writer.write_frames(&samples).unwrap();
    drop(writer.finish().unwrap());
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![probe_wav(path).unwrap()],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
}

pub(super) fn set(session: &mut Session, device: DeviceId, values: &[(u64, f32)]) {
    session
        .execute(Command::SetEffect {
            device,
            values: values
                .iter()
                .map(|&(address, value)| (parameter(address), value))
                .collect(),
        })
        .unwrap();
}

/// Edits the curve of the output gain.
fn curve(session: &mut Session, device: DeviceId, op: AutomationOp) {
    curve_of(session, device, OUTPUT_GAIN, op);
}

fn curve_of(session: &mut Session, device: DeviceId, address: u64, op: AutomationOp) {
    let DeviceId::Plugin(id) = device else {
        panic!("an inserted effect has a plug-in device ID");
    };
    let automated = parameter(address);
    let param = Param::Effect {
        device: id,
        parameter: automated,
    };
    let edit = AutomationEdit::plugin(
        session,
        param.curve(),
        Arc::new(automated.description().unwrap()),
        op,
    );
    session.execute(Command::Automation(edit)).unwrap();
}

fn point(pulse: u64, db: f32) -> AutomationPoint {
    // Curves are normalized over the output gain's -24..24 dB.
    AutomationPoint::new(pulse, (db + 24.) / 48., Interpolation::Linear)
}

fn pump(device: &mut ManualOutput) {
    while device.pump() {}
}

/// Renders `frames` in `block`-frame callbacks and returns the left channel. It never pumps, so
/// nothing but the callback itself can apply a change.
#[track_caller]
fn render(device: &mut ManualOutput, frames: usize, block: usize) -> Vec<f32> {
    let mut out = vec![0.; block * 2];
    let mut left = Vec::with_capacity(frames + block);
    while left.len() < frames {
        callback(device, &mut out, 2);
        for &[l, r] in out.as_chunks::<2>().0 {
            // The packed stereo FFT rounds its real and imaginary lanes independently.
            assert!((l - r).abs() <= 1e-6, "stereo mismatch: {l}, {r}");
            left.push(l);
        }
    }
    left
}

/// The peak of one period, after any 5 ms ramp has ended.
#[track_caller]
fn settled_peak(device: &mut ManualOutput, block: usize) -> f32 {
    render(device, 1_200, block);
    let peak = render(device, PERIOD, block)
        .into_iter()
        .fold(0., |peak: f32, sample| peak.max(sample.abs()));
    pump(device);
    peak
}

#[track_caller]
fn assert_peak(actual: f32, expected: f32, step: &str) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "{step}: peak {actual}, expected {expected}"
    );
}

fn looped(session: &Session) -> (AudioEngine, ManualOutput) {
    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(session).unwrap();
    engine.set_loop(Some(Time::ZERO..time(48_000))).unwrap();
    engine.play().unwrap();
    pump(&mut device);
    (engine, device)
}

#[test]
fn playback_and_export_hear_the_same_equalizer_at_any_callback_size() {
    const FRAMES: usize = 16_384;
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, eq) = equalized(&directory.path().join("source.wav"), FRAMES);
    // A low shelf, then an output gain curve that moves for the first quarter second.
    set(
        &mut session,
        eq,
        &[(STATE, 1.), (SHAPE, 1.), (FREQUENCY, 500.), (GAIN, 12.)],
    );
    curve(&mut session, eq, AutomationOp::Insert(point(0, -6.)));
    curve(&mut session, eq, AutomationOp::Insert(point(480, 6.)));

    let path = directory.path().join("export.wav");
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::SONG,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    ExportJob::prepare(&session, &settings)
        .unwrap()
        .start(&path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    let mut exported = vec![0.; FRAMES * 2];
    let mut reader = WavReader::open(&path).unwrap();
    assert_eq!(reader.read_at(0, &mut exported).unwrap(), FRAMES);
    assert!(
        exported
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .any(|(frame, &[left, _])| (left - tone(frame)).abs() > 0.1),
        "the export is not equalized"
    );

    for block in [64, 256] {
        let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
        engine.set_project(&session).unwrap();
        engine.play().unwrap();
        pump(&mut device);
        let mut out = vec![0.; block * 2];
        for (chunk, expected) in exported.chunks(block * 2).enumerate() {
            callback(&mut device, &mut out, 2);
            for (sample, (&played, &written)) in out.iter().zip(expected).enumerate() {
                assert!(
                    (played - written).abs() <= 1e-6,
                    "{block}-frame callbacks, frame {}: {played} played, {written} exported",
                    chunk * block + sample / 2
                );
            }
            pump(&mut device);
        }
    }
}

#[test]
fn effect_edits_reach_the_running_graph_without_allocating() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, track, eq) = equalized(&directory.path().join("source.wav"), 48_000);
    let (mut engine, mut device) = looped(&session);
    for block in [64, 256] {
        let before = engine.poll();
        assert_peak(settled_peak(&mut device, block), AMPLITUDE, "flat");

        set(&mut session, eq, &[(OUTPUT_GAIN, 12.)]);
        engine.sync_mix(&session, None).unwrap();
        let boosted = AMPLITUDE * BOOST;
        assert_peak(settled_peak(&mut device, block), boosted, "value");

        let preview = [(parameter(OUTPUT_GAIN), -12.)];
        engine.preview_effect(&session, eq, Some(&preview)).unwrap();
        assert_peak(
            settled_peak(&mut device, block),
            AMPLITUDE / BOOST,
            "preview",
        );
        engine.preview_effect(&session, eq, None).unwrap();
        assert_peak(
            settled_peak(&mut device, block),
            boosted,
            "preview restored",
        );

        curve(&mut session, eq, AutomationOp::Insert(point(0, -6.)));
        engine.sync_mix(&session, None).unwrap();
        assert_peak(settled_peak(&mut device, block), 0.050_119, "curve added");
        // Replacing the table releases the one the callback was reading.
        curve(
            &mut session,
            eq,
            AutomationOp::Replace {
                pulse: 0,
                point: point(0, 6.),
            },
        );
        engine.sync_mix(&session, None).unwrap();
        assert_peak(
            settled_peak(&mut device, block),
            0.199_526,
            "curve replaced",
        );
        curve(&mut session, eq, AutomationOp::SetEnabled(false));
        engine.sync_mix(&session, None).unwrap();
        assert_peak(settled_peak(&mut device, block), boosted, "curve disabled");

        for (expected, step) in [(AMPLITUDE, "bypassed"), (boosted, "enabled")] {
            session.execute(Command::Bypass(track, eq)).unwrap();
            engine.sync_mix(&session, None).unwrap();
            assert_peak(settled_peak(&mut device, block), expected, step);
        }

        let after = engine.poll();
        assert_eq!(after.effects_latency_frames, before.effects_latency_frames);
        assert_eq!(after.epoch, before.epoch);
        assert_eq!(after.dropouts, before.dropouts);
        assert_eq!(device.output_starts(), 1);
        curve(&mut session, eq, AutomationOp::Remove { pulse: 0 });
        set(&mut session, eq, &[(OUTPUT_GAIN, 0.)]);
        engine.sync_mix(&session, None).unwrap();
    }
}

#[test]
fn bypassing_an_effect_crossfades_without_a_jump() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, track, eq) = equalized(&directory.path().join("source.wav"), 48_000);
    set(&mut session, eq, &[(OUTPUT_GAIN, 12.)]);
    let (mut engine, mut device) = looped(&session);
    let mut heard = render(&mut device, PERIOD, 64);

    // Switch at a crest, where the two paths are furthest apart.
    for (crest, after) in [
        (AMPLITUDE * BOOST, AMPLITUDE),
        (AMPLITUDE, AMPLITUDE * BOOST),
    ] {
        while heard.last().unwrap().abs() < crest * 0.99 {
            heard.extend(render(&mut device, 1, 1));
        }
        session.execute(Command::Bypass(track, eq)).unwrap();
        engine.sync_mix(&session, None).unwrap();
        heard.extend(render(&mut device, 1_200, 64));
        let tail = render(&mut device, PERIOD, 64);
        assert_peak(
            tail.iter()
                .fold(0., |peak: f32, sample| peak.max(sample.abs())),
            after,
            "after the switch",
        );
        heard.extend(tail);
        pump(&mut device);
    }

    for (frame, pair) in heard.windows(2).enumerate() {
        assert!(
            (pair[1] - pair[0]).abs() < 0.02,
            "jump at frame {}: {} to {}",
            frame + 1,
            pair[0],
            pair[1]
        );
    }
}

#[test]
fn undo_while_stopped_is_heard_from_the_next_play() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, eq) = equalized(&directory.path().join("source.wav"), 48_000);
    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    set(&mut session, eq, &[(OUTPUT_GAIN, 12.)]);
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut device);
    assert_peak(
        settled_peak(&mut device, 256),
        AMPLITUDE * BOOST,
        "before undo",
    );

    engine.stop();
    render(&mut device, 256, 256);
    session.execute(Command::Undo).unwrap();
    engine.sync_mix(&session, None).unwrap();
    engine.seek(Time::ZERO);
    engine.play().unwrap();
    pump(&mut device);
    // No ramp from the undone value: the first frame is already flat.
    for (frame, sample) in render(&mut device, PERIOD, 64).into_iter().enumerate() {
        assert!(
            (sample - tone(frame)).abs() <= 1e-6,
            "frame {frame}: {sample}, expected {}",
            tone(frame)
        );
    }
}

/// The latest period before and after the monitored effect.
#[track_caller]
fn tapped(monitor: &EffectMonitor) -> [Vec<[f32; 2]>; 2] {
    let mut input = vec![[0.; 2]; PERIOD];
    let mut output = vec![[0.; 2]; PERIOD];
    assert_eq!(monitor.input(&mut input), PERIOD);
    assert_eq!(monitor.output(&mut output), PERIOD);
    [input, output]
}

/// The taps hold one unbroken period of the tone at `peak`, the +12 dB of the effect applied to it,
/// and exactly what was just played.
#[track_caller]
fn assert_tapped(monitor: &EffectMonitor, played: &[f32], peak: f32, step: &str) {
    let [input, output] = tapped(monitor);
    let actual = input
        .iter()
        .fold(0., |peak: f32, &[left, _]| peak.max(left.abs()));
    assert_peak(actual, peak, step);
    for pair in input.windows(2) {
        assert!(
            (pair[1][0] - pair[0][0]).abs() < 0.001,
            "{step}: the input tap is not chronological"
        );
    }
    let played = &played[played.len() - PERIOD..];
    for ((&before, &after), &sample) in input.iter().zip(&output).zip(played) {
        assert_eq!(after, [sample; 2], "{step}: the output tap");
        assert!(
            (before[0] * BOOST - after[0]).abs() < 1e-4 && before[0] == before[1],
            "{step}: {before:?} in, {after:?} out"
        );
    }
}

#[test]
fn an_effect_monitor_follows_its_effect_only_while_enabled() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, track, eq) = equalized(&directory.path().join("source.wav"), 48_000);
    set(&mut session, eq, &[(OUTPUT_GAIN, 12.)]);
    let (mut engine, mut device) = looped(&session);

    let monitor = engine.monitor_effect(eq, true).unwrap();
    assert!(monitor.enabled());
    pump(&mut device);
    let played = render(&mut device, 2_400, 64);
    assert_tapped(&monitor, &played, AMPLITUDE, "enabled");

    engine.monitor_effect(eq, false).unwrap();
    assert!(!monitor.enabled());
    pump(&mut device);
    let held = tapped(&monitor);
    // A third of a period, so any further write would change what the taps hold.
    render(&mut device, PERIOD / 3, 64);
    assert_eq!(tapped(&monitor), held, "written while disabled");

    engine.monitor_effect(eq, true).unwrap();
    assert!(monitor.enabled());
    pump(&mut device);
    let played = render(&mut device, 2_400, 256);
    assert_tapped(&monitor, &played, AMPLITUDE, "enabled again");

    // Another effect ahead of it replaces the graph and moves the monitored one to a new slot.
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let ahead = session.channel(track).unwrap().inserts()[0];
    set(&mut session, ahead, &[(OUTPUT_GAIN, -6.)]);
    engine.apply_arrangement(&session, None).unwrap();
    // A seamless switch preserves up to eight queued 2048-frame pages.
    for _ in 0..8 {
        pump(&mut device);
        render(&mut device, 2048, 64);
    }
    pump(&mut device);
    let played = render(&mut device, 2_400, 64);
    assert_tapped(&monitor, &played, AMPLITUDE * 0.501_187, "new layout");
}

/// A bell on the tone whose -20 dBFS level is 12 dB over its threshold, so it moves by half that,
/// 6 dB, towards its range. The long release keeps the detector on the crests of the 50 Hz tone.
fn dynamic_bell(path: &Path, gain_db: f32, range_db: f32) -> (Session, DeviceId) {
    let (mut session, _, eq) = equalized(path, 48_000);
    set(
        &mut session,
        eq,
        &[
            (STATE, 1.),
            (FREQUENCY, 50.),
            (GAIN, gain_db),
            (RANGE, range_db),
            (DYNAMIC_THRESHOLD, -32.),
            (ATTACK, 0.1),
            (DYNAMIC_RELEASE, 1_000.),
        ],
    );
    (session, eq)
}

/// Once settled, band 1 has moved by `movement_db` and the tone is heard `gain_db` louder.
#[track_caller]
fn assert_band(
    device: &mut ManualOutput,
    monitor: &EffectMonitor,
    block: usize,
    movement_db: f32,
    gain_db: f32,
    step: &str,
) {
    render(device, 9_600, block);
    let peak = settled_peak(device, block);
    let heard = 20. * (peak / AMPLITUDE).log10();
    assert!(
        (heard - gain_db).abs() < 0.3,
        "{step}, {block}-frame callbacks: {heard} dB heard, expected {gain_db}"
    );
    let movements = monitor.band_movements();
    assert!(
        (movements[0] - movement_db).abs() < 0.3,
        "{step}, {block}-frame callbacks: moved {} dB, expected {movement_db}",
        movements[0]
    );
    assert_eq!(movements[1..], [0.; 23], "{step}: unused bands moved");
}

#[test]
fn a_dynamic_band_meters_how_far_it_moves() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, eq) = dynamic_bell(&directory.path().join("source.wav"), 0., -12.);
    let (mut engine, mut device) = looped(&session);
    let monitor = engine.monitor_effect(eq, true).unwrap();
    pump(&mut device);
    assert_band(&mut device, &monitor, 64, -6., -6., "cutting");

    set(&mut session, eq, &[(RANGE, 12.)]);
    engine.sync_mix(&session, None).unwrap();
    assert_band(&mut device, &monitor, 256, 6., 6., "boosting");

    // A range smaller than what the level asks for limits the movement.
    set(&mut session, eq, &[(RANGE, -3.)]);
    engine.sync_mix(&session, None).unwrap();
    assert_band(&mut device, &monitor, 64, -3., -3., "limited by the range");

    set(&mut session, eq, &[(DYNAMIC_THRESHOLD, 0.)]);
    engine.sync_mix(&session, None).unwrap();
    assert_band(&mut device, &monitor, 256, 0., 0., "below the threshold");
}

#[test]
fn automating_the_range_to_zero_restores_the_static_band_without_allocating() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, eq) = dynamic_bell(&directory.path().join("source.wav"), 6., -12.);
    let (mut engine, mut device) = looped(&session);
    let monitor = engine.monitor_effect(eq, true).unwrap();
    pump(&mut device);
    // Curves are normalized over the range's -30..30 dB.
    let range = |db: f32| AutomationPoint::new(0, (db + 30.) / 60., Interpolation::Linear);
    let replace = |db: f32| AutomationOp::Replace {
        pulse: 0,
        point: range(db),
    };

    // `render` fails on any allocation in the callbacks that pick up these changes.
    for block in [64, 256] {
        let before = engine.poll();
        assert_band(&mut device, &monitor, block, -6., 0., "without a curve");
        for (op, movement_db, gain_db, step) in [
            (AutomationOp::Insert(range(0.)), 0., 6., "curve at zero"),
            (replace(12.), 6., 12., "curve raised"),
            (replace(0.), 0., 6., "curve back at zero"),
            (AutomationOp::SetEnabled(false), -6., 0., "curve disabled"),
            (AutomationOp::SetEnabled(true), 0., 6., "curve enabled"),
            (AutomationOp::Remove { pulse: 0 }, -6., 0., "curve removed"),
        ] {
            curve_of(&mut session, eq, RANGE, op);
            engine.sync_mix(&session, None).unwrap();
            assert_band(&mut device, &monitor, block, movement_db, gain_db, step);
        }
        let after = engine.poll();
        assert_eq!(after.epoch, before.epoch);
        assert_eq!(after.dropouts, before.dropouts);
    }
}

/// Compressor parameter addresses.
pub(super) const THRESHOLD: u64 = 0;
pub(super) const RATIO: u64 = 1;
pub(super) const RELEASE: u64 = 3;
pub(super) const KNEE: u64 = 4;
const MAKEUP: u64 = 5;
const MIX: u64 = 6;
/// -6.02 dBFS.
const LOUD: f32 = 0.5;

/// A 50 Hz square wave: its level never changes, so a peak detector settles exactly on it.
fn square(frame: usize) -> f32 {
    if frame % PERIOD < PERIOD / 2 {
        LOUD
    } else {
        -LOUD
    }
}

pub(super) fn compress(session: &mut Session, device: DeviceId, values: &[(u64, f32)]) {
    session
        .execute(Command::SetEffect {
            device,
            values: values
                .iter()
                .map(|&(address, value)| {
                    let parameter = BuiltInEffect::Compressor.parameter(address).unwrap();
                    (parameter, value)
                })
                .collect(),
        })
        .unwrap();
}

#[test]
fn a_compressor_settles_on_its_curve_and_meters_what_it_takes_away() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, device_id) = inserted(
        &directory.path().join("source.wav"),
        48_000,
        square,
        BuiltInEffect::Compressor,
    );
    // The shortest release, so the detector also settles quickly after the reduction shrinks.
    compress(
        &mut session,
        device_id,
        &[
            (THRESHOLD, -18.),
            (RATIO, 4.),
            (KNEE, 0.),
            (MAKEUP, 3.),
            (RELEASE, 5.),
        ],
    );
    let (mut engine, mut device) = looped(&session);
    let monitor = engine.monitor_effect(device_id, true).unwrap();
    pump(&mut device);

    // (-6.02 dB - -18 dB) * (1 - 1/4)
    let expected = 8.985;
    for block in [64, 256] {
        render(&mut device, 9_600, block);
        monitor.take_reduction_db();
        monitor.take_input_peak();
        let peak = render(&mut device, PERIOD, block)
            .into_iter()
            .fold(0., |peak: f32, sample| peak.max(sample.abs()));
        pump(&mut device);
        let heard = 20. * (LOUD / peak).log10() + 3.;
        assert!(
            (heard - expected).abs() < 0.1,
            "{block}-frame callbacks: {heard} dB of reduction heard, expected {expected}"
        );
        let metered = monitor.take_reduction_db();
        assert!(
            (metered - heard).abs() < 0.1,
            "{block}-frame callbacks: {metered} dB metered, {heard} dB heard"
        );
        assert_peak(monitor.take_input_peak(), LOUD, "input peak");
        // Nothing has played since the meters were read.
        assert_eq!(monitor.take_reduction_db(), 0.);
        assert_eq!(monitor.take_input_peak(), 0.);
    }
}

#[test]
fn a_compressor_at_no_mix_or_unit_ratio_leaves_the_signal_alone() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, device_id) = inserted(
        &directory.path().join("source.wav"),
        48_000,
        square,
        BuiltInEffect::Compressor,
    );
    compress(
        &mut session,
        device_id,
        &[
            (THRESHOLD, -40.),
            (RATIO, 20.),
            (MAKEUP, 12.),
            (MIX, 0.),
            (RELEASE, 5.),
        ],
    );
    let (mut engine, mut device) = looped(&session);
    let dry = |heard: Vec<f32>, step: &str| {
        for sample in heard {
            assert!((sample.abs() - LOUD).abs() <= 1e-6, "{step}: {sample}");
        }
    };
    render(&mut device, 9_600, 64);
    dry(render(&mut device, PERIOD, 64), "mix 0 %");
    pump(&mut device);

    compress(
        &mut session,
        device_id,
        &[(RATIO, 1.), (MAKEUP, 0.), (MIX, 100.)],
    );
    engine.sync_mix(&session, None).unwrap();
    render(&mut device, 9_600, 256);
    dry(render(&mut device, PERIOD, 256), "ratio 1:1");
}

/// The limiter's lookahead and interpolator delay at 48 kHz.
const LIMITER_LATENCY: u64 = 107;
/// +12 dB of limiter gain, which leaves the tone below the ceiling.
const PUSH: f32 = 12.;

fn limit(session: &mut Session, device: DeviceId, gain_db: f32) {
    let gain = BuiltInEffect::Limiter.parameter(0).unwrap();
    session
        .execute(Command::SetEffect {
            device,
            values: vec![(gain, gain_db)],
        })
        .unwrap();
}

/// The tone through `effect` beside an inverted copy on a track without effects. Their sum is
/// silence exactly as long as the two stay aligned and the effect leaves the level alone.
fn beside_inverse(
    directory: &Path,
    frames: usize,
    effect: BuiltInEffect,
) -> (Session, ChannelId, DeviceId) {
    let (mut session, track, device) =
        inserted(&directory.join("source.wav"), frames, tone, effect);
    import(
        &mut session,
        &directory.join("inverse.wav"),
        frames,
        |frame| -tone(frame),
    );
    (session, track, device)
}

/// Exports `session` and checks that playback, `latency` frames late, hears the same samples at
/// any callback size. Returns the export and the loudest sample heard ahead of it.
#[track_caller]
pub(super) fn assert_live_matches_export(
    session: &Session,
    path: &Path,
    latency: u64,
) -> (Vec<f32>, f32) {
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::SONG,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    ExportJob::prepare(session, &settings)
        .unwrap()
        .start(path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    let frames = foil_dsp::wav::probe(path).unwrap().frame_count as usize;
    let mut reader = WavReader::open(path).unwrap();
    let mut exported = vec![0.; frames * 2];
    assert_eq!(reader.read_at(0, &mut exported).unwrap(), frames);

    let mut early = 0_f32;
    for block in [64, 256] {
        let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
        engine.set_project(session).unwrap();
        engine.play().unwrap();
        pump(&mut device);
        // Playback starts with the effect's latency, which the export leaves out.
        let delay = latency as usize * 2;
        let mut out = vec![0.; block * 2];
        let mut heard = Vec::new();
        while heard.len() < delay + exported.len() {
            callback(&mut device, &mut out, 2);
            heard.extend_from_slice(&out);
            pump(&mut device);
        }
        let (ahead, heard) = heard.split_at(delay);
        early = ahead
            .iter()
            .fold(early, |peak, sample| peak.max(sample.abs()));
        for (sample, (&played, &written)) in heard.iter().zip(&exported).enumerate() {
            assert!(
                (played - written).abs() <= 1e-6,
                "{block}-frame callbacks, frame {}: {played} played, {written} exported",
                sample / 2
            );
        }
        assert_eq!(engine.poll().effects_latency_frames, latency);
    }
    (exported, early)
}

/// Both channels of `exported` hold the tone times `factor`.
#[track_caller]
fn assert_scaled(exported: &[f32], factor: f32) {
    for (frame, &[left, right]) in exported.as_chunks::<2>().0.iter().enumerate() {
        let expected = factor * tone(frame);
        assert!(
            (left - expected).abs() <= 1e-5 && (right - expected).abs() <= 1e-5,
            "frame {frame}: {left} exported, expected {expected}"
        );
    }
}

#[test]
fn a_limiter_stays_aligned_with_a_parallel_track_live_and_exported() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, limiter) =
        beside_inverse(directory.path(), 16_384, BuiltInEffect::Limiter);

    // The second gain drives the tone well over the ceiling.
    for gain_db in [PUSH, 24.] {
        limit(&mut session, limiter, gain_db);
        let path = directory.path().join(format!("export-{gain_db}.wav"));
        let (exported, early) = assert_live_matches_export(&session, &path, LIMITER_LATENCY);
        assert_eq!(early, 0., "{gain_db} dB: early audio");
        if gain_db == PUSH {
            assert_scaled(&exported, 10f32.powf(PUSH / 20.) - 1.);
        }
    }
}

#[test]
fn a_linear_phase_equalizer_stays_aligned_with_a_parallel_track_live_and_exported() {
    const FRAMES: usize = 48_000;
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, eq) = beside_inverse(directory.path(), FRAMES, BuiltInEffect::Equalizer);
    let latency = linear_latency(RATE) as u64;
    set(&mut session, eq, &[(PHASE, 1.), (OUTPUT_GAIN, 12.)]);
    let path = directory.path().join("flat.wav");
    let (exported, early) = assert_live_matches_export(&session, &path, latency);
    assert!(early <= 1e-5, "early audio: {early}");
    assert_scaled(&exported, BOOST - 1.);

    // Remove the output boost: device output clips at unity but float WAV does not.
    set(
        &mut session,
        eq,
        &[
            (OUTPUT_GAIN, 0.),
            (STATE, 1.),
            (SHAPE, 1.),
            (FREQUENCY, 500.),
            (GAIN, 12.),
        ],
    );
    let path = directory.path().join("shelf.wav");
    let (exported, _) = assert_live_matches_export(&session, &path, latency);
    // Away from both ends, where the filter has the whole tone around it.
    let middle = 16_384..32_768;
    for (frame, &[left, _]) in middle.clone().zip(&exported.as_chunks::<2>().0[middle]) {
        let expected = (BOOST - 1.) * tone(frame);
        assert!(
            (left - expected).abs() <= 0.002,
            "frame {frame}: {left} exported, expected {expected}"
        );
    }
}

/// Bypasses and enables `device` beside the inverted tone while it plays. Enabled, what is left of
/// the two tracks is the tone times `factor`; bypassed, nothing, both `latency` frames late.
#[track_caller]
fn assert_bypass_keeps_latency(
    session: &mut Session,
    track: ChannelId,
    effect: DeviceId,
    latency: u64,
    factor: f32,
) {
    let (mut engine, mut device) = looped(session);
    let before = engine.poll();
    assert_eq!(before.effects_latency_frames, latency);

    let mut frame = render(&mut device, latency as usize, 64).len();
    pump(&mut device);
    // What is left of the two tracks once a change has settled, against the song position.
    let mut hear = |device: &mut ManualOutput, factor: f32, block: usize, step: &str| {
        frame += render(device, 1_200, block).len();
        for sample in render(device, PERIOD, block) {
            let expected = factor * tone(frame - latency as usize);
            assert!(
                (sample - expected).abs() <= 1e-5,
                "{step}, {block}-frame callbacks, frame {frame}: {sample}, expected {expected}"
            );
            frame += 1;
        }
        pump(device);
    };
    for block in [64, 256] {
        hear(&mut device, factor, block, "enabled");
        session.execute(Command::Bypass(track, effect)).unwrap();
        engine.sync_mix(session, None).unwrap();
        hear(&mut device, 0., block, "bypassed");
        session.execute(Command::Bypass(track, effect)).unwrap();
        engine.sync_mix(session, None).unwrap();
        hear(&mut device, factor, block, "enabled again");
    }

    let after = engine.poll();
    assert_eq!(after.effects_latency_frames, latency);
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

#[test]
fn a_bypassed_limiter_keeps_its_latency_without_rebuilding_or_allocating() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, track, limiter) =
        beside_inverse(directory.path(), 48_000, BuiltInEffect::Limiter);
    limit(&mut session, limiter, PUSH);
    let factor = 10f32.powf(PUSH / 20.) - 1.;
    assert_bypass_keeps_latency(&mut session, track, limiter, LIMITER_LATENCY, factor);
}

#[test]
fn a_bypassed_linear_phase_equalizer_keeps_its_latency() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, track, eq) =
        beside_inverse(directory.path(), 48_000, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(PHASE, 1.), (OUTPUT_GAIN, 12.)]);
    let latency = linear_latency(RATE) as u64;
    assert_bypass_keeps_latency(&mut session, track, eq, latency, BOOST - 1.);
}

/// Full-scale uniform noise, the same on every run (SplitMix64 of the frame).
fn white_noise(frame: usize) -> f32 {
    let mut bits = (frame as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    bits ^= bits >> 31;
    (bits >> 40) as f32 / (1_u32 << 23) as f32 - 1.
}

/// 64-frame full-band noise bursts, far enough apart for the limiter to start recovering.
fn noise_bursts(frame: usize) -> f32 {
    if frame % 1_000 < 64 {
        white_noise(frame)
    } else {
        0.
    }
}

/// Bursts of a full-scale tone at Nyquist that repeat one sample halfway through, reversing its
/// phase: content that reaches far between the samples.
fn nyquist_phase_slips(frame: usize) -> f32 {
    let position = frame % 1_000;
    if position >= 64 {
        0.
    } else if (position + usize::from(position >= 32)).is_multiple_of(2) {
        1.
    } else {
        -1.
    }
}

/// The reading of the export meter, which does not share the limiter's interpolator.
fn true_peak_dbtp(samples: &[f32]) -> f64 {
    let mut meter = LoudnessMeter::new(RATE).unwrap();
    meter.add_frames(samples).unwrap();
    meter.finish().unwrap().true_peak_dbtp()
}

/// A long sinc at half-sample positions catches the crest of an alternating
/// burst that both short meters under-read. The fixture channels are identical.
fn midpoint_peak_db(samples: &[f32]) -> f64 {
    const HALF: usize = 128;
    let kernel: [f64; HALF] = std::array::from_fn(|index| {
        let x = std::f64::consts::PI * (index as f64 + 0.5);
        (0.5 + 0.5 * (x / HALF as f64).cos()) * x.sin() / x
    });
    let mut padded = vec![0.; HALF - 1];
    padded.extend(samples.iter().step_by(2).copied().map(f64::from));
    padded.resize(padded.len() + HALF, 0.);
    let mut peak = 0_f64;
    for window in padded.windows(2 * HALF) {
        let value: f64 = kernel
            .iter()
            .enumerate()
            .map(|(i, c)| c * (window[HALF - 1 - i] + window[HALF + i]))
            .sum();
        peak = peak.max(value.abs());
    }
    20. * peak.log10()
}

#[test]
fn a_limiter_holds_the_true_peak_of_content_next_to_nyquist() {
    const FRAMES: usize = 48_000;
    /// The default ceiling.
    const CEILING_DBTP: f64 = -1.;
    // The last figure is how far under the ceiling the peak may end up: holding it must not come
    // from turning everything down.
    let signals = [
        ("white noise", white_noise as fn(usize) -> f32, 1.),
        ("noise bursts", noise_bursts, 1.),
        ("Nyquist phase slips", nyquist_phase_slips, 3.),
    ];
    for (name, signal, headroom) in signals {
        let directory = tempfile::tempdir().unwrap();
        let (mut session, _, limiter) = inserted(
            &directory.path().join("source.wav"),
            FRAMES,
            signal,
            BuiltInEffect::Limiter,
        );
        limit(&mut session, limiter, PUSH);

        // Also checks that the device plays the exported samples, 107 frames late, without
        // allocating in any callback.
        let path = directory.path().join("export.wav");
        let (exported, early) = assert_live_matches_export(&session, &path, LIMITER_LATENCY);
        assert_eq!(early, 0., "{name}: early audio");
        let sample_peak = exported.iter().fold(0_f32, |peak, s| peak.max(s.abs()));
        assert!(
            f64::from(sample_peak) <= 10_f64.powf(CEILING_DBTP / 20.) + 1e-6,
            "{name}: sample peak {sample_peak}"
        );
        let exported_dbtp = true_peak_dbtp(&exported);
        assert!(
            exported_dbtp <= CEILING_DBTP,
            "{name}: exported true peak {exported_dbtp} dBTP"
        );
        let midpoint = midpoint_peak_db(&exported);
        assert!(
            midpoint <= CEILING_DBTP,
            "{name}: {midpoint} dBTP between samples"
        );
        let highest = midpoint.max(exported_dbtp);
        assert!(
            highest >= CEILING_DBTP - headroom,
            "{name}: turned down to {highest} dBTP"
        );

        let (mut engine, mut device) = looped(&session);
        let monitor = engine.monitor_effect(limiter, true).unwrap();
        pump(&mut device);
        play_on(&mut device, FRAMES, 256);
        let metered = 20. * f64::from(monitor.take_output_peak()).log10();
        assert!(
            metered.is_finite() && metered <= CEILING_DBTP,
            "{name}: device meter reads {metered} dBTP"
        );
    }
}

const STANDARD: f32 = 0.;
const HIGH_QUALITY: f32 = 1.;

fn set_quality(session: &mut Session, device: DeviceId, quality: f32) {
    let parameter = BuiltInEffect::Limiter.parameter(3).unwrap();
    session
        .execute(Command::SetEffect {
            device,
            values: vec![(parameter, quality)],
        })
        .unwrap();
}

#[test]
fn a_limiter_quality_is_honored_live_exported_and_through_undo() {
    const FRAMES: usize = 48_000;
    let directory = tempfile::tempdir().unwrap();
    // Content next to Nyquist is where the two detectors read different peaks.
    let (mut session, _, limiter) = inserted(
        &directory.path().join("source.wav"),
        FRAMES,
        nyquist_phase_slips,
        BuiltInEffect::Limiter,
    );
    limit(&mut session, limiter, PUSH);

    // Each mode plays what it exports, at the same latency and without allocating.
    let export = |session: &Session, name: &str| {
        let path = directory.path().join(name);
        assert_live_matches_export(session, &path, LIMITER_LATENCY).0
    };
    let by_default = export(&session, "default.wav");
    set_quality(&mut session, limiter, STANDARD);
    let standard = export(&session, "standard.wav");
    set_quality(&mut session, limiter, HIGH_QUALITY);
    let high = export(&session, "high.wav");

    assert_eq!(by_default, high, "the default is High Quality");
    let apart = standard
        .iter()
        .zip(&high)
        .fold(0_f32, |apart, (a, b)| apart.max((a - b).abs()));
    assert!(apart > 0.01, "the modes differ by only {apart}");
    let ceiling = 10f32.powf(-1. / 20.) + 1e-6;
    assert!(standard.iter().all(|sample| sample.abs() <= ceiling));

    let (mut engine, mut device) = looped(&session);
    let before = engine.poll();
    let mut frames = play_on(&mut device, 4_096, 64).len();
    for (undo, expected, step) in [
        (false, &standard, "switched to Standard"),
        (true, &high, "undone to High Quality"),
    ] {
        if undo {
            session.execute(Command::Undo).unwrap();
        } else {
            set_quality(&mut session, limiter, STANDARD);
        }
        engine.sync_mix(&session, None).unwrap();
        pump(&mut device);
        // Past the eight queued pages of the graph being replaced.
        let heard = play_on(&mut device, 24_576, 256);
        let settled = heard.len() - 4_096;
        for (frame, &sample) in (frames + settled..).zip(&heard[settled..]) {
            // The bursts repeat every 1,000 frames; skip the export's first, unsettled ones.
            let position = 2_000 + (frame - LIMITER_LATENCY as usize) % 1_000;
            let written = expected[2 * position];
            assert!(
                (sample - written).abs() <= 1e-5,
                "{step}, frame {frame}: {sample} played, {written} exported"
            );
        }
        frames += heard.len();
        assert_eq!(engine.poll().effects_latency_frames, LIMITER_LATENCY);
    }

    let after = engine.poll();
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

#[test]
fn changing_master_limiter_quality_keeps_the_track_compressor_envelope() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, compressor) = inserted(
        &directory.path().join("source.wav"),
        48_000,
        |_| 0.5,
        BuiltInEffect::Compressor,
    );
    compress(&mut session, compressor, &[(THRESHOLD, -30.), (RATIO, 4.)]);
    let insert = RoutingOp::Insert {
        channel: ChannelId::Master,
        index: 0,
        unit: BuiltInEffect::Limiter.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let master = session.channel(ChannelId::Master).unwrap().inserts()[0];
    let (mut engine, mut output) = looped(&session);
    let warm = play_on(&mut output, 12_288, 128);
    let settled = *warm.last().unwrap();
    assert!((0.05..0.08).contains(&settled));
    for (quality, frames) in [
        (STANDARD, 64),
        (HIGH_QUALITY, 128),
        (STANDARD, 512),
        (HIGH_QUALITY, 24_576),
    ] {
        set_quality(&mut session, master, quality);
        engine.sync_mix(&session, None).unwrap();
        pump(&mut output);
        for _ in 0..frames / 64 {
            let block = render(&mut output, 64, 64);
            assert!(
                block.iter().all(|v| (v - settled).abs() < 1e-5),
                "{block:?}"
            );
            pump(&mut output);
        }
    }
    assert_eq!(engine.poll().dropouts, 0);
}

#[test]
fn switching_the_limiter_quality_while_playing_neither_gaps_nor_shifts_the_song() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, limiter) =
        beside_inverse(directory.path(), 48_000, BuiltInEffect::Limiter);
    limit(&mut session, limiter, PUSH);
    let (mut engine, mut device) = looped(&session);
    let before = engine.poll();
    let mut heard = play_on(&mut device, 4_096, 64);

    for (undo, block) in [(false, 64), (true, 256), (false, 256)] {
        if undo {
            session.execute(Command::Undo).unwrap();
        } else {
            set_quality(&mut session, limiter, STANDARD);
        }
        engine.sync_mix(&session, None).unwrap();
        pump(&mut device);
        heard.extend(play_on(&mut device, 24_576, block));
        assert_eq!(engine.poll().effects_latency_frames, LIMITER_LATENCY);
    }

    // The tone stays under the ceiling, so both modes pass it alike: any gap or shift breaks the
    // cancellation against the other track.
    let factor = 10f32.powf(PUSH / 20.) - 1.;
    for (frame, &sample) in heard.iter().enumerate().skip(LIMITER_LATENCY as usize) {
        let expected = factor * tone(frame - LIMITER_LATENCY as usize);
        assert!(
            (sample - expected).abs() <= 1e-5,
            "frame {frame}: {sample}, expected {expected}"
        );
    }
    let after = engine.poll();
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

#[test]
fn the_limiter_input_turns_the_playing_song_down_without_clicks() {
    const LEVEL: f32 = 0.5;
    let directory = tempfile::tempdir().unwrap();
    // A constant under the ceiling, so what plays is the input gain and any click shows.
    let (mut session, _, limiter) = inserted(
        &directory.path().join("source.wav"),
        48_000,
        |_| LEVEL,
        BuiltInEffect::Limiter,
    );
    let input = BuiltInEffect::Limiter.parameter(4).unwrap();
    let (mut engine, mut device) = looped(&session);
    let mut from = *play_on(&mut device, 12_288, 128).last().unwrap();
    assert_peak(from, LEVEL, "before any change");

    for (quality, block) in [(HIGH_QUALITY, 64), (STANDARD, 257)] {
        set_quality(&mut session, limiter, quality);
        engine.sync_mix(&session, None).unwrap();
        pump(&mut device);
        play_on(&mut device, 4_096, block);
        for db in [-24_f32, -6., 0., -24., 0.] {
            session
                .execute(Command::SetEffect {
                    device: limiter,
                    values: vec![(input, db)],
                })
                .unwrap();
            engine.sync_mix(&session, None).unwrap();
            pump(&mut device);
            let heard = play_on(&mut device, 8_192, block);
            let to = LEVEL * 10f32.powf(db / 20.);
            let step = format!("quality {quality}, input {db} dB");
            assert_peak(*heard.last().unwrap(), to, &step);
            // The ramp takes several control periods, none of them most of the way, and never
            // leaves the two levels it runs between.
            let jump = 0.4 * (to - from).abs();
            let range = from.min(to) - 1e-4..=from.max(to) + 1e-4;
            let mut last = from;
            for &sample in &heard {
                assert!(range.contains(&sample), "{step}: {sample}");
                assert!((sample - last).abs() <= jump, "{step}: {last} to {sample}");
                last = sample;
            }
            from = last;
        }
    }
    assert_eq!(engine.poll().dropouts, 0);
    assert_eq!(device.output_starts(), 1);
}

/// Renders at least `frames`, preparing more pages as they are used up.
#[track_caller]
fn play_on(device: &mut ManualOutput, frames: usize, block: usize) -> Vec<f32> {
    let mut heard = Vec::new();
    while heard.len() < frames {
        heard.extend(render(device, 2_048, block));
        pump(device);
    }
    heard
}

#[test]
fn switching_the_phase_while_playing_neither_gaps_nor_shifts_the_song() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, eq) = beside_inverse(directory.path(), 48_000, BuiltInEffect::Equalizer);
    set(&mut session, eq, &[(OUTPUT_GAIN, 12.)]);
    let (mut engine, mut device) = looped(&session);
    let before = engine.poll();
    let mut heard = play_on(&mut device, 4_096, 64);

    for (phase, latency, block) in [
        (1., linear_latency(RATE) as u64, 64),
        (0., 0, 256),
        (1., linear_latency(RATE) as u64, 256),
    ] {
        set(&mut session, eq, &[(PHASE, phase)]);
        engine.sync_mix(&session, None).unwrap();
        pump(&mut device);
        // Past the eight queued pages of the graph being replaced.
        heard.extend(play_on(&mut device, 24_576, block));
        assert_eq!(engine.poll().effects_latency_frames, latency);
    }

    // Both graphs hear the same song position at the same output frame.
    for (frame, &sample) in heard.iter().enumerate() {
        let expected = (BOOST - 1.) * tone(frame);
        assert!(
            (sample - expected).abs() <= 1e-5,
            "frame {frame}: {sample}, expected {expected}"
        );
    }
    let after = engine.poll();
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

#[test]
fn a_linear_phase_filter_updates_while_playing_without_allocating_or_jumping() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, eq) = equalized(&directory.path().join("source.wav"), 48_000);
    set(&mut session, eq, &[(PHASE, 1.)]);
    let (mut engine, mut device) = looped(&session);
    let latency = linear_latency(RATE);
    let before = engine.poll();
    let mut heard = play_on(&mut device, latency + 4_096, 64);

    let shelf = [(STATE, 1.), (SHAPE, 1.), (FREQUENCY, 500.), (GAIN, 12.)];
    // `render` fails on any allocation in the callbacks that build and fade in the new filter.
    for block in [64, 256] {
        for (values, again, gain) in [
            (&shelf[..], None, BOOST),
            // A second change arrives while the filter for the first is still being built.
            (&[(GAIN, -12.)][..], Some(6.), 1.995_262),
            (&[(STATE, 0.)][..], None, 1.),
        ] {
            set(&mut session, eq, values);
            engine.sync_mix(&session, None).unwrap();
            if let Some(gain_db) = again {
                heard.extend(render(&mut device, 512, block));
                set(&mut session, eq, &[(GAIN, gain_db)]);
                engine.sync_mix(&session, None).unwrap();
            }
            heard.extend(play_on(&mut device, 24_576, block));
            let settled = heard.len() - PERIOD;
            for (frame, &sample) in heard.iter().enumerate().skip(settled) {
                let expected = gain * tone(frame - latency);
                assert!(
                    (sample - expected).abs() <= 0.04 * gain * AMPLITUDE,
                    "gain {gain}, {block}-frame callbacks, frame {frame}: \
                     {sample}, expected {expected}"
                );
            }
        }
    }

    for (frame, pair) in heard.windows(2).enumerate() {
        assert!(
            (pair[1] - pair[0]).abs() < 0.02,
            "jump at frame {}: {} to {}",
            frame + 1,
            pair[0],
            pair[1]
        );
    }
    let after = engine.poll();
    assert_eq!(after.effects_latency_frames, latency as u64);
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

/// A quarter of the sample rate, 45 degrees off the samples: its true peak is [`LOUD`], 3 dB above
/// every sample.
fn between_samples(frame: usize) -> f32 {
    LOUD * (TAU * ((frame % 4) as f32 / 4. + 0.125)).sin()
}

#[track_caller]
fn assert_db(actual: f32, expected: f32, step: &str) {
    assert!(
        (actual - expected).abs() < 0.1,
        "{step}: {actual} dB, expected {expected} dB"
    );
}

#[test]
fn a_limiter_meters_true_peaks_and_what_it_takes_away() {
    let directory = tempfile::tempdir().unwrap();
    let (mut session, _, limiter) = inserted(
        &directory.path().join("source.wav"),
        48_000,
        between_samples,
        BuiltInEffect::Limiter,
    );
    let (mut engine, mut device) = looped(&session);
    let monitor = engine.monitor_effect(limiter, true).unwrap();
    pump(&mut device);
    let db = |peak: f32| 20. * peak.log10();

    // 0.1 dB under the default ceiling of -1 dBTP.
    let limited_db = -1.1;
    for (gain_db, output_db, reduction_db) in [
        (0., db(LOUD), 0.),
        (PUSH, limited_db, db(LOUD) + PUSH - limited_db),
    ] {
        limit(&mut session, limiter, gain_db);
        engine.sync_mix(&session, None).unwrap();
        for block in [64, 256] {
            render(&mut device, 9_600, block);
            monitor.take_reduction_db();
            monitor.take_input_peak();
            monitor.take_output_peak();
            let heard = render(&mut device, PERIOD, block)
                .into_iter()
                .fold(0., |peak: f32, sample| peak.max(sample.abs()));
            pump(&mut device);
            let step = format!("{gain_db} dB of gain, {block}-frame callbacks");
            assert_db(db(monitor.take_input_peak()), db(LOUD), &step);
            assert_db(db(monitor.take_output_peak()), output_db, &step);
            assert_db(monitor.take_reduction_db(), reduction_db, &step);
            // The samples themselves stay 3 dB under the true peak the meter reports.
            assert_db(db(heard), output_db - 3.01, &step);
            // Nothing has played since the meters were read.
            assert_eq!(monitor.take_input_peak(), 0.);
            assert_eq!(monitor.take_output_peak(), 0.);
            assert_eq!(monitor.take_reduction_db(), 0.);
        }
    }
}

const MINUS_3_DB: f32 = 0.707_946;
const MINUS_6_DB: f32 = 0.501_187;

/// The latest period of a channel, which has no input tap.
#[track_caller]
fn channel_tap(monitor: &EffectMonitor) -> Vec<[f32; 2]> {
    let mut output = vec![[0.; 2]; PERIOD];
    assert_eq!(monitor.input(&mut output), 0, "a channel fed the input tap");
    assert_eq!(monitor.output(&mut output), PERIOD);
    output
}

#[track_caller]
fn assert_tap_peak(tap: &[[f32; 2]], expected: f32, step: &str) {
    let peak = tap
        .iter()
        .flatten()
        .fold(0., |peak: f32, s| peak.max(s.abs()));
    assert!(
        (peak - expected).abs() < 1e-5,
        "{step}: peak {peak}, expected {expected}"
    );
}

/// The master tap is exactly what was played, and is the sum of `feeds` through the master fader.
#[track_caller]
fn assert_master_tap(master: &[[f32; 2]], feeds: &[&[[f32; 2]]], played: &[f32], step: &str) {
    let played = &played[played.len() - PERIOD..];
    for (frame, (&tap, &sample)) in master.iter().zip(played).enumerate() {
        let sum: f32 = feeds.iter().map(|feed| feed[frame][0]).sum();
        assert!(
            (tap[0] - sample).abs() <= 1e-6 && (tap[1] - sample).abs() <= 1e-6,
            "{step}, frame {frame}: tapped {tap:?}, played {sample}"
        );
        assert!(
            (sum * MINUS_6_DB - sample).abs() <= 1e-5,
            "{step}, frame {frame}: fed {sum}, played {sample}"
        );
    }
}

#[test]
fn channel_monitors_hear_after_the_fader_and_follow_their_channel() {
    let directory = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        &directory.path().join("source.wav"),
        48_000,
        tone,
    );
    session.execute(Command::SetTempo(120)).unwrap();
    let track = session.clips()[0].channel();
    let [first, second] = [(); 2].map(|()| {
        let add = RoutingOp::AddReturn {
            source: Some(track),
            unit: BuiltInEffect::Equalizer.unit(),
        };
        session
            .execute(Command::Routing(RoutingEdit::new(&session, add)))
            .unwrap();
        session
            .channels()
            .iter()
            .rfind(|channel| matches!(channel.id(), ChannelId::Fx(_)))
            .unwrap()
            .id()
    });
    for (param, db) in [
        (Param::Gain(track), -6.),
        (Param::Send(track, second), -6.),
        (Param::Gain(second), -3.),
        (Param::Gain(ChannelId::Master), -6.),
    ] {
        session.execute(Command::Set(param, db)).unwrap();
    }
    let at_track = AMPLITUDE * MINUS_6_DB;
    let at_second = at_track * MINUS_6_DB * MINUS_3_DB;
    let (mut engine, mut device) = looped(&session);
    let channels = [track, first, second, ChannelId::Master];
    let monitors = channels.map(|channel| engine.monitor_channel(channel, true).unwrap());
    let [on_track, on_first, on_second, on_master] = &monitors;
    pump(&mut device);
    let played = render(&mut device, 2_400, 64);
    let [dry, wet_first, wet_second, mix] = monitors.each_ref().map(|monitor| channel_tap(monitor));
    assert_tap_peak(&dry, at_track, "track");
    assert_tap_peak(&wet_first, at_track, "first return");
    assert_tap_peak(&wet_second, at_second, "second return");
    assert_master_tap(&mix, &[&dry, &wet_first, &wet_second], &played, "master");

    for channel in channels {
        engine.monitor_channel(channel, false).unwrap();
    }
    pump(&mut device);
    assert!(monitors.iter().all(|monitor| !monitor.enabled()));
    let held = monitors.each_ref().map(|monitor| channel_tap(monitor));
    // A third of a period, so any further write would change what the taps hold.
    render(&mut device, PERIOD / 3, 64);
    assert_eq!(
        monitors.each_ref().map(|monitor| channel_tap(monitor)),
        held,
        "written while disabled"
    );
    for channel in channels {
        engine.monitor_channel(channel, true).unwrap();
    }
    // Re-enabling starts a fresh capture. Keep its last period across removal.
    pump(&mut device);
    render(&mut device, PERIOD, 64);
    let removed = channel_tap(on_first);

    // Removing the first return replaces the graph and moves the second into its place.
    let remove = RoutingOp::RemoveReturn(first);
    session
        .execute(Command::Routing(RoutingEdit::new(&session, remove)))
        .unwrap();
    engine.apply_arrangement(&session, None).unwrap();
    // A seamless switch preserves up to eight queued 2048-frame pages.
    for _ in 0..8 {
        pump(&mut device);
        render(&mut device, 2048, 64);
    }
    pump(&mut device);
    assert!(!on_first.enabled());
    let played = render(&mut device, 2_400, 256);
    let [dry, wet_second, mix] =
        [on_track, on_second, on_master].map(|monitor| channel_tap(monitor));
    assert_tap_peak(&dry, at_track, "track after the switch");
    assert_tap_peak(&wet_second, at_second, "moved return");
    assert_master_tap(
        &mix,
        &[&dry, &wet_second],
        &played,
        "master after the switch",
    );
    // A third of a period again, in case the removed tap was still fed a periodic signal.
    render(&mut device, PERIOD / 3, 64);
    assert_eq!(
        channel_tap(on_first),
        removed,
        "a removed return was written"
    );
}

/// A return on the track that plays `kick`, and the return's first insert.
fn kick_through_return(directory: &Path, effect: BuiltInEffect) -> (Session, ChannelId, DeviceId) {
    let mut session = Session::empty();
    import(&mut session, &directory.join("source.wav"), 48_000, kick);
    session.execute(Command::SetTempo(120)).unwrap();
    let track = session.clips()[0].channel();
    let bus = add_return(&mut session, track, effect);
    let device = session.channel(bus).unwrap().inserts()[0];
    (session, bus, device)
}

/// Changes every one of `values`, then bypasses and enables the effect, while a loop plays.
#[track_caller]
fn assert_edits_do_not_interrupt(
    session: &mut Session,
    channel: ChannelId,
    effect: DeviceId,
    values: &[(EffectParameter, f32)],
) {
    let (mut engine, mut device) = looped(session);
    let before = engine.poll();
    let mut play = |engine: &mut AudioEngine, session: &Session| {
        engine.sync_mix(session, None).unwrap();
        let mut peak = 0_f32;
        for block in [64, 256] {
            let mut out = vec![0.; block * 2];
            for _ in 0..6_144 / block {
                callback(&mut device, &mut out, 2);
                pump(&mut device);
                peak = out.iter().fold(peak, |peak, sample| peak.max(sample.abs()));
            }
        }
        assert!((0.01..4.).contains(&peak), "peak {peak}");
    };
    play(&mut engine, session);
    for &change in values {
        session
            .execute(Command::SetEffect {
                device: effect,
                values: vec![change],
            })
            .unwrap();
        play(&mut engine, session);
    }
    for _ in 0..2 {
        session.execute(Command::Bypass(channel, effect)).unwrap();
        play(&mut engine, session);
    }
    let after = engine.poll();
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.dropouts, before.dropouts);
    assert_eq!(device.output_starts(), 1);
}

#[test]
fn a_reverb_return_plays_like_its_export() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, bus, reverb) = kick_through_return(directory, BuiltInEffect::Reverb);
    let (exported, _) = assert_live_matches_export(&session, &directory.join("export.wav"), 0);
    // The source is the same on both sides, so what differs between them is the reverb.
    assert!(
        exported
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[left, right]| (left - right).abs() > 0.01)
    );

    // Size, decay, pre-delay and mix.
    let values = [(0, 100.), (1, 8.), (2, 120.), (7, 60.)]
        .map(|(address, value)| (BuiltInEffect::Reverb.parameter(address).unwrap(), value));
    assert_edits_do_not_interrupt(&mut session, bus, reverb, &values);
}

#[test]
fn a_delay_return_plays_like_its_export() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, bus, delay) = kick_through_return(directory, BuiltInEffect::Delay);
    let change = |address, value| (BuiltInEffect::Delay.parameter(address).unwrap(), value);
    let ping_pong = Command::SetEffect {
        device: delay,
        values: vec![change(3, 1.)],
    };
    session.execute(ping_pong).unwrap();
    let (exported, _) = assert_live_matches_export(&session, &directory.join("export.wav"), 0);
    // The source is the same on both sides, so what differs between them is the delay.
    assert!(
        exported
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[left, right]| (left - right).abs() > 0.01)
    );

    // Note, time, feedback, mode and mix.
    let values = [(0, 8.), (0, 0.), (1, 120.), (2, 80.), (3, 0.), (6, 60.)]
        .map(|(address, value)| change(address, value));
    assert_edits_do_not_interrupt(&mut session, bus, delay, &values);
}

#[test]
fn gate_settings_change_while_playing_without_interrupting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.wav");
    let (mut session, track, gate) = inserted(&path, 48_000, square, BuiltInEffect::Gate);
    // Every setting but the look-ahead, which needs another graph.
    let values = (0..)
        .zip([-30., -60., 2., 100., 250., 80., 5_000.])
        .map(|(address, value)| (BuiltInEffect::Gate.parameter(address).unwrap(), value))
        .collect::<Vec<_>>();
    assert_edits_do_not_interrupt(&mut session, track, gate, &values);
}

#[test]
fn listening_plays_what_the_detector_hears_and_never_reaches_an_export() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, _, gate) = inserted(
        &directory.join("source.wav"),
        48_000,
        square,
        BuiltInEffect::Gate,
    );
    // A threshold that the signal does not reach, and the most range.
    let closed = [(0, 0.), (1, -72.)]
        .map(|(address, value)| (BuiltInEffect::Gate.parameter(address).unwrap(), value));
    session
        .execute(Command::SetEffect {
            device: gate,
            values: closed.into(),
        })
        .unwrap();
    let exported = export(&session, &directory.join("before.wav"));

    let (mut engine, mut device) = looped(&session);
    let monitor = engine.monitor_effect(gate, true).unwrap();
    pump(&mut device);
    let silent = |device: &mut ManualOutput, step: &str| {
        let peak = settled_peak(device, 64);
        assert!(peak < 0.001, "{step}: {peak}");
    };
    silent(&mut device, "closed");
    assert!((monitor.take_reduction_db() - 72.).abs() < 0.1);

    monitor.set_listening(true);
    // The change fades in over 5 ms.
    render(&mut device, 240, 64);
    for sample in render(&mut device, PERIOD, 64) {
        assert!((sample.abs() - LOUD).abs() <= 1e-6, "listening: {sample}");
    }
    pump(&mut device);
    assert_eq!(export(&session, &directory.join("during.wav")), exported);

    engine.monitor_effect(gate, false).unwrap();
    assert!(!monitor.listening());
    silent(&mut device, "after the window closed");
}

#[test]
fn a_de_esser_plays_like_its_export() {
    /// 6 kHz at -6 dBFS: one period is 8 frames.
    fn hiss(frame: usize) -> f32 {
        LOUD * (TAU * (frame % 8) as f32 / 8.).sin()
    }
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (mut session, track, de_esser) = inserted(
        &directory.join("source.wav"),
        48_000,
        hiss,
        BuiltInEffect::DeEsser,
    );
    let (exported, _) = assert_live_matches_export(&session, &directory.join("export.wav"), 0);
    let peak = exported[2 * 4_800..]
        .iter()
        .fold(0_f32, |peak, sample| peak.max(sample.abs()));
    assert!((peak - 0.129).abs() <= 0.01, "{peak}");

    // Frequency, threshold, range and shape.
    let values = (0..)
        .zip([8_000., -36., -6., 0.])
        .map(|(address, value)| (BuiltInEffect::DeEsser.parameter(address).unwrap(), value))
        .collect::<Vec<_>>();
    assert_edits_do_not_interrupt(&mut session, track, de_esser, &values);
}

#[test]
fn tempo_map_layered_playback_toggles_and_undoes_without_allocating() {
    const FRAMES: usize = 12_000;
    let directory = tempfile::tempdir().unwrap();
    let file = |name: &str, frames: usize, signal: fn(usize) -> f32| {
        let path = directory.path().join(name);
        import(&mut Session::empty(), &path, frames, signal);
        probe_wav(&path).unwrap()
    };
    let mut session = Session::empty();
    import(
        &mut session,
        &directory.path().join("bottom.wav"),
        FRAMES,
        |_| 0.1,
    );
    let track = session.clips()[0].channel();
    for (source, at) in [
        (file("middle.wav", 6_000, |_| 0.2), 1_000),
        (file("top.wav", 2_000, |_| 0.4), 3_000),
    ] {
        let batch = ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![source],
            time(at),
            Placement::Sequence {
                target: Some(track),
            },
        )
        .with_layers(true);
        session.execute(Command::Import(batch)).unwrap();
    }

    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    let mut check = |session: &Session, expected: [f32; 5], step: &str| {
        engine.set_project(session).unwrap();
        engine.seek(Time::ZERO);
        engine.play().unwrap();
        pump(&mut device);
        let played = render(&mut device, FRAMES, 63);
        // Sample inside each span, clear of any declick after the restart.
        for (frame, level) in [500, 2_047, 4_096, 6_000, 11_000].into_iter().zip(expected) {
            assert!(
                (played[frame] - level).abs() <= 1e-5,
                "{step}: frame {frame} is {}, expected {level}",
                played[frame]
            );
        }
        pump(&mut device);
    };
    let covering = [0.1, 0.2, 0.4, 0.2, 0.1];
    let summed = [0.1, 0.3, 0.7, 0.3, 0.1];
    check(&session, covering, "covering");
    let edit = TimingEdit::new(&session, TimingChange::PlayOverlaps(track, true)).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
    check(&session, summed, "overlaps on");
    session.execute(Command::Undo).unwrap();
    check(&session, covering, "undone");
}

fn tone_440(frame: usize) -> f32 {
    0.2 * (TAU * ((frame * 440) % RATE as usize) as f32 / RATE as f32).sin()
}

fn timing(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

fn step_tempo(session: &mut Session, first: f64, second: f64) {
    let point =
        |pulse, bpm| TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
    let map = TempoMap::new(
        vec![point(0, first), point(960, second)],
        session.tempo().meters().to_vec(),
    )
    .unwrap();
    timing(session, TimingChange::Map(map));
}

#[test]
fn tempo_map_stretched_overlaps_play_and_change_tempo_without_allocating() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tone.wav");
    let mut session = Session::empty();
    import(&mut session, &path, 96_000, tone_440);
    let track = session.clips()[0].channel();
    let batch = ImportBatch::new(
        session.origin(),
        session.revision(),
        vec![probe_wav(&path).unwrap()],
        time(24_000),
        Placement::Sequence {
            target: Some(track),
        },
    )
    .with_layers(true);
    session.execute(Command::Import(batch)).unwrap();
    let media = session.media_sources()[0].id();
    let file = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
    timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    timing(&mut session, TimingChange::File(media, Some(file)));
    timing(&mut session, TimingChange::PlayOverlaps(track, true));
    step_tempo(&mut session, 150., 90.);

    let (mut engine, mut device) = looped(&session);
    let before = engine.poll();
    let mut out = vec![0.; 4097 * 2];
    let mut play = |device: &mut ManualOutput| {
        let mut peak = 0_f32;
        for _ in 0..4 {
            for block in [1, 63, 128, 257, 4097] {
                let out = &mut out[..block * 2];
                callback(device, out, 2);
                pump(device);
                peak = out.iter().fold(peak, |peak, sample| peak.max(sample.abs()));
            }
        }
        assert!((0.1..1.).contains(&peak), "peak {peak}");
    };
    play(&mut device);
    step_tempo(&mut session, 100., 140.);
    engine
        .apply_arrangement(&session, Some(Time::ZERO..time(48_000)))
        .unwrap();
    // The callbacks cross the swap to the newly mapped pages.
    play(&mut device);
    let after = engine.poll();
    assert_eq!(after.dropouts, before.dropouts);
    assert!(after.last_error.is_none(), "{:?}", after.last_error);
    assert_eq!(device.output_starts(), 1);
}
