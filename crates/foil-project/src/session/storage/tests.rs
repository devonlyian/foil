use super::*;
use crate::session::timing::{TimingChange, TimingEdit};
use crate::session::{
    editing::{ClipEdit, Operation, Selection},
    fixtures::{NEW_TRACK, add, at, media, recording_source, source},
    media::{MediaRelink, RelinkAction},
    midi::{CcInput, MidiClipInput, MidiOp, MidiRecordMode, MidiRecordedPass, NoteInput},
    routing::{AuKey, MAX_PLUGIN_STATE_BYTES, PluginKey, RoutingEdit, RoutingOp},
    versions::{BranchId, CheckpointId, VersionFrom, VersionOp, VersionReason},
};
use crate::time::TempoRate;
use tempfile::tempdir;

fn apply_route(session: &mut Session, operation: RoutingOp) {
    session
        .execute(Command::Routing(RoutingEdit::new(session, operation)))
        .unwrap();
}

fn document(session: &Session) -> serde_json::Value {
    serde_json::to_value(session.to_project_file().unwrap()).unwrap()
}

fn open(doc: &serde_json::Value) -> Result<Session, StorageError> {
    serde_json::from_str::<ProjectFile>(&doc.to_string())?.open(None, |_| None)
}

fn invalid_reason(doc: &serde_json::Value) -> &'static str {
    match open(doc) {
        Err(StorageError::Invalid(reason)) => reason,
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("a damaged project opened"),
    }
}

/// Opts the audio into fixed timing, which formats before 27 assume.
fn fix_audio(session: &mut Session) {
    let tempo = session.tempo.clone();
    for channel in Arc::make_mut(&mut session.channels) {
        channel.tempo_mode = AudioTempo::Fixed;
    }
    let fixed = |source, start| {
        let placement =
            AudioPlacement::new(source, AudioAnchor::Time(start), None, 1_000_000).unwrap();
        let warp = AudioWarp::new(&placement, AudioTempo::Fixed, None, &tempo).unwrap();
        (placement, warp)
    };
    for clip in Arc::make_mut(&mut session.clips) {
        if let ClipSpan::Wav {
            time,
            placement,
            warp,
            ..
        } = &mut Arc::make_mut(clip).span
        {
            (*placement, *warp) = fixed(placement.source(), time.start);
        }
    }
    for take in Arc::make_mut(&mut session.takes) {
        (take.placement, take.warp) = fixed(take.placement.source(), take.time.start);
    }
    for media in Arc::make_mut(&mut session.media) {
        media.file_timing = None;
    }
}

fn restore_fx_song() -> (Session, ChannelId, ChannelId, DeviceId) {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let key = AuKey::new(
        u32::from_be_bytes(*b"aufx"),
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    );
    let unit = PluginState::new(
        PluginKey::AudioUnit {
            component: key,
            version: 65_536,
        },
        "Echo",
        Arc::from([0, 1, 255]),
    );
    for index in 0..2 {
        apply_route(
            &mut session,
            RoutingOp::Insert {
                channel: track,
                index,
                unit: unit.clone(),
            },
        );
    }
    let first = session.channel(track).unwrap().inserts()[0];
    apply_route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit,
        },
    );
    let fx = session.channels()[1].id();
    session.execute(Command::Bypass(track, first)).unwrap();
    session
        .execute(Command::Set(Param::Send(track, fx), 9.))
        .unwrap();
    session
        .execute(Command::Set(Param::SendPan(track, fx), 73.))
        .unwrap();
    session.execute(Command::Set(Param::Gain(fx), -3.)).unwrap();
    apply_route(
        &mut session,
        RoutingOp::Move {
            channel: track,
            device: first,
            index: 1,
        },
    );
    apply_route(
        &mut session,
        RoutingOp::SendMode {
            source: track,
            target: fx,
            enabled: false,
            pre_fader: true,
            pan_locked: false,
        },
    );
    fix_audio(&mut session);
    (session, track, fx, first)
}

#[test]
fn fx_round_trips_in_working_songs_checkpoints_and_recovery() {
    let (mut session, track, fx, first) = restore_fx_song();
    let base = checkpoint(&mut session, "Mix with Echo");
    let main = session.versions().active_branch();
    let original = session.song_snapshot();
    let second = fork(&mut session, "Alternate mix", base);
    apply_route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device: first,
            state: Arc::from([7, 3]),
            own: Arc::default(),
            version: None,
        },
    );
    let changed = session.song_snapshot();
    version(&mut session, VersionOp::Switch(main));
    apply_route(&mut session, RoutingOp::RemoveReturn(fx));
    let without_return = session.song_snapshot();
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
        assert!(without_return.matches(&opened));
        version(&mut opened, VersionOp::Switch(second));
        assert!(changed.matches(&opened));
        assert_eq!(opened.reset_value(Param::Send(track, fx)), Some(0.));
        assert_eq!(
            opened.plugin_state(first).unwrap().state().as_ref(),
            &[7, 3]
        );
        version(&mut opened, VersionOp::Restore(base));
        assert!(original.matches(&opened));
        assert_eq!(
            opened.plugin_state(first).unwrap().state().as_ref(),
            &[0, 1, 255]
        );
        opened.execute(Command::Undo).unwrap();
        assert!(changed.matches(&opened));
    }
}

