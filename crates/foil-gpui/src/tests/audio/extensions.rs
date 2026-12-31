//! Extension commands on the desktop: consent, the host's events, review and approval.
//!
//! The tool is a real package published to a temporary store. Only the child process is
//! replaced: the test plays its events into the same path the supervisor's run feeds.

mod guards;

use std::io::Cursor;

use async_channel::{Receiver, Sender};
use foil_extensions::{
    Answer, HostError, HostEvent,
    policy::{Capability, POLICY_FILE, Policy, Rule, Scope},
    protocol::{Operation, ProposalInput},
    store::{ToolRecord, ToolStore},
};
use foil_project::{session::midi::MidiNote, time::MIDI_PPQ};
use foil_registry::packs::tools::CommandKey;
use gpui_kit::Modifiers;

use super::{
    editing::piano,
    music_workflow::{audible, audition_block, audition_ready},
    *,
};
use crate::{
    extensions::{ExtensionStartup, invoke::TestHost},
    tests::responsive::{choose_view, select_menu_item},
};

pub(super) const TOOL: &str = "studio.transpose";
pub(super) const COMMAND: &str = "studio.transpose/upOctave";
/// The notes' start pulses and pitches; [`ToolApp::open`] selects the first two.
const NOTES: [(u64, u8); 3] = [(480, 60), (960, 64), (1440, 67)];
const SPAN: f32 = 8.;
const VIEW_TAB: &str = "extension-view-studio.transpose/transpose";
const VIEW_ITEM: &str = "Up an octave · studio.transpose";
const RUN: &str = "extension-run-studio.transpose/transpose";
const ROW: &str = "extension-command-studio.transpose/upOctave";
const PALETTE: &str = if cfg!(target_os = "macos") {
    "cmd-shift-p"
} else {
    "ctrl-shift-p"
};
const SHORTCUT: &str = if cfg!(target_os = "macos") {
    "cmd-shift-u"
} else {
    "ctrl-shift-u"
};
const SHORTCUT_ITEM: &str = if cfg!(target_os = "macos") {
    "Cmd+Shift+U"
} else {
    "Ctrl+Shift+U"
};

fn command_key() -> CommandKey {
    COMMAND.parse().unwrap()
}

