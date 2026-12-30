//! Asks which bars to bring from the compared version and where they land.

use foil_project::{
    session::{
        ChannelId, Session,
        editing::Selection,
        versions::{Passage, PassageError, PassagePlacement, RestoreSource, SongSnapshot},
    },
    time::TempoMap,
};
use gpui_kit::component::input::{InputEvent, InputState};

use super::{music_copy as copy, versions::DialogKind, *};
use crate::messages::{Locale, Notice, history as h};

const FIELDS: [(&str, messages::Message); 3] = [
    ("passage-from", copy::FROM_BAR),
    ("passage-through", copy::THROUGH_BAR),
    ("passage-at", copy::PLACE_AT_BAR),
];

pub(super) struct PassageForm {
    source: RestoreSource,
    label: SharedString,
    song: SongSnapshot,
    tracks: Vec<PassageTrack>,
    /// First bar, last bar and destination. An empty destination keeps the first bar.
    fields: [Entity<InputState>; 3],
    automation: bool,
    fit_audio: bool,
    _events: [Subscription; 3],
}

struct PassageTrack {
    id: ChannelId,
    name: SharedString,
    audio: bool,
    picked: bool,
}

impl PassageForm {
    pub(super) fn is_composing(&self, cx: &App) -> bool {
        self.fields
            .iter()
            .any(|field| field.read(cx).is_composing())
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut Context<FoilApp>) {
        self.fields[0].update(cx, |field, cx| field.focus(window, cx));
    }

    fn placed(&self, session: &Session, cx: &App) -> Result<(Passage, PassagePlacement), Notice> {
        let [from, through, at] = self
            .fields
            .each_ref()
            .map(|field| field.read(cx).value().trim().to_owned());
        let bar = |text: &str| {
            text.parse::<u64>()
                .ok()
                .filter(|&bar| bar >= 1)
                .ok_or(copy::INVALID_BAR)
        };
        let first = bar(&from)?;
        let last = bar(&through)?;
        let at = if at.is_empty() { first } else { bar(&at)? };
        if last < first {
            return Err(copy::REVERSED_BARS.into());
        }
        let outside = || h::version_error(PassageError::Position.into());
        // Each version counts bars with its own time signatures.
        let start = |tempo: &TempoMap, bar| tempo.bar_start(bar).map_err(|_| outside());
        let source = self.song.tempo();
        let end = last.checked_add(1).ok_or_else(outside)?;
        let passage = Passage::new(
            session,
            self.source,
            self.tracks
                .iter()
                .filter(|track| track.picked)
                .map(|track| track.id)
                .collect(),
            start(source, first)?..start(source, end)?,
            start(session.tempo(), at)?,
        )
        .with_automation(self.automation)
        .with_fit_audio(self.fit_audio);
        let placement = passage
            .placement(self.song.tempo(), session.tempo())
            .map_err(|error| h::version_error(error.into()))?;
        Ok((passage, placement))
    }

    /// The edit to apply, or what the user still has to correct.
    pub(super) fn passage(&self, session: &Session, cx: &App) -> Result<Passage, Notice> {
        let (passage, _) = self.placed(session, cx)?;
        if self.tracks.iter().any(|track| track.picked) {
            Ok(passage)
        } else {
            Err(copy::NO_TRACKS.into())
        }
    }
}

