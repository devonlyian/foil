use serde_json::{Value, json};

use super::*;
use crate::session::automation::{AutomationEdit, AutomationOp};
use crate::session::effects::BuiltInEffect;
use crate::session::routing::Vst3Class;

const GATE: &str = "legacy project contains groups or sidechains";

fn add_group(session: &mut Session, name: &str, members: &[ChannelId]) -> ChannelId {
    apply_route(
        session,
        RoutingOp::AddGroup {
            name: name.into(),
            members: members.to_vec(),
        },
    );
    session
        .channels()
        .iter()
        .find(|channel| channel.name() == name)
        .unwrap()
        .id()
}

fn add_return(session: &mut Session) -> ChannelId {
    apply_route(
        session,
        RoutingOp::AddReturn {
            source: None,
            unit: BuiltInEffect::Limiter.unit(),
        },
    );
    session.channels()[session.channels().len() - 2].id()
}

fn connect(session: &mut Session, source: ChannelId, target: ChannelId) {
    apply_route(session, RoutingOp::Connect { source, target });
}

fn set_output(session: &mut Session, channel: ChannelId, output: ChannelId) {
    apply_route(session, RoutingOp::SetOutput { channel, output });
}

fn insert(session: &mut Session, channel: ChannelId, unit: PluginState) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    apply_route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit,
        },
    );
    session.channel(channel).unwrap().inserts()[index]
}

/// One plug-in of each external format.
fn plug_ins() -> [PluginState; 3] {
    let component = AuKey::new(
        u32::from_be_bytes(*b"aufx"),
        u32::from_be_bytes(*b"dely"),
        u32::from_be_bytes(*b"appl"),
    );
    [
        PluginKey::AudioUnit {
            component,
            version: 1,
        },
        PluginKey::Clap {
            id: "org.foil.duck".into(),
            version: "1.0".into(),
            instrument: false,
        },
        PluginKey::Vst3 {
            class: Vst3Class::new([7; 16]),
            version: "1.0".into(),
            instrument: false,
        },
    ]
    .map(|key| PluginState::new(key, "Duck", Arc::from([1])))
}

fn draw(session: &mut Session, param: Param, value: f32) {
    let op = AutomationOp::Insert(AutomationPoint::new(960, value, Interpolation::Linear));
    let edit = AutomationEdit::new(session, param, op);
    session.execute(Command::Automation(edit)).unwrap();
}

/// Two tracks in "Drums", which sends to a return, and a second return that plays into Drums.
/// Drums plays into "Band" and has curves on its fader and its EQ. The EQ and each kind of
/// plug-in on Master listen to another channel.
fn song() -> (Session, [ChannelId; 2]) {
    let mut session = Session::empty();
    for _ in 0..3 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let [a, b, key] = [0, 1, 2].map(|ix| session.channels()[ix].id());
    let room = add_return(&mut session);
    let echo = add_return(&mut session);
    let drums = add_group(&mut session, "Drums", &[a, b]);
    let band = add_group(&mut session, "Band", &[drums]);
    set_output(&mut session, room, drums);
    connect(&mut session, drums, echo);
    let equalizer = BuiltInEffect::Equalizer.unit().with_sidechain(Some(key));
    let eq = insert(&mut session, drums, equalizer);
    for unit in plug_ins() {
        insert(
            &mut session,
            ChannelId::Master,
            unit.with_sidechain(Some(key)),
        );
    }
    let compressor = BuiltInEffect::Compressor.unit().with_sidechain(Some(band));
    insert(&mut session, ChannelId::Master, compressor);
    let DeviceId::Plugin(device) = eq else {
        panic!("a plug-in device")
    };
    let output = BuiltInEffect::Equalizer.parameter(0).unwrap();
    let op = AutomationOp::Insert(AutomationPoint::new(960, 0.25, Interpolation::Linear));
    let param = Param::Plugin { device, address: 0 };
    let description = Arc::new(output.description().unwrap());
    let edit = AutomationEdit::plugin(&session, param, description, op);
    session.execute(Command::Automation(edit)).unwrap();
    draw(&mut session, Param::Gain(drums), -6.);
    draw(&mut session, Param::Pan(band), 40.);
    session
        .execute(Command::Set(Param::Send(drums, echo), -12.))
        .unwrap();
    session.execute(Command::Mute(band)).unwrap();
    // Opens one track, one group and one return in the muted group.
    for open in [a, room, drums] {
        session.execute(Command::Mute(open)).unwrap();
        assert!(!session.silenced(open));
    }
    for switched in [key, band, room] {
        let safe = session.solo_safe(switched);
        session.execute(Command::SoloSafe(switched)).unwrap();
        assert_ne!(session.solo_safe(switched), safe);
    }
    session.execute(Command::Solo(echo)).unwrap();
    session.execute(Command::Solo(drums)).unwrap();
    assert!(session.solo(echo) && session.solo(drums));
    session.execute(Command::Bypass(drums, eq)).unwrap();
    (session, [drums, band])
}

