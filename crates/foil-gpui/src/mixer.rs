use crate::{
    adjustment::{Site, ratio},
    app_assets::StudioIcon,
    arrange::{FoilApp, button, chrome_group, column, row, toolbar_icon_button},
    layout::{
        Dock, FOOTER_OUTPUT_WIDTH, FOOTER_OUTPUT_WITH_BUTTON_WIDTH, Layout, MIN_MIX_STRIPS,
        MIX_OVERVIEW_HEIGHT, MIX_STRIP_WIDTH, PANEL_HEADER_HEIGHT,
    },
    messages::{self, editor, mixer as m, timeline as track_copy},
    theme::{MONO, Palette, TITLE, palette, unit},
};
use foil_project::{
    review::{Block, ReviewState, Row, Status},
    session::{Channel, ChannelId, Clip, Command, DeviceId, Material, Param, editing::Selection},
    time::Time,
};
use gpui_kit::{
    assets::IconName,
    base::{FocusTrapElement, TestSupportExt},
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};

mod racks;
pub(crate) use racks::bind_keys;

use crate::browser::EffectDestination;

const BANK_BUTTON: f32 = 32.;
const SLOT: f32 = 24.;
const THUMB_INSET: f32 = 6.;
const SCALE: [(f32, &str); 6] = [
    (-48., "−48"),
    (-24., "−24"),
    (-12., "−12"),
    (-6., "−6"),
    (0., "0"),
    (6., "+6"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Density {
    Compact,
    Standard,
    Expanded,
}

impl Density {
    fn for_height(height: f32) -> Self {
        if height < 264. {
            Self::Compact
        } else if height < 336. {
            Self::Standard
        } else {
            Self::Expanded
        }
    }

    fn inline_slots(self) -> usize {
        match self {
            Self::Compact => 0,
            Self::Standard => 1,
            Self::Expanded => 2,
        }
    }

    fn fader_height(self, height: f32) -> f32 {
        // Name, pan, peak, gain and M/S, then one row per inline slot type.
        height - (5 + 2 * self.inline_slots()) as f32 * SLOT
    }
}

struct Bank {
    first: usize,
    visible: usize,
    last: usize,
}

impl Bank {
    fn new(width: f32, ordinary: usize, remembered_first: usize) -> Self {
        let room = width - MIX_STRIP_WIDTH;
        let visible = if room >= ordinary as f32 * MIX_STRIP_WIDTH {
            ordinary
        } else {
            ((room - 2. * BANK_BUTTON) / MIX_STRIP_WIDTH)
                .floor()
                .max(0.) as usize
        };
        let last = ordinary - visible;
        Self {
            first: remembered_first.min(last),
            visible,
            last,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayKind {
    Inserts,
    Sends,
    Send(ChannelId),
    Device(DeviceId),
}

struct Overlay {
    channel: ChannelId,
    kind: OverlayKind,
    focus: FocusHandle,
    trigger: FocusHandle,
    fallback: Option<FocusHandle>,
    // Opening an editor from the list replaces the surface, not its navigation path.
    return_slot: Option<(DeviceId, FocusHandle)>,
    return_send: Option<FocusHandle>,
}

pub(crate) struct Mixer {
    first: usize,
    wheel: f32,
    overview_folded: bool,
    show_event: bool,
    show_channel: bool,
    pub(crate) single_channel: bool,
    pub(crate) master_selected: bool,
    overlay: Option<Overlay>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            first: 0,
            wheel: 0.,
            overview_folded: false,
            show_event: true,
            show_channel: true,
            single_channel: false,
            master_selected: false,
            overlay: None,
        }
    }
}

impl Mixer {
    pub(crate) fn bank_start(&self) -> usize {
        self.first
    }

    pub(crate) fn set_bank_start(&mut self, first: usize) {
        self.first = first;
        self.wheel = 0.;
    }

    pub(crate) fn overlay_open(&self) -> bool {
        self.overlay.is_some()
    }

    fn shows(&self, channel: ChannelId, kind: OverlayKind) -> bool {
        self.overlay
            .as_ref()
            .is_some_and(|overlay| overlay.channel == channel && overlay.kind == kind)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceSite {
    Strip,
    Overview,
    Inspector,
    Slots,
    Dialog,
}

enum SlotList {
    Inserts(Option<Row>),
    Sends,
}

struct DeviceSlot<'a> {
    site: DeviceSite,
    channel: &'a Channel,
    device: DeviceId,
    eq: Option<Row>,
    room_for_value: bool,
}

impl DeviceSite {
    fn prefix(self) -> &'static str {
        match self {
            Self::Strip => "mix",
            Self::Overview => "overview",
            Self::Inspector => "inspector",
            Self::Slots => "slots",
            Self::Dialog => "device",
        }
    }
}

impl FoilApp {
    pub(crate) fn reveal_mix_channel(&mut self, id: ChannelId, window: &Window) {
        let Some(index) = self
            .session
            .channels()
            .iter()
            .filter(|channel| channel.id() != ChannelId::Master)
            .position(|channel| channel.id() == id)
        else {
            return;
        };
        let bank = Bank::new(
            self.layout(window).dock_width,
            self.session.channels().len() - 1,
            self.mixer.first,
        );
        if index < bank.first || index >= bank.first + bank.visible {
            self.mixer.first = index.min(bank.last);
        }
    }

    pub(crate) fn console_visible(&self, layout: Layout) -> bool {
        layout.show_dock && self.panels.dock == Some(Dock::Mix) && !self.mixer.single_channel
    }

    pub(crate) fn single_channel_visible(&self, layout: Layout) -> bool {
        layout.show_dock && self.panels.dock == Some(Dock::Mix) && self.mixer.single_channel
    }

    fn selected_mixer_channel(&self) -> Option<&Channel> {
        (self.selected != ChannelId::Master || self.mixer.master_selected)
            .then(|| self.session.channel(self.selected))
            .flatten()
    }

    pub(crate) fn channel_overview_open(&self, layout: Layout) -> bool {
        self.console_visible(layout) && !self.mixer.overview_folded && layout.routing_row_fits()
    }

    pub(crate) fn toggle_channel_overview(&mut self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.layout(window);
        if self.console_visible(layout) && layout.routing_row_fits() {
            self.mixer.overview_folded = !self.mixer.overview_folded;
            cx.notify();
        }
    }

    pub(crate) fn mixer(
        &self,
        layout: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        if layout.dock < MIN_MIX_STRIPS {
            return row()
                .h_full()
                .px_2()
                .bg(colors.console)
                .child(if self.mixer.single_channel {
                    m::SINGLE_CHANNEL.text(cx)
                } else {
                    messages::MIX.text(cx)
                })
                .into_any_element();
        }
        if self.mixer.single_channel {
            return self.single_mixer_channel(window, cx);
        }
        let overview = self.channel_overview_open(layout);
        let height = layout.dock - if overview { MIX_OVERVIEW_HEIGHT } else { 0. };
        let density = Density::for_height(height);
        let channels = self.session.channels();
        let bank = Bank::new(layout.dock_width, channels.len() - 1, self.mixer.first);
        let review = self.session.review(self.transport.beat);
        let strip_size = size(MIX_STRIP_WIDTH, height);
        let mut strips = row().items_stretch().flex_1().min_h_0();
        if bank.last != 0 {
            strips = strips.child(self.bank_button(&bank, false, cx));
        }
        for channel in channels
            .iter()
            .filter(|channel| channel.id() != ChannelId::Master)
            .skip(bank.first)
            .take(bank.visible)
        {
            strips =
                strips.child(self.channel_strip(channel, density, strip_size, review, window, cx));
        }
        let gap = div().flex_1().min_w_0();
        strips = strips.child(
            self.effect_drop_region(
                gap.id("mix-empty-bank")
                    .test_support()
                    .role(Role::Group)
                    .aria_label(m::ADD_FX.text(cx)),
                EffectDestination::Return,
                cx,
            ),
        );
        if bank.last != 0 {
            strips = strips.child(self.bank_button(&bank, true, cx));
        }
        if let Some(master) = self.session.channel(ChannelId::Master) {
            strips =
                strips.child(self.channel_strip(master, density, strip_size, review, window, cx));
        }
        column()
            .id("mixer-bank")
            .test_support()
            .role(Role::Group)
            .aria_label(messages::MIX.text(cx))
            .size_full()
            .bg(colors.console)
            .when(overview, |v| {
                v.child(self.channel_overview(review, window, cx))
            })
            .child(strips)
            .when(bank.last != 0, |v| {
                v.on_scroll(cx.listener(move |app, event: &ScrollEvent, window, cx| {
                    let step = unit(MIX_STRIP_WIDTH).to_pixels(window.rem_size());
                    let delta = event.delta.pixel_delta(step);
                    let delta = if delta.x.abs() > delta.y.abs() {
                        delta.x
                    } else {
                        delta.y
                    };
                    app.mixer.wheel -= delta / step;
                    let shifts = app.mixer.wheel.trunc();
                    app.mixer.wheel -= shifts;
                    if shifts != 0. {
                        let first = bank
                            .first
                            .saturating_add_signed(shifts as isize)
                            .min(bank.last);
                        if first != bank.first {
                            app.cancel_adjustment(window, cx);
                            app.mixer.first = first;
                            cx.notify();
                        }
                    }
                    cx.stop_propagation();
                }))
            })
            .into_any_element()
    }

    pub(crate) fn master_transport(
        &self,
        output: Option<Button>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let channel = self.session.channel(ChannelId::Master)?;
        let colors = palette(cx);
        let (levels, description) = if let Some(audio) = &self.audio {
            let meter = audio.meter(ChannelId::Master);
            let connected = audio.status.actual.is_some();
            (
                meter.sides.map(|side| m::finite_db(side.level_db)),
                m::sample_meter_description(
                    messages::Locale::get(cx),
                    channel.name(),
                    meter.sides.map(|side| m::finite_db(side.hold_db)),
                    connected,
                    meter.clipped,
                ),
            )
        } else {
            let levels = channel.levels();
            (
                levels,
                m::meter_description(messages::Locale::get(cx), channel.name(), levels),
            )
        };
        let rail = |level: Option<f32>| {
            div()
                .relative()
                .h_1()
                .w_full()
                .bg(colors.well)
                .when_some(level, |rail, db| {
                    let [green, amber, red] = meter_bands(db);
                    let band = |start, end, color| {
                        div()
                            .absolute()
                            .h_full()
                            .left(relative(start))
                            .w(relative(end - start))
                            .bg(color)
                    };
                    rail.child(band(0., green, colors.ok))
                        .when(amber > green, |rail| {
                            rail.child(band(green, amber, colors.warn))
                        })
                        .when(red > amber, |rail| {
                            rail.child(band(amber, red, colors.danger))
                        })
                })
        };
        let gain = Param::Gain(ChannelId::Master);
        Some(
            chrome_group(colors).child(
                column()
                    .w(unit(if output.is_some() {
                        FOOTER_OUTPUT_WITH_BUTTON_WIDTH
                    } else {
                        FOOTER_OUTPUT_WIDTH
                    }))
                    .gap(unit(2.))
                    .child(
                        column()
                            .id("master-output-meter")
                            .role(Role::Group)
                            .aria_label(description)
                            .gap(unit(1.))
                            .child(rail(levels[0]))
                            .child(rail(levels[1])),
                    )
                    .child(
                        row()
                            .gap_1()
                            .child(self.inline_slider(Site::Transport, gain, cx))
                            .children(
                                self.value(gain).and_then(|value| {
                                    self.readout(Site::Transport, gain, value, cx)
                                }),
                            )
                            .children(output),
                    ),
            ),
        )
    }

    fn single_mixer_channel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let selected = self.selected_mixer_channel();
        let name = selected.map_or_else(
            || m::SELECT_CHANNEL.text(cx).into(),
            |channel| SharedString::from(channel.shared_name()),
        );
        let view = cx.weak_entity();
        let selector = button("single-channel-select", name)
            .tab_stop(true)
            .dropdown_caret(true)
            .tooltip(m::SELECT_CHANNEL.text(cx))
            .dropdown_menu(move |mut menu, _, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let state = app.read(cx);
                let selected = state.selected_mixer_channel().map(Channel::id);
                for channel in state.session.channels() {
                    let id = channel.id();
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(SharedString::from(channel.shared_name()))
                            .checked(selected == Some(id))
                            .on_click(move |_, window, cx| {
                                view.update(cx, |app, cx| {
                                    app.select_channel(id, window, cx);
                                    app.reveal_timeline_channel(id, window);
                                    app.reveal_mix_channel(id, window);
                                    app.refresh_waveforms(window);
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                menu.scrollable(true)
            });
        let empty = m::NO_CHANNEL_SELECTED.text(cx);
        let content = selected.map_or_else(
            || {
                row()
                    .id("single-channel-empty")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(empty)
                    .flex_1()
                    .justify_center()
                    .text_color(colors.secondary)
                    .child(empty)
                    .into_any_element()
            },
            |channel| {
                let id = channel.id();
                let owner = keyed_focus(channel_id("single-channel-owner", id), false, window, cx);
                let mut inserts = section(m::INSERTS.text(cx), colors).flex_1().min_w_0();
                let review = eq_row(self.session.review(self.transport.beat), id);
                let demo = self.session.is_demo();
                for device in channel.inserts().iter().copied() {
                    if !demo {
                        inserts = inserts.child(self.au_insert_row(
                            DeviceSite::Overview,
                            channel,
                            device,
                            Some(&owner),
                            window,
                            cx,
                        ));
                        continue;
                    }
                    inserts = inserts.child(
                        row()
                            .gap_1()
                            .child(self.device_button(
                                DeviceSlot {
                                    site: DeviceSite::Overview,
                                    channel,
                                    device,
                                    eq: review.filter(|_| device == DeviceId::Eq),
                                    room_for_value: true,
                                },
                                Some(&owner),
                                window,
                                cx,
                            ))
                            .child(self.bypass_button(DeviceSite::Overview, channel, device, cx)),
                    );
                }
                let mut sends = section(m::SENDS.text(cx), colors).flex_1().min_w_0();
                for &(target, _) in channel.sends() {
                    if let Some(destination) = self.session.channel(target) {
                        sends = if demo {
                            sends.child(self.parameter_row(
                                Site::Strip,
                                Param::Send(id, target),
                                destination.name(),
                                cx,
                            ))
                        } else {
                            sends.child(self.au_send_row(
                                DeviceSite::Overview,
                                id,
                                destination,
                                &owner,
                                window,
                                cx,
                            ))
                        };
                    }
                }
                if !demo {
                    inserts = self.effect_drop_region(
                        inserts.child(self.rack_add(DeviceSite::Overview, id, false, cx)),
                        EffectDestination::Insert(id),
                        cx,
                    );
                    if id.is_source() {
                        sends = self.effect_drop_region(
                            sends.child(self.rack_add(DeviceSite::Overview, id, true, cx)),
                            EffectDestination::Send(id),
                            cx,
                        );
                    }
                }
                let levels = self.audio.as_ref().map_or_else(
                    || channel.levels(),
                    |audio| {
                        audio
                            .meter(id)
                            .sides
                            .map(|side| m::finite_db(side.level_db))
                    },
                );
                row()
                    .id("single-channel-scroll")
                    .items_start()
                    .track_focus(&owner)
                    .gap_3()
                    .p_2()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .child(
                        section(m::TRACK.text(cx), colors)
                            .w(unit(192.))
                            .flex_none()
                            .child(self.parameter_row(
                                Site::Strip,
                                Param::Gain(id),
                                m::GAIN.text(cx),
                                cx,
                            ))
                            .child(self.parameter_row(
                                Site::Strip,
                                Param::Pan(id),
                                m::PAN.text(cx),
                                cx,
                            ))
                            .child(
                                row()
                                    .gap_1()
                                    .child(self.channel_toggle(
                                        "single-channel",
                                        channel,
                                        false,
                                        cx,
                                    ))
                                    .when(id.is_source(), |r| {
                                        r.child(self.channel_toggle(
                                            "single-channel",
                                            channel,
                                            true,
                                            cx,
                                        ))
                                    })
                                    .child(div().h_8().child(meter(levels, [None; 2], colors))),
                            ),
                    )
                    .child(inserts.when(demo && channel.inserts().is_empty(), |v| {
                        v.child(empty_slot(colors, cx))
                    }))
                    .when(demo || id.is_source(), |r| {
                        r.child(sends.when(demo && channel.sends().is_empty(), |v| {
                            v.child(empty_slot(colors, cx))
                        }))
                    })
                    .when(matches!(id, ChannelId::Fx(_)), |r| {
                        r.child(self.remove_return(DeviceSite::Overview, id, cx))
                    })
                    .into_any_element()
            },
        );
        column()
            .id("single-channel-panel")
            .test_support()
            .role(Role::Group)
            .aria_label(m::SINGLE_CHANNEL.text(cx))
            .size_full()
            .bg(colors.console)
            .child(content)
            .child(
                row()
                    .h(unit(PANEL_HEADER_HEIGHT))
                    .px_2()
                    .flex_none()
                    .bg(colors.main_strip)
                    .child(selector),
            )
            .into_any_element()
    }

    fn bank_button(&self, bank: &Bank, later: bool, cx: &mut Context<Self>) -> Div {
        let target = if later {
            (bank.first + 1).min(bank.last)
        } else {
            bank.first.saturating_sub(1)
        };
        let (id, icon, name) = if later {
            ("mix-next", IconName::ChevronRight, m::SHOW_NEXT.text(cx))
        } else {
            (
                "mix-previous",
                IconName::ChevronLeft,
                m::SHOW_PREVIOUS.text(cx),
            )
        };
        let colors = palette(cx);
        row()
            .w(unit(BANK_BUTTON))
            .flex_none()
            .justify_center()
            .border_b_1()
            .border_color(colors.hairline)
            .child(
                icon_button(id, icon, name)
                    .disabled(target == bank.first)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.cancel_adjustment(window, cx);
                        app.mixer.set_bank_start(target);
                        cx.notify();
                    })),
            )
    }

    fn channel_strip(
        &self,
        channel: &Channel,
        density: Density,
        strip_size: Size<f32>,
        review: Option<ReviewState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = channel.id();
        let colors = palette(cx);
        let selected = self.selected == id;
        let eq = eq_row(review, id);
        let gain = Param::Gain(id);
        let pan = Param::Pan(id);
        let master = id == ChannelId::Master;
        let name_id = channel_id("mix-channel", id);
        let owner = keyed_focus(name_id.clone(), true, window, cx);
        let label = SharedString::from(channel.shared_name());
        let name = Button::new(name_id)
            .ghost()
            .xsmall()
            .compact()
            .h_6()
            .w_full()
            .px_1()
            .accessibility_label(label.clone())
            .tooltip(label.clone())
            .track_focus(&owner)
            .selected(selected)
            .when(selected || master, |b| b.font_weight(FontWeight::SEMIBOLD))
            .when(selected, |b| b.border_1().border_color(colors.secondary))
            .child(
                row()
                    .gap_1()
                    .min_w_0()
                    .when(id.is_source(), |r| {
                        r.child(
                            div()
                                .size_1()
                                .flex_none()
                                .rounded_full()
                                .bg(colors.track(id).0),
                        )
                    })
                    .when(!id.is_source() && !master, |r| {
                        r.child(div().text_color(colors.secondary).child(m::FX.text(cx)))
                    })
                    .child(div().text_ellipsis().child(label)),
            )
            .on_click(cx.listener(move |app, _, window, cx| {
                app.cancel_adjustment(window, cx);
                app.select_channel(id, window, cx);
                app.reveal_timeline_channel(id, window);
                app.refresh_waveforms(window);
                cx.notify();
            }));
        let mut strip = column()
            .id(channel_id("mix-strip", id))
            .test_support()
            .w(unit(strip_size.width))
            .h_full()
            .flex_none()
            .px(unit(2.))
            .border_r_1()
            .border_color(colors.hairline)
            .when(id == ChannelId::Reverb || master, |v| {
                v.border_l_1().border_color(colors.outline)
            })
            .when(master, |v| v.border_r_0().bg(colors.main_strip))
            .child(name);

        let demo = self.session.is_demo();
        if !demo {
            let slots = density.inline_slots();
            if slots == 0 {
                strip = strip.child(
                    insert_row(colors, true)
                        .child(self.rack_count(
                            DeviceSite::Strip,
                            channel,
                            false,
                            &owner,
                            window,
                            cx,
                        ))
                        .when(id.is_source(), |row| {
                            row.child(self.rack_count(
                                DeviceSite::Strip,
                                channel,
                                true,
                                &owner,
                                window,
                                cx,
                            ))
                        })
                        .children(
                            self.value(pan)
                                .and_then(|value| self.readout(Site::Strip, pan, value, cx))
                                .map(|button| button.px_0().flex_1()),
                        ),
                );
            } else {
                for ix in 0..slots {
                    let device = channel.inserts().get(ix).copied();
                    let add = device.is_none() && ix == channel.inserts().len();
                    let more = ix + 1 == slots && device.is_some();
                    strip = strip.child(
                        self.effect_drop_region(
                            insert_row(colors, ix == 0)
                                .when_some(device, |row, device| {
                                    row.child(self.au_insert_row(
                                        DeviceSite::Strip,
                                        channel,
                                        device,
                                        Some(&owner),
                                        window,
                                        cx,
                                    ))
                                })
                                .when(add, |row| {
                                    row.child(self.rack_add(DeviceSite::Strip, id, false, cx))
                                })
                                .when(more, |row| {
                                    row.child(self.rack_count(
                                        DeviceSite::Strip,
                                        channel,
                                        false,
                                        &owner,
                                        window,
                                        cx,
                                    ))
                                }),
                            EffectDestination::Insert(id),
                            cx,
                        ),
                    );
                }
                for ix in 0..slots {
                    let destination = channel
                        .sends()
                        .get(ix)
                        .and_then(|&(target, _)| self.session.channel(target));
                    let add =
                        id.is_source() && destination.is_none() && ix == channel.sends().len();
                    let more = ix + 1 == slots && destination.is_some();
                    let rack = row()
                        .h_6()
                        .min_w_0()
                        .flex_none()
                        .when_some(destination, |row, destination| {
                            row.child(self.au_send_row(
                                DeviceSite::Strip,
                                id,
                                destination,
                                &owner,
                                window,
                                cx,
                            ))
                        })
                        .when(add, |row| {
                            row.child(self.rack_add(DeviceSite::Strip, id, true, cx))
                        })
                        .when(more, |row| {
                            row.child(self.rack_count(
                                DeviceSite::Strip,
                                channel,
                                true,
                                &owner,
                                window,
                                cx,
                            ))
                        });
                    strip = strip.child(if id.is_source() {
                        self.effect_drop_region(rack, EffectDestination::Send(id), cx)
                    } else {
                        rack
                    });
                }
                strip = strip.child(self.parameter_row(Site::Strip, pan, m::PAN.text(cx), cx));
            }
        } else if density == Density::Compact {
            strip = strip.child(
                insert_row(colors, true)
                    .child(self.slot_button(
                        channel,
                        SlotList::Inserts(eq),
                        None,
                        &owner,
                        window,
                        cx,
                    ))
                    .child(self.slot_button(channel, SlotList::Sends, None, &owner, window, cx))
                    .children(
                        self.value(pan)
                            .and_then(|value| self.readout(Site::Strip, pan, value, cx))
                            .map(|button| button.px_0().flex_1()),
                    ),
            );
        } else {
            let slots = density.inline_slots();
            for ix in 0..slots {
                let more = (ix + 1 == slots && channel.inserts().len() > slots)
                    .then(|| channel.inserts().len() - slots);
                strip = strip.child(insert_row(colors, ix == 0).when_some(
                    channel.inserts().get(ix).copied(),
                    |r, device| {
                        r.child(self.device_button(
                            DeviceSlot {
                                site: DeviceSite::Strip,
                                channel,
                                device,
                                eq: eq.filter(|_| device == DeviceId::Eq),
                                room_for_value: more.is_none(),
                            },
                            Some(&owner),
                            window,
                            cx,
                        ))
                        .child(self.bypass_button(DeviceSite::Strip, channel, device, cx))
                        .when_some(more, |r, count| {
                            r.child(self.slot_button(
                                channel,
                                SlotList::Inserts(None),
                                Some(count),
                                &owner,
                                window,
                                cx,
                            ))
                        })
                    },
                ));
            }
            for ix in 0..slots {
                let more = (ix + 1 == slots && channel.sends().len() > slots)
                    .then(|| channel.sends().len() - slots);
                strip = strip.child(
                    row().h_6().flex_none().when_some(
                        channel
                            .sends()
                            .get(ix)
                            .and_then(|&(id, _)| self.session.channel(id)),
                        |r, destination| {
                            let send = Param::Send(id, destination.id());
                            r.child(
                                div()
                                    .text_color(colors.secondary)
                                    .child(SharedString::from(m::send_short(destination))),
                            )
                            .child(if more.is_some() {
                                div().flex_1().into_any_element()
                            } else {
                                self.inline_slider(Site::Strip, send, cx).into_any_element()
                            })
                            .children(
                                self.value(send)
                                    .and_then(|value| self.readout(Site::Strip, send, value, cx))
                                    .map(|button| button.px_0()),
                            )
                            .when_some(more, |r, count| {
                                r.child(self.slot_button(
                                    channel,
                                    SlotList::Sends,
                                    Some(count),
                                    &owner,
                                    window,
                                    cx,
                                ))
                            })
                        },
                    ),
                );
            }
            strip = strip.child(self.parameter_row(Site::Strip, pan, m::PAN.text(cx), cx));
        }
        let (levels, holds, peak, description, connected, clipped) =
            if let Some(audio) = &self.audio {
                let meter = audio.meter(id);
                let levels = meter.sides.map(|side| m::finite_db(side.level_db));
                let holds = meter.sides.map(|side| m::finite_db(side.hold_db));
                let connected = audio.status.actual.is_some();
                (
                    levels,
                    holds,
                    m::sample_peak(
                        crate::messages::Locale::get(cx),
                        connected,
                        meter.number_db(),
                    ),
                    m::sample_meter_description(
                        crate::messages::Locale::get(cx),
                        channel.name(),
                        holds,
                        connected,
                        meter.clipped,
                    ),
                    connected,
                    meter.clipped,
                )
            } else {
                let levels = channel.levels();
                (
                    levels,
                    levels,
                    channel
                        .peak_dbfs()
                        .map_or_else(|| m::SILENCE.text(cx).into(), m::peak),
                    m::meter_description(crate::messages::Locale::get(cx), channel.name(), levels),
                    true,
                    false,
                )
            };
        let limiter_bypassed = demo && master && self.session.bypassed(id, DeviceId::Limiter);
        let peak_row = row()
            .id(channel_id("mix-peak", id))
            .test_support()
            .role(Role::Group)
            .aria_label(description)
            .h_6()
            .flex_none()
            .justify_end()
            .gap_1()
            .child(div().font_family(MONO).text_color(colors.text).child(peak))
            .when(connected, |d| {
                d.child(div().text_color(colors.secondary).child(if demo && master {
                    if limiter_bypassed {
                        m::LIMITER_BYPASSED.text(cx)
                    } else {
                        m::LIMITER_SHORT.text(cx)
                    }
                } else {
                    m::LEVEL_UNIT.text(cx)
                }))
            })
            .when(demo, |d| {
                d.child(
                    div()
                        .size_2()
                        .flex_none()
                        .border_1()
                        .border_color(colors.outline)
                        .bg(colors.well),
                )
            })
            .when(!demo, |d| {
                let label =
                    m::clip_latch(crate::messages::Locale::get(cx), channel.name(), clipped);
                let latch_id = channel_id("mix-clip-latch", id);
                let focus = keyed_focus(latch_id.clone(), true, window, cx);
                d.child(
                    button(latch_id, if clipped { "!" } else { " " })
                        .outline()
                        .track_focus(&focus)
                        .w_6()
                        .flex_none()
                        .accessibility_label(label.clone())
                        .tooltip(label)
                        .toggled(clipped)
                        .bg(if clipped { colors.danger } else { colors.well })
                        .text_color(if clipped {
                            colors.on_danger
                        } else {
                            colors.secondary
                        })
                        .on_click(cx.listener(move |app, _, window, cx| {
                            focus.focus(window, cx);
                            app.reset_meter(id, cx);
                        })),
                )
            });
        strip
            .child(peak_row)
            .child(
                row()
                    .items_stretch()
                    .h(unit(density.fader_height(strip_size.height)))
                    .flex_none()
                    .child(div().w(unit(28.)).flex_none().child(self.slider(
                        Site::Strip,
                        gain,
                        true,
                        cx,
                    )))
                    .child(scale_labels(density, colors))
                    .child(meter(levels, holds, colors)),
            )
            .child(
                row()
                    .h_6()
                    .flex_none()
                    .justify_center()
                    .children(
                        self.value(gain)
                            .and_then(|value| self.readout(Site::Strip, gain, value, cx))
                            .map(|button| {
                                button.when(selected || master, |b| {
                                    b.font_weight(FontWeight::SEMIBOLD)
                                })
                            }),
                    )
                    .child(
                        div()
                            .text_color(colors.secondary)
                            .child(m::GAIN_UNIT.text(cx)),
                    ),
            )
            .child(
                row()
                    .h_6()
                    .flex_none()
                    .justify_center()
                    .gap_1()
                    .child(self.channel_toggle("mix", channel, false, cx).xsmall())
                    .children(
                        (master && !demo)
                            .then(|| self.direct_monitor_button(cx))
                            .flatten()
                            .map(|button| button.xsmall()),
                    )
                    .when(id.is_source(), |r| {
                        r.child(self.channel_toggle("mix", channel, true, cx).xsmall())
                    }),
            )
            .into_any_element()
    }

    pub(crate) fn channel_toggle(
        &self,
        region: &'static str,
        channel: &Channel,
        solo: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let colors = palette(cx);
        let id = channel.id();
        let (key, label, name, active, fill, ink) = if solo {
            (
                "solo",
                "S",
                track_copy::SOLO.text(cx),
                self.session.solo(id),
                colors.solo,
                colors.on_signal,
            )
        } else {
            (
                "mute",
                "M",
                track_copy::MUTE.text(cx),
                self.session.muted(id),
                colors.danger,
                colors.on_danger,
            )
        };
        use foil_project::review::music::{ChannelProperty, MusicChangeKey};
        let property = if solo {
            ChannelProperty::Solo
        } else {
            ChannelProperty::Mute
        };
        let proposed = self.comparison_parameter_mark(MusicChangeKey::Channel(id, property), cx);
        let mut desc = m::panel_title(channel.name(), name);
        if let Some(mark) = &proposed {
            desc.push_str(" · ");
            desc.push_str(mark);
        }
        let glyph: SharedString = match (proposed.is_some(), solo) {
            (true, true) => "SΔ",
            (true, false) => "MΔ",
            (false, _) => label,
        }
        .into();
        button(SharedString::from(format!("{region}-{key}-{id:?}")), glyph)
            .accessibility_label(desc.clone())
            .tooltip(desc)
            .toggled(active)
            .selected(active)
            .when(active, |b| {
                b.bg(fill).text_color(ink).font_weight(FontWeight::SEMIBOLD)
            })
            .when(proposed.is_some(), |b| {
                b.border_1().border_dashed().border_color(colors.ink)
            })
            .on_click(cx.listener(move |app, _, window, cx| {
                let command = if solo {
                    Command::Solo(id)
                } else {
                    Command::Mute(id)
                };
                app.execute(command, window, cx);
            }))
    }

    fn channel_overview(
        &self,
        review: Option<ReviewState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = palette(cx);
        let id = self.selected;
        let Some(channel) = self.session.channel(id) else {
            return div();
        };
        if !self.session.is_demo() {
            let owner = keyed_focus(channel_id("overview-route", id), false, window, cx);
            let route = self.audio_route(channel);
            let label = if let Some(clip) = self.selected_clip()
                && let Some(gain) = self.value(clip.param())
                && let Some((metadata, bounds)) = self.audio_source_detail(clip, cx)
            {
                m::overview_source(
                    crate::messages::Locale::get(cx),
                    &route,
                    &metadata,
                    &bounds,
                    gain,
                )
            } else {
                route
            };
            return row()
                .h(unit(MIX_OVERVIEW_HEIGHT))
                .flex_none()
                .px_2()
                .gap_2()
                .border_b_1()
                .border_color(colors.hairline)
                .child(
                    icon_button(
                        "channel-overview",
                        IconName::ChevronDown,
                        messages::CHANNEL_OVERVIEW.text(cx),
                    )
                    .aria_expanded(true)
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.toggle_channel_overview(window, cx);
                        app.focus.focus(window, cx);
                    })),
                )
                .child(
                    div()
                        .id("audio-channel-route")
                        .test_support()
                        .track_focus(&owner)
                        .role(Role::Label)
                        .aria_label(label.clone())
                        .min_w_0()
                        .truncate()
                        .text_color(colors.secondary)
                        .child(label),
                )
                .child(self.rack_count(DeviceSite::Overview, channel, false, &owner, window, cx))
                .when(id.is_source(), |row| {
                    row.child(self.rack_count(
                        DeviceSite::Overview,
                        channel,
                        true,
                        &owner,
                        window,
                        cx,
                    ))
                });
        }
        let owner_id = channel_id("overview-channel", id);
        let owner = keyed_focus(owner_id.clone(), false, window, cx);
        let eq = eq_row(review, id);
        let mut route = row().gap_1().flex_1().min_w_0().child(
            div()
                .text_color(colors.secondary)
                .whitespace_nowrap()
                .text_ellipsis()
                .child(channel.input()),
        );
        for device in channel.inserts().iter().copied() {
            route = route.child(route_arrow(colors)).child(
                row()
                    .flex_none()
                    .child(self.device_button(
                        DeviceSlot {
                            site: DeviceSite::Overview,
                            channel,
                            device,
                            eq: eq.filter(|_| device == DeviceId::Eq),
                            room_for_value: true,
                        },
                        Some(&owner),
                        window,
                        cx,
                    ))
                    .child(self.bypass_button(DeviceSite::Overview, channel, device, cx)),
            );
        }
        let tag =
            eq.and_then(|row| track_copy::review_block(crate::messages::Locale::get(cx), row));
        row()
            .h(unit(MIX_OVERVIEW_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(colors.hairline)
            .child(
                icon_button(
                    "channel-overview",
                    IconName::ChevronDown,
                    messages::CHANNEL_OVERVIEW.text(cx),
                )
                .aria_expanded(true)
                .on_click(cx.listener(|app, _, window, cx| {
                    app.toggle_channel_overview(window, cx);
                    app.focus.focus(window, cx);
                })),
            )
            .child(div().child(messages::CHANNEL_OVERVIEW.text(cx)))
            .child(
                div()
                    .id(owner_id)
                    .track_focus(&owner)
                    .focus_visible(|d| d.bg(colors.selected).text_color(colors.ink))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(channel.shared_name())),
            )
            .child(
                route.child(route_arrow(colors)).children(
                    self.route_destination(id, cx)
                        .map(|label| div().whitespace_nowrap().child(label)),
                ),
            )
            .when_some(tag, |r, reason| {
                r.child(div().text_color(colors.secondary).child(reason))
            })
    }

    fn audio_route(&self, channel: &Channel) -> String {
        if channel.id() == ChannelId::Master {
            m::master_route(channel.name())
        } else {
            let file = self.selected_clip().and_then(|clip| {
                let Material::Wav(media) = clip.material() else {
                    return None;
                };
                self.session
                    .media(*media)?
                    .fingerprint()
                    .path()
                    .file_name()?
                    .to_str()
            });
            m::track_route(file, channel.name())
        }
    }

    fn audio_source_detail(&self, clip: &Clip, cx: &App) -> Option<(String, String)> {
        let Material::Wav(id) = clip.material() else {
            return None;
        };
        let media = self.session.media(*id)?.fingerprint();
        let time = Time::from_frames(media.total_frames(), media.rate_hz()).ok()?;
        Some((
            m::source_info(
                crate::messages::Locale::get(cx),
                media.rate_hz(),
                media.channels(),
                time,
            ),
            m::clip_source(crate::messages::Locale::get(cx), clip.source_time_range()?),
        ))
    }

    pub(crate) fn inspector(
        &self,
        _: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let event_toggle = inspector_toggle(
            "inspector-show-event",
            StudioIcon::InspectorEvent,
            m::SHOW_EVENT_INSPECTOR.text(cx),
            self.mixer.show_event,
            cx,
        )
        .on_click(cx.listener(|app, _, _, cx| {
            app.mixer.show_event = !app.mixer.show_event;
            cx.notify();
        }));
        let channel_toggle = inspector_toggle(
            "inspector-show-channel",
            StudioIcon::InspectorChannel,
            m::SHOW_CHANNEL_STRIP.text(cx),
            self.mixer.show_channel,
            cx,
        )
        .on_click(cx.listener(|app, _, _, cx| {
            app.mixer.show_channel = !app.mixer.show_channel;
            cx.notify();
        }));
        let panel = column()
            .id("inspector-panel")
            .test_support()
            .size_full()
            .min_h_0()
            .bg(colors.panel)
            .border_r_1()
            .border_color(colors.hairline)
            .child(
                row()
                    .flex_none()
                    .h(unit(PANEL_HEADER_HEIGHT))
                    .px_3()
                    .gap_2()
                    .justify_between()
                    .bg(colors.header)
                    .border_b_1()
                    .border_color(colors.hairline)
                    .child(
                        div()
                            .id("inspector-heading")
                            .test_support()
                            .role(Role::Heading)
                            .aria_label(messages::INSPECTOR.text(cx))
                            .min_w_0()
                            .truncate()
                            .font_family(TITLE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(messages::INSPECTOR.text(cx)),
                    )
                    .child(
                        row()
                            .flex_none()
                            .gap_1()
                            .child(event_toggle)
                            .child(channel_toggle),
                    ),
            );

        let Some(channel) = self.selected_mixer_channel() else {
            return panel
                .child(
                    div()
                        .p_3()
                        .text_center()
                        .text_color(colors.secondary)
                        .child(m::NO_TRACK_SELECTED.text(cx)),
                )
                .into_any_element();
        };
        let id = channel.id();
        let name_id = channel_id("inspector-channel", id);
        let owner = keyed_focus(name_id.clone(), false, window, cx);
        let name = SharedString::from(channel.shared_name());
        panel
            .child(
                row()
                    .flex_none()
                    .h_6()
                    .px_3()
                    .gap_2()
                    .child(div().flex_none().w(unit(2.)).h_4().bg(colors.track(id).0))
                    .child(
                        div()
                            .id(name_id)
                            .test_support()
                            .track_focus(&owner)
                            .focus_visible(|d| d.bg(colors.selected).text_color(colors.ink))
                            .role(Role::Label)
                            .aria_label(name.clone())
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_xs()
                            .tooltip({
                                let name = name.clone();
                                move |window, cx| Tooltip::new(name.clone()).build(window, cx)
                            })
                            .child(name),
                    ),
            )
            .child(
                column()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .id("inspector-scroll")
                    .child(self.inspector_track_settings(channel, cx).px_3().py_1())
                    .when(self.mixer.show_event, |body| {
                        body.child(self.inspector_event(cx).px_3().py_1())
                    })
                    .when(self.mixer.show_channel, |body| {
                        body.child(div().flex_1()).child(
                            self.inspector_channel_strip(channel, &owner, window, cx)
                                .px_3()
                                .py_1(),
                        )
                    }),
            )
            .into_any_element()
    }

    fn inspector_track_settings(&self, channel: &Channel, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let id = channel.id();
        let settings = column().flex_none().gap_2();
        if self.session.is_demo() {
            return settings.child(
                row()
                    .justify_between()
                    .child(div().text_color(colors.secondary).child(channel.input()))
                    .child(route_arrow(colors))
                    .children(self.route_destination(id, cx)),
            );
        }
        settings
            .child(
                div()
                    .text_color(colors.secondary)
                    .child(self.audio_route(channel)),
            )
            .when(channel.is_audio_track(), |settings| {
                use crate::messages::recording as rec;
                let route = self.recording.track(id).map_or_else(
                    || rec::NO_ROUTE.text(cx).to_owned(),
                    |mapping| rec::route(crate::messages::Locale::get(cx), mapping.route()),
                );
                settings.child(
                    section(rec::RECORDING_INPUT.text(cx), colors)
                        .child(div().text_color(colors.secondary).child(route))
                        .child(
                            button("inspector-recording-setup", rec::SETUP.text(cx))
                                .tab_stop(true)
                                .disabled(self.recording_busy())
                                .on_click(cx.listener(move |app, _, w, cx| {
                                    app.open_recording_setup(Some(id), w, cx)
                                })),
                        ),
                )
            })
    }

    fn inspector_channel_strip(
        &self,
        channel: &Channel,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = palette(cx);
        let id = channel.id();
        let eq = eq_row(self.session.review(self.transport.beat), id);
        let mut routing = section(m::INSERTS.text(cx), colors);
        let demo = self.session.is_demo();
        for (ix, device) in channel.inserts().iter().copied().enumerate() {
            if !demo {
                routing = routing.child(self.au_insert_row(
                    DeviceSite::Inspector,
                    channel,
                    device,
                    Some(owner),
                    window,
                    cx,
                ));
                continue;
            }
            routing = routing.child(
                row()
                    .h_6()
                    .gap_1()
                    .child(slot_number(ix, colors))
                    .child(self.device_button(
                        DeviceSlot {
                            site: DeviceSite::Inspector,
                            channel,
                            device,
                            eq: None,
                            room_for_value: true,
                        },
                        Some(owner),
                        window,
                        cx,
                    ))
                    .child(self.bypass_button(DeviceSite::Inspector, channel, device, cx)),
            );
            if let Some(change) = eq.filter(|_| device == DeviceId::Eq) {
                routing = routing.child(self.eq_summary(change, colors, cx));
            }
        }
        let mut sends = section(m::SENDS.text(cx), colors);
        for &(destination, _) in channel.sends() {
            if let Some(destination) = self.session.channel(destination) {
                sends = if demo {
                    sends.child(self.parameter_row(
                        Site::Inspector,
                        Param::Send(id, destination.id()),
                        destination.name(),
                        cx,
                    ))
                } else {
                    sends.child(self.au_send_row(
                        DeviceSite::Inspector,
                        id,
                        destination,
                        owner,
                        window,
                        cx,
                    ))
                };
            }
        }
        let strip = column().flex_none().gap_2();
        let strip = if demo {
            strip
                .child(routing.when(channel.inserts().is_empty(), |v| {
                    v.child(empty_slot(colors, cx))
                }))
                .child(sends.when(channel.sends().is_empty(), |v| {
                    v.child(empty_slot(colors, cx))
                }))
        } else {
            strip
                .child(self.effect_drop_region(
                    routing.child(self.rack_add(DeviceSite::Inspector, id, false, cx)),
                    EffectDestination::Insert(id),
                    cx,
                ))
                .when(id.is_source(), |panel| {
                    panel.child(self.effect_drop_region(
                        sends.child(self.rack_add(DeviceSite::Inspector, id, true, cx)),
                        EffectDestination::Send(id),
                        cx,
                    ))
                })
                .when(matches!(id, ChannelId::Fx(_)), |panel| {
                    panel.child(self.remove_return(DeviceSite::Inspector, id, cx))
                })
        };
        let levels = self.audio.as_ref().map_or_else(
            || channel.levels(),
            |audio| {
                audio
                    .meter(id)
                    .sides
                    .map(|side| m::finite_db(side.level_db))
            },
        );
        strip
            .child(self.parameter_row(Site::Inspector, Param::Gain(id), m::GAIN.text(cx), cx))
            .child(self.parameter_row(Site::Inspector, Param::Pan(id), m::PAN.text(cx), cx))
            .child(
                row()
                    .gap_2()
                    .child(self.channel_toggle("inspector", channel, false, cx))
                    .when(id.is_source(), |row| {
                        row.child(self.channel_toggle("inspector", channel, true, cx))
                    })
                    .child(div().h_6().child(meter(levels, [None; 2], colors))),
            )
    }

    fn inspector_event(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let content = column().flex_none().gap_2();
        let clip_selection = self
            .clip_edit
            .as_ref()
            .and_then(|editing| editing.selection.as_ref());
        if let Some(Selection::Range { tracks, time }) = clip_selection {
            let (count, bounds) =
                m::time_range(crate::messages::Locale::get(cx), tracks.len(), time);
            content.child(
                section(m::TIME_RANGE.text(cx), colors).child(
                    column()
                        .id("inspector-time-range")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(format!("{} · {count} · {bounds}", m::TIME_RANGE.text(cx)))
                        .text_color(colors.secondary)
                        .child(count)
                        .child(div().font_family(MONO).child(bounds)),
                ),
            )
        } else if let Some(clip) = self.selected_clip() {
            let beats = clip.beat_range(self.session.tempo());
            let value = if clip.is_audio() {
                editor::CLIP_GAIN.text(cx)
            } else {
                editor::VELOCITY_SCALE.text(cx)
            };
            content.child(
                section(m::CLIP.text(cx), colors)
                    .child(key_value(
                        clip.shared_name(),
                        format!(
                            "{} {}",
                            m::BARS.text(cx),
                            m::clip_bars(beats.start, beats.end)
                        ),
                        colors,
                    ))
                    .when_some(
                        match clip_selection {
                            Some(Selection::Clips(ids)) if ids.len() > 1 => {
                                Some(m::primary_clip(crate::messages::Locale::get(cx), ids.len()))
                            }
                            _ => None,
                        },
                        |d, label| {
                            d.child(
                                div()
                                    .id("inspector-clip-selection")
                                    .test_support()
                                    .role(Role::Label)
                                    .aria_label(label.clone())
                                    .text_color(colors.secondary)
                                    .child(label),
                            )
                        },
                    )
                    .when_some(
                        self.audio_source_detail(clip, cx),
                        |d, (metadata, bounds)| {
                            d.child(div().text_color(colors.secondary).child(metadata))
                                .child(
                                    div()
                                        .id("inspector-clip-source")
                                        .test_support()
                                        .role(Role::Label)
                                        .aria_label(bounds.clone())
                                        .text_color(colors.secondary)
                                        .child(bounds),
                                )
                        },
                    )
                    .when_some(self.piano_event_summary(clip, cx), |section, summary| {
                        section.child(
                            div()
                                .id("inspector-midi-event")
                                .test_support()
                                .role(Role::Label)
                                .aria_label(summary.clone())
                                .text_color(colors.secondary)
                                .child(summary),
                        )
                    })
                    .child(self.parameter_row(Site::Inspector, clip.param(), value, cx))
                    .children(self.fade_properties(clip, &cx.weak_entity(), cx)),
            )
        } else {
            content.child(
                div()
                    .text_color(colors.secondary)
                    .child(m::NO_EVENT_SELECTED.text(cx)),
            )
        }
    }

    fn parameter_row(&self, site: Site, param: Param, label: &str, cx: &mut Context<Self>) -> Div {
        let Some(value) = self.value(param) else {
            return div();
        };
        let colors = palette(cx);
        row()
            .h_6()
            .flex_none()
            .gap_1()
            .child(
                div()
                    .text_color(colors.secondary)
                    .text_ellipsis()
                    .child(SharedString::from(label)),
            )
            .child(self.inline_slider(site, param, cx))
            .children(
                self.readout(site, param, value, cx)
                    .map(|button| button.px_0()),
            )
    }

    fn inline_slider(&self, site: Site, param: Param, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .h_6()
            .min_w_0()
            .child(self.slider(site, param, false, cx))
    }

    fn route_destination(&self, id: ChannelId, cx: &App) -> Option<SharedString> {
        self.session.channel(ChannelId::Master).map(|master| {
            m::destination(crate::messages::Locale::get(cx), id, master.name()).into()
        })
    }

    fn slot_button(
        &self,
        channel: &Channel,
        list: SlotList,
        extra: Option<usize>,
        fallback: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = channel.id();
        let inserts = matches!(list, SlotList::Inserts(_));
        let (key, kind, count, eq) = match list {
            SlotList::Inserts(eq) => (
                "mix-inserts",
                OverlayKind::Inserts,
                channel.inserts().len(),
                eq,
            ),
            SlotList::Sends => ("mix-sends", OverlayKind::Sends, channel.sends().len(), None),
        };
        let button_id = channel_id(key, id);
        let trigger = keyed_focus(button_id.clone(), true, window, cx);
        let popup_open = self.mixer.shows(id, kind)
            || (inserts
                && self
                    .mixer
                    .overlay
                    .as_ref()
                    .is_some_and(|o| o.channel == id && o.return_slot.is_some()));
        let tag = match eq.map(|change| change.status) {
            Some(Status::Applied) => "✓",
            Some(Status::Pending) => "Δ",
            _ => "",
        };
        let label = if let Some(count) = extra {
            format!("+{count}")
        } else if inserts {
            format!("I{count}{tag}")
        } else {
            format!("S{count}")
        };
        let accessible = m::slot_list_name(
            crate::messages::Locale::get(cx),
            channel.name(),
            inserts,
            count,
        );
        let tooltip = eq.map_or_else(
            || accessible.clone(),
            |row| track_copy::review_description(crate::messages::Locale::get(cx), row),
        );
        let fallback = fallback.clone();
        let b = button(button_id, label)
            .xsmall()
            .w_6()
            .px_0()
            .disabled(count == 0)
            .aria_expanded(popup_open)
            .open(popup_open)
            .accessibility_label(accessible)
            .tooltip(tooltip)
            .track_focus(&trigger);
        review_border(b, eq, palette(cx)).on_click(cx.listener(move |app, _, window, cx| {
            app.open_mixer(
                id,
                kind,
                trigger.clone(),
                Some(fallback.clone()),
                window,
                cx,
            );
        }))
    }

    fn device_button(
        &self,
        slot: DeviceSlot<'_>,
        fallback: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let DeviceSlot {
            site,
            channel,
            device,
            eq,
            room_for_value,
        } = slot;
        let id = channel.id();
        let button_id = device_id(site, "device", id, device);
        let kind = OverlayKind::Device(device);
        let restore = self
            .mixer
            .overlay
            .as_ref()
            .and_then(|o| o.return_slot.as_ref());
        let trigger = if site == DeviceSite::Slots
            && let Some((_, focus)) = restore.filter(|(d, _)| *d == device)
        {
            focus.clone()
        } else {
            keyed_focus(button_id.clone(), true, window, cx)
        };
        let opened = self.mixer.shows(id, kind);
        let name = self
            .session
            .device_name(device)
            .unwrap_or_else(|| m::MISSING_DEVICE.text(cx));
        let accessible = m::open_device(crate::messages::Locale::get(cx), channel.name(), name);
        let label = if let Some(change) = eq {
            m::eq_short(change, room_for_value)
        } else if site == DeviceSite::Strip {
            m::device_short(device, name).into()
        } else {
            format!("{name}…")
        };
        let tooltip = eq.map_or_else(
            || accessible.clone(),
            |row| track_copy::review_description(crate::messages::Locale::get(cx), row),
        );
        let fallback = fallback.cloned();
        let b = button(button_id, label)
            .when(site == DeviceSite::Strip, |b| {
                b.xsmall()
                    .font_weight(FontWeight::NORMAL)
                    .pl_1()
                    .pr_0()
                    .justify_start()
            })
            .track_focus(&trigger)
            .accessibility_label(accessible)
            .tooltip(tooltip)
            .aria_expanded(opened)
            .open(opened)
            .when(site != DeviceSite::Overview, |b| b.flex_1().min_w_6());
        review_border(b, eq, palette(cx)).on_click(cx.listener(move |app, _, window, cx| {
            if matches!(device, DeviceId::AudioUnit(_)) {
                app.open_au_editor(device, cx);
            } else if site == DeviceSite::Slots {
                let Some(overlay) = &mut app.mixer.overlay else {
                    return;
                };
                overlay.kind = kind;
                overlay.return_slot = Some((device, trigger.clone()));
                overlay.focus.focus(window, cx);
                cx.notify();
            } else {
                app.open_mixer(id, kind, trigger.clone(), fallback.clone(), window, cx);
            }
        }))
    }

    fn bypass_button(
        &self,
        site: DeviceSite,
        channel: &Channel,
        device: DeviceId,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = channel.id();
        let bypassed = self.session.bypassed(id, device);
        let colors = palette(cx);
        let accessible = m::device_action(
            crate::messages::Locale::get(cx),
            channel.name(),
            self.session
                .device_name(device)
                .unwrap_or_else(|| m::MISSING_DEVICE.text(cx)),
            bypassed,
        );
        let icon = if bypassed {
            IconName::PowerOff
        } else {
            IconName::Power
        };
        let button_id = device_id(site, "bypass", id, device);
        let b = match site {
            DeviceSite::Strip | DeviceSite::Overview => Button::new(button_id)
                .ghost()
                .xsmall()
                .compact()
                .size_6()
                .px_0()
                .flex_none()
                .icon(icon)
                .text_color(colors.secondary)
                .when(site == DeviceSite::Strip, |b| {
                    b.rounded_none().border_l_1().border_color(colors.outline)
                }),
            DeviceSite::Dialog => button(
                button_id,
                if bypassed {
                    m::ENABLE.text(cx)
                } else {
                    m::BYPASS.text(cx)
                },
            )
            .icon(icon)
            .px_2(),
            DeviceSite::Inspector | DeviceSite::Slots => button(
                button_id,
                if bypassed {
                    m::OFF.text(cx)
                } else {
                    m::ON.text(cx)
                },
            )
            .w_6()
            .px_0()
            .flex_none()
            .bg(colors.control),
        };
        b.accessibility_label(accessible.clone())
            .tooltip(accessible)
            .toggled(bypassed)
            .selected(bypassed)
            .when(bypassed, |b| b.bg(colors.warn).text_color(colors.on_signal))
            .on_click(cx.listener(move |app, _, window, cx| {
                app.execute(Command::Bypass(id, device), window, cx)
            }))
    }

    fn eq_summary(&self, change: Row, colors: Palette, cx: &App) -> Div {
        let id = change.proposed.channel;
        let eq_value = m::eq_range_value(crate::messages::Locale::get(cx), change);
        let displayed = track_copy::db(change.current_db);
        let p = if change.active {
            colors.ink
        } else {
            colors.secondary
        };
        let note = track_copy::review_block(crate::messages::Locale::get(cx), change);
        column()
            .gap_1()
            .pl_1()
            .py_1()
            .child(
                row()
                    .gap_1()
                    .justify_between()
                    .child(div().text_color(colors.secondary).child(m::eq_band(change)))
                    .child(
                        div()
                            .font_family(MONO)
                            .px_1()
                            .border_1()
                            .border_color(p)
                            .text_color(if change.active {
                                colors.ink
                            } else {
                                colors.text
                            })
                            .when(change.status == Status::Pending, |v| v.border_dashed())
                            .child(eq_value),
                    ),
            )
            .child(key_value(
                m::WORKING_RANGE.text(cx),
                track_copy::db(change.working_db),
                colors,
            ))
            .child(key_value(
                if change.active {
                    m::PREVIEW_AT_PLAYHEAD.text(cx)
                } else {
                    m::AT_PLAYHEAD.text(cx)
                },
                displayed,
                colors,
            ))
            .when_some(note, |v, note| {
                v.child(
                    div()
                        .id(channel_id("inspector-eq-block", id))
                        .text_color(colors.secondary)
                        .child(note),
                )
            })
    }

    pub(crate) fn reconcile_mixer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bank_len = self.session.channels().len().saturating_sub(1);
        self.mixer.first = self.mixer.first.min(bank_len.saturating_sub(1));
        if let Some(overlay) = &mut self.mixer.overlay {
            if self.session.channel(overlay.channel).is_none() {
                overlay.return_send = None;
                overlay.return_slot = None;
                self.dismiss_mixer(window, cx);
            } else if let OverlayKind::Send(target) = overlay.kind
                && self.session.send_mode(overlay.channel, target).is_none()
            {
                self.dismiss_mixer(window, cx);
            }
        }
    }

    fn open_mixer(
        &mut self,
        channel: ChannelId,
        kind: OverlayKind,
        trigger: FocusHandle,
        fallback: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_adjustment(window, cx);
        self.time.clear_drop_preview();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.mixer.overlay = Some(Overlay {
            channel,
            kind,
            focus,
            trigger,
            fallback,
            return_slot: None,
            return_send: None,
        });
        cx.notify();
    }

    pub(crate) fn dismiss_mixer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(overlay) = &mut self.mixer.overlay else {
            return false;
        };
        if matches!(overlay.kind, OverlayKind::Device(_))
            && let Some((_, slot)) = &overlay.return_slot
        {
            overlay.kind = OverlayKind::Inserts;
            slot.focus(window, cx);
        } else if let Some(send) = overlay.return_send.take() {
            overlay.kind = OverlayKind::Sends;
            send.focus(window, cx);
        } else {
            let overlay = self.mixer.overlay.take().expect("open mixer overlay");
            if overlay.trigger.is_rendered(window) {
                overlay.trigger.focus(window, cx);
            } else if let Some(fallback) = overlay.fallback.filter(|h| h.is_rendered(window)) {
                fallback.focus(window, cx);
            } else if overlay.channel.is_source() && self.layout(window).show_arrange {
                self.focus_timeline_channel(overlay.channel, window, cx);
            } else {
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
        true
    }

    pub(crate) fn mixer_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let overlay = self.mixer.overlay.as_ref()?;
        let colors = palette(cx);
        let id = overlay.channel;
        let channel = self.session.channel(id)?;
        let review = self.session.review(self.transport.beat);
        let eq = eq_row(review, id);
        let mut body = column().gap_1();
        let title = match overlay.kind {
            OverlayKind::Inserts => {
                for (ix, device) in channel.inserts().iter().copied().enumerate() {
                    if matches!(device, DeviceId::AudioUnit(_)) {
                        body = body.child(self.au_insert_row(
                            DeviceSite::Slots,
                            channel,
                            device,
                            None,
                            window,
                            cx,
                        ));
                        continue;
                    }
                    body = body.child(
                        row()
                            .h_8()
                            .gap_2()
                            .child(slot_number(ix, colors))
                            .child(self.device_button(
                                DeviceSlot {
                                    site: DeviceSite::Slots,
                                    channel,
                                    device,
                                    eq: eq.filter(|_| device == DeviceId::Eq),
                                    room_for_value: true,
                                },
                                None,
                                window,
                                cx,
                            ))
                            .child(div().text_color(colors.secondary).child(m::device_status(
                                crate::messages::Locale::get(cx),
                                self.session.bypassed(id, device),
                            )))
                            .child(self.bypass_button(DeviceSite::Slots, channel, device, cx)),
                    );
                }
                if !self.session.is_demo() {
                    body = self
                        .effect_drop_region(
                            body.child(self.rack_add(DeviceSite::Slots, id, false, cx)),
                            EffectDestination::Insert(id),
                            cx,
                        )
                        .when(matches!(id, ChannelId::Fx(_)), |body| {
                            body.child(self.remove_return(DeviceSite::Slots, id, cx))
                        });
                }
                m::panel_title(channel.name(), m::INSERTS.text(cx))
            }
            OverlayKind::Sends => {
                for &(destination, _) in channel.sends() {
                    if let Some(destination) = self.session.channel(destination) {
                        body = if self.session.is_demo() {
                            body.child(self.parameter_row(
                                Site::Slots,
                                Param::Send(id, destination.id()),
                                destination.name(),
                                cx,
                            ))
                        } else {
                            body.child(self.au_send_row(
                                DeviceSite::Slots,
                                id,
                                destination,
                                &overlay.focus,
                                window,
                                cx,
                            ))
                        };
                    }
                }
                if !self.session.is_demo() {
                    body = self.effect_drop_region(
                        body.child(self.rack_add(DeviceSite::Slots, id, true, cx)),
                        EffectDestination::Send(id),
                        cx,
                    );
                }
                m::panel_title(channel.name(), m::SENDS.text(cx))
            }
            OverlayKind::Send(target) => {
                let destination = self.session.channel(target)?;
                body = body.child(self.send_detail(id, target, cx)?);
                m::panel_title(channel.name(), destination.name())
            }
            OverlayKind::Device(device) => {
                let bypassed = self.session.bypassed(id, device);
                let status = if device == DeviceId::Eq && bypassed {
                    m::EQ_BYPASSED.text(cx)
                } else {
                    m::device_status(crate::messages::Locale::get(cx), bypassed)
                };
                body = body.child(
                    row()
                        .h_8()
                        .justify_between()
                        .child(div().child(status))
                        .child(self.bypass_button(DeviceSite::Dialog, channel, device, cx)),
                );
                if device == DeviceId::Eq
                    && let Some(change) = review.and_then(|review| {
                        review
                            .rows
                            .into_iter()
                            .find(|change| change.proposed.channel == id)
                    })
                {
                    body = body.child(self.eq_details(change, colors, cx));
                }
                body = body.child(
                    div()
                        .text_color(colors.secondary)
                        .child(m::VISUAL_DEVICE.text(cx)),
                );
                m::panel_title(
                    channel.name(),
                    self.session
                        .device_name(device)
                        .unwrap_or_else(|| m::MISSING_DEVICE.text(cx)),
                )
            }
        };
        let back = matches!(overlay.kind, OverlayKind::Device(_)) && overlay.return_slot.is_some();
        let close = button(
            "mixer-overlay-close",
            if back {
                m::BACK_TO_INSERTS.text(cx)
            } else if overlay.return_send.is_some() {
                m::BACK_TO_SENDS.text(cx)
            } else {
                m::CLOSE.text(cx)
            },
        )
        .on_click(cx.listener(|app, _, window, cx| {
            app.dismiss_mixer(window, cx);
        }));
        let surface = column()
            .id("mixer-overlay")
            .test_support()
            .role(Role::Dialog)
            .aria_label(title.clone())
            .when(!self.adjustments.editing(), |v| {
                v.a11y_synthetic_children(|a| a.parent_node().set_modal())
            })
            .w(unit(344.))
            .max_w_full()
            .max_h_full()
            .gap_3()
            .p_4()
            .bg(colors.panel)
            .border_1()
            .border_color(colors.outline)
            .rounded(unit(8.))
            .shadow_lg()
            .focus_trap("mixer-modal-focus", &overlay.focus)
            .child(
                div()
                    .font_family(TITLE)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                body.id("mixer-overlay-body")
                    .min_h_0()
                    .overflow_y_scrollbar(),
            )
            .child(row().justify_end().child(close));
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_center()
                .items_center()
                .occlude()
                .bg(colors.bg.opacity(0.60))
                .child(surface)
                .into_any_element(),
        )
    }

    fn eq_details(&self, change: Row, colors: Palette, cx: &App) -> Div {
        let p = if change.active {
            colors.ink
        } else {
            colors.text
        };
        let db = track_copy::db;
        if change.status == Status::Discarded {
            return column().child(key_value(m::eq_band(change), db(change.current_db), colors));
        }
        column()
            .gap_1()
            .child(key_value(m::BARS.text(cx), m::REVIEW_BARS.text(cx), colors))
            .child(key_value(
                m::eq_band(change),
                format!("{} · {}", m::WORKING_RANGE.text(cx), db(change.working_db)),
                colors,
            ))
            .when(change.status == Status::Pending, |v| {
                v.child(key_value(
                    m::PROPOSED_RANGE.text(cx),
                    db(change.proposed.db),
                    colors,
                ))
            })
            .when(change.status == Status::Applied, |v| {
                v.child(div().child(m::eq_range_value(crate::messages::Locale::get(cx), change)))
            })
            .child(
                row()
                    .justify_between()
                    .text_color(p)
                    .child(if change.active {
                        m::PREVIEW_AT_PLAYHEAD.text(cx)
                    } else {
                        m::AT_PLAYHEAD.text(cx)
                    })
                    .child(div().font_family(MONO).child(db(change.current_db))),
            )
            .when(change.block.is_some(), |v| {
                v.child(
                    div()
                        .text_color(colors.secondary)
                        .child(track_copy::review_description(
                            crate::messages::Locale::get(cx),
                            change,
                        )),
                )
            })
            .child(
                div()
                    .text_color(colors.secondary)
                    .child(m::EQ_WRITE_SCOPE.text(cx)),
            )
    }
}

