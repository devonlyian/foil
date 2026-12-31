//! Extension tools on the Extensions page: their state, their actions and what is confirmed.

use std::collections::BTreeSet;

use foil_extensions::{
    catalog::{Entry, Source},
    policy::Rule,
    store::{Chord, Trust},
};
use foil_registry::packs::tools::{Capability, Command, CommandKey, ToolId, ToolPackage};
use gpui_kit::{
    component::{
        Disableable as _,
        checkbox::Checkbox,
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    prelude::*,
    *,
};

use super::{Candidate, Choice, PackProblem, Pending};
use crate::{
    arrange::{FoilApp, button, column, row},
    extensions::{
        lifecycle::ToolCandidate,
        shortcuts::{chords, shortcut_label},
    },
    messages::{Locale, Message, extensions as m, extensions::shortcuts as shortcut_messages},
    preferences::{Preferences, settings_group, settings_readout},
    theme::Palette,
};

type ToolAction = fn(&mut FoilApp, ToolId, &mut Window, &mut Context<FoilApp>);

fn permission(capability: Capability) -> Message {
    match capability {
        Capability::ReadNotes => m::READ_NOTES,
        Capability::ProposeEdits => m::PROPOSE_EDITS,
    }
}

fn permission_list<'a>(
    locale: Locale,
    capabilities: impl Iterator<Item = &'a Capability>,
) -> String {
    let list = capabilities
        .map(|&capability| permission(capability).in_locale(locale))
        .collect::<Vec<_>>()
        .join("\n");
    if list.is_empty() {
        m::NO_PERMISSIONS.in_locale(locale).into()
    } else {
        list
    }
}

fn command_list<'a>(locale: Locale, commands: impl Iterator<Item = &'a Command>) -> String {
    commands
        .map(|command| format!("{} ({})", command.title(locale.tag()), command.key()))
        .collect::<Vec<_>>()
        .join("\n")
}

impl FoilApp {
    /// The version of a tool in use, which a candidate would replace.
    fn tool_in_use(&self, id: &ToolId) -> Option<&ToolPackage> {
        self.extensions
            .catalog
            .get(id)
            .and_then(Entry::active)
            .map(|snapshot| &*snapshot.package)
            .or_else(|| {
                let record = self.extensions.records.get(id)?.record.as_ref()?;
                Some(record.package())
            })
    }

