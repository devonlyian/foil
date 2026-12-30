use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::session::timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit};
use crate::time::{MeterChange, TempoPoint, TempoRate, Transition};

fn change(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

fn point(pulse: u64, bpm: f64, transition: Transition) -> TempoPoint {
    TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), transition)
}

fn curved_map() -> TempoMap {
    let end = TempoRate::from_bpm(110.5).unwrap();
    TempoMap::new(
        vec![
            point(
                0,
                92.307_692_308,
                Transition::Ramp {
                    bend: -40,
                    end: Some(end),
                },
            ),
            point(
                3840,
                60.,
                Transition::Section {
                    bend: 100,
                    from_ppb: 250_000_000,
                    to_ppb: 750_000_000,
                    end,
                },
            ),
            point(7680, 140., Transition::Ramp { bend: 0, end: None }),
            point(11520, 70., Transition::Hold),
        ],
        vec![
            MeterChange::new(1, 4, 4).unwrap(),
            MeterChange::new(3, 6, 8).unwrap(),
        ],
    )
    .unwrap()
}

fn markers(base: MarkerBase) -> MarkerTrack {
    let marker = |name: &str, at| Marker::new(Uuid::new_v4(), name.into(), at).unwrap();
    MarkerTrack::new(base, vec![marker("후렴", 0), marker("후렴", 3840)]).unwrap()
}

fn marker_rows(track: &MarkerTrack) -> Vec<(Uuid, &str, u64)> {
    track
        .items()
        .iter()
        .map(|marker| (marker.id(), marker.name(), marker.at()))
        .collect()
}

/// A MIDI song with a checkpoint of a mapped tempo and a different working map.
fn mapped_song() -> (Session, CheckpointId) {
    let mut session = Session::empty();
    instrument(&mut session, 60);
    change(&mut session, TimingChange::Map(curved_map()));
    change(
        &mut session,
        TimingChange::Markers(markers(MarkerBase::Seconds)),
    );
    let mapped = checkpoint(&mut session, "Mapped");
    session.execute(Command::SetTempo(75)).unwrap();
    change(
        &mut session,
        TimingChange::Markers(markers(MarkerBase::Musical)),
    );
    session.set_tempo_view(40, 180).unwrap();
    (session, mapped)
}

#[test]
fn tempo_map_round_trips_songs_history_recovery_and_view() {
    let (mut session, mapped) = mapped_song();
    let working = session.song_snapshot();
    let old = session
        .versions()
        .checkpoint(mapped)
        .unwrap()
        .song()
        .clone();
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
        assert_eq!(opened.tempo_view(), (40, 180));
        assert_eq!(
            marker_rows(opened.markers()),
            marker_rows(working.markers())
        );
        assert_eq!(opened.markers().base(), MarkerBase::Musical);
        version(&mut opened, VersionOp::Restore(mapped));
        assert!(old.matches(&opened));
        assert_eq!(*opened.tempo(), curved_map());
        assert_eq!(marker_rows(opened.markers()), marker_rows(old.markers()));
        assert_eq!(opened.markers().base(), MarkerBase::Seconds);
        assert_eq!(opened.tempo_view(), (40, 180));
    }
    version(&mut session, VersionOp::Restore(mapped));
    assert_eq!(document(&session)["tempo_bpm"], 92);
}

#[test]
fn tempo_map_older_formats_refuse_new_keys_anywhere() {
    let plain = {
        let mut session = Session::empty();
        checkpoint(&mut session, "Base");
        document(&session)
    };
    assert!(plain.get("timing").is_none() && plain.get("tempo_view").is_none());
    let songs = plain["versions"]["songs"].as_object().unwrap();
    assert!(songs.values().all(|song| song.get("timing").is_none()));

    let mapped = document(&mapped_song().0);
    let mut root = mapped.clone();
    root.as_object_mut().unwrap().remove("versions");
    root.as_object_mut().unwrap().remove("tempo_view");
    let mut view = plain.clone();
    view["tempo_view"] = json!({ "min": 40, "max": 180 });
    let mut history = mapped.clone();
    history.as_object_mut().unwrap().remove("timing");
    history.as_object_mut().unwrap().remove("tempo_view");
    for mut doc in [root, view, history] {
        doc["format_version"] = 24.into();
        assert_eq!(
            invalid_reason(&doc),
            "legacy project contains tempo map data"
        );
    }
}

#[test]
fn tempo_map_rejects_damaged_wire() {
    let valid = document(&mapped_song().0);
    open(&valid).unwrap();
    type Damage = fn(&mut Value);
    let cases: [(&str, Damage); 7] = [
        ("invalid tempo map", |doc| doc["tempo_bpm"] = 76.into()),
        ("invalid tempo map", |doc| {
            doc["timing"]["tempos"][0]["nano_bpm"] = 0.into();
        }),
        ("invalid tempo map", |doc| {
            doc["timing"]["meters"][0]["bar"] = 2.into();
        }),
        ("invalid tempo map", |doc| {
            let first = doc["timing"]["tempos"][0].clone();
            doc["timing"]["tempos"].as_array_mut().unwrap().push(first);
        }),
        ("invalid markers", |doc| {
            let id = doc["timing"]["markers"]["items"][0]["id"].clone();
            doc["timing"]["markers"]["items"][1]["id"] = id;
        }),
        ("invalid markers", |doc| {
            doc["timing"]["markers"]["items"][0]["name"] = "".into();
        }),
        ("invalid tempo view", |doc| {
            doc["tempo_view"]["min"] = 180.into();
        }),
    ];
    for (reason, damage) in cases {
        let mut doc = valid.clone();
        damage(&mut doc);
        assert_eq!(invalid_reason(&doc), reason);
    }
    for (pointer, value) in [
        ("/timing", Value::Null),
        ("/tempo_view", Value::Null),
        ("/timing/tempos/0/extra", json!(1)),
        (
            "/timing/tempos/0/transition",
            json!({ "ramp": { "bend": 0, "end_nano_bpm": null } }),
        ),
    ] {
        let mut doc = valid.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        let target = doc.pointer_mut(parent).unwrap();
        match target {
            Value::Array(items) => items[key.parse::<usize>().unwrap()] = value,
            _ => target[key] = value,
        }
        assert!(
            matches!(open(&doc), Err(StorageError::Syntax(_))),
            "{pointer} was accepted"
        );
    }
}
