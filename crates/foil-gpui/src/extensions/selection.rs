//! What an extension command may see of the piano roll, and the menu that starts one there.

use std::{collections::BTreeSet, ops::Range, sync::Arc};

use foil_project::{
    review::proposal::{EditProposal, EditProposalBase, RequestScope},
    session::{ChannelId, ClipId, Material, editing::Selection, midi::EventId},
    time::Time,
};
use foil_registry::packs::tools::{CommandKey, ToolPackage};
use gpui_kit::{
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
use uuid::Uuid;

use crate::{
    app_assets::StudioIcon,
    arrange::FoilApp,
    editor::piano,
    extensions::Invocation,
    messages::{self, Locale, Notice, editor as editor_m, extensions::selection as m},
    theme::{TOOLBAR_ICON_SIZE, palette},
};

const NOTE_LIMIT: usize = 256;

/// The selected notes of the one MIDI clip in the piano roll.
pub(super) struct Picked {
    clip: ClipId,
    channel: ChannelId,
    notes: BTreeSet<EventId>,
    /// From the first selected onset to the last selected end, in song pulses.
    pulses: Range<u64>,
}

struct MenuCommand {
    key: CommandKey,
    package: Arc<ToolPackage>,
    title: SharedString,
    detail: SharedString,
    shortcut: Option<SharedString>,
}

fn edit_notice(error: foil_project::session::EditError) -> Notice {
    messages::notice!(messages::clip_edit::edit_error, captured_error = error => ref)
}

impl FoilApp {
    pub(super) fn extension_selection(&self) -> Result<Picked, Notice> {
        match self
            .clip_edit
            .as_ref()
            .and_then(|edit| edit.selection.as_ref())
        {
            Some(Selection::Range { .. }) => return Err(m::ONE_CLIP.into()),
            Some(Selection::Clips(ids)) if ids.len() > 1 => return Err(m::ONE_CLIP.into()),
            _ => {}
        }
        let (id, selected) = self.piano.assistant_selection();
        let clip = id
            .filter(|&id| Some(id) == self.clip_id())
            .and_then(|id| self.session.clip(id))
            .ok_or(m::SELECT_NOTES)?;
        let (Some(range), Material::Midi(phrase)) = (clip.pulse_range(), clip.material()) else {
            return Err(m::SELECT_NOTES.into());
        };
        let channel = clip.channel();
        if !self
            .session
            .channel(channel)
            .is_some_and(|channel| channel.is_instrument())
        {
            return Err(m::UNAVAILABLE.into());
        }
        let mut notes = BTreeSet::new();
        let mut pulses: Option<Range<u64>> = None;
        for note in phrase
            .notes()
            .iter()
            .filter(|note| selected.contains(&note.id))
        {
            if notes.len() == NOTE_LIMIT {
                return Err(m::TOO_MANY.into());
            }
            let start = range.start.checked_add(note.start_pulse);
            let end = start.and_then(|start| start.checked_add(note.duration_pulses));
            let (Some(start), Some(end)) = (start, end) else {
                return Err(m::UNAVAILABLE.into());
            };
            notes.insert(note.id);
            let span = pulses.get_or_insert(start..end);
            span.start = span.start.min(start);
            span.end = span.end.max(end);
        }
        Ok(Picked {
            clip: clip.id(),
            channel,
            notes,
            pulses: pulses.ok_or(m::SELECT_NOTES)?,
        })
    }

    /// The frozen song and target of one call. Without `read`, nothing of the selection is taken.
    pub(crate) fn extension_base(
        &self,
        request_id: Uuid,
        generation: u64,
        read: bool,
        may_propose: bool,
    ) -> Result<EditProposalBase, Notice> {
        let tempo = self.session.tempo();
        let cursor = tempo.time_at(self.transport.beat).unwrap_or(Time::ZERO);
        let request = |pulses| {
            RequestScope::new(&self.session, request_id, cursor, pulses)
                .with_window_generation(generation)
        };
        let request = if read {
            if self.clip_edit.is_none() || self.session.is_demo() {
                return Err(m::UNAVAILABLE.into());
            }
            if self.piano.editing() {
                return Err(m::FINISH_EDIT.into());
            }
            let picked = self.extension_selection()?;
            request(picked.pulses).with_selection([picked.channel], [picked.clip], picked.notes)
        } else {
            request(0..1)
        };
        let scope = self.extension_scope(request, read && may_propose);
        self.session
            .freeze_proposal_base(&scope)
            .map_err(edit_notice)
    }

    /// Whether the locks, and with `check_selection` the selected notes, still match the call.
    pub(crate) fn extension_selection_current(
        &self,
        call: &Invocation,
        check_selection: bool,
    ) -> bool {
        let frozen = call.base.scope();
        let request = call.request();
        let current = self.extension_scope(request.clone(), !frozen.allowed().is_empty());
        if current.locked_tracks() != frozen.locked_tracks()
            || current.locked_clips() != frozen.locked_clips()
            || current.locked_events() != frozen.locked_events()
        {
            return false;
        }
        // A call that may not read holds no selection to compare.
        !check_selection
            || request.notes().is_empty()
            || self.extension_selection().is_ok_and(|picked| {
                request.clips().contains(&picked.clip) && *request.notes() == picked.notes
            })
    }

    pub(crate) fn extension_prevent_overlap(&self) -> bool {
        self.piano.prevent_overlap()
    }

    /// Whether a call that may propose still runs by the overlap setting it started with.
    pub(crate) fn extension_overlap_current(&self, call: &Invocation) -> bool {
        call.base.scope().allowed().is_empty()
            || call.prevent_overlap == self.extension_prevent_overlap()
    }

    /// The piano roll's overlap rule, for a proposal made while prevention is on.
    pub(crate) fn extension_overlap(proposal: &EditProposal) -> Result<(), Notice> {
        if piano::proposal_overlaps(proposal).map_err(edit_notice)? {
            return Err(editor_m::NOTE_OVERLAP.into());
        }
        Ok(())
    }

    /// Absent unless an enabled extension contributes to the selection's menu.
    pub(crate) fn extension_piano_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.extensions
            .catalog
            .iter()
            .any(|(_, entry)| {
                entry.enabled()
                    && entry
                        .active()
                        .is_some_and(|snapshot| !snapshot.package.menus().is_empty())
            })
            .then(|| {
                let view = cx.weak_entity();
                Button::new("piano-extension-menu")
                    .ghost()
                    .xsmall()
                    .compact()
                    .h_6()
                    .min_w_6()
                    .child(StudioIcon::Overflow.icon().size(TOOLBAR_ICON_SIZE))
                    .accessibility_label(m::COMMANDS.text(cx))
                    .tooltip(m::COMMANDS.text(cx))
                    .dropdown_menu(move |mut menu, _, cx| {
                        let Some(app) = view.upgrade() else {
                            return menu;
                        };
                        for command in app.read(cx).extension_menu_commands(Locale::get(cx)) {
                            let view = view.clone();
                            let MenuCommand {
                                key,
                                package,
                                title,
                                detail,
                                shortcut,
                            } = command;
                            let label = title.clone();
                            menu = menu.item(
                                PopupMenuItem::element(move |_, cx| {
                                    let muted = palette(cx).secondary;
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .flex_1()
                                                .min_w_0()
                                                .child(div().truncate().child(title.clone()))
                                                .child(
                                                    div()
                                                        .truncate()
                                                        .text_color(muted)
                                                        .child(detail.clone()),
                                                ),
                                        )
                                        .children(shortcut.clone().map(|shortcut| {
                                            div().flex_none().text_color(muted).child(shortcut)
                                        }))
                                })
                                // Typing finds an item by this label.
                                .accessibility_label(label)
                                .on_click(move |_, window, cx| {
                                    let view = view.clone();
                                    let key = key.clone();
                                    let package = package.clone();
                                    // The menu closes first and returns focus to the roll.
                                    window.defer(cx, move |window, cx| {
                                        view.update(cx, |app, cx| {
                                            app.invoke_extension_menu(key, &package, window, cx)
                                        })
                                        .ok();
                                    });
                                }),
                            );
                        }
                        menu.scrollable(true)
                    })
            })
    }

    fn extension_menu_commands(&self, locale: Locale) -> Vec<MenuCommand> {
        let mut commands = Vec::new();
        for (id, entry) in self.extensions.catalog.iter() {
            let Some(snapshot) = entry.active().filter(|_| entry.enabled()) else {
                continue;
            };
            let package = &snapshot.package;
            if package.menus().is_empty() {
                continue;
            }
            let source = self.extensions.source_name(id);
            for key in package.menus() {
                let Some(command) = package
                    .commands()
                    .iter()
                    .find(|command| command.key() == key)
                else {
                    continue;
                };
                commands.push(MenuCommand {
                    key: key.clone(),
                    package: package.clone(),
                    title: command.title(locale.tag()).to_owned().into(),
                    detail: format!("{source} · {}", key.as_str()).into(),
                    shortcut: self.extensions.shortcut(key).map(Into::into),
                });
            }
        }
        commands
    }

    /// Starts the command only if the menu still describes the registered package.
    fn invoke_extension_menu(
        &mut self,
        key: CommandKey,
        package: &Arc<ToolPackage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.extensions.catalog.iter().any(|(_, entry)| {
            entry.enabled()
                && entry
                    .active()
                    .is_some_and(|snapshot| Arc::ptr_eq(&snapshot.package, package))
        });
        if current {
            self.invoke_extension(key, window, cx);
        }
    }
}
