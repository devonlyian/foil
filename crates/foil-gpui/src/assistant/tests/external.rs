use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use foil_ai::{
    credentials::{ApiKey, CredentialError, CredentialStore},
    mcp::{McpCall, McpRefusal, McpRequest},
    provider::{ConnectionId, ToolCall},
    tools::{MeasureRange, PermissionMode, ReadMidi, Subject, ToolId, parse_reply},
};

use super::*;

#[derive(Default)]
struct Vault {
    secrets: Mutex<HashMap<ConnectionId, String>>,
    locked: Mutex<bool>,
}

impl Vault {
    fn secrets(&self) -> MutexGuard<'_, HashMap<ConnectionId, String>> {
        self.secrets.lock().unwrap()
    }

    fn token(&self) -> Option<String> {
        self.secrets().values().next().cloned()
    }

    fn is_locked(&self) -> bool {
        *self.locked.lock().unwrap()
    }
}

impl CredentialStore for Vault {
    fn get(&self, id: ConnectionId) -> Result<ApiKey, CredentialError> {
        let secret = self.secrets().get(&id).cloned();
        secret.map(ApiKey::new).ok_or(CredentialError::Missing)
    }

    fn set(&self, id: ConnectionId, key: &ApiKey) -> Result<(), CredentialError> {
        self.secrets().insert(id, key.expose().to_owned());
        Ok(())
    }

    fn delete(&self, id: ConnectionId) -> Result<(), CredentialError> {
        if self.is_locked() {
            return Err(CredentialError::Unavailable);
        }
        self.secrets().remove(&id);
        Ok(())
    }
}

struct Song {
    dir: tempfile::TempDir,
    handle: AnyWindowHandle,
    view: Entity<FoilApp>,
    output: ManualOutput,
    vault: Arc<Vault>,
    clips: [ClipId; 2],
}

type Answer = Result<Value, McpRefusal>;

impl Song {
    /// Two instrument tracks with one clip each. External tools are still off.
    async fn open(cx: &mut TestAppContext) -> Self {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            let settings = dir.path().join("settings.json");
            cx.set_global(Preferences::load(Some(settings), Some("en")));
            cx.set_global(RecoveryDir(Some(dir.path().join("recovery"))));
            crate::initialize(cx).unwrap();
        });
        let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
        let (handle, view) =
            open_mode(cx, 1440., 900., SessionMode::ManualAudio(Box::new(engine))).await;
        let vault = Arc::new(Vault::default());
        let clips = act(cx, handle, |w, cx| {
            view.update(cx, |app, cx| {
                app.external.store = Some(vault.clone());
                let track = |name: &str, pitch| MidiOp::AddTrack {
                    name: name.into(),
                    clips: vec![MidiClipInput::new(
                        "Phrase",
                        0,
                        8 * MIDI_PPQ,
                        vec![NoteInput::new(0, pitch, 0, 2 * MIDI_PPQ, 80)],
                        Vec::new(),
                    )],
                };
                let edit = MidiEdit::new(&app.session, vec![track("Lead", 72), track("Bass", 48)]);
                app.execute(Command::Midi(edit), w, cx);
                let clips = app.session.clips();
                [clips[0].id(), clips[1].id()]
            })
        });
        Self {
            dir,
            handle,
            view,
            output,
            vault,
            clips,
        }
    }

    fn settings(&self, cx: &mut TestAppContext) {
        act(cx, self.handle, |w, cx| {
            w.click("view", cx);
            let mut menu = w.within("popup-menu");
            let item = menu
                .find_by_label("Settings…")
                .path()
                .last()
                .unwrap()
                .clone();
            menu.click(item, cx);
        });
        cx.run_until_parked();
        act(cx, self.handle, |w, cx| w.click("settings-external", cx));
        cx.run_until_parked();
    }

    async fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        act(cx, self.handle, |w, cx| w.click(id, cx));
        // Checkboxes and buttons are disabled until the change is saved.
        cx.wait_for(self.handle, SHORT, |w, _| {
            w.find("mcp-enabled").disabled() != Some(true)
        })
        .await;
    }

    async fn enable(&self, cx: &mut TestAppContext) {
        self.settings(cx);
        self.click(cx, "mcp-enabled").await;
        act(cx, self.handle, |w, _| {
            let address = w.find("mcp-address").value().map(str::to_owned);
            assert!(address.unwrap().starts_with("http://127.0.0.1:"));
        });
    }

    fn close_settings(&self, cx: &mut TestAppContext) {
        act(cx, self.handle, |w, cx| w.click("settings-cancel", cx));
        cx.run_until_parked();
    }

    async fn enable_edits(&self, cx: &mut TestAppContext) {
        self.enable(cx).await;
        self.click(cx, "mcp-project").await;
        self.close_settings(cx);
    }

    async fn ask(&self, cx: &mut TestAppContext, request: McpRequest) -> (uuid::Uuid, Answer) {
        let (call, mut reply) = McpCall::for_test("Test client", "2026-07-28", request);
        let id = call.id;
        act(cx, self.handle, |w, cx| {
            self.view
                .update(cx, |app, cx| app.answer_external(call, w, cx).detach())
        });
        let mut answer = None;
        cx.wait_for(self.handle, SHORT, |_, _| {
            answer = reply.try_recv().ok();
            answer.is_some()
        })
        .await;
        (id, answer.unwrap())
    }

    async fn summary(&self, cx: &mut TestAppContext) -> Value {
        self.ask(cx, McpRequest::Summary).await.1.unwrap()
    }

    fn velocity(&self, cx: &mut TestAppContext, clip: ClipId) -> u8 {
        cx.update(|cx| notes(self.view.read(cx), clip).notes()[0].velocity)
    }

    /// Lowers the first note of both clips.
    fn edits(&self, cx: &mut TestAppContext) -> Vec<(&'static str, Value)> {
        cx.update(|cx| {
            self.clips.map(|clip| {
                let update = update_velocity(notes(self.view.read(cx), clip), 0, 40);
                patch(clip, vec![update], vec![], vec![], vec![])
            })
        })
        .into()
    }

    async fn propose(
        &self,
        cx: &mut TestAppContext,
        base_revision: u64,
        edits: Vec<(&str, Value)>,
    ) -> (uuid::Uuid, Answer) {
        let calls: Vec<_> = edits
            .into_iter()
            .enumerate()
            .map(|(ix, (name, arguments))| ToolCall {
                id: ix.to_string(),
                name: name.into(),
                arguments_json: arguments.to_string(),
            })
            .collect();
        let reply = parse_reply(
            "Softer opening".into(),
            &calls,
            Subject::Midi,
            PermissionMode::Agent,
        )
        .unwrap();
        let request = McpRequest::Propose {
            base_revision,
            reply,
        };
        self.ask(cx, request).await
    }

    /// Everything that a refused proposal must leave alone.
    fn state(&self, cx: &mut TestAppContext) -> (u64, usize, usize) {
        cx.update(|cx| {
            let session = &self.view.read(cx).session;
            (
                session.revision(),
                session.history().past().len(),
                session.versions().checkpoints().len(),
            )
        })
    }
}

