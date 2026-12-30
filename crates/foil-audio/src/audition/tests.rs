use std::{cell::Cell, f32::consts::TAU, path::Path};

use foil_project::session::{
    Command, ImportBatch, Param, Placement,
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
    effects::BuiltInEffect,
    midi::{MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, NoteInput},
    routing::{RoutingEdit, RoutingOp},
    timing::TimingChange,
};

use super::*;
use crate::{
    AudioEngine, BufferChoice, ExportDepth, ExportJob, ExportRange, ExportSettings, InputChoice,
    InputRoute, InputSetup, ManualOutput, MidiInputRoute, MidiInputSource, PlaybackState,
    RecordSchedule, RecordingDestination, RecordingPlan, TrackInput,
    project::tests::{
        add_piano, add_unavailable_instrument, assert_audio, edit_timing, import,
        on_half_a_worker_stack, set_marker, set_tempo_points, time, write_wav,
    },
    reference::tests::{tone, write as write_reference},
};

const RATE: u32 = 48_000;

fn wav(path: &Path, frames: u32, sample: impl Fn(u32) -> [i16; 2]) -> Session {
    let mut session = Session::empty();
    import(
        &mut session,
        vec![write_wav(path, RATE, frames, sample)],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    session
}

fn piano() -> Session {
    let mut session = Session::empty();
    let clip = MidiClipInput::new(
        "Eight bars",
        0,
        30_720,
        vec![NoteInput::new(0, 69, 0, 960, 96)],
        vec![],
    );
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips: vec![clip],
            }],
        )))
        .unwrap();
    session
}

fn render(a: &Session, b: &Session, frames: Range<u64>) -> AuditionPair {
    AuditionJob::prepare(a, b, time(frames.start)..time(frames.end), RATE, None)
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap()
}

fn pump(output: &mut ManualOutput) {
    while output.pump() {}
}

fn sample(output: &mut ManualOutput) -> [f32; 2] {
    let mut sample = [f32::NAN; 2];
    output.render(&mut sample, 2);
    sample
}

#[test]
fn audition_half_open_impulses_and_end_do_not_leak_adjacent_samples() {
    let dir = tempfile::tempdir().unwrap();
    let source = wav(&dir.path().join("edges.wav"), 20, |frame| match frame {
        4 => [8192, -8192],
        9 => [-16_384, 16_384],
        3 | 10 => [30_000; 2],
        _ => [0; 2],
    });
    let pair = render(&source, &source, 4..10);
    assert!(
        pair.report()
            .original
            .iter()
            .all(|side| side.integrated_lufs().is_none())
    );
    assert!(!pair.report().matched);
    assert_eq!(pair.frame_count(), 6);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_click(true);
    engine.start_audition(pair, false).unwrap();
    pump(&mut output);
    let mut pcm = [[0.; 2]; 7];
    output.render(pcm.as_flattened_mut(), 2);
    assert_eq!(pcm[0], [0.25, -0.25]);
    assert_audio(&pcm[1..5], &[[0.; 2]; 4]);
    assert_eq!(pcm[5], [-0.5, 0.5]);
    assert_eq!(pcm[6], [0.; 2]);
    let status = engine.poll().audition.unwrap();
    assert_eq!(status.state, AuditionState::Ended);
    assert_eq!(status.offset_frames, 6);
    assert_eq!(output.output_starts(), 1);
}

#[test]
fn audition_wraps_both_sides_and_retargets_a_five_millisecond_ramp() {
    let dir = tempfile::tempdir().unwrap();
    let a = wav(&dir.path().join("a.wav"), 3, |i| [4096 * (i as i16 + 1); 2]);
    let b = wav(&dir.path().join("b.wav"), 3, |i| {
        [-4096 * (i as i16 + 1); 2]
    });
    let pair = render(&a, &b, 0..3);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.start_audition(pair, true).unwrap();
    pump(&mut output);
    assert_eq!(sample(&mut output), [0.125; 2]);
    engine.select_audition(AuditionSide::B);
    assert!(!engine.poll().audition.unwrap().heard_b);
    let mut rising = [[0.0; 2]; 73];
    output.render(rising.as_flattened_mut(), 2);
    for (i, frame) in rising.iter().enumerate() {
        let amplitude = (1 + (i + 1) % 3) as f32 / 8.;
        assert_audio(
            &[*frame],
            &[[amplitude * (1. - 2. * (i + 1) as f32 / 240.); 2]],
        );
    }
    assert!(engine.poll().audition.unwrap().heard_b);
    engine.select_audition(AuditionSide::A);
    let mut falling = [[0.0; 2]; 4097];
    output.render(falling.as_flattened_mut(), 2);
    for (i, frame) in falling.iter().enumerate() {
        let amplitude = (1 + (i + 74) % 3) as f32 / 8.;
        let blend = (73. / 240.) * (1. - (i + 1).min(240) as f32 / 240.);
        assert_audio(&[*frame], &[[amplitude * (1. - 2. * blend); 2]]);
    }
    let status = engine.poll();
    assert_eq!(status.dropouts, 0);
    let audition = status.audition.unwrap();
    assert_eq!(audition.side, AuditionSide::A);
    assert_eq!(audition.offset_frames, (74 + 4097) % 3);
}

