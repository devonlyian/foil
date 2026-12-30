use crate::{
    adjustment::{Site, ratio},
    app_assets::StudioIcon,
    arrange::{FoilApp, button, chrome_group, column, row, text_input, toolbar_icon_button},
    clip_edit::audio_timing::{file_tempo_text, mode_message, speed_text, track_tempo_menu},
    layout::{
        Dock, FOOTER_OUTPUT_WIDTH, FOOTER_OUTPUT_WITH_BUTTON_WIDTH, Layout, MIN_MIX_STRIPS,
        MIX_CHANNEL_LIST_WIDTH, MIX_OVERVIEW_HEIGHT, MIX_STRIP_WIDTH, PANEL_HEADER_HEIGHT,
    },
    messages::{
        self, audio_timing as timing_copy, editor, mixer as m, overlaps as overlap_copy,
        timeline as track_copy,
    },
    theme::{CAPTION_SIZE, MONO, Palette, TITLE, palette, unit},
};
use foil_project::{
    review::{Block, ReviewState, Row, Status},
    session::{
        Channel, ChannelId, Clip, Command, DeviceId, Material, Param,
        editing::Selection,
        routing::RoutingOp,
        timing::{AudioTempo, TimingChange, TimingEdit},
    },
    time::Time,
};
use gpui_kit::{
    assets::IconName,
    base::{FocusTrapElement, TestSupportExt},
    component::{
        Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};
use std::{cell::RefCell, collections::BTreeSet};

pub(crate) mod mastering;
mod racks;
mod strip;
pub(crate) use racks::bind_keys;

use crate::browser::EffectDestination;

const BANK_BUTTON: f32 = 32.;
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
    Expanded(bool),
}

impl Density {
    fn for_height(height: f32, inline_sends: bool, outputs: bool) -> Self {
        // The output row raises each threshold, so the fader keeps its height at both.
        let output_row = if outputs { 20. } else { 0. };
        if height < 264. + output_row {
            Self::Compact
        } else if height < 352. + output_row {
            Self::Standard
        } else {
            Self::Expanded(inline_sends)
        }
    }
}

struct Bank {
    first: usize,
    visible: usize,
    last: usize,
    show_list: bool,
}

impl Bank {
    fn new(width: f32, ordinary: usize, remembered_first: usize) -> Self {
        let show_list = ordinary != 0 && width >= MIX_CHANNEL_LIST_WIDTH + 8. * MIX_STRIP_WIDTH;
        let room = width
            - MIX_STRIP_WIDTH
            - if show_list {
                MIX_CHANNEL_LIST_WIDTH
            } else {
                0.
            };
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
            show_list,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayKind {
    Inserts,
    Sends,
    Send(ChannelId),
    Device(DeviceId),
    NewGroup,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelFilter {
    All,
    Audio,
    Instrument,
    Group,
    Fx,
}

impl ChannelFilter {
    const ALL: [Self; 5] = [
        Self::All,
        Self::Audio,
        Self::Instrument,
        Self::Group,
        Self::Fx,
    ];

    fn label(self) -> messages::Message {
        match self {
            Self::All => messages::browser::ALL,
            Self::Audio => m::FILTER_AUDIO,
            Self::Instrument => editor::INSTRUMENT,
            Self::Group => m::GROUP,
            Self::Fx => m::FX,
        }
    }

    fn accepts(self, channel: &Channel) -> bool {
        let id = channel.id();
        id != ChannelId::Master
            && match self {
                Self::All => true,
                Self::Audio => id.is_source() && channel.instrument().is_none(),
                Self::Instrument => id.is_source() && channel.instrument().is_some(),
                Self::Group => id.is_group(),
                Self::Fx => !id.can_send(),
            }
    }
}

/// The rename field of one site that shows a bus's controls.
struct GroupName {
    input: Entity<InputState>,
    // The group and name the field was last filled with, so a render neither discards
    // typing nor loses it when the site moves to another group before the field blurs.
    shown: RefCell<Option<(ChannelId, SharedString)>>,
    _subscription: Subscription,
}

impl GroupName {
    fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |app, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } if !input.read(cx).is_composing() => app.commit_group_name(input, window, cx),
                InputEvent::Blur => app.commit_group_name(input, window, cx),
                _ => {}
            },
        );
        Self {
            input,
            shown: RefCell::new(None),
            _subscription: subscription,
        }
    }

    fn focused(&self, window: &Window, cx: &App) -> bool {
        let focus = self.input.focus_handle(cx);
        focus.is_rendered(window) && focus.is_focused(window)
    }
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
    filter: Entity<InputState>,
    // Marked IME text is not a query until committed.
    filter_value: SharedString,
    kind: ChannelFilter,
    matches: Option<Vec<usize>>,
    list_scroll: UniformListScrollHandle,
    _filter_subscription: Subscription,
    group_input: Entity<InputState>,
    // The channels checked in the open new group popover.
    new_group: Option<BTreeSet<ChannelId>>,
    // One field each for the single channel view, the Inspector and the slot popover.
    rename: [GroupName; 3],
    _group_subscription: Subscription,
}

