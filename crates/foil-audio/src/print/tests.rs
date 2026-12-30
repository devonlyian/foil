use std::{cell::Cell, fs, ops::Range, path::Path};

use foil_dsp::wav::{WavReader, WavSpec, WavWriter};
use foil_project::{
    session::{
        ChannelId, ClipId, Command, DeviceId, ImportBatch, Param, Placement,
        automation::{AutomationOp, AutomationPoint, Interpolation},
        editing::{ClipEdit, Edge, Operation, Selection},
        effects::BuiltInEffect,
        midi::{CcInput, MidiClipInput, MidiEdit, MidiOp, NoteInput},
        print::PrintKind,
        routing::{RoutingEdit, RoutingOp},
        timing::{AudioTempo, FileTiming, TimingChange},
    },
    time::{TICKS_PER_SECOND, TempoRate, Time},
};

use super::*;
use crate::{
    AudioEngine, ExportDepth, ExportJob,
    export::tests::{read_wav, session_with, settings, sources},
    project::{SessionMix, tests::*},
    streaming::PAGE_FRAMES,
};

fn route(session: &mut Session, op: RoutingOp) {
    session
        .execute(Command::Routing(RoutingEdit::new(session, op)))
        .unwrap();
}

fn insert(
    session: &mut Session,
    channel: ChannelId,
    effect: BuiltInEffect,
    values: &[(u64, f32)],
) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit: effect.unit(),
        },
    );
    let device = session.channel(channel).unwrap().inserts()[index];
    if !values.is_empty() {
        let values = values
            .iter()
            .map(|&(address, value)| (effect.parameter(address).unwrap(), value))
            .collect();
        session
            .execute(Command::SetEffect { device, values })
            .unwrap();
    }
    device
}

fn edit(session: &mut Session, operation: Operation) {
    let command = ClipEdit::new(session, operation);
    session.execute(Command::EditClips(command)).unwrap();
}

/// A float file, mono if `sample` gives the same value to both sides.
fn write_float(
    path: &Path,
    rate_hz: u32,
    mono: bool,
    frames: u64,
    sample: impl Fn(u64) -> [f32; 2],
) -> SourceInfo {
    let spec = WavSpec {
        sample_rate_hz: rate_hz,
        sample_format: SampleFormat::Float32,
        frame_count: frames,
    };
    let file = File::create(path).unwrap();
    let mut writer = if mono {
        WavWriter::new_mono(file, spec)
    } else {
        WavWriter::new(file, spec)
    }
    .unwrap();
    let samples: Vec<_> = (0..frames).map(sample).collect();
    writer.write_frames(&samples).unwrap();
    drop(writer.finish().unwrap());
    probe_wav(path).unwrap()
}

fn plan(session: &Session, tracks: &[ChannelId], rate_hz: u32, tail: Tail) -> PrintPlan {
    PrintPlan::tracks(session, PrintKind::Freeze, tracks, rate_hz, tail).unwrap()
}

fn print(plan: PrintPlan, root: &Path) -> Result<PrintedFiles, PrintError> {
    PrintJob::prepare(plan)?.run(root, None, || false, |_| {})
}

