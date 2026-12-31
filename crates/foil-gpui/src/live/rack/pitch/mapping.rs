//! Connecting an external pitch plug-in's published parameters to the scene settings, one role at
//! a time. The plug-in is asked only when the user does, on a temporary host.

use std::sync::Arc;

use foil_audio::{
    live::pitch_parameters,
    plugin::{Cancellation, ChainConfig, ParameterInfo},
};
use foil_project::session::live::{PitchBinding, PitchControl, PitchEngine};
use gpui_kit::component::input::{InputEvent, InputState};
use uuid::Uuid;

use super::super::*;
use crate::live::backing::ROOTS;
use crate::messages::Message;

const OPEN: Message = Message::new("Connect parameters…", "파라미터 연결…");
const USE_ORIGINAL: Message = Message::new("Use plug-in window settings", "원본 창 설정 사용");
const NEEDS_STOP: Message = Message::new(
    "Stop the backing track and turn the mic off to connect parameters.",
    "파라미터를 연결하려면 반주를 정지하고 마이크를 끄세요.",
);
const NEEDS_APPROVAL: Message = Message::new(
    "Load this plug-in before connecting its parameters.",
    "파라미터를 연결하려면 먼저 이 플러그인을 로드하세요.",
);
const QUERYING: Message = Message::new(
    "Reading the plug-in’s parameters…",
    "플러그인 파라미터를 읽는 중…",
);
const STALE: Message = Message::new(
    "The setup changed, so the parameter connection was closed.",
    "설정이 바뀌어 파라미터 연결을 닫았습니다.",
);
const ROLE: Message = Message::new("Setting to connect", "연결할 설정");
const CHOOSE_ROLE: Message = Message::new("Choose a setting…", "설정 선택…");
const CONNECTED: Message = Message::new("connected", "연결됨");
const FILTER: Message = Message::new("Search parameters", "파라미터 검색");
const NO_PARAMETERS: Message = Message::new(
    "This plug-in has no parameter that can be connected.",
    "이 플러그인에는 연결할 수 있는 파라미터가 없습니다.",
);
const NO_MATCH: Message = Message::new("No matching parameters.", "일치하는 파라미터가 없습니다.");
const CURRENT: Message = Message::new("Current", "현재값");
const RANGE: Message = Message::new("Range", "범위");
const STEP: Message = Message::new("Step", "단계");
const CONTINUOUS: Message = Message::new("Continuous", "연속");
const UNSUPPORTED_SCALE: Message = Message::new(
    "Leave a scale empty if the plug-in doesn’t have it.",
    "플러그인에 없는 음계는 비워 두세요.",
);
const SET: Message = Message::new("Add to draft", "초안에 담기");
const UNSET: Message = Message::new("Disconnect setting", "이 설정 연결 해제");
const RESET: Message = Message::new("Disconnect all", "모두 연결 해제");
const APPLY: Message = Message::new("Apply connections", "연결 적용");
const DRAFTED: Message = Message::new("Settings in draft", "초안의 연결 수");

const PICK_PARAMETER: Message = Message::new("Choose a parameter.", "파라미터를 선택하세요.");
const PARAMETER_TAKEN: Message = Message::new(
    "That parameter is already connected to",
    "이미 연결된 파라미터입니다:",
);
const VALUE_MISSING: Message = Message::new("Enter a value", "값을 입력하세요");
const VALUE_INVALID: Message = Message::new("Enter a number", "숫자를 입력하세요");
const VALUE_OUTSIDE: Message = Message::new("Outside the range", "범위를 벗어났습니다");
const VALUE_OFF_STEP: Message = Message::new("Not on a step", "단계에 맞지 않습니다");
const VALUE_REPEATED: Message = Message::new(
    "Each choice needs its own value",
    "선택마다 다른 값이 필요합니다",
);
const BINDING_REFUSED: Message = Message::new(
    "This parameter cannot hold these values.",
    "이 파라미터에는 이 값을 연결할 수 없습니다.",
);
const KEY_PAIR: Message = Message::new(
    "Connect both Key root and Scale, or neither.",
    "키 근음과 음계를 함께 연결하거나 둘 다 해제하세요.",
);
const NOTES_NEED_KEY: Message = Message::new(
    "Notes can be connected only with Key root and Scale.",
    "음별 연결은 키 근음과 음계를 함께 연결해야 합니다.",
);
const SCENE_REFUSED: Message = Message::new(
    "These connections can’t carry out this scene. It needs its scale values, and Key, Scale and all 12 notes for note edits",
    "이 연결로는 다음 씬을 적용할 수 없습니다. 씬의 음계 값이 필요하고, 음별 편집에는 키·음계·12음 연결이 필요합니다",
);

