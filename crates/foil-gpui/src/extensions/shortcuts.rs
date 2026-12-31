//! Shortcuts the user assigns to extension commands. Installed tools keep them in their record,
//! development folders only while they are open. A key that Foil or another command already has
//! is never taken over.

use std::collections::BTreeMap;

use foil_extensions::store::Chord;
use foil_registry::packs::tools::{CommandKey, ToolId};
use gpui_kit::*;
use uuid::Uuid;

use super::ExtensionState;
use crate::{
    arrange::FoilApp,
    messages::{Locale, Notice, extensions::shortcuts as m},
};

#[derive(Default)]
pub(crate) struct Bindings {
    /// Assignments of development folders, with the folder they were made for.
    folders: BTreeMap<CommandKey, (Uuid, Chord)>,
    /// What a key press runs.
    active: BTreeMap<Chord, CommandKey>,
    /// The command whose record is being written; assignments wait for it.
    pub(crate) saving: Option<CommandKey>,
    /// Why the last assignment was not made.
    pub(crate) problem: Option<(CommandKey, Notice)>,
}

/// Who already has a key.
pub(crate) enum Holder {
    Foil,
    Command(CommandKey),
}

impl Holder {
    pub(crate) fn describe(&self, chord: &Chord, locale: Locale) -> String {
        match self {
            Self::Foil => m::used_by_foil(locale, &shortcut_label(chord)),
            Self::Command(key) => m::used_by_command(locale, &shortcut_label(chord), key.as_str()),
        }
    }
}

/// Every key that can be assigned.
pub(crate) fn chords() -> impl Iterator<Item = Chord> {
    ('a'..='z').filter_map(|letter| Chord::try_from(format!("mod-shift-{letter}")).ok())
}

pub(crate) fn shortcut_label(chord: &Chord) -> String {
    let modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let letter = chord.as_str().bytes().last().map(char::from);
    format!(
        "{modifier}+Shift+{}",
        letter.unwrap_or_default().to_ascii_uppercase()
    )
}

/// Whether one of Foil's actions has the key. Bindings that only apply while typing don't count:
/// extension shortcuts are off there.
fn built_in(chord: &Chord, cx: &App) -> bool {
    let Some(letter) = chord.as_str().get(chord.as_str().len() - 1..) else {
        return false;
    };
    let keymap = cx.key_bindings();
    keymap.borrow().bindings().any(|binding| {
        let [stroke] = binding.keystrokes() else {
            return false;
        };
        let modifiers = stroke.modifiers();
        stroke.key() == letter
            && modifiers.shift
            && modifiers.secondary(cx)
            && modifiers.number_of_modifiers() == 2
            && !is_no_action(binding.action())
            && !is_unbind(binding.action())
            && !binding.predicate().is_some_and(|predicate| {
                matches!(&*predicate, KeyBindingContextPredicate::Identifier(name) if name.as_ref() == "Input")
            })
    })
}

impl ExtensionState {
    /// The label of the key that runs `key` now.
    pub(crate) fn shortcut(&self, key: &CommandKey) -> Option<String> {
        self.bindings
            .active
            .iter()
            .find(|(_, command)| *command == key)
            .map(|(chord, _)| shortcut_label(chord))
    }

    /// What the user assigned to `key`, whether or not it runs now.
    pub(crate) fn assigned_shortcut(&self, key: &CommandKey) -> Option<&Chord> {
        match self.records.get(key.tool_id()) {
            Some(installed) => installed.record.as_ref()?.shortcuts().get(key.local()),
            None => self.bindings.folders.get(key).map(|(_, chord)| chord),
        }
    }
}

impl FoilApp {
    /// The holder that keeps `key` from using `chord`, if any.
    pub(crate) fn shortcut_holder(
        &self,
        key: &CommandKey,
        chord: &Chord,
        cx: &App,
    ) -> Option<Holder> {
        if built_in(chord, cx) {
            return Some(Holder::Foil);
        }
        if let Some(other) = self.extensions.bindings.active.get(chord)
            && other != key
        {
            return Some(Holder::Command(other.clone()));
        }
        // One tool never gives two commands the same key, even while it is off.
        let id: ToolId = key.tool_id().parse().ok()?;
        let snapshot = self.extensions.catalog.get(&id)?.active()?;
        snapshot
            .package
            .commands()
            .iter()
            .map(|command| command.key())
            .find(|other| *other != key && self.extensions.assigned_shortcut(other) == Some(chord))
            .map(|other| Holder::Command(other.clone()))
    }

