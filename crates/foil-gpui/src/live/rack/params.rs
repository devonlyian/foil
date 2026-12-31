//! Numeric controls that take a drag or typed value, and the settings of a built-in effect.

use foil_project::session::effects::{BuiltInEffect, EffectParameter, Scale};
use foil_project::session::live::{PitchControl, PitchEngine, PitchSettings};
use gpui_kit::component::{
    input::{InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState, SliderValue},
};

use super::*;
use crate::messages::{Locale, effects as fx};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Field {
    Mic,
    Backing,
    Reverb,
    Delay,
    Talk,
    /// An effect's id and a parameter's address.
    Param(&'static str, u64),
    /// A continuous pitch correction setting of the scene, see [`pitch_number`].
    Pitch(PitchControl),
}

/// What a control edits. A control made for another scope is replaced, with what was typed in it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Talk,
    Scene(SongId, SceneId),
    Param(Owner, ParamTarget),
    /// A scene's pitch setting, with the insert when an external engine takes it.
    Pitch(SongId, SceneId, Option<SlotId>),
}

fn value_id(field: Field) -> ElementId {
    match field {
        Field::Mic => "live-value-mic".into(),
        Field::Backing => "live-value-backing".into(),
        Field::Reverb => "live-value-reverb".into(),
        Field::Delay => "live-value-delay".into(),
        Field::Talk => "live-value-talk".into(),
        Field::Param(_, address) => ("live-value-param", address).into(),
        Field::Pitch(control) => SharedString::from(format!(
            "live-value-pitch-{}",
            pitch_number(control).map_or("", |(key, _)| key)
        ))
        .into(),
    }
}

/// The stored name and the range of a continuous pitch setting, in the unit its control shows.
/// Frequencies stored in tenths are shown in hertz. `None` for a choice.
pub(super) fn pitch_number(control: PitchControl) -> Option<(&'static str, Bounds)> {
    use PitchControl as C;
    let (key, min, max, step) = match control {
        C::Tracking => ("tracking", 0., 100., 1.),
        C::ReferenceTenthsHz => ("reference_tenths_hz", 400., 480., 0.1),
        C::RetuneMs => ("retune_ms", 0., 400., 1.),
        C::Amount => ("amount", 0., 100., 1.),
        C::Flex => ("flex", 0., 100., 1.),
        C::Humanize => ("humanize", 0., 100., 1.),
        C::ThroatPercent => ("throat_percent", 80., 125., 1.),
        C::NaturalVibrato => ("natural_vibrato", -100., 100., 1.),
        C::VibratoRateTenthsHz => ("vibrato_rate_tenths_hz", 1., 12., 0.1),
        C::VibratoDelayMs => ("vibrato_delay_ms", 0., 2000., 1.),
        C::VibratoOnsetMs => ("vibrato_onset_ms", 0., 2000., 1.),
        C::VibratoVariation => ("vibrato_variation", 0., 100., 1.),
        C::VibratoPitchCents => ("vibrato_pitch_cents", 0., 100., 1.),
        C::VibratoAmplitudePercent => ("vibrato_amplitude_percent", 0., 50., 1.),
        C::VibratoFormantPercent => ("vibrato_formant_percent", 0., 20., 1.),
        _ => return None,
    };
    Some((
        key,
        Bounds {
            min,
            max,
            step,
            logarithmic: false,
        },
    ))
}

/// The shown value of a continuous pitch setting.
pub(super) fn pitch_value(settings: &PitchSettings, control: PitchControl) -> f32 {
    use PitchControl as C;
    let vibrato = &settings.vibrato;
    match control {
        C::Tracking => settings.tracking.into(),
        C::ReferenceTenthsHz => f32::from(settings.reference_tenths_hz) / 10.,
        C::RetuneMs => settings.retune_ms.into(),
        C::Amount => settings.amount.into(),
        C::Flex => settings.flex.into(),
        C::Humanize => settings.humanize.into(),
        C::ThroatPercent => settings.throat_percent.into(),
        C::NaturalVibrato => settings.natural_vibrato.into(),
        C::VibratoRateTenthsHz => f32::from(vibrato.rate_tenths_hz) / 10.,
        C::VibratoDelayMs => vibrato.delay_ms.into(),
        C::VibratoOnsetMs => vibrato.onset_ms.into(),
        C::VibratoVariation => vibrato.variation.into(),
        C::VibratoPitchCents => vibrato.pitch_cents.into(),
        C::VibratoAmplitudePercent => vibrato.amplitude_percent.into(),
        C::VibratoFormantPercent => vibrato.formant_percent.into(),
        _ => 0.,
    }
}

