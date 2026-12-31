//! Live Set through its real controls, judged by what the manual output actually renders.
//!
//! The backing files are constant levels and the microphone is a constant signal, so every
//! rendered sample says which backing, which vocal preset and whether Talk is heard.

use foil_audio::InputAccess;
use foil_project::session::live::{
    LiveChange, LiveSong, Scene, SongId, SongPreset, TalkPreset, VocalPreset,
};
use gpui_kit::{
    KeyDownEvent, Keystroke,
    component::{WindowExt as _, input::AnyInputState},
};

use super::*;

mod consent;
mod grid;
mod pitch;
mod playback;
mod rack;
mod reconnect;
mod soundcheck;

const RATE: u32 = 48_000;
const BLOCK: usize = 128;
/// Enough blocks for a new rack to warm up and every gain ramp to finish.
const SETTLE: usize = 200;
const MIC: f32 = 0.1;
/// `MIC` at the -6 dB of song A's scene, 0 dB of song B's and -12 dB of the talk preset.
const VOICE_A: f32 = 0.050_119;
const VOICE_B: f32 = 0.1;
const VOICE_TALK: f32 = 0.025_119;
const BACKING_A: f32 = 0.25;
const BACKING_B: f32 = 0.125;
const SECONDARY_S: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};

struct Rig {
    h: AnyWindowHandle,
    view: Entity<FoilApp>,
    output: ManualOutput,
    /// Frames the microphone has captured so far.
    captured: u64,
}

async fn rig(cx: &mut TestAppContext) -> Rig {
    let (h, view, output) = open_manual(cx).await;
    set_locale(cx, "en-US");
    cx.update(|cx| {
        view.update(cx, |app, _| {
            app.live.playback.manual = true;
            app.live.devices.access = Some(Box::new(|| {
                let (send, receive) = async_channel::bounded(1);
                send.try_send(Ok(InputAccess::Ready)).unwrap();
                receive
            }));
        });
    });
    act(cx, h, |w, cx| w.click("workspace-live", cx));
    assert!(cx.update(|cx| view.read(cx).live.visible));
    Rig {
        h,
        view,
        output,
        captured: 0,
    }
}

impl Rig {
    fn read<T>(&self, cx: &mut TestAppContext, read: impl FnOnce(&FoilApp, &App) -> T) -> T {
        cx.update(|cx| read(self.view.read(cx), cx))
    }

    fn click(&self, cx: &mut TestAppContext, id: &str) {
        let id = SharedString::from(id.to_owned());
        act(cx, self.h, |w, cx| w.click(id, cx));
    }

    /// A key pressed on the Live body, wherever the last click left focus.
    fn key(&self, cx: &mut TestAppContext, key: &str) {
        let view = self.view.clone();
        act(cx, self.h, |w, cx| {
            view.read(cx).live.focus.clone().focus(w, cx);
            w.render_frame(cx);
            w.press(key, cx);
        });
    }

    fn settle(&mut self, cx: &mut TestAppContext) {
        pump(&mut self.output);
        cx.run_until_parked();
        pump(&mut self.output);
        cx.run_until_parked();
    }

    /// Feeds the microphone and renders, returning the left channel.
    fn run(&mut self, cx: &mut TestAppContext, blocks: usize) -> Vec<f32> {
        let mut heard = Vec::with_capacity(blocks * BLOCK);
        let mut out = [0.; BLOCK * 2];
        for _ in 0..blocks {
            self.settle(cx);
            let capture_ns = self.captured * 1_000_000_000 / u64::from(RATE);
            self.output.capture_at(&[MIC; BLOCK], 1, capture_ns);
            self.captured += BLOCK as u64;
            self.output.render(&mut out, 2);
            heard.extend(out.iter().step_by(2));
        }
        self.settle(cx);
        heard
    }

    fn level(&mut self, cx: &mut TestAppContext) -> f32 {
        *self.run(cx, SETTLE).last().unwrap()
    }

    #[track_caller]
    fn hears(&mut self, cx: &mut TestAppContext, expected: f32) {
        let level = self.level(cx);
        assert!(
            (level - expected).abs() < 0.002,
            "expected {expected}, rendered {level}"
        );
    }

