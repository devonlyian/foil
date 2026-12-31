//! The settings on the Main, Notes, Tone and Vibrato tabs of the pitch correction panel. An
//! external engine shows only what its plug-in takes.

use foil_project::session::live::{
    PitchControl, PitchEngine, PitchRange, PitchScale, PitchSettings, ScaleKind, VibratoShape,
};

use super::super::params::{pitch_number, pitch_takes, pitch_value};
use super::super::*;
use super::Tab;
use crate::live::backing::{ROOTS, key_name};
use crate::messages::Message;

macro_rules! copy {
    ($($name:ident = $en:literal, $ko:literal;)+) => {
        $(const $name: Message = Message::new($en, $ko);)+
    };
}

copy! {
    NATURAL = "Natural", "자연스럽게";
    HARD = "Hard", "강하게";
    SCALE_MODE = "Scale", "음계";
    FOLLOW = "Follow song", "곡 따라가기";
    MANUAL = "Choose key", "직접 지정";
    CHROMATIC = "Chromatic", "반음계";
    ROOT = "Original key", "원키";
    KIND = "Mode", "음계 종류";
    MAJOR = "Major", "장조";
    NATURAL_MINOR = "Natural minor", "자연 단음계";
    HARMONIC_MINOR = "Harmonic minor", "화성 단음계";
    MELODIC_MINOR = "Melodic minor", "가락 단음계";
    CHOOSE_BOTH = "Choose both a root and a mode.", "으뜸음과 음계 종류를 모두 선택하세요.";
    ESTIMATED = "estimated", "추정";
    NO_KEY = "Key unknown. Choose a key or Chromatic.", "키 미확정 · 직접 지정하거나 반음계를 선택하세요.";
    PLUGIN_KEY = "Set the key in the plug-in window.", "원본 창에서 키를 설정하세요.";
    UNBOUND = "Nothing here is connected. Adjust it in the plug-in window.",
        "연결된 항목이 없습니다. 원본 창에서 조절하세요.";
    NOTES_UNBOUND =
        "Connect the key, scale and all 12 notes to edit notes here, or use the plug-in window.",
        "여기서 음별로 편집하려면 키·음계와 12음을 모두 연결하세요. 아니면 원본 창을 사용하세요.";
    DEFAULT = "Default", "기본";
    INCLUDE = "Include", "포함";
    EXCLUDE = "Exclude", "제외";
    BYPASS = "Bypass", "우회";
    TARGET = "Target", "목표";
    EXCLUDED = "Excluded", "제외";
    BYPASSED = "Bypass", "우회";
    BY_HAND = "changed by hand", "수동 변경";
    BY_HAND_NOTE = "• marks a note changed by hand.", "• 표시는 직접 바꾼 음입니다.";
    LAST_NOTE = "At least one note must stay a target.", "목표 음이 하나 이상 남아야 합니다.";
    CLEAR_NOTES = "Reset note settings", "음별 설정 초기화";
    RANGE = "Vocal range", "보컬 음역";
    AUTO = "Auto", "자동";
    LOW = "Low", "낮음";
    MID = "Mid", "중간";
    HIGH = "High", "높음";
    FORMANTS = "Preserve formants", "포먼트 보존";
    SUNG = "Sung vibrato", "부른 비브라토";
    IGNORE = "Ignore vibrato when picking notes", "목표음 판정에서 진동 무시";
    GENERATED = "Generated vibrato", "비브라토 생성";
    SHAPE = "Waveform", "파형";
    OFF = "Off", "끔";
    SINE = "Sine", "사인";
    SAW = "Saw", "톱니";
    SQUARE = "Square", "사각";
    TRACKING = "Tracking sensitivity (%)", "추적 민감도 (%)";
    REFERENCE = "Reference A4 (Hz)", "기준음 A4 (Hz)";
    RETUNE = "Retune speed (ms)", "보정 속도 (ms)";
    AMOUNT = "Amount (%)", "강도 (%)";
    FLEX = "Flex (%)", "슬라이드 허용 (%)";
    HUMANIZE = "Humanize (%)", "긴 음 보존 (%)";
    THROAT = "Throat length (%)", "성도 길이 (%)";
    NATURAL_DEPTH = "Reduce or emphasize (%)", "감소/강조 (%)";
    RATE = "Rate (Hz)", "속도 (Hz)";
    DELAY = "Start delay (ms)", "시작 지연 (ms)";
    ONSET = "Onset time (ms)", "도달 시간 (ms)";
    VARIATION = "Variation (%)", "변화량 (%)";
    PITCH_DEPTH = "Pitch depth (cents)", "음정 깊이 (cent)";
    AMPLITUDE_DEPTH = "Amplitude depth (%)", "진폭 깊이 (%)";
    FORMANT_DEPTH = "Formant depth (%)", "포먼트 깊이 (%)";
}

