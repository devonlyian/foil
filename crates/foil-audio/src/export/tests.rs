use std::{fs, path::Path};

use foil_dsp::{
    loudness::{LoudnessMeasurement, LoudnessMeter},
    wav::{SampleFormat, WavInfo, WavReader},
};
use foil_project::session::{
    ChannelId, Command, CompSelection, Param, PcmFormat, Placement, RecordedPass, RecordedTrack,
    automation::{AutomationOp, AutomationPoint, Interpolation},
    effects::BuiltInEffect,
    midi::{MidiClipInput, NoteInput},
    routing::{RoutingEdit, RoutingOp},
    storage::{read_project, write_recovery},
};

use super::*;
use crate::{project::tests::*, streaming::PAGE_FRAMES};

pub(crate) fn settings(
    range: Option<Range<Time>>,
    rate_hz: u32,
    depth: ExportDepth,
) -> ExportSettings {
    ExportSettings {
        range: range.map_or(ExportRange::SONG, ExportRange::Span),
        rate_hz,
        depth,
        mastering: true,
    }
}

fn job(session: &Session, settings: &ExportSettings) -> ExportJob {
    match ExportJob::prepare(session, settings) {
        Ok(job) => job,
        Err(error) => panic!("export was refused: {error}"),
    }
}

fn refused(session: &Session, settings: &ExportSettings) -> ExportError {
    match ExportJob::prepare(session, settings) {
        Ok(_) => panic!("export was not refused"),
        Err(error) => error,
    }
}

fn run(job: ExportJob, path: &Path) -> Result<ExportSummary, ExportError> {
    let mut run = job.start(path, None)?;
    while !run.is_complete() {
        run = run.advance(4_097)?;
    }
    run.finish()
}

pub(crate) fn read_wav(path: &Path) -> (WavInfo, Vec<[f32; 2]>) {
    let mut reader = WavReader::open(path).unwrap();
    let info = *reader.info();
    assert_eq!(info.channels, 2);
    let mut frames = vec![[0.0; 2]; info.frame_count as usize];
    assert_eq!(
        reader.read_at(0, frames.as_flattened_mut()).unwrap(),
        frames.len()
    );
    (info, frames)
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

pub(crate) fn sources(session: &Session) -> Vec<ChannelId> {
    session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .filter(|id| id.is_source())
        .collect()
}

pub(crate) fn session_with(sources: Vec<foil_project::session::SourceInfo>) -> Session {
    let mut session = Session::empty();
    import(&mut session, sources, Time::ZERO, Placement::SeparateTracks);
    session
}

#[test]
fn fade_export_matches_seek_at_both_rates_without_mutating_wav_sources() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let dir = tempfile::tempdir().unwrap();
    let (session, _, originals) = fade_project(dir.path());
    let hash = |path: &Path| {
        let mut digest = DefaultHasher::new();
        fs::read(path).unwrap().hash(&mut digest);
        digest.finish()
    };
    let before = originals.each_ref().map(|path| hash(path));
    for hz in [44_100, 48_000] {
        let start = Time::from_frames(1991, RATE_HZ).unwrap();
        let stop = Time::from_frames(2157, RATE_HZ).unwrap();
        let path = dir.path().join(format!("fade-{hz}.wav"));
        let export = settings(Some(start..stop), hz, ExportDepth::Float32);
        run(job(&session, &export), &path).unwrap();
        let first = start.frame_at(hz).unwrap();
        let frames = (stop.frame_at(hz).unwrap() - first) as usize;
        assert_audio(
            &read_wav(&path).1,
            &render_from(&session, hz, first)[..frames],
        );
    }
    assert_eq!(originals.each_ref().map(|path| hash(path)), before);
}

#[test]
fn float_export_matches_playback_at_44_1_and_48_khz() {
    let dir = tempfile::tempdir().unwrap();
    let a = write_wav(&dir.path().join("a.wav"), 44_100, 22_050, ramp);
    let b = write_wav(&dir.path().join("b.wav"), RATE_HZ, 30_000, |_| {
        [8192, -4096]
    });
    let mut session = session_with(vec![a, b]);
    let tracks = sources(&session);
    for (param, value) in [
        (Param::Gain(tracks[0]), -6.),
        (Param::Pan(tracks[1]), 40.),
        (Param::Gain(ChannelId::Master), -3.),
    ] {
        session.execute(Command::Set(param, value)).unwrap();
    }
    for hz in [44_100, 48_000] {
        let path = dir.path().join(format!("mix {hz}.wav"));
        let summary = run(
            job(&session, &settings(None, hz, ExportDepth::Float32)),
            &path,
        )
        .unwrap();
        let (info, exported) = read_wav(&path);
        let frames = session.end_time().frame_at(hz).unwrap();
        assert_eq!(info.sample_rate_hz, hz);
        assert_eq!(info.sample_format, SampleFormat::Float32);
        assert_eq!(info.frame_count, frames);
        assert_eq!(summary.frame_count, frames);
        assert!(!summary.clipped());
        assert_audio(&exported, &render_from(&session, hz, 0));
    }
}