#[test]
fn piano_audition_leaves_half_of_a_worker_stack_free() {
    on_half_a_worker_stack(|| {
        let song = piano();
        assert_eq!(render(&song, &song, 0..4_800).frame_count(), 4_800);
    });
}

#[test]
fn audition_silent_baseline_against_new_eight_bar_piano() {
    let baseline = Session::empty();
    let proposal = piano();
    let end = proposal.end_time().frame_at(RATE).unwrap();
    let pair = render(&baseline, &proposal, 0..end);
    assert_eq!(pair.frame_count(), 768_000);
    assert_eq!(
        pair.report().original[0].true_peak_dbtp(),
        f64::NEG_INFINITY
    );
    assert!(!pair.report().matched);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&baseline).unwrap();
    engine.start_audition(pair, false).unwrap();
    pump(&mut output);
    let mut pcm = [[0.0; 2]; 512];
    output.render(pcm.as_flattened_mut(), 2);
    assert!(pcm.iter().all(|frame| *frame == [0.; 2]));
    engine.select_audition(AuditionSide::B);
    output.render(pcm.as_flattened_mut(), 2);
    assert!(pcm[240..].iter().any(|frame| frame[0].abs() > 0.01));
    assert!(engine.poll().audition.unwrap().heard_b);
    engine.stop_audition();
    assert_eq!(engine.poll().state, PlaybackState::Stopped);
    assert!(baseline.clips().is_empty());
}

#[test]
fn audition_matches_loudness_without_changing_export_and_reuses_a() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = wav(&dir.path().join("tone.wav"), 2 * RATE, |frame| {
        let value = (8192. * (TAU * 440. * frame as f32 / RATE as f32).sin()).round() as i16;
        [value; 2]
    });
    let quieter = Session::from_project_file(
        source.to_project_file().unwrap(),
        None,
        source
            .media_sources()
            .iter()
            .map(|source| Some(source.fingerprint().clone()))
            .collect(),
    )
    .unwrap();
    let mut cache = AuditionCache::default();
    let range = Time::ZERO..time(2 * u64::from(RATE));
    let initial = AuditionJob::prepare(&quieter, &source, range.clone(), RATE, None)
        .unwrap()
        .render(&mut cache, || false, |_, _| {})
        .unwrap();
    source
        .execute(Command::Set(Param::Gain(ChannelId::Master), 6.))
        .unwrap();
    let pair = AuditionJob::prepare(&quieter, &source, range, RATE, None)
        .unwrap()
        .render(&mut cache, || false, |_, _| {})
        .unwrap();
    assert!(Arc::ptr_eq(&initial.audio[0], &pair.audio[0]));
    assert!(!Arc::ptr_eq(&initial.audio[1], &pair.audio[1]));
    let report = pair.report();
    let lufs_diff = |levels: [LoudnessMeasurement; 2]| {
        levels[1].integrated_lufs().unwrap() - levels[0].integrated_lufs().unwrap()
    };
    assert!((lufs_diff(report.original) - 6.).abs() < 0.01);
    assert!(lufs_diff(report.adjusted).abs() <= 0.5 && report.matched);
    assert_eq!(report.gains[0], 1.);
    assert!(report.gains[1] < 1.);
    let settings = ExportSettings {
        mastering: true,
        range: ExportRange::SONG,
        rate_hz: RATE,
        depth: ExportDepth::Float32,
    };
    let export_peak = |name, session| {
        let job = ExportJob::prepare(session, &settings).unwrap();
        let frames = job.frame_count();
        job.start(&dir.path().join(name), None)
            .unwrap()
            .advance(frames)
            .unwrap()
            .finish()
            .unwrap()
            .peak
    };
    let export_difference = 20.
        * (export_peak("b-export.wav", &source) / export_peak("a-export.wav", &quieter)).log10();
    assert!((export_difference - 6.).abs() < 0.001);
    // An unchanged plan must not let a physically replaced source pass a cache hit.
    std::fs::write(dir.path().join("tone.wav"), b"not the original").unwrap();
    assert!(matches!(
        AuditionJob::prepare(
            &quieter,
            &source,
            Time::ZERO..time(2 * u64::from(RATE)),
            RATE,
            None
        )
        .unwrap()
        .render(&mut cache, || false, |_, _| {}),
        Err(AuditionError::Media(_))
    ));
}

