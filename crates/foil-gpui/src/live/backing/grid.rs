//! Beat grid corrections. They are a draft until applied to every song that shares the file.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

const METER: Message = Message::new("Time signature", "박자표");
const BPM: Message = Message::new("BPM", "BPM");
const FIRST_BEAT: Message = Message::new("First downbeat time", "첫 강박 시각");
const MAKE_GRID: Message = Message::new("Make steady grid", "일정한 박자 만들기");
const BEATS: Message = Message::new("Beats (bar:beat, time)", "박 목록 (마디:박, 시각)");
const BEAT_TIME: Message = Message::new("Beat time", "박 시각");
const DOWNBEAT: Message = Message::new("Set as first downbeat", "첫 강박으로 지정");
const EARLIER: Message = Message::new("−10 ms", "−10 ms");
const LATER: Message = Message::new("+10 ms", "+10 ms");
const MOVE: Message = Message::new("Move to time", "입력 시각으로 이동");
const INSERT: Message = Message::new("Insert at time", "입력 시각에 추가");
const DELETE: Message = Message::new("Delete beat", "박 삭제");
const HALF: Message = Message::new("½× tempo", "½× 빠르기");
const DOUBLE: Message = Message::new("2× tempo", "2× 빠르기");
const LISTEN: Message = Message::new("Play from this beat", "이 박부터 듣기");
const REANALYZE: Message = Message::new("Analyze again", "다시 분석");
const ANALYZING: Message = Message::new("Analyzing…", "분석 중…");
const UNMEASURABLE: Message = Message::new(
    "The beats could not be measured. Enter the BPM and first downbeat.",
    "박자를 분석하지 못했습니다. BPM과 첫 강박을 입력하세요.",
);
const AFFECTED: Message = Message::new("Songs sharing this grid", "이 박자를 함께 쓰는 곡");
const KEPT_EDITS: Message = Message::new(
    "Beat changes made during the analysis were kept.",
    "분석 중에 바꾼 박자 설정을 유지했습니다.",
);
const APPLY: Message = Message::new("Apply", "적용");
const CANCEL: Message = Message::new("Cancel", "취소");
const INVALID_BPM: Message =
    Message::new("Enter a BPM from 20 to 400.", "20~400 BPM을 입력하세요.");
const INVALID_GRID: Message = Message::new(
    "That would leave the grid outside the song or 20–400 BPM.",
    "박자가 곡 길이나 20~400 BPM 범위를 벗어납니다.",
);
const KEEP_DOWNBEAT: Message = Message::new(
    "Choose another first downbeat before deleting this one.",
    "이 박을 삭제하려면 다른 첫 강박을 먼저 지정하세요.",
);

const METERS: [Meter; 4] = [
    Meter::TwoFour,
    Meter::ThreeFour,
    Meter::FourFour,
    Meter::SixEight,
];
const LIST_HEIGHT: f32 = 160.;

pub(super) struct GridDraft {
    /// The stored media the draft was opened from, shared by every song using the file.
    source: Arc<LiveMedia>,
    pub(super) analysis: Analysis,
    /// Index into the draft's beats.
    pub(super) selected: usize,
    /// Used by a new grid; an existing one carries its own.
    meter: Meter,
    duration: Time,
    error: Option<SharedString>,
    bpm: Entity<InputState>,
    first: Entity<InputState>,
    time: Entity<InputState>,
    list: UniformListScrollHandle,
    reanalysis: Option<Job>,
}

impl GridDraft {
    /// Whether the set still holds what this draft was opened from. Applying it, or removing
    /// the file and adding it again, replaces that.
    pub(super) fn edits(&self, media: &Arc<LiveMedia>) -> bool {
        Arc::ptr_eq(&self.source, media)
    }
}

/// A running analysis, cancelled when the draft drops it.
struct Job {
    cancel: Arc<AtomicBool>,
    /// The draft when the analysis started. What differs from it later was changed by hand.
    base: Analysis,
    meter: Meter,
    _task: Task<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn meter_name(meter: Meter) -> String {
    format!("{}/{}", meter.numerator(), meter.denominator())
}

impl FoilApp {
    /// The open draft while it can be changed: not between Apply and its commit or failure.
    fn live_grid_draft(&mut self) -> Option<&mut GridDraft> {
        if self.live.applying_edit() {
            return None;
        }
        self.live.backing.grid.as_mut()
    }

