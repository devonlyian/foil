use std::cell::Cell;

use foil_project::{
    session::Session,
    time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition},
};
use serde_json::{Value, json};

use super::*;
use crate::provider::{Action, AuthMethod, ToolCall as NativeCall};

struct TestClock(Cell<Instant>);

impl TestClock {
    fn advance(&self, time: Duration) {
        self.0.set(self.now() + time);
    }
}

impl Clock for TestClock {
    fn now(&self) -> Instant {
        self.0.get()
    }
}

#[derive(Default)]
struct FakeHost {
    checkpoint: Option<Uuid>,
    read_count: usize,
    proposals: usize,
    title: String,
    media_path: String,
}

impl Host for FakeHost {
    type Proposal = ProjectStamp;

    fn before_agent_saved(&self, scope: &RequestScope) -> bool {
        self.checkpoint == Some(scope.id())
    }

    fn session_summary(&mut self, _scope: &RequestScope) -> Result<SessionSummary, HostError> {
        self.read_count += 1;
        Ok(SessionSummary {
            clips: vec![ClipSummary {
                track_id: ToolId(12),
                clip_id: ToolId(39),
                start_pulse: 720,
                end_pulse: 1920,
            }],
        })
    }

    fn read_midi(
        &mut self,
        _scope: &RequestScope,
        _query: &ReadMidi,
    ) -> Result<MidiReadout, HostError> {
        self.read_count += 1;
        Ok(MidiReadout {
            notes: Vec::new(),
            cc: Vec::new(),
        })
    }

    fn measure_range(
        &mut self,
        _scope: &RequestScope,
        _query: &MeasureRange,
    ) -> Result<RangeMeasurement, HostError> {
        self.read_count += 1;
        Ok(RangeMeasurement {
            frames: 48_000,
            rate_hz: 48_000,
            integrated_lufs: Some(-12.),
            true_peak_dbtp: None,
        })
    }

    fn read_mixer(&mut self, _scope: &RequestScope) -> Result<MixerReadout, HostError> {
        self.read_count += 1;
        Ok(MixerReadout {
            channels: vec![MixerChannel {
                channel_id: ToolId(0),
                name: self.title.clone(),
                kind: ChannelKind::Master,
                output_id: None,
                gain_db: -1.5,
                pan: 0.,
                heard: true,
                automated: Vec::new(),
                sends: Vec::new(),
                effects: Vec::new(),
            }],
        })
    }

    fn analyze_mix(
        &mut self,
        _scope: &RequestScope,
        _query: &AnalyzeMix,
    ) -> Result<MixAnalysis, HostError> {
        self.read_count += 1;
        Ok(MixAnalysis {
            octaves_hz: [0.; 10],
            channels: vec![ChannelReadout {
                channel_id: ToolId(0),
                integrated_lufs: Some(-14.2),
                short_term_max_lufs: None,
                true_peak_dbtp: None,
                crest_db: None,
                correlation: None,
                width_percent: None,
                octaves_db: None,
                masking: None,
            }],
        })
    }

    fn propose(
        &mut self,
        scope: &RequestScope,
        _calls: &[ToolCall],
    ) -> Result<ProjectStamp, HostError> {
        self.proposals += 1;
        Ok(scope.project())
    }
}

#[derive(Default)]
struct FakeProvider(Vec<String>);

