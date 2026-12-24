//! A plug-in's own window, and the changes a user makes in it.

use std::{
    collections::VecDeque,
    mem,
    sync::{Mutex, MutexGuard, PoisonError, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use foil_project::session::routing::MAX_PLUGIN_STATE_BYTES;
use winit::{
    dpi::{LogicalSize, PhysicalSize, Size},
    event::InnerSizeWriter,
    event_loop::ActiveEventLoop,
    window::{Window, WindowId, WindowLevel},
};

use super::{super::UnitInfo, Failure, Format, SETTLE, Unit};

const POLL: Duration = Duration::from_millis(50);
/// A change is kept once nothing has moved for this long, so that a drag becomes one edit.
const QUIET: Duration = Duration::from_millis(250);
const OPEN_LIMIT: Duration = Duration::from_secs(10);
const MAX_EDITS: usize = 256;
const DEFAULT_SIZE: Extent = Extent {
    width: 640,
    height: 480,
};
/// Whether plug-ins count screen pixels, which they then scale to themselves.
const PHYSICAL: bool = cfg!(windows);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::plugin) struct Extent {
    pub width: u32,
    pub height: u32,
}

/// The part of a plug-in's window that the plug-in draws.
pub(in crate::plugin) trait View: Sized + 'static {
    type Plugin;

    /// Creates a view to put into a window of the host.
    fn create(plugin: &mut Self::Plugin) -> Option<Self>;

    /// Puts the view into `window`, which outlives it, and shows it.
    fn attach(&mut self, plugin: &mut Self::Plugin, window: &Window) -> bool;

    /// Opens a window that the plug-in makes itself.
    fn float(_plugin: &mut Self::Plugin, _title: &str) -> Option<Self> {
        None
    }

    /// Shows a window from [`Self::float`] that is already open.
    fn show_again(&self, _plugin: &mut Self::Plugin) -> bool {
        false
    }

    fn size(&self, plugin: &mut Self::Plugin) -> Option<Extent>;
    fn is_resizable(&self, plugin: &mut Self::Plugin) -> bool;
    /// Resizes the view as close to `size` as it allows and returns what it took.
    fn resize(&mut self, plugin: &mut Self::Plugin, size: Extent) -> Option<Extent>;
    fn set_scale(&mut self, plugin: &mut Self::Plugin, scale: f64);
    fn close(self, plugin: &mut Self::Plugin);
}

#[derive(Default)]
enum Status {
    #[default]
    Closed,
    Pending(Instant),
    Open,
}

/// What the app may ask about a window while the main thread is busy inside a plug-in.
#[derive(Default)]
pub(in crate::plugin) struct Panel {
    status: Status,
    /// Changes when an earlier request to open the window no longer counts.
    ticket: u64,
    error: Option<Failure>,
    pub capture_error: Option<Failure>,
}

impl Panel {
    /// Returns nothing if the window is already on its way.
    pub fn begin(&mut self) -> Option<u64> {
        if matches!(self.status, Status::Pending(_)) {
            return None;
        }
        self.ticket += 1;
        self.error = None;
        self.status = Status::Pending(Instant::now() + OPEN_LIMIT);
        Some(self.ticket)
    }

    pub fn status(&mut self, unit: usize) -> Result<&'static str, Failure> {
        if matches!(self.status, Status::Pending(limit) if Instant::now() >= limit) {
            self.ticket += 1;
            self.status = Status::Closed;
            self.error = Some(Failure {
                code: "timeout",
                ..Failure::unit(unit, "did not open its window in time")
            });
        }
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(match self.status {
                Status::Closed => "closed",
                Status::Pending(_) => "pending",
                Status::Open => "open",
            }),
        }
    }
}

pub(super) struct Edit {
    pub unit: usize,
    pub state: Vec<u8>,
    pub own: Vec<(u64, f64)>,
    pub timing: UnitInfo,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Edit>,
    bytes: usize,
}

/// Changes that the app has not taken yet, from every plug-in of a chain.
#[derive(Default)]
pub(super) struct Edits(Mutex<Queue>);

impl Edits {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, edit: Edit) -> bool {
        let mut queue = self.queue();
        let fits = queue.items.len() < MAX_EDITS
            && edit.state.len() <= MAX_PLUGIN_STATE_BYTES - queue.bytes;
        if fits {
            queue.bytes += edit.state.len();
            queue.items.push_back(edit);
        }
        fits
    }

    pub fn pop(&self) -> Option<Edit> {
        let mut queue = self.queue();
        let edit = queue.items.pop_front()?;
        queue.bytes -= edit.state.len();
        Some(edit)
    }

    pub fn is_empty(&self) -> bool {
        self.queue().items.is_empty()
    }

    pub fn contains(&self, unit: usize) -> bool {
        self.queue().items.iter().any(|edit| edit.unit == unit)
    }
}

