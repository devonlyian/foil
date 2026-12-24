use foil_dsp::wav::{SampleFormat, WavSpec, WavWriter};
use foil_project::session::{
    Command,
    midi::{MidiClipInput, MidiEdit, MidiOp, MidiRecordMode},
};
use std::fs::File;

use super::*;
use crate::{AuditionCache, AuditionJob, RecordSchedule, RecordingDestination, probe_wav};

const RATE: u32 = 48_000;
const NOTE: MidiMessage = MidiMessage {
    status: 0x92,
    data1: 60,
    data2: 100,
};

fn session() -> (Session, ChannelId, ChannelId) {
    let mut session = Session::empty();
    let edit = MidiEdit::new(
        &session,
        vec![
            MidiOp::AddTrack {
                name: "First piano".into(),
                clips: vec![MidiClipInput::new("Silent phrase", 0, 1920, vec![], vec![])],
            },
            MidiOp::AddTrack {
                name: "Second piano".into(),
                clips: vec![],
            },
        ],
    );
    session.execute(Command::Midi(edit)).unwrap();
    let first = session.channels()[0].id();
    let second = session.channels()[1].id();
    (session, first, second)
}

fn render(out: &mut ManualOutput) -> [f32; 1024] {
    let mut pcm = [1.; 1024];
    out.render(&mut pcm, 2);
    pcm
}

#[test]
fn au_instrument_note_preview_is_isolated_and_release_is_generation_scoped() {
    let (session, track, _) = session();
    let (mut engine, mut out) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&session).unwrap();
    let at = Time::from_frames(32, RATE).unwrap();
    engine.seek(at);
    out.pump();
    let old = engine.preview_note(&session, track, NOTE, true).unwrap();
    let held = engine.preview_note(&session, track, NOTE, true).unwrap();
    engine.stop_note_preview(old);
    engine.stop_file_preview();
    assert!(engine.seek_preview(Time::ZERO).is_err());
    assert!(engine.set_preview(true, -60.).is_err());
    out.pump();
    assert!(engine.note_preview_pending(held));
    let pcm = render(&mut out);
    assert!(pcm.iter().any(|sample| sample.abs() > 0.0001));
    assert!(pcm.as_chunks::<2>().0.iter().all(|pair| pair[0] == pair[1]));
    assert!(!engine.note_preview_pending(held));
    let status = engine.poll();
    assert_eq!(status.position(), at);
    assert_eq!(status.state, PlaybackState::Stopped);
    assert_eq!(status.preview.unwrap().note_track, Some(track));
    assert_eq!(engine.midi_input(), None);
    assert!(status.meters.is_none());
    assert_eq!(out.input_starts(), 0);

    engine.stop_note_preview(held);
    // No control pump: the old PCM is already in the callback's queue.
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.poll().preview.is_none());
}

#[test]
fn au_instrument_note_preview_validates_binding_and_obeys_mute_and_solo() {
    let (mut song, track, other) = session();
    let (foreign, foreign_track, _) = session();
    let (mut engine, mut out) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&song).unwrap();
    assert!(
        engine
            .preview_note(&foreign, foreign_track, NOTE, false)
            .is_err()
    );
    assert!(
        engine
            .preview_note(&song, ChannelId::Master, NOTE, false)
            .is_err()
    );
    for (status, data1, data2) in [(0x82, 60, 100), (0x92, 60, 0), (0x92, 128, 100)] {
        let malformed = MidiMessage {
            status,
            data1,
            data2,
        };
        assert!(engine.preview_note(&song, track, malformed, false).is_err());
    }
    song.execute(Command::Mute(track)).unwrap();
    assert!(engine.preview_note(&song, track, NOTE, false).is_err());
    engine.sync_mix(&song, None).unwrap();
    engine.preview_note(&song, track, NOTE, false).unwrap();
    out.pump();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert_eq!(out.output_starts(), 0);

    song.execute(Command::Mute(track)).unwrap();
    engine.sync_mix(&song, None).unwrap();
    engine.preview_note(&song, track, NOTE, true).unwrap();
    out.pump();
    assert!(render(&mut out).iter().any(|&sample| sample != 0.));
    song.execute(Command::Solo(other)).unwrap();
    engine.sync_mix(&song, None).unwrap();
    assert!(engine.poll().preview.is_none());
    assert_eq!(render(&mut out), [0.; 1024]);
    engine.preview_note(&song, track, NOTE, false).unwrap();
    out.pump();
    assert_eq!(render(&mut out), [0.; 1024]);

    engine.preview_note(&song, other, NOTE, true).unwrap();
    out.pump();
    assert!(render(&mut out).iter().any(|&sample| sample != 0.));
    song.execute(Command::Mute(ChannelId::Master)).unwrap();
    engine.sync_mix(&song, None).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    engine.preview_note(&song, other, NOTE, false).unwrap();
    out.pump();
    assert_eq!(render(&mut out), [0.; 1024]);
}

