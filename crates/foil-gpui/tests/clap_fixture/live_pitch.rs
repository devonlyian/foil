//! External pitch correction through CLAP parameters, judged by what the rig plays.
//!
//! The gain fixture multiplies its input by gain times trim. Binding the key to the gain and the
//! scale to the trim makes every combination a level of its own.

use foil_audio::{
    live::{
        LiveAudioError, LiveCommand, LiveMix, PitchStatus, PreparedSong, VocalError,
        pitch_parameters,
    },
    plugin,
};
use foil_dsp::dynamics::Limiter;
use foil_project::{
    session::{
        live::{
            Analysis, KeyMode, LiveMedia, LiveSong, MediaDigest, MediaKind, PitchBinding,
            PitchControl, PitchEngine, PitchScale, RackSlot, ScaleKind, Scene, SlotId, SongKey,
            SongPreset,
        },
        routing::PluginState,
    },
    time::Time,
};

use super::{
    GAIN, GAIN_LATENCY, GAIN_TRIM, GAIN_VALUE, SIDECHAIN, config, gain_state, key,
    live_rig::{QUANTUM, RATE, Rig, SECOND, SWING, VOICE, close, delay_of, voice_at},
    setup,
};

/// Blocks in which a change passes through the host and finishes its ramp.
const SETTLE: usize = 40;
/// The saved gain of the plug-in under test. Heard by mistake, it is louder than the dry voice,
/// which nothing that the bindings send is.
const SAVED: f64 = 1.9;
/// The trim at which the gain fixture's host process dies.
const CRASH_TRIM: f64 = 1.625;
/// Gain for each root, C to B.
const ROOTS: [f64; 12] = [
    0.1, 0.13, 0.17, 0.21, 0.23, 0.29, 0.31, 0.37, 0.41, 0.43, 0.47, 0.53,
];
/// Trim for major, natural, harmonic and melodic minor, and chromatic.
const SCALES: [f64; 5] = [1.0, 0.5, 0.75, 1.25, 1.75];

const FOLLOW: PitchScale = PitchScale::FollowSong;
const D_MINOR: PitchScale = PitchScale::Manual {
    root: 2,
    scale: ScaleKind::NaturalMinor,
};
const D_MAJOR: PitchScale = PitchScale::Manual {
    root: 2,
    scale: ScaleKind::Major,
};
const C_MAJOR: SongKey = SongKey {
    root: 0,
    mode: KeyMode::Major,
    estimated: true,
};

/// What the voice sounds like with the plug-in set to `root` and `scale`.
fn level(root: usize, scale: usize) -> f32 {
    VOICE * (ROOTS[root] * SCALES[scale]) as f32
}

fn gain_plugin(gain: f64, latency: f64) -> PluginState {
    PluginState::new(key(GAIN, "1.2.3"), "Gain", gain_state(gain, latency))
}

fn binding(control: PitchControl, address: u64, values: &[f64]) -> PitchBinding {
    let values = values.iter().copied().map(Some).collect();
    PitchBinding::new(control, address, 0., 2., None, values).unwrap()
}

fn key_bindings(scales: [f64; 5]) -> Vec<PitchBinding> {
    vec![
        binding(PitchControl::Root, GAIN_VALUE, &ROOTS),
        binding(PitchControl::Scale, GAIN_TRIM, &scales),
    ]
}

fn scene(name: &str, scale: PitchScale, enabled: bool) -> Scene {
    let mut scene = Scene::new(name).unwrap();
    scene.pitch.scale = scale;
    scene.pitch.enabled = enabled;
    scene
}

fn slots(inserts: Vec<PluginState>) -> Vec<RackSlot> {
    inserts
        .into_iter()
        .map(|plugin| RackSlot {
            id: SlotId::new(),
            plugin,
        })
        .collect()
}