    /// Assigns or clears the shortcut of a command.
    pub(crate) fn assign_shortcut(
        &mut self,
        key: CommandKey,
        chord: Option<Chord>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.extensions.bindings.saving.is_some() {
            return;
        }
        self.extensions.bindings.problem = None;
        if let Some(chord) = &chord
            && let Some(holder) = self.shortcut_holder(&key, chord, cx)
        {
            let chord = chord.clone();
            let notice = Notice::formatted(move |locale| holder.describe(&chord, locale));
            self.extensions.bindings.problem = Some((key, notice));
            cx.notify();
            return;
        }
        let Ok(id) = key.tool_id().parse::<ToolId>() else {
            return;
        };
        if let Some(folder) = self.extensions.lifecycle.folder(&id) {
            match chord {
                Some(chord) => {
                    let source = folder.source();
                    self.extensions
                        .bindings
                        .folders
                        .insert(key, (source, chord));
                }
                None => {
                    self.extensions.bindings.folders.remove(&key);
                }
            }
            self.reconcile_shortcuts();
            cx.notify();
        } else {
            self.save_shortcut(id, key, chord, window, cx);
        }
    }

    /// Brings the keys that run commands in line with the tools that are on. A command keeps
    /// the key it has; a later claim on it stays inactive.
    pub(crate) fn reconcile_shortcuts(&mut self) {
        let extensions = &mut self.extensions;
        let catalog = &extensions.catalog;
        let lifecycle = &extensions.lifecycle;
        extensions.bindings.folders.retain(|key, (source, _)| {
            let Ok(id) = key.tool_id().parse::<ToolId>() else {
                return false;
            };
            // A command that was removed and comes back is a new one.
            lifecycle
                .folder(&id)
                .is_some_and(|folder| folder.source() == *source)
                && catalog
                    .get(&id)
                    .and_then(|entry| entry.active())
                    .is_none_or(|snapshot| {
                        snapshot
                            .package
                            .commands()
                            .iter()
                            .any(|command| command.key() == key)
                    })
        });
        let claims: Vec<(Chord, CommandKey)> = extensions
            .catalog
            .iter()
            .filter(|(_, entry)| entry.enabled())
            .filter_map(|(_, entry)| entry.active())
            .flat_map(|snapshot| snapshot.package.commands())
            .filter_map(|command| {
                let chord = extensions.assigned_shortcut(command.key())?;
                Some((chord.clone(), command.key().clone()))
            })
            .collect();
        let held = std::mem::take(&mut extensions.bindings.active);
        for (chord, key) in &claims {
            if held.get(chord) == Some(key) {
                extensions
                    .bindings
                    .active
                    .insert(chord.clone(), key.clone());
            }
        }
        for (chord, key) in claims {
            extensions.bindings.active.entry(chord).or_insert(key);
        }
    }

    /// Runs the command whose shortcut this is. Call it only for a key press nothing else took;
    /// `true` means it is used up.
    pub(crate) fn extension_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        let modifiers = stroke.modifiers;
        if event.is_held
            || !modifiers.shift
            || !modifiers.secondary(cx)
            || modifiers.number_of_modifiers() != 2
        {
            return false;
        }
        let Some((chord, key)) = self.extensions.bindings.active.iter().find(|(chord, _)| {
            chord.as_str().strip_prefix("mod-shift-") == Some(stroke.key.as_str())
        }) else {
            return false;
        };
        let contexts = window.context_stack();
        if !contexts.iter().any(|context| context.contains("Foil"))
            || contexts
                .iter()
                .any(|context| context.contains("FoilModal") || context.contains("Input"))
            || self.typing(window, cx)
            || self.composing(cx)
            || self.keyboard_performance()
            || self.extensions.command(key).is_none()
            || built_in(chord, cx)
        {
            return false;
        }
        let key = key.clone();
        self.invoke_extension(key, window, cx);
        true
    }
}