const KINDS: [(ScaleKind, Message); 4] = [
    (ScaleKind::Major, MAJOR),
    (ScaleKind::NaturalMinor, NATURAL_MINOR),
    (ScaleKind::HarmonicMinor, HARMONIC_MINOR),
    (ScaleKind::MelodicMinor, MELODIC_MINOR),
];
const RANGES: [(PitchRange, Message); 4] = [
    (PitchRange::Auto, AUTO),
    (PitchRange::Low, LOW),
    (PitchRange::Mid, MID),
    (PitchRange::High, HIGH),
];
const SHAPES: [(VibratoShape, Message); 4] = [
    (VibratoShape::Off, OFF),
    (VibratoShape::Sine, SINE),
    (VibratoShape::Saw, SAW),
    (VibratoShape::Square, SQUARE),
];
const NOTE_CONTROLS: [PitchControl; 12] = [
    PitchControl::Note0,
    PitchControl::Note1,
    PitchControl::Note2,
    PitchControl::Note3,
    PitchControl::Note4,
    PitchControl::Note5,
    PitchControl::Note6,
    PitchControl::Note7,
    PitchControl::Note8,
    PitchControl::Note9,
    PitchControl::Note10,
    PitchControl::Note11,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoteState {
    Default,
    Include,
    Exclude,
    Bypass,
}

/// One entry of a menu on these tabs.
#[derive(Clone, Copy)]
enum Pick {
    Follow,
    Manual,
    Chromatic,
    Root(u8),
    Kind(ScaleKind),
    Range(PitchRange),
    Shape(VibratoShape),
    /// A sounding pitch counted from C.
    Note(u8, NoteState),
}

/// The continuous settings of a tab, in the order shown.
fn numbers(tab: Tab) -> &'static [(PitchControl, Message)] {
    use PitchControl as C;
    match tab {
        Tab::Main => &[
            (C::RetuneMs, RETUNE),
            (C::Amount, AMOUNT),
            (C::Flex, FLEX),
            (C::Humanize, HUMANIZE),
        ],
        Tab::Notes => &[],
        Tab::Tone => &[
            (C::Tracking, TRACKING),
            (C::ReferenceTenthsHz, REFERENCE),
            (C::ThroatPercent, THROAT),
        ],
        Tab::Vibrato => &[
            (C::NaturalVibrato, NATURAL_DEPTH),
            (C::VibratoRateTenthsHz, RATE),
            (C::VibratoDelayMs, DELAY),
            (C::VibratoOnsetMs, ONSET),
            (C::VibratoVariation, VARIATION),
            (C::VibratoPitchCents, PITCH_DEPTH),
            (C::VibratoAmplitudePercent, AMPLITUDE_DEPTH),
            (C::VibratoFormantPercent, FORMANT_DEPTH),
        ],
    }
}

/// Where a note of the scene's masks sits: bits count up from the resolved root.
fn note_bit(note: u8, root: u8) -> u16 {
    1 << ((note + 12 - root) % 12)
}

