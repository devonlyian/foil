use std::{
    fs,
    ops::Range,
    path::Path,
    time::{Duration, SystemTime},
};

use foil_dsp::equalizer::linear_latency;
use foil_project::session::{
    ChannelId, Command, ImportBatch, Placement, SourceInfo,
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
    editing::{ClipEdit, Edge, Operation, Selection},
    effects::BuiltInEffect,
    media::{MediaRelink, RelinkAction},
    midi::{CcInput, MidiClipInput, MidiEdit, MidiOp, NoteInput},
    routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    storage::{SaveTarget, read_project, save_project},
    timing::{AudioTempo, FileTiming, Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
};
use foil_project::time::{TempoMap, TempoPoint, TempoRate, Transition};

use uuid::Uuid;

use super::*;
use crate::{
    AudioEngine, BufferChoice, ExportRange, InputChoice, InputRoute, InputSetup, ManualOutput,
    OutputSelectionError, PlaybackState, TrackInput,
    plugin::Cancellation,
    range_render::{RangePlan, RangeRender},
    render::RoutedMix,
    routing::{CurveTable, Processing},
    streaming::{PAGE_COUNT, PAGE_FRAMES},
};

pub(crate) const RATE_HZ: u32 = 48_000;

/// Runs offline work with half of the 512 KiB stack that macOS gives a worker thread.
/// An overflow aborts the whole test process.
pub(crate) fn on_half_a_worker_stack(work: impl FnOnce() + std::marker::Send) {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn_scoped(scope, work)
            .unwrap()
            .join()
            .unwrap();
    });
}

pub(crate) fn time(frames: u64) -> Time {
    Time::from_frames(frames, RATE_HZ).unwrap()
}

pub(crate) fn write_wav(
    path: &Path,
    rate_hz: u32,
    frames: u32,
    sample: impl Fn(u32) -> [i16; 2],
) -> SourceInfo {
    let data_bytes = frames * 4;
    let mut bytes = Vec::with_capacity((44 + data_bytes) as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16_u32.to_le_bytes());
    bytes.extend(1_u16.to_le_bytes());
    bytes.extend(2_u16.to_le_bytes());
    bytes.extend(rate_hz.to_le_bytes());
    bytes.extend((rate_hz * 4).to_le_bytes());
    bytes.extend(4_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_bytes.to_le_bytes());
    for frame in 0..frames {
        bytes.extend(sample(frame).into_iter().flat_map(i16::to_le_bytes));
    }
    fs::write(path, bytes).unwrap();
    source_info(path, rate_hz, frames)
}

pub(crate) fn source_info(path: &Path, rate_hz: u32, frames: u32) -> SourceInfo {
    let path = path.canonicalize().unwrap();
    let meta = fs::metadata(&path).unwrap();
    SourceInfo::new(
        path,
        meta.len(),
        meta.modified().unwrap(),
        rate_hz,
        2,
        u64::from(frames),
        PcmFormat::I16,
    )
}

pub(crate) fn import(
    session: &mut Session,
    sources: Vec<SourceInfo>,
    at: Time,
    placement: Placement,
) {
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            sources,
            at,
            placement,
        )))
        .unwrap();
}

#[test]
fn tempo_map_virtual_sources_separate_speeds_and_revalidate_original() {
    use foil_project::session::timing::{AudioAnchor, AudioPlacement, AudioTempo};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.wav");
    let source = write_wav(&path, RATE_HZ, 96_000, |frame| {
        let sample = (12_000.
            * (frame as f64 * 440. * std::f64::consts::TAU / f64::from(RATE_HZ)).sin())
            as i16;
        [sample, sample]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (_, plans, mut sources) = SessionMix::prepare_sources_for(&session, None).unwrap();
    let ClipSource::Wav { media, .. } = plans[0].clips[0].source else {
        unreachable!()
    };
    let mut register = |speed| {
        let placement = AudioPlacement::new(
            time(24_000)..time(96_000),
            AudioAnchor::Time(Time::ZERO),
            None,
            speed,
        )
        .unwrap();
        let warp = AudioWarp::new(&placement, AudioTempo::Fixed, None, session.tempo()).unwrap();
        sources
            .register_warp(media, warp, Time::ZERO..time(96_000), Time::ZERO)
            .unwrap()
    };
    let fast = register(1_250_000);
    let slow = register(500_000);
    assert_eq!(fast, register(1_250_000));
    assert_eq!(fast.0.id, media.id);
    assert_ne!(fast.0, slow.0);
    assert_eq!(
        (fast.1, fast.2),
        (time(19_200).ticks(), time(76_800).ticks())
    );
    assert_eq!(
        (slow.1, slow.2),
        (time(48_000).ticks(), time(192_000).ticks())
    );
    let mut reader = sources.open(fast.0, RATE_HZ).unwrap();
    let mut samples = [[0.; 2]; 512];
    assert_eq!(reader.read_at(48_000, &mut samples).unwrap(), 512);
    assert!(samples.iter().any(|s| s[0].abs() > 0.05));
    assert_eq!(reader.read_at(76_700, &mut samples).unwrap(), 100);
    fs::write(path, b"replaced").unwrap();
    assert!(sources.validate(fast.0).is_err());
    assert!(sources.open(slow.0, 44_100).is_err());
}

fn pump(output: &mut ManualOutput) {
    while output.pump() {}
}

pub(crate) fn render_from(session: &Session, hz: u32, start: u64) -> Vec<[f32; 2]> {
    let (mut engine, mut output) = AudioEngine::with_manual_output(hz).unwrap();
    render_project(&mut engine, &mut output, session, hz, start)
}

fn render_project(
    engine: &mut AudioEngine,
    output: &mut ManualOutput,
    session: &Session,
    hz: u32,
    start: u64,
) -> Vec<[f32; 2]> {
    engine.set_project(session).unwrap();
    engine.seek(Time::from_frames(start, hz).unwrap());
    engine.play().unwrap();
    let frames = session.end_time().frame_at(hz).unwrap() - start;
    let mut pcm = vec![[0.; 2]; frames as usize + 1];
    let mut remaining = pcm.as_mut_slice();
    for count in [1, 63, 128, 257, 4097].into_iter().cycle() {
        pump(output);
        let (block, tail) = remaining.split_at_mut(count.min(remaining.len()));
        output.render(block.as_flattened_mut(), 2);
        remaining = tail;
        if remaining.is_empty() {
            break;
        }
    }
    let status = engine.poll();
    assert_eq!(
        status.state,
        PlaybackState::Ended,
        "{:?}",
        status.last_error
    );
    assert_eq!(status.position_frames, Some(start + frames));
    assert_eq!(status.dropouts, 0);
    assert!(status.last_error.is_none());
    assert_eq!(pcm.pop(), Some([0.; 2]));
    pcm
}

pub(crate) fn assert_audio(actual: &[[f32; 2]], expected: &[[f32; 2]]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a[0] - b[0]).abs() <= 1e-5 && (a[1] - b[1]).abs() <= 1e-5,
            "frame {i}: {a:?} != {b:?}"
        );
    }
}

pub(crate) fn edit_automation(session: &mut Session, param: Param, op: AutomationOp) {
    let edit = AutomationEdit::new(session, param, op);
    session.execute(Command::Automation(edit)).unwrap();
}

fn automation_curve(
    session: &mut Session,
    param: Param,
    first: (u64, f32),
    last: (u64, f32),
    interpolation: Interpolation,
) {
    for (pulse, value) in [first, last] {
        edit_automation(
            session,
            param,
            AutomationOp::Insert(AutomationPoint::new(pulse, value, interpolation)),
        );
    }
}

pub(crate) fn automation_stereo_project(dir: &Path, hz: u32) -> (Session, ChannelId) {
    let wav = write_wav(
        &dir.join(format!("automation-source-{hz}.wav")),
        hz,
        2 * hz,
        |_| [8192; 2],
    );
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    let (gain, pan) = (Param::Gain(track), Param::Pan(track));
    // Both base controls are non-neutral: neither should leak into the automated mix.
    session.execute(Command::Set(gain, -9.)).unwrap();
    session.execute(Command::Set(pan, 40.)).unwrap();
    automation_curve(
        &mut session,
        gain,
        (0, -12.),
        (1920, 0.),
        Interpolation::Linear,
    );
    automation_curve(
        &mut session,
        pan,
        (0, -100.),
        (1920, 100.),
        Interpolation::Linear,
    );
    (session, track)
}

fn amplitude(db: f64) -> f64 {
    10_f64.powf(db / 20.)
}

fn stereo_balance(pan: f64) -> [f64; 2] {
    [1. - pan.max(0.), 1. + pan.min(0.)]
}

fn mono_balance(pan: f64) -> [f64; 2] {
    let angle = (pan + 1.) * std::f64::consts::FRAC_PI_4;
    [angle.cos(), angle.sin()]
}

pub(crate) fn automation_stereo_pcm(frame: u64, hz: u32) -> [f32; 2] {
    let t = (frame as f64 / f64::from(hz)).min(1.);
    let level = 0.25 * amplitude(-12. + 12. * t);
    stereo_balance(2. * t - 1.).map(|balance| (level * balance) as f32)
}

#[test]
fn automation_stereo_audio_matches_independent_pcm_at_both_device_rates_and_after_seek() {
    let dir = tempfile::tempdir().unwrap();
    for hz in [44_100, 48_000] {
        let (session, _) = automation_stereo_project(dir.path(), hz);
        let expected: Vec<_> = (0..2 * u64::from(hz))
            .map(|frame| automation_stereo_pcm(frame, hz))
            .collect();
        let actual = render_from(&session, hz, 0);
        assert_audio(&actual, &expected);
        assert_eq!(actual[0][1], 0.);
        assert_eq!(actual[hz as usize], [0., 0.25]);
        let seek = hz / 3 + 7;
        assert_audio(
            &render_from(&session, hz, u64::from(seek)),
            &expected[seek as usize..],
        );
    }
}

fn edit(session: &mut Session, operation: Operation) {
    let command = ClipEdit::new(session, operation);
    session.execute(Command::EditClips(command)).unwrap();
}

pub(crate) fn fade_project(dir: &Path) -> (Session, [ClipId; 2], [std::path::PathBuf; 2]) {
    let left_path = dir.join("fade-left.wav");
    let right_path = dir.join("fade-right.wav");
    let left = write_wav(&left_path, RATE_HZ, 4096, |_| [8192, 8192]);
    let mut writer =
        foil_dsp::wav::RecordingWriter::new(File::create(&right_path).unwrap(), 44_100, 1).unwrap();
    writer.write_interleaved(&[-0.5; 4096]).unwrap();
    drop(writer.finish().unwrap());
    let path = right_path.canonicalize().unwrap();
    let meta = fs::metadata(&path).unwrap();
    let right = SourceInfo::new(
        path,
        meta.len(),
        meta.modified().unwrap(),
        44_100,
        1,
        4096,
        PcmFormat::F32,
    );
    let mut session = Session::empty();
    import(
        &mut session,
        vec![left],
        Time::ZERO,
        Placement::Sequence { target: None },
    );
    let track = session.clips()[0].channel();
    let left = session.clips()[0].id();
    edit(
        &mut session,
        Operation::Trim {
            clip: left,
            edge: Edge::End,
            at: time(2048),
        },
    );
    import(
        &mut session,
        vec![right],
        time(2048),
        Placement::Sequence {
            target: Some(track),
        },
    );
    let right = session.clips()[1].id();
    edit(
        &mut session,
        Operation::Trim {
            clip: right,
            edge: Edge::Start,
            at: time(3072),
        },
    );
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![right]),
            at: time(2048),
            track,
        },
    );
    edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: time(240),
        },
    );
    (session, [left, right], [left_path, right_path])
}

