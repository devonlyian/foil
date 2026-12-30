use serde_json::{Value, json};

use super::*;
use crate::review::music::{ChannelProperty, MusicChangeKey as Key};
use crate::session::automation::{AutomationEdit, AutomationOp, MAX_DEVICE_CURVES};
use crate::session::effects::{BuiltInEffect, EffectParameter, MASTERING_LIMITER};
use crate::session::versions::{ChangeSelection, RestoreSource};

const OUTPUT: u64 = 0;
const BAND_1_STATE: u64 = 32;
const BAND_1_FREQUENCY: u64 = 34;

fn draw(session: &mut Session, device: DeviceId, parameter: PluginParameter, address: u64) {
    let DeviceId::Plugin(device) = device else {
        panic!("a plug-in device")
    };
    let op = AutomationOp::Insert(AutomationPoint::new(960, 0.25, Interpolation::Linear));
    let param = Param::Plugin { device, address };
    let edit = AutomationEdit::plugin(session, param, Arc::new(parameter), op);
    session.execute(Command::Automation(edit)).unwrap();
}

/// An audio track with a changed EQ and an untouched, bypassed one.
fn song() -> (Session, ChannelId, [DeviceId; 2]) {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    for index in 0..2 {
        apply_route(
            &mut session,
            RoutingOp::Insert {
                channel: track,
                index,
                unit: BuiltInEffect::Equalizer.unit(),
            },
        );
    }
    let inserts = session.channel(track).unwrap().inserts();
    let devices = [inserts[0], inserts[1]];
    let values =
        [(OUTPUT, -3.), (BAND_1_STATE, 1.), (BAND_1_FREQUENCY, 440.)].map(|(address, value)| {
            let parameter = BuiltInEffect::Equalizer.parameter(address).unwrap();
            (parameter, value)
        });
    session
        .execute(Command::SetEffect {
            device: devices[0],
            values: values.to_vec(),
        })
        .unwrap();
    session.execute(Command::Bypass(track, devices[1])).unwrap();
    (session, track, devices)
}

fn frequency_curve() -> PluginParameter {
    BuiltInEffect::Equalizer
        .parameter(BAND_1_FREQUENCY)
        .unwrap()
        .description()
        .unwrap()
}

#[test]
fn built_in_effects_round_trip_and_leave_defaults_out_of_the_file() {
    let (mut session, _, devices) = song();
    draw(
        &mut session,
        devices[0],
        frequency_curve(),
        BAND_1_FREQUENCY,
    );
    let id = checkpoint(&mut session, "EQ");
    let doc = document(&session);
    let inserts = &doc["fx"]["inserts"];
    assert_eq!(
        inserts[0],
        json!({
            "channel": { "track": 0 },
            "id": inserts[0]["id"],
            "built_in": "equalizer",
            "values": [[OUTPUT, -3.0], [BAND_1_STATE, 1.0], [BAND_1_FREQUENCY, 440.0]],
            "bypassed": false,
        })
    );
    assert_eq!(
        inserts[1],
        json!({
            "channel": { "track": 0 },
            "id": inserts[1]["id"],
            "built_in": "equalizer",
            "bypassed": true,
        })
    );
    assert_eq!(
        doc["tracks"][0]["device_automation"][0]["logarithmic"],
        true
    );

    let reopened = open(&doc).unwrap();
    assert!(session.song_snapshot().matches(&reopened));
    for device in devices {
        assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
    }
    let checkpointed = reopened.versions().checkpoint(id).unwrap().song();
    assert!(checkpointed.matches(&session));
}

#[test]
fn equalizer_bands_saved_without_dynamics_reopen_static() {
    let (session, _, devices) = song();
    let mut doc = document(&session);
    doc["fx"]["inserts"][0]["values"] = json!([[32, 1.0], [34, 440.0], [768, 1.0], [774, 4.0]]);

    let reopened = open(&doc).unwrap();
    let unit = reopened.plugin_state(devices[0]).unwrap();
    let setting = |address| unit.setting(BuiltInEffect::Equalizer.parameter(address).unwrap());
    // The first and last bands keep their addresses and gain static dynamics.
    for (band, state) in [(32, 1.), (768, 1.)] {
        assert_eq!(setting(band), Some(state));
        for (item, default) in [(7, 0.), (8, -30.), (9, 10.), (10, 100.)] {
            assert_eq!(setting(band + item), Some(default));
        }
    }
    assert_eq!(setting(34), Some(440.));
    assert_eq!(setting(774), Some(4.));
}