/// A query in flight. Dropping it stops the temporary host.
struct Query {
    cancel: Cancellation,
    _task: Task<()>,
}

impl Drop for Query {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// The role being filled in. Its values enter the draft only when they are added.
#[derive(Default)]
struct Form {
    control: Option<PitchControl>,
    address: Option<u64>,
    values: Vec<Entity<InputState>>,
}

struct Editor {
    parameters: Vec<ParameterInfo>,
    bindings: Vec<PitchBinding>,
    filter: Entity<InputState>,
    form: Form,
    error: Option<SharedString>,
    _filtering: Subscription,
}

enum Stage {
    Query { _request: Query },
    Edit(Box<Editor>),
}

/// What a query was made for. Its result and draft are dropped once any of it changes.
struct Origin {
    serial: u64,
    document: u64,
    set: Uuid,
    revision: u64,
    song: SongId,
    slot: SlotId,
    plugin: PluginState,
    format: (u32, u32),
}

struct Session {
    origin: Origin,
    stage: Stage,
}

#[derive(Default)]
pub(in crate::live) struct Mapping {
    session: Option<Session>,
    serial: u64,
    #[cfg(test)]
    answer: Option<async_channel::Receiver<Vec<ParameterInfo>>>,
}

impl Mapping {
    /// The plug-in is being read; Play, the mic and other edits wait.
    pub(in crate::live) fn busy(&self) -> bool {
        matches!(
            self.session,
            Some(Session {
                stage: Stage::Query { .. },
                ..
            })
        )
    }

    /// A query or draft is open, so the engine stays as it is.
    pub(in crate::live) fn active(&self) -> bool {
        self.session.is_some()
    }

    /// Drops the query or draft. `false` when there is none.
    pub(in crate::live) fn cancel(&mut self) -> bool {
        self.session.take().is_some()
    }

