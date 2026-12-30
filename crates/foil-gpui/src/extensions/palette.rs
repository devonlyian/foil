//! The searchable list of extension commands. It only chooses a command; running one goes
//! through [`FoilApp::invoke_extension`] after the list has closed.

use std::sync::Arc;

use foil_registry::packs::tools::{CommandKey, ToolPackage};
use gpui_kit::{
    base::{FocusTrapElement as _, TestSupportExt as _},
    component::{
        IndexPath,
        input::{InputEvent, InputState},
        list::{List, ListDelegate, ListEvent, ListItem, ListState},
        tooltip::Tooltip,
    },
    prelude::*,
    *,
};

use crate::{
    arrange::{Dismiss, FoilApp, button, column, row, text_input},
    import::{import_backdrop, import_card},
    layout::Side,
    messages::{
        Locale,
        extensions::{palette as m, tools},
    },
    theme::{self, palette, unit},
};

const ROW_HEIGHT: f32 = 40.;
const KEY_CONTEXT: &str = "FoilExtensionPalette";

actions!(
    foil_extension_palette,
    [PreviousExtensionCommand, NextExtensionCommand]
);

pub(crate) fn bind_keys(cx: &mut App) {
    // The search field keeps focus, and a single line has no use for these keys.
    let context = Some("FoilExtensionPalette > Input");
    cx.bind_keys([
        KeyBinding::new("up", PreviousExtensionCommand, context),
        KeyBinding::new("down", NextExtensionCommand, context),
        // Ahead of the field's own Escape, which would end a composition first.
        KeyBinding::new("escape", Dismiss, context),
    ]);
}

pub(crate) struct PaletteState {
    search: Entity<InputState>,
    /// The search without text that is still being composed.
    query: SharedString,
    list: Entity<ListState<Commands>>,
    trap: FocusHandle,
    caller: Option<FocusHandle>,
    _events: [Subscription; 2],
}

#[derive(Clone)]
enum Target {
    /// The running command or the proposal waiting for a decision.
    Review,
    Command {
        key: CommandKey,
        /// The package the row describes, so a reload can't swap what a choice runs.
        package: Arc<ToolPackage>,
    },
}

impl Target {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Review, Self::Review) => true,
            (Self::Command { key, .. }, Self::Command { key: other, .. }) => key == other,
            _ => false,
        }
    }
}

struct Row {
    target: Target,
    title: SharedString,
    /// Publisher and permanent key, or what the review row is doing.
    detail: SharedString,
    shortcut: Option<SharedString>,
    blocked: Option<SharedString>,
    /// Lowercase text a query is matched against.
    search: String,
}

impl Row {
    fn id(&self) -> SharedString {
        match &self.target {
            Target::Review => "extension-review-row".into(),
            Target::Command { key, .. } => format!("extension-command-{key}").into(),
        }
    }
}

struct Commands {
    rows: Vec<Row>,
    /// Indices into `rows` that match the query.
    matches: Vec<usize>,
    selected: Option<IndexPath>,
    /// What a pointer or the list's own Enter confirmed.
    chosen: Option<Target>,
}

impl Commands {
    fn row(&self, ix: IndexPath) -> Option<&Row> {
        self.rows.get(*self.matches.get(ix.row)?)
    }

    fn filter(&mut self, query: &str) {
        let query = query.to_lowercase();
        self.matches.clear();
        self.matches.extend((0..self.rows.len()).filter(|&ix| {
            query
                .split_whitespace()
                .all(|word| self.rows[ix].search.contains(word))
        }));
    }

    /// The first row that can run, or the first row if none can.
    fn first(&self) -> Option<IndexPath> {
        let row = self
            .matches
            .iter()
            .position(|&ix| self.rows[ix].blocked.is_none())
            .unwrap_or(0);
        (row < self.matches.len()).then(|| IndexPath::default().row(row))
    }

    fn position(&self, target: &Target) -> Option<IndexPath> {
        self.matches
            .iter()
            .position(|&ix| self.rows[ix].target.same(target))
            .map(|row| IndexPath::default().row(row))
    }

