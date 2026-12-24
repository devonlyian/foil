//! Chooses which plug-in parameter a lane automates.

use std::collections::BTreeSet;

use foil_audio::plugin::ParameterInfo;
use foil_project::session::{
    automation::MAX_PARAMETER_TEXT_BYTES, effects::EffectParameter, routing::PluginState,
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{
        IndexPath,
        input::{InputEvent, InputState},
        list::{List, ListDelegate, ListEvent, ListItem, ListState},
    },
};
use uuid::Uuid;

use super::*;
use crate::{
    arrange::text_input,
    import::{import_backdrop, import_card},
    messages::{Locale, Notice},
};

const ROW_HEIGHT: f32 = 24.;
const KEY_CONTEXT: &str = "FoilParameters";

actions!(foil_parameters, [PreviousParameter, NextParameter]);

pub(super) fn bind_keys(cx: &mut App) {
    // The search field keeps focus, and a single line has no use for these keys.
    let context = Some("FoilParameters > Input");
    cx.bind_keys([
        KeyBinding::new("up", PreviousParameter, context),
        KeyBinding::new("down", NextParameter, context),
        // Ahead of the field's own Escape, which would end a composition first.
        KeyBinding::new("escape", crate::arrange::Dismiss, context),
    ]);
}

pub(super) struct ParameterPicker {
    channel: ChannelId,
    search: Entity<InputState>,
    /// The search without text that is still being composed.
    query: SharedString,
    list: Entity<ListState<Parameters>>,
    trap: FocusHandle,
    caller: FocusHandle,
    _events: [Subscription; 2],
}

impl ParameterPicker {
    fn still_current(&self, session: &Session, cx: &App) -> bool {
        session.channel(self.channel).is_some_and(|channel| {
            let groups = &self.list.read(cx).delegate().groups;
            channel
                .plugins()
                .eq(groups.iter().map(|group| group.device))
        })
    }
}

/// Each plug-in of one track is a section.
struct Parameters {
    groups: Vec<Group>,
    /// Lowercase words that a parameter must contain.
    query: Vec<String>,
}

struct Group {
    device: Uuid,
    name: SharedString,
    contents: Contents,
}

enum Contents {
    Loading,
    Unavailable(Notice),
    Listed {
        choices: Vec<Choice>,
        matches: Vec<usize>,
    },
}

struct Choice {
    address: u64,
    parameter: Arc<PluginParameter>,
    group: SharedString,
    value: Option<f32>,
    drawn: bool,
    search: String,
}

impl Choice {
    fn new(device: &str, info: ParameterInfo, drawn: bool) -> Option<Self> {
        if !info.writable || !info.automatable {
            return None;
        }
        let range = info.minimum..info.maximum;
        let parameter = PluginParameter::new(
            clean(&info.name).unwrap_or_else(|| format!("#{}", info.address)),
            clean(&info.unit).unwrap_or_default(),
            range,
            info.step.is_some(),
        )
        .ok()?;
        Some(Self {
            address: info.address,
            value: info.value.map(|value| parameter.normalized(value)),
            search: format!("{device} {} {}", info.group, parameter.name()).to_lowercase(),
            group: clean(&info.group).unwrap_or_default().into(),
            parameter: Arc::new(parameter),
            drawn,
        })
    }
}

/// The parameters of a built-in effect, or `None` for a plug-in that has to be asked.
fn built_in_contents(
    session: &Session,
    device: Uuid,
    name: &str,
    locale: Locale,
) -> Option<Contents> {
    let unit = session.plugin_state(DeviceId::Plugin(device))?;
    let drawn: BTreeSet<_> = session
        .device_curves(device)
        .map(|(address, _)| address)
        .collect();
    let choices: Vec<_> = unit
        .key()
        .built_in()?
        .parameters()
        .filter(|parameter| parameter.spec().automatable && band_in_use(unit, *parameter))
        .filter_map(|parameter| {
            let description = parameter.description().ok()?;
            let group = parameter
                .band()
                .map(|band| m::band(locale, band + 1))
                .unwrap_or_default();
            Some(Choice {
                address: parameter.address(),
                search: format!("{name} {group} {}", description.name()).to_lowercase(),
                group: group.into(),
                value: None,
                drawn: drawn.contains(&parameter.address()),
                parameter: Arc::new(description),
            })
        })
        .collect();
    Some(Contents::Listed {
        matches: (0..choices.len()).collect(),
        choices,
    })
}

