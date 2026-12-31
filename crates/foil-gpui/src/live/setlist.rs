//! The running order: one row per song, keyboard focus apart from the song in use, and the
//! row menu with its inline rename and remove steps.

use foil_project::time::TICKS_PER_SECOND;
use gpui_kit::component::{
    IndexPath,
    button::ButtonVariants as _,
    input::{InputEvent, InputState},
    list::{List, ListDelegate, ListEvent, ListItem, ListState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
};

use super::*;
use crate::{
    arrange::{button, column, row, text_input},
    messages::{Locale, Message, sentence},
    theme::{self, palette, unit},
};

mod copy {
    use crate::messages::Message;

    pub(super) const HEADING: Message = Message::new("Setlist", "순서표");
    pub(super) const EMPTY: Message = Message::new("No backing tracks yet", "아직 반주가 없습니다");
    pub(super) const CURRENT: Message = Message::new("Current", "현재 곡");
    pub(super) const PREPARING: Message = Message::new("Preparing", "준비 중");
    pub(super) const PROBLEM: Message = Message::new("Problem", "문제");
    pub(super) const NO_KEY: Message = Message::new("Key not set", "키 미지정");
    pub(super) const ESTIMATED: Message = Message::new("estimated", "추정");
    pub(super) const RENAME: Message = Message::new("Rename…", "이름 변경…");
    pub(super) const UP: Message = Message::new("Move up", "위로");
    pub(super) const DOWN: Message = Message::new("Move down", "아래로");
    pub(super) const REMOVE: Message = Message::new("Remove…", "삭제…");
    pub(super) const RELINK: Message = Message::new("Locate file…", "다시 찾기…");
    pub(super) const SETTINGS: Message = Message::new("Song settings", "곡 설정");
    pub(super) const NAME: Message = Message::new("Song name", "곡 이름");
    pub(super) const SAVE: Message = Message::new("Rename", "이름 변경");
    pub(super) const CANCEL: Message = Message::new("Cancel", "취소");
    pub(super) const CONFIRM_REMOVE: Message = Message::new("Remove", "삭제");
    pub(super) const INVALID_NAME: Message = Message::new(
        "Use 1 to 80 characters without control characters.",
        "제어 문자 없이 1~80자로 입력하세요.",
    );
    pub(super) const FILES_KEPT: Message = Message::new(
        "The audio files stay on disk.",
        "오디오 파일은 지우지 않습니다.",
    );
    pub(super) const STOPS_CURRENT: Message = Message::new(
        "The backing track stops and the mic turns off. The audio files stay on disk.",
        "반주가 정지하고 마이크가 꺼집니다. 오디오 파일은 지우지 않습니다.",
    );
}

const ROW_HEIGHT: f32 = 40.;
const KEY_CONTEXT: &str = "FoilLiveList";

#[derive(Default)]
pub(crate) struct Setlist {
    /// Created on first use, which needs a window.
    list: Option<Entity<ListState<Songs>>>,
    _events: Option<Subscription>,
    edit: Option<Edit>,
}

enum Edit {
    Rename {
        song: SongId,
        input: Entity<InputState>,
        invalid: bool,
        _events: Subscription,
    },
    Remove(SongId),
}

impl Edit {
    fn song(&self) -> SongId {
        match self {
            Self::Rename { song, .. } | Self::Remove(song) => *song,
        }
    }
}

#[derive(Clone, Copy)]
enum RowAction {
    Rename,
    Up,
    Down,
    Remove,
    Relink,
    Settings,
}

/// What a row shows besides its name, cheap to compare on every frame.
#[derive(PartialEq)]
struct RowState {
    id: SongId,
    duration: Time,
    key: Option<SongKey>,
    semitones: i8,
    current: bool,
    preparing: bool,
    problem: Option<SharedString>,
    editable: bool,
}

struct SongRow {
    state: RowState,
    name: SharedString,
}

struct Songs {
    app: WeakEntity<FoilApp>,
    rows: Vec<SongRow>,
    selected: Option<IndexPath>,
}

impl Songs {
    fn id(&self, ix: IndexPath) -> Option<SongId> {
        self.rows.get(ix.row).map(|row| row.state.id)
    }

    fn position(&self, id: SongId) -> Option<usize> {
        self.rows.iter().position(|row| row.state.id == id)
    }
}

fn key_name(key: SongKey) -> String {
    const ROOTS: [&str; 12] = [
        "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
    ];
    let minor = if key.mode == KeyMode::Minor { "m" } else { "" };
    format!("{}{minor}", ROOTS[usize::from(key.root % 12)])
}

/// Length, original to performance key, and state.
fn detail(state: &RowState, locale: Locale) -> String {
    let seconds = state.duration.ticks() / TICKS_PER_SECOND;
    let mut detail = format!("{}:{:02} · ", seconds / 60, seconds % 60);
    match state.key {
        Some(key) => {
            detail.push_str(&key_name(key));
            if state.semitones != 0 {
                detail.push_str(" → ");
                detail.push_str(&key_name(key.transposed(state.semitones)));
            }
            if key.estimated {
                detail.push_str(&format!(" ({})", copy::ESTIMATED.in_locale(locale)));
            }
        }
        None => {
            detail.push_str(copy::NO_KEY.in_locale(locale));
            if state.semitones != 0 {
                detail.push_str(&format!(" {:+}", state.semitones));
            }
        }
    }
    for (shown, label) in [
        (state.current, copy::CURRENT),
        (state.preparing, copy::PREPARING),
        (state.problem.is_some(), copy::PROBLEM),
    ] {
        if shown {
            detail.push_str(" · ");
            detail.push_str(label.in_locale(locale));
        }
    }
    detail
}

fn accessibility_label(ix: usize, row: &SongRow, locale: Locale) -> SharedString {
    let mut label = format!("{}. {} · {}", ix + 1, row.name, detail(&row.state, locale));
    if let Some(problem) = &row.state.problem {
        label.push_str(" · ");
        label.push_str(problem);
    }
    label.into()
}

impl ListDelegate for Songs {
    type Item = ListItem;

    fn items_count(&self, _: usize, _: &App) -> usize {
        self.rows.len()
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let locale = Locale::get(cx);
        let p = palette(cx);
        let data = self.rows.get(ix.row)?;
        let id = data.state.id;
        let detail = detail(&data.state, locale);
        // The full text stays readable when a line is cut off.
        let tooltip: SharedString = match &data.state.problem {
            Some(problem) => format!("{}\n{detail}\n{problem}", data.name).into(),
            None => format!("{}\n{detail}", data.name).into(),
        };
        let menu = row_menu(
            self.app.clone(),
            data,
            ix.row,
            self.rows.len(),
            self.selected.is_some_and(|selected| selected.row == ix.row),
            locale,
        );
        Some(
            ListItem::new(("live-setlist-item", ix.row))
                .h(unit(ROW_HEIGHT))
                .py_0()
                .px_2()
                .text_size(theme::BODY_SIZE)
                .child(
                    row()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .flex_none()
                                .w(unit(20.))
                                .text_color(p.secondary)
                                .child((ix.row + 1).to_string()),
                        )
                        .child(
                            column()
                                .id(SharedString::from(format!("live-song-{}", id.0)))
                                .aria_label(accessibility_label(ix.row, data, locale))
                                .flex_1()
                                .min_w_0()
                                .tooltip(move |window, cx| {
                                    Tooltip::new(tooltip.clone()).build(window, cx)
                                })
                                .test_support()
                                .child(
                                    div()
                                        .truncate()
                                        .when(data.state.current, |this| {
                                            this.font_weight(FontWeight::SEMIBOLD)
                                        })
                                        .child(data.name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme::CAPTION_SIZE)
                                        .text_color(p.secondary)
                                        .child(detail),
                                ),
                        )
                        .child(menu),
                ),
        )
    }

    fn item_accessibility_label(&self, ix: IndexPath, cx: &App) -> Option<SharedString> {
        let row = self.rows.get(ix.row)?;
        Some(accessibility_label(ix.row, row, Locale::get(cx)))
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let text = copy::EMPTY.text(cx);
        div()
            .id("live-setlist-empty")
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
}

/// The `…` button of a row. Only the focused row's button is a tab stop.
fn row_menu(
    app: WeakEntity<FoilApp>,
    data: &SongRow,
    ix: usize,
    len: usize,
    focused: bool,
    locale: Locale,
) -> impl IntoElement {
    let id = data.state.id;
    let editable = data.state.editable;
    let missing = data.state.problem.is_some();
    let name = data.name.clone();
    let label = sentence!(locale, "Actions for {name}", "{name} 작업");
    let trigger = button(SharedString::from(format!("live-song-menu-{}", id.0)), "…")
        .accessibility_label(label)
        .tab_stop(focused)
        .dropdown_menu(move |mut menu, _, _| {
            for (action, message, enabled) in [
                (RowAction::Rename, copy::RENAME, editable),
                (RowAction::Up, copy::UP, editable && ix > 0),
                (RowAction::Down, copy::DOWN, editable && ix + 1 < len),
                (RowAction::Settings, copy::SETTINGS, true),
                (RowAction::Relink, copy::RELINK, editable && missing),
                (RowAction::Remove, copy::REMOVE, editable),
            ] {
                let app = app.clone();
                menu = menu.item(
                    PopupMenuItem::new(message.in_locale(locale))
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            let app = app.clone();
                            // After the menu has closed and given focus back.
                            window.defer(cx, move |window, cx| {
                                app.update(cx, |app, cx| {
                                    app.live_row_action(action, id, window, cx)
                                })
                                .ok();
                            });
                        }),
                );
            }
            menu
        });
    // A press on the button must not also choose the song.
    div()
        .id(("live-setlist-actions", ix))
        .flex_none()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(trigger)
}