/// Rounds a finite value inside the bounds of [`pitch_number`] to the stored unit.
fn set_pitch_value(settings: &mut PitchSettings, control: PitchControl, value: f32) {
    use PitchControl as C;
    let whole = value.round();
    let tenths = (value * 10.).round() as u16;
    let vibrato = &mut settings.vibrato;
    match control {
        C::Tracking => settings.tracking = whole as u8,
        C::ReferenceTenthsHz => settings.reference_tenths_hz = tenths,
        C::RetuneMs => settings.retune_ms = whole as u16,
        C::Amount => settings.amount = whole as u8,
        C::Flex => settings.flex = whole as u8,
        C::Humanize => settings.humanize = whole as u8,
        C::ThroatPercent => settings.throat_percent = whole as u8,
        C::NaturalVibrato => settings.natural_vibrato = whole as i8,
        C::VibratoRateTenthsHz => vibrato.rate_tenths_hz = tenths,
        C::VibratoDelayMs => vibrato.delay_ms = whole as u16,
        C::VibratoOnsetMs => vibrato.onset_ms = whole as u16,
        C::VibratoVariation => vibrato.variation = whole as u8,
        C::VibratoPitchCents => vibrato.pitch_cents = whole as u8,
        C::VibratoAmplitudePercent => vibrato.amplitude_percent = whole as u8,
        C::VibratoFormantPercent => vibrato.formant_percent = whole as u8,
        _ => {}
    }
}

/// Whether the engine takes this setting.
pub(super) fn pitch_takes(engine: &PitchEngine, control: PitchControl) -> bool {
    match engine {
        PitchEngine::None => false,
        PitchEngine::BuiltIn => true,
        PitchEngine::External { bindings, .. } => bindings.iter().any(|b| b.control() == control),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Bounds {
    min: f32,
    max: f32,
    step: f32,
    logarithmic: bool,
}

pub(super) const GAIN: Bounds = Bounds {
    min: MIN_GAIN_DB,
    max: MAX_GAIN_DB,
    step: 0.5,
    logarithmic: false,
};
pub(super) const SEND: Bounds = Bounds {
    min: MIN_GAIN_DB,
    max: MAX_SEND_DB,
    step: 0.5,
    logarithmic: false,
};

pub(super) struct Numeric {
    slider: Entity<SliderState>,
    pub(super) input: Entity<InputState>,
    /// The value both controls show.
    shown: f32,
    /// The text last written to or committed from the field. Anything else was typed.
    text: SharedString,
    pub(super) scope: Scope,
    bounds: Bounds,
    _subscriptions: [Subscription; 2],
}

impl Numeric {
    fn new(
        field: Field,
        scope: Scope,
        bounds: Bounds,
        value: f32,
        window: &mut Window,
        cx: &mut Context<FoilApp>,
    ) -> Self {
        let slider = cx.new(|_| {
            let state = SliderState::new()
                .max(bounds.max)
                .min(bounds.min)
                .step(bounds.step);
            let state = if bounds.logarithmic {
                state.mapping(gpui_kit::component::slider::ValueMapping::Logarithmic)
            } else {
                state
            };
            state.default_value(value)
        });
        let text = SharedString::from(field_text(field, value));
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text.clone()));
        let subscriptions = [
            cx.subscribe_in(&slider, window, move |app, _, event, window, cx| {
                let (value, commit) = match event {
                    SliderEvent::Change(value) => (value, false),
                    SliderEvent::Release(value) => (value, true),
                };
                if let SliderValue::Single(value) = value
                    && app.live_field_scope(field) == Some(scope)
                {
                    app.live_rack_value(field, *value, commit, window, cx);
                }
            }),
            cx.subscribe_in(&input, window, move |app, input, event, window, cx| {
                // A blur can arrive after the panel moved on to another song or scene.
                if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur)
                    || app.live_field_scope(field) != Some(scope)
                {
                    return;
                }
                let typed = input.read(cx).value();
                let Some(control) = app.live.rack.numeric.get_mut(&field) else {
                    return;
                };
                // Untouched text may be older than the value and is never committed.
                if typed == control.text {
                    return;
                }
                // The next frame writes the accepted value back, also over rejected text.
                control.text = typed.clone();
                control.shown = f32::NAN;
                if let Ok(value) = typed.trim().parse::<f32>()
                    && value.is_finite()
                {
                    if matches!(field, Field::Pitch(_))
                        && !(bounds.min..=bounds.max).contains(&value)
                    {
                        app.live_notice(format!("{} – {}", bounds.min, bounds.max), cx);
                        return;
                    }
                    let value = value.clamp(bounds.min, bounds.max);
                    app.live_rack_value(field, value, true, window, cx);
                }
                cx.notify();
            }),
        ];
        Self {
            slider,
            input,
            shown: value,
            text,
            scope,
            bounds,
            _subscriptions: subscriptions,
        }
    }
}

