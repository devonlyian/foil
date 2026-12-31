use std::sync::Arc;

use super::*;

const RATE: u32 = 48_000;

fn seconds(value: f64) -> Time {
    Time::from_ticks((value * TICKS_PER_SECOND as f64).round() as u64)
}

fn media(byte: u8) -> LiveMedia {
    LiveMedia::new(
        MediaDigest([byte; 32]),
        MediaKind::Wav,
        RATE,
        u64::from(RATE) * 10,
        Analysis::default(),
    )
    .unwrap()
}

fn song(name: &str, byte: u8) -> LiveSong {
    LiveSong::new(name, media(byte)).unwrap()
}

fn names(set: &LiveSet) -> Vec<&str> {
    set.songs().iter().map(LiveSong::name).collect()
}

/// A change that is refused or changes nothing leaves the document as it was.
fn assert_untouched(set: &mut LiveSet, change: LiveChange, expected: Result<(), LiveError>) {
    let (revision, songs) = (set.revision(), set.songs().to_vec());
    assert_eq!(set.execute(change), expected);
    assert_eq!(set.revision(), revision);
    assert_eq!(set.songs(), songs);
}

#[test]
fn pitch_follows_shared_analysis_but_keeps_scene_overrides() {
    let mut set = LiveSet::new("Live").unwrap();
    let mut verse = Scene::new("Verse").unwrap();
    verse.pitch.enabled = true;
    verse.pitch.bypass = 1;
    verse.pitch.remove = 4;
    let mut chorus = Scene::new("Chorus").unwrap();
    chorus.pitch = PitchSettings {
        scale: PitchScale::Manual {
            root: 2,
            scale: ScaleKind::Major,
        },
        ..verse.pitch
    };
    let make = |scene| {
        song("A", 1).with_semitones(2).unwrap().with_preset(
            preset(vec![], vec![scene])
                .unwrap()
                .with_pitch(PitchEngine::BuiltIn)
                .unwrap(),
        )
    };
    set.execute(LiveChange::Add(vec![make(verse), make(chorus)]))
        .unwrap();
    let resolve = |s: &LiveSong| {
        s.preset().scenes()[0]
            .pitch
            .resolve(s.media().analysis().key, s.semitones())
    };
    assert_eq!(resolve(&set.songs()[0]), None);
    let manual = resolve(&set.songs()[1]).unwrap();
    assert_eq!(
        (
            manual.root,
            manual.estimated,
            manual.bypass,
            manual.targets & 64
        ),
        (4, false, 16, 0)
    );
    let key = SongKey {
        root: 0,
        mode: KeyMode::Major,
        estimated: true,
    };
    set.execute(LiveChange::SetAnalysis {
        media: MediaDigest([1; 32]),
        analysis: Analysis {
            key: Some(key),
            beats: None,
        },
    })
    .unwrap();
    let auto = resolve(&set.songs()[0]).unwrap();
    assert_eq!(
        (auto.root, auto.estimated, auto.bypass, auto.targets & 16),
        (2, true, 4, 0)
    );
    assert_eq!(resolve(&set.songs()[1]), Some(manual));
    let p = PitchSettings::default();
    assert_eq!(p.resolve(Some(key), -1).unwrap().root, 11);
    assert_eq!(
        p.resolve(Some(SongKey { root: 11, ..key }), 1)
            .unwrap()
            .root,
        0
    );
    assert_eq!(
        PitchSettings {
            scale: PitchScale::Chromatic,
            ..p
        }
        .resolve(None, 0)
        .unwrap()
        .targets,
        4095
    );
    for (include, remove, bypass) in [
        (0, 0x5ad, 0),
        (0, 0xab5, 0),
        (1, 1, 0),
        (0, 2, 2),
        (4096, 0, 0),
    ] {
        assert_eq!(
            PitchSettings {
                include,
                remove,
                bypass,
                ..p
            }
            .validate(),
            Err(LiveError::InvalidScene)
        );
    }
    let changed = set.songs()[0].clone().with_preset(SongPreset::default());
    set.set_read_only(true);
    assert_untouched(
        &mut set,
        LiveChange::ReplaceSong(changed),
        Err(LiveError::ReadOnly),
    );
}

#[test]
fn pitch_slot_has_one_wet_switch_per_scene() {
    let slot = external();
    let id = slot.id;
    let mut off = Scene::new("off").unwrap();
    off.bypassed.insert(id);
    let initial = preset(vec![slot], vec![Scene::new("on").unwrap(), off]).unwrap();
    let engine = PitchEngine::External {
        slot: id,
        bindings: Arc::from([]),
    };
    assert!(initial.clone().with_pitch(engine.clone()).is_err());
    let assigned = initial.switch_pitch(engine).unwrap();
    assert!(assigned.scenes()[0].pitch.enabled);
    assert!(!assigned.scenes()[1].pitch.enabled);
    assert!(assigned.scenes().iter().all(|s| !s.bypassed.contains(&id)));
    assert_eq!(
        assigned.without_slot(id).unwrap().pitch(),
        &PitchEngine::None
    );
    let builtin = assigned.switch_pitch(PitchEngine::BuiltIn).unwrap();
    assert!(
        builtin
            .scenes()
            .iter()
            .all(|s| s.bypassed.contains(&id) && !s.pitch.enabled)
    );
}

