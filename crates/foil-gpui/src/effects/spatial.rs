//! The reverb editor: bypass and the parameters.

use super::EffectWindow;
use crate::{
    adjustment::Site,
    arrange::{column, row},
    messages::{Locale, effects as m},
    theme::palette,
};
use foil_project::session::{DeviceId, Param};
use gpui_kit::{prelude::*, *};

impl EffectWindow {
    pub(super) fn spatial(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let DeviceId::Plugin(device) = self.device else {
            return Empty.into_any_element();
        };
        let parameters = self.effect.parameters();
        let p = palette(cx);
        let locale = Locale::get(cx);
        let bypass = self.bypass_button("spatial-bypass", cx);
        let rows: Vec<Div> = self
            .app
            .update(cx, |app, cx| {
                parameters
                    .filter(|parameter| parameter.spec().automatable)
                    .map(|parameter| {
                        app.parameter_row(
                            Site::Effect,
                            Param::Effect { device, parameter },
                            &m::parameter_name(locale, parameter),
                            cx,
                        )
                        .min_w_0()
                    })
                    .collect()
            })
            .unwrap_or_default();

        column()
            .size_full()
            .min_h_0()
            .child(
                row()
                    .flex_none()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(p.hairline)
                    .children(bypass),
            )
            .child(
                div()
                    .flex_none()
                    .grid()
                    .grid_cols(2)
                    .gap_x_4()
                    .gap_y_1()
                    .px_4()
                    .py_2()
                    .children(rows),
            )
            .into_any_element()
    }
}