    /// Drops what was made for another song than the panel's.
    pub(in crate::live) fn retire(&mut self, song: Option<SongId>) {
        self.session
            .take_if(|session| Some(session.origin.song) != song);
    }
}

/// The settings name of a role.
fn role_name(control: PitchControl, cx: &App) -> String {
    use PitchControl as C;
    let (en, ko) = match control {
        C::Range => ("Vocal range", "보컬 음역"),
        C::Tracking => ("Tracking", "추적 민감도"),
        C::ReferenceTenthsHz => ("Reference A4", "기준음 A4"),
        C::RetuneMs => ("Retune speed", "보정 속도"),
        C::Amount => ("Amount", "보정 강도"),
        C::Flex => ("Flex", "슬라이드 허용"),
        C::Humanize => ("Humanize", "긴 음 보존"),
        C::PreserveFormants => ("Preserve formants", "포먼트 보존"),
        C::ThroatPercent => ("Throat length", "성도 길이"),
        C::NaturalVibrato => ("Natural vibrato", "부른 비브라토"),
        C::IgnoreVibrato => ("Ignore vibrato", "진동 무시"),
        C::VibratoShape => ("Vibrato shape", "비브라토 파형"),
        C::VibratoRateTenthsHz => ("Vibrato rate", "비브라토 속도"),
        C::VibratoDelayMs => ("Vibrato delay", "비브라토 시작 지연"),
        C::VibratoOnsetMs => ("Vibrato onset", "비브라토 도달 시간"),
        C::VibratoVariation => ("Vibrato variation", "비브라토 변화량"),
        C::VibratoPitchCents => ("Vibrato pitch depth", "비브라토 음정 깊이"),
        C::VibratoAmplitudePercent => ("Vibrato amplitude depth", "비브라토 진폭 깊이"),
        C::VibratoFormantPercent => ("Vibrato formant depth", "비브라토 포먼트 깊이"),
        C::Root => ("Key root", "키 근음"),
        C::Scale => ("Scale", "음계"),
        note => {
            let name = ROOTS[note as usize - C::Note0 as usize];
            return format!("{} {name}", Message::new("Note", "음").text(cx));
        }
    };
    Message::new(en, ko).text(cx).to_string()
}

/// What each value of a binding stands for, in the binding's order.
fn value_labels(control: PitchControl, cx: &App) -> Vec<SharedString> {
    use PitchControl as C;
    let translated = |names: &[(&'static str, &'static str)]| -> Vec<SharedString> {
        names
            .iter()
            .map(|&(en, ko)| SharedString::from(Message::new(en, ko).text(cx).to_string()))
            .collect()
    };
    let ends = |low: &str, high: &str| -> Vec<SharedString> {
        let at = Message::new("Value at", "설정값").text(cx);
        vec![format!("{at} {low}").into(), format!("{at} {high}").into()]
    };
    match control {
        C::Range => translated(&[
            ("Auto", "자동"),
            ("Low", "저음"),
            ("Mid", "중음"),
            ("High", "고음"),
        ]),
        C::VibratoShape => translated(&[
            ("Off", "끄기"),
            ("Sine", "사인"),
            ("Saw", "톱니"),
            ("Square", "사각"),
        ]),
        C::PreserveFormants | C::IgnoreVibrato => translated(&[("Off", "꺼짐"), ("On", "켜짐")]),
        C::Root => ROOTS.iter().map(|&name| name.into()).collect(),
        C::Scale => translated(&[
            ("Major", "장음계"),
            ("Natural minor", "자연단음계"),
            ("Harmonic minor", "화성단음계"),
            ("Melodic minor", "가락단음계"),
            ("Chromatic", "반음계"),
        ]),
        C::Tracking | C::Amount | C::Flex | C::Humanize | C::VibratoVariation => ends("0%", "100%"),
        C::ReferenceTenthsHz => ends("400 Hz", "480 Hz"),
        C::RetuneMs => ends("0 ms", "400 ms"),
        C::ThroatPercent => ends("80%", "125%"),
        C::NaturalVibrato => ends("−100%", "+100%"),
        C::VibratoRateTenthsHz => ends("1 Hz", "12 Hz"),
        C::VibratoDelayMs | C::VibratoOnsetMs => ends("0 ms", "2000 ms"),
        C::VibratoPitchCents => ends("0 cents", "100 cents"),
        C::VibratoAmplitudePercent => ends("0%", "50%"),
        C::VibratoFormantPercent => ends("0%", "20%"),
        _ => translated(&[
            ("Target", "목표"),
            ("Removed", "제외"),
            ("Bypassed", "우회"),
        ]),
    }
}

/// Whether a two-valued role is a continuous setting, whose ends start at the parameter's.
fn continuous(control: PitchControl) -> bool {
    control.value_count() == 2
        && !matches!(
            control,
            PitchControl::PreserveFormants | PitchControl::IgnoreVibrato
        )
}

/// The typed values of the form as a binding, or why they can't be one.
fn form_binding(editor: &Editor, cx: &App) -> Result<PitchBinding, SharedString> {
    let form = &editor.form;
    let found = form.control.zip(
        editor
            .parameters
            .iter()
            .find(|parameter| Some(parameter.address) == form.address),
    );
    let Some((control, parameter)) = found else {
        return Err(PICK_PARAMETER.text(cx).to_string().into());
    };
    if let Some(taken) = editor
        .bindings
        .iter()
        .find(|binding| binding.address() == parameter.address && binding.control() != control)
    {
        let role = role_name(taken.control(), cx);
        return Err(format!("{} {role}", PARAMETER_TAKEN.text(cx)).into());
    }
    let labels = value_labels(control, cx);
    let mut values: Vec<Option<f64>> = Vec::with_capacity(form.values.len());
    for (input, label) in form.values.iter().zip(labels) {
        let refuse = |why: Message| -> Result<PitchBinding, SharedString> {
            Err(format!("{label}: {}", why.text(cx)).into())
        };
        let typed = input.read(cx).value();
        let typed = typed.trim();
        if typed.is_empty() {
            if control != PitchControl::Scale {
                return refuse(VALUE_MISSING);
            }
            values.push(None);
            continue;
        }
        let Some(value) = typed.parse::<f64>().ok().filter(|value| value.is_finite()) else {
            return refuse(VALUE_INVALID);
        };
        if !(parameter.minimum..=parameter.maximum).contains(&value) {
            return refuse(VALUE_OUTSIDE);
        }
        if parameter.step.is_some_and(|step| {
            let steps = (value - parameter.minimum) / step;
            (steps - steps.round()).abs() > 1e-6
        }) {
            return refuse(VALUE_OFF_STEP);
        }
        if values.contains(&Some(value)) {
            return refuse(VALUE_REPEATED);
        }
        values.push(Some(value));
    }
    PitchBinding::new(
        control,
        parameter.address,
        parameter.minimum,
        parameter.maximum,
        parameter.step,
        values,
    )
    .map_err(|_| BINDING_REFUSED.text(cx).to_string().into())
}

/// Puts the form's binding in the draft.
fn add_form(editor: &mut Editor, cx: &App) -> Result<(), SharedString> {
    let binding = form_binding(editor, cx)?;
    match editor
        .bindings
        .iter_mut()
        .find(|found| found.control() == binding.control())
    {
        Some(found) => *found = binding,
        None => editor.bindings.push(binding),
    }
    Ok(())
}

impl FoilApp {
    fn live_panic_latched(&self) -> bool {
        self.audio
            .as_ref()
            .is_some_and(|audio| audio.status.panic_latched)
    }