/// A song in `key_of`, moved by `semitones`, whose first scene is the initial one.
fn song(
    inserts: Vec<RackSlot>,
    scenes: Vec<Scene>,
    engine: PitchEngine,
    key_of: Option<SongKey>,
    semitones: i8,
) -> LiveSong {
    let media = LiveMedia::new(
        MediaDigest([1; 32]),
        MediaKind::Wav,
        RATE,
        u64::from(RATE),
        Analysis {
            key: key_of,
            beats: None,
        },
    )
    .unwrap();
    let plain = SongPreset::default();
    let preset = SongPreset::new(
        inserts,
        plain.reverb().clone(),
        plain.delay().clone(),
        scenes[0].id,
        scenes,
    )
    .unwrap()
    .with_pitch(engine)
    .unwrap();
    LiveSong::new("A", media)
        .unwrap()
        .with_semitones(semitones)
        .unwrap()
        .with_preset(preset)
}

/// A song whose one gain insert is driven by `bindings`, in C major.
fn mapped(plugin: PluginState, bindings: Vec<PitchBinding>, scenes: Vec<Scene>) -> LiveSong {
    let inserts = slots(vec![plugin]);
    let engine = PitchEngine::External {
        slot: inserts[0].id,
        bindings: bindings.into(),
    };
    song(inserts, scenes, engine, Some(C_MAJOR), 0)
}

fn mix(song: &LiveSong, index: usize) -> LiveCommand {
    let preset = song.preset();
    LiveCommand::Mix(LiveMix::scene(1, preset, &preset.scenes()[index]))
}

/// Plays until a change has arrived, then checks every sample.
fn settles(rig: &mut Rig, level: f32) {
    rig.level(SETTLE);
    rig.assert_holds(SETTLE, level);
}

/// A rig that has settled on `level` without ever having been louder than the dry voice, so that
/// the settings the plug-in was saved with were never heard.
fn start(song: &LiveSong, level: f32) -> Rig {
    let mut rig = Rig::new(song);
    rig.assert_at_most(SECOND, VOICE);
    rig.assert_holds(SETTLE, level);
    rig
}

/// A change of values in a running plug-in: the old level up to some sample, then the new one.
fn steps(rig: &mut Rig, from: f32, to: f32) {
    let mut arrived = false;
    for block in 0..SETTLE {
        for sample in rig.callback() {
            arrived |= close(sample, to);
            let expected = if arrived { to } else { from };
            assert!(
                close(sample, expected),
                "block {block}: {sample} between {from} and {to}"
            );
        }
    }
    rig.assert_holds(SETTLE, to);
}

/// A wet switch: one ramp from `from` to `to`, with nothing outside them and no turning back.
fn ramps(rig: &mut Rig, from: f32, to: f32) {
    let mut last = from;
    for block in 0..SETTLE {
        for sample in rig.callback() {
            let (low, high) = (last.min(to), last.max(to));
            assert!(
                (low - 2e-5..=high + 2e-5).contains(&sample),
                "block {block}: {sample} after {last} on the way to {to}"
            );
            last = sample;
        }
    }
    rig.assert_holds(SETTLE, to);
}

fn prepare(song: &LiveSong, quantum: usize) -> Result<PreparedSong, LiveAudioError> {
    PreparedSong::prepare(
        song,
        1,
        RATE,
        quantum,
        true,
        &[],
        &plugin::Cancellation::default(),
    )
}

#[test]
fn live_pitch_parameters_are_only_those_that_can_be_driven() {
    setup();
    let saved = gain_plugin(SAVED, 0.);
    let cancel = plugin::Cancellation::default();
    let parameters = pitch_parameters(&saved, config(false), &cancel).unwrap();
    let listed: Vec<_> = parameters
        .iter()
        .map(|parameter| {
            (
                parameter.address,
                parameter.minimum,
                parameter.maximum,
                parameter.step,
                parameter.value,
            )
        })
        .collect();
    // The latency parameter may not be automated.
    assert_eq!(
        listed,
        [
            (GAIN_VALUE, 0., 2., None, Some(SAVED)),
            (GAIN_TRIM, 0., 2., None, Some(1.)),
        ]
    );

    let none = PluginState::new(
        key(SIDECHAIN, "1.2.3"),
        "Sidechain",
        std::sync::Arc::from([]),
    );
    assert!(
        pitch_parameters(&none, config(false), &cancel)
            .unwrap()
            .is_empty()
    );
    let older = PluginState::new(key(GAIN, "0.9.0"), "Gain", saved.state().clone());
    assert!(pitch_parameters(&older, config(false), &cancel).is_err());
    cancel.cancel();
    assert!(matches!(
        pitch_parameters(&saved, config(false), &cancel),
        Err(LiveAudioError::Cancelled)
    ));
}