#[test]
fn legacy_v3_history_still_hashes_and_backup_preserves_original() {
    let mut session = Session::empty();
    let base = checkpoint(&mut session, "Empty");
    let folder = tempdir().unwrap();
    let path = folder.path().join("old.foil");
    let backup = folder.path().join("old.foil.v3.bak");
    let mut wire = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    wire["format_version"] = 3.into();
    // Version 3's exact ordered encoding of this song, before the optional FX key existed.
    let song = format!(
        concat!(
            r#"{{"tempo_bpm":{},"counters":{{"next_track_id":0,"next_clip_id":0,"next_media_id":0,"next_take_id":1,"next_event_id":1}},"#,
            r#""master":{{"gain_db":0.0,"pan":0.0,"muted":false}},"tracks":[],"clips":[],"midi_clips":[],"takes":[],"midi_takes":[],"crossfades":[],"media":[]}}"#,
        ),
        session.tempo().initial_rate().bpm().round() as u16
    );
    let digest = digest_hex(Sha256::digest(song.as_bytes()).into());
    assert!(wire["versions"]["songs"].get(&digest).is_some());
    let bytes = serde_json::to_vec_pretty(&wire).unwrap();
    fs::write(&path, &bytes).unwrap();
    let mut opened = read_project(&path)
        .unwrap()
        .open(path.parent(), |_| None)
        .unwrap();
    let snapshot = opened.versions().checkpoint(base).unwrap().song().clone();
    opened.execute(Command::AddAudioTrack).unwrap();
    version(&mut opened, VersionOp::Restore(base));
    assert!(snapshot.matches(&opened));
    let capture = opened.to_project_file().unwrap();
    fs::write(&backup, b"keep").unwrap();
    assert!(matches!(
        save_project(capture.clone(), SaveTarget::Existing(path.clone())),
        Err(StorageError::UpgradeBackupConflict(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&backup).unwrap(), b"keep");
    fs::remove_file(&backup).unwrap();
    save_project(capture, SaveTarget::Existing(path.clone())).unwrap();
    assert_eq!(fs::read(&backup).unwrap(), bytes);
    let upgraded: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    assert!(upgraded.get("fx").is_none());
    assert!(upgraded["versions"]["songs"].get(&digest).is_some());
}

#[test]
fn automation_legacy_backup_and_branch_recovery() {
    use crate::session::automation::{
        AutomationEdit, AutomationOp, AutomationPoint, Interpolation,
    };

    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let backup = folder.path().join("song.foil.v4.bak");
    let recovery = folder.path().join("recovery.foil");
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    fix_audio(&mut session);
    let gain = Param::Gain(session.channels()[0].id());
    let pan = Param::Pan(instrument(&mut session, 60).0);
    session.execute(Command::Set(gain, -3.)).unwrap();
    session.execute(Command::Set(pan, 12.)).unwrap();
    let original = checkpoint(&mut session, "Base");
    let main = session.versions().active_branch();
    let mut legacy = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    legacy["format_version"] = 4.into();
    assert!(legacy["tracks"][0].get("gain_automation").is_none());
    let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
    fs::write(&path, &bytes).unwrap();
    let open = |file: &Path| {
        read_project(file)
            .unwrap()
            .open(file.parent(), |_| None)
            .unwrap()
    };
    let mut song = open(&path);
    let branch = fork(&mut song, "Curves", original);
    for (param, values) in [(gain, [-12., 0.]), (pan, [-100., 100.])] {
        for (pulse, value, interpolation) in [
            (0, values[0], Interpolation::Smooth),
            (1920, values[1], Interpolation::Linear),
        ] {
            let op = AutomationOp::Insert(AutomationPoint::new(pulse, value, interpolation));
            song.execute(Command::Automation(AutomationEdit::new(&song, param, op)))
                .unwrap();
        }
    }
    let active = checkpoint(&mut song, "Active");
    song.execute(Command::Automation(AutomationEdit::new(
        &song,
        pan,
        AutomationOp::SetEnabled(false),
    )))
    .unwrap();
    let disabled = checkpoint(&mut song, "Pan off");
    let capture = song.to_project_file().unwrap();
    fs::write(&backup, b"keep").unwrap();
    assert!(matches!(
        save_project(capture.clone(), SaveTarget::Existing(path.clone())),
        Err(StorageError::UpgradeBackupConflict(_))
    ));
    assert_eq!(fs::read(&backup).unwrap(), b"keep");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(&backup).unwrap();
    save_project(capture, SaveTarget::Existing(path.clone())).unwrap();
    assert_eq!(fs::read(backup).unwrap(), bytes);
    let wire: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(wire["format_version"], FORMAT_VERSION);
    assert_eq!(
        wire["tracks"][0]["gain_automation"]["points"][0]["interpolation"],
        "smooth"
    );
    assert_eq!(wire["tracks"][1]["pan_automation"]["enabled"], false);
    let mut reopened = open(&path);
    version(&mut reopened, VersionOp::Switch(main));
    assert!(reopened.envelope(gain).is_none());
    write_recovery(
        reopened.to_project_file().unwrap(),
        &recovery,
        path.parent(),
    )
    .unwrap();
    let mut restored = open(&recovery);
    version(&mut restored, VersionOp::Switch(branch));
    for param in [gain, pan] {
        assert_eq!(restored.value(param), song.value(param));
        assert_eq!(restored.envelope(param), song.envelope(param));
        for id in [active, disabled] {
            let snapshot = restored.versions().checkpoint(id).unwrap().song();
            assert_eq!(
                snapshot.envelope(param),
                song.versions()
                    .checkpoint(id)
                    .unwrap()
                    .song()
                    .envelope(param)
            );
        }
    }
}

#[test]
fn automation_invalid_wire_and_legacy_history_are_rejected() {
    use serde_json::json;
    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    fix_audio(&mut session);
    checkpoint(&mut session, "Base");
    let mut wire = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let point = json!({"pulse":10,"value":0.0,"interpolation":"linear"});
    let valid = json!({"enabled":true,"points":[point]});
    let load = |wire: &serde_json::Value| {
        fs::write(&path, serde_json::to_vec(wire).unwrap()).unwrap();
        read_project(&path)?.open(path.parent(), |_| None)
    };
    wire["format_version"] = 4.into();
    let mut history = wire.clone();
    let track = history["versions"]["objects"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .find(|obj| obj["kind"] == "track")
        .unwrap();
    track["record"]["pan_automation"] = valid.clone();
    wire["tracks"][0]["gain_automation"] = valid.clone();
    for legacy in [&wire, &history] {
        assert!(matches!(
            load(legacy),
            Err(StorageError::Invalid(
                "legacy project contains track automation"
            ))
        ));
    }
    wire["format_version"] = 5.into();
    for invalid in [
        json!(null),
        json!({"points":[point]}),
        json!({"enabled":true,"points":[]}),
        json!({"enabled":null,"points":[point]}),
        json!({"enabled":false,"points":[point,point]}),
        json!({"enabled":true,"points":[point,{"pulse":0,"value":0,"interpolation":"linear"}]}),
        json!({"enabled":true,"points":[point],"extra":1}),
    ] {
        wire["tracks"][0]["gain_automation"] = invalid;
        assert!(load(&wire).is_err());
    }
    for (key, value) in [
        ("pulse", json!(u64::MAX)),
        ("value", json!(7)),
        ("interpolation", json!("hold")),
        ("value", json!(null)),
        ("extra", json!(1)),
    ] {
        let mut invalid = valid.clone();
        invalid["points"][0][key] = value;
        wire["tracks"][0]["gain_automation"] = invalid;
        assert!(load(&wire).is_err());
    }
}

#[test]
fn fx_wire_refuses_invalid_links_states_ids_and_legacy_tags() {
    use serde_json::{Value, json};
    let (mut session, track, fx, _) = restore_fx_song();
    let doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    assert_eq!(doc["fx"]["inserts"][0]["channel"], json!({ "track": 0 }));
    assert_eq!(doc["fx"]["inserts"][0]["state_base64"], "AAH/");
    let fx_id = doc["fx"]["returns"][0]["id"].clone();
    assert_eq!(doc["fx"]["inserts"][2]["channel"], json!({ "fx": fx_id }));
    let bad = [
        ("/fx/sends/0/target", json!(Uuid::new_v4())),
        ("/fx/sends/0/source", json!(999)),
        ("/fx/sends/0/pan", json!(2.25)),
        ("/fx/sends/0/level_db", json!(-96.5)),
        ("/fx/inserts/0/channel", json!({ "track": 999 })),
        ("/fx/inserts/0/id", doc["fx"]["inserts"][1]["id"].clone()),
        ("/fx/inserts/0/id", doc["fx"]["returns"][0]["id"].clone()),
        ("/fx/inserts/0/state_base64", json!("@")),
        ("/format_version", json!(3)),
    ];
    let rejected = |doc: Value| {
        let file = serde_json::from_value::<ProjectFile>(doc).unwrap();
        assert!(matches!(
            file.open(None, |_| None),
            Err(StorageError::Invalid(_))
        ));
    };
    for (path, value) in bad {
        let mut doc = doc.clone();
        *doc.pointer_mut(path).unwrap() = value;
        rejected(doc);
    }

    let mut oversized = doc.clone();
    oversized["fx"]["inserts"][0]["state_base64"] =
        Value::String("A".repeat(MAX_PLUGIN_STATE_BYTES.div_ceil(3) * 4));
    rejected(oversized);

    let mut duplicate = doc;
    let sends = duplicate["fx"]["sends"].as_array_mut().unwrap();
    sends.push(sends[0].clone());
    rejected(duplicate);

    checkpoint(&mut session, "Historical routing");
    apply_route(&mut session, RoutingOp::RemoveReturn(fx));
    for device in session.channel(track).unwrap().inserts().to_vec() {
        apply_route(
            &mut session,
            RoutingOp::Remove {
                channel: track,
                device,
            },
        );
    }
    let mut history_only = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    assert!(history_only.get("fx").is_none());
    let mut missing = history_only.clone();
    let songs = missing["versions"]["songs"].as_object().unwrap();
    let key = songs
        .values()
        .find_map(|song| song.get("fx"))
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    missing["versions"]["objects"]
        .as_object_mut()
        .unwrap()
        .remove(&key);
    rejected(missing);

    let mut wrong_hash = history_only.clone();
    wrong_hash["versions"]["objects"][&key]["record"]["inserts"][0]["state_base64"] = json!("BQY=");
    rejected(wrong_hash);
    history_only["format_version"] = 3.into();
    rejected(history_only);
}

fn au_patch() -> PluginState {
    let key = AuKey::new(
        u32::from_be_bytes(*b"aumu"),
        u32::from_be_bytes(*b"test"),
        u32::from_be_bytes(*b"foil"),
    );
    PluginState::new(
        PluginKey::AudioUnit {
            component: key,
            version: 65_537,
        },
        "Test Synth",
        Arc::from([0, 1, 255]),
    )
}

fn synth_track(session: &mut Session, unit: PluginState) -> (ChannelId, DeviceId) {
    let clip = MidiClipInput::new(
        "Performance",
        0,
        960,
        vec![NoteInput::new(0, 60, 0, 960, 90)],
        vec![CcInput::new(0, 64, 240, 127)],
    );
    let edit = MidiEdit::new_plugin_track(session, unit, clip);
    session.execute(Command::Midi(edit)).unwrap();
    let channel = session.clips().last().unwrap().channel();
    let device = session
        .channel(channel)
        .unwrap()
        .instrument_device()
        .unwrap();
    (channel, device)
}

fn synth_take(session: &mut Session, track: ChannelId) {
    let pass = MidiRecordedPass::new(
        0,
        960,
        vec![NoteInput::new(0, 67, 0, 480, 100)],
        vec![CcInput::new(0, 64, 0, 80)],
    )
    .with_activation(false);
    let op = MidiOp::Record {
        track,
        pass,
        mode: MidiRecordMode::Takes,
    };
    session
        .execute(Command::Midi(MidiEdit::new(session, vec![op])))
        .unwrap();
}

#[test]
fn au_instrument_store_working_checkpoint_inactive_branch_and_recovery() {
    let (mut session, audio, _, _) = restore_fx_song();
    session.execute(Command::SetTempo(120)).unwrap();
    let (piano, piano_clip, _) = instrument(&mut session, 60);
    session
        .execute(Command::Midi(MidiEdit::new(
            &session,
            vec![MidiOp::Patch {
                clip: piano_clip,
                changes: vec![midi::MidiChange::InsertCc(CcInput::new(0, 64, 240, 127))],
            }],
        )))
        .unwrap();
    let unit = au_patch();
    let (track, device) = synth_track(&mut session, unit.clone());
    let (other_track, other_device) = synth_track(&mut session, unit.clone());
    assert_ne!(device, other_device);
    synth_take(&mut session, track);
    let base = checkpoint(&mut session, "Original patch");
    let main = session.versions().active_branch();
    let original = session.song_snapshot();
    let alternate = fork(&mut session, "Alternate patch", base);
    apply_route(
        &mut session,
        RoutingOp::State {
            channel: track,
            device,
            state: Arc::from([9, 255, 0, 128]),
            own: Arc::default(),
            version: None,
        },
    );
    let changed = session.song_snapshot();
    version(&mut session, VersionOp::Switch(main));
    apply_route(
        &mut session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: None,
        },
    );
    let working = session.song_snapshot();
    let folder = tempdir().unwrap();
    let file = session.to_project_file().unwrap();
    let path = save_project(file.clone(), SaveTarget::New(folder.path().join("Song"))).unwrap();
    let recovery = recovery_path(&path);
    write_recovery(file, &recovery, path.parent()).unwrap();

    let wire: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = |channel| {
        let ChannelId::Track(id) = channel else {
            unreachable!();
        };
        wire["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|track| track["id"] == id)
            .unwrap()
    };
    assert!(entry(audio).get("instrument").unwrap().is_null());
    assert_eq!(entry(piano)["instrument"], "foil.piano");
    let PluginKey::AudioUnit {
        component,
        version: installed,
    } = unit.key()
    else {
        panic!("Audio Unit instrument")
    };
    assert_eq!(
        entry(other_track)["instrument"]["au"],
        serde_json::json!({
            "id": match other_device {
                DeviceId::Plugin(id) => id,
                _ => unreachable!(),
            },
            "component_type": component.component_type,
            "subtype": component.subtype,
            "manufacturer": component.manufacturer,
            "name": unit.name(),
            "version": installed,
            "state_base64": "AAH/",
        })
    );

    for path in [path, recovery] {
        let mut opened = read_project(&path)
            .unwrap()
            .open(path.parent(), |_| None)
            .unwrap();
        assert!(working.matches(&opened));
        assert_eq!(
            opened.channel(track).unwrap().instrument(),
            Some(PIANO_NAME)
        );
        assert!(opened.plugin_state(device).is_none());
        assert_eq!(opened.plugin_state(other_device), Some(&unit));
        assert_eq!(opened.midi_takes().len(), 1);
        assert_eq!(opened.midi_takes()[0].track(), track);

        version(&mut opened, VersionOp::Switch(alternate));
        assert!(changed.matches(&opened));
        assert_eq!(
            opened.channel(track).unwrap().instrument_device(),
            Some(device)
        );
        assert_eq!(
            opened.plugin_state(device).unwrap().state().as_ref(),
            &[9, 255, 0, 128]
        );
        assert_eq!(opened.plugin_state(other_device), Some(&unit));

        version(&mut opened, VersionOp::Restore(base));
        assert!(original.matches(&opened));
        assert_eq!(opened.plugin_state(device), Some(&unit));
        opened.execute(Command::Undo).unwrap();
        assert!(changed.matches(&opened));
    }
}

#[test]
fn au_instrument_store_rejects_invalid_metadata_state_and_ids() {
    use serde_json::{Value, json};
    let open = |doc: Value| {
        serde_json::from_value::<ProjectFile>(doc)
            .unwrap()
            .open(None, |_| None)
    };

    let mut session = Session::empty();
    synth_track(&mut session, au_patch());
    synth_track(&mut session, au_patch());
    let doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    assert!(doc.get("fx").is_none());
    for (field, value) in [
        ("id", json!(Uuid::nil())),
        ("id", json!("00000000-0000-4000-0000-000000000001")),
        ("id", doc["tracks"][1]["instrument"]["au"]["id"].clone()),
        ("component_type", json!(u32::from_be_bytes(*b"aufx"))),
        ("component_type", json!(u32::from_be_bytes(*b"aumf"))),
        ("subtype", json!(0)),
        ("manufacturer", json!(0)),
        ("name", json!("")),
    ] {
        let mut invalid = doc.clone();
        invalid["tracks"][0]["instrument"]["au"][field] = value;
        assert!(
            matches!(
                open(invalid),
                Err(StorageError::Invalid("invalid Audio Unit instrument"))
            ),
            "{field}"
        );
    }

    let mut invalid = doc.clone();
    invalid["tracks"][0]["instrument"]["au"]["state_base64"] = json!("@");
    assert!(matches!(
        open(invalid),
        Err(StorageError::Invalid("invalid plug-in state or size"))
    ));
    let mut invalid = doc.clone();
    invalid["tracks"][0]["instrument"]["au"]["state_base64"] =
        Value::String("A".repeat(MAX_PLUGIN_STATE_BYTES.div_ceil(3) * 4));
    assert!(matches!(
        open(invalid),
        Err(StorageError::Invalid("invalid plug-in state or size"))
    ));
    let mut invalid = doc;
    invalid["tracks"][0]["instrument"]["au"]["bypassed"] = json!(true);
    assert!(serde_json::from_value::<ProjectFile>(invalid).is_err());

    let (mut session, _, _, _) = restore_fx_song();
    synth_track(&mut session, au_patch());
    let doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    for (path, reason) in [
        ("/fx/returns/0/id", "invalid FX return"),
        ("/fx/inserts/0/id", "invalid Audio Unit insert"),
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(path).unwrap() = doc["tracks"][1]["instrument"]["au"]["id"].clone();
        assert!(matches!(open(invalid), Err(StorageError::Invalid(msg)) if msg == reason));
    }
}

#[test]
fn au_instrument_store_preserves_track_material_boundaries() {
    let (mut session, _) = recorded_project();
    let (track, _) = synth_track(&mut session, au_patch());
    synth_take(&mut session, track);
    let doc = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    for (path, target, reason) in [
        (
            "/clips/0/track",
            1,
            "clip refers to a missing track or media",
        ),
        (
            "/takes/0/track",
            1,
            "take refers to a missing track or media",
        ),
        (
            "/midi_clips/0/track",
            0,
            "MIDI clip requires an instrument track",
        ),
        ("/midi_takes/0/track", 0, "invalid MIDI take ID or track"),
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(path).unwrap() = doc["tracks"][target]["id"].clone();
        let file = serde_json::from_value::<ProjectFile>(invalid).unwrap();
        assert!(matches!(
            file.open(None, |_| None),
            Err(StorageError::Invalid(msg)) if msg == reason
        ));
    }
}

#[test]
fn au_instrument_store_upgrades_v5_with_automation_and_refuses_legacy_au() {
    use crate::session::automation::{
        AutomationEdit, AutomationOp, AutomationPoint, Interpolation,
    };

    let mut session = Session::empty();
    let (track, _, _) = instrument(&mut session, 60);
    let param = Param::Gain(track);
    let point = AutomationPoint::new(0, -6., Interpolation::Smooth);
    let edit = AutomationEdit::new(&session, param, AutomationOp::Insert(point));
    session.execute(Command::Automation(edit)).unwrap();
    let base = checkpoint(&mut session, "Automation");
    let original = session.song_snapshot();
    let mut legacy = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    legacy["format_version"] = 5.into();
    let v5_track = concat!(
        r#"{"kind":"track","record":{"id":0,"name":"Piano","gain_db":0.0,"pan":0.0,"muted":false,"solo":false,"#,
        r#""instrument":"foil.piano","gain_automation":{"enabled":true,"points":[{"pulse":0,"value":-6.0,"interpolation":"smooth"}]}}}"#,
    );
    let hash = digest_hex(Sha256::digest(v5_track.as_bytes()).into());
    assert!(legacy["versions"]["objects"].get(&hash).is_some());
    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let backup = folder.path().join("song.foil.v5.bak");
    let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
    fs::write(&path, &bytes).unwrap();

    let opened = read_project(&path)
        .unwrap()
        .open(path.parent(), |_| None)
        .unwrap();
    assert!(original.matches(&opened));
    assert_eq!(opened.envelope(param), session.envelope(param));
    assert_eq!(
        opened
            .versions()
            .checkpoint(base)
            .unwrap()
            .song()
            .envelope(param),
        session.envelope(param)
    );
    let capture = opened.to_project_file().unwrap();
    fs::write(&backup, b"keep").unwrap();
    assert!(matches!(
        save_project(capture.clone(), SaveTarget::Existing(path.clone())),
        Err(StorageError::UpgradeBackupConflict(conflict)) if conflict == fs::canonicalize(&backup).unwrap()
    ));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&backup).unwrap(), b"keep");
    fs::remove_file(&backup).unwrap();
    save_project(capture, SaveTarget::Existing(path.clone())).unwrap();
    assert_eq!(fs::read(&backup).unwrap(), bytes);
    let upgraded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    for key in ["songs", "objects"] {
        assert_eq!(upgraded["versions"][key], legacy["versions"][key]);
    }

    apply_route(
        &mut session,
        RoutingOp::SetInstrument {
            channel: track,
            unit: Some(au_patch()),
        },
    );
    let current = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let au = &current["tracks"][0]["instrument"];
    let mut root = legacy.clone();
    root["tracks"][0]["instrument"] = au.clone();
    let mut history = legacy;
    let record = history["versions"]["objects"]
        .as_object_mut()
        .unwrap()
        .values_mut()
        .find(|object| object["kind"] == "track")
        .unwrap();
    record["record"]["instrument"] = au.clone();
    for invalid in [root, history] {
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(matches!(
            read_project(&path),
            Err(StorageError::Invalid(
                "legacy project contains Audio Unit instruments"
            ))
        ));
    }
}

fn song_sources() -> [SourceInfo; 2] {
    [
        source("Guitar.wav", 44_100, 132_300),
        source("Voice.wav", 48_000, 96_000),
    ]
}

fn song() -> Session {
    let mut session = Session::empty();
    add(
        &mut session,
        song_sources().into(),
        Time::ZERO,
        Placement::SeparateTracks,
    );
    fix_audio(&mut session);
    session
}

#[test]
fn project_round_trip_restores_edits_mix_and_id_counters() {
    let mut session = song();
    session.tempo = TempoMap::with_bpm(97);
    let guitar = session.clips()[0].id();
    let track = session.clips()[0].channel();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Split {
                clips: vec![guitar],
                at: at(1),
            },
        )))
        .unwrap();
    let right = session
        .clips()
        .iter()
        .find(|clip| clip.channel() == track && clip.time_range().unwrap().start == at(1))
        .unwrap()
        .id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Move {
                selection: Selection::Clips(vec![right]),
                at: at(4),
                track,
            },
        )))
        .unwrap();
    for command in [
        Command::Set(Param::ClipGain(right), -7.5),
        Command::Set(Param::Gain(track), -3.),
        Command::Set(Param::Pan(track), -25.),
        Command::Set(Param::Gain(ChannelId::Master), -1.),
        Command::Set(Param::Pan(ChannelId::Master), 14.),
        Command::Mute(ChannelId::Master),
        Command::Mute(track),
        Command::Solo(track),
    ] {
        session.execute(command).unwrap();
    }
    Arc::make_mut(&mut session.channels).swap(0, 1);

    let dir = tempdir().unwrap();
    let snapshot = session.to_project_file().unwrap();
    let path = save_project(
        snapshot.clone(),
        SaveTarget::New(dir.path().join("My Song")),
    )
    .unwrap();
    let file = read_project(&path).unwrap();
    let sources = song_sources();
    let restored_sources = file.resolve_media(path.parent(), |path| {
        sources.iter().find(|source| source.path() == path).cloned()
    });
    let mut restored = Session::from_project_file(file, path.parent(), restored_sources).unwrap();
    for (actual, expected) in restored.channels().iter().zip(session.channels()) {
        assert_eq!(
            (actual.id(), actual.name()),
            (expected.id(), expected.name())
        );
    }
    for (actual, expected) in restored.clips().iter().zip(session.clips()) {
        assert_eq!(
            (actual.id(), actual.channel(), actual.name()),
            (expected.id(), expected.channel(), expected.name())
        );
        assert_eq!(actual.time_range(), expected.time_range());
        assert_eq!(actual.source_time_range(), expected.source_time_range());
        assert_eq!(media(actual), media(expected));
    }
    assert_eq!(restored.to_project_file().unwrap(), snapshot);
    assert!(
        restored
            .media_sources()
            .iter()
            .all(|source| !source.is_offline())
    );
    assert_eq!(restored.end_time(), at(6));
    assert_eq!(restored.tempo(), session.tempo());
    assert!(restored.history().past().is_empty() && restored.history().future().is_empty());
    assert!(!restored.dirty());

    add(
        &mut restored,
        vec![source("Bass.wav", 48_000, 48_000)],
        Time::ZERO,
        NEW_TRACK,
    );
    let snapshot = snapshot.into_wire().unwrap();
    let next = restored.clips().last().unwrap();
    assert_eq!(next.id(), ClipId::Project(snapshot.next_clip_id));
    assert_eq!(next.channel(), ChannelId::Track(snapshot.next_track_id));
    assert_eq!(media(next).get(), snapshot.next_media_id);
}

