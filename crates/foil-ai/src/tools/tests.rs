use serde_json::json;

use super::*;

fn call(name: ToolName, args: Value) -> NativeCall {
    raw_call(name, &args.to_string())
}

fn raw_call(name: ToolName, args: &str) -> NativeCall {
    NativeCall {
        id: String::new(),
        name: name.as_str().into(),
        arguments_json: args.into(),
    }
}

fn reply(mut calls: Vec<NativeCall>) -> Vec<NativeCall> {
    for (index, call) in calls.iter_mut().enumerate() {
        call.id = index.to_string();
    }
    calls
}

fn agent(kind: ReplyKind, calls: Vec<NativeCall>) -> Result<ToolReply, ToolError> {
    let parsed = parse_reply(
        "Plain text".into(),
        &reply(calls),
        Subject::Midi,
        PermissionMode::Agent,
    )?;
    assert_eq!(parsed.kind, kind);
    Ok(parsed)
}

fn note() -> Value {
    json!({"channel":0,"pitch":60,"start_pulse":960,"duration_pulses":480,"velocity":96})
}

fn cc() -> Value {
    json!({"channel":0,"controller":64,"pulse":960,"value":127})
}

fn create(notes: Vec<Value>, cc: Vec<Value>) -> NativeCall {
    call(
        ToolName::CreateInstrumentClip,
        json!({"start_pulse":0,"length_pulses":3840,"notes":notes,"cc":cc}),
    )
}

fn add(track: &str, start_pulse: u64, length_pulses: u64) -> NativeCall {
    call(
        ToolName::AddMidiClip,
        json!({"track_id":track,"start_pulse":start_pulse,"length_pulses":length_pulses,"notes":[],"cc":[]}),
    )
}

fn patch(clip_id: &str) -> Value {
    json!({"clip_id":clip_id,"insert_notes":[],"insert_cc":[],"update_notes":[],"update_cc":[],"delete_ids":[]})
}

fn read(clip_id: &str, start_pulse: u64, end_pulse: u64) -> NativeCall {
    call(
        ToolName::ReadMidi,
        json!({"clip_id":clip_id,"start_pulse":start_pulse,"end_pulse":end_pulse}),
    )
}

#[test]
fn prose_and_embedded_code_remain_display_text() {
    let text = "```json\n{\"name\":\"create_instrument_clip\"}\n```";
    let result = parse_reply(text.into(), &[], Subject::Midi, PermissionMode::Agent).unwrap();
    assert_eq!(result.kind, ReplyKind::Answer);
    assert_eq!(result.text, text);
    assert!(result.calls.is_empty());
    assert_eq!(
        parse_reply(" \n".into(), &[], Subject::Midi, PermissionMode::Ask),
        Err(ToolError::InvalidReply)
    );
}

#[test]
fn all_read_modes_get_typed_calls() {
    let raw = reply(vec![
        call(ToolName::SessionSummary, json!({})),
        read("0", 0, 960),
        call(
            ToolName::MeasureRange,
            json!({"start_pulse": 0, "end_pulse": 960}),
        ),
    ]);
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
        PermissionMode::Agent,
    ] {
        let parsed = parse_reply(String::new(), &raw, Subject::Midi, mode).unwrap();
        assert_eq!(
            parsed.calls,
            [
                ToolCall::SessionSummary,
                ToolCall::ReadMidi(ReadMidi {
                    clip_id: ToolId(0),
                    start_pulse: 0,
                    end_pulse: 960
                }),
                ToolCall::MeasureRange(MeasureRange {
                    start_pulse: 0,
                    end_pulse: 960
                }),
            ]
        );
    }
}

#[test]
fn only_agent_accepts_write_batches_and_absolute_events() {
    let mut args = patch("4");
    let mut changed = note();
    changed["id"] = json!("7");
    args["update_notes"] = json!([changed]);
    let mut changed = cc();
    changed["id"] = json!("9");
    args["update_cc"] = json!([changed]);
    args["delete_ids"] = json!(["8"]);
    let raw = reply(vec![
        create(vec![note()], vec![cc()]),
        add("0", 3840, 960),
        call(ToolName::EditMidi, args),
    ]);
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
    ] {
        assert_eq!(
            parse_reply(String::new(), &raw, Subject::Midi, mode),
            Err(ToolError::PermissionDenied(ToolName::CreateInstrumentClip))
        );
    }
    let result = parse_reply(String::new(), &raw, Subject::Midi, PermissionMode::Agent).unwrap();
    let [
        ToolCall::CreateInstrumentClip(created),
        ToolCall::AddMidiClip(added),
        ToolCall::EditMidi(edited),
    ] = result.calls.as_slice()
    else {
        panic!("wrong proposal calls: {:?}", result.calls);
    };
    assert_eq!(created.notes[0].start_pulse, 960);
    assert_eq!(created.cc[0].pulse, 960);
    assert_eq!(added.track_id, ToolId(0));
    assert_eq!(added.start_pulse, 3840);
    assert_eq!(edited.update_notes[0].id, ToolId(7));
    assert_eq!(edited.update_notes[0].note(), created.notes[0]);
    assert_eq!(edited.update_cc[0].id, ToolId(9));
    assert_eq!(edited.update_cc[0].cc(), created.cc[0]);
    assert_eq!(edited.delete_ids, [ToolId(8)]);
}

