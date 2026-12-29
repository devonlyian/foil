use super::*;
use crate::{
    arrange::text_input,
    layout::{
        INSPECTOR_CHANNEL_HEIGHT, MIX_CHANNEL_LIST_WIDTH, MIX_NAME_HEIGHT, MIX_RACK_HEADER, Side,
    },
    messages::{Message, mastering, recording as rec},
    theme::{BODY_SIZE, CAPTION_SIZE, LABEL_SIZE, numeric_font},
};

impl FoilApp {
    pub(super) fn channel_list(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let view = cx.weak_entity();
        let count = self.mixer.channel_count(self.session.channels().len());
        let list = uniform_list("mix-channel-list-rows", count, move |range, _, cx| {
            let Some(view) = view.upgrade() else {
                return Vec::new();
            };
            let app = view.read(cx);
            range
                .filter_map(|row_ix| {
                    let ix = app.mixer.channel_index(row_ix)?;
                    app.session.channels().get(ix).map(|channel| (ix, channel))
                })
                .map(|(ix, channel)| {
                    let id = channel.id();
                    let selected = app.selected == id;
                    let label = SharedString::from(channel.shared_name());
                    let view = view.downgrade();
                    Button::new(channel_id("mix-list-channel", id))
                        .ghost()
                        .xsmall()
                        .compact()
                        .h_6()
                        .w_full()
                        .px_1()
                        .selected(selected)
                        .when(selected, |b| b.bg(colors.console_strip_selected))
                        .accessibility_label(label.clone())
                        .tooltip(label.clone())
                        .child(
                            row()
                                .w_full()
                                .gap_1()
                                .child(track_number(id.is_source().then_some(ix + 1), colors))
                                .child(strip_glyph(
                                    channel,
                                    app.session.is_frozen(channel.id()),
                                    colors,
                                    cx,
                                ))
                                .child(div().w_1().h_4().flex_none().bg(colors.track(id).0))
                                .child(div().flex_1().truncate().child(label)),
                        )
                        .on_click(move |_, window, cx| {
                            if let Some(view) = view.upgrade() {
                                view.update(cx, |app, cx| {
                                    app.choose_list_channel(id, window, cx);
                                });
                            }
                        })
                })
                .collect()
        })
        .track_scroll(&self.mixer.list_scroll)
        .flex_1()
        .min_h_0();
        let no_matches = m::NO_MATCHING_CHANNELS.text(cx);
        column()
            .id("mix-channel-list")
            .test_support()
            .role(Role::Group)
            .aria_label(m::CHANNELS.text(cx))
            .w(unit(MIX_CHANNEL_LIST_WIDTH))
            .flex_none()
            .bg(colors.panel)
            .border_r_1()
            .border_color(colors.gutter)
            .child(
                row()
                    .h_6()
                    .flex_none()
                    .justify_center()
                    .bg(colors.header)
                    .text_size(BODY_SIZE)
                    .child(m::CHANNELS.text(cx)),
            )
            .when(count != 0, |pane| pane.child(list))
            .when(count == 0, |pane| {
                pane.child(
                    column()
                        .flex_1()
                        .min_h_0()
                        .items_start()
                        .justify_center()
                        .px_2()
                        .gap_1()
                        .child(
                            div()
                                .id("mix-no-matches")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(no_matches)
                                .text_size(BODY_SIZE)
                                .text_color(colors.secondary)
                                .child(no_matches),
                        )
                        .child(
                            button("mix-clear-filter", m::CLEAR_CHANNEL_FILTER.text(cx))
                                .tab_stop(true)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.clear_channel_filter(window, cx);
                                    app.mixer.filter.focus_handle(cx).focus(window, cx);
                                })),
                        ),
                )
            })
            .child(self.channel_filter_controls(cx))
    }

    fn channel_filter_controls(&self, cx: &Context<Self>) -> Div {
        let colors = palette(cx);
        let view = cx.weak_entity();
        let filter = m::FILTER_CHANNELS.text(cx);
        let kind = m::FILTER_KIND.text(cx);
        row()
            .key_context("FoilMixFilter")
            .flex_none()
            .gap_1()
            .px_1()
            .py_1()
            .border_t_1()
            .border_color(colors.gutter)
            .child(
                div().min_w_0().flex_1().child(
                    text_input(&self.mixer.filter, cx)
                        .id("mix-filter")
                        .accessibility_id("mix-filter")
                        .aria_label(filter)
                        .xsmall()
                        .h_6()
                        .w_full()
                        .bg(colors.control)
                        .border_color(colors.outline)
                        .text_size(BODY_SIZE),
                ),
            )
            .child(
                button("mix-filter-kind", self.mixer.kind.label().text(cx))
                    .flex_none()
                    .tab_stop(true)
                    .dropdown_caret(true)
                    .accessibility_label(format!("{kind}: {}", self.mixer.kind.label().text(cx)))
                    .tooltip(kind)
                    .dropdown_menu(move |menu, _, cx| {
                        let Some(app) = view.upgrade() else {
                            return menu;
                        };
                        let selected = app.read(cx).mixer.kind;
                        ChannelFilter::ALL.into_iter().fold(menu, |menu, kind| {
                            let view = view.clone();
                            menu.item(
                                PopupMenuItem::new(kind.label().text(cx))
                                    .checked(kind == selected)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |app, cx| app.set_channel_filter(kind, cx))
                                            .ok();
                                    }),
                            )
                        })
                    }),
            )
    }

    pub(super) fn confirm_channel_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mixer.channel_count(self.session.channels().len()) == 0 {
            return;
        }
        let Some(id) = self
            .mixer
            .channel_index(0)
            .and_then(|ix| self.session.channels().get(ix))
            .map(Channel::id)
        else {
            return;
        };
        self.choose_list_channel(id, window, cx);
        self.mixer
            .list_scroll
            .scroll_to_item(0, ScrollStrategy::Nearest);
    }

    fn choose_list_channel(&mut self, id: ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.channel(id).is_some() {
            self.select_mix_channel(id, window, cx);
            self.reveal_mix_channel(id, window);
        }
    }

    fn select_mix_channel(&mut self, id: ChannelId, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_adjustment(window, cx);
        self.select_channel(id, window, cx);
        self.reveal_timeline_channel(id, window);
        self.refresh_waveforms(window);
        cx.notify();
    }

    pub(super) fn channel_strip(
        &self,
        channel: &Channel,
        number: Option<usize>,
        density: Density,
        review: Option<ReviewState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + ParentElement + use<> {
        let id = channel.id();
        let colors = palette(cx);
        let master = id == ChannelId::Master;
        let selected = self.selected_mixer_channel().is_some_and(|c| c.id() == id);
        let name_id = channel_id("mix-channel", id);
        let owner = keyed_focus(name_id.clone(), true, window, cx);
        let label = SharedString::from(channel.shared_name());
        let name = Button::new(name_id)
            .ghost()
            .xsmall()
            .compact()
            .h(unit(MIX_NAME_HEIGHT))
            .w_full()
            .px_1()
            .accessibility_label(label.clone())
            .tooltip(label.clone())
            .track_focus(&owner)
            .selected(selected)
            .bg(if master {
                colors.header
            } else {
                colors.track(id).0
            })
            .text_color(if master {
                colors.text
            } else {
                colors.on_accent
            })
            .when(selected, |b| b.font_weight(FontWeight::SEMIBOLD))
            .child(div().min_w_0().truncate().child(label))
            .on_click(cx.listener(move |app, _, window, cx| {
                app.select_mix_channel(id, window, cx);
            }));
        let rack = self.console_racks(channel, density, review, &owner, window, cx);
        column()
            .id(channel_id("mix-strip", id))
            .test_support()
            .relative()
            .w(unit(MIX_STRIP_WIDTH))
            .h_full()
            .flex_none()
            .border_color(colors.gutter_edge)
            .when(!master, |v| v.border_r_1())
            .when(master, |v| v.border_l_1())
            .bg(if selected {
                colors.console_strip_selected
            } else if master {
                colors.main_strip
            } else {
                colors.overview
            })
            .when(!master, |v| v.child(track_rule(colors, id)))
            .child(rack)
            .when(!master && density != Density::Compact, |v| {
                v.child(track_rule(colors, id))
            })
            .child(self.strip_controls(
                channel,
                ControlsView {
                    site: DeviceSite::Strip,
                    owner: &owner,
                    density,
                    number,
                },
                window,
                cx,
            ))
            .child(name.flex_none())
    }

    pub(super) fn inspector_channel_strip(
        &self,
        channel: &Channel,
        number: Option<usize>,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = palette(cx);
        let id = channel.id();
        let master = id == ChannelId::Master;
        let review = self.session.review(self.transport.beat);
        let rack = RackView {
            site: DeviceSite::Inspector,
            owner,
            eq: eq_row(review, id),
            inline: true,
        };
        let name = SharedString::from(channel.shared_name());
        let racks = column()
            .flex_1()
            .min_w_0()
            .border_l_1()
            .border_color(colors.gutter_edge)
            .child(
                self.strip_rack(channel, Rack::Inserts, rack, window, cx)
                    .h(relative(if id.can_send() { 0.67 } else { 1. }))
                    .flex_none(),
            )
            .when(id.can_send(), |v| {
                v.child(
                    self.strip_rack(channel, Rack::Sends, rack, window, cx)
                        .flex_1()
                        .min_h_0(),
                )
            });
        column()
            .id(channel_id("inspector-strip", id))
            .test_support()
            .role(Role::Group)
            .aria_label(m::panel_title(channel.name(), m::CHANNEL_STRIP.text(cx)))
            .h(unit(INSPECTOR_CHANNEL_HEIGHT))
            .flex_none()
            .bg(if master {
                colors.main_strip
            } else {
                colors.overview
            })
            .when(!master, |v| v.child(track_rule(colors, id)))
            .child(
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(
                        self.strip_controls(
                            channel,
                            ControlsView {
                                site: DeviceSite::Inspector,
                                owner,
                                density: Density::Expanded(false),
                                number,
                            },
                            window,
                            cx,
                        )
                        .w(unit(MIX_STRIP_WIDTH))
                        .flex_none(),
                    )
                    .child(racks),
            )
            .child(
                div()
                    .h(unit(MIX_NAME_HEIGHT))
                    .flex_none()
                    .px_1()
                    .text_center()
                    .text_size(BODY_SIZE)
                    .truncate()
                    .bg(if master {
                        colors.header
                    } else {
                        colors.track(id).0
                    })
                    .text_color(if master {
                        colors.text
                    } else {
                        colors.on_accent
                    })
                    .child(name),
            )
    }

    fn console_racks(
        &self,
        channel: &Channel,
        density: Density,
        review: Option<ReviewState>,
        owner: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = channel.id();
        let colors = palette(cx);
        if density == Density::Compact {
            let eq = eq_row(review, id);
            let mut rack = row().h_6().flex_none().justify_center().bg(colors.control);
            if self.session.is_demo() {
                if !channel.inserts().is_empty() {
                    rack = rack.child(self.slot_button(
                        channel,
                        SlotList::Inserts(eq),
                        owner,
                        window,
                        cx,
                    ));
                }
                if !channel.sends().is_empty() {
                    rack =
                        rack.child(self.slot_button(channel, SlotList::Sends, owner, window, cx));
                }
            } else {
                rack = rack.child(self.rack_count(
                    DeviceSite::Strip,
                    channel,
                    false,
                    owner,
                    window,
                    cx,
                ));
                if id.can_send() {
                    rack = rack.child(self.rack_count(
                        DeviceSite::Strip,
                        channel,
                        true,
                        owner,
                        window,
                        cx,
                    ));
                }
            }
            return rack;
        }
        let expanded = matches!(density, Density::Expanded(_));
        let has_send_rows = matches!(density, Density::Expanded(true));
        let rack = RackView {
            site: DeviceSite::Strip,
            owner,
            eq: eq_row(review, id),
            inline: expanded,
        };
        let inserts = self.strip_rack(channel, Rack::Inserts, rack, window, cx);
        column()
            .flex_none()
            .child(inserts.h(unit(if expanded { 60. } else { MIX_RACK_HEADER })))
            .child(
                div()
                    .h(unit(if has_send_rows { 50. } else { MIX_RACK_HEADER }))
                    .when(id.can_send(), |v| {
                        v.child(
                            self.strip_rack(
                                channel,
                                Rack::Sends,
                                RackView {
                                    inline: has_send_rows,
                                    ..rack
                                },
                                window,
                                cx,
                            )
                            .h_full(),
                        )
                    }),
            )
    }

    fn strip_rack(
        &self,
        channel: &Channel,
        rack: Rack,
        view: RackView<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + Styled + use<> {
        let RackView {
            site,
            owner,
            eq,
            inline,
        } = view;
        let id = channel.id();
        let colors = palette(cx);
        let demo = self.session.is_demo();
        let sends = rack == Rack::Sends;
        let populated = if sends {
            !channel.sends().is_empty()
        } else {
            !channel.inserts().is_empty() || id.is_group()
        };
        let header = row()
            .flex_none()
            .h(unit(MIX_RACK_HEADER))
            .px_1()
            .bg(colors.control)
            .text_size(LABEL_SIZE)
            .text_color(colors.caption)
            .child(div().flex_1().truncate().child(rack.label().text(cx)))
            .when(site == DeviceSite::Strip && populated, |v| {
                if demo {
                    v.child(self.slot_button(
                        channel,
                        if sends {
                            SlotList::Sends
                        } else {
                            SlotList::Inserts(eq)
                        },
                        owner,
                        window,
                        cx,
                    ))
                } else {
                    v.child(self.rack_list_button(site, channel, sends, owner, window, cx))
                }
            })
            .when(!demo, |v| v.child(self.rack_add(site, id, sends, cx)));
        let region = column()
            .id(format!("{}-{}-rack-{id:?}", site.prefix(), rack.key()))
            .test_support()
            .role(Role::Group)
            .aria_label(rack.label().text(cx))
            .min_w_0()
            .border_b_1()
            .border_color(colors.gutter)
            .child(header);
        let region = self.effect_drop_region(
            region,
            if sends {
                EffectDestination::Send(id)
            } else {
                EffectDestination::Insert(id)
            },
            cx,
        );
        // Header-only racks expose the full list without creating clipped tab stops.
        if !inline {
            return region;
        }
        let inspector = site == DeviceSite::Inspector;
        let inline_limit = if inspector { usize::MAX } else { 1 };
        let mut rows = column()
            .id(format!("{}-{}-rows-{id:?}", site.prefix(), rack.key()))
            .flex_1()
            .min_h_0();
        if sends {
            for &(target, _) in channel.sends().iter().take(inline_limit) {
                let Some(destination) = self.session.channel(target) else {
                    continue;
                };
                rows = if demo {
                    let label = m::send_short(destination);
                    rows.child(self.parameter_row(
                        site.adjustment(),
                        Param::Send(id, target),
                        label,
                        cx,
                    ))
                } else {
                    rows.child(row().flex_none().child(self.plugin_send_row(
                        site,
                        id,
                        destination,
                        owner,
                        window,
                        cx,
                    )))
                };
            }
        } else {
            for device in channel.inserts().iter().copied().take(inline_limit) {
                rows = if demo {
                    rows.child(
                        row()
                            .h_6()
                            .flex_none()
                            .child(self.device_button(
                                DeviceSlot {
                                    site,
                                    channel,
                                    device,
                                    eq: eq.filter(|_| device == DeviceId::Eq),
                                    room_for_value: site == DeviceSite::Inspector,
                                },
                                Some(owner),
                                window,
                                cx,
                            ))
                            .child(self.bypass_button(site, channel, device, cx)),
                    )
                } else {
                    rows.child(row().flex_none().child(self.plugin_insert_row(
                        site,
                        channel,
                        device,
                        Some(owner),
                        window,
                        cx,
                    )))
                };
                if site == DeviceSite::Inspector
                    && demo
                    && let Some(change) = eq.filter(|_| device == DeviceId::Eq)
                {
                    rows = rows.child(self.eq_summary(change, colors, cx));
                }
            }
            if site == DeviceSite::Inspector && !demo {
                rows = rows.children(self.bus_controls(site, channel, window, cx));
            }
        }
        if inspector {
            region.child(rows.overflow_y_scrollbar())
        } else {
            region.child(rows)
        }
    }

    fn strip_controls(
        &self,
        channel: &Channel,
        view: ControlsView<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let ControlsView {
            site,
            owner,
            density,
            number,
        } = view;
        let id = channel.id();
        let master = id == ChannelId::Master;
        let demo = self.session.is_demo();
        let colors = palette(cx);
        let gain = Param::Gain(id);
        let pan = Param::Pan(id);
        let adjustment = site.adjustment();
        let compact = density == Density::Compact;
        let switches = row()
            .h_6()
            .flex_none()
            .justify_center()
            .children([false, true].map(|solo| {
                strip_switch(
                    self.channel_toggle(site.prefix(), channel, solo, cx),
                    colors,
                )
            }));
        let direct = (master && !demo && site == DeviceSite::Strip)
            .then(|| self.direct_monitor_button(cx))
            .flatten()
            .map(|b| strip_switch(b, colors));
        let record = (!demo && (channel.is_audio_track() || channel.is_instrument()))
            .then(|| self.strip_record_buttons(channel, site, cx));
        let toggles = if let Some((arm, monitor)) = record {
            if compact {
                column()
                    .flex_none()
                    .child(switches.child(arm).child(monitor))
            } else {
                column()
                    .flex_none()
                    .child(switches)
                    .child(row().h_6().flex_none().child(arm).child(monitor))
            }
        } else if compact {
            column().flex_none().child(switches.children(direct))
        } else {
            column()
                .flex_none()
                .child(switches)
                .when(!demo && site == DeviceSite::Strip, |v| {
                    v.child(row().h_6().flex_none().children(direct))
                })
        };
        let (levels, holds, peak, description, connected, clipped) =
            if let Some(audio) = &self.audio {
                let meter = audio.meter(id);
                let levels = meter.sides.map(|side| m::finite_db(side.level_db));
                let holds = meter.sides.map(|side| m::finite_db(side.hold_db));
                let connected = audio.status.actual.is_some();
                (
                    levels,
                    holds,
                    m::sample_peak(messages::Locale::get(cx), connected, meter.number_db()),
                    m::sample_meter_description(
                        messages::Locale::get(cx),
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
                    m::meter_description(messages::Locale::get(cx), channel.name(), levels),
                    true,
                    false,
                )
            };
        let fader = div()
            .w(unit(28.))
            .flex_none()
            .child(self.slider(adjustment, gain, true, cx));
        let meter = row()
            .id(channel_id(
                if site == DeviceSite::Strip {
                    "mix-peak"
                } else {
                    "inspector-peak"
                },
                id,
            ))
            .test_support()
            .role(Role::Group)
            .aria_label(description.clone())
            .items_stretch()
            .flex_1()
            .min_w_0()
            .tooltip(move |window, cx| Tooltip::new(description.clone()).build(window, cx))
            .child(scale_labels(density, colors))
            .child(meter(levels, holds, colors));
        let readout = row()
            .h_6()
            .flex_none()
            .justify_center()
            .gap(unit(2.))
            .children(
                self.value(gain)
                    .and_then(|value| self.readout(adjustment, gain, value, cx))
                    .map(|b| b.px_0().text_size(BODY_SIZE)),
            )
            .when(
                site == DeviceSite::Strip && !self.reads_automation(gain),
                |v| v.child(div().text_size(LABEL_SIZE).child(m::GAIN_UNIT.text(cx))),
            );
        let peak_tip = if demo && master {
            if self.session.bypassed(id, DeviceId::Limiter) {
                m::LIMITER_BYPASSED
            } else {
                m::LIMITER_SHORT
            }
        } else {
            m::LEVEL_UNIT
        };
        let peak_readout = row()
            .flex_none()
            .gap(unit(2.))
            .text_size(CAPTION_SIZE)
            .text_color(colors.caption)
            .child(
                div()
                    .id(channel_id("peak-value", id))
                    .font(numeric_font())
                    .tooltip(move |window, cx| Tooltip::new(peak_tip.text(cx)).build(window, cx))
                    .child(peak),
            )
            .when(!demo, |d| {
                let label = m::clip_latch(messages::Locale::get(cx), channel.name(), clipped);
                let latch_id = channel_id(
                    if site == DeviceSite::Strip {
                        "mix-clip-latch"
                    } else {
                        "inspector-clip-latch"
                    },
                    id,
                );
                let focus = keyed_focus(latch_id.clone(), true, window, cx);
                d.child(
                    button(latch_id, if clipped { "!" } else { " " })
                        .outline()
                        .track_focus(&focus)
                        .w(unit(14.))
                        .h_6()
                        .px_0()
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
        let pan_readout = self
            .value(pan)
            .and_then(|value| self.readout(adjustment, pan, value, cx))
            .map(|b| b.h_6().px_1().text_size(LABEL_SIZE));
        let pan_slider = self.inline_slider(adjustment, pan, cx);
        column()
            .flex_1()
            .min_h_0()
            .px_1()
            .child(if !matches!(density, Density::Expanded(_)) {
                row()
                    .h_6()
                    .flex_none()
                    .child(pan_slider)
                    .children(pan_readout)
            } else {
                column()
                    .flex_none()
                    .child(pan_slider.flex_none())
                    .children(pan_readout)
            })
            .child(toggles)
            .child(
                row()
                    .h_6()
                    .flex_none()
                    .justify_between()
                    .child(readout)
                    .when(connected || !demo, |v| v.child(peak_readout)),
            )
            .child(if master {
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(fader)
                    .child(meter)
            } else {
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(meter)
                    .child(fader)
                    .child(div().w_2().flex_none())
            })
            .map(|column| {
                let numbers = row()
                    .h_5()
                    .flex_none()
                    .justify_between()
                    .px_1()
                    .child(track_number(number, colors))
                    .when(!master, |v| {
                        v.child(strip_glyph(channel, self.session.is_frozen(id), colors, cx))
                    });
                if site != DeviceSite::Strip || demo {
                    return column.child(numbers);
                }
                // Master has no output to choose: its row opens the stage that follows it.
                let output = if master {
                    Some(self.mastering_button(cx).into_any_element())
                } else {
                    self.channel_output_button(site, channel, owner, window, cx)
                        .map(IntoElement::into_any_element)
                };
                if compact {
                    // A compact strip has no row to spare: the output takes the number's.
                    return match output {
                        Some(output) => column.child(row().h_5().flex_none().child(output)),
                        None => column.child(numbers),
                    };
                }
                column
                    .child(row().h_5().flex_none().children(output))
                    .child(numbers)
            })
    }

    fn mastering_button(&self, cx: &mut Context<Self>) -> Div {
        let on = self.session.mastering_on();
        let tooltip = if on {
            mastering::STRIP_ON
        } else {
            mastering::STRIP_OFF
        }
        .text(cx);
        let button = button("mix-mastering", "")
            .h_5()
            .w_full()
            .min_w_0()
            .tab_stop(true)
            .selected(on)
            .accessibility_label(tooltip)
            .tooltip(tooltip)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(mastering::MASTERING.text(cx)),
            )
            .on_click(
                cx.listener(|app, _, window, cx| app.side(Some(Side::Mastering), window, cx)),
            );
        div().flex_1().min_w_0().child(button)
    }

    fn strip_record_buttons(
        &self,
        channel: &Channel,
        site: DeviceSite,
        cx: &mut Context<Self>,
    ) -> (Button, Button) {
        let id = channel.id();
        let colors = palette(cx);
        let instrument = channel.is_instrument();
        let frozen = self.session.is_frozen(id);
        let mapping = self.recording.track(id);
        let armed =
            mapping.is_some_and(|track| track.is_armed()) || self.recording.midi_arm() == Some(id);
        let monitored =
            mapping.is_some_and(|track| track.is_monitored()) || self.midi_monitored(id);
        let locale = messages::Locale::get(cx);
        let toggle =
            |key, icon: StudioIcon, label: Message, active, disabled, hint: Message, cx: &App| {
                let label = SharedString::from(rec::track_toggle(
                    locale,
                    label.text(cx),
                    channel.name(),
                    active,
                ));
                Button::new(format!("{}-{key}-{id:?}", site.prefix()))
                    .ghost()
                    .disabled(disabled)
                    .selected(active)
                    .toggled(active)
                    .accessibility_label(label.clone())
                    .tooltip(if frozen {
                        messages::print::RECORDING_FROZEN.text(cx).into()
                    } else if instrument {
                        hint.text(cx).into()
                    } else {
                        label
                    })
                    .child(icon.icon().size(unit(13.)))
            };
        let arm = toggle(
            "arm",
            StudioIcon::Record,
            track_copy::ARM,
            armed,
            frozen || self.recording_busy(),
            rec::MIDI_ARM_COMMAND,
            cx,
        )
        .when(armed, |b| b.bg(colors.danger).text_color(colors.on_danger))
        .on_click(cx.listener(move |app, _, window, cx| app.toggle_track_arm(id, window, cx)));
        let monitor = toggle(
            "monitor",
            StudioIcon::TrackMonitor,
            track_copy::MONITOR,
            monitored,
            frozen || self.recording_busy() && (!monitored || instrument),
            rec::MIDI_MONITOR_COMMAND,
            cx,
        )
        .when(monitored, |b| {
            b.bg(colors.accent).text_color(colors.on_accent)
        })
        .on_click(cx.listener(move |app, _, window, cx| app.toggle_track_monitor(id, window, cx)));
        (strip_switch(arm, colors), strip_switch(monitor, colors))
    }
}

#[derive(Clone, Copy)]
struct ControlsView<'a> {
    site: DeviceSite,
    owner: &'a FocusHandle,
    density: Density,
    number: Option<usize>,
}

#[derive(Clone, Copy)]
struct RackView<'a> {
    site: DeviceSite,
    owner: &'a FocusHandle,
    eq: Option<Row>,
    inline: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rack {
    Inserts,
    Sends,
}

impl Rack {
    fn label(self) -> Message {
        match self {
            Self::Inserts => m::INSERTS,
            Self::Sends => m::SENDS,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Inserts => "insert",
            Self::Sends => "send",
        }
    }
}

fn strip_switch(button: Button, colors: Palette) -> Button {
    button
        .xsmall()
        .compact()
        .h_6()
        .px_0()
        .flex_1()
        .min_w_0()
        .border_1()
        .border_color(colors.gutter)
        .tab_stop(true)
}

fn track_rule(colors: Palette, id: ChannelId) -> Div {
    div().h(unit(3.)).flex_none().bg(colors.track(id).0)
}

pub(super) fn track_number(number: Option<usize>, colors: Palette) -> Div {
    div()
        .w_4()
        .flex_none()
        .text_center()
        .text_size(LABEL_SIZE)
        .font(numeric_font())
        .text_color(colors.caption)
        .children(number.map(|n| n.to_string()))
}

pub(super) fn strip_glyph(
    channel: &Channel,
    frozen: bool,
    colors: Palette,
    cx: &App,
) -> impl IntoElement + use<> {
    let (glyph, label) = if frozen {
        (StudioIcon::Freeze, messages::print::FROZEN)
    } else if channel.is_instrument() {
        (StudioIcon::Instruments, m::INSTRUMENT_CHANNEL)
    } else if channel.id().is_source() {
        (StudioIcon::AudioTrack, m::AUDIO_CHANNEL)
    } else if channel.id().is_group() {
        (StudioIcon::Console, m::GROUP)
    } else {
        (StudioIcon::Effects, m::FX)
    };
    let label = label.text(cx);
    div()
        .id(channel_id("channel-type", channel.id()))
        .role(Role::Label)
        .aria_label(label)
        .w_4()
        .flex_none()
        .text_color(colors.caption)
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
        .child(glyph.icon().size(unit(14.)))
}