#[test]
fn saving_drops_media_that_no_clip_uses_but_undo_keeps_it() {
    let mut session = song();
    let [guitar, voice] = [&session.clips()[0], &session.clips()[1]].map(|clip| media(clip));
    let voice_clip = session.clips()[1].id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![voice_clip])),
        )))
        .unwrap();
    let in_use = |session: &Session| {
        session
            .media_in_use()
            .map(MediaSource::id)
            .collect::<Vec<_>>()
    };
    assert!(session.media(voice).is_some());
    assert_eq!(in_use(&session), [guitar]);

    let file = session.to_project_file().unwrap().into_wire().unwrap();
    assert_eq!(
        file.media.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [guitar.get()]
    );
    let [guitar_source, voice_source] = song_sources();
    let mut reopened = Session::from_project_file(
        ProjectFile::wire(file.clone()),
        None,
        vec![Some(guitar_source)],
    )
    .unwrap();
    assert_eq!(reopened.media_sources().len(), 1);
    add(&mut reopened, vec![voice_source], Time::ZERO, NEW_TRACK);
    assert_eq!(
        media(reopened.clips().last().unwrap()).get(),
        file.next_media_id
    );

    session.execute(Command::Undo).unwrap();
    assert_eq!(in_use(&session), [guitar, voice]);
}

#[test]
fn relative_media_follows_a_moved_project_and_checks_all_metadata() {
    let root = tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let original_dir = root.join("Song");
    let media_dir = original_dir.join(MEDIA_DIR);
    fs::create_dir_all(&media_dir).unwrap();
    let mut original = source("Take.wav", 48_000, 48_000);
    original.canonical_path = media_dir.join("Take.wav");
    fs::write(original.path(), b"fixture").unwrap();
    let mut session = Session::empty();
    add(&mut session, vec![original.clone()], Time::ZERO, NEW_TRACK);
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(original_dir.join("Song.foil")),
    )
    .unwrap();
    let moved = root.join("Moved");
    fs::rename(&original_dir, &moved).unwrap();
    let file = read_project(&moved.join(path.file_name().unwrap())).unwrap();
    assert_eq!(
        file.clone().into_wire().unwrap().media[0]
            .relative_path
            .as_deref(),
        Some("media/Take.wav")
    );
    let mut relocated = original.clone();
    relocated.canonical_path = moved.join("media").join("Take.wav");
    let mut calls = Vec::new();
    let resolved = file.resolve_media(Some(&moved), |path| {
        calls.push(path.to_owned());
        path.is_file().then(|| relocated.clone())
    });
    assert_eq!(calls, [relocated.path()]);
    assert_eq!(resolved, [Some(relocated.clone())]);

    for change in [
        |info: &mut SourceInfo| info.byte_len += 1,
        |info: &mut SourceInfo| info.rate_hz = 44_100,
        |info: &mut SourceInfo| info.channels = 1,
        |info: &mut SourceInfo| info.total_frames -= 1,
        |info: &mut SourceInfo| info.format = PcmFormat::I24,
    ] {
        let resolved = file.resolve_media(Some(&moved), |path| {
            Some(if path == relocated.path() {
                let mut mismatched = relocated.clone();
                change(&mut mismatched);
                mismatched
            } else {
                assert_eq!(path, original.path());
                original.clone()
            })
        });
        assert_eq!(resolved, [Some(original.clone())]);
    }

    let mut calls = 0;
    assert_eq!(
        file.resolve_media(Some(&original_dir), |path| {
            calls += 1;
            assert_eq!(path, original.path());
            None
        }),
        [None]
    );
    assert_eq!(calls, 1);
}

#[test]
fn unsafe_relative_pieces_use_only_the_absolute_path() {
    let mut file = song().to_project_file().unwrap().into_wire().unwrap();
    file.media.truncate(1);
    let [original, _] = song_sources();
    let base = original.path().parent().unwrap();
    for relative in [
        "",
        "/Take.wav",
        "a//Take.wav",
        "a\\b",
        "C:",
        "a\0b",
        "../Take.wav",
    ] {
        file.media[0].relative_path = Some(relative.into());
        let mut paths = Vec::new();
        let resolved = ProjectFile::wire(file.clone()).resolve_media(Some(base), |path| {
            paths.push(path.to_owned());
            Some(original.clone())
        });
        assert_eq!(paths, [original.path()]);
        assert_eq!(resolved, [Some(original.clone())]);
    }
}

#[test]
fn read_classifies_bad_headers_unknown_fields_and_oversized_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("song.foil");
    fs::write(&path, b"{").unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Syntax(_))));
    fs::write(&path, br#"{"format":"some-other-file","format_version":2}"#).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::NotProject)));
    let newer = FORMAT_VERSION + 1;
    fs::write(
        &path,
        serde_json::to_vec(&serde_json::json!({
            "format": FORMAT, "format_version": newer, "future_field": true
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        matches!(read_project(&path), Err(StorageError::NewerFormat(version)) if version == newer)
    );
    for body in [
        r#"{"format":"foil-project"}"#,
        r#"{"format":"foil-project","format_version":0}"#,
    ] {
        fs::write(&path, body).unwrap();
        assert!(matches!(
            read_project(&path),
            Err(StorageError::Invalid("unsupported format version"))
        ));
    }
    let mut value = serde_json::to_value(song().to_project_file().unwrap()).unwrap();
    value["media"][0]["modified"] = 0.into();
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Syntax(_))));
    File::create(&path)
        .unwrap()
        .set_len(MAX_PROJECT_BYTES + 1)
        .unwrap();
    assert!(matches!(
        read_project(&path),
        Err(StorageError::Invalid("the file is too large"))
    ));
}