#[test]
fn automation_float_exports_match_pcm_and_hold_the_prepared_curve_at_both_rates() {
    let dir = tempfile::tempdir().unwrap();
    for hz in [44_100, 48_000] {
        let (mut session, track) = automation_stereo_project(dir.path(), hz);
        let (first, last) = (u64::from(hz / 4), u64::from(hz * 3 / 4));
        let at = |frame| Time::from_frames(frame, hz).unwrap();
        let full = job(&session, &settings(None, hz, ExportDepth::Float32));
        let excerpt = job(
            &session,
            &settings(Some(at(first)..at(last)), hz, ExportDepth::Float32),
        );

        edit_automation(
            &mut session,
            Param::Gain(track),
            AutomationOp::Replace {
                pulse: 1920,
                point: AutomationPoint::new(1920, -24., Interpolation::Linear),
            },
        );
        let changed = job(
            &session,
            &settings(Some(at(first)..at(last)), hz, ExportDepth::Float32),
        );

        let expected: Vec<_> = (0..2 * u64::from(hz))
            .map(|frame| automation_stereo_pcm(frame, hz))
            .collect();
        for (name, export, pcm) in [
            ("full", full, expected.as_slice()),
            ("excerpt", excerpt, &expected[first as usize..last as usize]),
        ] {
            let path = dir.path().join(format!("automation-{name}-{hz}.wav"));
            let summary = run(export, &path).unwrap();
            let (info, actual) = read_wav(&path);
            assert_eq!(info.sample_rate_hz, hz);
            assert_eq!(info.sample_format, SampleFormat::Float32);
            assert_eq!(summary.frame_count, pcm.len() as u64);
            assert_audio(&actual, pcm);
        }
        let path = dir.path().join(format!("automation-changed-{hz}.wav"));
        run(changed, &path).unwrap();
        // At the 0.5 s midpoint the two gain points now interpolate to −18 dB.
        let midpoint = ((last - first) / 2) as usize;
        assert_audio(
            &read_wav(&path).1[midpoint..midpoint + 1],
            &[[0.25 * 10_f32.powf(-18. / 20.); 2]],
        );
    }
}

#[test]
fn piano_export_leaves_half_of_a_worker_stack_free() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("piano.wav");
    on_half_a_worker_stack(|| {
        let mut session = Session::empty();
        add_piano(
            &mut session,
            MidiClipInput::new(
                "Note",
                0,
                960,
                vec![NoteInput::new(0, 60, 0, 960, 96)],
                vec![],
            ),
        );
        run(
            job(&session, &settings(None, 48_000, ExportDepth::Pcm16)),
            &path,
        )
        .unwrap();
    });
    assert_eq!(read_wav(&path).0.frame_count, 24_000);
}

#[test]
fn midi_wav_export_uses_the_same_partial_render_and_mix() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(&dir.path().join("guide.wav"), RATE_HZ, RATE_HZ, |_| {
        [4096, -8192]
    });
    let guide = session_with(vec![wav.clone()]);
    let mut session = session_with(vec![wav]);
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Piano",
            0,
            1920,
            vec![NoteInput::new(0, 69, 0, 1440, 127)],
            vec![],
        ),
    );
    let tracks = sources(&session);
    for hz in [44_100, 48_000] {
        let first = 4097;
        let last = 20_000;
        let at = |frame| Time::from_frames(frame, hz).unwrap();
        let settings = settings(Some(at(first)..at(last)), hz, ExportDepth::Float32);
        let path = dir.path().join(format!("piano {hz}.wav"));
        let baseline = render_from(&session, hz, 0);
        run(job(&session, &settings), &path).unwrap();
        assert_audio(&read_wav(&path).1, &baseline[first as usize..last as usize]);
        assert!(baseline.iter().any(|frame| (*frame)[0] != 0.125));

        session.execute(Command::Mute(tracks[1])).unwrap();
        run(job(&session, &settings), &path).unwrap();
        let guide_pcm = render_from(&guide, hz, first);
        assert_audio(&read_wav(&path).1, &guide_pcm[..(last - first) as usize]);
        session.execute(Command::Mute(tracks[1])).unwrap();

        session.execute(Command::Solo(tracks[1])).unwrap();
        run(job(&session, &settings), &path).unwrap();
        for ((solo, mixed), guide) in read_wav(&path)
            .1
            .into_iter()
            .zip(&baseline[first as usize..last as usize])
            .zip(guide_pcm)
        {
            assert!((solo[0] + guide[0] - mixed[0]).abs() <= 1e-6);
            assert!((solo[1] + guide[1] - mixed[1]).abs() <= 1e-6);
        }
        session.execute(Command::Solo(tracks[1])).unwrap();
    }
}

