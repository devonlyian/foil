use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc::Sender,
    },
    time::Duration,
};

use foil_project::session::{
    DeviceId,
    routing::{ParameterValues, PluginState},
};

use super::CurveTable;
use crate::plugin::{ChainEditor, EditorPanel, Error, ParameterInfo, UnitInfo};

#[derive(Clone, Debug, PartialEq)]
pub struct PluginEditorState {
    pub device: DeviceId,
    pub origin: u64,
    pub revision: u64,
    pub state: Arc<[u8]>,
    /// As in `PluginState::own`.
    pub own: ParameterValues,
    /// As in `EffectSlotStatus::installed_version`.
    pub version: Option<Arc<str>>,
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
    InstrumentOverflow,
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
    /// The version of a loaded CLAP plug-in, which may differ from the one in the song.
    pub installed_version: Option<Arc<str>>,
    /// Parameters with a curve that the loaded plug-in does not have or does not let move.
    pub missing_parameters: Arc<[u64]>,
    /// Whether the loaded plug-in has a sidechain input.
    pub sidechain: bool,
    /// Measured for the plug-ins of a Live vocal rack only.
    pub turnaround: Option<HostTurnaround>,
}

/// How long a plug-in host takes to answer: from the audio callback handing it a block until the
/// processed block is ready, including every wait for the processor. Wall time, not CPU use. A
/// host that stops answering adds no reading; its blocks count as dropouts instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostTurnaround {
    /// The longest reply taken in during the last one to two seconds of audio, or `None` if
    /// there was none.
    pub recent: Option<Duration>,
    /// The longest reply since the plug-in was loaded.
    pub peak: Option<Duration>,
    /// The two blocks of delay a host has to answer in.
    pub budget: Duration,
}

impl HostTurnaround {
    /// Whether a recent reply used three quarters of its budget, which warns before a block is
    /// missed.
    pub fn near_deadline(&self) -> bool {
        self.recent
            .is_some_and(|recent| recent * 4 >= self.budget * 3)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct EditorTag {
    pub origin: u64,
    pub revision: u64,
}

pub type ParameterList = Result<Vec<ParameterInfo>, Arc<str>>;

/// Answers a request whose sender may have given up on it.
pub(crate) fn answer<T>(receipt: &Sender<T>, value: T) {
    receipt.send(value).ok();
}

pub(crate) enum EditorAction {
    Open(DeviceId, EditorTag, Sender<Result<(), Arc<str>>>),
    Close(DeviceId, Option<u64>),
    Flush(u64),
    Restore(DeviceId, PluginState),
    Parameters(DeviceId, Sender<ParameterList>),
}

const MAX_PENDING: usize = 128;

/// Settings that a plug-in already has, because the edit was made in its own window.
struct Applied {
    device: DeviceId,
    state: Arc<[u8]>,
    own: ParameterValues,
    timing_changed: bool,
}

#[derive(Default)]
struct EditorState {
    pending: VecDeque<EditorAction>,
    events: VecDeque<PluginEditorState>,
    applied: Vec<Applied>,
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
    outdated: AtomicBool,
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
            outdated: AtomicBool::new(false),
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
            return Err("The plug-in editor stopped responding.");
        }
        if let EditorAction::Open(_, tag, _) = &action {
            self.update_revision(tag.revision);
        }
        self.with(|state| {
            if state.pending.len() == MAX_PENDING {
                return Err("Plug-in editor is busy. Try again.");
            }
            state.pending.push_back(action);
            Ok(())
        })
    }

    /// Whether the plug-in can take other settings while it stays loaded. After its latency has
    /// changed, the graph around it has to be prepared again anyway.
    pub fn can_restore(&self, device: DeviceId) -> bool {
        !self.stopped.load(Acquire)
            && self.contains(device)
            && self.with(|state| {
                !state
                    .applied
                    .iter()
                    .any(|applied| applied.device == device && applied.timing_changed)
            })
    }

