//! Moving one window between the arrangement and Live without changing what is heard.

use super::*;
use crate::{arrange::row, messages::Message};

actions!(foil_workspace, [ShowLive]);

const ARRANGE: Message = Message::new("Arrange", "편곡");
const LIVE: Message = Message::new("Live", "라이브");
pub(crate) const LIVE_SET: Message = Message::new("Live Set", "라이브 세트");
const CLOSE_AFTER_FILE: Message = Message::new(
    "Wait for the Live Set file task before closing.",
    "라이브 세트 파일 작업이 끝난 뒤 닫으세요.",
);

const STOP_PLAYBACK: Message = Message::new(
    "Stop playback before opening Live.",
    "라이브를 열기 전에 재생을 멈추세요.",
);
const STOP_RECORDING: Message = Message::new(
    "Finish recording before opening Live.",
    "라이브를 열기 전에 녹음을 끝내세요.",
);
const STOP_MONITORING: Message = Message::new(
    "Turn off input monitoring before opening Live.",
    "라이브를 열기 전에 입력 모니터링을 끄세요.",
);
const STOP_PREVIEW: Message = Message::new(
    "Stop the preview before opening Live.",
    "라이브를 열기 전에 미리듣기를 멈추세요.",
);
const WAIT_FOR_RENDER: Message = Message::new(
    "Finish or cancel the export before opening Live.",
    "라이브를 열기 전에 내보내기를 끝내거나 취소하세요.",
);
const FINISH_INPUT: Message = Message::new(
    "Finish the current edit before opening Live.",
    "라이브를 열기 전에 진행 중인 편집을 끝내세요.",
);
const CLOSE_PLUGINS: Message = Message::new(
    "Close plug-in windows before opening Live.",
    "라이브를 열기 전에 플러그인 창을 닫으세요.",
);
const FINISH_ASSISTANT: Message = Message::new(
    "Finish or dismiss the Assistant request before opening Live.",
    "라이브를 열기 전에 어시스턴트 요청을 끝내거나 닫으세요.",
);
const FINISH_EXTENSION: Message = Message::new(
    "Finish the extension task before opening Live.",
    "라이브를 열기 전에 확장 작업을 끝내세요.",
);
const CLOSE_DIALOG: Message = Message::new(
    "Close the open dialog or wait for the project task before opening Live.",
    "라이브를 열기 전에 열린 대화상자를 닫거나 프로젝트 작업이 끝나기를 기다리세요.",
);

const STOP_BACKING: Message = Message::new(
    "Stop the backing track before returning to Arrange.",
    "편곡으로 돌아가기 전에 반주를 정지하세요.",
);
const MIC_OFF: Message = Message::new(
    "Turn the microphone off before returning to Arrange.",
    "편곡으로 돌아가기 전에 마이크를 끄세요.",
);
const CLOSE_EDITOR: Message = Message::new(
    "Close the plug-in window before returning to Arrange.",
    "편곡으로 돌아가기 전에 플러그인 창을 닫으세요.",
);
const WAIT_FOR_SONG: Message = Message::new(
    "Wait for the song to finish preparing, or cancel it, before returning to Arrange.",
    "편곡으로 돌아가려면 곡 준비가 끝나기를 기다리거나 취소하세요.",
);

impl FoilApp {
    pub(crate) fn show_live(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.visible == visible || self.session.is_demo() {
            return;
        }
        if visible {
            if let Some(reason) = self.live_entry_blocker(cx) {
                self.document.status = Some(reason.into());
                cx.notify();
                return;
            }
            self.release_performance_notes(cx);
            self.live.arrange_focus = window.focused(cx);
            self.live.visible = true;
            self.live.focus.focus(window, cx);
        } else {
            if let Some(reason) = self.live_exit_blocker() {
                let text = reason.text(cx);
                self.live_notice(text, cx);
                return;
            }
            if self.live_plugin_decision_pending(window, cx) {
                return;
            }
            self.live_release_port(cx);
            self.live.visible = false;
            // A handle that left the tree is caught by the focus-lost subscription.
            self.live
                .arrange_focus
                .take()
                .unwrap_or_else(|| self.focus.clone())
                .focus(window, cx);
        }
        self.sync_title(window, cx);
        cx.notify();
    }

