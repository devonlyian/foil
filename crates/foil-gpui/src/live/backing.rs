//! The backing track of the current song: its waveform, key, repeat range and beat grid.
//! The waveform comes with the prepared backing; only "Analyze again" reads the file here.

use std::{cell::Cell, rc::Rc};

use foil_dsp::peaks::Peak;
use foil_project::time::TICKS_PER_SECOND;
use gpui_kit::component::input::{InputEvent, InputState};

use super::*;
use crate::{
    arrange::{button, column, row, text_input},
    messages::Message,
    output::choice_button,
    theme::{self, Palette, palette, unit},
};

mod grid;
mod wave;

const NO_SONG: Message = Message::new(
    "Select a song to see its backing.",
    "곡을 선택하면 반주가 표시됩니다.",
);
const KEY: Message = Message::new("Original key", "원키");
const PERFORMANCE_KEY: Message = Message::new("Performance key", "공연 키");
const NO_KEY: Message = Message::new("Not set", "미지정");
const ESTIMATED: Message = Message::new("estimated", "추정");
const MAJOR: Message = Message::new("major", "장조");
const MINOR: Message = Message::new("minor", "단조");
const TRANSPOSE: Message = Message::new("Transpose", "조옮김");
const LOWER: Message = Message::new("Lower one semitone", "반음 내리기");
const RAISE: Message = Message::new("Raise one semitone", "반음 올리기");
const NO_BEATS: Message = Message::new("No beat grid", "박자 분석 없음");
const CONFIRM_DOWNBEAT: Message = Message::new("Confirm the first beat", "첫 박 확인 필요");
const WAVEFORM: Message = Message::new("Backing waveform", "반주 파형");
const NO_WAVEFORM: Message = Message::new(
    "The waveform appears once the backing is prepared.",
    "반주 준비가 끝나면 파형이 표시됩니다.",
);
const SEEK_TIME: Message = Message::new("Time (m:ss.mmm)", "시간 (분:초.밀리초)");
const GO: Message = Message::new("Go", "이동");
const REPEAT: Message = Message::new("Repeat", "반복 구간");
const NO_REPEAT: Message = Message::new("No repeat range", "반복 구간 없음");
const START_A: Message = Message::new("Repeat start (A)", "반복 시작 (A)");
const END_B: Message = Message::new("Repeat end (B)", "반복 끝 (B)");
const A_HERE: Message = Message::new("A here", "현재 위치를 A로");
const B_HERE: Message = Message::new("B here", "현재 위치를 B로");
const SET_REPEAT: Message = Message::new("Set repeat", "구간 적용");
const CLEAR_REPEAT: Message = Message::new("Clear repeat", "구간 초기화");
const BEAT_GRID: Message = Message::new("Beat grid…", "박자 편집…");
const STOP_TO_EDIT: Message = Message::new(
    "Stop playback to change the key, repeat range or beat grid.",
    "키·반복 구간·박자를 바꾸려면 재생을 정지하세요.",
);
const INVALID_TIME: Message = Message::new(
    "Enter a time as m:ss.mmm or in seconds.",
    "시간을 분:초.밀리초 또는 초 단위로 입력하세요.",
);

pub(super) const ROOTS: [&str; 12] = [
    "C", "C♯", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B",
];
/// How far the arrow keys move the position, and with Shift.
const STEP_SECONDS: i64 = 1;
const LONG_STEP_SECONDS: i64 = 10;