fn eq_row(review: Option<ReviewState>, id: ChannelId) -> Option<Row> {
    review?
        .rows
        .into_iter()
        .find(|change| change.proposed.channel == id && change.status != Status::Discarded)
}

fn review_border(button: Button, eq: Option<Row>, colors: Palette) -> Button {
    button.when_some(eq, |b, change| {
        let ink = if change.active {
            colors.ink
        } else {
            colors.secondary
        };
        b.border_1()
            .border_color(ink)
            .when(change.status == Status::Pending, |b| b.border_dashed())
            .when(change.active, |b| b.text_color(colors.ink))
            .when(change.block == Some(Block::EqBypassed), |b| {
                b.bg(colors.control)
            })
    })
}

fn keyed_focus(id: SharedString, tab_stop: bool, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state((id, 0usize), cx, |_, cx| {
            cx.focus_handle().tab_stop(tab_stop)
        })
        .read(cx)
        .clone()
}

fn channel_id(prefix: &str, id: ChannelId) -> SharedString {
    format!("{prefix}-{id:?}").into()
}

fn device_id(site: DeviceSite, key: &str, id: ChannelId, device: DeviceId) -> SharedString {
    format!("{}-{key}-{id:?}-{device:?}", site.prefix()).into()
}

pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    name: impl Into<SharedString>,
) -> Button {
    let name = name.into();
    Button::new(id)
        .ghost()
        .small()
        .size_6()
        .icon(icon)
        .accessibility_label(name.clone())
        .tooltip(name)
}