fn payload(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| match message {
            ModelMessage::User { text } | ModelMessage::Assistant { text, .. } => text.as_str(),
            ModelMessage::ToolResult { output_json, .. } => output_json.as_str(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
struct Turn {
    text: String,
    calls: Vec<(&'static str, Value)>,
}

impl Turn {
    fn answer(text: &str) -> Self {
        Self {
            text: text.into(),
            calls: Vec::new(),
        }
    }

    fn tools(calls: Vec<(&'static str, Value)>) -> Self {
        Self {
            text: String::new(),
            calls,
        }
    }
}

impl FakeProvider {
    fn reply(&mut self, call: ModelCall, contents: Turn) -> ModelResult {
        self.0.push(payload(&call.request));
        let tool_calls: Vec<_> = contents
            .calls
            .into_iter()
            .enumerate()
            .map(|(index, (name, args))| NativeCall {
                id: format!("call-{}-{index}", call.id.1),
                name: name.into(),
                arguments_json: args.to_string(),
            })
            .collect();
        ModelResult {
            id: call.id,
            result: Ok(ModelReply {
                text: contents.text,
                finish_reason: if tool_calls.is_empty() {
                    FinishReason::Completed
                } else {
                    FinishReason::ToolCalls
                },
                tool_calls,
                replay: None,
                usage: Usage {
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    cost_usd: None,
                },
            }),
        }
    }

    fn failed(&mut self, call: ModelCall) -> ModelResult {
        self.0.push(payload(&call.request));
        ModelResult {
            id: call.id,
            result: Err(ProviderError::new(ProviderId::Ollama, Action::Retry)),
        }
    }
}

struct Fixture {
    ui: Coordinator<ProjectStamp, TestClock>,
    provider: FakeProvider,
    host: FakeHost,
    current: ProjectStamp,
    approval: SendApproval,
    registry: ProviderRegistry,
}

fn configure_provider(provider: ProviderId) -> (ProviderRegistry, ConnectionProfile) {
    let method = match provider {
        ProviderId::Ollama => AuthMethod::Local,
        ProviderId::Codex => AuthMethod::CodexLogin,
        _ => AuthMethod::ApiKey,
    };
    let mut profile =
        ConnectionProfile::new(provider, "My private connection label".into(), method);
    profile.model = Some("test-text-model".into());
    let registry = ProviderRegistry::new(vec![profile.clone()]).unwrap();
    (registry, profile)
}

fn point(pulse: u64, bpm: f64, transition: Transition) -> TempoPoint {
    TempoPoint::new(pulse, TempoRate::from_bpm(bpm).unwrap(), transition)
}

fn map(points: Vec<TempoPoint>, meters: &[(u64, u8, u8)]) -> TempoMap {
    let meters = meters
        .iter()
        .map(|&(bar, numerator, denominator)| {
            MeterChange::new(bar, numerator, denominator).unwrap()
        })
        .collect();
    TempoMap::new(points, meters).unwrap()
}

fn context() -> MusicScope {
    let song = map(vec![point(0, 92., Transition::Hold)], &[(1, 4, 4)]);
    MusicScope {
        tempo_bpm: 92.,
        cursor_pulse: 0,
        meter: [4, 4],
        timing: TimingSummary::new(&song, 0, 30_720),
        range: 0..30_720,
        targets: Targets::Tracks(vec![ToolId(12)]),
        clips: vec![ToolId(39)],
        notes: Vec::new(),
        locked_tracks: Vec::new(),
        locked_clips: Vec::new(),
        locked_events: vec![ToolId(58)],
    }
}

fn mix_context() -> MusicScope {
    MusicScope {
        targets: Targets::Mix,
        clips: Vec::new(),
        locked_events: Vec::new(),
        ..context()
    }
}

impl Fixture {
    fn new(
        mode: PermissionMode,
        provider: ProviderId,
        cost: Option<PublishedCostBounds>,
        usd: Option<f64>,
    ) -> Self {
        let clock = TestClock(Cell::new(Instant::now()));
        let mut ui = Coordinator::with_clock(clock);
        let (registry, profile) = configure_provider(provider);
        let generation = registry.connection_generation(profile.id).unwrap();
        let connection = Connection::new(&profile, generation, cost).unwrap();
        let song = Session::empty();
        let current = ProjectStamp {
            window_generation: 17,
            document_id: song.versions().project_id(),
            origin: song.origin(),
            branch: song.versions().active_branch(),
            revision: song.revision(),
            permissions_generation: 6,
        };
        ui.begin(mode, "A quieter phrase in B-flat".into(), None)
            .unwrap();
        ui.set_scope(
            current,
            context(),
            connection,
            Limits {
                usd,
                ..Limits::default()
            },
        )
        .unwrap();
        let approval = SendApproval {
            request_id: ui.disclosure().unwrap().request_id,
            accept_without_usd_limit: true,
        };
        Self {
            ui,
            provider: FakeProvider::default(),
            current,
            approval,
            registry,
            host: FakeHost {
                title: "Private Track Name".into(),
                media_path: "/private/source.wav".into(),
                ..FakeHost::default()
            },
        }
    }

    fn local(mode: PermissionMode) -> Self {
        Self::new(mode, ProviderId::Ollama, None, None)
    }
    fn send(&mut self) -> ModelCall {
        self.ui
            .send(self.approval, self.current, &self.host)
            .unwrap()
    }

    fn accept(&mut self, call: ModelCall, reply: Turn) -> Result<Option<ModelCall>, Error> {
        assert!(
            self.ui
                .receive(self.provider.reply(call, reply), self.current)?
        );
        self.ui.verify(self.current, &mut self.host)
    }
}

fn reads() -> Turn {
    Turn::tools(vec![("session_summary", json!({}))])
}

fn proposal() -> Turn {
    Turn {
        text: "Quieter phrase".into(),
        calls: vec![(
            "add_midi_clip",
            json!({"track_id":"12","start_pulse":1920,"length_pulses":960,
            "notes":[{"channel":0,"pitch":60,"start_pulse":1920,"duration_pulses":960,"velocity":50}],"cc":[]}),
        )],
    }
}

#[test]
fn tempo_map_review_summary_cuts_curves_and_meters_at_the_range() {
    let curve = Transition::Ramp {
        bend: 100,
        end: None,
    };
    let song = map(
        vec![point(0, 120., curve), point(7680, 60., Transition::Hold)],
        &[(1, 4, 4), (3, 3, 4)],
    );
    // Both ends are inside the curve, and the range starts inside bar 2.
    let value = serde_json::to_value(TimingSummary::new(&song, 4800, 5000)).unwrap();
    assert_eq!(
        value["tempos"],
        json!([{
            "start_pulse": 4800, "end_pulse": 5000, "bpm": song.bpm_at_pulse(4800),
            "transition": "section", "bend": 100, "end_bpm": song.bpm_at_pulse(5000),
        }])
    );
    assert_eq!(
        value["meters"],
        json!([{
            "bar": 2, "start_pulse": 4800, "pulses_into_bar": 960,
            "numerator": 4, "denominator": 4,
        }])
    );
    // A range that holds the whole curve keeps it as a ramp to the next point.
    let value = serde_json::to_value(TimingSummary::new(&song, 0, 7680)).unwrap();
    assert_eq!(value["tempos"][0]["transition"], "ramp");
    assert_eq!(value["tempos"][0]["end_bpm"], json!(60.0));
}

#[test]
fn tempo_map_summary_covers_only_the_range_and_reports_dropped_rows() {
    let ramp = Transition::Ramp { bend: 0, end: None };
    let song = map(
        vec![
            point(0, 120., Transition::Hold),
            point(3840, 90., ramp),
            point(7680, 60., Transition::Hold),
            point(15_360, 200., Transition::Hold),
        ],
        &[(1, 4, 4), (3, 3, 4), (5, 6, 8), (20, 2, 4)],
    );
    // The range starts inside a ramp and a bar; the next changes start at its excluded end.
    let summary = TimingSummary::new(&song, 4800, 7680);
    assert_eq!(
        serde_json::to_value(&summary).unwrap(),
        json!({
            "from_pulse": 4800,
            "through_pulse": 7680,
            "tempos": [{
                "start_pulse": 4800, "end_pulse": 7680, "bpm": 82.5,
                "transition": "ramp", "bend": 0, "end_bpm": 60.0,
            }],
            "meters": [{
                "bar": 2, "start_pulse": 4800, "pulses_into_bar": 960,
                "numerator": 4, "denominator": 4,
            }],
            "truncated": false,
        })
    );
    // The range ends inside the ramp: the next point and its tempo stay private.
    let value = serde_json::to_value(TimingSummary::new(&song, 3840, 5760)).unwrap();
    assert_eq!(
        value["tempos"],
        json!([{
            "start_pulse": 3840, "end_pulse": 5760, "bpm": 90.0,
            "transition": "ramp", "bend": 0, "end_bpm": 75.0,
        }])
    );

    let dense = map(
        (0..200)
            .map(|index| point(index * 960, 120., Transition::Hold))
            .collect(),
        &[(1, 4, 4)],
    );
    let summary = TimingSummary::new(&dense, 0, 200 * 960);
    assert_eq!(summary.tempos.len(), 128);
    assert!(summary.truncated);
    assert!(!TimingSummary::new(&dense, 0, 128 * 960).truncated);
}

#[test]
fn tempo_map_request_sends_the_cursor_meter_and_refuses_timing_beyond_the_range() {
    let song = map(vec![point(0, 92.5, Transition::Hold)], &[(1, 6, 8)]);
    let scope = MusicScope {
        tempo_bpm: 92.5,
        cursor_pulse: 123_457,
        meter: [6, 8],
        timing: TimingSummary::new(&song, 0, 30_720),
        ..context()
    };
    let mut f = Fixture::local(PermissionMode::Ask);
    let (registry, profile) = configure_provider(ProviderId::Ollama);
    let connection = || {
        let generation = registry.connection_generation(profile.id).unwrap();
        Connection::new(&profile, generation, None).unwrap()
    };
    f.ui.begin(PermissionMode::Ask, "What is the meter?".into(), None)
        .unwrap();
    for invalid in [
        MusicScope {
            timing: TimingSummary::new(&song, 0, 30_721),
            ..scope.clone()
        },
        MusicScope {
            tempo_bpm: f64::NAN,
            ..scope.clone()
        },
        MusicScope {
            meter: [4, 3],
            ..scope.clone()
        },
    ] {
        assert!(matches!(
            f.ui.set_scope(f.current, invalid, connection(), Limits::default()),
            Err(Error::InvalidScope)
        ));
    }
    let id =
        f.ui.set_scope(f.current, scope, connection(), Limits::default())
            .unwrap()
            .id();
    f.approval.request_id = id;
    let call = f.send();
    let sent = payload(&call.request);
    let value: Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(value["meter"], json!([6, 8]));
    assert_eq!(value["music"]["tempo_bpm"], json!(92.5));
    assert_eq!(value["music"]["timing"]["meters"][0]["numerator"], 6);
    assert!(!sent.contains("123457"));
}

#[test]
fn coordinator_read_only_modes_reject_writes_before_any_tool_or_further_send() {
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Plan,
        PermissionMode::Review,
    ] {
        let mut f = Fixture::local(mode);
        let call = f.send();
        assert!(matches!(
            f.accept(call, proposal()),
            Err(Error::Tool(ToolError::PermissionDenied(_)))
        ));
        assert_eq!(f.ui.state(), State::Failed);
        assert_eq!(f.provider.0.len(), 1);
        assert_eq!(f.host.proposals + f.host.read_count, 0);
        assert!(f.ui.review().is_none());
    }
}

#[test]
fn coordinator_rejects_a_bad_second_command_before_the_first_executes() {
    let mut f = Fixture::local(PermissionMode::Agent);
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    let mut reply = proposal();
    reply
        .calls
        .push(("edit_midi", json!({"clip_id":"39","path":"/bad"})));
    assert!(matches!(
        f.accept(call, reply),
        Err(Error::Tool(ToolError::InvalidArguments(_)))
    ));
    assert_eq!(f.host.proposals, 0);
    assert_eq!(f.provider.0.len(), 1);
}

#[test]
fn coordinator_enforces_budget_before_each_call() {
    let price = PublishedCostBounds {
        max_input_tokens: 100,
        max_output_tokens: 50,
        max_usd_per_token: 0.01,
    };
    let mut no_first = Fixture::new(
        PermissionMode::Ask,
        ProviderId::OpenAi,
        Some(price),
        Some(1.),
    );
    assert!(matches!(
        no_first
            .ui
            .send(no_first.approval, no_first.current, &no_first.host),
        Err(Error::BudgetExceeded)
    ));
    assert!(no_first.ui.usage().is_none());

    let mut no_second = Fixture::new(
        PermissionMode::Ask,
        ProviderId::OpenAi,
        Some(price),
        Some(2.),
    );
    let call = no_second.send();
    assert!(matches!(
        no_second.accept(call, reads()),
        Err(Error::BudgetExceeded)
    ));
    assert_eq!(no_second.provider.0.len(), 1);
    assert_eq!(no_second.host.read_count, 0);
}

#[test]
fn coordinator_refuses_unknown_cost_with_budget_and_requires_unbounded_confirmation() {
    let mut f = Fixture::new(PermissionMode::Ask, ProviderId::OpenAi, None, Some(5.));
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CostUndetermined)
    ));
    let mut f = Fixture::new(PermissionMode::Ask, ProviderId::Codex, None, None);
    let disclosure = f.ui.disclosure().unwrap();
    assert_eq!(disclosure.charge, Charge::Subscription);
    assert_eq!(disclosure.output_tokens_per_call, None);
    f.approval.accept_without_usd_limit = false;
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::ConfirmationRequired)
    ));
    f.approval.accept_without_usd_limit = true;
    let call = f.send();
    let mut result = f.provider.reply(call, Turn::answer("Okay"));
    result.result.as_mut().unwrap().usage.cost_usd = Some(0.);
    f.ui.receive(result, f.current).unwrap();
    f.ui.verify(f.current, &mut f.host).unwrap();
    assert_eq!(f.ui.usage().unwrap().reported_cost_usd, None);
}

