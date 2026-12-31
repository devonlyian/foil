mod adjustment;
mod analysis;
mod app_assets;
mod arrange;
mod assistant;
mod browser;
mod clip_edit;
mod comparison;
mod connections;
mod document;
mod editor;
mod effects;
mod extensions;
mod external;
mod import;
mod layout;
mod listening;
mod live;
mod messages;
mod mixer;
mod output;
mod preferences;
mod recording;
mod theme;
mod timeline;
mod transport;
mod waveforms;

use arrange::FoilApp;
use gpui_kit::{component::TitleBar, *};

enum SessionMode {
    Audio,
    Demo,
    #[cfg(test)]
    ManualAudio(Box<foil_audio::AudioEngine>),
    #[cfg(test)]
    ManualAudioRecovery {
        initial: foil_audio::AudioError,
        retry: Box<foil_audio::AudioEngine>,
    },
}

struct AudioWindowLease(std::rc::Weak<()>);
impl Global for AudioWindowLease {}

fn open_app(
    options: WindowOptions,
    mode: SessionMode,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<FoilApp>)>> {
    let lease = if matches!(mode, SessionMode::Demo) {
        None
    } else {
        if cx
            .try_global::<AudioWindowLease>()
            .is_some_and(|lease| lease.0.strong_count() != 0)
        {
            let message = messages::output::ALREADY_OPEN.text(cx);
            return cx.spawn(async move |_| Err(anyhow::anyhow!(message)));
        }
        let lease = std::rc::Rc::new(());
        cx.set_global(AudioWindowLease(std::rc::Rc::downgrade(&lease)));
        Some(lease)
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| FoilApp::new(mode, lease, window, cx))
    })
}