fn read(source: &SourceInfo) -> Vec<[f32; 2]> {
    let mut reader = WavReader::open(source.path()).unwrap();
    let channels = usize::from(source.channels());
    let mut samples = vec![0.; reader.info().frame_count as usize * channels];
    reader.read_at(0, &mut samples).unwrap();
    samples
        .chunks(channels)
        .map(|frame| [frame[0], frame[channels - 1]])
        .collect()
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The whole mix of `session` over `range`, without a device.
fn mix(session: &Session, directory: &Path, rate_hz: u32, end: Time) -> Vec<[f32; 2]> {
    let settings = settings(Some(Time::ZERO..end), rate_hz, ExportDepth::Float32);
    let path = directory.join("mix.wav");
    ExportJob::prepare(session, &settings)
        .unwrap()
        .start(&path, None)
        .unwrap()
        .advance(u64::MAX)
        .unwrap()
        .finish()
        .unwrap();
    let frames = read_wav(&path).1;
    fs::remove_file(&path).unwrap();
    frames
}

fn apply(session: &mut Session, mut printed: PrintedFiles) {
    let edit = printed.take_edit().unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
    printed.commit();
}

#[test]
fn printed_tracks_sound_like_the_live_ones_at_both_rates() {
    let dir = tempfile::tempdir().unwrap();
    let click = |frame: u64| if frame.is_multiple_of(997) { 0.8 } else { 0. };
    let wave = |frame: u64| (frame as f32 * 0.05).sin() * 0.4;
    let wide = write_float(&dir.path().join("wide.wav"), 44_100, false, 20_000, |at| {
        [click(at), wave(at)]
    });
    let narrow = write_float(&dir.path().join("narrow.wav"), 48_000, true, 24_000, |at| {
        [click(at) + wave(at) * 0.5; 2]
    });
    let keyed = write_float(&dir.path().join("keyed.wav"), 48_000, true, 30_000, |at| {
        [wave(at * 3); 2]
    });
    let mut session = Session::empty();
    // Not on a frame at either rate.
    for (source, at) in [(wide, 1_000_003), (narrow, 777), (keyed, 0)] {
        let at = Time::from_ticks(at);
        import(&mut session, vec![source], at, Placement::SeparateTracks);
    }
    let part = MidiClipInput::new(
        "Part",
        111,
        1_700,
        vec![
            NoteInput::new(0, 57, 0, 700, 100),
            NoteInput::new(0, 69, 333, 1_300, 90),
        ],
        vec![],
    );
    add_piano(&mut session, part);
    let [wide, narrow, keyed, piano] = sources(&session)[..] else {
        unreachable!()
    };
    let clip = session.clips()[0].id();
    for (param, value) in [
        (Param::ClipGain(clip), -4.),
        (Param::Gain(wide), -6.),
        (Param::Pan(narrow), 75.),
        (Param::Gain(keyed), 2.),
        (Param::Pan(keyed), -100.),
        (Param::Gain(piano), 3.),
        (Param::Pan(piano), 20.),
        (Param::Gain(ChannelId::Master), 3.),
    ] {
        session.execute(Command::Set(param, value)).unwrap();
    }
    edit(
        &mut session,
        Operation::SetFades {
            clip,
            fade_in: Time::from_ticks(3_000_001),
            fade_out: Time::from_ticks(2_000_000),
        },
    );
    edit(
        &mut session,
        Operation::Split {
            clips: vec![clip],
            at: Time::from_ticks(7_000_011),
        },
    );
    // Linear phase and the limiter delay the signal.
    insert(
        &mut session,
        wide,
        BuiltInEffect::Equalizer,
        &[(0, 3.), (1, 1.)],
    );
    insert(&mut session, wide, BuiltInEffect::Limiter, &[]);
    let compressor = insert(&mut session, keyed, BuiltInEffect::Compressor, &[(0, -40.)]);
    route(
        &mut session,
        RoutingOp::SetSidechain {
            channel: keyed,
            device: compressor,
            source: Some(narrow),
        },
    );
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: vec![wide, narrow],
        },
    );
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(wide),
            unit: BuiltInEffect::Delay.unit(),
        },
    );
    let fx = session
        .channels()
        .iter()
        .map(|channel| channel.id())
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap();
    route(
        &mut session,
        RoutingOp::Connect {
            source: narrow,
            target: fx,
        },
    );
    route(
        &mut session,
        RoutingOp::SendMode {
            source: narrow,
            target: fx,
            enabled: true,
            pre_fader: true,
            pan_locked: false,
        },
    );
    route(&mut session, RoutingOp::Mastering(true));
    for (pulse, value) in [(0, -9.), (900, 2.)] {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        edit_automation(
            &mut session,
            Param::Gain(narrow),
            AutomationOp::Insert(point),
        );
    }
    let all = [wide, narrow, keyed, piano];
    let end = Time::from_ticks(28_224_000);
    for hz in [44_100, 48_000] {
        let live = mix(&session, dir.path(), hz, end);
        assert!(live.iter().any(|frame| frame[0].abs() > 0.1));
        for kind in [PrintKind::Freeze, PrintKind::BounceTracks] {
            let mut session = session.song_snapshot().open();
            let plan = PrintPlan::tracks(&session, kind, &all, hz, Tail::Off).unwrap();
            let printed = print(plan, &dir.path().join("renders")).unwrap();
            let channels: Vec<_> = printed.sources().map(SourceInfo::channels).collect();
            assert_eq!(channels, [2, 1, 2, 1]);
            apply(&mut session, printed);
            if kind == PrintKind::Freeze {
                let (_, plan, _) = SessionMix::prepare(&session).unwrap();
                let routing = &plan.mix.routing;
                assert!(routing.instruments.is_empty());
                assert!(routing.sources.iter().all(Vec::is_empty));
            }
            assert_audio(&mix(&session, dir.path(), hz, end), &live);
            if kind == PrintKind::Freeze {
                let thaw = PrintEdit::unfreeze(&session, &all).unwrap();
                session.execute(Command::Print(Box::new(thaw))).unwrap();
            } else {
                session.execute(Command::Undo).unwrap();
            }
            assert_eq!(mix(&session, dir.path(), hz, end), live);
        }
    }
}