/// Follows the settings of a plug-in while its window is open.
pub(super) struct Capture {
    /// What the app already has.
    state: Vec<u8>,
    /// Every value that no block moves, if blocks move others: the settings then differ with every
    /// curve, so they cannot tell whether the user changed anything.
    values: Vec<(u64, f64)>,
    /// The count of reported changes that `state` includes.
    reported: u64,
    latency_frames: u32,
    changes: u64,
    changed: Option<Instant>,
    next: Instant,
}

pub(super) struct Editor<V: View> {
    view: V,
    /// Nothing if the plug-in opened a window of its own.
    window: Option<Window>,
    size: Extent,
}

impl<V: View> Editor<V> {
    fn open(plugin: &mut V::Plugin, title: &str, events: &ActiveEventLoop) -> Option<Self> {
        if let Some(editor) = Self::embed(plugin, title, events) {
            return Some(editor);
        }
        Some(Self {
            view: V::float(plugin, title)?,
            window: None,
            size: DEFAULT_SIZE,
        })
    }

    fn embed(plugin: &mut V::Plugin, title: &str, events: &ActiveEventLoop) -> Option<Self> {
        let mut view = V::create(plugin)?;
        let attributes = Window::default_attributes()
            .with_title(title)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_visible(false);
        let Ok(window) = events.create_window(attributes) else {
            view.close(plugin);
            return None;
        };
        if PHYSICAL {
            view.set_scale(plugin, window.scale_factor());
        }
        let size = view.size(plugin).unwrap_or(DEFAULT_SIZE);
        window.set_resizable(view.is_resizable(plugin));
        fit(&window, size);
        if !view.attach(plugin, &window) {
            view.close(plugin);
            return None;
        }
        window.set_visible(true);
        window.focus_window();
        Some(Self {
            view,
            window: Some(window),
            size,
        })
    }

    /// Takes the view out of its window before the window goes.
    fn close(self, plugin: &mut V::Plugin) {
        self.view.close(plugin);
    }

    fn show_again(&self, plugin: &mut V::Plugin) {
        match &self.window {
            Some(window) => {
                window.set_visible(true);
                window.focus_window();
            }
            None if !self.view.show_again(plugin) => {
                eprintln!("The plug-in did not show its window again");
            }
            None => {}
        }
    }

    fn requested(&mut self, size: Extent) {
        if let Some(window) = &self.window
            && size.width != 0
            && size.height != 0
        {
            self.size = size;
            fit(window, size);
        }
    }

    fn resized(&mut self, plugin: &mut V::Plugin, size: PhysicalSize<u32>) {
        let Some(window) = &self.window else {
            return;
        };
        let (width, height) = if PHYSICAL {
            size.into()
        } else {
            size.to_logical::<u32>(window.scale_factor()).into()
        };
        let size = Extent { width, height };
        if size == self.size || width == 0 || height == 0 {
            return;
        }
        if let Some(taken) = self.view.resize(plugin, size) {
            self.size = taken;
        }
        if self.size != size {
            fit(window, self.size);
        }
    }

    fn rescaled(&mut self, plugin: &mut V::Plugin, scale: f64, mut writer: InnerSizeWriter) {
        if !PHYSICAL {
            return;
        }
        self.view.set_scale(plugin, scale);
        if let Some(size) = self.view.size(plugin) {
            self.size = size;
            if let Err(error) =
                writer.request_inner_size(PhysicalSize::new(size.width, size.height))
            {
                eprintln!("A plug-in window kept its size after moving to another screen: {error}");
            }
        }
    }
}

fn fit(window: &Window, Extent { width, height }: Extent) {
    let size: Size = if PHYSICAL {
        PhysicalSize::new(width, height).into()
    } else {
        LogicalSize::new(width, height).into()
    };
    // The answer comes as a resize event.
    let _ = window.request_inner_size(size);
}

impl<F: Format> Unit<F> {
    pub fn has_editor(&self) -> bool {
        self.editor.is_some()
    }

    pub fn owns(&self, window: WindowId) -> bool {
        self.editor
            .as_ref()
            .and_then(|editor| editor.window.as_ref())
            .is_some_and(|own| own.id() == window)
    }

    /// Opens the window unless the app has given up on this request.
    pub fn open_editor(&mut self, ticket: u64, events: &ActiveEventLoop) {
        if self.signals.panel().ticket != ticket {
            return;
        }
        let shown = self.show_editor(events);
        let mut panel = self.signals.panel();
        if panel.ticket != ticket {
            drop(panel);
            self.destroy_editor();
            self.capture = None;
            return;
        }
        panel.status = if shown.is_ok() {
            Status::Open
        } else {
            Status::Closed
        };
        panel.error = shown.err();
    }

    fn show_editor(&mut self, events: &ActiveEventLoop) -> Result<(), Failure> {
        if let Some(editor) = &self.editor {
            editor.show_again(&mut self.plugin);
            return Ok(());
        }
        self.observe()?;
        let title = self.plugin.name().to_owned();
        self.editor = Editor::open(&mut self.plugin, &title, events);
        if self.editor.is_none() {
            self.capture = None;
            return Err(Failure::unit(self.index, "has no window"));
        }
        Ok(())
    }