#[test]
fn each_subject_has_its_own_tools() {
    let offered = |subject, mode| {
        tool_specs(subject, mode)
            .into_iter()
            .map(|spec| spec.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        offered(Subject::Mix, PermissionMode::Ask),
        ["read_mixer", "analyze_mix", "ask_clarification"]
    );
    assert_eq!(
        offered(Subject::Midi, PermissionMode::Ask),
        [
            "session_summary",
            "read_midi",
            "measure_range",
            "ask_clarification"
        ]
    );

    let mixer = call(ToolName::ReadMixer, json!({}));
    let analyze = |start: u64, end: u64| {
        call(
            ToolName::AnalyzeMix,
            json!({"start_pulse":start,"end_pulse":end}),
        )
    };
    let parse =
        |subject, calls| parse_reply(String::new(), &reply(calls), subject, PermissionMode::Agent);
    for (subject, call, name) in [
        (Subject::Mix, read("4", 0, 960), ToolName::ReadMidi),
        (
            Subject::Mix,
            call(ToolName::EditMidi, patch("4")),
            ToolName::EditMidi,
        ),
        (Subject::Midi, mixer.clone(), ToolName::ReadMixer),
        (Subject::Midi, analyze(0, 960), ToolName::AnalyzeMix),
    ] {
        assert_eq!(
            parse(subject, vec![call]),
            Err(ToolError::PermissionDenied(name))
        );
    }
    let parsed = parse(Subject::Mix, vec![mixer.clone(), analyze(0, 960)]).unwrap();
    assert_eq!(
        parsed.calls,
        [
            ToolCall::ReadMixer,
            ToolCall::AnalyzeMix(AnalyzeMix {
                start_pulse: 0,
                end_pulse: 960
            })
        ]
    );
    for (calls, error) in [
        (vec![mixer.clone(), mixer], ToolError::DuplicateTarget),
        (
            vec![analyze(0, 960), analyze(0, 960)],
            ToolError::DuplicateTarget,
        ),
        (vec![analyze(960, 960)], ToolError::InvalidRange),
    ] {
        assert_eq!(parse(Subject::Mix, calls), Err(error));
    }
}

#[test]
fn only_agent_changes_the_mix_and_each_channel_once() {
    let mix = |mode, calls| parse_reply("Because".into(), &reply(calls), Subject::Mix, mode);
    let gain = |id: &str| call(ToolName::SetGain, json!({"channel_id":id,"gain_db":-2.5}));
    let pan = |pan: i64| call(ToolName::SetPan, json!({"channel_id":"0","pan":pan}));
    let band =
        |band: u8| json!({"band":band,"shape":"low_cut","frequency_hz":80,"gain_db":0,"q":1});
    let equalizer =
        |bands: Vec<Value>| call(ToolName::EditEq, json!({"channel_id":"1","bands":bands}));

    let batch = vec![
        gain("0"),
        gain("1"),
        pan(-20),
        equalizer(vec![band(0), band(0), band(24)]),
    ];
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
    ] {
        assert_eq!(
            mix(mode, batch.clone()),
            Err(ToolError::PermissionDenied(ToolName::SetGain))
        );
    }
    let parsed = mix(PermissionMode::Agent, batch).unwrap();
    assert_eq!(parsed.kind, ReplyKind::Proposal);
    assert_eq!(parsed.text, "Because");
    assert!(matches!(
        &parsed.calls[3],
        ToolCall::EditEq(edit)
            if edit.bands[2] == EqBandInput {
                band: 24,
                shape: EqShape::LowCut,
                frequency_hz: 80.,
                gain_db: 0.,
                q: 1.,
            }
    ));

    let mut unknown = band(0);
    unknown["shape"] = json!("wah");
    let mut extra = band(0);
    extra["slope"] = json!(24);
    for (calls, error) in [
        (vec![gain("0"), gain("00")], ToolError::DuplicateTarget),
        (vec![pan(1), pan(2)], ToolError::DuplicateTarget),
        (
            vec![equalizer(vec![band(1)]), equalizer(vec![band(2)])],
            ToolError::DuplicateTarget,
        ),
        (
            vec![equalizer(vec![band(1), band(1)])],
            ToolError::DuplicateTarget,
        ),
        (vec![equalizer(vec![])], ToolError::InvalidRange),
        (vec![equalizer(vec![band(25)])], ToolError::InvalidRange),
        (vec![equalizer(vec![band(0); 25])], ToolError::InvalidRange),
        (
            vec![pan(200)],
            ToolError::InvalidArguments(ToolName::SetPan),
        ),
        (
            vec![equalizer(vec![unknown])],
            ToolError::InvalidArguments(ToolName::EditEq),
        ),
        (
            vec![equalizer(vec![extra])],
            ToolError::InvalidArguments(ToolName::EditEq),
        ),
        (
            vec![gain("0"), call(ToolName::ReadMixer, json!({}))],
            ToolError::InconsistentKind,
        ),
    ] {
        assert_eq!(mix(PermissionMode::Agent, calls), Err(error));
    }
}

