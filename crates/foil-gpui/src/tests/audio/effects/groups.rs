use super::*;
use crate::{messages::mixer as m, tests::responsive::select_menu_item};
use gpui_kit::Modifiers;

/// Every channel's identity, name and output, in channel order.
fn routing(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<(ChannelId, String, ChannelId)> {
    cx.update(|cx| {
        view.read(cx)
            .session
            .channels()
            .iter()
            .map(|channel| (channel.id(), channel.name().to_owned(), channel.output()))
            .collect()
    })
}

fn groups(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Vec<ChannelId> {
    routing(cx, view)
        .into_iter()
        .map(|channel| channel.0)
        .filter(|id| id.is_group())
        .collect()
}

fn output(cx: &mut TestAppContext, view: &Entity<FoilApp>, id: ChannelId) -> ChannelId {
    cx.update(|cx| view.read(cx).session.channel(id).unwrap().output())
}

fn add_group(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    name: &str,
    members: &[ChannelId],
) -> ChannelId {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::AddGroup {
                    name: name.into(),
                    members: members.to_vec(),
                },
                w,
                cx,
            );
            app.session
                .channels()
                .iter()
                .find(|channel| channel.id().is_group() && channel.name() == name)
                .unwrap()
                .id()
        })
    })
}

fn select(cx: &mut TestAppContext, h: AnyWindowHandle, view: &Entity<FoilApp>, id: ChannelId) {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.select_channel(id, w, cx);
            cx.notify();
        })
    });
}

fn set_locale(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
}