fn set_note(settings: &mut PitchSettings, bit: u16, state: NoteState) {
    settings.include &= !bit;
    settings.remove &= !bit;
    settings.bypass &= !bit;
    match state {
        NoteState::Default => {}
        NoteState::Include => settings.include |= bit,
        NoteState::Exclude => settings.remove |= bit,
        NoteState::Bypass => settings.bypass |= bit,
    }
}

fn note_state(settings: &PitchSettings, bit: u16) -> NoteState {
    if settings.include & bit != 0 {
        NoteState::Include
    } else if settings.remove & bit != 0 {
        NoteState::Exclude
    } else if settings.bypass & bit != 0 {
        NoteState::Bypass
    } else {
        NoteState::Default
    }
}

/// Whether the scene stays one that can be saved and that the engine can carry out after `change`.
/// `probe` is a copy of the scene; its pitch settings are overwritten.
fn allows(
    engine: &PitchEngine,
    probe: &mut Scene,
    settings: PitchSettings,
    change: impl FnOnce(&mut PitchSettings),
) -> bool {
    probe.pitch = settings;
    change(&mut probe.pitch);
    probe.pitch.validate().is_ok() && engine.validate_scene(probe).is_ok()
}

fn pick(app: &mut FoilApp, pick: Pick, window: &mut Window, cx: &mut Context<FoilApp>) {
    let Some(song) = app.live_rack_song() else {
        return;
    };
    let key = song.media().analysis().key;
    let semitones = song.semitones();
    let Some(settings) = app.live_rack_scene_ref().map(|scene| scene.pitch) else {
        return;
    };
    match pick {
        Pick::Follow => {
            app.live.rack.pitch.manual = None;
            app.change_pitch(window, cx, |s| s.scale = PitchScale::FollowSong);
        }
        Pick::Chromatic => {
            app.live.rack.pitch.manual = None;
            app.change_pitch(window, cx, |s| s.scale = PitchScale::Chromatic);
        }
        Pick::Manual if matches!(settings.scale, PitchScale::Manual { .. }) => {}
        Pick::Manual => match key {
            Some(key) => {
                app.live.rack.pitch.manual = None;
                app.change_pitch(window, cx, |s| {
                    s.scale = PitchScale::Manual {
                        root: key.root,
                        scale: key.mode.into(),
                    }
                });
            }
            // Nothing is assumed for an unknown key: both halves have to be chosen.
            None => app.live.rack.pitch.manual = Some((None, None)),
        },
        Pick::Root(_) | Pick::Kind(_) => {
            let (mut root, mut kind) = match settings.scale {
                PitchScale::Manual { root, scale } => (Some(root), Some(scale)),
                PitchScale::FollowSong | PitchScale::Chromatic => {
                    app.live.rack.pitch.manual.unwrap_or_default()
                }
            };
            match pick {
                Pick::Root(chosen) => root = Some(chosen),
                Pick::Kind(chosen) => kind = Some(chosen),
                _ => {}
            }
            if let (Some(root), Some(scale)) = (root, kind) {
                app.live.rack.pitch.manual = None;
                app.change_pitch(window, cx, |s| s.scale = PitchScale::Manual { root, scale });
            } else {
                app.live.rack.pitch.manual = Some((root, kind));
            }
        }
        Pick::Range(range) => app.change_pitch(window, cx, |s| s.range = range),
        Pick::Shape(shape) => app.change_pitch(window, cx, |s| s.vibrato.shape = shape),
        Pick::Note(note, state) => {
            if let Some(resolved) = settings.resolve(key, semitones) {
                let bit = note_bit(note, resolved.root);
                app.change_pitch(window, cx, |s| set_note(s, bit, state));
            }
        }
    }
    cx.notify();
}

fn menu(
    id: &'static str,
    label: Message,
    shown: &'static str,
    choices: Vec<(String, bool, Option<Pick>)>,
    enabled: bool,
    cx: &Context<FoilApp>,
) -> Div {
    let label = label.text(cx);
    row()
        .child(caption(label, cx))
        .child(crate::output::choice_button(
            crate::arrange::button(id, shown).min_w_0().flex_1(),
            format!("{label}: {shown}"),
            choices,
            !enabled,
            pick,
            cx,
        ))
}