#[test]
fn tempo_map_prints_sound_like_the_live_tracks_across_a_tempo_change() {
    let dir = tempfile::tempdir().unwrap();
    let audio = write_float(&dir.path().join("audio.wav"), 48_000, true, 96_000, |at| {
        [(at as f32 * 0.05).sin() * 0.4; 2]
    });
    let mut session = Session::empty();
    import(
        &mut session,
        vec![audio],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    add_piano(
        &mut session,
        MidiClipInput::new(
            "Part",
            0,
            3_840,
            vec![
                NoteInput::new(0, 57, 0, 1_440, 100),
                NoteInput::new(0, 69, 1_920, 960, 90),
            ],
            vec![],
        ),
    );
    let [audio, piano] = sources(&session)[..] else {
        unreachable!()
    };
    // The change falls inside the first note, the curve and the delay's quarter note.
    set_tempo_points(&mut session, &[(0, 120.), (960, 60.), (2_400, 150.)]);
    insert(&mut session, piano, BuiltInEffect::Delay, &[(6, 50.)]);
    for (pulse, value) in [(480, -9.), (2_880, 2.)] {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        edit_automation(
            &mut session,
            Param::Gain(audio),
            AutomationOp::Insert(point),
        );
    }
    let end = session.tempo().time_at_pulse(3_840).unwrap();
    let all = [audio, piano];
    for hz in [44_100, 48_000] {
        let live = mix(&session, dir.path(), hz, end);
        for kind in [PrintKind::Freeze, PrintKind::BounceTracks] {
            let mut session = session.song_snapshot().open();
            let plan = PrintPlan::tracks(&session, kind, &all, hz, Tail::Off).unwrap();
            let printed = print(plan, &dir.path().join("renders")).unwrap();
            apply(&mut session, printed);
            assert_audio(&mix(&session, dir.path(), hz, end), &live);
        }
    }
}

#[test]
fn a_print_ignores_mute_and_solo_and_what_it_does_not_hear() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<_> = ["a", "b", "key"]
        .map(|name| write_wav(&dir.path().join(name), RATE_HZ, 9_000, ramp))
        .to_vec();
    let mut session = session_with(files);
    let [track, other, key] = sources(&session)[..] else {
        unreachable!()
    };
    session.execute(Command::Mute(track)).unwrap();
    session.execute(Command::Solo(other)).unwrap();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let missing = |session: &Session, clip: usize| {
        let file = session.to_project_file().unwrap();
        let sources = session.media_sources().iter().enumerate();
        let sources = sources.map(|(index, media)| {
            (index != clip && !media.is_offline()).then(|| media.fingerprint().clone())
        });
        Session::from_project_file(file, None, sources.collect()).unwrap()
    };
    session = missing(&session, 1);
    let printed = print(plan(&session, &[track], RATE_HZ, Tail::Off), dir.path()).unwrap();
    let frames = read(printed.sources().next().unwrap());
    let expected: Vec<_> = (0..9_000)
        .map(|frame| ramp(frame).map(|sample| f32::from(sample) / 32_768.))
        .collect();
    assert_audio(&frames, &expected);

    let device = insert(&mut session, track, BuiltInEffect::Compressor, &[]);
    route(
        &mut session,
        RoutingOp::SetSidechain {
            channel: track,
            device,
            source: Some(key),
        },
    );
    assert!(PrintJob::prepare(plan(&session, &[track], RATE_HZ, Tail::Off)).is_ok());
    session = missing(&session, 2);
    assert!(matches!(
        PrintJob::prepare(plan(&session, &[track], RATE_HZ, Tail::Off)),
        Err(PrintError::MissingMedia(1))
    ));
}

#[test]
fn a_print_tail_belongs_to_its_own_track() {
    let dir = tempfile::tempdir().unwrap();
    let second = RATE_HZ as usize;
    let tone = |frames| move |_| if frames == 0 { [0; 2] } else { [8_192; 2] };
    let mut session = session_with(vec![
        write_wav(&dir.path().join("one.wav"), RATE_HZ, RATE_HZ, tone(1)),
        write_wav(&dir.path().join("eight.wav"), RATE_HZ, 8 * RATE_HZ, tone(1)),
    ]);
    let track = sources(&session)[0];
    let length = |session: &Session, tail| {
        let printed = print(plan(session, &[track], RATE_HZ, tail), dir.path()).unwrap();
        let frames = read(printed.sources().next().unwrap());
        printed.discard().unwrap();
        frames
    };
    assert_eq!(length(&session, Tail::Off).len(), second);
    assert_eq!(length(&session, Tail::Auto(10)).len(), second);
    let fixed = length(&session, Tail::Fixed(2));
    assert_eq!(fixed.len(), 3 * second);
    assert!(fixed[second..].iter().all(|frame| *frame == [0.; 2]));

    // One echo each half second, 35 % of the one before.
    insert(&mut session, track, BuiltInEffect::Delay, &[(6, 50.)]);
    let short = length(&session, Tail::Fixed(2));
    let echo = length(&session, Tail::Auto(10));
    assert!(
        (3 * second..11 * second).contains(&echo.len()),
        "{}",
        echo.len()
    );
    assert_eq!(echo.last(), Some(&[0.; 2]));
    assert_eq!(short.last(), Some(&[0.; 2]));
    let faded = RATE_HZ as usize / 200;
    let same = 3 * second - faded;
    assert_eq!(short[..same], echo[..same]);
    assert!(
        echo[..echo.len() - faded]
            .iter()
            .rev()
            .take(second)
            .any(|frame| frame[0].abs() > 1e-5)
    );
    assert_eq!(entries(dir.path()), ["eight.wav", "one.wav"]);
}