#[test]
fn coordinator_stop_permission_revoke_and_disconnect_ignore_late_replies() {
    for interrupt in ["stop", "permission", "disconnect", "discard", "replacement"] {
        let mut f = Fixture::local(PermissionMode::Agent);
        f.host.checkpoint = Some(f.approval.request_id);
        let call = f.send();
        let cancel = call.cancellation();
        match interrupt {
            "stop" => f.ui.stop(),
            "permission" => f.current.permissions_generation += 1,
            "disconnect" => drop(f.registry),
            "discard" => f.ui.discard(),
            _ => f.current.origin += 1,
        }
        let result = f.provider.reply(call, proposal());
        assert!(!f.ui.receive(result, f.current).unwrap());
        assert!(cancel.is_cancelled());
        assert!(f.ui.review().is_none());
        assert_eq!(f.host.proposals, 0);
    }
}

#[test]
fn coordinator_revision_change_quarantines_the_original_proposal_and_restarts_preview_on_rebase() {
    let mut f = Fixture::local(PermissionMode::Agent);
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    let original = f.current;
    f.current.revision += 1;
    assert!(f.accept(call, proposal()).unwrap().is_none());
    assert_eq!(f.ui.state(), State::NeedsReview);
    let review = f.ui.review().unwrap();
    assert!(review.needs_review());
    assert!(review.preview_cancellation().is_cancelled());
    assert_eq!(*review.proposal(), original);
    f.ui.revalidate_review(f.current, |scope, _proposal| {
        assert_eq!(scope.project(), original);
        Ok(f.current)
    })
    .unwrap();
    assert_eq!(f.ui.state(), State::Review);
    let preview = f.ui.review().unwrap().preview_cancellation();
    assert!(!preview.is_cancelled());
    f.ui.stop();
    assert!(preview.is_cancelled());
    assert_eq!(*f.ui.review().unwrap().proposal(), f.current);
    f.ui.discard();
    assert!(f.ui.review().is_none());
}