#[derive(Default)]
pub(crate) struct BackingState {
    /// The song and stored repeat range the fields were filled from.
    shown: Option<(SongId, Option<std::ops::Range<Time>>)>,
    fields: Option<Fields>,
    grid: Option<grid::GridDraft>,
    scroll: ScrollHandle,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

struct Fields {
    seek: Entity<InputState>,
    a: Entity<InputState>,
    b: Entity<InputState>,
    focus: FocusHandle,
    _seek_entered: Subscription,
}

pub(super) fn key_name(key: Option<SongKey>, cx: &App) -> String {
    let Some(key) = key else {
        return NO_KEY.text(cx).to_string();
    };
    let mode = match key.mode {
        KeyMode::Major => MAJOR,
        KeyMode::Minor => MINOR,
    };
    format!("{} {}", ROOTS[usize::from(key.root % 12)], mode.text(cx))
}

/// `m:ss.mmm`.
fn clock(time: Time) -> String {
    let millis = (u128::from(time.ticks()) * 1000 / u128::from(TICKS_PER_SECOND)) as u64;
    format!(
        "{}:{:02}.{:03}",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

/// Reads `m:ss.mmm` or plain seconds.
fn parse_time(text: &str) -> Option<Time> {
    let text = text.trim();
    let (minutes, seconds) = match text.split_once(':') {
        Some((minutes, seconds)) => (minutes.parse::<u32>().ok()?, seconds),
        None => (0, text),
    };
    let seconds = seconds.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0. {
        return None;
    }
    let seconds = f64::from(minutes) * 60. + seconds;
    Some(Time::from_ticks(
        (seconds * TICKS_PER_SECOND as f64).round() as u64,
    ))
}

/// Average tempo in quarter notes per minute.
fn tempo(beats: &BeatMap) -> f64 {
    let all = beats.beats();
    let span = all[all.len() - 1].ticks() - all[0].ticks();
    240. * TICKS_PER_SECOND as f64 * (all.len() - 1) as f64
        / (f64::from(beats.meter().denominator()) * span as f64)
}

/// One-based bar and beat at `time`, counting the first downbeat as bar 1.
fn bar_beat(beats: &BeatMap, time: Time) -> (i64, i64) {
    let all = beats.beats();
    let after = all.partition_point(|&beat| beat <= time);
    let index = if after > 0 {
        after as i64 - 1
    } else {
        // Before the first beat, the first interval continues backwards.
        let interval = all[1].ticks() - all[0].ticks();
        -((all[0].ticks() - time.ticks()).div_ceil(interval) as i64)
    };
    let from_downbeat = index - beats.first_downbeat() as i64;
    let numerator = i64::from(beats.meter().numerator());
    (
        from_downbeat.div_euclid(numerator) + 1,
        from_downbeat.rem_euclid(numerator) + 1,
    )
}

fn section(title: Message, p: Palette, cx: &App) -> Div {
    column().flex_none().gap_1().child(
        div()
            .text_size(theme::LABEL_SIZE)
            .text_color(p.caption)
            .child(title.text(cx)),
    )
}

fn field(label: Message, input: &Entity<InputState>, p: Palette, cx: &App) -> Div {
    column()
        .w(unit(112.))
        .child(
            div()
                .text_size(theme::LABEL_SIZE)
                .text_color(p.caption)
                .truncate()
                .child(label.text(cx)),
        )
        .child(text_input(input, cx))
}

impl FoilApp {
    pub(super) fn dismiss_live_grid(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.live.backing.grid.is_none() {
            return false;
        }
        // Escape does nothing to a draft being applied; it must not fall through to Panic.
        if self.live.applying_edit() {
            return true;
        }
        self.live.backing.grid = None;
        self.live.focus.focus(window, cx);
        cx.notify();
        true
    }

    /// `bar:beat` at the current position, if the current song has a beat grid.
    pub(crate) fn live_bar_text(&self) -> Option<String> {
        let song = self.live.set()?.song(self.live.current_song()?)?;
        // Bars are counted only from a confirmed downbeat, like the click.
        let analysis = song.media().analysis();
        let beats = analysis
            .beats
            .as_ref()
            .filter(|beats| beats.downbeat_certain())?;
        let (bar, beat) = bar_beat(beats, self.live.position());
        Some(format!("{bar}:{beat}"))
    }

    fn current_live_song(&self) -> Option<&LiveSong> {
        self.live.set()?.song(self.live.current_song()?)
    }

    fn live_backing_stale(&self, song: &LiveSong) -> bool {
        let state = &self.live.backing;
        state.fields.is_none()
            || state
                .shown
                .as_ref()
                .is_none_or(|(id, range)| *id != song.id() || *range != song.loop_range())
            || state
                .grid
                .as_ref()
                .is_some_and(|draft| !draft.edits(song.media()))
    }

    /// Follows the current song. Runs after a frame that found the panel out of date.
    fn sync_live_backing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.current_live_song() else {
            return;
        };
        let (id, range) = (song.id(), song.loop_range());
        let media = Arc::clone(song.media());
        if self.live.backing.fields.is_none() {
            let seek = cx.new(|cx| InputState::new(window, cx));
            let entered = cx.subscribe_in(&seek, window, |app, _, event, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    app.seek_live_to_field(window, cx);
                }
            });
            self.live.backing.fields = Some(Fields {
                seek,
                a: cx.new(|cx| InputState::new(window, cx)),
                b: cx.new(|cx| InputState::new(window, cx)),
                focus: cx.focus_handle().tab_stop(true),
                _seek_entered: entered,
            });
        }
        let state = &mut self.live.backing;
        let other_song = state.shown.as_ref().is_none_or(|(shown, _)| *shown != id);
        if let Some(fields) = &state.fields
            && (other_song || state.shown.as_ref().is_some_and(|(_, old)| *old != range))
        {
            let start = range.as_ref().map(|range| clock(range.start));
            let end = range.as_ref().map(|range| clock(range.end));
            for (input, value) in [(&fields.a, start), (&fields.b, end)] {
                input.update(cx, |input, cx| {
                    input.set_value(value.unwrap_or_default(), window, cx)
                });
            }
            if other_song {
                fields
                    .seek
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        state.shown = Some((id, range));
        if state
            .grid
            .as_ref()
            .is_some_and(|draft| !draft.edits(&media))
        {
            state.grid = None;
        }
        cx.notify();
    }

    fn seek_live_wave(&mut self, time: Time, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.current_live_song() else {
            return;
        };
        let time = time.min(song.media().duration());
        self.live_transport(LiveTransportAction::Seek(time), window, cx);
    }

    fn step_live(&mut self, seconds: i64, window: &mut Window, cx: &mut Context<Self>) {
        let ticks = self
            .live
            .position()
            .ticks()
            .saturating_add_signed(seconds * TICKS_PER_SECOND as i64);
        self.seek_live_wave(Time::from_ticks(ticks), window, cx);
    }

    fn seek_live_to_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &self.live.backing.fields else {
            return;
        };
        match parse_time(&fields.seek.read(cx).value()) {
            Some(time) => self.seek_live_wave(time, window, cx),
            None => self.live_notice(INVALID_TIME.text(cx), cx),
        }
    }

    /// Seeks to the clicked position. With the grid editor open it also picks the nearest beat.
    fn point_live_wave(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.current_live_song() else {
            return;
        };
        let bounds = self.live.backing.bounds.get();
        if bounds.size.width <= px(0.) {
            return;
        }
        let fraction = f64::from((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        let time = Time::from_ticks((song.media().duration().ticks() as f64 * fraction) as u64);
        if let Some(fields) = &self.live.backing.fields {
            fields.focus.focus(window, cx);
        }
        self.select_nearest_live_beat(time, window, cx);
        self.seek_live_wave(time, window, cx);
    }

    fn set_live_field_here(&mut self, end: bool, window: &mut Window, cx: &mut Context<Self>) {
        let position = clock(self.live.position());
        let Some(fields) = &self.live.backing.fields else {
            return;
        };
        let input = if end { &fields.b } else { &fields.a };
        input.update(cx, |input, cx| input.set_value(position, window, cx));
    }

    fn apply_live_repeat(&mut self, clear: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.current_live_song().cloned() else {
            return;
        };
        let range = if clear {
            None
        } else {
            let Some(fields) = &self.live.backing.fields else {
                return;
            };
            let start = parse_time(&fields.a.read(cx).value());
            let end = parse_time(&fields.b.read(cx).value());
            let Some((start, end)) = start.zip(end) else {
                self.live_notice(INVALID_TIME.text(cx), cx);
                return;
            };
            Some(start..end)
        };
        match song.with_loop(range) {
            Ok(song) => self.live_change(LiveChange::ReplaceSong(song), window, cx),
            Err(error) => self.live_notice(error, cx),
        }
    }

    fn transpose_live_song(&mut self, step: i8, window: &mut Window, cx: &mut Context<Self>) {
        let Some(song) = self.current_live_song().cloned() else {
            return;
        };
        let semitones = song.semitones().saturating_add(step);
        match song.with_semitones(semitones) {
            Ok(song) => self.live_change(LiveChange::ReplaceSong(song), window, cx),
            Err(error) => self.live_notice(error, cx),
        }
    }

    /// Goes into the open draft, otherwise straight into the set.
    fn choose_live_key(
        &mut self,
        key: Option<SongKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(song) = self.current_live_song() else {
            return;
        };
        let media = Arc::clone(song.media());
        if self.live.applying_edit() {
            return;
        }
        if let Some(draft) = &mut self.live.backing.grid
            && draft.edits(&media)
        {
            draft.analysis.key = key;
            cx.notify();
            return;
        }
        let mut analysis = media.analysis().clone();
        analysis.key = key;
        self.live_change(
            LiveChange::SetAnalysis {
                media: media.digest(),
                analysis,
            },
            window,
            cx,
        );
    }

    pub(crate) fn render_live_backing(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let panel = column()
            .id("live-backing")
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap_2()
            .p_2()
            .overflow_y_scroll()
            .track_scroll(&self.live.backing.scroll)
            .text_size(theme::BODY_SIZE);
        let Some(song) = self.current_live_song() else {
            return panel
                .child(div().text_color(p.secondary).child(NO_SONG.text(cx)))
                .into_any_element();
        };
        let song = song.clone();
        if self.live_backing_stale(&song) {
            cx.defer_in(window, Self::sync_live_backing);
        }
        let editable = self.live.editable();
        panel
            .child(self.live_key_row(&song, editable, p, cx))
            .child(self.live_wave(&song, p, cx))
            .child(self.live_position_row(&song, cx))
            .when(!editable, |panel| {
                panel.child(div().text_color(p.secondary).child(STOP_TO_EDIT.text(cx)))
            })
            .child(self.live_repeat(&song, editable, p, cx))
            .child(row().flex_none().child(live_button(
                "live-grid",
                BEAT_GRID.text(cx),
                self.live.backing.grid.is_some(),
                !self.live.applying_edit(),
                Self::toggle_live_grid,
                cx,
            )))
            .children(self.live_grid_editor(&song, editable, p, cx))
            .into_any_element()
    }

    fn live_key_row(
        &self,
        song: &LiveSong,
        editable: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let analysis = self
            .live
            .backing
            .grid
            .as_ref()
            .filter(|draft| draft.edits(song.media()))
            .map_or(song.media().analysis(), |draft| &draft.analysis);
        let key = analysis.key;
        let mut label = key_name(key, cx);
        if key.is_some_and(|key| key.estimated) {
            label = format!("{label} ({})", ESTIMATED.text(cx));
        }
        let choice = |root, mode| {
            Some(SongKey {
                root,
                mode,
                estimated: false,
            })
        };
        let choices: Vec<_> = std::iter::once(None)
            .chain(
                [KeyMode::Major, KeyMode::Minor]
                    .into_iter()
                    .flat_map(|mode| (0..12).map(move |root| choice(root, mode))),
            )
            .map(|value| {
                let checked =
                    key.map(|key| (key.root, key.mode)) == value.map(|key| (key.root, key.mode));
                (key_name(value, cx), checked, Some(value))
            })
            .collect();
        let performance = key_name(key.map(|key| key.transposed(song.semitones())), cx);
        let beats = match &analysis.beats {
            None => NO_BEATS.text(cx).to_string(),
            Some(beats) => {
                let mut text = format!(
                    "{:.1} BPM · {}/{}",
                    tempo(beats),
                    beats.meter().numerator(),
                    beats.meter().denominator()
                );
                if !beats.downbeat_certain() {
                    text = format!("{text} · {}", CONFIRM_DOWNBEAT.text(cx));
                }
                text
            }
        };
        row()
            .flex_none()
            .flex_wrap()
            .gap_2()
            .child(div().text_color(p.caption).child(KEY.text(cx)))
            .child(choice_button(
                button("live-key", label.clone()),
                format!("{}: {label}", KEY.text(cx)),
                choices,
                self.live.applying_edit() || !editable && self.live.backing.grid.is_none(),
                Self::choose_live_key,
                cx,
            ))
            .child(format!("→ {} {performance}", PERFORMANCE_KEY.text(cx)))
            .child(div().text_color(p.caption).child(TRANSPOSE.text(cx)))
            .child(
                live_button(
                    "live-transpose-down",
                    "−",
                    false,
                    editable && song.semitones() > -MAX_TRANSPOSE,
                    |app, window, cx| app.transpose_live_song(-1, window, cx),
                    cx,
                )
                .accessibility_label(LOWER.text(cx)),
            )
            .child(
                div()
                    .font_family(theme::MONO)
                    .child(format!("{:+}", song.semitones())),
            )
            .child(
                live_button(
                    "live-transpose-up",
                    "+",
                    false,
                    editable && song.semitones() < MAX_TRANSPOSE,
                    |app, window, cx| app.transpose_live_song(1, window, cx),
                    cx,
                )
                .accessibility_label(RAISE.text(cx)),
            )
            .child(div().text_color(p.secondary).child(beats))
    }

    fn live_position_row(&self, song: &LiveSong, cx: &mut Context<Self>) -> Div {
        let mut text = format!(
            "{} / {}",
            clock(self.live.position()),
            clock(song.media().duration())
        );
        if let Some(bar) = self.live_bar_text() {
            text = format!("{text} · {bar}");
        }
        row()
            .flex_none()
            .flex_wrap()
            .items_end()
            .gap_2()
            .child(div().font_family(theme::MONO).child(text))
            .children(self.live.backing.fields.as_ref().map(|fields| {
                row()
                    .items_end()
                    .gap_1()
                    .child(field(SEEK_TIME, &fields.seek, palette(cx), cx))
                    .child(live_button(
                        "live-seek",
                        GO.text(cx),
                        false,
                        true,
                        Self::seek_live_to_field,
                        cx,
                    ))
            }))
    }

    fn live_repeat(
        &self,
        song: &LiveSong,
        editable: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let stored = song.loop_range();
        let summary = stored.as_ref().map_or_else(
            || NO_REPEAT.text(cx).to_string(),
            |range| format!("{} – {}", clock(range.start), clock(range.end)),
        );
        section(REPEAT, p, cx)
            .child(div().font_family(theme::MONO).child(summary))
            .children(self.live.backing.fields.as_ref().map(|fields| {
                row()
                    .flex_wrap()
                    .items_end()
                    .gap_1()
                    .child(field(START_A, &fields.a, p, cx))
                    .child(live_button(
                        "live-a-here",
                        A_HERE.text(cx),
                        false,
                        true,
                        |app, window, cx| app.set_live_field_here(false, window, cx),
                        cx,
                    ))
                    .child(field(END_B, &fields.b, p, cx))
                    .child(live_button(
                        "live-b-here",
                        B_HERE.text(cx),
                        false,
                        true,
                        |app, window, cx| app.set_live_field_here(true, window, cx),
                        cx,
                    ))
                    .child(live_button(
                        "live-repeat-set",
                        SET_REPEAT.text(cx),
                        false,
                        editable,
                        |app, window, cx| app.apply_live_repeat(false, window, cx),
                        cx,
                    ))
                    .child(live_button(
                        "live-repeat-clear",
                        CLEAR_REPEAT.text(cx),
                        false,
                        editable && stored.is_some(),
                        |app, window, cx| app.apply_live_repeat(true, window, cx),
                        cx,
                    ))
            }))
    }
}
