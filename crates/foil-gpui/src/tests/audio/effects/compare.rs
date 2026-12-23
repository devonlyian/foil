use super::window::{drive, is_open, open_editor};
use super::*;

fn add_eq(
    cx: &mut TestAppContext,
    h: AnyWindowHandle,
    view: &Entity<FoilApp>,
    track: ChannelId,
) -> DeviceId {
    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::Insert {
                    channel: track,
                    index: 0,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
        });
    });
    cx.run_until_parked();
    inserts(cx, view, track)[0]
}

fn channel_name(cx: &mut TestAppContext, view: &Entity<FoilApp>, id: ChannelId) -> String {
    cx.update(|cx| view.read(cx).session.channel(id).unwrap().name().to_owned())
}

/// The channel the open editor compares with.
fn comparison(cx: &mut TestAppContext, view: &Entity<FoilApp>) -> Option<ChannelId> {
    cx.update(|cx| {
        let effect = &view.read(cx).effect_windows[0].view;
        effect.read(cx).spectrum.comparison()
    })
}

fn compare_with(cx: &mut TestAppContext, editor: AnyWindowHandle, label: &str) {
    drive(cx, editor, |w, cx| choose(w, cx, "eq-compare", label));
}

fn assert_nothing_compared(cx: &mut TestAppContext, editor: AnyWindowHandle) {
    act(cx, editor, |w, _| {
        assert_eq!(w.find("eq-compare").label(), Some("Compare with: None"));
        assert!(w.try_find("eq-compare-legend").is_none());
        assert!(w.try_find("eq-masking").is_none());
    });
}

#[gpui_kit::test]
async fn any_channel_but_the_editors_own_can_be_compared(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, own);
    let editor = open_editor(cx, h, &view, own, device);
    let own_name = channel_name(cx, &view, own);
    let other_name = channel_name(cx, &view, other);
    assert_eq!(comparison(cx, &view), None);
    assert_nothing_compared(cx, editor);
    let edits = history_len(cx, &view);

    drive(cx, editor, |w, cx| {
        w.click("eq-compare", cx);
        let menu = w.within("popup-menu");
        assert!(menu.try_find_by_label(&own_name).is_none());
        assert!(menu.try_find_by_label(&other_name).is_some());
        assert!(menu.try_find_by_label("Master").is_some());
        w.press("escape", cx);
    });
    assert!(is_open(cx, editor));

    for (name, id) in [(other_name.as_str(), other), ("Master", ChannelId::Master)] {
        compare_with(cx, editor, name);
        assert_eq!(comparison(cx, &view), Some(id));
        act(cx, editor, |w, _| {
            let label = format!("Compare with: {name}");
            assert_eq!(w.find("eq-compare").label(), Some(label.as_str()));
            assert!(w.find("eq-compare-legend").visible());
        });
    }

    compare_with(cx, editor, "None");
    assert_eq!(comparison(cx, &view), None);
    assert_nothing_compared(cx, editor);
    // What is compared is a way of looking, not part of the project.
    assert_eq!(history_len(cx, &view), edits);
}

#[gpui_kit::test]
async fn a_compared_channel_that_leaves_the_project_is_not_selected_again(cx: &mut TestAppContext) {
    let (h, view, _output) = open_manual(cx).await;
    let own = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, own);
    let bus = act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(
                RoutingOp::AddReturn {
                    source: None,
                    unit: BuiltInEffect::Equalizer.unit(),
                },
                w,
                cx,
            );
            app.session
                .channels()
                .iter()
                .find(|channel| !matches!(channel.id(), ChannelId::Master) && channel.id() != own)
                .unwrap()
                .id()
        })
    });
    cx.run_until_parked();
    let editor = open_editor(cx, h, &view, own, device);
    let name = channel_name(cx, &view, bus);
    compare_with(cx, editor, &name);
    assert_eq!(comparison(cx, &view), Some(bus));

    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            app.routing_edit(RoutingOp::RemoveReturn(bus), w, cx)
        });
    });
    cx.run_until_parked();
    assert_eq!(comparison(cx, &view), None);
    assert_nothing_compared(cx, editor);

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(channel_name(cx, &view, bus), name);
    assert_eq!(comparison(cx, &view), None);
    assert_nothing_compared(cx, editor);
}