fn side_samples(pair: &AuditionPair, side: usize) -> Vec<[f32; 2]> {
    let mut samples = vec![[0.; 2]; pair.frame_count() as usize];
    let mut bytes = Box::new([0; PAGE_FRAMES * FRAME_BYTES]);
    for (page, block) in samples.chunks_mut(PAGE_FRAMES).enumerate() {
        let first = (page * PAGE_FRAMES) as u64;
        read_samples(&pair.audio[side], first, block, 1., &mut bytes).unwrap();
    }
    samples
}

#[test]
fn mastering_audition_holds_the_dry_and_mastered_exports_of_a_delayed_middle_range() {
    const RANGE: Range<u64> = 12_000..20_000;
    const IMPULSE: u64 = 15_000;
    let dir = tempfile::tempdir().unwrap();
    let mut session = wav(&dir.path().join("impulse.wav"), RATE, |frame| {
        if u64::from(frame) == IMPULSE {
            [8192; 2]
        } else {
            [0; 2]
        }
    });
    let range = time(RANGE.start)..time(RANGE.end);
    let off = |session: &Session| {
        matches!(
            AuditionJob::mastering(session, range.clone(), RATE),
            Err(AuditionError::Audio(AudioError::Plan(_)))
        )
    };
    assert!(off(&session), "there is no stage to compare yet");
    let route = |session: &mut Session, op| {
        let edit = RoutingEdit::new(session, op);
        session.execute(Command::Routing(edit)).unwrap();
    };
    route(&mut session, RoutingOp::Mastering(true));
    // Ahead of the limiter, a linear-phase equalizer that turns the song down.
    route(
        &mut session,
        RoutingOp::Insert {
            channel: ChannelId::Mastering,
            index: 0,
            unit: BuiltInEffect::Equalizer.unit(),
        },
    );
    let parameter = |address| BuiltInEffect::Equalizer.parameter(address).unwrap();
    session
        .execute(Command::SetEffect {
            device: session.mastering().unwrap().inserts()[0],
            values: vec![(parameter(0), -6.), (parameter(1), 1.)],
        })
        .unwrap();

    let pair = AuditionJob::mastering(&session, range.clone(), RATE)
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap();
    let sides = [side_samples(&pair, 0), side_samples(&pair, 1)];
    let gains = [1., 10_f32.powf(-6. / 20.)];
    for ((mastering, side), gain) in [false, true].into_iter().zip(&sides).zip(gains) {
        // An error that both sides shared would still move them off the source's impulse.
        let loudest = (0..side.len())
            .max_by(|&a, &b| side[a][0].abs().total_cmp(&side[b][0].abs()))
            .unwrap();
        assert_eq!(loudest as u64, IMPULSE - RANGE.start);
        assert!((side[loudest][0] - 0.25 * gain).abs() < 1e-3);

        let path = dir.path().join(format!("mastered-{mastering}.wav"));
        let settings = ExportSettings {
            mastering,
            range: ExportRange::Span(range.clone()),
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
        let mut exported = vec![[0.; 2]; side.len()];
        let mut reader = foil_dsp::wav::WavReader::open(&path).unwrap();
        assert_eq!(
            reader.read_at(0, exported.as_flattened_mut()).unwrap(),
            side.len()
        );
        assert_eq!(*side, exported, "mastering: {mastering}");
    }

    route(&mut session, RoutingOp::Mastering(false));
    assert!(off(&session), "a stage that is off changes nothing");
}

fn edit_automation(session: &mut Session, param: Param, op: AutomationOp) {
    session
        .execute(Command::Automation(AutomationEdit::new(session, param, op)))
        .unwrap();
}

fn audition_first_frame(pair: &AuditionPair) -> [f32; 2] {
    let mut bytes = [0; FRAME_BYTES];
    pair.audio[0].read(0, &mut bytes).unwrap();
    let [left, right] = *bytes.as_chunks::<4>().0.first_chunk().unwrap();
    [f32::from_le_bytes(left), f32::from_le_bytes(right)]
}

#[test]
fn soloing_a_nested_group_plays_its_tracks_and_no_others() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        vec![
            write_wav(&dir.path().join("member.wav"), RATE, 64, |_| [8192; 2]),
            write_wav(&dir.path().join("outside.wav"), RATE, 64, |_| [4096; 2]),
        ],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let member = session.channels()[0].id();
    // The member plays into Inner, which plays into Outer.
    for name in ["Outer", "Inner"] {
        let group = RoutingOp::AddGroup {
            name: name.into(),
            members: vec![member],
        };
        session
            .execute(Command::Routing(RoutingEdit::new(&session, group)))
            .unwrap();
    }
    let outer = session
        .channels()
        .iter()
        .find(|channel| channel.name() == "Outer")
        .unwrap()
        .id();
    let pair = AuditionJob::prepare(&session, &session, Time::ZERO..time(64), RATE, Some(outer))
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap();
    assert_audio(&[audition_first_frame(&pair)], &[[0.25; 2]]);
}