#[test]
fn live_pitch_bindings_send_the_sounding_key_of_each_scene() {
    setup();
    let scenes = vec![
        scene("Follow", FOLLOW, true),
        scene("Minor", D_MINOR, true),
        scene("Chromatic", PitchScale::Chromatic, true),
    ];
    let plugin = gain_plugin(SAVED, 0.);
    // Semitones, then the root and scale heard in each scene.
    for (semitones, heard) in [
        (0, [(0, 0), (2, 1), (0, 4)]),
        (2, [(2, 0), (4, 1), (2, 4)]),
        (-1, [(11, 0), (1, 1), (11, 4)]),
    ] {
        let inserts = slots(vec![plugin.clone()]);
        let engine = PitchEngine::External {
            slot: inserts[0].id,
            bindings: key_bindings(SCALES).into(),
        };
        let song = song(inserts, scenes.clone(), engine, Some(C_MAJOR), semitones);
        let [follow, minor, chromatic] = heard.map(|(root, scale)| level(root, scale));
        let mut rig = start(&song, follow);
        assert_eq!(rig.status().pitch, PitchStatus::ExternalMapped);
        rig.submit(mix(&song, 1));
        steps(&mut rig, follow, minor);
        rig.submit(mix(&song, 2));
        steps(&mut rig, minor, chromatic);
        rig.submit(mix(&song, 0));
        steps(&mut rig, chromatic, follow);
        rig.assert_healthy(&song);
    }
}

#[test]
fn live_pitch_without_bindings_plays_the_saved_settings() {
    setup();
    let song = mapped(
        gain_plugin(SAVED, 0.),
        Vec::new(),
        vec![scene("On", D_MINOR, true), scene("Off", D_MINOR, false)],
    );
    let saved = VOICE * SAVED as f32;
    let mut rig = Rig::new(&song);
    rig.level(SECOND);
    rig.assert_holds(SETTLE, saved);
    assert_eq!(rig.status().pitch, PitchStatus::ExternalManual);
    rig.submit(mix(&song, 1));
    ramps(&mut rig, saved, VOICE);
    assert_eq!(rig.status().pitch, PitchStatus::Bypassed);
}

/// Turning correction on waits for the plug-in's answer to the new settings, with and without a
/// delay of its own.
#[test]
fn live_pitch_reenabled_never_plays_settings_of_before() {
    setup();
    // Two blocks through the host, the reported delay and the limiter.
    for (latency, total) in [(0., 363), (480., 843)] {
        let song = mapped(
            gain_plugin(SAVED, latency),
            key_bindings(SCALES),
            vec![
                scene("C", FOLLOW, true),
                scene("Off", FOLLOW, false),
                scene("D", D_MAJOR, true),
            ],
        );
        let (old, new) = (level(0, 0), level(2, 0));
        let mut rig = start(&song, old);
        assert_eq!(rig.status().latency_frames, total);
        rig.submit(mix(&song, 1));
        ramps(&mut rig, old, VOICE);
        assert_eq!(rig.status().pitch, PitchStatus::Bypassed);
        // `old` lies beyond `new`, so a sample of it falls outside the ramp.
        rig.submit(mix(&song, 2));
        ramps(&mut rig, VOICE, new);
        assert_eq!(rig.status().pitch, PitchStatus::ExternalMapped);
        rig.assert_healthy(&song);
    }
}

#[test]
fn live_pitch_scenes_switched_in_quick_succession_end_on_the_last() {
    setup();
    let song = mapped(
        gain_plugin(SAVED, 0.),
        key_bindings(SCALES),
        vec![scene("C", FOLLOW, true), scene("D", D_MAJOR, true)],
    );
    let (first, second) = (level(0, 0), level(2, 0));
    let mut rig = start(&song, first);
    let mut heard = Vec::new();
    for index in [1, 0, 1, 0] {
        rig.submit(mix(&song, index));
        heard.extend(rig.callback());
    }
    for _ in 0..SETTLE {
        heard.extend(rig.callback());
    }
    for sample in heard {
        assert!(close(sample, first) || close(sample, second), "{sample}");
    }
    rig.assert_holds(SETTLE, first);
    rig.assert_healthy(&song);
}