/// The same tool under another ID.
fn package_as(id: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": id,
        "name": "Transpose",
        "version": "1.0.0",
        "apiVersion": 1,
        "main": "main.js",
        "permissions": ["selection.notes.read", "edits.propose"],
        "contributes": {
            "commands": [{"id": "upOctave", "titleKey": "commands.upOctave"}],
            "menus": [{"target": "pianoRoll.selection", "command": "upOctave"}],
            "views": [{"id": "transpose", "titleKey": "commands.upOctave", "command": "upOctave"}],
        },
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, text) in [
        ("foil-extension.json", manifest.to_string()),
        ("main.js", "export function activate() {}".to_owned()),
        (
            "l10n/en.json",
            r#"{"commands.upOctave":"Up an octave"}"#.to_owned(),
        ),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The child's side of one run.
pub(super) struct Child {
    events: Sender<Result<HostEvent, HostError>>,
    answers: Receiver<Answer>,
}

impl Child {
    pub(super) fn send(
        &self,
        cx: &mut TestAppContext,
        event: Result<HostEvent, HostError>,
    ) -> Option<Answer> {
        // A cancelled run has dropped its end; what the child says then reaches no one.
        if let Err(error) = self.events.try_send(event) {
            assert!(error.is_closed());
        }
        cx.run_until_parked();
        self.answers.try_recv().ok()
    }

    /// Whether the run was dropped, which is what stops a real child.
    pub(super) fn stopped(&self) -> bool {
        self.events.is_closed()
    }

    /// Reads the selection, checking that only `expected` is disclosed.
    pub(super) fn read(&self, cx: &mut TestAppContext, expected: &[u64]) -> (u64, Vec<u64>) {
        let Some(Answer::Selection {
            revision,
            mut note_ids,
        }) = self.send(cx, Ok(HostEvent::ReadNotes))
        else {
            panic!("the selection was not disclosed");
        };
        note_ids.sort_unstable();
        assert_eq!(note_ids, expected);
        (revision, note_ids)
    }

    pub(super) fn propose(
        &self,
        cx: &mut TestAppContext,
        base_revision: u64,
        note_ids: Vec<u64>,
    ) -> Option<Answer> {
        self.send(
            cx,
            Ok(HostEvent::Propose(ProposalInput {
                base_revision,
                operations: vec![Operation::Transpose {
                    note_ids,
                    semitones: 12,
                }],
            })),
        )
    }
}

/// A window with the tool installed and two of three Foil Piano notes selected.
pub(super) struct ToolApp {
    pub(super) dir: tempfile::TempDir,
    pub(super) handle: AnyWindowHandle,
    pub(super) view: Entity<FoilApp>,
    pub(super) output: ManualOutput,
}

impl ToolApp {
    pub(super) async fn open(cx: &mut TestAppContext) -> Self {
        Self::open_with(cx, &[]).await
    }

    /// [`Self::open`] with further copies of the tool installed under `others`.
    async fn open_with(cx: &mut TestAppContext, others: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let packs = dir.path().join("extensions");
        std::fs::create_dir_all(&config).unwrap();
        {
            // Dropped before the window's store takes the writer lock.
            let store =
                ToolStore::new(packs.join("tools")).with_trust(config.join("extension-trust.json"));
            for id in std::iter::once(TOOL).chain(others.iter().copied()) {
                let record = ToolRecord::new("transpose.foil-ext", package_as(id)).unwrap();
                store.publish(&record, None).unwrap();
            }
        }
        cx.update(crate::initialize).unwrap();
        let startup = ExtensionStartup::load(Some(config), Some(&packs), false);
        cx.update(|cx| startup.install(cx));
        let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) =
            open_mode(cx, 1920., 1080., SessionMode::ManualAudio(Box::new(engine))).await;
        let app = Self {
            dir,
            handle,
            view,
            output,
        };
        act(cx, handle, |w, cx| {
            app.view
                .update(cx, |app, cx| app.start_test_policy_watch(w, cx));
        });
        cx.run_until_parked();
        act(cx, handle, |w, cx| {
            piano::add_from_browser(w, cx);
            w.press("f2", cx);
            for (pulse, pitch) in NOTES {
                piano::add_note(w, cx, pulse, pitch, SPAN);
            }
            click_note(w, cx, 0, false);
            click_note(w, cx, 1, true);
        });
        cx.run_until_parked();
        app
    }

    pub(super) fn notes(&self, cx: &mut TestAppContext) -> Vec<MidiNote> {
        cx.update(|cx| {
            let app = self.view.read(cx);
            piano::phrase(app).notes().to_vec()
        })
    }

    /// The IDs of the two selected notes, in ascending order.
    pub(super) fn selected_ids(&self, cx: &mut TestAppContext) -> Vec<u64> {
        let mut ids: Vec<_> = self.notes(cx)[..2].iter().map(|note| note.id.0).collect();
        ids.sort_unstable();
        ids
    }

    pub(super) fn revision(&self, cx: &mut TestAppContext) -> u64 {
        cx.update(|cx| self.view.read(cx).session.revision())
    }

    pub(super) fn approvals(&self, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| self.view.read(cx).session.approvals().len())
    }

    /// Makes the next submitted run talk to the test instead of a child process.
    pub(super) fn host(&self, cx: &mut TestAppContext) -> Child {
        let (events, child_events) = async_channel::unbounded();
        let (child_answers, answers) = async_channel::unbounded();
        cx.update(|cx| {
            self.view.update(cx, |app, _| {
                app.extensions.test_host = Some(TestHost {
                    events: child_events,
                    answers: child_answers,
                });
            });
        });
        Child { events, answers }
    }

    /// Whether no run has taken the last [`Self::host`].
    pub(super) fn not_submitted(&self, cx: &mut TestAppContext) -> bool {
        cx.update(|cx| self.view.read(cx).extensions.test_host.is_some())
    }

    /// Runs the command from the piano roll's menu with the keyboard.
    pub(super) fn invoke(&self, cx: &mut TestAppContext) {
        act(cx, self.handle, |w, cx| {
            w.click("piano-extension-menu", cx);
            w.press("down", cx);
            w.press("enter", cx);
        });
        cx.run_until_parked();
    }

    pub(super) fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        act(cx, self.handle, |w, cx| w.click(id, cx));
        cx.run_until_parked();
    }

    pub(super) fn shows(&self, cx: &mut TestAppContext, id: &'static str) -> bool {
        act(cx, self.handle, |w, _| w.try_find(id).is_some())
    }

    /// Opens the tool's panel from its header tab, or from the overflow when it did not fit.
    fn open_panel(&self, cx: &mut TestAppContext) {
        act(cx, self.handle, |w, cx| {
            if w.try_find(VIEW_TAB).is_some() {
                w.click(VIEW_TAB, cx);
            } else {
                w.click("side-overflow", cx);
                select_menu_item(w, cx, VIEW_ITEM);
            }
        });
        cx.run_until_parked();
    }

    /// Opens the command palette with its shortcut.
    fn palette(&self, cx: &mut TestAppContext) {
        act(cx, self.handle, |w, cx| w.press(PALETTE, cx));
        cx.run_until_parked();
    }

    /// Assigns `mod-shift-u` in the manager and returns to the song.
    async fn bind_u(&self, cx: &mut TestAppContext) {
        choose_view(cx, self.handle, "Settings…").await;
        self.click(cx, "settings-extensions");
        act(cx, self.handle, |w, cx| {
            w.click("extension-shortcut-studio.transpose/upOctave", cx);
            select_menu_item(w, cx, SHORTCUT_ITEM);
        });
        cx.run_until_parked();
        self.close_settings(cx);
    }

    /// Steps out of the Extensions page, then out of Settings.
    fn close_settings(&self, cx: &mut TestAppContext) {
        for _ in 0..2 {
            act(cx, self.handle, |w, cx| w.press("escape", cx));
            cx.run_until_parked();
        }
        assert!(!self.shows(cx, "settings-dialog"));
    }

    fn can_apply(&self, cx: &mut TestAppContext) -> bool {
        act(cx, self.handle, |w, _| {
            w.try_find("extension-apply")
                .is_some_and(|button| button.disabled() != Some(true))
        })
    }

    /// Invokes, allows once and proposes both selected notes an octave up.
    async fn review(&self, cx: &mut TestAppContext) {
        let child = self.host(cx);
        self.invoke(cx);
        self.click(cx, "extension-allow-once");
        let ids = self.selected_ids(cx);
        let (revision, ids) = child.read(cx, &ids);
        assert!(matches!(
            child.propose(cx, revision, ids),
            Some(Answer::Accepted)
        ));
        assert!(
            !self.shows(cx, "extension-apply"),
            "a proposal is provisional until the child has finished"
        );
        child.send(cx, Ok(HostEvent::Completed));
        audition_ready(cx, self.handle).await;
    }

    /// Plays B until it has really been heard.
    fn hear(&mut self, cx: &mut TestAppContext) {
        assert!(
            !self.can_apply(cx),
            "Apply must wait for B to have been heard"
        );
        self.click(cx, "audition-b");
        self.click(cx, "audition-listen");
        for _ in 0..8 {
            let sounded = audible(&audition_block(&mut self.output));
            advance_meter(cx);
            if sounded && self.can_apply(cx) {
                return;
            }
        }
        panic!("B was never heard");
    }
}