#[test]
fn coordinator_run_plan_requires_a_new_disclosure_and_checkpoint() {
    let mut f = Fixture::local(PermissionMode::Plan);
    let first = f.send();
    f.accept(
        first,
        Turn::tools(vec![(
            "submit_plan",
            json!({"steps":["Reduce velocity on the first note."]}),
        )]),
    )
    .unwrap();
    let plan = f.ui.turn().unwrap().clone();
    f.ui.run_plan(plan, "Run that plan".into()).unwrap();
    let profile = f.registry.connections().unwrap().remove(0);
    let generation = f.registry.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None).unwrap();
    let scope =
        f.ui.set_scope(f.current, context(), connection, Limits::default())
            .unwrap();
    let new_request = scope.id();
    assert_ne!(new_request, f.approval.request_id);
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::ConfirmationRequired)
    ));
    f.approval.request_id = new_request;
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CheckpointRequired)
    ));
    f.host.checkpoint = Some(new_request);
    let second = f.send();
    assert!(payload(&second.request).contains("Reduce velocity on the first note."));
    f.accept(second, proposal()).unwrap();
    assert_eq!(f.ui.review().unwrap().scope().id(), new_request);
}

#[test]
fn coordinator_read_reply_cannot_schedule_work_past_a_revision_change() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    f.current.revision += 1;
    assert!(f.accept(first, reads()).unwrap().is_none());
    assert_eq!(f.ui.state(), State::NeedsReview);
    assert_eq!(f.host.read_count, 0);
}

