//! Selection, Play and preset edits when a step fails, is late or overlaps another one.

use foil_audio::live::LiveCommand;

use super::*;

impl Rig {
    /// Clicks without waiting for anything the click started.
    fn click_now(&self, cx: &mut TestAppContext, id: &str) {
        let id = SharedString::from(id.to_owned());
        act(cx, self.h, |w, cx| w.click(id, cx));
    }

    /// Leaves an open, stopped engine holding the current song.
    fn open_stream(&mut self, cx: &mut TestAppContext) {
        self.click(cx, "live-play");
        self.hears(cx, BACKING_A);
        self.click(cx, "live-stop");
        self.hears(cx, 0.);
    }

    fn apply(&self, cx: &mut TestAppContext, change: LiveChange) {
        let view = self.view.clone();
        act(cx, self.h, |window, cx| {
            view.update(cx, |app, cx| app.live_change(change, window, cx));
        });
    }

    fn song(&self, cx: &mut TestAppContext, id: SongId) -> LiveSong {
        self.read(cx, |app, _| {
            app.live.set().unwrap().song(id).unwrap().clone()
        })
    }
}

#[gpui_kit::test]
async fn live_a_selection_the_engine_refused_never_plays_the_previous_song(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.open_stream(cx);

    // Without a pump nothing drains the command queue, so the cue of B does not fit.
    cx.update(|cx| {
        rig.view
            .update(cx, |app, cx| while app.live_send(LiveCommand::Pause, cx) {});
    });
    rig.select(cx, b);
    cx.run_until_parked();
    assert_eq!(rig.active(cx), Some(a));
    assert!(rig.read(cx, |app, cx| {
        app.live.pending.is_none()
            && app.live.playback.problem(b).is_some()
            && app.live_play_blocked(cx).is_some()
    }));
    rig.hears(cx, 0.);
    rig.key(cx, "space");
    rig.hears(cx, 0.);

    // Choosing the song in use again is the explicit way back to it.
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);
}

#[gpui_kit::test]
async fn live_play_pressed_before_the_engine_confirms_the_song_still_starts_it(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.open_stream(cx);

    let media = dir.path().join("Friday/media");
    let away = dir.path().join("Friday/away");
    std::fs::rename(&media, &away).unwrap();
    rig.cue(cx, b);
    rig.hears(cx, 0.);
    std::fs::rename(&away, &media).unwrap();

    // A missing-file retry only prepares. It is not permission to play.
    rig.click_now(cx, "live-play");
    cx.run_until_parked();
    rig.wait_cued(cx, b);
    rig.hears(cx, 0.);

    // Release the prepared handle without advancing the callback. A Play on the unloaded
    // song must wait for the fresh rack, even when the backing finishes first.
    cx.update(|cx| rig.view.update(cx, |app, _| app.unload_live_backing()));
    rig.click_now(cx, "live-play");
    cx.run_until_parked();
    assert!(rig.read(cx, |app, _| app.live.pending.is_some()
        && app.live.playing()));
    rig.hears(cx, BACKING_B);
}

#[gpui_kit::test]
async fn live_an_edit_still_preparing_holds_the_selection_until_it_is_saved(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);

    let edited = rig.song(cx, a).with_semitones(2).unwrap();
    rig.apply(cx, LiveChange::ReplaceSong(edited));
    rig.click_now(cx, &format!("live-song-{}", b.0));
    assert!(rig.read(cx, |app, _| {
        app.live.applying_edit() && !app.live.notice.is_empty()
    }));
    assert_eq!(rig.song(cx, a).semitones(), 0, "nothing is prepared yet");
    rig.wait_cued(cx, a);
    assert!(rig.read(cx, |app, _| !app.live.applying_edit()));
    assert_eq!(rig.song(cx, a).semitones(), 2);

    // While B is prepared its name may change, but not the sound of the song still in use.
    rig.select(cx, b);
    let renamed = rig.song(cx, b).with_name("Encore").unwrap();
    rig.apply(cx, LiveChange::ReplaceSong(renamed));
    let refused = rig.song(cx, a).with_semitones(-2).unwrap();
    rig.apply(cx, LiveChange::ReplaceSong(refused));
    assert_eq!(rig.song(cx, a).semitones(), 2);
    rig.wait_cued(cx, b);
    assert_eq!(rig.song(cx, b).name(), "Encore");
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_B);
}

#[gpui_kit::test]
async fn live_the_mic_alone_brings_the_current_preset_back_after_leaving_live(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    // The input is chosen before leaving: changing it later would prepare the song anyway.
    rig.mic_on(cx);
    rig.hears(cx, VOICE_A);
    rig.click(cx, "live-mic");
    rig.hears(cx, 0.);
    rig.click(cx, "workspace-arrange");
    rig.click(cx, "workspace-live");

    rig.click(cx, "live-mic");
    rig.click(cx, "live-mic-confirm");
    rig.run(cx, 8);
    rig.click(cx, "live-devices-close");
    rig.hears(cx, VOICE_A);
    assert_eq!(rig.output.input_starts(), 2);
}

#[gpui_kit::test]
async fn live_play_during_the_stop_fade_does_not_restart_the_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);

    rig.click(cx, "live-stop");
    rig.run(cx, 1);
    assert!(rig.read(cx, |app, _| app.live.stopping()));
    rig.key(cx, "space");
    rig.hears(cx, 0.);
}
