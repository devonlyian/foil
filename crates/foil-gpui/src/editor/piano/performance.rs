use foil_audio::{MidiInputSource, MidiMessage};
use gpui_kit::{
    component::{
        Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::*,
    *,
};

use super::{FoilApp, MIDDLE_C};
use crate::{
    app_assets::StudioIcon,
    arrange::column,
    messages::recording as m,
    theme::{palette, unit},
    transport::footer_caption,
};

const KEY_NAMES: [&str; 13] = [
    "a", "w", "s", "e", "d", "f", "t", "g", "y", "h", "u", "j", "k",
];

#[derive(Clone, Copy)]
struct Voice {
    pitch: u8,
    channel: u8,
}

pub(super) struct Performance {
    focus: FocusHandle,
    octave: i8,
    keys: [Option<Voice>; KEY_NAMES.len()],
    pointer: Option<Voice>,
    _blur: Subscription,
}

impl Performance {
    pub(super) fn new(window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_focus_out(&focus, window, |app, _, _, cx| {
            app.release_performance_notes(cx);
        });
        Self {
            focus,
            octave: 0,
            keys: [None; KEY_NAMES.len()],
            pointer: None,
            _blur: blur,
        }
    }

    pub(super) fn pitches(&self) -> u128 {
        self.keys
            .iter()
            .copied()
            .flatten()
            .chain(self.pointer)
            .fold(0, |bits, voice| bits | (1 << voice.pitch))
    }

    pub(super) fn pointer_held(&self) -> bool {
        self.pointer.is_some()
    }
}

impl FoilApp {
    pub(crate) fn release_performance_notes(&mut self, cx: &mut Context<Self>) {
        let performance = &mut self.piano.performance;
        let held = performance.pitches() != 0;
        performance.keys.fill(None);
        performance.pointer = None;
        if let Some(engine) = self.audio.as_ref().and_then(|audio| audio.engine.as_ref())
            && engine.midi_input().is_some()
        {
            engine.clear_midi_notes();
        }
        if held {
            cx.notify();
        }
    }

    pub(crate) fn keyboard_performance(&self) -> bool {
        self.midi_monitored(self.selected)
            && self
                .midi_route()
                .is_some_and(|route| route.source == MidiInputSource::ComputerKeyboard)
    }

    pub(crate) fn selected_instrument(&self) -> bool {
        self.session
            .channel(self.selected)
            .is_some_and(|channel| channel.is_instrument())
    }

    pub(crate) fn toggle_performance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_instrument() || !self.allows_performance(cx) {
            return;
        }
        if self.keyboard_performance() {
            if !self.refuse_during_recording(cx) {
                self.set_midi_monitor(self.selected, false, cx);
            }
        } else if !self.midi_route().is_some_and(|route| {
            route.track == self.selected && route.source == MidiInputSource::ComputerKeyboard
        }) {
            self.open_recording_setup(Some(self.selected), window, cx);
        } else if !self.refuse_during_recording(cx)
            && self.set_midi_monitor(self.selected, true, cx)
        {
            self.focus_performance(window, cx);
        }
    }

    pub(crate) fn focus_performance(&self, window: &mut Window, cx: &mut App) {
        let focus = if self.piano.focus.is_rendered(window) {
            &self.piano.focus
        } else {
            &self.piano.performance.focus
        };
        focus.focus(window, cx);
    }

    pub(crate) fn performance_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.keyboard_performance();
        let p = palette(cx);
        column()
            .items_center()
            .id("performance-controls")
            .track_focus(&self.piano.performance.focus)
            .key_context("FoilPerformance")
            .on_key_down(cx.listener(|app, event, window, cx| {
                app.performance_key_down(event, window, cx);
            }))
            .on_key_up(cx.listener(Self::performance_key_up))
            .child(
                Button::new("piano-performance")
                    .ghost()
                    .small()
                    .h_6()
                    .w_8()
                    .p_0()
                    .child(StudioIcon::Midi.icon().size(unit(23.)))
                    .text_color(p.toolbar_icon)
                    .when(active, |b| {
                        b.bg(p.tool_selected).text_color(p.tool_selected_icon)
                    })
                    .accessibility_label(
                        if active {
                            m::MIDI_STOP_KEYS
                        } else {
                            m::MIDI_PLAY_KEYS
                        }
                        .text(cx),
                    )
                    .tab_stop(true)
                    .selected(active)
                    .toggled(active)
                    .disabled(self.recording_busy())
                    .tooltip(m::MIDI_KEYS_HINT.text(cx))
                    .on_click(cx.listener(|app, _, window, cx| app.toggle_performance(window, cx))),
            )
            .child(footer_caption("MIDI", p))
    }

    fn performance_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.piano.focus.is_focused(window)
            || self.piano.performance.focus.contains_focused(window, cx)
    }

    fn allows_performance(&self, cx: &App) -> bool {
        !self.composing(cx)
            && !self.recording_modal()
            && !self.replacing()
            && !self.import.modal()
            && !self.document.modal()
            && !self.audio_modal()
            && !self.settings.is_open()
            && !self.piano.form_open()
            && !self.takes.link_open()
            && !self.parameter_picker_open()
            && !self.mixer.overlay_open()
    }

    pub(super) fn performance_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.performance_has_focus(window, cx)
            || !self.keyboard_performance()
            || !self.allows_performance(cx)
            || self.typing(window, cx)
            || event.keystroke.modifiers.modified()
        {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "z" | "x") {
            if !event.is_held {
                let delta = if key == "z" { -1 } else { 1 };
                let performance = &mut self.piano.performance;
                performance.octave = (performance.octave + delta).clamp(-5, 4);
            }
        } else if let Some(index) = KEY_NAMES.iter().position(|&name| name == key) {
            if !event.is_held && self.piano.performance.keys[index].is_none() {
                let pitch = i16::from(MIDDLE_C)
                    + index as i16
                    + 12 * i16::from(self.piano.performance.octave);
                if let Some(voice) = self.start_performance_note(pitch as u8, cx) {
                    self.piano.performance.keys[index] = Some(voice);
                    cx.notify();
                }
            }
        } else {
            return false;
        }
        cx.stop_propagation();
        true
    }

    pub(super) fn performance_key_up(
        &mut self,
        event: &KeyUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = KEY_NAMES
            .iter()
            .position(|&name| name == event.keystroke.key)
            && let Some(voice) = self.piano.performance.keys[index].take()
        {
            self.finish_performance_note(voice, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn press_performance_pointer(
        &mut self,
        pitch: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.allows_performance(cx)
            || self.piano.performance.pointer_held()
            || self.piano.preview_held
        {
            return;
        }
        if !self.keyboard_performance() {
            if self.piano.preview_notes {
                self.piano.focus.focus(window, cx);
                let channel = self
                    .midi_route()
                    .filter(|route| route.track == self.selected)
                    .and_then(|route| route.channel)
                    .unwrap_or(0);
                self.preview_piano_note(channel, pitch, self.recording.key_velocity(), true, cx);
                return;
            }
            self.toggle_performance(window, cx);
        }
        if self.keyboard_performance() {
            self.piano.focus.focus(window, cx);
            self.piano.performance.pointer = self.start_performance_note(pitch, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_performance_pointer(&mut self, cx: &mut Context<Self>) {
        let performance = &self.piano.performance;
        if performance.pointer_held()
            && performance.keys.iter().all(Option::is_none)
            && !self.recording_busy()
        {
            // Lost capture silences the monitored pointer immediately. Ordinary
            // release preserves the instrument's tail and supplies recording's Note Off.
            self.release_performance_notes(cx);
        } else {
            self.release_performance_pointer(cx);
        }
    }

    pub(super) fn release_performance_pointer(&mut self, cx: &mut Context<Self>) {
        if self.piano.preview_held {
            self.stop_piano_preview(cx);
        }
        if let Some(voice) = self.piano.performance.pointer.take() {
            self.finish_performance_note(voice, cx);
        }
    }

    fn start_performance_note(&mut self, pitch: u8, cx: &mut Context<Self>) -> Option<Voice> {
        let channel = self.midi_route()?.channel.unwrap_or(0);
        self.stop_piano_preview(cx);
        self.send_performance_message(
            MidiMessage {
                status: 0x90 | channel,
                data1: pitch,
                data2: self.recording.key_velocity(),
            },
            cx,
        )
        .then_some(Voice { pitch, channel })
    }

    fn finish_performance_note(&mut self, voice: Voice, cx: &mut Context<Self>) {
        self.send_performance_message(
            MidiMessage {
                status: 0x80 | voice.channel,
                data1: voice.pitch,
                data2: 0,
            },
            cx,
        );
        cx.notify();
    }

    fn send_performance_message(&mut self, message: MidiMessage, cx: &mut Context<Self>) -> bool {
        let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) else {
            return false;
        };
        if let Err(error) = engine.send_midi(message) {
            // The engine latches queue faults until its recorder observes them.
            self.piano.performance.keys.fill(None);
            self.piano.performance.pointer = None;
            self.recording_error(
                crate::messages::Notice::detail(m::MIDI_INPUT_ERROR, error),
                cx,
            );
            return false;
        }
        true
    }
}