#[test]
fn automation_audition_keeps_curves_for_original_slots_after_solo_and_mute() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        vec![
            write_wav(&dir.path().join("first.wav"), RATE, 64, |_| [4096; 2]),
            write_wav(&dir.path().join("second.wav"), RATE, 64, |_| [8192; 2]),
        ],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let first = session.channels()[0].id();
    let second = session.channels()[1].id();
    for (param, value) in [
        (Param::Pan(first), -100.),
        (Param::Pan(second), 100.),
        (Param::Gain(second), -6.),
    ] {
        edit_automation(
            &mut session,
            param,
            AutomationOp::Insert(AutomationPoint::new(0, value, Interpolation::Linear)),
        );
    }
    let expected = [[0., 0.25 * 10_f32.powf(-6. / 20.)]];
    let mut cache = AuditionCache::default();
    let listen = |session: &Session, solo, cache: &mut AuditionCache| {
        AuditionJob::prepare(session, session, Time::ZERO..time(64), RATE, solo)
            .unwrap()
            .render(cache, || false, |_, _| {})
            .unwrap()
    };
    let soloed = listen(&session, Some(second), &mut cache);
    assert_audio(&[audition_first_frame(&soloed)], &expected);
    session.execute(Command::Mute(first)).unwrap();
    let muted = listen(&session, None, &mut cache);
    assert_audio(&[audition_first_frame(&muted)], &expected);
}

#[test]
fn comparing_one_track_keeps_its_muted_key_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    import(
        &mut session,
        vec![
            write_wav(&dir.path().join("kick.wav"), RATE, 4_864, |_| [16_384; 2]),
            write_wav(&dir.path().join("bass.wav"), RATE, 4_864, |_| [3_277; 2]),
        ],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let kick = session.channels()[0].id();
    let bass = session.channels()[1].id();
    let route = |session: &mut Session, operation| {
        session
            .execute(Command::Routing(RoutingEdit::new(session, operation)))
            .unwrap();
    };
    let insert = RoutingOp::Insert {
        channel: bass,
        index: 0,
        unit: BuiltInEffect::Compressor.unit(),
    };
    route(&mut session, insert);
    let device = session.channel(bass).unwrap().inserts()[0];
    let sidechain = RoutingOp::SetSidechain {
        channel: bass,
        device,
        source: Some(kick),
    };
    route(&mut session, sidechain);
    session.execute(Command::Mute(kick)).unwrap();

    for solo in [Some(bass), None] {
        let pair = AuditionJob::prepare(&session, &session, time(4_800)..time(4_864), RATE, solo)
            .unwrap()
            .render(&mut AuditionCache::default(), || false, |_, _| {})
            .unwrap();
        // The kick is 11.98 dB over the threshold, at a ratio of 3.
        let [left, _] = audition_first_frame(&pair);
        let expected = 0.1 * 10_f32.powf(-7.986 / 20.);
        assert!((left - expected).abs() < 1e-3, "{solo:?}: {left}");
    }
}

#[test]
fn automation_audition_cache_tracks_curve_edits_and_wav_tempo() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = wav(&dir.path().join("constant.wav"), 24_064, |_| [8192; 2]);
    session.execute(Command::SetTempo(120)).unwrap();
    let param = Param::Gain(session.clips()[0].channel());
    let point = |pulse, value| AutomationPoint::new(pulse, value, Interpolation::Linear);
    edit_automation(&mut session, param, AutomationOp::Insert(point(0, -12.)));
    edit_automation(&mut session, param, AutomationOp::Insert(point(1920, 0.)));
    let mut cache = AuditionCache::default();
    let listen = |session: &Session, cache: &mut AuditionCache| {
        AuditionJob::prepare(session, session, time(24_000)..time(24_064), RATE, None)
            .unwrap()
            .render(cache, || false, |_, _| {})
            .unwrap()
    };
    let expected = |db: f32| [[0.25 * 10_f32.powf(db / 20.); 2]];
    let original = listen(&session, &mut cache);
    assert_audio(&[audition_first_frame(&original)], &expected(-6.));
    edit_automation(
        &mut session,
        param,
        AutomationOp::Replace {
            pulse: 1920,
            point: point(1920, -6.),
        },
    );
    let edited = listen(&session, &mut cache);
    assert_audio(&[audition_first_frame(&edited)], &expected(-9.));
    session.execute(Command::SetTempo(60)).unwrap();
    let slower = listen(&session, &mut cache);
    assert_audio(&[audition_first_frame(&slower)], &expected(-10.5));
}