#[test]
fn rejects_invalid_arrangement_in_validation_order() {
    let original = song().to_project_file().unwrap().into_wire().unwrap();
    let cases: [(_, fn(&mut ProjectWire)); 19] = [
        ("unsupported time base", |f| {
            f.ticks_per_second = 1;
            f.tempo_bpm = 0;
        }),
        ("tempo must be positive", |f| f.tempo_bpm = 0),
        ("too many tracks", |f| {
            f.tracks.resize(MAX_SOURCE_TRACKS + 1, f.tracks[0].clone())
        }),
        ("duplicate ID", |f| {
            f.tracks[1].id = f.tracks[0].id;
            f.next_track_id = 0;
        }),
        ("duplicate ID", |f| f.media[1].id = f.media[0].id),
        ("duplicate ID", |f| f.clips[1].id = f.clips[0].id),
        ("ID counter is behind an existing ID", |f| {
            f.next_track_id -= 1
        }),
        ("ID counter is behind an existing ID", |f| {
            f.next_media_id -= 1
        }),
        ("ID counter is behind an existing ID", |f| {
            f.next_clip_id -= 1
        }),
        ("invalid media entry", |f| {
            f.media[0].sample_rate_hz = 12_345
        }),
        ("invalid media entry", |f| f.media[0].channels = 3),
        ("invalid media entry", |f| f.media[0].frames = 0),
        ("mixer value out of range", |f| {
            f.master.gain_db = f32::INFINITY
        }),
        ("mixer value out of range", |f| f.tracks[0].pan = -100.5),
        ("mixer value out of range", |f| f.tracks[0].pan = 0.5),
        ("mixer value out of range", |f| f.clips[0].gain_db = -49.),
        ("clip refers to a missing track or media", |f| {
            f.clips[0].track = 99
        }),
        ("clip exceeds its source", |f| {
            f.clips[0].source_start_ticks = u64::MAX
        }),
        ("clips overlap on a track", |f| {
            f.clips[1].track = f.clips[0].track
        }),
    ];
    for (expected, change) in cases {
        let mut file = original.clone();
        change(&mut file);
        assert!(
            matches!(Session::from_project_file(ProjectFile::wire(file), None, vec![None, None]),
            Err(StorageError::Invalid(reason)) if reason == expected),
            "expected {expected}"
        );
    }
    assert!(matches!(
        Session::from_project_file(ProjectFile::wire(original), None, vec![None]),
        Err(StorageError::Invalid("media list does not match"))
    ));
}

#[test]
fn legacy_project_and_recovery_keep_audio_and_original_bytes_on_upgrade() {
    const V1: &str = r#"{
        "format": "foil-project",
        "format_version": 1,
        "saved_with": "0.1.0",
        "ticks_per_second": 28224000,
        "tempo_bpm": 120,
        "next_track_id": 1,
        "next_clip_id": 1,
        "next_media_id": 1,
        "media": [{
            "id": 0, "relative_path": "a.wav", "absolute_path": "/a.wav",
            "byte_len": 48, "sample_rate_hz": 48000, "channels": 2,
            "frames": 1, "sample_format": "pcm_i16"
        }],
        "tracks": [{"id": 0, "name": "A", "gain_db": 0, "pan": 0, "muted": false, "solo": false}],
        "master": {"gain_db": 0, "pan": 0, "muted": false},
        "clips": [{
            "id": 0, "track": 0, "media": 0, "name": "A", "start_ticks": 0,
            "end_ticks": 588, "source_start_ticks": 0, "gain_db": -2
        }]
    }"#;
    let dir = tempdir().unwrap();
    let value = serde_json::from_str::<serde_json::Value>(V1).unwrap();
    for version in [1, 2] {
        for has_clip in [false, true] {
            for ext in [EXTENSION, RECOVERY_EXTENSION] {
                let folder = dir.path().canonicalize().unwrap();
                let path = folder.join(format!("legacy-{version}-{has_clip}.{ext}"));
                let backup =
                    folder.join(format!("legacy-{version}-{has_clip}.{ext}.v{version}.bak"));
                let mut legacy = value.clone();
                if !has_clip {
                    for field in ["media", "tracks", "clips"] {
                        legacy[field] = serde_json::json!([]);
                    }
                }
                if version == 2 {
                    legacy["format_version"] = 2.into();
                    legacy["takes"] = serde_json::json!([]);
                    legacy["next_take_id"] = 3.into();
                    if has_clip {
                        legacy["takes"] = serde_json::json!([{
                            "id": 2, "track": 0, "media": 0, "start_ticks": 0, "end_ticks": 588,
                            "source_start_ticks": 0, "gain_db": -2.0, "kind": "original"
                        }]);
                        legacy["clips"][0]["take_id"] = 2.into();
                    }
                }
                let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
                fs::write(&path, &bytes).unwrap();
                let file = read_project(&path).unwrap();
                let original = file.resolve_media(None, |_| None);
                let session = Session::from_project_file(file, None, original).unwrap();
                assert_eq!(session.clips().len(), usize::from(has_clip));
                if has_clip {
                    assert_eq!(session.value(session.clips()[0].param()), Some(-2.));
                }
                let has_take = version == 2 && has_clip;
                assert_eq!(session.takes().len(), usize::from(has_take));
                let snapshot = session.to_project_file().unwrap();
                let save = || {
                    if ext == EXTENSION {
                        save_project(snapshot.clone(), SaveTarget::Existing(path.clone()))
                            .map(|_| ())
                    } else {
                        write_recovery(snapshot.clone(), &path, None)
                    }
                };
                fs::write(&backup, b"keep this backup").unwrap();
                let result = save();
                assert!(
                    matches!(&result, Err(StorageError::UpgradeBackupConflict(conflict)) if conflict == &backup),
                    "{path:?}: expected backup conflict at {backup:?}, got {result:?}"
                );
                assert_eq!(fs::read(&path).unwrap(), bytes);
                assert_eq!(fs::read(&backup).unwrap(), b"keep this backup");
                fs::remove_file(&backup).unwrap();
                save().unwrap();
                assert_eq!(fs::read(&backup).unwrap(), bytes);
                let written: serde_json::Value =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                assert_eq!(written["format_version"], FORMAT_VERSION);
                assert_eq!(written["next_take_id"], if version == 1 { 1 } else { 3 });
                assert_eq!(
                    written["takes"],
                    legacy
                        .get("takes")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!([]))
                );
                assert_eq!(written["next_event_id"], 1);
                assert_eq!(written["midi_clips"], serde_json::json!([]));
                assert_eq!(written["midi_takes"], serde_json::json!([]));
                if has_clip {
                    assert_eq!(
                        written["clips"][0]["take_id"],
                        if has_take {
                            2.into()
                        } else {
                            serde_json::Value::Null
                        }
                    );
                    assert_eq!(written["tracks"][0]["instrument"], serde_json::Value::Null);
                }
            }
        }
    }

    let path = dir.path().join("invalid.foil");
    for field in ["takes", "next_take_id", "take_id"] {
        let mut legacy = value.clone();
        match field {
            "take_id" => legacy["clips"][0][field] = serde_json::Value::Null,
            "takes" => legacy[field] = serde_json::json!([]),
            _ => legacy[field] = 1.into(),
        }
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(matches!(
            read_project(&path),
            Err(StorageError::Invalid("version 1 contains take data"))
        ));
    }
}

fn recorded_project() -> (Session, [SourceInfo; 2]) {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let sources = [
        recording_source("main.wav", 192_000),
        recording_source("alternate.wav", 192_000),
    ];
    for (ix, source) in sources.iter().enumerate() {
        let pass = RecordedPass::new(
            session.origin(),
            session.revision(),
            at(2)..at(4),
            vec![RecordedTrack::new(track, source.clone(), at(1))],
        )
        .with_activation(ix == 0);
        session.execute(Command::RecordPass(pass)).unwrap();
    }
    fix_audio(&mut session);
    (session, sources)
}

#[test]
fn recovery_keeps_overlapping_offline_lanes_when_no_clips_reference_them() {
    let (mut session, sources) = recorded_project();
    let clip = session.clips()[0].id();
    session
        .execute(Command::EditClips(ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![clip])),
        )))
        .unwrap();
    let lanes = session.takes();
    let dir = tempdir().unwrap();
    let path = dir.path().join("song.foil-recovery");
    write_recovery(session.to_project_file().unwrap(), &path, None).unwrap();
    let file = read_project(&path).unwrap();
    let mut restored = Session::from_project_file(file, None, vec![None, None]).unwrap();
    assert_eq!(restored.takes(), lanes);
    assert_eq!(restored.end_time(), Time::ZERO);
    assert_eq!(restored.media_for_playback().count(), 0);
    assert_eq!(
        restored
            .media_in_use()
            .map(MediaSource::id)
            .collect::<Vec<_>>(),
        [lanes[0].media(), lanes[1].media()]
    );
    let take = lanes[1].id();
    let select = |session: &Session| CompSelection::new(session, take, at(2)..at(4));
    assert_eq!(
        restored.preview_comp(&select(&restored)),
        Err(EditError::OfflineTake)
    );
    restored
        .execute(Command::RelinkMedia(MediaRelink::new(
            &restored,
            RelinkAction::Locate,
            vec![(lanes[1].media(), sources[1].clone())],
        )))
        .unwrap();
    restored.execute(Command::Comp(select(&restored))).unwrap();
    assert_eq!(restored.clips()[0].take_id(), Some(take));
    assert_eq!(restored.clips()[0].source_time_range(), Some(at(1)..at(3)));
    assert!(!restored.media_for_playback().any(MediaSource::is_offline));
    let revision = restored.revision();
    restored
        .execute(Command::RecordPass(
            RecordedPass::new(
                restored.origin(),
                revision,
                at(2)..at(4),
                vec![RecordedTrack::new(
                    lanes[0].track(),
                    sources[1].clone(),
                    Time::ZERO,
                )],
            )
            .with_activation(false),
        ))
        .unwrap();
    assert!(restored.takes().last().unwrap().id() > take);
}

#[test]
fn v2_rejects_missing_take_fields_corrupt_lanes_and_invalid_provenance() {
    let (session, _) = recorded_project();
    let snapshot = session.to_project_file().unwrap();
    let dir = tempdir().unwrap();
    let path = dir.path().join("invalid.foil");
    for missing in ["takes", "next_take_id"] {
        let mut value = serde_json::to_value(&snapshot).unwrap();
        value.as_object_mut().unwrap().remove(missing);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(matches!(read_project(&path), Err(StorageError::Invalid(_))));
    }
    for (field, value) in [("kind", serde_json::json!("muted")), ("ordinal", 1.into())] {
        let mut corrupted = serde_json::to_value(&snapshot).unwrap();
        corrupted["takes"][0][field] = value;
        fs::write(&path, serde_json::to_vec(&corrupted).unwrap()).unwrap();
        assert!(matches!(read_project(&path), Err(StorageError::Syntax(_))));
    }

    type Corrupt = fn(&mut ProjectWire);
    let cases: [(Corrupt, &str); 10] = [
        (
            |file| {
                let takes = file.takes.as_mut().unwrap();
                takes[1].id = takes[0].id;
            },
            "duplicate ID",
        ),
        (
            |file| file.next_take_id = Some(2),
            "ID counter is behind an existing ID",
        ),
        (
            |file| file.takes.as_mut().unwrap()[0].track = 999,
            "take refers to a missing track or media",
        ),
        (
            |file| file.takes.as_mut().unwrap()[1].media = 999,
            "take refers to a missing track or media",
        ),
        (
            |file| file.media[0].sample_format = SampleFormatEntry::PcmI32,
            "recorded take is not Float32",
        ),
        (
            |file| file.takes.as_mut().unwrap()[0].gain_db = f32::NAN,
            "take gain out of range",
        ),
        (
            |file| file.takes.as_mut().unwrap()[1].source_start_ticks = u64::MAX,
            "take exceeds its source",
        ),
        (
            |file| file.clips[0].take_id = Some(Some(999)),
            "clip refers to a missing take",
        ),
        (
            |file| file.clips[0].take_id = Some(Some(2)),
            "clip does not fit its take",
        ),
        (
            |file| file.clips[0].source_start_ticks = 0,
            "clip does not fit its take",
        ),
    ];
    for (change, expected) in cases {
        let mut file = snapshot.clone().into_wire().unwrap();
        change(&mut file);
        assert!(
            matches!(
                Session::from_project_file(ProjectFile::wire(file), None, vec![None, None]),
                Err(StorageError::Invalid(reason)) if reason == expected
            ),
            "{expected}"
        );
    }
}