#[test]
fn a_set_holds_at_most_256_songs() {
    let mut set = LiveSet::new("Friday").unwrap();
    assert!(set.songs().is_empty());
    let songs: Vec<_> = (0..MAX_SONGS).map(|_| song("A", 1)).collect();
    let mut over = songs.clone();
    over.push(song("B", 2));
    assert_untouched(&mut set, LiveChange::Add(over), Err(LiveError::Limit));
    set.execute(LiveChange::Add(songs)).unwrap();
    assert_eq!(set.songs().len(), MAX_SONGS);
    assert_untouched(
        &mut set,
        LiveChange::Add(vec![song("B", 2)]),
        Err(LiveError::Limit),
    );
}

#[test]
fn songs_with_one_file_share_analysis_and_nothing_else() {
    let mut set = LiveSet::new("Friday").unwrap();
    let first = song("A", 1);
    let second = song("A again", 1).with_semitones(2).unwrap();
    set.execute(LiveChange::Add(vec![first.clone(), second.clone()]))
        .unwrap();
    assert_eq!(set.media().count(), 1);

    let beats = BeatMap::regular(Meter::FourFour, seconds(10.), 120., seconds(0.5)).unwrap();
    let analysis = Analysis {
        key: None,
        beats: Some(beats),
    };
    set.execute(LiveChange::SetAnalysis {
        media: MediaDigest([1; 32]),
        analysis: analysis.clone(),
    })
    .unwrap();
    assert!(
        set.songs()
            .iter()
            .all(|s| *s.media().analysis() == analysis)
    );
    assert_eq!(set.songs()[0].semitones(), 0);
    assert_eq!(set.songs()[1].semitones(), 2);

    // A later copy of the file takes the correction, and a stale edit cannot undo it.
    set.execute(LiveChange::Add(vec![song("A third", 1)]))
        .unwrap();
    assert_eq!(*set.songs()[2].media().analysis(), analysis);
    set.execute(LiveChange::ReplaceSong(first.with_name("Opener").unwrap()))
        .unwrap();
    assert_eq!(*set.songs()[0].media().analysis(), analysis);
    assert_eq!(names(&set), ["Opener", "A again", "A third"]);
}

#[test]
fn refused_changes_leave_the_set_alone() {
    let mut set = LiveSet::new("Friday").unwrap();
    let a = song("A", 1);
    set.execute(LiveChange::Add(vec![a.clone()])).unwrap();

    assert_untouched(
        &mut set,
        LiveChange::Add(vec![song("B", 2), a.clone()]),
        Err(LiveError::DuplicateId),
    );
    let other_file = LiveSong::restore(
        a.id(),
        "A",
        Arc::new(media(2)),
        0,
        None,
        SongPreset::default(),
    )
    .unwrap();
    assert_untouched(
        &mut set,
        LiveChange::ReplaceSong(other_file),
        Err(LiveError::InvalidMedia),
    );
    assert_untouched(
        &mut set,
        LiveChange::Remove(SongId::new()),
        Err(LiveError::UnknownSong),
    );
    assert_untouched(
        &mut set,
        LiveChange::Rename("x".repeat(81)),
        Err(LiveError::InvalidName),
    );
    assert_untouched(&mut set, LiveChange::Rename(" Friday ".into()), Ok(()));
    assert_untouched(&mut set, LiveChange::ReplaceSong(a.clone()), Ok(()));
    assert_untouched(
        &mut set,
        LiveChange::Move {
            song: a.id(),
            before: None,
        },
        Ok(()),
    );
    assert_untouched(
        &mut set,
        LiveChange::SetTalk(a.vocal_preset()),
        Err(LiveError::InvalidPreset),
    );

    set.set_read_only(true);
    assert_untouched(
        &mut set,
        LiveChange::Remove(a.id()),
        Err(LiveError::ReadOnly),
    );
}

