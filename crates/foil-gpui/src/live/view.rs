//! The one Live screen: title, toolbar, setlist / backing / vocal columns, the safety footer
//! and the keys that reach them.

use super::{document::LiveFileAction, transport::LiveTransportAction, *};
use crate::{
    arrange::{button, column, row},
    layout::{LiveColumns, LiveLayout, TITLE_HEIGHT, TOOLBAR_HEIGHT},
    messages::{self as m, Locale, live as text},
    theme::{self, Palette, TITLE, palette, unit},
};
use gpui_kit::component::{
    TitleBar, WindowExt as _,
    input::AnyInputState,
    menu::{DropdownMenu as _, PopupMenuItem},
};

actions!(
    foil_live,
    [
        LivePlayPause,
        LiveTalk,
        LiveDismiss,
        LiveSongUp,
        LiveSongDown,
        LiveNew,
        LiveOpen,
        LiveSave,
        LiveSaveAs
    ]
);

const RACK_WIDTH: f32 = 320.;
const NARROW_SONG_HEIGHT: f32 = 64.;
/// Meters read from this level up to full scale.
const METER_FLOOR_DB: f32 = -60.;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum LowerTab {
    #[default]
    Scenes,
    Vocal,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum NarrowTab {
    #[default]
    Songs,
    Backing,
    Vocal,
}

#[derive(Default)]
pub(crate) struct ViewState {
    lower: LowerTab,
    narrow: NarrowTab,
    /// Set by the Talk binding, so the raw key event can tell a shortcut from typed text.
    talk_key: bool,
}

pub(crate) fn bind_keys(cx: &mut App) {
    const LIVE: Option<&str> = Some("FoilLive");
    const LIST: Option<&str> = Some("FoilLiveList > List");
    let (new, open, save, save_as) = if cfg!(target_os = "macos") {
        ("cmd-n", "cmd-o", "cmd-s", "cmd-shift-s")
    } else {
        ("ctrl-n", "ctrl-o", "ctrl-s", "ctrl-shift-s")
    };
    cx.bind_keys([
        KeyBinding::new("space", LivePlayPause, LIVE),
        KeyBinding::new("space", NoAction, Some("FoilLive > PopupMenu")),
        KeyBinding::new("space", NoAction, Some("FoilLive > Input")),
        KeyBinding::new("space", NoAction, Some("FoilLiveEditor > Input")),
        KeyBinding::new("t", LiveTalk, LIVE),
        KeyBinding::new("t", NoAction, Some("FoilLive > Input")),
        KeyBinding::new("t", NoAction, Some("FoilLiveEditor > Input")),
        KeyBinding::new("t", NoAction, Some("FoilLive > PopupMenu")),
        KeyBinding::new("escape", LiveDismiss, LIVE),
        KeyBinding::new("escape", LiveDismiss, LIST),
        KeyBinding::new("escape", LiveDismiss, Some("FoilLive > Input")),
        KeyBinding::new("escape", LiveDismiss, Some("FoilLiveEditor > Input")),
        KeyBinding::new("up", LiveSongUp, LIST),
        KeyBinding::new("down", LiveSongDown, LIST),
        KeyBinding::new(new, LiveNew, LIVE),
        KeyBinding::new(open, LiveOpen, LIVE),
        KeyBinding::new(save, LiveSave, LIVE),
        KeyBinding::new(save_as, LiveSaveAs, LIVE),
    ]);
}

fn clock(time: Time) -> String {
    let seconds = time.seconds() as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn meter(label: &'static str, peak: f32, p: Palette) -> Div {
    let db = 20. * peak.max(f32::MIN_POSITIVE).log10();
    let fill = ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0., 1.);
    let value = if db <= METER_FLOOR_DB {
        "−∞".to_owned()
    } else {
        format!("{db:.0} dB")
    };
    column()
        .gap_1()
        .child(
            row()
                .justify_between()
                .text_size(theme::LABEL_SIZE)
                .child(label)
                .child(div().font(theme::numeric_font()).child(value)),
        )
        .child(
            div().h_1().w_full().bg(p.well).child(
                div()
                    .h_full()
                    .w(relative(fill))
                    .bg(if db >= -0.5 { p.danger } else { p.ok }),
            ),
        )
}

impl FoilApp {
    pub(crate) fn render_live(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rem = unit(1.).to_pixels(window.rem_size());
        let size = window.viewport_size();
        let l = LiveLayout::new(size.width / rem, size.height / rem);
        let p = palette(cx);
        let title = self.live_title(p, cx);
        let toolbar = self.live_toolbar(l, p, cx);
        let file_panel = self.render_live_file_panel(cx);
        let devices = self
            .live
            .devices
            .visible
            .then(|| self.render_live_devices(window, cx));
        let body = if self.live.document.is_some() {
            self.live_body(l, p, window, cx)
        } else {
            self.live_empty(p, cx)
        };
        let footer = self.live_footer(l, p, cx);
        column()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.text)
            .font(theme::body_font())
            .text_size(theme::BODY_SIZE)
            .relative()
            .track_focus(&self.live.focus)
            .key_context("FoilLive")
            .on_action(cx.listener(|app, _: &LivePlayPause, w, cx| {
                app.live_transport(LiveTransportAction::PlayPause, w, cx)
            }))
            .on_action(cx.listener(|app, _: &LiveTalk, _, cx| {
                // Actions dispatch before raw key events, which carry `is_held`.
                app.live.view.talk_key = true;
                cx.propagate();
            }))
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, w, cx| {
                if event.keystroke.key == "t" && std::mem::take(&mut app.live.view.talk_key) {
                    if !event.is_held {
                        app.live_transport(LiveTransportAction::ToggleTalk, w, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|app, _: &LiveDismiss, w, cx| app.live_escape(w, cx)))
            .on_action(
                cx.listener(|app, _: &LiveSongUp, w, cx| app.navigate_live_list(false, w, cx)),
            )
            .on_action(
                cx.listener(|app, _: &LiveSongDown, w, cx| app.navigate_live_list(true, w, cx)),
            )
            .on_action(
                cx.listener(|app, _: &LiveNew, w, cx| app.live_file(LiveFileAction::New, w, cx)),
            )
            .on_action(
                cx.listener(|app, _: &LiveOpen, w, cx| app.live_file(LiveFileAction::Open, w, cx)),
            )
            .on_action(
                cx.listener(|app, _: &LiveSave, w, cx| app.live_file(LiveFileAction::Save, w, cx)),
            )
            .on_action(cx.listener(|app, _: &LiveSaveAs, w, cx| {
                app.live_file(LiveFileAction::SaveAs, w, cx)
            }))
            .child(title)
            .child(toolbar)
            .children(file_panel)
            .children(devices.map(|panel| {
                div()
                    .id("live-devices-region")
                    .flex_none()
                    .h(unit(l.height / 2.))
                    .overflow_hidden()
                    .border_b_1()
                    .border_color(p.hairline)
                    .child(panel)
            }))
            .child(body)
            .child(footer)
            .into_any_element()
    }

    /// Shows the vocal rack where the narrower layouts keep it behind a tab.
    pub(crate) fn live_show_rack(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.live.view.lower = LowerTab::Vocal;
        self.live.view.narrow = NarrowTab::Vocal;
        cx.notify();
    }

    /// Escape closes one thing: composition, then the topmost open layer, then leaves a text
    /// field. Only from the idle Live body does it mute.
    fn live_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let composing = match window.focused_input(cx) {
            Some(AnyInputState::Input(input)) => input.read(cx).is_composing(),
            Some(AnyInputState::Textarea(input)) => input.read(cx).is_composing(),
            _ => false,
        };
        if composing {
            window.dispatch_action(Box::new(gpui_kit::component::input::Escape), cx);
        } else if !self.live_devices_escape(window, cx)
            && !self.dismiss_live_setlist(window, cx)
            && !self.close_live_rack_layer(window, cx)
            && !self.dismiss_live_grid(window, cx)
            && !self.dismiss_live_file_panel(window, cx)
        {
            if window.has_focused_input(cx) {
                self.live.focus.focus(window, cx);
            } else {
                self.panic_audio(window, cx);
            }
        }
    }

    fn live_title(&mut self, p: Palette, cx: &mut Context<Self>) -> TitleBar {
        let name = self
            .live
            .set()
            .map(|set| SharedString::from(set.name().to_owned()));
        let dirty = self.live.dirty();
        TitleBar::new()
            .h(unit(TITLE_HEIGHT))
            .bg(p.panel)
            .on_close_window(cx.listener(|app, _, w, cx| app.finish_live_quit(w, cx)))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .w_0()
                    .gap_3()
                    .px_3()
                    .child(
                        div()
                            .font_family(TITLE)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_sm()
                            .child("Foil"),
                    )
                    .child(
                        row()
                            .w_0()
                            .flex_grow(1.)
                            .min_w_0()
                            .gap_3()
                            .overflow_hidden()
                            .children(name.map(|name| {
                                let full = name.clone();
                                div()
                                    .id("live-title")
                                    .role(Role::Label)
                                    .test_support()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(TITLE)
                                    .text_sm()
                                    .aria_label(name.clone())
                                    .tooltip(move |w, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(full.clone())
                                            .build(w, cx)
                                    })
                                    .child(name)
                            }))
                            .when(self.live.document.is_some(), |d| {
                                d.child(div().flex_none().text_color(p.secondary).child(if dirty {
                                    m::DIRTY.text(cx)
                                } else {
                                    m::SAVED.text(cx)
                                }))
                            }),
                    )
                    .child(self.workspace_selector(cx)),
            )
    }

    fn live_toolbar(&mut self, l: LiveLayout, p: Palette, cx: &mut Context<Self>) -> Div {
        let open = self.live.document.is_some();
        let busy = self.live.busy();
        let status = self.live.files.status(cx);
        let cancellable = self.live.files.cancellable();
        let devices_text = SharedString::from(self.live_devices_toolbar_text(cx));
        let view = cx.weak_entity();
        let menu = button("live-file", text::SET.text(cx))
            .outline()
            .tab_stop(true)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                for (label, action, enabled) in [
                    (text::NEW, LiveFileAction::New, !busy),
                    (text::OPEN, LiveFileAction::Open, !busy),
                    (text::SAVE, LiveFileAction::Save, open && !busy),
                    (text::SAVE_AS, LiveFileAction::SaveAs, open && !busy),
                    (text::CLOSE, LiveFileAction::Close, open && !busy),
                ] {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label.text(cx))
                            .disabled(!enabled)
                            .on_click(move |_, window, cx| {
                                view.update(cx, |app, cx| app.live_file(action, window, cx))
                                    .ok();
                            }),
                    );
                }
                menu
            });
        row()
            .h(unit(TOOLBAR_HEIGHT))
            .flex_none()
            .gap_2()
            .px_2()
            .bg(p.panel)
            .border_b_1()
            .border_color(p.hairline)
            .child(menu)
            .child(
                live_button(
                    "live-add",
                    text::ADD_BACKING.text(cx),
                    false,
                    open && !busy,
                    |app, w, cx| app.live_file(LiveFileAction::Add, w, cx),
                    cx,
                )
                .into_any_element(),
            )
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .overflow_hidden()
                    .children(status.map(|status| {
                        div()
                            .id("live-file-status")
                            .role(Role::Status)
                            .test_support()
                            .min_w_0()
                            .truncate()
                            .text_color(p.secondary)
                            .aria_label(status.clone())
                            .child(status)
                    }))
                    .when(cancellable, |d| {
                        d.child(
                            live_button(
                                "live-file-cancel",
                                text::CANCEL.text(cx),
                                false,
                                true,
                                |app, w, cx| app.cancel_live_file_task(w, cx),
                                cx,
                            )
                            .into_any_element(),
                        )
                    }),
            )
            .when_some(
                self.live.status.as_ref().filter(|s| s.output.is_some()),
                |bar, status| {
                    let counts = status.interruptions();
                    let gaps = counts.input
                        + counts.output
                        + counts.backing
                        + counts.monitor
                        + counts.plugins;
                    let load = status
                        .health
                        .load_percent
                        .map_or_else(|| "—".to_owned(), |v| format!("{v:.0}%"));
                    let summary = format!("DSP {load} · {} {gaps}", text::GAPS.text(cx));
                    let warning = status.health.recent_interruption
                        || status.vocal_failed
                        || status
                            .slots
                            .iter()
                            .any(|(_, slot)| slot.turnaround.is_some_and(|h| h.near_deadline()));
                    bar.child(
                        div()
                            .id("live-health")
                            .role(Role::Label)
                            .test_support()
                            .font(theme::numeric_font())
                            .text_size(theme::LABEL_SIZE)
                            .text_color(if warning { p.warn } else { p.secondary })
                            .aria_label(summary.clone())
                            .child(summary),
                    )
                },
            )
            .child(
                live_button(
                    "live-devices",
                    text::DEVICES.text(cx),
                    self.live.devices.visible,
                    true,
                    |app, w, cx| app.live_toggle_devices(w, cx),
                    cx,
                )
                .into_any_element(),
            )
            .when(l.columns != LiveColumns::One, |d| {
                d.child(
                    div()
                        .id("live-output-state")
                        .role(Role::Status)
                        .test_support()
                        .max_w(unit(240.))
                        .truncate()
                        .text_color(p.secondary)
                        .aria_label(devices_text.clone())
                        .child(devices_text),
                )
            })
            .child(
                div()
                    .flex_none()
                    .text_color(p.caption)
                    .child(text::MONITOR_ONLY.text(cx)),
            )
    }

    fn live_empty(&mut self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.live.files.busy();
        column()
            .flex_1()
            .min_h_0()
            .items_center()
            .justify_center()
            .gap_3()
            .px_4()
            .child(
                div()
                    .text_color(p.secondary)
                    .child(text::NO_DOCUMENT.text(cx)),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        live_button(
                            "live-new",
                            text::NEW.text(cx),
                            false,
                            !busy,
                            |app, w, cx| app.live_file(LiveFileAction::New, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    )
                    .child(
                        live_button(
                            "live-open",
                            text::OPEN.text(cx),
                            false,
                            !busy,
                            |app, w, cx| app.live_file(LiveFileAction::Open, w, cx),
                            cx,
                        )
                        .into_any_element(),
                    ),
            )
            .children(self.live_notice_line(p))
            .into_any_element()
    }

    fn live_notice_line(&self, p: Palette) -> Option<impl IntoElement + use<>> {
        (!self.live.notice.is_empty()).then(|| {
            let notice = SharedString::from(self.live.notice.clone());
            div()
                .id("live-notice")
                .role(Role::Status)
                .test_support()
                .min_w_0()
                .text_color(p.warn)
                .aria_label(notice.clone())
                .child(notice)
        })
    }

    /// The song on stage, what it is waiting for, and why it cannot start.
    fn live_song_header(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let locale = Locale::get(cx);
        let set = self.live.set();
        let song_name = |id| {
            set.and_then(|set| set.song(id))
                .map(|song| song.name().to_owned())
        };
        let current = self
            .live
            .active
            .as_ref()
            .and_then(|active| song_name(active.id));
        let talk = self.live.status.as_ref().map_or(self.live.talk, |s| s.talk);
        let held = self.live.status.as_ref().is_some_and(|s| s.talk_held);
        let pending = self
            .live
            .pending
            .as_ref()
            .and_then(|pending| song_name(pending.id));
        let has_current = current.is_some();
        let (title, status): (SharedString, Option<SharedString>) = if let Some(name) = pending {
            (
                m::sentence!(locale, text::PREPARING, name).into(),
                current
                    .filter(|_| !talk)
                    .map(|name| m::sentence!(locale, text::VOCAL_IN_USE, name).into()),
            )
        } else {
            let status = if !has_current {
                None
            } else if self
                .live
                .active
                .as_ref()
                .is_some_and(|active| matches!(active.backing, Backing::Failed(_)))
            {
                Some(text::RETRY_BACKING.text(cx).into())
            } else if self.live.stopping() {
                Some(text::STOPPING.text(cx).into())
            } else if self.live.ended() {
                Some(text::ENDED.text(cx).into())
            } else if let Some(reason) = self.live_play_blocked(cx) {
                Some(reason)
            } else if !self.live.running() {
                Some(text::READY.text(cx).into())
            } else {
                None
            };
            (
                current.map_or_else(|| text::NO_SONG.text(cx).into(), SharedString::from),
                status,
            )
        };
        let status = if held {
            Some(text::TALK_HELD.text(cx).into())
        } else {
            status
        };
        let full = title.clone();
        column()
            .flex_none()
            .min_w_0()
            .px_3()
            .py_1()
            .child(
                div()
                    .id("live-current")
                    .role(Role::Label)
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .font_family(TITLE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(theme::VALUE_SIZE)
                    .aria_label(title.clone())
                    .tooltip(move |w, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(w, cx)
                    })
                    .child(title),
            )
            .children(status.map(|status| {
                div()
                    .id("live-status")
                    .role(Role::Status)
                    .test_support()
                    .min_w_0()
                    .text_color(if held { p.warn } else { p.secondary })
                    .aria_label(status.clone())
                    .child(status)
            }))
            .children(self.live_notice_line(p))
    }

    fn live_meters(&self, p: Palette, cx: &App) -> Div {
        let status = self.live.status.as_ref();
        let limiter = status
            .map(|status| status.limiter_reduction_db)
            .filter(|db| *db >= 0.1);
        column()
            .flex_none()
            .gap_2()
            .p_3()
            .child(meter(
                text::METER_MIC.text(cx),
                status.map_or(0., |status| status.mic_peak),
                p,
            ))
            .child(meter(
                text::METER_BACKING.text(cx),
                status.map_or(0., |status| status.backing_peak),
                p,
            ))
            .child(meter(
                text::METER_OUT.text(cx),
                status.map_or(0., |status| status.out_peak),
                p,
            ))
            .children(limiter.map(|db| {
                let db = format!("{db:.1}");
                div()
                    .text_size(theme::LABEL_SIZE)
                    .text_color(p.warn)
                    .child(m::sentence!(Locale::get(cx), text::LIMITER, db))
            }))
    }

    fn live_body(
        &mut self,
        l: LiveLayout,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match l.columns {
            LiveColumns::Three => {
                let setlist = self.render_live_setlist(window, cx);
                let header = self.live_song_header(p, cx);
                let backing = self.render_live_backing(window, cx);
                let scenes = self.render_live_scenes(window, cx);
                let meters = self.live_meters(p, cx);
                let rack = self.render_live_rack(window, cx);
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(setlist_column(l, p, setlist))
                    .child(
                        column()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .child(header)
                            .child(div().flex_1().min_h_0().child(backing))
                            .child(
                                div()
                                    .id("live-scenes-region")
                                    .flex_none()
                                    .max_h(unit(l.height * 0.35))
                                    .overflow_y_scroll()
                                    .border_t_1()
                                    .border_color(p.hairline)
                                    .child(scenes),
                            ),
                    )
                    .child(
                        column()
                            .w(unit(RACK_WIDTH))
                            .flex_none()
                            .min_h_0()
                            .bg(p.panel)
                            .border_l_1()
                            .border_color(p.hairline)
                            .child(meters)
                            .child(
                                div()
                                    .id("live-rack-region")
                                    .test_support()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .child(rack),
                            ),
                    )
                    .into_any_element()
            }
            LiveColumns::Two => {
                let setlist = self.render_live_setlist(window, cx);
                let header = self.live_song_header(p, cx);
                let backing = self.render_live_backing(window, cx);
                let lower = self.live.view.lower;
                let content = match lower {
                    LowerTab::Scenes => self.render_live_scenes(window, cx),
                    LowerTab::Vocal => self.live_vocal(p, window, cx),
                };
                let tabs = row()
                    .flex_none()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(p.hairline)
                    .child(
                        live_button(
                            "live-tab-scenes",
                            text::SCENES.text(cx),
                            lower == LowerTab::Scenes,
                            true,
                            |app, _, cx| {
                                app.live.view.lower = LowerTab::Scenes;
                                cx.notify();
                            },
                            cx,
                        )
                        .into_any_element(),
                    )
                    .child(
                        live_button(
                            "live-tab-vocal",
                            text::VOCAL.text(cx),
                            lower == LowerTab::Vocal,
                            true,
                            |app, w, cx| app.live_show_rack(w, cx),
                            cx,
                        )
                        .into_any_element(),
                    );
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(setlist_column(l, p, setlist))
                    .child(
                        column()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .child(header)
                            .child(div().flex_1().min_h_0().child(backing))
                            .child(tabs)
                            .child(
                                div()
                                    .id("live-lower-region")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .child(content),
                            ),
                    )
                    .into_any_element()
            }
            LiveColumns::One => {
                let header = self.live_song_header(p, cx);
                let tab = self.live.view.narrow;
                let content = match tab {
                    NarrowTab::Songs => div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_live_setlist(window, cx))
                        .into_any_element(),
                    NarrowTab::Backing => div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_live_backing(window, cx))
                        .into_any_element(),
                    NarrowTab::Vocal => {
                        let scenes = self.render_live_scenes(window, cx);
                        let vocal = self.live_vocal(p, window, cx);
                        div()
                            .id("live-vocal-region")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(scenes)
                            .child(vocal)
                            .into_any_element()
                    }
                };
                let tabs = [
                    ("live-tab-songs", NarrowTab::Songs, text::SONGS),
                    ("live-tab-backing", NarrowTab::Backing, text::BACKING),
                    ("live-tab-vocal", NarrowTab::Vocal, text::VOCAL),
                ]
                .map(|(id, value, label)| {
                    live_button(
                        id,
                        label.text(cx),
                        tab == value,
                        true,
                        move |app, _, cx| {
                            app.live.view.narrow = value;
                            cx.notify();
                        },
                        cx,
                    )
                    .into_any_element()
                });
                column()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(header.h(unit(NARROW_SONG_HEIGHT)).overflow_hidden())
                    .child(row().flex_none().gap_1().px_2().pb_1().children(tabs))
                    .child(content)
                    .into_any_element()
            }
        }
    }

    fn live_vocal(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meters = self.live_meters(p, cx);
        let rack = self.render_live_rack(window, cx);
        column().child(meters).child(rack).into_any_element()
    }

    /// Previous and next stop at the ends of the setlist.
    fn live_neighbors(&self) -> (bool, bool) {
        let songs = self.live.set().map_or(&[][..], LiveSet::songs);
        let from = self
            .live
            .pending
            .as_ref()
            .map(|pending| pending.id)
            .or_else(|| self.live.current_song())
            .and_then(|id| songs.iter().position(|song| song.id() == id));
        match from {
            Some(index) => (index > 0, index + 1 < songs.len()),
            None => (false, !songs.is_empty()),
        }
    }

    fn live_footer(&mut self, l: LiveLayout, p: Palette, cx: &mut Context<Self>) -> Div {
        let open = self.live.document.is_some();
        let (has_previous, has_next) = self.live_neighbors();
        let running = self.live.running() && !self.live.stopping();
        let can_play = !self.live.stopping() && (running || self.live_play_blocked(cx).is_none());
        let selected = self.live.current_song().is_some() || self.live.pending.is_some();
        let looping = self.live.looping();
        let click = self.live.click();
        let talk = self.live.status.as_ref().map_or(self.live.talk, |s| s.talk);
        let fx = self
            .live
            .status
            .as_ref()
            .filter(|s| s.song.is_some())
            .map_or(self.live.fx, |s| s.fx);
        let mic_on = self.live_mic_on();
        let mic_text = self.live_mic_text(cx);
        let position = format!(
            "{} / {}",
            clock(self.live.position()),
            clock(self.live.duration())
        );
        let bar = self.live_bar_text();

        let previous = live_button(
            "live-prev",
            text::PREVIOUS.text(cx),
            false,
            has_previous,
            |app, w, cx| app.live_neighbor(false, w, cx),
            cx,
        )
        .into_any_element();
        let play = live_button(
            "live-play",
            if running { text::PAUSE } else { text::PLAY }.text(cx),
            running,
            can_play,
            |app, w, cx| app.live_transport(LiveTransportAction::PlayPause, w, cx),
            cx,
        )
        .into_any_element();
        let stop = live_button(
            "live-stop",
            text::STOP.text(cx),
            false,
            selected,
            |app, w, cx| app.live_transport(LiveTransportAction::Stop, w, cx),
            cx,
        )
        .into_any_element();
        let next = live_button(
            "live-next",
            text::NEXT.text(cx),
            false,
            has_next,
            |app, w, cx| app.live_neighbor(true, w, cx),
            cx,
        )
        .into_any_element();
        let looping = live_button(
            "live-loop",
            text::LOOP.text(cx),
            looping,
            selected,
            |app, w, cx| app.live_transport(LiveTransportAction::ToggleLoop, w, cx),
            cx,
        )
        .into_any_element();
        let click = live_button(
            "live-click",
            text::CLICK.text(cx),
            click,
            open,
            |app, w, cx| app.live_transport(LiveTransportAction::ToggleClick, w, cx),
            cx,
        )
        .into_any_element();
        // Turning the microphone off stays available whatever else is going on.
        let mic = live_button(
            "live-mic",
            mic_text,
            mic_on,
            open || mic_on,
            |app, w, cx| {
                let on = !app.live_mic_on();
                app.live_request_mic(on, w, cx);
            },
            cx,
        )
        .into_any_element();
        let talk = live_button(
            "live-talk",
            text::TALK.text(cx),
            talk,
            open,
            |app, w, cx| app.live_transport(LiveTransportAction::ToggleTalk, w, cx),
            cx,
        )
        .into_any_element();
        let talk_preset = live_button(
            "live-talk-preset",
            text::TALK_PRESET.text(cx),
            self.live.rack.talk_open(),
            open,
            |app, w, cx| app.open_live_talk(w, cx),
            cx,
        )
        .into_any_element();
        let fx = live_button(
            "live-fx",
            text::FX.text(cx),
            fx,
            open,
            |app, w, cx| app.live_transport(LiveTransportAction::ToggleFx, w, cx),
            cx,
        )
        .into_any_element();
        let panic = button("live-panic", text::PANIC.text(cx))
            .outline()
            .tab_stop(true)
            .border_color(p.danger)
            .on_click(cx.listener(|app, _, w, cx| app.panic_audio(w, cx)));
        let resume = self.resume_output_control(cx);

        let position = row()
            .gap_2()
            .min_w_0()
            .overflow_hidden()
            .font(theme::numeric_font())
            .text_size(theme::VALUE_SIZE)
            .child(div().flex_none().child(position))
            .children(bar.map(|bar| div().flex_none().text_color(p.secondary).child(bar)));
        let transport = row()
            .flex_none()
            .gap_1()
            .child(previous)
            .child(play)
            .child(stop)
            .child(next);
        let repeat = row().flex_none().gap_1().child(looping).child(click);
        let voice = row().flex_none().gap_1().child(talk_preset).child(fx);
        let safety = row()
            .flex_none()
            .gap_1()
            .child(mic)
            .child(talk)
            .child(panic)
            .children(resume);
        let footer = column()
            .h(unit(l.footer))
            .flex_none()
            .justify_center()
            .px_2()
            .gap_1()
            .bg(p.footer)
            .border_t_1()
            .border_color(p.hairline);
        if l.columns == LiveColumns::One {
            footer
                .child(
                    row()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(position))
                        .child(repeat)
                        .child(voice),
                )
                .child(row().justify_between().child(transport).child(safety))
        } else {
            footer.child(
                row()
                    .gap_2()
                    .child(transport)
                    .child(repeat)
                    .child(row().flex_1().min_w_0().justify_center().child(position))
                    .child(voice)
                    .child(safety),
            )
        }
    }
}

fn setlist_column(l: LiveLayout, p: Palette, setlist: AnyElement) -> Div {
    column()
        .w(unit(l.setlist))
        .flex_none()
        .min_h_0()
        .bg(p.panel)
        .border_r_1()
        .border_color(p.hairline)
        .child(setlist)
}