async fn creates_a_group_by_keyboard(
    cx: &mut TestAppContext,
    system_tag: &'static str,
    name: &str,
) {
    set_locale(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let a = add_track(cx, h, &view);
    let b = add_track(cx, h, &view);
    select(cx, h, &view, a);
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    let before = routing(cx, &view);
    let edits = history_len(cx, &view);
    let trigger = format!("mix-output-{a:?}");

    act(cx, h, |w, cx| {
        show_mix(w, cx);
        assert_on_screen(w, SharedString::from(trigger.clone()));
        tab_to(w, cx, &trigger);
        w.press("enter", cx);
        select_menu_item(w, cx, m::NEW_GROUP.text(cx));
    });
    act(cx, h, |w, cx| {
        for id in ["new-group-name", "new-group-create", "mixer-overlay-close"] {
            assert_on_screen(w, id);
        }
        assert_eq!(w.find("new-group-name").focused(), Some(true));
        w.press("enter", cx);
    });

    let [group] = groups(cx, &view)[..] else {
        panic!("one group");
    };
    let order: Vec<_> = routing(cx, &view).iter().map(|channel| channel.0).collect();
    assert_eq!(order, [a, b, group, ChannelId::Master]);
    assert_eq!(routing(cx, &view)[2].1, name);
    assert_eq!(output(cx, &view, a), group);
    assert_eq!(output(cx, &view, b), ChannelId::Master);
    assert_eq!(history_len(cx, &view), edits + 1);
    act(cx, h, |w, cx| {
        assert!(w.try_find("mixer-overlay-close").is_none());
        assert_eq!(
            w.find(SharedString::from(trigger.clone())).focused(),
            Some(true)
        );
        w.press(UNDO, cx);
    });
    assert_eq!(routing(cx, &view), before);
    assert_eq!(history_len(cx, &view), edits);
}

#[gpui_kit::test]
async fn a_group_is_created_by_keyboard_in_english(cx: &mut TestAppContext) {
    creates_a_group_by_keyboard(cx, "en-US", "Group 1").await;
}

#[gpui_kit::test]
async fn a_group_is_created_by_keyboard_in_korean(cx: &mut TestAppContext) {
    creates_a_group_by_keyboard(cx, "ko-KR", "그룹 1").await;
}

async fn group_controls_fit(cx: &mut TestAppContext, system_tag: &'static str) {
    set_locale(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let group = add_group(cx, h, &view, "Drums", &[track]);
    select(cx, h, &view, group);

    for (width, height) in [(640., 480.), (1280., 800.)] {
        cx.simulate_window_resize(h, size(px(width), px(height)));
        act(cx, h, |w, cx| {
            show_mix(w, cx);
            let master = w.find("mix-peak-Master").bounds();
            let reference = w
                .find(SharedString::from(format!("mix-peak-{track:?}")))
                .bounds();
            for id in [track, group] {
                for control in ["mix-output", "mix-mute", "mix-solo", "mix-channel"] {
                    assert_on_screen(w, SharedString::from(format!("{control}-{id:?}")));
                }
                // The output row leaves every fader ending level with Master's.
                let peak = w
                    .find(SharedString::from(format!("mix-peak-{id:?}")))
                    .bounds();
                assert_eq!(peak.top(), reference.top());
                assert_eq!(peak.bottom(), master.bottom());
            }
            choose(
                w,
                cx,
                format!("mix-output-{group:?}"),
                m::NEW_GROUP.text(cx),
            );
        });
        act(cx, h, |w, cx| {
            for id in ["new-group-name", "new-group-create", "mixer-overlay-close"] {
                assert_on_screen(w, id);
            }
            w.press("escape", cx);
        });
    }
    // The Inspector folds away in the smaller window.
    act(cx, h, |w, cx| w.press("f4", cx));
    act(cx, h, |w, _| {
        assert_on_screen(w, "inspector-output");
        for control in [
            "inspector-output",
            "inspector-group-name",
            "inspector-remove-group",
        ] {
            assert_on_screen(w, SharedString::from(format!("{control}-{group:?}")));
        }
    });
}

#[gpui_kit::test]
async fn group_controls_fit_both_windows_in_english(cx: &mut TestAppContext) {
    group_controls_fit(cx, "en-US").await;
}

#[gpui_kit::test]
async fn group_controls_fit_both_windows_in_korean(cx: &mut TestAppContext) {
    group_controls_fit(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn escape_closes_the_new_group_popover_without_an_edit(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let edits = history_len(cx, &view);
    let trigger = format!("mix-output-{track:?}");
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        choose(w, cx, trigger.clone(), "New group…");
    });
    act(cx, h, |w, cx| {
        assert_eq!(w.find("new-group-name").focused(), Some(true));
        w.press("escape", cx);
    });
    assert_eq!(history_len(cx, &view), edits);
    act(cx, h, |w, _| {
        assert!(w.try_find("mixer-overlay-close").is_none());
        assert_eq!(w.find(SharedString::from(trigger)).focused(), Some(true));
    });
}

#[gpui_kit::test]
async fn every_group_action_is_one_undo_step(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let a = add_track(cx, h, &view);
    let b = add_track(cx, h, &view);
    let edits = history_len(cx, &view);
    let mut states = vec![routing(cx, &view)];
    let mut record = |cx: &mut TestAppContext| {
        states.push(routing(cx, &view));
        assert_eq!(history_len(cx, &view), edits + states.len() - 1);
    };

    act(cx, h, |w, cx| {
        show_mix(w, cx);
        choose(w, cx, format!("mix-output-{a:?}"), "New group…");
    });
    act(cx, h, |w, cx| {
        w.click(format!("new-group-member-{b:?}"), cx);
        w.click("new-group-create", cx);
    });
    let [group] = groups(cx, &view)[..] else {
        panic!("one group");
    };
    assert_eq!(output(cx, &view, a), group);
    assert_eq!(output(cx, &view, b), group);
    record(cx);

    act(cx, h, |w, cx| {
        choose(w, cx, format!("mix-output-{a:?}"), "Master");
    });
    assert_eq!(output(cx, &view, a), ChannelId::Master);
    record(cx);

    let name = format!("slots-group-name-{group:?}");
    act(cx, h, |w, cx| {
        w.click(format!("mix-inserts-{group:?}"), cx);
    });
    act(cx, h, |w, cx| {
        w.click(SharedString::from(name.clone()), cx);
        w.press(SELECT_ALL, cx);
        w.input("Drums", cx);
        w.press("enter", cx);
    });
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.channel(group).unwrap().name(), "Drums");
    });
    record(cx);
    // Escape leaves the name field first, then closes the popover.
    act(cx, h, |w, cx| {
        w.press("escape", cx);
        assert!(w.find("mixer-overlay-close").visible());
        w.press("escape", cx);
        assert!(w.try_find("mixer-overlay-close").is_none());
    });

    act(cx, h, |w, cx| {
        w.click(format!("mix-inserts-{group:?}"), cx);
    });
    act(cx, h, |w, cx| {
        w.click(format!("slots-remove-group-{group:?}"), cx);
    });
    assert!(groups(cx, &view).is_empty());
    record(cx);

    while states.pop().is_some() && !states.is_empty() {
        act(cx, h, |w, cx| w.press(UNDO, cx));
        assert_eq!(&routing(cx, &view), states.last().unwrap());
    }
    assert_eq!(history_len(cx, &view), edits);
}