#[test]
fn au_instrument_render_export_keeps_captured_device_and_never_publishes_its_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mix.wav");
    let mut session = Session::empty();
    let track = add_unavailable_instrument(&mut session);
    let settings = settings(Some(time(4097)..time(4609)), RATE_HZ, ExportDepth::Float32);
    let captured = job(&session, &settings);
    let edit = RoutingEdit::new(
        &session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: None,
        },
    );
    session.execute(Command::Routing(edit)).unwrap();

    assert!(matches!(run(captured, &path), Err(ExportError::Effects(_))));
    assert!(entries(dir.path()).is_empty());
    run(job(&session, &settings), &path).unwrap();
    let (_, samples) = read_wav(&path);
    assert_eq!(samples.len(), 512);
    assert!(samples.iter().any(|sample| sample[0].abs() > 1e-4));
}

#[test]
fn only_the_active_comp_plays_and_exports_after_reopening() {
    const LENGTH: u64 = 257;
    let dir = tempfile::tempdir().unwrap();
    let source = |name, sample: [f32; 2]| {
        let path = dir.path().join(name);
        let mut writer = WavWriter::new(
            File::create(&path).unwrap(),
            WavSpec {
                sample_rate_hz: RATE_HZ,
                sample_format: SampleFormat::Float32,
                frame_count: LENGTH * 2,
            },
        )
        .unwrap();
        writer.write_frames(&[sample; LENGTH as usize]).unwrap();
        writer
            .write_frames(&[[-sample[1], -sample[0]]; LENGTH as usize])
            .unwrap();
        drop(writer.finish().unwrap());
        let path = path.canonicalize().unwrap();
        let meta = fs::metadata(&path).unwrap();
        foil_project::session::SourceInfo::new(
            path,
            meta.len(),
            meta.modified().unwrap(),
            RATE_HZ,
            2,
            LENGTH * 2,
            PcmFormat::F32,
        )
    };
    let first = source("a.wav", [0.25, -0.125]);
    let other = source("b.wav", [0.25, -0.5]);
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = sources(&session)[0];
    for (source, source_start, active) in [
        (first.clone(), Time::ZERO, true),
        (other.clone(), time(LENGTH), false),
    ] {
        let pass = RecordedPass::new(
            session.origin(),
            session.revision(),
            Time::ZERO..time(LENGTH),
            vec![RecordedTrack::new(track, source, source_start)],
        )
        .with_activation(active);
        session.execute(Command::RecordPass(pass)).unwrap();
    }

    let settings = settings(None, RATE_HZ, ExportDepth::Float32);
    let baseline = dir.path().join("baseline.wav");
    let snapshot = session.to_project_file().unwrap();
    let offline =
        Session::from_project_file(snapshot, None, vec![Some(first.clone()), None]).unwrap();
    let err = job(&offline, &settings)
        .start(other.path(), None)
        .err()
        .unwrap();
    assert!(matches!(err, ExportError::SourceMedia));
    run(job(&offline, &settings), &baseline).unwrap();
    assert_eq!(read_wav(&baseline).1, vec![[0.25, -0.125]; LENGTH as usize]);

    let cut = 113;
    let selection = CompSelection::new(&session, session.takes()[1].id(), time(cut)..time(LENGTH));
    session.execute(Command::Comp(selection)).unwrap();
    let saved = dir.path().join("song.foil-recovery");
    write_recovery(session.to_project_file().unwrap(), &saved, saved.parent()).unwrap();
    let file = read_project(&saved).unwrap();
    let resolved = file.resolve_media(saved.parent(), |path| {
        [&first, &other]
            .into_iter()
            .find(|source| source.path() == path)
            .cloned()
    });
    let restored = Session::from_project_file(file, saved.parent(), resolved).unwrap();
    let exported = dir.path().join("comp.wav");
    run(job(&restored, &settings), &exported).unwrap();
    let (_, samples) = read_wav(&exported);
    let [fade] = restored.crossfades() else {
        panic!("the comp transition must survive reload")
    };
    assert_eq!(
        Time::from_ticks(fade.before_ticks)
            .frame_at(RATE_HZ)
            .unwrap(),
        cut
    );
    assert_eq!(
        Time::from_ticks(fade.after_ticks)
            .frame_at(RATE_HZ)
            .unwrap(),
        240 - cut
    );
    // The 113-frame left body shifts the full 5 ms transition toward the right.
    let expected: Vec<_> = (0..LENGTH)
        .map(|frame| {
            let phase = std::f64::consts::FRAC_PI_2 * frame.min(239) as f64 / 239.;
            let value = (0.25 * phase.cos() + 0.5 * phase.sin()) as f32;
            [value, -value / 2.]
        })
        .collect();
    assert_audio(&samples, &expected);
    assert_audio(&samples, &render_from(&restored, RATE_HZ, 0));
}

