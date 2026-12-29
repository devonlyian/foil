//! Choosing the channel that triggers an effect.

use super::EffectWindow;
use crate::{
    arrange::FoilApp,
    messages::{Locale, effects as m, mixer},
    theme::unit,
};
use foil_project::session::{ChannelId, DeviceId, Session, routing::RoutingOp};
use gpui_kit::{
    component::{
        Sizable as _,
        button::Button,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

/// What an effect listens to and could listen to instead.
pub(crate) struct Sidechain {
    channel: ChannelId,
    device: DeviceId,
    selected: Option<ChannelId>,
    sources: Vec<(ChannelId, SharedString)>,
}

impl Sidechain {
    /// `None` for mastering, whose effects listen to nothing but their input.
    pub(crate) fn new(session: &Session, channel: ChannelId, device: DeviceId) -> Option<Self> {
        if channel == ChannelId::Mastering {
            return None;
        }
        let selected = session.plugin_state(device)?.sidechain();
        let sources = session
            .channels()
            .iter()
            .filter(|source| session.can_route(source.id(), channel))
            .map(|source| (source.id(), source.name().to_owned().into()))
            .collect();
        Some(Self {
            channel,
            device,
            selected,
            sources,
        })
    }

    pub(crate) const fn is_connected(&self) -> bool {
        self.selected.is_some()
    }

    /// The name of the source, or `None` if it left the project.
    fn source(&self, locale: Locale) -> Option<SharedString> {
        let Some(selected) = self.selected else {
            return Some(mixer::SIDECHAIN_NONE.in_locale(locale).into());
        };
        self.sources
            .iter()
            .find(|(id, _)| *id == selected)
            .map(|(_, name)| name.clone())
    }

    pub(crate) fn items(
        &self,
        menu: PopupMenu,
        app: &WeakEntity<FoilApp>,
        locale: Locale,
        window: &Window,
    ) -> PopupMenu {
        let missing = self.source(locale).is_none();
        let none = SharedString::from(mixer::SIDECHAIN_NONE.in_locale(locale));
        let choices = std::iter::once((None, none)).chain(
            self.sources
                .iter()
                .cloned()
                .map(|(id, name)| (Some(id), name)),
        );
        let mut menu = menu
            .scrollable(true)
            .max_h(unit(280.).to_pixels(window.rem_size()));
        for (source, name) in choices {
            let app = app.clone();
            let (channel, device) = (self.channel, self.device);
            menu = menu.item(
                PopupMenuItem::new(name)
                    .checked(source == self.selected)
                    .on_click(move |_, window, cx| {
                        let operation = RoutingOp::SetSidechain {
                            channel,
                            device,
                            source,
                        };
                        app.update(cx, |app, cx| app.routing_edit(operation, window, cx))
                            .ok();
                    }),
            );
        }
        if missing {
            menu = menu.item(
                PopupMenuItem::new(mixer::MISSING_SOURCE.in_locale(locale))
                    .checked(true)
                    .disabled(true),
            );
        }
        menu
    }
}

impl EffectWindow {
    /// `width` is the most room its label may take.
    pub(super) fn sidechain_menu(
        &self,
        id: &'static str,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let locale = Locale::get(cx);
        let app = self.app.upgrade()?;
        let app = app.read(cx);
        let channel = app.effect_channel(self.device)?.id();
        let source = Sidechain::new(&app.session, channel, self.device)?
            .source(locale)
            .unwrap_or_else(|| mixer::MISSING_SOURCE.in_locale(locale).into());
        let label = m::choice(locale, mixer::SIDECHAIN.in_locale(locale), &source);
        let (app, device) = (self.app.clone(), self.device);
        Some(
            Button::new(id)
                .outline()
                .xsmall()
                .compact()
                .h_6()
                .px_2()
                .child(div().max_w(unit(width)).truncate().child(label.clone()))
                .dropdown_caret(true)
                .tab_stop(true)
                .accessibility_label(label)
                .tooltip(mixer::SIDECHAIN_HELP.in_locale(locale))
                .dropdown_menu(move |menu, window, cx| {
                    let sidechain = app
                        .upgrade()
                        .and_then(|app| Sidechain::new(&app.read(cx).session, channel, device));
                    match sidechain {
                        Some(sidechain) => sidechain.items(menu, &app, locale, window),
                        None => menu,
                    }
                }),
        )
    }
}