impl Mixer {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let filter =
            cx.new(|cx| InputState::new(window, cx).placeholder(m::FILTER_CHANNELS.text(cx)));
        let subscription = cx.subscribe_in(
            &filter,
            window,
            |app, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    app.mixer.filter_value = input.read(cx).value();
                    app.channel_filter_changed(cx);
                }
                InputEvent::Blur => {
                    app.mixer.cancel_filter_composition(window, cx);
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } if app.mixer.filter_typing(window, cx) && !input.read(cx).is_composing() => {
                    app.confirm_channel_filter(window, cx);
                }
                _ => {}
            },
        );
        let group_input = cx.new(|cx| InputState::new(window, cx));
        let group_subscription = cx.subscribe_in(
            &group_input,
            window,
            |app, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } if !input.read(cx).is_composing() => app.create_group(window, cx),
                _ => {}
            },
        );
        Self {
            first: 0,
            wheel: 0.,
            overview_folded: false,
            show_event: true,
            show_channel: true,
            single_channel: false,
            master_selected: false,
            overlay: None,
            filter,
            filter_value: SharedString::default(),
            kind: ChannelFilter::All,
            matches: None,
            list_scroll: UniformListScrollHandle::new(),
            _filter_subscription: subscription,
            group_input,
            new_group: None,
            rename: std::array::from_fn(|_| GroupName::new(window, cx)),
            _group_subscription: group_subscription,
        }
    }

    pub(crate) fn name_typing(&self, window: &Window, cx: &App) -> bool {
        let focus = self.group_input.focus_handle(cx);
        focus.is_rendered(window) && focus.is_focused(window)
            || self.rename.iter().any(|field| field.focused(window, cx))
    }

    pub(crate) fn name_composing(&self, cx: &App) -> bool {
        self.group_input.read(cx).is_composing()
            || self
                .rename
                .iter()
                .any(|field| field.input.read(cx).is_composing())
    }

    pub(crate) fn filter_typing(&self, window: &Window, cx: &App) -> bool {
        let focus = self.filter.focus_handle(cx);
        focus.is_rendered(window) && focus.is_focused(window)
    }

    pub(crate) fn filter_composing(&self, cx: &App) -> bool {
        self.filter.read(cx).is_composing()
    }

    fn cancel_filter_composition(&self, window: &mut Window, cx: &mut Context<FoilApp>) -> bool {
        if !self.filter_composing(cx) {
            return false;
        }
        let value = self.filter_value.clone();
        self.filter
            .update(cx, |input, cx| input.set_value(value, window, cx));
        true
    }

    pub(crate) fn relocalize(&self, window: &mut Window, cx: &mut Context<FoilApp>) {
        let placeholder = m::FILTER_CHANNELS.text(cx);
        self.filter.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
    }

    fn channel_count(&self, total: usize) -> usize {
        self.matches
            .as_ref()
            .map_or(total.saturating_sub(1), Vec::len)
    }

    fn channel_index(&self, row_ix: usize) -> Option<usize> {
        match &self.matches {
            Some(matches) => matches.get(row_ix).copied(),
            None => Some(row_ix),
        }
    }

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
    Mastering,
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
            Self::Mastering => "mastering",
        }
    }

    fn adjustment(self) -> Site {
        match self {
            Self::Inspector => Site::Inspector,
            Self::Slots => Site::Slots,
            Self::Mastering => Site::Mastering,
            _ => Site::Strip,
        }
    }
}

impl FoilApp {
    pub(crate) fn refresh_channel_filter(&mut self, _cx: &App) {
        let mixer = &mut self.mixer;
        let query = mixer.filter_value.trim();
        let kind = mixer.kind;
        if kind == ChannelFilter::All && query.is_empty() {
            mixer.matches = None;
            return;
        }
        let query = query.to_lowercase();
        let matches = mixer.matches.get_or_insert_default();
        matches.clear();
        matches.extend(
            self.session
                .channels()
                .iter()
                .enumerate()
                .filter_map(|(ix, channel)| {
                    (kind.accepts(channel)
                        && (query.is_empty() || channel.name().to_lowercase().contains(&query)))
                    .then_some(ix)
                }),
        );
    }

    fn channel_filter_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_channel_filter(cx);
        if self.mixer.channel_count(self.session.channels().len()) != 0 {
            self.mixer
                .list_scroll
                .scroll_to_item(0, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn set_channel_filter(&mut self, kind: ChannelFilter, cx: &mut Context<Self>) {
        if self.mixer.kind != kind {
            self.mixer.kind = kind;
            self.channel_filter_changed(cx);
        }
    }

    fn clear_channel_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mixer.kind = ChannelFilter::All;
        self.mixer.filter_value = SharedString::default();
        self.mixer
            .filter
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.channel_filter_changed(cx);
    }

    pub(crate) fn dismiss_channel_filter_composition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.mixer.filter_typing(window, cx) && self.mixer.cancel_filter_composition(window, cx)
    }