    /// The panel song's external engine, as a query or draft would be made for it now.
    fn pitch_mapping_origin(&self) -> Option<Origin> {
        let set = self.live.set()?;
        let song = self.live_rack_song()?;
        let slot = song.preset().pitch().slot()?;
        let insert = song
            .preset()
            .inserts()
            .iter()
            .find(|insert| insert.id == slot)?;
        Some(Origin {
            serial: self.live.rack.pitch.mapping.serial,
            document: self.live.generation,
            set: set.id(),
            revision: set.revision(),
            song: song.id(),
            slot,
            plugin: insert.plugin.clone(),
            format: self.live_rate_quantum(),
        })
    }

    fn pitch_mapping_current(&self, origin: &Origin) -> bool {
        let Some((set, song)) = self.live.set().zip(self.live_rack_song()) else {
            return false;
        };
        self.live.generation == origin.document
            && set.id() == origin.set
            && set.revision() == origin.revision
            && song.id() == origin.song
            && song.preset().pitch().slot() == Some(origin.slot)
            && song
                .preset()
                .inserts()
                .iter()
                .any(|insert| insert.id == origin.slot && insert.plugin == origin.plugin)
            && self.live.rack.approved.contains(origin.plugin.key())
            && !self.live.rack.excluded.contains(&origin.slot)
            && self.live_rate_quantum() == origin.format
            && !self.live_panic_latched()
    }

    /// A plug-in may be loaded and the engine changed.
    fn pitch_mapping_allowed(&self) -> bool {
        self.pitch_structure_editable() && !self.live_panic_latched()
    }