#[test]
fn fade_crosses_page_boundary_with_independent_stereo_and_mono_gain_and_pan() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, [left, right], _) = fade_project(dir.path());
    let track = session.clips()[0].channel();
    for (param, value) in [
        (Param::Pan(track), 30.),
        (Param::ClipGain(left), -3.),
        (Param::ClipGain(right), 3.),
    ] {
        session.execute(Command::Set(param, value)).unwrap();
    }
    edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: time(3),
            fade_out: Time::ZERO,
        },
    );
    let linear = render_from(&session, RATE_HZ, 0);
    let left = [0.25 * 0.7, 0.25].map(|sample| sample * 10_f32.powf(-3. / 20.));
    let phase = 1.3 * std::f32::consts::FRAC_PI_4;
    let right = [phase.cos(), phase.sin()].map(|pan| -0.5 * pan * 10_f32.powf(3. / 20.));
    assert_audio(&linear[..4], &[[0.; 2], left.map(|x| x * 0.5), left, left]);
    let first = 2048 - 120;
    let end = first + 240;
    assert_audio(&linear[first - 1..first + 1], &[left; 2]);
    assert_audio(&linear[end - 1..end + 1], &[right; 2]);
    for (i, actual) in linear[first..end].iter().enumerate() {
        let angle = std::f64::consts::FRAC_PI_2 * i as f64 / 239.;
        let expected = std::array::from_fn(|ch| {
            left[ch] * angle.cos() as f32 + right[ch] * angle.sin() as f32
        });
        assert_audio(std::slice::from_ref(actual), &[expected]);
    }
    let seek = 2050;
    let from_seek = render_from(&session, RATE_HZ, seek);
    assert_audio(&from_seek, &linear[seek as usize..]);

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine
        .set_loop(Some(Time::ZERO..session.end_time()))
        .unwrap();
    engine.seek(time(2049));
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [[0.; 2]; 4097];
    output.render(out.as_flattened_mut(), 2);
    for (i, actual) in out.into_iter().enumerate() {
        assert_audio(&[actual], &[linear[(2049 + i) % linear.len()]]);
    }
    assert_eq!(engine.poll().dropouts, 0);
}

#[test]
fn automation_crossfade_pans_stereo_and_mono_at_the_same_time_across_a_page() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, _, _) = fade_project(dir.path());
    let track = session.clips()[0].channel();
    // At 120 BPM these points are at frames 2000 and 2100, inside the overlap.
    automation_curve(
        &mut session,
        Param::Gain(track),
        (80, -18.),
        (84, -3.),
        Interpolation::Smooth,
    );
    automation_curve(
        &mut session,
        Param::Pan(track),
        (80, -100.),
        (84, 100.),
        Interpolation::Linear,
    );
    let half_fade = 120;
    let first = PAGE_FRAMES - half_fade - 1;
    let last = PAGE_FRAMES + half_fade + 1;
    let expected: Vec<_> = (first..last)
        .map(|frame| {
            let t = ((frame as f64 - 2000.) / 100.).clamp(0., 1.);
            let level = amplitude(-18. + 15. * t * t * (3. - 2. * t));
            let [stereo_l, stereo_r] = stereo_balance(2. * t - 1.);
            let [mono_l, mono_r] = mono_balance(2. * t - 1.);
            let fade = ((frame - first) as f64 - 1.) / (2 * half_fade - 1) as f64;
            let angle = fade.clamp(0., 1.) * std::f64::consts::FRAC_PI_2;
            let stereo = 0.25 * angle.cos();
            let mono = -0.5 * angle.sin();
            [
                (level * (stereo * stereo_l + mono * mono_l)) as f32,
                (level * (stereo * stereo_r + mono * mono_r)) as f32,
            ]
        })
        .collect();
    assert_audio(&render_from(&session, RATE_HZ, 0)[first..last], &expected);
    let seek = PAGE_FRAMES + 1;
    assert_audio(
        &render_from(&session, RATE_HZ, seek as u64)[..last - seek],
        &expected[seek - first..],
    );
}

#[test]
fn fade_single_frame_uses_zero_or_midpoint_and_zero_duration_is_a_hard_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, [left, right], _) = fade_project(dir.path());
    edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: time(1),
            fade_out: Time::ZERO,
        },
    );
    edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: time(1),
        },
    );
    let out = render_from(&session, RATE_HZ, 0);
    let mono = std::f32::consts::FRAC_1_SQRT_2;
    assert_audio(&out[..2], &[[0.; 2], [0.25; 2]]);
    assert_audio(
        &out[2047..2050],
        &[[0.25; 2], [(0.25 - 0.5 * mono) * mono; 2], [-0.5 * mono; 2]],
    );
    edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: Time::ZERO,
        },
    );
    let cut = render_from(&session, RATE_HZ, 2047);
    assert_audio(&cut[..2], &[[0.25; 2], [-0.5 * mono; 2]]);
    edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: Time::from_ticks(1),
        },
    );
    let subframe = render_from(&session, RATE_HZ, 2047);
    assert_audio(&subframe, &cut);
    edit(
        &mut session,
        Operation::SetFades {
            clip: left,
            fade_in: Time::ZERO,
            fade_out: time(3),
        },
    );
    let faded = render_from(&session, RATE_HZ, 2044);
    assert_audio(
        &faded[..5],
        &[[0.25; 2], [0.25; 2], [0.125; 2], [0.; 2], [-0.5 * mono; 2]],
    );
}

fn assert_silent(output: &mut ManualOutput, samples: &mut [[f32; 2]]) {
    samples.fill([f32::NAN; 2]);
    output.render(samples.as_flattened_mut(), 2);
    assert!(samples.iter().all(|&frame| frame == [0.; 2]));
}

pub(crate) fn ramp(frame: u32) -> [i16; 2] {
    [4096 + (frame / 4) as i16, -8192 + (frame / 2) as i16]
}

fn pcm(samples: [i16; 2]) -> [f32; 2] {
    samples.map(|sample| f32::from(sample) / 32768.)
}

pub(crate) fn add_piano(session: &mut Session, clip: MidiClipInput) {
    let command = MidiEdit::new(
        session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![clip],
        }],
    );
    session.execute(Command::Midi(command)).unwrap();
}

pub(crate) fn edit_timing(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

/// Replaces the song's tempo with held changes at `(pulse, bpm)`, keeping its meters.
pub(crate) fn set_tempo_points(session: &mut Session, points: &[(u64, f64)]) {
    let points = points
        .iter()
        .map(|&(pulse, bpm)| {
            TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold)
        })
        .collect();
    let map = TempoMap::new(points, session.tempo().meters().to_vec()).unwrap();
    edit_timing(session, TimingChange::Map(map));
}

pub(crate) fn set_marker(session: &mut Session, name: &str, pulse: u64) {
    let marker = Marker::new(Uuid::new_v4(), name.into(), pulse).unwrap();
    let markers = MarkerTrack::new(MarkerBase::Musical, vec![marker]).unwrap();
    edit_timing(session, TimingChange::Markers(markers));
}

pub(crate) fn add_unavailable_instrument(session: &mut Session) -> ChannelId {
    let unit = PluginState::new(
        PluginKey::AudioUnit {
            component: AuKey::new(u32::from_be_bytes(*b"aumu"), u32::MAX, u32::MAX),
            version: 1,
        },
        "Unavailable instrument",
        Arc::from([]),
    );
    let clip = MidiClipInput::new(
        "AU score",
        0,
        1920,
        vec![NoteInput::new(0, 69, 0, 1440, 100)],
        vec![CcInput::new(0, 64, 0, 127)],
    );
    let edit = MidiEdit::new_plugin_track(session, unit, clip);
    session.execute(Command::Midi(edit)).unwrap();
    session.clips().last().unwrap().channel()
}

#[test]
fn direct_monitoring_hears_a_linear_phase_equalizer_without_latency() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("source.wav"), RATE_HZ, 64, |_| [0; 2]);
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![source],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    let track = session.clips()[0].channel();
    let insert = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    session
        .execute(Command::Routing(RoutingEdit::new(&session, insert)))
        .unwrap();
    let phase = BuiltInEffect::Equalizer.parameter(1).unwrap();
    session
        .execute(Command::SetEffect {
            device: session.channel(track).unwrap().inserts()[0],
            values: vec![(phase, 1.)],
        })
        .unwrap();
    let (_, plan, _) = SessionMix::prepare(&session).unwrap();
    let routing = &plan.mix.routing;

    let live = Processing::live(RATE_HZ, 512, true);
    for (processing, latency) in [(live, linear_latency(RATE_HZ) as u64), (live.direct(), 0)] {
        let graph = RoutedMix::prepare(
            routing,
            &CurveTable::new(&routing.curves),
            processing,
            &Cancellation::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(graph.latency(), latency);
    }
}

#[test]
fn au_instrument_render_plan_keeps_device_slots_and_refreshes_editor_state() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = add_unavailable_instrument(&mut session);
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Piano",
            0,
            1920,
            vec![NoteInput::new(0, 60, 0, 960, 100)],
            vec![],
        ),
    );
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let (mut binding, plan, _) = SessionMix::prepare(&session).unwrap();
    let routing = &plan.mix.routing;
    assert_eq!(plan.tracks[1].kind, TrackKind::Instrument);
    assert!(matches!(
        plan.tracks[1].clips[0].source,
        ClipSource::Midi(_)
    ));
    assert!(routing.valid(plan.tracks.len()));
    assert!(routing.has_active_devices());
    assert_eq!(routing.inserts().next().map(|insert| insert.device), None);
    assert!(routing.devices().map(|insert| insert.device).eq([device]));
    let [None, Some(slot), None] = &routing.instruments[..] else {
        panic!("the instrument must occupy the middle source slot");
    };
    assert_eq!(slot.device, device);
    assert!(!slot.bypassed);

    let state: Arc<[u8]> = Arc::from([5, 3, 8]);
    let edit = RoutingEdit::new(
        &session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::clone(&state),
            own: Arc::default(),
            version: None,
        },
    );
    session.execute(Command::Routing(edit)).unwrap();
    binding.read_values(&session);
    let updated = &binding.mix.routing;
    assert!(!routing.same_graph(updated));
    assert!(!routing.editor_state_only(updated, |_, _| false));
    assert!(routing.editor_state_only(updated, |id, unit| id == device && unit.state() == &state));

    let mut moved = updated.clone();
    moved.instruments.swap(1, 2);
    assert!(!updated.same_graph(&moved));
    assert!(!updated.editor_state_only(&moved, |_, _| true));
    moved.instruments.pop();
    assert!(!moved.valid(plan.tracks.len()));

    let mut invalid = updated.clone();
    let instrument = invalid.instruments[1].as_mut().unwrap();
    instrument.bypassed = true;
    assert!(!invalid.valid(plan.tracks.len()));
    let mut invalid = updated.clone();
    let instrument = invalid.instruments[1].take().unwrap();
    invalid.instruments.clear();
    invalid.sources[1].push(instrument);
    assert!(!invalid.valid(plan.tracks.len()));
}