#[test]
fn pcm16_export_of_a_unity_stereo_mix_is_bit_exact() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    let session = session_with(vec![write_wav(&source, RATE_HZ, 9_000, ramp)]);
    let path = dir.path().join("mix.wav");
    run(
        job(&session, &settings(None, RATE_HZ, ExportDepth::Pcm16)),
        &path,
    )
    .unwrap();
    let exported = fs::read(&path).unwrap();
    assert_eq!(exported.len(), 44 + 36_000);
    assert_eq!(exported[44..], fs::read(&source).unwrap()[44..]);
}

#[test]
fn silence_after_the_song_adds_no_tail() {
    let dir = tempfile::tempdir().unwrap();
    // Too short to have a loudness, then long enough.
    for frames in [9_000, RATE_HZ] {
        let source = dir.path().join(format!("source-{frames}.wav"));
        let session = session_with(vec![write_wav(&source, RATE_HZ, frames, ramp)]);
        let [short, long] = [0, 10].map(|tail_seconds| {
            let path = dir.path().join(format!("tail-{frames}-{tail_seconds}.wav"));
            let settings = ExportSettings {
                mastering: true,
                range: ExportRange::Song { tail_seconds },
                rate_hz: RATE_HZ,
                depth: ExportDepth::Pcm24,
            };
            let summary = run(job(&session, &settings), &path).unwrap();
            assert_eq!(summary.frame_count, u64::from(frames));
            assert_eq!(summary.loudness, Some(file_loudness(&path)));
            (fs::read(path).unwrap(), summary.loudness.unwrap())
        });
        assert!(short.0 == long.0, "the tail changed the file");
        assert_eq!(short.1, long.1);
        assert_eq!(short.1.integrated_lufs().is_some(), frames == RATE_HZ);
    }
}

fn file_loudness(path: &Path) -> LoudnessMeasurement {
    let (info, frames) = read_wav(path);
    let mut meter = LoudnessMeter::new(info.sample_rate_hz).unwrap();
    meter.add_frames(frames.as_flattened()).unwrap();
    meter.finish().unwrap()
}

#[test]
fn the_summary_measures_what_each_depth_holds_near_its_smallest_step() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    let mut session = session_with(vec![write_wav(&source, RATE_HZ, 4_800, |_| [1, -1])]);
    let track = session.clips()[0].channel();
    let path = dir.path().join("mix.wav");
    // A 16-bit step with a further 48 dB cut is about one 24-bit step.
    for track_db in [0., -48.] {
        session
            .execute(Command::Set(Param::Gain(track), track_db))
            .unwrap();
        for gain_db in [-12., -4.] {
            session
                .execute(Command::Set(Param::Gain(ChannelId::Master), gain_db))
                .unwrap();
            for depth in [ExportDepth::Pcm16, ExportDepth::Pcm24, ExportDepth::Float32] {
                let export = job(&session, &settings(None, RATE_HZ, depth));
                let summary = run(export, &path).unwrap();
                assert_eq!(summary.loudness, Some(file_loudness(&path)), "{depth:?}");
            }
        }
    }
}

