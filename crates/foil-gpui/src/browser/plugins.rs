//! What the Instruments and Effects tabs share about installed plug-ins.

use foil_audio::plugin::{self, BundleProblem, Cancellation, PluginInfo, PluginKind, ScanMode};
use foil_project::session::routing::PluginKey;
use gpui_kit::{
    component::{
        Sizable,
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use super::{FoilApp, StudioIcon, browser_bar, button, copy};
use crate::{
    messages::{Locale, import::file_name, mixer},
    theme::{palette, unit},
};

/// The result of one search, in the order the lists show it.
pub(super) struct Found {
    pub plugins: Vec<PluginInfo>,
    pub problems: Vec<BundleProblem>,
    pub au_error: Option<plugin::Error>,
}

pub(super) fn find(
    kind: PluginKind,
    mode: ScanMode,
    cancel: &Cancellation,
) -> Result<Found, plugin::Error> {
    let found = plugin::catalogue(kind, mode, cancel)?;
    let mut plugins = found.plugins;
    sort(&mut plugins);
    plugins.dedup_by(|left, right| left.key == right.key);
    Ok(Found {
        plugins,
        problems: found.problems,
        au_error: found.au_error,
    })
}

impl Found {
    /// If Audio Units could not be listed this time, the ones already shown stay.
    pub fn keep_listed_units(&mut self, listed: impl IntoIterator<Item = PluginInfo>) {
        if self.au_error.is_some() {
            let units = listed
                .into_iter()
                .filter(|info| matches!(info.key, PluginKey::AudioUnit { .. }));
            self.plugins.extend(units);
            sort(&mut self.plugins);
        }
    }
}

fn sort(plugins: &mut [PluginInfo]) {
    plugins.sort_by_cached_key(|info| {
        (
            info.name.to_lowercase(),
            info.maker.to_lowercase(),
            info.key.clone(),
        )
    });
}

/// One maker’s plug-ins share a key in every format, though only Audio Units carry a code.
pub(super) fn vendor_key(maker: &str) -> SharedString {
    maker.trim().to_lowercase().into()
}

pub(super) fn vendor_group(maker: &str) -> SharedString {
    format!("browser-group-vendor-{}", vendor_key(maker)).into()
}

/// Rows name the format only while the list holds more than one.
pub(super) fn formats_mixed<'a>(keys: impl IntoIterator<Item = &'a PluginKey>) -> bool {
    let mut names = keys.into_iter().map(format_name);
    names
        .next()
        .is_some_and(|first| names.any(|name| name != first))
}

pub(super) fn format_name(key: &PluginKey) -> &'static str {
    match key {
        PluginKey::AudioUnit { .. } => "AU",
        PluginKey::Clap { .. } => "CLAP",
        PluginKey::Vst3 { .. } => "VST3",
        PluginKey::BuiltIn(_) => "Foil",
    }
}

/// Tells same-named plug-ins apart where the tag beside the name cannot be seen.
pub(super) fn name_with_format(name: &SharedString, format: Option<&str>) -> SharedString {
    format.map_or_else(
        || name.clone(),
        |format| mixer::panel_title(name, format).into(),
    )
}

pub(super) fn format_tag(name: &'static str, cx: &App) -> Div {
    div()
        .flex_none()
        .text_color(palette(cx).secondary)
        .child(name)
}

#[cfg(test)]
impl FoilApp {
    /// Shows `plugins` as if a search had just found them, in the tab each belongs to.
    pub(crate) fn show_found_plugins(
        &mut self,
        plugins: Vec<PluginInfo>,
        problems: Vec<BundleProblem>,
        cx: &mut Context<Self>,
    ) {
        let (instruments, effects) = plugins
            .into_iter()
            .partition(|info| info.key.is_instrument());
        let found = |plugins, problems| Found {
            plugins,
            problems,
            au_error: None,
        };
        self.accept_effects(found(effects, problems.clone()));
        self.accept_instruments(found(instruments, problems), cx);
        cx.notify();
    }
}

impl FoilApp {
    /// Says how many files could not be read. Its menu names them and tries them again.
    pub(super) fn plugin_problems(
        id: &'static str,
        problems: &[BundleProblem],
        busy: bool,
        check_again: fn(&mut Self, &mut Window, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Option<Div> {
        if problems.is_empty() {
            return None;
        }
        let label = copy::plugin_problems(Locale::get(cx), problems.len());
        let items: Vec<SharedString> = problems
            .iter()
            .map(|problem| {
                mixer::panel_title(
                    &file_name(&problem.path),
                    mixer::effect_failure(problem.kind).text(cx),
                )
                .into()
            })
            .collect();
        let view = cx.weak_entity();
        let icon = |icon: StudioIcon, size| {
            icon.icon()
                .size(unit(size))
                .text_color(palette(cx).secondary)
        };
        Some(
            browser_bar(cx).child(
                button(id, label)
                    .xsmall()
                    .icon(icon(StudioIcon::Alert, 12.))
                    .child(icon(StudioIcon::ScrollDown, 10.))
                    .dropdown_menu(move |mut menu, _, cx| {
                        for item in &items {
                            menu = menu.label(item.clone());
                        }
                        let view = view.clone();
                        menu.separator()
                            .item(
                                PopupMenuItem::new(copy::CHECK_AGAIN.text(cx))
                                    .disabled(busy)
                                    .on_click(move |_, window, cx| {
                                        view.update(cx, |app, cx| check_again(app, window, cx))
                                            .ok();
                                    }),
                            )
                            .scrollable(true)
                    }),
            ),
        )
    }
}