#[test]
fn moving_reorders_without_changing_identifiers() {
    let mut set = LiveSet::new("Friday").unwrap();
    let songs = vec![song("A", 1), song("B", 2), song("C", 3)];
    let ids: Vec<_> = songs.iter().map(LiveSong::id).collect();
    set.execute(LiveChange::Add(songs)).unwrap();
    set.execute(LiveChange::Move {
        song: ids[2],
        before: Some(ids[0]),
    })
    .unwrap();
    assert_eq!(names(&set), ["C", "A", "B"]);
    set.execute(LiveChange::Move {
        song: ids[2],
        before: None,
    })
    .unwrap();
    assert_eq!(names(&set), ["A", "B", "C"]);
    assert_eq!(set.song(ids[2]).unwrap().name(), "C");
}

fn preset(inserts: Vec<RackSlot>, scenes: Vec<Scene>) -> Result<SongPreset, LiveError> {
    let base = SongPreset::default();
    let initial = scenes.first().map_or_else(SceneId::new, |scene| scene.id);
    SongPreset::new(
        inserts,
        base.reverb().clone(),
        base.delay().clone(),
        initial,
        scenes,
    )
}

fn external() -> RackSlot {
    RackSlot {
        id: SlotId::new(),
        plugin: PluginState::new(
            PluginKey::Clap {
                id: "example.effect".into(),
                version: "1".into(),
                instrument: false,
            },
            "Effect",
            Arc::default(),
        ),
    }
}

#[test]
fn racks_and_scenes_are_bounded_and_referential() {
    let scene = Scene::new("Verse").unwrap();
    let compressor = || RackSlot::built_in(BuiltInEffect::Compressor).unwrap();
    let inserts: Vec<_> = (0..MAX_EXTERNAL_INSERTS).map(|_| external()).collect();
    assert!(preset(inserts.clone(), vec![scene.clone()]).is_ok());
    let mut six = inserts;
    six.push(external());
    assert_eq!(preset(six, vec![scene.clone()]), Err(LiveError::Limit));
    let nine = (0..=MAX_INSERTS).map(|_| compressor()).collect();
    assert_eq!(preset(nine, vec![scene.clone()]), Err(LiveError::Limit));

    let many = (0..=MAX_SCENES).map(|_| Scene::new("S").unwrap()).collect();
    assert_eq!(preset(Vec::new(), many), Err(LiveError::Limit));
    assert_eq!(preset(Vec::new(), Vec::new()), Err(LiveError::InvalidScene));

    let slot = compressor();
    let mut bypassing = scene.clone();
    bypassing.bypassed.insert(slot.id);
    assert_eq!(
        preset(Vec::new(), vec![bypassing.clone()]),
        Err(LiveError::InvalidScene)
    );
    let kept = preset(vec![slot.clone()], vec![bypassing]).unwrap();
    let removed = kept.without_slot(slot.id).unwrap();
    assert!(removed.inserts().is_empty());
    assert!(removed.scenes()[0].bypassed.is_empty());

    for (mic_db, send_db) in [
        (6.1, -96.),
        (-48.1, -96.),
        (0., 0.1),
        (0., -60.),
        (f32::NAN, -96.),
    ] {
        let mut scene = scene.clone();
        scene.mic_db = mic_db;
        scene.reverb_send_db = send_db;
        assert_eq!(
            preset(Vec::new(), vec![scene]),
            Err(LiveError::InvalidScene)
        );
    }
}

#[test]
fn effects_that_delay_or_cannot_insert_are_refused() {
    let scene = || vec![Scene::new("S").unwrap()];
    let look_ahead = RackSlot {
        id: SlotId::new(),
        plugin: BuiltInEffect::Gate.unit(),
    };
    assert_eq!(
        preset(vec![look_ahead], scene()),
        Err(LiveError::InvalidSlot)
    );
    for effect in [
        BuiltInEffect::Limiter,
        BuiltInEffect::Reverb,
        BuiltInEffect::Delay,
    ] {
        assert_eq!(RackSlot::built_in(effect), Err(LiveError::InvalidSlot));
    }
}

#[test]
fn talk_takes_one_of_each_built_in_insert_and_no_plugin() {
    let all: Vec<_> = [
        BuiltInEffect::Gate,
        BuiltInEffect::Equalizer,
        BuiltInEffect::Compressor,
        BuiltInEffect::DeEsser,
    ]
    .map(|effect| RackSlot::built_in(effect).unwrap())
    .into();
    let talk = TalkPreset::new(all.clone(), -3.).unwrap();
    let mut set = LiveSet::new("Friday").unwrap();
    set.execute(LiveChange::SetTalk(VocalPreset::Talk(talk.clone())))
        .unwrap();
    assert_eq!(*set.talk(), VocalPreset::Talk(talk));
    assert_eq!(set.revision(), 1);

    let twice = vec![
        all[2].clone(),
        RackSlot::built_in(BuiltInEffect::Compressor).unwrap(),
    ];
    assert_eq!(TalkPreset::new(twice, 0.), Err(LiveError::InvalidSlot));
    assert_eq!(
        TalkPreset::new(vec![external()], 0.),
        Err(LiveError::InvalidSlot)
    );
}