impl FoilApp {
    /// Makes the numeric controls of the open tab. Call when the panel opens, the tab changes or
    /// the song, scene or engine it edits does.
    pub(in crate::live) fn prepare_pitch_fields(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.live.rack.pitch.open {
            return;
        }
        let scene = self.live_rack_scene_ref().map(|scene| scene.id);
        if self.live.rack.pitch.scene != scene {
            self.live.rack.pitch.manual = None;
            self.live.rack.pitch.scene = scene;
        }
        // A control left from another scene or engine would otherwise be kept.
        self.retire_live_drafts(window, cx);
        for &(control, _) in numbers(self.live.rack.pitch.tab) {
            let field = Field::Pitch(control);
            let (Some(scope), Some((_, bounds)), Some(scene)) = (
                self.live_field_scope(field),
                pitch_number(control),
                self.live_rack_scene_ref(),
            ) else {
                continue;
            };
            let value = pitch_value(&scene.pitch, control);
            self.prepare_live_numeric((field, scope), (bounds, value), window, cx);
        }
    }

    /// The open tab's settings of the scene shown for `song`, the panel's song.
    pub(super) fn render_pitch_fields(
        &mut self,
        song: &LiveSong,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let engine = song.preset().pitch();
        let Some(scene) = self.live_rack_scene() else {
            return column();
        };
        if *engine == PitchEngine::None {
            return column();
        }
        match self.live.rack.pitch.tab {
            Tab::Main => self.render_pitch_main(song, scene, window, cx),
            Tab::Notes => self.render_pitch_notes(song, scene, cx),
            Tab::Tone => self.render_pitch_tone(engine, &scene, window, cx),
            Tab::Vibrato => self.render_pitch_vibrato(engine, &scene, window, cx),
        }
    }

    /// The control of one numeric setting, when the engine takes it.
    fn pitch_numbers(
        &mut self,
        engine: &PitchEngine,
        scene: &Scene,
        (control, label): (PitchControl, Message),
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let field = Field::Pitch(control);
        if !pitch_takes(engine, control) {
            return None;
        }
        let scope = self.live_field_scope(field)?;
        let (_, bounds) = pitch_number(control)?;
        let value = pitch_value(&scene.pitch, control);
        Some(self.live_numeric(
            (field, scope),
            label.text(cx),
            (bounds, value),
            enabled,
            window,
            cx,
        ))
    }

    fn render_pitch_main(
        &mut self,
        song: &LiveSong,
        mut scene: Scene,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let engine = song.preset().pitch();
        let editable = self.pitch_editable();
        let settings = scene.pitch;
        let mut panel = column();
        // Presets only change how it sounds, which an unconnected plug-in can't take.
        if !matches!(engine, PitchEngine::External { bindings, .. } if bindings.is_empty()) {
            let mut presets = row().flex_wrap();
            for (id, label, hard) in [
                ("live-pitch-natural", NATURAL, false),
                ("live-pitch-hard", HARD, true),
            ] {
                let sound = settings.sound(hard);
                let allowed = allows(engine, &mut scene, settings, |s| *s = sound);
                presets = presets.child(element(
                    id,
                    label.text(cx),
                    settings == sound,
                    editable && allowed,
                    cx,
                    move |app, window, cx| {
                        app.change_pitch(window, cx, |s| *s = s.sound(hard));
                    },
                ));
            }
            panel = panel.child(presets);
        }

        if pitch_takes(engine, PitchControl::Scale) {
            panel = panel.child(self.render_pitch_key(song, &mut scene, editable, cx));
        } else {
            panel = panel.child(caption(PLUGIN_KEY.text(cx), cx));
        }

        for &(control, label) in numbers(Tab::Main) {
            panel = panel.children(self.pitch_numbers(
                engine,
                &scene,
                (control, label),
                editable,
                window,
                cx,
            ));
        }
        panel
    }