fn click_note(w: &mut Window, cx: &mut App, index: usize, extend: bool) {
    let (pulse, pitch) = NOTES[index];
    let at = piano::roll_position(w, pulse + MIDI_PPQ / 8, pitch, SPAN);
    if extend {
        w.change_modifiers(Modifiers::shift(), cx);
    }
    w.pointer_down(at, MouseButton::Left, cx);
    w.pointer_up(at, MouseButton::Left, cx);
    if extend {
        w.change_modifiers(Modifiers::default(), cx);
    }
}

fn pitches(notes: &[MidiNote]) -> Vec<u8> {
    notes.iter().map(|note| note.pitch).collect()
}

#[gpui_kit::test]
async fn extension_transpose_is_heard_then_applied_once_and_undone_once(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let revision = app.revision(cx);
    app.review(cx).await;
    assert_eq!(
        (app.notes(cx), app.revision(cx)),
        (original.clone(), revision)
    );

    app.hear(cx);
    app.click(cx, "extension-apply");

    let applied = app.notes(cx);
    assert_eq!(pitches(&applied), [72, 76, 67]);
    let mut restored = applied.clone();
    for note in &mut restored[..2] {
        note.pitch -= 12;
    }
    assert_eq!(restored, original, "only the selected pitches may change");
    assert_eq!(app.approvals(cx), 1);
    assert!(!app.shows(cx, "extension-apply"));

    act(cx, app.handle, |w, cx| w.press(UNDO, cx));
    assert_eq!(app.notes(cx), original);
    act(cx, app.handle, |w, cx| w.press(REDO, cx));
    assert_eq!(app.notes(cx), applied);
}