#[test]
fn missing_and_mismatched_sources_keep_the_saved_metadata() {
    let file = song().to_project_file().unwrap();
    let mut wrong = song_sources()[1].clone();
    wrong.total_frames += 1;
    let restored = Session::from_project_file(file.clone(), None, vec![None, Some(wrong)]).unwrap();
    assert!(!restored.dirty());
    assert!(restored.media_sources().iter().all(MediaSource::is_offline));
    for media in restored.media_sources() {
        assert_eq!(media.fingerprint().modified(), SystemTime::UNIX_EPOCH);
    }
    assert_eq!(restored.to_project_file().unwrap(), file);
}

#[cfg(unix)]
#[test]
fn snapshot_rejects_non_unicode_media_names() {
    use std::os::unix::ffi::OsStringExt;

    let mut session = Session::empty();
    let mut media = source("valid.wav", 48_000, 48_000);
    let invalid = Path::new("/").join(OsString::from_vec(b"bad-\xff.wav".to_vec()));
    media.canonical_path = invalid.clone();
    add(&mut session, vec![media], Time::ZERO, NEW_TRACK);
    assert!(
        matches!(session.to_project_file(), Err(StorageError::PathEncoding(path)) if path == invalid)
    );
}

#[test]
fn save_as_accepts_empty_and_project_folders_but_protects_unrelated_folders() {
    let root = tempdir().unwrap();
    let root = fs::canonicalize(root.path()).unwrap();
    let occupied = root.join("Occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("keep.txt"), b"unrelated").unwrap();
    let file = song().to_project_file().unwrap();
    assert!(
        matches!(save_project(file.clone(), SaveTarget::New(occupied.clone())), Err(StorageError::Occupied(name)) if name == "Occupied")
    );
    assert_eq!(fs::read(occupied.join("keep.txt")).unwrap(), b"unrelated");
    assert!(!occupied.join("Occupied.foil").exists());

    let folder = root.join("Empty");
    fs::create_dir(&folder).unwrap();
    let path = save_project(file.clone(), SaveTarget::New(folder.clone())).unwrap();
    assert_eq!(path, folder.join("Empty.foil"));
    let another = save_project(file, SaveTarget::New(folder.with_extension("FOIL"))).unwrap();
    assert_eq!(path, another);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    assert!(fs::read(&path).unwrap().ends_with(b"\n"));
}

const FLOAT_HEADER: &[u8] = b"RIFF\x42\0\0\0WAVEfmt \x12\0\0\0\x03\0\x01\0\
    \x80\xbb\0\0\0\xee\x02\0\x04\0\x20\0\0\0fact\x04\0\0\0\x04\0\0\0data\x10\0\0\0";

fn probe_recording(path: &Path) -> Result<SourceInfo, StorageError> {
    let path = path.canonicalize()?;
    let bytes = fs::read(&path)?;
    if bytes.len() != 74 || !bytes.starts_with(FLOAT_HEADER) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not the fixture WAV").into());
    }
    let modified = path.metadata()?.modified()?;
    Ok(SourceInfo::new(
        path,
        74,
        modified,
        48_000,
        1,
        4,
        PcmFormat::F32,
    ))
}

fn small_recording(root: &Path, name: &str, sample: f32) -> SourceInfo {
    let path = root.join(name);
    let mut bytes = FLOAT_HEADER.to_vec();
    bytes.extend(sample.to_le_bytes().repeat(4));
    fs::write(&path, bytes).unwrap();
    probe_recording(&path).unwrap()
}

fn add_recordings(session: &mut Session, track: ChannelId, sources: &[SourceInfo]) {
    let length = Time::from_frames(4, 48_000).unwrap();
    for (ix, source) in sources.iter().enumerate() {
        let pass = RecordedPass::new(
            session.origin(),
            session.revision(),
            Time::ZERO..length,
            vec![RecordedTrack::new(track, source.clone(), Time::ZERO)],
        )
        .with_activation(ix == 0);
        session.execute(Command::RecordPass(pass)).unwrap();
    }
}

#[test]
fn recording_save_deduplicates_by_content_and_leaves_ordinary_imports_external() {
    let root = tempdir().unwrap();
    let recovery = root.path().join("recovery/recordings/run");
    fs::create_dir_all(&recovery).unwrap();
    let a = small_recording(&recovery, "a.wav", 0.25);
    let b = small_recording(&recovery, "renamed.wav", 0.25);
    let mut session = song();
    let ordinary: Vec<_> = session.media_in_use().map(MediaSource::id).collect();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[2].id();
    add_recordings(&mut session, track, &[a.clone(), b.clone()]);

    let chosen = root.path().join("Portable");
    let snapshot = session.to_project_file().unwrap();
    assert!(matches!(
        save_project(snapshot.clone(), SaveTarget::New(chosen.clone())),
        Err(StorageError::RecordingsRequireVerification)
    ));
    let (path, relocated) =
        save_with_recordings(snapshot, SaveTarget::New(chosen), probe_recording).unwrap();
    let dir = path.parent().unwrap();
    let copies = dir.join(MEDIA_DIR).join(RECORDINGS_DIR);
    let [first, second] = relocated.as_slice() else {
        panic!("both media IDs must be returned");
    };
    assert_eq!(first.0, session.takes()[0].media());
    assert_eq!(second.0, session.takes()[1].media());
    assert_ne!(first.0, second.0);
    assert_eq!((&first.1, &second.1), (&a, &b));
    assert_eq!(first.2, second.2);
    assert_eq!(first.2.path().parent(), Some(copies.as_path()));
    assert_eq!(fs::read_dir(&copies).unwrap().count(), 1);
    for source in [&a, &b] {
        assert_eq!(
            fs::read(source.path()).unwrap(),
            fs::read(first.2.path()).unwrap()
        );
    }

    let saved = read_project(&path).unwrap().into_wire().unwrap();
    for id in ordinary {
        let expected = session.media(id).unwrap().fingerprint().path();
        let entry = saved
            .media
            .iter()
            .find(|entry| entry.id == id.get())
            .unwrap();
        assert_eq!(Path::new(&entry.absolute_path), expected);
    }
    session.rebase_recordings(&relocated);
    let (_, copies_again) = save_with_recordings(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(path),
        probe_recording,
    )
    .unwrap();
    assert!(copies_again.is_empty());
    assert_eq!(fs::read_dir(&copies).unwrap().count(), 1);
}

#[test]
fn recording_save_rolls_back_owned_copies_and_never_replaces_a_hash_collision() {
    let root = tempdir().unwrap();
    let a = small_recording(root.path(), "a.wav", 0.25);
    let b = small_recording(root.path(), "b.wav", -0.25);
    let originals = [&a, &b].map(|source| fs::read(source.path()).unwrap());
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Song")),
    )
    .unwrap();
    let previous = fs::read(&path).unwrap();
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, &[a.clone(), b.clone()]);
    let snapshot = session.to_project_file().unwrap();

    let dir = path.parent().unwrap();
    let copies = dir.join(MEDIA_DIR).join(RECORDINGS_DIR);
    fs::create_dir_all(&copies).unwrap();
    let target = copies.join(recording_name(Sha256::digest(&originals[1]).into()));
    let conflicting_bytes = [0; 74];
    fs::write(&target, conflicting_bytes).unwrap();
    assert!(matches!(
        save_with_recordings(snapshot.clone(), SaveTarget::Existing(path.clone()), probe_recording),
        Err(StorageError::RecordingConflict(conflict)) if conflict == target
    ));
    assert_eq!(fs::read(&target).unwrap(), conflicting_bytes);
    assert_eq!(fs::read_dir(&copies).unwrap().count(), 1);
    assert_eq!(fs::read(&path).unwrap(), previous);
    assert_eq!(
        [&a, &b].map(|source| fs::read(source.path()).unwrap()),
        originals
    );

    fs::remove_file(&target).unwrap();
    let (_, changes) = save_with_recordings(
        snapshot,
        SaveTarget::Existing(path.clone()),
        probe_recording,
    )
    .unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(fs::read(&target).unwrap(), originals[1]);
    assert_ne!(fs::read(path).unwrap(), previous);
}

#[test]
fn failed_recording_probe_or_project_publish_leaves_the_target_retryable() {
    let root = tempdir().unwrap();
    let source = small_recording(root.path(), "original.wav", 0.25);
    let original = fs::read(source.path()).unwrap();
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, std::slice::from_ref(&source));
    let snapshot = session.to_project_file().unwrap();
    let folder = root.path().join("Retry");
    let path = folder.join("Retry.foil");

    assert!(
        save_with_recordings(snapshot.clone(), SaveTarget::New(folder.clone()), |p| {
            assert_eq!(fs::read(p).unwrap(), original);
            Err(io::Error::new(io::ErrorKind::InvalidData, "unreadable WAV").into())
        })
        .is_err()
    );
    assert!(folder.read_dir().unwrap().next().is_none());

    fs::create_dir(&path).unwrap();
    let marker = path.join("keep");
    fs::write(&marker, b"keep me").unwrap();
    assert!(
        save_with_recordings(
            snapshot.clone(),
            SaveTarget::Existing(path.clone()),
            probe_recording
        )
        .is_err()
    );
    assert_eq!(fs::read(marker).unwrap(), b"keep me");
    assert!(!folder.join(MEDIA_DIR).exists());
    fs::remove_dir_all(&path).unwrap();
    save_with_recordings(snapshot, SaveTarget::New(folder), probe_recording).unwrap();
    assert!(path.is_file());
    assert_eq!(fs::read(source.path()).unwrap(), original);
}

#[test]
fn recording_that_changes_during_copy_is_not_published() {
    let root = tempdir().unwrap();
    let source = small_recording(root.path(), "changing.wav", 0.25);
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, std::slice::from_ref(&source));
    let target = root.path().join("Retry");
    assert!(matches!(
        save_with_recordings(
            session.to_project_file().unwrap(),
            SaveTarget::New(target.clone()),
            |path| {
                assert_ne!(path, source.path());
                File::options().write(true).open(source.path())?.set_times(
                    fs::FileTimes::new().set_modified(source.modified() + std::time::Duration::from_secs(10))
                )?;
                probe_recording(path)
            },
        ),
        Err(StorageError::RecordingChanged(path)) if path == source.path()
    ));
    assert!(target.read_dir().unwrap().next().is_none());
    assert!(matches!(
        save_with_recordings(
            session.to_project_file().unwrap(),
            SaveTarget::New(target),
            probe_recording,
        ),
        Err(StorageError::RecordingChanged(path)) if path == source.path()
    ));
}

