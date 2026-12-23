use serde_json::{Value, json};

use super::*;
use crate::session::automation::{AutomationEdit, AutomationOp};

fn draw(session: &mut Session, device: Uuid, address: u64, parameter: PluginParameter) {
    let param = Param::Plugin { device, address };
    for (pulse, value) in [(0, 0.1), (960, 0.7)] {
        let op = AutomationOp::Insert(AutomationPoint::new(pulse, value, Interpolation::Smooth));
        let edit = AutomationEdit::plugin(session, param, Arc::new(parameter.clone()), op);
        session.execute(Command::Automation(edit)).unwrap();
    }
}

/// An Audio Unit instrument and two Audio Unit inserts, with curves on the instrument and on one
/// insert, and settings captured while a curve moved a parameter.
fn song() -> (Session, [Uuid; 2]) {
    let (mut session, ..) = restore_fx_song();
    let (synth_track, synth) = synth_track(&mut session, au_patch());
    let track = session.channels()[0].id();
    let insert = session.channel(track).unwrap().inserts()[0];
    let devices = [synth, insert].map(|device| {
        let DeviceId::Plugin(id) = device else {
            panic!("a plug-in device")
        };
        id
    });
    for (channel, device) in [(synth_track, synth), (track, insert)] {
        apply_route(
            &mut session,
            RoutingOp::State {
                channel,
                device,
                state: Arc::from([9]),
                own: Arc::from([(7, 0.1), (u64::MAX, -1. / 3.)]),
                version: None,
            },
        );
    }
    // Bounds that lose their last digit if the parser rounds.
    let cutoff = PluginParameter::new("Cutoff", "Hz", 1.1125369292536007e-7..20_000., false);
    draw(&mut session, devices[0], u64::MAX, cutoff.unwrap());
    let mode = PluginParameter::new("Mode", "", -2. ..5., true).unwrap();
    draw(&mut session, devices[1], 7, mode);
    let param = Param::Plugin {
        device: devices[1],
        address: 7,
    };
    let edit = AutomationEdit::new(&session, param, AutomationOp::SetEnabled(false));
    session.execute(Command::Automation(edit)).unwrap();
    (session, devices)
}

fn document(session: &Session) -> Value {
    serde_json::to_value(session.to_project_file().unwrap()).unwrap()
}

fn open(doc: &Value) -> Result<Session, StorageError> {
    serde_json::from_str::<ProjectFile>(&doc.to_string())?.open(None, |_| None)
}

fn invalid_reason(doc: &Value) -> &'static str {
    match open(doc) {
        Err(StorageError::Invalid(reason)) => reason,
        Err(error) => panic!("{error}"),
        Ok(_) => panic!("a damaged project opened"),
    }
}

#[test]
fn plugin_curves_and_own_values_round_trip_in_working_songs_and_checkpoints() {
    let (mut session, devices) = song();
    let id = checkpoint(&mut session, "Curves");
    let doc = document(&session);
    let entry = &doc["tracks"][1]["device_automation"][0];
    assert_eq!(entry["device"], json!(devices[0]));
    assert_eq!(entry["address"], json!(u64::MAX));
    assert_eq!(entry["points"][1]["interpolation"], "smooth");
    assert_eq!(doc["fx"]["inserts"][0]["own_values"][0], json!([7, 0.1]));

    let reopened = open(&doc).unwrap();
    assert!(session.song_snapshot().matches(&reopened));
    let song = reopened.versions().checkpoint(id).unwrap().song();
    assert!(song.matches(&session));
}

#[test]
fn a_v8_song_keeps_its_exact_records_and_cannot_contain_plugin_curves() {
    let (mut session, ..) = restore_fx_song();
    synth_track(&mut session, au_patch());
    checkpoint(&mut session, "Original");
    let mut legacy = document(&session);
    legacy["format_version"] = 8.into();
    let text = legacy.to_string();
    assert!(!text.contains("device_automation") && !text.contains("own_values"));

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
    let backup = fs::read(folder.path().join("song.foil.v8.bak")).unwrap();
    assert_eq!(backup, bytes);
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    for key in ["fx", "tracks", "versions"] {
        assert_eq!(upgraded[key], legacy[key]);
    }

    let (mut working, ..) = self::song();
    checkpoint(&mut working, "Curves");
    let mut history = document(&working);
    // Only the checkpoint keeps the curves.
    for track in history["tracks"].as_array_mut().unwrap() {
        track.as_object_mut().unwrap().remove("device_automation");
    }
    for insert in history["fx"]["inserts"].as_array_mut().unwrap() {
        insert.as_object_mut().unwrap().remove("own_values");
    }
    let synth = &mut history["tracks"][1]["instrument"]["au"];
    synth.as_object_mut().unwrap().remove("own_values");
    for mut doc in [document(&self::song().0), history] {
        doc["format_version"] = 8.into();
        assert_eq!(
            invalid_reason(&doc),
            "legacy project contains plug-in automation"
        );
    }
}

#[test]
fn damaged_plugin_curves_and_own_values_are_rejected() {
    let (session, devices) = song();
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    assert!(open(&doc).is_ok());
    let entry = "/tracks/1/device_automation/0";
    for (path, value) in [
        (format!("{entry}/device"), json!(Uuid::new_v4())),
        // The device exists, but on another track.
        (format!("{entry}/device"), json!(devices[1])),
        (format!("{entry}/minimum"), json!(20_000.)),
        (format!("{entry}/maximum"), json!(-1.)),
        (format!("{entry}/name"), json!("")),
        (format!("{entry}/points"), json!([])),
        (format!("{entry}/points/0/value"), json!(1.5)),
        ("/fx/inserts/0/own_values/1/0".into(), json!(7)),
        (
            "/tracks/1/instrument/au/own_values".into(),
            json!((0..65).map(|address| (address, 0.)).collect::<Vec<_>>()),
        ),
    ] {
        let mut invalid = doc.clone();
        *invalid.pointer_mut(&path).unwrap() = value;
        assert!(open(&invalid).is_err(), "{path}");
    }

    let curves = doc.pointer_mut("/tracks/1/device_automation").unwrap();
    let curve = curves[0].clone();
    let curves = curves.as_array_mut().unwrap();
    curves.push(curve.clone());
    assert_eq!(invalid_reason(&doc), "invalid plug-in automation");
    let many = (0..65).map(|address| {
        let mut curve = curve.clone();
        curve["address"] = address.into();
        curve
    });
    doc["tracks"][1]["device_automation"] = many.collect();
    assert_eq!(invalid_reason(&doc), "invalid plug-in automation");
}