impl FoilApp {
    fn live_row_state(&self, song: &LiveSong, editable: bool) -> RowState {
        let id = song.id();
        let media = song.media();
        RowState {
            id,
            duration: media.duration(),
            key: media.analysis().key,
            semitones: song.semitones(),
            current: self.live.active.as_ref().is_some_and(|song| song.id == id),
            preparing: self.live.pending.as_ref().is_some_and(|cue| cue.id == id),
            problem: self.live.playback.problem(id).cloned(),
            editable,
        }
    }

    fn live_list(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ListState<Songs>> {
        if let Some(list) = &self.live.list.list {
            return list.clone();
        }
        let songs = Songs {
            app: cx.weak_entity(),
            rows: Vec::new(),
            selected: None,
        };
        let list = cx.new(|cx| ListState::new(songs, window, cx));
        self.live.list._events =
            Some(
                cx.subscribe_in(&list, window, |app, list, event, window, cx| match event {
                    ListEvent::Select(ix) => {
                        app.live.focused = list.read(cx).delegate().id(*ix);
                        cx.notify();
                    }
                    ListEvent::Confirm(ix) => {
                        if let Some(id) = list.read(cx).delegate().id(*ix) {
                            app.live.focused = Some(id);
                            app.cue_live_song(id, window, cx);
                            cx.notify();
                        }
                    }
                    // The list drops its selection on Escape, but focus stays where it was.
                    ListEvent::Cancel => app.sync_live_list(window, cx),
                }),
            );
        self.live.list.list = Some(list.clone());
        list
    }

    /// Brings the rows and the focused row up to date with the set and what is in use.
    fn sync_live_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.live_list(window, cx);
        let songs = self.live.set().map_or(&[][..], LiveSet::songs);
        let editable = self.live.set().is_some_and(|set| !set.is_read_only()) && !self.live.busy();
        let shown = &list.read(cx).delegate().rows;
        let changed = shown.len() != songs.len()
            || songs.iter().zip(shown).any(|(song, row)| {
                row.name.as_ref() != song.name() || row.state != self.live_row_state(song, editable)
            });
        let rows = changed.then(|| {
            songs
                .iter()
                .map(|song| SongRow {
                    state: self.live_row_state(song, editable),
                    name: song.name().to_owned().into(),
                })
                .collect::<Vec<_>>()
        });
        let stale = self
            .live
            .list
            .edit
            .as_ref()
            .is_some_and(|edit| !songs.iter().any(|song| song.id() == edit.song()));
        if stale {
            self.live.list.edit = None;
        }
        let focused = self.live.focused;
        let focused = list.update(cx, |list, cx| {
            let previous = list.delegate().selected.map_or(0, |ix| ix.row);
            if let Some(rows) = rows {
                list.delegate_mut().rows = rows;
                cx.notify();
            }
            let songs = list.delegate();
            // A removed song hands focus to the row that took its place.
            let next = songs.rows.len().checked_sub(1).map(|last| {
                focused
                    .and_then(|id| songs.position(id))
                    .unwrap_or(previous.min(last))
            });
            let next = next.map(|row| IndexPath::default().row(row));
            if list.selected_index() != next {
                list.set_selected_index(next, window, cx);
                cx.notify();
            }
            next.and_then(|ix| list.delegate().id(ix))
        });
        self.live.focused = focused;
    }