fn revision(summary: &Value) -> u64 {
    summary["revision"].as_u64().unwrap()
}

#[gpui_kit::test]
async fn external_tools_start_off_and_read_without_edit_permission(cx: &mut TestAppContext) {
    let song = Song::open(cx).await;
    song.settings(cx);
    act(cx, song.handle, |w, _| {
        assert_eq!(w.find("mcp-enabled").checked(), Some(false));
        assert_eq!(w.find("mcp-address").value(), Some("Off"));
        assert_eq!(w.find("mcp-copy").disabled(), Some(true));
        assert_eq!(w.find("mcp-project").disabled(), Some(true));
    });
    assert_eq!(song.vault.token(), None);
    song.close_settings(cx);
    song.enable(cx).await;
    song.close_settings(cx);

    let summary = song.summary(cx).await;
    assert_eq!(summary["project"], "Untitled");
    assert_eq!(summary["edits_allowed"], false);
    assert_eq!(summary["review"], Value::Null);
    assert_eq!(summary["tracks"][0]["name"], "Lead");
    assert_eq!(summary["tracks"][0]["kind"], "instrument");
    assert_eq!(summary["tracks"][1]["clips"][0]["end_pulse"], 8 * MIDI_PPQ);
    let ClipId::Project(clip) = song.clips[0] else {
        panic!("project clip");
    };
    let read = |start_pulse, end_pulse| {
        McpRequest::ReadMidi(ReadMidi {
            clip_id: ToolId(clip),
            start_pulse,
            end_pulse,
        })
    };
    let (_, midi) = song.ask(cx, read(0, 8 * MIDI_PPQ)).await;
    assert_eq!(midi.unwrap()["notes"][0]["pitch"], 72);
    let (_, outside) = song.ask(cx, read(0, 9 * MIDI_PPQ)).await;
    assert_eq!(outside, Err(McpRefusal::OutsideSong));
    let track: u64 = summary["tracks"][0]["track_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let measure = McpRequest::Measure {
        track: ToolId(track),
        range: MeasureRange {
            start_pulse: 0,
            end_pulse: MIDI_PPQ,
        },
    };
    let (_, measured) = song.ask(cx, measure).await;
    assert!(measured.unwrap()["true_peak_dbtp"].as_f64().unwrap() > -60.);

    let before = song.state(cx);
    let edits = song.edits(cx);
    let (_, refused) = song.propose(cx, revision(&summary), edits).await;
    assert_eq!(refused, Err(McpRefusal::ReadOnly));
    assert_eq!(song.state(cx), before);
}

