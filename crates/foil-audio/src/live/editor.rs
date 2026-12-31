//! A Live slot's own plug-in window, on a temporary copy of the slot, and what this computer has
//! installed for a saved slot.
//!
//! The window never touches a playing rack. The caller starts it only while the backing is stopped
//! and the microphone is off, prepares a new rack from the result, and replaces the saved slot only
//! if that works.

use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use foil_project::session::routing::{MAX_PLUGIN_STATE_BYTES, PluginKey, PluginState};

use super::LiveAudioError;
use crate::plugin::{
    self, Cancellation, ChainConfig, ChainWorker, ParameterInfo, PluginInfo, StateEvent, UnitSpec,
};

/// How long a window may take to appear.
const OPEN_TIMEOUT: Duration = Duration::from_secs(11);
const POLL: Duration = Duration::from_millis(20);

/// What a search found for a saved slot. A search loads no saved settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Installation {
    /// The installed plug-in, under the key that names its installed version. A set that came from
    /// elsewhere asks the user to approve this key before loading it.
    Installed(PluginKey),
    /// Another version than the one the settings were saved with.
    VersionMismatch(PluginKey),
    Missing,
    /// This system cannot load the format.
    Unsupported,
}

/// Compares a saved slot with the effects of a [`plugin::catalogue`].
pub fn installation(saved: &PluginKey, installed: &[PluginInfo]) -> Installation {
    if saved.built_in().is_some() {
        return Installation::Installed(saved.clone());
    }
    if !plugin::supported(saved) {
        return Installation::Unsupported;
    }
    let same = |found: &&PluginKey| match (saved, *found) {
        // An Audio Unit's version is part of its identity, unlike `same_plugin` needs.
        (
            PluginKey::AudioUnit { component, .. },
            PluginKey::AudioUnit {
                component: other, ..
            },
        ) => component == other,
        _ => saved.same_plugin(found),
    };
    let Some(found) = installed.iter().map(|info| &info.key).find(same) else {
        return Installation::Missing;
    };
    let matches = match saved {
        PluginKey::AudioUnit { .. } => saved == found,
        // The rule a rack is loaded by: the saved version, even an empty one, is the installed one.
        _ => saved.saved_version() == found.saved_version(),
    };
    if matches {
        Installation::Installed(found.clone())
    } else {
        Installation::VersionMismatch(found.clone())
    }
}

#[derive(Debug)]
pub enum EditorEvent {
    /// The window is on screen.
    Opened,
    /// The window closed. `unit` is the slot with the settings it left, not yet applied anywhere.
    Finished {
        unit: PluginState,
        latency_seconds: f64,
    },
    /// The slot keeps its earlier settings.
    Failed(LiveAudioError),
}

/// One open window. Dropping it cancels the edit and lets the worker thread reap the host, so a
/// result for a slot, song or window that is gone is simply dropped with its handle.
pub struct LiveEditor {
    finish: Sender<()>,
    events: Receiver<EditorEvent>,
    cancel: plugin::Cancellation,
    done: bool,
}

impl LiveEditor {
    /// Loads a copy of `unit` in its own host and asks it for its window.
    pub fn open(unit: &PluginState, config: ChainConfig) -> Result<Self, LiveAudioError> {
        if unit.key().built_in().is_some() {
            return Err(LiveAudioError::Message(
                "A built-in effect has no plug-in window.".into(),
            ));
        }
        let unit = unit.clone();
        let (finish, finishing) = mpsc::channel();
        let (sender, events) = mpsc::channel();
        let cancel = plugin::Cancellation::default();
        let lifetime = cancel.clone();
        thread::Builder::new()
            .name("foil-live-editor".into())
            .spawn(move || {
                let event = edit(unit, config, &finishing, &sender, &lifetime)
                    .unwrap_or_else(|error| EditorEvent::Failed(failure(error, &lifetime)));
                // Nobody listens once the handle is dropped.
                sender.send(event).ok();
            })?;
        Ok(Self {
            finish,
            events,
            cancel,
            done: false,
        })
    }

    /// Asks the window to close, keeping what it changed. [`Self::poll`] reports the result.
    pub fn finish(&self) {
        // The worker is gone only after it has sent its result.
        self.finish.send(()).ok();
    }