/// Two seconds of a 1 kHz tone.
fn tone(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = wav(dir, name, 48_000, 96_000);
    let mut bytes = std::fs::read(&path).unwrap();
    for (frame, sample) in bytes[44..].as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let phase = std::f64::consts::TAU * frame as f64 / 48.;
        sample.copy_from_slice(&((phase.sin() * 8192.) as i16).to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    path
}

#[gpui_kit::test]
async fn two_tracks_playing_the_same_tone_are_marked_as_possible_masking(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths = vec![tone(dir.path(), "Low.wav"), tone(dir.path(), "Lead.wav")];
    let (h, view, mut output) = open_manual(cx).await;
    act(cx, h, |w, cx| {
        drop_files(w, cx, ruler_at(w, 0.), paths);
    });
    wait_for_placement(cx, h).await;
    act(cx, h, |w, cx| w.press("enter", cx));
    wait_for_clips(cx, h, &view, 2).await;
    let (own, other) = cx.update(|cx| {
        let clips = view.read(cx).session.clips();
        (clips[0].channel(), clips[1].channel())
    });
    assert_ne!(own, other);
    let device = add_eq(cx, h, &view, own);
    let editor = open_editor(cx, h, &view, own, device);
    let name = channel_name(cx, &view, other);
    compare_with(cx, editor, &name);

    drive(cx, editor, |w, cx| w.press("space", cx));
    // Enough to fill the analysis window, well short of the end of the tone.
    for _ in 0..12 {
        render(&mut output, 4096);
        advance_meter(cx);
    }
    cx.update(|cx| {
        let effect = view.read(cx).effect_windows[0].view.read(cx);
        assert!(!effect.spectrum.reference().is_empty());
        assert_ne!(effect.spectrum.masking(), 0);
    });
    act(cx, editor, |w, _| {
        assert_eq!(w.find("eq-masking").label(), Some("Possible masking"));
    });

    compare_with(cx, editor, "None");
    cx.update(|cx| {
        let effect = view.read(cx).effect_windows[0].view.read(cx);
        assert!(effect.spectrum.reference().is_empty());
        assert_eq!(effect.spectrum.masking(), 0);
    });
    assert_nothing_compared(cx, editor);
}

#[gpui_kit::test]
async fn a_channel_is_chosen_with_the_keyboard_and_focus_returns_to_the_menu(
    cx: &mut TestAppContext,
) {
    let (h, view, _output) = open_manual(cx).await;
    add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, own);
    let editor = open_editor(cx, h, &view, own, device);

    // Escape closes the menu, not the window behind it.
    drive(cx, editor, |w, cx| {
        tab_to(w, cx, "eq-compare");
        w.press("enter", cx);
    });
    drive(cx, editor, |w, cx| w.press("escape", cx));
    assert!(is_open(cx, editor));
    act(cx, editor, |w, _| {
        assert_eq!(w.find("eq-compare").focused(), Some(true));
    });

    // The first item is None, the next one a channel.
    drive(cx, editor, |w, cx| w.press("enter", cx));
    drive(cx, editor, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        w.press("enter", cx);
    });
    let chosen = comparison(cx, &view).expect("a compared channel");
    assert_ne!(chosen, own);
    act(cx, editor, |w, _| {
        assert_eq!(w.find("eq-compare").focused(), Some(true));
    });
}

async fn comparison_at_the_smallest_size(cx: &mut TestAppContext, system_tag: &'static str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view, _output) = open_manual(cx).await;
    let other = add_track(cx, h, &view);
    let own = add_track(cx, h, &view);
    let device = add_eq(cx, h, &view, own);
    let editor = open_editor(cx, h, &view, own, device);
    drive(cx, editor, |w, cx| w.click("eq-add-band", cx));
    cx.simulate_window_resize(editor, size(px(640.), px(420.)));
    let name = channel_name(cx, &view, other);
    compare_with(cx, editor, &name);

    assert_eq!(comparison(cx, &view), Some(other));
    act(cx, editor, |w, _| {
        // A translated trigger still names the channel it compares with.
        assert!(w.find("eq-compare").label().unwrap().ends_with(&name));
        for id in [
            "eq-bypass",
            "eq-add-band",
            "eq-spectrum",
            "eq-compare",
            "eq-compare-legend",
            "eq-graph",
            "eq-band-1",
        ] {
            assert_on_screen(w, id);
        }
        assert!(w.find("eq-graph").bounds().size.height >= px(120.));
    });
}

#[gpui_kit::test]
async fn the_comparison_fits_the_smallest_editor_in_english(cx: &mut TestAppContext) {
    comparison_at_the_smallest_size(cx, "en-US").await;
}

#[gpui_kit::test]
async fn the_comparison_fits_the_smallest_editor_in_korean(cx: &mut TestAppContext) {
    comparison_at_the_smallest_size(cx, "ko-KR").await;
}