#[test]
fn coordinator_rejects_a_provider_reusing_a_previous_call_id() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    let second = f.accept(first, reads()).unwrap().unwrap();
    let mut result = f.provider.reply(
        second,
        Turn::tools(vec![(
            "measure_range",
            json!({"start_pulse":0,"end_pulse":960}),
        )]),
    );
    result.result.as_mut().unwrap().tool_calls[0].id = "call-1-0".into();
    assert!(matches!(
        f.ui.receive(result, f.current),
        Err(Error::Tool(ToolError::DuplicateTarget))
    ));
    assert_eq!(f.host.read_count, 1);
    assert_eq!(f.ui.state(), State::Failed);
}

#[test]
fn coordinator_only_offers_plain_ask_if_the_model_cannot_call_tools() {
    let mut f = Fixture::local(PermissionMode::Agent);
    let profile = f.registry.connections().unwrap().remove(0);
    let generation = f.registry.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None)
        .unwrap()
        .with_native_tools(Support::Unsupported);
    assert!(matches!(
        f.ui.set_scope(f.current, context(), connection.clone(), Limits::default()),
        Err(Error::ToolsUnsupported)
    ));
    assert!(f.ui.disclosure().is_none());

    f.ui.begin(PermissionMode::Ask, "What is a cadence?".into(), None)
        .unwrap();
    f.approval.request_id =
        f.ui.set_scope(f.current, context(), connection, Limits::default())
            .unwrap()
            .id();
    let call = f.send();
    assert!(call.request.tools.is_empty());
    assert!(
        f.accept(call, Turn::answer("A phrase ending."))
            .unwrap()
            .is_none()
    );
    assert_eq!(f.ui.turn().unwrap().kind(), ReplyKind::Answer);
}