#[test]
fn automation_piano_follows_equal_power_pan_and_reaches_exact_hard_pans() {
    let mut session = Session::empty();
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Sustained A4",
            0,
            1920,
            vec![NoteInput::new(0, 69, 0, 1800, 127)],
            vec![],
        ),
    );
    let center = render_from(&session, RATE_HZ, 0);
    let track = session.clips()[0].channel();
    automation_curve(
        &mut session,
        Param::Pan(track),
        (480, -100.),
        (1440, 100.),
        Interpolation::Linear,
    );
    let actual = render_from(&session, RATE_HZ, 0);
    let left = RATE_HZ as usize / 4;
    let right = left * 3;
    let expected: Vec<_> = center
        .iter()
        .enumerate()
        .map(|(i, sample)| {
            let t = ((i as f64 - left as f64) / (right - left) as f64).clamp(0., 1.);
            let dry = f64::from(sample[0]) * std::f64::consts::SQRT_2;
            mono_balance(2. * t - 1.).map(|pan| (dry * pan) as f32)
        })
        .collect();
    assert_audio(&actual, &expected);
    assert!(actual[..left].iter().all(|frame| frame[1] == 0.));
    assert!(actual[right..].iter().all(|frame| frame[0] == 0.));
    assert!(actual[..left].iter().any(|frame| frame[0].abs() > 0.01));
    assert!(actual[right..].iter().any(|frame| frame[1].abs() > 0.01));
}

#[test]
fn midi_frequency_pedal_same_tick_and_partial_render_agree() {
    let mut session = Session::empty();
    add_piano(
        &mut session,
        MidiClipInput::new(
            "A4",
            0,
            1920,
            vec![
                NoteInput::new(0, 69, 0, 480, 100),
                NoteInput::new(0, 69, 480, 240, 55),
            ],
            vec![
                CcInput::new(0, 64, 0, 127),
                CcInput::new(0, 64, 480, 0),
                CcInput::new(0, 7, 650, 64),
                CcInput::new(0, 11, 700, 32),
                CcInput::new(0, 120, 815, 0),
            ],
        ),
    );
    for hz in [44_100, 48_000] {
        let samples = render_from(&session, hz, 0);
        let a4 = &samples[(hz / 20) as usize..(hz / 5) as usize];
        let cycles = a4
            .windows(2)
            .filter(|w| w[0][0] <= 0. && w[1][0] > 0.)
            .count();
        assert_eq!(cycles, 66);
        assert!(
            samples[(hz / 3) as usize..(hz * 2 / 5) as usize]
                .iter()
                .any(|frame| frame[0] != 0.)
        );
        let cut = session
            .tempo()
            .time_at_pulse(815)
            .unwrap()
            .frame_at(hz)
            .unwrap() as usize;
        assert!(samples[cut..].iter().all(|frame| *frame == [0.; 2]));
        for at in [2047, 4097, u64::from(hz / 4), u64::from(hz / 3)] {
            assert_audio(&render_from(&session, hz, at), &samples[at as usize..]);
        }
    }
}

#[test]
fn midi_uses_pedal_gain_and_release_first_voice_stealing() {
    for hz in [44_100, 48_000] {
        let mut sustained = Session::empty();
        add_piano(
            &mut sustained,
            MidiClipInput::new(
                "Pedal",
                0,
                1440,
                vec![NoteInput::new(0, 69, 0, 96, 96)],
                vec![
                    CcInput::new(0, 64, 0, 64),
                    CcInput::new(0, 7, 288, 0),
                    CcInput::new(0, 7, 384, 127),
                    CcInput::new(0, 64, 480, 63),
                ],
            ),
        );
        let samples = render_from(&sustained, hz, 0);
        let span = |a: u64, b: u64| {
            let frame = |pulse| {
                sustained
                    .tempo()
                    .time_at_pulse(pulse)
                    .unwrap()
                    .frame_at(hz)
                    .unwrap() as usize
            };
            &samples[frame(a)..frame(b)]
        };
        assert!(span(260, 280).iter().any(|frame| frame[0].abs() > 0.01)); // Release would already have ended.
        assert!(span(288, 384).iter().all(|frame| *frame == [0.; 2]));
        assert!(span(400, 450).iter().any(|frame| frame[0].abs() > 0.01));
        assert!(span(650, 700).iter().all(|frame| *frame == [0.; 2]));

        let mut notes: Vec<_> = (0..63).map(|_| NoteInput::new(0, 45, 0, 350, 1)).collect();
        notes.push(NoteInput::new(0, 69, 30, 48, 80));
        notes.push(NoteInput::new(0, 72, 100, 250, 80));
        let mut over = Session::empty();
        add_piano(
            &mut over,
            MidiClipInput::new("Steal release", 0, 960, notes.clone(), vec![]),
        );
        let mut reference = Session::empty();
        notes.remove(63);
        add_piano(
            &mut reference,
            MidiClipInput::new("64 held notes", 0, 960, notes, vec![]),
        );
        let at = over
            .tempo()
            .time_at_pulse(100)
            .unwrap()
            .frame_at(hz)
            .unwrap() as usize;
        let over = render_from(&over, hz, 0);
        let reference = render_from(&reference, hz, 0);
        assert!(
            over[at - 512..at]
                .iter()
                .zip(&reference[at - 512..at])
                .any(|(a, b)| a != b)
        );
        assert_audio(&over[at..], &reference[at..]);
    }
}

#[test]
fn midi_short_loop_wraps_inside_pages_at_nonzero_start() {
    let mut session = Session::empty();
    session.execute(Command::SetTempo(48_000)).unwrap();
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Fast loop",
            0,
            3840,
            vec![NoteInput::new(0, 69, 0, 3000, 127)],
            vec![],
        ),
    );
    for hz in [44_100, 48_000] {
        let time_at = |pulse| session.tempo().time_at_pulse(pulse).unwrap();
        let loop_at = time_at(960)..time_at(1920);
        let start = loop_at.start.frame_at(hz).unwrap() as usize;
        let end = loop_at.end.frame_at(hz).unwrap() as usize;
        let linear = render_from(&session, hz, 0);
        let (mut engine, mut output) = AudioEngine::with_manual_output(hz).unwrap();
        engine.set_project(&session).unwrap();
        engine.set_loop(Some(loop_at)).unwrap();
        engine.seek(time_at(1300));
        engine.play().unwrap();
        pump(&mut output);
        let at = engine.poll().position_frames.unwrap() as usize;
        let mut pcm = [[0.; 2]; 4097];
        output.render(pcm.as_flattened_mut(), 2);
        for (offset, &frame) in pcm.iter().enumerate() {
            assert_eq!(frame, linear[start + (at - start + offset) % (end - start)]);
        }
        let status = engine.poll();
        assert_eq!(
            status.position_frames,
            Some((start + (at - start + pcm.len()) % (end - start)) as u64)
        );
        assert_eq!(status.dropouts, 0);
    }
}

#[test]
fn automation_short_loop_plays_the_lead_in_once_then_repeats_the_timeline_curve() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("loop.wav"), RATE_HZ, 2048, |_| [8192; 2]);
    let mut session = Session::empty();
    session.execute(Command::SetTempo(6000)).unwrap();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    automation_curve(
        &mut session,
        Param::Gain(track),
        (0, -18.),
        (3840, 0.),
        Interpolation::Smooth,
    );
    automation_curve(
        &mut session,
        Param::Pan(track),
        (0, -100.),
        (3840, 100.),
        Interpolation::Linear,
    );

    // A beat is 480 frames at this tempo. The first pass includes a lead-in.
    let (seek, start, end) = (917, 960, 1440);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(time(start)..time(end))).unwrap();
    engine.seek(time(seek));
    engine.play().unwrap();
    pump(&mut output);
    let mut actual = [[0.; 2]; 4097];
    output.render(actual.as_flattened_mut(), 2);
    let frame_at = |offset| {
        let frame = seek + offset;
        if frame < end {
            frame
        } else {
            start + (frame - end) % (end - start)
        }
    };
    let expected: [_; 4097] = std::array::from_fn(|offset| {
        let t = frame_at(offset as u64) as f64 / 1920.;
        let level = 0.25 * amplitude(-18. + 18. * t * t * (3. - 2. * t));
        stereo_balance(2. * t - 1.).map(|pan| (level * pan) as f32)
    });
    assert_audio(&actual, &expected);
    let status = engine.poll();
    assert_eq!(status.position_frames, Some(frame_at(actual.len() as u64)));
    assert_eq!(status.dropouts, 0);
}

#[test]
fn automation_arrangement_changes_and_undo_switch_gain_on_a_playing_page_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let tone = |frame: u32| 4096 + (frame % 1097) as i16;
    let source = write_wav(&dir.path().join("swap.wav"), RATE_HZ, 2048, |frame| {
        [tone(frame), -tone(frame)]
    });
    let mut session = Session::empty();
    session.execute(Command::SetTempo(6000)).unwrap();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let gain = Param::Gain(session.clips()[0].channel());
    session.execute(Command::Set(gain, -12.)).unwrap();

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    let (start, end, mut frame) = (960, 1440, 997);
    let range = time(start)..time(end);
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(range.clone())).unwrap();
    engine.seek(time(frame));
    engine.play().unwrap();
    pump(&mut output);
    let epoch = engine.poll().epoch;
    let mut read = |engine: &mut AudioEngine, output: &mut ManualOutput, old_db, new_db| {
        pump(output);
        let mut actual = [[0.; 2]; PAGE_FRAMES];
        output.render(actual.as_flattened_mut(), 2);
        let new_gain = amplitude(new_db);
        let new_sample = f64::from(tone(frame as u32)) / 32768. * new_gain;
        let switched = (f64::from(actual[0][0]) - new_sample).abs() <= 1e-5;
        let level = if switched {
            new_gain
        } else {
            amplitude(old_db)
        };
        let expected: [_; PAGE_FRAMES] = std::array::from_fn(|_| {
            let sample = (f64::from(tone(frame as u32)) / 32768. * level) as f32;
            frame = if frame + 1 == end { start } else { frame + 1 };
            [sample, -sample]
        });
        assert_audio(&actual, &expected);
        let status = engine.poll();
        assert_eq!(status.state, PlaybackState::Playing);
        assert_eq!(status.epoch, epoch);
        assert_eq!(status.position_frames, Some(frame));
        assert_eq!(status.dropouts, 0);
        switched
    };
    assert!(read(&mut engine, &mut output, -12., -12.));

    let point = |db| AutomationPoint::new(0, db, Interpolation::Linear);
    let mut old_db = -12.;
    for (op, new_db) in [
        (Some(AutomationOp::Insert(point(0.))), 0.),
        (
            Some(AutomationOp::Replace {
                pulse: 0,
                point: point(-6.),
            }),
            -6.,
        ),
        (None, 0.),
        (None, -12.),
    ] {
        if let Some(op) = op {
            edit_automation(&mut session, gain, op);
        } else {
            session.execute(Command::Undo).unwrap();
        }
        engine
            .apply_arrangement(&session, Some(range.clone()))
            .unwrap();
        // The already buffered page stays old, with no ramp between gain modes at the swap.
        assert!(!read(&mut engine, &mut output, old_db, new_db));
        assert!((0..=PAGE_COUNT).any(|_| read(&mut engine, &mut output, old_db, new_db)));
        assert!(read(&mut engine, &mut output, new_db, new_db));
        old_db = new_db;
    }
}