#[test]
fn tempo_map_audition_cache_follows_later_tempo_changes_and_ignores_markers() {
    let mut session = Session::empty();
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Part",
            0,
            9_600,
            vec![NoteInput::new(0, 60, 0, 960, 100)],
            vec![],
        ),
    );
    set_tempo_points(&mut session, &[(0, 120.), (7_680, 60.)]);
    let prepare = |session: &Session| SidePlan::prepare(session, &(0..128), RATE, None).unwrap().0;
    let original = prepare(&session);
    set_marker(&mut session, "Verse", 960);
    assert!(original.same_mix(&prepare(&session)));
    // Both maps sound alike inside the compared range.
    set_tempo_points(&mut session, &[(0, 120.), (7_680, 90.)]);
    assert!(!original.same_mix(&prepare(&session)));
}

#[test]
fn au_instrument_render_audition_remaps_later_slots_without_preparing_excluded_units() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let instrument = add_unavailable_instrument(&mut session);
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Guide",
            0,
            1920,
            vec![NoteInput::new(0, 60, 0, 960, 100)],
            vec![],
        ),
    );
    let piano = session.clips().last().unwrap().channel();
    let (external, _) = SidePlan::prepare(&session, &(32..128), RATE, Some(instrument)).unwrap();
    let [Some(slot)] = &external.plan.mix.routing.instruments[..] else {
        panic!("the retained instrument must be in the compressed slot");
    };
    assert_eq!(
        Some(slot.device),
        session.channel(instrument).unwrap().instrument_device()
    );

    let pair = AuditionJob::prepare(&session, &session, time(32)..time(128), RATE, Some(piano))
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap();
    assert!(
        audition_first_frame(&pair)
            .into_iter()
            .any(|sample| sample != 0.)
    );
}

#[test]
fn au_instrument_render_audition_invalidates_same_named_settings_changes() {
    let mut session = Session::empty();
    let track = add_unavailable_instrument(&mut session);
    let device = session.channel(track).unwrap().instrument_device().unwrap();
    let prepare = |session: &Session| SidePlan::prepare(session, &(0..128), RATE, None).unwrap().0;
    let original = prepare(&session);
    let edit = RoutingEdit::new(
        &session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::from([1]),
            own: Arc::default(),
            version: None,
        },
    );
    session.execute(Command::Routing(edit)).unwrap();
    let edited = prepare(&session);
    assert!(!original.same_mix(&edited));
    assert!(edited.same_mix(&prepare(&session)));
}

#[test]
fn audition_discards_a_cancelled_result_at_publication() {
    let dir = tempfile::tempdir().unwrap();
    let a = wav(&dir.path().join("a.wav"), 64, |_| [4096; 2]);
    let b = wav(&dir.path().join("b.wav"), 64, |_| [8192; 2]);
    let edit_generation = Cell::new(1);
    let mut cache = AuditionCache::default();
    let result = AuditionJob::prepare(&a, &b, Time::ZERO..time(64), RATE, None)
        .unwrap()
        .render(
            &mut cache,
            || edit_generation.get() != 1,
            |done, total| {
                if done == total {
                    edit_generation.set(2);
                }
            },
        );
    assert!(matches!(result, Err(AuditionError::Cancelled)));
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    assert!(!output.pump());
    assert_eq!(sample(&mut output), [0.; 2]);
    assert!(engine.poll().audition.is_none());
}