#[test]
fn live_pitch_without_a_key_bypasses_the_slot_until_the_scene_names_one() {
    setup();
    let inserts = slots(vec![gain_plugin(SAVED, 0.)]);
    let engine = PitchEngine::External {
        slot: inserts[0].id,
        bindings: key_bindings(SCALES).into(),
    };
    let scenes = vec![
        scene("Follow", FOLLOW, true),
        scene("Chromatic", PitchScale::Chromatic, true),
    ];
    let song = song(inserts, scenes, engine, None, 0);
    let chromatic = level(0, 4);
    let mut rig = Rig::new(&song);
    rig.assert_at_most(SECOND, VOICE);
    rig.assert_holds(SETTLE, VOICE);
    assert_eq!(rig.status().pitch, PitchStatus::NoKey);
    rig.submit(mix(&song, 1));
    ramps(&mut rig, VOICE, chromatic);
    assert_eq!(rig.status().pitch, PitchStatus::ExternalMapped);
    rig.submit(mix(&song, 0));
    ramps(&mut rig, chromatic, VOICE);
    assert_eq!(rig.status().pitch, PitchStatus::NoKey);
    rig.assert_healthy(&song);
}

#[test]
fn live_pitch_scene_changed_under_talk_is_what_returns() {
    setup();
    let song = mapped(
        gain_plugin(SAVED, 0.),
        key_bindings(SCALES),
        vec![scene("C", FOLLOW, true), scene("D", D_MAJOR, true)],
    );
    let (old, new) = (level(0, 0), level(2, 0));
    let mut rig = start(&song, old);
    rig.handle.set_talk(true);
    rig.assert_at_most(SETTLE, VOICE);
    rig.assert_holds(SECOND, VOICE);
    rig.submit(mix(&song, 1));
    rig.assert_holds(SECOND, VOICE);
    assert_eq!(rig.status().pitch, PitchStatus::Bypassed);
    rig.handle.set_talk(false);
    for block in 0..SECOND {
        for sample in rig.callback() {
            assert!(
                (new - 1e-4..=VOICE + 1e-4).contains(&sample),
                "block {block}: {sample}"
            );
        }
    }
    rig.assert_holds(SETTLE, new);
    rig.assert_healthy(&song);
}

/// A loop whose length is no multiple of a block makes the host process some blocks in two parts.
#[test]
fn live_pitch_values_hold_across_loop_slices() {
    setup();
    let song = mapped(
        gain_plugin(SAVED, 0.),
        key_bindings(SCALES),
        vec![scene("C", FOLLOW, true), scene("D", D_MAJOR, true)],
    );
    let (first, second) = (level(0, 0), level(2, 0));
    let mut rig = start(&song, first);
    rig.attach(&song, 1, 0.);
    let end = Time::from_frames(4_837, RATE).unwrap();
    rig.submit(LiveCommand::Loop(Some(Time::from_ticks(0)..end)));
    rig.submit(LiveCommand::Play);
    rig.level(SETTLE);
    rig.assert_holds(SECOND, first);
    assert!(rig.status().loop_frames.is_some());
    rig.submit(mix(&song, 1));
    steps(&mut rig, first, second);
    rig.assert_holds(SECOND, second);
    rig.assert_healthy(&song);
}

