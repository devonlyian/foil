//! Track tempo modes and the file tempo and playback speed of WAV clips.

use foil_project::{
    session::{
        ChannelId, Clip, ClipId, Command, EditError, Material, MediaId, Session,
        timing::{AudioTempo, FileTiming, TimingChange, TimingEdit},
    },
    time::Time,
};
use gpui_kit::{
    base::{FocusTrapElement as _, TestSupportExt as _},
    component::{
        Disableable as _,
        button::ButtonVariants as _,
        input::{Escape as InputEscape, InputEvent, InputState},
        menu::{PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use crate::{
    adjustment::CancelValue,
    arrange::{FoilApp, button, column, row, text_input},
    import::{RequestFocus, TempoCandidate, import_backdrop, import_card, tempo_candidates},
    messages::{Locale, Message, audio_timing as m, clip_edit::edit_error, sentence},
    theme::{palette, unit},
    timeline::globals::{bpm_text, parse_bpm},
};

/// The one modal entry for a clip's timing. Nothing reaches the song before it is applied.
pub(crate) struct TimingForm {
    window: AnyWindowHandle,
    /// Origin and revision of the song the entry was opened on.
    stamp: (u64, u64),
    target: Target,
    input: Entity<InputState>,
    /// An unchanged entry keeps the exact stored value.
    initial: String,
    problem: Option<Problem>,
    restore: Option<FocusHandle>,
    trap: FocusHandle,
    _subscription: Subscription,
}

enum Target {
    FileTempo {
        media: MediaId,
        candidates: Vec<TempoCandidate>,
    },
    Speed(ClipId),
}

enum Problem {
    Input,
    Edit(EditError),
}

pub(crate) fn mode_message(mode: AudioTempo) -> Message {
    match mode {
        AudioTempo::Fixed => m::FIXED,
        AudioTempo::Follow => m::FOLLOW,
        AudioTempo::Stretch => m::STRETCH,
    }
}

/// How the file's own tempo reads in the inspector.
pub(crate) fn file_tempo_text(timing: Option<&FileTiming>, cx: &App) -> String {
    match timing {
        None => m::UNKNOWN.text(cx).to_owned(),
        Some(FileTiming::Constant(rate)) => format!("{} BPM", bpm_text(rate.bpm())),
        Some(FileTiming::Grid(_)) => m::VARIES.text(cx).to_owned(),
        Some(FileTiming::Recorded { .. }) => m::RECORDED.text(cx).to_owned(),
    }
}

/// A playback factor without trailing zeros.
pub(crate) fn speed_text(ppm: u32) -> String {
    let text = format!("{:.6}", f64::from(ppm) / 1_000_000.);
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn parse_speed(text: &str) -> Option<u32> {
    let value: f64 = text.trim().trim_end_matches('×').trim_end().parse().ok()?;
    (0.125..=8.)
        .contains(&value)
        .then(|| (value * 1_000_000.).round() as u32)
}

/// The three track modes as checked entries.
pub(crate) fn track_tempo_menu(
    mut menu: PopupMenu,
    view: &WeakEntity<FoilApp>,
    id: ChannelId,
    current: AudioTempo,
    disabled: bool,
    cx: &App,
) -> PopupMenu {
    for mode in [AudioTempo::Fixed, AudioTempo::Follow, AudioTempo::Stretch] {
        let view = view.clone();
        menu = menu.item(
            PopupMenuItem::new(mode_message(mode).text(cx))
                .checked(mode == current)
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    let view = view.clone();
                    // The menu gives the focus back first.
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |app, cx| app.set_track_tempo(id, mode, window, cx))
                            .ok();
                    });
                }),
        );
    }
    menu
}

fn affected_tracks(session: &Session, ids: impl Iterator<Item = ChannelId>) -> Vec<ChannelId> {
    let mut tracks: Vec<_> = ids.filter(|&id| session.channel(id).is_some()).collect();
    tracks.sort_unstable();
    tracks.dedup();
    tracks
}

fn track_list(session: &Session, tracks: &[ChannelId]) -> String {
    let names: Vec<_> = tracks
        .iter()
        .filter_map(|&id| session.channel(id).map(|channel| channel.name()))
        .collect();
    if names.is_empty() {
        "—".to_owned()
    } else {
        names.join(", ")
    }
}