#[test]
fn repeated_or_unexpected_fields_never_become_tools() {
    let mut unknown = raw_call(ToolName::SessionSummary, "{}");
    unknown.name = "exec".into();
    assert_eq!(
        agent(ReplyKind::Read, vec![unknown]),
        Err(ToolError::InvalidReply)
    );
    let empty_id = raw_call(ToolName::SessionSummary, "{}");
    assert_eq!(
        parse_reply(
            String::new(),
            &[empty_id],
            Subject::Midi,
            PermissionMode::Agent
        ),
        Err(ToolError::InvalidReply)
    );
    for raw in ["[]", "null", "{} true", "{", "{\"extra\":true}"] {
        assert_eq!(
            agent(
                ReplyKind::Read,
                vec![raw_call(ToolName::SessionSummary, raw)]
            ),
            Err(ToolError::InvalidArguments(ToolName::SessionSummary)),
            "{raw}"
        );
    }
    for raw in [
        r#"["4",0,960]"#,
        r#"{"clip_id":"4","start_pulse":0}"#,
        r#"{"clip_id":"4","start_pulse":0,"start_pulse":0,"end_pulse":960}"#,
        r#"{"clip_id":"4","start_pulse":0,"end_pulse":960,"extra":0}"#,
    ] {
        assert_eq!(
            agent(ReplyKind::Read, vec![raw_call(ToolName::ReadMidi, raw)]),
            Err(ToolError::InvalidArguments(ToolName::ReadMidi)),
            "{raw}"
        );
    }
    for event in [
        json!([0, 60, 960, 480, 96]),
        json!({"channel":0,"pitch":60,"start_pulse":960,"duration_pulses":480}),
        {
            let mut event = note();
            event["id"] = json!("1");
            event
        },
    ] {
        assert_eq!(
            agent(ReplyKind::Proposal, vec![create(vec![event], vec![])]),
            Err(ToolError::InvalidArguments(ToolName::CreateInstrumentClip))
        );
    }
    let mut incomplete = patch("2");
    incomplete["update_cc"] = json!([{"id":"1","value":10}]);
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![call(ToolName::EditMidi, incomplete)]
        ),
        Err(ToolError::InvalidArguments(ToolName::EditMidi))
    );
}

#[test]
fn groups_of_incompatible_calls_never_share_a_turn() {
    let summary = call(ToolName::SessionSummary, json!({}));
    let create = create(vec![], vec![]);
    let clarification = call(
        ToolName::AskClarification,
        json!({"question":"Which clip?"}),
    );
    let plan = call(ToolName::SubmitPlan, json!({"steps":["First","Second"]}));
    for calls in [
        vec![summary.clone(), create],
        vec![summary.clone(), clarification.clone()],
        vec![plan.clone(), summary],
        vec![clarification.clone(), plan.clone()],
    ] {
        assert_eq!(
            agent(ReplyKind::Read, calls),
            Err(ToolError::InconsistentKind)
        );
    }
    assert_eq!(
        agent(ReplyKind::Clarify, vec![clarification]).unwrap().text,
        "Which clip?"
    );
    assert_eq!(
        agent(ReplyKind::Plan, vec![plan.clone()]).unwrap().text,
        "First\nSecond"
    );
    assert_eq!(
        parse_reply(
            String::new(),
            &reply(vec![plan]),
            Subject::Midi,
            PermissionMode::Ask
        ),
        Err(ToolError::PermissionDenied(ToolName::SubmitPlan)),
    );
    let mut calls = reply(vec![read("4", 0, 100), read("4", 100, 200)]);
    calls[1].id = calls[0].id.clone();
    assert_eq!(
        parse_reply(String::new(), &calls, Subject::Midi, PermissionMode::Ask),
        Err(ToolError::DuplicateTarget)
    );
}