    /// The target of `ix`, unless the row can't run.
    fn target(&self, ix: IndexPath) -> Option<Target> {
        let row = self.row(ix)?;
        row.blocked.is_none().then(|| row.target.clone())
    }
}

impl ListDelegate for Commands {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.matches.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let p = palette(cx);
        let row_data = self.row(ix)?;
        let id = row_data.id();
        let second = row_data.blocked.as_ref().unwrap_or(&row_data.detail);
        // The full text stays readable when either line is cut off.
        let tooltip: SharedString = match &row_data.blocked {
            Some(reason) => format!("{}\n{}\n{reason}", row_data.title, row_data.detail).into(),
            None => format!("{}\n{}", row_data.title, row_data.detail).into(),
        };
        let label = accessibility_label(row_data);
        Some(
            ListItem::new(("extension-palette-item", ix.row))
                .h(unit(ROW_HEIGHT))
                .py_0()
                .px_2()
                .text_size(theme::BODY_SIZE)
                .disabled(row_data.blocked.is_some())
                .child(
                    column()
                        .id(id)
                        .aria_label(label)
                        .w_full()
                        .min_w_0()
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                        .test_support()
                        .child(
                            row()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(row_data.title.clone()),
                                )
                                .children(row_data.shortcut.clone().map(|shortcut| {
                                    div().flex_none().text_color(p.secondary).child(shortcut)
                                })),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::CAPTION_SIZE)
                                .text_color(p.secondary)
                                .child(second.clone()),
                        ),
                ),
        )
    }

    fn item_accessibility_label(&self, ix: IndexPath, _: &App) -> Option<SharedString> {
        self.row(ix).map(accessibility_label)
    }

    fn is_item_disabled(&self, ix: IndexPath, _: &App) -> bool {
        self.row(ix).is_none_or(|row| row.blocked.is_some())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let (id, text) = if self.rows.is_empty() {
            ("extension-palette-empty", m::NONE)
        } else {
            ("extension-palette-no-match", m::NO_MATCH)
        };
        let text = text.text(cx);
        div()
            .id(id)
            .role(Role::Status)
            .test_support()
            .aria_label(text)
            .p_2()
            .text_color(palette(cx).secondary)
            .child(text)
    }

    fn set_selected_index(
        &mut self,
        ix: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
        self.selected = ix;
    }

    fn confirm(&mut self, _: bool, _: &mut Window, _: &mut Context<ListState<Self>>) {
        self.chosen = self.selected.and_then(|ix| self.target(ix));
    }
}

fn accessibility_label(row: &Row) -> SharedString {
    let mut label = format!("{} · {}", row.title, row.detail);
    for part in [&row.shortcut, &row.blocked].into_iter().flatten() {
        label.push_str(" · ");
        label.push_str(part);
    }
    label.into()
}

fn select(
    list: &mut ListState<Commands>,
    ix: Option<IndexPath>,
    window: &mut Window,
    cx: &mut Context<ListState<Commands>>,
) {
    list.set_selected_index(ix, window, cx);
    if let Some(ix) = ix {
        list.scroll_to_item(ix, ScrollStrategy::Nearest, window, cx);
    }
    cx.notify();
}