    fn songs(&self, cx: &mut TestAppContext) -> Vec<SongId> {
        self.read(cx, |app, _| {
            app.live
                .set()
                .unwrap()
                .songs()
                .iter()
                .map(LiveSong::id)
                .collect()
        })
    }

    fn revision(&self, cx: &mut TestAppContext) -> u64 {
        self.read(cx, |app, _| app.live.set().unwrap().revision())
    }

    fn active(&self, cx: &mut TestAppContext) -> Option<SongId> {
        self.read(cx, |app, _| app.live.active.as_ref().map(|song| song.id))
    }

    fn select(&self, cx: &mut TestAppContext, song: SongId) {
        self.click(cx, &format!("live-song-{}", song.0));
    }

    /// Selects a song and waits until both its rack and its backing are current.
    fn cue(&mut self, cx: &mut TestAppContext, song: SongId) {
        self.select(cx, song);
        self.wait_cued(cx, song);
    }

    fn wait_cued(&mut self, cx: &mut TestAppContext, song: SongId) {
        for _ in 0..64 {
            self.run(cx, 1);
            let cued = self.read(cx, |app, _| {
                app.live.pending.is_none() && app.live.active.as_ref().is_some_and(|a| a.id == song)
            });
            if cued {
                return;
            }
        }
        panic!("the song was never cued");
    }

    async fn create_set(&mut self, cx: &mut TestAppContext, chosen: PathBuf) {
        self.click(cx, "live-new");
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| Some(chosen));
        let view = self.view.clone();
        cx.wait_for(self.h, TIMEOUT, |_, cx| {
            let live = &view.read(cx).live;
            live.document.is_some() && !live.busy()
        })
        .await;
    }

    async fn add(&mut self, cx: &mut TestAppContext, files: Vec<PathBuf>) -> Vec<SongId> {
        let count = self.songs(cx).len() + files.len();
        self.click(cx, "live-add");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.multiple);
            Some(files)
        });
        let view = self.view.clone();
        cx.wait_for(self.h, TIMEOUT, |_, cx| {
            let live = &view.read(cx).live;
            !live.busy() && live.set().is_some_and(|set| set.songs().len() == count)
        })
        .await;
        self.songs(cx)
    }

    fn change(&mut self, cx: &mut TestAppContext, change: LiveChange) {
        let view = self.view.clone();
        act(cx, self.h, |window, cx| {
            view.update(cx, |app, cx| app.live_change(change, window, cx));
        });
        self.settle(cx);
    }

    /// Two songs with distinct backing levels and vocal gains, and a third gain for Talk.
    async fn two_songs(&mut self, cx: &mut TestAppContext, dir: &Path) -> (SongId, SongId) {
        self.create_set(cx, dir.join("Friday")).await;
        let a = signal_wav(dir, "A.wav", RATE, 2 * RATE, Some(8192));
        let b = signal_wav(dir, "B.wav", RATE, 2 * RATE, Some(4096));
        let songs = self.add(cx, vec![a, b]).await;
        for (&id, mic_db) in songs.iter().zip([-6., 0.]) {
            let song = self.read(cx, |app, _| {
                app.live.set().unwrap().song(id).unwrap().clone()
            });
            let preset = song.preset();
            let mut scene: Scene = preset.scene(preset.initial_scene()).unwrap().clone();
            scene.mic_db = mic_db;
            let preset = SongPreset::new(
                preset.inserts().to_vec(),
                preset.reverb().clone(),
                preset.delay().clone(),
                scene.id,
                vec![scene],
            )
            .unwrap();
            self.change(cx, LiveChange::ReplaceSong(song.with_preset(preset)));
        }
        let talk = TalkPreset::new(Vec::new(), -12.).unwrap();
        self.change(cx, LiveChange::SetTalk(VocalPreset::Talk(talk)));
        (songs[0], songs[1])
    }

    fn request_mic(&mut self, cx: &mut TestAppContext) {
        self.click(cx, "live-devices");
        self.settle(cx);
        let input = self.read(cx, |app, _| {
            let catalog = &app.audio.as_ref().unwrap().status.input_catalog;
            catalog.label(&catalog.devices[0].id).unwrap()
        });
        choose(cx, self.h, "live-input-device", &input);
        choose(cx, self.h, "live-input-channel", "Mono 1");
        self.click(cx, "live-devices-mic");
        assert_eq!(self.output.input_starts(), 0, "consent comes first");
        self.click(cx, "live-mic-confirm");
        self.run(cx, 8);
    }

    fn mic_on(&mut self, cx: &mut TestAppContext) {
        self.request_mic(cx);
        self.click(cx, "live-devices-close");
        assert_eq!(self.output.input_starts(), 1);
    }

    fn row_action(&mut self, cx: &mut TestAppContext, song: SongId, item: &str) {
        choose(cx, self.h, &format!("live-song-menu-{}", song.0), item);
        self.settle(cx);
    }
}

