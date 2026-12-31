use crate::{
    arrange::{FoilApp, button, column, row},
    messages::{Notice, extensions::tools as m},
};
use foil_extensions::policy::Scope;
use foil_registry::packs::tools::CommandKey;
use gpui_kit::{prelude::*, *};

impl FoilApp {
    pub(crate) fn extension_modal(&self) -> bool {
        self.extensions.consent.is_some() || self.extensions.palette.is_some()
    }

    pub(crate) fn extension_surfaces_changed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconcile_shortcuts();
        self.reconcile_extension_views(window, cx);
        self.refresh_extension_palette(window, cx);
    }
    pub(crate) fn extension_status(&mut self, notice: Notice, cx: &mut Context<Self>) {
        self.document.status = Some(notice.clone());
        self.extensions.status = Some(notice);
        self.extensions.retry = None;
        cx.notify();
    }
    pub(crate) fn extension_failure(
        &mut self,
        key: CommandKey,
        notice: Notice,
        cx: &mut Context<Self>,
    ) {
        self.extension_status(notice, cx);
        self.extensions.retry = Some(key);
    }
    pub(crate) fn end_extension_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saving = self.extensions.saving.take().is_some();
        if saving || self.extensions.has_work() {
            let reason = if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.status.panic_latched)
            {
                crate::messages::extensions::invoke::PANIC
            } else {
                m::STALE
            };
            self.cancel_extension_calls(&Scope::All, reason, window, cx);
            if saving {
                self.extension_status(reason.into(), cx);
            }
        }
    }
    pub(crate) fn extension_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = column()
            .id("extension-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .p_2()
            .overflow_y_scroll();
        for (id, run) in &self.extensions.running {
            let key = run.call.key.clone();
            let request = run.call.request_id;
            let target = id.clone();
            panel = panel.child(
                row()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{} · {key}", m::RUNNING.text(cx))),
                    )
                    .child(
                        button(
                            SharedString::from(format!("extension-stop-{id}")),
                            m::STOP.text(cx),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if app
                                .extensions
                                .running
                                .get(&target)
                                .is_some_and(|run| run.call.request_id == request)
                                && let Some(run) = app.extensions.running.remove(&target)
                            {
                                run.call.lease.cancel_token().cancel();
                                app.extension_failure(key.clone(), m::CANCELLED.into(), cx);
                            }
                        })),
                    ),
            );
        }
        if let Some(status) = &self.extensions.status {
            let text = status.render(cx);
            panel = panel.child(
                div()
                    .id("extension-status")
                    .role(Role::Status)
                    .test_support()
                    .aria_label(text.clone())
                    .child(text),
            );
        }
        if let Some(key) = self.extensions.retry.clone()
            && self.extensions.command(&key).is_some()
        {
            panel = panel.child(button("extension-retry", m::RETRY.text(cx)).on_click(
                cx.listener(move |app, _, window, cx| {
                    app.invoke_extension(key.clone(), window, cx)
                }),
            ));
        }
        if self.extensions.review.is_some() {
            panel = panel.child(self.extension_review(cx));
        } else {
            panel = panel.child(self.extension_views(cx));
        }
        panel.into_any_element()
    }
}