fn arrange_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(layout::WINDOW_WIDTH), px(layout::WINDOW_HEIGHT)),
            cx,
        ))),
        window_min_size: Some(size(
            px(layout::MIN_WINDOW_WIDTH),
            px(layout::MIN_WINDOW_HEIGHT),
        )),
        ..TitleBar::window_options()
    }
}
fn initialize(cx: &mut App) -> anyhow::Result<()> {
    gpui_kit::init(cx);
    preferences::Preferences::initialize(cx);
    theme::fonts(cx)?;
    arrange::bind_keys(cx);
    effects::bind_keys(cx);
    Ok(())
}
fn main() {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "--foil-extension-host") {
        if args.len() != 1 || foil_extension_host::run_stdio().is_err() {
            std::process::exit(2);
        }
        return;
    }
    let safe_mode = args.iter().any(|arg| arg == "--safe-mode");
    if safe_mode
        && args.iter().any(|arg| {
            matches!(
                arg.to_str(),
                Some("--foil-au-host" | "--foil-clap-host" | "--foil-vst3-host")
            )
        })
    {
        std::process::exit(2);
    }
    let host = match (args.first(), args.get(1)) {
        #[cfg(target_os = "macos")]
        (Some(arg), None) if arg == "--foil-au-host" => Some(foil_audio::plugin::run_host()),
        (Some(arg), None) if arg == "--foil-clap-host" => Some(foil_audio::plugin::run_clap_host()),
        (Some(arg), None) if arg == "--foil-vst3-host" => Some(foil_audio::plugin::run_vst3_host()),
        _ => None,
    };
    if let Some(result) = host {
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(2);
        }
        return;
    }
    foil_audio::plugin::configure_cache(
        dirs::data_local_dir().map(|dir| dir.join("Foil").join("plugins.json")),
    );
    gpui_kit::application()
        .with_assets(app_assets::FoilAssets)
        .run(move |cx| {
            let settings = cx.background_spawn(async move {
                let config = dirs::config_dir().map(|dir| dir.join("Foil"));
                let packs = dirs::data_local_dir().map(|dir| dir.join("Foil").join("extensions"));
                let preferences = preferences::Preferences::load(
                    config.as_ref().map(|dir| dir.join("settings.json")),
                    sys_locale::get_locale().as_deref(),
                );
                let extensions =
                    extensions::ExtensionStartup::load(config, packs.as_deref(), safe_mode);
                let preferences = if safe_mode {
                    preferences
                } else {
                    preferences.with_packs(packs)
                };
                (preferences, extensions)
            });
            cx.spawn(async move |cx| {
                let (preferences, extensions) = settings.await;
                let open = cx.update(|cx| {
                    cx.set_global(preferences);
                    extensions.install(cx);
                    if let Err(error) = initialize(cx) {
                        eprintln!("Foil could not start: {error:#}");
                        cx.quit();
                        return Err(error);
                    }
                    let data = dirs::data_local_dir().map(|dir| dir.join("Foil"));
                    cx.set_global(document::RecoveryDir(
                        data.as_ref().map(|dir| dir.join("recovery")),
                    ));
                    cx.set_global(document::ExportRecords(
                        data.map(|dir| foil_audio::ExportJournal::new(dir.join("exports"))),
                    ));
                    Ok(open_app(arrange_options(cx), SessionMode::Audio, cx))
                })?;
                let (handle, view) = open.await?;
                handle.update(cx, |_, window, cx| {
                    view.update(cx, |app, cx| {
                        app.sweep_exports(cx);
                        if !safe_mode {
                            app.report_missing_pack(cx);
                            app.start_policy_watch(window, cx);
                            app.reconcile_shortcuts();
                        }
                        app.offer_startup_recovery(window, cx);
                        app.start_external_tools(window, cx);
                    });
                })?;
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    pub(crate) mod audio;
    mod responsive;
    use super::{FoilApp, SessionMode};
    use gpui_kit::{
        AnyWindowHandle, AppContext, Bounds, Entity, TestAppContext, WindowBounds, WindowOptions,
        px, size, test::TestWindowExt,
    };
    pub(super) async fn open(
        cx: &mut TestAppContext,
        width: f32,
        height: f32,
    ) -> (AnyWindowHandle, Entity<FoilApp>) {
        open_mode(cx, width, height, SessionMode::Demo).await
    }

    pub(super) async fn open_mode(
        cx: &mut TestAppContext,
        width: f32,
        height: f32,
        mode: SessionMode,
    ) -> (AnyWindowHandle, Entity<FoilApp>) {
        // What this machine has installed must not change a test.
        foil_audio::plugin::set_test_search_paths(Vec::new());
        let bounds = Bounds::new(Default::default(), size(px(width), px(height)));
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        cx.update(|cx| super::open_app(options, mode, cx))
            .await
            .expect("open Foil window")
    }
    #[gpui_kit::test]
    async fn visual_clock_stays_stopped_until_play(cx: &mut TestAppContext) {
        use gpui_kit::test::TestAppContextExt;
        use std::time::Duration;
        cx.update(super::initialize).unwrap();
        let (handle, view) = open(cx, 1280., 800.).await;
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.update_window(handle, |_, w, cx| {
            w.render_frame(cx);
            assert_eq!(view.read(cx).transport.beat, 18.);
            w.press("space", cx);
        })
        .unwrap();
        cx.wait_for(handle, Duration::from_secs(1), |_, cx| {
            view.read(cx).transport.beat > 18.
        })
        .await;
        let stopped = cx
            .update_window(handle, |_, w, cx| {
                w.press("space", cx);
                assert!(view.read(cx).clock.is_none());
                view.read(cx).transport.beat
            })
            .unwrap();
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.update(|cx| assert_eq!(view.read(cx).transport.beat, stopped));
    }

    #[gpui_kit::test]
    async fn timeline_geometry_and_direct_edit(cx: &mut TestAppContext) {
        use crate::layout::Dock;
        use foil_project::session::{ClipId, RANGE};
        use gpui_kit::point;
        cx.update(super::initialize).unwrap();
        for (width, height) in [(1280., 800.), (1628., 1044.), (1920., 1080.)] {
            let (handle, view) = open(cx, width, height).await;
            cx.update_window(handle, |_, w, cx| {
                w.render_frame(cx);
                let ruler = w.find("timeline-ruler").bounds();
                let header = w.find("timeline-header-Vocal").bounds();
                let track = w.find("timeline-lane-Vocal").bounds();
                assert_eq!(ruler.left(), track.left());
                assert_eq!(ruler.right(), track.right());
                assert_eq!(header.right(), track.left());
                // The 2 pt rule under the ticks separates the time header from the first lane.
                assert_eq!(
                    track.top() - ruler.bottom(),
                    crate::theme::unit(crate::layout::RULER_RULE_HEIGHT).to_pixels(w.rem_size())
                );
                assert_eq!(track.top(), header.top());
                let next_header = w.find("timeline-header-Piano").bounds();
                let next = w.find("timeline-lane-Piano").bounds();
                assert_eq!(next.top(), next_header.top());
                assert!(next.top() >= track.bottom());
                assert_eq!(track.size.height, header.size.height);
                let clip = w.find("timeline-clip-Take3").bounds();
                let viewport = view.read(cx).time.viewport();
                let at = |beat| ruler.size.width * ((beat - viewport.first) / viewport.span) as f32;
                assert!((clip.left() - ruler.left() - at(RANGE.start)).abs() <= px(1.));
                assert!((clip.right() - ruler.left() - at(RANGE.end)).abs() <= px(1.));
                w.click_at("timeline-ruler", point(at(18.), ruler.size.height / 2.), cx);
                assert_eq!(view.read(cx).transport.beat, 18.);
                w.press("left", cx);
                assert_eq!(view.read(cx).transport.beat, 17.75);
                w.click_at(
                    "timeline-ruler",
                    point(at(RANGE.end), ruler.size.height / 2.),
                    cx,
                );
                assert_eq!(view.read(cx).transport.beat, 32.);
                w.click("timeline-clip-Take4", cx);
                assert_eq!(view.read(cx).clip_id(), Some(ClipId::Take4));
                w.press("enter", cx);
                assert_eq!(view.read(cx).panels.dock, Some(Dock::Edit));
                w.double_click("timeline-clip-Take3", cx);
                assert_eq!(view.read(cx).clip_id(), Some(ClipId::Take3));
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    async fn mixer_bank_and_device_focus(cx: &mut TestAppContext) {
        use foil_project::session::{ChannelId, DeviceId};
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            let master = w.find("mix-channel-Master").bounds();
            assert!(w.try_find("mix-channel-Delay").is_none());
            while w.try_find("mix-channel-Delay").is_none() {
                assert_ne!(w.find("mix-next").disabled(), Some(true));
                w.click("mix-next", cx);
                assert_eq!(master, w.find("mix-channel-Master").bounds());
            }
            w.click("mix-channel-Delay", cx);
            assert_eq!(view.read(cx).selected, ChannelId::Delay);
            assert!(view.read(cx).clip_id().is_none());
            w.click("mix-previous", cx);
            w.click("mix-channel-Harmony", cx);
            assert_eq!(view.read(cx).selected, ChannelId::Harmony);
            w.render_frame(cx);
            assert!(w.find("timeline-header-Harmony").visible());
            while w.try_find("mix-channel-Vocal").is_none() {
                assert_ne!(w.find("mix-previous").disabled(), Some(true));
                w.click("mix-previous", cx);
            }
            w.click("mix-channel-Vocal", cx);
            w.click("inspector-device-Vocal-Eq", cx);
            w.click("device-bypass-Vocal-Eq", cx);
            assert!(
                view.read(cx)
                    .session
                    .bypassed(ChannelId::Vocal, DeviceId::Eq)
            );
            w.press("escape", cx);
            assert!(w.try_find("device-bypass-Vocal-Eq").is_none());
            assert_eq!(w.find("inspector-device-Vocal-Eq").focused(), Some(true));
            w.click("single-channel", cx);
            assert!(w.find("single-channel-panel").visible());
            assert!(w.try_find("mixer-bank").is_none());
            assert_eq!(view.read(cx).selected, ChannelId::Vocal);
            w.click("overview-bypass-Vocal-Eq", cx);
            assert!(
                !view
                    .read(cx)
                    .session
                    .bypassed(ChannelId::Vocal, DeviceId::Eq)
            );
            w.click("overview-device-Vocal-Eq", cx);
            assert!(w.find("mixer-overlay-close").visible());
            w.press("escape", cx);
            assert_eq!(w.find("overview-device-Vocal-Eq").focused(), Some(true));
            w.press("f3", cx);
            assert!(w.find("mixer-bank").visible());
            assert!(w.try_find("single-channel-panel").is_none());
        })
        .unwrap();

        cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            let master = w.find("mix-channel-Master").bounds();
            w.click("mix-list-channel-Delay", cx);
            assert_eq!(view.read(cx).selected, ChannelId::Delay);
            assert!(w.find("mix-channel-Delay").visible());
            assert_eq!(master, w.find("mix-channel-Master").bounds());
            assert!(
                w.find("mix-channel-list").bounds().right()
                    <= w.find("mix-strip-Delay").bounds().left()
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn send_keys_reset_and_numeric_validation(cx: &mut TestAppContext) {
        use foil_project::session::{
            ChannelId::{Reverb, Vocal},
            Param,
        };
        use gpui_kit::{ScrollDelta, point};
        let send = Param::Send(Vocal, Reverb);
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            let slider = "slider-inspector-vocal-send-reverb";
            w.render_frame(cx);
            if w.try_find("inspector-heading").is_none() {
                w.press("f4", cx);
            }
            if !w.find(slider).visible() {
                let distance = w.find(slider).bounds().center().y
                    - w.find("inspector-panel").bounds().center().y;
                w.scroll(
                    "inspector-panel",
                    ScrollDelta::Pixels(point(px(0.), -distance)),
                    cx,
                );
            }
            w.click(slider, cx);
            for (key, value) in [
                ("home", -48.),
                ("end", 0.),
                ("shift-left", -0.1),
                ("left", -1.1),
            ] {
                w.press(key, cx);
                assert!(
                    (view.read(cx).session.value(send).expect("demo send") - value).abs() < 0.001,
                    "{key}"
                );
            }
            w.double_click(slider, cx);
            assert_eq!(view.read(cx).session.value(send), Some(-12.));
            assert_eq!(view.read(cx).session.history().past().len(), 5);
            w.click("readout-strip-vocal-gain", cx);
            for invalid in ["", "abc", "inf", "7"] {
                w.press("secondary-a", cx);
                w.press("backspace", cx);
                w.input(invalid, cx);
                w.press("enter", cx);
                assert_eq!(w.find("adjustment-input").value(), Some(invalid));
                assert!(w.find("adjustment-range").visible());
                assert_eq!(view.read(cx).session.value(Param::Gain(Vocal)), Some(-2.4));
            }
            w.press("secondary-a", cx);
            w.input("-4", cx);
            w.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.session.value(Param::Gain(Vocal)), Some(-4.));
            assert_eq!(app.session.history().past().len(), 6);
        });
    }

    #[gpui_kit::test]
    async fn clip_gestures_are_live_local_and_cancellable(cx: &mut TestAppContext) {
        use foil_project::session::{ChannelId, ClipId, Param};
        use gpui_kit::{MouseButton::Left, point, test::TestEventExt};
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        for (clip, slider, param, from, to, before, after) in [
            (
                "timeline-clip-Take3",
                "slider-editor-take3-clip-gain",
                Param::ClipGain(ClipId::Take3),
                0.78,
                0.58,
                0.,
                -6.,
            ),
            (
                "timeline-clip-Piano",
                "slider-editor-piano-velocity",
                Param::Velocity(ClipId::Piano),
                99. / 199.,
                49. / 199.,
                100.,
                50.,
            ),
        ] {
            let (start, end) = cx
                .update_window(h, |_, w, cx| {
                    w.render_frame(cx);
                    w.double_click(clip, cx);
                    let bounds = w.find(slider).bounds();
                    let at = |fraction: f32| {
                        point(
                            bounds.left() + px(6.) + (bounds.size.width - px(12.)) * fraction,
                            bounds.center().y,
                        )
                    };
                    let (start, end) = (at(from), at(to));
                    w.pointer_down(start, Left, cx);
                    w.pointer_move(at((from + to) / 2.), Some(Left), cx);
                    w.pointer_move(end, Some(Left), cx);
                    (start, end)
                })
                .unwrap();
            cx.run_until_parked();
            cx.update_window(h, |_, w, cx| {
                assert_eq!(view.read(cx).value(param), Some(after));
                assert_eq!(view.read(cx).session.value(param), Some(before));
                w.press("escape", cx);
                w.pointer_up(end, Left, cx);
                assert_eq!(view.read(cx).value(param), Some(before));
            })
            .unwrap();
            let history = cx.update(|cx| view.read(cx).session.history().past().len());
            cx.update_window(h, |_, w, cx| {
                w.drag(start, end, cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(h, |_, w, cx| {
                assert_eq!(view.read(cx).session.value(param), Some(after));
                assert_eq!(view.read(cx).session.history().past().len(), history + 1);
                w.click("edit", cx);
                w.click("edit", cx);
                assert_eq!(view.read(cx).value(param), Some(after));
                w.click("undo", cx);
                assert_eq!(view.read(cx).value(param), Some(before));
                w.click("redo", cx);
                assert_eq!(view.read(cx).value(param), Some(after));
                let s = &view.read(cx).session;
                assert_eq!(s.value(Param::ClipGain(ClipId::Take4)), Some(0.));
                assert_eq!(s.value(Param::Gain(ChannelId::Vocal)), Some(-2.4));
                assert_eq!(
                    s.channel(ChannelId::Vocal).expect("demo Vocal").peak_dbfs(),
                    Some(-6.2)
                );
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    async fn mix_approval_and_discard_use_one_history(cx: &mut TestAppContext) {
        use foil_project::session::{ChangeId, ChannelId, Param};
        use gpui_kit::point;
        let gain = Param::Gain(ChannelId::Vocal);
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            assert_eq!(w.find("selection-count").label(), Some("1 of 2 selected"));
            assert_eq!(w.find("check-VocalEq").checked(), Some(true));
            assert_eq!(w.find("check-PianoEq").checked(), Some(false));
            w.click("before", cx);
            assert_eq!(w.find("check-VocalEq").checked(), Some(true));
            assert!(!view.read(cx).session.dirty());
            w.click("preview", cx);
            let b = w.find("slider-strip-vocal-gain").bounds();
            let at = |db| {
                point(
                    b.center().x,
                    b.bottom() - px(6.) - (b.size.height - px(12.)) * crate::adjustment::ratio(db),
                )
            };
            w.drag(at(-2.4), at(-4.), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(h, |_, w, cx| {
            assert_eq!(view.read(cx).session.value(gain), Some(-4.));
            assert_eq!(view.read(cx).session.history().past().len(), 1);
            w.click("apply-selected", cx);
            assert_eq!(w.find("selection-count").label(), Some("0 of 1 selected"));
            w.click("history", cx);
            assert!(w.find("discard").visible());
            w.click("discard", cx);
            assert!(w.try_find("apply-selected").is_none());
            assert_eq!(
                view.read(cx)
                    .session
                    .automation(ChangeId::VocalEq)
                    .unwrap()
                    .db,
                -1.5
            );
            assert!(
                view.read(cx)
                    .session
                    .automation(ChangeId::PianoEq)
                    .is_none()
            );
            w.click("undo", cx);
            assert_eq!(
                view.read(cx)
                    .session
                    .review(18.)
                    .expect("demo review")
                    .pending,
                1
            );
            w.click("undo", cx);
            assert_eq!(
                view.read(cx)
                    .session
                    .review(18.)
                    .expect("demo review")
                    .pending,
                2
            );
            assert_eq!(view.read(cx).session.value(gain), Some(-4.));
            w.click("undo", cx);
            assert!(!view.read(cx).session.dirty());
            w.click("redo", cx);
            assert_eq!(view.read(cx).session.value(gain), Some(-4.));
            w.click("header-mute-Piano", cx);
            assert!(view.read(cx).session.history().future().is_empty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn blocked_batch_and_location_return(cx: &mut TestAppContext) {
        use foil_project::session::{ChannelId, ClipId};
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            w.click("check-PianoEq", cx);
            w.click("inspector-bypass-Vocal-Eq", cx);
            let review = view.read(cx).session.review(18.).expect("demo review");
            assert_eq!(review.selected, 2);
            assert!(!review.can_apply);
            assert_eq!(review.rows.map(|r| r.active), [false, true]);
            assert_eq!(w.find("apply-selected").disabled(), Some(true));
            w.click("apply-selected", cx);
            assert_eq!(
                view.read(cx)
                    .session
                    .review(18.)
                    .expect("demo review")
                    .pending,
                2
            );
            w.click("inspector-bypass-Vocal-Eq", cx);
            w.double_click("timeline-clip-Take4", cx);
            w.click("timeline-overview", cx);
            let prior = view.read(cx).time.viewport();
            w.click("locate-PianoEq", cx);
            assert_eq!(view.read(cx).selected, ChannelId::Piano);
            assert_eq!(view.read(cx).transport.beat, 16.);
            w.click("mix", cx);
            w.click("history", cx);
            w.click("locate-VocalEq", cx);
            assert_eq!(view.read(cx).clip_id(), Some(ClipId::Take3));
            w.click("close-comparison", cx);
            let app = view.read(cx);
            assert_eq!(app.clip_id(), Some(ClipId::Take4));
            assert_eq!(app.time.viewport(), prior);
            assert_eq!(app.panels.dock, Some(crate::layout::Dock::Edit));
            assert_eq!(app.transport.beat, 18.);
            assert_eq!(app.session.review(18.).expect("demo review").selected, 2);
            assert!(!app.session.dirty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn keyboard_review_and_text_undo_do_not_cross_scopes(cx: &mut TestAppContext) {
        use foil_project::session::{ChangeId, ChannelId};
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            w.click("check-PianoEq", cx);
            assert_eq!(w.find("check-PianoEq").checked(), Some(true));
            w.click("draft", cx);
            for _ in 0..6 {
                if w.find("check-PianoEq").focused() == Some(true) {
                    break;
                }
                w.press("shift-tab", cx);
            }
            assert_eq!(w.find("check-PianoEq").focused(), Some(true));
            w.press("space", cx);
            assert_eq!(w.find("check-PianoEq").checked(), Some(false));
            assert!(!view.read(cx).transport.playing);
            for _ in 0..9 {
                if w.find("apply-selected").focused() == Some(true) {
                    break;
                }
                w.press("tab", cx);
            }
            assert_eq!(w.find("apply-selected").focused(), Some(true));
            w.press("shift-tab", cx);
            w.press("tab", cx);
            w.press("enter", cx);
            assert!(
                view.read(cx)
                    .session
                    .automation(ChangeId::VocalEq)
                    .is_some()
            );
            w.click("header-mute-Piano", cx);
            w.press("secondary-z", cx);
            assert!(!view.read(cx).session.muted(ChannelId::Piano));
            w.press("secondary-shift-z", cx);
            assert!(view.read(cx).session.muted(ChannelId::Piano));
            w.click("assistant", cx);
            w.press("secondary-z", cx);
            w.press("secondary-z", cx);
            assert!(!view.read(cx).session.dirty());
            w.click("header-solo-Vocal", cx);
            w.click("draft", cx);
            w.input("a b", cx);
            assert_eq!(w.find("draft").value(), Some("a b"));
            w.press("space", cx);
            assert!(!view.read(cx).transport.playing);
            w.press("secondary-z", cx);
            assert_ne!(w.find("draft").value(), Some("a b"));
            assert!(view.read(cx).session.solo(ChannelId::Vocal));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn function_keys_and_browser_preserve_the_session(cx: &mut TestAppContext) {
        use crate::layout::{Dock, Side};
        use foil_project::session::ChannelId;
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            for (key, dock) in [
                ("f2", Some(Dock::Edit)),
                ("f2", None),
                ("f3", Some(Dock::Mix)),
                ("f3", None),
                ("f3", Some(Dock::Mix)),
            ] {
                w.press(key, cx);
                assert_eq!(view.read(cx).panels.dock, dock);
            }
            w.press("f4", cx);
            assert!(w.try_find("inspector-heading").is_none());
            w.press("f4", cx);
            assert!(w.find("inspector-heading").visible());
            w.click("timeline-clip-Take3", cx);
            let event = "slider-inspector-take3-clip-gain";
            let gain = "slider-inspector-vocal-gain";
            let pan = "slider-inspector-vocal-pan";
            let inserts = "inspector-device-Vocal-Eq";
            assert!(w.find(event).visible());
            let fader = w.find(gain);
            let pan_control = w.find(pan);
            assert!(fader.visible() && pan_control.visible());
            let fader = fader.bounds();
            let rack = w.find("inspector-insert-rack-Vocal").bounds();
            assert!(fader.size.height > fader.size.width);
            assert!(pan_control.bounds().bottom() <= fader.top());
            assert!(fader.right() <= rack.left());
            assert_eq!(w.find("inspector-show-event").checked(), Some(true));
            assert_eq!(w.find("inspector-show-channel").checked(), Some(true));

            w.click("inspector-show-event", cx);
            assert_eq!(w.find("inspector-show-event").checked(), Some(false));
            assert!(w.try_find(event).is_none());
            assert!(w.find(gain).visible() && w.find(pan).visible());
            w.click("inspector-show-event", cx);
            assert_eq!(w.find("inspector-show-event").checked(), Some(true));
            assert!(w.find(event).visible());

            w.click("inspector-show-channel", cx);
            assert_eq!(w.find("inspector-show-channel").checked(), Some(false));
            for control in [gain, pan, inserts] {
                assert!(w.try_find(control).is_none());
            }
            assert!(w.find(event).visible());
            w.click("inspector-show-channel", cx);
            assert_eq!(w.find("inspector-show-channel").checked(), Some(true));
            for control in [gain, pan, inserts] {
                assert!(w.find(control).visible());
            }
            w.click("history", cx);
            w.press("f5", cx);
            assert!(w.try_find("search").is_none());
            assert_eq!(w.find("browser-search").focused(), Some(true));
            w.press("enter", cx);
            assert_eq!(w.find("search").focused(), Some(true));
            w.input("piano", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            assert!(w.try_find("effect-Vocal-Eq").is_none());
            assert!(w.find("instrument-Piano").visible());
            let position = view.read(cx).transport.beat;
            let looping = view.read(cx).transport.looping;
            w.press(",", cx);
            w.press("/", cx);
            assert_eq!(w.find("search").value(), Some("piano,/"));
            assert_eq!(view.read(cx).transport.beat, position);
            assert_eq!(view.read(cx).transport.looping, looping);
            w.press("backspace", cx);
            w.press("backspace", cx);
            w.press("f5", cx);
            assert_eq!(view.read(cx).panels.side, Some(Side::History));
            w.press("f5", cx);
            assert_eq!(w.find("search").value(), Some("piano"));
            assert_eq!(w.find("search").focused(), Some(true));
            w.click("browser-tab-effects", cx);
            assert_eq!(w.find("search").focused(), Some(true));
            assert!(
                w.find("browser-sort-all").bounds().bottom() <= w.find("search").bounds().top()
            );
            w.click("browser-tab-home", cx);
            assert_eq!(w.find("browser-home-instruments").focused(), Some(true));
            w.press("enter", cx);
            assert_eq!(w.find("search").value(), Some("piano"));
            w.press("escape", cx);
            assert!(w.try_find("search").is_none());
            assert_eq!(w.find("browser-search").focused(), Some(true));
            w.press("enter", cx);
            assert!(w.find("search").value().unwrap_or_default().is_empty());
            w.click("instrument-Piano", cx);
            assert_eq!(view.read(cx).selected, ChannelId::Piano);
            w.click("return-timeline", cx);
            assert_eq!(view.read(cx).panels.side, Some(Side::History));
            assert_eq!(w.find("header-name-Piano").focused(), Some(true));
            w.click("close-side", cx);
            w.press("f5", cx);
            w.press("f5", cx);
            assert_eq!(view.read(cx).panels.side, None);
            assert!(!view.read(cx).session.dirty());
            w.press(",", cx);
            assert_eq!(view.read(cx).transport.beat, 0.);
            let looping = view.read(cx).transport.looping;
            w.press("/", cx);
            assert_eq!(view.read(cx).transport.looping, !looping);
            if cfg!(target_os = "macos") {
                w.click("mix-mute-Vocal", cx);
                assert!(view.read(cx).session.muted(ChannelId::Vocal));
                w.press("cmd-z", cx);
                assert!(!view.read(cx).session.muted(ChannelId::Vocal));
                w.press("cmd-y", cx);
                assert!(view.read(cx).session.muted(ChannelId::Vocal));
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn approve_and_restore_from_keyboard_only(cx: &mut TestAppContext) {
        use foil_project::session::ChangeId;
        cx.update(super::initialize).unwrap();
        let (h, view) = open(cx, 1280., 800.).await;
        cx.update_window(h, |_, w, cx| {
            w.render_frame(cx);
            for _ in 0..20 {
                if w.find("apply-selected").focused() == Some(true) {
                    break;
                }
                w.press("shift-tab", cx);
            }
            assert_eq!(w.find("apply-selected").focused(), Some(true));
            w.press("enter", cx);
            assert!(
                view.read(cx)
                    .session
                    .automation(ChangeId::VocalEq)
                    .is_some()
            );
            w.press("secondary-z", cx);
            assert!(!view.read(cx).session.dirty());
            assert_eq!(w.find("check-VocalEq").checked(), Some(true));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn small_windows_keep_view_and_transport(cx: &mut TestAppContext) {
        cx.update(super::initialize).unwrap();
        for (width, height) in [(640., 480.), (683., 768.)] {
            let (handle, view) = open(cx, width, height).await;
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                for id in ["view", "position", "play", "stop"] {
                    let element = window.find(id);
                    assert!(element.visible());
                    let bounds = element.bounds();
                    assert!(bounds.right() <= px(width) && bounds.bottom() <= px(height));
                }
                let position = window.find("position").bounds();
                let ruler = window.find("timeline-ruler").bounds();
                assert!(ruler.bottom() < position.top());
                assert!(window.find("play").bounds().top() >= position.top());
                assert_eq!(window.find("position").value(), Some("00005.03.01.00"));
                assert!(
                    gpui_kit::base::test_support::texts(window)
                        .iter()
                        .any(|text| text.text() == "00005.03.01.00")
                );
                window.click("return", cx);
                assert_eq!(window.find("position").value(), Some("00001.01.01.00"));
                assert_eq!(
                    window.find("timeline-ruler").value(),
                    Some("00001.01.01.00")
                );
                window.click("play", cx);
                assert!(view.read(cx).transport.playing);
                window.click("stop", cx);
                assert!(!view.read(cx).transport.playing);
            })
            .unwrap();
        }
    }
}