fn inspector_toggle(
    id: &'static str,
    icon: StudioIcon,
    label: &'static str,
    show: bool,
    cx: &App,
) -> Button {
    let colors = palette(cx);
    toolbar_icon_button(id, icon, label, cx)
        .size_6()
        .p_0()
        .bg(colors.header)
        .tab_stop(true)
        .selected(show)
        .toggled(show)
        .text_color(if show {
            colors.tool_selected_icon
        } else {
            colors.secondary
        })
}

fn route_arrow(colors: Palette) -> Div {
    div().flex_none().text_color(colors.secondary).child("→")
}

fn section(title: &'static str, colors: Palette) -> Div {
    column()
        .gap_1()
        .border_t_1()
        .border_color(colors.hairline)
        .pt_2()
        .child(
            div()
                .text_color(colors.secondary)
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
}

fn insert_row(colors: Palette, first: bool) -> Div {
    // Keep the dividers inside the slot without shrinking either 24-unit hit target.
    let divider = || {
        div()
            .absolute()
            .left_0()
            .right_0()
            .h(unit(1.))
            .bg(colors.outline)
    };
    row()
        .relative()
        .h_6()
        .flex_none()
        .bg(colors.control)
        .when(first, |r| r.child(divider().top_0()))
        .child(divider().bottom_0())
}

fn slot_number(ix: usize, colors: Palette) -> Div {
    div()
        .w_4()
        .flex_none()
        .font_family(MONO)
        .text_right()
        .text_color(colors.secondary)
        .child((ix + 1).to_string())
}

fn empty_slot(colors: Palette, cx: &App) -> Div {
    div().text_color(colors.secondary).child(m::EMPTY.text(cx))
}

fn key_value(
    label: impl Into<SharedString>,
    value: impl Into<SharedString>,
    colors: Palette,
) -> Div {
    row()
        .justify_between()
        .gap_2()
        .child(div().text_color(colors.secondary).child(label.into()))
        .child(
            div()
                .min_w_0()
                .text_right()
                .text_ellipsis()
                .child(value.into()),
        )
}

fn scale_labels(density: Density, colors: Palette) -> Div {
    let plot = SCALE.into_iter().enumerate().fold(
        div()
            .absolute()
            .top(unit(THUMB_INSET))
            .bottom(unit(THUMB_INSET))
            .left_0()
            .right_0(),
        |axis, (ix, (db, label))| {
            let unity = db == 0.;
            let labeled = density != Density::Compact || matches!(ix, 0 | 2 | 4);
            let draw = if labeled {
                row()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(1. - ratio(db)))
                    .mt(unit(-7.))
                    .h(unit(14.))
                    .gap_1()
                    .justify_end()
                    .child(
                        div()
                            .font_family(MONO)
                            .text_color(if unity { colors.text } else { colors.secondary })
                            .child(label),
                    )
                    .child(div().flex_none().w_1().h(unit(1.)).bg(if unity {
                        colors.text
                    } else {
                        colors.secondary
                    }))
            } else {
                div()
                    .absolute()
                    .right_0()
                    .top(relative(1. - ratio(db)))
                    .w_1()
                    .h(unit(1.))
                    .bg(colors.faint)
            };
            axis.child(draw)
        },
    );
    div().flex_1().relative().min_w_0().child(plot)
}