/// While the host is stalled the request queue fills up, so the change of scene cannot be handed
/// over with the block it was made in.
#[test]
fn live_pitch_values_reach_a_host_that_stalled() {
    setup();
    let song = mapped(
        gain_plugin(SAVED, 0.),
        key_bindings(SCALES),
        vec![scene("C", FOLLOW, true), scene("D", D_MAJOR, true)],
    );
    let (old, new) = (level(0, 0), level(2, 0));
    let mut rig = start(&song, old);
    let mut heard = Vec::new();
    rig.stalled = true;
    for block in 0..5 {
        if block == 4 {
            rig.submit(mix(&song, 1));
        }
        heard.extend(rig.callback());
    }
    rig.stalled = false;
    for _ in 0..SETTLE {
        heard.extend(rig.callback());
    }
    // A missing answer is silence, never the dry voice.
    for sample in heard {
        assert!(
            close(sample, 0.) || close(sample, old) || close(sample, new),
            "{sample}"
        );
    }
    rig.assert_holds(SETTLE, new);
    let status = rig.status();
    assert!(!status.vocal_failed);
    assert!(status.slots[0].1.dropouts > 0);
}

#[test]
fn live_pitch_host_that_dies_silences_the_voice_but_not_talk() {
    setup();
    let mut scales = SCALES;
    scales[4] = CRASH_TRIM;
    let song = mapped(
        gain_plugin(SAVED, 0.),
        key_bindings(scales),
        vec![
            scene("Follow", FOLLOW, true),
            scene("Chromatic", PitchScale::Chromatic, true),
        ],
    );
    let mut rig = start(&song, level(0, 0));
    rig.submit(mix(&song, 1));
    rig.assert_at_most(SETTLE, level(0, 0));
    rig.assert_holds(SECOND, 0.);
    let status = rig.status();
    assert!(status.vocal_failed);
    assert_eq!(status.pitch, PitchStatus::Unavailable);
    rig.handle.set_talk(true);
    settles(&mut rig, VOICE);
}

#[test]
fn live_pitch_bindings_the_plugin_cannot_carry_out_refuse_preparation() {
    setup();
    let scenes = vec![scene("A", FOLLOW, true)];
    let plugin = gain_plugin(1., 0.);
    let amount = |address, maximum: f64, step| {
        let values = vec![Some(0.), Some(1.)];
        PitchBinding::new(PitchControl::Amount, address, 0., maximum, step, values).unwrap()
    };
    let other = |id: &str, version: &str| {
        PluginState::new(key(id, version), "Gain", plugin.state().clone())
    };
    let refused = [
        ("unknown address", plugin.clone(), amount(99, 2., None)),
        (
            "not automatable",
            plugin.clone(),
            amount(GAIN_LATENCY, 2., None),
        ),
        ("other range", plugin.clone(), amount(GAIN_VALUE, 1., None)),
        (
            "other step",
            plugin.clone(),
            amount(GAIN_VALUE, 2., Some(0.5)),
        ),
        (
            "other version",
            other(GAIN, "0.9.0"),
            amount(GAIN_VALUE, 2., None),
        ),
        (
            "replaced plug-in",
            PluginState::new(key(SIDECHAIN, "1.2.3"), "Gain", std::sync::Arc::from([])),
            amount(GAIN_VALUE, 2., None),
        ),
    ];
    for (case, plugin, binding) in refused {
        let song = mapped(plugin, vec![binding], scenes.clone());
        let slot = song.preset().inserts()[0].id;
        let Err(LiveAudioError::Vocal(VocalError::Slot {
            slot: named,
            name,
            reason,
            ..
        })) = prepare(&song, QUANTUM)
        else {
            panic!("{case} was prepared")
        };
        assert_eq!((named, &*name), (slot, "Gain"), "{case}: {reason}");
        if case == "unknown address" {
            assert!(reason.contains("99"), "{reason}");
        }
    }

    // Going back to the plug-in's own settings recovers the song.
    let manual = mapped(plugin.clone(), Vec::new(), scenes.clone());
    prepare(&manual, QUANTUM).unwrap();

    let inserts = slots(vec![plugin.clone()]);
    let twice = PitchEngine::External {
        slot: inserts[0].id,
        bindings: vec![
            binding(PitchControl::Amount, GAIN_VALUE, &[0., 1.]),
            binding(PitchControl::Flex, GAIN_VALUE, &[0., 1.]),
        ]
        .into(),
    };
    let preset = song(inserts, scenes.clone(), PitchEngine::None, None, 0);
    assert!(preset.preset().clone().with_pitch(twice).is_err());

    let cancel = plugin::Cancellation::default();
    cancel.cancel();
    let song = mapped(plugin, key_bindings(SCALES), scenes);
    assert!(matches!(
        PreparedSong::prepare(&song, 1, RATE, QUANTUM, true, &[], &cancel),
        Err(LiveAudioError::Cancelled | LiveAudioError::Vocal(VocalError::Cancelled))
    ));
}

