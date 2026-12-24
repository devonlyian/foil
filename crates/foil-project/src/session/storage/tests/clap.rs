use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::*;
use crate::{
    review::music,
    session::versions::{ChangeSelection, RestoreSource},
};

fn clap(id: &str, version: &str, instrument: bool, state: &[u8]) -> PluginState {
    PluginState::new(
        PluginKey::Clap {
            id: id.into(),
            version: version.into(),
            instrument,
        },
        "Synth",
        state.into(),
    )
}

/// An instrument track with one insert, both CLAP.
fn song() -> (Session, ChannelId, DeviceId, DeviceId) {
    let mut session = Session::empty();
    let (track, synth) = synth_track(
        &mut session,
        clap("org.foil.synth", "1.0", true, &[0, 1, 255]),
    );
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: clap("org.foil.gain", "2.1", false, &[7]),
        },
    );
    let gain = session.channel(track).unwrap().inserts()[0];
    (session, track, synth, gain)
}

fn set_state(session: &mut Session, track: ChannelId, device: DeviceId, state: &[u8], to: &str) {
    apply_route(
        session,
        RoutingOp::State {
            channel: track,
            device,
            state: state.into(),
            own: Arc::default(),
            version: Some(to.into()),
        },
    );
}

fn installed(session: &Session, device: DeviceId) -> (&str, &[u8]) {
    let unit = session.plugin_state(device).unwrap();
    let PluginKey::Clap { version, .. } = unit.key() else {
        panic!("a CLAP device")
    };
    (version, unit.state())
}

fn open(doc: Value) -> Result<Session, StorageError> {
    serde_json::from_value::<ProjectFile>(doc)?.open(None, |_| None)
}

