use serde_json::{Value, json};

use super::*;

const GATE: &str = "legacy project contains overlapping audio";

/// Both files on one track, the shorter one in front of the longer one from the same start.
fn overlapped(play_overlaps: bool) -> Value {
    let mut doc = document(&song());
    let track = doc["clips"][0]["track"].clone();
    doc["clips"][1]["track"] = track;
    doc["clips"][1]["layer"] = 1.into();
    doc["tracks"][0]["play_overlaps"] = play_overlaps.into();
    doc
}

/// `count` copies of one clip on one track, each on its own layer.
fn stacked(count: u64, play_overlaps: bool) -> Value {
    let mut doc = overlapped(play_overlaps);
    let clip = doc["clips"][0].clone();
    doc["clips"] = (0..count)
        .map(|layer| {
            let mut clip = clip.clone();
            clip["id"] = (100 + layer).into();
            if layer > 0 {
                clip["layer"] = layer.into();
            }
            clip
        })
        .collect();
    doc["next_clip_id"] = (100 + count).into();
    doc.as_object_mut().unwrap().remove("versions");
    doc
}

fn layers(session: &Session) -> Vec<u64> {
    session.clips().iter().map(|clip| clip.layer()).collect()
}

#[test]
fn tempo_map_overlaps_round_trip_in_songs_and_history() {
    for play_overlaps in [false, true] {
        let doc = overlapped(play_overlaps);
        let mut session = open(&doc).unwrap();
        assert_eq!(session.channels()[0].play_overlaps(), play_overlaps);
        assert_eq!(layers(&session), [0, 1]);
        let written = document(&session);
        assert_eq!(written["clips"], doc["clips"]);
        assert_eq!(written["tracks"], doc["tracks"]);

        let saved = checkpoint(&mut session, "Overlapped");
        let mut reopened = open(&document(&session)).unwrap();
        version(&mut reopened, VersionOp::Restore(saved));
        assert_eq!(reopened.channels()[0].play_overlaps(), play_overlaps);
        assert_eq!(layers(&reopened), [0, 1]);
    }
}

#[test]
fn tempo_map_older_formats_refuse_overlap_keys_anywhere() {
    let plain = document(&song());
    assert!(!plain.to_string().contains("\"play_overlaps\""));
    assert!(!plain.to_string().contains("\"layer\""));

    let mut flag = plain.clone();
    flag["tracks"][0]["play_overlaps"] = false.into();
    let mut layer = plain.clone();
    layer["clips"][0]["layer"] = 1.into();

    let mut session = open(&overlapped(true)).unwrap();
    checkpoint(&mut session, "Overlapped");
    let mut history = document(&session);
    history["clips"] = plain["clips"].clone();
    history["tracks"] = plain["tracks"].clone();

    for mut doc in [flag, layer, history] {
        doc["format_version"] = 25.into();
        assert_eq!(invalid_reason(&doc), GATE);
    }
}

#[test]
fn tempo_map_rejects_unmarked_or_damaged_overlaps() {
    let valid = overlapped(false);
    let mut unmarked = valid.clone();
    unmarked["tracks"][0]
        .as_object_mut()
        .unwrap()
        .remove("play_overlaps");
    assert_eq!(invalid_reason(&unmarked), "clips overlap on a track");
    let mut zero = valid.clone();
    zero["clips"][1]["layer"] = 0.into();
    assert_eq!(invalid_reason(&zero), "invalid clip layer");
    for pointer in ["/tracks/0/play_overlaps", "/clips/1/layer"] {
        let mut null = valid.clone();
        *null.pointer_mut(pointer).unwrap() = json!(null);
        assert!(matches!(open(&null), Err(StorageError::Syntax(_))));
    }

    let mut instruments = Session::empty();
    instrument(&mut instruments, 60);
    let mut marked = document(&instruments);
    marked["tracks"][0]["play_overlaps"] = false.into();
    assert_eq!(invalid_reason(&marked), "invalid audio overlap setting");
}

#[test]
fn tempo_map_limits_only_the_voices_that_sound() {
    let limit = MAX_WAV_VOICES_PER_TRACK as u64;
    open(&stacked(limit, true)).unwrap();
    open(&stacked(limit + 1, false)).unwrap();
    assert_eq!(
        invalid_reason(&stacked(limit + 1, true)),
        "too many overlapping clips"
    );
}