#[gpui_kit::test]
async fn extension_consent_defaults_to_cancel_and_denials_never_start_a_run(
    cx: &mut TestAppContext,
) {
    let app = ToolApp::open(cx).await;
    let revision = app.revision(cx);
    let _child = app.host(cx);

    app.invoke(cx);
    act(cx, app.handle, |w, cx| {
        assert_eq!(w.find("extension-consent-cancel").focused(), Some(true));
        w.press("escape", cx);
    });
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-consent"));
    assert!(app.not_submitted(cx));

    // Denying once asks again next time.
    app.invoke(cx);
    app.click(cx, "extension-deny");
    assert!(app.not_submitted(cx));

    app.invoke(cx);
    app.click(cx, "extension-deny-always");
    let file = std::fs::read(app.dir.path().join("config").join(POLICY_FILE)).unwrap();
    let rules = Policy::parse(&file).unwrap();
    for capability in [Capability::ReadNotes, Capability::ProposeEdits] {
        assert_eq!(rules.resolve(&command_key(), capability).rule, Rule::Deny);
    }
    app.invoke(cx);
    assert!(!app.shows(cx, "extension-consent"));
    assert!(app.not_submitted(cx));
    assert_eq!(app.revision(cx), revision);
}

#[gpui_kit::test]
async fn extension_menu_finds_a_command_by_typing_its_name(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let _child = app.host(cx);
    act(cx, app.handle, |w, cx| {
        w.click("piano-extension-menu", cx);
        w.press("u", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    assert!(app.shows(cx, "extension-consent"));
}

#[gpui_kit::test]
async fn extension_without_selected_notes_does_not_run(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let _child = app.host(cx);
    act(cx, app.handle, |w, cx| {
        let empty = piano::roll_position(w, 5 * MIDI_PPQ, 66, SPAN);
        w.pointer_down(empty, MouseButton::Left, cx);
        w.pointer_up(empty, MouseButton::Left, cx);
    });
    app.invoke(cx);
    assert!(!app.shows(cx, "extension-consent"));
    assert!(app.not_submitted(cx));
}

#[gpui_kit::test]
async fn extension_allowed_for_the_song_does_not_ask_again(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let first = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-song");
    first.send(cx, Ok(HostEvent::Completed));

    let second = app.host(cx);
    app.invoke(cx);
    assert!(!app.shows(cx, "extension-consent"));
    let ids = app.selected_ids(cx);
    second.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_selection_changed_before_reading_discloses_nothing(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let revision = app.revision(cx);
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    act(cx, app.handle, |w, cx| click_note(w, cx, 2, true));

    let answer = child.send(cx, Ok(HostEvent::ReadNotes));
    assert!(!matches!(answer, Some(Answer::Selection { .. })));
    assert!(child.stopped());
    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.revision(cx), revision);
}

#[gpui_kit::test]
async fn extension_failure_after_proposing_publishes_nothing(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    let (revision, ids) = child.read(cx, &ids);
    child.propose(cx, revision, ids);
    child.send(cx, Err(HostError::Timeout));

    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
}

#[gpui_kit::test]
async fn extension_proposal_may_only_name_notes_it_was_given(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    let (revision, mut ids) = child.read(cx, &ids);
    ids.push(original[2].id.0);

    let answer = child.propose(cx, revision, ids);
    assert!(!matches!(answer, Some(Answer::Accepted)));
    child.send(cx, Ok(HostEvent::Completed));
    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_panic_and_stop_drop_the_run_and_ignore_late_events(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);

    let stopped = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    app.click(cx, "extension-stop-studio.transpose");
    assert!(stopped.stopped());

    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    let (revision, ids) = child.read(cx, &ids);
    act(cx, app.handle, |w, cx| w.press("ctrl-shift-.", cx));
    cx.run_until_parked();

    assert!(child.stopped());
    cx.update(|cx| {
        assert!(
            app.view
                .read(cx)
                .extensions
                .status
                .as_ref()
                .is_some_and(|notice| notice.is(crate::messages::extensions::invoke::PANIC))
        )
    });
    assert!(child.propose(cx, revision, ids).is_none());
    child.send(cx, Ok(HostEvent::Completed));
    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_revocation_voids_a_heard_proposal(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.review(cx).await;
    app.hear(cx);

    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |app, cx| {
            app.revoke_extension_permissions(
                Scope::Command(command_key()),
                &[Capability::ProposeEdits],
                w,
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert!(!app.can_apply(cx));
    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
}

#[gpui_kit::test]
async fn extension_panic_revokes_the_heard_preview(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.review(cx).await;
    app.hear(cx);

    act(cx, app.handle, |w, cx| w.press("ctrl-shift-.", cx));
    cx.run_until_parked();

    assert!(!app.can_apply(cx));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_song_edited_after_hearing_is_not_overwritten(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.review(cx).await;
    app.hear(cx);

    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(ChannelId::Master), -6.), w, cx);
        });
    });
    cx.run_until_parked();
    if app.can_apply(cx) {
        app.click(cx, "extension-apply");
    }

    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
}

#[gpui_kit::test]
async fn extension_document_replaced_while_approval_is_pending(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    app.review(cx).await;
    app.hear(cx);
    act(cx, app.handle, |window, cx| {
        window.click("extension-apply", cx);
        app.view.update(cx, |owner, cx| {
            assert!(owner.extensions.applying.is_some());
            owner.replace_session(foil_project::session::Session::empty(), None, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let owner = app.view.read(cx);
        assert!(owner.session.clips().is_empty());
        assert!(owner.session.approvals().is_empty());
        assert!(owner.extensions.review.is_none());
    });
}

#[gpui_kit::test]
async fn extension_external_deny_precedes_the_watcher_at_apply(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.review(cx).await;
    app.hear(cx);
    std::fs::write(
        app.dir.path().join("config").join(POLICY_FILE),
        br#"{"version":1,"defaults":{"edits.propose":"deny"}}"#,
    )
    .unwrap();
    app.click(cx, "extension-apply");
    assert_eq!(app.approvals(cx), 0);
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_window_closed_with_completed_event_queued(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let selected = app.selected_ids(cx);
    let (revision, ids) = child.read(cx, &selected);
    assert_eq!(child.propose(cx, revision, ids), Some(Answer::Accepted));
    act(cx, app.handle, |window, _| {
        child.events.try_send(Ok(HostEvent::Completed)).unwrap();
        window.remove_window();
    });
    cx.run_until_parked();
    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
    cx.update(|cx| assert!(app.view.read(cx).extensions.review.is_none()));
}

#[gpui_kit::test]
async fn extension_failed_command_does_not_offer_retry_in_a_new_song(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    child.send(cx, Err(HostError::Timeout));
    assert!(app.shows(cx, "extension-retry"));
    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |owner, cx| {
            owner.replace_session(foil_project::session::Session::empty(), None, w, cx);
            owner.side(Some(crate::layout::Side::Tools), w, cx);
        });
    });
    assert!(!app.shows(cx, "extension-retry"));
    assert!(!app.shows(cx, "extension-status"));
}

#[gpui_kit::test]
async fn extension_changed_archive_requires_separate_allow_and_cancels_cleanly(
    cx: &mut TestAppContext,
) {
    let app = ToolApp::open(cx).await;
    let old = cx.update(|cx| app.view.read(cx).extensions.records[TOOL].revision);
    let mut bytes = package_as(TOOL);
    // A different valid ZIP comment changes the digest, not the ID or package version.
    let end = bytes.len();
    assert_eq!(&bytes[end - 2..], &[0, 0]);
    bytes[end - 2] = 1;
    bytes.push(b'x');
    let path = app.dir.path().join("replacement.foil-ext");
    std::fs::write(&path, &bytes).unwrap();
    let mut policy = Policy::default();
    policy.set(
        &Scope::Command(command_key()),
        Capability::ReadNotes,
        Some(Rule::Allow),
    );
    std::fs::write(
        app.dir.path().join("config").join(POLICY_FILE),
        policy.to_bytes().unwrap(),
    )
    .unwrap();
    act(cx, app.handle, |w, cx| {
        app.view
            .update(cx, |owner, cx| owner.start_test_policy_watch(w, cx));
    });
    cx.run_until_parked();
    choose_view(cx, app.handle, "Settings…").await;
    app.click(cx, "settings-extensions");
    app.click(cx, "extensions-install");
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.run_until_parked();
    assert!(act(cx, app.handle, |w, _| w
        .find("extensions-confirm")
        .disabled()
        == Some(true)));
    app.click(cx, "extensions-allow-existing");
    assert!(act(cx, app.handle, |w, _| w
        .find("extensions-confirm")
        .disabled()
        != Some(true)));
    app.click(cx, "extensions-cancel");
    cx.update(|cx| {
        let state = &app.view.read(cx).extensions;
        let record = state.records[TOOL].record.as_ref().unwrap();
        assert_ne!(record.digest(), foil_extensions::Revision::of(&bytes));
        assert_eq!(state.records[TOOL].revision, old);
        assert!(state.catalog.get(record.id()).unwrap().enabled());
    });
}

#[gpui_kit::test]
async fn extension_discard_leaves_the_song_and_frees_the_next_run(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let revision = app.revision(cx);
    app.review(cx).await;
    app.click(cx, "extension-discard");
    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!((app.notes(cx), app.revision(cx)), (original, revision));

    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    child.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_disabled_in_the_manager_stops_its_run_and_leaves_the_song(
    cx: &mut TestAppContext,
) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");

    choose_view(cx, app.handle, "Settings…").await;
    app.click(cx, "settings-extensions");
    app.click(cx, "extension-tool-toggle-studio.transpose");
    assert!(child.stopped());

    app.close_settings(cx);
    assert!(!app.shows(cx, "piano-extension-menu"));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_allowed_always_starts_the_run_it_was_asked_for_and_stays_allowed(
    cx: &mut TestAppContext,
) {
    let app = ToolApp::open(cx).await;
    let first = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-always");
    // Saving the rule must not count as a change that ends the call that saved it.
    let ids = app.selected_ids(cx);
    first.read(cx, &ids);
    first.send(cx, Ok(HostEvent::Completed));

    let file = std::fs::read(app.dir.path().join("config").join(POLICY_FILE)).unwrap();
    let rules = Policy::parse(&file).unwrap();
    for capability in [Capability::ReadNotes, Capability::ProposeEdits] {
        assert_eq!(rules.resolve(&command_key(), capability).rule, Rule::Allow);
    }
    let second = app.host(cx);
    app.invoke(cx);
    assert!(!app.shows(cx, "extension-consent"));
    second.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_proposal_that_would_overlap_is_refused_whole(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    act(cx, app.handle, |w, cx| {
        // Two semitones above the first selected note, at its time.
        piano::add_note(w, cx, NOTES[0].0, NOTES[0].1 + 2, SPAN);
        w.click("piano-prevent-overlap", cx);
        click_note(w, cx, 0, false);
        click_note(w, cx, 1, true);
    });
    cx.run_until_parked();
    let original = app.notes(cx);
    let mut selected: Vec<_> = original
        .iter()
        .filter(|note| [NOTES[0].1, NOTES[1].1].contains(&note.pitch))
        .map(|note| note.id.0)
        .collect();
    selected.sort_unstable();

    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let (base_revision, note_ids) = child.read(cx, &selected);
    let answer = child.send(
        cx,
        Ok(HostEvent::Propose(ProposalInput {
            base_revision,
            operations: vec![Operation::Transpose {
                note_ids,
                semitones: 2,
            }],
        })),
    );

    assert!(!matches!(answer, Some(Answer::Accepted)));
    child.send(cx, Ok(HostEvent::Completed));
    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
}

#[gpui_kit::test]
async fn extension_panel_opens_without_running_and_its_button_asks_first(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let revision = app.revision(cx);
    let child = app.host(cx);
    app.open_panel(cx);
    assert!(app.shows(cx, "extension-panel"));
    assert!(!app.shows(cx, "extension-consent"));
    assert!(app.not_submitted(cx));
    assert_eq!(app.revision(cx), revision);

    app.click(cx, RUN);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    child.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_palette_runs_the_searched_command_from_the_keyboard(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let child = app.host(cx);
    app.palette(cx);
    assert!(app.shows(cx, ROW));
    assert!(app.not_submitted(cx), "opening the palette must not run");

    act(cx, app.handle, |w, cx| w.press("escape", cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-palette"));

    app.palette(cx);
    act(cx, app.handle, |w, cx| {
        w.input("zzz", cx);
    });
    cx.run_until_parked();
    assert!(!app.shows(cx, ROW));
    assert!(app.shows(cx, "extension-palette-no-match"));
    act(cx, app.handle, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-consent"));

    act(cx, app.handle, |w, cx| {
        w.press("secondary-a", cx);
        w.input("octave", cx);
    });
    cx.run_until_parked();
    act(cx, app.handle, |w, cx| w.press("enter", cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-palette"));
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    child.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_panic_works_over_the_palette_and_runs_nothing(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let _child = app.host(cx);
    app.palette(cx);
    act(cx, app.handle, |w, cx| w.press("ctrl-shift-.", cx));
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(
            app.view
                .read(cx)
                .audio
                .as_ref()
                .unwrap()
                .status
                .panic_latched
        );
    });
    assert!(app.not_submitted(cx));
}

#[gpui_kit::test]
async fn extension_shortcut_assigned_by_the_user_asks_like_any_other_invocation(
    cx: &mut TestAppContext,
) {
    let app = ToolApp::open(cx).await;
    let child = app.host(cx);

    // Nothing is bound until the user binds it.
    act(cx, app.handle, |w, cx| w.press(SHORTCUT, cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-consent"));

    app.bind_u(cx).await;
    // A question already open owns the keyboard.
    app.palette(cx);
    act(cx, app.handle, |w, cx| w.press(SHORTCUT, cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-consent"));
    act(cx, app.handle, |w, cx| w.press("escape", cx));
    cx.run_until_parked();

    act(cx, app.handle, |w, cx| w.press(SHORTCUT, cx));
    cx.run_until_parked();
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    child.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_shortcut_taken_by_one_tool_is_refused_to_another(cx: &mut TestAppContext) {
    let app = ToolApp::open_with(cx, &["studio.other"]).await;
    app.bind_u(cx).await;

    choose_view(cx, app.handle, "Settings…").await;
    app.click(cx, "settings-extensions");
    act(cx, app.handle, |w, cx| {
        w.click("extension-shortcut-studio.other/upOctave", cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("No shortcut").is_some());
        assert!(
            menu.try_find_by_label(SHORTCUT_ITEM).is_none(),
            "a taken chord is listed only with the reason it cannot be chosen"
        );
    });
}

#[gpui_kit::test]
async fn extension_disabled_tool_leaves_no_surface_behind(cx: &mut TestAppContext) {
    surfaces_removed(cx, "extension-tool-toggle-studio.transpose").await;
}

#[gpui_kit::test]
async fn extension_removed_tool_leaves_no_surface_behind(cx: &mut TestAppContext) {
    surfaces_removed(cx, "extension-tool-remove-studio.transpose").await;
}

async fn surfaces_removed(cx: &mut TestAppContext, action: &'static str) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.bind_u(cx).await;
    app.open_panel(cx);
    let _child = app.host(cx);

    choose_view(cx, app.handle, "Settings…").await;
    app.click(cx, "settings-extensions");
    app.click(cx, action);
    app.close_settings(cx);

    assert!(!app.shows(cx, "extension-panel"));
    assert!(!app.shows(cx, VIEW_TAB));
    act(cx, app.handle, |w, cx| w.press(SHORTCUT, cx));
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-consent"));
    app.palette(cx);
    assert!(!app.shows(cx, ROW));
    assert!(app.shows(cx, "extension-palette-empty"));
    assert!(app.not_submitted(cx));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_views_that_do_not_fit_stay_reachable_from_the_overflow(cx: &mut TestAppContext) {
    let others: Vec<String> = (0..7).map(|n| format!("studio.copy{n}")).collect();
    let others: Vec<&str> = others.iter().map(String::as_str).collect();
    let app = ToolApp::open_with(cx, &others).await;
    let child = app.host(cx);
    assert!(app.shows(cx, "side-overflow"));

    act(cx, app.handle, |w, cx| {
        w.click("side-overflow", cx);
        select_menu_item(w, cx, VIEW_ITEM);
    });
    cx.run_until_parked();
    assert!(app.shows(cx, "extension-panel"));
    assert!(app.not_submitted(cx));
    app.click(cx, RUN);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    child.read(cx, &ids);
}

#[gpui_kit::test]
async fn extension_palette_first_escape_only_ends_hangul_composition(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let _child = app.host(cx);
    app.palette(cx);
    act(cx, app.handle, |w, cx| {
        let input = app.view.read(cx).test_extension_search().unwrap();
        let bounds = w.find("extension-search").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    assert!(app.shows(cx, "extension-palette"));
    act(cx, app.handle, |w, cx| {
        let input = app.view.read(cx).test_extension_search().unwrap();
        assert!(!input.read(cx).is_composing());
        w.press("escape", cx);
    });
    cx.run_until_parked();
    assert!(!app.shows(cx, "extension-palette"));
    assert!(app.not_submitted(cx));
}