impl FoilApp {
    /// Opens the command list, or returns to its search field if it is already open.
    pub(crate) fn open_extension_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = &self.extensions.palette {
            open.search
                .update(cx, |search, cx| search.focus(window, cx));
            return;
        }
        if self.session.is_demo()
            || self.extensions.safe_mode
            || self.typing(window, cx)
            || self.composing(cx)
            || self.extension_modal()
            || self.version_dialog_open()
            || self.parameter_picker_open()
            || self.timing_form_open()
            || self.time.globals.modal()
            || self.piano.form_open()
            || self.settings.is_open()
            || self.document.modal()
            || self.audio_modal()
            || self.import.modal()
            || self.recording_modal()
            || self.replacing()
            || self.takes.link_open()
            || self.mixer.overlay_open()
            || self.adjustments.editing()
        {
            return;
        }
        let commands = Commands {
            rows: self.extension_palette_rows(cx),
            matches: Vec::new(),
            selected: None,
            chosen: None,
        };
        let caller = window.focused(cx);
        let list = cx.new(|cx| ListState::new(commands, window, cx));
        list.update(cx, |list, cx| {
            list.delegate_mut().filter("");
            let first = list.delegate().first();
            select(list, first, window, cx);
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(m::SEARCH.text(cx)));
        let events = [
            cx.subscribe_in(&list, window, |app, list, event, window, cx| {
                if let ListEvent::Confirm(_) = event
                    && let Some(target) =
                        list.update(cx, |list, _| list.delegate_mut().chosen.take())
                {
                    app.run_palette_target(target, window, cx);
                }
            }),
            cx.subscribe_in(&search, window, |app, search, event, window, cx| {
                let Some(open) = &mut app.extensions.palette else {
                    return;
                };
                match event {
                    InputEvent::Change if !search.read(cx).is_composing() => {
                        let query = search.read(cx).value();
                        open.query = query.clone();
                        open.list.update(cx, |list, cx| {
                            list.delegate_mut().filter(&query);
                            let first = list.delegate().first();
                            select(list, first, window, cx);
                        });
                    }
                    InputEvent::PressEnter { .. } => {
                        let commands = open.list.read(cx).delegate();
                        if let Some(target) = commands.selected.and_then(|ix| commands.target(ix)) {
                            app.run_palette_target(target, window, cx);
                        }
                    }
                    _ => (),
                }
            }),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        self.extensions.palette = Some(PaletteState {
            search,
            query: SharedString::default(),
            list,
            trap: cx.focus_handle(),
            caller,
            _events: events,
        });
        cx.notify();
    }

    /// The review row, then every registered command ordered by title and key.
    fn extension_palette_rows(&mut self, cx: &App) -> Vec<Row> {
        // The list is a modal of its own, which must not be the reason a command is blocked.
        let open = self.extensions.palette.take();
        let locale = Locale::get(cx);
        let mut rows = Vec::new();
        for (id, entry) in self.extensions.catalog.iter() {
            let Some(snapshot) = entry.active().filter(|_| entry.enabled()) else {
                continue;
            };
            let package = &snapshot.package;
            let publisher = id
                .as_str()
                .split_once('.')
                .map_or(id.as_str(), |(publisher, _)| publisher);
            for command in package.commands() {
                let key = command.key();
                let title = command.title(locale.tag());
                rows.push(Row {
                    title: title.to_owned().into(),
                    detail: format!("{publisher} · {key}").into(),
                    shortcut: self.extensions.shortcut(key).map(Into::into),
                    blocked: self
                        .extension_blocked(key, cx)
                        .map(|notice| notice.render(cx).replace('\n', " ").into()),
                    search: format!("{title} {key} {publisher} {}", package.name()).to_lowercase(),
                    target: Target::Command {
                        key: key.clone(),
                        package: package.clone(),
                    },
                });
            }
        }
        rows.sort_by_cached_key(|row| (row.title.to_lowercase(), row.detail.clone()));
        if self.extensions.has_work() {
            let title = tools::REVIEW.text(cx);
            let detail: SharedString = if self.extensions.running.is_empty() {
                SharedString::default()
            } else {
                tools::RUNNING.text(cx).into()
            };
            rows.insert(
                0,
                Row {
                    target: Target::Review,
                    title: title.into(),
                    search: format!("{title} {detail}").to_lowercase(),
                    detail,
                    shortcut: None,
                    blocked: None,
                },
            );
        }
        self.extensions.palette = open;
        rows
    }

    /// Lists the commands again after tools, rules or work changed. The selection stays on
    /// its command, or moves to the first if that one left.
    pub(crate) fn refresh_extension_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.extensions.palette.is_none() {
            return;
        }
        let rows = self.extension_palette_rows(cx);
        let Some(open) = &self.extensions.palette else {
            return;
        };
        open.list.update(cx, |list, cx| {
            let commands = list.delegate_mut();
            let selected = commands
                .selected
                .and_then(|ix| commands.row(ix))
                .map(|row| row.target.clone());
            commands.rows = rows;
            commands.chosen = None;
            commands.filter(&open.query);
            let next = selected
                .and_then(|target| commands.position(&target))
                .or_else(|| commands.first());
            select(list, next, window, cx);
        });
        cx.notify();
    }