#[test]
fn compressor_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Compressor.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Threshold, ratio, attack, release, knee, makeup, mix and detector low cut.
    let changed = [-24., 4., 5., 250., 0., 3., 50., 120.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::Compressor.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "compressor");
    assert_eq!(
        insert["values"],
        json!([
            [0, -24.0],
            [1, 4.0],
            [2, 5.0],
            [3, 250.0],
            [4, 0.0],
            [5, 3.0],
            [6, 50.0],
            [7, 120.0],
        ])
    );
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn gate_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Gate.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Threshold, range, attack, hold, release, detector low cut and high cut, and look-ahead.
    let changed = [-30., -60., 2., 100., 250., 80., 9_000., 0.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::Gate.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "gate");
    assert_eq!(
        insert["values"],
        json!([
            [0, -30.0],
            [1, -60.0],
            [2, 2.0],
            [3, 100.0],
            [4, 250.0],
            [5, 80.0],
            [6, 9000.0],
            [7, 0.0],
        ])
    );
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn de_esser_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::DeEsser.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Frequency, threshold, range and shape.
    let changed = [8_000., -36., -6., 0.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::DeEsser.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "deesser");
    assert_eq!(
        insert["values"],
        json!([[0, 8000.0], [1, -36.0], [2, -6.0], [3, 0.0],])
    );
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn limiter_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Limiter.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Gain, ceiling and release.
    let changed = [6., -3., 250.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::Limiter.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "limiter");
    assert_eq!(insert["values"], json!([[0, 6.0], [1, -3.0], [2, 250.0]]));
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn reverb_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Reverb.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Size, decay, pre-delay, damping, low cut, high cut, width and mix.
    let changed = [80., 5., 35., 4_000., 200., 9_000., 60., 25.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::Reverb.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "reverb");
    assert_eq!(
        insert["values"],
        json!([
            [0, 80.0],
            [1, 5.0],
            [2, 35.0],
            [3, 4000.0],
            [4, 200.0],
            [5, 9000.0],
            [6, 60.0],
            [7, 25.0],
        ])
    );
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn delay_settings_keep_their_stored_addresses() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Delay.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    // Note, time, feedback, mode, low cut, high cut and mix.
    let changed = [8., 250., 60., 1., 200., 9_000., 25.];
    let values = (0..).zip(changed).map(|(address, value)| {
        let parameter = BuiltInEffect::Delay.parameter(address).unwrap();
        (parameter, value)
    });
    session
        .execute(Command::SetEffect {
            device,
            values: values.collect(),
        })
        .unwrap();

    let doc = document(&session);
    let insert = &doc["fx"]["inserts"][0];
    assert_eq!(insert["built_in"], "delay");
    assert_eq!(
        insert["values"],
        json!([
            [0, 8.0],
            [1, 250.0],
            [2, 60.0],
            [3, 1.0],
            [4, 200.0],
            [5, 9000.0],
            [6, 25.0],
        ])
    );
    let reopened = open(&doc).unwrap();
    assert_eq!(reopened.plugin_state(device), session.plugin_state(device));
}

#[test]
fn limiter_quality_defaults_to_high_and_stores_only_standard() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Limiter.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    let quality = BuiltInEffect::Limiter.parameter(3).unwrap();
    assert!(!quality.spec().automatable);
    let setting = |session: &Session| session.plugin_state(device).unwrap().setting(quality);
    assert_eq!(setting(&session), Some(1.));

    let high = document(&session);
    assert_eq!(high["fx"]["inserts"][0].get("values"), None);
    assert_eq!(setting(&open(&high).unwrap()), Some(1.));

    for value in [-1., 0.5, 2., f32::NAN] {
        let edit = Command::SetEffect {
            device,
            values: vec![(quality, value)],
        };
        assert_eq!(session.execute(edit), Err(EditError::Invalid), "{value}");
    }
    assert_eq!(setting(&session), Some(1.));

    session
        .execute(Command::SetEffect {
            device,
            values: vec![(quality, 0.)],
        })
        .unwrap();
    let standard = document(&session);
    assert_eq!(standard["fx"]["inserts"][0]["values"], json!([[3, 0.0]]));
    assert_eq!(setting(&open(&standard).unwrap()), Some(0.));

    session.execute(Command::Undo).unwrap();
    assert_eq!(setting(&session), Some(1.));
    session.execute(Command::Redo).unwrap();
    assert_eq!(setting(&session), Some(0.));

    let mut invalid = standard;
    invalid["fx"]["inserts"][0]["values"] = json!([[3, 2.0]]);
    assert_eq!(invalid_reason(&invalid), "invalid built-in effect");
}

