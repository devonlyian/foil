//! One performance document per audio window. Selecting a song never acquires the output.
use crate::arrange::FoilApp;
use foil_audio::live::*;
use foil_project::{
    session::{
        live::{Scene, *},
        storage::live::LiveFile,
    },
    time::Time,
};
use gpui_kit::{
    component::{Disableable, Selectable, button::Button},
    prelude::*,
    *,
};
use std::sync::{Arc, Mutex};

mod backing;
mod devices;
mod document;
mod rack;
mod selection;
mod setlist;
mod transport;
mod view;
pub(crate) mod workspace;

use backing::BackingState;
use devices::Devices;
pub(crate) use document::LiveFileAction;
use document::{FileTasks, LiveDocument};
use rack::RackState;
use selection::{ActiveSong, Backing, CueRequest};
use setlist::Setlist;
use transport::{LiveTransportAction, Playback};
use view::ViewState;
pub(crate) use view::bind_keys;

pub(crate) struct LiveState {
    pub(crate) visible: bool,
    pub(crate) focus: FocusHandle,
    arrange_focus: Option<FocusHandle>,
    pub(crate) document: Option<LiveDocument>,
    generation: u64,
    pub(crate) focused: Option<SongId>,
    pub(crate) pending: Option<CueRequest>,
    pub(crate) active: Option<ActiveSong>,
    pub(crate) talk: bool,
    pub(crate) fx: bool,
    pub(crate) port: Option<LiveHandle>,
    pub(crate) status: Option<LiveStatus>,
    pub(crate) notice: String,
    pub(crate) files: FileTasks,
    pub(crate) playback: Playback,
    pub(crate) devices: Devices,
    rack: RackState,
    backing: BackingState,
    list: Setlist,
    view: ViewState,
}
impl LiveState {
    pub(crate) fn new(_window: &mut Window, cx: &mut Context<FoilApp>) -> Self {
        Self {
            visible: false,
            focus: cx.focus_handle(),
            arrange_focus: None,
            document: None,
            generation: 0,
            focused: None,
            pending: None,
            active: None,
            talk: false,
            fx: true,
            port: None,
            status: None,
            notice: String::new(),
            files: FileTasks::default(),
            playback: Playback::default(),
            devices: Devices::default(),
            rack: RackState::default(),
            backing: BackingState::default(),
            list: Setlist::default(),
            view: ViewState::default(),
        }
    }
    pub(crate) fn set(&self) -> Option<&LiveSet> {
        self.document.as_ref().map(|doc| &doc.set)
    }
    pub(crate) fn dirty(&self) -> bool {
        self.document.as_ref().is_some_and(LiveDocument::dirty)
    }
    pub(crate) fn busy(&self) -> bool {
        self.files.busy() || self.pending.is_some() || self.rack.busy()
    }
}
impl FoilApp {
    pub(crate) fn release_live_document(&mut self) {
        self.abandon_live_cue();
        self.live.generation += 1;
        self.live.port = None;
        self.live.playback = Playback::default();
        self.live.rack = RackState::default();
        self.live.backing = BackingState::default();
        self.live.devices = Devices::default();
        self.live.list = Setlist::default();
        self.live.files = FileTasks::default();
        self.live.document = None;
    }
    pub(crate) fn live_notice(&mut self, text: impl ToString, cx: &mut Context<Self>) {
        self.live.notice = text.to_string();
        cx.notify();
    }
    fn live_change(&mut self, change: LiveChange, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.pending.is_none() {
            self.apply_live_change(change, window, cx);
        }
    }
    fn live_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_live_list(window, cx);
        self.sync_title(window, cx);
        self.schedule_live_recovery(window, cx);
        cx.notify();
    }
    fn live_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.live.generation += 1;
        self.live_close_playback(cx);
        self.live.rack = RackState::default();
        self.live.backing = BackingState::default();
        self.live.list = Setlist::default();
        self.live.view = ViewState::default();
        self.live.focused = None;
        self.live.notice.clear();
        if self.live.visible {
            self.live.focus.focus(window, cx);
        }
    }
}
fn live_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    enabled: bool,
    click: impl Fn(&mut FoilApp, &mut Window, &mut Context<FoilApp>) + 'static,
    cx: &mut Context<FoilApp>,
) -> Button {
    let label = label.into();
    crate::arrange::button(id, label.clone())
        .tab_stop(true)
        .accessibility_label(label)
        .selected(selected)
        .disabled(!enabled)
        .on_click(cx.listener(move |app, _, window, cx| click(app, window, cx)))
}