    /// Closes the window once the plug-in's settings include what the user did last.
    pub fn request_close(&mut self) {
        self.closing.get_or_insert_with(|| Instant::now() + SETTLE);
    }

    /// Whether to close the window now.
    pub fn is_closing(&mut self) -> bool {
        self.closing
            .take_if(|limit| self.signals.is_settled() || Instant::now() >= *limit)
            .is_some()
    }

    /// Keeps the window open if its last changes cannot be kept.
    pub fn close_editor(&mut self) -> Result<(), Failure> {
        {
            let mut panel = self.signals.panel();
            panel.ticket += 1;
            panel.error = None;
        }
        self.capture()?;
        self.capture = None;
        self.destroy_editor();
        Ok(())
    }

    /// Follows a window that the plug-in or the system already took away.
    pub fn editor_closed(&mut self) {
        // After a failure, `tick` tries again until the changes are kept.
        if self.capture().is_ok() {
            self.capture = None;
        }
        self.destroy_editor();
    }

    pub fn destroy_editor(&mut self) {
        if let Some(editor) = self.editor.take() {
            editor.close(&mut self.plugin);
        }
        self.signals.panel().status = Status::Closed;
    }

    pub fn editor_requested(&mut self, size: Extent) {
        if let Some(editor) = &mut self.editor {
            editor.requested(size);
        }
    }

    pub fn editor_resized(&mut self, size: PhysicalSize<u32>) {
        if let Some(editor) = &mut self.editor {
            editor.resized(&mut self.plugin, size);
        }
    }

    pub fn editor_rescaled(&mut self, scale: f64, writer: InnerSizeWriter) {
        if let Some(editor) = &mut self.editor {
            editor.rescaled(&mut self.plugin, scale, writer);
        }
    }

    /// Takes the present settings as known to the app, if the window is open.
    pub fn observed(&mut self) -> Result<(), Failure> {
        if self.capture.is_some() {
            self.observe()?;
        }
        Ok(())
    }

    fn observe(&mut self) -> Result<(), Failure> {
        let changes = self.signals.changes.load(Relaxed);
        self.capture = Some(Capture {
            state: self.save()?,
            values: self.still_values(),
            reported: changes,
            latency_frames: self.latency_frames,
            changes,
            changed: None,
            next: Instant::now() + POLL,
        });
        self.signals.panel().capture_error = None;
        Ok(())
    }

    /// Queues the settings for the app if they changed since it last saw them.
    pub fn capture(&mut self) -> Result<(), Failure> {
        let Some(mut capture) = self.capture.take() else {
            return Ok(());
        };
        let result = self.update(&mut capture);
        if result.is_err() {
            capture.changed.get_or_insert_with(Instant::now);
        }
        self.capture = Some(capture);
        self.signals.panel().capture_error = result.clone().err();
        result
    }

    /// Whether the app has yet to take a change.
    pub fn has_edits(&self) -> bool {
        self.signals.edits.contains(self.index)
    }

    fn still_values(&mut self) -> Vec<(u64, f64)> {
        if self.own.is_empty() {
            return Vec::new();
        }
        self.parameters()
            .into_iter()
            .filter(|parameter| !self.own.contains_key(&parameter.address))
            .filter_map(|parameter| Some((parameter.address, parameter.value?)))
            .collect()
    }

    fn update(&mut self, capture: &mut Capture) -> Result<(), Failure> {
        let reported = self.signals.changes.load(Relaxed);
        let state = self.save()?;
        let values = self.still_values();
        if state != capture.state
            && (self.own.is_empty() || reported != capture.reported || values != capture.values)
        {
            let edit = Edit {
                unit: self.index,
                state: state.clone(),
                own: self.own.iter().map(|(&id, &value)| (id, value)).collect(),
                timing: self.timing(),
            };
            if !self.signals.edits.push(edit) {
                return Err(Failure::unit(
                    self.index,
                    "has changes waiting for the project to apply them",
                ));
            }
            capture.state = state;
        } else if self.latency_frames != capture.latency_frames {
            // The project has nothing to apply, so nothing would prepare this chain again.
            self.signals.delay_changed.store(true, Relaxed);
        }
        capture.values = values;
        capture.reported = reported;
        capture.latency_frames = self.latency_frames;
        capture.changed = None;
        Ok(())
    }

    /// Does what is due now and returns when to come back.
    pub fn tick(&mut self, now: Instant) -> Option<Instant> {
        let timer = self.plugin.run_timers(now);
        if let Some(capture) = self.capture.as_mut().filter(|capture| now >= capture.next) {
            capture.next = now + POLL;
            let changes = self.signals.changes.load(Relaxed);
            if mem::replace(&mut capture.changes, changes) != changes {
                capture.changed = Some(now);
            }
            let quiet = capture.changed.is_some_and(|at| now - at >= QUIET);
            if quiet
                && self.signals.gestures.load(Relaxed) <= 0
                && self.capture().is_ok()
                && self.editor.is_none()
            {
                self.capture = None;
            }
        }
        let capture = self.capture.as_ref().map(|capture| capture.next);
        timer.into_iter().chain(capture).min()
    }
}