#[test]
fn song_settings_stay_inside_the_track() {
    let song = song("A", 1);
    assert!(song.clone().with_semitones(-6).is_ok());
    assert_eq!(
        song.clone().with_semitones(7),
        Err(LiveError::InvalidTranspose)
    );
    assert!(
        song.clone()
            .with_loop(Some(seconds(9.9)..seconds(10.)))
            .is_ok()
    );
    for range in [
        seconds(1.)..seconds(1.05),
        seconds(2.)..seconds(1.),
        seconds(9.)..seconds(10.1),
    ] {
        assert_eq!(
            song.clone().with_loop(Some(range)),
            Err(LiveError::InvalidLoop)
        );
    }
}

#[test]
fn digests_read_only_their_own_text() {
    let digest = MediaDigest([0xab; 32]);
    assert_eq!(digest.to_string().parse(), Ok(digest));
    for text in ["AB".repeat(32), "ab".repeat(31), "../".repeat(22)] {
        assert_eq!(text.parse::<MediaDigest>(), Err(LiveError::InvalidMedia));
    }
}

fn grid() -> BeatMap {
    let beats: Vec<_> = (0..8).map(|beat| seconds(0.5 * f64::from(beat))).collect();
    BeatMap::new(Meter::FourFour, seconds(4.), beats, 2, false).unwrap()
}

#[test]
fn beat_edits_keep_the_downbeat_on_its_beat() {
    let grid = grid();
    let downbeat = grid.beats()[grid.first_downbeat()];
    let on_downbeat = |edited: BeatMap| edited.beats()[edited.first_downbeat()];
    assert_eq!(on_downbeat(grid.insert(seconds(0.25)).unwrap()), downbeat);
    assert_eq!(on_downbeat(grid.remove(0).unwrap()), downbeat);
    assert_eq!(on_downbeat(grid.half().unwrap()), downbeat);
    assert_eq!(on_downbeat(grid.double().unwrap()), downbeat);
    assert_eq!(grid.double().unwrap().beats().len(), 15);
    assert_eq!(grid.remove(2), Err(LiveError::DownbeatRemoval));
    assert!(grid.with_first_downbeat(3).unwrap().downbeat_certain());
    assert_eq!(grid.nudge(1, true).unwrap().beats()[1], seconds(0.51));
}

#[test]
fn beats_stay_ordered_inside_the_track_and_tempo_range() {
    let grid = grid();
    let refused = Err(LiveError::InvalidBeatMap);
    assert_eq!(grid.nudge(0, false), refused);
    assert_eq!(grid.move_beat(1, seconds(1.)), refused);
    assert_eq!(grid.move_beat(7, seconds(4.)), refused);
    // 0.1 s apart is 600 quarter notes per minute.
    assert_eq!(grid.insert(seconds(0.1)), refused);
    // The same eighths are half as many quarter notes, so 0.1 s apart is in range.
    let eighths = BeatMap::new(
        Meter::SixEight,
        seconds(1.),
        vec![seconds(0.), seconds(0.1)],
        0,
        true,
    )
    .unwrap();
    assert_eq!(eighths.with_meter(Meter::FourFour), refused);
}

#[test]
fn a_steady_grid_covers_the_track_around_its_downbeat() {
    let grid = BeatMap::regular(Meter::ThreeFour, seconds(3.), 120., seconds(1.2)).unwrap();
    let expected: Vec<_> = [0.2, 0.7, 1.2, 1.7, 2.2, 2.7].map(seconds).into();
    assert_eq!(grid.beats(), expected);
    assert_eq!(grid.first_downbeat(), 2);
    assert_eq!(
        BeatMap::regular(Meter::FourFour, seconds(3.), 401., seconds(0.)),
        Err(LiveError::InvalidBeatMap)
    );
}

#[test]
fn media_must_fit_the_limits_and_its_beats() {
    let make = |frames, beats| {
        LiveMedia::new(
            MediaDigest([1; 32]),
            MediaKind::Flac,
            RATE,
            frames,
            Analysis { key: None, beats },
        )
    };
    let limit = u64::from(RATE) * MAX_MEDIA_SECONDS;
    assert!(make(limit, None).is_ok());
    assert_eq!(make(limit + 1, None), Err(LiveError::InvalidMedia));
    assert_eq!(make(0, None), Err(LiveError::InvalidMedia));
    assert_eq!(
        make(u64::from(RATE), Some(grid())),
        Err(LiveError::InvalidBeatMap)
    );
    let key = SongKey {
        root: 11,
        mode: KeyMode::Minor,
        estimated: true,
    };
    assert_eq!(key.transposed(2).root, 1);
    assert_eq!(key.transposed(-12).root, 11);
}