#[test]
fn silence_held_back_is_measured_only_if_the_file_keeps_it() {
    let tone: Vec<[f32; 2]> = (0..RATE_HZ)
        .map(|frame| [(frame as f32 * 0.13).sin() * 0.5; 2])
        .collect();
    let (first, second) = tone.split_at(tone.len() / 2);
    let measured = |meter: FileMeter| meter.meter.finish().unwrap();
    let expected = |frames: &[[f32; 2]]| {
        let mut meter = FileMeter::new(RATE_HZ, ExportDepth::Pcm16).unwrap();
        meter.add(frames, frames.len()).unwrap();
        measured(meter)
    };
    let held = || {
        let mut meter = FileMeter::new(RATE_HZ, ExportDepth::Pcm16).unwrap();
        meter.add(first, 1_000).unwrap();
        meter
    };

    assert_eq!(measured(held()), expected(&first[..1_000]));
    let mut meter = held();
    meter.add(second, second.len()).unwrap();
    assert_eq!(measured(meter), expected(&tone));

    let silence = [[0.; 2]; 2300];
    let mut meter = held();
    meter.add(&silence, 0).unwrap();
    meter.add(second, second.len()).unwrap();
    assert_eq!(
        measured(meter),
        expected(&[first, &silence, second].concat())
    );
}

#[test]
fn range_export_covers_the_requested_frames_and_pads_past_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_with(vec![write_wav(
        &dir.path().join("source.wav"),
        RATE_HZ,
        48_000,
        |_| [8192, -4096],
    )]);
    let path = dir.path().join("range.wav");
    let range = Some(time(12_000)..time(60_000));
    run(
        job(&session, &settings(range, RATE_HZ, ExportDepth::Float32)),
        &path,
    )
    .unwrap();
    let (info, exported) = read_wav(&path);
    assert_eq!(info.frame_count, 48_000);
    assert!(
        exported[..36_000]
            .iter()
            .all(|&frame| frame == [0.25, -0.125])
    );
    assert!(exported[36_000..].iter().all(|&frame| frame == [0.0; 2]));

    let empty = Some(time(12_000)..time(12_000));
    assert!(matches!(
        refused(&session, &settings(empty, RATE_HZ, ExportDepth::Float32)),
        ExportError::EmptyRange
    ));
}

#[test]
fn pcm_clips_like_playback_and_float_keeps_the_overshoot() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session_with(vec![write_wav(
        &dir.path().join("loud.wav"),
        RATE_HZ,
        4_800,
        |_| [24_576, -24_576],
    )]);
    let track = sources(&session)[0];
    session
        .execute(Command::Set(Param::Gain(track), 6.))
        .unwrap();
    let expected = 0.75 * 10f32.powf(6.0 / 20.0);

    let pcm = dir.path().join("pcm.wav");
    let summary = run(
        job(&session, &settings(None, RATE_HZ, ExportDepth::Pcm24)),
        &pcm,
    )
    .unwrap();
    assert!(summary.clipped());
    assert!((summary.peak - expected).abs() <= 1e-5, "{}", summary.peak);
    let (_, exported) = read_wav(&pcm);
    assert!(
        exported
            .iter()
            .all(|&frame| frame == [8_388_607.0 / 8_388_608.0, -1.0])
    );

    let float = dir.path().join("float.wav");
    let summary = run(
        job(&session, &settings(None, RATE_HZ, ExportDepth::Float32)),
        &float,
    )
    .unwrap();
    assert!(!summary.clipped());
    let (_, exported) = read_wav(&float);
    assert!(exported.iter().all(|frame| {
        (frame[0] - expected).abs() <= 1e-5 && (frame[1] + expected).abs() <= 1e-5
    }));
}

#[test]
fn refusals_happen_before_any_file_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.wav");
    let info = write_wav(&source, RATE_HZ, 4_800, ramp);
    let original = fs::read(&source).unwrap();
    let before = entries(dir.path());
    let whole = settings(None, RATE_HZ, ExportDepth::Pcm24);

    assert!(matches!(
        refused(&Session::empty(), &whole),
        ExportError::Empty
    ));

    let mut muted = session_with(vec![info.clone()]);
    muted.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert!(matches!(refused(&muted, &whole), ExportError::MasterMuted));

    let session = session_with(vec![info]);
    let missing =
        Session::from_project_file(session.to_project_file().unwrap(), None, vec![None]).unwrap();
    assert!(matches!(
        refused(&missing, &whole),
        ExportError::MissingMedia { count: 1 }
    ));

    assert!(matches!(
        refused(&session, &settings(None, 22_050, ExportDepth::Pcm24)),
        ExportError::Rate(22_050)
    ));

    let error = run(job(&session, &whole), &source).err().unwrap();
    assert!(matches!(error, ExportError::SourceMedia), "{error}");
    assert_eq!(fs::read(&source).unwrap(), original);
    assert_eq!(entries(dir.path()), before);
}