#[gpui_kit::test]
async fn live_denial_and_first_grant_never_open_capture(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Speech")).await;
    for granted in [false, true] {
        cx.update(|cx| {
            rig.view.update(cx, |app, _| {
                app.live.devices.access = Some(Box::new(move || {
                    let (send, receive) = async_channel::bounded(1);
                    let access = if granted {
                        Ok(InputAccess::PromptGranted)
                    } else {
                        Err(foil_audio::InputAccessError::Denied)
                    };
                    send.try_send(access).unwrap();
                    receive
                }));
            })
        });
        rig.request_mic(cx);
        rig.click(cx, "live-devices-close");
        rig.key(cx, "t");
        rig.settle(cx);
        assert_eq!(rig.output.input_starts(), 0);
        assert_eq!(rig.output.output_starts(), 0);
        assert!(!rig.read(cx, |app, _| app.live.mic_on()));
    }
}

#[gpui_kit::test]
async fn live_dismissed_permission_cannot_turn_on_the_mic(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Speech")).await;
    for escape in [false, true] {
        let (send, receive) = async_channel::bounded(1);
        cx.update(|cx| {
            rig.view.update(cx, |app, _| {
                app.live.devices.access = Some(Box::new(move || receive.clone()));
            })
        });
        rig.request_mic(cx);
        assert!(rig.read(cx, |app, _| app.live.devices.visible));
        if escape {
            rig.key(cx, "escape");
        } else {
            rig.click(cx, "live-devices-close");
        }
        assert!(!rig.read(cx, |app, _| app.live.devices.visible));
        // Even if permission becomes ready before the next turn of the executor.
        send.try_send(Ok(InputAccess::Ready)).ok();
        rig.run(cx, 8);
        assert_eq!(rig.output.input_starts(), 0);
        assert_eq!(rig.output.output_starts(), 0);
        assert!(!rig.read(cx, |app, _| app.live.mic_on()));
    }
}

#[gpui_kit::test]
async fn live_quit_during_first_play_cancels_connection_before_arrange_prompt(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.click(cx, "workspace-arrange");
    act(cx, rig.h, mute_master);
    rig.click(cx, "workspace-live");
    let (song, _) = rig.two_songs(cx, dir.path()).await;
    rig.key(cx, SECONDARY_S);
    cx.wait_for(rig.h, TIMEOUT, |_, cx| !rig.view.read(cx).live.busy())
        .await;
    rig.cue(cx, song);
    let starts = rig.output.output_starts();
    let view = rig.view.clone();
    act(cx, rig.h, |w, cx| {
        w.click("live-play", cx);
        view.update(cx, |app, cx| {
            assert!(app.live.playing() && app.live.port.is_none());
            assert!(!app.should_close(w, cx));
        });
    });
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    rig.run(cx, 16);
    assert!(rig.read(cx, |app, _| app.session.dirty()
        && !app.live.visible
        && app.live.port.is_none()));
    assert_eq!(rig.output.output_starts(), starts);
    assert_eq!(rig.output.input_starts(), 0);
}

#[gpui_kit::test]
async fn live_late_picker_cannot_import_into_a_closed_set(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Late")).await;
    rig.click(cx, "live-add");
    assert!(cx.did_prompt_for_paths());
    act(cx, rig.h, |window, _| window.remove_window());
    cx.run_until_parked();
    let source = wav(dir.path(), "Late.wav", RATE, RATE);
    cx.simulate_path_prompt_response(|_| Some(vec![source]));
    cx.run_until_parked();
    assert!(rig.read(cx, |app, _| app.live.document.is_none()));
    assert_eq!(
        std::fs::read_dir(dir.path().join("Late/media"))
            .unwrap()
            .count(),
        0
    );
}

