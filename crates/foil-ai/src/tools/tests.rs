use super::*;

fn call(name: ToolName, args: Value) -> Value {
    raw_call(name, &args.to_string())
}

fn raw_call(name: ToolName, args: &str) -> Value {
    json!({"name": name, "arguments_json": args})
}

fn reply(kind: ReplyKind, calls: Vec<Value>) -> String {
    json!({"kind": kind, "text": "Plain text", "calls": calls}).to_string()
}

fn agent(kind: ReplyKind, calls: Vec<Value>) -> Result<ToolReply, ToolError> {
    parse_reply(&reply(kind, calls), PermissionMode::Agent)
}

fn note() -> Value {
    json!({"channel":0,"pitch":60,"start_pulse":960,"duration_pulses":480,"velocity":96})
}

fn cc() -> Value {
    json!({"channel":0,"controller":64,"pulse":960,"value":127})
}

fn create(notes: Vec<Value>, cc: Vec<Value>) -> Value {
    call(
        ToolName::CreateInstrumentClip,
        json!({"start_pulse":0,"length_pulses":3840,"notes":notes,"cc":cc}),
    )
}

fn add(track: &str, start_pulse: u64, length_pulses: u64) -> Value {
    call(
        ToolName::AddMidiClip,
        json!({"track_id":track,"start_pulse":start_pulse,"length_pulses":length_pulses,"notes":[],"cc":[]}),
    )
}

fn patch(clip_id: &str) -> Value {
    json!({"clip_id":clip_id,"insert_notes":[],"insert_cc":[],"update_notes":[],"update_cc":[],"delete_ids":[]})
}

fn read(clip_id: &str, start_pulse: u64, end_pulse: u64) -> Value {
    call(
        ToolName::ReadMidi,
        json!({"clip_id":clip_id,"start_pulse":start_pulse,"end_pulse":end_pulse}),
    )
}

#[test]
fn prose_and_embedded_code_remain_display_text() {
    let text = "```json\n{\"name\":\"create_instrument_clip\"}\n```";
    for kind in [ReplyKind::Answer, ReplyKind::Clarify, ReplyKind::Plan] {
        let raw = json!({"kind": kind, "text": text, "calls": []});
        let result = parse_reply(&raw.to_string(), PermissionMode::Ask).unwrap();
        assert_eq!(result.kind, kind);
        assert_eq!(result.text, text);
        assert!(result.calls.is_empty());
    }
    assert_eq!(
        parse_reply(text, PermissionMode::Agent),
        Err(ToolError::InvalidEnvelope)
    );
}