#[test]
fn a_failed_discarded_or_dropped_export_leaves_the_destination_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("원본 source.wav");
    let session = session_with(vec![write_wav(&source, RATE_HZ, 48_000, ramp)]);
    let destination = dir.path().join("mix.wav");
    fs::write(&destination, b"keep me").unwrap();
    let whole = settings(None, RATE_HZ, ExportDepth::Pcm24);
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let assert_untouched = || {
        assert_eq!(fs::read(&destination).unwrap(), b"keep me");
        let names = entries(dir.path());
        assert!(
            names.iter().all(|name| !name.contains(".tmp-")),
            "{names:?}"
        );
        // A settled export leaves nothing for the next launch to sweep.
        assert_eq!(entries(records.path()), Vec::<String>::new());
    };

    let run = job(&session, &whole)
        .start(&destination, Some(&journal))
        .unwrap();
    assert_eq!(entries(records.path()).len(), 1);
    run.advance(PAGE_FRAMES as u64).unwrap().discard().unwrap();
    assert_untouched();

    let run = job(&session, &whole)
        .start(&destination, Some(&journal))
        .unwrap();
    drop(run.advance(PAGE_FRAMES as u64).unwrap());
    assert_untouched();

    let run = job(&session, &whole)
        .start(&destination, Some(&journal))
        .unwrap();
    let run = run.advance(PAGE_FRAMES as u64).unwrap();
    assert_eq!(run.done_frames(), PAGE_FRAMES as u64);
    let moved = dir.path().join("moved.wav");
    fs::rename(&source, &moved).unwrap();
    let error = run.advance(PAGE_FRAMES as u64).err().unwrap();
    assert!(
        matches!(&error, ExportError::Media(message) if message.contains("원본 source.wav")),
        "{error}"
    );
    assert_untouched();
}

#[test]
fn the_next_sweep_removes_what_a_killed_export_left_and_spares_running_ones() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_with(vec![write_wav(
        &dir.path().join("source.wav"),
        RATE_HZ,
        48_000,
        ramp,
    )]);
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let whole = settings(None, RATE_HZ, ExportDepth::Pcm24);

    // A killed process releases its lock but leaves the record and the unfinished file.
    let killed = dir.path().join(".killed.wav.tmp-4242-7");
    fs::write(&killed, b"partial").unwrap();
    journal.record_killed_export(&killed).unwrap();
    // A record never names a user's file for deletion, whatever it says.
    let kept = dir.path().join("mix.wav");
    fs::write(&kept, b"keep me").unwrap();
    journal.record_killed_export(&kept).unwrap();

    let running = job(&session, &whole)
        .start(&dir.path().join("running.wav"), Some(&journal))
        .unwrap()
        .advance(PAGE_FRAMES as u64)
        .unwrap();
    let running_temp = entries(dir.path())
        .into_iter()
        .find(|name| name.starts_with(".running.wav.tmp-"))
        .unwrap();

    let leftovers = journal.sweep();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert!(!killed.exists());
    assert_eq!(fs::read(&kept).unwrap(), b"keep me");
    assert!(dir.path().join(&running_temp).exists());
    assert_eq!(entries(records.path()).len(), 1);

    let mut running = running;
    while !running.is_complete() {
        running = running.advance(48_000).unwrap();
    }
    running.finish().unwrap();
    assert_eq!(entries(records.path()), Vec::<String>::new());
}

#[test]
fn stem_files_are_named_after_their_channels() {
    let long = "가".repeat(100);
    let files = stem_files("Song", ["Kick", "kick", "A/B:C", "...", &long].into_iter());
    assert_eq!(
        files[..4],
        [
            "Song - Kick.wav",
            "Song - kick 2.wav",
            "Song - A_B_C.wav",
            "Song - _.wav",
        ]
    );
    let longest = stem_files(&long, [long.as_str(); 2].into_iter());
    for file in [&files[4], &longest[1]] {
        assert!(file.len() <= 231 && file.ends_with(".wav"), "{file}");
        assert!(file.contains("가"));
    }
}

/// Two short tracks named a and b, whose sources are in `directory`.
fn two_tracks(directory: &Path) -> Session {
    session_with(
        ["a", "b"]
            .map(|name| write_wav(&directory.join(format!("{name}.wav")), RATE_HZ, 9_000, ramp))
            .to_vec(),
    )
}

fn stem_job(session: &Session) -> ExportJob {
    let channels = sources(session).into_iter().collect();
    let settings = settings(None, RATE_HZ, ExportDepth::Pcm24);
    ExportJob::prepare_stems(session, &settings, &channels, "Song").unwrap()
}