#[gpui_kit::test]
async fn a_typed_group_name_survives_selecting_another_group(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let a = add_track(cx, h, &view);
    let b = add_track(cx, h, &view);
    let first = add_group(cx, h, &view, "Group 1", &[a]);
    let second = add_group(cx, h, &view, "Group 2", &[b]);
    select(cx, h, &view, first);
    let edits = history_len(cx, &view);
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        show_mix(w, cx);
        w.click(format!("inspector-group-name-{first:?}"), cx);
        w.press(SELECT_ALL, cx);
        w.input("Drums", cx);
    });
    act(cx, h, |w, cx| {
        w.click(format!("mix-channel-{second:?}"), cx)
    });
    cx.run_until_parked();
    let names: Vec<_> = routing(cx, &view)
        .into_iter()
        .filter(|channel| channel.0.is_group())
        .map(|channel| channel.1)
        .collect();
    assert_eq!(names, ["Drums", "Group 2"]);
    assert_eq!(history_len(cx, &view), edits + 1);
}

#[gpui_kit::test]
async fn the_output_menu_omits_choices_that_would_loop(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let outer = add_group(cx, h, &view, "Group 1", &[track]);
    // The second group sits between the track and the first one.
    let inner = add_group(cx, h, &view, "Group 2", &[track]);
    assert_eq!(output(cx, &view, inner), outer);
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click(format!("mix-output-{outer:?}"), cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label("Group 2").is_none());
        assert_eq!(menu.find_by_label("Master").checked(), Some(true));
        w.press("escape", cx);
    });
    act(cx, h, |w, cx| {
        w.click(format!("mix-output-{inner:?}"), cx);
        let menu = w.within("popup-menu");
        assert_eq!(menu.find_by_label("Group 1").checked(), Some(true));
    });
}

#[gpui_kit::test]
async fn the_route_text_names_every_bus(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    add_group(cx, h, &view, "Group 1", &[track]);
    select(cx, h, &view, track);
    let name = cx.update(|cx| {
        view.read(cx)
            .session
            .channel(track)
            .unwrap()
            .name()
            .to_owned()
    });
    act(cx, h, |w, cx| {
        w.press("f4", cx);
        show_mix(w, cx);
        let route = format!("{name} → Group 1 → Master → Output 1/2");
        assert_eq!(w.find("audio-channel-route").label(), Some(route.as_str()));
        assert_eq!(w.find("inspector-output").label(), Some("Output · Group 1"));
    });
}

#[gpui_kit::test]
async fn a_long_output_name_stays_inside_its_strip(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    add_group(
        cx,
        h,
        &view,
        "Every drum and percussion microphone",
        &[track],
    );
    // Standard and Compact rows.
    for window in [size(px(640.), px(480.)), size(px(1280.), px(800.))] {
        cx.simulate_window_resize(h, window);
        act(cx, h, |w, cx| {
            show_mix(w, cx);
            let bounds = |id: String| w.find(SharedString::from(id)).bounds();
            let strip = bounds(format!("mix-strip-{track:?}"));
            let output = bounds(format!("mix-output-{track:?}"));
            assert!(
                output.left() >= strip.left() && output.right() <= strip.right(),
                "{output:?} in {strip:?}"
            );
        });
    }
}