#[test]
fn audition_refuses_missing_audible_media_but_honors_mute_solo_and_range() {
    let dir = tempfile::tempdir().unwrap();
    let source = wav(&dir.path().join("offline.wav"), 32, |_| [16_384; 2]);
    let mut missing =
        Session::from_project_file(source.to_project_file().unwrap(), None, vec![None]).unwrap();
    let online = wav(&dir.path().join("online.wav"), 64, |_| [4096; 2]);
    let track = missing.clips()[0].channel();
    let mut cache = AuditionCache::default();
    let range = Time::ZERO..time(32);
    assert!(
        matches!(AuditionJob::prepare(&missing, &online, range.clone(), RATE, None).unwrap()
        .render(&mut cache, || false, |_, _| {}), Err(AuditionError::Media(message)) if message.contains("offline.wav"))
    );
    let past_missing = render(&missing, &online, 32..64);
    assert_eq!(
        past_missing.report().original[0].true_peak_dbtp(),
        f64::NEG_INFINITY
    );
    missing.execute(Command::AddAudioTrack).unwrap();
    let other_track = missing
        .channels()
        .iter()
        .find(|c| c.id().is_source() && c.id() != track)
        .unwrap()
        .id();
    missing.execute(Command::Solo(other_track)).unwrap();
    let solo = AuditionJob::prepare(&missing, &online, range.clone(), RATE, Some(track))
        .unwrap()
        .render(&mut cache, || false, |_, _| {})
        .unwrap();
    assert_eq!(
        solo.report().original[0].true_peak_dbtp(),
        f64::NEG_INFINITY
    );
    missing.execute(Command::Solo(other_track)).unwrap();
    missing.execute(Command::Mute(ChannelId::Master)).unwrap();
    let muted = render(&missing, &online, 0..32);
    assert_eq!(
        muted.report().original[0].true_peak_dbtp(),
        f64::NEG_INFINITY
    );
    assert!(matches!(
        AuditionJob::prepare(
            &missing,
            &online,
            Time::ZERO..Time::from_ticks(1),
            RATE,
            None
        ),
        Err(AuditionError::EmptyRange)
    ));
    assert!(matches!(
        AuditionJob::prepare(&missing, &online, time(64)..time(96), RATE, None),
        Err(AuditionError::Empty)
    ));
}

#[test]
fn audition_close_restores_playback_but_stop_and_panic_do_not() {
    let dir = tempfile::tempdir().unwrap();
    let song = wav(&dir.path().join("song.wav"), 24_000, |i| {
        if i == 23_999 { [16_384; 2] } else { [8192; 2] }
    });
    let a = wav(&dir.path().join("a.wav"), 4, |_| [4096; 2]);
    let pair = render(&a, &a, 0..4);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&song).unwrap();
    engine.set_loop(Some(Time::ZERO..time(24_000))).unwrap();
    engine.seek(time(23_998));
    engine.play().unwrap();
    pump(&mut output);
    assert_eq!(sample(&mut output), [0.25; 2]);
    engine.start_audition(pair.clone(), true).unwrap();
    assert_eq!(sample(&mut output), [0.; 2]);
    pump(&mut output);
    assert_eq!(sample(&mut output), [0.125; 2]);
    assert_eq!(engine.poll().position(), time(23_999));
    engine.stop_audition();
    assert_eq!(sample(&mut output), [0.; 2]);
    pump(&mut output);
    assert_eq!(sample(&mut output), [0.5; 2]);
    assert_eq!(sample(&mut output), [0.25; 2]);
    assert_eq!(engine.poll().position(), time(1));
    assert_eq!(output.output_starts(), 1);
    for panic in [false, true] {
        engine.play().unwrap();
        pump(&mut output);
        let position = engine.poll().position();
        engine.start_audition(pair.clone(), true).unwrap();
        sample(&mut output);
        pump(&mut output);
        assert_eq!(sample(&mut output), [0.125; 2]);
        if panic {
            engine.panic_output();
            assert_eq!(sample(&mut output), [0.; 2]);
            assert!(engine.poll().panic_latched);
            assert!(matches!(
                engine.start_audition(pair.clone(), true),
                Err(AudioError::PanicLatched)
            ));
            engine.resume_output();
        } else {
            engine.stop();
        }
        engine.stop_audition();
        pump(&mut output);
        assert_eq!(sample(&mut output), [0.; 2]);
        let status = engine.poll();
        assert!(status.audition.is_none());
        assert_eq!(status.state, PlaybackState::Stopped);
        assert_eq!(status.position(), position);
    }
}