fn meter_bands(db: f32) -> [f32; 3] {
    [ratio(db.min(-12.)), ratio(db.min(-3.)), ratio(db)]
}

fn meter(levels: [Option<f32>; 2], holds: [Option<f32>; 2], colors: Palette) -> Div {
    row()
        .items_stretch()
        .flex_none()
        .w(unit(16.))
        .justify_end()
        .gap(unit(2.))
        .child(meter_rail(levels[0], holds[0], colors))
        .child(meter_rail(levels[1], holds[1], colors))
}

fn meter_rail(level: Option<f32>, hold: Option<f32>, colors: Palette) -> Div {
    div()
        .relative()
        .w_1()
        .flex_none()
        .my(unit(THUMB_INSET))
        .bg(colors.well)
        .when_some(level, |rail, db| {
            let [green, amber, red] = meter_bands(db);
            rail.child(meter_fill(0., green, colors.ok))
                .when(amber > green, |rail| {
                    rail.child(meter_fill(green, amber, colors.warn))
                })
                .when(red > amber, |rail| {
                    rail.child(meter_fill(amber, red, colors.danger))
                })
        })
        .when_some(hold.filter(|db| *db > -48.), |rail, db| {
            rail.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(relative(ratio(db)))
                    .h(unit(1.))
                    .bg(colors.text),
            )
        })
}

