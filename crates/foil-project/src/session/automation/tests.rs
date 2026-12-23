use std::sync::Arc;

use super::*;
use crate::{
    session::{
        Command, Placement,
        editing::{ClipEdit, Operation, Selection},
        fixtures::{add, at, source},
        midi::{MidiEdit, MidiOp},
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
    },
    time::{MIDI_PPQ, Time},
};

fn audio_track() -> (Session, ChannelId) {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    (session, track)
}

fn point(pulse: u64, value: f32) -> AutomationPoint {
    AutomationPoint::new(pulse, value, Interpolation::Linear)
}

fn edit(session: &mut Session, param: Param, op: AutomationOp) {
    let edit = AutomationEdit::new(session, param, op);
    session.check_automation(&edit).unwrap();
    session.execute(Command::Automation(edit)).unwrap();
}

fn insert(session: &mut Session, param: Param, point: AutomationPoint) {
    edit(session, param, AutomationOp::Insert(point));
}

fn stamp(session: &Session) -> (u64, u64, usize, usize, bool) {
    (
        session.revision(),
        session.structure_revision(),
        session.history().past().len(),
        session.history().future().len(),
        session.dirty(),
    )
}

fn reject(session: &mut Session, edit: AutomationEdit, error: EditError) {
    let before = stamp(session);
    assert_eq!(session.check_automation(&edit), Err(error.clone()));
    assert_eq!(session.execute(Command::Automation(edit)), Err(error));
    assert_eq!(stamp(session), before);
}

#[test]
fn automation_interpolates_in_parameter_units_and_holds_ends() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    session.execute(Command::Set(gain, -3.)).unwrap();
    assert_eq!(session.effective_value(gain, 0.5), Some(-3.));
    insert(&mut session, gain, point(0, -12.));
    for pulse in [-1., 0., 480., 1921.] {
        assert_eq!(session.envelope(gain).unwrap().value_at(pulse), -12.);
    }
    assert!(session.envelope(gain).unwrap().enabled());
    insert(&mut session, gain, point(2 * MIDI_PPQ, 0.));
    assert_eq!(session.effective_value(gain, 0.5), Some(-9.));
    assert_eq!(session.effective_value(gain, 1.), Some(-6.));
    assert_eq!(session.effective_value(gain, 3.), Some(0.));
    assert_eq!(session.value(gain), Some(-3.));
    assert_eq!(session.reset_value(gain), Some(0.));

    edit(
        &mut session,
        gain,
        AutomationOp::Replace {
            pulse: 0,
            point: AutomationPoint::new(0, -12., Interpolation::Smooth),
        },
    );
    assert_eq!(session.effective_value(gain, 0.5), Some(-10.125));
    assert_eq!(session.effective_value(gain, 1.), Some(-6.));
    assert_eq!(session.effective_value(gain, 2.), Some(0.));
    let envelope = session.envelope(gain).unwrap();
    assert_eq!(envelope.value_from(0, 480.), -10.125);
    assert_eq!(envelope.value_from(1, 480.), -10.125);
    assert_eq!(envelope.value_from(usize::MAX, 480.), -10.125);
    insert(&mut session, gain, point(3 * MIDI_PPQ, -12.));
    let envelope = session.envelope(gain).unwrap();
    assert_eq!(envelope.value_from(0, 2160.), -3.);

    let pan = Param::Pan(track);
    insert(&mut session, pan, point(MIDI_PPQ, -100.));
    insert(&mut session, pan, point(3 * MIDI_PPQ, 1.));
    assert_eq!(session.effective_value(pan, 0.), Some(-100.));
    assert_eq!(session.effective_value(pan, 2.), Some(-49.5));
    assert_eq!(session.effective_value(pan, 4.), Some(1.));
    assert_eq!(session.effective_value(gain, 2.), Some(0.));
}