    pub(crate) fn dismiss_channel_filter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.mixer.filter_typing(window, cx)
            || (self.mixer.kind == ChannelFilter::All && self.mixer.filter_value.is_empty())
        {
            return false;
        }
        self.clear_channel_filter(window, cx);
        true
    }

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
        let channels = self.session.channels();
        let density = Density::for_height(
            height,
            channels.iter().any(|c| !c.sends().is_empty()),
            !self.session.is_demo(),
        );
        let bank = Bank::new(layout.dock_width, channels.len() - 1, self.mixer.first);
        // Groups and FX returns are each set apart by a divider on their first strip.
        let first_group = channels.iter().map(Channel::id).find(|id| id.is_group());
        let first_return = channels
            .iter()
            .map(Channel::id)
            .find(|&id| !id.can_send() && id != ChannelId::Master);
        let review = self.session.review(self.transport.beat);
        let mut strips = row().items_stretch().flex_1().min_h_0().min_w_0();
        if bank.last != 0 {
            strips = strips.child(self.bank_button(&bank, false, cx));
        }
        for (ix, channel) in channels
            .iter()
            .enumerate()
            .skip(bank.first)
            .take(bank.visible)
        {
            let id = channel.id();
            let number = id.is_source().then_some(ix + 1);
            let divider = if Some(id) == first_group {
                Some("mix-divider-groups")
            } else if Some(id) == first_return {
                Some("mix-divider-returns")
            } else {
                None
            };
            strips = strips.child(
                self.channel_strip(channel, number, density, review, window, cx)
                    .when_some(divider, |strip, divider| {
                        strip.child(
                            div()
                                .id(divider)
                                .test_support()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(unit(2.))
                                .bg(colors.outline),
                        )
                    }),
            );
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
            strips = strips.child(self.channel_strip(master, None, density, review, window, cx));
        }
        let strips = strips.when(bank.last != 0, |v| {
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
        });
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
            .child(
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .when(bank.show_list, |v| v.child(self.channel_list(cx)))
                    .child(strips),
            )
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
                        inserts = inserts.child(self.plugin_insert_row(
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
                            sends.child(self.plugin_send_row(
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
                    if id.can_send() {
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
                                    .child(self.channel_toggle("single-channel", channel, true, cx))
                                    .child(div().h_8().child(meter(levels, [None; 2], colors))),
                            ),
                    )
                    .child(inserts.when(demo && channel.inserts().is_empty(), |v| {
                        v.child(empty_slot(colors, cx))
                    }))
                    .when(demo || id.can_send(), |r| {
                        r.child(sends.when(demo && channel.sends().is_empty(), |v| {
                            v.child(empty_slot(colors, cx))
                        }))
                    })
                    .when(!demo, |r| {
                        r.children(self.bus_controls(DeviceSite::Overview, channel, window, cx))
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
                self.session.heard_in_solo(id),
                colors.solo,
                colors.on_signal,
            )
        } else {
            (
                "mute",
                "M",
                track_copy::MUTE.text(cx),
                self.session.silenced(id),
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
        let lifted = !solo && !active && self.session.muted(id);
        let can_be_safe = solo && id != ChannelId::Master;
        let safe = can_be_safe && self.session.solo_safe(id);
        let mut desc = m::panel_title(channel.name(), name);
        if lifted {
            desc.push_str(" · ");
            desc.push_str(track_copy::MUTE_LIFTED.text(cx));
        }
        if safe {
            desc.push_str(" · ");
            desc.push_str(track_copy::SOLO_SAFE.text(cx));
        }
        if let Some(mark) = &proposed {
            desc.push_str(" · ");
            desc.push_str(mark);
        }
        let mut tooltip = desc.clone();
        if can_be_safe {
            tooltip.push_str(" · ");
            tooltip.push_str(if safe {
                track_copy::SOLO_SAFE_OFF_HINT.text(cx)
            } else {
                track_copy::SOLO_SAFE_ON_HINT.text(cx)
            });
        }
        let fill = match (safe, active) {
            (true, true) => fill.blend(colors.ok.opacity(0.3)),
            (true, false) => colors.ok,
            (false, _) => fill,
        };
        let glyph: SharedString = match (proposed.is_some(), solo) {
            (true, true) => "SΔ",
            (true, false) => "MΔ",
            (false, _) => label,
        }
        .into();
        button(SharedString::from(format!("{region}-{key}-{id:?}")), glyph)
            .accessibility_label(desc)
            .tooltip(tooltip)
            .toggled(active)
            // Only the selected state keeps its color under the pointer.
            .selected(active || safe)
            .when(active || safe, |b| b.bg(fill).text_color(ink))
            .when(active, |b| b.font_weight(FontWeight::SEMIBOLD))
            .when(proposed.is_some(), |b| {
                b.border_1().border_dashed().border_color(colors.ink)
            })
            // A keyboard click never has modifiers.
            .when(can_be_safe, |b| {
                b.on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
                    let stroke = &event.keystroke;
                    if matches!(stroke.key.as_str(), "enter" | "space")
                        && stroke.modifiers == Modifiers::shift()
                    {
                        cx.stop_propagation();
                        app.execute(Command::SoloSafe(id), window, cx);
                    }
                }))
            })
            .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                let command = if can_be_safe && event.modifiers().shift {
                    Command::SoloSafe(id)
                } else if solo {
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
                .when_some(channel.instrument(), |row, name| {
                    row.child(self.instrument_slot_button(
                        DeviceSite::Overview,
                        channel,
                        name,
                        window,
                        cx,
                    ))
                })
                .child(self.rack_count(DeviceSite::Overview, channel, false, &owner, window, cx))
                .when(id.can_send(), |row| {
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
                .child(channel.input().to_owned()),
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
            let mut chain = vec![channel.name()];
            let mut output = channel.output();
            while let Some(bus) = self
                .session
                .channel(output)
                .filter(|bus| bus.id() != ChannelId::Master)
            {
                chain.push(bus.name());
                output = bus.output();
            }
            chain.push("Master");
            m::track_route(file, &chain)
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

    /// Switches whether every overlapping clip on an audio track sounds, as one undo step.
    pub(crate) fn toggle_play_overlaps(
        &mut self,
        id: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(on) = self.session.channel(id).map(Channel::play_overlaps) else {
            return;
        };
        if self.refuse_during_recording(cx) {
            return;
        }
        match TimingEdit::new(&self.session, TimingChange::PlayOverlaps(id, !on)) {
            Ok(edit) => self.execute(Command::Timing(Box::new(edit)), window, cx),
            Err(error) => {
                self.error = Some(messages::notice!(
                    messages::clip_edit::edit_error,
                    captured_error = error => ref
                ));
                cx.notify();
            }
        }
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
        let number = id
            .is_source()
            .then(|| {
                self.session
                    .channels()
                    .iter()
                    .position(|track| track.id() == id)
                    .map(|ix| ix + 1)
            })
            .flatten();
        let name_id = channel_id("inspector-channel", id);
        let owner = keyed_focus(name_id.clone(), false, window, cx);
        let name = SharedString::from(channel.shared_name());
        panel
            .child(
                row()
                    .id("inspector-identity")
                    .flex_none()
                    .h_6()
                    .px_3()
                    .gap_1()
                    .when(id != ChannelId::Master, |header| {
                        header
                            .child(div().flex_none().w(unit(2.)).h_4().bg(colors.track(id).0))
                            .child(strip::track_number(number, colors))
                            .child(strip::strip_glyph(
                                channel,
                                self.session.is_frozen(channel.id()),
                                colors,
                                cx,
                            ))
                    })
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
                    .child(
                        self.inspector_track_settings(channel, &owner, window, cx)
                            .px_3()
                            .py_1(),
                    )
                    .when(self.mixer.show_event, |body| {
                        body.child(self.inspector_event(cx).px_3().py_1())
                    })
                    .when(self.mixer.show_channel, |body| {
                        body.child(div().flex_1()).child(
                            self.inspector_channel_strip(channel, number, &owner, window, cx),
                        )
                    }),
            )
            .into_any_element()
    }

    fn inspector_track_settings(
        &self,
        channel: &Channel,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = palette(cx);
        let id = channel.id();
        let settings = column().flex_none().gap_2();
        if self.session.is_demo() {
            return settings.child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .text_color(colors.secondary)
                            .child(channel.input().to_owned()),
                    )
                    .child(route_arrow(colors))
                    .children(self.route_destination(id, cx)),
            );
        }
        use messages::{Locale, output, recording as rec};

        let locale = Locale::get(cx);
        let output = if let Some(button) =
            self.channel_output_button(DeviceSite::Inspector, channel, owner, window, cx)
        {
            let name = m::panel_title(m::INSPECTOR_OUTPUT.text(cx), self.output_name(channel, cx));
            row()
                .id("inspector-output")
                .test_support()
                .role(Role::Group)
                .aria_label(name)
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_color(colors.secondary)
                        .child(m::INSPECTOR_OUTPUT.text(cx)),
                )
                .child(button)
                .into_any_element()
        } else {
            let device: SharedString =
                match self.audio.as_ref().filter(|audio| audio.engine.is_some()) {
                    Some(audio) => match &audio.status.actual {
                        Some(connection) => audio
                            .status
                            .catalog
                            .label(&connection.choice.id)
                            .map_or_else(|| output::UNAVAILABLE.text(cx).into(), Into::into),
                        None if audio.status.state != foil_audio::PlaybackState::Fault => {
                            output::UNCONNECTED.text(cx).into()
                        }
                        None => output::UNAVAILABLE.text(cx).into(),
                    },
                    None => output::UNAVAILABLE.text(cx).into(),
                };
            inspector_value(
                "inspector-output",
                m::INSPECTOR_OUTPUT.text(cx),
                device,
                colors,
                false,
            )
            .into_any_element()
        };

        settings
            .when(id.is_source(), |settings| {
                let route: SharedString = if channel.is_instrument() {
                    self.midi_route()
                        .filter(|route| route.track == id)
                        .map_or_else(
                            || rec::NO_ROUTE.text(cx).into(),
                            |route| rec::midi_source(locale, &route.source).to_owned().into(),
                        )
                } else {
                    self.recording.track(id).map_or_else(
                        || rec::NO_ROUTE.text(cx).into(),
                        |mapping| rec::route(locale, mapping.route()).into(),
                    )
                };
                let input = m::INPUT.text(cx);
                let name = format!("{input} · {route}");
                let unavailable = if self.recording_busy() {
                    Some(rec::STOP_FIRST)
                } else if self.transport.playing {
                    Some(rec::STOP_SETUP)
                } else if self.session.is_frozen(id) {
                    Some(messages::print::RECORDING_FROZEN)
                } else {
                    None
                };
                let tooltip: SharedString = unavailable.map_or_else(
                    || format!("{name} · {}", rec::SETUP.text(cx)).into(),
                    |reason| reason.text(cx).into(),
                );
                settings.child(
                    row()
                        .gap_2()
                        .child(div().text_color(colors.secondary).flex_none().child(input))
                        .child(
                            button("inspector-recording-setup", "")
                                .flex_1()
                                .min_w_0()
                                .justify_end()
                                .tab_stop(true)
                                .disabled(unavailable.is_some())
                                .accessibility_label(name)
                                .tooltip(tooltip)
                                .child(div().min_w_0().truncate().child(route))
                                .on_click(cx.listener(move |app, _, w, cx| {
                                    app.open_recording_setup(Some(id), w, cx)
                                })),
                        ),
                )
            })
            .child(output)
            .when(channel.is_audio_track(), |settings| {
                let mode = channel.tempo_mode();
                let busy = self.recording_busy();
                let view = cx.weak_entity();
                let name = timing_copy::TRACK_TEMPO.text(cx);
                let value = mode_message(mode).text(cx);
                settings
                    .child(
                        row()
                            .gap_2()
                            .child(div().flex_none().text_color(colors.secondary).child(name))
                            .child(
                                button("track-tempo", value)
                                    .flex_1()
                                    .min_w_0()
                                    .justify_end()
                                    .tab_stop(true)
                                    .dropdown_caret(true)
                                    .disabled(busy)
                                    .accessibility_label(format!("{name} · {value}"))
                                    .dropdown_menu(move |menu, _, cx| {
                                        track_tempo_menu(menu, &view, id, mode, busy, cx)
                                    }),
                            ),
                    )
                    .child(
                        Checkbox::new("play-overlaps")
                            .label(overlap_copy::PLAY_OVERLAPS.text(cx))
                            .checked(channel.play_overlaps())
                            .disabled(self.recording_busy())
                            .on_click(cx.listener(move |app, _: &bool, window, cx| {
                                app.toggle_play_overlaps(id, window, cx)
                            })),
                    )
            })
            .when_some(channel.instrument(), |settings, name| {
                settings.child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .text_color(colors.secondary)
                                .child(editor::INSTRUMENT.text(cx)),
                        )
                        .child(self.instrument_slot_button(
                            DeviceSite::Inspector,
                            channel,
                            name,
                            window,
                            cx,
                        )),
                )
            })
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
                    .child(inspector_value(
                        "inspector-clip-start",
                        m::CLIP_START.text(cx),
                        messages::transport::musical_position(self.session.tempo(), beats.start)
                            .unwrap_or_else(|| m::EMPTY.text(cx).into()),
                        colors,
                        true,
                    ))
                    .child(inspector_value(
                        "inspector-clip-end",
                        m::CLIP_END.text(cx),
                        messages::transport::musical_position(self.session.tempo(), beats.end)
                            .unwrap_or_else(|| m::EMPTY.text(cx).into()),
                        colors,
                        true,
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
                    .children(self.clip_timing_properties(clip, cx))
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

    fn clip_timing_properties(&self, clip: &Clip, cx: &mut Context<Self>) -> Option<Div> {
        if self.session.is_demo() {
            return None;
        }
        let Material::Wav(media) = clip.material() else {
            return None;
        };
        let media = self.session.media(*media)?;
        let placement = clip.placement()?;
        let colors = palette(cx);
        let timing = placement.take_timing().or_else(|| media.file_timing());
        let stretched = self
            .session
            .channel(clip.channel())
            .is_some_and(|channel| channel.tempo_mode() == AudioTempo::Stretch);
        let file = format!(
            "{} · {}",
            timing_copy::FILE_TEMPO.text(cx),
            file_tempo_text(timing, cx)
        );
        let speed = format!(
            "{} · {}×",
            timing_copy::SPEED.text(cx),
            speed_text(placement.speed_ppm())
        );
        let busy = self.recording_busy();
        Some(
            column()
                .gap_1()
                .items_start()
                .child(
                    button("file-tempo", file.clone())
                        .tab_stop(true)
                        .disabled(busy)
                        .accessibility_label(file)
                        .tooltip(timing_copy::FILE_TEMPO_MENU.text(cx))
                        .on_click(cx.listener(|app, _, w, cx| app.open_file_tempo(w, cx))),
                )
                .child(
                    button("clip-speed", speed.clone())
                        .tab_stop(true)
                        .disabled(busy)
                        .accessibility_label(speed)
                        .tooltip(timing_copy::SPEED_MENU.text(cx))
                        .on_click(cx.listener(|app, _, w, cx| app.open_clip_speed(w, cx))),
                )
                .when(stretched && timing.is_none(), |d| {
                    let text = timing_copy::NO_FILE_TEMPO.text(cx);
                    d.child(
                        div()
                            .id("inspector-no-file-tempo")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(text)
                            .text_color(colors.secondary)
                            .child(text),
                    )
                }),
        )
    }

    pub(crate) fn parameter_row(
        &self,
        site: Site,
        param: Param,
        label: &str,
        cx: &mut Context<Self>,
    ) -> Div {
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
                    .min_w_0()
                    .text_color(colors.secondary)
                    .text_ellipsis()
                    .child(SharedString::from(label)),
            )
            .child(self.inline_slider(site, param, cx))
            .children(self.readout(site, param, value, cx).map(|button| {
                button
                    .px_0()
                    .flex_none()
                    // An effect's values change length (1 kHz, 1.421 kHz) while they are
                    // adjusted; the slider beside them must not change width with them.
                    .when(site == Site::Effect, |button| button.min_w(unit(80.)))
            }))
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
        let label = if inserts {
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
            if matches!(device, DeviceId::Plugin(_)) {
                app.open_plugin_editor(device, cx);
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
            DeviceSite::Inspector | DeviceSite::Slots | DeviceSite::Mastering => button(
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
        if let Some(members) = &mut self.mixer.new_group {
            members.retain(|id| self.session.channel(*id).is_some());
        }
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
            self.mixer.new_group = None;
            if overlay.trigger.is_rendered(window) {
                overlay.trigger.focus(window, cx);
            } else if let Some(fallback) = overlay.fallback.filter(|h| h.is_rendered(window)) {
                fallback.focus(window, cx);
            } else if overlay.channel.can_send() && self.layout(window).show_arrange {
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
                    if matches!(device, DeviceId::Plugin(_)) {
                        body = body.child(self.plugin_insert_row(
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
                    body = self.effect_drop_region(
                        body.child(self.rack_add(DeviceSite::Slots, id, false, cx)),
                        EffectDestination::Insert(id),
                        cx,
                    );
                    body = body.children(self.bus_controls(DeviceSite::Slots, channel, window, cx));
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
                            body.child(self.plugin_send_row(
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
            OverlayKind::NewGroup => {
                body = body.child(self.new_group_form(cx));
                m::NEW_GROUP_TITLE.text(cx).into()
            }
        };
        let back = matches!(overlay.kind, OverlayKind::Device(_)) && overlay.return_slot.is_some();
        let new_group = overlay.kind == OverlayKind::NewGroup;
        let close = button(
            "mixer-overlay-close",
            if back {
                m::BACK_TO_INSERTS.text(cx)
            } else if overlay.return_send.is_some() {
                m::BACK_TO_SENDS.text(cx)
            } else if new_group {
                messages::adjustment::CANCEL.text(cx)
            } else {
                m::CLOSE.text(cx)
            },
        )
        .when(new_group, |b| b.tab_stop(true))
        .on_click(cx.listener(|app, _, window, cx| {
            app.dismiss_mixer(window, cx);
        }));
        let footer = row()
            .justify_end()
            .gap_2()
            .child(close)
            .when(new_group, |footer| {
                footer.child(
                    button("new-group-create", m::CREATE_GROUP.text(cx))
                        .tab_stop(true)
                        .disabled(self.mixer.group_input.read(cx).value().trim().is_empty())
                        .on_click(cx.listener(|app, _, window, cx| app.create_group(window, cx))),
                )
            });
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
            .child(footer);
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

impl FoilApp {
    fn open_new_group(
        &mut self,
        member: ChannelId,
        trigger: FocusHandle,
        fallback: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.channel(member).is_none() {
            return;
        }
        let locale = messages::Locale::get(cx);
        let channels = self.session.channels();
        // One of this many numbers is free, since each channel takes at most one.
        let name = (1..=channels.len() + 1)
            .map(|number| m::default_group(locale, number))
            .find(|name| channels.iter().all(|channel| channel.name() != name))
            .unwrap_or_default();
        self.mixer.new_group = Some(BTreeSet::from([member]));
        self.mixer
            .group_input
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.open_mixer(
            member,
            OverlayKind::NewGroup,
            trigger,
            Some(fallback),
            window,
            cx,
        );
        self.mixer.group_input.focus_handle(cx).focus(window, cx);
    }

    fn new_group_form(&self, cx: &mut Context<Self>) -> Div {
        let colors = palette(cx);
        let name = m::GROUP_NAME.text(cx);
        let members = self.mixer.new_group.as_ref();
        column()
            .gap_1()
            .child(div().text_color(colors.secondary).child(name))
            .child(
                div().key_context("FoilGroupName").child(
                    text_input(&self.mixer.group_input, cx)
                        .id("new-group-name")
                        .accessibility_id("new-group-name")
                        .aria_label(name)
                        .small()
                        .w_full(),
                ),
            )
            .child(
                div()
                    .pt_2()
                    .text_color(colors.secondary)
                    .child(m::GROUP_MEMBERS.text(cx)),
            )
            .child(
                column()
                    .id("new-group-members")
                    .gap_1()
                    .max_h_48()
                    .overflow_y_scroll()
                    .children(
                        self.session
                            .channels()
                            .iter()
                            .filter(|channel| channel.id() != ChannelId::Master)
                            .map(|channel| {
                                let id = channel.id();
                                Checkbox::new(format!("new-group-member-{id:?}"))
                                    .checked(members.is_some_and(|set| set.contains(&id)))
                                    .label(SharedString::from(channel.shared_name()))
                                    .on_click(cx.listener(move |app, checked, _, cx| {
                                        if let Some(members) = &mut app.mixer.new_group {
                                            if *checked {
                                                members.insert(id);
                                            } else {
                                                members.remove(&id);
                                            }
                                            cx.notify();
                                        }
                                    }))
                            }),
                    ),
            )
    }

    fn create_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(members) = &self.mixer.new_group else {
            return;
        };
        let name = self.mixer.group_input.read(cx).value();
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let operation = RoutingOp::AddGroup {
            name: name.into(),
            members: members.iter().copied().collect(),
        };
        let revision = self.session.revision();
        self.routing_edit(operation, window, cx);
        // A refused group leaves the popover open for another try.
        if self.session.revision() != revision {
            self.dismiss_mixer(window, cx);
        }
    }

    fn commit_group_name(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.mixer.rename.iter().find(|f| f.input == *input) else {
            return;
        };
        let Some(id) = field.shown.borrow().as_ref().map(|shown| shown.0) else {
            return;
        };
        let name = input.read(cx).value();
        self.rename_group(id, &name, window, cx);
        self.show_group_name(input, window, cx);
    }

    fn rename_group(
        &mut self,
        id: ChannelId,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim();
        if name.is_empty()
            || self
                .session
                .channel(id)
                .is_none_or(|group| group.name() == name)
        {
            return;
        }
        self.routing_edit(
            RoutingOp::RenameGroup {
                channel: id,
                name: name.into(),
            },
            window,
            cx,
        );
    }

    /// Restores a committed or blank field to its group's name. A name the project
    /// refused stays as typed.
    fn show_group_name(
        &mut self,
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.mixer.rename.iter().find(|f| f.input == *input) else {
            return;
        };
        let mut shown = field.shown.borrow_mut();
        let Some((id, shown_name)) = shown.as_mut() else {
            return;
        };
        let Some(group) = self.session.channel(*id) else {
            return;
        };
        let value = input.read(cx).value();
        if value.trim().is_empty() || value.trim() == group.name() {
            *shown_name = group.shared_name().into();
            input.update(cx, |input, cx| {
                input.set_value(shown_name.clone(), window, cx)
            });
        }
    }

    /// Escape in a rename field drops the typed name and leaves the field.
    /// Drops only the text being composed, keeping what was typed before it.
    pub(crate) fn dismiss_group_name_composition(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let rename = self.mixer.rename.iter().map(|field| &field.input);
        let Some(input) = std::iter::once(&self.mixer.group_input)
            .chain(rename)
            .find(|input| input.read(cx).is_composing())
        else {
            return false;
        };
        input.update(cx, |input, cx| {
            // Without a range this replaces the marked text.
            input.replace_text_in_range(None, "", window, cx);
        });
        true
    }

    pub(crate) fn dismiss_group_name(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self
            .mixer
            .rename
            .iter()
            .find(|field| field.focused(window, cx))
        else {
            return false;
        };
        if let Some((_, name)) = field.shown.borrow().as_ref() {
            field
                .input
                .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
        }
        match &self.mixer.overlay {
            Some(overlay) => overlay.focus.focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
        true
    }

    /// The remove control of a bus, with the rename field a group also has.
    fn bus_controls(
        &self,
        site: DeviceSite,
        channel: &Channel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = channel.id();
        if matches!(id, ChannelId::Fx(_)) {
            return Some(self.remove_return(site, id, cx).into_any_element());
        }
        if !id.is_group() {
            return None;
        }
        let field = &self.mixer.rename[match site {
            DeviceSite::Inspector => 1,
            DeviceSite::Slots => 2,
            _ => 0,
        }];
        let focused = field.focused(window, cx);
        let mut shown = field.shown.borrow_mut();
        let stale = match &*shown {
            Some((group, name)) if *group == id => !focused && name.as_ref() != channel.name(),
            Some((group, name)) => {
                // The field still holds what was typed for the group it showed before.
                let typed = field.input.read(cx).value();
                if typed != *name {
                    let group = *group;
                    let view = cx.weak_entity();
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |app, cx| app.rename_group(group, &typed, window, cx))
                            .ok();
                    });
                }
                true
            }
            None => true,
        };
        if stale {
            let name = SharedString::from(channel.shared_name());
            field
                .input
                .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
            *shown = Some((id, name));
        }
        let label = m::GROUP_NAME.text(cx);
        let input_id: SharedString = format!("{}-group-name-{id:?}", site.prefix()).into();
        Some(
            column()
                .flex_none()
                .gap_1()
                .child(
                    div().key_context("FoilGroupName").child(
                        text_input(&field.input, cx)
                            .id(input_id.clone())
                            .accessibility_id(input_id)
                            .aria_label(label)
                            .xsmall()
                            .h_6()
                            .w_full(),
                    ),
                )
                .child(
                    button(
                        format!("{}-remove-group-{id:?}", site.prefix()),
                        m::REMOVE_GROUP.text(cx),
                    )
                    .tab_stop(true)
                    .on_click(cx.listener(move |app, _, window, cx| {
                        app.dismiss_mixer(window, cx);
                        app.routing_edit(RoutingOp::RemoveGroup(id), window, cx);
                    })),
                )
                .into_any_element(),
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

fn inspector_value(
    id: &'static str,
    label: &'static str,
    value: impl Into<SharedString>,
    colors: Palette,
    numeric: bool,
) -> Div {
    let value = value.into();
    let full: SharedString = format!("{label} · {value}").into();
    row()
        .gap_2()
        .justify_between()
        .child(div().flex_none().text_color(colors.secondary).child(label))
        .child(
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(full.clone())
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .min_w_0()
                .text_right()
                .truncate()
                .when(numeric, |v| v.font(crate::theme::numeric_font()))
                .child(value),
        )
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
                            .text_size(CAPTION_SIZE)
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
        .justify_center()
        .gap(unit(1.))
        .px(unit(2.))
        .child(meter_rail(levels[0], holds[0], colors))
        .child(meter_rail(levels[1], holds[1], colors))
}

fn meter_rail(level: Option<f32>, hold: Option<f32>, colors: Palette) -> Div {
    div()
        .relative()
        .w_1()
        .flex_none()
        .my(unit(THUMB_INSET))
        .rounded_sm()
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
    use super::{Bank, ChannelId, meter_bands, ratio};

    #[gpui_kit::test]
    async fn a_group_name_escape_ends_composition_before_closing_the_popover(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            AppContext, ElementInputHandler,
            test::{TestInput, TestWindowExt},
        };

        cx.update(crate::initialize).unwrap();
        let (handle, view) = crate::tests::open(cx, 1280., 800.).await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            view.update(cx, |app, cx| {
                let focus = app.focus.clone();
                app.open_new_group(ChannelId::Vocal, focus.clone(), focus, window, cx);
            });
        })
        .unwrap();
        let name = cx
            .update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let input = view.read(cx).mixer.group_input.clone();
                let name = input.read(cx).value();
                let bounds = window.find("new-group-name").bounds();
                let mut ime =
                    TestInput::new(ElementInputHandler::new(bounds, input.clone()), window);
                ime.compose_text(None, "그", Some(1..1), cx);
                assert!(input.read(cx).is_composing());
                assert_ne!(input.read(cx).value(), name);
                window.press("escape", cx);
                name
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.find("new-group-name").visible());
            let input = view.read(cx).mixer.group_input.read(cx);
            assert!(!input.is_composing());
            assert_eq!(input.value(), name);
            window.press("escape", cx);
            assert!(window.try_find("new-group-name").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn mixer_filter_escape_cancels_preedit_before_clearing_filters(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{
            AppContext, ElementInputHandler,
            test::{TestInput, TestWindowExt},
        };

        cx.update(crate::initialize).unwrap();
        let (handle, view) = crate::tests::open(cx, 1920., 1044.).await;
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            if window.try_find("mix-filter").is_none() {
                window.press("f3", cx);
            }
            window.click("mix-filter", cx);
            window.input("Drum", cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(handle, |_, window, cx| {
            let bounds = window.find("mix-filter").bounds();
            let input = view.read(cx).mixer.filter.clone();
            window.press("secondary-a", cx);
            TestInput::new(ElementInputHandler::new(bounds, input.clone()), window).compose_text(
                None,
                "한",
                Some(1..1),
                cx,
            );
            assert!(input.read(cx).is_composing());
            window.press("escape", cx);
            assert!(!input.read(cx).is_composing());
            assert_eq!(window.find("mix-filter").value(), Some("Drum"));
            assert_eq!(window.find("mix-filter").focused(), Some(true));
            window.press("escape", cx);
            assert_eq!(window.find("mix-filter").value(), Some(""));
            assert!(!view.read(cx).transport.playing);
        })
        .unwrap();
    }

    #[test]
    fn banking_reaches_last_channel_with_or_without_the_navigation_list() {
        let default = Bank::new(944., 10, 0);
        assert!(default.show_list);
        assert!(default.visible < 10);
        let shifted = Bank::new(944., 10, usize::MAX);
        assert_eq!(shifted.first + shifted.visible, 10);
        let wide = Bank::new(1488., 10, shifted.first);
        assert_eq!(wide.first..wide.first + wide.visible, 0..10);
        let minimum = Bank::new(640., 10, usize::MAX);
        assert!(!minimum.show_list);
        assert_eq!(minimum.first + minimum.visible, 10);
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