#[test]
fn coordinator_discloses_channel_names_only_for_the_mix_and_reads_it_with_tools() {
    use ContentCategory as Content;

    let mut f = Fixture::local(PermissionMode::Ask);
    let profile = f.registry.connections().unwrap().remove(0);
    let generation = f.registry.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None).unwrap();
    assert!(matches!(
        f.ui.set_scope(
            f.current,
            mix_context(),
            connection.clone().with_native_tools(Support::Unsupported),
            Limits::default()
        ),
        Err(Error::ToolsUnsupported)
    ));
    assert!(f.ui.disclosure().is_none());

    f.approval.request_id =
        f.ui.set_scope(
            f.current,
            mix_context(),
            connection.clone(),
            Limits::default(),
        )
        .unwrap()
        .id();
    assert_eq!(
        f.ui.disclosure().unwrap().categories,
        [
            Content::Request,
            Content::TempoMeterAndRange,
            Content::MixerAndAnalysis
        ]
    );
    let first = f.send();
    let second = f
        .accept(
            first,
            Turn::tools(vec![
                ("read_mixer", json!({})),
                ("analyze_mix", json!({"start_pulse":0,"end_pulse":3840})),
            ]),
        )
        .unwrap()
        .unwrap();
    let results: Vec<Value> = second
        .request
        .messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::ToolResult { output_json, .. } => {
                Some(serde_json::from_str(output_json).unwrap())
            }
            _ => None,
        })
        .collect();
    let [mixer, analysis] = results.as_slice() else {
        panic!("one result for each call: {results:?}");
    };
    assert_eq!(mixer["channels"][0]["name"], "Private Track Name");
    assert_eq!(analysis["end_pulse"], 3840);
    let measured = analysis["channels"][0].as_object().unwrap();
    assert_eq!(measured["integrated_lufs"], -14.2);
    assert_eq!(measured["true_peak_dbtp"], Value::Null);
    f.accept(second, Turn::answer("It is loud enough."))
        .unwrap();

    let turn = f.ui.turn().unwrap().clone();
    f.ui.begin(PermissionMode::Ask, "And now?".into(), Some(turn))
        .unwrap();
    f.ui.set_scope(f.current, mix_context(), connection, Limits::default())
        .unwrap();
    assert_eq!(
        f.ui.disclosure().unwrap().categories,
        [
            Content::Request,
            Content::ContinuedMessages,
            Content::TempoMeterAndRange,
            Content::MixerAndAnalysis
        ]
    );
}