    fn render_pitch_key(
        &self,
        song: &LiveSong,
        probe: &mut Scene,
        editable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let engine = song.preset().pitch();
        let settings = probe.pitch;
        let key = song.media().analysis().key;
        let pending = self
            .live
            .rack
            .pitch
            .manual
            .filter(|_| !matches!(settings.scale, PitchScale::Manual { .. }));
        let (manual, root, kind) = match (settings.scale, pending) {
            (PitchScale::Manual { root, scale }, _) => (true, Some(root), Some(scale)),
            (_, Some((root, kind))) => (true, root, kind),
            _ => (false, None, None),
        };

        let mode = if manual {
            MANUAL
        } else if settings.scale == PitchScale::Chromatic {
            CHROMATIC
        } else {
            FOLLOW
        };
        let follow = allows(engine, probe, settings, |s| {
            s.scale = PitchScale::FollowSong
        });
        let chromatic = allows(engine, probe, settings, |s| s.scale = PitchScale::Chromatic);
        let by_hand = key.is_none_or(|key| {
            allows(engine, probe, settings, |s| {
                s.scale = PitchScale::Manual {
                    root: key.root,
                    scale: key.mode.into(),
                }
            })
        });
        let modes = [
            (
                FOLLOW,
                Pick::Follow,
                !manual && settings.scale == PitchScale::FollowSong,
                follow,
            ),
            (MANUAL, Pick::Manual, manual, manual || by_hand),
            (
                CHROMATIC,
                Pick::Chromatic,
                !manual && settings.scale == PitchScale::Chromatic,
                chromatic,
            ),
        ]
        .map(|(label, choice, checked, allowed)| {
            (
                label.text(cx).to_owned(),
                checked,
                allowed.then_some(choice),
            )
        });
        let mut panel = column().child(menu(
            "live-pitch-scale",
            SCALE_MODE,
            mode.text(cx),
            modes.into(),
            editable,
            cx,
        ));

        if manual {
            let roots = (0..12u8)
                .zip(ROOTS)
                .map(|(value, name)| {
                    (
                        name.to_owned(),
                        root == Some(value),
                        Some(Pick::Root(value)),
                    )
                })
                .collect();
            let kinds = KINDS
                .map(|(value, label)| {
                    let allowed = allows(engine, probe, settings, |s| {
                        s.scale = PitchScale::Manual {
                            root: root.unwrap_or(0),
                            scale: value,
                        }
                    });
                    (
                        label.text(cx).to_owned(),
                        kind == Some(value),
                        allowed.then_some(Pick::Kind(value)),
                    )
                })
                .into();
            panel = panel
                .child(menu(
                    "live-pitch-root",
                    ROOT,
                    root.map_or("—", |root| ROOTS[usize::from(root % 12)]),
                    roots,
                    editable,
                    cx,
                ))
                .child(menu(
                    "live-pitch-scale-kind",
                    KIND,
                    kind.map_or("—", |kind| kind_name(kind).text(cx)),
                    kinds,
                    editable,
                    cx,
                ));
            if pending.is_some() {
                return panel.child(caption(CHOOSE_BOTH.text(cx), cx));
            }
        }

        let Some(resolved) = settings.resolve(key, song.semitones()) else {
            return panel.child(caption(NO_KEY.text(cx), cx));
        };
        let original = match settings.scale {
            PitchScale::FollowSong => key_name(key, cx),
            PitchScale::Manual { root, scale } => format!(
                "{} {}",
                ROOTS[usize::from(root % 12)],
                kind_name(scale).text(cx)
            ),
            PitchScale::Chromatic => CHROMATIC.text(cx).to_owned(),
        };
        let mut sounding = match resolved.kind {
            Some(kind) => format!(
                "{original} → {} {}",
                ROOTS[usize::from(resolved.root)],
                kind_name(kind).text(cx)
            ),
            None => original,
        };
        if resolved.estimated {
            sounding = format!("{sounding} · {}", ESTIMATED.text(cx));
        }
        panel.child(
            div()
                .id("live-pitch-key")
                .test_support()
                .child(caption(sounding, cx)),
        )
    }