    /// Replaces the settings. If that fails or changes the latency, [`Self::is_outdated`] says so.
    pub fn restore(&self, device: DeviceId, unit: PluginState) -> Result<(), &'static str> {
        self.submit(EditorAction::Restore(device, unit))?;
        // It no longer has what was last set in its window.
        self.with(|state| state.applied.retain(|applied| applied.device != device));
        Ok(())
    }

    /// Whether the plug-in has to be loaded again to match the song.
    pub fn is_outdated(&self) -> bool {
        self.outdated.load(Acquire)
    }

    /// Closes every window. There is nobody left to tell if one stays open.
    pub fn close_all(&self) {
        self.with(|state| {
            let open = state.open.iter().zip(self.devices.iter());
            let open = open.filter(|(open, _)| **open).map(|(_, device)| *device);
            state
                .pending
                .extend(open.map(|device| EditorAction::Close(device, None)));
        });
    }

    pub fn drain(&self, events: &mut Vec<PluginEditorState>) {
        self.with(|state| events.extend(state.events.drain(..)));
    }

    pub fn flush(&self, serial: u64) -> Option<Result<(), Arc<str>>> {
        self.with(|state| {
            state
                .flush
                .as_ref()
                .filter(|(completed, _)| *completed == serial)
                .map(|(_, result)| result.clone())
        })
        .or_else(|| {
            self.stopped.load(Acquire).then(|| {
                Err(Arc::from(
                    "The plug-in editor closed before publishing its state.",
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
        let applied = Applied {
            device,
            state: bytes,
            own: Arc::default(),
            timing_changed: false,
        };
        self.with(|state| state.applied.push(applied));
    }

    pub fn already_applied(&self, device: DeviceId, unit: &PluginState) -> bool {
        self.with(|state| {
            state.applied.iter().any(|applied| {
                applied.device == device
                    && !applied.timing_changed
                    && (&applied.state, &applied.own) == (unit.state(), unit.own())
            })
        })
    }
}

struct Watch {
    tag: EditorTag,
    receipt: Sender<Result<(), Arc<str>>>,
    captured: bool,
}

pub(crate) struct EditorWorker {
    control: Arc<EditorControl>,
    host: ChainEditor,
    watch: Vec<Option<Watch>>,
    latency: Vec<f64>,
    curves: Arc<CurveTable>,
    /// The revision of `curves` that `driven` follows.
    seen: Option<u64>,
    /// The parameters the host was asked to let the blocks move, for each unit.
    driven: Vec<Arc<[u64]>>,
    accepted: Arc<AtomicU64>,
}

impl EditorWorker {
    pub fn new(
        control: Arc<EditorControl>,
        host: ChainEditor,
        units: &[UnitInfo],
        curves: Arc<CurveTable>,
        driven: Vec<Arc<[u64]>>,
        accepted: Arc<AtomicU64>,
    ) -> Self {
        let len = control.devices.len();
        Self {
            control,
            host,
            watch: (0..len).map(|_| None).collect(),
            latency: units.iter().map(|unit| unit.latency_seconds).collect(),
            curves,
            seen: None,
            driven,
            accepted,
        }
    }

    /// Lets the host accept the parameters that have a curve now. The chain sends their values
    /// once it did.
    fn drive(&mut self, fault: &super::Fault) {
        let revision = self.curves.revision();
        if self.seen == Some(revision) {
            return;
        }
        self.seen = Some(revision);
        let wanted = self.curves.addresses(&self.control.devices);
        for (i, wanted) in wanted.into_iter().enumerate() {
            if self.driven[i] == wanted {
                continue;
            }
            match self.host.drive(i, &wanted) {
                Ok(missing) => fault.set_missing(i, missing.into()),
                Err(error) => self.record_error(Some(self.control.devices[i]), &error),
            }
            self.driven[i] = wanted;
            self.accepted.fetch_add(1, Release);
            self.control.sequence.fetch_add(1, Release);
        }
    }

    pub fn pump(&mut self, fault: &super::Fault) -> bool {
        self.drive(fault);
        if let Some(action) = self.control.with(|state| state.pending.pop_front()) {
            let result = match &action {
                EditorAction::Open(device, tag, receipt) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| {
                        self.host.open_editor(i).map(|()| {
                            self.watch[i] = Some(Watch {
                                tag: *tag,
                                receipt: receipt.clone(),
                                captured: false,
                            });
                        })
                    })
                }
                EditorAction::Close(device, _) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| {
                        self.host.close_editor(i)?;
                        self.drain_host_events()?;
                        self.watch[i] = None;
                        Ok(())
                    })
                }
                EditorAction::Restore(device, unit) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    index.map_or(Ok(()), |i| {
                        let timing = self.host.set_state(i, unit.state(), unit.own())?;
                        self.accepted.fetch_add(1, Release);
                        if timing.latency_seconds == self.latency[i] {
                            return Ok(());
                        }
                        if fault.is_instrument_mirror() {
                            return Err(Error::Invalid(
                                "Native Direct instrument latency changed. Retry the instrument.",
                            ));
                        }
                        self.control.outdated.store(true, Release);
                        Ok(())
                    })
                    .or_else(|error| {
                        if !fault.primary {
                            return Err(error);
                        }
                        // Loading it again either works or says what is wrong.
                        self.control.outdated.store(true, Release);
                        Ok(())
                    })
                }
                EditorAction::Parameters(device, receipt) => {
                    let index = self.control.devices.iter().position(|id| id == device);
                    let list = index
                        .ok_or(Error::Invalid("The plug-in is no longer in this chain."))
                        .and_then(|i| self.host.parameters(i))
                        .map_err(|error| Arc::from(error.to_string()));
                    // A failure to answer is not the slot's.
                    answer(receipt, list);
                    return true;
                }
                EditorAction::Flush(_) => self.host.flush().and_then(|()| self.drain_host_events()),
            };
            if matches!(&action, EditorAction::Restore(..))
                && fault.is_instrument_mirror()
                && let Err(error) = &result
            {
                fault.fail(error.into(), error.to_string());
            }
            self.control.with(|state| {
                match action {
                    EditorAction::Flush(serial) => {
                        state.flush =
                            Some((serial, result.map_err(|error| error.to_string().into())));
                    }
                    EditorAction::Close(device, serial) => {
                        if result.is_ok()
                            && let Some(i) =
                                self.control.devices.iter().position(|id| *id == device)
                        {
                            state.open[i] = false;
                        }
                        state.error = result
                            .err()
                            .map(|error| (Some(device), (&error).into(), error.to_string().into()));
                        if let Some(serial) = serial {
                            state.flush = Some((
                                serial,
                                state
                                    .error
                                    .as_ref()
                                    .map_or(Ok(()), |(_, _, reason)| Err(Arc::clone(reason))),
                            ));
                        }
                    }
                    EditorAction::Open(device, _, receipt) => {
                        state.error = result.err().map(|error| {
                            let reason: Arc<str> = error.to_string().into();
                            // A rejected request cannot open a panel. Loss of its reply
                            // cannot prove that and must leave the capture guard intact.
                            if matches!(error, Error::Unit { .. }) {
                                let _ = receipt.send(Err(reason.clone()));
                            }
                            (Some(device), (&error).into(), reason)
                        });
                    }
                    EditorAction::Parameters(..) => {
                        unreachable!("answered before the state changes")
                    }
                    EditorAction::Restore(device, _) => {
                        state.error = result
                            .err()
                            .map(|error| (Some(device), (&error).into(), error.to_string().into()));
                    }
                }
                self.control.sequence.fetch_add(1, Release);
            });
            return true;
        }
        if self.watch.iter().all(Option::is_none) {
            return false;
        }
        let capture_failed = match self.read_event() {
            Ok(true) => return true,
            Ok(false) => false,
            Err(error) => {
                self.record_error(None, &error);
                true
            }
        };
        for i in 0..self.watch.len() {
            if self.watch[i].is_none() {
                continue;
            }
            let error = match self.host.panel(i) {
                Ok(EditorPanel::Pending) => continue,
                Ok(EditorPanel::Open) => {
                    // Publish the AppKit completion, not the IPC acknowledgment.
                    self.control.with(|state| {
                        if !std::mem::replace(&mut state.open[i], true) {
                            self.control.sequence.fetch_add(1, Release);
                        }
                    });
                    continue;
                }
                Ok(EditorPanel::Closed) => {
                    // A close can race the initial read above. Capture the last gesture
                    // before clearing the watch that associates its event with this editor.
                    if let Err(error) = self.drain_host_events() {
                        self.record_error(Some(self.control.devices[i]), &error);
                        continue;
                    }
                    None
                }
                Err(error) => Some(error),
            };
            let watch = self.watch[i].take().expect("watched editor");
            self.control.with(|state| {
                let was_open = std::mem::replace(&mut state.open[i], false);
                if let Some(error) = error {
                    let reason: Arc<str> = error.to_string().into();
                    if !was_open
                        && !watch.captured
                        && !capture_failed
                        && matches!(error, Error::Unit { .. })
                    {
                        let _ = watch.receipt.send(Err(reason.clone()));
                    }
                    state.error = Some((Some(self.control.devices[i]), (&error).into(), reason));
                } else {
                    let _ = watch.receipt.send(Ok(()));
                }
                self.control.sequence.fetch_add(1, Release);
            });
        }
        false
    }

    fn record_error(&self, device: Option<DeviceId>, error: &Error) {
        self.control.with(|state| {
            let reason = Some((device, error.into(), Arc::from(error.to_string())));
            if state.error != reason {
                state.error = reason;
                self.control.sequence.fetch_add(1, Release);
            }
        });
    }

    fn drain_host_events(&mut self) -> Result<(), Error> {
        while self.read_event()? {}
        Ok(())
    }

    fn read_event(&mut self) -> Result<bool, Error> {
        if self.control.with(|state| state.events.len()) >= MAX_PENDING {
            return Err(Error::Invalid(
                "Too many pending plug-in state edits. Apply the edits before flushing.",
            ));
        }
        let Some(event) = self.host.next_state_event()? else {
            return Ok(false);
        };
        if let Some(watch) = self.watch.get_mut(event.unit).and_then(Option::as_mut) {
            watch.captured = true;
            let tag = watch.tag;
            let device = self.control.devices[event.unit];
            let applied = Applied {
                device,
                state: Arc::clone(&event.state),
                own: Arc::clone(&event.own),
                timing_changed: self.latency[event.unit] != event.timing.latency_seconds,
            };
            self.control.with(|state| {
                state.applied.retain(|applied| applied.device != device);
                state.applied.push(applied);
                state.events.push_back(PluginEditorState {
                    device,
                    origin: tag.origin,
                    revision: self.control.revision.load(Relaxed).max(tag.revision),
                    state: event.state,
                    own: event.own,
                    version: event.timing.version.map(Arc::from),
                });
                self.control.sequence.fetch_add(1, Release);
            });
        }
        Ok(true)
    }
}