#[gpui_kit::test]
async fn live_set_selection_talk_and_eof_reach_the_output(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    assert_eq!(rig.active(cx), None);
    assert_eq!(
        (rig.output.output_starts(), rig.output.input_starts()),
        (0, 0)
    );
    let revision = rig.revision(cx);

    // Without a song only Talk is audible.
    rig.mic_on(cx);
    rig.hears(cx, 0.);
    rig.key(cx, "t");
    rig.hears(cx, VOICE_TALK);
    rig.key(cx, "t");
    rig.hears(cx, 0.);

    rig.cue(cx, a);
    rig.hears(cx, VOICE_A);
    assert_eq!(rig.read(cx, |app, _| app.live.focused), Some(a));
    // Choosing the current song again changes nothing.
    rig.select(cx, a);
    assert!(rig.read(cx, |app, _| app.live.pending.is_none()));
    rig.hears(cx, VOICE_A);

    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_A);
    rig.click(cx, "live-talk");
    rig.hears(cx, BACKING_A + VOICE_TALK);
    rig.click(cx, "live-talk");
    rig.hears(cx, BACKING_A + VOICE_A);

    // Well past the two seconds of the file.
    rig.run(cx, 900);
    rig.hears(cx, VOICE_A);
    assert!(rig.read(cx, |app, _| app.live.ended() && app.live.pending.is_none()));
    assert_eq!(rig.active(cx), Some(a));
    assert_ne!(rig.active(cx), Some(b));
    assert_eq!(
        (rig.output.output_starts(), rig.output.input_starts()),
        (1, 1)
    );
    assert_eq!(
        rig.revision(cx),
        revision,
        "performing does not edit the set"
    );

    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_A);
}

#[gpui_kit::test]
async fn live_switching_songs_never_autoplays_and_talk_follows_the_selection(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.mic_on(cx);
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_A);

    rig.select(cx, b);
    let switching = rig.run(cx, SETTLE);
    assert!(
        switching.iter().all(|&s| s < BACKING_A + VOICE_A + 0.002),
        "the old backing must not sound with the new preset"
    );
    rig.wait_cued(cx, b);
    rig.hears(cx, VOICE_B);
    rig.run(cx, 900);
    rig.hears(cx, VOICE_B);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_B + VOICE_B);
    rig.click(cx, "live-stop");
    rig.hears(cx, VOICE_B);

    rig.click(cx, "live-talk");
    rig.cue(cx, a);
    rig.hears(cx, VOICE_TALK);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_TALK);
    rig.click(cx, "live-talk");
    rig.hears(cx, BACKING_A + VOICE_A);
    assert_eq!(
        rig.output.input_starts(),
        1,
        "songs do not reopen the input"
    );
}

#[gpui_kit::test]
async fn live_preparing_never_queues_play_and_the_last_selection_wins(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;

    rig.select(cx, a);
    assert!(rig.read(cx, |app, cx| {
        app.live.pending.is_some() && app.live_play_blocked(cx).is_some()
    }));
    act(cx, rig.h, |window, _| {
        assert!(label(window, "live-current").contains("Preparing A"));
        assert!(window.try_find("live-status").is_none());
    });
    rig.key(cx, "space");
    rig.wait_cued(cx, a);
    rig.hears(cx, 0.);
    assert_eq!(rig.output.output_starts(), 0);

    // Neither of the first two requests has run when the third replaces them.
    rig.select(cx, b);
    rig.select(cx, a);
    rig.select(cx, b);
    rig.wait_cued(cx, b);
    rig.run(cx, 8);
    assert_eq!(rig.active(cx), Some(b));
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_B);
}