    /// What the rules let `package` do without asking.
    fn allowed_without_asking<'a>(
        &self,
        package: &'a ToolPackage,
    ) -> Vec<(&'a Command, Capability)> {
        package
            .commands()
            .iter()
            .flat_map(|command| {
                package
                    .permissions()
                    .iter()
                    .filter(move |&&capability| {
                        let decision = self.extensions.policy.resolve(command.key(), capability);
                        decision.rule == Rule::Allow
                    })
                    .map(move |&capability| (command, capability))
            })
            .collect()
    }

    pub(super) fn extension_id_taken(&self, candidate: &Candidate, cx: &App) -> bool {
        let records = &self.extensions.records;
        match candidate {
            Candidate::Resource(candidate) => candidate.pack.id.parse::<ToolId>().is_ok_and(|id| {
                records.contains_key(&id) || self.extensions.catalog.get(&id).is_some()
            }),
            Candidate::Tool(candidate) => {
                let id = candidate.package.id();
                if Preferences::has_resource(id.as_str(), cx) {
                    return true;
                }
                let entry = self.extensions.catalog.get(id);
                match entry.map(Entry::source) {
                    // Only the folder that is connected may replace its own tool.
                    Some(Source::Folder(folder)) => candidate
                        .folder
                        .as_ref()
                        .is_none_or(|next| next.source() != folder.source()),
                    _ => {
                        candidate.folder.is_some() && (entry.is_some() || records.contains_key(id))
                    }
                }
            }
        }
    }

    /// The confirm button's label and whether it has to wait.
    pub(super) fn tool_decision(
        &self,
        pending: &Pending,
        candidate: &ToolCandidate,
    ) -> (Message, bool) {
        let id = candidate.package.id();
        let label = if self.extensions.catalog.get(id).is_some() {
            m::UPDATE
        } else if candidate.folder.is_some() {
            m::CONNECT
        } else {
            m::INSTALL
        };
        let unaccepted =
            !self.accepted(pending) && !self.allowed_without_asking(&candidate.package).is_empty();
        let blocked =
            !self.extensions.available() || self.extensions.lifecycle.busy(id) || unaccepted;
        (label, blocked)
    }

    fn accepted(&self, pending: &Pending) -> bool {
        pending.acknowledged && pending.policy == self.extensions.policy_revision
    }

    /// The separate consent for what existing rules allow.
    pub(super) fn tool_consent(
        &self,
        pending: &Pending,
        candidate: &ToolCandidate,
        busy: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let changed = pending.policy != self.extensions.policy_revision;
        let allowed = !self.allowed_without_asking(&candidate.package).is_empty();
        (changed || allowed).then(|| {
            column()
                .gap_2()
                .when(changed, |column| {
                    let text = m::RULES_CHANGED.text(cx);
                    column.child(
                        div()
                            .id("extensions-rules-changed")
                            .role(Role::Alert)
                            .test_support()
                            .aria_label(text)
                            .child(text),
                    )
                })
                .when(allowed, |column| {
                    column.child(
                        Checkbox::new("extensions-allow-existing")
                            .label(m::KEEP_ALLOWED.text(cx))
                            .checked(self.accepted(pending))
                            .disabled(busy)
                            .on_click(cx.listener(|app, checked: &bool, _, cx| {
                                let revision = app.extensions.policy_revision;
                                if let Some(pending) = app
                                    .extensions_page()
                                    .and_then(|page| page.candidate.as_mut())
                                {
                                    pending.policy = revision;
                                    pending.acknowledged = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                })
        })
    }

    pub(super) fn confirm_extension_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let revision = self.extensions.policy_revision;
        let Some(page) = self.extensions_page() else {
            return;
        };
        if page.choosing.is_some() || page.writing {
            return;
        }
        let Some(pending) = page.candidate.take() else {
            return;
        };
        let Candidate::Tool(candidate) = &pending.candidate else {
            page.candidate = Some(pending);
            return;
        };
        let taken = self.extension_id_taken(&pending.candidate, cx);
        let (_, blocked) = self.tool_decision(&pending, candidate);
        let stale = pending.policy != revision;
        let Some(page) = self.extensions_page() else {
            return;
        };
        if taken || blocked || stale {
            let mut pending = pending;
            if stale {
                pending.policy = revision;
                pending.acknowledged = false;
                page.problem = Some(PackProblem::Tool(m::RULES_CHANGED.into()));
            } else if taken {
                page.problem = Some(PackProblem::Tool(m::ID_IN_USE.into()));
            }
            page.candidate = Some(pending);
            cx.notify();
            return;
        }
        page.problem = None;
        page.install_focus.focus(window, cx);
        if let Candidate::Tool(candidate) = pending.candidate {
            self.confirm_tool(candidate, revision, window, cx);
        }
        cx.notify();
    }

    pub(super) fn tool_details(
        &self,
        candidate: &ToolCandidate,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let package = &candidate.package;
        let old = self.tool_in_use(package.id());
        let (origin, location) = match &candidate.folder {
            Some(folder) => (m::FOLDER, folder.path().display().to_string()),
            None => (m::FILE, candidate.source_name.clone()),
        };
        let mut fields = vec![
            ("extensions-file", origin, location),
            ("extensions-name", m::NAME, package.name().to_owned()),
            ("extensions-id", m::ID, package.id().to_string()),
            (
                "extensions-version",
                m::VERSION,
                package.version().to_owned(),
            ),
            (
                "extensions-source",
                m::SOURCE,
                m::NOT_VERIFIED.in_locale(locale).to_owned(),
            ),
        ];
        if let Some(old) = old {
            fields.push((
                "extensions-replaces",
                m::REPLACES,
                m::replaces(locale, old.version()),
            ));
        }
        fields.push((
            "extensions-commands",
            m::COMMANDS,
            command_list(locale, package.commands().iter()),
        ));
        if !package.views().is_empty() {
            let views = package
                .views()
                .iter()
                .map(|view| format!("{} ({})", view.title(locale.tag()), view.key()))
                .collect::<Vec<_>>()
                .join("\n");
            fields.push(("extensions-panels", m::PANELS, views));
        }
        fields.push((
            "extensions-permissions",
            m::PERMISSIONS,
            permission_list(locale, package.permissions().iter()),
        ));
        let old_permissions = old.map(ToolPackage::permissions);
        fields.push((
            "extensions-added-permissions",
            m::ADDED_PERMISSIONS,
            permission_list(
                locale,
                package.permissions().iter().filter(|capability| {
                    old_permissions.is_none_or(|old| !old.contains(capability))
                }),
            ),
        ));
        if let Some(old) = old {
            fields.push((
                "extensions-removed-permissions",
                m::REMOVED_PERMISSIONS,
                permission_list(locale, old.permissions().difference(package.permissions())),
            ));
            let removed = command_list(
                locale,
                old.commands().iter().filter(|old| {
                    package
                        .commands()
                        .iter()
                        .all(|command| command.key() != old.key())
                }),
            );
            if !removed.is_empty() {
                fields.push(("extensions-removed-commands", m::REMOVED_COMMANDS, removed));
            }
        }
        let allowed = self
            .allowed_without_asking(package)
            .into_iter()
            .map(|(command, capability)| {
                format!(
                    "{} — {}",
                    command.title(locale.tag()),
                    permission(capability).in_locale(locale)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !allowed.is_empty() {
            fields.push(("extensions-allowed", m::ALLOWED, allowed));
        }
        let folder = candidate.folder.is_some();
        column()
            .gap_3()
            .child(settings_group(p).children(
                fields.into_iter().map(|(id, label, value)| {
                    settings_readout(id, label.in_locale(locale), value, p)
                }),
            ))
            .child(
                div()
                    .text_color(p.secondary)
                    .child(m::CHECK_NOTE.in_locale(locale)),
            )
            .when(folder, |column| {
                column.child(
                    div()
                        .text_color(p.secondary)
                        .child(m::FOLDER_NOTE.in_locale(locale)),
                )
            })
    }

    /// Why extensions are limited in this window.
    pub(super) fn extension_store_status(&self) -> Option<Message> {
        let extensions = &self.extensions;
        if extensions.safe_mode {
            Some(m::SAFE_NOTE)
        } else if extensions.available() {
            None
        } else if extensions.store.is_some() && !extensions.writable {
            Some(m::READ_ONLY)
        } else {
            Some(m::CANNOT_RUN)
        }
    }

    pub(super) fn tool_rows(&self, busy: bool, p: Palette, cx: &Context<Self>) -> Vec<AnyElement> {
        let ids: BTreeSet<&ToolId> = self
            .extensions
            .records
            .keys()
            .chain(self.extensions.catalog.iter().map(|(id, _)| id))
            .chain(self.extensions.lifecycle.folders())
            .collect();
        ids.into_iter()
            .map(|id| self.tool_row(id, busy, p, cx).into_any_element())
            .collect()
    }

    fn tool_row(
        &self,
        id: &ToolId,
        busy: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let locale = Locale::get(cx);
        let extensions = &self.extensions;
        let lifecycle = &extensions.lifecycle;
        let entry = extensions.catalog.get(id);
        let folder = match entry.map(Entry::source) {
            Some(Source::Folder(folder)) => Some(folder),
            _ => lifecycle.folder(id),
        };
        let installed = extensions.records.get(id).filter(|_| folder.is_none());
        let record = installed.and_then(|installed| installed.record.as_ref());
        let package = entry
            .and_then(|entry| entry.active().or_else(|| entry.candidate()))
            .map(|snapshot| &*snapshot.package)
            .or_else(|| record.map(|record| &**record.package()));
        let enabled = entry
            .map(Entry::enabled)
            .or_else(|| record.map(|record| record.enabled()))
            .unwrap_or_default();
        let damaged = installed.is_some() && record.is_none();
        let trust = installed.map(|installed| installed.trust);
        let untrusted = trust.is_some_and(|trust| trust != Trust::Confirmed) && !damaged;
        let checking = lifecycle.busy(id);
        let pending = lifecycle.pending(id).is_some();
        let failure = lifecycle.error(id).map(|notice| notice.in_locale(locale));
        let state = if damaged {
            m::DAMAGED
        } else if trust == Some(Trust::Unavailable) {
            m::TRUST_UNAVAILABLE
        } else if trust == Some(Trust::Unconfirmed) {
            m::UNCONFIRMED
        } else if checking {
            m::CHECKING
        } else if pending {
            m::WAITING
        } else if enabled {
            m::ENABLED
        } else {
            m::DISABLED
        };
        let name = package.map_or_else(|| id.to_string(), |package| package.name().to_owned());
        let kind = if folder.is_some() {
            m::DEVELOPMENT_FOLDER
        } else {
            m::EXTENSION
        };
        let location = match folder {
            Some(folder) => Some(folder.path().display().to_string()),
            None => record.map(|record| record.source_name().to_owned()),
        };
        let detail = [
            Some(kind.in_locale(locale).to_owned()),
            Some(id.to_string()),
            package.map(|package| package.version().to_owned()),
            location,
            Some(m::NOT_VERIFIED.in_locale(locale).to_owned()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let state = state.in_locale(locale);
        let summary = SharedString::from(format!("{name} · {detail} · {state}"));

        // Turning off and closing stay possible when nothing may run.
        let stuck = busy || (!extensions.writable && folder.is_none());
        let frozen = busy || !extensions.writable;
        let blocked = frozen || checking || !extensions.available();
        let mut actions: Vec<(&'static str, Message, bool, ToolAction)> = Vec::new();
        if damaged {
            actions.push(("remove", m::REMOVE, frozen || checking, remove));
        } else {
            if enabled {
                actions.push(("toggle", m::DISABLE, stuck, |app, id, window, cx| {
                    app.disable_tool(id, window, cx)
                }));
            } else if !untrusted && !lifecycle.lost(id) && !pending {
                actions.push(("toggle", m::ENABLE, blocked, |app, id, window, cx| {
                    app.enable_tool(id, window, cx)
                }));
            }
            if untrusted {
                actions.push((
                    "review",
                    m::REVIEW,
                    blocked || trust == Some(Trust::Unavailable),
                    FoilApp::review_extension,
                ));
            }
            if pending {
                actions.push((
                    "review-update",
                    m::REVIEW_UPDATE,
                    blocked,
                    FoilApp::review_extension_update,
                ));
            }
            if (folder.is_some() && enabled) || (folder.is_none() && failure.is_some()) {
                let label = if failure.is_some() {
                    m::RETRY
                } else {
                    m::RELOAD
                };
                actions.push(("reload", label, blocked, |app, id, window, cx| {
                    app.reload_tool(id, window, cx)
                }));
            }
            if folder.is_some() {
                actions.push(("remove", m::CLOSE_FOLDER, busy, remove));
            } else {
                actions.push((
                    "update",
                    m::UPDATE_FROM_FILE,
                    blocked,
                    |app, id, window, cx| app.choose_extension(Choice::File(Some(id)), window, cx),
                ));
                actions.push(("remove", m::REMOVE, frozen || checking, remove));
            }
        }
        settings_group(p)
            .id(SharedString::from(format!("extension-tool-{id}")))
            .role(Role::ListItem)
            .aria_label(summary)
            .test_support()
            .child(
                column()
                    .min_w_0()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                    .child(div().text_color(p.secondary).child(detail))
                    .child(div().child(state)),
            )
            .children(failure.map(|text| {
                div()
                    .id(SharedString::from(format!("extension-tool-error-{id}")))
                    .role(Role::Alert)
                    .test_support()
                    .aria_label(text.clone())
                    .child(text)
            }))
            .children(
                package
                    .filter(|_| !untrusted && (folder.is_some() || record.is_some()))
                    .map(|package| {
                        let locked = busy
                            || checking
                            || extensions.bindings.saving.is_some()
                            || (folder.is_none() && !extensions.writable);
                        self.shortcut_rows(package, locked, p, cx)
                    }),
            )
            .child(tool_actions(id, &name, actions, locale, cx))
    }

    /// One row per command, where its shortcut is chosen or removed.
    fn shortcut_rows(
        &self,
        package: &ToolPackage,
        locked: bool,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let locale = Locale::get(cx);
        let extensions = &self.extensions;
        column()
            .gap_1()
            .children(package.commands().iter().map(|command| {
                let key = command.key().clone();
                let title = command.title(locale.tag());
                let assigned = extensions.assigned_shortcut(&key);
                let current = assigned.map_or_else(
                    || shortcut_messages::NONE.in_locale(locale).to_owned(),
                    shortcut_label,
                );
                // A failed assignment, or why the assigned key does not run this command.
                let problem = extensions
                    .bindings
                    .problem
                    .as_ref()
                    .filter(|(command, _)| *command == key)
                    .map(|(_, notice)| notice.in_locale(locale).to_string())
                    .or_else(|| {
                        let chord = assigned?;
                        let holder = self.shortcut_holder(&key, chord, cx)?;
                        Some(holder.describe(chord, locale))
                    });
                let view = cx.weak_entity();
                let menu_key = key.clone();
                column()
                    .gap_1()
                    .child(
                        row()
                            .gap_2()
                            .child(div().flex_1().min_w_0().truncate().child(title.to_owned()))
                            .child(
                                button(
                                    SharedString::from(format!("extension-shortcut-{key}")),
                                    current.clone(),
                                )
                                .outline()
                                .tab_stop(true)
                                .dropdown_caret(true)
                                .accessibility_label(shortcut_messages::assign_name(
                                    locale, title, &current,
                                ))
                                .disabled(locked)
                                .dropdown_menu(
                                    move |menu, _, cx| shortcut_menu(menu, &view, &menu_key, cx),
                                ),
                            ),
                    )
                    .children(problem.map(|text| {
                        div()
                            .id(SharedString::from(format!(
                                "extension-shortcut-problem-{key}"
                            )))
                            .role(Role::Alert)
                            .test_support()
                            .aria_label(text.clone())
                            .text_color(p.secondary)
                            .child(text)
                    }))
            }))
    }

    fn review_extension(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        let record = self
            .extensions
            .records
            .get(&id)
            .and_then(|installed| installed.record.as_deref())
            .cloned();
        if let Some(record) = record {
            let candidate = Candidate::Tool(ToolCandidate::archive(record));
            self.present_extension(candidate, window, cx);
        }
    }

    fn review_extension_update(&mut self, id: ToolId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(candidate) = self.extensions.lifecycle.pending(&id).cloned() {
            self.present_extension(Candidate::Tool(candidate), window, cx);
        }
    }

    /// Safe mode lists what is stored without reading any package.
    pub(super) fn recovery_list(&self, busy: bool, p: Palette, cx: &Context<Self>) -> Div {
        let locale = Locale::get(cx);
        let rows = self.extensions.recovery.iter().map(|entry| {
            let id = &entry.id;
            let state = match entry.enabled {
                Some(true) => m::ENABLED,
                Some(false) => m::DISABLED,
                None => m::DAMAGED,
            }
            .in_locale(locale);
            let checking = self.extensions.lifecycle.busy(id);
            let mut actions: Vec<(&'static str, Message, bool, ToolAction)> = Vec::new();
            if entry.enabled == Some(true) {
                actions.push((
                    "toggle",
                    m::DISABLE,
                    busy || checking,
                    |app, id, window, cx| app.disable_tool(id, window, cx),
                ));
            }
            actions.push(("remove", m::REMOVE, busy || checking, remove));
            let failure = self
                .extensions
                .lifecycle
                .error(id)
                .map(|notice| notice.in_locale(locale));
            settings_group(p)
                .id(SharedString::from(format!("extension-tool-{id}")))
                .role(Role::ListItem)
                .aria_label(format!("{id} · {state}"))
                .test_support()
                .child(
                    column()
                        .min_w_0()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(id.to_string()),
                        )
                        .child(div().text_color(p.secondary).child(state)),
                )
                .children(failure.map(|text| div().child(text)))
                .child(tool_actions(id, id.as_str(), actions, locale, cx))
        });
        column()
            .gap_3()
            .when(self.extensions.recovery.is_empty(), |column| {
                column.child(
                    div()
                        .text_color(p.secondary)
                        .child(m::EMPTY.in_locale(locale)),
                )
            })
            .children(rows)
    }
}

/// Offers every assignable key; one that is taken names its holder and can't be picked.
fn shortcut_menu(
    mut menu: PopupMenu,
    view: &WeakEntity<FoilApp>,
    key: &CommandKey,
    cx: &App,
) -> PopupMenu {
    let Some(app) = view.upgrade() else {
        return menu;
    };
    let app = app.read(cx);
    let locale = Locale::get(cx);
    let assigned = app.extensions.assigned_shortcut(key);
    let item = |label: String, chord: Option<Chord>| {
        let view = view.clone();
        let key = key.clone();
        PopupMenuItem::new(label)
            .checked(assigned == chord.as_ref())
            .on_click(move |_, window, cx| {
                view.update(cx, |app, cx| {
                    app.assign_shortcut(key.clone(), chord.clone(), window, cx)
                })
                .ok(); // The window closed.
            })
    };
    menu = menu.scrollable(true).item(item(
        shortcut_messages::NONE.in_locale(locale).to_owned(),
        None,
    ));
    for chord in chords() {
        menu = menu.item(match app.shortcut_holder(key, &chord, cx) {
            Some(holder) => item(holder.describe(&chord, locale), Some(chord)).disabled(true),
            None => item(shortcut_label(&chord), Some(chord)),
        });
    }
    menu
}

fn remove(app: &mut FoilApp, id: ToolId, window: &mut Window, cx: &mut Context<FoilApp>) {
    // The row and its button go away.
    if app.extensions.safe_mode {
        app.settings.trap.focus(window, cx);
    } else if let Some(page) = app.extensions_page() {
        page.install_focus.focus(window, cx);
    }
    app.remove_tool(id, window, cx);
}

fn tool_actions(
    id: &ToolId,
    name: &str,
    actions: Vec<(&'static str, Message, bool, ToolAction)>,
    locale: Locale,
    cx: &Context<FoilApp>,
) -> Div {
    row()
        .gap_2()
        .flex_wrap()
        .children(actions.into_iter().map(|(kind, label, disabled, act)| {
            let label = label.in_locale(locale);
            let id = id.clone();
            button(
                SharedString::from(format!("extension-tool-{kind}-{id}")),
                label,
            )
            .outline()
            .tab_stop(true)
            .accessibility_label(format!("{label}: {name}"))
            .disabled(disabled)
            .on_click(cx.listener(move |app, _, window, cx| act(app, id.clone(), window, cx)))
        }))
}