    /// What must end before the arrangement can give up the window and the output.
    fn live_entry_blocker(&self, cx: &App) -> Option<Message> {
        let audio = self.audio.as_ref();
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            Some(STOP_RECORDING)
        } else if self.transport.playing {
            Some(STOP_PLAYBACK)
        } else if audio.is_some_and(|audio| audio.status.monitoring)
            || self
                .midi_route()
                .is_some_and(|route| self.midi_monitored(route.track))
        {
            Some(STOP_MONITORING)
        } else if self.audition_playing()
            || audio
                .and_then(|audio| audio.status.preview.as_ref())
                .is_some_and(foil_audio::PreviewStatus::is_active)
        {
            Some(STOP_PREVIEW)
        } else if self.exporting() {
            Some(WAIT_FOR_RENDER)
        } else if self.composing(cx)
            || self.adjustments.dragging()
            || self.time.gesturing()
            || self.time.input_busy()
            || self.takes.swiping()
            || cx.has_active_drag()
        {
            Some(FINISH_INPUT)
        } else if !self.effect_windows.is_empty()
            || !self.opening_effects.is_empty()
            || audio.is_some_and(|audio| audio.has_plugin_editors() || audio.plugin_flush_pending())
        {
            Some(CLOSE_PLUGINS)
        } else if self.assistant_review_busy() {
            Some(FINISH_ASSISTANT)
        } else if self.extensions.has_work() || self.extensions.saving.is_some() {
            Some(FINISH_EXTENSION)
        } else if !self.allows_document()
            || self.settings.is_open()
            || self.piano.form_open()
            || self.takes.link_open()
        {
            Some(CLOSE_DIALOG)
        } else {
            None
        }
    }

    fn live_exit_blocker(&self) -> Option<Message> {
        if self.live.playing() {
            Some(STOP_BACKING)
        } else if self.live.mic_on() {
            Some(MIC_OFF)
        } else if self.live.rack.editor_open() {
            Some(CLOSE_EDITOR)
        } else if self.live.pending.is_some() || self.live.applying_edit() {
            Some(WAIT_FOR_SONG)
        } else if self.live.files.busy() {
            Some(CLOSE_AFTER_FILE)
        } else {
            None
        }
    }

    /// Titles the window after the Live Set while Live is showing.
    pub(crate) fn sync_live_title(&self, window: &mut Window, cx: &App) {
        let name = self
            .live
            .set()
            .map_or_else(|| LIVE_SET.text(cx), |set| set.name());
        let dirty = self.live.dirty();
        window.set_window_title(&crate::messages::project::title(
            crate::messages::Locale::get(cx),
            name,
            dirty,
        ));
        window.set_window_edited(dirty);
    }

    /// Resolves the Live document before the window may close. `false` while its save
    /// question or a file task is still open.
    pub(crate) fn close_live_first(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.live.visible {
            if self.live.applying_edit() {
                self.live_notice(WAIT_FOR_SONG.text(cx), cx);
                return false;
            }
            if self.live.rack.editor_open() {
                self.live_notice(CLOSE_EDITOR.text(cx), cx);
                return false;
            }
            if self.live_plugin_decision_pending(window, cx) {
                return false;
            }
            // A picker or save question can outlive a pending mic grant or first Play.
            if self.live.port.is_none() {
                self.live_release_port(cx);
            } else {
                self.live_devices_cancel(cx);
            }
        }
        if self.live.dirty() || self.live.files.busy() {
            if !self.live.visible && self.live.files.busy() {
                self.document.status = Some(CLOSE_AFTER_FILE.into());
                cx.notify();
            }
            self.live_file(LiveFileAction::Quit, window, cx);
            return false;
        }
        true
    }

    /// Shows the arrangement for a closing question that only it can draw.
    pub(crate) fn leave_live_to_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.live.visible {
            return;
        }
        self.abandon_live_cue();
        self.live_release_port(cx);
        self.live.visible = false;
        self.live.arrange_focus = None;
        self.focus.focus(window, cx);
        self.sync_title(window, cx);
    }

    /// Continues closing the window after the Live document was saved or discarded.
    pub(crate) fn finish_live_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_close(window, cx) {
            window.remove_window();
        }
    }

    /// The `Arrange / Live` switch in both title bars. A dot marks unsaved work on the
    /// screen that is not showing.
    pub(crate) fn workspace_selector(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let visible = self.live.visible;
        let label = |message: Message, unsaved: bool, cx: &App| -> SharedString {
            if unsaved {
                format!("{} •", message.text(cx)).into()
            } else {
                message.text(cx).into()
            }
        };
        let arrange = label(ARRANGE, visible && self.session.dirty(), cx);
        let live = label(LIVE, !visible && self.live.dirty(), cx);
        row()
            .flex_none()
            .gap_1()
            .child(live_button(
                "workspace-arrange",
                arrange,
                !visible,
                true,
                |app, window, cx| app.show_live(false, window, cx),
                cx,
            ))
            .child(live_button(
                "workspace-live",
                live,
                visible,
                true,
                |app, window, cx| app.show_live(true, window, cx),
                cx,
            ))
    }
}