#[gpui_kit::test]
async fn live_backing_position_survives_talk_and_pause_and_stop_rewinds(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Steps")).await;
    // One second at 0.25 followed by one second at 0.375.
    let file = signal_wav(dir.path(), "step.wav", RATE, 2 * RATE, Some(8192));
    let mut bytes = std::fs::read(&file).unwrap();
    for sample in bytes[44 + RATE as usize * 2..].as_chunks_mut::<2>().0 {
        sample.copy_from_slice(&12288_i16.to_le_bytes());
    }
    std::fs::write(&file, bytes).unwrap();
    let song = rig.add(cx, vec![file]).await[0];
    rig.cue(cx, song);

    rig.click(cx, "live-play");
    let mut heard = rig.run(cx, 100);
    rig.key(cx, "t");
    heard.extend(rig.run(cx, 100));
    rig.key(cx, "t");
    heard.extend(rig.run(cx, 250));
    let start = heard.iter().position(|&s| s > 0.001).unwrap();
    let step = heard.iter().position(|&s| s > 0.31).unwrap();
    assert!(
        (step - start).abs_diff(RATE as usize) < 1024,
        "Talk must not move the backing: {start}..{step}"
    );

    rig.key(cx, "space");
    rig.hears(cx, 0.);
    rig.key(cx, "space");
    let resumed = rig.run(cx, 20);
    assert!((resumed.last().unwrap() - 0.375).abs() < 0.002);

    rig.click(cx, "live-stop");
    rig.hears(cx, 0.);
    rig.click(cx, "live-play");
    let replayed = rig.run(cx, 20);
    assert!((replayed.last().unwrap() - BACKING_A).abs() < 0.002);
}

#[gpui_kit::test]
async fn live_panic_silences_the_next_block_and_nothing_restores_itself(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.mic_on(cx);
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A + VOICE_A);

    rig.key(cx, "ctrl-shift-.");
    // No pump: the callback that already holds the song must be silent.
    let mut out = [f32::NAN; BLOCK * 2];
    rig.output.render(&mut out, 2);
    assert!(out.iter().all(|&s| s == 0.));
    rig.hears(cx, 0.);
    rig.click(cx, "resume-output");
    rig.hears(cx, 0.);
    rig.cue(cx, b);
    rig.click(cx, "live-talk");
    rig.hears(cx, 0.);
    assert!(rig.read(cx, |app, _| !app.live.mic_on()));
    assert_eq!(rig.output.input_starts(), 1);
    rig.click(cx, "live-talk");

    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_B);
}

#[gpui_kit::test]
async fn live_keys_respect_composition_repeat_and_escape_order(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);

    // A held key toggles nothing.
    rig.key(cx, "t");
    assert!(rig.read(cx, |app, _| app.live.talk));
    act(cx, rig.h, |w, cx| {
        let keystroke = Keystroke::parse("t").unwrap();
        w.dispatch_event(
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke,
                is_held: true,
                prefer_character_input: false,
            }),
            cx,
        );
    });
    assert!(rig.read(cx, |app, _| app.live.talk));
    rig.key(cx, "t");
    assert!(!rig.read(cx, |app, _| app.live.talk));

    let compose = |w: &mut Window, cx: &mut App| {
        let Some(AnyInputState::Input(input)) = w.focused_input(cx) else {
            panic!("the rename field is focused");
        };
        let bounds = w.find("live-song-name").bounds();
        TestInput::new(ElementInputHandler::new(bounds, input.clone()), w).compose_text(
            None,
            "한",
            Some(1..1),
            cx,
        );
        assert!(input.read(cx).is_composing());
        input
    };
    rig.row_action(cx, a, "Rename…");
    act(cx, rig.h, |w, cx| {
        let Some(AnyInputState::Input(input)) = w.focused_input(cx) else {
            panic!("rename must own focused text input");
        };
        w.input("t test", cx);
        assert!(input.read(cx).value().contains("t test"));
        compose(w, cx);
        w.press("space", cx);
        w.press("t", cx);
    });
    rig.run(cx, 4);
    assert!(rig.read(cx, |app, _| !app.live.talk && !app.live.playing()));
    assert_eq!(rig.output.output_starts(), 0);

    act(cx, rig.h, |w, cx| {
        compose(w, cx);
        w.press("escape", cx);
    });
    cx.run_until_parked();
    act(cx, rig.h, |w, cx| {
        let Some(AnyInputState::Input(input)) = w.focused_input(cx) else {
            panic!("composition cancellation keeps focus in the field");
        };
        assert!(!input.read(cx).is_composing());
        assert!(w.find("live-song-name").visible(), "one layer at a time");
        w.press("escape", cx);
        assert!(w.try_find("live-song-name").is_none());
    });
    let latched = |app: &FoilApp, _: &App| app.audio.as_ref().unwrap().status.panic_latched;
    rig.settle(cx);
    assert!(!rig.read(cx, latched));

    rig.row_action(cx, a, "Rename…");
    act(cx, rig.h, |w, cx| {
        compose(w, cx);
        w.press("ctrl-shift-.", cx);
    });
    rig.settle(cx);
    assert!(rig.read(cx, latched), "Panic beats composition");
    rig.click(cx, "resume-output");
    rig.settle(cx);

    rig.key(cx, "escape");
    rig.settle(cx);
    assert!(
        !rig.read(cx, latched),
        "Escape closes the rename field first"
    );
    rig.key(cx, "escape");
    rig.settle(cx);
    assert!(rig.read(cx, latched), "Escape on the bare screen is Panic");
}

