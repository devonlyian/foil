use super::*;
use crate::tools::{PermissionMode, Subject, tool_specs};

const SYSTEM: &str = "Read only the approved scope";
const OUT: &str = r#"{"scope":"verified"}"#;
const SIGNATURE: &str = "fixture-opaque-replay-signature";

fn native_request(profile: &ConnectionProfile) -> ModelRequest {
    let mut request = request(profile);
    request.instructions = SYSTEM.into();
    request.output_schema = None;
    request.tools = tool_specs(Subject::Midi, PermissionMode::Ask);
    request.tool_choice = ToolChoice::Auto;
    request
}

async fn ollama_models(listener: &TcpListener, supported: bool) {
    serve(listener, |r| {
        assert!(r.head.starts_with("GET /tags "));
        json!({"models":[{"model":"test"},{"model":"cloud:cloud"}]})
    })
    .await;
    serve(listener, |r| {
        assert!(r.head.starts_with("POST /show "));
        assert_eq!(r.body, json!({"model":"test"}));
        let capabilities = if supported {
            vec!["completion", "tools"]
        } else {
            vec!["completion"]
        };
        json!({"capabilities":capabilities})
    })
    .await;
}

#[tokio::test]
async fn provider_native_calls_and_results_round_trip_on_each_http_protocol() {
    for provider in ProviderId::ALL
        .into_iter()
        .filter(|p| *p != ProviderId::Codex)
    {
        let (listener, endpoint) = listen().await;
        let store = Arc::new(Store::default());
        let auth = if provider.default_local_url().is_some() {
            AuthMethod::Local
        } else {
            AuthMethod::ApiKey
        };
        let mut profile = profile(
            provider,
            auth,
            match provider {
                ProviderId::Anthropic => "claude-sonnet-5",
                ProviderId::Gemini => "gemini-3.6-flash",
                _ => "test",
            },
        );
        if provider == ProviderId::OpenAiCompatible {
            profile.base_url = Some("https://compatible.example/v1".into());
        }
        if auth == AuthMethod::ApiKey {
            store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
        }
        let registry = registry(vec![profile.clone()], store, Some(endpoint));
        let server = tokio::spawn(async move {
            if provider == ProviderId::Ollama {
                ollama_models(&listener, true).await;
            }
            serve(&listener, |r| first_turn(provider, r)).await;
            if provider == ProviderId::Ollama {
                ollama_models(&listener, true).await;
            }
            serve(&listener, |r| continuation(provider, r)).await;
        });
        let reply = registry
            .complete(native_request(&profile), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reply.finish_reason, FinishReason::ToolCalls, "{provider}");
        assert_eq!(reply.tool_calls.len(), 2, "{provider}");
        assert_eq!(reply.tool_calls[0].name, "session_summary");
        assert_eq!(reply.tool_calls[1].name, "measure_range");
        assert!(!format!("{reply:?}").contains(SIGNATURE));
        assert!(!reply.text.contains(SIGNATURE));
        let mut next = native_request(&profile);
        let results: Vec<_> = reply
            .tool_calls
            .iter()
            .map(|call| ModelMessage::ToolResult {
                call_id: call.id.clone(),
                output_json: OUT.into(),
            })
            .collect();
        next.messages.push(ModelMessage::Assistant {
            text: reply.text,
            tool_calls: reply.tool_calls,
            replay: reply.replay,
        });
        next.messages.extend(results);
        let reply = registry
            .complete(next, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reply.finish_reason, FinishReason::Completed, "{provider}");
        assert_eq!(reply.text, "Done", "{provider}");
        assert!(reply.tool_calls.is_empty());
        server.await.unwrap();
    }
}

