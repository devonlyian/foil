//! The EQ editor around its graph: the top row, the selected band's controls and band management.

use super::{EffectWindow, graph::GraphState, spectrum::SpectrumMode};
use crate::{
    adjustment::Site,
    arrange::{button, column, row},
    messages::{Locale, Message, effects as m},
    theme::{palette, unit},
};
use foil_project::session::{
    ChannelId, Command, DeviceId, Param, Session,
    effects::{BuiltInEffect, EffectParameter},
};
use gpui_kit::{
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::Button,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use uuid::Uuid;

/// Items of a band, at the same offset from each band's first address.
pub(super) const STATE: u32 = 0;
pub(super) const SHAPE: u32 = 1;
pub(super) const FREQUENCY: u32 = 2;
pub(super) const GAIN: u32 = 3;
pub(super) const Q: u32 = 4;
pub(super) const SLOPE: u32 = 5;
pub(super) const PLACEMENT: u32 = 6;

const BAND_ENABLED: f32 = 1.;
const BAND_DISABLED: f32 = 2.;
const BELL: f32 = 0.;
const LOW_CUT: f32 = 3.;
const HIGH_CUT: f32 = 4.;
/// Where the add button puts a band.
const ADDED_FREQUENCY: f32 = 1_000.;

pub(super) struct EqState {
    /// The selected band, counted from 0.
    pub(super) selected: Option<usize>,
    /// The graph shows this many dB above and below 0. It is not saved.
    pub(super) range: f32,
    pub(super) graph: GraphState,
}

impl Default for EqState {
    fn default() -> Self {
        Self {
            selected: None,
            range: 12.,
            graph: GraphState::default(),
        }
    }
}

/// `band` counts from 0. `None` past the last band.
pub(super) fn band_parameter(band: usize, item: u32) -> Option<EffectParameter> {
    let band = u32::try_from(band).ok()?;
    BuiltInEffect::Equalizer.parameter(u64::from(32 * band.checked_add(1)? + item))
}

/// The lowest band that neither exists nor has a curve left over from an earlier one.
fn free_band(session: &Session, device: Uuid) -> Option<usize> {
    let curved = session
        .device_curves(device)
        .filter_map(|(address, _)| BuiltInEffect::Equalizer.parameter(address)?.band())
        .fold(0_u32, |bands, band| bands | 1 << band);
    (0..)
        .map_while(|band| Some((band, band_parameter(band, STATE)?)))
        .find(|&(band, parameter)| {
            curved & (1 << band) == 0
                && session.value(Param::Effect { device, parameter }) == Some(0.)
        })
        .map(|(band, _)| band)
}

/// The values of the selected band that its controls show as choices.
#[derive(Clone, Copy)]
struct SelectedBand {
    band: usize,
    state: f32,
    shape: f32,
    slope: f32,
    placement: f32,
}

impl EffectWindow {
    pub(super) fn equalizer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (Some(app), DeviceId::Plugin(device)) = (self.app.upgrade(), self.device) else {
            return Empty.into_any_element();
        };
        let (bypass, free, selected) = {
            let app = app.read(cx);
            let bypass = app
                .session
                .channels()
                .iter()
                .find(|channel| channel.inserts().contains(&self.device))
                .map(|channel| {
                    let channel = channel.id();
                    (channel, app.session.bypassed(channel, self.device))
                });
            let value = |band, item| {
                app.value(Param::Effect {
                    device,
                    parameter: band_parameter(band, item)?,
                })
            };
            // Undo, Redo and version changes can take the selected band away.
            let selected = self.eq.selected.and_then(|band| {
                Some(SelectedBand {
                    band,
                    state: value(band, STATE).filter(|&state| state != 0.)?,
                    shape: value(band, SHAPE)?,
                    slope: value(band, SLOPE)?,
                    placement: value(band, PLACEMENT)?,
                })
            });
            (bypass, free_band(&app.session, device).is_some(), selected)
        };

        let top = self.eq_toolbar(device, bypass, free, cx);
        let graph = self.graph(window, cx);
        let bottom = self.eq_band(device, selected, cx);
        let p = palette(cx);
        column()
            .size_full()
            .min_h_0()
            .child(top.border_b_1().border_color(p.hairline))
            .child(div().flex_1().min_h_0().child(graph))
            .child(bottom.border_t_1().border_color(p.hairline))
            .into_any_element()
    }

    /// A slider row of the main window's kind, owned by the app.
    fn eq_parameter(
        &self,
        device: Uuid,
        parameter: EffectParameter,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let label = m::parameter_name(Locale::get(cx), parameter);
        self.app
            .update(cx, |app, cx| {
                app.parameter_row(
                    Site::Effect,
                    Param::Effect { device, parameter },
                    &label,
                    cx,
                )
            })
            .ok()
    }

    fn eq_toolbar(
        &self,
        device: Uuid,
        bypass: Option<(ChannelId, bool)>,
        free: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let range = self.eq.range;
        let spectrum = match self.spectrum.mode() {
            SpectrumMode::Off => m::SPECTRUM_OFF,
            SpectrumMode::Output => m::SPECTRUM_OUTPUT,
            SpectrumMode::Both => m::SPECTRUM_BOTH,
        };
        let output = BuiltInEffect::Equalizer
            .parameter(0)
            .and_then(|parameter| self.eq_parameter(device, parameter, cx));
        row()
            .flex_none()
            .flex_wrap()
            .gap_4()
            .px_4()
            .py_2()
            .children(bypass.map(|(channel, bypassed)| {
                let label = if bypassed { m::BYPASSED } else { m::BYPASS }.in_locale(locale);
                button("eq-bypass", label)
                    .tab_stop(true)
                    .toggled(bypassed)
                    .selected(bypassed)
                    .when(bypassed, |button| button.text_color(p.warn))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let command = Command::Bypass(channel, this.device);
                        this.eq_execute(command, window, cx);
                    }))
            }))
            .child(
                row()
                    .gap_2()
                    .child(
                        button("eq-add-band", m::ADD_BAND.in_locale(locale))
                            .tab_stop(true)
                            .disabled(!free)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_band(ADDED_FREQUENCY, 0., window, cx);
                            })),
                    )
                    .when(!free, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(p.secondary)
                                .child(m::NO_FREE_BAND.in_locale(locale)),
                        )
                    }),
            )
            .child(
                row()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(m::RANGE.in_locale(locale)),
                    )
                    .children(
                        [
                            ("eq-range-6", 6.),
                            ("eq-range-12", 12.),
                            ("eq-range-30", 30.),
                        ]
                        .map(|(id, value)| {
                            button(id, format!("±{value} dB"))
                                .tab_stop(true)
                                .toggled(range == value)
                                .selected(range == value)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.eq.range = value;
                                    cx.notify();
                                }))
                        }),
                    ),
            )
            .child(
                button("eq-spectrum", spectrum.in_locale(locale))
                    .tab_stop(true)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.spectrum.cycle();
                        cx.notify();
                    })),
            )
            .children(output.map(|output| output.ml_auto().w(unit(260.))))
    }

    fn eq_band(&self, device: Uuid, selected: Option<SelectedBand>, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let locale = Locale::get(cx);
        // A fixed height keeps the graph still as the selection changes.
        let panel = column().flex_none().h(unit(80.)).px_4().py_2().gap_2();
        let Some(selected) = selected else {
            return panel.justify_center().items_center().child(
                div()
                    .text_sm()
                    .text_color(p.secondary)
                    .child(m::NO_BAND_SELECTED.in_locale(locale)),
            );
        };
        let SelectedBand {
            band,
            state,
            shape,
            slope,
            placement,
        } = selected;
        let enabled = state == BAND_ENABLED;
        let cut = shape == LOW_CUT || shape == HIGH_CUT;
        // Only bells, shelves and the tilt have a gain.
        let has_gain = matches!(shape as u8, 0..=2 | 7);
        let choices = row()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(m::band_title(locale, band + 1)),
            )
            .child(
                button(
                    "eq-band-enabled",
                    if enabled { m::BAND_ON } else { m::BAND_OFF }.in_locale(locale),
                )
                .tab_stop(true)
                .toggled(enabled)
                .selected(enabled)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let state = if enabled { BAND_DISABLED } else { BAND_ENABLED };
                    this.set_band_value(band, STATE, state, window, cx);
                })),
            )
            .children(Self::eq_choice(
                "eq-shape",
                m::SHAPE,
                band,
                SHAPE,
                &m::SHAPES,
                shape,
                cx,
            ))
            .children(
                cut.then(|| {
                    Self::eq_choice("eq-slope", m::SLOPE, band, SLOPE, &m::SLOPES, slope, cx)
                })
                .flatten(),
            )
            .children(Self::eq_choice(
                "eq-placement",
                m::PLACEMENT,
                band,
                PLACEMENT,
                &m::PLACEMENTS,
                placement,
                cx,
            ))
            .child(div().flex_1())
            .child(
                button("eq-delete-band", m::DELETE_BAND.in_locale(locale))
                    .tab_stop(true)
                    .on_click(cx.listener(|this, _, window, cx| this.delete_band(window, cx))),
            );
        let items = [Some(FREQUENCY), has_gain.then_some(GAIN), Some(Q)];
        let values = row().gap_4().children(
            items
                .into_iter()
                .flatten()
                .filter_map(|item| self.eq_parameter(device, band_parameter(band, item)?, cx))
                .map(|parameter| parameter.flex_1().min_w_0()),
        );
        panel.child(choices).child(values)
    }

    fn eq_choice(
        id: &'static str,
        title: Message,
        band: usize,
        item: u32,
        options: &'static [Message],
        value: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let locale = Locale::get(cx);
        let selected = value as usize;
        let label = options.get(selected)?.in_locale(locale);
        let view = cx.weak_entity();
        Some(
            Button::new(id)
                .outline()
                .xsmall()
                .compact()
                .h_6()
                .px_2()
                .label(label)
                .dropdown_caret(true)
                .tab_stop(true)
                .accessibility_label(m::choice(locale, title.in_locale(locale), label))
                .tooltip(title.in_locale(locale))
                .dropdown_menu(move |mut menu, _, _| {
                    for (index, option) in options.iter().enumerate() {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(option.in_locale(locale))
                                .checked(index == selected)
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.set_band_value(band, item, index as f32, window, cx);
                                    })
                                    .ok();
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn eq_execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.app
            .update(cx, |app, cx| app.execute(command, window, cx))
            .ok();
    }

    fn set_band_value(
        &mut self,
        band: usize,
        item: u32,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (DeviceId::Plugin(device), Some(parameter)) = (self.device, band_parameter(band, item))
        else {
            return;
        };
        self.eq_execute(
            Command::Set(Param::Effect { device, parameter }, value),
            window,
            cx,
        );
    }

    /// Adds a band in the lowest free slot and selects it. Its frequency picks the shape: a low
    /// cut below 30 Hz, a high cut above 16 kHz and a bell between.
    pub(super) fn add_band(
        &mut self,
        hz: f32,
        gain: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(app), DeviceId::Plugin(device)) = (self.app.upgrade(), self.device) else {
            return;
        };
        let Some(band) = free_band(&app.read(cx).session, device) else {
            return;
        };
        let shape = if hz < 30. {
            LOW_CUT
        } else if hz > 16_000. {
            HIGH_CUT
        } else {
            BELL
        };
        let gain = if shape == BELL { gain } else { 0. };
        // Every item, so that nothing of an earlier band in this slot survives.
        let values = [
            (STATE, BAND_ENABLED),
            (SHAPE, shape),
            (FREQUENCY, hz),
            (GAIN, gain),
            (Q, 1.),
            (SLOPE, 0.),
            (PLACEMENT, 0.),
        ]
        .into_iter()
        .filter_map(|(item, value)| {
            let parameter = band_parameter(band, item)?;
            Some((parameter, parameter.quantize(value)))
        })
        .collect();
        self.eq_execute(
            Command::SetEffect {
                device: self.device,
                values,
            },
            window,
            cx,
        );
        self.select_band(band, window, cx);
    }

    pub(super) fn select_band(&mut self, band: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.eq.selected = Some(band);
        let device = self.device;
        self.app
            .update(cx, |app, cx| {
                app.ensure_effect_controls(device, Some(band), window, cx)
            })
            .ok();
        cx.notify();
    }

    /// Removes the selected band. Focus goes to the window, as the band's point and controls are
    /// gone.
    pub(super) fn delete_band(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(band) = self.eq.selected.take() else {
            return;
        };
        self.focus.focus(window, cx);
        self.set_band_value(band, STATE, 0., window, cx);
        cx.notify();
    }
}
