use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        button::ButtonVariants as _,
        input::{InputEvent, InputState},
    },
    prelude::*,
};

use super::*;
use crate::{
    arrange::{button, column, row, text_input},
    import::{import_backdrop, import_card},
    messages::Message,
    theme::{MONO, palette, unit},
};

const FIELD_IDS: [&str; 4] = [
    "midi-number-0",
    "midi-number-1",
    "midi-number-2",
    "midi-number-3",
];

#[derive(Clone, Copy)]
enum Target {
    Clip(ChannelId),
    Event(Event),
    InsertCc,
    Strength,
    DefaultVelocity,
}

impl Target {
    fn labels(self) -> &'static [Message] {
        match self {
            Self::Clip(_) => &[m::MIDI_START, m::MIDI_BARS],
            Self::Event(Event::Note(_)) => {
                &[m::MIDI_PITCH, m::MIDI_START, m::MIDI_LENGTH, m::VELOCITY]
            }
            Self::Event(Event::Cc(_)) | Self::InsertCc => {
                &[m::MIDI_CC_NUMBER, m::MIDI_START, m::MIDI_CC_VALUE]
            }
            Self::Strength => &[m::QUANTIZE_STRENGTH],
            Self::DefaultVelocity => &[m::DEFAULT_VELOCITY],
        }
    }

    fn title(self) -> Message {
        match self {
            Self::Clip(_) => m::CREATE_CLIP,
            Self::Event(_) => m::EDIT_EVENT,
            Self::InsertCc => m::ADD_CC,
            Self::Strength => m::QUANTIZE_STRENGTH,
            Self::DefaultVelocity => m::DEFAULT_VELOCITY,
        }
    }
}

struct Entry {
    target: Target,
    revision: u64,
    clip: Option<ClipId>,
    invalid: bool,
    restore: FocusHandle,
}

pub(super) struct PianoForm {
    fields: [Entity<InputState>; 4],
    trap: FocusHandle,
    entry: Option<Entry>,
    _subscriptions: [Subscription; 4],
}

impl PianoForm {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let fields = std::array::from_fn(|_| cx.new(|cx| InputState::new(window, cx)));
        let subscriptions = fields.each_ref().map(|input| {
            cx.subscribe_in(input, window, |app, _, event, window, cx| match event {
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => app.confirm_piano_form(window, cx),
                InputEvent::Change => {
                    if let Some(entry) = &mut app.piano.form.entry
                        && std::mem::take(&mut entry.invalid)
                    {
                        cx.notify();
                    }
                }
                _ => (),
            })
        });
        Self {
            fields,
            trap: cx.focus_handle(),
            entry: None,
            _subscriptions: subscriptions,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.entry.is_some()
    }

    pub(super) fn composing(&self, cx: &App) -> bool {
        self.is_open()
            && self
                .fields
                .iter()
                .any(|input| input.read(cx).is_composing())
    }
}

impl FoilApp {
    pub(crate) fn open_new_midi_clip(
        &mut self,
        track: ChannelId,
        beat: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_midi_creation()
            || self.composing(cx)
            || !self
                .session
                .channel(track)
                .is_some_and(Channel::is_instrument)
        {
            return;
        }
        self.open_piano_form(
            Target::Clip(track),
            &[self.cursor_pulse(beat), DEFAULT_BARS],
            window,
            cx,
        );
    }

    pub(super) fn open_piano_event(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = self.piano_clip() else {
            return;
        };
        let Some(pulses) = clip.pulse_range() else {
            return;
        };
        let Some(event) = self
            .piano
            .active
            .and_then(|id| events(phrase(clip)?).find(|event| event.id() == id))
        else {
            return;
        };
        match event {
            Event::Note(note) => self.open_piano_form(
                Target::Event(event),
                &[
                    u64::from(note.pitch),
                    pulses.start + note.start_pulse,
                    note.duration_pulses,
                    u64::from(note.velocity),
                ],
                window,
                cx,
            ),
            Event::Cc(cc) => self.open_piano_form(
                Target::Event(event),
                &[
                    u64::from(cc.controller),
                    pulses.start + cc.pulse,
                    u64::from(cc.value),
                ],
                window,
                cx,
            ),
        }
    }