#[test]
fn recording_save_rebases_both_history_stacks_without_rewriting_explicit_relinks() {
    let root = tempdir().unwrap();
    let imported = small_recording(root.path(), "used-twice.wav", 0.25);
    let recorded = small_recording(root.path(), "new-take.wav", -0.25);
    let alternate = small_recording(root.path(), "other-file.wav", 0.5);
    let mut session = Session::empty();
    add(&mut session, vec![imported.clone()], Time::ZERO, NEW_TRACK);
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, &[imported.clone(), recorded.clone()]);
    let mut recorded_lanes = session
        .takes()
        .iter()
        .filter(|take| take.kind() == TakeKind::Recorded);
    let a = recorded_lanes.next().unwrap().media();
    let b = recorded_lanes.next().unwrap().media();
    session
        .execute(Command::RelinkMedia(MediaRelink::new(
            &session,
            RelinkAction::Locate,
            vec![(b, alternate.clone())],
        )))
        .unwrap();
    session.execute(Command::Undo).unwrap();
    session.mark_saved(session.save_point());
    let revision = session.revision();
    let structure = session.structure_revision();
    let (_, changes) = save_with_recordings(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Portable")),
        probe_recording,
    )
    .unwrap();
    let [(_, _, verified_a), (_, _, verified_b)] = changes.as_slice() else {
        panic!("both recordings must move");
    };
    session.rebase_recordings(&changes);
    assert_eq!(
        (session.revision(), session.structure_revision()),
        (revision, structure + 1)
    );
    assert!(!session.dirty());
    assert_eq!(session.media(a).unwrap().fingerprint(), verified_a);
    assert_eq!(session.media(b).unwrap().fingerprint(), verified_b);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.media(b).unwrap().fingerprint(), &alternate);
    session.execute(Command::Undo).unwrap();
    assert!(!session.dirty());
    assert_eq!(session.media(b).unwrap().fingerprint(), verified_b);
    session.execute(Command::Undo).unwrap(); // Remove the second recording.
    assert!(session.media(b).is_none());
    session.execute(Command::Undo).unwrap(); // Remove the recording sharing an import's media.
    session.execute(Command::Undo).unwrap(); // Remove the import.
    assert!(session.media(a).is_none());
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.media(a).unwrap().fingerprint(), verified_a);
    session.execute(Command::Redo).unwrap();
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.media(b).unwrap().fingerprint(), verified_b);
    assert!(!session.dirty());

    // A later Save As can move the explicitly relinked source once it's the active binding.
    session.execute(Command::Redo).unwrap();
    let (_, relocated) = save_with_recordings(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Save As")),
        probe_recording,
    )
    .unwrap();
    let verified_alt = &relocated.iter().find(|(id, _, _)| *id == b).unwrap().2;
    session.rebase_recordings(&relocated);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.media(b).unwrap().fingerprint(), verified_b);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.media(b).unwrap().fingerprint(), verified_alt);
}

#[test]
fn recovery_is_a_separate_atomic_file_and_failed_replacement_cleans_up() {
    let root = tempdir().unwrap();
    let mut session = song();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Song")),
    )
    .unwrap();
    let original = fs::read(&path).unwrap();
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let recovery = recovery_path(&path);
    assert_eq!(recovery.file_name().unwrap(), "Song.foil-recovery");
    for _ in 0..2 {
        write_recovery(session.to_project_file().unwrap(), &recovery, path.parent()).unwrap();
    }
    assert!(
        read_project(&recovery)
            .unwrap()
            .into_wire()
            .unwrap()
            .master
            .muted
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
    remove_recovery(&recovery).unwrap();
    remove_recovery(&recovery).unwrap();
    fs::create_dir(&recovery).unwrap();
    fs::write(recovery.join("keep"), b"untouched").unwrap();
    assert!(matches!(
        write_recovery(session.to_project_file().unwrap(), &recovery, path.parent()),
        Err(StorageError::Io(_))
    ));
    assert_eq!(fs::read(recovery.join("keep")).unwrap(), b"untouched");
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
}

fn version(session: &mut Session, op: VersionOp) {
    let transition = session.prepare_version(op).unwrap();
    session.commit_version(transition).unwrap();
}

fn checkpoint(session: &mut Session, label: &str) -> CheckpointId {
    version(
        session,
        VersionOp::Checkpoint {
            label: label.into(),
            reason: VersionReason::Manual,
        },
    );
    session.versions().current().head().unwrap()
}

fn fork(session: &mut Session, name: &str, base: CheckpointId) -> BranchId {
    version(
        session,
        VersionOp::CreateBranch {
            name: name.into(),
            from: VersionFrom::Checkpoint(base),
            switch: true,
        },
    );
    session.versions().active_branch()
}

fn instrument(session: &mut Session, pitch: u8) -> (ChannelId, ClipId, midi::EventId) {
    let clip = MidiClipInput::new(
        "Piano",
        0,
        960,
        vec![NoteInput::new(0, pitch, 0, 960, 90)],
        vec![],
    );
    session
        .execute(Command::Midi(MidiEdit::new(
            session,
            vec![midi::MidiOp::AddTrack {
                name: Arc::from("Piano"),
                clips: vec![clip],
            }],
        )))
        .unwrap();
    let clip = session.clips().last().unwrap();
    let Material::Midi(phrase) = clip.material() else {
        panic!("MIDI clip");
    };
    (clip.channel(), clip.id(), phrase.notes()[0].id)
}

fn midi_pitch(session: &Session, id: ClipId) -> u8 {
    let Material::Midi(phrase) = session.clip(id).unwrap().material() else {
        panic!("MIDI clip");
    };
    phrase.notes()[0].pitch
}

#[test]
fn versions_save_as_moves_all_branch_workings_and_deduplicates_recording_bytes() {
    let root = tempdir().unwrap();
    let raw = root.path().join("raw");
    fs::create_dir(&raw).unwrap();
    let recordings: Vec<_> = (0..4)
        .map(|i| small_recording(&raw, &format!("{i}.wav"), 0.25))
        .collect();
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let project_id = session.versions().project_id();
    let base = checkpoint(&mut session, "Original");
    let a = fork(&mut session, "A", base);
    let (a_track, a_clip, a_note) = instrument(&mut session, 60);
    add_recordings(&mut session, track, &recordings[..2]);
    let a_saved = checkpoint(&mut session, "A recorded");
    let b = fork(&mut session, "B", base);
    let (b_track, b_clip, b_note) = instrument(&mut session, 67);
    add_recordings(&mut session, track, &recordings[2..]);
    assert!(b_track > a_track && b_clip > a_clip && b_note > a_note);
    let b_lanes = session.takes().to_vec();
    version(&mut session, VersionOp::Switch(a));
    assert_eq!(midi_pitch(&session, a_clip), 60);
    assert!(
        session
            .takes()
            .iter()
            .all(|lane| lane.id() < b_lanes[0].id())
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.takes().len(), 1);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.takes().len(), 2);

    let (original, changes) = save_with_recordings(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Original")),
        probe_recording,
    )
    .unwrap();
    assert_eq!(changes.len(), 4);
    session.rebase_recordings(&changes);
    for (_, previous, next) in &changes {
        assert_eq!(
            fs::read(previous.path()).unwrap(),
            fs::read(next.path()).unwrap()
        );
    }
    let (portable, changes) = save_with_recordings(
        session
            .to_project_file()
            .unwrap()
            .with_media_home(original.parent()),
        SaveTarget::New(root.path().join("Portable")),
        probe_recording,
    )
    .unwrap();
    assert_eq!(changes.len(), 4);
    let relocated = root.path().join("Moved");
    fs::rename(portable.parent().unwrap(), &relocated).unwrap();
    let relocated = fs::canonicalize(relocated).unwrap();
    fs::remove_dir_all(original.parent().unwrap()).unwrap();
    fs::remove_dir_all(raw).unwrap();
    assert_eq!(
        fs::read_dir(relocated.join(MEDIA_DIR).join(RECORDINGS_DIR))
            .unwrap()
            .count(),
        1
    );
    let mut reopened = read_project(&relocated.join(portable.file_name().unwrap()))
        .unwrap()
        .open(Some(&relocated), |path| probe_recording(path).ok())
        .unwrap();
    assert_eq!(reopened.versions().project_id(), project_id);
    assert_eq!(reopened.versions().current().head(), Some(a_saved));
    assert!(
        reopened
            .version_media()
            .all(|source| !source.is_offline()
                && source.fingerprint().path().starts_with(&relocated))
    );
    assert_eq!(midi_pitch(&reopened, a_clip), 60);
    assert_eq!(reopened.takes().len(), 2);
    assert!(matches!(
        reopened.execute(Command::Undo),
        Err(EditError::Unavailable)
    ));
    version(&mut reopened, VersionOp::Switch(b));
    assert_eq!(midi_pitch(&reopened, b_clip), 67);
    assert_eq!(reopened.takes(), b_lanes);
    let (track, clip, note) = instrument(&mut reopened, 72);
    assert!(track > b_track && clip > b_clip && note > b_note);
}

#[test]
fn versions_rebase_media_by_id_and_previous_fingerprint_including_restore_history() {
    let root = tempdir().unwrap();
    let original = small_recording(root.path(), "original.wav", 0.25);
    let alternate = small_recording(root.path(), "alternate.wav", -0.25);
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    add_recordings(&mut session, track, std::slice::from_ref(&original));
    let id = session.takes()[0].media();
    let base = checkpoint(&mut session, "Original");
    fork(&mut session, "Alternate", base);
    session
        .execute(Command::RelinkMedia(MediaRelink::new(
            &session,
            RelinkAction::Locate,
            vec![(id, alternate.clone())],
        )))
        .unwrap();
    version(&mut session, VersionOp::Restore(base));
    let mut probes = 0;
    let (path, changes) = save_with_recordings(
        session.to_project_file().unwrap(),
        SaveTarget::New(root.path().join("Song")),
        |path| {
            probes += 1;
            probe_recording(path)
        },
    )
    .unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(probes, 2);
    assert!(changes.iter().all(|change| change.0 == id));
    let original_copy = &changes
        .iter()
        .find(|change| change.1 == original)
        .unwrap()
        .2;
    let alternate_copy = &changes
        .iter()
        .find(|change| change.1 == alternate)
        .unwrap()
        .2;
    session.rebase_recordings(&changes);
    assert_eq!(session.media(id).unwrap().fingerprint(), original_copy);
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.media(id).unwrap().fingerprint(), alternate_copy);
    session.execute(Command::Redo).unwrap();
    assert_eq!(session.media(id).unwrap().fingerprint(), original_copy);

    let reopened = read_project(&path)
        .unwrap()
        .open(path.parent(), |path| probe_recording(path).ok())
        .unwrap();
    assert_eq!(reopened.media(id).unwrap().fingerprint(), original_copy);
    let safety = reopened.versions().checkpoints().next_back().unwrap();
    assert_eq!(safety.reason(), VersionReason::BeforeRestore);
    let alternate_source = &safety.song().media_sources()[0];
    assert!(!alternate_source.is_offline());
    assert_eq!(alternate_source.fingerprint(), alternate_copy);
}

#[test]
fn versions_collect_can_relocate_media_that_exists_only_in_history() {
    let root = tempdir().unwrap();
    let original = small_recording(root.path(), "original.wav", 0.25);
    let mut session = Session::empty();
    let base = checkpoint(&mut session, "Empty");
    let main = session.versions().active_branch();
    let second = fork(&mut session, "Music", base);
    add(&mut session, vec![original.clone()], Time::ZERO, NEW_TRACK);
    let id = media(&session.clips()[0]);
    version(&mut session, VersionOp::Switch(main));
    let file_dir = root.path().join("Files");
    let media_dir = file_dir.join(MEDIA_DIR);
    let collected = probe_recording(
        &collect_media(original.path(), &media_dir, &AtomicBool::new(false)).unwrap(),
    )
    .unwrap();
    session
        .execute(Command::RelinkMedia(MediaRelink::collect(
            &session,
            vec![(id, original.clone(), collected.clone())],
        )))
        .unwrap();
    assert!(session.media_sources().is_empty());
    assert_eq!(
        session
            .versions()
            .branch(second)
            .unwrap()
            .working()
            .unwrap()
            .media_sources()[0]
            .fingerprint(),
        &collected
    );
    session.execute(Command::Undo).unwrap();
    assert_eq!(
        session.version_media().next().unwrap().fingerprint(),
        &original
    );
    session.execute(Command::Redo).unwrap();
    let (path, changes) = save_with_recordings(
        session
            .to_project_file()
            .unwrap()
            .with_media_home(Some(&file_dir)),
        SaveTarget::New(root.path().join("Portable")),
        probe_recording,
    )
    .unwrap();
    assert_eq!(changes.len(), 1);
    fs::remove_dir_all(file_dir).unwrap();
    fs::remove_file(original.path()).unwrap();
    let mut reopened = read_project(&path)
        .unwrap()
        .open(path.parent(), |path| probe_recording(path).ok())
        .unwrap();
    version(&mut reopened, VersionOp::Switch(second));
    assert!(!reopened.media(id).unwrap().is_offline());
}

