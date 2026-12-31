//! What must still hold between a run's start and Apply: its selection, the overlap setting and
//! an audible target.

use foil_project::session::midi::{MidiClipInput, MidiEdit, MidiOp, NoteInput};

use super::*;
use crate::messages::{Message, extensions as messages};

/// Runs the command up to an accepted proposal, leaving the child to finish.
fn accepted(app: &ToolApp, cx: &mut TestAppContext) -> Child {
    let child = app.host(cx);
    app.invoke(cx);
    app.click(cx, "extension-allow-once");
    let ids = app.selected_ids(cx);
    let (revision, ids) = child.read(cx, &ids);
    assert_eq!(child.propose(cx, revision, ids), Some(Answer::Accepted));
    child
}

fn assert_blocked_by(app: &ToolApp, cx: &mut TestAppContext, reason: Message) {
    assert!(!app.can_apply(cx));
    act(cx, app.handle, |w, cx| {
        assert_eq!(label(w, "extension-apply-blocked"), reason.text(cx));
    });
}

#[gpui_kit::test]
async fn extension_selection_changed_after_acceptance_opens_no_review(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    let child = accepted(&app, cx);
    act(cx, app.handle, |w, cx| click_note(w, cx, 2, true));
    child.send(cx, Ok(HostEvent::Completed));

    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.notes(cx), original);
}

#[gpui_kit::test]
async fn extension_selection_changed_during_review_keeps_the_target(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    app.review(cx).await;
    app.hear(cx);
    act(cx, app.handle, |w, cx| click_note(w, cx, 2, true));
    cx.run_until_parked();
    app.click(cx, "extension-apply");

    assert_eq!(pitches(&app.notes(cx)), [72, 76, 67]);
    assert_eq!(app.approvals(cx), 1);
}

#[gpui_kit::test]
async fn extension_overlap_toggled_during_a_run_opens_no_review(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    let child = accepted(&app, cx);
    app.click(cx, "piano-prevent-overlap");
    child.send(cx, Ok(HostEvent::Completed));

    assert!(!app.shows(cx, "extension-apply"));
    assert_eq!(app.approvals(cx), 0);
}

#[gpui_kit::test]
async fn extension_overlap_toggled_while_applying_changes_nothing(cx: &mut TestAppContext) {
    let mut app = ToolApp::open(cx).await;
    let original = app.notes(cx);
    app.review(cx).await;
    app.hear(cx);
    act(cx, app.handle, |w, cx| {
        w.click("extension-apply", cx);
        w.click("piano-prevent-overlap", cx);
    });
    cx.run_until_parked();

    assert_eq!(app.notes(cx), original);
    assert_eq!(app.approvals(cx), 0);
    assert_blocked_by(&app, cx, messages::invoke::OVERLAP_CHANGED);
}

#[gpui_kit::test]
async fn extension_muted_target_blocks_apply(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |app, cx| {
            let target = app.session.clips()[0].channel();
            app.execute(Command::Mute(target), w, cx);
        });
    });
    cx.run_until_parked();
    app.review(cx).await;

    assert_blocked_by(&app, cx, messages::review::TARGET_EXCLUDED);
}

#[gpui_kit::test]
async fn extension_muted_master_blocks_apply(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |app, cx| {
            app.execute(Command::Mute(ChannelId::Master), w, cx);
        });
    });
    cx.run_until_parked();
    app.review(cx).await;

    assert_blocked_by(&app, cx, crate::messages::assistant::MASTER_MUTED);
}

#[gpui_kit::test]
async fn extension_target_outside_another_tracks_solo_blocks_apply(cx: &mut TestAppContext) {
    let app = ToolApp::open(cx).await;
    act(cx, app.handle, |w, cx| {
        app.view.update(cx, |app, cx| {
            let target = app.session.clips()[0].channel();
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::AddTrack {
                    name: "Other".into(),
                    clips: vec![MidiClipInput::new(
                        "Other",
                        0,
                        4 * MIDI_PPQ,
                        vec![NoteInput::new(0, 48, 0, MIDI_PPQ, 96)],
                        Vec::new(),
                    )],
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
            let other = app
                .session
                .clips()
                .iter()
                .find(|clip| clip.channel() != target)
                .unwrap()
                .channel();
            app.execute(Command::Solo(other), w, cx);
            app.select_channel(target, w, cx);
        });
    });
    cx.run_until_parked();
    act(cx, app.handle, |w, cx| {
        click_note(w, cx, 0, false);
        click_note(w, cx, 1, true);
    });
    cx.run_until_parked();
    app.review(cx).await;

    assert_blocked_by(&app, cx, messages::review::TARGET_EXCLUDED);
}