fn first_turn(p: ProviderId, r: Request) -> Value {
    let chat_tool = |id: &str, name: &str, args: &str| json!({"id":id,"type":"function","function":{"name":name,"arguments":args}});
    let range = json!({"start_pulse":0,"end_pulse":960});
    match p {
        ProviderId::OpenAi => {
            assert!(r.head.starts_with("POST /responses "));
            assert_eq!(r.body["instructions"], SYSTEM);
            assert_eq!(r.body["tool_choice"], "auto");
            assert_eq!(r.body["include"], json!(["reasoning.encrypted_content"]));
            assert_eq!(r.body["tools"][0]["name"], "session_summary");
            assert_eq!(r.body["tools"][0]["strict"], true);
            assert!(r.body["text"].is_null());
            json!({"status":"completed","output":[
                {"type":"reasoning","id":"rs_1","encrypted_content":SIGNATURE,"summary":[]},
                {"type":"function_call","status":"completed","call_id":"first","name":"session_summary","arguments":"{}"},
                {"type":"function_call","status":"completed","call_id":"second","name":"measure_range","arguments":range.to_string()}
            ]})
        }
        ProviderId::Anthropic => {
            assert!(r.head.starts_with("POST /messages "));
            assert_eq!(r.body["system"], SYSTEM);
            assert_eq!(
                r.body["tools"][0]["input_schema"]["additionalProperties"],
                false
            );
            assert_eq!(r.body["tools"][0]["strict"], true);
            json!({"stop_reason":"tool_use","content":[
                {"type":"thinking","thinking":"not shown","signature":SIGNATURE},
                {"type":"text","text":"Checking the session."},
                {"type":"tool_use","id":"first","name":"session_summary","input":{}},
                {"type":"tool_use","id":"second","name":"measure_range","input":range}
            ]})
        }
        ProviderId::Gemini => {
            assert!(
                r.head
                    .starts_with("POST /models/gemini-3.6-flash:generateContent ")
            );
            assert_eq!(r.body["systemInstruction"]["parts"][0]["text"], SYSTEM);
            assert_eq!(
                r.body["toolConfig"]["functionCallingConfig"]["mode"],
                "VALIDATED"
            );
            let decls = &r.body["tools"][0]["functionDeclarations"];
            assert_eq!(decls[0]["parametersJsonSchema"]["properties"], json!({}));
            assert_eq!(
                decls[1]["parametersJsonSchema"]["properties"]["clip_id"]["type"],
                "string"
            );
            assert_eq!(
                decls[1]["parametersJsonSchema"]["additionalProperties"],
                false
            );
            json!({"candidates":[{"finishReason":"STOP","content":{"parts":[
                {"functionCall":{"id":"first","name":"session_summary"},"thoughtSignature":SIGNATURE},
                {"functionCall":{"name":"measure_range","args":range}}
            ]}}]})
        }
        ProviderId::Ollama => {
            assert!(r.head.starts_with("POST /chat "));
            assert_eq!(r.body["messages"][0]["content"], SYSTEM);
            assert_eq!(r.body["tools"][0]["function"]["name"], "session_summary");
            assert!(r.body.get("tool_choice").is_none());
            json!({"done":true,"done_reason":"stop","message":{"content":"","thinking":SIGNATURE,"tool_calls":[
                {"function":{"name":"session_summary","arguments":{}}},
                {"function":{"name":"measure_range","arguments":range}}
            ]}})
        }
        _ => {
            assert!(r.head.starts_with("POST /chat/completions "));
            assert_eq!(r.body["messages"][0]["role"], "system");
            assert_eq!(r.body["messages"][0]["content"], SYSTEM);
            assert_eq!(r.body["tool_choice"], "auto");
            assert!(r.body["response_format"].is_null());
            assert_eq!(
                r.body["tools"][0]["function"]["parameters"]["additionalProperties"],
                false
            );
            if p == ProviderId::OpenRouter {
                assert_eq!(r.body["provider"]["require_parameters"], true);
                assert_eq!(r.body["provider"]["allow_fallbacks"], false);
            }
            json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[
                chat_tool("first", "session_summary", "{}"), chat_tool("second", "measure_range", &range.to_string())
            ],"reasoning_details":[{"type":"reasoning.encrypted","data":SIGNATURE}]}}]})
        }
    }
}

