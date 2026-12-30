//! Track tempo modes and the file tempo, playback speed and fit of WAV clips.

use std::ops::Range;

use foil_project::{
    session::{
        ChannelId, Clip, ClipId, Command, EditError, Material, MediaId, Session,
        timing::{AudioAnchor, AudioTempo, FileTiming, TimingChange, TimingEdit},
    },
    time::{TempoMap, Time},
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
    messages::{
        Locale, Message, audio_timing as m,
        clip_edit::{edit_error, time_bounds},
        sentence,
    },
    theme::{Palette, palette, unit},
    timeline::globals::{bpm_text, parse_bpm, parse_position, position_text},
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
    /// The form's input is the start position, `end` the end position.
    Fit {
        clip: ClipId,
        define_file: bool,
        /// The exact range behind the initial texts.
        range: Range<Time>,
        end: Entity<InputState>,
        end_initial: String,
        preview: Result<(Range<Time>, FitValue), Problem>,
        _end_subscription: Subscription,
    },
}

#[derive(Clone)]
enum Problem {
    Input,
    NeedsStretch,
    Edit(EditError),
}

/// What fitting a clip to a range changes.
#[derive(Clone, Copy)]
pub(crate) enum FitValue {
    /// The clip's own speed, in ppm.
    Speed(u32),
    /// The constant tempo of the whole file.
    FileTempo(f64),
}

pub(crate) enum FitRefusal {
    NeedsStretch,
    Edit(EditError),
}

/// A fit checked against the whole song but not applied.
pub(crate) struct Fit {
    /// Where the clip is heard afterwards.
    pub(crate) range: Range<Time>,
    pub(crate) value: FitValue,
    pub(crate) edit: TimingEdit,
}

pub(crate) fn prepare_fit(
    session: &Session,
    clip: ClipId,
    range: Range<Time>,
    define_file: bool,
) -> Result<Fit, FitRefusal> {
    let missing = FitRefusal::Edit(EditError::ClipBounds);
    let Some(current) = session.clip(clip) else {
        return Err(missing);
    };
    if define_file
        && session
            .channel(current.channel())
            .is_none_or(|track| track.tempo_mode() != AudioTempo::Stretch)
    {
        return Err(FitRefusal::NeedsStretch);
    }
    let edit = TimingEdit::new(
        session,
        TimingChange::FitClip {
            clip,
            range,
            define_file,
        },
    )
    .map_err(FitRefusal::Edit)?;
    let song = edit.song();
    let Some(fitted) = song.clips().iter().find(|other| other.id() == clip) else {
        return Err(missing);
    };
    let value = if define_file {
        let timing = match fitted.material() {
            Material::Wav(id) => song
                .media_sources()
                .iter()
                .find(|media| media.id() == *id)
                .and_then(|media| media.file_timing()),
            _ => None,
        };
        match timing {
            Some(FileTiming::Constant(rate)) => Some(FitValue::FileTempo(rate.bpm())),
            _ => None,
        }
    } else {
        fitted
            .placement()
            .map(|placement| FitValue::Speed(placement.speed_ppm()))
    };
    match (fitted.time_range(), value) {
        (Some(range), Some(value)) => Ok(Fit { range, value, edit }),
        _ => Err(missing),
    }
}