#[tokio::test]
async fn coordinator_expired_dispatch_does_not_contact_provider() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let call = f.send();
    f.ui.job
        .as_ref()
        .unwrap()
        .budget
        .start(Instant::now() - WALL_TIME);
    let reply = call.complete(&f.registry).await;
    assert_eq!(reply.result.unwrap_err().action, Action::TimedOut);
}

#[test]
fn coordinator_caps_model_calls_and_reuses_verified_reads() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let mut call = f.send();
    for _ in 1..MAX_MODEL_CALLS {
        call = f.accept(call, reads()).unwrap().unwrap();
    }
    assert!(matches!(f.accept(call, reads()), Err(Error::CallLimit)));
    assert_eq!(f.provider.0.len(), usize::from(MAX_MODEL_CALLS));
    assert_eq!(f.host.read_count, 1);
}

#[test]
fn coordinator_uses_one_180_second_deadline_across_calls() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    assert!(f.ui.verification_deadline().is_none());
    f.ui.clock.advance(WALL_TIME);
    let budget = f.ui.job.as_ref().unwrap().budget.clone();
    budget.start(f.ui.clock.now());
    f.ui.clock.advance(Duration::from_secs(179));
    let second = f.accept(first, reads()).unwrap().unwrap();
    budget.start(f.ui.clock.now());
    assert_eq!(
        f.ui.verification_deadline(),
        Some(f.ui.clock.now() + Duration::from_secs(1))
    );
    f.ui.clock.advance(Duration::from_secs(1));
    let result = f.accept(second, reads());
    let Err(Error::Provider(error)) = result else {
        panic!("expected the request wall budget")
    };
    assert_eq!(error.action, Action::TimedOut);
    assert_eq!(
        error.detail().unwrap().to_string(),
        "Assistant wall budget · 180.0 s elapsed"
    );
    let retry = f.ui.retry(f.approval, f.current, &f.host);
    assert!(matches!(retry, Err(Error::Provider(error)) if error.action == Action::TimedOut));
    assert_eq!(f.provider.0.len(), 2);
}

#[test]
fn coordinator_preserves_an_idle_timeout_received_after_the_wall_budget() {
    use crate::provider::TimeoutLimit;
    let mut f = Fixture::local(PermissionMode::Ask);
    let call = f.send();
    f.ui.job.as_ref().unwrap().budget.start(f.ui.clock.now());
    f.ui.clock.advance(WALL_TIME);
    let result = ModelResult {
        id: call.id,
        result: Err(ProviderError::timeout(
            ProviderId::Codex,
            TimeoutLimit::StreamIdle,
            Duration::from_secs(60),
            Some("response.in_progress"),
        )),
    };
    let error = f.ui.receive(result, f.current).unwrap_err();
    let Error::Provider(error) = error else {
        panic!("expected the provider timeout")
    };
    assert_eq!(
        error.detail().unwrap().to_string(),
        "SSE idle timeout · 60.0 s elapsed · last SSE event: response.in_progress",
    );
}