#[test]
fn a_v10_song_keeps_its_exact_records() {
    let (mut session, ..) = restore_fx_song();
    let (_, synth) = synth_track(&mut session, au_patch());
    let cutoff = PluginParameter::new("Cutoff", "Hz", 20. ..20_000., false).unwrap();
    draw(&mut session, synth, cutoff, 7);
    checkpoint(&mut session, "Original");
    let mut legacy = document(&session);
    legacy["format_version"] = 10.into();
    assert!(!legacy.to_string().contains("logarithmic"));

    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
    fs::write(&path, &bytes).unwrap();
    let opened = read_project(&path)
        .unwrap()
        .open(path.parent(), |_| None)
        .unwrap();
    let target = SaveTarget::Existing(path.clone());
    save_project(opened.to_project_file().unwrap(), target).unwrap();
    let backup = fs::read(folder.path().join("song.foil.v10.bak")).unwrap();
    assert_eq!(backup, bytes);
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    // The same checkpoint digests name the same records.
    for key in ["fx", "tracks", "versions"] {
        assert_eq!(upgraded[key], legacy[key]);
    }
}

#[test]
fn older_formats_cannot_contain_built_in_effects() {
    const REASON: &str = "legacy project contains built-in effects";
    let (mut session, track, devices) = song();
    let mut working = document(&session);
    working.as_object_mut().unwrap().remove("versions");

    checkpoint(&mut session, "EQ");
    for device in devices {
        apply_route(
            &mut session,
            RoutingOp::Remove {
                channel: track,
                device,
            },
        );
    }
    let history = document(&session);

    let (mut session, ..) = restore_fx_song();
    let (_, synth) = synth_track(&mut session, au_patch());
    let cutoff = PluginParameter::new("Cutoff", "Hz", 20. ..20_000., false).unwrap();
    draw(&mut session, synth, cutoff, 7);
    checkpoint(&mut session, "Curve");
    let mut curve = document(&session);
    let mut curve_history = curve.clone();
    curve.as_object_mut().unwrap().remove("versions");
    curve["tracks"][1]["device_automation"][0]["logarithmic"] = true.into();
    let record = curve_history["versions"]["objects"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .find(|object| !object["record"]["device_automation"].is_null())
        .unwrap();
    record["record"]["device_automation"][0]["logarithmic"] = true.into();

    for mut doc in [working, history, curve, curve_history] {
        doc["format_version"] = 10.into();
        assert_eq!(invalid_reason(&doc), REASON);
    }
}

#[test]
fn curves_that_do_not_match_their_built_in_parameter_are_rejected() {
    let (mut session, _, devices) = song();
    draw(
        &mut session,
        devices[0],
        frequency_curve(),
        BAND_1_FREQUENCY,
    );
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    assert!(open(&doc).is_ok());

    for (field, value) in [
        ("address", json!(31)),
        // The band's state takes no curve.
        ("address", json!(BAND_1_STATE)),
        ("name", json!("Cutoff")),
        ("maximum", json!(20_000.0)),
        ("logarithmic", json!(false)),
    ] {
        let mut invalid = doc.clone();
        invalid["tracks"][0]["device_automation"][0][field] = value;
        assert_eq!(
            invalid_reason(&invalid),
            "invalid plug-in automation",
            "{field}"
        );
    }
}

#[test]
fn a_built_in_effect_keeps_every_curve_through_partial_restore_and_reopening() {
    let (mut session, track, devices) = song();
    let DeviceId::Plugin(device) = devices[0] else {
        panic!("a plug-in device")
    };
    let mut parameters = BuiltInEffect::Equalizer
        .parameters()
        .filter(|parameter| parameter.spec().automatable);
    let first: Vec<_> = parameters.by_ref().take(MAX_DEVICE_CURVES).collect();
    let extra = parameters.next().unwrap();
    let add = |session: &mut Session, parameter: EffectParameter| {
        let description = parameter.description().unwrap();
        draw(session, devices[0], description, parameter.address());
    };
    add(&mut session, extra);
    let base = checkpoint(&mut session, "One curve");
    session.execute(Command::Undo).unwrap();
    for &parameter in &first {
        add(&mut session, parameter);
    }

    let row = Key::Channel(
        track,
        ChannelProperty::Automation(Param::Plugin {
            device,
            address: extra.address(),
        }),
    );
    let selection = ChangeSelection::new(&session, RestoreSource::Checkpoint(base), [row].into());
    version(&mut session, VersionOp::RestoreChanges(selection));
    assert_eq!(session.device_curves(device).count(), MAX_DEVICE_CURVES + 1);

    let reopened = open(&document(&session)).unwrap();
    assert!(
        reopened
            .device_curves(device)
            .eq(session.device_curves(device))
    );
}

#[test]
fn a_built_in_effect_cannot_be_inserted_under_another_name() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let effect = BuiltInEffect::Equalizer;
    for name in ["My EQ", "eq", "EQ "] {
        let unit = PluginState::new(PluginKey::BuiltIn(effect), name, Arc::default())
            .with_own(effect.unit().own().clone());
        for operation in [
            RoutingOp::Insert {
                channel: track,
                index: 0,
                unit: unit.clone(),
            },
            RoutingOp::AddReturn {
                source: Some(track),
                unit: unit.clone(),
            },
        ] {
            let edit = RoutingEdit::new(&session, operation);
            assert_eq!(
                session.execute(Command::Routing(edit)),
                Err(EditError::InvalidPlugin),
                "{name}"
            );
        }
    }
}

