//! The rack panel: a draft stays with the preset and scene it was made for, the chain in use is
//! rebuilt only while stopped, and plug-in settings wait until the user takes or drops them.

use foil_project::session::{
    live::{RackSlot, SlotId},
    routing::{PluginKey, PluginState},
};

use super::*;

const SELECT_ALL: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};

/// Tall enough that no control of the panel is scrolled out of reach.
pub(super) fn tall(cx: &mut TestAppContext, rig: &Rig) {
    cx.simulate_window_resize(rig.h, size(px(1280.), px(2000.)));
    cx.run_until_parked();
}

pub(super) fn preset_of(rig: &Rig, cx: &mut TestAppContext, song: SongId) -> SongPreset {
    rig.read(cx, |app, _| {
        app.live.set().unwrap().song(song).unwrap().preset().clone()
    })
}

/// Replaces the text of one of the panel's numeric fields and leaves it focused.
pub(super) fn type_value(rig: &Rig, cx: &mut TestAppContext, id: impl Into<ElementId>, text: &str) {
    let id = id.into();
    act(cx, rig.h, |w, cx| {
        w.click(id, cx);
        w.press(SELECT_ALL, cx);
        w.input(text, cx);
    });
}

/// Selects `song` without moving focus, as when a preparation lands under a focused field.
pub(super) fn cue_under_focus(rig: &mut Rig, cx: &mut TestAppContext, song: SongId) {
    let view = rig.view.clone();
    act(cx, rig.h, |window, cx| {
        view.update(cx, |app, cx| app.cue_live_song(song, window, cx));
    });
    rig.wait_cued(cx, song);
}

/// A plug-in this computer does not have, so nothing here ever loads it.
fn external(state: &[u8]) -> PluginState {
    PluginState::new(
        PluginKey::Clap {
            id: "test.gone".into(),
            version: "1".into(),
            instrument: false,
        },
        "Gone",
        state.into(),
    )
}

pub(super) fn add_external(rig: &mut Rig, cx: &mut TestAppContext, song: SongId) -> SlotId {
    let song = rig.read(cx, |app, _| {
        app.live.set().unwrap().song(song).unwrap().clone()
    });
    let preset = song.preset();
    let slot = RackSlot {
        id: SlotId::new(),
        plugin: external(b""),
    };
    let id = slot.id;
    let mut inserts = preset.inserts().to_vec();
    inserts.push(slot);
    let preset = SongPreset::new(
        inserts,
        preset.reverb().clone(),
        preset.delay().clone(),
        preset.initial_scene(),
        preset.scenes().to_vec(),
    )
    .unwrap();
    rig.change(cx, LiveChange::ReplaceSong(song.with_preset(preset)));
    id
}

#[gpui_kit::test]
async fn live_effect_draft_never_reaches_another_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    let saved = [preset_of(&rig, cx, a), preset_of(&rig, cx, b)];
    rig.cue(cx, a);

    rig.click(cx, "live-reverb");
    type_value(&rig, cx, ("live-value-param", 0_u64), "90");
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-params-apply").is_some());
    });
    cue_under_focus(&mut rig, cx, b);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-params-apply").is_none());
    });
    // Coming back does not revive it.
    rig.cue(cx, a);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-params-apply").is_none());
    });
    assert_eq!([preset_of(&rig, cx, a), preset_of(&rig, cx, b)], saved);
}

#[gpui_kit::test]
async fn live_typed_level_stays_with_the_song_it_was_typed_for(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    let mic_db = |app: &FoilApp, _: &App| app.live.active.as_ref().unwrap().scene.mic_db;

    type_value(&rig, cx, "live-value-mic", "-24");
    cue_under_focus(&mut rig, cx, b);
    let view = rig.view.clone();
    act(cx, rig.h, |w, cx| {
        view.read(cx).live.focus.clone().focus(w, cx);
    });
    act(cx, rig.h, |_, _| {});
    assert_eq!(rig.read(cx, mic_db), 0.);

    type_value(&rig, cx, "live-value-mic", "-3");
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    assert_eq!(rig.read(cx, mic_db), -3.);
}

#[gpui_kit::test]
async fn live_scene_name_draft_is_dropped_with_its_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    rig.cue(cx, a);
    let revision = rig.revision(cx);

    rig.click(cx, "live-scene-new");
    act(cx, rig.h, |w, cx| w.input("Chorus", cx));
    cue_under_focus(&mut rig, cx, b);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-scene-name-save").is_none());
    });
    assert_eq!(rig.revision(cx), revision);
}

#[gpui_kit::test]
async fn live_pending_plugin_approval_cannot_start_the_previous_backing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    add_external(&mut rig, cx, b);
    rig.cue(cx, a);
    rig.mic_on(cx);
    rig.hears(cx, VOICE_A);
    rig.select(cx, b);
    rig.key(cx, "space");
    rig.hears(cx, VOICE_A);
    assert_eq!(rig.active(cx), Some(a));
    assert_eq!(rig.read(cx, |app, _| app.live.playback.blocked()), Some(b));
    act(cx, rig.h, |w, _| {
        assert_eq!(w.find("live-play").disabled(), Some(true))
    });
    rig.key(cx, "t");
    rig.hears(cx, VOICE_TALK);
    rig.select(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, VOICE_TALK + BACKING_A);
}

#[gpui_kit::test]
async fn live_plugin_exclusion_waits_for_the_backing_to_stop(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    let slot = add_external(&mut rig, cx, a);
    let without = format!("live-approval-without-{}", slot.0);
    let menu = format!("live-slot-more-{}", slot.0);

    rig.select(cx, a);
    rig.run(cx, 4);
    rig.click(cx, &without);
    rig.wait_cued(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);

    // Neither rebuilds the chain under a playing backing.
    rig.click(cx, "live-rack-retry");
    choose(cx, rig.h, &menu, "Include again");
    rig.click(cx, "live-current");
    rig.hears(cx, BACKING_A);

    rig.click(cx, "live-stop");
    rig.hears(cx, 0.);
    choose(cx, rig.h, &menu, "Include again");
    rig.run(cx, 4);
    // The slot is back and asks for approval before it can load.
    act(cx, rig.h, |w, _| {
        assert!(w.try_find(SharedString::from(without)).is_some());
    });
}

#[gpui_kit::test]
async fn live_plugin_settings_wait_for_their_own_song(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    tall(cx, &rig);
    let slot = add_external(&mut rig, cx, a);
    rig.cue(cx, b);
    let other = preset_of(&rig, cx, b);
    let edited = external(b"edited");
    let view = rig.view.clone();
    act(cx, rig.h, |_, cx| {
        view.update(cx, |app, cx| {
            app.stage_live_plugin_settings(a, slot, edited.clone(), cx);
        });
    });

    choose(cx, rig.h, "live-file", "Close set");
    rig.settle(cx);
    assert!(
        !cx.has_pending_prompt(),
        "resolve the plug-in edit before the save question"
    );
    assert!(rig.read(cx, |app, _| app.live.notice.contains("Apply or discard")));

    // Selecting another song, even one refused for want of approval, keeps the result.
    rig.select(cx, a);
    rig.run(cx, 4);
    rig.click(cx, "live-plugin-apply");
    assert_eq!(preset_of(&rig, cx, a).inserts()[0].plugin, edited);
    assert_eq!(preset_of(&rig, cx, b), other);
    act(cx, rig.h, |w, _| {
        assert!(w.try_find("live-plugin-apply").is_none());
    });
}
