use std::sync::Arc;

use super::*;
use crate::{
    session::{
        Command, Placement,
        editing::{ClipEdit, Operation, Selection},
        effects::BuiltInEffect,
        fixtures::{add, at, source},
        midi::{MidiEdit, MidiOp},
        routing::{AuKey, PluginKey, PluginState, RoutingEdit, RoutingOp},
        timing::{AudioTempo, TimingChange, TimingEdit},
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
    // Only the automation may move with the tempo.
    let fixed =
        TimingEdit::new(&session, TimingChange::TrackMode(track, AudioTempo::Fixed)).unwrap();
    session.execute(Command::Timing(Box::new(fixed))).unwrap();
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
        assert_eq!(session.tempo().initial_rate().bpm(), 120.);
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
    assert_eq!(session.tempo().initial_rate().bpm(), 60.);
}

#[test]
fn logarithmic_parameters_give_equal_ratios_equal_distances() {
    let linear = PluginParameter::new("Frequency", "Hz", 10. ..1_000., false).unwrap();
    let parameter = linear.logarithmic().unwrap();
    assert!((parameter.plain(0.5) - 100.).abs() < 1e-9);
    assert_eq!(parameter.normalized(100.), 0.5);
    assert_eq!(parameter.normalized(0.), 0.);
    for (range, stepped) in [(0. ..10., false), (1. ..10., true)] {
        let parameter = PluginParameter::new("Frequency", "Hz", range, stepped).unwrap();
        assert_eq!(parameter.logarithmic(), Err(EditError::Invalid));
    }
}

#[test]
fn effect_settings_change_together_and_an_enabled_curve_locks_the_whole_edit() {
    let (mut session, track) = audio_track();
    let equalizer = BuiltInEffect::Equalizer;
    let operation = RoutingOp::Insert {
        channel: track,
        index: 0,
        unit: equalizer.unit(),
    };
    route(&mut session, operation);
    let device = session.channel(track).unwrap().inserts()[0];
    let DeviceId::Plugin(id) = device else {
        panic!("a plug-in device")
    };
    // Band 1's frequency and gain.
    let [frequency, gain] = [34, 35].map(|address| equalizer.parameter(address).unwrap());
    let value = |session: &Session, parameter| {
        session.value(Param::Effect {
            device: id,
            parameter,
        })
    };
    let structure = session.structure_revision();

    let values = vec![(frequency, 200.), (gain, 6.)];
    session
        .execute(Command::SetEffect { device, values })
        .unwrap();
    session.execute(Command::Undo).unwrap();
    assert_eq!(value(&session, frequency), Some(1_000.));
    assert_eq!(value(&session, gain), Some(0.));
    session.execute(Command::Redo).unwrap();

    let description = Arc::new(gain.description().unwrap());
    start(
        &mut session,
        address(device, gain.address()),
        &description,
        1.,
    );
    let gain_param = Param::Effect {
        device: id,
        parameter: gain,
    };
    assert_eq!(session.effective_value(gain_param, 0.), Some(30.));
    let before = stamp(&session);
    let values = vec![(frequency, 500.), (gain, 0.)];
    assert_eq!(
        session.execute(Command::SetEffect { device, values }),
        Err(EditError::AutomationReadOnly)
    );
    assert_eq!(stamp(&session), before);
    assert_eq!(value(&session, frequency), Some(200.));
    assert_eq!(session.structure_revision(), structure);
}

fn plug_in(name: &str, instrument: bool, state: u8) -> PluginState {
    let key = PluginKey::Clap {
        id: format!("org.foil.{name}").into(),
        version: "1.0".into(),
        instrument,
    };
    PluginState::new(key, name, Arc::from([state]))
}

fn effect_track() -> (Session, ChannelId, DeviceId) {
    let (mut session, track) = audio_track();
    let device = add_effect(&mut session, track);
    (session, track, device)
}

fn add_effect(session: &mut Session, channel: ChannelId) -> DeviceId {
    let operation = RoutingOp::Insert {
        channel,
        index: 0,
        unit: plug_in("filter", false, 1),
    };
    route(session, operation);
    session.channel(channel).unwrap().inserts()[0]
}

fn route(session: &mut Session, operation: RoutingOp) {
    let edit = RoutingEdit::new(session, operation);
    session.execute(Command::Routing(edit)).unwrap();
}

fn address(device: DeviceId, address: u64) -> Param {
    let DeviceId::Plugin(device) = device else {
        panic!("a plug-in device")
    };
    Param::Plugin { device, address }
}

fn cutoff() -> Arc<PluginParameter> {
    Arc::new(PluginParameter::new("Cutoff", "Hz", 20. ..20_000., false).unwrap())
}

fn start(session: &mut Session, param: Param, parameter: &Arc<PluginParameter>, value: f32) {
    let op = AutomationOp::Insert(point(0, value));
    let edit = AutomationEdit::plugin(session, param, Arc::clone(parameter), op);
    session.execute(Command::Automation(edit)).unwrap();
}

#[test]
fn plugin_curves_undo_with_their_description_and_leave_the_graph_running() {
    let (mut session, track, device) = effect_track();
    let param = address(device, u64::MAX);
    let structure = session.structure_revision();
    let undescribed = AutomationEdit::new(&session, param, AutomationOp::Insert(point(0, 0.5)));
    reject(&mut session, undescribed, EditError::Invalid);

    start(&mut session, param, &cutoff(), 0.25);
    assert_eq!(session.automation_channel(param), Some(track));
    assert_eq!(session.effective_value(param, 1.), Some(0.25));
    assert_eq!(session.value(param), None);
    assert_eq!(
        session.execute(Command::Set(param, 0.5)),
        Err(EditError::Invalid)
    );

    // Deleting the only point deletes the curve; undo brings its name and range back.
    let drawn = session.envelope(param).unwrap().clone();
    edit(&mut session, param, AutomationOp::Remove { pulse: 0 });
    assert!(session.envelope(param).is_none());
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(param), Some(&drawn));
    assert_eq!(drawn.parameter().unwrap(), &cutoff());
    session.execute(Command::Undo).unwrap();
    assert!(session.envelope(param).is_none());
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.envelope(param), Some(&drawn));
    assert_eq!(session.structure_revision(), structure);

    // A curve keeps the range it was drawn against when the plug-in later reports another one.
    let other = PluginParameter::new("Renamed", "", 0. ..1., true).unwrap();
    let op = AutomationOp::Insert(point(MIDI_PPQ, 1.));
    let later = AutomationEdit::plugin(&session, param, Arc::new(other), op);
    session.execute(Command::Automation(later)).unwrap();
    assert_eq!(
        session.envelope(param).unwrap().parameter(),
        Some(&cutoff())
    );

    // Plug-in curves bound the tempo like every other curve.
    let last = session.tempo().pulse_at(Time::from_ticks(u64::MAX));
    insert(&mut session, param, point(last.unwrap() - 1, 1.));
    let slower = session.tempo().initial_rate().bpm() as u16 - 1;
    assert_eq!(
        session.execute(Command::SetTempo(slower)),
        Err(EditError::InvalidMidi)
    );
}

