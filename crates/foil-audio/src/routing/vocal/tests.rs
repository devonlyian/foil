use std::sync::Arc;

use foil_project::{
    session::{
        effects::BuiltInEffect,
        live::{
            KeyMode, PitchBinding, PitchControl, PitchEngine, PitchScale, PitchSettings, RackSlot,
            Scene, SlotId, SongKey, SongPreset, TalkPreset, VocalPreset,
        },
        routing::{PluginKey, PluginState},
    },
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition},
};

use super::*;
use crate::plugin::ParameterInfo;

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
        Tuning::default(),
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

/// A song with built-in correction at the hard settings, following the song's key.
fn corrected() -> VocalPreset {
    let mut scene = Scene::new("a").unwrap();
    scene.pitch = PitchSettings {
        enabled: true,
        ..PitchSettings::default()
    }
    .sound(true);
    let VocalPreset::Song(preset) = song(Vec::new(), scene) else {
        unreachable!("a song preset");
    };
    VocalPreset::Song(preset.with_pitch(PitchEngine::BuiltIn).unwrap())
}

fn tuned(preset: &VocalPreset, rate_hz: u32, semitones: Option<i8>) -> VocalRack {
    let tuning = semitones.map_or_else(Tuning::default, |semitones| Tuning {
        key: Some(SongKey {
            root: 0,
            mode: KeyMode::Major,
            estimated: false,
        }),
        semitones,
    });
    VocalRack::prepare(
        preset,
        grid(),
        true,
        Processing::live(rate_hz, 128, true),
        &[],
        tuning,
        &Cancellation::default(),
    )
    .unwrap()
}

fn sing(rack: &mut VocalRack, hz: f64) {
    let mut samples: Vec<_> = (0..RATE / 2)
        .map(|n| {
            let phase = std::f64::consts::TAU * hz * f64::from(n) / f64::from(RATE);
            [(0.5 * phase.sin()) as f32; 2]
        })
        .collect();
    let clock = TransportClock {
        sample: 0,
        timeline: 0,
        rate_hz: RATE,
        moving: false,
        recording: false,
        cycle: None,
    };
    rack.process(clock, &mut samples);
}

fn target(rack: &VocalRack) -> i32 {
    match rack.pitch_status() {
        PitchStatus::Correcting(reading) => reading.target,
        status => panic!("not correcting: {status:?}"),
    }
}

#[test]
fn built_in_correction_delays_the_voice_alike_whether_it_corrects_or_not() {
    for (rate_hz, delay) in [(44_100, 706), (48_000, 768)] {
        // Without a key there is nothing to correct to.
        let mut rack = tuned(&corrected(), rate_hz, None);
        assert_eq!(rack.latency_frames(), delay);
        assert_eq!(rack.pitch_status(), PitchStatus::NoKey);
        let mut samples = vec![[0.; 2]; delay + 1];
        samples[0] = [0.5, -0.25];
        let clock = TransportClock {
            sample: 0,
            timeline: 0,
            rate_hz,
            moving: false,
            recording: false,
            cycle: None,
        };
        rack.process(clock, &mut samples);
        assert_eq!(peak(&samples[..delay]), 0.);
        assert_eq!(samples[delay], [0.5, -0.25]);
    }
}

#[test]
fn the_transposed_song_key_sets_the_target_and_survives_a_level_change() {
    // 455 Hz is nearest A, then B flat. D flat major lacks A.
    for (semitones, note) in [(0, 69), (1, 70)] {
        let mut rack = tuned(&corrected(), RATE, Some(semitones));
        sing(&mut rack, 455.);
        assert_eq!(target(&rack), note);
    }
    let preset = corrected();
    let mut rack = tuned(&preset, RATE, Some(0));
    sing(&mut rack, 450.);
    let mut mix = VocalMix::talk(&preset);
    mix.mic_db = -6.;
    rack.set_mix(mix);
    assert_eq!(target(&rack), 69);

    mix.fx = false;
    rack.set_mix(mix);
    assert_eq!(rack.pitch_status(), PitchStatus::Bypassed);
}

#[test]
fn an_excluded_pitch_plugin_is_unavailable() {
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
    let mut scene = Scene::new("a").unwrap();
    scene.pitch.enabled = true;
    scene.pitch.scale = PitchScale::Chromatic;
    let VocalPreset::Song(preset) = song(vec![missing], scene) else {
        unreachable!("a song preset");
    };
    let engine = PitchEngine::External {
        slot: id,
        bindings: Arc::default(),
    };
    let preset = VocalPreset::Song(preset.with_pitch(engine).unwrap());
    let rack = prepare(&preset, true, &[id]);
    assert_eq!(rack.latency_frames(), 0);
    assert_eq!(rack.pitch_status(), PitchStatus::Unavailable);
}

/// Values counted up from 0 in steps of one.
fn counted(control: PitchControl, address: u64) -> PitchBinding {
    let values = (0..control.value_count())
        .map(|value| Some(value as f64))
        .collect();
    PitchBinding::new(control, address, 0., 11., Some(1.), values).unwrap()
}

#[test]
fn a_mapped_engine_sends_the_transposed_key_before_the_other_settings() {
    let key = PluginKey::Clap {
        id: "example.tune".into(),
        version: "1".into(),
        instrument: false,
    };
    let slot = RackSlot {
        id: SlotId::new(),
        plugin: PluginState::new(key, "Tune", Arc::default()),
    };
    let id = slot.id;
    let mut scene = Scene::new("a").unwrap();
    scene.pitch.enabled = true;
    let settings = scene.pitch;
    let VocalPreset::Song(preset) = song(vec![slot], scene) else {
        unreachable!("a song preset");
    };
    let engine = PitchEngine::External {
        slot: id,
        bindings: Arc::from([
            counted(PitchControl::PreserveFormants, 30),
            counted(PitchControl::Scale, 20),
            counted(PitchControl::Root, 10),
        ]),
    };
    let preset = VocalPreset::Song(preset.with_pitch(engine).unwrap());
    let tuning = Tuning {
        key: Some(SongKey {
            root: 0,
            mode: KeyMode::Major,
            estimated: false,
        }),
        semitones: 2,
    };
    let mut stage = PitchStage::prepare(&preset, tuning, RATE).unwrap();
    stage.set(&settings, true);
    let (on, batch) = stage.external(id).unwrap();
    assert!(on);
    // D, major, formants preserved.
    assert_eq!(batch.values[..batch.len], [(10, 2.), (20, 0.), (30, 1.)]);

    stage.set(&settings, false);
    assert!(!stage.external(id).unwrap().0);
}

#[test]
fn a_mapping_is_refused_once_its_parameter_changes() {
    let bindings = [counted(PitchControl::Root, 10)];
    let parameter = ParameterInfo {
        address: 10,
        name: "Key".into(),
        group: String::new(),
        unit: String::new(),
        unit_id: 0,
        minimum: 0.,
        maximum: 11.,
        step: Some(1.),
        writable: true,
        automatable: true,
        value: Some(0.),
    };
    let check = |parameter| pitch::check_mapping(&bindings, &[parameter]);
    assert_eq!(check(parameter.clone()), Ok(()));
    for changed in [
        ParameterInfo {
            address: 11,
            ..parameter.clone()
        },
        ParameterInfo {
            maximum: 23.,
            ..parameter.clone()
        },
        ParameterInfo {
            step: None,
            ..parameter.clone()
        },
    ] {
        assert_eq!(check(changed), Err(10));
    }
}