#[test]
fn clap_devices_survive_projects_checkpoints_restores_and_merges() {
    let (mut session, track, synth, gain) = song();
    let base = checkpoint(&mut session, "Original");
    let main = session.versions().active_branch();
    let other = fork(&mut session, "Alternate", base);
    set_state(&mut session, track, synth, &[4], "1.1");
    version(&mut session, VersionOp::Switch(main));
    set_state(&mut session, track, gain, &[8, 9], "2.2");

    let dir = tempdir().unwrap();
    let file = session.to_project_file().unwrap();
    let path = save_project(file.clone(), SaveTarget::New(dir.path().join("Song"))).unwrap();
    let recovery = recovery_path(&path);
    write_recovery(file, &recovery, path.parent()).unwrap();
    for path in [path, recovery] {
        let mut opened = read_project(&path)
            .unwrap()
            .open(path.parent(), |_| None)
            .unwrap();
        assert!(session.song_snapshot().matches(&opened));
        assert_eq!(installed(&opened, gain), ("2.2", &[8, 9][..]));
        assert_eq!(installed(&opened, synth), ("1.0", &[0, 1, 255][..]));
        assert_eq!(opened.device_name(synth), Some("Synth"));

        let plan = opened.merge_request(other).unwrap().plan().unwrap();
        assert_eq!(plan.conflicts().count(), 0);
        version(&mut opened, VersionOp::Merge(Box::new(plan)));
        assert_eq!(installed(&opened, gain), ("2.2", &[8, 9][..]));
        assert_eq!(installed(&opened, synth), ("1.1", &[4][..]));

        let original = opened.versions().checkpoint(base).unwrap().song().clone();
        let changed = music::compare(&opened.song_snapshot(), &original);
        let only_gain = changed
            .iter()
            .map(|row| row.key())
            .filter(|key| {
                matches!(
                    key,
                    music::MusicChangeKey::Channel(_, music::ChannelProperty::InsertState(device))
                        if *device == gain
                )
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(only_gain.len(), 1, "{changed:?}");
        let source = RestoreSource::Checkpoint(base);
        let changes = ChangeSelection::new(&opened, source, only_gain);
        version(&mut opened, VersionOp::RestoreChanges(changes));
        assert_eq!(installed(&opened, gain), ("2.1", &[7][..]));
        assert_eq!(installed(&opened, synth), ("1.1", &[4][..]));
        opened.execute(Command::Undo).unwrap();
        assert_eq!(installed(&opened, gain), ("2.2", &[8, 9][..]));
    }
}

#[test]
fn a_new_clap_version_is_saved_only_with_new_settings() {
    let (mut session, track, synth, _) = song();
    let stamp = (session.revision(), session.history().head());
    set_state(&mut session, track, synth, &[0, 1, 255], "9.0");
    assert_eq!(stamp, (session.revision(), session.history().head()));
    assert_eq!(installed(&session, synth), ("1.0", &[0, 1, 255][..]));

    set_state(&mut session, track, synth, &[5], "9.0");
    assert_eq!(installed(&session, synth), ("9.0", &[5][..]));
    session.execute(Command::Undo).unwrap();
    assert_eq!(installed(&session, synth), ("1.0", &[0, 1, 255][..]));

    let bad = RoutingOp::State {
        channel: track,
        device: synth,
        state: Arc::from([6]),
        own: Arc::default(),
        version: Some("1\n2".into()),
    };
    let edit = Command::Routing(RoutingEdit::new(&session, bad));
    assert_eq!(session.execute(edit), Err(EditError::InvalidPlugin));
    assert_eq!(installed(&session, synth), ("1.0", &[0, 1, 255][..]));
}

#[test]
fn clap_devices_must_match_their_slot_and_name_a_valid_plugin() {
    let (mut session, track, ..) = song();
    let insert = |unit| RoutingOp::Insert {
        channel: track,
        index: 0,
        unit,
    };
    let long = "x".repeat(256);
    for op in [
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(clap("org.foil.gain", "1", false, &[])),
        },
        insert(clap("org.foil.synth", "1", true, &[])),
        insert(clap("", "1", false, &[])),
        insert(clap(&long, "1", false, &[])),
        insert(clap("a\u{7}b", "1", false, &[])),
        insert(clap("a", &long, false, &[])),
    ] {
        let edit = Command::Routing(RoutingEdit::new(&session, op));
        assert_eq!(session.execute(edit), Err(EditError::InvalidPlugin));
    }

    let doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let insert = json!({
        "channel": { "track": 0 },
        "id": doc["fx"]["inserts"][0]["id"],
        "plugin": "org.foil.gain",
        "version": "2.1",
        "name": "Synth",
        "state_base64": "Bw==",
        "bypassed": false,
    });
    assert_eq!(doc["fx"]["inserts"][0], insert);
    let slot = &doc["tracks"][0]["instrument"]["clap"];
    assert_eq!(slot["plugin"], "org.foil.synth");
    assert_eq!(slot.as_object().unwrap().len(), 5);

    for (path, value) in [
        ("/fx/inserts/0/plugin", json!("")),
        ("/fx/inserts/0/version", json!("1\n")),
        ("/fx/inserts/0/name", json!("")),
        ("/fx/inserts/0/state_base64", json!("@")),
        ("/tracks/0/instrument/clap/plugin", json!(long)),
        ("/tracks/0/instrument/clap/id", insert["id"].clone()),
        // An insert is not an instrument, whatever it is called.
        ("/tracks/0/instrument/clap", insert.clone()),
        ("/tracks/0/instrument", json!({ "au": slot })),
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(open(invalid).is_err(), "{path}");
    }
}

#[test]
fn a_v7_audio_unit_song_keeps_its_exact_records_and_cannot_contain_clap() {
    let (mut session, ..) = restore_fx_song();
    synth_track(&mut session, au_patch());
    checkpoint(&mut session, "Original");
    let mut legacy = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    legacy["format_version"] = 7.into();
    let insert = &legacy["fx"]["inserts"][0];
    let text = format!(
        concat!(
            r#"{{"channel":{{"track":0}},"id":{},"component_type":1635083896,"subtype":1684368505,"#,
            r#""manufacturer":1634758764,"name":"Echo","version":65536,"state_base64":"AAH/","bypassed":false}}"#,
        ),
        insert["id"]
    );
    // The order of these fields is part of every checkpoint's identity.
    let capture = serde_json::to_string(&session.to_project_file().unwrap()).unwrap();
    assert!(capture.contains(&text), "{text}\n{capture}");

    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
    fs::write(&path, &bytes).unwrap();
    let opened = read_project(&path)
        .unwrap()
        .open(path.parent(), |_| None)
        .unwrap();
    assert!(session.song_snapshot().matches(&opened));
    let target = SaveTarget::Existing(path.clone());
    save_project(opened.to_project_file().unwrap(), target).unwrap();
    assert_eq!(
        fs::read(folder.path().join("song.foil.v7.bak")).unwrap(),
        bytes
    );
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    for key in ["fx", "tracks", "versions"] {
        assert_eq!(upgraded[key], legacy[key]);
    }

    let (session, ..) = song();
    let mut instrument = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let mut insert = instrument.clone();
    insert["tracks"][0]["instrument"] = "foil.piano".into();
    instrument.as_object_mut().unwrap().remove("fx");
    let history = |remove: fn(&mut Session, ChannelId)| {
        let (mut session, track, ..) = song();
        checkpoint(&mut session, "CLAP");
        remove(&mut session, track);
        let mut doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
        doc["format_version"] = 7.into();
        doc
    };
    let historic = history(|session, track| {
        apply_route(
            session,
            RoutingOp::SetInstrument {
                channel: track,
                unit: None,
            },
        );
        let device = session.channel(track).unwrap().inserts()[0];
        apply_route(
            session,
            RoutingOp::Remove {
                channel: track,
                device,
            },
        );
    });
    assert!(historic.get("fx").is_none());
    for mut invalid in [instrument, insert, historic] {
        invalid["format_version"] = 7.into();
        assert!(matches!(
            open(invalid),
            Err(StorageError::Invalid(
                "legacy project contains CLAP plug-ins"
            ))
        ));
    }
}