#[test]
fn stepped_curves_hold_whole_values_until_the_next_point() {
    let (mut session, _, device) = effect_track();
    let mode = Arc::new(PluginParameter::new("Mode", "", 1. ..5., true).unwrap());
    let param = address(device, 3);
    start(&mut session, param, &mode, mode.normalized(2.));
    insert(
        &mut session,
        param,
        AutomationPoint::new(MIDI_PPQ, 0.6, Interpolation::Smooth),
    );
    insert(&mut session, param, point(2 * MIDI_PPQ, 1.));
    let envelope = session.envelope(param).unwrap();
    let plain = |pulse: u64| mode.plain(envelope.value_at(pulse as f64));
    assert_eq!(
        [0, MIDI_PPQ - 1, MIDI_PPQ, 2 * MIDI_PPQ - 1, 2 * MIDI_PPQ].map(plain),
        [2., 2., 3., 3., 5.]
    );
}

#[test]
fn only_plugins_on_tracks_take_curves_and_each_takes_a_bounded_number() {
    let (mut session, _, device) = effect_track();
    for index in 0..MAX_DEVICE_CURVES as u64 {
        start(&mut session, address(device, index), &cutoff(), 0.);
    }
    let start_at = |session: &Session, param| {
        let op = AutomationOp::Insert(point(0, 0.));
        AutomationEdit::plugin(session, param, cutoff(), op)
    };
    let extra = start_at(&session, address(device, 1_000));
    let limit = EditError::AutomationLimit(MAX_DEVICE_CURVES);
    reject(&mut session, extra, limit);
    // The limit is per device, and does not stop an existing curve from growing.
    insert(&mut session, address(device, 0), point(MIDI_PPQ, 1.));

    route(
        &mut session,
        RoutingOp::AddReturn {
            source: None,
            unit: plug_in("reverb", false, 1),
        },
    );
    let returned = session.channels()[1].inserts()[0];
    let master = add_effect(&mut session, ChannelId::Master);
    for device in [returned, master, DeviceId::Plugin(Uuid::new_v4())] {
        let edit = start_at(&session, address(device, 0));
        reject(&mut session, edit, EditError::Invalid);
    }

    for (name, unit, range) in [
        ("", "", 0. ..1.),
        ("Gain", "\n", 0. ..1.),
        ("Gain", "", 1. ..1.),
        ("Gain", "", 1. ..0.),
        ("Gain", "", 0. ..f64::NAN),
        ("Gain", "", f64::MIN..f64::MAX),
    ] {
        assert!(PluginParameter::new(name, unit, range, false).is_err());
    }
}