    pub(crate) fn refresh_live_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_live_list(window, cx);
        cx.notify();
    }

    /// Moves keyboard focus one row without choosing the song. The ends don't wrap.
    pub(crate) fn navigate_live_list(
        &mut self,
        next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_live_list(window, cx);
        let list = self.live_list(window, cx);
        self.live.focused = list.update(cx, |list, cx| {
            let current = list.selected_index()?.row;
            let row = if next {
                (current + 1).min(list.delegate().rows.len().saturating_sub(1))
            } else {
                current.saturating_sub(1)
            };
            let ix = IndexPath::default().row(row);
            list.set_selected_index(Some(ix), window, cx);
            list.scroll_to_item(ix, ScrollStrategy::Nearest, window, cx);
            cx.notify();
            list.delegate().id(ix)
        });
        cx.notify();
    }

    fn focus_live_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.live_list(window, cx);
        list.update(cx, |list, cx| list.focus(window, cx));
    }

    /// Returns focus to the list when the inline edit closes.
    pub(crate) fn dismiss_live_setlist(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.live.list.edit.take().is_none() {
            return false;
        }
        self.focus_live_list(window, cx);
        cx.notify();
        true
    }

    fn live_row_action(
        &mut self,
        action: RowAction,
        id: SongId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.live.set() else {
            return;
        };
        let Some(ix) = set.songs().iter().position(|song| song.id() == id) else {
            return;
        };
        // The set may have become busy while the menu was open.
        let editable = !set.is_read_only() && !self.live.busy();
        match action {
            RowAction::Settings => self.open_live_song_settings(id, window, cx),
            _ if !editable => {}
            RowAction::Rename => self.start_live_rename(id, window, cx),
            RowAction::Remove => {
                self.live.list.edit = Some(Edit::Remove(id));
                cx.notify();
            }
            RowAction::Relink => self.live_file(LiveFileAction::Relink(id), window, cx),
            RowAction::Up => {
                if let Some(before) = ix.checked_sub(1) {
                    let before = Some(set.songs()[before].id());
                    self.live_change(LiveChange::Move { song: id, before }, window, cx);
                }
            }
            RowAction::Down => {
                if ix + 1 < set.songs().len() {
                    let before = set.songs().get(ix + 2).map(LiveSong::id);
                    self.live_change(LiveChange::Move { song: id, before }, window, cx);
                }
            }
        }
    }

    fn start_live_rename(&mut self, id: SongId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.live.set().and_then(|set| set.song(id)) else {
            return;
        };
        let text: SharedString = song.name().to_owned().into();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let events = cx.subscribe_in(&input, window, |app, input, event, window, cx| {
            if input.read(cx).is_composing() {
                return;
            }
            match event {
                InputEvent::Change => {
                    if let Some(Edit::Rename { invalid, .. }) = &mut app.live.list.edit {
                        *invalid = false;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => app.commit_live_rename(window, cx),
                _ => {}
            }
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.live.list.edit = Some(Edit::Rename {
            song: id,
            input,
            invalid: false,
            _events: events,
        });
        cx.notify();
    }

    fn commit_live_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Edit::Rename { song, input, .. }) = &self.live.list.edit else {
            return;
        };
        if input.read(cx).is_composing() || self.live.busy() {
            return;
        }
        let name = input.read(cx).value();
        let Some(renamed) = self.live.set().and_then(|set| set.song(*song)) else {
            return;
        };
        match renamed.clone().with_name(&name) {
            Ok(renamed) => {
                self.live.list.edit = None;
                self.focus_live_list(window, cx);
                self.live_change(LiveChange::ReplaceSong(renamed), window, cx);
            }
            Err(_) => {
                if let Some(Edit::Rename { invalid, .. }) = &mut self.live.list.edit {
                    *invalid = true;
                }
            }
        }
        cx.notify();
    }

    fn remove_live_song(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Edit::Remove(id)) = self.live.list.edit else {
            return;
        };
        if self.live.busy() {
            return;
        }
        self.live.list.edit = None;
        self.focus_live_list(window, cx);
        self.live_change(LiveChange::Remove(id), window, cx);
        cx.notify();
    }

    /// The rename or remove step below the list.
    fn live_list_edit(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.live.list.edit.as_ref()?;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let enabled = !self.live.busy();
        let cancel = live_button(
            "live-setlist-cancel",
            copy::CANCEL.text(cx),
            false,
            true,
            |app, window, cx| {
                app.live.list.edit = None;
                app.focus_live_list(window, cx);
                cx.notify();
            },
            cx,
        )
        .into_any_element();
        let strip = column()
            .id("live-setlist-edit")
            .key_context("FoilLiveEditor")
            .flex_none()
            .gap_2()
            .p_2()
            .border_t_1()
            .border_color(p.outline);
        let strip = match edit {
            Edit::Rename { input, invalid, .. } => strip
                .child(
                    text_input(input, cx)
                        .id("live-song-name")
                        .accessibility_id("live-song-name")
                        .aria_label(copy::NAME.text(cx)),
                )
                .when(*invalid, |this| {
                    let text = copy::INVALID_NAME.text(cx);
                    this.child(
                        div()
                            .id("live-song-name-error")
                            .role(Role::Status)
                            .test_support()
                            .aria_label(text)
                            .text_size(theme::CAPTION_SIZE)
                            .child(text),
                    )
                })
                .child(
                    row().justify_end().gap_2().child(cancel).child(
                        live_button(
                            "live-song-rename",
                            copy::SAVE.text(cx),
                            false,
                            enabled,
                            |app, window, cx| app.commit_live_rename(window, cx),
                            cx,
                        )
                        .into_any_element(),
                    ),
                ),
            Edit::Remove(id) => {
                let song = self.live.set()?.song(*id)?;
                let name = song.name();
                let title: SharedString =
                    sentence!(locale, "Remove “{name}”?", "“{name}” 곡을 삭제할까요?").into();
                let current = self.live.active.as_ref().is_some_and(|song| song.id == *id);
                let body: Message = if current {
                    copy::STOPS_CURRENT
                } else {
                    copy::FILES_KEPT
                };
                strip
                    .child(
                        div()
                            .id("live-song-remove-title")
                            .test_support()
                            .aria_label(title.clone())
                            .whitespace_normal()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .text_size(theme::CAPTION_SIZE)
                            .text_color(p.secondary)
                            .child(body.text(cx)),
                    )
                    .child(
                        row().justify_end().gap_2().child(cancel).child(
                            button("live-song-remove", copy::CONFIRM_REMOVE.text(cx))
                                .danger()
                                .tab_stop(true)
                                .disabled(!enabled)
                                .on_click(cx.listener(|app, _, window, cx| {
                                    app.remove_live_song(window, cx)
                                })),
                        ),
                    )
            }
        };
        Some(strip.into_any_element())
    }

    pub(crate) fn render_live_setlist(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_live_list(window, cx);
        let list = self.live_list(window, cx);
        let edit = self.live_list_edit(cx);
        let heading = copy::HEADING.text(cx);
        column()
            .id("live-setlist")
            .key_context(KEY_CONTEXT)
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .text_size(theme::LABEL_SIZE)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(heading),
            )
            .child(div().flex_1().min_h_0().child(List::new(&list)))
            .children(edit)
            .into_any_element()
    }
}
