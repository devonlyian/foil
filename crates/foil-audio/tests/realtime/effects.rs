//! Built-in effects run inside the audio callback and follow edits without a new graph.

use std::{f32::consts::TAU, path::Path, sync::Arc};

use foil_audio::{
    AudioEngine, EffectMonitor, ExportDepth, ExportJob, ExportSettings, ManualOutput, probe_wav,
};
use foil_dsp::wav::{SampleFormat, WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, Command, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::{BuiltInEffect, EffectParameter},
        routing::{RoutingEdit, RoutingOp},
    },
    time::Time,
};

use super::{RATE, callback, time};

const OUTPUT_GAIN: u64 = 0;
/// Band 1.
const STATE: u64 = 32;
const SHAPE: u64 = 33;
const FREQUENCY: u64 = 34;
const GAIN: u64 = 35;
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
    let samples: Vec<[f32; 2]> = (0..frames).map(|frame| [tone(frame); 2]).collect();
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
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![probe_wav(path).unwrap()],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session.execute(Command::SetTempo(120)).unwrap();
    let track = session.clips()[0].channel();
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let device = session.channel(track).unwrap().inserts()[0];
    (session, track, device)
}

fn set(session: &mut Session, device: DeviceId, values: &[(u64, f32)]) {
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
    let DeviceId::Plugin(id) = device else {
        panic!("an inserted effect has a plug-in device ID");
    };
    let output = parameter(OUTPUT_GAIN);
    let param = Param::Effect {
        device: id,
        parameter: output,
    };
    let edit = AutomationEdit::plugin(
        session,
        param.curve(),
        Arc::new(output.description().unwrap()),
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
            assert_eq!(l, r);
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
        range: None,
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