#[gpui_kit::test]
async fn live_reorder_keeps_ids_and_neighbors_do_not_wrap(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    assert_eq!(rig.active(cx), None, "adding songs selects none");
    rig.click(cx, "live-prev");
    assert_eq!(rig.active(cx), None);
    rig.click(cx, "live-next");
    rig.wait_cued(cx, a);

    // Arrows move focus only; Enter chooses.
    rig.select(cx, a);
    act(cx, rig.h, |w, cx| w.press("down", cx));
    rig.settle(cx);
    assert_eq!(rig.read(cx, |app, _| app.live.focused), Some(b));
    assert_eq!(rig.active(cx), Some(a));
    act(cx, rig.h, |w, cx| w.press("enter", cx));
    rig.wait_cued(cx, b);

    let revision = rig.revision(cx);
    rig.row_action(cx, a, "Move down");
    assert_eq!(rig.songs(cx), [b, a]);
    assert_eq!(rig.active(cx), Some(b));
    assert!(rig.revision(cx) > revision);

    // B is now first and A last.
    rig.click(cx, "live-prev");
    rig.settle(cx);
    assert!(rig.read(cx, |app, _| app.live.pending.is_none()));
    assert_eq!(rig.active(cx), Some(b));
    rig.click(cx, "live-next");
    rig.wait_cued(cx, a);
    rig.click(cx, "live-next");
    rig.settle(cx);
    assert_eq!(rig.active(cx), Some(a));
}

#[gpui_kit::test]
async fn live_close_asks_about_unsaved_changes_and_reopening_starts_nothing(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    assert!(rig.read(cx, |app, _| app.live.dirty()));
    rig.key(cx, SECONDARY_S);
    let view = rig.view.clone();
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        let live = &view.read(cx).live;
        !live.busy() && !live.dirty()
    })
    .await;
    rig.row_action(cx, b, "Move up");
    assert!(rig.read(cx, |app, _| app.live.dirty()));
    let path = rig.read(cx, |app, _| {
        app.live.document.as_ref().unwrap().path.clone()
    });

    choose(cx, rig.h, "live-file", "Close set");
    rig.settle(cx);
    cx.simulate_prompt_answer("Cancel");
    rig.settle(cx);
    assert!(rig.read(cx, |app, _| app.live.dirty()));
    choose(cx, rig.h, "live-file", "Close set");
    rig.settle(cx);
    cx.simulate_prompt_answer("Save");
    let view = rig.view.clone();
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        view.read(cx).live.document.is_none()
    })
    .await;

    rig.click(cx, "live-open");
    assert!(cx.did_prompt_for_paths());
    cx.simulate_path_prompt_response(|_| Some(vec![path]));
    cx.wait_for(rig.h, TIMEOUT, |_, cx| {
        let live = &view.read(cx).live;
        live.document.is_some() && !live.busy()
    })
    .await;
    assert_eq!(rig.songs(cx), [b, a]);
    assert!(rig.read(cx, |app, _| {
        let set = app.live.set().unwrap();
        !app.live.dirty() && matches!(set.talk(), VocalPreset::Talk(talk) if talk.mic_db() == -12.)
    }));
    assert_eq!(rig.active(cx), None);
    assert_eq!(
        (rig.output.output_starts(), rig.output.input_starts()),
        (0, 0)
    );

    rig.mic_on(cx);
    for (id, gain) in [(b, VOICE_B), (a, VOICE_A)] {
        rig.cue(cx, id);
        rig.hears(cx, gain);
    }
    rig.click(cx, "live-mic");
    rig.hears(cx, 0.);

    // Quitting with unsaved changes asks too, and Cancel keeps the window.
    rig.row_action(cx, a, "Move up");
    let mut visual = VisualTestContext::from_window(rig.h, cx);
    assert!(!visual.simulate_close());
    cx.simulate_prompt_answer("Cancel");
    rig.settle(cx);
    assert!(rig.read(cx, |app, _| app.live.dirty()));
    assert!(!visual.simulate_close());
    cx.simulate_prompt_answer("Don’t save");
    cx.run_until_parked();
    assert!(
        cx.update_window(rig.h, |_, _, _| ()).is_err(),
        "the window closed"
    );
}

