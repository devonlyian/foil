//! The editing window of a built-in effect. The project, the controls and the commands stay with
//! the main window's `FoilApp`; this view only draws them in a second window.

mod dynamics;
mod equalizer;
mod graph;
mod sidechain;
mod spatial;
mod spectrum;

use crate::{
    arrange::{Dismiss, FoilApp, PlayPause, RedoEdit, UndoEdit, button, row},
    messages::{Locale, Message, Notice, effects, mixer as m},
    theme::{self, palette, unit},
};
use foil_project::session::{
    Channel, ChannelId, Command, DeviceId, Param,
    effects::{BuiltInEffect, EffectParameter, MASTERING_LIMITER, eq},
};
use gpui_kit::{
    component::{
        Selectable as _, Sizable as _,
        button::Button,
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    prelude::*,
    *,
};
pub(crate) use sidechain::Sidechain;
use std::{cell::Cell, rc::Rc};

const CONTEXT: &str = "FoilEffect";
const WIDTH: f32 = 1000.;
const HEIGHT: f32 = 620.;
const MIN_WIDTH: f32 = 640.;
const MIN_HEIGHT: f32 = 420.;
/// The other effects hold a fixed set of controls, so their windows open at their smallest size.
const DYNAMICS_WIDTH: f32 = 480.;
const COMPRESSOR_HEIGHT: f32 = 420.;
const DE_ESSER_HEIGHT: f32 = 360.;
const LIMITER_HEIGHT: f32 = 388.;
const SPATIAL_HEIGHT: f32 = 200.;

pub(crate) fn bind_keys(cx: &mut App) {
    let (undo, redo) = if cfg!(target_os = "macos") {
        ("cmd-z", "cmd-shift-z")
    } else {
        ("ctrl-z", "ctrl-shift-z")
    };
    cx.bind_keys([
        KeyBinding::new(undo, UndoEdit, Some(CONTEXT)),
        KeyBinding::new(redo, RedoEdit, Some(CONTEXT)),
        KeyBinding::new("space", PlayPause, Some(CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(CONTEXT)),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-y", RedoEdit, Some(CONTEXT))]);
    }
}

pub(crate) struct OpenEffect {
    pub(crate) device: DeviceId,
    pub(crate) handle: AnyWindowHandle,
    pub(crate) view: Entity<EffectWindow>,
    /// Focus in the main window when the effect window was asked for.
    caller: Option<FocusHandle>,
    /// A device id means nothing in another project.
    origin: u64,
    /// The view's spectrum or meter is still moving. Shared because the clock cannot read a
    /// view that is in the middle of its own update.
    falling: Rc<Cell<bool>>,
    /// The channel the view compares against, shared for the same reason.
    comparison: Rc<Cell<Option<ChannelId>>>,
    /// The channel whose tap the app last kept on for this window.
    monitored: Cell<Option<ChannelId>>,
}

impl OpenEffect {
    pub(crate) fn falling(&self) -> bool {
        self.falling.get()
    }
}

pub(crate) struct EffectWindow {
    app: WeakEntity<FoilApp>,
    device: DeviceId,
    effect: BuiltInEffect,
    focus: FocusHandle,
    eq: equalizer::EqState,
    pub(crate) spectrum: spectrum::SpectrumView,
    dynamics: dynamics::DynamicsView,
    title: String,
    /// Project origin, revision and selected band the controls were last made for.
    controls_for: Option<(u64, u64, Option<usize>)>,
    /// The comparison the app was last told about.
    compared: Option<ChannelId>,
    _subscriptions: [Subscription; 4],
}

impl EffectWindow {
    fn new(
        app: &Entity<FoilApp>,
        device: DeviceId,
        effect: BuiltInEffect,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let changed = cx.observe_in(app, window, |this, app, window, cx| {
            this.app_changed(&app, window, cx);
        });
        // A drag or a value entry must not outlive the window the user left.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.cancel_graph(cx);
                this.app
                    .update(cx, |app, cx| app.cancel_adjustment(window, cx))
                    .ok();
            }
        });
        let focus_lost = cx.on_focus_lost(window, |this, window, cx| {
            window
                .focus_lost_restore_target(cx)
                .filter(|target| this.focus.contains(target, window))
                .as_ref()
                .unwrap_or(&this.focus)
                .focus(window, cx);
        });
        // Taps follow the selection at once: a stopped transport has no clock to do it.
        let selection = cx.observe_self(|this, cx| {
            let comparison = this.spectrum.comparison();
            if this.compared != comparison {
                this.compared = comparison;
                let app = this.app.clone();
                cx.defer(move |cx| {
                    app.update(cx, |app, cx| app.update_effect_displays(cx))
                        .ok();
                });
            }
        });
        Self {
            app: app.downgrade(),
            device,
            effect,
            focus: cx.focus_handle(),
            eq: equalizer::EqState::default(),
            spectrum: spectrum::SpectrumView::default(),
            dynamics: dynamics::DynamicsView::default(),
            title,
            controls_for: None,
            compared: None,
            _subscriptions: [changed, activation, focus_lost, selection],
        }
    }

    fn app_changed(&mut self, app: &Entity<FoilApp>, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let state = app.read(cx);
        // The app closes this window once its device is gone.
        let Some(title) = state.effect_title(self.device) else {
            return;
        };
        // A draw can precede the deferred add command. Only reconcile selection
        // against a new project revision, not an intermediate frame.
        if self
            .controls_for
            .is_some_and(|(_, revision, _)| revision != state.session.revision())
            && let Some(band) = self.eq.selected
            && let Some(parameter) = eq::band_parameter(band, eq::STATE)
            && state
                .session
                .plugin_state(self.device)
                .and_then(|unit| unit.setting(parameter))
                == Some(0.)
        {
            self.eq.selected = None;
        }
        let current = (
            state.session.origin(),
            state.session.revision(),
            self.eq.selected,
        );
        if self.title != title {
            window.set_window_title(&title);
            self.title = title;
        }
        if self.controls_for != Some(current) {
            self.controls_for = Some(current);
            let device = self.device;
            app.update(cx, |app, cx| {
                app.ensure_effect_controls(device, current.2, window, cx)
            });
        }
    }

    /// The effect's channel and whether it is bypassed there.
    fn bypassed(&self, cx: &App) -> Option<(ChannelId, bool)> {
        let app = self.app.upgrade()?;
        let app = app.read(cx);
        let channel = app.effect_channel(self.device)?.id();
        Some((channel, app.session.bypassed(channel, self.device)))
    }

    /// The limiter that ends the mastering stage has none: it cannot be bypassed.
    fn bypass_button(&self, id: &'static str, cx: &mut Context<Self>) -> Option<Button> {
        if self.device == DeviceId::Plugin(MASTERING_LIMITER) {
            return None;
        }
        let (channel, bypassed) = self.bypassed(cx)?;
        let message = if bypassed {
            effects::BYPASSED
        } else {
            effects::BYPASS
        };
        let p = palette(cx);
        Some(
            button(id, message.in_locale(Locale::get(cx)))
                .tab_stop(true)
                .toggled(bypassed)
                .selected(bypassed)
                .when(bypassed, |button| button.text_color(p.warn))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let command = Command::Bypass(channel, this.device);
                    this.app
                        .update(cx, |app, cx| app.execute(command, window, cx))
                        .ok();
                })),
        )
    }

    fn set_parameter(
        &mut self,
        parameter: EffectParameter,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DeviceId::Plugin(device) = self.device else {
            return;
        };
        let command = Command::Set(Param::Effect { device, parameter }, value);
        self.app
            .update(cx, |app, cx| app.execute(command, window, cx))
            .ok();
    }

    /// A pair of buttons for the two values of a stepped `parameter`, 0 first, and the current value.
    fn mode_buttons(
        &self,
        parameter: Option<EffectParameter>,
        ids: [&'static str; 2],
        names: [Message; 2],
        cx: &mut Context<Self>,
    ) -> Option<(Div, f32)> {
        let DeviceId::Plugin(device) = self.device else {
            return None;
        };
        let parameter = parameter?;
        let locale = Locale::get(cx);
        let current = self
            .app
            .upgrade()?
            .read(cx)
            .value(Param::Effect { device, parameter })?;
        let buttons = ids
            .into_iter()
            .zip(names)
            .zip([0., 1.])
            .map(|((id, name), value)| {
                button(id, name.in_locale(locale))
                    .tab_stop(true)
                    .toggled(current == value)
                    .selected(current == value)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_parameter(parameter, value, window, cx);
                    }))
            });
        Some((row().gap_1().children(buttons), current))
    }

    /// A menu of `options`, which name the values of a stepped `parameter` from 0 up.
    fn choice_menu(
        id: &'static str,
        title: Message,
        parameter: EffectParameter,
        options: &'static [Message],
        value: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let locale = Locale::get(cx);
        let selected = value as usize;
        let label = options.get(selected)?.in_locale(locale);
        let view = cx.weak_entity();
        Some(
            Button::new(id)
                .outline()
                .xsmall()
                .compact()
                .h_6()
                .px_2()
                .label(label)
                .dropdown_caret(true)
                .tab_stop(true)
                .accessibility_label(effects::choice(locale, title.in_locale(locale), label))
                .tooltip(title.in_locale(locale))
                .dropdown_menu(move |menu, window, _| {
                    // The smallest windows are shorter than the longest menu.
                    let room =
                        window.viewport_size().height - unit(56.).to_pixels(window.rem_size());
                    let mut menu = menu.scrollable(true).max_h(room);
                    for (index, option) in options.iter().enumerate() {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(option.in_locale(locale))
                                .checked(index == selected)
                                .on_click(move |_, window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.set_parameter(parameter, index as f32, window, cx);
                                    })
                                    .ok();
                                }),
                        );
                    }
                    menu
                }),
        )
    }

    fn history(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_graph(cx);
        self.app
            .update(cx, |app, cx| app.navigate_history(command, window, cx))
            .ok();
    }

    fn play_pause(&mut self, _: &PlayPause, window: &mut Window, cx: &mut Context<Self>) {
        self.app
            .update(cx, |app, cx| {
                if app.typing(window, cx) || app.composing(cx) || app.audio_modal() {
                    cx.propagate();
                } else {
                    app.toggle_play(cx);
                }
            })
            .ok();
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        let Some(app) = self.app.upgrade() else {
            window.remove_window();
            return;
        };
        // The first Escape only ends an IME composition.
        if app.read(cx).composing(cx) {
            cx.propagate();
        } else if !self.cancel_graph(cx)
            && !app.update(cx, |app, cx| app.cancel_adjustment(window, cx))
        {
            window.remove_window();
        }
    }
}