/// The resulting range with the speed or file tempo it takes.
pub(crate) fn fit_text(
    locale: Locale,
    tempo: &TempoMap,
    range: &Range<Time>,
    value: FitValue,
) -> String {
    let range = time_bounds(range, tempo);
    match value {
        FitValue::Speed(ppm) => {
            sentence!(locale, m::FIT_SPEED, range = range, speed = speed_text(ppm))
        }
        FitValue::FileTempo(bpm) => {
            sentence!(locale, m::FIT_TEMPO, range = range, bpm = bpm_text(bpm))
        }
    }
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

/// Clips and takes that follow the file's own tempo, and the tracks they are on.
pub(crate) fn file_impact(session: &Session, media: MediaId, locale: Locale) -> String {
    let follows_file = |anchor: &AudioAnchor| !matches!(anchor, AudioAnchor::Pinned { .. });
    let clips = session.clips().iter().filter(|clip| {
        *clip.material() == Material::Wav(media)
            && clip
                .placement()
                .is_some_and(|placement| follows_file(placement.anchor()))
    });
    let takes = session
        .takes()
        .iter()
        .filter(|take| take.media() == media && follows_file(take.placement().anchor()));
    let tracks = affected_tracks(
        session,
        clips
            .clone()
            .map(|clip| clip.channel())
            .chain(takes.clone().map(|take| take.track())),
    );
    sentence!(
        locale,
        m::IMPACT,
        clips = clips.count(),
        takes = takes.count(),
        tracks = track_list(session, &tracks),
    )
}

fn note(id: &'static str, text: String, p: Palette) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .text_xs()
        .text_color(p.secondary)
        .child(text)
}

/// What replacing the file's tempo reaches.
fn file_notes(card: Div, session: &Session, media: MediaId, cx: &App) -> Div {
    let p = palette(cx);
    let locale = Locale::get(cx);
    let timing = session.media(media).and_then(|media| media.file_timing());
    let hidden = affected_tracks(session, session.frozen_tracks_using(media));
    card.child(note(
        "timing-form-impact",
        file_impact(session, media, locale),
        p,
    ))
    .when(!hidden.is_empty(), |card| {
        card.child(note(
            "timing-form-hidden",
            sentence!(locale, m::HIDDEN, tracks = track_list(session, &hidden)),
            p,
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
                p,
            ))
        },
    )
}

fn labeled_input(
    id: &'static str,
    label: &'static str,
    input: &Entity<InputState>,
    p: Palette,
    cx: &App,
) -> Div {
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
                text_input(input, cx)
                    .id(id)
                    .accessibility_id(id)
                    .aria_label(label),
            ),
        )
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
            .is_some_and(|form| {
                form.input.read(cx).is_composing()
                    || matches!(&form.target, Target::Fit { end, .. } if end.read(cx).is_composing())
            })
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
        let Some(placement) = clip.placement() else {
            return;
        };
        let timing = placement.effective_timing(media.file_timing());
        let candidates = if timing.is_some() {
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
        let initial = match timing {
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

    /// The numeric entry of a clip fit, also the confirmation of a file tempo drawn by hand.
    /// `range` defaults to where the clip is now.
    pub(crate) fn open_clip_fit(
        &mut self,
        define_file: bool,
        range: Option<Range<Time>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(clip) = self.timing_clip() else {
            return;
        };
        let id = clip.id();
        let Some(range) = range.or_else(|| clip.time_range()) else {
            return;
        };
        let map = self.session.tempo();
        let (Ok(start), Ok(end)) = (map.pulse_at(range.start), map.pulse_at(range.end)) else {
            return;
        };
        let (initial, end_initial) = (position_text(map, start), position_text(map, end));
        let (end, end_subscription) = self.timing_input(&end_initial, window, cx);
        let target = Target::Fit {
            clip: id,
            define_file,
            range,
            end: end.clone(),
            end_initial,
            preview: Err(Problem::Input),
            _end_subscription: end_subscription,
        };
        self.open_timing_form(target, initial, window, cx);
        if self.timing_form_open() {
            self.refresh_fit(cx);
            // The dragged side is usually the end.
            end.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
    }

    fn timing_input(
        &mut self,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Subscription) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial.to_owned()));
        let subscription =
            cx.subscribe_in(&input, window, |app, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => app.apply_timing_form(window, cx),
                InputEvent::Change => {
                    if let Some(form) = app.timing_form_mut() {
                        form.problem = None;
                        app.refresh_fit(cx);
                        cx.notify();
                    }
                }
                _ => {}
            });
        (input, subscription)
    }

    /// The clip and range the fit entry asks for.
    fn fit_entry(&self, cx: &App) -> Option<(ClipId, Option<Range<Time>>, bool)> {
        let form = self.clip_edit.as_ref()?.timing.as_ref()?;
        let Target::Fit {
            clip,
            define_file,
            range,
            end,
            end_initial,
            ..
        } = &form.target
        else {
            return None;
        };
        let map = self.session.tempo();
        let read = |input: &Entity<InputState>, initial: &str, exact: Time| {
            let text = input.read(cx).value();
            if *text == *initial {
                Some(exact)
            } else {
                map.time_at_pulse(parse_position(map, &text)?).ok()
            }
        };
        let entered = read(&form.input, &form.initial, range.start)
            .zip(read(end, end_initial, range.end))
            .map(|(start, end)| start..end)
            .filter(|range| !range.is_empty());
        Some((*clip, entered, *define_file))
    }

    fn refresh_fit(&mut self, cx: &mut Context<Self>) {
        let Some((clip, range, define_file)) = self.fit_entry(cx) else {
            return;
        };
        let result = match range {
            None => Err(Problem::Input),
            Some(range) => match prepare_fit(&self.session, clip, range, define_file) {
                Ok(fit) => Ok((fit.range, fit.value)),
                Err(FitRefusal::NeedsStretch) => Err(Problem::NeedsStretch),
                Err(FitRefusal::Edit(error)) => Err(Problem::Edit(error)),
            },
        };
        if let Some(TimingForm {
            target: Target::Fit { preview, .. },
            ..
        }) = self.timing_form_mut()
        {
            *preview = result;
        }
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
        let (input, subscription) = self.timing_input(&initial, window, cx);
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
        let fit = self.fit_entry(cx);
        let Some(form) = self.timing_form_mut() else {
            return;
        };
        let text = form.input.read(cx).value();
        let unchanged = *text == *form.initial && !form.initial.is_empty();
        let change = match &form.target {
            Target::FileTempo { .. } | Target::Speed(_) if unchanged => {
                self.cancel_timing_form(window, cx);
                return;
            }
            Target::FileTempo { media, .. } => parse_bpm(&text)
                .map(|rate| TimingChange::File(*media, Some(FileTiming::Constant(rate))))
                .ok_or(Problem::Input),
            Target::Speed(clip) => parse_speed(&text)
                .map(|ppm| TimingChange::Speed(*clip, ppm))
                .ok_or(Problem::Input),
            Target::Fit { preview, .. } => match (preview, fit) {
                (Err(problem), _) => Err(problem.clone()),
                (Ok(_), Some((clip, Some(range), define_file))) => Ok(TimingChange::FitClip {
                    clip,
                    range,
                    define_file,
                }),
                _ => Err(Problem::Input),
            },
        };
        match change {
            Ok(change) => self.submit_timing_form(change, window, cx),
            Err(problem) => {
                form.problem = Some(problem);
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
        let (title, label) = match form.target {
            Target::FileTempo { .. } => (m::FILE_TEMPO, m::BPM),
            Target::Speed(_) => (m::SPEED, m::FACTOR),
            Target::Fit {
                define_file: false, ..
            } => (m::FIT_CLIP, m::START),
            Target::Fit {
                define_file: true, ..
            } => (m::DEFINE_TEMPO, m::START),
        };
        let id = match form.target {
            Target::Fit { .. } => "timing-form-start",
            _ => "timing-form-value",
        };
        let card = import_card(p)
            .w(unit(360.))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.text(cx)),
            )
            .child(labeled_input(id, label.text(cx), &form.input, p, cx));
        let card = match &form.target {
            Target::Speed(id) => {
                let name = session.clip(*id).map_or("", |clip| clip.name());
                card.child(note(
                    "timing-form-impact",
                    sentence!(locale, m::SPEED_IMPACT, clip = name),
                    p,
                ))
            }
            Target::Fit {
                clip,
                define_file,
                end,
                preview,
                ..
            } => {
                let clip = session.clip(*clip);
                let card = card
                    .child(labeled_input(
                        "timing-form-end",
                        m::END.text(cx),
                        end,
                        p,
                        cx,
                    ))
                    .when_some(preview.as_ref().ok(), |card, (range, value)| {
                        card.child(note(
                            "timing-form-result",
                            fit_text(locale, session.tempo(), range, *value),
                            p,
                        ))
                    });
                match clip.map(|clip| (clip, clip.material())) {
                    Some((_, Material::Wav(media))) if *define_file => {
                        file_notes(card, session, *media, cx)
                    }
                    Some((clip, _)) => card.child(note(
                        "timing-form-impact",
                        sentence!(locale, m::SPEED_IMPACT, clip = clip.name()),
                        p,
                    )),
                    None => card,
                }
            }
            Target::FileTempo { media, candidates } => {
                let timing = session.media(*media).and_then(|media| media.file_timing());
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
                let card = card
                    .child(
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
                    });
                file_notes(card, session, *media, cx).when(timing.is_some(), |card| {
                    card.child(row().child(
                        button("timing-form-clear", m::CLEAR.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.clear_file_tempo(window, cx)),
                        ),
                    ))
                })
            }
        };
        // A fit that cannot be applied says why while it is typed.
        let refused = match &form.target {
            Target::Fit { preview, .. } => preview.as_ref().err(),
            _ => None,
        };
        let error = form
            .problem
            .as_ref()
            .or(refused)
            .map(|problem| match problem {
                Problem::Input => match form.target {
                    Target::FileTempo { .. } => m::INVALID_BPM.text(cx).to_owned(),
                    Target::Speed(_) => m::INVALID_SPEED.text(cx).to_owned(),
                    Target::Fit { .. } => m::INVALID_RANGE.text(cx).to_owned(),
                },
                Problem::NeedsStretch => m::NEEDS_STRETCH.text(cx).to_owned(),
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