#[test]
fn a_print_keeps_peaks_above_full_scale() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session_with(vec![write_wav(
        &dir.path().join("a.wav"),
        RATE_HZ,
        2_000,
        |_| [30_000; 2],
    )]);
    let track = sources(&session)[0];
    insert(&mut session, track, BuiltInEffect::Equalizer, &[(0, 12.)]);
    let printed = print(plan(&session, &[track], RATE_HZ, Tail::Off), dir.path()).unwrap();
    let frames = read(printed.sources().next().unwrap());
    assert!(frames.iter().any(|frame| frame[0] > 3.));
}

#[test]
fn a_print_appears_whole_or_not_at_all() {
    let media = tempfile::tempdir().unwrap();
    let session = session_with(
        ["a", "b"]
            .map(|name| write_wav(&media.path().join(name), RATE_HZ, 90_000, |_| [8_192; 2]))
            .to_vec(),
    );
    let dir = tempfile::tempdir().unwrap();
    let records = tempfile::tempdir().unwrap();
    let journal = ExportJournal::new(records.path().to_owned());
    let job = || PrintJob::prepare(plan(&session, &sources(&session), RATE_HZ, Tail::Off)).unwrap();
    let nothing: [String; 0] = [];
    let polls = Cell::new(0);
    let mut last = 0.;
    let mut kept = job()
        .run(
            dir.path(),
            Some(&journal),
            || {
                polls.set(polls.get() + 1);
                false
            },
            |done| {
                assert!(done >= last && done <= 1.);
                last = done;
            },
        )
        .unwrap();
    assert_eq!(last, 1.);
    assert!(polls.get() > 2 * 90_000 / PAGE_FRAMES);
    assert_eq!(entries(records.path()), nothing);
    let folder = entries(dir.path());
    assert_eq!(folder.len(), 1);
    assert_eq!(
        entries(&dir.path().join(&folder[0])),
        ["000001.wav", "000002.wav"]
    );
    // Every point at which it can be cancelled, from the first page to the last look.
    let total = polls.get();
    for stop in [1, 2, total / 2, total - 1, total] {
        polls.set(0);
        let result = job().run(
            dir.path(),
            Some(&journal),
            || {
                polls.set(polls.get() + 1);
                polls.get() >= stop
            },
            |done| assert!(done < 1.),
        );
        assert!(matches!(result, Err(PrintError::Cancelled)), "at {stop}");
        assert_eq!(entries(dir.path()), folder);
        assert_eq!(entries(records.path()), nothing);
    }

    let hidden = media.path().join("hidden");
    fs::rename(media.path().join("b"), &hidden).unwrap();
    assert!(matches!(
        job().run(dir.path(), Some(&journal), || false, |_| {}),
        Err(PrintError::Render(ExportError::Media(_)))
    ));
    assert_eq!(entries(dir.path()), folder);
    fs::rename(&hidden, media.path().join("b")).unwrap();

    let second = print(
        plan(&session, &sources(&session), RATE_HZ, Tail::Off),
        dir.path(),
    )
    .unwrap();
    assert_eq!(entries(dir.path()).len(), 2);
    second.discard().unwrap();
    assert_eq!(entries(dir.path()), folder);
    // Published files have no record, so a later launch keeps them.
    assert!(journal.sweep().is_empty());
    kept.commit();
    kept.discard().unwrap();
    assert_eq!(entries(dir.path()), folder);
}

#[test]
fn a_print_refuses_spans_without_frames_and_files_beyond_riff() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session_with(vec![write_wav(
        &dir.path().join("a.wav"),
        RATE_HZ,
        2_000,
        ramp,
    )]);
    let track = sources(&session)[0];
    let clip = session.clips()[0].id();
    edit(
        &mut session,
        Operation::Trim {
            clip,
            edge: Edge::End,
            at: Time::from_ticks(200),
        },
    );
    assert!(matches!(
        PrintJob::prepare(plan(&session, &[track], RATE_HZ, Tail::Off)),
        Err(PrintError::Render(ExportError::EmptyRange))
    ));
    import(
        &mut session,
        vec![probe_wav(&dir.path().join("a.wav")).unwrap()],
        Time::from_ticks(28_224_000 * 60 * 60 * 24),
        Placement::Sequence {
            target: Some(track),
        },
    );
    assert!(matches!(
        PrintJob::prepare(plan(&session, &[track], RATE_HZ, Tail::Off)),
        Err(PrintError::Render(ExportError::TooLong))
    ));
}