/// The text of a value in its field, without losing a pitch setting's stored precision.
fn field_text(field: Field, value: f32) -> String {
    match field {
        Field::Pitch(PitchControl::ReferenceTenthsHz | PitchControl::VibratoRateTenthsHz) => {
            format!("{value:.1}")
        }
        Field::Pitch(_) => format!("{value:.0}"),
        _ => number(value),
    }
}

fn number(value: f32) -> String {
    let size = value.abs();
    if size >= 100. {
        format!("{value:.0}")
    } else if size >= 10. {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

/// The settings of one built-in effect, applied together.
pub(super) struct ParamDraft {
    pub(super) owner: Owner,
    target: ParamTarget,
    plugin: PluginState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ParamTarget {
    Slot(SlotId),
    Reverb,
    Delay,
}

/// The value of `parameter` in `plugin`.
fn value_of(plugin: &PluginState, parameter: EffectParameter) -> f32 {
    plugin
        .setting(parameter)
        .unwrap_or_else(|| parameter.spec().default)
}

fn set_value(plugin: &mut PluginState, parameter: EffectParameter, value: f32) {
    let mut own = plugin.own().to_vec();
    if let Some(slot) = own.get_mut(parameter.index()) {
        slot.1 = f64::from(value);
        *plugin = plugin.clone().with_own(own.into());
    }
}

/// Whether a live rack fixes this parameter.
fn fixed(parameter: EffectParameter) -> bool {
    matches!(
        (parameter.effect(), parameter.band(), parameter.address()),
        (BuiltInEffect::Equalizer, None, 1)
            | (BuiltInEffect::Gate, _, 7)
            | (BuiltInEffect::Reverb, _, 7)
            | (BuiltInEffect::Delay, _, 6)
    )
}

impl FoilApp {
    /// What `field` edits now, or `None` when the panel has nothing for it.
    pub(super) fn live_field_scope(&self, field: Field) -> Option<Scope> {
        match field {
            Field::Talk => Some(Scope::Talk),
            Field::Pitch(control) => {
                if !self.live.rack.pitch.open || self.live.rack.target == Target::Talk {
                    return None;
                }
                let song = self.live_rack_song()?;
                let scene = self.live_rack_scene_ref()?.id;
                let engine = song.preset().pitch();
                pitch_takes(engine, control).then(|| Scope::Pitch(song.id(), scene, engine.slot()))
            }
            Field::Param(..) => {
                let draft = self.live.rack.params.as_ref()?;
                (Some(draft.owner) == self.live_rack_owner())
                    .then_some(Scope::Param(draft.owner, draft.target))
            }
            Field::Mic | Field::Backing | Field::Reverb | Field::Delay => Some(Scope::Scene(
                self.live_rack_song()?.id(),
                self.live_rack_scene_ref()?.id,
            )),
        }
    }

    /// Makes a control before the frame that first shows it.
    pub(super) fn prepare_live_numeric(
        &mut self,
        (field, scope): (Field, Scope),
        (bounds, value): (Bounds, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live
            .rack
            .numeric
            .entry(field)
            .or_insert_with(|| Numeric::new(field, scope, bounds, value, window, cx));
    }

    /// A labelled slider with a field for typing the value.
    pub(super) fn live_numeric(
        &mut self,
        (field, scope): (Field, Scope),
        label: impl Into<SharedString>,
        (bounds, value): (Bounds, f32),
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let label: SharedString = label.into();
        let control = self
            .live
            .rack
            .numeric
            .entry(field)
            .or_insert_with(|| Numeric::new(field, scope, bounds, value, window, cx));
        debug_assert!(control.scope == scope);
        debug_assert!(control.bounds.min == bounds.min && control.bounds.max == bounds.max);
        if control.shown != value {
            control.shown = value;
            control
                .slider
                .update(cx, |slider, cx| slider.set_value(value, window, cx));
            // Text being typed stays; untouched text follows the value even while focused.
            if !control.input.focus_handle(cx).is_focused(window)
                || control.input.read(cx).value() == control.text
            {
                control.text = field_text(field, value).into();
                let text = control.text.clone();
                control
                    .input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        crate::arrange::column()
            .min_w_0()
            .child(caption(label.clone(), cx))
            .child(
                row()
                    .child(
                        Slider::new(&control.slider)
                            .accessibility_label(label.clone())
                            .disabled(!enabled)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        div().id(value_id(field)).test_support().w_16().child(
                            crate::arrange::text_input(&control.input, cx)
                                .aria_label(label)
                                .disabled(!enabled),
                        ),
                    ),
            )
    }

    fn live_rack_value(
        &mut self,
        field: Field,
        value: f32,
        commit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match field {
            Field::Mic | Field::Backing | Field::Reverb | Field::Delay => {
                let Some(mut scene) = self.live_rack_scene() else {
                    return;
                };
                match field {
                    Field::Mic => scene.mic_db = value.clamp(MIN_GAIN_DB, MAX_GAIN_DB),
                    Field::Backing => scene.backing_db = value.clamp(MIN_GAIN_DB, MAX_GAIN_DB),
                    Field::Reverb => scene.reverb_send_db = value.clamp(MIN_GAIN_DB, MAX_SEND_DB),
                    Field::Delay => scene.delay_send_db = value.clamp(MIN_GAIN_DB, MAX_SEND_DB),
                    Field::Talk | Field::Param(..) | Field::Pitch(_) => {}
                }
                self.set_live_rack_scene(scene, window, cx);
            }
            Field::Talk => {
                if commit {
                    self.change_live_talk(
                        |_, mic_db| *mic_db = value.clamp(MIN_GAIN_DB, MAX_GAIN_DB),
                        window,
                        cx,
                    );
                }
            }
            Field::Pitch(control) => {
                self.change_pitch(window, cx, |settings| {
                    set_pitch_value(settings, control, value)
                });
            }
            Field::Param(effect, address) => {
                let Some(parameter) =
                    BuiltInEffect::from_id(effect).and_then(|effect| effect.parameter(address))
                else {
                    return;
                };
                if let Some(draft) = self.live.rack.params.as_mut() {
                    set_value(&mut draft.plugin, parameter, parameter.quantize(value));
                    cx.notify();
                }
            }
        }
    }

    /// The saved settings of a panel's effect.
    fn live_param_source(&self, target: ParamTarget) -> Option<PluginState> {
        let slot_of = |inserts: &[RackSlot], id: SlotId| {
            inserts
                .iter()
                .find(|slot| slot.id == id)
                .map(|slot| slot.plugin.clone())
        };
        if self.live.rack.target == Target::Talk {
            return match target {
                ParamTarget::Slot(id) => slot_of(self.live_talk()?.inserts(), id),
                ParamTarget::Reverb | ParamTarget::Delay => None,
            };
        }
        let preset = self.live_rack_song()?.preset();
        match target {
            ParamTarget::Slot(id) => slot_of(preset.inserts(), id),
            ParamTarget::Reverb => Some(preset.reverb().clone()),
            ParamTarget::Delay => Some(preset.delay().clone()),
        }
    }

    pub(super) fn edit_live_params(
        &mut self,
        target: ParamTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(owner), Some(plugin)) = (self.live_rack_owner(), self.live_param_source(target))
        else {
            return;
        };
        self.live.rack.return_focus = window.focused(cx);
        self.live.rack.picker = None;
        self.live.rack.params = Some(ParamDraft {
            owner,
            target,
            plugin,
        });
        cx.notify();
    }

    fn apply_live_params(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retire_live_drafts(window, cx);
        let Some(draft) = self.live.rack.params.take() else {
            return;
        };
        let ParamDraft {
            owner,
            target,
            plugin,
        } = draft;
        if owner == Owner::Talk {
            if let ParamTarget::Slot(id) = target {
                self.change_live_talk(
                    |inserts, _| {
                        if let Some(slot) = inserts.iter_mut().find(|slot| slot.id == id) {
                            slot.plugin = plugin;
                        }
                    },
                    window,
                    cx,
                );
            }
        } else {
            self.change_live_preset(
                |parts| match target {
                    ParamTarget::Slot(id) => {
                        if let Some(slot) = parts.inserts.iter_mut().find(|slot| slot.id == id) {
                            slot.plugin = plugin;
                        }
                    }
                    ParamTarget::Reverb => parts.reverb = plugin,
                    ParamTarget::Delay => parts.delay = plugin,
                },
                window,
                cx,
            );
        }
        self.restore_live_rack_focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_live_params(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let draft = self.live.rack.params.as_ref()?;
        let (target, plugin) = (draft.target, draft.plugin.clone());
        let scope = Scope::Param(draft.owner, target);
        let Some(effect) = self
            .live_param_source(target)
            .and_then(|_| plugin.key().built_in())
        else {
            // The edited slot is gone.
            self.live.rack.params = None;
            return None;
        };
        let locale = Locale::get(cx);
        let can_edit = self.live_can_edit();
        let mut panel = column().child(heading(format!(
            "{} · {}",
            plugin.name(),
            copy::PARAMETERS.text(cx)
        )));
        for parameter in effect.parameters().filter(|p| p.band().is_none()) {
            if !fixed(parameter) {
                panel = panel
                    .child(self.live_parameter(parameter, scope, &plugin, can_edit, window, cx));
            }
        }
        if effect == BuiltInEffect::Equalizer {
            let states: Vec<EffectParameter> = effect
                .parameters()
                .filter(|p| p.band().is_some() && p.address() % 32 == 0)
                .collect();
            for &state in &states {
                let band = state.band().unwrap_or_default();
                let enabled = value_of(&plugin, state);
                if enabled == 0. {
                    continue;
                }
                panel = panel.child(
                    row()
                        .flex_wrap()
                        .child(heading(fx::band_title(locale, band + 1)))
                        .child(element(
                            ("live-band-on", band),
                            copy::BAND_ON.text(cx),
                            enabled == 1.,
                            can_edit,
                            cx,
                            move |app, _, cx| {
                                app.set_live_param(state, if enabled == 1. { 2. } else { 1. }, cx)
                            },
                        ))
                        .child(element(
                            ("live-band-delete", band),
                            copy::DELETE_BAND.text(cx),
                            false,
                            can_edit,
                            cx,
                            move |app, _, cx| app.set_live_param(state, 0., cx),
                        )),
                );
                for parameter in effect
                    .parameters()
                    .filter(|p| p.band() == Some(band) && p.address() % 32 != 0)
                {
                    panel = panel.child(
                        self.live_parameter(parameter, scope, &plugin, can_edit, window, cx),
                    );
                }
            }
            let free = states.into_iter().find(|&p| value_of(&plugin, p) == 0.);
            panel = panel.child(row().child(element(
                "live-band-add",
                copy::ADD_BAND.text(cx),
                false,
                can_edit && free.is_some(),
                cx,
                move |app, _, cx| {
                    if let Some(free) = free {
                        app.set_live_param(free, 1., cx);
                    }
                },
            )));
        }
        let changed = self.live_param_source(target).as_ref() != Some(&plugin);
        Some(
            panel.child(
                row()
                    .child(element(
                        "live-params-apply",
                        copy::APPLY.text(cx),
                        false,
                        changed && can_edit,
                        cx,
                        |app, window, cx| app.apply_live_params(window, cx),
                    ))
                    .child(element(
                        "live-params-cancel",
                        copy::CANCEL.text(cx),
                        false,
                        true,
                        cx,
                        |app, window, cx| {
                            app.live.rack.params = None;
                            app.restore_live_rack_focus(window, cx);
                            cx.notify();
                        },
                    )),
            ),
        )
    }

    fn set_live_param(&mut self, parameter: EffectParameter, value: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.live.rack.params.as_mut() {
            set_value(&mut draft.plugin, parameter, value);
            cx.notify();
        }
    }

    fn live_parameter(
        &mut self,
        parameter: EffectParameter,
        scope: Scope,
        plugin: &PluginState,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Locale::get(cx);
        let spec = parameter.spec();
        let value = value_of(plugin, parameter);
        let name = fx::parameter_name(locale, parameter);
        if spec.scale == Scale::Stepped {
            let choices: Vec<_> = (0..=spec.maximum as u8)
                .map(|step| {
                    let step = f32::from(step);
                    (
                        step_name(locale, parameter, step),
                        step == value,
                        Some((parameter, step as u8)),
                    )
                })
                .collect();
            let shown = step_name(locale, parameter, value);
            let accessible = format!("{name}: {shown}");
            let id = SharedString::from(format!("live-param-{}", parameter.address()));
            return row()
                .child(caption(name, cx))
                .child(
                    crate::output::choice_button(
                        crate::arrange::button(id, shown),
                        accessible,
                        choices,
                        !enabled,
                        |app, (parameter, step): (EffectParameter, u8), _, cx| {
                            app.set_live_param(parameter, f32::from(step), cx)
                        },
                        cx,
                    )
                    .into_any_element(),
                )
                .into_any_element();
        }
        let label = if spec.unit.is_empty() {
            name
        } else {
            format!("{name} ({})", spec.unit)
        };
        let logarithmic = spec.scale == Scale::Logarithmic;
        let bounds = Bounds {
            min: spec.minimum,
            max: spec.maximum,
            step: if logarithmic { 0.001 } else { 0.1 },
            logarithmic,
        };
        self.live_numeric(
            (
                Field::Param(parameter.effect().id(), parameter.address()),
                scope,
            ),
            label,
            (bounds, value),
            enabled,
            window,
            cx,
        )
        .into_any_element()
    }
}

fn step_name(locale: Locale, parameter: EffectParameter, value: f32) -> String {
    let index = value as usize;
    let message = match (
        parameter.effect(),
        parameter.band(),
        parameter.address() % 32,
    ) {
        (BuiltInEffect::Equalizer, Some(_), 1) => fx::SHAPES.get(index),
        (BuiltInEffect::Equalizer, Some(_), 5) => fx::SLOPES.get(index),
        (BuiltInEffect::Equalizer, Some(_), 6) => fx::PLACEMENTS.get(index),
        _ => None,
    };
    match message {
        Some(message) => message.in_locale(locale).to_owned(),
        None => {
            fx::mode_name(locale, parameter, value).map_or_else(|| number(value), str::to_owned)
        }
    }
}