impl FoilApp {
    pub(crate) fn timing_form_open(&self) -> bool {
        self.clip_edit
            .as_ref()
            .is_some_and(|editing| editing.timing.is_some())
    }

    pub(crate) fn timing_composing(&self, cx: &App) -> bool {
        self.clip_edit
            .as_ref()
            .and_then(|editing| editing.timing.as_ref())
            .is_some_and(|form| form.input.read(cx).is_composing())
    }

    /// The selected WAV clip, the only subject of the clip timing commands.
    pub(crate) fn timing_clip(&self) -> Option<&Clip> {
        self.selected_clip()
            .map(AsRef::as_ref)
            .filter(|clip| matches!(clip.material(), Material::Wav(_)))
    }

    fn timing_allowed(&mut self, cx: &mut Context<Self>) -> bool {
        !self.refuse_during_recording(cx)
            && !self.session.is_demo()
            && self.music_pointer_allowed(cx)
    }

    fn commit_timing(
        &mut self,
        change: TimingChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), EditError> {
        if !self.timing_allowed(cx) || self.window != window.window_handle() {
            return Err(EditError::Unavailable);
        }
        let edit = TimingEdit::new(&self.session, change)?;
        self.execute(Command::Timing(Box::new(edit)), window, cx);
        Ok(())
    }

    /// A menu or switch change; a refusal is reported in the window's error line.
    fn switch_timing(&mut self, change: TimingChange, window: &mut Window, cx: &mut Context<Self>) {
        if self.recording_busy() {
            self.refuse_during_recording(cx);
            return;
        }
        if let Err(error) = self.commit_timing(change, window, cx) {
            self.report_clip_error(error, cx);
        }
    }

    pub(crate) fn set_track_tempo(
        &mut self,
        id: ChannelId,
        mode: AudioTempo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.switch_timing(TimingChange::TrackMode(id, mode), window, cx);
    }