#[test]
fn numbers_and_song_absolute_ranges_are_checked() {
    for (field, value) in [
        ("channel", json!(16)),
        ("pitch", json!(128)),
        ("velocity", json!(0)),
        ("velocity", json!(128)),
        ("duration_pulses", json!(0)),
        ("start_pulse", json!(u64::MAX)),
        ("start_pulse", json!(3600)),
        ("start_pulse", json!(-1)),
        ("pitch", json!(60.5)),
        ("velocity", json!(256)),
    ] {
        let mut event = note();
        event[field] = value;
        assert!(
            agent(ReplyKind::Proposal, vec![create(vec![event], vec![])]).is_err(),
            "{field}"
        );
    }
    for (field, value) in [
        ("channel", 16),
        ("controller", 128),
        ("value", 128),
        ("pulse", 3840),
    ] {
        let mut event = cc();
        event[field] = json!(value);
        assert!(
            agent(ReplyKind::Proposal, vec![create(vec![], vec![event])]).is_err(),
            "{field}"
        );
    }
    let proposal = |notes, cc| agent(ReplyKind::Proposal, vec![create(notes, cc)]);
    assert!(proposal(vec![json!({"channel":15,"pitch":127,"start_pulse":3839,"duration_pulses":1,"velocity":1})], vec![json!({"channel":15,"controller":127,"pulse":3839,"value":0})]).is_ok());
    assert_eq!(
        agent(ReplyKind::Read, vec![read("0", 960, 960)]),
        Err(ToolError::InvalidRange)
    );
    assert_eq!(
        agent(
            ReplyKind::Read,
            vec![call(
                ToolName::MeasureRange,
                json!({"start_pulse":2,"end_pulse":1})
            )]
        ),
        Err(ToolError::InvalidRange)
    );
    assert_eq!(
        agent(ReplyKind::Proposal, vec![add("3", u64::MAX, 1)]),
        Err(ToolError::InvalidRange)
    );
    assert_eq!(
        agent(ReplyKind::Proposal, vec![add("3", 0, 0)]),
        Err(ToolError::InvalidRange)
    );
    let mut args = patch("2");
    args["update_notes"] = json!([{"id":"1","channel":0,"pitch":60,"start_pulse":u64::MAX,"duration_pulses":1,"velocity":96}]);
    assert_eq!(
        agent(ReplyKind::Proposal, vec![call(ToolName::EditMidi, args)]),
        Err(ToolError::InvalidRange)
    );
}

#[test]
fn later_duplicate_targets_invalidate_the_whole_reply() {
    let summary = call(ToolName::SessionSummary, json!({}));
    assert_eq!(
        agent(ReplyKind::Read, vec![summary.clone(), summary]),
        Err(ToolError::DuplicateTarget)
    );
    assert_eq!(
        agent(ReplyKind::Read, vec![read("4", 0, 100), read("04", 0, 100)]),
        Err(ToolError::DuplicateTarget)
    );
    assert!(
        agent(
            ReplyKind::Read,
            vec![read("4", 0, 100), read("4", 100, 200)]
        )
        .is_ok()
    );
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![add("3", 200, 100), add("3", 100, 101)]
        ),
        Err(ToolError::DuplicateTarget)
    );
    assert!(
        agent(
            ReplyKind::Proposal,
            vec![add("3", 200, 100), add("3", 100, 100), add("4", 100, 100)]
        )
        .is_ok()
    );
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![create(vec![], vec![]), create(vec![note()], vec![])]
        ),
        Err(ToolError::DuplicateTarget)
    );
    assert_eq!(
        agent(ReplyKind::Proposal, vec![create(vec![], vec![cc(), cc()])]),
        Err(ToolError::DuplicateTarget)
    );
    assert!(
        agent(
            ReplyKind::Proposal,
            vec![create(vec![note(), note()], vec![])]
        )
        .is_ok()
    );

    let mut one = patch("2");
    one["delete_ids"] = json!(["5"]);
    let mut two = patch("3");
    let mut event = note();
    event["id"] = json!("5");
    two["update_notes"] = json!([event]);
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![
                call(ToolName::EditMidi, one.clone()),
                call(ToolName::EditMidi, two.clone())
            ]
        ),
        Err(ToolError::DuplicateTarget)
    );
    two["clip_id"] = json!("2");
    two["update_notes"][0]["id"] = json!("6");
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![call(ToolName::EditMidi, one), call(ToolName::EditMidi, two)]
        ),
        Err(ToolError::DuplicateTarget)
    );
    let mut args = patch("2");
    let mut change = cc();
    change["id"] = json!("5");
    args["update_cc"] = json!([change]);
    args["insert_cc"] = json!([cc()]);
    assert_eq!(
        agent(ReplyKind::Proposal, vec![call(ToolName::EditMidi, args)]),
        Err(ToolError::DuplicateTarget)
    );
}

