use serde_json::{Value, json};

use super::*;

const CLASS: &str = "84E8DE5F92554F5396FAE4133C935A18";

fn vst3(class: &str, version: &str, instrument: bool, state: &[u8]) -> PluginState {
    PluginState::new(
        PluginKey::Vst3 {
            class: class.parse().unwrap(),
            version: version.into(),
            instrument,
        },
        "Synth",
        state.into(),
    )
}

/// An instrument track with one insert, both VST3.
fn song() -> (Session, ChannelId, DeviceId, DeviceId) {
    let mut session = Session::empty();
    let (track, synth) = synth_track(&mut session, vst3(CLASS, "1.0", true, &[0, 1, 255]));
    apply_route(
        &mut session,
        RoutingOp::Insert {
            channel: track,
            index: 0,
            unit: vst3(&CLASS.replace("84E8", "00FF"), "", false, &[7]),
        },
    );
    let insert = session.channel(track).unwrap().inserts()[0];
    (session, track, synth, insert)
}

fn document(session: &Session) -> Value {
    serde_json::to_value(session.to_project_file().unwrap()).unwrap()
}

fn open(doc: Value) -> Result<Session, StorageError> {
    serde_json::from_value::<ProjectFile>(doc)?.open(None, |_| None)
}

#[test]
fn a_vst3_class_has_one_text_in_the_order_people_read_it() {
    let class: Vst3Class = CLASS.parse().unwrap();
    assert_eq!(class.bytes()[..4], [0x84, 0xE8, 0xDE, 0x5F]);
    assert_eq!(class.to_string(), CLASS);
    for text in ["", &CLASS[..31], &CLASS.to_lowercase(), &"é".repeat(16)] {
        assert!(text.parse::<Vst3Class>().is_err(), "{text}");
    }
}

#[test]
fn vst3_devices_survive_projects_and_checkpoints_and_take_a_new_version() {
    let (mut session, track, synth, insert) = song();
    let base = checkpoint(&mut session, "Original");
    apply_route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device: synth,
            state: Arc::from([4]),
            own: Arc::from([(3, 0.5)]),
            version: Some("1.1".into()),
        },
    );
    let opened = open(document(&session)).unwrap();
    assert!(session.song_snapshot().matches(&opened));
    let saved = opened.plugin_state(synth).unwrap();
    assert_eq!(
        saved,
        &vst3(CLASS, "1.1", true, &[4]).with_own(Arc::from([(3, 0.5)]))
    );
    let original = opened.versions().checkpoint(base).unwrap().song();
    let before = original.plugin_state(synth).unwrap();
    assert_eq!(before, &vst3(CLASS, "1.0", true, &[0, 1, 255]));
    // Another version is the same plug-in; an effect of the same class is not.
    assert!(before.key().same_plugin(saved.key()));
    assert!(
        !vst3(CLASS, "1.1", false, &[])
            .key()
            .same_plugin(saved.key())
    );
    assert_eq!(opened.plugin_state(insert).unwrap().state().as_ref(), [7]);
}

#[test]
fn vst3_records_have_their_own_shape_and_refuse_damage() {
    let (session, ..) = song();
    let doc = document(&session);
    let insert = json!({
        "channel": { "track": 0 },
        "id": doc["fx"]["inserts"][0]["id"],
        "vst3_class": "00FFDE5F92554F5396FAE4133C935A18",
        "version": "",
        "name": "Synth",
        "state_base64": "Bw==",
        "bypassed": false,
    });
    assert_eq!(doc["fx"]["inserts"][0], insert);
    let slot = &doc["tracks"][0]["instrument"]["vst3"];
    assert_eq!(slot["vst3_class"], CLASS);
    assert_eq!(slot.as_object().unwrap().len(), 5);

    for (path, value) in [
        ("/fx/inserts/0/vst3_class", json!("0".repeat(32))),
        ("/fx/inserts/0/vst3_class", json!("00ff")),
        ("/fx/inserts/0/version", json!("1\n")),
        ("/tracks/0/instrument/vst3/vst3_class", json!(7)),
        ("/tracks/0/instrument/vst3/id", insert["id"].clone()),
        ("/tracks/0/instrument/vst3", insert.clone()),
        ("/tracks/0/instrument", json!({ "clap": slot })),
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(open(invalid).is_err(), "{path}");
    }
}

#[test]
fn a_v9_song_keeps_its_exact_records_and_cannot_contain_vst3() {
    let (mut session, ..) = restore_fx_song();
    synth_track(&mut session, au_patch());
    checkpoint(&mut session, "Original");
    let mut legacy = document(&session);
    legacy["format_version"] = 9.into();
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
    let backup = fs::read(folder.path().join("song.foil.v9.bak")).unwrap();
    assert_eq!(backup, bytes);
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    for key in ["fx", "tracks", "versions"] {
        assert_eq!(upgraded[key], legacy[key]);
    }

    let mut instrument = document(&song().0);
    let mut insert = instrument.clone();
    insert["tracks"][0]["instrument"] = "foil.piano".into();
    instrument.as_object_mut().unwrap().remove("fx");
    let (mut session, track, _, device) = song();
    checkpoint(&mut session, "VST3");
    apply_route(
        &mut session,
        RoutingOp::Remove {
            channel: track,
            device,
        },
    );
    apply_route(
        &mut session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: None,
        },
    );
    for mut invalid in [instrument, insert, document(&session)] {
        invalid["format_version"] = 9.into();
        assert!(matches!(
            open(invalid),
            Err(StorageError::Invalid(
                "legacy project contains VST3 plug-ins"
            ))
        ));
    }
}
