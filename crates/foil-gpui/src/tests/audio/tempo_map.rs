use foil_project::{
    history::Edit,
    session::timing::{Marker, MarkerBase, MarkerTrack, TimingChange, TimingEdit},
};
use uuid::Uuid;

use super::*;

#[gpui_kit::test]
async fn tempo_map_marker_edit_and_undo_leave_the_playing_arrangement_installed(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    import_at_start(cx, h, &view, wav(dir.path(), "Bed.wav", 48_000, 240_000)).await;

    act(cx, h, |w, cx| w.click("play", cx));
    let heard = render(&mut output, 24_000);
    assert!(heard > 0.);
    awaiting_playback(cx, h, &view, 1.).await;
    let installed = cx.update(|cx| {
        let app = view.read(cx);
        (
            app.session.structure_revision(),
            app.audio.as_ref().unwrap().status.structure,
        )
    });

    act(cx, h, |window, cx| {
        view.update(cx, |app, cx| {
            let marker = Marker::new(Uuid::from_u128(1), "Chorus".into(), 3840).unwrap();
            let markers = MarkerTrack::new(MarkerBase::Musical, vec![marker]).unwrap();
            let edit = TimingEdit::new(&app.session, TimingChange::Markers(markers)).unwrap();
            app.execute(Command::Timing(Box::new(edit)), window, cx);
        });
    });
    cx.run_until_parked();

    let assert_uninterrupted = |cx: &mut TestAppContext, markers: usize| {
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.session.markers().items().len(), markers);
            assert!(app.transport.playing);
            let status = &app.audio.as_ref().unwrap().status;
            assert_eq!(status.state, PlaybackState::Playing);
            assert_eq!(
                (app.session.structure_revision(), status.structure),
                installed
            );
        });
    };
    assert_uninterrupted(cx, 1);
    assert!(matches!(
        cx.update(|cx| view.read(cx).session.history().past().last().cloned()),
        Some(Edit::Markers(_))
    ));
    assert_eq!(render(&mut output, 24_000), heard);
    awaiting_playback(cx, h, &view, 2.).await;

    act(cx, h, |w, cx| w.press(UNDO, cx));
    cx.run_until_parked();
    assert_uninterrupted(cx, 0);
    assert_eq!(render(&mut output, 24_000), heard);
    awaiting_playback(cx, h, &view, 3.).await;
}