#[test]
fn call_and_aggregate_event_limits_are_inclusive() {
    let reads = (0..MAX_CALLS as u64)
        .map(|start| read("0", start, start + 1))
        .collect::<Vec<_>>();
    assert!(agent(ReplyKind::Read, reads.clone()).is_ok());
    let mut excess = reads;
    excess.push(read("1", 0, 1));
    assert_eq!(agent(ReplyKind::Read, excess), Err(ToolError::TooManyCalls));

    let clip = create(vec![note(); MAX_CHANGED_EVENTS - 2], vec![cc()]);
    let mut erase = patch("0");
    erase["delete_ids"] = json!(["1"]);
    assert!(
        agent(
            ReplyKind::Proposal,
            vec![clip.clone(), call(ToolName::EditMidi, erase.clone())]
        )
        .is_ok()
    );
    erase["delete_ids"] = json!(["1", "2"]);
    assert_eq!(
        agent(
            ReplyKind::Proposal,
            vec![clip, call(ToolName::EditMidi, erase)]
        ),
        Err(ToolError::TooManyChangedEvents)
    );
}

#[test]
fn ids_round_trip_without_json_number_precision_loss() {
    for id in [0, 1, (1 << 53) + 1, u64::MAX] {
        let serialized = serde_json::to_string(&ToolId(id)).unwrap();
        assert_eq!(serialized, format!("\"{id}\""));
        let parsed = agent(ReplyKind::Read, vec![read(&id.to_string(), 0, 1)]).unwrap();
        assert!(matches!(&parsed.calls[0], ToolCall::ReadMidi(args) if args.clip_id == ToolId(id)));
    }
    for bad in [
        json!(4),
        json!(""),
        json!("+4"),
        json!("-4"),
        json!(" 4"),
        json!("４"),
        json!("18446744073709551616"),
    ] {
        let args = json!({"clip_id":bad,"start_pulse":0,"end_pulse":1});
        assert_eq!(
            agent(ReplyKind::Read, vec![call(ToolName::ReadMidi, args)]),
            Err(ToolError::InvalidArguments(ToolName::ReadMidi))
        );
    }
    let mut args = patch("0");
    args["delete_ids"] = json!(["0"]);
    assert_eq!(
        agent(ReplyKind::Proposal, vec![call(ToolName::EditMidi, args)]),
        Err(ToolError::InvalidEvent)
    );
}

#[test]
fn generated_tool_schemas_describe_the_strict_wire_objects() {
    fn check(node: &Value) {
        let schema = node.as_object().unwrap();
        for key in schema.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "type" | "properties" | "required" | "additionalProperties" | "items"
                ),
                "{key}"
            );
        }
        match node["type"].as_str().unwrap() {
            "object" => {
                assert_eq!(node["additionalProperties"], false);
                if let Some(props) = node["properties"].as_object() {
                    for (key, child) in props {
                        assert!(node["required"].as_array().unwrap().contains(&json!(key)));
                        check(child);
                    }
                }
            }
            "array" => check(&node["items"]),
            "string" | "integer" | "number" => {}
            other => panic!("unexpected schema type {other}"),
        }
    }
    for spec in tool_specs(Subject::Mix, PermissionMode::Agent) {
        check(&spec.parameters);
    }
    let schemas = tool_specs(Subject::Midi, PermissionMode::Agent);
    for spec in &schemas {
        check(&spec.parameters);
    }
    let edit = schemas
        .iter()
        .find(|spec| spec.name == "edit_midi")
        .unwrap();
    assert_eq!(
        edit.parameters["properties"]["delete_ids"]["items"]["type"],
        "string"
    );
    assert_eq!(
        edit.parameters["properties"]["update_notes"]["items"]["properties"]["velocity"]["type"],
        "integer"
    );
    let ask = tool_specs(Subject::Midi, PermissionMode::Ask);
    assert!(
        ask.iter()
            .all(|spec| spec.name != "edit_midi" && spec.name != "submit_plan")
    );
}
