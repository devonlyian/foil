//! A song mixed only with the built-in effects, from import to export and back.

use std::{f64::consts::TAU, path::Path};

use foil_audio::{AudioEngine, ExportDepth, ExportJob, ExportSettings, probe_wav};
use foil_dsp::{
    loudness::LoudnessMeter,
    wav::{SampleFormat, WavReader, WavSpec, WavWriter},
};
use foil_project::{
    session::{
        ChannelId, Command, DeviceId, ImportBatch, Param, Placement, Session,
        automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
        effects::{BuiltInEffect, EffectParameter},
        routing::{RoutingEdit, RoutingOp},
        storage::{SaveTarget, read_project, save_project},
    },
    time::Time,
};

use super::{RATE, callback, time};

/// Four seconds of source.
const FRAMES: usize = 4 * RATE as usize;
/// The export stops short of the clip's end, so playback can run its latency past it.
const EXPORTED: usize = FRAMES - 4_800;
/// The limiter's latency at 48 kHz.
const LATENCY: usize = 107;
/// One 24-bit step.
const STEP: f32 = 1. / 8_388_608.;

/// Band 1: state, shape and frequency. Band 2 adds its gain.
const LOW_CUT: [u64; 3] = [32, 33, 34];
const BELL_STATE: u64 = 64;
const BELL_FREQUENCY: u64 = 66;
const BELL_GAIN: u64 = 67;

/// A second of quiet 40 Hz, then 3 kHz + 11.3 kHz bursts whose onsets outrun the compressor.
fn signal(frame: usize) -> f32 {
    let at = frame as f64 / f64::from(RATE);
    let sine = |hz: f64| (TAU * hz * at).sin();
    let value = if frame < RATE as usize {
        0.05 * sine(40.)
    } else if (frame / 4_800).is_multiple_of(2) {
        0.02 * sine(3_000.)
    } else {
        0.6 * sine(3_000.) + 0.3 * sine(11_300.)
    };
    value as f32
}

fn equalizer(address: u64) -> EffectParameter {
    BuiltInEffect::Equalizer.parameter(address).unwrap()
}

fn insert(session: &mut Session, channel: ChannelId, effect: BuiltInEffect) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    let operation = RoutingOp::Insert {
        channel,
        index,
        unit: effect.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(session, operation)))
        .unwrap();
    session.channel(channel).unwrap().inserts()[index]
}

fn frequency_point(session: &mut Session, device: DeviceId, pulse: u64, hz: f64) {
    let DeviceId::Plugin(id) = device else {
        panic!("an inserted effect has a plug-in device ID");
    };
    let parameter = equalizer(BELL_FREQUENCY);
    let description = parameter.description().unwrap();
    let point = AutomationPoint::new(pulse, description.normalized(hz), Interpolation::Linear);
    let param = Param::Effect {
        device: id,
        parameter,
    };
    let edit = AutomationEdit::plugin(
        session,
        param.curve(),
        description.into(),
        AutomationOp::Insert(point),
    );
    session.execute(Command::Automation(edit)).unwrap();
}