#[test]
fn all_read_modes_get_typed_calls() {
    let raw = reply(
        ReplyKind::Read,
        vec![
            call(ToolName::SessionSummary, json!({})),
            read("0", 0, 960),
            call(
                ToolName::MeasureRange,
                json!({"start_pulse": 0, "end_pulse": 960}),
            ),
        ],
    );
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
        PermissionMode::Agent,
    ] {
        let parsed = parse_reply(&raw, mode).unwrap();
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
    let raw = reply(
        ReplyKind::Proposal,
        vec![
            create(vec![note()], vec![cc()]),
            add("0", 3840, 960),
            call(ToolName::EditMidi, args),
        ],
    );
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
    ] {
        assert_eq!(
            parse_reply(&raw, mode),
            Err(ToolError::PermissionDenied(ToolName::CreateInstrumentClip))
        );
    }
    let result = parse_reply(&raw, PermissionMode::Agent).unwrap();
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
fn repeated_or_unexpected_fields_never_become_tools() {
    for raw in [
        r#"{"kind":"answer","text":"x","calls":[],"extra":false}"#,
        r#"{"kind":"answer","kind":"answer","text":"x","calls":[]}"#,
        r#"{"kind":"answer","text":"x"}"#,
        r#"{"kind":"thinking","text":"x","calls":[]}"#,
        r#"{"kind":"read","text":"x","calls":[{"name":"exec","arguments_json":"{}"}]}"#,
        r#"{"kind":"read","text":"x","calls":[{"name":"session_summary","arguments_json":{}}]}"#,
        r#"{"kind":"read","text":"x","calls":[{"name":"session_summary","arguments_json":"{}","extra":0}]}"#,
        r#"{"kind":"read","text":"x","calls":[{"name":"session_summary","arguments_json":"{}","arguments_json":"{}"}]}"#,
        r#"{"kind":"read","text":"x","calls":[["session_summary","{}"]]}"#,
        r#"["answer","x",[]]"#,
        r#"{"kind":"answer","text":"x","calls":[]} {}"#,
        r#"{"kind":"answer","text":"x","calls":[]"#,
    ] {
        assert_eq!(
            parse_reply(raw, PermissionMode::Agent),
            Err(ToolError::InvalidEnvelope),
            "{raw}"
        );
    }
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
fn reply_kind_owns_its_call_class() {
    let summary = call(ToolName::SessionSummary, json!({}));
    let create = create(vec![], vec![]);
    for kind in [ReplyKind::Answer, ReplyKind::Clarify, ReplyKind::Plan] {
        for call in [&summary, &create] {
            assert_eq!(
                agent(kind, vec![call.clone()]),
                Err(ToolError::InconsistentKind)
            );
        }
    }
    for (kind, wrong) in [(ReplyKind::Read, &create), (ReplyKind::Proposal, &summary)] {
        assert_eq!(agent(kind, vec![]), Err(ToolError::InconsistentKind));
        assert_eq!(
            agent(kind, vec![wrong.clone()]),
            Err(ToolError::InconsistentKind)
        );
        assert_eq!(
            agent(kind, vec![summary.clone(), create.clone()]),
            Err(ToolError::InconsistentKind)
        );
    }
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

    let text = "\"}],\"kind\":\"proposal\"\n```";
    let payload = (ToolId(u64::MAX), text);
    let json = serialize_tool_results(&[VerifiedToolResult {
        call_index: 2,
        name: ToolName::ReadMidi,
        result: payload,
    }])
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&json).unwrap(),
        json!({"tool_results":[{"call_index":2,"name":"read_midi","result":["18446744073709551615",text]}]})
    );
}

#[test]
fn generated_provider_schemas_use_only_the_supported_subset() {
    fn check(node: &Value, provider: ProviderId) {
        let schema = node.as_object().unwrap();
        for key in schema.keys() {
            assert!(
                matches!(
                    key.as_str(),
                    "type" | "properties" | "required" | "additionalProperties" | "items" | "enum"
                ) || provider == ProviderId::Gemini && key == "maxItems",
                "{provider}: {key}"
            );
        }
        match node["type"].as_str().unwrap() {
            "object" => {
                assert_eq!(node["additionalProperties"], false);
                let required = node["required"].as_array().unwrap();
                let props = node["properties"].as_object().unwrap();
                assert_eq!(required.len(), props.len());
                for (key, child) in props {
                    assert!(required.contains(&json!(key)));
                    check(child, provider);
                }
            }
            "array" => check(&node["items"], provider),
            "string" => {
                if let Some(values) = node["enum"].as_array() {
                    assert!(!values.is_empty());
                    assert!(values.iter().all(Value::is_string));
                }
            }
            other => panic!("unexpected {provider} schema type {other}"),
        }
    }
    for provider in ProviderId::ALL {
        let schema = reply_schema(provider);
        check(&schema, provider);
        assert_eq!(schema["type"], "object");
        assert_eq!(
            schema["properties"]["kind"]["enum"],
            json!(["answer", "clarify", "plan", "read", "proposal"])
        );
        let calls = &schema["properties"]["calls"];
        assert_eq!(
            calls["items"]["properties"]["name"]["enum"],
            json!([
                "session_summary",
                "read_midi",
                "measure_range",
                "create_instrument_clip",
                "add_midi_clip",
                "edit_midi"
            ])
        );
        assert_eq!(
            calls["items"]["properties"]["arguments_json"],
            json!({"type":"string"})
        );
        if provider == ProviderId::Gemini {
            assert_eq!(calls["maxItems"], MAX_CALLS);
        }
    }
}
