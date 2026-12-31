//! A plug-in's own window for one slot. The result waits here until the user applies it.

use std::time::Duration;

use foil_audio::plugin::ChainConfig;
use foil_project::session::live::PitchEngine;

use super::*;

const POLL: Duration = Duration::from_millis(50);

pub(super) struct EditorSession {
    editor: LiveEditor,
    song: SongId,
    slot: SlotId,
    original: PluginState,
    opened: bool,
    focus: Option<FocusHandle>,
    _poll: Task<()>,
}

/// Settings a closed window left, not applied yet.
pub(super) struct Staged {
    song: SongId,
    slot: SlotId,
    original: PluginState,
    unit: PluginState,
    latency_seconds: f64,
}

impl FoilApp {
    pub(super) fn open_live_plugin_window(
        &mut self,
        slot: SlotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.live.rack.busy() || !self.live_can_edit_plugin() {
            self.live_notice(copy::STOP_TO_EDIT_PLUGIN.text(cx), cx);
            return;
        }
        // One result waits at a time, and only the user drops it.
        if self.live_plugin_decision_pending(window, cx) {
            return;
        }
        let Some((song, original)) = self.live_rack_song().and_then(|song| {
            let found = song
                .preset()
                .inserts()
                .iter()
                .find(|found| found.id == slot)?;
            Some((song.id(), found.plugin.clone()))
        }) else {
            return;
        };
        // Opening loads the plug-in, which the user has to allow first.
        if !self.live.rack.approved.contains(original.key()) {
            return;
        }
        let (rate_hz, quantum) = self.live_rate_quantum();
        let editor = match LiveEditor::open(&original, ChainConfig::new(rate_hz, quantum, false)) {
            Ok(editor) => editor,
            Err(error) => return self.live_notice(error, cx),
        };
        let poll = cx.spawn_in(window, async move |app, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let more = app.update_in(cx, |app, window, cx| {
                    app.poll_live_plugin_window(window, cx)
                });
                if !more.unwrap_or(false) {
                    break;
                }
            }
        });
        self.live.rack.params = None;
        self.live.rack.picker = None;
        self.live.rack.editor = Some(EditorSession {
            editor,
            song,
            slot,
            original,
            opened: false,
            focus: window.focused(cx),
            _poll: poll,
        });
        cx.notify();
    }

    /// Whether the window is still there to watch.
    fn poll_live_plugin_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.live.rack.editor.as_mut() else {
            return false;
        };
        let Some(event) = session.editor.poll() else {
            return true;
        };
        if matches!(event, EditorEvent::Opened) {
            session.opened = true;
            cx.notify();
            return true;
        }
        let Some(session) = self.live.rack.editor.take() else {
            return false;
        };
        if let Some(focus) = &session.focus {
            focus.focus(window, cx);
        }
        match event {
            EditorEvent::Finished {
                unit,
                latency_seconds,
            } => {
                if unit != session.original {
                    self.live.rack.staged = Some(Staged {
                        song: session.song,
                        slot: session.slot,
                        original: session.original,
                        unit,
                        latency_seconds,
                    });
                }
            }
            EditorEvent::Failed(LiveAudioError::Cancelled) | EditorEvent::Opened => {}
            EditorEvent::Failed(error) => self.live_notice(error, cx),
        }
        cx.notify();
        false
    }

    /// The saved plug-in the unapplied settings belong to, while its song still holds the slot.
    fn live_staged_slot(&self) -> Option<&PluginState> {
        let staged = self.live.rack.staged.as_ref()?;
        let inserts = self.live.set()?.song(staged.song)?.preset().inserts();
        inserts
            .iter()
            .find(|slot| slot.id == staged.slot)
            .map(|slot| &slot.plugin)
    }

    /// Forgets a result only once the document holds it, so a refused change keeps it.
    pub(in crate::live) fn settle_live_staged(&mut self) {
        let applied = self
            .live
            .rack
            .staged
            .as_ref()
            .is_some_and(|staged| self.live_staged_slot() == Some(&staged.unit));
        if applied {
            self.live.rack.staged = None;
        }
    }

    /// Applies to the song the window was opened for, whichever preset the panel shows.
    fn apply_live_plugin_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(staged) = self.live.rack.staged.as_ref() else {
            return;
        };
        if self.live_staged_slot() != Some(&staged.original) {
            return;
        }
        let Some(song) = self
            .live
            .set()
            .and_then(|set| set.song(staged.song))
            .cloned()
        else {
            return;
        };
        let (slot, unit) = (staged.slot, staged.unit.clone());
        // Saving may record the installed version.
        self.live.rack.approve(unit.key());
        self.change_live_song_preset(
            song,
            |parts| {
                if let Some(found) = parts.inserts.iter_mut().find(|found| found.id == slot) {
                    found.plugin = unit;
                }
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// Holds settings as if a plug-in window had just closed with them.
    #[cfg(test)]
    pub(crate) fn stage_live_plugin_settings(
        &mut self,
        song: SongId,
        slot: SlotId,
        unit: PluginState,
        cx: &mut Context<Self>,
    ) {
        let original = self
            .live
            .set()
            .and_then(|set| set.song(song))
            .and_then(|song| {
                song.preset()
                    .inserts()
                    .iter()
                    .find(|found| found.id == slot)
            })
            .map(|found| found.plugin.clone())
            .expect("the song holds the slot");
        self.live.rack.staged = Some(Staged {
            song,
            slot,
            original,
            unit,
            latency_seconds: 0.,
        });
        cx.notify();
    }

    /// Whether `slot` of `song` corrects its pitch through connected parameters.
    fn live_pitch_mapped(&self, song: SongId, slot: SlotId) -> bool {
        self.live
            .set()
            .and_then(|set| set.song(song))
            .is_some_and(|song| {
                matches!(
                    song.preset().pitch(),
                    PitchEngine::External { slot: assigned, bindings }
                        if *assigned == slot && !bindings.is_empty()
                )
            })
    }

    pub(super) fn render_live_editor_state(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(session) = &self.live.rack.editor {
            let text = if session.opened {
                copy::EDITING
            } else {
                copy::OPENING
            };
            let opened = session.opened;
            let mapped = self.live_pitch_mapped(session.song, session.slot);
            return Some(
                column()
                    .child(caption(text.text(cx), cx))
                    .when(mapped, |panel| {
                        panel.child(caption(copy::PITCH_MAPPED.text(cx), cx))
                    })
                    .child(
                        row()
                            .child(element(
                                "live-plugin-finish",
                                copy::FINISH.text(cx),
                                false,
                                opened,
                                cx,
                                |app, _, _| {
                                    if let Some(session) = &app.live.rack.editor {
                                        session.editor.finish();
                                    }
                                },
                            ))
                            .child(element(
                                "live-plugin-cancel",
                                copy::CANCEL.text(cx),
                                false,
                                true,
                                cx,
                                |app, _, cx| {
                                    app.live.rack.cancel_editor();
                                    cx.notify();
                                },
                            )),
                    ),
            );
        }
        let staged = self.live.rack.staged.as_ref()?;
        let song = self
            .live
            .set()
            .and_then(|set| set.song(staged.song))
            .map_or("", LiveSong::name);
        let summary = format!(
            "{song} · {} {} · {} {:.1} ms",
            staged.unit.name(),
            copy::STAGED.text(cx),
            copy::LATENCY.text(cx),
            staged.latency_seconds * 1000.
        );
        let unchanged = self.live_staged_slot() == Some(&staged.original);
        let can_apply = unchanged && self.live_can_edit();
        let mut panel = column().child(caption(summary, cx));
        if self.live_pitch_mapped(staged.song, staged.slot) {
            panel = panel.child(caption(copy::PITCH_MAPPED.text(cx), cx));
        }
        // Another installed version does not take over the connections.
        if unchanged
            && staged.unit.key() != staged.original.key()
            && self
                .live
                .set()
                .and_then(|set| set.song(staged.song))
                .is_some_and(|song| song.preset().pitch().slot() == Some(staged.slot))
        {
            panel = panel.child(caption(copy::PITCH_REPLACE_NOTICE.text(cx), cx));
        }
        if !unchanged {
            panel = panel.child(caption(copy::SLOT_CHANGED.text(cx), cx));
        }
        Some(
            panel.child(
                row()
                    .child(element(
                        "live-plugin-apply",
                        copy::APPLY.text(cx),
                        false,
                        can_apply,
                        cx,
                        |app, window, cx| app.apply_live_plugin_settings(window, cx),
                    ))
                    .child(element(
                        "live-plugin-discard",
                        copy::DISCARD.text(cx),
                        false,
                        true,
                        cx,
                        |app, _, cx| {
                            app.live.rack.staged = None;
                            cx.notify();
                        },
                    )),
            ),
        )
    }
}