    pub(super) fn open_piano_strength(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_piano_form(
            Target::Strength,
            &[u64::from(self.piano.strength)],
            window,
            cx,
        );
    }

    pub(super) fn open_default_velocity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_piano_form(
            Target::DefaultVelocity,
            &[u64::from(self.piano.default_velocity)],
            window,
            cx,
        );
    }

    pub(super) fn open_insert_cc(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pulses) = self.piano_clip().and_then(|clip| clip.pulse_range()) else {
            return;
        };
        let controller = if self.piano.lane == Lane::Modulation {
            MODULATION_CC
        } else {
            64
        };
        self.open_piano_form(
            Target::InsertCc,
            &[
                u64::from(controller),
                pulses.start + self.piano.cursor.pulse,
                127,
            ],
            window,
            cx,
        );
    }

    fn open_piano_form(
        &mut self,
        target: Target,
        values: &[u64],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.music_pointer_allowed(cx) || self.piano.form_open() {
            return;
        }
        self.cancel_piano_gesture(cx);
        self.error = None;
        let entry = Entry {
            target,
            revision: self.session.revision(),
            clip: self.piano.clip,
            invalid: false,
            restore: window.focused(cx).unwrap_or_else(|| self.focus.clone()),
        };
        for (field, value) in self.piano.form.fields.iter().zip(values) {
            field.update(cx, |input, cx| {
                input.set_value(value.to_string(), window, cx)
            });
        }
        self.piano.form.entry = Some(entry);
        self.piano.form.fields[0].focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn close_piano_form(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.piano.form.entry.take() else {
            return false;
        };
        entry.restore.focus(window, cx);
        cx.notify();
        true
    }

    fn confirm_piano_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.piano.composing(cx) {
            return;
        }
        let Some(mut entry) = self.piano.form.entry.take() else {
            return;
        };
        if entry.revision != self.session.revision() || entry.clip != self.piano.clip {
            entry.restore.focus(window, cx);
            self.piano_error(EditError::StaleMidiEdit, cx);
            return;
        }
        self.error = None;
        let count = entry.target.labels().len();
        let mut values = [0; 4];
        let valid =
            self.piano.form.fields[..count]
                .iter()
                .zip(&mut values)
                .all(|(field, value)| {
                    field
                        .read(cx)
                        .value()
                        .trim()
                        .parse::<u64>()
                        .is_ok_and(|parsed| {
                            *value = parsed;
                            true
                        })
                });
        if !valid {
            entry.invalid = true;
            self.piano.form.entry = Some(entry);
            cx.notify();
            return;
        }
        let [first, second, third, fourth] = values;
        let relative = |absolute: u64| -> Result<u64, EditError> {
            let start = self
                .piano_clip()
                .and_then(|clip| clip.pulse_range())
                .ok_or(EditError::InvalidMidi)?
                .start;
            absolute.checked_sub(start).ok_or(EditError::ClipBounds)
        };
        let seven_bit = |value: u64, min| {
            u8::try_from(value)
                .ok()
                .filter(|value| (min..=127).contains(value))
                .ok_or(EditError::InvalidMidi)
        };
        let completed = match entry.target {
            Target::Clip(track) => bars_length(self.session.tempo(), first, second)
                .filter(|&length| length != 0)
                .is_some_and(|length| {
                    self.create_midi_clip(
                        MidiOp::AddClip {
                            track,
                            clip: MidiClipInput::new(
                                m::MIDI_CLIP.text(cx),
                                first,
                                length,
                                vec![],
                                vec![],
                            ),
                        },
                        window,
                        cx,
                    )
                }),
            Target::Strength => u8::try_from(first)
                .ok()
                .filter(|&strength| strength <= 100)
                .is_some_and(|strength| {
                    self.piano.strength = strength;
                    true
                }),
            Target::DefaultVelocity => seven_bit(first, 1).is_ok_and(|velocity| {
                self.piano.default_velocity = velocity;
                true
            }),
            target => {
                let change = (|| match target {
                    Target::Event(Event::Note(note)) => Ok(MidiChange::UpdateNote(
                        note.id,
                        NoteInput::new(
                            note.channel,
                            seven_bit(first, 0)?,
                            relative(second)?,
                            third,
                            seven_bit(fourth, 1)?,
                        ),
                    )),
                    Target::Event(Event::Cc(cc)) => Ok(MidiChange::UpdateCc(
                        cc.id,
                        CcInput::new(
                            cc.channel,
                            seven_bit(first, 0)?,
                            relative(second)?,
                            seven_bit(third, 0)?,
                        ),
                    )),
                    Target::InsertCc => Ok(MidiChange::InsertCc(CcInput::new(
                        0,
                        seven_bit(first, 0)?,
                        relative(second)?,
                        seven_bit(third, 0)?,
                    ))),
                    Target::Clip(_) | Target::Strength | Target::DefaultVelocity => unreachable!(),
                })();
                let note_geometry_may_change = match (target, &change) {
                    (Target::Event(Event::Note(note)), Ok(MidiChange::UpdateNote(_, input))) => {
                        (note.pitch, note.start_pulse, note.duration_pulses)
                            != (input.pitch, input.start_pulse, input.duration_pulses)
                    }
                    _ => false,
                };
                let applied = self.apply_piano_changes(
                    change.map(|change| vec![change]),
                    note_geometry_may_change,
                    window,
                    cx,
                );
                if applied && let Target::Event(Event::Cc(mut cc)) = target {
                    cc.controller = first as u8;
                    self.piano.lane.reveal_cc(cc);
                }
                applied
            }
        };
        if completed {
            if !matches!(entry.target, Target::Clip(_)) || self.transport.playing {
                entry.restore.focus(window, cx);
            }
        } else {
            entry.invalid = true;
            self.piano.form.entry = Some(entry);
        }
        cx.notify();
    }

    pub(crate) fn piano_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entry = self.piano.form.entry.as_ref()?;
        let p = palette(cx);
        let title = entry.target.title().text(cx);
        let feedback = if matches!(entry.target, Target::DefaultVelocity) {
            m::DEFAULT_VELOCITY_HELP.text(cx).into()
        } else if entry.invalid {
            self.error.as_ref().map_or_else(
                || m::INVALID_MIDI_FIELDS.text(cx).into(),
                |error| error.render(cx),
            )
        } else {
            m::CLIP_POSITION_HELP.text(cx).into()
        };
        Some(
            import_backdrop(p)
                .id("midi-numeric-dialog")
                .test_support()
                .role(Role::Dialog)
                .aria_label(title)
                .child(
                    import_card(p)
                        .w(unit(360.))
                        .focus_trap("midi-numeric-focus", &self.piano.form.trap)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .children(
                            entry
                                .target
                                .labels()
                                .iter()
                                .zip(&self.piano.form.fields)
                                .zip(FIELD_IDS)
                                .map(|((&label, input), id)| {
                                    column()
                                        .gap_1()
                                        .child(div().text_color(p.secondary).child(label.text(cx)))
                                        .child(
                                            text_input(input, cx)
                                                .id(id)
                                                .accessibility_id(id)
                                                .aria_label(label.text(cx))
                                                .font_family(MONO),
                                        )
                                }),
                        )
                        .child(
                            div()
                                .id("midi-numeric-feedback")
                                .text_color(p.secondary)
                                .when(entry.invalid, |d| d.role(Role::Alert))
                                .child(feedback),
                        )
                        .child(
                            row()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button(
                                        "midi-numeric-cancel",
                                        messages::adjustment::CANCEL.text(cx),
                                    )
                                    .on_click(cx.listener(
                                        |app, _, window, cx| {
                                            app.close_piano_form(window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        "midi-numeric-confirm",
                                        if matches!(entry.target, Target::Clip(_)) {
                                            m::CREATE_CLIP.text(cx)
                                        } else {
                                            messages::adjustment::CONFIRM.text(cx)
                                        },
                                    )
                                    .primary()
                                    .on_click(cx.listener(
                                        |app, _, window, cx| app.confirm_piano_form(window, cx),
                                    )),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}