#[test]
fn audition_output_loss_and_temporary_read_errors_close_silently() {
    let dir = tempfile::tempdir().unwrap();
    let source = wav(&dir.path().join("audio.wav"), 4096, |_| [8192; 2]);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&source).unwrap();
    for truncate in [true, false] {
        let pair = render(&source, &source, 0..4096);
        engine.play().unwrap();
        pump(&mut output);
        assert_eq!(sample(&mut output), [0.25; 2]);
        if truncate {
            pair.audio[1].file.lock().unwrap().set_len(0).unwrap();
        }
        engine.start_audition(pair, true).unwrap();
        sample(&mut output);
        pump(&mut output);
        if !truncate {
            assert_eq!(sample(&mut output), [0.25; 2]);
            output.disconnect_output();
        }
        assert_eq!(sample(&mut output), [0.; 2]);
        let failed = engine.poll().audition.unwrap();
        assert_eq!(failed.state, AuditionState::Fault);
        let failure = failed.failure.unwrap();
        assert!(
            if truncate {
                failure.contains("read comparison audio")
            } else {
                failure.contains("output")
            },
            "{failure}"
        );
        engine.stop_audition();
        pump(&mut output);
        assert_eq!(sample(&mut output), [0.; 2]);
        assert_eq!(engine.poll().state, PlaybackState::Stopped);
    }
}

#[test]
fn audition_refuses_monitoring_midi_recording_and_pending_output_rate_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = wav(&dir.path().join("audio.wav"), 4096, |_| [8192; 2]);
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::AddTrack {
                name: "Piano".into(),
                clips: vec![],
            }],
        )))
        .unwrap();
    let pair = render(&session, &session, 0..1024);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    pump(&mut output);
    let choices = engine.poll();
    let track = session.clips()[0].channel();
    let setup = InputSetup::new(
        InputChoice::new(
            choices.input_catalog.devices[0].id.clone(),
            1,
            BufferChoice::Default,
        ),
        vec![TrackInput::new(track, InputRoute::Mono(0), false, true)],
        0,
    );
    engine.set_input(Some(setup)).unwrap();
    assert!(
        matches!(engine.start_audition(pair.clone(), false), Err(AudioError::Plan(message)) if message.contains("monitoring"))
    );
    engine.set_input(None).unwrap();
    pump(&mut output);
    let piano = session
        .channels()
        .iter()
        .find(|channel| channel.is_instrument())
        .unwrap()
        .id();
    let route = MidiInputRoute {
        track: piano,
        source: MidiInputSource::ComputerKeyboard,
        channel: None,
        monitor: true,
        mode: MidiRecordMode::Merge,
    };
    engine.set_midi_input(Some(route.clone())).unwrap();
    assert!(
        matches!(engine.start_audition(pair.clone(), false), Err(AudioError::Plan(message)) if message.contains("MIDI"))
    );
    engine.set_midi_input(None).unwrap();
    let mut selected = choices.selected.unwrap();
    selected.rate_hz = 44_100;
    engine.select_output(selected).unwrap();
    assert!(
        matches!(engine.start_audition(pair.clone(), false), Err(AudioError::Plan(message)) if message.contains("output change"))
    );
    pump(&mut output);
    assert_eq!(
        engine.audition_rate(),
        AuditionRate {
            rate_hz: 44_100,
            analysis_only: false
        }
    );
    assert!(
        matches!(engine.start_audition(pair.clone(), false), Err(AudioError::Plan(message)) if message.contains("Render the comparison again"))
    );
    let record = || {
        RecordingPlan::midi(
            &session,
            route.clone(),
            RecordSchedule::new(Time::ZERO, None, None, 0, false),
            RecordingDestination::new(dir.path().join("recovery"), None),
        )
        .unwrap()
    };
    engine.start_recording(record()).unwrap();
    assert!(matches!(
        engine.start_audition(pair, false),
        Err(AudioError::RecordingBusy)
    ));
    engine.stop_recording();
    while output.pump_recording() {}
    assert!(engine.take_recording_result().is_some());

    let pair = AuditionJob::prepare(&session, &session, Time::ZERO..time(128), 44_100, None)
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap();
    engine.start_audition(pair, false).unwrap();
    assert!(
        matches!(engine.start_recording(record()), Err(AudioError::Plan(message)) if message.contains("comparison"))
    );
}

fn against(
    song: &Session,
    range: Range<u64>,
    reference: &Path,
    start: u64,
) -> Result<AuditionPair, AuditionError> {
    let reference = Arc::new(ReferenceAudio::open(reference, || false)?);
    AuditionJob::against_reference(
        song,
        time(range.start)..time(range.end),
        reference,
        time(start),
        RATE,
    )?
    .render(&mut AuditionCache::default(), || false, |_, _| {})
}

