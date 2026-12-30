use foil_project::session::{Clip, Material};
use gpui_kit::component::menu::PopupMenuItem;

use super::*;
use crate::{
    layout::Dock,
    messages::{Message, editor, performance as perf},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct AudioEditTarget {
    clip: ClipId,
    origin: u64,
    revision: u64,
}

fn command_label(label: Message, reason: Option<Message>, cx: &App) -> SharedString {
    let label = label.text(cx);
    match reason {
        Some(reason) => format!("{label} · {}", reason.text(cx)).into(),
        None => label.into(),
    }
}

impl FoilApp {
    pub(crate) fn audio_edit_tools(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let clip = self.audio_edit_target(window, cx);
        let target = clip.ok().map(|clip| self.audio_edit_snapshot(clip));
        let split_reason = clip
            .and_then(|clip| {
                self.audio_edit_cursor_inside(clip)
                    .then_some(())
                    .ok_or(editor::CURSOR_INSIDE_WAV)
            })
            .err();
        let target_reason = clip.err();
        let split = toolbar_button(button("edit-split", m::SPLIT.text(cx)))
            .accessibility_label(command_label(m::SPLIT_AT_CURSOR, split_reason, cx))
            .tooltip(split_reason.unwrap_or(m::SPLIT_AT_CURSOR).text(cx))
            .disabled(split_reason.is_some())
            .on_click(cx.listener(move |app, _, window, cx| {
                if let Some(target) = target {
                    app.edit_audio_clip(EditIntent::Split, target, None, window, cx);
                }
            }));
        let focus = window.use_keyed_state("edit-actions-focus", cx, |_, cx| {
            cx.focus_handle().tab_stop(true)
        });
        let focus = focus.read(cx).clone();
        let view = cx.weak_entity();
        let menu = toolbar_button(button("edit-actions", editor::AUDIO_ACTIONS.text(cx)))
            .track_focus(&focus)
            .dropdown_caret(true)
            .accessibility_label(command_label(editor::AUDIO_ACTIONS, target_reason, cx))
            .tooltip(target_reason.unwrap_or(editor::AUDIO_ACTIONS).text(cx))
            .disabled(target_reason.is_some())
            .dropdown_menu(move |menu, window, cx| {
                let Some(app) = view.upgrade() else {
                    return menu;
                };
                let app = app.read(cx);
                let menu = menu.scrollable(true).action_context(focus.clone());
                let clip = match app.audio_edit_target(window, cx) {
                    Ok(clip) => clip,
                    Err(reason) => return menu.label(reason.text(cx)),
                };
                let target = app.audio_edit_snapshot(clip);
                let inside = app.audio_edit_cursor_inside(clip);
                let item = |label: Message, intent, enabled: bool| {
                    let view = view.clone();
                    let focus = focus.clone();
                    PopupMenuItem::new(label.text(cx))
                        .disabled(!enabled)
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |app, cx| {
                                app.edit_audio_clip(intent, target, Some(&focus), window, cx);
                            });
                        })
                };
                let menu = if inside {
                    menu
                } else {
                    menu.label(editor::CURSOR_INSIDE_WAV.text(cx))
                };
                let timing = |label: Message, command| {
                    let view = view.clone();
                    let focus = focus.clone();
                    PopupMenuItem::new(label.text(cx))
                        .disabled(!app.tempo_command_available(command))
                        .on_click(move |_, window, cx| {
                            view.update(cx, |app, cx| {
                                let current = app
                                    .audio_edit_target(window, cx)
                                    .map(|clip| app.audio_edit_snapshot(clip));
                                if current == Ok(target) {
                                    focus.focus(window, cx);
                                    app.run_tempo_command(command, window, cx);
                                }
                            })
                            .ok();
                        })
                };
                menu.item(item(m::TRIM_START, EditIntent::Trim(Edge::Start), inside))
                    .item(item(m::TRIM_END, EditIntent::Trim(Edge::End), inside))
                    .item(item(m::DUPLICATE, EditIntent::Duplicate, true))
                    .separator()
                    .item(timing(perf::DETECT_MENU, TempoCommand::Detect))
                    .item(timing(perf::EXTRACT_MENU, TempoCommand::Extract))
                    .item(timing(perf::FIT_CLIP_MENU, TempoCommand::FitClip))
                    .item(timing(perf::DEFINE_TEMPO_MENU, TempoCommand::DefineFile))
                    .separator()
                    .item(item(m::DELETE, EditIntent::Delete, true).danger())
            });
        chrome_group(palette(cx))
            .child(split)
            .child(menu)
            .into_any_element()
    }

    fn audio_edit_target(&self, window: &Window, cx: &App) -> Result<&Clip, Message> {
        let Some(clip) = self.selected_clip() else {
            return Err(editor::SELECT_ONE_WAV);
        };
        let Material::Wav(media) = clip.material() else {
            return Err(editor::SELECT_ONE_WAV);
        };
        if !matches!(self.editable_selection(), Some(Selection::Clips(ids)) if ids.as_slice() == [clip.id()])
        {
            return Err(editor::SELECT_ONE_WAV);
        }
        if self
            .session
            .media(*media)
            .is_some_and(|media| media.is_offline())
        {
            return Err(editor::LOCATE_WAV_FIRST);
        }
        if !self.layout(window).show_dock
            || self.panels.dock != Some(Dock::Edit)
            || self.showing_takes()
            || !self.music_pointer_allowed(cx)
            || self.time.gesturing()
        {
            return Err(editor::FINISH_AUDIO_EDIT);
        }
        Ok(clip)
    }

    fn audio_edit_snapshot(&self, clip: &Clip) -> AudioEditTarget {
        AudioEditTarget {
            clip: clip.id(),
            origin: self.session.origin(),
            revision: self.session.revision(),
        }
    }

    fn audio_edit_cursor_inside(&self, clip: &Clip) -> bool {
        clip.time_range()
            .zip(self.session.tempo().time_at(self.transport.beat).ok())
            .is_some_and(|(range, at)| range.start < at && at < range.end)
    }

    fn edit_audio_clip(
        &mut self,
        intent: EditIntent,
        target: AudioEditTarget,
        caller: Option<&FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(clip) = self.audio_edit_target(window, cx) else {
            return;
        };
        if target != self.audio_edit_snapshot(clip)
            || (matches!(intent, EditIntent::Split | EditIntent::Trim(_))
                && !self.audio_edit_cursor_inside(clip))
        {
            return;
        }
        match self.clip_operation(intent) {
            Ok(Some(operation)) => {
                if let Some(caller) = caller {
                    caller.focus(window, cx);
                }
                self.submit_clip_edit(self.clip_request(operation), window, cx);
            }
            Ok(None) => {}
            Err(error) => self.report_clip_error(error, cx),
        }
    }
}