/// The left and right samples of a 24-bit export of the first `EXPORTED` frames.
fn export(session: &Session, path: &Path) -> Vec<f32> {
    let settings = ExportSettings {
        range: Some(Time::ZERO..time(EXPORTED as u64)),
        rate_hz: RATE,
        depth: ExportDepth::Pcm24,
    };
    ExportJob::prepare(session, &settings)
        .unwrap()
        .start(path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    let mut reader = WavReader::open(path).unwrap();
    assert_eq!(reader.info().sample_format, SampleFormat::PcmI24);
    let mut samples = vec![0.; EXPORTED * 2];
    assert_eq!(reader.read_at(0, &mut samples).unwrap(), EXPORTED);
    samples
}

/// The amplitude of `hz` in the left channel over `frames`, which hold whole periods of it.
fn amplitude(frames: impl ExactSizeIterator<Item = f32>, hz: f64) -> f64 {
    let count = frames.len();
    let (sin, cos) = frames
        .enumerate()
        .fold((0., 0.), |(sin, cos), (frame, sample)| {
            let phase = TAU * hz * frame as f64 / f64::from(RATE);
            (
                sin + f64::from(sample) * phase.sin(),
                cos + f64::from(sample) * phase.cos(),
            )
        });
    2. * f64::hypot(sin, cos) / count as f64
}

#[test]
fn a_mix_of_built_in_effects_survives_saving_exporting_and_undo() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.wav");
    let samples: Vec<[f32; 2]> = (0..FRAMES).map(|frame| [signal(frame); 2]).collect();
    let mut writer = WavWriter::new(
        std::fs::File::create(&source).unwrap(),
        WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: FRAMES as u64,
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
            vec![probe_wav(&source).unwrap()],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    session.execute(Command::SetTempo(120)).unwrap();
    let original = export(&session, &directory.path().join("original.wav"));

    // Six edits, each one Undo step.
    let track = session.clips()[0].channel();
    let eq = insert(&mut session, track, BuiltInEffect::Equalizer);
    let [state, shape, frequency] = LOW_CUT;
    session
        .execute(Command::SetEffect {
            device: eq,
            values: [
                (state, 1.),
                (shape, 3.),
                (frequency, 80.),
                (BELL_STATE, 1.),
                (BELL_FREQUENCY, 3_000.),
                (BELL_GAIN, 6.),
            ]
            .into_iter()
            .map(|(address, value)| (equalizer(address), value))
            .collect(),
        })
        .unwrap();
    insert(&mut session, track, BuiltInEffect::Compressor);
    // The limiter's default ceiling is -1 dBTP.
    insert(&mut session, ChannelId::Master, BuiltInEffect::Limiter);
    frequency_point(&mut session, eq, 0, 3_000.);
    // Four seconds at 120 BPM.
    frequency_point(&mut session, eq, 7_680, 4_000.);
    const EDITS: usize = 6;

    let mixed = export(&session, &directory.path().join("mixed.wav"));

    let file = session.to_project_file().unwrap();
    let saved = save_project(file, SaveTarget::New(directory.path().join("song"))).unwrap();
    let reopened = read_project(&saved)
        .unwrap()
        .open(saved.parent(), |path| probe_wav(path).ok())
        .unwrap();
    let again = export(&reopened, &directory.path().join("reopened.wav"));
    assert!(mixed == again, "the reopened project exports other samples");

    let (mut engine, mut device) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&reopened).unwrap();
    engine.play().unwrap();
    while device.pump() {}
    let mut heard = Vec::with_capacity((EXPORTED + LATENCY) * 2 + 512);
    let mut out = [0.; 512];
    while heard.len() < (EXPORTED + LATENCY) * 2 {
        callback(&mut device, &mut out, 2);
        heard.extend_from_slice(&out);
        while device.pump() {}
    }
    let status = engine.poll();
    assert_eq!(status.effects_latency_frames, LATENCY as u64);
    assert_eq!(status.dropouts, 0);
    assert!(status.effect_slots.is_empty(), "an effect needs a host");
    assert!(heard[..LATENCY * 2].iter().all(|&sample| sample == 0.));
    let difference = heard[LATENCY * 2..]
        .iter()
        .zip(&mixed)
        .fold(0_f32, |worst, (&played, &written)| {
            worst.max((played - written).abs())
        });

    let mut meter = LoudnessMeter::new(RATE).unwrap();
    meter.add_frames(&mixed).unwrap();
    let true_peak = meter.finish().unwrap().true_peak_dbtp();
    let sample_peak = 20.
        * mixed
            .iter()
            .fold(0_f32, |peak, s| peak.max(s.abs()))
            .log10();

    // Twenty settled periods of the 40 Hz second.
    let settled = 24_000..48_000;
    let before = amplitude(settled.clone().map(|frame| samples[frame][0]), 40.);
    let after = amplitude(settled.map(|frame| mixed[frame * 2]), 40.);
    let attenuation = 20. * (before / after).log10();

    for _ in 0..EDITS {
        session.execute(Command::Undo).unwrap();
    }
    assert!(session.channel(track).unwrap().inserts().is_empty());
    let master = session.channel(ChannelId::Master).unwrap();
    assert!(master.inserts().is_empty());
    let undone = export(&session, &directory.path().join("undone.wav"));

    println!(
        "playback/export difference {:.3} steps of 24 bits, true peak {true_peak:.3} dBTP, \
         sample peak {sample_peak:.3} dBFS, 40 Hz attenuation {attenuation:.3} dB",
        difference / STEP
    );
    assert!(
        difference <= STEP,
        "playback differs from the export by {difference}"
    );
    assert!(true_peak <= -0.9, "true peak {true_peak} dBTP");
    assert!(sample_peak > -2., "the limiter never had to work");
    assert!(attenuation >= 12., "40 Hz fell only {attenuation} dB");
    assert!(
        original == undone,
        "Undo did not bring the first sound back"
    );
}