    fn open_pitch_mapping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.rack.pitch.mapping.active() || !self.pitch_mapping_allowed() {
            return;
        }
        self.live.rack.pitch.mapping.serial += 1;
        let Some(origin) = self.pitch_mapping_origin() else {
            return;
        };
        // Reading loads the plug-in, which the user has to allow first.
        if !self.pitch_mapping_current(&origin) {
            return;
        }
        self.live.rack.return_focus = window.focused(cx);
        let cancel = Cancellation::default();
        #[cfg(test)]
        let answer = self.live.rack.pitch.mapping.answer.take();
        let query = cx.background_spawn({
            let cancel = cancel.clone();
            let plugin = origin.plugin.clone();
            let (rate_hz, quantum) = origin.format;
            async move {
                #[cfg(test)]
                if let Some(answer) = answer {
                    return answer.recv().await.map_err(|_| LiveAudioError::Cancelled);
                }
                pitch_parameters(&plugin, ChainConfig::new(rate_hz, quantum, false), &cancel)
            }
        });
        let serial = origin.serial;
        let task = cx.spawn_in(window, async move |app, cx| {
            let result = query.await;
            app.update_in(cx, |app, window, cx| {
                let Some(session) = app
                    .live
                    .rack
                    .pitch
                    .mapping
                    .session
                    .take_if(|session| session.origin.serial == serial)
                else {
                    return;
                };
                // The session is taken first, so its own query does not count as busy.
                if !app.pitch_mapping_current(&session.origin) || !app.pitch_mapping_allowed() {
                    app.live_notice(STALE.text(cx), cx);
                    return;
                }
                match result {
                    Ok(parameters) => {
                        app.edit_pitch_mapping(session.origin, parameters, window, cx)
                    }
                    Err(LiveAudioError::Cancelled) => {}
                    Err(error) => app.live_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        });
        self.live.rack.pitch.mapping.session = Some(Session {
            origin,
            stage: Stage::Query {
                _request: Query {
                    cancel,
                    _task: task,
                },
            },
        });
        cx.notify();
    }

    fn edit_pitch_mapping(
        &mut self,
        origin: Origin,
        parameters: Vec<ParameterInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(PitchEngine::External { bindings, .. }) =
            self.live_rack_song().map(|song| song.preset().pitch())
        else {
            return;
        };
        let bindings = bindings.to_vec();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(FILTER.text(cx)));
        let filtering = cx.subscribe_in(&filter, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.live.rack.pitch.mapping.session = Some(Session {
            origin,
            stage: Stage::Edit(Box::new(Editor {
                parameters,
                bindings,
                filter,
                form: Form::default(),
                error: None,
                _filtering: filtering,
            })),
        });
        cx.notify();
    }

    /// Control the timing of the host reply without loading a plug-in in the UI test process.
    #[cfg(test)]
    pub(crate) fn stage_live_pitch_parameters(
        &mut self,
        answer: async_channel::Receiver<Vec<ParameterInfo>>,
    ) {
        let origin = self
            .pitch_mapping_origin()
            .expect("the panel song has an external pitch engine");
        self.live.rack.approve(origin.plugin.key());
        self.live.rack.pitch.mapping.answer = Some(answer);
    }

    fn pitch_mapping_editor(&mut self) -> Option<&mut Editor> {
        match &mut self.live.rack.pitch.mapping.session.as_mut()?.stage {
            Stage::Edit(editor) => Some(editor),
            Stage::Query { .. } => None,
        }
    }

    fn close_pitch_mapping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.rack.pitch.mapping.cancel() {
            self.restore_live_rack_focus(window, cx);
            cx.notify();
        }
    }

    /// Starts the form of a role from what the draft holds for it.
    fn choose_pitch_role(
        &mut self,
        control: PitchControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        let bound = editor
            .bindings
            .iter()
            .find(|binding| binding.control() == control);
        let values = (0..control.value_count())
            .map(|index| {
                let value = bound.and_then(|binding| binding.values()[index]);
                let text = value.map(|value| value.to_string()).unwrap_or_default();
                cx.new(|cx| InputState::new(window, cx).default_value(text))
            })
            .collect();
        editor.form = Form {
            control: Some(control),
            address: bound.map(PitchBinding::address),
            values,
        };
        editor.error = None;
        cx.notify();
    }

    fn choose_pitch_parameter(
        &mut self,
        address: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        let Some(control) = editor.form.control else {
            return;
        };
        if editor.form.address == Some(address) {
            return;
        }
        let Some((minimum, maximum)) = editor
            .parameters
            .iter()
            .find(|parameter| parameter.address == address)
            .map(|parameter| (parameter.minimum, parameter.maximum))
        else {
            return;
        };
        let bound = editor
            .bindings
            .iter()
            .find(|binding| binding.control() == control && binding.address() == address);
        for (index, input) in editor.form.values.iter().enumerate() {
            let value = match bound {
                Some(binding) => binding.values()[index],
                None => continuous(control).then_some(if index == 0 { minimum } else { maximum }),
            };
            let text = value.map(|value| value.to_string()).unwrap_or_default();
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        editor.form.address = Some(address);
        editor.error = None;
        cx.notify();
    }

    fn add_pitch_binding(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        editor.error = add_form(editor, cx).err();
        cx.notify();
    }

    fn remove_pitch_binding(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        let control = editor.form.control;
        editor
            .bindings
            .retain(|binding| Some(binding.control()) != control);
        // Applying must not add the removed binding back from the form.
        editor.form.address = None;
        editor.error = None;
        cx.notify();
    }

    fn reset_pitch_bindings(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        editor.bindings.clear();
        editor.form.address = None;
        editor.error = None;
        cx.notify();
    }

    /// Why the draft as a whole can't be the panel song's engine.
    fn pitch_engine_problem(&self, engine: &PitchEngine, cx: &App) -> Option<SharedString> {
        let PitchEngine::External { bindings, .. } = engine else {
            return None;
        };
        let has = |control| bindings.iter().any(|binding| binding.control() == control);
        let key = has(PitchControl::Root);
        if key != has(PitchControl::Scale) {
            return Some(KEY_PAIR.text(cx).to_string().into());
        }
        if !key
            && PitchControl::ALL[PitchControl::Note0 as usize..]
                .iter()
                .any(|&note| has(note))
        {
            return Some(NOTES_NEED_KEY.text(cx).to_string().into());
        }
        let song = self.live_rack_song()?;
        // The scene in use may hold unsaved settings the saved ones don't.
        let refused = self
            .live_rack_scene_ref()
            .into_iter()
            .chain(song.preset().scenes())
            .find(|scene| engine.validate_scene(scene).is_err())?;
        Some(format!("{}: {}", SCENE_REFUSED.text(cx), refused.name).into())
    }

    fn apply_pitch_mapping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.live.rack.pitch.mapping.session.as_ref() else {
            return;
        };
        if !self.pitch_mapping_current(&session.origin) {
            self.close_pitch_mapping(window, cx);
            self.live_notice(STALE.text(cx), cx);
            return;
        }
        if !self.pitch_mapping_allowed() {
            self.live_notice(NEEDS_STOP.text(cx), cx);
            return;
        }
        let slot = session.origin.slot;
        let Some(editor) = self.pitch_mapping_editor() else {
            return;
        };
        // What is filled in but not added yet is part of what the user applies.
        if editor.form.address.is_some()
            && let Err(error) = add_form(editor, cx)
        {
            editor.error = Some(error);
            cx.notify();
            return;
        }
        let engine = PitchEngine::External {
            slot,
            bindings: Arc::from(editor.bindings.as_slice()),
        };
        if self
            .live_rack_song()
            .is_some_and(|song| *song.preset().pitch() == engine)
        {
            self.close_pitch_mapping(window, cx);
            return;
        }
        let problem = self.pitch_engine_problem(&engine, cx);
        let refused = problem.is_some();
        if let Some(editor) = self.pitch_mapping_editor() {
            editor.error = problem;
        }
        // The draft stays until the change is in the document.
        if !refused {
            self.apply_pitch_engine(engine, window, cx);
        }
        cx.notify();
    }

    /// Returns a song to its plug-in window's settings, also when the plug-in can't be read.
    fn use_original_pitch_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pitch_structure_editable() {
            return;
        }
        let Some(slot) = self
            .live_rack_song()
            .and_then(|song| song.preset().pitch().slot())
        else {
            return;
        };
        let engine = PitchEngine::External {
            slot,
            bindings: Arc::default(),
        };
        match self.pitch_engine_problem(&engine, cx) {
            Some(problem) => self.live_notice(problem, cx),
            None => self.apply_pitch_engine(engine, window, cx),
        }
    }