impl Render for EffectWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let content = match self.effect {
            BuiltInEffect::Equalizer => self.equalizer(window, cx),
            BuiltInEffect::Compressor
            | BuiltInEffect::Gate
            | BuiltInEffect::DeEsser
            | BuiltInEffect::Limiter => self.dynamics(cx),
            BuiltInEffect::Reverb | BuiltInEffect::Delay => self.spatial(cx),
        };
        let overlay = self
            .app
            .update(cx, |app, cx| app.numeric_overlay(window, cx))
            .ok()
            .flatten();
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(p.bg)
            .text_color(p.text)
            .font(theme::body_font())
            .text_size(theme::BODY_SIZE)
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .on_action(
                cx.listener(|this, _: &UndoEdit, window, cx| {
                    this.history(Command::Undo, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &RedoEdit, window, cx| {
                    this.history(Command::Redo, window, cx)
                }),
            )
            .on_action(cx.listener(Self::play_pause))
            .on_action(cx.listener(Self::dismiss))
            .child(content)
            .children(overlay)
    }
}

impl FoilApp {
    /// Shows the window of a built-in effect, opening it first if it has none.
    pub(crate) fn open_effect_window(&mut self, device: DeviceId, cx: &mut Context<Self>) {
        if let Some(open) = self
            .effect_windows
            .iter()
            .find(|open| open.device == device)
        {
            let handle = open.handle;
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| window.activate_window())
                    .ok();
            });
            return;
        }
        if self.opening_effects.contains(&device) {
            return;
        }
        self.opening_effects.push(device);
        let app = cx.entity();
        // Drawing the new window reads the app, which is still being updated here.
        cx.defer(move |cx| open(app, device, cx));
    }

    pub(crate) fn editor_open(&self, device: DeviceId) -> bool {
        self.effect_windows.iter().any(|open| open.device == device)
            || self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_editor_open(device))
    }

    pub(crate) fn close_effect_window(&self, device: DeviceId, cx: &mut Context<Self>) {
        if let Some(open) = self
            .effect_windows
            .iter()
            .find(|open| open.device == device)
        {
            close_later(open.handle, cx);
        }
    }

    /// Feeds the spectrum or meter of every open effect window; called on each tick of the
    /// audio clock.
    pub(crate) fn update_effect_displays(&mut self, cx: &mut Context<Self>) {
        self.sync_comparisons();
        let Some(audio) = &mut self.audio else {
            return;
        };
        let rate_hz = audio
            .status
            .actual
            .as_ref()
            .map(|actual| actual.choice.rate_hz)
            .or_else(|| audio.status.selected.as_ref().map(|choice| choice.rate_hz));
        let playing = self.transport.playing;
        let now = cx.background_executor().now();
        let mut engine = audio.engine.as_mut().filter(|_| audio.project_ready);
        for open in &self.effect_windows {
            let session = &self.session;
            open.view.update(cx, |view, cx| {
                let dynamic = view.effect == BuiltInEffect::Equalizer
                    && equalizer::has_dynamics(session, open.device);
                let comparison = view.spectrum.comparison();
                let wanted = match view.effect {
                    BuiltInEffect::Equalizer => {
                        view.spectrum.mode() != spectrum::SpectrumMode::Off
                            || comparison.is_some()
                            || dynamic
                    }
                    BuiltInEffect::Compressor
                    | BuiltInEffect::Gate
                    | BuiltInEffect::DeEsser
                    | BuiltInEffect::Limiter => true,
                    BuiltInEffect::Reverb | BuiltInEffect::Delay => false,
                };
                // Fails while the graph lacks the effect; the next tick asks again.
                let monitor = engine
                    .as_mut()
                    .and_then(|engine| engine.monitor_effect(open.device, wanted).ok());
                // Windows comparing against one channel share its tap; asking again is harmless.
                let reference = comparison.and_then(|channel| {
                    engine
                        .as_mut()
                        .and_then(|engine| engine.monitor_channel(channel, true).ok())
                });
                match view.effect {
                    BuiltInEffect::Equalizer => {
                        let moving = monitor.as_deref().filter(|_| playing && dynamic);
                        view.update_movements(moving, cx);
                        view.update_spectrum(monitor, reference, rate_hz, playing, now, cx);
                    }
                    BuiltInEffect::Compressor
                    | BuiltInEffect::Gate
                    | BuiltInEffect::DeEsser
                    | BuiltInEffect::Limiter => {
                        view.update_dynamics(monitor, playing, now, cx);
                    }
                    BuiltInEffect::Reverb | BuiltInEffect::Delay => {}
                }
            });
        }
    }

    /// Closes the windows whose device left the project and drops comparisons with channels
    /// that did.
    pub(crate) fn reconcile_effect_windows(&mut self, cx: &mut Context<Self>) {
        let origin = self.session.origin();
        for open in &self.effect_windows {
            if open.origin != origin || self.effect_channel(open.device).is_none() {
                close_later(open.handle, cx);
            }
            if open
                .comparison
                .get()
                .is_some_and(|channel| self.session.channel(channel).is_none())
            {
                open.comparison.set(None);
            }
        }
        self.sync_comparisons();
    }

    /// Turns off the taps of channels that windows stopped comparing against.
    fn sync_comparisons(&mut self) {
        for ix in 0..self.effect_windows.len() {
            let open = &self.effect_windows[ix];
            let comparison = open.comparison.get();
            let previous = open.monitored.replace(comparison);
            if let Some(previous) = previous.filter(|&previous| Some(previous) != comparison) {
                self.release_comparison(previous);
            }
        }
    }

    /// Turns a channel's tap off once no effect window compares against it.
    fn release_comparison(&mut self, channel: ChannelId) {
        if self
            .effect_windows
            .iter()
            .any(|open| open.comparison.get() == Some(channel))
        {
            return;
        }
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            // An engine that never tapped the channel has nothing to stop.
            engine.monitor_channel(channel, false).ok();
        }
    }

    pub(crate) fn window_closed(&mut self, closed: WindowId, cx: &mut Context<Self>) {
        if closed == self.window.window_id() {
            self.opening_effects.clear();
            for open in &self.effect_windows {
                close_later(open.handle, cx);
            }
            return;
        }
        let Some(ix) = self
            .effect_windows
            .iter()
            .position(|open| open.handle.window_id() == closed)
        else {
            return;
        };
        let open = self.effect_windows.remove(ix);
        if let Some(engine) = self.audio.as_mut().and_then(|audio| audio.engine.as_mut()) {
            // Nothing reads the monitor any more; an engine without it has nothing to stop.
            engine.monitor_effect(open.device, false).ok();
        }
        if let Some(channel) = open.monitored.get() {
            self.release_comparison(channel);
        }
        let main = self.window;
        let app = cx.entity();
        cx.notify();
        cx.defer(move |cx| {
            // The engine may still be playing an uncommitted drag.
            open.view.update(cx, |view, cx| view.cancel_graph(cx));
            main.update(cx, |_, window, cx| {
                app.update(cx, |app, cx| app.cancel_adjustment(window, cx));
                window.activate_window();
                if let Some(caller) = open.caller {
                    caller.focus(window, cx);
                }
            })
            .ok();
        });
    }

    fn effect_channel(&self, device: DeviceId) -> Option<&Channel> {
        self.session
            .channels()
            .iter()
            .chain(self.session.mastering())
            .find(|channel| channel.inserts().contains(&device))
    }

    fn effect_title(&self, device: DeviceId) -> Option<String> {
        let channel = self.effect_channel(device)?;
        Some(m::panel_title(
            channel.name(),
            self.session.device_name(device)?,
        ))
    }
}

