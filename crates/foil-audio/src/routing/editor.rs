use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
};

use foil_project::session::DeviceId;

use crate::au::{ChainEditor, EditorPanel, Error, UnitInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuEditorState {
    pub device: DeviceId,
    pub origin: u64,
    pub revision: u64,
    pub state: Arc<[u8]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectSlotState {
    Preparing,
    Prepared,
    Bypassed,
    AutoBypassed,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EffectFailureKind {
    Unavailable,
    Missing,
    Version,
    Authorization,
    Timeout,
    Crash,
    Render,
    Deadline,
}

impl From<&Error> for EffectFailureKind {
    fn from(error: &Error) -> Self {
        match error {
            Error::Unavailable => Self::Unavailable,
            Error::Missing(_) => Self::Missing,
            Error::VersionMismatch(_) => Self::Version,
            Error::AwaitingAuthorization(_) => Self::Authorization,
            Error::Timeout => Self::Timeout,
            Error::Crash(_) => Self::Crash,
            _ => Self::Render,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectSlotStatus {
    pub device: DeviceId,
    pub state: EffectSlotState,
    /// The host has acknowledged that the editor window opened.
    pub editor_open: bool,
    pub failure: Option<EffectFailureKind>,
    pub reason: Option<Arc<str>>,
    pub dropouts: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct EditorTag {
    pub origin: u64,
    pub revision: u64,
}

pub(crate) enum EditorAction {
    Open(DeviceId, EditorTag),
    Close(DeviceId),
    Flush(u64),
    Restore(DeviceId, Arc<[u8]>),
}

const MAX_PENDING: usize = 128;

#[derive(Default)]
struct EditorState {
    pending: VecDeque<EditorAction>,
    events: VecDeque<AuEditorState>,
    applied: Vec<(DeviceId, Arc<[u8]>, bool)>,
    open: Vec<bool>,
    flush: Option<(u64, Result<(), Arc<str>>)>,
    error: Option<(Option<DeviceId>, EffectFailureKind, Arc<str>)>,
}

pub(crate) struct EditorControl {
    devices: Arc<[DeviceId]>,
    state: Mutex<EditorState>,
    revision: AtomicU64,
    sequence: AtomicU64,
    stopped: AtomicBool,
}

impl EditorControl {
    pub fn new(devices: Arc<[DeviceId]>) -> Self {
        let open = vec![false; devices.len()];
        Self {
            devices,
            state: Mutex::new(EditorState {
                open,
                ..EditorState::default()
            }),
            revision: AtomicU64::new(0),
            sequence: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut EditorState) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|error| error.into_inner()))
    }

    pub fn contains(&self, device: DeviceId) -> bool {
        self.devices.contains(&device)
    }

    pub fn update_revision(&self, revision: u64) {
        self.revision.fetch_max(revision, Relaxed);
    }
    pub fn sequence(&self) -> u64 {
        self.sequence.load(Acquire)
    }
    pub fn stop(&self) {
        self.stopped.store(true, Release);
    }

    pub fn submit(&self, action: EditorAction) -> Result<(), &'static str> {
        if self.stopped.load(Acquire) {
            return Err("The Audio Unit editor stopped responding.");
        }
        if let EditorAction::Open(_, tag) = &action {
            self.update_revision(tag.revision);
        }
        self.with(|state| {
            if state.pending.len() == MAX_PENDING {
                return Err("Audio Unit editor is busy. Try again.");
            }
            state.pending.push_back(action);
            Ok(())
        })
    }

    pub fn drain(&self, events: &mut Vec<AuEditorState>) {
        self.with(|state| events.extend(state.events.drain(..)));
    }

    pub fn flush(&self, serial: u64) -> Option<Result<(), Arc<str>>> {
        self.with(|state| {
            state
                .flush
                .as_ref()
                .filter(|(completed, _)| *completed >= serial)
                .map(|(_, result)| result.clone())
        })
        .or_else(|| {
            self.stopped.load(Acquire).then(|| {
                Err(Arc::from(
                    "The Audio Unit editor closed before publishing its state.",
                ))
            })
        })
    }

    pub fn is_open(&self, device: DeviceId) -> bool {
        !self.stopped.load(Acquire)
            && self
                .devices
                .iter()
                .position(|&id| id == device)
                .is_some_and(|index| self.with(|state| state.open[index]))
    }

    pub fn last_error(&self) -> Option<Arc<str>> {
        self.with(|state| {
            state
                .error
                .as_ref()
                .map(|(_, _, reason)| Arc::clone(reason))
        })
    }

    pub fn error(&self, device: DeviceId) -> Option<(EffectFailureKind, Arc<str>)> {
        self.with(|state| {
            state
                .error
                .as_ref()
                .filter(|(id, _, _)| id.is_none_or(|id| id == device))
                .map(|(_, kind, message)| (*kind, Arc::clone(message)))
        })
    }

    #[cfg(test)]
    pub fn acknowledge_state(&self, device: DeviceId, bytes: Arc<[u8]>) {
        self.with(|state| state.applied.push((device, bytes, false)));
    }

    pub fn already_applied(&self, device: DeviceId, bytes: &[u8]) -> bool {
        self.with(|state| {
            state.applied.iter().any(|(id, state, timing_changed)| {
                *id == device && !timing_changed && &**state == bytes
            })
        })
    }
}

pub(crate) struct EditorWorker {
    control: Arc<EditorControl>,
    host: ChainEditor,
    watch: Vec<Option<EditorTag>>,
    latency: Vec<f64>,
}

impl EditorWorker {
    pub fn new(control: Arc<EditorControl>, host: ChainEditor, units: &[UnitInfo]) -> Self {
        let len = control.devices.len();
        Self {
            control,
            host,
            watch: vec![None; len],
            latency: units.iter().map(|unit| unit.latency_seconds).collect(),
        }
    }

    pub fn pump(&mut self) -> bool {
        if let Some(action) = self.control.with(|state| state.pending.pop_front()) {
            let result = match &action {
                EditorAction::Open(device, tag) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| {
                        self.host.open_editor(i).map(|()| {
                            self.watch[i] = Some(*tag);
                        })
                    })
                }
                EditorAction::Close(device) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| {
                        self.host.close_editor(i).map(|()| {
                            self.control.with(|state| state.open[i] = false);
                        })
                    })
                }
                EditorAction::Restore(device, state) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| self.host.set_state(i, state).map(|_| ()))
                }
                EditorAction::Flush(_) => self.host.flush().and_then(|()| {
                    while self.read_event()? {}
                    Ok(())
                }),
            };
            self.control.with(|state| match action {
                EditorAction::Flush(serial) => {
                    state.flush = Some((serial, result.map_err(|error| error.to_string().into())));
                }
                EditorAction::Open(device, _)
                | EditorAction::Close(device)
                | EditorAction::Restore(device, _) => {
                    state.error = result
                        .err()
                        .map(|error| (Some(device), (&error).into(), error.to_string().into()));
                }
            });
            self.control.sequence.fetch_add(1, Release);
            return true;
        }
        if self.watch.iter().all(Option::is_none) {
            return false;
        }
        match self.read_event() {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                self.control.with(|state| {
                    state.error = Some((None, (&error).into(), error.to_string().into()))
                });
            }
        }
        for (i, watch) in self.watch.iter_mut().enumerate() {
            if watch.is_none() {
                continue;
            }
            let error = match self.host.panel(i) {
                Ok(EditorPanel::Pending) => continue,
                Ok(EditorPanel::Open) => {
                    // Publish the AppKit completion, not the IPC acknowledgment.
                    if self
                        .control
                        .with(|state| !std::mem::replace(&mut state.open[i], true))
                    {
                        self.control.sequence.fetch_add(1, Release);
                    }
                    continue;
                }
                Ok(EditorPanel::Closed) => None,
                Err(error) => Some(error),
            };
            self.control.with(|state| {
                state.open[i] = false;
                if let Some(error) = error {
                    state.error = Some((
                        Some(self.control.devices[i]),
                        (&error).into(),
                        error.to_string().into(),
                    ));
                }
            });
            self.control.sequence.fetch_add(1, Release);
            *watch = None;
        }
        false
    }

    fn read_event(&mut self) -> Result<bool, Error> {
        if self.control.with(|state| state.events.len()) >= MAX_PENDING {
            return Err(Error::Invalid(
                "Too many pending Audio Unit state edits. Apply the edits before flushing.",
            ));
        }
        let Some(event) = self.host.next_state_event()? else {
            return Ok(false);
        };
        if let Some(tag) = self.watch.get(event.unit).copied().flatten() {
            let device = self.control.devices[event.unit];
            let changed = self.latency[event.unit] != event.timing.latency_seconds;
            self.control.with(|state| {
                if let Some(slot) = state.applied.iter_mut().find(|(id, ..)| *id == device) {
                    *slot = (device, Arc::clone(&event.state), changed);
                } else {
                    state
                        .applied
                        .push((device, Arc::clone(&event.state), changed));
                }
                state.events.push_back(AuEditorState {
                    device,
                    origin: tag.origin,
                    revision: self.control.revision.load(Relaxed).max(tag.revision),
                    state: event.state,
                });
            });
        }
        self.control.sequence.fetch_add(1, Release);
        Ok(true)
    }
}