#[test]
fn coordinator_requires_the_request_checkpoint_before_agent_execution() {
    let mut f = Fixture::local(PermissionMode::Agent);
    assert!(matches!(
        f.ui.send(f.approval, f.current, &f.host),
        Err(Error::CheckpointRequired)
    ));
    assert!(f.ui.usage().is_none());
    f.host.checkpoint = Some(f.approval.request_id);
    let call = f.send();
    f.host.checkpoint = None;
    assert!(matches!(
        f.accept(call, proposal()),
        Err(Error::CheckpointRequired)
    ));
    assert_eq!(f.host.proposals, 0);
}

#[test]
fn coordinator_sends_only_the_user_request_scoped_numbers_and_verified_results() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    let mut reply = reads();
    reply.text = "unverified model text that must not be echoed".into();
    let second = f.accept(first, reply).unwrap().unwrap();
    let [
        ModelMessage::User { .. },
        ModelMessage::Assistant {
            text, tool_calls, ..
        },
        ModelMessage::ToolResult {
            call_id,
            output_json,
        },
    ] = second.request.messages.as_slice()
    else {
        panic!("expected the native history and one corresponding result");
    };
    assert!(text.is_empty());
    assert_eq!(call_id, &tool_calls[0].id);
    assert_eq!(
        serde_json::from_str::<Value>(output_json).unwrap()["clips"][0]["clip_id"],
        "39"
    );
    f.accept(second, Turn::answer("There is one clip."))
        .unwrap();
    assert!(f.provider.0[0].contains("A quieter phrase in B-flat"));
    assert!(f.provider.0[1].contains("\"track_id\":\"12\",\"clip_id\":\"39\""));
    for payload in &f.provider.0 {
        for forbidden in [
            &f.host.title,
            &f.host.media_path,
            &f.current.document_id.to_string(),
            "My private connection label",
            "unverified model text",
        ] {
            assert!(
                !payload.contains(forbidden),
                "unexpected context: {forbidden}"
            );
        }
    }
    let turn = f.ui.turn().unwrap().clone();
    f.ui.begin(PermissionMode::Ask, "What comes next?".into(), Some(turn))
        .unwrap();
    let (other, profile) = configure_provider(ProviderId::Ollama);
    let generation = other.connection_generation(profile.id).unwrap();
    let connection = Connection::new(&profile, generation, None).unwrap();
    assert!(matches!(
        f.ui.set_scope(f.current, context(), connection, Limits::default()),
        Err(Error::InvalidContinuation)
    ));
    assert!(f.ui.disclosure().is_none());
}

#[test]
fn coordinator_explicit_retry_never_reexecutes_a_completed_read_or_accepts_old_replies() {
    let mut f = Fixture::local(PermissionMode::Ask);
    let first = f.send();
    let second = f.accept(first, reads()).unwrap().unwrap();
    let old = second.id;
    let failure = f.provider.failed(second);
    assert!(matches!(
        f.ui.receive(failure, f.current),
        Err(Error::Provider(_))
    ));
    let third = f.ui.retry(f.approval, f.current, &f.host).unwrap();
    assert!(payload(&third.request).contains("\"clip_id\":\"39\""));
    let late = ModelResult {
        id: old,
        result: Err(ProviderError::new(ProviderId::Ollama, Action::Retry)),
    };
    assert!(!f.ui.receive(late, f.current).unwrap());
    let fourth = f.accept(third, reads()).unwrap().unwrap();
    f.accept(fourth, Turn::answer("Done")).unwrap();
    assert_eq!(f.ui.turn().unwrap().request_id(), f.approval.request_id);
    assert_eq!(f.host.read_count, 1);
}