#[test]
fn a_louder_reference_is_turned_down_to_the_song() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let song = dir.path().join("song.wav");
    write_reference(&song, RATE, 2, tone(RATE, 8, -43.));
    import(
        &mut session,
        vec![crate::probe_wav(&song).unwrap()],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    for rate_hz in [48_000, 44_100] {
        let path = dir.path().join(format!("{rate_hz}.wav"));
        write_reference(&path, rate_hz, 2, tone(rate_hz, 8, -23.));
        let pair = against(&session, 0..8 * u64::from(RATE), &path, 0).unwrap();
        let report = pair.report();
        let lufs = |side: LoudnessMeasurement| side.integrated_lufs().unwrap();
        assert!((lufs(report.original[1]) - lufs(report.original[0]) - 20.).abs() < 0.1);
        assert!(report.matched);
        assert!((lufs(report.adjusted[1]) - lufs(report.adjusted[0])).abs() <= 0.5);
        assert_eq!(report.gains[0], 1.);
        assert_eq!(pair.frame_count(), 8 * u64::from(RATE));
    }
}

#[test]
fn a_reference_plays_from_its_start_and_ends_the_comparison() {
    let dir = tempfile::tempdir().unwrap();
    let song = wav(&dir.path().join("song.wav"), 9_600, |_| [8192; 2]);
    let path = dir.path().join("reference.wav");
    write_reference(&path, RATE, 1, (0..3_000).map(|frame| frame as f32 / 8192.));
    let pair = against(&song, 100..4_900, &path, 500).unwrap();
    // Too short to measure, so both sides keep their level.
    assert_eq!(pair.report().gains, [1.; 2]);
    assert_eq!(pair.frame_count(), 2_500);
    let (mut engine, mut output) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.start_audition(pair, false).unwrap();
    pump(&mut output);
    assert_eq!(sample(&mut output), [0.25; 2]);
    engine.select_audition(AuditionSide::B);
    let mut pcm = [[0.; 2]; 2_499];
    output.render(pcm.as_flattened_mut(), 2);
    for (index, frame) in pcm.iter().enumerate().skip(240) {
        assert_audio(&[*frame], &[[(501 + index) as f32 / 8192.; 2]]);
    }
    assert_eq!(engine.poll().audition.unwrap().state, AuditionState::Ended);
}

#[test]
fn a_reference_comparison_needs_clips_and_sound_left_in_the_reference() {
    let dir = tempfile::tempdir().unwrap();
    let song = wav(&dir.path().join("song.wav"), 9_600, |_| [8192; 2]);
    let path = dir.path().join("reference.wav");
    write_reference(&path, RATE, 1, [0.5; 3_000]);
    assert!(matches!(
        against(&song, 0..4_800, &path, 3_000),
        Err(AuditionError::EmptyRange)
    ));
    assert!(matches!(
        against(&song, 9_600..14_400, &path, 0),
        Err(AuditionError::Empty)
    ));
    let reference = Arc::new(ReferenceAudio::open(&path, || false).unwrap());
    let job = |reference: &Arc<ReferenceAudio>| {
        AuditionJob::against_reference(
            &song,
            time(0)..time(4_800),
            Arc::clone(reference),
            Time::ZERO,
            RATE,
        )
        .unwrap()
    };
    let mut cache = AuditionCache::default();
    assert!(matches!(
        job(&reference).render(&mut cache, || true, |_, _| {}),
        Err(AuditionError::Cancelled)
    ));
    write_reference(&path, RATE, 1, [0.5; 2_000]);
    assert!(matches!(
        job(&reference).render(&mut cache, || false, |_, _| {}),
        Err(AuditionError::Reference(ReferenceAudioError::Changed(_)))
    ));
}

#[test]
fn tempo_map_audition_opens_covered_audio_only_when_it_sounds() {
    let dir = tempfile::tempdir().unwrap();
    let covered = dir.path().join("covered.wav");
    let mut session = wav(&covered, 600, |_| [4096; 2]);
    let track = session.clips()[0].channel();
    let top = write_wav(&dir.path().join("top.wav"), RATE, 600, |_| [8192; 2]);
    let batch = ImportBatch::new(
        session.origin(),
        session.revision(),
        vec![top],
        Time::ZERO,
        Placement::Sequence {
            target: Some(track),
        },
    )
    .with_layers(true);
    session.execute(Command::Import(batch)).unwrap();
    let mut cache = AuditionCache::default();
    let mut render = |session: &Session| {
        AuditionJob::prepare(session, session, time(0)..time(600), RATE, None)
            .unwrap()
            .render(&mut cache, || false, |_, _| {})
    };
    assert!(render(&session).is_ok());
    std::fs::remove_file(&covered).unwrap();
    // Neither the cached side nor the new one depends on the hidden file.
    assert!(render(&session).is_ok());
    edit_timing(&mut session, TimingChange::PlayOverlaps(track, true));
    assert!(matches!(render(&session), Err(AuditionError::Media(_))));
    session.execute(Command::Undo).unwrap();
    assert!(render(&session).is_ok());
}