    pub(super) fn render_pitch_mapping(
        &mut self,
        song: &LiveSong,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self
            .live
            .rack
            .pitch
            .mapping
            .session
            .as_ref()
            .is_some_and(|session| !self.pitch_mapping_current(&session.origin))
        {
            self.live.rack.pitch.mapping.cancel();
            self.live_notice(STALE.text(cx), cx);
        }
        let PitchEngine::External { slot, bindings } = song.preset().pitch() else {
            return column();
        };
        let cancel = element(
            "live-pitch-map-cancel",
            copy::CANCEL.text(cx),
            false,
            true,
            cx,
            FoilApp::close_pitch_mapping,
        );
        match self
            .live
            .rack
            .pitch
            .mapping
            .session
            .as_ref()
            .map(|session| &session.stage)
        {
            Some(Stage::Query { .. }) => {
                return column()
                    .child(caption(QUERYING.text(cx), cx))
                    .child(row().child(cancel));
            }
            Some(Stage::Edit(_)) => return self.render_pitch_mapping_editor(cancel, cx),
            None => {}
        }
        let slot = *slot;
        let approved = !self.live.rack.excluded.contains(&slot)
            && song.preset().inserts().iter().any(|insert| {
                insert.id == slot && self.live.rack.approved.contains(insert.plugin.key())
            });
        let allowed = self.pitch_mapping_allowed();
        let editable = self.pitch_structure_editable();
        let bound = !bindings.is_empty();
        column()
            .when(!approved, |panel| {
                panel.child(caption(NEEDS_APPROVAL.text(cx), cx))
            })
            .when(approved && !allowed, |panel| {
                panel.child(caption(NEEDS_STOP.text(cx), cx))
            })
            .child(
                row()
                    .flex_wrap()
                    .child(element(
                        "live-pitch-map",
                        OPEN.text(cx),
                        false,
                        approved && allowed,
                        cx,
                        FoilApp::open_pitch_mapping,
                    ))
                    .when(bound, |actions| {
                        actions.child(element(
                            "live-pitch-map-original",
                            USE_ORIGINAL.text(cx),
                            false,
                            editable,
                            cx,
                            FoilApp::use_original_pitch_settings,
                        ))
                    }),
            )
    }