#[test]
fn a_print_fails_with_the_plug_in_it_needs_and_not_with_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let broken = add_unavailable_instrument(&mut session);
    let part = MidiClipInput::new(
        "Part",
        0,
        960,
        vec![NoteInput::new(0, 69, 0, 480, 100)],
        vec![],
    );
    add_piano(&mut session, part);
    let piano = session.clips().last().unwrap().channel();
    let printed = print(plan(&session, &[piano], RATE_HZ, Tail::Off), dir.path()).unwrap();
    assert_eq!(printed.sources().next().unwrap().channels(), 1);
    assert_eq!(entries(dir.path()).len(), 1);
    assert!(matches!(
        print(
            plan(&session, &[broken, piano], RATE_HZ, Tail::Off),
            dir.path()
        ),
        Err(PrintError::Render(ExportError::Effects(_)))
    ));
    assert_eq!(entries(dir.path()).len(), 1);
}

#[test]
fn a_mixed_comp_with_an_insert_prints_as_one_stereo_file() {
    let dir = tempfile::tempdir().unwrap();
    // Two clips of different rates and channel counts that fade into each other.
    let (mut session, _, _) = fade_project(dir.path());
    let track = sources(&session)[0];
    session
        .execute(Command::Set(Param::Pan(track), -40.))
        .unwrap();
    assert!(matches!(
        PrintPlan::tracks(&session, PrintKind::Freeze, &[track], RATE_HZ, Tail::Off),
        Err(EditError::MixedPrintChannels(id)) if id == track
    ));
    insert(&mut session, track, BuiltInEffect::Equalizer, &[(0, -2.)]);
    let end = session.end_time();
    let live = mix(&session, dir.path(), RATE_HZ, end);
    let printed = print(plan(&session, &[track], RATE_HZ, Tail::Off), dir.path()).unwrap();
    apply(&mut session, printed);
    assert_audio(&mix(&session, dir.path(), RATE_HZ, end), &live);
}

#[test]
fn muted_parts_send_nothing_to_playback_or_print() {
    let dir = tempfile::tempdir().unwrap();
    let part = |start, pitch, cc| {
        let note = NoteInput::new(0, pitch, 0, 960, 100);
        MidiClipInput::new("Part", start, 1_920, vec![note], cc)
    };
    // The pedal of the first part would hold the note of the second.
    let pedal = part(0, 60, vec![CcInput::new(0, 64, 0, 127)]);
    let mut session = Session::empty();
    let piano = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![pedal, part(1_920, 64, vec![])],
        }],
    );
    session.execute(Command::Midi(piano)).unwrap();
    let wave = write_float(&dir.path().join("wave.wav"), 48_000, true, 96_000, |at| {
        [(at as f32 * 0.05).sin() * 0.4; 2]
    });
    let track = session.channels()[0].id();
    import(
        &mut session,
        vec![wave],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let gain = session.clips().last().unwrap().param();
    session.execute(Command::Set(gain, -6.)).unwrap();
    let first = session.clips()[0].id();
    let end = Time::from_ticks(3 * TICKS_PER_SECOND);

    let muted = PrintEdit::mute_parts(&session, &[first], true).unwrap();
    session.execute(Command::Print(Box::new(muted))).unwrap();
    let quiet = mix(&session, dir.path(), 48_000, end);
    let printed = print(plan(&session, &[track], 48_000, Tail::Off), dir.path()).unwrap();
    let file = read(printed.sources().next().unwrap());
    assert_eq!(file.len(), 48_000);
    printed.discard().unwrap();

    session.execute(Command::Undo).unwrap();
    let whole = mix(&session, dir.path(), 48_000, end);
    assert_ne!(whole, quiet);
    let delete = Operation::Delete(Selection::Clips(vec![first]));
    edit(&mut session, delete);
    assert_eq!(mix(&session, dir.path(), 48_000, end), quiet);
}

fn bounce(session: &mut Session, clips: &[ClipId], rate_hz: u32, root: &Path) -> Vec<SourceInfo> {
    let plan = PrintPlan::selection(session, clips, rate_hz).unwrap();
    let printed = print(plan, root).unwrap();
    let files = printed.sources().cloned().collect();
    apply(session, printed);
    files
}

fn assert_close(left: &[[f32; 2]], right: &[[f32; 2]]) {
    assert_eq!(left.len(), right.len());
    let differ = left
        .iter()
        .zip(right)
        .position(|(left, right)| left.iter().zip(right).any(|(a, b)| (a - b).abs() > 1e-5));
    if let Some(at) = differ {
        panic!("frame {at}: {:?} != {:?}", left[at], right[at]);
    }
}