#[test]
fn versions_rejects_a_parent_cycle_and_a_missing_content_object() {
    let temp = tempdir().unwrap();
    let mut session = song();
    checkpoint(&mut session, "Original");
    let good = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let path = temp.path().join("corrupt.foil");
    let mut cycle = good.clone();
    cycle["versions"]["checkpoints"][0]["parent"] =
        cycle["versions"]["checkpoints"][0]["id"].clone();
    fs::write(&path, serde_json::to_vec(&cycle).unwrap()).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Invalid(_))));
    let mut missing = good.clone();
    let objects = missing["versions"]["objects"].as_object_mut().unwrap();
    let key = objects.keys().next().unwrap().clone();
    objects.remove(&key);
    fs::write(&path, serde_json::to_vec(&missing).unwrap()).unwrap();
    assert!(matches!(read_project(&path), Err(StorageError::Invalid(_))));
    let mut tampered = good;
    tampered["versions"]["objects"][&key]["record"]["injected"] = 1.into();
    fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
    assert!(read_project(&path).is_err());
}

#[test]
fn versions_failed_recovery_publication_does_not_move_the_current_branch() {
    let temp = tempdir().unwrap();
    let mut session = song();
    let main = session.versions().active_branch();
    let draft = session
        .prepare_version(VersionOp::CreateBranch {
            name: "Next".into(),
            from: VersionFrom::Working,
            switch: true,
        })
        .unwrap();
    let invalid_target = temp.path().join("occupied");
    fs::create_dir(&invalid_target).unwrap();
    fs::write(invalid_target.join("existing"), b"keep this").unwrap();
    assert!(write_recovery(draft.project_file().unwrap(), &invalid_target, None).is_err());
    assert_eq!(session.versions().active_branch(), main);
    assert_eq!(session.versions().branches().len(), 1);
    assert_eq!(
        fs::read(invalid_target.join("existing")).unwrap(),
        b"keep this"
    );
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    assert_eq!(
        session.commit_version(draft),
        Err(crate::session::versions::VersionError::Stale)
    );
}

#[test]
fn versions_recovery_keeps_the_old_branch_if_a_writer_dies_before_publication() {
    use std::{
        io::BufRead,
        process::{Command as Process, Stdio},
    };

    let temp = tempdir().unwrap();
    let mut session = song();
    let path = temp.path().join("project.foil-recovery");
    let base = checkpoint(&mut session, "Original");
    write_recovery(session.to_project_file().unwrap(), &path, None).unwrap();
    let original = fs::read(&path).unwrap();
    let mut child = Process::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "session::storage::tests::versions_stage_worker",
            "--ignored",
            "--nocapture",
        ])
        .env("FOIL_VERSION_STAGE_PATH", &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let written = reader
        .by_ref()
        .lines()
        .any(|line| line.unwrap() == "version candidate staged");
    let killed = child.kill();
    child.wait().unwrap();
    assert!(written);
    killed.unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    let reopened = read_project(&path).unwrap().open(None, |_| None).unwrap();
    assert_eq!(reopened.versions().current().head(), Some(base));
    assert_eq!(reopened.versions().branches().len(), 1);
}

#[test]
#[ignore = "child process for the version recovery publication test"]
fn versions_stage_worker() {
    let path = PathBuf::from(std::env::var_os("FOIL_VERSION_STAGE_PATH").unwrap());
    let mut session = read_project(&path).unwrap().open(None, |_| None).unwrap();
    let base = session.versions().current().head().unwrap();
    fork(&mut session, "Next", base);
    let (_, stage) = create_stage(&path).unwrap();
    project_bytes(
        &session.to_project_file().unwrap().into_wire().unwrap(),
        stage,
    )
    .unwrap();
    println!("version candidate staged");
    std::io::stdout().flush().unwrap();
    let mut message = String::new();
    std::io::stdin().read_line(&mut message).unwrap();
}

#[test]
fn collection_deduplicates_bytes_and_never_changes_the_original() {
    let root = tempdir().unwrap();
    let original = root.path().join("source.wav");
    let original_dir = root.path().join("Other");
    let other = original_dir.join("source.wav");
    fs::create_dir(&original_dir).unwrap();
    fs::write(&original, b"abc").unwrap();
    fs::write(&other, b"def").unwrap();
    let modified = fs::metadata(&original).unwrap().modified().unwrap();
    let media = root.path().join(MEDIA_DIR);
    let canceled = AtomicBool::new(false);
    let collected = collect_media(&original, &media, &canceled).unwrap();
    assert_eq!(collected, media.join("source-ba7816bf.wav"));
    assert!(is_collected(root.path(), &collected));
    assert!(!is_collected(root.path(), &original));
    assert_eq!(
        collect_media(&original, &media, &canceled).unwrap(),
        collected
    );
    let other_collected = collect_media(&other, &media, &canceled).unwrap();
    assert_ne!(collected, other_collected);
    assert_eq!(fs::read(&collected).unwrap(), b"abc");
    assert_eq!(fs::read(other_collected).unwrap(), b"def");
    assert_eq!(fs::read_dir(&media).unwrap().count(), 2);
    assert_eq!(fs::read(&original).unwrap(), b"abc");
    assert_eq!(
        fs::metadata(&original).unwrap().modified().unwrap(),
        modified
    );
}

#[cfg(unix)]
#[test]
fn collected_names_with_colons_and_backslashes_resolve_relative_to_the_project() {
    let project = tempdir().unwrap();
    let project = fs::canonicalize(project.path()).unwrap();
    let source = project.join("take:one.w\\av");
    fs::write(&source, b"abc").unwrap();
    let collected =
        collect_media(&source, &project.join(MEDIA_DIR), &AtomicBool::new(false)).unwrap();
    let relative = relative_to(&project, &collected).unwrap();
    assert_eq!(resolve(&project, &relative), Some(collected));
}

#[test]
fn collection_preserves_colliding_names_and_removes_incomplete_copies() {
    let root = tempdir().unwrap();
    let source = root.path().join("source");
    fs::write(&source, b"abc").unwrap();
    let media = root.path().join(MEDIA_DIR);
    let canceled = AtomicBool::new(true);
    assert!(matches!(
        collect_media(&source, &media, &canceled),
        Err(StorageError::Canceled)
    ));
    assert!(fs::read_dir(&media).unwrap().next().is_none());
    canceled.store(false, Ordering::Relaxed);

    let short = media.join("source-ba7816bf.wav");
    fs::write(&short, b"xyz").unwrap();
    let long = media.join("source-ba7816bf8f01cfea.wav");
    assert_eq!(collect_media(&source, &media, &canceled).unwrap(), long);
    assert_eq!(fs::read(&long).unwrap(), b"abc");
    fs::write(&long, b"123").unwrap();
    assert!(matches!(
        collect_media(&source, &media, &canceled),
        Err(StorageError::Invalid(
            "a different file already uses this media name"
        ))
    ));
    assert_eq!(fs::read(&short).unwrap(), b"xyz");
    assert_eq!(fs::read(&long).unwrap(), b"123");
    assert_eq!(fs::read_dir(&media).unwrap().count(), 2);
}

/// A main branch whose newest checkpoint has merged "Alternate".
fn merged_song() -> (Session, BranchId) {
    let mut session = Session::empty();
    let main = session.versions().active_branch();
    let base = checkpoint(&mut session, "Original");
    let other = fork(&mut session, "Alternate", base);
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    let theirs = checkpoint(&mut session, "Muted");
    version(&mut session, VersionOp::Switch(main));
    session.execute(Command::Mute(ChannelId::Master)).unwrap();
    session.merged = [theirs].into();
    checkpoint(&mut session, "Alternate");
    session.versions.checkpoints.last_mut().unwrap().reason = VersionReason::Merge;
    (session, other)
}

#[test]
fn merges_round_trip_in_projects_and_recovery() {
    let (session, other) = merged_song();
    let head = session.versions().current().head().unwrap();
    let parents = session.versions().merge_parents(head);
    assert_eq!(parents.len(), 1);
    let working = session.song_snapshot();
    let branch = session.versions().branch(other).unwrap();
    let branch = branch.working().unwrap().clone();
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
        assert!(working.matches(&opened));
        assert_eq!(opened.merged, session.merged);
        assert_eq!(opened.versions().current().head(), Some(head));
        assert_eq!(opened.versions().merge_parents(head), parents);
        version(&mut opened, VersionOp::Switch(other));
        assert!(branch.matches(&opened));
    }
}

#[test]
fn a_v6_project_upgrades_with_a_backup_and_cannot_contain_merges() {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    fix_audio(&mut session);
    checkpoint(&mut session, "Original");
    let mut legacy = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    legacy["format_version"] = 6.into();
    assert!(legacy["versions"].get("merged").is_none());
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
    let backup = folder.path().join("song.foil.v6.bak");
    assert_eq!(fs::read(backup).unwrap(), bytes);
    let upgraded: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    assert_eq!(upgraded["versions"]["songs"], legacy["versions"]["songs"]);

    let (session, _) = merged_song();
    let mut merged = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    merged["format_version"] = 6.into();
    fs::write(&path, serde_json::to_vec(&merged).unwrap()).unwrap();
    let opened = read_project(&path).and_then(|file| file.open(path.parent(), |_| None));
    assert!(matches!(
        opened,
        Err(StorageError::Invalid(
            "legacy project contains branch merges"
        ))
    ));
}

#[test]
fn a_project_cannot_name_impossible_merges() {
    let (session, other) = merged_song();
    let points = || session.versions().checkpoints();
    let [first, last] = [points().next(), points().next_back()].map(|point| point.unwrap().id());
    let theirs = points().find(|point| point.branch() == other).unwrap().id();
    let rejected = |session: Session| {
        let dir = tempdir().unwrap();
        let path = dir.path().join("song.foil-recovery");
        // Writing already refuses it, and so does reading what another program wrote.
        assert!(write_recovery(session.to_project_file().unwrap(), &path, None).is_err());
        let wire = serde_json::to_vec(&session.to_project_file().unwrap()).unwrap();
        fs::write(&path, wire).unwrap();
        assert!(matches!(read_project(&path), Err(StorageError::Invalid(_))));
    };
    for merged in [
        vec![theirs, first],
        vec![first, first],
        vec![first, last],
        vec![CheckpointId(last.get() + 1)],
    ] {
        let (mut session, _) = merged_song();
        session.merged = merged.into();
        rejected(session);
    }
    // A checkpoint can only have merged older ones.
    let (mut session, _) = merged_song();
    let song = &mut session.versions.checkpoints[0].song;
    Arc::make_mut(&mut song.0).merged = [theirs].into();
    rejected(session);
}

mod built_in;
mod clap;
mod groups;
mod layers;
mod plugin_automation;
mod print;
mod timing;
mod vst3;