    fn render_pitch_notes(
        &mut self,
        song: &LiveSong,
        mut scene: Scene,
        cx: &mut Context<Self>,
    ) -> Div {
        let engine = song.preset().pitch();
        let notes_bound = pitch_takes(engine, PitchControl::Scale)
            && NOTE_CONTROLS.iter().all(|&note| pitch_takes(engine, note));
        if !notes_bound {
            return column().child(caption(NOTES_UNBOUND.text(cx), cx));
        }
        let editable = self.pitch_editable();
        let settings = scene.pitch;
        let Some(resolved) = settings.resolve(song.media().analysis().key, song.semitones()) else {
            return column().child(caption(NO_KEY.text(cx), cx));
        };

        let mut blocked = false;
        let mut panel = column();
        for first in [0u8, 4, 8] {
            let mut line = row();
            for note in first..first + 4 {
                let bit = note_bit(note, resolved.root);
                let current = note_state(&settings, bit);
                // The resolved masks count from C, the scene's from the root.
                let sounding = if resolved.bypass & (1 << note) != 0 {
                    BYPASSED
                } else if resolved.targets & (1 << note) != 0 {
                    TARGET
                } else {
                    EXCLUDED
                };
                let choices = [
                    (DEFAULT, NoteState::Default),
                    (INCLUDE, NoteState::Include),
                    (EXCLUDE, NoteState::Exclude),
                    (BYPASS, NoteState::Bypass),
                ]
                .map(|(label, state)| {
                    let allowed = state == current
                        || allows(engine, &mut scene, settings, |s| set_note(s, bit, state));
                    blocked |= !allowed;
                    (
                        label.text(cx).to_owned(),
                        state == current,
                        allowed.then_some(Pick::Note(note, state)),
                    )
                });
                let name = ROOTS[usize::from(note)];
                let state = sounding.text(cx);
                let (label, accessible) = if current == NoteState::Default {
                    (format!("{name} {state}"), format!("{name}: {state}"))
                } else {
                    (
                        format!("{name} {state} •"),
                        format!("{name}: {state}, {}", BY_HAND.text(cx)),
                    )
                };
                let id = SharedString::from(format!("live-pitch-note-{note}"));
                line = line.child(div().flex_1().min_w_0().child(crate::output::choice_button(
                    crate::arrange::button(id, label).w_full(),
                    accessible,
                    choices.into(),
                    !editable,
                    pick,
                    cx,
                )));
            }
            panel = panel.child(line);
        }

        let edited = settings.include | settings.remove | settings.bypass != 0;
        let clear = |s: &mut PitchSettings| (s.include, s.remove, s.bypass) = (0, 0, 0);
        let can_clear = edited && allows(engine, &mut scene, settings, clear);
        panel
            .when(edited, |panel| {
                panel.child(caption(BY_HAND_NOTE.text(cx), cx))
            })
            .when(blocked, |panel| {
                panel.child(caption(LAST_NOTE.text(cx), cx))
            })
            .child(row().child(element(
                "live-pitch-clear-notes",
                CLEAR_NOTES.text(cx),
                false,
                editable && can_clear,
                cx,
                move |app, window, cx| app.change_pitch(window, cx, clear),
            )))
    }

