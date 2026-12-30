//! The reverb and delay editors: bypass, the delay's note and mode, and the parameters.

use super::EffectWindow;
use crate::{
    adjustment::Site,
    arrange::{FoilApp, column, row},
    messages::{Locale, adjustment, effects as m},
    theme::{MONO, Palette, palette, unit},
};
use foil_project::{
    session::{
        DeviceId, Param,
        effects::{BuiltInEffect, EffectParameter, delay_seconds},
    },
    time::MIDI_PPQ,
};
use gpui_kit::{prelude::*, *};
use uuid::Uuid;

/// Addresses of the delay's parameters. Note 0 leaves the time to Time.
const NOTE: u64 = 0;
const TIME: u64 = 1;
const MODE: u64 = 3;

impl EffectWindow {
    pub(super) fn spatial(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let DeviceId::Plugin(device) = self.device else {
            return Empty.into_any_element();
        };
        let parameters = self.effect.parameters();
        let p = palette(cx);
        let locale = Locale::get(cx);
        let bypass = self.bypass_button("spatial-bypass", cx);
        let delay = (self.effect == BuiltInEffect::Delay).then(|| {
            row()
                .gap_4()
                .children(self.delay_note(device, cx))
                .children(
                    self.mode_buttons(
                        BuiltInEffect::Delay.parameter(MODE),
                        ["delay-mode-stereo", "delay-mode-ping-pong"],
                        m::DELAY_MODES,
                        cx,
                    )
                    .map(|(buttons, _)| buttons),
                )
        });
        let rows: Vec<AnyElement> = self
            .app
            .update(cx, |app, cx| {
                parameters
                    // A choice is in the header, not on a slider.
                    .filter(|parameter| parameter.spec().automatable)
                    .map(|parameter| {
                        if let Some(value) = synced_time(app, device, parameter) {
                            return time_row(parameter, value, p, locale).into_any_element();
                        }
                        app.parameter_row(
                            Site::Effect,
                            Param::Effect { device, parameter },
                            &m::parameter_name(locale, parameter),
                            cx,
                        )
                        .min_w_0()
                        .into_any_element()
                    })
                    .collect()
            })
            .unwrap_or_default();

        column()
            .size_full()
            .min_h_0()
            .child(
                row()
                    .flex_none()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(p.hairline)
                    .children(bypass)
                    .children(delay),
            )
            .child(
                div()
                    .flex_none()
                    .grid()
                    .grid_cols(2)
                    .gap_x_4()
                    .gap_y_1()
                    .px_4()
                    .py_2()
                    .children(rows),
            )
            .into_any_element()
    }

    fn delay_note(&self, device: Uuid, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let app = self.app.upgrade()?;
        let parameter = BuiltInEffect::Delay.parameter(NOTE)?;
        let current = app.read(cx).value(Param::Effect { device, parameter })?;
        Self::choice_menu("delay-note", m::NOTE, parameter, &m::NOTES, current, cx)
    }
}

/// What to show for `parameter` if it is the time of a delay that follows the tempo.
fn synced_time(app: &FoilApp, device: Uuid, parameter: EffectParameter) -> Option<String> {
    if parameter.effect() != BuiltInEffect::Delay || parameter.address() != TIME {
        return None;
    }
    let note = Param::Effect {
        device,
        parameter: BuiltInEffect::Delay.parameter(NOTE)?,
    };
    let note = app.value(note).filter(|&note| note != 0.)?;
    let pulse = (app.transport.beat * MIDI_PPQ as f64).round() as u64;
    let bpm = app.session.tempo().bpm_at_pulse(pulse);
    let ms = 1_000. * delay_seconds(note, 0., bpm);
    Some(adjustment::effect_value(
        parameter,
        parameter.quantize(ms),
        true,
    ))
}

/// A readout in the place of the slider that the tempo takes over.
fn time_row(
    parameter: EffectParameter,
    value: String,
    p: Palette,
    locale: Locale,
) -> impl IntoElement {
    let name = m::parameter_name(locale, parameter);
    row()
        .id("delay-time")
        .test_support()
        .role(Role::Status)
        .aria_label(name.clone())
        .aria_value(value.clone())
        .h_6()
        .min_w_0()
        .gap_1()
        .child(div().text_color(p.secondary).child(name))
        .child(div().flex_1())
        .child(
            div()
                .min_w(unit(80.))
                .text_center()
                .font_family(MONO)
                .text_xs()
                .child(value),
        )
}