    fn step_extension_command(&mut self, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = &self.extensions.palette else {
            return;
        };
        open.list.update(cx, |list, cx| {
            let commands = list.delegate();
            // Blocked rows are passed through too, so their reasons can be reached.
            let next = match commands.selected {
                Some(ix) if later => {
                    (ix.row + 1 < commands.matches.len()).then(|| ix.row(ix.row + 1))
                }
                Some(ix) => ix.row.checked_sub(1).map(|row| ix.row(row)),
                None => commands.first(),
            };
            if next.is_some() {
                select(list, next, window, cx);
            }
        });
    }

    fn run_palette_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dismiss_extension_palette(window, cx) {
            return;
        }
        match target {
            Target::Review => {
                if self.extensions.has_work() {
                    self.side(Some(Side::Tools), window, cx);
                }
            }
            Target::Command { key, package } => {
                let current = self.extensions.catalog.iter().any(|(_, entry)| {
                    entry.enabled()
                        && entry
                            .active()
                            .is_some_and(|snapshot| Arc::ptr_eq(&snapshot.package, &package))
                });
                if current {
                    self.invoke_extension(key, window, cx);
                }
            }
        }
    }

    /// Closes the list and returns focus to where it was opened from. Returns whether it
    /// was open.
    pub(crate) fn dismiss_extension_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = self.extensions.palette.take() else {
            return false;
        };
        open.caller
            .as_ref()
            .unwrap_or(&self.focus)
            .focus(window, cx);
        cx.notify();
        true
    }

    #[cfg(test)]
    pub(crate) fn test_extension_search(&self) -> Option<Entity<InputState>> {
        let open = self.extensions.palette.as_ref()?;
        Some(open.search.clone())
    }

    pub(crate) fn extension_palette_composing(&self, cx: &App) -> bool {
        self.extensions
            .palette
            .as_ref()
            .is_some_and(|open| open.search.read(cx).is_composing())
    }

    /// Ends a composition in the search field, leaving the list open.
    pub(crate) fn dismiss_palette_composition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(open) = &self.extensions.palette else {
            return false;
        };
        if !open.search.read(cx).is_composing() {
            return false;
        }
        let query = open.query.clone();
        open.search
            .update(cx, |search, cx| search.set_value(query, window, cx));
        true
    }

    pub(crate) fn extension_palette(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.extensions.palette.as_ref()?;
        let p = palette(cx);
        let title = m::TITLE.text(cx);
        Some(
            import_backdrop(p)
                .id("extension-palette")
                .role(Role::Dialog)
                .aria_label(title)
                .test_support()
                .p_4()
                .child(
                    import_card(p)
                        .max_h_full()
                        .key_context(KEY_CONTEXT)
                        .on_action(
                            cx.listener(|app, _: &PreviousExtensionCommand, window, cx| {
                                app.step_extension_command(false, window, cx)
                            }),
                        )
                        .on_action(cx.listener(|app, _: &NextExtensionCommand, window, cx| {
                            app.step_extension_command(true, window, cx)
                        }))
                        .focus_trap("extension-palette-trap", &open.trap)
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(
                            text_input(&open.search, cx)
                                .id("extension-search")
                                .accessibility_id("extension-search")
                                .aria_label(m::SEARCH.text(cx)),
                        )
                        .child(
                            div()
                                .h(unit(320.))
                                .min_h(unit(96.))
                                .flex_shrink_1()
                                .rounded_md()
                                .border_1()
                                .border_color(p.outline)
                                .bg(p.well)
                                .overflow_hidden()
                                .child(List::new(&open.list)),
                        )
                        .child(
                            row().justify_end().child(
                                button("extension-palette-close", m::CLOSE.text(cx))
                                    .tab_stop(true)
                                    .on_click(cx.listener(|app, _, window, cx| {
                                        app.dismiss_extension_palette(window, cx);
                                    })),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }
}