#[test]
fn midi_arrangement_add_and_undo_keep_bars_five_to_eight_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    session.execute(Command::SetTempo(960)).unwrap();
    let duration = session.tempo().time_at_pulse(30_720).unwrap();
    let frame_count = duration.frame_at(RATE_HZ).unwrap() as u32;
    let left = |i: u32| 2048 + (i % 13_301) as i16;
    let wav = write_wav(&dir.path().join("guide.wav"), RATE_HZ, frame_count, |i| {
        [left(i), 0]
    });
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let opening = session.tempo().time_at_pulse(15_360).unwrap();
    let range = opening..duration;
    let start = opening.frame_at(RATE_HZ).unwrap() as u32;
    let end = duration.frame_at(RATE_HZ).unwrap() as u32;
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(range.clone())).unwrap();
    engine.seek(opening);
    engine.play().unwrap();
    pump(&mut output);
    let status = engine.poll();
    let mut at = start;
    let mut block = [[0.; 2]; 4097];
    let mut run = |engine: &mut AudioEngine,
                   output: &mut ManualOutput,
                   active: Option<u64>,
                   expected_signal| {
        let mut piano_heard = false;
        for _ in 0..14 {
            pump(output);
            output.render(block.as_flattened_mut(), 2);
            for &[l, r] in &block {
                // The piano is hard right. The unaffected track exposes every gap,
                // repeat, or skipped frame while the layout changes around it.
                assert_eq!(l, f32::from(left(at)) / 32768.);
                piano_heard |= r != 0.;
                at = if at + 1 == end { start } else { at + 1 };
            }
            let playing = engine.poll();
            assert_eq!(playing.state, PlaybackState::Playing);
            assert_eq!(playing.epoch, status.epoch);
            assert_eq!(playing.actual, status.actual);
            assert_eq!(playing.position_frames, Some(u64::from(at)));
            assert_eq!(playing.dropouts, 0);
            if let (Some(piano), Some(meter)) = (active, playing.meters)
                && playing.track_ids.len() > 1
            {
                assert_eq!(playing.track_ids[1], piano);
                assert_eq!(meter.tracks()[1].peak[0], 0.);
                assert_eq!(meter.tracks().len(), 2);
            }
        }
        assert_eq!(piano_heard, expected_signal);
    };

    run(&mut engine, &mut output, None, false);
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Loop melody",
            0,
            30_720,
            vec![NoteInput::new(0, 69, 15_360, 15_360, 127)],
            vec![],
        ),
    );
    let piano = session.clips()[1].channel();
    session
        .execute(Command::Set(Param::Pan(piano), 100.))
        .unwrap();
    engine
        .apply_arrangement(&session, Some(range.clone()))
        .unwrap();
    assert_eq!(engine.poll().track_ids.len(), 1);
    let ChannelId::Track(piano_id) = piano else {
        unreachable!()
    };
    run(&mut engine, &mut output, Some(piano_id), true);
    assert_eq!(engine.poll().track_ids.len(), 2);
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    engine.apply_arrangement(&session, Some(range)).unwrap();
    run(&mut engine, &mut output, Some(piano_id), true); // Already queued pages finish.
    run(&mut engine, &mut output, None, false);
    assert_eq!(engine.poll().track_ids.len(), 1);
}

#[test]
fn midi_arrangement_undo_supersedes_the_unqueued_generation() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let wav = write_wav(&dir.path().join("guide.wav"), RATE_HZ, 24_000, |_| {
        [4096, -8192]
    });
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let range = Time::ZERO..session.end_time();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.set_loop(Some(range.clone())).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let epoch = engine.poll().epoch;

    add_piano(
        &mut session,
        MidiClipInput::new(
            "Cancelled",
            0,
            960,
            vec![NoteInput::new(0, 69, 0, 960, 127)],
            vec![],
        ),
    );
    engine
        .apply_arrangement(&session, Some(range.clone()))
        .unwrap();
    assert!(!output.pump()); // The candidate is prepared, but all ready pages still belong to the guide.
    session.execute(Command::Undo).unwrap();
    engine.apply_arrangement(&session, Some(range)).unwrap();
    let mut block = [[0.; 2]; 4097];
    for _ in 0..8 {
        output.render(block.as_flattened_mut(), 2);
        pump(&mut output);
        assert!(block.iter().all(|&frame| frame == [0.125, -0.25]));
        assert_eq!(engine.poll().track_ids.len(), 1);
    }
    let status = engine.poll();
    assert_eq!(status.epoch, epoch);
    assert_eq!(status.structure, Some(structure(&session)));
    assert_eq!(status.dropouts, 0);
}

#[test]
fn midi_arrangement_can_extend_the_song_after_the_old_final_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let wav = write_wav(&dir.path().join("short.wav"), RATE_HZ, 32, |_| {
        [4096, -8192]
    });
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let epoch = engine.poll().epoch;

    add_piano(
        &mut session,
        MidiClipInput::new(
            "Extension",
            2,
            958,
            vec![NoteInput::new(0, 69, 0, 900, 100)],
            vec![],
        ),
    );
    engine.apply_arrangement(&session, None).unwrap();

    // The score isn't prepared when the old queue ends. Keep the transport
    // at that boundary instead of ending at the new song length or restarting.
    let mut guide = [[f32::NAN; 2]; 33];
    output.render(guide.as_flattened_mut(), 2);
    assert_eq!(guide[..32], [[0.125, -0.25]; 32]);
    assert_eq!(guide[32], [0.; 2]);
    assert_eq!(engine.poll().state, PlaybackState::Buffering);
    assert_eq!(engine.poll().position_frames, Some(32));

    pump(&mut output);
    let mut resumed = [[f32::NAN; 2]; 1024];
    output.render(resumed.as_flattened_mut(), 2);
    let reference = render_from(&session, RATE_HZ, 0);
    let expected = &reference[32..32 + resumed.len()];
    let first_tone = |frames: &[[f32; 2]]| frames.iter().position(|frame| frame[0] != 0.);
    assert_eq!(first_tone(&resumed), first_tone(expected));
    assert_audio(&resumed[512..], &expected[512..]);
    let status = engine.poll();
    assert_eq!(status.epoch, epoch);
    assert_eq!(status.position_frames, Some(1056));
    assert_eq!(status.dropouts, 0);
}

#[test]
fn midi_arrangement_preserves_monitoring_and_rejects_audio_slot_removal() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let wav = write_wav(&dir.path().join("guide.wav"), RATE_HZ, 24_000, |_| {
        [4096, -8192]
    });
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    pump(&mut output);
    let input = engine.poll().input_catalog.devices[0].id.clone();
    engine
        .set_input(Some(InputSetup::new(
            InputChoice::new(input, 1, BufferChoice::Default),
            vec![TrackInput::new(track, InputRoute::Mono(0), true, true)],
            0,
        )))
        .unwrap();
    let range = Time::ZERO..session.end_time();
    engine.set_loop(Some(range.clone())).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    assert!(engine.poll().monitoring);
    let start_count = output.input_starts();

    add_piano(
        &mut session,
        MidiClipInput::new("Silent score", 0, 960, vec![], vec![]),
    );
    engine
        .apply_arrangement(&session, Some(range.clone()))
        .unwrap();
    let mut samples = [[f32::NAN; 2]; 4097];
    for _ in 0..6 {
        pump(&mut output);
        output.render(samples.as_flattened_mut(), 2);
    }
    let before = engine.poll();
    assert!(before.monitoring);
    assert_eq!(before.track_ids.len(), 2);
    assert_eq!(output.input_starts(), start_count);

    for _ in 0..2 {
        session.execute(Command::Undo).unwrap();
    }
    assert!(matches!(
        engine.apply_arrangement(&session, None),
        Err(AudioError::ArrangementMonitoring)
    ));
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    let after = engine.poll();
    assert_eq!(after.structure, before.structure);
    assert_eq!(after.epoch, before.epoch);
    assert!(after.monitoring);
    assert_eq!(output.input_starts(), start_count);
    assert!(samples.iter().all(|&frame| frame == [0.125, -0.25]));
}

#[test]
fn midi_velocity_drag_does_not_change_the_clip_mix_but_commit_changes_the_score() {
    let melody = |velocity| {
        MidiClipInput::new(
            "A4",
            0,
            480,
            vec![NoteInput::new(0, 69, 0, 480, velocity)],
            vec![],
        )
    };
    let mut session = Session::empty();
    add_piano(&mut session, melody(100));
    let mut reference = Session::empty();
    add_piano(&mut reference, melody(50));

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let velocity = session.clips()[0].param();
    engine.sync_mix(&session, Some((velocity, 50.0))).unwrap();
    let mut block = [[0.; 2]; 1536];
    output.render(block.as_flattened_mut(), 2);
    let original = render_from(&session, RATE_HZ, 0);
    assert_audio(&block, &original[..block.len()]);

    session.execute(Command::Set(velocity, 50.0)).unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    output.render(block.as_flattened_mut(), 2); // Recycle the old plan before disk preroll.
    pump(&mut output);
    output.render(block.as_flattened_mut(), 2);
    let expected = render_from(&reference, RATE_HZ, 0);
    assert_audio(&block, &expected[block.len()..block.len() * 2]);
}

#[test]
fn move_trim_paste_delete_and_history_resume_from_the_consumed_frame() {
    let dir = tempfile::tempdir().unwrap();
    let left_sample = |frame| ramp(frame)[0];
    let right_sample = |frame| -4096 - (frame / 2) as i16;
    let left = write_wav(&dir.path().join("left.wav"), RATE_HZ, 48_000, |i| {
        [left_sample(i), 0]
    });
    let right = write_wav(&dir.path().join("right.wav"), RATE_HZ, 48_000, |i| {
        [0, right_sample(i)]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![left, right],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let a = session.clips()[0].id();
    let b = session.clips()[1].id();
    let track = session.clips()[0].channel();
    session
        .execute(Command::Set(Param::ClipGain(b), -6.))
        .unwrap();
    let content = Arc::new(session.copy_clips(&Selection::Clips(vec![b])).unwrap());
    let gain = 10_f32.powf(-6. / 20.);
    let mixed = |left_frame: Option<u32>, right_frame, paste_frame: Option<u32>| {
        let [left, right] = pcm([left_frame.map_or(0, left_sample), right_sample(right_frame)]);
        [
            left,
            right * gain + pcm([0, paste_frame.map_or(0, right_sample)])[1] * gain,
        ]
    };

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    assert_eq!(
        (0..).take_while(|_| output.pump()).count(),
        crate::streaming::PAGE_COUNT
    );
    let mut initial = [[0.; 2]; 6000];
    for _ in 0..4 {
        output.render(initial.as_flattened_mut(), 2);
        pump(&mut output);
    }
    assert_audio(&initial[..1], &[mixed(Some(18_000), 18_000, None)]);
    assert_eq!(engine.poll().position(), time(24_000));
    // The replacement mix must not inherit this uncommitted preview.
    engine
        .sync_mix(&session, Some((Param::ClipGain(a), -24.)))
        .unwrap();

    let mut cursor = 24_000;
    let mut replace = |session: &Session, left: Option<u32>, pasted: bool| {
        let old = engine.poll();
        assert_eq!(old.state, PlaybackState::Playing);
        assert_eq!(old.position(), time(cursor));
        engine.apply_clip_edit(session, None).unwrap();
        let mut block = [[0.; 2]; 257];
        assert_silent(&mut output, &mut block);
        let pending = engine.poll();
        assert_eq!(pending.epoch, old.epoch + 1);
        assert_eq!(pending.position(), old.position());
        assert!(pending.meters.is_none());
        assert_eq!(pending.dropouts, 0);

        for _ in 0..3 {
            assert!(output.pump());
        }
        assert_silent(&mut output, &mut block);
        assert_eq!(engine.poll().position(), old.position());

        assert!(output.pump());
        let ready = engine.poll();
        assert_eq!(ready.state, PlaybackState::Buffering);
        assert_eq!(ready.position(), old.position());
        output.render(block.as_flattened_mut(), 2);
        let expected = std::array::from_fn::<_, 257, _>(|i| {
            let frame = cursor as u32 + i as u32;
            mixed(
                left.map(|start| frame - start),
                frame,
                pasted.then_some(frame - 24_000),
            )
        });
        assert_audio(&block, &expected);
        cursor += block.len() as u64;
        let resumed = engine.poll();
        assert_eq!(resumed.state, PlaybackState::Playing);
        assert_eq!(resumed.position(), time(cursor));
        assert_eq!(resumed.actual, old.actual);
        assert_eq!(resumed.track_ids, old.track_ids);
        assert_eq!(resumed.dropouts, 0);
        pump(&mut output);
    };

    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![a]),
            at: time(12_000),
            track,
        },
    );
    replace(&session, Some(12_000), false);
    edit(
        &mut session,
        Operation::Trim {
            clip: a,
            edge: Edge::Start,
            at: time(28_000),
        },
    );
    replace(&session, None, false);
    edit(
        &mut session,
        Operation::Paste {
            content,
            at: time(24_000),
            track,
        },
    );
    replace(&session, None, true);
    let pasted = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track)
        .unwrap()
        .id();
    edit(
        &mut session,
        Operation::Delete(Selection::Clips(vec![pasted])),
    );
    replace(&session, None, false);

    for (left, pasted) in [
        (None, true),
        (None, false),
        (Some(12_000), false),
        (Some(0), false),
    ] {
        session.execute(Command::Undo).unwrap();
        replace(&session, left, pasted);
    }
    for (left, pasted) in [
        (Some(12_000), false),
        (None, false),
        (None, true),
        (None, false),
    ] {
        session.execute(Command::Redo).unwrap();
        replace(&session, left, pasted);
    }
}