#[test]
fn automation_history_restores_point_addresses_read_mode_and_base_value() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    session.execute(Command::Set(gain, -3.)).unwrap();
    let structure = session.structure_revision();
    let first = point(0, -12.);
    let second = point(2 * MIDI_PPQ, 0.);
    let moved = AutomationPoint::new(MIDI_PPQ, -2., Interpolation::Smooth);
    insert(&mut session, gain, second);
    insert(&mut session, gain, first);
    let original = session.song_snapshot();
    assert_eq!(session.envelope(gain).unwrap().points(), &[first, second]);
    edit(
        &mut session,
        gain,
        AutomationOp::Replace {
            pulse: second.pulse(),
            point: moved,
        },
    );
    assert_eq!(session.envelope(gain).unwrap().points(), &[first, moved]);
    edit(&mut session, gain, AutomationOp::SetEnabled(false));
    assert_eq!(session.effective_value(gain, 0.), Some(-3.));
    assert_eq!(session.envelope(gain).unwrap().value_at(0.), -12.);
    assert_eq!(session.structure_revision(), structure + 4);

    session.execute(Command::Undo).unwrap();
    assert!(session.envelope(gain).unwrap().enabled());
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(gain).unwrap().points(), &[first, second]);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(gain).unwrap().points(), &[second]);
    session.execute(Command::Undo).unwrap();
    assert!(session.envelope(gain).is_none());
    assert_eq!(session.effective_value(gain, 1.), Some(-3.));
    assert_eq!(session.structure_revision(), structure + 8);

    session.execute(Command::Redo).unwrap();
    assert_eq!(session.envelope(gain).unwrap().points(), &[second]);
    assert!(session.envelope(gain).unwrap().enabled());
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.envelope(gain).unwrap().points(), &[first, second]);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.envelope(gain).unwrap().points(), &[first, moved]);
    session.execute(Command::Redo).unwrap();
    assert!(!session.envelope(gain).unwrap().enabled());
    assert_eq!(session.structure_revision(), structure + 12);
    assert_eq!(original.envelope(gain).unwrap().points(), &[first, second]);
    assert!(original.envelope(gain).unwrap().enabled());

    session.execute(Command::Set(gain, -9.)).unwrap();
    edit(&mut session, gain, AutomationOp::SetEnabled(true));
    assert_eq!(session.effective_value(gain, 0.), Some(-12.));
    assert_eq!(session.value(gain), Some(-9.));
    let before = stamp(&session);
    for value in [-3., -9.] {
        assert_eq!(
            session.execute(Command::Set(gain, value)),
            Err(EditError::AutomationReadOnly)
        );
    }
    assert_eq!(stamp(&session), before);
    session
        .execute(Command::Set(Param::Pan(track), 20.))
        .unwrap();
    edit(&mut session, gain, AutomationOp::SetEnabled(false));
    let added = point(2 * MIDI_PPQ, 3.);
    insert(&mut session, gain, added);
    assert!(!session.envelope(gain).unwrap().enabled());
    let added = point(added.pulse(), 4.);
    edit(
        &mut session,
        gain,
        AutomationOp::Replace {
            pulse: added.pulse(),
            point: added,
        },
    );
    assert!(!session.envelope(gain).unwrap().enabled());
    assert_eq!(session.effective_value(gain, 0.), Some(-9.));
    edit(&mut session, gain, AutomationOp::SetEnabled(true));
    for pulse in [first.pulse(), moved.pulse(), added.pulse()] {
        edit(&mut session, gain, AutomationOp::Remove { pulse });
    }
    assert!(session.envelope(gain).is_none());
    assert_eq!(session.effective_value(gain, 0.), Some(-9.));
    session.execute(Command::Undo).unwrap();
    assert!(session.envelope(gain).unwrap().enabled());
    assert_eq!(session.envelope(gain).unwrap().points(), &[added]);
    session.execute(Command::Redo).unwrap();
    assert!(session.envelope(gain).is_none());
}

#[test]
fn automation_rejects_invalid_points_and_preserves_a_clean_redo_branch() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    let pan = Param::Pan(track);
    let points = [point(100, -48.), point(200, -6.), point(300, 6.)];
    for point in points {
        insert(&mut session, gain, point);
    }
    session.mark_saved(session.save_point());
    edit(&mut session, gain, AutomationOp::SetEnabled(false));
    session.execute(Command::Undo).unwrap();
    assert!(!session.dirty());

    for (param, op) in [
        (gain, AutomationOp::Insert(point(200, -3.))),
        (gain, AutomationOp::Insert(point(u64::MAX, 0.))),
        (gain, AutomationOp::Insert(point(0, f32::NAN))),
        (gain, AutomationOp::Insert(point(0, f32::INFINITY))),
        (gain, AutomationOp::Insert(point(0, -49.))),
        (gain, AutomationOp::Insert(point(0, 7.))),
        (pan, AutomationOp::Insert(point(0, 0.5))),
        (pan, AutomationOp::Insert(point(0, 101.))),
        (gain, AutomationOp::Remove { pulse: 250 }),
        (pan, AutomationOp::SetEnabled(true)),
    ] {
        let candidate = AutomationEdit::new(&session, param, op);
        reject(&mut session, candidate, EditError::Invalid);
    }
    for (pulse, new_pulse) in [(200, 100), (200, 99), (200, 300), (200, 301), (250, 250)] {
        let candidate = AutomationEdit::new(
            &session,
            gain,
            AutomationOp::Replace {
                pulse,
                point: point(new_pulse, 0.),
            },
        );
        reject(&mut session, candidate, EditError::Invalid);
    }

    let before = stamp(&session);
    edit(&mut session, gain, AutomationOp::SetEnabled(true));
    edit(
        &mut session,
        gain,
        AutomationOp::Replace {
            pulse: 200,
            point: points[1],
        },
    );
    assert_eq!(stamp(&session), before);
    assert_eq!(session.envelope(gain).unwrap().points(), &points);
    assert!(session.envelope(pan).is_none());
    session.execute(Command::Redo).unwrap();
    assert!(!session.envelope(gain).unwrap().enabled());
}