#[gpui_kit::test]
async fn live_cue_during_import_keeps_the_selection_and_the_import(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, b) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.click(cx, "live-add");
    let third = wav(dir.path(), "C.wav", RATE, RATE);
    cx.simulate_path_prompt_response(|_| Some(vec![third]));
    rig.select(cx, b);
    rig.key(cx, "space");
    rig.wait_cued(cx, b);
    cx.wait_for(rig.h, TIMEOUT, |_, cx| !rig.view.read(cx).live.busy())
        .await;
    assert_eq!(rig.songs(cx).len(), 3);
    assert_eq!(rig.active(cx), Some(b));
    assert_eq!(rig.output.output_starts(), 0);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_B);
}

#[gpui_kit::test]
async fn live_cleanup_warning_does_not_mark_a_saved_revision_dirty(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    rig.create_set(cx, dir.path().join("Friday")).await;
    let folder = dir.path().join("Friday");
    std::fs::create_dir(folder.join("Friday.foil-live-recovery")).unwrap();
    rig.change(cx, LiveChange::Rename("Saturday".to_owned()));
    rig.key(cx, SECONDARY_S);
    cx.wait_for(rig.h, TIMEOUT, |_, cx| !rig.view.read(cx).live.busy())
        .await;
    assert!(!rig.read(cx, |app, _| app.live.dirty()));
    act(cx, rig.h, |w, _| {
        assert!(label(w, "live-notice").contains("Saved, but the old recovery copy"));
    });
    let (_, saved) =
        foil_project::session::storage::live::LiveFile::open(&folder.join("Friday.foil-live"))
            .unwrap();
    assert_eq!(saved.name(), "Saturday");
}

#[gpui_kit::test]
async fn live_arrange_round_trip_waits_for_stop_and_leaves_the_project_alone(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let project = |app: &FoilApp, _: &App| {
        (
            app.session.dirty(),
            app.session.clips().len(),
            app.transport.playing,
        )
    };
    let before = rig.read(cx, project);
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    rig.click(cx, "live-play");
    rig.hears(cx, BACKING_A);
    rig.click(cx, "workspace-arrange");
    assert!(rig.read(cx, |app, _| app.live.visible));
    rig.hears(cx, BACKING_A);

    rig.click(cx, "live-stop");
    rig.hears(cx, 0.);
    rig.click(cx, "workspace-arrange");
    rig.settle(cx);
    assert!(rig.read(cx, |app, _| !app.live.visible));
    assert_eq!(rig.read(cx, project), before);
    rig.hears(cx, 0.);

    rig.click(cx, "workspace-live");
    assert!(rig.read(cx, |app, _| app.live.visible));
    assert_eq!(rig.active(cx), Some(a));
}

#[gpui_kit::test]
async fn live_safety_controls_and_focus_survive_every_supported_width(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = rig(cx).await;
    let (a, _) = rig.two_songs(cx, dir.path()).await;
    rig.cue(cx, a);
    act(cx, rig.h, |w, cx| tab_to(w, cx, "live-talk"));

    for (width, height) in [
        (640., 480.),
        (767., 800.),
        (768., 800.),
        (1119., 800.),
        (1120., 800.),
        (1280., 800.),
    ] {
        cx.simulate_window_resize(rig.h, size(px(width), px(height)));
        cx.run_until_parked();
        act(cx, rig.h, |w, _| {
            for id in [
                "live-prev",
                "live-play",
                "live-stop",
                "live-next",
                "live-loop",
                "live-mic",
                "live-talk",
                "live-fx",
                "live-panic",
            ] {
                assert_inside(w, id);
            }
            assert_eq!(
                w.find("live-talk").focused(),
                Some(true),
                "focus at {width}x{height}"
            );
            assert_eq!(w.try_find("live-tab-songs").is_some(), width < 768.);
            assert_eq!(
                w.try_find("live-tab-scenes").is_some(),
                (768. ..1120.).contains(&width)
            );
        });
    }
}