#[test]
fn only_the_latest_edit_seek_stop_panic_or_output_choice_reaches_playback() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("ramp.wav"), RATE_HZ, 48_000, ramp);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    let install_move = |session: &mut Session, engine: &mut AudioEngine, start| {
        edit(
            session,
            Operation::Move {
                selection: Selection::Clips(vec![clip]),
                at: time(start),
                track,
            },
        );
        engine.apply_clip_edit(session, None).unwrap();
    };
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    let mut samples = [[0.; 2]; 3];
    engine.set_project(&session).unwrap();
    engine.seek(time(13_000));
    engine.play().unwrap();
    assert_eq!(engine.poll().state, PlaybackState::Opening);
    install_move(&mut session, &mut engine, 2_000);
    assert!(output.pump());
    assert_eq!(engine.poll().state, PlaybackState::Buffering);
    install_move(&mut session, &mut engine, 4_000);
    install_move(&mut session, &mut engine, 8_000);
    assert_silent(&mut output, &mut samples);
    assert_eq!(engine.poll().position(), time(13_000));
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples, [5000, 5001, 5002].map(|frame| pcm(ramp(frame))));
    assert_eq!(engine.poll().position(), time(13_003));

    install_move(&mut session, &mut engine, 10_000);
    engine.seek(time(23_000));
    assert_silent(&mut output, &mut samples);
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(
        samples,
        [13_000, 13_001, 13_002].map(|frame| pcm(ramp(frame)))
    );
    assert_eq!(engine.poll().position(), time(23_003));

    install_move(&mut session, &mut engine, 12_000);
    engine.stop();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    assert_silent(&mut output, &mut samples);
    let stopped = engine.poll();
    assert_eq!(stopped.state, PlaybackState::Stopped);
    assert_eq!(stopped.position(), time(23_003));
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(11_003)));

    install_move(&mut session, &mut engine, 14_000);
    engine.panic_output();
    install_move(&mut session, &mut engine, 16_000);
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let panic = engine.poll();
    assert_eq!(panic.state, PlaybackState::Stopped);
    assert_eq!(panic.position(), time(23_006));
    assert!(panic.panic_latched);
    assert!(matches!(engine.play(), Err(AudioError::PanicLatched)));
    engine.resume_output();
    assert!(!output.pump());
    assert_silent(&mut output, &mut samples);
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(7_006)));

    install_move(&mut session, &mut engine, 18_000);
    let status = engine.poll();
    let mut choice = status.selected.unwrap();
    choice.id = status.catalog.devices[1].id.clone();
    choice.buffer = BufferChoice::Fixed(128);
    engine.select_output(choice.clone()).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let changed = engine.poll();
    assert_eq!(changed.state, PlaybackState::Stopped);
    assert_eq!(changed.position(), time(23_009));
    assert_eq!(changed.selected, Some(choice.clone()));
    assert!(changed.actual.is_none());
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(5_009)));
    let resumed = engine.poll();
    assert_eq!(resumed.actual.unwrap().choice, choice);
    assert_eq!(resumed.dropouts, 0);
}

#[test]
fn stopped_and_ended_edits_wait_for_play_and_shorter_or_empty_plans_clamp() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("ramp.wav"), RATE_HZ, 48_000, ramp);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let clip = session.clips()[0].id();
    let trim = |session: &mut Session, at| {
        edit(
            session,
            Operation::Trim {
                clip,
                edge: Edge::End,
                at,
            },
        )
    };
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    let mut samples = [[0.; 2]; 2];
    engine.set_project(&session).unwrap();
    engine.seek(time(12_000));
    trim(&mut session, time(24_000));
    engine.apply_clip_edit(&session, None).unwrap();
    assert!(!output.pump());
    assert_silent(&mut output, &mut samples);
    let stopped = engine.poll();
    assert_eq!(stopped.state, PlaybackState::Stopped);
    assert_eq!(stopped.position(), time(12_000));
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(12_000)));

    trim(&mut session, time(10_000));
    engine.apply_clip_edit(&session, None).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let clamped = engine.poll();
    assert_eq!(clamped.state, PlaybackState::Stopped);
    assert_eq!(clamped.position(), time(10_000));

    engine.play().unwrap();
    pump(&mut output);
    let mut to_end = vec![[f32::NAN; 2]; 10_001];
    output.render(to_end.as_flattened_mut(), 2);
    assert_eq!(to_end[0], pcm(ramp(0)));
    assert_eq!(to_end[9999], pcm(ramp(9999)));
    assert_eq!(to_end[10_000], [0.; 2]);
    assert_eq!(engine.poll().state, PlaybackState::Ended);
    session.execute(Command::Undo).unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let extended = engine.poll();
    assert_eq!(extended.state, PlaybackState::Stopped);
    assert_eq!(extended.position(), time(10_000));

    let whole = Time::ZERO..time(24_000);
    engine.set_loop(Some(whole.clone())).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(10_000)));
    edit(
        &mut session,
        Operation::Delete(Selection::Clips(vec![clip])),
    );
    engine.apply_clip_edit(&session, Some(whole)).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let empty = engine.poll();
    assert_eq!(empty.state, PlaybackState::Stopped);
    assert_eq!(empty.position(), Time::ZERO);
    assert_eq!(empty.track_ids, stopped.track_ids);
    assert!(matches!(engine.play(), Err(AudioError::Empty)));

    session.execute(Command::Undo).unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    assert!(!output.pump());
    assert_silent(&mut output, &mut samples);
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(0)));
    assert_eq!(engine.poll().dropouts, 0);
}

#[test]
fn trim_can_reach_output_eof_before_the_exact_tick_end() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("ramp.wav"), RATE_HZ, 4096, ramp);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let clip = session.clips()[0].id();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.seek(time(119));
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 1];
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(engine.poll().position(), time(120));

    edit(
        &mut session,
        Operation::Trim {
            clip,
            edge: Edge::End,
            at: Time::from_ticks(time(120).ticks() + 1),
        },
    );
    engine.apply_clip_edit(&session, None).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    assert_silent(&mut output, &mut samples);
    let ended = engine.poll();
    assert_eq!(ended.state, PlaybackState::Ended);
    assert_eq!(ended.position_frames, Some(120));
    assert_eq!(ended.dropouts, 0);
    engine.play().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(0)));
}

#[test]
fn clip_edit_installs_the_new_loop_and_plan_in_one_epoch() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("loop.wav"), RATE_HZ, 48_000, ramp);
    for (old, requested, end, last, next) in [
        (0..48_000, Some(0..30_000), 30_000, 29_999, Some(0)),
        (
            5_000..29_000,
            Some(5_000..29_000),
            30_000,
            28_999,
            Some(5_000),
        ),
        (
            10_000..34_000,
            Some(10_000..34_000),
            30_000,
            29_999,
            Some(0),
        ),
        (0..48_000, Some(0..100), 100, 99, Some(0)),
        (0..48_000, None, 30_000, 29_999, None),
    ] {
        let as_time = |range: std::ops::Range<u64>| time(range.start)..time(range.end);
        let mut session = Session::empty();
        import(
            &mut session,
            vec![wav.clone()],
            Time::ZERO,
            Placement::SeparateTracks,
        );
        let clip = session.clips()[0].id();
        let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
        engine.set_project(&session).unwrap();
        engine.set_loop(Some(as_time(old))).unwrap();
        engine.seek(time(last));
        engine.play().unwrap();
        assert!(output.pump());
        let before = engine.poll();
        edit(
            &mut session,
            Operation::Trim {
                clip,
                edge: Edge::End,
                at: time(end),
            },
        );
        engine
            .apply_clip_edit(&session, requested.map(as_time))
            .unwrap();
        let mut samples = [[0.; 2]; 2];
        assert_silent(&mut output, &mut samples);
        pump(&mut output);
        assert_eq!(engine.poll().position(), time(last));
        output.render(samples.as_flattened_mut(), 2);
        let after = engine.poll();
        assert_eq!(after.epoch, before.epoch + 1);
        assert_eq!(samples[0], pcm(ramp(last as u32)));
        if let Some(next) = next {
            assert_eq!(samples[1], pcm(ramp(next)));
            assert_eq!(after.position(), time(u64::from(next) + 1));
            assert_eq!(after.state, PlaybackState::Playing);
        } else {
            assert_eq!(samples[1], [0.; 2]);
            assert_eq!(after.position(), time(end));
            assert_eq!(after.state, PlaybackState::Ended);
        }
        assert_eq!(after.dropouts, 0);
    }
}

#[test]
fn faulted_clip_edits_keep_the_source_error_until_explicit_retry() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("missing.wav");
    let hidden = dir.path().join("original.wav");
    let wav = write_wav(&source, RATE_HZ, 48_000, ramp);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 64];
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(0)));
    fs::rename(&source, &hidden).unwrap();
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: time(64),
            track,
        },
    );
    engine.apply_clip_edit(&session, None).unwrap();
    assert_silent(&mut output, &mut samples);
    assert!(!output.pump());
    let failure = engine.poll();
    assert_eq!(failure.state, PlaybackState::Fault);
    assert_eq!(failure.position(), time(64));
    assert!(failure.last_error.as_ref().unwrap().contains("missing.wav"));
    assert_silent(&mut output, &mut samples);

    fs::rename(&hidden, &source).unwrap();
    session.execute(Command::Undo).unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    // Redo arrives before control applies Undo; neither request can erase the fault.
    session.execute(Command::Redo).unwrap();
    engine.apply_clip_edit(&session, None).unwrap();
    for poll_control in [false, true] {
        if poll_control {
            assert!(!output.pump());
        }
        assert_silent(&mut output, &mut samples);
        let retained = engine.poll();
        assert_eq!(retained.epoch, failure.epoch + 2);
        assert_eq!(retained.state, PlaybackState::Fault);
        assert_eq!(retained.position(), failure.position());
        assert_eq!(retained.last_error, failure.last_error);
    }

    engine.retry().unwrap();
    pump(&mut output);
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(0)));
    let recovered = engine.poll();
    assert_eq!(recovered.position(), time(128));
    assert_eq!(recovered.state, PlaybackState::Playing);
    assert!(recovered.last_error.is_none());
    assert_eq!(recovered.dropouts, 0);
}