#[test]
fn a_bounced_selection_prints_only_its_clips_and_sounds_the_same() {
    for (rate_hz, mono) in [(44_100, true), (48_000, false)] {
        let dir = tempfile::tempdir().unwrap();
        let name = |index: u64| dir.path().join(format!("{index}.wav"));
        let clip = |index: u64| {
            write_float(&name(index), 48_000, mono, 48_000, move |at| {
                let wave = (at as f32 * 0.01 * (index + 1) as f32).sin() * 0.3;
                [wave, if mono { wave } else { -wave * 0.5 }]
            })
        };
        let mut session = Session::empty();
        // The second starts between two frames.
        for (index, start) in [(0, 0), (1, 2 * TICKS_PER_SECOND + 7)] {
            let target = sources(&session).first().copied();
            let place = Placement::Sequence { target };
            import(
                &mut session,
                vec![clip(index)],
                Time::from_ticks(start),
                place,
            );
        }
        let track = sources(&session)[0];
        let ids: Vec<_> = session.clips().iter().map(|clip| clip.id()).collect();
        let gain = session.clips()[1].param();
        session.execute(Command::Set(gain, -4.)).unwrap();
        edit(
            &mut session,
            Operation::SetFades {
                clip: ids[0],
                fade_in: Time::from_ticks(TICKS_PER_SECOND / 4),
                fade_out: Time::from_ticks(TICKS_PER_SECOND / 8),
            },
        );
        for (param, value) in [(Param::Gain(track), -3.), (Param::Pan(track), 40.)] {
            session.execute(Command::Set(param, value)).unwrap();
        }
        insert(&mut session, track, BuiltInEffect::Compressor, &[]);
        let end = Time::from_ticks(3 * TICKS_PER_SECOND);
        let live = mix(&session, dir.path(), rate_hz, end);
        let files = bounce(&mut session, &ids, rate_hz, dir.path());
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].channels(), if mono { 1 } else { 2 });
        let file = read(&files[0]);
        let rate = rate_hz as usize;
        assert!(
            file[rate + 1..2 * rate]
                .iter()
                .all(|frame| *frame == [0.; 2])
        );
        assert_close(&mix(&session, dir.path(), rate_hz, end), &live);
    }
}

#[test]
fn bounced_parts_carry_the_fader_once() {
    let dir = tempfile::tempdir().unwrap();
    let part = |start, pitch| {
        let note = NoteInput::new(0, pitch, 0, 960, 100);
        MidiClipInput::new("Part", start, 1_920, vec![note], vec![])
    };
    let mut session = Session::empty();
    let piano = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![part(0, 60), part(1_920, 64), part(3_840, 67)],
        }],
    );
    session.execute(Command::Midi(piano)).unwrap();
    let track = sources(&session)[0];
    let ids: Vec<_> = session.clips().iter().map(|clip| clip.id()).collect();
    session
        .execute(Command::Set(Param::Pan(track), 60.))
        .unwrap();
    for (pulse, value) in [(0, 0.), (1_920, -24.)] {
        let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
        edit_automation(
            &mut session,
            Param::Gain(track),
            AutomationOp::Insert(point),
        );
    }
    let unit = BuiltInEffect::Compressor.unit();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit,
        },
    );
    // Only the parts themselves are printed, so nothing may ring on after them.
    let end = Time::from_ticks(3 * TICKS_PER_SECOND);
    let quiet = PrintEdit::mute_parts(&session, &ids[1..], true).unwrap();
    session.execute(Command::Print(Box::new(quiet))).unwrap();
    let first = mix(&session, dir.path(), 48_000, end);
    session.execute(Command::Undo).unwrap();

    let files = bounce(&mut session, &[ids[2], ids[0]], 48_000, dir.path());
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|file| file.total_frames() == 48_000));
    assert_ne!(read(&files[0]), read(&files[1]));
    let muted = |session: &Session| -> Vec<_> {
        ids.iter()
            .map(|&id| session.clip(id).unwrap().muted())
            .collect()
    };
    assert_eq!(muted(&session), [true, false, true]);

    // On its own, the first part plays from its file as it did live.
    let last = session.clips().last().unwrap().id();
    edit(
        &mut session,
        Operation::Delete(Selection::Clips(vec![last])),
    );
    let middle = PrintEdit::mute_parts(&session, &[ids[1]], true).unwrap();
    session.execute(Command::Print(Box::new(middle))).unwrap();
    let printed = mix(&session, dir.path(), 48_000, end);
    assert_close(&printed[..48_000], &first[..48_000]);
}

/// A stereo file of one value, so that what sounds can be read off the output.
fn level_file(dir: &Path, name: &str, frames: u64, value: f32) -> SourceInfo {
    write_float(&dir.join(name), 48_000, false, frames, |_| [value; 2])
}