    fn render_pitch_mapping_editor(&mut self, cancel: AnyElement, cx: &mut Context<Self>) -> Div {
        let allowed = self.pitch_mapping_allowed();
        let Some(Session {
            stage: Stage::Edit(editor),
            ..
        }) = self.live.rack.pitch.mapping.session.as_ref()
        else {
            return column();
        };
        let control = editor.form.control;
        let address = editor.form.address;
        let bound_role = |control| {
            editor
                .bindings
                .iter()
                .any(|binding| binding.control() == control)
        };
        let role_bound = control.is_some_and(bound_role);
        let roles = PitchControl::ALL
            .into_iter()
            .map(|role| {
                let mut name = role_name(role, cx);
                if bound_role(role) {
                    name = format!("{name} · {}", CONNECTED.text(cx));
                }
                (name, control == Some(role), Some(role))
            })
            .collect();
        let role_label = control.map_or_else(
            || CHOOSE_ROLE.text(cx).to_string(),
            |control| role_name(control, cx),
        );
        let drafted = format!("{}: {}", DRAFTED.text(cx), editor.bindings.len());
        let mut panel = column()
            .child(caption(ROLE.text(cx), cx))
            .child(row().child(crate::output::choice_button(
                crate::arrange::button("live-pitch-map-role", role_label.clone()),
                format!("{}: {role_label}", ROLE.text(cx)),
                roles,
                false,
                FoilApp::choose_pitch_role,
                cx,
            )));
        if editor.parameters.is_empty() {
            panel = panel.child(caption(NO_PARAMETERS.text(cx), cx));
        }
        let error = editor.error.clone();
        if let Some(control) = control {
            let filter = editor.filter.clone();
            let wanted = filter.read(cx).value().trim().to_lowercase();
            let rows: Vec<(u64, SharedString, bool)> = editor
                .parameters
                .iter()
                .filter(|parameter| {
                    wanted.is_empty()
                        || parameter.name.to_lowercase().contains(&wanted)
                        || parameter.group.to_lowercase().contains(&wanted)
                        || parameter.unit.to_lowercase().contains(&wanted)
                        || parameter.address.to_string().contains(&wanted)
                })
                .map(|parameter| {
                    let mut label = parameter.name.clone();
                    for part in [&parameter.group, &parameter.unit] {
                        if !part.is_empty() {
                            label = format!("{label} · {part}");
                        }
                    }
                    label = format!("{label} · #{}", parameter.address);
                    let taken = editor.bindings.iter().find(|binding| {
                        binding.address() == parameter.address && binding.control() != control
                    });
                    if let Some(taken) = taken {
                        label = format!("{label} → {}", role_name(taken.control(), cx));
                    }
                    (parameter.address, label.into(), taken.is_none())
                })
                .collect();
            let detail = editor
                .parameters
                .iter()
                .find(|parameter| Some(parameter.address) == address)
                .map(|parameter| {
                    let value = parameter
                        .value
                        .map(|value| value.to_string())
                        .unwrap_or_default();
                    let step = parameter.step.map_or_else(
                        || CONTINUOUS.text(cx).to_string(),
                        |step| format!("{} {step}", STEP.text(cx)),
                    );
                    format!(
                        "{} · {} {value} {} · {} {}…{} · {step}",
                        parameter.name,
                        CURRENT.text(cx),
                        parameter.unit,
                        RANGE.text(cx),
                        parameter.minimum,
                        parameter.maximum,
                    )
                });
            let inputs = editor.form.values.clone();
            let no_match = rows.is_empty() && !editor.parameters.is_empty();
            let mut list = crate::arrange::column()
                .id("live-pitch-map-params")
                .max_h_48()
                .overflow_y_scroll();
            for (row_address, label, free) in rows {
                list = list.child(element(
                    ("live-pitch-map-param", row_address),
                    label,
                    address == Some(row_address),
                    free,
                    cx,
                    move |app, window, cx| app.choose_pitch_parameter(row_address, window, cx),
                ));
            }
            panel = panel
                .child(crate::arrange::text_input(&filter, cx).aria_label(FILTER.text(cx)))
                .when(no_match, |panel| {
                    panel.child(caption(NO_MATCH.text(cx), cx))
                })
                .child(list);
            if let Some(detail) = detail {
                panel = panel.child(caption(detail, cx));
                if control == PitchControl::Scale {
                    panel = panel.child(caption(UNSUPPORTED_SCALE.text(cx), cx));
                }
                for (index, (input, label)) in
                    inputs.iter().zip(value_labels(control, cx)).enumerate()
                {
                    panel = panel.child(
                        row().child(caption(label.clone(), cx).flex_1()).child(
                            div()
                                .id(("live-pitch-map-value", index))
                                .test_support()
                                .w_24()
                                .child(crate::arrange::text_input(input, cx).aria_label(label)),
                        ),
                    );
                }
            }
        }
        panel
            .children(error.map(|error| caption(error, cx)))
            .child(
                row()
                    .flex_wrap()
                    .child(element(
                        "live-pitch-map-set",
                        SET.text(cx),
                        false,
                        address.is_some(),
                        cx,
                        |app, _, cx| app.add_pitch_binding(cx),
                    ))
                    .child(element(
                        "live-pitch-map-unset",
                        UNSET.text(cx),
                        false,
                        role_bound,
                        cx,
                        |app, _, cx| app.remove_pitch_binding(cx),
                    ))
                    .child(element(
                        "live-pitch-map-reset",
                        RESET.text(cx),
                        false,
                        true,
                        cx,
                        |app, _, cx| app.reset_pitch_bindings(cx),
                    )),
            )
            .child(caption(drafted, cx))
            .when(!allowed, |panel| {
                panel.child(caption(NEEDS_STOP.text(cx), cx))
            })
            .child(
                row()
                    .flex_wrap()
                    .child(element(
                        "live-pitch-map-apply",
                        APPLY.text(cx),
                        false,
                        allowed,
                        cx,
                        FoilApp::apply_pitch_mapping,
                    ))
                    .child(cancel),
            )
    }
}
