//! Numeric controls that take a drag or typed value, and the settings of a built-in effect.

use foil_project::session::effects::{BuiltInEffect, EffectParameter, Scale};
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
    input: Entity<InputState>,
    /// The value both controls show.
    shown: f32,
    bounds: Bounds,
    _subscriptions: [Subscription; 2],
}

impl Numeric {
    fn new(
        field: Field,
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
        let input = cx.new(|cx| InputState::new(window, cx).default_value(number(value)));
        let subscriptions = [
            cx.subscribe_in(&slider, window, move |app, _, event, window, cx| {
                let (value, commit) = match event {
                    SliderEvent::Change(value) => (value, false),
                    SliderEvent::Release(value) => (value, true),
                };
                if let SliderValue::Single(value) = value {
                    app.live_rack_value(field, *value, commit, window, cx);
                }
            }),
            cx.subscribe_in(&input, window, move |app, input, event, window, cx| {
                if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    return;
                }
                let typed = input.read(cx).value().trim().parse::<f32>().ok();
                let Some(control) = app.live.rack.numeric.get_mut(&field) else {
                    return;
                };
                let shown = control.shown;
                let Some(value) = typed
                    .filter(|value| value.is_finite())
                    .map(|value| value.clamp(bounds.min, bounds.max))
                else {
                    input.update(cx, |input, cx| input.set_value(number(shown), window, cx));
                    return;
                };
                // Unchanged text must not commit again when the field loses focus.
                if number(value) != number(shown) {
                    control.shown = f32::NAN;
                    app.live_rack_value(field, value, true, window, cx);
                }
                input.update(cx, |input, cx| input.set_value(number(value), window, cx));
            }),
        ];
        Self {
            slider,
            input,
            shown: value,
            bounds,
            _subscriptions: subscriptions,
        }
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
    /// A labelled slider with a field for typing the value.
    pub(super) fn live_numeric(
        &mut self,
        field: Field,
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
            .or_insert_with(|| Numeric::new(field, bounds, value, window, cx));
        debug_assert!(control.bounds.min == bounds.min && control.bounds.max == bounds.max);
        if control.shown != value {
            control.shown = value;
            control
                .slider
                .update(cx, |slider, cx| slider.set_value(value, window, cx));
            if !control.input.focus_handle(cx).is_focused(window) {
                control
                    .input
                    .update(cx, |input, cx| input.set_value(number(value), window, cx));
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
                        div().w_16().child(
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
                    Field::Talk | Field::Param(..) => {}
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
        let Some(plugin) = self.live_param_source(target) else {
            return;
        };
        self.live.rack.return_focus = window.focused(cx);
        self.live.rack.picker = None;
        self.live.rack.params = Some(ParamDraft { target, plugin });
        cx.notify();
    }

    fn apply_live_params(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.live.rack.params.take() else {
            return;
        };
        let ParamDraft { target, plugin } = draft;
        if self.live.rack.target == Target::Talk {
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
        let Some(effect) = self
            .live_param_source(target)
            .and_then(|_| plugin.key().built_in())
        else {
            // Another song or preset is shown now.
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
                panel = panel.child(self.live_parameter(parameter, &plugin, can_edit, window, cx));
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
                    panel =
                        panel.child(self.live_parameter(parameter, &plugin, can_edit, window, cx));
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
            Field::Param(parameter.effect().id(), parameter.address()),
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