#[test]
fn edit_install_rejects_a_different_project_or_track_list_without_interrupting() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("ramp.wav"), RATE_HZ, 48_000, ramp);
    let mut session = Session::empty();
    let mut other = Session::empty();
    for project in [&mut session, &mut other] {
        import(
            project,
            vec![wav.clone()],
            Time::ZERO,
            Placement::SeparateTracks,
        );
    }
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 1];
    output.render(samples.as_flattened_mut(), 2);
    let before = engine.poll();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    for incompatible in [&other, &session] {
        assert!(matches!(
            engine.apply_clip_edit(incompatible, None),
            Err(AudioError::Plan(
                "Clip edits require the same project and tracks."
            ))
        ));
    }
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[0], pcm(ramp(1)));
    let after = engine.poll();
    assert_eq!(after.epoch, before.epoch);
    assert_eq!(after.position(), time(2));
    assert_eq!(after.state, PlaybackState::Playing);
}

#[test]
fn fractional_imports_and_splits_keep_both_channels_aligned_across_page_seeks() {
    let dir = tempfile::tempdir().unwrap();
    for rate in [44_100, RATE_HZ] {
        let source = write_wav(&dir.path().join("ramp.wav"), rate, rate / 2, |i| match i {
            2047 => [16384, -8192],
            2048 => [-16384, 8192],
            _ => [i as i16 - 12000, 7000 - (i * 3 / 4) as i16],
        });
        for ticks in [319, 641] {
            let mut session = Session::empty();
            import(
                &mut session,
                vec![source.clone()],
                Time::from_ticks(ticks),
                Placement::SeparateTracks,
            );
            for hz in [44_100, RATE_HZ] {
                let original = render_from(&session, hz, 0);
                assert!(original.iter().any(|s| s[0] > 0.2 && s[1] < 0.));
                assert_audio(&render_from(&session, hz, 2046), &original[2046..]);
                let page = Time::from_frames(2048, hz).unwrap().ticks();
                let last = session.end_time().ticks() - Time::from_frames(1, rate).unwrap().ticks();
                let cuts = [page - 1, page + 1, 3_528_000, 9_398_592, last];
                for cut in cuts {
                    let clips = session.clips().iter().map(|c| c.id()).collect();
                    edit(
                        &mut session,
                        Operation::Split {
                            clips,
                            at: Time::from_ticks(cut),
                        },
                    );
                }
                assert_eq!(session.clips().len(), cuts.len() + 1);
                assert_audio(&render_from(&session, hz, 0), &original);
                assert_audio(&render_from(&session, hz, 2046), &original[2046..]);
                for _ in cuts {
                    session.execute(Command::Undo).unwrap();
                }
            }
        }
    }
}

#[test]
fn left_trim_preserves_negative_origin_ties_gain_slots_and_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trim.wav");
    let wav = write_wav(&path, RATE_HZ, 8192, |i| [i as i16, -(i as i16)]);
    let bytes = fs::read(&path).unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        vec![wav],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let original = render_from(&session, RATE_HZ, 0);
    let clip = session.clips()[0].id();
    let track = session.clips()[0].channel();
    for (start, offset) in [(294, 0), (295, 1), (882, 1), (883, 2)] {
        edit(
            &mut session,
            Operation::Trim {
                clip,
                edge: Edge::Start,
                at: Time::from_ticks(start),
            },
        );
        edit(
            &mut session,
            Operation::Move {
                selection: Selection::Clips(vec![clip]),
                at: Time::ZERO,
                track,
            },
        );
        assert_audio(&render_from(&session, RATE_HZ, 0), &original[offset..]);
        session.execute(Command::Undo).unwrap();
        edit(
            &mut session,
            Operation::Trim {
                clip,
                edge: Edge::Start,
                at: Time::ZERO,
            },
        );
        assert_audio(&render_from(&session, RATE_HZ, 0), &original);
    }
    edit(
        &mut session,
        Operation::Split {
            clips: vec![clip],
            at: Time::from_ticks(1),
        },
    );
    session
        .execute(Command::Set(Param::ClipGain(clip), -24.))
        .unwrap();
    assert_audio(&render_from(&session, RATE_HZ, 0), &original);
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn a_changed_or_deleted_wav_closes_the_whole_mix_and_retry_revalidates_it() {
    let dir = tempfile::tempdir().unwrap();
    let primary = dir.path().join("원본 kick.wav");
    let backup = dir.path().join("Original preserved.wav");
    let first = write_wav(&primary, RATE_HZ, 48_000, |_| [8192, 0]);
    let second = write_wav(&dir.path().join("other.wav"), RATE_HZ, 48_000, |_| {
        [4096, 0]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![first.clone(), second],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [0.; crate::streaming::PAGE_FRAMES * 2];
    output.render(&mut out, 2);
    assert_eq!(&out[..2], &[0.375, 0.]);
    let stopped_at = engine.poll().position();

    fs::rename(&primary, &backup).unwrap();
    // Keep path, length and mtime identical; the header's different rate is still a mismatch.
    write_wav(&primary, 44_100, 48_000, |_| [16384, 0]);
    File::options()
        .write(true)
        .open(&primary)
        .unwrap()
        .set_modified(first.modified())
        .unwrap();
    assert!(!output.pump());
    output.render(&mut out, 2);
    assert!(out.iter().all(|&value| value == 0.));
    let fault = engine.poll();
    assert_eq!(fault.state, PlaybackState::Fault);
    assert_eq!(fault.position(), stopped_at);
    let message = fault.last_error.unwrap();
    assert!(
        message.contains("원본 kick.wav")
            && message.contains("retry")
            && message.contains("import")
    );
    engine.retry().unwrap();
    pump(&mut output);
    assert_eq!(engine.poll().state, PlaybackState::Fault);

    fs::rename(&backup, &primary).unwrap();
    engine.retry().unwrap();
    // The callback returns stale pages from the failed epoch, but cannot consume the new ones yet.
    output.render(&mut out, 2);
    pump(&mut output);
    output.render(&mut out, 2);
    assert_eq!(&out[..2], &[0.375, 0.]);
    let restored = engine.poll();
    assert_eq!(restored.position(), time(4096));
    assert!(restored.last_error.is_none());

    fs::remove_file(&primary).unwrap();
    assert!(!output.pump());
    output.render(&mut out, 2);
    assert!(out.iter().all(|&value| value == 0.));
    let fault = engine.poll();
    assert_eq!(fault.state, PlaybackState::Fault);
    assert!(fault.last_error.unwrap().contains("원본 kick.wav"));
    assert_eq!(fault.dropouts, 0);
}

#[test]
fn missing_project_media_stays_silent_until_relinked() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_wav(&dir.path().join("a.wav"), 44_100, 4_410, ramp);
    let b_path = dir.path().join("b.wav");
    let hidden = dir.path().join("hidden.wav");
    let b_frames = 7_701;
    write_wav(&b_path, RATE_HZ, b_frames, |_| [0, 8_192]);
    // Offline entries use the epoch. Match it on disk to exercise relinking without a
    // fingerprint change, so cached silence cannot stand in for the restored WAV.
    File::options()
        .write(true)
        .open(&b_path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    let b = source_info(&b_path, RATE_HZ, b_frames);
    let mut a_only = Session::empty();
    import(
        &mut a_only,
        vec![a.clone()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let mut both = Session::empty();
    import(
        &mut both,
        vec![a.clone(), b.clone()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let file = both.to_project_file().unwrap();
    let duration = time(u64::from(b_frames));

    for hz in [44_100, RATE_HZ] {
        fs::rename(&b_path, &hidden).unwrap();
        let mut loaded =
            Session::from_project_file(file.clone(), None, vec![Some(a.clone()), None]).unwrap();
        let (mut engine, mut output) = AudioEngine::with_manual_output(hz).unwrap();
        let missing = render_project(&mut engine, &mut output, &loaded, hz, 0);
        let available = render_from(&a_only, hz, 0);
        assert_eq!(missing.len(), duration.frame_at(hz).unwrap() as usize);
        assert_audio(&missing[..available.len()], &available);
        assert!(
            missing[available.len()..]
                .iter()
                .all(|frame| *frame == [0.; 2])
        );

        fs::rename(&hidden, &b_path).unwrap();
        let relink = MediaRelink::new(
            &loaded,
            RelinkAction::Locate,
            vec![(both.media_sources()[1].id(), b.clone())],
        );
        loaded.execute(Command::RelinkMedia(relink)).unwrap();
        let restored = render_project(&mut engine, &mut output, &loaded, hz, 0);
        assert_audio(&restored, &render_from(&both, hz, 0));
    }
}

#[test]
fn edited_project_round_trip_preserves_pcm_at_both_device_rates() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("original.wav"), 44_100, 8_192, ramp);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source.clone()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let clip = session.clips()[0].id();
    edit(
        &mut session,
        Operation::Split {
            clips: vec![clip],
            at: time(2_400),
        },
    );
    let right = session.clips()[1].id();
    edit(
        &mut session,
        Operation::Trim {
            clip: right,
            edge: Edge::Start,
            at: Time::from_ticks(time(3_201).ticks() + 319),
        },
    );
    session
        .execute(Command::Set(Param::ClipGain(right), -9.))
        .unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(dir.path().join("mix.foil")),
    )
    .unwrap();
    let file = read_project(&path).unwrap();
    let sources = file.resolve_media(path.parent(), |path| {
        (path == source.path()).then(|| source.clone())
    });
    let restored = Session::from_project_file(file, path.parent(), sources).unwrap();

    for hz in [44_100, RATE_HZ] {
        for start in [0, 4097] {
            assert_audio(
                &render_from(&restored, hz, start),
                &render_from(&session, hz, start),
            );
        }
    }
}

#[test]
fn stop_after_a_rounded_down_eof_restarts_the_song_on_play() {
    let dir = tempfile::tempdir().unwrap();
    for (source_hz, output_hz, frames, beat) in
        [(44_100, 48_000, 4_411, 0.0), (48_000, 44_100, 4_802, 0.25)]
    {
        let mut session = Session::empty();
        let at = session.tempo().time_at(beat).unwrap();
        let wav = write_wav(&dir.path().join("original.wav"), source_hz, frames, |_| {
            [8_192, -4_096]
        });
        import(&mut session, vec![wav], at, Placement::SeparateTracks);
        let end_ticks = at.ticks()
            + Time::from_frames(u64::from(frames), source_hz)
                .unwrap()
                .ticks();
        let end_frame = crate::frame_at(end_ticks, output_hz);
        assert!(crate::ticks_at(end_frame, output_hz) < end_ticks);

        let (mut engine, mut output) = AudioEngine::with_manual_output(output_hz).unwrap();
        engine.set_project(&session).unwrap();
        let mut first = vec![0.0; end_frame as usize * 2];
        let mut replay = vec![f32::NAN; first.len()];
        for out in [&mut first, &mut replay] {
            engine.play().unwrap();
            assert_eq!(engine.poll().position(), Time::ZERO);
            pump(&mut output);
            output.render(out, 2);
            assert_eq!(engine.poll().state, PlaybackState::Ended);
            engine.stop();
        }
        let first_sound = at.frame_at(output_hz).unwrap() as usize * 2;
        assert!(first[..first_sound].iter().all(|&sample| sample == 0.0));
        assert!(first[first_sound..].iter().any(|sample| sample.abs() > 0.2));
        assert_eq!(replay, first);
    }
}

#[test]
fn mixed_native_rates_align_at_the_session_time_and_end_together() {
    let dir = tempfile::tempdir().unwrap();
    let left = write_wav(&dir.path().join("44.1k.wav"), 44_100, 4_410, |frame| {
        [if frame == 2_205 { 16_384 } else { 0 }, 0]
    });
    let right = write_wav(&dir.path().join("48k.wav"), RATE_HZ, 4_800, |frame| {
        [0, if frame == 2_400 { -16_384 } else { 0 }]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![left, right],
        time(12),
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 5000];
    output.render(samples.as_flattened_mut(), 2);
    assert_eq!(samples[..12], [[0.; 2]; 12]);
    for channel in 0..2 {
        let (peak_frame, peak) = samples
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[channel].abs().total_cmp(&b[channel].abs()))
            .unwrap();
        // The FFT conversion may place an impulse one output frame from its exact tick.
        assert!(peak_frame.abs_diff(2412) <= usize::from(channel == 0));
        if channel == 0 {
            assert!(peak[channel] > 0.15);
        } else {
            assert_eq!(peak[channel], -0.5);
        }
    }
    assert!(samples[4812..].iter().all(|frame| *frame == [0.; 2]));
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Ended);
    assert_eq!(status.position(), time(4812));
}

#[test]
fn earlier_insertions_sort_by_time_without_reassigning_clip_gain_slots() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("two clips.wav"), RATE_HZ, 64, |_| {
        [8192, -8192]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source.clone()],
        time(64),
        Placement::SeparateTracks,
    );
    let later = session.clips()[0].id();
    let channel = session.channels()[0].id();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::Sequence {
            target: Some(channel),
        },
    );
    session
        .execute(Command::Set(Param::ClipGain(later), -6.))
        .unwrap();

    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut samples = [[0.; 2]; 129];
    output.render(samples.as_flattened_mut(), 2);
    assert!(samples[..64].iter().all(|frame| *frame == [0.25, -0.25]));
    assert!(
        samples[64..128]
            .iter()
            .all(|frame| (frame[0] - 0.25 * 0.501187).abs() < 1e-6 && frame[1] == -frame[0])
    );
    assert_eq!(samples[128], [0.; 2]);
    assert_eq!(engine.poll().position(), time(128));
}