    /// The next thing that happened, without waiting. Nothing follows `Finished` or `Failed`.
    pub fn poll(&mut self) -> Option<EditorEvent> {
        if self.done {
            return None;
        }
        let event = match self.events.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => EditorEvent::Failed(LiveAudioError::Message(
                "The plug-in window worker stopped unexpectedly.".into(),
            )),
        };
        self.done = !matches!(event, EditorEvent::Opened);
        Some(event)
    }
}

impl Drop for LiveEditor {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn failure(error: plugin::Error, cancel: &plugin::Cancellation) -> LiveAudioError {
    // Cancelling shuts the sockets down, which the waiting request sees as a disconnection.
    if cancel.cancelled() || matches!(error, plugin::Error::Cancelled) {
        LiveAudioError::Cancelled
    } else {
        LiveAudioError::Message(error.to_string())
    }
}

/// Query an approved slot on a temporary host, never the performing rack.
pub fn pitch_parameters(
    plugin: &PluginState,
    config: ChainConfig,
    cancel: &Cancellation,
) -> Result<Vec<ParameterInfo>, LiveAudioError> {
    if plugin.key().built_in().is_some() {
        return Err(LiveAudioError::Invalid);
    }
    let host_error = |error| failure(error, cancel);
    let mut worker = ChainWorker::prepare_cancellable(&[UnitSpec::from(plugin)], config, cancel)
        .map_err(host_error)?;
    worker.adopt(cancel).map_err(host_error)?;
    let result = worker.parameters(0);
    worker.close().map_err(host_error)?;
    if cancel.cancelled() {
        return Err(LiveAudioError::Cancelled);
    }
    let mut parameters = result.map_err(host_error)?;
    if let PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. } = plugin.key()
        && let Some(installed) = worker.units()[0].version.as_deref()
        && installed != &**version
    {
        return Err(LiveAudioError::Message(format!(
            "Version {installed} is installed; the preset was saved with {version}."
        )));
    }
    eligible_pitch_parameters(&mut parameters);
    Ok(parameters)
}

/// Reject every occurrence of an ambiguous address, including a writable/read-only pair.
pub(crate) fn eligible_pitch_parameters(parameters: &mut Vec<ParameterInfo>) {
    let mut unique = std::collections::HashMap::with_capacity(parameters.len());
    for parameter in parameters.iter() {
        unique
            .entry(parameter.address)
            .and_modify(|once| *once = false)
            .or_insert(true);
    }
    parameters.retain(|p| {
        let Some(value) = p.value else { return false };
        p.writable
            && p.automatable
            && unique[&p.address]
            && p.minimum < p.maximum
            && (p.maximum - p.minimum).is_finite()
            && (p.minimum..=p.maximum).contains(&value)
            && p.step.is_none_or(|step| {
                let steps = (value - p.minimum) / step;
                step.is_finite()
                    && step > 0.
                    && step <= p.maximum - p.minimum
                    && (steps - steps.round()).abs() <= 1e-6
            })
    });
}