#[test]
fn automation_only_accepts_current_project_source_gain_and_pan() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    let op = AutomationOp::Insert(point(0, 0.));
    let (other, _) = audio_track();
    let foreign = AutomationEdit::new(&other, gain, op);
    reject(&mut session, foreign, EditError::StaleAutomation);
    let stale = AutomationEdit::new(&session, gain, op);
    session.execute(Command::Set(gain, -3.)).unwrap();
    reject(&mut session, stale, EditError::StaleAutomation);

    let mut demo = Session::demo();
    let demo_edit = AutomationEdit::new(&demo, Param::Gain(ChannelId::Vocal), op);
    reject(&mut demo, demo_edit, EditError::Unavailable);
    let route = RoutingEdit::new(
        &session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit: PluginState::new(
                PluginKey::AudioUnit {
                    component: AuKey::new(
                        u32::from_be_bytes(*b"aufx"),
                        u32::from_be_bytes(*b"dely"),
                        u32::from_be_bytes(*b"appl"),
                    ),
                    version: 1,
                },
                "Delay",
                Arc::from([]),
            ),
        },
    );
    session.execute(Command::Routing(route)).unwrap();
    let fx = session.channels()[1].id();
    add(
        &mut session,
        vec![source("automation.wav", 48_000, 48_000)],
        Time::ZERO,
        Placement::Sequence {
            target: Some(track),
        },
    );
    for param in [
        Param::Gain(ChannelId::Track(u64::MAX)),
        Param::Gain(ChannelId::Master),
        Param::Pan(ChannelId::Master),
        Param::Gain(fx),
        Param::Pan(fx),
        Param::Send(track, fx),
        Param::SendPan(track, fx),
        session.clips()[0].param(),
    ] {
        let invalid = AutomationEdit::new(&session, param, op);
        reject(&mut session, invalid, EditError::Invalid);
        assert!(session.envelope(param).is_none());
    }

    let midi = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: Arc::from("Piano"),
            clips: vec![],
        }],
    );
    session.execute(Command::Midi(midi)).unwrap();
    let instrument = session
        .channels()
        .iter()
        .find(|c| c.is_instrument())
        .unwrap()
        .id();
    let pan = Param::Pan(instrument);
    insert(&mut session, pan, point(0, -100.));
    assert_eq!(session.effective_value(pan, 4.), Some(-100.));
    assert_eq!(session.value(pan), Some(0.));
}

#[test]
fn automation_is_beat_anchored_without_extending_song_or_following_clip_edits() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    let target = Placement::Sequence {
        target: Some(track),
    };
    add(
        &mut session,
        vec![source("automation.wav", 48_000, 96_000)],
        at(1),
        target,
    );
    let clip = session.clips()[0].id();
    let points = [point(MIDI_PPQ, -12.), point(8 * MIDI_PPQ, 0.)];
    for point in points {
        insert(&mut session, gain, point);
    }
    assert_eq!(session.end_time(), at(3));
    assert_eq!(
        session.tempo().time_at_pulse(MIDI_PPQ).unwrap().seconds(),
        0.5
    );
    session.execute(Command::SetTempo(60)).unwrap();
    assert_eq!(session.tempo().time_at_pulse(MIDI_PPQ), Ok(at(1)));
    assert_eq!(session.effective_value(gain, 1.), Some(-12.));
    assert_eq!(session.envelope(gain).unwrap().points(), &points);
    assert_eq!(session.clip(clip).unwrap().time_range(), Some(at(1)..at(3)));
    assert_eq!(session.end_time(), at(3));

    for operation in [
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: at(2),
            track,
        },
        Operation::Split {
            clips: vec![clip],
            at: at(3),
        },
    ] {
        let edit = ClipEdit::new(&session, operation);
        session.execute(Command::EditClips(edit)).unwrap();
        assert_eq!(session.envelope(gain).unwrap().points(), &points);
    }
    let clips = session.clips().iter().map(|clip| clip.id()).collect();
    let edit = ClipEdit::new(&session, Operation::Delete(Selection::Clips(clips)));
    session.execute(Command::EditClips(edit)).unwrap();
    assert_eq!(session.end_time(), Time::ZERO);
    assert_eq!(session.envelope(gain).unwrap().points(), &points);
}

#[test]
fn automation_prevents_tempo_overflow_even_when_read_is_off() {
    let (mut session, track) = audio_track();
    let gain = Param::Gain(track);
    let distant = point(1 << 50, -12.);
    insert(&mut session, gain, distant);
    assert_eq!(session.end_time(), Time::ZERO);
    edit(&mut session, gain, AutomationOp::SetEnabled(false));
    session.mark_saved(session.save_point());
    let before = stamp(&session);
    let midi = MidiEdit::new(&session, vec![MidiOp::SetTempo(60)]);
    for command in [Command::SetTempo(60), Command::Midi(midi)] {
        assert_eq!(session.execute(command), Err(EditError::InvalidMidi));
        assert_eq!(stamp(&session), before);
        assert_eq!(session.tempo().bpm(), 120);
        assert_eq!(session.envelope(gain).unwrap().points(), &[distant]);
    }
    edit(
        &mut session,
        gain,
        AutomationOp::Remove {
            pulse: distant.pulse(),
        },
    );
    session.execute(Command::SetTempo(60)).unwrap();
    assert_eq!(session.tempo().bpm(), 60);
}