impl FoilApp {
    pub(super) fn request_passage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.passage_form(window, cx) else {
            return;
        };
        let focus = self.comparison.versions.passage_focus.clone();
        self.open_version_dialog(DialogKind::Passage(Box::new(form)), focus, window, cx);
    }

    fn passage_form(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<PassageForm> {
        let music = self.comparison.music.as_ref()?;
        let source = music.restore_source()?;
        let song = music.songs()[0].clone();
        let selection = self
            .clip_edit
            .as_ref()
            .and_then(|edit| edit.selection.as_ref());
        let selected: Vec<_> = match selection {
            Some(Selection::Range { tracks, .. }) => tracks.clone(),
            Some(Selection::Clips(clips)) => clips
                .iter()
                .filter_map(|&id| self.session.clip(id))
                .map(|clip| clip.channel())
                .collect(),
            None => Vec::new(),
        };
        let tracks = self
            .session
            .channels()
            .iter()
            .filter(|channel| matches!(channel.id(), ChannelId::Track(_)))
            .filter(|channel| {
                song.channels().iter().any(|other| {
                    other.id() == channel.id() && other.is_instrument() == channel.is_instrument()
                })
            })
            .map(|channel| PassageTrack {
                id: channel.id(),
                name: channel.name().to_owned().into(),
                audio: channel.is_audio_track(),
                picked: selected.contains(&channel.id()),
            })
            .collect();
        let tempo = self.session.tempo();
        let pulse = |time| tempo.pulse_at(time).unwrap_or_default();
        let pulses = match selection {
            Some(Selection::Range { time, .. }) => Some(time.clone()),
            _ => self.audio_loop(),
        }
        .map_or_else(
            || {
                let cursor = tempo.time_at(self.transport.beat).map_or(0, pulse);
                cursor..cursor
            },
            |time| pulse(time.start)..pulse(time.end),
        );
        let first = tempo.position(pulses.start).bar();
        let last = tempo
            .position(pulses.end.saturating_sub(1))
            .bar()
            .max(first);
        let values = [first.to_string(), last.to_string(), String::new()];
        let fields = values.map(|value| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(copy::SAME_BAR.text(cx))
            })
        });
        let events = fields.each_ref().map(|field| {
            cx.subscribe_in(field, window, |app, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => app.submit_version_dialog(window, cx),
                InputEvent::Change => app.change_passage(cx, |_| ()),
                _ => (),
            })
        });
        Some(PassageForm {
            source,
            label: music.source_label(),
            song,
            tracks,
            fields,
            automation: false,
            fit_audio: false,
            _events: events,
        })
    }

    fn change_passage(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut PassageForm)) {
        if let Some(DialogKind::Passage(form)) = self.comparison.versions.edit_dialog() {
            change(form);
            cx.notify();
        }
    }

    pub(super) fn passage_dialog(
        &self,
        form: &PassageForm,
        pending: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let mut picked = form.tracks.iter().filter(|track| track.picked).peekable();
        let none = picked.peek().is_none();
        let audio = picked.any(|track| track.audio);
        let summary = match form.placed(&self.session, cx) {
            Ok((passage, placement)) => {
                let mut lines = copy::placement(locale, &form.song, &self.session, &placement);
                lines.extend(
                    passage
                        .left_out(&form.song, &self.session)
                        .iter()
                        .map(|curve| {
                            let track = self.session.channel(curve.track);
                            copy::passage_left_out(
                                locale,
                                track.map_or("", |track| track.name()),
                                &curve.device,
                                &curve.parameter,
                            )
                        }),
                );
                if none {
                    lines.push(copy::NO_TRACKS.text(cx).into());
                } else if audio && form.fit_audio {
                    lines.push(copy::audio_fits(locale, self.session.tempo(), &placement));
                } else if audio {
                    lines.extend(copy::audio_end(locale, self.session.tempo(), &placement));
                }
                lines
            }
            Err(error) => vec![error.render(cx).to_string()],
        };
        let tracks = form.tracks.iter().enumerate().map(|(ix, track)| {
            Checkbox::new(("passage-track", ix))
                .label(track.name.clone())
                .checked(track.picked)
                .disabled(pending)
                .on_click(cx.listener(move |app, picked: &bool, _, cx| {
                    let picked = *picked;
                    app.change_passage(cx, |form| form.tracks[ix].picked = picked);
                }))
        });
        column()
            .gap_2()
            .child(copy::passage_scope(
                locale,
                &form.label,
                self.session.versions().current().name(),
            ))
            .child(
                row()
                    .gap_2()
                    .children(
                        FIELDS
                            .into_iter()
                            .zip(&form.fields)
                            .map(|((id, label), field)| {
                                column()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(label.text(cx))
                                    .child(
                                        text_input(field, cx)
                                            .id(id)
                                            .accessibility_id(id)
                                            .aria_label(label.text(cx))
                                            .disabled(pending),
                                    )
                            }),
                    ),
            )
            .child(heading(copy::PASSAGE_TRACKS.text(cx)))
            .child(if form.tracks.is_empty() {
                muted(copy::NO_SHARED_TRACKS.text(cx), p).into_any_element()
            } else {
                // Padding keeps the focus ring inside the clipped scroll area.
                column()
                    .p_1()
                    .gap_1()
                    .max_h_24()
                    .overflow_y_scrollbar()
                    .children(tracks)
                    .into_any_element()
            })
            .when(audio, |dialog| {
                dialog.child(
                    Checkbox::new("passage-fit-audio")
                        .label(copy::FIT_AUDIO.text(cx))
                        .checked(form.fit_audio)
                        .disabled(pending)
                        .on_click(cx.listener(|app, checked: &bool, _, cx| {
                            let checked = *checked;
                            app.change_passage(cx, |form| form.fit_audio = checked);
                        })),
                )
            })
            .child(
                Checkbox::new("passage-automation")
                    .label(copy::PASSAGE_AUTOMATION.text(cx))
                    .checked(form.automation)
                    .disabled(pending)
                    .on_click(cx.listener(|app, checked: &bool, _, cx| {
                        let checked = *checked;
                        app.change_passage(cx, |form| form.automation = checked);
                    })),
            )
            .child(
                div()
                    .id("passage-placement")
                    .role(Role::Label)
                    .test_support()
                    .aria_label(summary.join("\n"))
                    .child(column().text_color(p.secondary).children(summary)),
            )
    }
}