fn continuation(p: ProviderId, r: Request) -> Value {
    match p {
        ProviderId::OpenAi => {
            assert_eq!(r.body["input"][1]["encrypted_content"], SIGNATURE);
            assert_eq!(
                r.body["input"][4],
                json!({"type":"function_call_output","call_id":"first","output":OUT})
            );
            assert_eq!(r.body["input"][5]["call_id"], "second");
            json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done"}]}]})
        }
        ProviderId::Anthropic => {
            assert_eq!(r.body["messages"][1]["content"][0]["signature"], SIGNATURE);
            assert_eq!(
                r.body["messages"][1]["content"][1]["text"],
                "Checking the session."
            );
            assert_eq!(
                r.body["messages"][2],
                json!({"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"first","content":OUT},
                    {"type":"tool_result","tool_use_id":"second","content":OUT}
                ]})
            );
            json!({"stop_reason":"end_turn","content":[{"type":"text","text":"Done"}]})
        }
        ProviderId::Gemini => {
            assert_eq!(
                r.body["contents"][1]["parts"][0]["thoughtSignature"],
                SIGNATURE
            );
            let id = r.body["contents"][1]["parts"][1]["functionCall"]["id"]
                .as_str()
                .unwrap();
            assert!(!id.is_empty());
            assert_eq!(
                r.body["contents"][2],
                json!({"role":"user","parts":[
                    {"functionResponse":{"id":"first","name":"session_summary","response":{"scope":"verified"}}},
                    {"functionResponse":{"id":id,"name":"measure_range","response":{"scope":"verified"}}}
                ]})
            );
            json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"Done"}]}}]})
        }
        ProviderId::Ollama => {
            assert_eq!(r.body["messages"][2]["thinking"], SIGNATURE);
            assert_eq!(
                r.body["messages"][2]["tool_calls"][0]["function"]["arguments"],
                json!({})
            );
            assert_eq!(
                r.body["messages"][3],
                json!({"role":"tool","tool_name":"session_summary","content":OUT})
            );
            assert_eq!(r.body["messages"][4]["tool_name"], "measure_range");
            json!({"done":true,"done_reason":"stop","message":{"content":"Done"}})
        }
        _ => {
            assert_eq!(
                r.body["messages"][2]["reasoning_details"][0]["data"],
                SIGNATURE
            );
            assert_eq!(
                r.body["messages"][2]["tool_calls"][0]["function"]["arguments"],
                "{}"
            );
            assert_eq!(
                r.body["messages"][3],
                json!({"role":"tool","tool_call_id":"first","content":OUT})
            );
            assert_eq!(r.body["messages"][4]["tool_call_id"], "second");
            json!({"choices":[{"finish_reason":"stop","message":{"content":"Done"}}]})
        }
    }
}

#[tokio::test]
async fn provider_rejects_object_argument_duplicates_and_truncated_tool_turns() {
    let (listener, endpoint) = listen().await;
    let profile = profile(ProviderId::Anthropic, AuthMethod::ApiKey, "test");
    let store = Arc::new(Store::default());
    store.set(profile.id, &ApiKey::new(SECRET.into())).unwrap();
    let registry = registry(vec![profile.clone()], store, Some(endpoint));
    let server = tokio::spawn(async move {
        let (stream, _) = accept(&listener).await;
        raw_reply(stream, 200, r#"{"stop_reason":"tool_use","content":[{"type":"tool_use","id":"x","name":"measure_range","input":{"start_pulse":960,"start_pulse":0,"end_pulse":3840}}]}"#).await.unwrap();
        serve(&listener, |_| json!({"stop_reason":"max_tokens","content":[{"type":"tool_use","id":"x","name":"session_summary","input":{}}]})).await;
    });
    for expected in [Action::InvalidResponse, Action::Incomplete] {
        let error = registry
            .complete(native_request(&profile), CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.action, expected);
    }
    server.await.unwrap();
}

#[tokio::test]
async fn provider_ollama_unsupported_model_never_receives_music() {
    let (listener, endpoint) = listen().await;
    let profile = profile(ProviderId::Ollama, AuthMethod::Local, "test");
    let registry = registry(
        vec![profile.clone()],
        Arc::new(Store::default()),
        Some(endpoint),
    );
    let server = tokio::spawn(async move {
        ollama_models(&listener, false).await;
    });
    let error = registry
        .complete(native_request(&profile), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.action, Action::ToolsUnsupported);
    server.await.unwrap();
}

#[tokio::test]
async fn provider_discovery_probes_only_default_engines_without_credentials_or_prompts() {
    let (listener, endpoint) = listen().await;
    let registry = registry(Vec::new(), Arc::new(Store::default()), Some(endpoint));
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (stream, r) = accept(&listener).await;
            assert!(r.body.is_null());
            assert!(!r.head.contains("authorization:"));
            if r.head.starts_with("GET /tags ") {
                raw_reply(
                    stream,
                    200,
                    r#"{"models":[{"model":"test"},{"model":"test:cloud"}]}"#,
                )
                .await
                .unwrap();
            } else {
                assert!(r.head.starts_with("GET /models "));
                raw_reply(stream, 503, "not a catalog").await.unwrap();
            }
        }
    });
    let discovered = registry.discover_local().await.unwrap();
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].provider, ProviderId::Ollama);
    assert_eq!(discovered[0].models[0].id, "test");
    assert!(registry.connections().unwrap().is_empty());
    server.await.unwrap();
}