#[test]
fn curves_follow_their_device_through_removal_and_preset_changes() {
    let mut session = Session::empty();
    let clip = crate::session::midi::MidiClipInput::new("Notes", 0, 960, vec![], vec![]);
    let edit = MidiEdit::new_plugin_track(&session, plug_in("synth", true, 1), clip);
    session.execute(Command::Midi(edit)).unwrap();
    let track = session.channels()[0].id();
    let instrument =
        |session: &Session| session.channel(track).unwrap().instrument_device().unwrap();
    let synth = instrument(&session);
    let effect = add_effect(&mut session, track);
    start(&mut session, address(synth, 7), &cutoff(), 0.5);
    start(&mut session, address(effect, 7), &cutoff(), 0.75);
    let set = |session: &mut Session, unit| {
        route(
            session,
            RoutingOp::SetInstrument {
                channel: track,
                unit,
            },
        );
    };

    let effect_curve = session.envelope(address(effect, 7)).cloned();
    route(
        &mut session,
        RoutingOp::Remove {
            channel: track,
            device: effect,
        },
    );
    assert!(session.envelope(address(effect, 7)).is_none());
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(address(effect, 7)).cloned(), effect_curve);

    let curve = session.envelope(address(synth, 7)).cloned();
    set(&mut session, Some(plug_in("synth", true, 2)));
    let preset = instrument(&session);
    assert_ne!(preset, synth);
    assert!(session.envelope(address(synth, 7)).is_none());
    assert_eq!(session.envelope(address(preset, 7)).cloned(), curve);

    set(&mut session, Some(plug_in("other", true, 2)));
    let other = instrument(&session);
    assert!(session.envelope(address(preset, 7)).is_none());
    assert!(session.envelope(address(other, 7)).is_none());
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.envelope(address(synth, 7)).cloned(), curve);
    assert_eq!(session.envelope(address(effect, 7)).cloned(), effect_curve);
}

#[test]
fn group_gain_pan_and_insert_curves_belong_to_the_group_lane() {
    let (mut session, track) = audio_track();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: None,
            unit: BuiltInEffect::Limiter.unit(),
        },
    );
    let room = session.channels()[1].id();
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Group".into(),
            members: vec![track],
        },
    );
    let group = session.channels()[1].id();
    assert!(group.is_group());
    for param in [Param::Gain(group), Param::Pan(group)] {
        insert(&mut session, param, point(0, -6.));
        assert_eq!(session.automation_channel(param), Some(group));
    }
    route(
        &mut session,
        RoutingOp::Insert {
            channel: group,
            index: 0,
            unit: BuiltInEffect::Equalizer.unit(),
        },
    );
    let DeviceId::Plugin(device) = session.channel(group).unwrap().inserts()[0] else {
        panic!("a plug-in device")
    };
    let param = Param::Plugin { device, address: 0 };
    assert_eq!(session.automation_channel(param), Some(group));
    let op = AutomationOp::Insert(point(0, -6.));
    let edit = AutomationEdit::new(&session, Param::Gain(room), op);
    reject(&mut session, edit, EditError::Invalid);
}