    pub(crate) fn toggle_stretch_new_tracks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let enabled = !self.session.stretch_new_tracks();
        self.switch_timing(TimingChange::StretchNewTracks(enabled), window, cx);
    }

    pub(crate) fn open_file_tempo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = self.timing_clip() else {
            return;
        };
        let (Material::Wav(id), Some(range)) = (clip.material(), clip.time_range()) else {
            return;
        };
        let Some(media) = self.session.media(*id) else {
            return;
        };
        let source = media.fingerprint();
        let map = self.session.tempo();
        let candidates = if media.file_timing().is_some() {
            Vec::new()
        } else {
            let name = source
                .path()
                .file_name()
                .map(|name| name.to_string_lossy())
                .unwrap_or_default();
            let Ok(length) = Time::from_frames(source.total_frames(), source.rate_hz()) else {
                return;
            };
            let Ok(pulse) = map.pulse_at(range.start) else {
                return;
            };
            tempo_candidates(&name, length.seconds(), map, pulse)
        };
        let initial = match media.file_timing() {
            Some(FileTiming::Constant(rate)) => bpm_text(rate.bpm()),
            _ => String::new(),
        };
        let target = Target::FileTempo {
            media: *id,
            candidates,
        };
        self.open_timing_form(target, initial, window, cx);
    }

    pub(crate) fn open_clip_speed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = self.timing_clip() else {
            return;
        };
        let Some(placement) = clip.placement() else {
            return;
        };
        let initial = speed_text(placement.speed_ppm());
        self.open_timing_form(Target::Speed(clip.id()), initial, window, cx);
    }

    fn open_timing_form(
        &mut self,
        target: Target,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.timing_allowed(cx) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.clone()));
        let subscription =
            cx.subscribe_in(&input, window, |app, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => app.apply_timing_form(window, cx),
                InputEvent::Change => {
                    if let Some(form) = app.timing_form_mut() {
                        form.problem = None;
                        cx.notify();
                    }
                }
                _ => {}
            });
        let restore = window.focused(cx);
        let form = TimingForm {
            window: window.window_handle(),
            stamp: (self.session.origin(), self.session.revision()),
            target,
            input: input.clone(),
            initial,
            problem: None,
            restore,
            trap: cx.focus_handle(),
            _subscription: subscription,
        };
        if let Some(editing) = &mut self.clip_edit {
            editing.timing = Some(form);
        }
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn timing_form_mut(&mut self) -> Option<&mut TimingForm> {
        self.clip_edit.as_mut()?.timing.as_mut()
    }

    fn take_timing_form(&mut self) -> Option<TimingForm> {
        self.clip_edit.as_mut()?.timing.take()
    }

    pub(crate) fn cancel_timing_form(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(form) = self.take_timing_form() else {
            return false;
        };
        RequestFocus(form.restore).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn apply_timing_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.timing_composing(cx) {
            return;
        }
        let Some(form) = self.timing_form_mut() else {
            return;
        };
        let text = form.input.read(cx).value();
        if *text == *form.initial && !form.initial.is_empty() {
            self.cancel_timing_form(window, cx);
            return;
        }
        let change = match &form.target {
            Target::FileTempo { media, .. } => parse_bpm(&text)
                .map(|rate| TimingChange::File(*media, Some(FileTiming::Constant(rate)))),
            Target::Speed(clip) => parse_speed(&text).map(|ppm| TimingChange::Speed(*clip, ppm)),
        };
        match change {
            Some(change) => self.submit_timing_form(change, window, cx),
            None => {
                form.problem = Some(Problem::Input);
                cx.notify();
            }
        }
    }

    fn clear_file_tempo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(TimingForm {
            target: Target::FileTempo { media, .. },
            ..
        }) = self.timing_form_mut()
        {
            let media = *media;
            self.submit_timing_form(TimingChange::File(media, None), window, cx);
        }
    }

    fn submit_timing_form(
        &mut self,
        change: TimingChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The song accepts no edit while an entry is open, so the entry is taken out first.
        let Some(mut form) = self.take_timing_form() else {
            return;
        };
        let result = if form.stamp != (self.session.origin(), self.session.revision()) {
            Err(EditError::StaleTiming)
        } else {
            self.commit_timing(change, window, cx)
        };
        match result {
            Ok(()) => RequestFocus(form.restore).restore(&self.focus, window, cx),
            Err(error) => {
                form.problem = Some(Problem::Edit(error));
                form.trap.focus(window, cx);
                if let Some(editing) = &mut self.clip_edit {
                    editing.timing = Some(form);
                }
            }
        }
        cx.notify();
    }

    /// Fills the entry with a suggestion; only Apply reaches the song.
    fn suggest_tempo(&mut self, bpm: f64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(form) = self.timing_form_mut() {
            form.problem = None;
            form.input
                .update(cx, |input, cx| input.set_value(bpm_text(bpm), window, cx));
            cx.notify();
        }
    }

    fn scale_tempo(&mut self, factor: f64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.timing_form_mut() else {
            return;
        };
        match parse_bpm(&form.input.read(cx).value()) {
            Some(rate) => self.suggest_tempo(rate.bpm() * factor, window, cx),
            None => {
                form.problem = Some(Problem::Input);
                cx.notify();
            }
        }
    }

    pub(crate) fn timing_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let form = self
            .clip_edit
            .as_ref()?
            .timing
            .as_ref()
            .filter(|form| form.window == window.window_handle())?;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let session = &self.session;
        let note = |id: &'static str, text: String| {
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .text_xs()
                .text_color(p.secondary)
                .child(text)
        };
        let (title, label) = match form.target {
            Target::FileTempo { .. } => (m::FILE_TEMPO, m::BPM),
            Target::Speed(_) => (m::SPEED, m::FACTOR),
        };
        let label = label.text(cx);
        let card = import_card(p)
            .w(unit(360.))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.text(cx)),
            )
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .w(unit(128.))
                            .flex_none()
                            .text_xs()
                            .text_color(p.secondary)
                            .child(label),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            text_input(&form.input, cx)
                                .id("timing-form-value")
                                .accessibility_id("timing-form-value")
                                .aria_label(label),
                        ),
                    ),
            );
        let card = match &form.target {
            Target::Speed(id) => {
                let name = session.clip(*id).map_or("", |clip| clip.name());
                card.child(note(
                    "timing-form-impact",
                    sentence!(locale, m::SPEED_IMPACT, clip = name),
                ))
            }
            Target::FileTempo { media, candidates } => {
                let timing = session.media(*media).and_then(|media| media.file_timing());
                // A take's own recording clock wins over the file's.
                let clips = session.clips().iter().filter(|clip| {
                    *clip.material() == Material::Wav(*media)
                        && clip
                            .placement()
                            .is_some_and(|placement| placement.take_timing().is_none())
                });
                let takes = session.takes().iter().filter(|take| {
                    take.media() == *media && take.placement().take_timing().is_none()
                });
                let tracks = affected_tracks(
                    session,
                    clips
                        .clone()
                        .map(|clip| clip.channel())
                        .chain(takes.clone().map(|take| take.track())),
                );
                let hidden = affected_tracks(session, session.frozen_tracks_using(*media));
                let suggestions = candidates.iter().enumerate().map(|(index, candidate)| {
                    let bpm = candidate.rate.bpm();
                    let text = bpm_text(bpm);
                    let label = match candidate.bars {
                        Some(bars) => {
                            sentence!(locale, m::FROM_LENGTH, bpm = text, bars = bars)
                        }
                        None => sentence!(locale, m::FROM_NAME, bpm = text),
                    };
                    button(("timing-form-candidate", index), label).on_click(
                        cx.listener(move |app, _, window, cx| app.suggest_tempo(bpm, window, cx)),
                    )
                });
                card.child(
                    row()
                        .gap_2()
                        .child(button("timing-form-half", m::HALF.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.scale_tempo(0.5, window, cx)),
                        ))
                        .child(button("timing-form-double", m::DOUBLE.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.scale_tempo(2., window, cx)),
                        )),
                )
                .when(!candidates.is_empty(), |card| {
                    card.child(
                        column()
                            .id("timing-form-candidates")
                            .max_h(unit(120.))
                            .overflow_y_scroll()
                            .items_start()
                            .children(suggestions),
                    )
                })
                .child(note(
                    "timing-form-impact",
                    sentence!(
                        locale,
                        m::IMPACT,
                        clips = clips.count(),
                        takes = takes.count(),
                        tracks = track_list(session, &tracks),
                    ),
                ))
                .when(!hidden.is_empty(), |card| {
                    card.child(note(
                        "timing-form-hidden",
                        sentence!(locale, m::HIDDEN, tracks = track_list(session, &hidden)),
                    ))
                })
                .when(
                    matches!(
                        timing,
                        Some(FileTiming::Grid(_) | FileTiming::Recorded { .. })
                    ),
                    |card| {
                        card.child(note(
                            "timing-form-variation",
                            m::REPLACES_VARIATION.text(cx).to_owned(),
                        ))
                    },
                )
                .when(timing.is_some(), |card| {
                    card.child(row().child(
                        button("timing-form-clear", m::CLEAR.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.clear_file_tempo(window, cx)),
                        ),
                    ))
                })
            }
        };
        let error = form.problem.as_ref().map(|problem| match problem {
            Problem::Input => match form.target {
                Target::FileTempo { .. } => m::INVALID_BPM.text(cx).to_owned(),
                Target::Speed(_) => m::INVALID_SPEED.text(cx).to_owned(),
            },
            Problem::Edit(error) => edit_error(locale, error),
        });
        let card = card
            .when_some(error, |card, error| {
                card.child(
                    div()
                        .id("timing-form-error")
                        .test_support()
                        .text_xs()
                        .text_color(p.danger)
                        .role(Role::Alert)
                        .aria_label(error.clone())
                        .child(error),
                )
            })
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .child(
                        button("timing-form-cancel", m::CANCEL.text(cx)).on_click(cx.listener(
                            |app, _, window, cx| {
                                app.cancel_timing_form(window, cx);
                            },
                        )),
                    )
                    .child(
                        button("timing-form-apply", m::APPLY.text(cx))
                            .primary()
                            .disabled(self.recording_busy())
                            .on_click(
                                cx.listener(|app, _, window, cx| app.apply_timing_form(window, cx)),
                            ),
                    ),
            )
            .key_context("FoilAdjustmentEntry")
            .on_action(cx.listener(|app, _: &CancelValue, window, cx| {
                if app.timing_composing(cx) {
                    window.dispatch_action(Box::new(InputEscape), cx);
                } else {
                    app.cancel_timing_form(window, cx);
                }
                cx.stop_propagation();
            }))
            .focus_trap("timing-form-trap", &form.trap);
        Some(
            import_backdrop(p)
                .id("timing-form")
                .test_support()
                .child(card)
                .into_any_element(),
        )
    }
}
