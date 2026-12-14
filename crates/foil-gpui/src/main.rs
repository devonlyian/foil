use gpui_kit::component::label::Label;
use gpui_kit::*;

struct FoilApp;

impl Render for FoilApp {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Label::new("Foil").id("app-name"))
    }
}

fn open_app(
    options: WindowOptions,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<FoilApp>)>> {
    gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| FoilApp))
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            open_app(WindowOptions::default(), cx).detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AppContext, Bounds, TestAppContext, WindowBounds, WindowOptions, px, size};

    #[gpui_kit::test]
    async fn app_name_stays_centered_in_small_windows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for (width, height) in [(640., 480.), (683., 768.)] {
            let bounds = Bounds::new(Default::default(), size(px(width), px(height)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            let (handle, _) = cx
                .update(|cx| super::open_app(options, cx))
                .await
                .expect("open Foil window");

            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                let name = window.find("app-name");
                assert!(name.visible());
                assert_eq!(name.value(), Some("Foil"));
                let label = name.bounds();
                assert!(label.size.width > px(0.) && label.size.height > px(0.));
                assert!((label.center().x - bounds.center().x).abs() <= px(1.));
                assert!((label.center().y - bounds.center().y).abs() <= px(1.));
            })
            .expect("inspect Foil window");
        }
    }
}