#[test]
fn solo_union_mute_precedence_and_live_gain_use_the_actual_session_slots() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("mix.wav"), RATE_HZ, 48_000, |_| {
        [8192, -4096]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source.clone()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    session.execute(Command::Undo).unwrap();
    import(
        &mut session,
        vec![source; 3],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let a = session.channels()[0].id();
    let b = session.channels()[1].id();
    let clip = session.clips()[0].id();
    session.execute(Command::Solo(a)).unwrap();
    session.execute(Command::Solo(b)).unwrap();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [[0.; 2]; 1600];
    output.render(out.as_flattened_mut(), 2);
    assert_eq!(out[0], [0.5, -0.25]);
    let first = engine.poll();
    assert_eq!(first.track_ids.as_ref(), &[1, 2, 3]);
    assert_eq!(first.meters.unwrap().tracks()[2].peak, [0.; 2]);

    session.execute(Command::Mute(b)).unwrap();
    engine
        .sync_mix(&session, Some((Param::ClipGain(clip), -6.)))
        .unwrap();
    output.render(out.as_flattened_mut(), 2);
    assert!((out[1599][0] - 0.25 * 0.501187).abs() < 1e-6);
    assert!((out[1599][1] + 0.125 * 0.501187).abs() < 1e-6);
    engine.sync_mix(&session, None).unwrap();
    output.render(out.as_flattened_mut(), 2);
    assert_eq!(out[1599], [0.25, -0.125]);
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    engine.sync_mix(&session, None).unwrap();
    output.render(out.as_flattened_mut(), 2);
    output.render(out.as_flattened_mut(), 2);
    assert!(out.iter().all(|frame| *frame == [0.; 2]));
    let meters = engine.poll().meters.unwrap();
    // Muting Master ended the remaining solo. The meters are before Master.
    assert_eq!(meters.tracks()[0].peak, [0.25, 0.125]);
    assert_ne!(meters.tracks()[2].peak, [0., 0.]);
    assert_eq!(engine.poll().epoch, first.epoch);
}

#[test]
fn soloing_a_return_while_playing_fades_the_direct_signal() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("dry.wav"), RATE_HZ, 48_000, |_| [8192; 2]);
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.channels()[0].id();
    let operation = RoutingOp::AddReturn {
        source: Some(track),
        unit: BuiltInEffect::Equalizer.unit(),
    };
    let edit = RoutingEdit::new(&session, operation);
    session.execute(Command::Routing(edit)).unwrap();
    let room = session.channels()[1].id();
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let mut out = [[0.; 2]; 1600];
    output.render(out.as_flattened_mut(), 2);
    let mut last = out[1599][0];
    assert!((last - 0.5).abs() < 1e-5, "{last}");
    for expected in [0.25, 0.5] {
        session.execute(Command::Solo(room)).unwrap();
        engine.sync_mix(&session, None).unwrap();
        output.render(out.as_flattened_mut(), 2);
        for [sample, _] in out {
            assert!((sample - last).abs() < 0.01, "{last} to {sample}");
            last = sample;
        }
        assert!((last - expected).abs() < 1e-5, "{last}");
    }
}

#[test]
fn automation_live_preview_locks_only_its_axis_and_preserves_mute_and_solo() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_wav(&dir.path().join("automated.wav"), RATE_HZ, 16_000, |_| {
        [8192; 2]
    });
    let b = write_wav(&dir.path().join("manual.wav"), RATE_HZ, 16_000, |_| {
        [4096, -2048]
    });
    for read_gain in [true, false] {
        let mut session = Session::empty();
        import(
            &mut session,
            vec![a.clone(), b.clone()],
            Time::ZERO,
            Placement::SeparateTracks,
        );
        let a = session.channels()[0].id();
        let b = session.channels()[1].id();
        let (locked, other, other_value, same_axis_b, b_value, low, high) = if read_gain {
            (
                Param::Gain(a),
                Param::Pan(a),
                -50.,
                Param::Gain(b),
                -6.,
                -12.,
                0.,
            )
        } else {
            (
                Param::Pan(a),
                Param::Gain(a),
                -6.,
                Param::Pan(b),
                100.,
                -100.,
                100.,
            )
        };
        automation_curve(
            &mut session,
            locked,
            (0, low),
            (640, high),
            Interpolation::Linear,
        );
        let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
        engine.set_project(&session).unwrap();
        engine.play().unwrap();
        pump(&mut output);
        let mut frame = 0;
        let mut check = |output: &mut ManualOutput, a_value, b_mix: [f64; 2]| {
            pump(output);
            let mut actual = [[0.; 2]; 512];
            output.render(actual.as_flattened_mut(), 2);
            // Ignore the manual 5 ms ramp, but verify the automation keeps advancing.
            let expected: [_; 32] = std::array::from_fn(|i| {
                let t = (frame + 480 + i) as f64 / 16_000.;
                let mut mixed = b_mix;
                if let Some(value) = a_value {
                    let (db, pan) = if read_gain {
                        (-12. + 12. * t, value)
                    } else {
                        (value, 2. * t - 1.)
                    };
                    for (sample, balance) in mixed.iter_mut().zip(stereo_balance(pan)) {
                        *sample += 0.25 * amplitude(db) * balance;
                    }
                }
                mixed.map(|sample| sample as f32)
            });
            assert_audio(&actual[480..], &expected);
            frame += actual.len();
        };

        engine
            .sync_mix(&session, Some((other, other_value)))
            .unwrap();
        assert!(engine.sync_mix(&session, Some((locked, 0.))).is_err());
        let value = if read_gain { -0.5 } else { -6. };
        let b_manual = [0.125, -0.0625];
        check(&mut output, Some(value), b_manual);

        engine
            .sync_mix(&session, Some((same_axis_b, b_value)))
            .unwrap();
        let b_preview = if read_gain {
            b_manual.map(|sample| sample * amplitude(-6.))
        } else {
            [0., b_manual[1]]
        };
        check(&mut output, Some(0.), b_preview);

        session.execute(Command::Solo(a)).unwrap();
        engine
            .sync_mix(&session, Some((other, other_value)))
            .unwrap();
        check(&mut output, Some(value), [0.; 2]);

        session.execute(Command::Mute(a)).unwrap();
        engine.sync_mix(&session, None).unwrap();
        check(&mut output, None, b_manual);
        assert_eq!(engine.poll().dropouts, 0);
    }
}

#[test]
fn manual_time_advances_only_with_output_and_a_rejected_or_cancelled_device_edit_leaves_it_running()
{
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("slow-ui.wav"), RATE_HZ, 48_000, |_| {
        [8192, 0]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![source],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE_HZ).unwrap();
    engine.set_project(&session).unwrap();
    engine.play().unwrap();
    pump(&mut output);
    let before = engine.poll();
    assert_eq!(before.position(), Time::ZERO);
    assert_eq!(before.state, PlaybackState::Buffering);
    let selected = before.selected.unwrap();
    let mut draft = selected.clone();
    draft.buffer = BufferChoice::Fixed(100);
    assert!(matches!(
        engine.select_output(draft),
        Err(AudioError::Output(OutputSelectionError::Buffer(_)))
    ));
    let mut draft = selected.clone();
    draft.rate_hz = 44_100;
    assert!(crate::resolve_output(&engine.poll().catalog, &draft).is_ok());
    // Cancelling a validated draft means it was never submitted to the engine.
    assert_eq!(engine.poll().selected.as_ref(), Some(&selected));
    let mut samples = [0.; 4000 * 2];
    for _ in 0..6 {
        output.render(&mut samples, 2);
        assert!(
            samples
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| *frame == [0.25, 0.])
        );
        pump(&mut output);
    }
    let status = engine.poll();
    assert_eq!(status.state, PlaybackState::Playing);
    assert_eq!(status.position().seconds(), 0.5);
    assert_eq!(status.position_frames, Some(24_000));
    assert_eq!(status.epoch, before.epoch);
    assert_eq!(status.selected, Some(selected));
    assert_eq!(status.dropouts, 0);
    assert_eq!(status.estimated_latency, None::<Duration>);
}