fn meter_fill(start: f32, end: f32, color: Hsla) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(relative(start))
        .h(relative(end - start))
        .bg(color)
}

#[cfg(test)]
mod tests {
    use super::{Bank, ChannelId, Density, meter_bands, ratio};

    #[test]
    fn dock_density_keeps_faders_at_their_minimum_when_entering_a_tier() {
        for (height, fader) in [(208., 88.), (264., 96.), (336., 120.)] {
            assert_eq!(Density::for_height(height).fader_height(height), fader);
        }
    }

    #[test]
    fn banking_reaches_delay_without_replacing_the_pinned_master_or_cropping_a_strip() {
        let default = Bank::new(944., 10, 0);
        assert_eq!(default.first..default.first + default.visible, 0..9);
        let shifted = Bank::new(944., 10, default.first + 1);
        assert_eq!(shifted.first..shifted.first + shifted.visible, 1..10);
        let wide = Bank::new(1488., 10, shifted.first);
        assert_eq!(wide.first..wide.first + wide.visible, 0..10);
        let minimum = Bank::new(640., 10, 10);
        assert_eq!(minimum.first..minimum.first + minimum.visible, 5..10);
    }

    #[test]
    fn stereo_meter_keeps_lower_bands_when_only_the_left_peak_enters_red() {
        let session = foil_project::session::Session::demo();
        let [left, right] = session
            .channel(ChannelId::Drums)
            .expect("demo Drums")
            .levels();
        let [green, amber, red] = meter_bands(left.unwrap());
        assert_eq!(green, ratio(-12.));
        assert_eq!(amber, ratio(-3.));
        assert!(red > amber);
        let [right_green, right_amber, right_tip] = meter_bands(right.unwrap());
        assert_eq!(right_green, green);
        assert_eq!(right_amber, right_tip);
        assert!(right_tip < amber);
    }
}
