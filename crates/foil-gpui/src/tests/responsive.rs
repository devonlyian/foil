use std::time::Duration;

use gpui_kit::{
    AnyWindowHandle, App, AppContext, MouseButton, ScrollDelta, TestAppContext, Window, point, px,
    size,
    test::{TestAppContextExt, TestEventExt, TestWindowExt},
};

use super::open;
use crate::{initialize, theme};

/// Moves the keyboard selection to `label` so a long menu scrolls it into view, as a user would.
pub(super) fn select_menu_item(window: &mut Window, cx: &mut App, label: &str) {
    let mut menu = window.within("popup-menu");
    for _ in 0..48 {
        if let Some(item) = menu.try_find_by_label(label)
            && item.selected() == Some(true)
        {
            assert!(item.visible(), "keyboard-selected {label} is clipped");
            menu.press("enter", cx);
            return;
        }
        menu.press("down", cx);
    }
    panic!("menu keyboard navigation did not reach {label}");
}

pub(super) async fn choose_view(cx: &mut TestAppContext, handle: AnyWindowHandle, label: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.click("view", cx);
        select_menu_item(window, cx, label);
    })
    .unwrap();
    cx.wait_for(handle, Duration::from_secs(1), |window, _| {
        window.try_find("popup-menu").is_none()
    })
    .await;
}

fn visible(window: &Window, id: &'static str) -> bool {
    window.try_find(id).is_some_and(|element| element.visible())
}

#[gpui_kit::test]
async fn view_menu_reaches_alternate_workspaces_in_narrow_windows(cx: &mut TestAppContext) {
    cx.update(initialize).unwrap();
    for (width, height, dock_fits) in [(640., 480., false), (683., 768., true)] {
        let (handle, _) = open(cx, width, height).await;
        choose_view(cx, handle, "Assistant").await;
        cx.update_window(handle, |_, window, _| {
            assert!(visible(window, "check-PianoEq"));
            assert!(!visible(window, "timeline-ruler"));
            assert!(!visible(window, "mix-channel-Master"));
            assert!(visible(window, "position"));
        })
        .unwrap();

        choose_view(cx, handle, "Mix").await;
        cx.update_window(handle, |_, window, _| {
            assert!(visible(window, "mix-channel-Master"));
            assert_eq!(visible(window, "timeline-ruler"), dock_fits);
            assert!(!visible(window, "check-PianoEq"));
            assert!(visible(window, "position"));
        })
        .unwrap();

        choose_view(cx, handle, "Edit").await;
        cx.update_window(handle, |_, window, _| {
            assert!(visible(window, "edit-value"));
            assert_eq!(visible(window, "timeline-ruler"), dock_fits);
            assert!(!visible(window, "mix-channel-Master"));
            assert!(visible(window, "position"));
        })
        .unwrap();

        choose_view(cx, handle, "Assistant").await;
        cx.update_window(handle, |_, window, _| {
            assert!(!visible(window, "timeline-ruler"));
        })
        .unwrap();
        choose_view(cx, handle, "Arrange").await;
        cx.update_window(handle, |_, window, _| {
            assert!(visible(window, "timeline-ruler"));
            assert!(!visible(window, "check-PianoEq"));
            assert_eq!(visible(window, "edit-value"), dock_fits);
        })
        .unwrap();
    }
}

#[gpui_kit::test]
async fn dock_drag_request_survives_clamping_and_restore(cx: &mut TestAppContext) {
    cx.update(initialize).unwrap();
    let (h, view) = open(cx, 1628., 1044.).await;
    let requested = cx
        .update_window(h, |_, w, cx| {
            w.render_frame(cx);
            let before = view.read(cx).layout(w).dock;
            let grab = w.find("resize-dock").bounds().center();
            let target = grab - point(px(0.), px(236.));
            w.pointer_down(grab, MouseButton::Left, cx);
            w.pointer_move(grab - point(px(0.), px(12.)), Some(MouseButton::Left), cx);
            w.pointer_move(target, Some(MouseButton::Left), cx);
            w.pointer_up(target, MouseButton::Left, cx);
            let layout = view.read(cx).layout(w);
            assert!(layout.dock > before && layout.show_arrange);
            let bank = w.find("mixer-bank").bounds();
            assert!(bank.top() >= w.find("timeline-ruler").bounds().bottom());
            assert!(bank.bottom() < w.find("position").bounds().top());
            layout.dock
        })
        .unwrap();
    cx.simulate_window_resize(h, size(px(1000.), px(732.)));
    cx.update_window(h, |_, w, cx| {
        w.render_frame(cx);
        assert!(view.read(cx).layout(w).dock < requested);
        assert!(visible(w, "position") && visible(w, "mix-channel-Master"));
    })
    .unwrap();
    cx.simulate_window_resize(h, size(px(1628.), px(1044.)));
    cx.update_window(h, |_, w, cx| {
        w.render_frame(cx);
        assert_eq!(view.read(cx).layout(w).dock, requested);
        assert!(visible(w, "timeline-ruler"));
    })
    .unwrap();
}

