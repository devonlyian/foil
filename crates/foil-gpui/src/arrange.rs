use crate::{
    adjustment::Adjustments,
    browser::BrowserState,
    comparison::Comparison,
    layout::{Dock, Layout, Panels, Side, Split},
    messages as m,
    mixer::Mixer,
    session::*,
    theme::{self, KOREAN, TITLE, palette, unit},
    timeline::Timeline,
    transport::Transport,
};
use gpui_kit::{
    component::{
        Disableable, Selectable, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        input::InputState,
        menu::DropdownMenu,
        resizable::{HandleEdge, resize_handle},
    },
    prelude::*,
    *,
};
use std::collections::BTreeMap;

actions!(
    foil,
    [
        Arrange,
        Inspector,
        Overview,
        ChannelOverview,
        Edit,
        Mix,
        Browser,
        Assistant,
        History,
        SwitchTheme,
        PlayPause,
        UndoEdit,
        RedoEdit,
        Dismiss
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    crate::timeline::bind_keys(cx);
    crate::adjustment::bind_keys(cx);
    crate::comparison::bind_keys(cx);
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    cx.bind_keys([
        KeyBinding::new("f2", Edit, Some("Foil")),
        KeyBinding::new("f3", Mix, Some("Foil")),
        KeyBinding::new("f5", Browser, Some("Foil")),
        KeyBinding::new(undo, UndoEdit, Some("Foil")),
        KeyBinding::new(redo, RedoEdit, Some("Foil")),
        KeyBinding::new("space", PlayPause, Some("Foil")),
        KeyBinding::new("space", NoAction, Some("Input")),
        KeyBinding::new("escape", Dismiss, Some("Foil")),
        KeyBinding::new("escape", Dismiss, Some("FoilModal")),
    ]);
}

pub(crate) fn row() -> Div {
    div().flex().items_center()
}
pub(crate) fn column() -> Div {
    div().flex().flex_col()
}
pub(crate) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .compact()
        .h_6()
        .min_w_6()
        .px_1()
        .text_xs()
        .label(label)
}
struct EditLocation {
    channel: ChannelId,
    clips: BTreeMap<ChannelId, ClipId>,
    viewport: crate::timeline::Viewport,
    offset: Point<Pixels>,
    dock: Option<Dock>,
    beat: f64,
    focus: Option<FocusHandle>,
}

struct MixChanged;
impl EventEmitter<MixChanged> for FoilApp {}