#[test]
fn groups_outputs_and_sidechains_round_trip_in_songs_checkpoints_and_recovery() {
    let (mut session, [drums, _]) = song();
    let base = checkpoint(&mut session, "Grouped");
    let original = session.song_snapshot();
    apply_route(&mut session, RoutingOp::RemoveGroup(drums));
    let without_group = session.song_snapshot();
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
        assert!(without_group.matches(&opened));
        version(&mut opened, VersionOp::Restore(base));
        assert!(original.matches(&opened));
    }
}

#[test]
fn a_v11_song_keeps_its_exact_records() {
    let (mut session, ..) = restore_fx_song();
    checkpoint(&mut session, "Original");
    let mut legacy = document(&session);
    legacy["format_version"] = 11.into();
    let text = legacy.to_string();
    for key in [
        "\"groups\"",
        "\"group_sends\"",
        "\"output\"",
        "\"sidechain\"",
    ] {
        assert!(!text.contains(key));
    }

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
    let backup = fs::read(folder.path().join("song.foil.v11.bak")).unwrap();
    assert_eq!(backup, bytes);
    let upgraded: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(upgraded["format_version"], FORMAT_VERSION);
    // The same checkpoint digests name the same records.
    for key in ["fx", "tracks", "versions"] {
        assert_eq!(upgraded[key], legacy[key]);
    }
}

#[test]
fn older_formats_cannot_contain_groups_or_sidechains() {
    let (mut grouped, [drums, band]) = song();
    let mut keyed = Session::empty();
    for _ in 0..2 {
        keyed.execute(Command::AddAudioTrack).unwrap();
    }
    let [track, key] = [0, 1].map(|ix| keyed.channels()[ix].id());
    let unit = BuiltInEffect::Compressor.unit().with_sidechain(Some(key));
    let device = insert(&mut keyed, track, unit);

    let mut documents = Vec::new();
    for session in [&grouped, &keyed] {
        let mut working = document(session);
        working.as_object_mut().unwrap().remove("versions");
        documents.push(working);
    }
    // The same data kept only by history.
    checkpoint(&mut grouped, "Grouped");
    for group in [drums, band] {
        apply_route(&mut grouped, RoutingOp::RemoveGroup(group));
    }
    for device in grouped
        .channel(ChannelId::Master)
        .unwrap()
        .inserts()
        .to_vec()
    {
        let channel = ChannelId::Master;
        apply_route(&mut grouped, RoutingOp::Remove { channel, device });
    }
    checkpoint(&mut keyed, "Keyed");
    apply_route(
        &mut keyed,
        RoutingOp::Remove {
            channel: track,
            device,
        },
    );
    documents.extend([document(&grouped), document(&keyed)]);

    for mut doc in documents {
        assert!(open(&doc).is_ok());
        doc["format_version"] = 11.into();
        assert_eq!(invalid_reason(&doc), GATE);
    }
}

#[test]
fn group_wire_refuses_bad_outputs_cycles_and_links() {
    let mut session = Session::empty();
    for _ in 0..2 {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    let [track, key] = [0, 1].map(|ix| session.channels()[ix].id());
    let unit = BuiltInEffect::Compressor.unit().with_sidechain(Some(key));
    insert(&mut session, track, unit);
    let room = add_return(&mut session);
    let inner = add_group(&mut session, "Inner", &[track]);
    add_group(&mut session, "Outer", &[inner]);
    connect(&mut session, inner, room);
    let mut doc = document(&session);
    doc.as_object_mut().unwrap().remove("versions");
    assert!(open(&doc).is_ok());

    let inner_id = doc["fx"]["groups"][0]["id"].clone();
    let link = "invalid or duplicate send link";
    for (path, key, value, reason) in [
        (
            "/tracks/0",
            "output",
            json!(Uuid::new_v4()),
            "invalid channel output",
        ),
        (
            "/fx/returns/0",
            "output",
            json!(Uuid::new_v4()),
            "invalid channel output",
        ),
        ("/fx/groups/1", "output", inner_id.clone(), "routing cycle"),
        ("/fx/returns/0", "output", inner_id.clone(), "routing cycle"),
        (
            "/fx/inserts/0",
            "sidechain",
            json!("master"),
            "invalid sidechain",
        ),
        (
            "/fx/inserts/0",
            "sidechain",
            json!({ "track": 0 }),
            "invalid sidechain",
        ),
        (
            "/fx/inserts/0",
            "sidechain",
            json!({ "group": inner_id }),
            "routing cycle",
        ),
        (
            "/fx/inserts/1",
            "sidechain",
            json!({ "track": 0 }),
            "invalid built-in effect",
        ),
        ("/fx/group_sends/0", "target", json!(Uuid::new_v4()), link),
        ("/fx/group_sends/0", "source", json!(Uuid::new_v4()), link),
        (
            "/fx/groups/0",
            "gain_db",
            json!(7.0),
            "mixer value out of range",
        ),
        ("/fx/groups/0", "name", json!(""), "invalid group"),
    ] {
        let mut damaged = doc.clone();
        damaged.pointer_mut(path).unwrap()[key] = value;
        assert_eq!(invalid_reason(&damaged), reason, "{path}/{key}");
    }
    // A source that is gone only leaves the effect silent.
    doc["fx"]["inserts"][0]["sidechain"] = json!({ "track": 999 });
    assert!(open(&doc).is_ok());
}