/// Removing a window reports it closed at once, so it never happens inside an app update.
fn close_later(handle: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    });
}

fn open(app: Entity<FoilApp>, device: DeviceId, cx: &mut App) {
    let state = app.read(cx);
    let main = state.window;
    let origin = state.session.origin();
    let effect = state
        .session
        .plugin_state(device)
        .and_then(|unit| unit.key().built_in());
    let (Some(title), Some(effect)) = (state.effect_title(device), effect) else {
        app.update(cx, |app, _| {
            app.opening_effects.retain(|opening| *opening != device)
        });
        return;
    };
    let caller = main
        .update(cx, |_, window, cx| window.focused(cx))
        .ok()
        .flatten();
    let (bounds, min_size) = match effect {
        BuiltInEffect::Equalizer => (
            size(px(WIDTH), px(HEIGHT)),
            size(px(MIN_WIDTH), px(MIN_HEIGHT)),
        ),
        BuiltInEffect::Compressor | BuiltInEffect::Gate => {
            let fixed = size(px(DYNAMICS_WIDTH), px(COMPRESSOR_HEIGHT));
            (fixed, fixed)
        }
        BuiltInEffect::DeEsser => {
            let fixed = size(px(DYNAMICS_WIDTH), px(DE_ESSER_HEIGHT));
            (fixed, fixed)
        }
        BuiltInEffect::Limiter => {
            let fixed = size(px(DYNAMICS_WIDTH), px(LIMITER_HEIGHT));
            (fixed, fixed)
        }
        BuiltInEffect::Reverb | BuiltInEffect::Delay => {
            let fixed = size(px(DYNAMICS_WIDTH), px(SPATIAL_HEIGHT));
            (fixed, fixed)
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, bounds, cx))),
        window_min_size: Some(min_size),
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone().into()),
            ..Default::default()
        }),
        kind: WindowKind::Floating,
        ..Default::default()
    };
    let owner = app.clone();
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| EffectWindow::new(&owner, device, effect, title, window, cx));
        let handle = window.window_handle();
        let wanted = owner.update(cx, |app, cx| {
            if !app.opening_effects.contains(&device) {
                return false;
            }
            app.opening_effects.retain(|opening| *opening != device);
            app.effect_windows.push(OpenEffect {
                device,
                handle,
                view: view.clone(),
                caller,
                origin,
                comparison: view.read(cx).spectrum.shared_comparison(),
                monitored: Cell::new(None),
                falling: match effect {
                    BuiltInEffect::Equalizer => view.read(cx).spectrum.falling(),
                    BuiltInEffect::Compressor
                    | BuiltInEffect::Gate
                    | BuiltInEffect::DeEsser
                    | BuiltInEffect::Limiter => view.read(cx).dynamics.falling(),
                    BuiltInEffect::Reverb | BuiltInEffect::Delay => Rc::default(),
                },
            });
            // The device can have left while the window was being made.
            app.reconcile_effect_windows(cx);
            // Monitoring starts with the window, not with the next tick of a stopped clock.
            app.update_effect_displays(cx);
            cx.notify();
            true
        });
        if wanted {
            view.update(cx, |view, cx| {
                view.app_changed(&owner, window, cx);
                view.focus.focus(window, cx);
            });
        } else {
            window.defer(cx, |window, _| window.remove_window());
        }
        view
    });
    cx.spawn(async move |cx| {
        if let Err(error) = opening.await {
            cx.update(|cx| {
                app.update(cx, |app, cx| {
                    app.opening_effects.retain(|opening| *opening != device);
                    app.show_plugin_error(Notice::detail(m::EDITOR_FAILED, error), cx);
                })
            });
        }
    })
    .detach();
}