#[test]
fn damaged_built_in_effects_are_rejected() {
    let (session, ..) = song();
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    assert!(open(&doc).is_ok());

    for (path, value) in [
        ("built_in", json!("reverb")),
        ("values", json!([[31, 0.0]])),
        ("values", json!([[u64::MAX, 0.0]])),
        ("values", json!([[OUTPUT, 1.0], [OUTPUT, 2.0]])),
        ("values", json!([[BAND_1_FREQUENCY, 440.0], [OUTPUT, 1.0]])),
        ("values", json!([[OUTPUT, 25.0]])),
        ("values", json!([[BAND_1_STATE, 0.5]])),
        ("id", doc["fx"]["inserts"][1]["id"].clone()),
        ("channel", json!({ "track": 9 })),
    ] {
        let mut invalid = doc.clone();
        invalid["fx"]["inserts"][0][path] = value;
        assert_eq!(
            invalid_reason(&invalid),
            "invalid built-in effect",
            "{path}"
        );
    }

    // An entry has one shape: a built-in effect carries no plug-in data.
    doc["fx"]["inserts"][0]["state_base64"] = "".into();
    assert!(open(&doc).is_err());
}

/// A song with mastering turned on, an EQ ahead of the limiter and a target of -9 LUFS.
fn mastered_song() -> Session {
    let (mut session, ..) = song();
    apply_route(&mut session, RoutingOp::Mastering(true));
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: ChannelId::Mastering,
            index: 0,
            unit: BuiltInEffect::Equalizer.unit(),
        },
    );
    session
        .execute(Command::Set(Param::MasteringTarget, -9.))
        .unwrap();
    session
}

fn assert_same_mastering(actual: &Session, expected: &Session) {
    assert_eq!(actual.mastering(), expected.mastering());
    assert_eq!(actual.mastering_on(), expected.mastering_on());
    assert_eq!(
        actual.value(Param::MasteringTarget),
        expected.value(Param::MasteringTarget)
    );
    for &device in expected.mastering().unwrap().inserts() {
        assert_eq!(actual.plugin_state(device), expected.plugin_state(device));
    }
}

#[test]
fn mastering_reopens_as_it_was_on_or_off() {
    let mut session = mastered_song();
    assert_same_mastering(&open(&document(&session)).unwrap(), &session);

    apply_route(&mut session, RoutingOp::Mastering(false));
    let reopened = open(&document(&session)).unwrap();
    assert!(!reopened.mastering_on());
    assert_same_mastering(&reopened, &session);
}

#[test]
fn each_checkpoint_and_branch_keeps_its_own_mastering() {
    let mut session = mastered_song();
    let main = session.versions().active_branch();
    let base = checkpoint(&mut session, "Mastered");
    let other = fork(&mut session, "Louder", base);
    session
        .execute(Command::Set(Param::MasteringTarget, -7.))
        .unwrap();
    apply_route(&mut session, RoutingOp::Mastering(false));
    version(&mut session, VersionOp::Switch(main));

    let mut reopened = open(&document(&session)).unwrap();
    assert_same_mastering(&reopened, &session);
    version(&mut session, VersionOp::Switch(other));
    version(&mut reopened, VersionOp::Switch(other));
    assert_same_mastering(&reopened, &session);
    version(&mut session, VersionOp::Restore(base));
    version(&mut reopened, VersionOp::Restore(base));
    assert_same_mastering(&reopened, &session);
}