/// A band's state is its first parameter, at the start of its block of 32 addresses.
fn band_in_use(unit: &PluginState, parameter: EffectParameter) -> bool {
    parameter.band().is_none()
        || parameter
            .effect()
            .parameter(parameter.address() & !31)
            .is_some_and(|state| unit.setting(state) != Some(0.))
}

/// Plug-in text a song can store, or nothing if none is left.
fn clean(text: &str) -> Option<String> {
    let text = text.replace(char::is_control, " ");
    let text = text.trim();
    let end = text.floor_char_boundary(MAX_PARAMETER_TEXT_BYTES);
    let text = text[..end].trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

impl Group {
    fn filter(&mut self, query: &[String]) {
        if let Contents::Listed { choices, matches } = &mut self.contents {
            matches.clear();
            matches.extend(choices.iter().enumerate().filter_map(|(ix, choice)| {
                query
                    .iter()
                    .all(|word| choice.search.contains(word))
                    .then_some(ix)
            }));
        }
    }

    /// Why the plug-in has nothing to choose.
    fn status(&self, cx: &App) -> Option<SharedString> {
        Some(match &self.contents {
            Contents::Loading => m::PARAMETERS_LOADING.text(cx).into(),
            Contents::Unavailable(reason) => reason.render(cx).replace('\n', " ").into(),
            Contents::Listed { choices, .. } if choices.is_empty() => {
                m::PARAMETERS_NONE.text(cx).into()
            }
            Contents::Listed { .. } => return None,
        })
    }
}

impl Parameters {
    fn choice(&self, ix: IndexPath) -> Option<(Uuid, &Choice)> {
        let group = self.groups.get(ix.section)?;
        let Contents::Listed { choices, matches } = &group.contents else {
            return None;
        };
        Some((group.device, &choices[*matches.get(ix.row)?]))
    }

    fn rows(&self, section: usize) -> usize {
        match &self.groups[section].contents {
            Contents::Listed { choices, matches } if !choices.is_empty() => matches.len(),
            // A search leaves only parameters.
            _ => usize::from(self.query.is_empty()),
        }
    }

    fn position(&self, device: Uuid, address: u64) -> Option<IndexPath> {
        (0..self.groups.len())
            .flat_map(|section| {
                (0..self.rows(section))
                    .map(move |row| IndexPath::default().section(section).row(row))
            })
            .find(|ix| {
                self.choice(*ix)
                    .is_some_and(|(found, choice)| found == device && choice.address == address)
            })
    }

    fn first(&self) -> Option<IndexPath> {
        (0..self.groups.len())
            .map(|section| IndexPath::default().section(section))
            .find(|ix| self.choice(*ix).is_some())
    }

    /// The next parameter up or down, past plug-ins that list none.
    fn step(&self, from: IndexPath, later: bool) -> Option<IndexPath> {
        let row = if later {
            Some(from.row + 1)
        } else {
            from.row.checked_sub(1)
        };
        if let Some(ix) = row
            .map(|row| from.row(row))
            .filter(|ix| self.choice(*ix).is_some())
        {
            return Some(ix);
        }
        let start = |section| IndexPath::default().section(section);
        if later {
            (from.section + 1..self.groups.len())
                .map(start)
                .find(|ix| self.choice(*ix).is_some())
        } else {
            (0..from.section)
                .rev()
                .map(|section| start(section).row(self.rows(section).saturating_sub(1)))
                .find(|ix| self.choice(*ix).is_some())
        }
    }

    fn search(&mut self, query: &str) {
        self.query = query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        for group in &mut self.groups {
            group.filter(&self.query);
        }
    }
}

impl ListDelegate for Parameters {
    type Item = ListItem;

    fn sections_count(&self, _: &App) -> usize {
        self.groups.len()
    }

    fn items_count(&self, section: usize, _: &App) -> usize {
        self.rows(section)
    }

    fn render_item(
        &mut self,
        ix: IndexPath,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<ListItem> {
        let p = palette(cx);
        let item = ListItem::new(("automation-parameter", ix.section * 100_000 + ix.row))
            .h(unit(ROW_HEIGHT))
            .py_0()
            .px_2()
            .text_size(crate::theme::BODY_SIZE);
        let Some((_, choice)) = self.choice(ix) else {
            let status = self.groups.get(ix.section)?.status(cx)?;
            let tooltip = status.clone();
            return Some(
                item.disabled(true)
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .child(div().truncate().child(status)),
            );
        };
        Some(
            item.child(
                row()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(choice.parameter.name().to_owned()),
                    )
                    .when(choice.drawn, |row| {
                        row.child(
                            StudioIcon::Automation
                                .icon()
                                .size(unit(12.))
                                .flex_none()
                                .text_color(p.secondary),
                        )
                    })
                    .when(!choice.group.is_empty(), |row| {
                        row.child(
                            div()
                                .max_w(relative(0.5))
                                .flex_none()
                                .truncate()
                                .text_color(p.secondary)
                                .child(choice.group.clone()),
                        )
                    }),
            ),
        )
    }

    fn item_accessibility_label(&self, ix: IndexPath, cx: &App) -> Option<SharedString> {
        let group = self.groups.get(ix.section)?;
        let Some((_, choice)) = self.choice(ix) else {
            return Some(format!("{} · {}", group.name, group.status(cx)?).into());
        };
        let mut label = format!("{} · {}", group.name, choice.parameter.name());
        for part in [
            choice.group.as_ref(),
            if choice.drawn {
                m::PARAMETERS_DRAWN.text(cx)
            } else {
                ""
            },
        ] {
            if !part.is_empty() {
                label.push_str(" · ");
                label.push_str(part);
            }
        }
        Some(label.into())
    }

    fn is_item_disabled(&self, ix: IndexPath, _: &App) -> bool {
        self.choice(ix).is_none()
    }

    fn render_section_header(
        &mut self,
        section: usize,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> Option<impl IntoElement> {
        Some(
            row()
                .h(unit(ROW_HEIGHT))
                .px_2()
                .text_size(CAPTION_SIZE)
                .text_color(palette(cx).secondary)
                .child(
                    div()
                        .truncate()
                        .child(self.groups.get(section)?.name.clone()),
                ),
        )
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<ListState<Self>>,
    ) -> impl IntoElement {
        let loading = self
            .groups
            .iter()
            .any(|group| matches!(group.contents, Contents::Loading));
        let text = if loading {
            m::PARAMETERS_LOADING
        } else {
            m::PARAMETERS_NO_MATCH
        };
        div()
            .p_2()
            .text_color(palette(cx).secondary)
            .child(text.text(cx))
    }

    fn set_selected_index(
        &mut self,
        _: Option<IndexPath>,
        _: &mut Window,
        _: &mut Context<ListState<Self>>,
    ) {
    }
}

fn select(
    list: &mut ListState<Parameters>,
    ix: Option<IndexPath>,
    strategy: ScrollStrategy,
    window: &mut Window,
    cx: &mut Context<ListState<Parameters>>,
) {
    list.set_selected_index(ix, window, cx);
    if let Some(ix) = ix {
        list.scroll_to_item(ix, strategy, window, cx);
    }
    cx.notify();
}

impl AutomationLane {
    pub(in crate::timeline) fn close_stale_picker(&mut self, session: &Session, cx: &App) -> bool {
        self.picker
            .take_if(|picker| !picker.still_current(session, cx))
            .is_some()
    }
}

impl FoilApp {
    pub(crate) fn parameter_picker_open(&self) -> bool {
        self.time.automation.picker.is_some()
    }

    pub(crate) fn parameter_picker_composing(&self, cx: &App) -> bool {
        self.time
            .automation
            .picker
            .as_ref()
            .is_some_and(|picker| picker.search.read(cx).is_composing())
    }

    pub(crate) fn dismiss_parameter_composition(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picker) = &self.time.automation.picker else {
            return false;
        };
        if !picker.search.read(cx).is_composing() {
            return false;
        }
        let query = picker.query.clone();
        picker
            .search
            .update(cx, |search, cx| search.set_value(query, window, cx));
        true
    }

    #[cfg(test)]
    pub(crate) fn test_parameter_search(&self) -> Option<Entity<InputState>> {
        let picker = self.time.automation.picker.as_ref()?;
        Some(picker.search.clone())
    }

    pub(in crate::timeline) fn open_parameter_picker(
        &mut self,
        channel: ChannelId,
        caller: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.time.gesturing() || !self.automation_allowed(window, cx) {
            return;
        }
        let Some(track) = self.session.channel(channel) else {
            return;
        };
        let devices: Vec<_> = track.plugins().collect();
        if devices.is_empty() {
            return;
        }
        let locale = Locale::get(cx);
        let groups = devices
            .into_iter()
            .map(|device| {
                let id = DeviceId::Plugin(device);
                let name = self.session.device_name(id).unwrap_or_default().to_owned();
                let contents = built_in_contents(&self.session, device, &name, locale)
                    .unwrap_or_else(|| match self.request_plugin_parameters(channel, id, cx) {
                        Ok(()) => Contents::Loading,
                        Err(reason) => Contents::Unavailable(reason),
                    });
                Group {
                    device,
                    name: name.into(),
                    contents,
                }
            })
            .collect();
        let parameters = Parameters {
            groups,
            query: Vec::new(),
        };
        let first = parameters.first();
        let list = cx.new(|cx| ListState::new(parameters, window, cx));
        list.update(cx, |list, cx| list.set_selected_index(first, window, cx));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(m::PARAMETERS_SEARCH.text(cx)));
        let events = [
            cx.subscribe_in(&list, window, |app, _, event, window, cx| {
                if let ListEvent::Confirm(ix) = event {
                    app.pick_parameter(*ix, window, cx);
                }
            }),
            cx.subscribe_in(&search, window, |app, search, event, window, cx| {
                let Some(picker) = &mut app.time.automation.picker else {
                    return;
                };
                match event {
                    InputEvent::Change if !search.read(cx).is_composing() => {
                        let query = search.read(cx).value();
                        picker.query = query.clone();
                        picker.list.update(cx, |list, cx| {
                            list.delegate_mut().search(&query);
                            let first = list.delegate().first();
                            select(list, first, ScrollStrategy::Top, window, cx);
                        });
                    }
                    InputEvent::PressEnter { .. } => {
                        if let Some(ix) = picker.list.read(cx).selected_index() {
                            app.pick_parameter(ix, window, cx);
                        }
                    }
                    _ => (),
                }
            }),
        ];
        search.update(cx, |search, cx| search.focus(window, cx));
        self.time.automation.picker = Some(ParameterPicker {
            channel,
            search,
            query: SharedString::default(),
            list,
            trap: cx.focus_handle(),
            caller,
            _events: events,
        });
        cx.notify();
    }

    fn step_parameter(&mut self, later: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.time.automation.picker else {
            return;
        };
        picker.list.update(cx, |list, cx| {
            let next = match list.selected_index() {
                Some(ix) => list.delegate().step(ix, later),
                None => list.delegate().first(),
            };
            if next.is_some() {
                select(list, next, ScrollStrategy::Nearest, window, cx);
            }
        });
    }

    pub(crate) fn list_parameters(
        &mut self,
        device: DeviceId,
        list: Result<Vec<ParameterInfo>, Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(picker), DeviceId::Plugin(device)) = (&self.time.automation.picker, device)
        else {
            return;
        };
        let drawn: BTreeSet<_> = self
            .session
            .device_curves(device)
            .map(|(address, _)| address)
            .collect();
        picker.list.update(cx, |state, cx| {
            let parameters = state.delegate_mut();
            let Some(group) = parameters.groups.iter_mut().find(|group| {
                group.device == device && !matches!(group.contents, Contents::Listed { .. })
            }) else {
                return;
            };
            group.contents = match list {
                Ok(list) => Contents::Listed {
                    choices: list
                        .into_iter()
                        .filter_map(|info| {
                            let drawn = drawn.contains(&info.address);
                            Choice::new(&group.name, info, drawn)
                        })
                        .collect(),
                    matches: Vec::new(),
                },
                Err(reason) => Contents::Unavailable(reason),
            };
            group.filter(&parameters.query);
            if state.selected_index().is_none()
                && let Some(first) = state.delegate().first()
            {
                state.set_selected_index(Some(first), window, cx);
            }
            cx.notify();
        });
    }

    /// Lists built-in effects again: an effect window can add or delete bands under the open
    /// picker. The selection stays on its parameter, or moves to the first if that one left.
    pub(crate) fn refresh_parameter_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.time.automation.picker else {
            return;
        };
        let locale = Locale::get(cx);
        let session = &self.session;
        picker.list.update(cx, |state, cx| {
            let selected = state
                .selected_index()
                .and_then(|ix| state.delegate().choice(ix))
                .map(|(device, choice)| (device, choice.address));
            let parameters = state.delegate_mut();
            for group in &mut parameters.groups {
                if let Some(contents) =
                    built_in_contents(session, group.device, &group.name, locale)
                {
                    group.contents = contents;
                    group.filter(&parameters.query);
                }
            }
            match selected.and_then(|(device, address)| state.delegate().position(device, address))
            {
                Some(kept) => state.set_selected_index(Some(kept), window, cx),
                None => {
                    let first = state.delegate().first();
                    select(state, first, ScrollStrategy::Top, window, cx);
                }
            }
            cx.notify();
        });
    }

    fn pick_parameter(&mut self, ix: IndexPath, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.time.automation.picker else {
            return;
        };
        let Some((device, choice)) = picker.list.read(cx).delegate().choice(ix) else {
            return;
        };
        // A band deleted since the list confirmed this row has nothing to automate.
        if let Some(unit) = self.session.plugin_state(DeviceId::Plugin(device))
            && let Some(effect) = unit.key().built_in()
            && !effect
                .parameter(choice.address)
                .is_some_and(|parameter| band_in_use(unit, parameter))
        {
            self.refresh_parameter_picker(window, cx);
            return;
        }
        let param = Param::Plugin {
            device,
            address: choice.address,
        };
        let picked = PickedParameter {
            param,
            parameter: Arc::clone(&choice.parameter),
            base: choice.value.zip(
                self.session
                    .plugin_state(DeviceId::Plugin(device))
                    .map(|unit| Arc::clone(unit.state())),
            ),
        };
        self.dismiss_parameter_picker(window, cx);
        self.time.automation.picked = Some(picked);
        self.show_automation_lane(Some(param), window, cx);
    }

    pub(crate) fn dismiss_parameter_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(picker) = self.time.automation.picker.take() else {
            return false;
        };
        if self.time.automation.caller.is_none() {
            self.time.automation.caller = Some(picker.caller.clone());
        }
        picker.caller.focus(window, cx);
        cx.notify();
        true
    }

    pub(crate) fn parameter_picker_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.time.automation.picker.as_ref()?;
        let p = palette(cx);
        let title = m::PARAMETERS_TITLE.text(cx);
        let track = self.session.channel(picker.channel)?.name().to_owned();
        Some(
            import_backdrop(p)
                .id("parameter-picker")
                .role(Role::Dialog)
                .aria_label(title)
                .test_support()
                .p_4()
                .child(
                    import_card(p)
                        .max_h_full()
                        .key_context(KEY_CONTEXT)
                        .on_action(cx.listener(|app, _: &PreviousParameter, window, cx| {
                            app.step_parameter(false, window, cx)
                        }))
                        .on_action(cx.listener(|app, _: &NextParameter, window, cx| {
                            app.step_parameter(true, window, cx)
                        }))
                        .focus_trap("parameter-picker-trap", &picker.trap)
                        .child(
                            row()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_none()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(p.secondary)
                                        .child(track),
                                ),
                        )
                        .child(
                            text_input(&picker.search, cx)
                                .id("parameter-search")
                                .accessibility_id("parameter-search")
                                .aria_label(m::PARAMETERS_SEARCH.text(cx)),
                        )
                        .child(
                            div()
                                .h(unit(360.))
                                .min_h(unit(96.))
                                .flex_shrink_1()
                                .rounded_md()
                                .border_1()
                                .border_color(p.outline)
                                .bg(p.well)
                                .overflow_hidden()
                                .child(List::new(&picker.list)),
                        )
                        .child(
                            row().justify_end().child(
                                button(
                                    "parameter-picker-cancel",
                                    messages::project::CANCEL.text(cx),
                                )
                                .tab_stop(true)
                                .on_click(cx.listener(
                                    |app, _, window, cx| {
                                        app.dismiss_parameter_picker(window, cx);
                                    },
                                )),
                            ),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, ParameterInfo};

    fn info(name: &str) -> ParameterInfo {
        ParameterInfo {
            address: 7,
            name: name.into(),
            group: "Filter/One".into(),
            unit: "Hz".into(),
            unit_id: 0,
            minimum: 20.,
            maximum: 20_020.,
            step: None,
            writable: true,
            automatable: true,
            value: Some(10_020.),
        }
    }

    #[test]
    fn plugin_text_fits_what_a_song_can_store() {
        let choice = |name: &str| Choice::new("Synth", info(name), false).unwrap();
        assert_eq!(choice(" Cut\noff\0").parameter.name(), "Cut off");
        assert_eq!(choice("\u{7}").parameter.name(), "#7");
        let long = choice(&"가".repeat(200));
        assert_eq!(long.parameter.name().chars().count(), 85);
        assert_eq!(long.value, Some(0.5));
        for broken in [
            ParameterInfo {
                automatable: false,
                ..info("Fixed")
            },
            ParameterInfo {
                maximum: 20.,
                ..info("Flat")
            },
            ParameterInfo {
                minimum: f64::NAN,
                ..info("Broken")
            },
        ] {
            assert!(Choice::new("Synth", broken, false).is_none());
        }
    }
}