const DRAFT: &str = "Keep the ending";

fn reveal_comparison_control(window: &mut Window, id: &'static str, cx: &mut App) {
    let viewport = window.find("comparison-scroll").bounds();
    let target = window.find(id).bounds().center();
    if target.y <= viewport.top() || target.y >= viewport.bottom() {
        window.scroll(
            "comparison-scroll",
            ScrollDelta::Pixels(point(px(0.), viewport.center().y - target.y)),
            cx,
        );
    }
    assert!(visible(window, id), "{id} did not scroll into view");
}

fn assert_comparison_preserved(window: &mut Window, cx: &mut App) {
    for (id, checked) in [("check-VocalEq", false), ("check-PianoEq", true)] {
        reveal_comparison_control(window, id, cx);
        assert_eq!(window.find(id).checked(), Some(checked), "{id}");
    }
    reveal_comparison_control(window, "draft", cx);
    assert_eq!(window.find("draft").value(), Some(DRAFT));
}

#[gpui_kit::test]
async fn comparison_survives_band_sidebar_and_theme_changes(cx: &mut TestAppContext) {
    cx.update(initialize).unwrap();
    let (handle, _) = open(cx, 683., 768.).await;
    choose_view(cx, handle, "Assistant").await;
    cx.update_window(handle, |_, window, cx| {
        for id in ["check-VocalEq", "check-PianoEq"] {
            reveal_comparison_control(window, id, cx);
            window.click(id, cx);
        }
        reveal_comparison_control(window, "draft", cx);
        window.click("draft", cx);
        window.input(DRAFT, cx);
        assert_comparison_preserved(window, cx);
    })
    .unwrap();

    choose_view(cx, handle, "Arrange").await;
    cx.simulate_window_resize(handle, size(px(960.), px(1440.)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for id in ["timeline-ruler", "assistant", "mix-channel-Master"] {
            assert!(visible(window, id));
        }
        let ruler = window.find("timeline-ruler").bounds();
        let tabs = window.find("assistant").bounds();
        let band = window.find("comparison-scroll").bounds();
        let mix = window.find("mixer-bank").bounds();
        assert!(ruler.bottom() <= tabs.top() && band.bottom() < mix.top());
        assert!(band.left() < ruler.left() && band.right() >= ruler.right() - px(1.));
        assert_comparison_preserved(window, cx);
    })
    .unwrap();

    choose_view(cx, handle, "Light theme").await;
    cx.update_window(handle, |_, window, cx| {
        assert!(!theme::dark(cx));
        assert_comparison_preserved(window, cx);
    })
    .unwrap();

    for (width, height) in [
        (1628., 1044.),
        (1280., 800.),
        (1001., 732.),
        (1000., 732.),
        (1001., 732.),
        (1628., 1044.),
    ] {
        cx.simulate_window_resize(handle, size(px(width), px(height)));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            let ruler = window.find("timeline-ruler").bounds();
            let sidebar = window.find("comparison-scroll").bounds();
            assert!(sidebar.left() >= ruler.right());
            assert_comparison_preserved(window, cx);
        })
        .unwrap();
    }

    choose_view(cx, handle, "Dark theme").await;
    cx.update_window(handle, |_, window, cx| {
        assert!(theme::dark(cx));
        assert_comparison_preserved(window, cx);
    })
    .unwrap();

    cx.simulate_window_resize(handle, size(px(683.), px(768.)));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(visible(window, "timeline-ruler"));
        assert!(window.try_find("draft").is_none());
    })
    .unwrap();
    choose_view(cx, handle, "Assistant").await;
    cx.update_window(handle, |_, window, cx| {
        assert_comparison_preserved(window, cx);
    })
    .unwrap();
}