#[test]
fn stems_appear_together_or_not_at_all() {
    let media = tempfile::tempdir().unwrap();
    let session = two_tracks(media.path());
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let start = || {
        stem_job(&session)
            .start(dir.path(), Some(&journal))
            .unwrap()
            .advance(PAGE_FRAMES as u64)
            .unwrap()
    };
    let assert_finished = |folders: &[&str]| {
        assert_eq!(entries(dir.path()), folders);
        assert_eq!(entries(records.path()), Vec::<String>::new());
    };

    let running = start();
    let names = entries(dir.path());
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with(".Song Stems.tmp-"), "{names:?}");
    let summary = running.advance(u64::MAX).unwrap().finish().unwrap();
    assert_eq!(summary.path, dir.path().join("Song Stems"));
    assert_eq!((summary.stems, summary.frame_count), (2, 9_000));
    assert_finished(&["Song Stems"]);
    assert_eq!(entries(&summary.path), ["Song - a.wav", "Song - b.wav"]);
    for name in entries(&summary.path) {
        assert_eq!(read_wav(&summary.path.join(name)).0.frame_count, 9_000);
    }

    let again = start().advance(u64::MAX).unwrap().finish().unwrap();
    assert_eq!(again.path, dir.path().join("Song Stems 2"));
    assert_finished(&["Song Stems", "Song Stems 2"]);

    start().discard().unwrap();
    assert_finished(&["Song Stems", "Song Stems 2"]);
    drop(start());
    assert_finished(&["Song Stems", "Song Stems 2"]);

    let running = start();
    fs::rename(media.path().join("b.wav"), media.path().join("c.wav")).unwrap();
    let error = running.advance(u64::MAX).err().unwrap();
    assert!(matches!(error, ExportError::Media(_)), "{error}");
    assert_finished(&["Song Stems", "Song Stems 2"]);
}

#[test]
fn a_sweep_removes_only_the_stems_of_a_killed_export() {
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let [killed, shared] = [1, 2].map(|id| {
        let folder = dir.path().join(format!(".Song Stems.tmp-{id}-2"));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.wav"), b"partial").unwrap();
        journal.record_killed_export(&folder).unwrap();
        folder
    });
    fs::write(shared.join("notes.txt"), b"keep me").unwrap();

    let leftovers = journal.sweep();
    assert!(!killed.exists());
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");
    assert_eq!(leftovers[0].path, shared);
    assert_eq!(entries(&shared), ["notes.txt"]);
    assert_eq!(entries(records.path()).len(), 1);
}

#[test]
fn stem_choices_are_checked_before_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let session = two_tracks(dir.path());
    let whole = settings(None, RATE_HZ, ExportDepth::Pcm24);
    let prepare = |session: &Session, channels: Vec<ChannelId>| {
        ExportJob::prepare_stems(session, &whole, &channels.into_iter().collect(), "Song")
    };
    assert!(matches!(
        prepare(&session, vec![]),
        Err(ExportError::NoStems)
    ));
    let removed = ChannelId::Track(9_999);
    assert!(matches!(
        prepare(&session, vec![removed]),
        Err(ExportError::NoStems)
    ));
    let [a, b] = sources(&session)[..] else {
        panic!("two tracks")
    };
    let job = prepare(&session, vec![removed, b]).unwrap();
    assert_eq!(job.stems.unwrap().files, ["Song - b.wav"]);

    let mut soloed = two_tracks(dir.path());
    soloed.execute(Command::Solo(b)).unwrap();
    assert!(matches!(
        prepare(&soloed, vec![a]),
        Err(ExportError::SilencedStems)
    ));

    let mut full = Session::empty();
    for _ in 0..MAX_STEMS {
        full.execute(Command::AddAudioTrack).unwrap();
    }
    let all: Vec<_> = full.channels().iter().map(|channel| channel.id()).collect();
    assert_eq!(all.len(), 129);
    assert!(matches!(
        prepare(&full, all),
        Err(ExportError::TooManyStems)
    ));
}

#[test]
fn a_sweep_removes_a_record_a_crash_left_while_writing_it_but_spares_a_live_writer() {
    use std::{fs::File, time::SystemTime};

    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let writing = |name: &str, age| {
        let path = records
            .path()
            .join(format!("{name}.{}", journal::WRITING_EXTENSION));
        let file = File::create_new(&path).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
        file
    };
    let stale = journal::WRITING_STALE_AFTER * 2;
    drop(writing("crashed", stale));
    // A writer is unlocked only for the instant after creating its record.
    drop(writing("creating", std::time::Duration::ZERO));
    let held = writing("held", stale);
    held.try_lock().unwrap();

    let leftovers = journal.sweep();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    assert_eq!(
        entries(records.path()),
        [
            format!("creating.{}", journal::WRITING_EXTENSION),
            format!("held.{}", journal::WRITING_EXTENSION),
        ]
    );
}

