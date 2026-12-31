//! Beat grid drafts against late, cancelled and superseded analyses.
//!
//! Clicks stay inside one `act`, so the analysis they start cannot finish between them.

use foil_project::session::live::{Analysis, BeatMap, KeyMode};

use super::*;

/// Twelve seconds of a C major chord under accented 120 BPM clicks, so that both the beats and
/// the key can be measured.
fn pulsed(dir: &Path) -> PathBuf {
    let path = signal_wav(dir, "pulsed.wav", RATE, 12 * RATE, Some(0));
    let mut bytes = std::fs::read(&path).unwrap();
    let beat = RATE as usize / 2;
    let burst = RATE as usize * 12 / 1000;
    let tone = |frequency: f64, index: usize| {
        (std::f64::consts::TAU * frequency * index as f64 / f64::from(RATE)).sin()
    };
    for (index, sample) in bytes[44..].as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let mut value =
            0.06 * (tone(261.63, index) + 0.7 * tone(329.63, index) + 0.85 * tone(392., index));
        if index % beat < burst {
            let accent = if index / beat % 4 == 0 { 0.7 } else { 0.4 };
            value += accent * tone(1046.5, index % beat);
        }
        sample.copy_from_slice(&((value * f64::from(i16::MAX)) as i16).to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

fn stored(rig: &Rig, cx: &mut TestAppContext) -> Vec<Analysis> {
    rig.read(cx, |app, _| {
        let set = app.live.set().unwrap();
        set.songs()
            .iter()
            .map(|song| song.media().analysis().clone())
            .collect()
    })
}

fn nudged(analysis: &Analysis) -> BeatMap {
    let beats = analysis.beats.as_ref().unwrap();
    beats.nudge(beats.first_downbeat(), true).unwrap()
}

/// A tall window, so that the whole editor can be clicked, with `copies` of one file as songs.
async fn pulsed_set(rig: &mut Rig, cx: &mut TestAppContext, dir: &Path) -> Vec<SongId> {
    cx.simulate_window_resize(rig.h, size(px(1280.), px(2000.)));
    rig.create_set(cx, dir.join("Grid")).await;
    let file = pulsed(dir);
    let songs = rig.add(cx, vec![file.clone(), file]).await;
    rig.cue(cx, songs[0]);
    songs
}

fn editor_open(rig: &Rig, cx: &mut TestAppContext) -> bool {
    act(cx, rig.h, |w, _| w.try_find("live-grid-apply").is_some())
}

fn wait_analyzed(rig: &mut Rig, cx: &mut TestAppContext) {
    for _ in 0..64 {
        rig.settle(cx);
        let done = act(cx, rig.h, |w, _| {
            w.find("live-grid-apply").disabled() != Some(true)
        });
        if done {
            return;
        }
    }
    panic!("the analysis never finished");
}

fn apply(rig: &mut Rig, cx: &mut TestAppContext) {
    rig.click(cx, "live-grid-apply");
    wait_applied(rig, cx);
}

fn wait_applied(rig: &mut Rig, cx: &mut TestAppContext) {
    for _ in 0..64 {
        rig.settle(cx);
        if !editor_open(rig, cx) && rig.read(cx, |app, _| app.live.pending.is_none()) {
            return;
        }
    }
    panic!("the applied editor never closed");
}

#[gpui_kit::test]
async fn live_grid_late_analysis_keeps_what_was_changed_by_hand(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    pulsed_set(&mut rig, cx, dir.path()).await;
    let measured = stored(&rig, cx).remove(0);
    let key = measured.key.expect("the chord has a key");
    assert_eq!(
        (key.root, key.mode, key.estimated),
        (0, KeyMode::Major, true)
    );

    rig.click(cx, "live-grid");
    act(cx, rig.h, |w, cx| {
        w.click("live-grid-reanalyze", cx);
        w.render_frame(cx);
        w.click("live-beat-later", cx);
        w.click("live-key", cx);
        // The menu scrolls to the estimated key on open, above the first visible row.
        w.press("home", cx);
        w.press("enter", cx);
        w.render_frame(cx);
        assert_eq!(label(w, "live-key"), "Original key: Not set");
        assert_eq!(
            w.find("live-grid-apply").disabled(),
            Some(true),
            "still analyzing"
        );
    });
    wait_analyzed(&mut rig, cx);
    act(cx, rig.h, |w, _| {
        assert_eq!(
            w.find("live-grid-error").label().unwrap(),
            "Beat changes made during the analysis were kept."
        );
    });
    apply(&mut rig, cx);
    let kept = Analysis {
        key: None,
        beats: Some(nudged(&measured)),
    };
    assert_eq!(stored(&rig, cx), [kept.clone(), kept]);

    // Asked again with nothing touched, the measurement replaces the correction.
    rig.click(cx, "live-grid");
    rig.click(cx, "live-grid-reanalyze");
    wait_analyzed(&mut rig, cx);
    apply(&mut rig, cx);
    assert_eq!(stored(&rig, cx), [measured.clone(), measured]);
}

#[gpui_kit::test]
async fn live_grid_cancelled_analysis_never_reaches_a_later_draft(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    pulsed_set(&mut rig, cx, dir.path()).await;
    let measured = stored(&rig, cx).remove(0);

    rig.click(cx, "live-grid");
    act(cx, rig.h, |w, cx| {
        w.click("live-grid-reanalyze", cx);
        w.render_frame(cx);
        w.click("live-grid-cancel", cx);
        w.render_frame(cx);
        w.click("live-grid", cx);
        w.render_frame(cx);
        w.click("live-beat-later", cx);
    });
    rig.settle(cx);
    apply(&mut rig, cx);
    assert_eq!(stored(&rig, cx)[0].beats, Some(nudged(&measured)));
}

#[gpui_kit::test]
async fn live_grid_cannot_be_changed_or_dropped_while_applying(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    pulsed_set(&mut rig, cx, dir.path()).await;
    let measured = stored(&rig, cx).remove(0);

    rig.click(cx, "live-grid");
    rig.click(cx, "live-beat-later");
    let view = rig.view.clone();
    act(cx, rig.h, |w, cx| {
        w.click("live-grid-apply", cx);
        w.render_frame(cx);
        for id in [
            "live-beat-later",
            "live-grid-reanalyze",
            "live-grid-cancel",
            "live-grid",
        ] {
            assert_eq!(w.find(id).disabled(), Some(true), "{id}");
        }
        view.read(cx).live.focus.clone().focus(w, cx);
        w.render_frame(cx);
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(w.try_find("live-grid-cancel").is_some());
    });
    wait_applied(&mut rig, cx);
    assert!(rig.read(cx, |app, _| {
        !app.audio.as_ref().unwrap().status.panic_latched
    }));
    assert_eq!(stored(&rig, cx)[0].beats, Some(nudged(&measured)));
}

#[gpui_kit::test]
async fn live_grid_draft_follows_shared_media_and_ends_with_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let songs = pulsed_set(&mut rig, cx, dir.path()).await;
    let measured = stored(&rig, cx).remove(0);

    // Both songs play one file, so the draft stays when the other is chosen.
    rig.click(cx, "live-grid");
    rig.click(cx, "live-beat-later");
    rig.cue(cx, songs[1]);
    assert!(editor_open(&rig, cx));
    apply(&mut rig, cx);
    assert!(
        stored(&rig, cx)
            .iter()
            .all(|analysis| analysis.beats == Some(nudged(&measured)))
    );

    // An unapplied draft must not come back when the removed file is added again.
    rig.click(cx, "live-grid");
    rig.click(cx, "live-beat-later");
    for &song in &songs {
        rig.row_action(cx, song, "Remove…");
        rig.click(cx, "live-song-remove");
        rig.settle(cx);
    }
    assert!(rig.songs(cx).is_empty());
    let added = rig.add(cx, vec![dir.path().join("pulsed.wav")]).await;
    rig.cue(cx, added[0]);
    rig.settle(cx);
    assert!(!editor_open(&rig, cx));
    assert_eq!(stored(&rig, cx), [measured]);
}