/// Drops a file onto `track` at `frame`, on top of what is there.
fn layer(session: &mut Session, track: ChannelId, source: SourceInfo, frame: u64) {
    let batch = ImportBatch::new(
        session.origin(),
        session.revision(),
        vec![source],
        time(frame),
        Placement::Sequence {
            target: Some(track),
        },
    )
    .with_layers(true);
    session.execute(Command::Import(batch)).unwrap();
}

/// The sum of constant `levels` over their frame ranges.
fn levels(frames: usize, levels: &[(Range<usize>, f32)]) -> Vec<[f32; 2]> {
    let mut out = vec![[0.; 2]; frames];
    for (range, value) in levels {
        for frame in &mut out[range.clone()] {
            frame[0] += value;
            frame[1] += value;
        }
    }
    out
}

/// Three layers on one track whose edges fall on both sides of the page boundaries.
fn layered(dir: &Path) -> (Session, ChannelId) {
    let mut session = Session::empty();
    let bottom = level_file(dir, "bottom.wav", 12_000, 0.1);
    import(
        &mut session,
        vec![bottom],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    layer(
        &mut session,
        track,
        level_file(dir, "middle.wav", 6_000, 0.2),
        1_000,
    );
    layer(
        &mut session,
        track,
        level_file(dir, "top.wav", 2_000, 0.4),
        3_000,
    );
    (session, track)
}

fn covering() -> Vec<[f32; 2]> {
    levels(
        12_000,
        &[
            (0..1_000, 0.1),
            (1_000..3_000, 0.2),
            (3_000..5_000, 0.4),
            (5_000..7_000, 0.2),
            (7_000..12_000, 0.1),
        ],
    )
}

fn summed() -> Vec<[f32; 2]> {
    levels(
        12_000,
        &[(0..12_000, 0.1), (1_000..7_000, 0.2), (3_000..5_000, 0.4)],
    )
}

/// Plays `frames` frames from `at` on a fresh engine.
fn play_from(session: &Session, at: u64, frames: usize, looped: Option<u64>) -> Vec<[f32; 2]> {
    let (mut engine, mut output) = AudioEngine::with_manual_output(48_000).unwrap();
    engine.set_project(session).unwrap();
    if let Some(end) = looped {
        engine.set_loop(Some(Time::ZERO..time(end))).unwrap();
    }
    engine.seek(time(at));
    engine.play().unwrap();
    while output.pump() {}
    let mut played = vec![[0.; 2]; frames];
    for block in played.chunks_mut(257) {
        output.render(block.as_flattened_mut(), 2);
        while output.pump() {}
    }
    played
}

#[test]
fn tempo_map_overlap_layers_cover_or_sum_and_print_what_plays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut session, track) = layered(dir.path());
    let end = time(12_000);
    let check = |session: &Session, expected: &[[f32; 2]]| {
        assert_audio(&mix(session, dir.path(), 48_000, end), expected);
        for at in [0, 5_500, 100, 3_500] {
            let rest = &expected[at as usize..];
            assert_audio(&play_from(session, at, rest.len(), None), rest);
        }
        let mut frozen = session.song_snapshot().open();
        let plan = plan(&frozen, &[track], 48_000, Tail::Off);
        let printed = print(plan, &dir.path().join("renders")).unwrap();
        apply(&mut frozen, printed);
        assert_audio(&mix(&frozen, dir.path(), 48_000, end), expected);
        let thaw = PrintEdit::unfreeze(&frozen, &[track]).unwrap();
        frozen.execute(Command::Print(Box::new(thaw))).unwrap();
        assert_audio(&mix(&frozen, dir.path(), 48_000, end), expected);
    };
    check(&session, &covering());
    edit_timing(&mut session, TimingChange::PlayOverlaps(track, true));
    check(&session, &summed());
    session.execute(Command::Undo).unwrap();
    check(&session, &covering());
    session.execute(Command::Redo).unwrap();
    assert_audio(&mix(&session, dir.path(), 48_000, end), &summed());

    // Removing the covering clip brings back what lies beneath it.
    session.execute(Command::Undo).unwrap();
    let top = session
        .clips()
        .iter()
        .max_by_key(|clip| clip.layer())
        .unwrap()
        .id();
    edit(&mut session, Operation::Delete(Selection::Clips(vec![top])));
    assert_audio(
        &mix(&session, dir.path(), 48_000, end),
        &levels(
            12_000,
            &[(0..1_000, 0.1), (1_000..7_000, 0.2), (7_000..12_000, 0.1)],
        ),
    );
    session.execute(Command::Undo).unwrap();
    assert_audio(&mix(&session, dir.path(), 48_000, end), &covering());
}