#[test]
fn provider_built_in_local_overrides_require_a_literal_loopback_address_and_no_key() {
    for (provider, name, url) in [
        (ProviderId::Ollama, "ollama", "http://127.0.0.1:11434"),
        (
            ProviderId::LmStudio,
            "lm-studio",
            "http://127.0.0.1:1234/v1",
        ),
        (ProviderId::LlamaCpp, "llama-cpp", "http://127.0.0.1:8080"),
    ] {
        assert_eq!(serde_json::to_value(provider).unwrap(), name);
        assert_eq!(provider.default_local_url(), Some(url));
        let mut candidate = profile(provider, AuthMethod::ApiKey, "test");
        assert_eq!(
            validate(&mut candidate).unwrap_err().action,
            Action::InvalidProfile
        );
        candidate.auth_method = AuthMethod::Local;
        for invalid in [
            "http://10.0.0.1:8000",
            "https://localhost:8000",
            "http://[::2]:8000",
            "http://127.1:8000",
            "ftp://127.0.0.1:8000",
            "http://@127.0.0.1:8000",
            "http://user:password@127.0.0.1:8000",
            "http://127.0.0.1:8000?",
            "http://127.0.0.1:8000#",
        ] {
            candidate.base_url = Some(invalid.into());
            assert_eq!(
                validate(&mut candidate).unwrap_err().action,
                Action::InvalidProfile,
                "{provider}: {invalid}",
            );
        }
        candidate.base_url = Some("https://[0:0:0:0:0:0:0:1]:8000".into());
        validate(&mut candidate).unwrap();
        assert_eq!(candidate.base_url.as_deref(), Some("https://[::1]:8000/"));
    }
}

#[tokio::test]
async fn provider_local_overrides_send_model_listing_and_chat_to_the_configured_port() {
    for (provider, path, catalog_path, chat_path) in [
        (
            ProviderId::Ollama,
            "local",
            "/local/api/tags",
            "/local/api/chat",
        ),
        (
            ProviderId::LmStudio,
            "",
            "/v1/models",
            "/v1/chat/completions",
        ),
        (
            ProviderId::LlamaCpp,
            "local/v1",
            "/local/v1/models",
            "/local/v1/chat/completions",
        ),
    ] {
        let (listener, origin) = listen().await;
        let mut profile = profile(provider, AuthMethod::Local, "test");
        profile.base_url = Some(origin.join(path).unwrap().into());
        let registry = registry(vec![profile.clone()], Arc::default(), None);

        let mut incompatible = profile.clone();
        incompatible.base_url = Some(origin.join("different").unwrap().into());
        assert_eq!(
            registry
                .update_connection(incompatible, keep_settings())
                .await
                .unwrap_err()
                .action,
            Action::NewConnectionRequired
        );

        let ollama = provider == ProviderId::Ollama;
        let catalog = move |req: Request| {
            assert!(req.head.starts_with(&format!("GET {catalog_path} ")));
            assert!(!req.head.contains("authorization:"));
            if ollama {
                json!({"models":[{"model":"test"}]})
            } else {
                json!({"data":[{"id":"test"}]})
            }
        };
        let answer = r#"{"answer":42}"#;
        let server = tokio::spawn(async move {
            serve(&listener, catalog).await;
            if ollama {
                serve(&listener, |req| {
                    assert!(req.head.starts_with("POST /local/api/show "));
                    assert_eq!(req.body, json!({"model":"test"}));
                    json!({"capabilities":["completion","tools"]})
                })
                .await;
                // Ollama confirms that the model is still installed locally before inference.
                serve(&listener, catalog).await;
            }
            serve(&listener, |req| {
                assert!(req.head.starts_with(&format!("POST {chat_path} ")));
                assert!(!req.head.contains("authorization:"));
                assert_eq!(req.body["messages"][0]["content"], TEXT);
                if ollama {
                    json!({"done":true,"done_reason":"stop","message":{"content":answer}})
                } else {
                    json!({"choices":[{"finish_reason":"stop","message":{"content":answer}}]})
                }
            })
            .await;
        });
        let models = registry.models(profile.id).await.unwrap();
        assert_eq!(models[0].id, "test");
        assert!(models[0].local);
        let reply = registry
            .complete(request(&profile), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(reply.text, answer);
        server.await.unwrap();
    }
}