#[test]
fn a_v19_project_opens_and_cannot_contain_mix_approvals() {
    use crate::review::proposal::{
        ApprovalAuthor, EditScope, MixOp, ProposalOperation, RequestScope,
    };

    let folder = tempdir().unwrap();
    let path = folder.path().join("song.foil");
    let load = |wire: &serde_json::Value| {
        fs::write(&path, serde_json::to_vec(wire).unwrap()).unwrap();
        read_project(&path)?.open(path.parent(), |_| None)
    };
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    fix_audio(&mut session);
    let mut old = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    old["format_version"] = 19.into();
    assert!(session.song_snapshot().matches(&load(&old).unwrap()));

    let request = RequestScope::new(&session, Uuid::new_v4(), Time::ZERO, 0..960);
    let scope = EditScope::new(request, [ProposalOperation::SetLevel]);
    let proposal = session
        .freeze_proposal_base(&scope)
        .unwrap()
        .propose_mix(vec![MixOp::Level {
            param: Param::Gain(ChannelId::Master),
            value: -3.,
        }])
        .unwrap();
    let checked = proposal.groups().iter().map(|group| group.id()).collect();
    let approval = proposal
        .approval(
            checked,
            ApprovalAuthor::new("Assistant", "codex", "fixture"),
        )
        .unwrap();
    session.execute(Command::Approve(approval)).unwrap();
    checkpoint(&mut session, "Approved");
    let wire = serde_json::to_value(session.to_project_file().unwrap()).unwrap();
    let opened = load(&wire).unwrap();
    assert_eq!(opened.approvals(), session.approvals());

    let mut outside = wire.clone();
    outside["approvals"][0]["changes"][0]["after"]["value"] = 6.5.into();
    assert!(load(&outside).is_err());
    let mut current = wire.clone();
    let mut history = wire;
    current["format_version"] = 19.into();
    history["format_version"] = 19.into();
    history.as_object_mut().unwrap().remove("approvals");
    for legacy in [current, history] {
        assert!(matches!(
            load(&legacy),
            Err(StorageError::Invalid(
                "legacy project contains mix approvals"
            ))
        ));
    }
}

#[test]
fn references_return_with_the_project_and_follow_its_folder() {
    let folder = tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("before");
    fs::create_dir(&home).unwrap();
    let inside = home.join("inside.wav");
    fs::write(&inside, b"sound").unwrap();
    let missing = root.join("missing.wav");
    let mut session = Session::empty();
    let id = session.add_reference(&inside).unwrap();
    session.set_reference_start(id, at(7)).unwrap();
    session.add_reference(&missing).unwrap();
    let path = save_project(
        session.to_project_file().unwrap(),
        SaveTarget::Existing(home.join("song.foil")),
    )
    .unwrap();
    let load = |path: &Path| {
        read_project(path)
            .unwrap()
            .open(path.parent(), |_| None)
            .unwrap()
    };
    let listed = |session: &Session| -> Vec<_> {
        session
            .references()
            .iter()
            .map(|reference| (reference.path().to_owned(), reference.start()))
            .collect()
    };
    let mut opened = load(&path);
    assert_eq!(listed(&opened), listed(&session));
    assert!(!opened.dirty());
    let next = opened.add_reference(&root.join("next.wav")).unwrap();
    assert!(
        opened.references()[..2]
            .iter()
            .all(|known| known.id() != next)
    );

    let moved = root.join("after");
    fs::rename(&home, &moved).unwrap();
    assert_eq!(
        listed(&load(&moved.join("song.foil"))),
        [(moved.join("inside.wav"), at(7)), (missing, Time::ZERO)]
    );
}

#[test]
fn a_v20_project_opens_and_cannot_contain_references() {
    let mut session = Session::empty();
    let mut old = document(&session);
    assert!(old.get("references").is_none());
    old["format_version"] = 20.into();
    assert!(open(&old).unwrap().references().is_empty());

    let root = tempdir().unwrap();
    session.add_reference(&root.path().join("a.wav")).unwrap();
    let wire = document(&session);
    assert_eq!(open(&wire).unwrap().references(), session.references());
    let mut legacy = wire.clone();
    legacy["format_version"] = 20.into();
    assert_eq!(
        invalid_reason(&legacy),
        "legacy project contains references"
    );

    let with_path = |path: &str| {
        let mut wire = wire.clone();
        wire["references"][0]["absolute_path"] = path.into();
        wire
    };
    for relative in ["", "a.wav", "../a.wav", "C:a.wav", "\\a.wav"] {
        assert_eq!(
            invalid_reason(&with_path(relative)),
            "invalid references",
            "{relative}"
        );
    }
    // From another system.
    for path in ["/a.wav", "C:\\a.wav", "\\\\server\\share\\a.wav"] {
        let opened = open(&with_path(path)).unwrap();
        assert_eq!(opened.references()[0].path(), Path::new(path));
    }
    let mut crowded = wire;
    let entry = crowded["references"][0].clone();
    crowded["references"] = vec![entry; MAX_REFERENCES + 1].into();
    assert_eq!(invalid_reason(&crowded), "invalid references");
}

fn retime(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

#[test]
fn tempo_map_fixed_audio_keeps_the_older_wire_and_refuses_new_keys_before_27() {
    let mut session = song();
    checkpoint(&mut session, "Fixed");
    let mut old = document(&session);
    let text = old.to_string();
    for key in [
        "tempo_mode",
        "file_timing",
        "placement",
        "source_maps",
        "stretch_new_tracks",
    ] {
        assert!(!text.contains(key), "{key}");
    }
    old["format_version"] = 26.into();
    let opened = open(&old).unwrap();
    assert!(
        opened
            .channels()
            .iter()
            .all(|channel| channel.tempo_mode() == AudioTempo::Fixed)
    );
    assert!(!opened.stretch_new_tracks());

    let songs = old["versions"]["songs"].as_object().unwrap();
    let song_key = songs.keys().next().unwrap().clone();
    let object = |kind: &str| {
        let objects = old["versions"]["objects"].as_object().unwrap();
        objects
            .iter()
            .find(|(_, object)| object["kind"] == kind)
            .unwrap()
            .0
            .clone()
    };
    let placement = serde_json::json!({
        "source_end_ticks": 1, "anchor": {"time_ticks": 0}, "speed_ppm": 1_000_000
    });
    let file_timing = serde_json::json!({"constant": 120_000_000_000_u64});
    let cases = [
        ("/tracks/0".to_owned(), "tempo_mode", "fixed".into()),
        ("/clips/0".to_owned(), "placement", placement.clone()),
        ("/media/0".to_owned(), "file_timing", file_timing.clone()),
        (String::new(), "source_maps", serde_json::json!([])),
        (String::new(), "stretch_new_tracks", false.into()),
        (
            format!("/versions/songs/{song_key}"),
            "source_maps",
            serde_json::json!([]),
        ),
        (
            format!("/versions/songs/{song_key}"),
            "stretch_new_tracks",
            true.into(),
        ),
        (
            format!("/versions/objects/{}/record", object("track")),
            "tempo_mode",
            "follow".into(),
        ),
        (
            format!("/versions/objects/{}/record", object("clip")),
            "placement",
            placement,
        ),
        (
            format!("/versions/objects/{}/record", object("media")),
            "file_timing",
            file_timing,
        ),
    ];
    for (parent, key, value) in cases {
        let mut damaged = old.clone();
        damaged.pointer_mut(&parent).unwrap()[key] = value;
        assert_eq!(
            invalid_reason(&damaged),
            "legacy project contains audio timing",
            "{parent}/{key}"
        );
    }
}

#[test]
fn tempo_map_audio_timing_round_trips_and_rejects_damage() {
    let mut session = Session::empty();
    add(
        &mut session,
        song_sources().into(),
        Time::ZERO,
        Placement::SeparateTracks,
    );
    let track = session.clips()[0].channel();
    let media = session.media_sources()[0].id();
    retime(
        &mut session,
        TimingChange::File(
            media,
            Some(FileTiming::Constant(TempoRate::from_bpm(100.).unwrap())),
        ),
    );
    retime(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    retime(&mut session, TimingChange::Map(TempoMap::with_bpm(90)));
    retime(&mut session, TimingChange::StretchNewTracks(true));
    checkpoint(&mut session, "Timed");

    let wire = document(&session);
    let opened = open(&wire).unwrap();
    assert_eq!(document(&opened), wire);
    assert!(opened.stretch_new_tracks());
    assert_eq!(
        opened.channel(track).unwrap().tempo_mode(),
        AudioTempo::Stretch
    );
    for (before, after) in session.clips().iter().zip(opened.clips()) {
        assert_eq!(before.time_range(), after.time_range());
        assert_eq!(before.placement(), after.placement());
    }

    let damaged = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut damaged = wire.clone();
        edit(&mut damaged);
        damaged
    };
    for case in [
        // The cached position has to be exactly what the timing projects to.
        damaged(&|doc| {
            let end = doc["clips"][0]["end_ticks"].as_u64().unwrap();
            doc["clips"][0]["end_ticks"] = (end - 1).into();
        }),
        damaged(&|doc| doc["clips"][0]["placement"]["speed_ppm"] = 0.into()),
        damaged(&|doc| {
            doc["source_maps"] = serde_json::json!([{
                "tempos": [{"pulse": 0, "nano_bpm": 90_000_000_000_u64, "transition": "hold"}],
                "meters": [{"bar": 1, "numerator": 4, "denominator": 4}]
            }]);
        }),
        damaged(&|doc| {
            doc["media"][0]["file_timing"] = serde_json::json!({
                "recorded": {"map": 0, "song_start": 0, "source_start": 0}
            });
        }),
    ] {
        assert_eq!(invalid_reason(&case), "invalid audio timing");
    }
    for key in ["source_maps", "stretch_new_tracks"] {
        let case = damaged(&|doc| doc[key] = serde_json::Value::Null);
        assert!(matches!(open(&case), Err(StorageError::Syntax(_))), "{key}");
    }
}

/// A Stretch or Fixed audio track with one two-second take, recorded from the second second.
fn take_on(mode: AudioTempo) -> Session {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    retime(&mut session, TimingChange::TrackMode(track, mode));
    let pass = RecordedPass::new(
        session.origin(),
        session.revision(),
        at(2)..at(4),
        vec![RecordedTrack::new(
            track,
            recording_source("take.wav", 192_000),
            at(1),
        )],
    );
    session.execute(Command::RecordPass(pass)).unwrap();
    session
}

#[test]
fn tempo_map_review_clearing_a_file_tempo_restores_the_recording_clock_after_reload() {
    let mut session = take_on(AudioTempo::Stretch);
    let media = session.media_sources()[0].id();
    retime(&mut session, TimingChange::Map(TempoMap::with_bpm(60)));
    // Recorded at 120 BPM: at 60 BPM its four quarters take twice as long.
    assert_eq!(session.clips()[0].time_range(), Some(at(4)..at(8)));
    let placement = session.clips()[0].placement().unwrap().clone();

    let slow = FileTiming::Constant(TempoRate::from_bpm(60.).unwrap());
    retime(&mut session, TimingChange::File(media, Some(slow)));
    assert_eq!(session.clips()[0].time_range(), Some(at(4)..at(6)));
    assert_eq!(session.takes()[0].time_range(), at(4)..at(6));

    let mut session = open(&document(&session)).unwrap();
    assert_eq!(session.clips()[0].time_range(), Some(at(4)..at(6)));
    retime(&mut session, TimingChange::File(media, None));
    assert_eq!(session.clips()[0].placement(), Some(&placement));
    assert_eq!(session.clips()[0].time_range(), Some(at(4)..at(8)));
    assert_eq!(session.takes()[0].time_range(), at(4)..at(8));
}

#[test]
fn tempo_map_review_take_grids_outside_the_file_are_rejected() {
    // A fixed track never reads the grid, so only the bounds check can reject it.
    let wire = document(&take_on(AudioTempo::Fixed));
    let open_with_grid = |list: &str, end_ticks: u64, pulse: u64| {
        let mut doc = wire.clone();
        doc[list][0]["placement"]["take_timing"] =
            serde_json::json!({"grid": [[0, 0], [end_ticks, pulse]]});
        open(&doc)
    };
    let second = TICKS_PER_SECOND;
    for list in ["clips", "takes"] {
        assert!(open_with_grid(list, 3 * second, 5_760).is_ok(), "{list}");
        // The file is four seconds long.
        assert!(
            matches!(
                open_with_grid(list, 5 * second, 9_600),
                Err(StorageError::Invalid("invalid audio timing"))
            ),
            "{list}"
        );
    }
}