    pub(super) fn toggle_live_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.applying_edit() {
            return;
        }
        if self.live.backing.grid.take().is_some() {
            cx.notify();
            return;
        }
        let Some(song) = self.current_live_song() else {
            return;
        };
        let media = Arc::clone(song.media());
        let analysis = media.analysis().clone();
        let beats = analysis.beats.as_ref();
        let meter = beats.map_or_else(Meter::default, BeatMap::meter);
        let selected = beats.map_or(0, BeatMap::first_downbeat);
        let bpm = beats.map(|beats| format!("{:.1}", tempo(beats)));
        let first = beats.map(|beats| clock(beats.beats()[beats.first_downbeat()]));
        let mut input = |value: Option<String>, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).default_value(value.unwrap_or_default()))
        };
        self.live.backing.grid = Some(GridDraft {
            selected,
            meter,
            duration: media.duration(),
            error: None,
            bpm: input(bpm, cx),
            time: input(first.clone(), cx),
            first: input(first, cx),
            analysis,
            list: UniformListScrollHandle::new(),
            reanalysis: None,
            source: media,
        });
        cx.notify();
    }

    fn select_live_beat(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.live.backing.grid else {
            return;
        };
        let Some(&beat) = draft
            .analysis
            .beats
            .as_ref()
            .and_then(|beats| beats.beats().get(index))
        else {
            return;
        };
        draft.selected = index;
        draft.list.scroll_to_item(index, ScrollStrategy::Nearest);
        draft
            .time
            .update(cx, |input, cx| input.set_value(clock(beat), window, cx));
        cx.notify();
    }

    pub(super) fn select_nearest_live_beat(
        &mut self,
        time: Time,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(beats) = self
            .live
            .backing
            .grid
            .as_ref()
            .and_then(|draft| draft.analysis.beats.as_ref())
        else {
            return;
        };
        let all = beats.beats();
        let after = all.partition_point(|&beat| beat < time).min(all.len() - 1);
        let before = after.saturating_sub(1);
        let index = if time.ticks().abs_diff(all[before].ticks())
            < time.ticks().abs_diff(all[after].ticks())
        {
            before
        } else {
            after
        };
        self.select_live_beat(index, window, cx);
    }

    /// Replaces the draft grid, keeping the old one if the edit is not a valid grid. `select`
    /// names the beat to select in the new one.
    fn edit_live_grid(
        &mut self,
        edit: impl FnOnce(&BeatMap, usize) -> Result<BeatMap, LiveError>,
        select: impl FnOnce(&BeatMap, usize) -> usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.live_grid_draft() else {
            return;
        };
        let Some(beats) = &draft.analysis.beats else {
            return;
        };
        match edit(beats, draft.selected) {
            Ok(next) => {
                let index = select(&next, draft.selected).min(next.beats().len() - 1);
                draft.analysis.beats = Some(next);
                draft.error = None;
                self.select_live_beat(index, window, cx);
            }
            Err(error) => {
                let message = match error {
                    LiveError::DownbeatRemoval => KEEP_DOWNBEAT,
                    _ => INVALID_GRID,
                };
                draft.error = Some(message.text(cx).into());
            }
        }
        cx.notify();
    }

    /// The time typed for the selected beat.
    fn typed_live_beat(&mut self, cx: &mut Context<Self>) -> Option<Time> {
        let draft = self.live.backing.grid.as_mut()?;
        let time = parse_time(&draft.time.read(cx).value());
        if time.is_none() {
            draft.error = Some(INVALID_TIME.text(cx).into());
            cx.notify();
        }
        time
    }

    fn move_live_beat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(time) = self.typed_live_beat(cx) {
            self.edit_live_grid(
                |beats, index| beats.move_beat(index, time),
                |_, index| index,
                window,
                cx,
            );
        }
    }

    fn insert_live_beat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(time) = self.typed_live_beat(cx) {
            self.edit_live_grid(
                |beats, _| beats.insert(time),
                |beats, _| beats.beats().partition_point(|&beat| beat < time),
                window,
                cx,
            );
        }
    }

    fn make_live_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.live_grid_draft() else {
            return;
        };
        let bpm = draft.bpm.read(cx).value().trim().parse::<f64>().ok();
        let first = parse_time(&draft.first.read(cx).value());
        let made = match (bpm.filter(|bpm| (20. ..=400.).contains(bpm)), first) {
            (None, _) => Err(INVALID_BPM),
            (_, None) => Err(INVALID_TIME),
            (Some(bpm), Some(first)) => {
                BeatMap::regular(draft.meter, draft.duration, bpm, first).map_err(|_| INVALID_GRID)
            }
        };
        match made {
            Ok(beats) => {
                let downbeat = beats.first_downbeat();
                draft.analysis.beats = Some(beats);
                draft.error = None;
                self.select_live_beat(downbeat, window, cx);
            }
            Err(message) => draft.error = Some(message.text(cx).into()),
        }
        cx.notify();
    }

    fn choose_live_meter(&mut self, meter: Meter, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.live_grid_draft() else {
            return;
        };
        if draft.analysis.beats.is_none() {
            draft.meter = meter;
            cx.notify();
            return;
        }
        self.edit_live_grid(
            |beats, _| beats.with_meter(meter),
            |_, index| index,
            window,
            cx,
        );
        if let Some(draft) = &mut self.live.backing.grid
            && let Some(beats) = &draft.analysis.beats
        {
            draft.meter = beats.meter();
        }
    }

    /// Starts the backing at the selected beat; the draft is heard only as lines and position.
    fn hear_live_beat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&beat) = self.live.backing.grid.as_ref().and_then(|draft| {
            draft
                .analysis
                .beats
                .as_ref()
                .and_then(|beats| beats.beats().get(draft.selected))
        }) else {
            return;
        };
        self.seek_live_wave(beat, window, cx);
        if !self.live.running() {
            self.live_transport(LiveTransportAction::PlayPause, window, cx);
        }
    }

    /// Decodes and analyzes the stored file off the foreground.
    fn reanalyze_live_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.applying_edit() {
            return;
        }
        let (Some(draft), Some(document)) = (&mut self.live.backing.grid, &self.live.document)
        else {
            return;
        };
        let (media, kind) = (draft.source.digest(), draft.source.kind());
        let file = Arc::clone(&document.file);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&cancel);
        let work = cx.background_spawn(async move {
            let cancelled = || cancelled.load(Ordering::Relaxed);
            let handle = file
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .open_media(media, kind, &cancelled)
                .map_err(|error| error.to_string())?;
            analyze(handle, &cancelled).map_err(|error| error.to_string())
        });
        // The job lives in the draft, so a closed or replaced draft never hears from it.
        let task = cx.spawn_in(window, async move |app, cx| {
            let result = work.await;
            // The window may have closed, which leaves nothing to report to.
            app.update_in(cx, |app, window, cx| {
                app.finish_live_reanalysis(result, window, cx);
            })
            .ok();
        });
        draft.reanalysis = Some(Job {
            cancel,
            base: draft.analysis.clone(),
            meter: draft.meter,
            _task: task,
        });
        draft.error = None;
        cx.notify();
    }

    /// Puts the new estimate into the draft. A key the user chose, and whatever was changed
    /// while the file was read, stays.
    fn finish_live_reanalysis(
        &mut self,
        result: Result<BackingInfo, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = &mut self.live.backing.grid else {
            return;
        };
        let Some(job) = draft.reanalysis.take() else {
            return;
        };
        match result {
            Ok(info) => {
                if draft.analysis.key == job.base.key
                    && draft.analysis.key.is_none_or(|key| key.estimated)
                {
                    draft.analysis.key = info.analysis.key;
                }
                if draft.analysis.beats != job.base.beats || draft.meter != job.meter {
                    draft.error = Some(KEPT_EDITS.text(cx).into());
                } else if let Some(beats) = info.analysis.beats {
                    let downbeat = beats.first_downbeat();
                    draft.meter = beats.meter();
                    draft.analysis.beats = Some(beats);
                    self.select_live_beat(downbeat, window, cx);
                } else {
                    draft.error = Some(UNMEASURABLE.text(cx).into());
                }
            }
            Err(error) => draft.error = Some(error.into()),
        }
        cx.notify();
    }

    fn apply_live_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &self.live.backing.grid else {
            return;
        };
        if draft.analysis == *draft.source.analysis() {
            self.live.backing.grid = None;
            cx.notify();
            return;
        }
        // The draft closes once the change is stored, which may first need the current song
        // prepared again. A refused or failed change keeps it.
        self.live_change(
            LiveChange::SetAnalysis {
                media: draft.source.digest(),
                analysis: draft.analysis.clone(),
            },
            window,
            cx,
        );
    }

    pub(super) fn live_grid_editor(
        &self,
        song: &LiveSong,
        editable: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let draft = self.live.backing.grid.as_ref()?;
        if !draft.edits(song.media()) {
            return None;
        }
        let shared = self.live.set().map_or(0, |set| {
            set.songs()
                .iter()
                .filter(|song| draft.edits(song.media()))
                .count()
        });
        let beats = draft.analysis.beats.as_ref();
        let has_beats = beats.is_some();
        let locked = self.live.applying_edit();
        let meters = METERS
            .map(|meter| (meter_name(meter), meter == draft.meter, Some(meter)))
            .to_vec();
        let mut action =
            |id: &'static str,
             label: Message,
             click: fn(&mut FoilApp, &mut Window, &mut Context<FoilApp>)| {
                live_button(id, label.text(cx), false, has_beats && !locked, click, cx)
            };
        let edits = row()
            .flex_wrap()
            .gap_1()
            .child(action("live-beat-downbeat", DOWNBEAT, |app, window, cx| {
                app.edit_live_grid(BeatMap::with_first_downbeat, |_, index| index, window, cx)
            }))
            .child(action("live-beat-earlier", EARLIER, |app, window, cx| {
                app.edit_live_grid(
                    |beats, index| beats.nudge(index, false),
                    |_, index| index,
                    window,
                    cx,
                )
            }))
            .child(action("live-beat-later", LATER, |app, window, cx| {
                app.edit_live_grid(
                    |beats, index| beats.nudge(index, true),
                    |_, index| index,
                    window,
                    cx,
                )
            }))
            .child(action("live-beat-move", MOVE, Self::move_live_beat))
            .child(action("live-beat-insert", INSERT, Self::insert_live_beat))
            .child(action("live-beat-delete", DELETE, |app, window, cx| {
                app.edit_live_grid(BeatMap::remove, |_, index| index, window, cx)
            }))
            .child(action("live-beat-half", HALF, |app, window, cx| {
                app.edit_live_grid(|beats, _| beats.half(), |_, index| index / 2, window, cx)
            }))
            .child(action("live-beat-double", DOUBLE, |app, window, cx| {
                app.edit_live_grid(|beats, _| beats.double(), |_, index| index * 2, window, cx)
            }))
            .child(action("live-beat-listen", LISTEN, Self::hear_live_beat));
        let count = beats.map_or(0, |beats| beats.beats().len());
        let list = uniform_list(
            "live-beats",
            count,
            cx.processor(|app, range: std::ops::Range<usize>, _, cx| {
                let p = palette(cx);
                let Some(draft) = &app.live.backing.grid else {
                    return Vec::new();
                };
                let Some(beats) = &draft.analysis.beats else {
                    return Vec::new();
                };
                let selected = draft.selected;
                range
                    .filter_map(|index| {
                        let time = *beats.beats().get(index)?;
                        let (bar, beat) = bar_beat(beats, time);
                        let label = format!("{bar}:{beat}  {}", clock(time));
                        Some(
                            div()
                                .id(("live-beat", index))
                                .w_full()
                                .px_1()
                                .font_family(theme::MONO)
                                .role(Role::ListItem)
                                .aria_label(SharedString::from(label.clone()))
                                .aria_selected(index == selected)
                                .when(index == selected, |item| item.bg(p.selected))
                                .hover(|item| item.bg(p.hover))
                                .on_click(cx.listener(move |app, _, window, cx| {
                                    app.select_live_beat(index, window, cx)
                                }))
                                .child(label),
                        )
                    })
                    .collect()
            }),
        )
        .h(unit(LIST_HEIGHT))
        .bg(p.well)
        .track_scroll(&draft.list);
        Some(
            column()
                .flex_none()
                .gap_2()
                .border_t_1()
                .border_color(p.hairline)
                .pt_2()
                .child(
                    row()
                        .flex_wrap()
                        .items_end()
                        .gap_1()
                        .child(div().text_color(p.caption).child(METER.text(cx)))
                        .child(choice_button(
                            button("live-meter", meter_name(draft.meter)),
                            format!("{}: {}", METER.text(cx), meter_name(draft.meter)),
                            meters,
                            locked,
                            Self::choose_live_meter,
                            cx,
                        ))
                        .child(field(BPM, &draft.bpm, p, cx))
                        .child(field(FIRST_BEAT, &draft.first, p, cx))
                        .child(live_button(
                            "live-grid-make",
                            MAKE_GRID.text(cx),
                            false,
                            !locked,
                            Self::make_live_grid,
                            cx,
                        )),
                )
                .when(!has_beats, |editor| {
                    editor.child(div().text_color(p.secondary).child(UNMEASURABLE.text(cx)))
                })
                .when(has_beats, |editor| {
                    editor
                        .child(section(BEATS, p, cx).child(list))
                        .child(
                            row()
                                .items_end()
                                .child(field(BEAT_TIME, &draft.time, p, cx)),
                        )
                        .child(edits)
                })
                .children(draft.error.clone().map(|error| {
                    div()
                        .id("live-grid-error")
                        .role(Role::Alert)
                        .test_support()
                        .aria_label(error.clone())
                        .child(error)
                }))
                .child(
                    div()
                        .text_color(p.secondary)
                        .child(format!("{}: {shared}", AFFECTED.text(cx))),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap_1()
                        .child(live_button(
                            "live-grid-reanalyze",
                            if draft.reanalysis.is_some() {
                                ANALYZING.text(cx)
                            } else {
                                REANALYZE.text(cx)
                            },
                            false,
                            !locked && draft.reanalysis.is_none(),
                            Self::reanalyze_live_media,
                            cx,
                        ))
                        .child(live_button(
                            "live-grid-apply",
                            APPLY.text(cx),
                            false,
                            editable && !locked && draft.reanalysis.is_none(),
                            Self::apply_live_grid,
                            cx,
                        ))
                        .child(live_button(
                            "live-grid-cancel",
                            CANCEL.text(cx),
                            false,
                            !locked,
                            Self::toggle_live_grid,
                            cx,
                        )),
                ),
        )
    }
}