#[test]
fn au_instrument_note_preview_and_wav_supersede_without_leaking_queued_pcm() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("preview.wav");
    let mut writer = WavWriter::new(
        File::create(&path).unwrap(),
        WavSpec {
            sample_rate_hz: RATE,
            sample_format: SampleFormat::Float32,
            frame_count: 64,
        },
    )
    .unwrap();
    writer.write_frames(&[[0.5; 2]; 64]).unwrap();
    writer.finish().unwrap();
    let wav = probe_wav(&path).unwrap();
    let (song, track, _) = session();
    let (mut engine, mut out) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&song).unwrap();
    engine.start_preview(wav.clone(), true, -6.).unwrap();
    out.pump();
    assert!(
        render(&mut out)
            .iter()
            .all(|sample| (sample - 0.25).abs() < 0.002)
    );
    let note = engine.preview_note(&song, track, NOTE, true).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    out.pump();
    assert!(render(&mut out).iter().any(|&sample| sample != 0.));
    engine.start_preview(wav, true, 0.).unwrap();
    engine.stop_note_preview(note);
    assert_eq!(render(&mut out), [0.; 1024]);
    out.pump();
    assert_eq!(render(&mut out), [0.5; 1024]);
}

#[test]
fn au_instrument_note_preview_cancels_on_arrangement_revision_not_live_mix() {
    let (mut song, track, _) = session();
    let (mut engine, mut out) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&song).unwrap();
    let note = engine.preview_note(&song, track, NOTE, true).unwrap();
    out.pump();
    engine
        .sync_mix(&song, Some((Param::Gain(track), -48.)))
        .unwrap();
    assert_eq!(engine.poll().preview.unwrap().generation, note);
    assert!(render(&mut out).iter().any(|&sample| sample != 0.));

    song.execute(Command::SetTempo(96)).unwrap();
    engine.apply_arrangement(&song, None).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.poll().preview.is_none());
    assert!(!engine.note_preview_pending(note));
    let new = engine.preview_note(&song, track, NOTE, false).unwrap();
    assert_ne!(note, new);
    assert!(engine.note_preview_pending(new));
}

#[test]
fn au_instrument_note_preview_cancels_for_output_project_panic_audition_and_recording() {
    let (song, track, _) = session();
    let (foreign, _, _) = session();
    let (mut engine, mut out) = AudioEngine::with_manual_output(RATE).unwrap();
    engine.set_project(&song).unwrap();
    let play_note = |engine: &mut AudioEngine, out: &mut ManualOutput| {
        engine.preview_note(&song, track, NOTE, true).unwrap();
        out.pump();
        assert!(render(out).iter().any(|&sample| sample != 0.));
    };
    play_note(&mut engine, &mut out);
    let status = engine.poll();
    let mut other_output = status.selected.unwrap();
    other_output.id = status.catalog.devices[1].id.clone();
    engine.select_output(other_output).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.preview_note(&song, track, NOTE, true).is_err());
    out.pump();

    play_note(&mut engine, &mut out);
    engine.set_project(&foreign).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.preview_note(&song, track, NOTE, true).is_err());
    engine.set_project(&song).unwrap();

    play_note(&mut engine, &mut out);
    engine.panic_output();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(matches!(
        engine.preview_note(&song, track, NOTE, true),
        Err(AudioError::PanicLatched)
    ));
    engine.resume_output();
    out.pump();
    assert_eq!(render(&mut out), [0.; 1024]);

    play_note(&mut engine, &mut out);
    let range = Time::ZERO..Time::from_frames(64, RATE).unwrap();
    let pair = AuditionJob::prepare(&song, &song, range, RATE, None)
        .unwrap()
        .render(&mut AuditionCache::default(), || false, |_, _| {})
        .unwrap();
    engine.start_audition(pair, false).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.preview_note(&song, track, NOTE, true).is_err());
    engine.stop_audition();
    out.pump();

    play_note(&mut engine, &mut out);
    let temp = tempfile::tempdir().unwrap();
    let plan = RecordingPlan::midi(
        &song,
        MidiInputRoute {
            track,
            source: MidiInputSource::ComputerKeyboard,
            channel: None,
            monitor: false,
            mode: MidiRecordMode::Merge,
        },
        RecordSchedule::new(Time::ZERO, None, None, 0, false),
        RecordingDestination::new(temp.path().join("recovery"), None),
    )
    .unwrap();
    engine.start_recording(plan).unwrap();
    assert_eq!(render(&mut out), [0.; 1024]);
    assert!(engine.poll().preview.is_none());
    assert!(engine.preview_note(&song, track, NOTE, true).is_err());
    engine.stop_recording();
    out.pump();
    out.pump_recording();
    assert_eq!(out.input_starts(), 0);
}