#[test]
fn mastering_raises_the_mix_but_not_the_master_stem_and_keeps_them_aligned() {
    let dir = tempfile::tempdir().unwrap();
    let source = write_wav(&dir.path().join("source.wav"), RATE_HZ, 4_800, |frame| {
        let sample = (f64::from(frame) * 0.0576).sin() * 8_192.;
        [sample as i16; 2]
    });
    let mut session = Session::empty();
    session
        .execute(Command::Import(ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![source],
            Time::ZERO,
            Placement::SeparateTracks,
        )))
        .unwrap();
    for op in [
        RoutingOp::Mastering(true),
        RoutingOp::Insert {
            channel: ChannelId::Mastering,
            index: 0,
            unit: BuiltInEffect::Equalizer.unit(),
        },
    ] {
        session
            .execute(Command::Routing(RoutingEdit::new(&session, op)))
            .unwrap();
    }
    let parameter = |address| BuiltInEffect::Equalizer.parameter(address).unwrap();
    let doubled = 20. * 2_f32.log10();
    session
        .execute(Command::SetEffect {
            device: session.mastering().unwrap().inserts()[0],
            values: vec![(parameter(0), doubled), (parameter(1), 1.)],
        })
        .unwrap();

    let range = ExportRange::Span(Time::ZERO..time(4_800));
    let mut range = RangePlan::prepare(&session, &range, RATE_HZ).unwrap();
    range.add_stem(ChannelId::Master, false).unwrap();
    let mut render =
        RangeRender::prepare(&range.plan, range.opener, range.frames, RATE_HZ, || true)
            .unwrap()
            .unwrap();
    let mut frames = 0;
    let mut loudest = 0_f32;
    while let Some(mix) = render.next(|| true).unwrap() {
        let mix = mix.to_vec();
        for (mastered, stem) in mix.iter().zip(render.output(0)) {
            assert!(
                (mastered[0] - 2. * stem[0]).abs() < 1e-3,
                "frame {frames}: {} {}",
                mastered[0],
                stem[0]
            );
            loudest = loudest.max(stem[0].abs());
            frames += 1;
        }
    }
    assert_eq!(frames, 4_800);
    assert!((loudest - 0.25).abs() < 1e-3, "{loudest}");
}

#[test]
fn tempo_map_offline_render_places_and_seeks_notes_across_a_tempo_change() {
    let mut session = Session::empty();
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Boundary",
            0,
            9_600,
            vec![NoteInput::new(0, 69, 7_680, 960, 100)],
            vec![],
        ),
    );
    let point =
        |pulse, bpm| TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), Transition::Hold);
    let tempo = TempoMap::new(
        vec![point(0, 120.), point(7_680, 60.)],
        session.tempo().meters().to_vec(),
    )
    .unwrap();
    for hz in [44_100, 48_000] {
        let (_, mut plan, opener) = SessionMix::prepare(&session).unwrap();
        plan.mix.tempo = Some(tempo.clone());
        plan.mix.routing.tempo = Some(tempo.clone());
        let clip = &mut plan.tracks[0].clips[0];
        clip.range_ticks.end = tempo.time_at_pulse(9_600).unwrap().ticks();
        let ClipSource::Midi(score) = &mut clip.source else {
            panic!("the piano clip is MIDI");
        };
        *score = Arc::new(MidiScore {
            phrase: Arc::clone(&score.phrase),
            start_pulse: score.start_pulse,
            tempo: tempo.clone(),
            velocity_percent: score.velocity_percent,
        });
        let render = |frames: Range<u64>| {
            let mut render = RangeRender::prepare(&plan, Arc::clone(&opener), frames, hz, || true)
                .unwrap()
                .unwrap();
            let mut pcm = Vec::new();
            while let Some(block) = render.next(|| true).unwrap() {
                pcm.extend_from_slice(block);
            }
            pcm
        };
        let second = u64::from(hz);
        let onset = 4 * hz as usize;
        let full = render(0..6 * second);
        assert!(full[..onset].iter().all(|frame| *frame == [0.; 2]));
        assert!(
            full[onset..onset + 64]
                .iter()
                .any(|frame| *frame != [0.; 2])
        );
        // At 60 BPM the quarter note is still held past its 120 BPM end at 4.5 s.
        let held = onset + hz as usize * 7 / 10;
        assert!(full[held..held + 256].iter().any(|frame| *frame != [0.; 2]));
        for start in [4 * second - 1_000, 4 * second, 4 * second + 1_000] {
            assert_audio(&render(start..6 * second), &full[start as usize..]);
        }
    }
}

#[test]
fn tempo_map_probe_reports_an_acid_tempo_without_changing_the_fingerprint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loop.wav");
    let plain = write_wav(&path, RATE_HZ, 16, |_| [0, 0]);
    assert_eq!(probe_wav_timing(&path).unwrap(), (plain, None));

    let mut bytes = fs::read(&path).unwrap();
    bytes.extend(b"acid");
    bytes.extend(24_u32.to_le_bytes());
    bytes.extend([0; 20]);
    bytes.extend(98.5_f32.to_le_bytes());
    let riff_bytes = bytes.len() as u32 - 8;
    bytes[4..8].copy_from_slice(&riff_bytes.to_le_bytes());
    fs::write(&path, bytes).unwrap();

    let (fingerprint, tempo) = probe_wav_timing(&path).unwrap();
    assert_eq!(fingerprint, source_info(&path, RATE_HZ, 16));
    assert_eq!(fingerprint, probe_wav(&path).unwrap());
    assert_eq!(tempo, Some(TempoRate::from_bpm(98.5).unwrap()));
}

/// Two seconds of 440 Hz with the right channel inverted.
fn tone_440(frame: u32) -> [i16; 2] {
    let phase = f64::from(frame) * 440. * std::f64::consts::TAU / f64::from(RATE_HZ);
    let sample = (12_000. * phase.sin()) as i16;
    [sample, -sample]
}

/// One track playing the whole 440 Hz file once per given start second.
fn tone_project(dir: &Path, seconds: &[u64]) -> (Session, ChannelId) {
    let source = write_wav(&dir.join("tone.wav"), RATE_HZ, 96_000, tone_440);
    let mut session = Session::empty();
    let mut track = None;
    for &second in seconds {
        import(
            &mut session,
            vec![source.clone()],
            time(second * 48_000),
            Placement::Sequence { target: track },
        );
        track = Some(session.clips()[0].channel());
    }
    assert_eq!(session.media_sources().len(), 1);
    (session, track.unwrap())
}

fn set_file_bpm(session: &mut Session, bpm: f64) {
    let media = session.media_sources()[0].id();
    let timing = FileTiming::Constant(TempoRate::from_bpm(bpm).unwrap());
    edit_timing(session, TimingChange::File(media, Some(timing)));
}

fn clip_ranges(session: &Session) -> Vec<Range<Time>> {
    let mut ranges: Vec<_> = session
        .clips()
        .iter()
        .map(|clip| clip.time_range().unwrap())
        .collect();
    ranges.sort_by_key(|range| range.start);
    ranges
}

/// Silence of `frames` with the unchanged file at each of `starts`, a later one covering.
fn placed_tone(frames: usize, starts: &[usize]) -> Vec<[f32; 2]> {
    let mut out = vec![[0.; 2]; frames];
    for &start in starts {
        for (offset, frame) in out[start..].iter_mut().take(96_000).enumerate() {
            *frame = pcm(tone_440(offset as u32));
        }
    }
    out
}

/// The window holds 440 Hz from rising zero crossings and keeps the channels in opposite phase.
fn assert_tone_440(frames: &[[f32; 2]]) {
    let crossings: Vec<f64> = frames
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0][0] < 0. && pair[1][0] >= 0.)
        .map(|(at, pair)| at as f64 + f64::from(-pair[0][0] / (pair[1][0] - pair[0][0])))
        .collect();
    assert!(crossings.len() > 1, "no tone");
    let hz = (crossings.len() - 1) as f64 * f64::from(RATE_HZ)
        / (crossings[crossings.len() - 1] - crossings[0]);
    assert!((hz - 440.).abs() < 2., "{hz} Hz");
    assert!(
        frames
            .iter()
            .all(|[left, right]| (left + right).abs() < 0.02)
    );
    let peak = frames
        .iter()
        .fold(0_f32, |peak, frame| peak.max(frame[0].abs()));
    assert!(peak > 0.2, "peak {peak}");
}

#[test]
fn tempo_map_fixed_and_follow_keep_source_samples_and_move_only_follow_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (base, track) = tone_project(dir.path(), &[0, 2]);
    // Without a file tempo, Stretch moves like Follow.
    for (mode, bpm, second) in [
        (AudioTempo::Fixed, 150., 96_000),
        (AudioTempo::Fixed, 60., 96_000),
        (AudioTempo::Follow, 150., 76_800),
        (AudioTempo::Follow, 60., 192_000),
        (AudioTempo::Stretch, 150., 76_800),
    ] {
        let mut session = base.song_snapshot().open();
        edit_timing(&mut session, TimingChange::TrackMode(track, mode));
        set_tempo_points(&mut session, &[(0, bpm)]);
        assert_eq!(
            clip_ranges(&session),
            [
                Time::ZERO..time(96_000),
                time(second)..time(second + 96_000)
            ],
            "{mode:?} at {bpm}"
        );
        let second = second as usize;
        assert_audio(
            &render_from(&session, RATE_HZ, 0),
            &placed_tone(second + 96_000, &[0, second]),
        );
    }
}

#[test]
fn tempo_map_file_tempo_stretches_shared_clips_at_the_same_pitch_in_one_undo() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, track) = tone_project(dir.path(), &[0, 2]);
    edit_timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    set_tempo_points(&mut session, &[(0, 150.)]);
    let unknown = clip_ranges(&session);
    set_file_bpm(&mut session, 120.);
    assert_eq!(
        clip_ranges(&session),
        [Time::ZERO..time(76_800), time(76_800)..time(153_600)]
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(clip_ranges(&session), unknown);
    session.execute(Command::Redo).unwrap();

    for (bpm, length) in [(150., 76_800), (60., 192_000)] {
        set_tempo_points(&mut session, &[(0, bpm)]);
        assert_eq!(
            clip_ranges(&session),
            [Time::ZERO..time(length), time(length)..time(2 * length)],
            "{bpm} BPM"
        );
        assert!(
            session
                .clips()
                .iter()
                .all(|clip| { clip.source_time_range() == Some(Time::ZERO..time(96_000)) })
        );
        let pcm = render_from(&session, RATE_HZ, 0);
        let length = length as usize;
        assert_eq!(pcm.len(), 2 * length);
        for start in [0, length] {
            assert_tone_440(&pcm[start + 14_400..start + length - 14_400]);
        }
    }
}

#[test]
fn tempo_map_stretch_follows_a_tempo_step_inside_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, track) = tone_project(dir.path(), &[0]);
    edit_timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    set_file_bpm(&mut session, 120.);
    // Two quarters at 120 BPM take one second, the other two at 60 BPM take two.
    set_tempo_points(&mut session, &[(0, 120.), (1_920, 60.)]);
    assert_eq!(clip_ranges(&session), [Time::ZERO..time(144_000)]);
    let pcm = render_from(&session, RATE_HZ, 0);
    assert_eq!(pcm.len(), 144_000);
    assert_tone_440(&pcm[4_800..43_200]);
    assert_tone_440(&pcm[57_600..134_400]);
}

#[test]
fn tempo_map_split_and_seek_of_a_stretched_file_match_continuous_playback() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, track) = tone_project(dir.path(), &[0]);
    edit_timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    set_file_bpm(&mut session, 120.);
    set_tempo_points(&mut session, &[(0, 150.), (1_920, 90.)]);
    let whole = render_from(&session, RATE_HZ, 0);
    let clip = session.clips()[0].id();
    edit(
        &mut session,
        Operation::Split {
            clips: vec![clip],
            at: time(33_333),
        },
    );
    assert_eq!(session.clips().len(), 2);
    assert_audio(&render_from(&session, RATE_HZ, 0), &whole);
    // Both sides of the split, a tile join and the tempo step.
    for start in [20_000, 33_333, 38_400, 47_999, 70_001] {
        assert_audio(
            &render_from(&session, RATE_HZ, start),
            &whole[start as usize..],
        );
    }
}