/// Runs on the worker thread, which owns the host from preparation to reaping.
fn edit(
    original: PluginState,
    config: ChainConfig,
    finish: &Receiver<()>,
    events: &Sender<EditorEvent>,
    cancel: &plugin::Cancellation,
) -> Result<EditorEvent, plugin::Error> {
    let mut worker =
        ChainWorker::prepare_cancellable(&[UnitSpec::from(&original)], config, cancel)?;
    worker.adopt(cancel)?;
    worker.open_editor(0)?;
    let deadline = Instant::now() + OPEN_TIMEOUT;
    while !worker.editor_is_open(0)? {
        if cancel.cancelled() {
            return Err(plugin::Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(plugin::Error::Timeout);
        }
        thread::sleep(POLL);
    }
    events
        .send(EditorEvent::Opened)
        .map_err(|_| plugin::Error::Cancelled)?;

    // The user may keep the window open as long as they like.
    let mut last = None;
    loop {
        drain(&mut worker, &mut last)?;
        if !worker.editor_is_open(0)? {
            break;
        }
        match finish.recv_timeout(POLL) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    worker.flush_editor_state()?;
    drain(&mut worker, &mut last)?;
    let state = worker.state(0)?;
    worker.close_editor(0)?;
    drain(&mut worker, &mut last)?;
    let timing = &worker.units()[0];
    let latency_seconds = timing.latency_seconds;
    let key = with_version(original.key(), timing.version.as_deref());
    worker.close()?;
    if cancel.cancelled() {
        return Err(plugin::Error::Cancelled);
    }
    let own = last.map(|event| event.own).unwrap_or_default();
    if state.len() > MAX_PLUGIN_STATE_BYTES
        || own.iter().any(|(_, value)| !value.is_finite())
        || own.windows(2).any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(plugin::Error::Invalid(
            "The plug-in returned settings that Foil cannot save.",
        ));
    }
    Ok(EditorEvent::Finished {
        unit: PluginState::new(key, original.name(), Arc::clone(&state)).with_own(own),
        latency_seconds,
    })
}

fn drain(worker: &mut ChainWorker, last: &mut Option<StateEvent>) -> Result<(), plugin::Error> {
    while let Some(event) = worker.next_state_event()? {
        *last = Some(event);
    }
    Ok(())
}

/// The key of a slot whose settings were just saved by the `installed` version.
fn with_version(saved: &PluginKey, installed: Option<&str>) -> PluginKey {
    let mut key = saved.clone();
    if let (PluginKey::Clap { version, .. } | PluginKey::Vst3 { version, .. }, Some(installed)) =
        (&mut key, installed)
    {
        *version = installed.into();
    }
    key
}

#[cfg(test)]
mod tests {
    use foil_project::session::effects::BuiltInEffect;

    use super::*;

    fn clap(id: &str, version: &str) -> PluginKey {
        PluginKey::Clap {
            id: id.into(),
            version: version.into(),
            instrument: false,
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn a_saved_slot_is_checked_against_the_installed_id_and_version() {
        let info = |id, version| PluginInfo {
            key: clap(id, version),
            name: "A".into(),
            maker: "M".into(),
            stereo: true,
        };
        let installed = [info("a", "2.0"), info("unversioned", "")];
        let found = |saved| installation(&saved, &installed);
        assert_eq!(
            found(clap("a", "2.0")),
            Installation::Installed(clap("a", "2.0"))
        );
        // Loading refuses these, so the search must not offer to load them.
        assert_eq!(
            found(clap("a", "")),
            Installation::VersionMismatch(clap("a", "2.0"))
        );
        assert_eq!(
            found(clap("unversioned", "1.0")),
            Installation::VersionMismatch(clap("unversioned", ""))
        );
        assert_eq!(
            found(clap("unversioned", "")),
            Installation::Installed(clap("unversioned", ""))
        );
        assert_eq!(
            found(clap("a", "1.0")),
            Installation::VersionMismatch(clap("a", "2.0"))
        );
        assert_eq!(found(clap("b", "2.0")), Installation::Missing);
    }

    #[test]
    fn pitch_query_rejects_ambiguous_and_invalid_host_values() {
        let parameter = |address, value| ParameterInfo {
            address,
            name: "Gain".into(),
            group: String::new(),
            unit: String::new(),
            unit_id: 0,
            minimum: -2.,
            maximum: 4.,
            step: Some(0.5),
            writable: true,
            automatable: true,
            value,
        };
        let mut values = vec![
            parameter(1, Some(1.)),
            ParameterInfo {
                writable: false,
                ..parameter(1, Some(1.))
            },
            parameter(2, None),
            parameter(3, Some(f64::NAN)),
            parameter(4, Some(-0.25)),
            parameter(5, Some(4.5)),
            parameter(6, Some(-1.5)),
            ParameterInfo {
                automatable: false,
                ..parameter(7, Some(1.))
            },
        ];
        eligible_pitch_parameters(&mut values);
        assert_eq!(values.iter().map(|p| p.address).collect::<Vec<_>>(), [6]);
    }

    #[test]
    fn a_built_in_slot_has_no_window_and_needs_no_search() {
        let unit = BuiltInEffect::ALL[0].unit();
        assert_eq!(
            installation(unit.key(), &[]),
            Installation::Installed(unit.key().clone())
        );
        assert!(LiveEditor::open(&unit, ChainConfig::new(48_000, 128, false)).is_err());
    }
}