#[test]
fn tempo_map_overlap_layers_repeat_within_a_loop_shorter_than_a_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let bottom = level_file(dir.path(), "bottom.wav", 600, 0.1);
    import(
        &mut session,
        vec![bottom],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    layer(
        &mut session,
        track,
        level_file(dir.path(), "middle.wav", 200, 0.2),
        200,
    );
    layer(
        &mut session,
        track,
        level_file(dir.path(), "top.wav", 100, 0.4),
        300,
    );
    let covering = levels(
        600,
        &[
            (0..200, 0.1),
            (200..300, 0.2),
            (300..400, 0.4),
            (400..600, 0.1),
        ],
    );
    let summed = levels(600, &[(0..600, 0.1), (200..400, 0.2), (300..400, 0.4)]);
    for (on, period) in [(false, covering), (true, summed)] {
        edit_timing(&mut session, TimingChange::PlayOverlaps(track, on));
        for at in [0, 350] {
            let expected: Vec<_> = (at..at + 5_000).map(|i| period[i % 600]).collect();
            assert_audio(
                &play_from(&session, at as u64, expected.len(), Some(600)),
                &expected,
            );
        }
    }
}

#[test]
fn tempo_map_overlap_covers_both_sides_of_a_crossfade() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::empty();
    let left = level_file(dir.path(), "left.wav", 6_000, 0.2);
    import(
        &mut session,
        vec![left],
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let right = level_file(dir.path(), "right.wav", 6_000, 0.3);
    import(
        &mut session,
        vec![right],
        time(2_000),
        Placement::SeparateTracks,
    );
    let [left, right] = [session.clips()[0].id(), session.clips()[1].id()];
    let track = session.clips()[0].channel();
    for (clip, edge, at) in [(left, Edge::End, 4_000), (right, Edge::Start, 4_000)] {
        edit(
            &mut session,
            Operation::Trim {
                clip,
                edge,
                at: time(at),
            },
        );
    }
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![right]),
            at: time(4_000),
            track,
        },
    );
    edit(
        &mut session,
        Operation::SetCrossfade {
            left,
            right,
            duration: time(2_000),
        },
    );
    let end = time(8_000);
    let faded = mix(&session, dir.path(), 48_000, end);
    assert!(
        faded[4_000][0] > 0.3,
        "both sides sound inside the crossfade"
    );
    layer(
        &mut session,
        track,
        level_file(dir.path(), "over.wav", 1_000, 0.6),
        3_500,
    );

    let mut covered = faded.clone();
    covered[3_500..4_500].fill([0.6; 2]);
    assert_audio(&mix(&session, dir.path(), 48_000, end), &covered);
    assert_audio(
        &play_from(&session, 3_200, 1_600, None),
        &covered[3_200..4_800],
    );

    edit_timing(&mut session, TimingChange::PlayOverlaps(track, true));
    let mut summed = faded;
    for frame in &mut summed[3_500..4_500] {
        frame[0] += 0.6;
        frame[1] += 0.6;
    }
    assert_audio(&mix(&session, dir.path(), 48_000, end), &summed);
    assert_audio(
        &play_from(&session, 3_200, 1_600, None),
        &summed[3_200..4_800],
    );
}

#[test]
fn tempo_map_freeze_holds_its_audio_across_a_tempo_change_and_unfreeze_retimes() {
    let dir = tempfile::tempdir().unwrap();
    let audio = write_float(&dir.path().join("tone.wav"), 48_000, false, 96_000, |at| {
        let phase = at as f64 * 440. * std::f64::consts::TAU / 48_000.;
        [(phase.sin() * 0.4) as f32; 2]
    });
    let mut session = session_with(vec![audio]);
    let track = session.clips()[0].channel();
    let media = session.media_sources()[0].id();
    let file = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
    edit_timing(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    edit_timing(&mut session, TimingChange::File(media, Some(file)));
    set_tempo_points(&mut session, &[(0, 150.)]);
    let stretched = mix(&session, dir.path(), 48_000, time(76_800));
    assert!(stretched.iter().any(|frame| frame[0].abs() > 0.2));
    // The same song at the later tempo, never frozen.
    let mut reference = session.song_snapshot().open();
    set_tempo_points(&mut reference, &[(0, 60.)]);
    let slowed = mix(&reference, dir.path(), 48_000, time(192_000));

    let plan = plan(&session, &[track], 48_000, Tail::Off);
    let printed = print(plan, &dir.path().join("renders")).unwrap();
    apply(&mut session, printed);
    assert_audio(&mix(&session, dir.path(), 48_000, time(76_800)), &stretched);

    set_tempo_points(&mut session, &[(0, 60.)]);
    assert_audio(&mix(&session, dir.path(), 48_000, time(76_800)), &stretched);

    let thaw = PrintEdit::unfreeze(&session, &[track]).unwrap();
    session.execute(Command::Print(Box::new(thaw))).unwrap();
    assert_eq!(
        session.clips()[0].time_range(),
        Some(Time::ZERO..time(192_000))
    );
    assert_audio(&mix(&session, dir.path(), 48_000, time(192_000)), &slowed);
}