#[test]
fn a_song_without_mastering_writes_no_mastering_and_opens_from_v21() {
    let (mut session, ..) = song();
    fix_audio(&mut session);
    let mut doc = document(&session);
    assert_eq!(doc["fx"].get("mastering"), None);
    doc["format_version"] = 21.into();
    assert_eq!(open(&doc).unwrap().mastering(), None);
}

#[test]
fn a_v21_limiter_keeps_its_four_settings_and_gets_no_input_cut() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    fix_audio(&mut session);
    let track = session.channels()[0].id();
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: BuiltInEffect::Limiter.unit(),
        },
    );
    let device = session.channel(track).unwrap().inserts()[0];
    let parameter = |address| BuiltInEffect::Limiter.parameter(address).unwrap();
    let saved = [(0, 6.), (1, -3.), (2, 250.), (3, 0.)];
    session
        .execute(Command::SetEffect {
            device,
            values: saved
                .map(|(address, value)| (parameter(address), value))
                .to_vec(),
        })
        .unwrap();
    let mut doc = document(&session);
    doc["format_version"] = 21.into();

    let reopened = open(&doc).unwrap();
    let unit = reopened.plugin_state(device).unwrap();
    for (address, value) in saved.into_iter().chain([(4, 0.)]) {
        assert_eq!(unit.setting(parameter(address)), Some(value), "{address}");
    }
}

#[test]
fn no_other_unit_can_take_the_mastering_limiter_id() {
    let (session, ..) = song();
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    doc["fx"]["inserts"][0]["id"] = json!(MASTERING_LIMITER);
    assert_eq!(invalid_reason(&doc), "invalid mastering");

    let mut session = Session::empty();
    synth_track(&mut session, au_patch());
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    doc["tracks"][0]["instrument"]["au"]["id"] = json!(MASTERING_LIMITER);
    assert_eq!(invalid_reason(&doc), "invalid Audio Unit instrument");
}

#[test]
fn older_formats_cannot_contain_mastering() {
    let mut session = mastered_song();
    let mut working = document(&session);
    working.as_object_mut().unwrap().remove("versions");

    checkpoint(&mut session, "Mastered");
    // Takes back the target, the EQ and turning mastering on.
    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    assert_eq!(session.mastering(), None);
    let history = document(&session);

    for mut doc in [working, history] {
        doc["format_version"] = 21.into();
        assert_eq!(invalid_reason(&doc), "legacy project contains mastering");
    }
}

#[test]
fn damaged_mastering_is_rejected() {
    let session = mastered_song();
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    assert!(open(&doc).is_ok());

    let inserts = doc["fx"]["inserts"].as_array().unwrap();
    let limiter = inserts
        .iter()
        .position(|insert| insert["id"] == json!(MASTERING_LIMITER))
        .unwrap();
    let equalizer = inserts
        .iter()
        .position(|insert| insert["channel"] == "mastering" && insert["built_in"] != "limiter")
        .unwrap();

    let mut missing = doc.clone();
    missing["fx"]["inserts"]
        .as_array_mut()
        .unwrap()
        .remove(limiter);
    let mut not_last = doc.clone();
    not_last["fx"]["inserts"]
        .as_array_mut()
        .unwrap()
        .swap(equalizer, limiter);
    let mut bypassed = doc.clone();
    bypassed["fx"]["inserts"][limiter]["bypassed"] = true.into();
    let mut renamed = doc.clone();
    renamed["fx"]["inserts"][limiter]["id"] = json!("5f0c1c52-9d2e-4a57-9b0f-3f6f2f7f4c11");
    let mut keyed = doc.clone();
    keyed["fx"]["inserts"][equalizer]["sidechain"] = json!("master");
    for invalid in [missing, not_last, bypassed, renamed, keyed] {
        assert_eq!(invalid_reason(&invalid), "invalid mastering");
    }

    let mut target = doc.clone();
    target["fx"]["mastering"]["target_lufs"] = json!(-31.0);
    assert_eq!(invalid_reason(&target), "mixer value out of range");

    // Without its entry there is no channel for the inserts.
    doc["fx"].as_object_mut().unwrap().remove("mastering");
    assert_eq!(invalid_reason(&doc), "invalid built-in effect");
}