#[test]
fn a_sweep_reports_a_file_it_cannot_remove_and_keeps_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    // A non-empty directory under the unfinished file's name cannot be removed as a file.
    let stuck = dir.path().join(".stuck.wav.tmp-4242-9");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("inside"), b"x").unwrap();
    journal.record_killed_export(&stuck).unwrap();

    for _ in 0..2 {
        let leftovers = journal.sweep();
        assert_eq!(leftovers.len(), 1, "{leftovers:?}");
        assert_eq!(leftovers[0].path, stuck);
        assert_eq!(entries(records.path()).len(), 1);
    }
}

/// Mastering on, with an equalizer that turns the mix up by 6 dB.
fn master_louder(session: &mut Session) {
    let insert = RoutingOp::Insert {
        channel: ChannelId::Mastering,
        index: 0,
        unit: BuiltInEffect::Equalizer.unit(),
    };
    for op in [RoutingOp::Mastering(true), insert] {
        let edit = RoutingEdit::new(session, op);
        session.execute(Command::Routing(edit)).unwrap();
    }
    let output = BuiltInEffect::Equalizer.parameter(0).unwrap();
    session
        .execute(Command::SetEffect {
            device: session.mastering().unwrap().inserts()[0],
            values: vec![(output, 6.)],
        })
        .unwrap();
}

#[test]
fn mastering_is_left_out_on_request_and_never_reaches_stems() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = two_tracks(dir.path());
    // Headroom, so the mastering limiter leaves the louder mix alone.
    session
        .execute(Command::Set(Param::Gain(ChannelId::Master), -12.))
        .unwrap();
    let with = settings(None, RATE_HZ, ExportDepth::Float32);
    let without = ExportSettings {
        mastering: false,
        ..with.clone()
    };
    let mix = |session: &Session, settings: &ExportSettings, name: &str| {
        let path = dir.path().join(name);
        run(job(session, settings), &path).unwrap();
        read_wav(&path).1
    };
    let stems = |session: &Session| {
        let summary = run(stem_job(session), dir.path()).unwrap();
        entries(&summary.path)
            .iter()
            .map(|file| read_wav(&summary.path.join(file)).1)
            .collect::<Vec<_>>()
    };

    let dry = mix(&session, &with, "dry.wav");
    let dry_stems = stems(&session);
    master_louder(&mut session);

    assert_eq!(mix(&session, &without, "left out.wav"), dry);
    assert_eq!(stems(&session), dry_stems);
    let peak = |frames: &[[f32; 2]]| {
        frames
            .as_flattened()
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
    };
    let gain = peak(&mix(&session, &with, "mastered.wav")) / peak(&dry);
    assert!((gain - 10_f32.powf(6. / 20.)).abs() < 0.01, "{gain}");
}

#[test]
fn the_summary_measures_the_clipped_file_and_names_a_target_only_for_a_mastered_song() {
    let dir = tempfile::tempdir().unwrap();
    let square = |frame: u32| {
        [if (frame / 24).is_multiple_of(2) {
            30_000
        } else {
            -30_000
        }; 2]
    };
    let mut session = session_with(vec![write_wav(
        &dir.path().join("square.wav"),
        RATE_HZ,
        RATE_HZ,
        square,
    )]);
    session
        .execute(Command::Set(Param::Gain(ChannelId::Master), 6.))
        .unwrap();
    let path = dir.path().join("mix.wav");
    let whole = settings(None, RATE_HZ, ExportDepth::Pcm24);

    let summary = run(job(&session, &whole), &path).unwrap();
    assert!(summary.clipped());
    assert_eq!(summary.target_lufs, None);
    assert_eq!(summary.loudness, Some(file_loudness(&path)));

    master_louder(&mut session);
    let target =
        |settings: &ExportSettings| run(job(&session, settings), &path).unwrap().target_lufs;
    assert_eq!(target(&whole), Some(-14.));
    let second = settings(
        Some(Time::ZERO..session.end_time()),
        RATE_HZ,
        ExportDepth::Pcm24,
    );
    assert_eq!(target(&second), None);
    assert_eq!(
        target(&ExportSettings {
            mastering: false,
            ..whole.clone()
        }),
        None
    );
    let stems = run(stem_job(&session), dir.path()).unwrap();
    assert_eq!((stems.loudness, stems.target_lufs), (None, None));
}