#[gpui_kit::test]
async fn external_proposal_is_applied_only_after_review_with_its_author(cx: &mut TestAppContext) {
    let mut song = Song::open(cx).await;
    song.enable_edits(cx).await;
    let summary = song.summary(cx).await;
    assert_eq!(summary["edits_allowed"], true);
    let edits = song.edits(cx);
    let (id, answer) = song.propose(cx, revision(&summary), edits.clone()).await;
    let answer = answer.unwrap();
    assert_eq!(answer["state"], "waiting_for_review");
    assert_eq!(answer["changes"], 2);
    assert_eq!(answer["proposal_id"], id.to_string());
    assert_eq!(song.velocity(cx, song.clips[0]), 80);
    act(cx, song.handle, |w, _| {
        // The result waits without opening a panel.
        assert!(w.try_find("assistant-panel").is_none());
        assert_eq!(
            w.find("project-status").label(),
            Some("Test client proposed changes. Open Assistant to review them.")
        );
    });
    let waiting = song.summary(cx).await;
    assert_eq!(waiting["review"]["state"], "waiting_for_review");
    let (_, second) = song.propose(cx, revision(&waiting), edits).await;
    assert_eq!(second, Err(McpRefusal::ReviewPending));

    act(cx, song.handle, |w, cx| w.click("assistant", cx));
    cx.wait_for(song.handle, SHORT, |w, _| {
        w.try_find("audition-match").is_some()
    })
    .await;
    act(cx, song.handle, |w, _| {
        assert!(w.try_find("project-status").is_none());
        assert_eq!(
            w.find("assistant-author").label(),
            Some("Proposed by Test client")
        );
        assert_eq!(
            w.find("assistant-status").label(),
            Some("Proposal ready for review")
        );
    });
    hear_preview(cx, song.handle, &mut song.output);
    act(cx, song.handle, |w, cx| w.click("assistant-apply", cx));
    assert_eq!(song.velocity(cx, song.clips[0]), 40);
    assert_eq!(song.velocity(cx, song.clips[1]), 40);
    cx.update(|cx| {
        let record = &song.view.read(cx).session.approvals()[0];
        assert_eq!(record.request_id(), id);
        let author = record.attribution();
        assert_eq!(
            (author.author(), author.provider(), author.model()),
            ("Test client", "mcp", "2026-07-28")
        );
    });
    assert_eq!(song.summary(cx).await["review"]["state"], "applied");
    act(cx, song.handle, |w, cx| {
        song.view
            .update(cx, |app, cx| app.execute(Command::Undo, w, cx))
    });
    assert_eq!(song.velocity(cx, song.clips[0]), 80);
    assert_eq!(song.velocity(cx, song.clips[1]), 80);
    assert_eq!(song.summary(cx).await["review"]["state"], "not_applied");
}

#[gpui_kit::test]
async fn external_proposals_are_refused_for_an_edited_or_busy_song(cx: &mut TestAppContext) {
    let song = Song::open(cx).await;
    song.enable_edits(cx).await;
    let old = revision(&song.summary(cx).await);
    let edits = song.edits(cx);
    act(cx, song.handle, |w, cx| {
        song.view
            .update(cx, |app, cx| app.execute(Command::SetTempo(96), w, cx))
    });
    let before = song.state(cx);
    let (_, stale) = song.propose(cx, old, edits.clone()).await;
    assert_eq!(stale, Err(McpRefusal::Stale));

    // A recovery folder that can't be written keeps the song and offers no review.
    let blocked = song.dir.path().join("not-a-folder");
    std::fs::write(&blocked, b"preserve").unwrap();
    let recovery = cx.update(|cx| {
        let recovery = cx.global::<RecoveryDir>().0.clone();
        cx.set_global(RecoveryDir(Some(blocked)));
        recovery
    });
    let current = revision(&song.summary(cx).await);
    let (_, unsaved) = song.propose(cx, current, edits.clone()).await;
    assert_eq!(unsaved, Err(McpRefusal::Unavailable));
    assert_eq!(song.state(cx), before);
    cx.update(|cx| cx.set_global(RecoveryDir(recovery)));

    let (_waiting, access) = async_channel::bounded(1);
    act(cx, song.handle, |w, cx| {
        song.view.update(cx, |app, _| {
            app.recording.access = Some(Box::new(move || access.clone()));
        });
        w.click("add-audio-track", cx);
        w.click("record", cx);
    });
    cx.run_until_parked();
    assert!(cx.update(|cx| song.view.read(cx).assistant_recording_busy()));
    let current = revision(&song.summary(cx).await);
    let (_, recording) = song.propose(cx, current, edits).await;
    assert_eq!(recording, Err(McpRefusal::Busy));
}