#[gpui_kit::test]
async fn a_group_strip_solos_sends_and_filters(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let group = add_group(cx, h, &view, "Group 1", &[track]);
    cx.simulate_window_resize(h, size(px(1920.), px(1080.)));
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        for control in ["mix-mute", "mix-solo", "mix-add-send"] {
            assert_on_screen(w, SharedString::from(format!("{control}-{group:?}")));
        }
        assert!(
            w.try_find(SharedString::from(format!("mix-arm-{group:?}")))
                .is_none()
        );
        let strip = w
            .find(SharedString::from(format!("mix-strip-{group:?}")))
            .bounds();
        assert_eq!(w.find("mix-divider-groups").bounds().left(), strip.left());
        w.click(format!("mix-solo-{group:?}"), cx);
        assert!(view.read(cx).session.solo(group));
        w.click("mix-filter-kind", cx);
        select_menu_item(w, cx, "Group");
    });
    act(cx, h, |w, _| {
        assert!(
            w.find(SharedString::from(format!("mix-list-channel-{group:?}")))
                .visible()
        );
        assert!(
            w.try_find(SharedString::from(format!("mix-list-channel-{track:?}")))
                .is_none()
        );
    });
}

#[gpui_kit::test]
async fn m_and_s_show_what_mute_and_solo_leave_to_hear(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let other = add_track(cx, h, &view);
    let group = add_group(cx, h, &view, "Group 1", &[track]);
    cx.simulate_window_resize(h, size(px(1920.), px(1080.)));
    let button = |w: &Window, key: &str| {
        [track, other, group].map(|id| {
            let [strip, header] = ["mix", "header"]
                .map(|region| w.find(SharedString::from(format!("{region}-{key}-{id:?}"))));
            assert_eq!(strip.checked(), header.checked());
            strip.checked().unwrap()
        })
    };
    let lit = |w: &Window| button(w, "mute");
    let look = |w: &Window| {
        let mute = w.find("mix-mute-Master");
        (mute.label().map(str::to_owned), mute.checked())
    };
    act(cx, h, |w, cx| {
        show_mix(w, cx);
        w.click("mix-mute-Master", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(look(w), (Some("Master · Mute".into()), Some(true)));
        w.click(format!("mix-solo-{track:?}"), cx);
    });
    act(cx, h, |w, cx| {
        let lifted = "Master · Mute · lifted by solo";
        assert_eq!(look(w), (Some(lifted.into()), Some(false)));
        assert_eq!(lit(w), [false, true, false]);
        assert_eq!(button(w, "solo"), [true, false, true]);
        w.click(format!("header-solo-{group:?}"), cx);
        assert!(!view.read(cx).session.has_solo());
        w.click(format!("mix-solo-{track:?}"), cx);
        w.click(format!("mix-mute-{other:?}"), cx);
        assert_eq!(view.read(cx).session.soloed(), [track, other]);
    });
    act(cx, h, |w, cx| {
        assert_eq!(lit(w), [false; 3]);
        assert_eq!(button(w, "solo"), [true; 3]);
        w.click("mix-mute-Master", cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(look(w), (Some("Master · Mute".into()), Some(true)));
        assert!(!view.read(cx).session.has_solo());
        w.click(format!("mix-mute-{group:?}"), cx);
    });
    act(cx, h, |w, cx| {
        assert_eq!(lit(w), [true, false, true]);
        w.click(format!("header-mute-{track:?}"), cx);
    });
    act(cx, h, |w, _| assert_eq!(lit(w), [false, false, true]));
}

#[gpui_kit::test]
async fn returns_and_master_have_a_solo_button(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let other = add_track(cx, h, &view);
    cx.simulate_window_resize(h, size(px(1920.), px(1080.)));
    let room = act(cx, h, |w, cx| {
        show_mix(w, cx);
        view.update(cx, |app, cx| {
            let operation = RoutingOp::AddReturn {
                source: Some(track),
                unit: BuiltInEffect::Equalizer.unit(),
            };
            app.routing_edit(operation, w, cx);
            let mut ids = app.session.channels().iter().map(|channel| channel.id());
            ids.find(|id| matches!(id, ChannelId::Fx(_))).unwrap()
        })
    });
    let on = |w: &Window, key: &str, id: ChannelId| {
        let id = SharedString::from(format!("mix-{key}-{id:?}"));
        assert_on_screen(w, id.clone());
        w.find(id).checked().unwrap()
    };
    let label = |w: &Window| {
        let solo = w.find(SharedString::from(format!("mix-solo-{room:?}")));
        solo.label().unwrap().to_owned()
    };
    act(cx, h, |w, cx| {
        assert!(!on(w, "solo", room) && !on(w, "solo", ChannelId::Master));
        assert!(label(w).ends_with(" · Solo · Solo safe"));
        w.click(format!("mix-solo-{room:?}"), cx);
    });
    act(cx, h, |w, cx| {
        assert!(on(w, "solo", room) && on(w, "solo", ChannelId::Master));
        assert!(!on(w, "solo", track) && !on(w, "mute", track));
        assert!(on(w, "mute", other));
        w.click("mix-solo-Master", cx);
        assert!(!view.read(cx).session.has_solo());
        w.click("mix-solo-Master", cx);
        assert_eq!(view.read(cx).session.soloed(), [track, other, room]);
        w.click("mix-solo-Master", cx);
    });

    // Shift with a click or with Enter switches solo safe.
    let safe = |cx: &App, id| view.read(cx).session.solo_safe(id);
    let solo = SharedString::from(format!("mix-solo-{room:?}"));
    act(cx, h, |w, cx| {
        w.click_with_modifiers(solo.clone(), Modifiers::shift(), cx);
        assert!(!safe(cx, room) && !view.read(cx).session.has_solo());
    });
    act(cx, h, |w, cx| {
        assert!(label(w).ends_with(" · Solo"));
        tab_to(w, cx, &format!("mix-solo-{track:?}"));
        for key in ["shift-enter", "shift-space"] {
            let before = safe(cx, track);
            w.press(key, cx);
            assert_ne!(safe(cx, track), before, "{key}");
        }
        assert!(!view.read(cx).session.has_solo());
        for region in ["mix", "header"] {
            let solo = format!("{region}-solo-{track:?}");
            w.click_with_modifiers(solo, Modifiers::shift(), cx);
        }
        assert!(!safe(cx, track));
        w.click_with_modifiers("mix-solo-Master", Modifiers::shift(), cx);
        assert!(view.read(cx).session.has_solo());
    });
}

async fn group_rows_follow_tracks(cx: &mut TestAppContext, system_tag: &'static str) {
    use crate::messages::timeline as track;

    set_locale(cx, system_tag);
    let (h, view) = unavailable_audio(cx).await;
    let a = add_track(cx, h, &view);
    let b = add_track(cx, h, &view);
    let group = add_group(cx, h, &view, "Drums", &[a]);
    act(cx, h, |w, cx| {
        let last = w
            .find(SharedString::from(format!("timeline-header-{b:?}")))
            .bounds();
        let header = SharedString::from(format!("timeline-header-{group:?}"));
        assert_on_screen(w, header.clone());
        assert!(w.find(header).bounds().top() >= last.bottom());
        for control in ["header-mute", "header-solo"] {
            assert_on_screen(w, SharedString::from(format!("{control}-{group:?}")));
        }
        for control in [
            "header-arm",
            "header-monitor",
            "header-input",
            "header-number",
        ] {
            let id = SharedString::from(format!("{control}-{group:?}"));
            assert!(w.try_find(id).is_none(), "{control}");
        }
        w.click(format!("header-name-{b:?}"), cx);
        w.press("down", cx);
        assert_eq!(view.read(cx).selected, group);
        w.press("up", cx);
        assert_eq!(view.read(cx).selected, b);
    });
    cx.simulate_window_resize(h, size(px(640.), px(480.)));
    act(cx, h, |w, cx| {
        for control in ["header-mute", "header-solo"] {
            assert_on_screen(w, SharedString::from(format!("{control}-{group:?}")));
        }
        let arm = SharedString::from(format!("header-arm-{group:?}"));
        assert!(w.try_find(arm).is_none());
        // The shortest rows fold the header switches into one menu.
        view.update(cx, |app, cx| app.change_lane_height(32., w, cx));
    });
    act(cx, h, |w, cx| {
        let actions = SharedString::from(format!("header-actions-{group:?}"));
        assert_on_screen(w, actions.clone());
        w.click(actions, cx);
        let menu = w.within("popup-menu");
        for label in [track::MUTE, track::SOLO, track::SOLO_SAFE] {
            assert!(menu.try_find_by_label(label.text(cx)).is_some());
        }
        for label in [track::ARM, track::MONITOR] {
            assert!(menu.try_find_by_label(label.text(cx)).is_none());
        }
    });
}

#[gpui_kit::test]
async fn group_rows_follow_tracks_in_arrange(cx: &mut TestAppContext) {
    group_rows_follow_tracks(cx, "en-US").await;
}

#[gpui_kit::test]
async fn group_rows_follow_tracks_in_a_korean_arrange(cx: &mut TestAppContext) {
    group_rows_follow_tracks(cx, "ko-KR").await;
}

#[gpui_kit::test]
async fn a_group_lane_takes_no_clips_or_ranges(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let source = wav(dir.path(), "Kick.wav", 48_000, 48_000);
    let dropped = wav(dir.path(), "Snare.wav", 48_000, 24_000);
    let (h, view, _output) = open_manual(cx).await;
    let track = import_at_start(cx, h, &view, source).await;
    let group = add_group(cx, h, &view, "Drums", &[track]);
    let unchanged = cx.update(|cx| {
        let app = view.read(cx);
        (
            app.session.revision(),
            app.session.channels().len(),
            app.session.clips().len(),
        )
    });
    let assert_unchanged = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(
                (
                    app.session.revision(),
                    app.session.channels().len(),
                    app.session.clips().len(),
                ),
                unchanged
            );
        });
    };
    let at = |w: &Window, id: ChannelId, fraction: f32| {
        let lane = w.find(SharedString::from(format!("timeline-lane-{id:?}")));
        point(ruler_at(w, fraction).x, lane.bounds().center().y)
    };

    act(cx, h, |w, cx| {
        let position = at(w, group, 0.3);
        drop_files(w, cx, position, vec![dropped]);
    });
    assert_unchanged(cx);

    act(cx, h, |w, cx| {
        w.press("f4", cx);
        w.click(format!("header-name-{track:?}"), cx);
        w.press("2", cx);
        // The same drag on the track's own lane selects a range.
        w.drag(at(w, track, 0.3), at(w, track, 0.5), cx);
        assert!(w.find("inspector-time-range").visible());
        w.press("escape", cx);
        assert!(w.try_find("inspector-time-range").is_none());
        w.drag(at(w, track, 0.3), at(w, group, 0.5), cx);
        assert!(w.try_find("inspector-time-range").is_none());
        w.drag(at(w, group, 0.3), at(w, group, 0.5), cx);
        assert!(w.try_find("inspector-time-range").is_none());
        w.press("1", cx);
    });

    let clip = cx.update(|cx| view.read(cx).session.clips()[0].id());
    act(cx, h, |w, cx| {
        w.click(format!("timeline-clip-{clip:?}"), cx);
        w.press(COPY, cx);
        let position = at(w, group, 0.5);
        let lane = w.find(SharedString::from(format!("timeline-lane-{group:?}")));
        let offset = position - lane.bounds().origin;
        w.click_at(format!("timeline-lane-{group:?}"), offset, cx);
        let app = view.read(cx);
        assert_eq!(app.selected, group);
        assert!(app.transport.beat > 0.);
        w.press(PASTE, cx);
    });
    assert_unchanged(cx);
    act(cx, h, |w, cx| {
        assert!(w.try_find("confirm-replace").is_none());
        // Enter on a group's name opens no editor: there is no clip to edit.
        w.click(format!("header-name-{group:?}"), cx);
        w.press("enter", cx);
        assert!(w.try_find("edit-ruler").is_none());
    });
    assert_unchanged(cx);
}

#[gpui_kit::test]
async fn a_group_volume_lane_opens(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let group = add_group(cx, h, &view, "Drums", &[track]);
    act(cx, h, |w, cx| {
        w.click(format!("header-name-{group:?}"), cx);
        w.click("arrange-automation", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, _| {
        let row = w
            .find(SharedString::from(format!("timeline-lane-{group:?}")))
            .bounds();
        let lane = SharedString::from(format!("automation-lane-{group:?}"));
        assert_on_screen(w, lane.clone());
        assert!(w.find(lane).bounds().top() >= row.bottom());
    });
}