pub(crate) struct FoilApp {
    pub session: Session,
    pub mixer: Mixer,
    pub comparison: Comparison,
    pub located: Option<ChangeId>,
    previous_location: Option<EditLocation>,
    pub adjustments: Adjustments,
    _mix_changed: Subscription,
    pub selected: ChannelId,
    pub last_clips: BTreeMap<ChannelId, ClipId>,
    pub panels: Panels,
    pub lanes: ScrollHandle,
    pub transport: Transport,
    pub clock: Option<Task<()>>,
    pub time: Timeline,
    _bounds: Subscription,
    pub draft: Entity<InputState>,
    pub browser: BrowserState,
    pub focus: FocusHandle,
    pub error: Option<&'static str>,
    pub previous_side: Option<Side>,
}
impl FoilApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let session = Session::demo();
        let size = window.viewport_size();
        let wide = Panels::default()
            .layout(size.width.into(), size.height.into())
            .wide_axis;
        let bounds = cx.observe_window_bounds(window, |app, w, cx| {
            let l = app.layout(w);
            let wide = Panels::default().layout(l.width, l.height).wide_axis;
            app.time.resize(wide);
            cx.notify();
        });
        let mut time = Timeline::new(wide, cx);
        time.connect(&session, window, cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let mut last_clips = BTreeMap::new();
        for clip in session.clips() {
            last_clips.entry(clip.channel).or_insert(clip.id);
        }
        Self {
            browser: BrowserState::new(&session, window, cx),
            adjustments: Adjustments::new(&session, window, cx),
            mixer: Mixer::default(),
            comparison: Comparison::default(),
            located: None,
            previous_location: None,
            _mix_changed: cx.subscribe_in(
                &cx.entity(),
                window,
                |app, _, _: &MixChanged, window, cx| app.sync_adjustments(window, cx),
            ),
            session,
            selected: ChannelId::Vocal,
            last_clips,
            panels: Panels::default(),
            lanes: ScrollHandle::new(),
            transport: Transport::default(),
            clock: None,
            time,
            _bounds: bounds,
            focus,
            error: None,
            previous_side: None,
            draft: cx.new(|cx| InputState::new(window, cx).placeholder(m::DRAFT)),
        }
    }
    pub fn layout(&self, window: &Window) -> Layout {
        let size = window.viewport_size();
        self.panels.layout(
            size.width / window.rem_size() * 16.,
            size.height / window.rem_size() * 16.,
        )
    }
    pub fn clip_id(&self) -> Option<ClipId> {
        self.last_clips.get(&self.selected).copied()
    }
    pub fn select_channel(&mut self, id: ChannelId) {
        self.selected = id;
        if self.clip_id().is_none() && self.panels.dock == Some(Dock::Edit) {
            self.panels.set_dock(None);
        }
    }
    pub fn select_clip(&mut self, id: ClipId) {
        let c = self.session.clip(id).channel;
        self.last_clips.insert(c, id);
        self.select_channel(c);
    }
    pub fn execute(&mut self, command: Command, cx: &mut Context<Self>) {
        self.error = self.session.execute(command).err().map(|_| m::FAILED);
        if self.error.is_none() {
            cx.emit(MixChanged);
        }
        cx.notify();
    }
    pub fn show_edit(&mut self, cx: &mut Context<Self>) {
        if self.clip_id().is_some() {
            self.panels.set_dock(Some(Dock::Edit));
            cx.notify();
        }
    }
    fn typing(&self, w: &Window, cx: &App) -> bool {
        [&self.browser.input, &self.draft]
            .iter()
            .any(|i| i.focus_handle(cx).is_focused(w))
    }
    fn composing(&self, cx: &App) -> bool {
        self.browser.input.read(cx).is_composing() || self.draft.read(cx).is_composing()
    }
    fn navigate_history(&mut self, cmd: Command, w: &mut Window, cx: &mut Context<Self>) {
        if self.typing(w, cx) || self.composing(cx) {
            cx.propagate();
            return;
        }
        let history = self.session.history();
        if matches!(cmd, Command::Undo) && history.past().is_empty()
            || matches!(cmd, Command::Redo) && history.future().is_empty()
        {
            return;
        }
        self.cancel_adjustment(w, cx);
        self.execute(cmd, cx);
    }
    pub fn toggle_dock(&mut self, dock: Dock, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_adjustment(window, cx);
        if self.panels.dock == Some(dock) && self.layout(window).show_dock {
            self.panels.set_dock(None);
        } else if dock == Dock::Edit {
            self.show_edit(cx);
            return;
        } else {
            self.panels.set_dock(Some(dock));
        }
        cx.notify();
    }
    pub fn side(&mut self, side: Option<Side>, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_adjustment(window, cx);
        if side == Some(Side::Browser) && self.panels.side != side {
            self.previous_side = self.panels.side;
        }
        self.panels.set_side(side);
        if side == Some(Side::Browser) {
            self.browser.input.focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }
    fn browser_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let side = if self.panels.side == Some(Side::Browser) && self.layout(window).show_side {
            self.previous_side
        } else {
            Some(Side::Browser)
        };
        self.side(side, window, cx);
    }
    fn toggle_overview(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.panels.overview = Some(self.layout(window).overview == 0.);
        cx.notify();
    }
    fn toolbar(&self, l: Layout, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let editable = self.clip_id().is_some();
        let routed = self.channel_overview_open(l);
        let show_mixer = l.show_dock && l.dock >= 240. && self.panels.dock == Some(Dock::Mix);
        let history = self.session.history();
        let view = button("view", m::VIEW).dropdown_menu(move |menu, _, cx| {
            menu.menu(m::ARRANGE, Box::new(Arrange))
                .menu(m::INSPECTOR, Box::new(Inspector))
                .menu(m::OVERVIEW, Box::new(Overview))
                .separator()
                .menu_with_enable(m::EDIT, Box::new(Edit), editable)
                .menu(m::MIX, Box::new(Mix))
                .menu_with_check_and_disabled(
                    m::CHANNEL_OVERVIEW,
                    routed,
                    Box::new(ChannelOverview),
                    !show_mixer,
                )
                .separator()
                .menu(m::BROWSER, Box::new(Browser))
                .menu(m::ASSISTANT, Box::new(Assistant))
                .menu(m::HISTORY, Box::new(History))
                .separator()
                .menu(
                    if theme::dark(cx) { m::LIGHT } else { m::DARK },
                    Box::new(SwitchTheme),
                )
        });
        row()
            .h_10()
            .flex_none()
            .bg(p.panel)
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(p.hairline)
            .child(view)
            .when(l.width >= 950., |bar| {
                bar.child(button("pointer", "Pointer").selected(true).disabled(true))
                    .child(
                        button("tools", m::TOOLS)
                            .disabled(true)
                            .tooltip(m::UNSUPPORTED),
                    )
                    .child(m::SNAP)
            })
            .child(
                button("undo", m::UNDO)
                    .disabled(history.past().is_empty())
                    .when_some(history.past().last(), |b, e| b.tooltip(e.description()))
                    .on_click(cx.listener(|app, _, _, cx| app.execute(Command::Undo, cx))),
            )
            .child(
                button("redo", m::REDO)
                    .disabled(history.future().is_empty())
                    .when_some(history.future().first(), |b, e| b.tooltip(e.description()))
                    .on_click(cx.listener(|app, _, _, cx| app.execute(Command::Redo, cx))),
            )
            .child(
                button("overview-toggle", m::OVERVIEW)
                    .selected(l.overview > 0.)
                    .on_click(cx.listener(|app, _, w, cx| app.toggle_overview(w, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_color(p.secondary)
                    .child(self.error.unwrap_or(m::VISUAL)),
            )
    }
    pub fn locate(&mut self, id: ChangeId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self
            .session
            .review(self.transport.beat)
            .rows
            .into_iter()
            .find(|row| row.id == id)
        else {
            return;
        };
        let target = row.proposed;
        if self.previous_location.is_none() {
            self.previous_location = Some(EditLocation {
                channel: self.selected,
                clips: self.last_clips.clone(),
                viewport: self.time.viewport(),
                offset: self.lanes.offset(),
                dock: self.panels.dock,
                beat: self.transport.beat,
                focus: window.focused(cx),
            });
        }
        self.located = Some(id);
        self.panels.arrange();
        if let Some(c) = self.session.clips().iter().find(|c| {
            c.channel == target.channel && c.start <= target.start && c.end > target.start
        }) {
            self.select_clip(c.id);
        } else {
            self.select_channel(target.channel);
        }
        self.time.locate(target.start, target.end);
        self.focus_timeline_channel(target.channel, window, cx);
        if !self.transport.playing {
            self.seek(target.start, cx);
        } else {
            cx.notify();
        }
    }
    pub fn close_comparison(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prior) = self.previous_location.take() else {
            return;
        };
        self.located = None;
        self.selected = prior.channel;
        self.last_clips = prior.clips;
        self.panels.set_dock(prior.dock);
        self.panels.arrange();
        self.time.restore(prior.viewport);
        self.lanes.set_offset(prior.offset);
        if let Some(focus) = prior.focus.filter(|f| f.is_rendered(window)) {
            focus.focus(window, cx);
        } else {
            self.focus_timeline_channel(prior.channel, window, cx);
        }
        if !self.transport.playing {
            self.seek(prior.beat, cx);
        } else {
            cx.notify();
        }
    }

    fn side_panel(&self, l: Layout, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mut tabs = row()
            .flex_none()
            .h_10()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(p.hairline);
        for (id, name, side) in [
            ("browser", m::BROWSER, Side::Browser),
            ("assistant", m::ASSISTANT, Side::Assistant),
            ("history", m::HISTORY, Side::History),
        ] {
            tabs = tabs.child(
                button(id, name)
                    .selected(self.panels.side == Some(side))
                    .on_click(cx.listener(move |a, _, w, cx| a.side(Some(side), w, cx))),
            );
        }
        let tabs = tabs.child(div().flex_1()).child(
            button("close-side", "×")
                .accessibility_label(m::CLOSE_PANEL)
                .on_click(cx.listener(|a, _, w, cx| a.side(None, w, cx))),
        );
        column()
            .relative()
            .size_full()
            .bg(p.panel)
            .overflow_hidden()
            .child(tabs)
            .child(if self.panels.side == Some(Side::Browser) {
                self.browser_panel(cx)
            } else {
                self.comparison(l, window, cx)
            })
            .when(l.right > 0., |panel| panel.child(handle(Split::Right)))
            .into_any_element()
    }
    fn body(&self, l: Layout, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let mut work = column()
            .w(unit(l.work))
            .h_full()
            .flex_none()
            .overflow_hidden();
        let mut upper = row().items_stretch().flex_none().h(unit(l.upper));
        if l.show_inspector {
            upper = upper.child(
                column()
                    .relative()
                    .w(unit(l.inspector))
                    .bg(p.panel)
                    .child(self.inspector(l, window, cx))
                    .when(l.show_arrange, |d| d.child(handle(Split::Inspector))),
            );
        }
        if l.show_arrange {
            upper = upper.child(self.timeline(l, window, cx));
        }
        if l.show_inspector || l.show_arrange {
            work = work.child(upper);
        }
        if l.show_side && l.right == 0. {
            work = work.child(
                div()
                    .flex_none()
                    .h(unit(if l.band > 0. { l.band } else { l.body }))
                    .child(self.side_panel(l, window, cx)),
            );
        }
        if l.show_dock {
            work = work.child(
                column()
                    .relative()
                    .h(unit(l.dock))
                    .flex_none()
                    .bg(p.panel)
                    .child(if self.panels.dock == Some(Dock::Edit) {
                        self.editor(l, window, cx)
                    } else {
                        self.mixer(l, window, cx)
                    })
                    .when(l.show_arrange, |d| d.child(handle(Split::Dock))),
            );
        }
        row()
            .items_stretch()
            .w_full()
            .flex_none()
            .h(unit(l.body))
            .child(work)
            .when(l.right > 0., |d| {
                d.child(
                    div()
                        .w(unit(l.right))
                        .flex_none()
                        .child(self.side_panel(l, window, cx)),
                )
            })
    }
    fn footer(&self, l: Layout, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        row()
            .h(unit(56.))
            .flex_none()
            .px_3()
            .gap_2()
            .bg(p.panel)
            .border_t_1()
            .border_color(p.outline)
            .when(l.width >= 1120., |d| {
                d.child(
                    button("inspector", m::INSPECTOR)
                        .selected(l.show_inspector)
                        .on_click(cx.listener(|a, _, w, cx| {
                            a.panels.toggle_inspector(a.layout(w).width);
                            cx.notify();
                        })),
                )
            })
            .when(l.width >= 1120., |d| d.child(m::CAPTURE))
            .child(div().flex_1())
            .child(self.transport_controls(l, cx))
            .child(div().flex_1())
            .when(l.width >= 1120., |d| {
                d.child(
                    button("edit", m::EDIT)
                        .disabled(self.clip_id().is_none())
                        .selected(self.panels.dock == Some(Dock::Edit))
                        .on_click(cx.listener(|a, _, w, cx| a.toggle_dock(Dock::Edit, w, cx))),
                )
                .child(
                    button("mix", m::MIX)
                        .selected(self.panels.dock == Some(Dock::Mix))
                        .on_click(cx.listener(|a, _, w, cx| a.toggle_dock(Dock::Mix, w, cx))),
                )
                .child(
                    button("browser-toggle", m::BROWSER)
                        .selected(self.panels.side == Some(Side::Browser))
                        .on_click(cx.listener(|a, _, w, cx| a.browser_toggle(w, cx))),
                )
            })
    }
}
impl Render for FoilApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let l = self.layout(window);
        let p = palette(cx);
        let title = TitleBar::new().h_10().bg(p.panel).child(
            row()
                .w_full()
                .gap_3()
                .px_3()
                .child(
                    div()
                        .font_family(TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_sm()
                        .child("Foil"),
                )
                .child(div().font_family(KOREAN).text_sm().child(SONG))
                .child(BRANCH)
                .child(
                    div()
                        .text_color(p.secondary)
                        .child(if self.session.dirty() {
                            m::DIRTY
                        } else {
                            m::SAVED
                        }),
                )
                .child(div().flex_1())
                .child(m::ARRANGE)
                .when(l.width >= 900., |r| {
                    r.child(
                        button("workspaces", m::WORKSPACES)
                            .disabled(true)
                            .tooltip(m::UNSUPPORTED),
                    )
                }),
        );
        column()
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.text)
            .font(theme::body_font())
            .text_size(theme::LABEL_SIZE)
            .relative()
            .track_focus(&self.focus)
            .key_context(if self.mixer.overlay_open() || self.adjustments.editing() {
                "FoilModal"
            } else {
                "Foil"
            })
            .on_action(
                cx.listener(|a, _: &UndoEdit, w, cx| a.navigate_history(Command::Undo, w, cx)),
            )
            .on_action(
                cx.listener(|a, _: &RedoEdit, w, cx| a.navigate_history(Command::Redo, w, cx)),
            )
            .on_action(cx.listener(|a, _: &Dismiss, w, cx| {
                if !a.cancel_adjustment(w, cx) && !a.dismiss_mixer(w, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|a, _: &PlayPause, w, cx| {
                if a.typing(w, cx) || a.composing(cx) {
                    cx.propagate();
                } else {
                    a.toggle_play(cx);
                }
            }))
            .on_action(cx.listener(|a, _: &Arrange, w, cx| {
                a.panels.arrange();
                a.focus.focus(w, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|a, _: &Inspector, w, cx| {
                a.panels.toggle_inspector(a.layout(w).width);
                cx.notify();
            }))
            .on_action(cx.listener(|a, _: &Overview, w, cx| a.toggle_overview(w, cx)))
            .on_action(
                cx.listener(|a, _: &ChannelOverview, w, cx| a.toggle_channel_overview(w, cx)),
            )
            .on_action(cx.listener(|a, _: &Edit, w, cx| {
                if !a.composing(cx) {
                    a.toggle_dock(Dock::Edit, w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &Mix, w, cx| {
                if !a.composing(cx) {
                    a.toggle_dock(Dock::Mix, w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &Browser, w, cx| {
                if !a.composing(cx) {
                    a.browser_toggle(w, cx)
                }
            }))
            .on_action(cx.listener(|a, _: &Assistant, w, cx| a.side(Some(Side::Assistant), w, cx)))
            .on_action(cx.listener(|a, _: &History, w, cx| a.side(Some(Side::History), w, cx)))
            .on_action(cx.listener(|_, _: &SwitchTheme, _, cx| theme::change(!theme::dark(cx), cx)))
            .on_drag_move(cx.listener(|a, e: &DragMoveEvent<Split>, w, cx| {
                let split = *e.drag(cx);
                let at = e.event.position;
                let l = a.layout(w);
                let value = match split {
                    Split::Inspector => at.x / w.rem_size() * 16.,
                    Split::Right => l.width - at.x / w.rem_size() * 16.,
                    Split::Dock => l.height - 56. - at.y / w.rem_size() * 16.,
                };
                a.panels.resize(split, value);
                cx.notify();
            }))
            .child(title)
            .child(self.toolbar(l, cx))
            .child(self.body(l, window, cx))
            .child(self.footer(l, cx))
            .children(self.mixer_overlay(window, cx))
            .children(self.numeric_overlay(window, cx))
    }
}
impl Render for Split {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}
fn handle(split: Split) -> AnyElement {
    let (id, axis, edge) = match split {
        Split::Inspector => ("resize-inspector", Axis::Horizontal, HandleEdge::Trailing),
        Split::Right => ("resize-side", Axis::Horizontal, HandleEdge::Leading),
        Split::Dock => ("resize-dock", Axis::Vertical, HandleEdge::Leading),
    };
    resize_handle(id, axis)
        .inside(edge)
        .on_drag(split, |s, _, _, cx| cx.new(|_| *s))
        .into_any_element()
}