#[gpui_kit::test]
async fn external_access_revoked_during_review_blocks_the_proposal(cx: &mut TestAppContext) {
    let mut song = Song::open(cx).await;
    song.enable_edits(cx).await;
    let summary = song.summary(cx).await;
    let edits = song.edits(cx);
    let (_, answer) = song.propose(cx, revision(&summary), edits.clone()).await;
    assert!(answer.is_ok());
    act(cx, song.handle, |w, cx| w.click("assistant", cx));
    cx.wait_for(song.handle, SHORT, |w, _| {
        w.try_find("audition-match").is_some()
    })
    .await;
    hear_preview(cx, song.handle, &mut song.output);
    act(cx, song.handle, |w, cx| w.click("audition-listen", cx));
    let old = song.vault.token().unwrap();
    song.settings(cx);
    song.click(cx, "mcp-revoke").await;
    assert_ne!(song.vault.token().unwrap(), old);
    act(cx, song.handle, |w, _| {
        assert_eq!(w.find("mcp-enabled").checked(), Some(true));
        assert_eq!(w.find("mcp-project").checked(), Some(false));
    });
    // A token that can't be deleted keeps external tools off.
    *song.vault.locked.lock().unwrap() = true;
    song.click(cx, "mcp-revoke").await;
    act(cx, song.handle, |w, _| {
        assert_eq!(w.find("mcp-enabled").checked(), Some(false));
        assert_eq!(w.find("mcp-address").value(), Some("Off"));
        assert!(w.find("mcp-notice").label().unwrap().contains("stay off"));
    });
    song.close_settings(cx);
    act(cx, song.handle, |w, _| {
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
    });
    assert_eq!(song.velocity(cx, song.clips[0]), 80);
    let (_, refused) = song.propose(cx, revision(&summary), edits).await;
    assert_eq!(refused, Err(McpRefusal::ReadOnly));
}

#[gpui_kit::test]
async fn external_permission_is_saved_for_one_project_and_served_over_http(
    cx: &mut TestAppContext,
) {
    let song = Song::open(cx).await;
    song.enable(cx).await;
    song.click(cx, "mcp-project").await;
    act(cx, song.handle, |w, cx| w.click("mcp-copy", cx));
    let config = cx.update(|cx| cx.read_from_clipboard().unwrap().text().unwrap());
    let config: Value = serde_json::from_str(&config).unwrap();
    let server = &config["mcpServers"]["foil"];
    let address = server["url"].as_str().unwrap();
    let address = address.strip_prefix("http://").unwrap();
    let (address, path) = address.split_once('/').unwrap();
    let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"session_summary","arguments":{}}}).to_string();
    let request = format!(
        "POST /{path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        server["headers"]["Authorization"].as_str().unwrap(),
        body.len()
    );
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(SHORT)).unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let (send, received) = async_channel::bounded(1);
    let reader = std::thread::spawn(move || {
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        send.send_blocking(response).unwrap();
    });
    cx.wait_for(song.handle, SHORT, |_, _| !received.is_empty())
        .await;
    reader.join().unwrap();
    let response = received.try_recv().unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.contains("Lead"), "{response}");

    let saved = cx.update(|_| {
        let settings = song.dir.path().join("settings.json");
        let text = std::fs::read_to_string(settings).unwrap();
        assert!(!text.contains(&song.vault.token().unwrap()));
        serde_json::from_str::<Value>(&text).unwrap()
    });
    let project = cx.update(|cx| song.view.read(cx).session.versions().project_id());
    assert_eq!(saved["external"]["enabled"], true);
    assert_eq!(saved["external"]["projects"], json!([project]));
    cx.update(|cx| {
        let app = song.view.read(cx);
        assert!(app.external.allows(project));
        assert!(!app.external.allows(uuid::Uuid::new_v4()));
    });
}