    fn render_pitch_tone(
        &mut self,
        engine: &PitchEngine,
        scene: &Scene,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let editable = self.pitch_editable();
        let settings = scene.pitch;
        let mut panel = column();
        let mut shown = false;
        if pitch_takes(engine, PitchControl::Range) {
            shown = true;
            let choices = RANGES
                .map(|(range, label)| {
                    (
                        label.text(cx).to_owned(),
                        settings.range == range,
                        Some(Pick::Range(range)),
                    )
                })
                .into();
            let name = RANGES
                .iter()
                .find(|(range, _)| *range == settings.range)
                .map_or(AUTO, |&(_, label)| label);
            panel = panel.child(menu(
                "live-pitch-range",
                RANGE,
                name.text(cx),
                choices,
                editable,
                cx,
            ));
        }
        for &(control, label) in numbers(Tab::Tone) {
            if control == PitchControl::ThroatPercent
                && pitch_takes(engine, PitchControl::PreserveFormants)
            {
                shown = true;
                panel = panel.child(row().child(element(
                    "live-pitch-preserve-formants",
                    FORMANTS.text(cx),
                    settings.preserve_formants,
                    editable,
                    cx,
                    |app, window, cx| {
                        app.change_pitch(window, cx, |s| {
                            s.preserve_formants = !s.preserve_formants;
                        });
                    },
                )));
            }
            let enabled =
                editable && (control != PitchControl::ThroatPercent || settings.preserve_formants);
            let number = self.pitch_numbers(engine, scene, (control, label), enabled, window, cx);
            shown |= number.is_some();
            panel = panel.children(number);
        }
        panel.when(!shown, |panel| panel.child(caption(UNBOUND.text(cx), cx)))
    }

    fn render_pitch_vibrato(
        &mut self,
        engine: &PitchEngine,
        scene: &Scene,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let editable = self.pitch_editable();
        let settings = scene.pitch;
        let generating = settings.vibrato.shape != VibratoShape::Off;
        let [natural, generated @ ..] = numbers(Tab::Vibrato) else {
            return column();
        };

        let mut sung = column();
        let number = self.pitch_numbers(engine, scene, *natural, editable, window, cx);
        let mut sung_shown = number.is_some();
        sung = sung.children(number);
        if pitch_takes(engine, PitchControl::IgnoreVibrato) {
            sung_shown = true;
            sung = sung.child(row().child(element(
                "live-pitch-ignore-vibrato",
                IGNORE.text(cx),
                settings.ignore_vibrato,
                editable,
                cx,
                |app, window, cx| {
                    app.change_pitch(window, cx, |s| s.ignore_vibrato = !s.ignore_vibrato);
                },
            )));
        }

        let mut new = column();
        let mut new_shown = false;
        if pitch_takes(engine, PitchControl::VibratoShape) {
            new_shown = true;
            let choices = SHAPES
                .map(|(shape, label)| {
                    (
                        label.text(cx).to_owned(),
                        settings.vibrato.shape == shape,
                        Some(Pick::Shape(shape)),
                    )
                })
                .into();
            let name = SHAPES
                .iter()
                .find(|(shape, _)| *shape == settings.vibrato.shape)
                .map_or(OFF, |&(_, label)| label);
            new = new.child(menu(
                "live-pitch-vibrato-shape",
                SHAPE,
                name.text(cx),
                choices,
                editable,
                cx,
            ));
        }
        // A plug-in with no shape of its own connected picks it in its window.
        let generating = generating || !new_shown;
        for &(control, label) in generated {
            let enabled = editable
                && generating
                && (control != PitchControl::VibratoFormantPercent || settings.preserve_formants);
            let number = self.pitch_numbers(engine, scene, (control, label), enabled, window, cx);
            new_shown |= number.is_some();
            new = new.children(number);
        }

        column()
            .when(sung_shown, |panel| {
                panel.child(heading(SUNG.text(cx))).child(sung)
            })
            .when(new_shown, |panel| {
                panel.child(heading(GENERATED.text(cx))).child(new)
            })
            .when(!sung_shown && !new_shown, |panel| {
                panel.child(caption(UNBOUND.text(cx), cx))
            })
    }
}

fn kind_name(kind: ScaleKind) -> Message {
    match kind {
        ScaleKind::Major => MAJOR,
        ScaleKind::NaturalMinor => NATURAL_MINOR,
        ScaleKind::HarmonicMinor => HARMONIC_MINOR,
        ScaleKind::MelodicMinor => MELODIC_MINOR,
    }
}
