use std::sync::Arc;

use foil_project::{
    session::{
        effects::BuiltInEffect,
        live::{RackSlot, Scene, SlotId, SongPreset, TalkPreset, VocalPreset},
        routing::{PluginKey, PluginState},
    },
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition},
};

use super::*;

const RATE: u32 = 48_000;

fn grid() -> BeatGrid {
    let rate = TempoRate::from_bpm(120.).unwrap();
    let tempo = TempoMap::new(
        vec![TempoPoint::new(0, rate, Transition::Hold)],
        vec![MeterChange::new(1, 4, 4).unwrap()],
    )
    .unwrap();
    BeatGrid::new(RATE, &tempo)
}

fn song(inserts: Vec<RackSlot>, scene: Scene) -> VocalPreset {
    VocalPreset::Song(
        SongPreset::new(
            inserts,
            BuiltInEffect::Reverb.unit(),
            BuiltInEffect::Delay.unit(),
            scene.id,
            vec![scene],
        )
        .unwrap(),
    )
}

fn prepare(preset: &VocalPreset, synced: bool, excluded: &[SlotId]) -> VocalRack {
    VocalRack::prepare(
        preset,
        grid(),
        synced,
        Processing::live(RATE, 128, true),
        excluded,
        &Cancellation::default(),
    )
    .unwrap()
}

fn play(rack: &mut VocalRack, input: f32, frames: usize) -> Vec<[f32; 2]> {
    let mut samples = vec![[input; 2]; frames];
    let clock = TransportClock {
        sample: 0,
        timeline: 0,
        rate_hz: RATE,
        moving: false,
        recording: false,
        cycle: None,
    };
    rack.process(clock, &mut samples);
    samples
}

fn peak(samples: &[[f32; 2]]) -> f32 {
    samples
        .iter()
        .flatten()
        .fold(0., |peak, sample| peak.max(sample.abs()))
}

#[test]
fn a_scene_sets_the_voice_and_changes_ramp() {
    let mut scene = Scene::new("a").unwrap();
    scene.mic_db = -6.;
    let preset = song(Vec::new(), scene);
    let mut rack = prepare(&preset, true, &[]);
    let level = 0.5 * 10_f32.powf(-6. / 20.);
    assert!((play(&mut rack, 0.5, 16)[0][0] - level).abs() < 1e-6);

    let mut mix = VocalMix::talk(&preset);
    mix.mic_mute = true;
    rack.set_mix(mix);
    let ramp = play(&mut rack, 0.5, 960);
    assert!(ramp[0][0] > 0.9 * level, "a mute must not click");
    assert_eq!(peak(&ramp[480..]), 0.);
}

#[test]
fn a_talk_rack_plays_its_level_without_reverb_or_delay() {
    let preset = VocalPreset::Talk(TalkPreset::new(Vec::new(), -12.).unwrap());
    let mut rack = prepare(&preset, true, &[]);
    let level = 10_f32.powf(-12. / 20.);
    assert!((play(&mut rack, 1., 8)[0][0] - level).abs() < 1e-6);
    assert_eq!(peak(&play(&mut rack, 0., RATE as usize)), 0.);
}

#[test]
fn reset_and_fx_bypass_silence_the_delay_tail() {
    let mut scene = Scene::new("a").unwrap();
    scene.delay_send_db = 0.;
    let preset = song(Vec::new(), scene);
    // 120 BPM or its own time, the first repeat is within a second.
    for synced in [false, true] {
        let mut rack = prepare(&preset, synced, &[]);
        play(&mut rack, 0.5, 4800);
        assert!(peak(&play(&mut rack, 0., RATE as usize)) > 0.01);

        play(&mut rack, 0.5, 4800);
        rack.reset();
        assert_eq!(peak(&play(&mut rack, 0., RATE as usize)), 0.);

        play(&mut rack, 0.5, 4800);
        let mut mix = VocalMix::talk(&preset);
        mix.fx = false;
        rack.set_mix(mix);
        play(&mut rack, 0., 960);
        assert_eq!(peak(&play(&mut rack, 0., RATE as usize)), 0.);
    }
}

#[test]
fn a_scene_bypasses_an_insert() {
    let gate = RackSlot::built_in(BuiltInEffect::Gate).unwrap();
    let mut scene = Scene::new("a").unwrap();
    scene.bypassed.insert(gate.id);
    let preset = song(vec![gate], scene);
    let mut rack = prepare(&preset, true, &[]);
    // Far below the gate's threshold.
    assert_eq!(play(&mut rack, 0.0001, 4800)[4799], [0.0001; 2]);

    let mut mix = VocalMix::talk(&preset);
    mix.bypass = 0;
    rack.set_mix(mix);
    assert!(peak(&play(&mut rack, 0.0001, 48_000)[47_000..]) < 0.00005);
}

#[test]
fn an_excluded_plugin_is_not_loaded() {
    let key = PluginKey::Clap {
        id: "example.missing".into(),
        version: "1".into(),
        instrument: false,
    };
    let missing = RackSlot {
        id: SlotId::new(),
        plugin: PluginState::new(key, "Missing", Arc::default()),
    };
    let id = missing.id;
    let preset = song(vec![missing], Scene::new("a").unwrap());
    let mut rack = prepare(&preset, true, &[id]);
    assert!(!rack.failed());
    assert_eq!(play(&mut rack, 0.25, 4)[0], [0.25; 2]);
}