/// Built-in correction and the limiter take 875 of the 1,440 frames in 30 ms, and each CLAP
/// insert two blocks more.
#[test]
fn live_pitch_built_in_delay_counts_against_the_budget_of_clap_inserts() {
    setup();
    let plugin = gain_plugin(1., 0.);
    let with_built_in = |count: usize| {
        let inserts = slots(vec![plugin.clone(); count]);
        song(
            inserts,
            vec![scene("A", FOLLOW, false)],
            PitchEngine::BuiltIn,
            Some(C_MAJOR),
            0,
        )
    };
    let limiter = Limiter::new(RATE).latency();
    let two = prepare(&with_built_in(2), 128).unwrap();
    assert_eq!(two.latency_frames() + limiter, 1_387);
    for (count, quantum, total) in [(3, 128, 1_643), (5, 64, 1_515)] {
        let song = with_built_in(count);
        let Err(LiveAudioError::Vocal(VocalError::Budget {
            frames,
            limit,
            pitch,
            slots,
        })) = prepare(&song, quantum)
        else {
            panic!("{count} inserts at {quantum} frames were prepared")
        };
        assert_eq!((frames, limit, pitch), (total, 1_440, 768));
        let inserts: Vec<_> = song.preset().inserts().iter().map(|slot| slot.id).collect();
        assert_eq!(slots.iter().map(|(id, _)| *id).collect::<Vec<_>>(), inserts);
    }
    let five = prepare(&with_built_in(5), 32).unwrap();
    assert_eq!(five.latency_frames() + limiter, 1_195);
}

/// A mapped slot costs what an ordinary insert does: 53 reported frames still fit beside five
/// hosts and 54 do not.
#[test]
fn live_pitch_mapped_slot_adds_no_delay_of_its_own() {
    setup();
    let five = |latency: [f64; 5]| {
        let inserts = slots(latency.map(|latency| gain_plugin(1., latency)).into());
        let engine = PitchEngine::External {
            slot: inserts[0].id,
            bindings: key_bindings(SCALES).into(),
        };
        let scenes = vec![scene("A", FOLLOW, true)];
        prepare(&song(inserts, scenes, engine, Some(C_MAJOR), 0), QUANTUM)
    };
    let limiter = Limiter::new(RATE).latency();
    let within = five([11., 11., 11., 11., 9.]).unwrap();
    assert_eq!(within.latency_frames() + limiter, 1_440);
    assert!(matches!(
        five([11., 11., 11., 11., 10.]),
        Err(LiveAudioError::Vocal(VocalError::Budget {
            frames: 1_441,
            limit: 1_440,
            pitch: 0,
            ..
        }))
    ));
}

/// With correction off, built-in pitch correction and two CLAP inserts play the voice unchanged,
/// exactly its 768 frames later than the inserts alone.
#[test]
fn live_pitch_built_in_delays_the_voice_before_clap_inserts() {
    setup();
    let delay = |engine| {
        let inserts = slots(vec![gain_plugin(0.5, 0.); 2]);
        let scenes = vec![scene("A", FOLLOW, false)];
        let song = song(inserts, scenes, engine, Some(C_MAJOR), 0);
        let mut rig = Rig::new(&song);
        rig.swing = SWING;
        rig.level(SECOND);
        rig.assert_healthy(&song);
        let latency = rig.status().latency_frames;
        let first = rig.frame();
        let output = rig.callback();
        let delay = delay_of(&output, first, latency, |frame| {
            voice_at(VOICE, SWING, frame) * 0.25
        });
        (latency, delay)
    };
    let (plain_latency, plain) = delay(PitchEngine::None);
    let (tuned_latency, tuned) = delay(PitchEngine::BuiltIn);
    assert_eq!((plain_latency, tuned_latency), (619, 1_387));
    assert_eq!(tuned - plain, 768);
}
