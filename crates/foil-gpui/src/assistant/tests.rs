use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    time::Duration,
};

use foil_ai::provider::{AuthMethod, ConnectionProfile, ProviderId};
use foil_audio::{AudioEngine, ManualOutput};
use foil_project::{
    review::music::{MusicChangeKey, NoteProperty},
    session::{
        ChannelId, ClipId, Command, Material,
        editing::Selection,
        midi::{
            MidiChange, MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, MidiRecordedPass,
            NoteInput,
        },
    },
    time::MIDI_PPQ,
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, ElementId, ElementInputHandler, Entity, Focusable,
    ScrollDelta, TestAppContext, Window, point, px,
    test::{TestAppContextExt, TestInput, TestQueryExt, TestWindowExt},
};
use serde_json::{Value, json};

use crate::{
    FoilApp, SessionMode, document::RecoveryDir, layout::Side, preferences::Preferences,
    tests::open_mode,
};

mod external;
mod mix;

const SHORT: Duration = Duration::from_secs(2);
const AGENT: usize = foil_ai::tools::PermissionMode::Agent as usize;

pub(crate) struct WireRequest {
    pub(crate) payload: Value,
    stream: TcpStream,
}

impl WireRequest {
    pub(crate) fn reply(self, output: Value) {
        self.respond(output).unwrap();
    }

    pub(crate) fn user_payload(&self) -> &str {
        self.payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "user")
            .and_then(|message| message["content"].as_str())
            .expect("fixture needs the approved user message")
    }

    fn respond(mut self, message: Value) -> std::io::Result<()> {
        let finish = if message["tool_calls"].is_array() {
            "tool_calls"
        } else {
            "stop"
        };
        let body = json!({"choices":[{"index":0,"finish_reason":finish,"message":message}],"usage":{"prompt_tokens":55,"completion_tokens":21}}).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        self.stream.write_all(response.as_bytes())
    }
}

fn read_wire(stream: TcpStream) -> WireRequest {
    stream.set_read_timeout(Some(SHORT)).unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("POST /v1/chat/completions "));
    let mut length = None;
    loop {
        line.clear();
        let read = reader.read_line(&mut line).unwrap();
        assert_ne!(read, 0, "truncated request headers");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse().unwrap());
        }
    }
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).unwrap();
    WireRequest {
        payload: serde_json::from_slice(&bytes).unwrap(),
        stream: reader.into_inner(),
    }
}

pub(crate) struct Fixture {
    requests: async_channel::Receiver<WireRequest>,
    profile: ConnectionProfile,
    address: std::net::SocketAddr,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.requests.close();
        if let Some(server) = self.server.take() {
            if let Err(error) = TcpStream::connect(self.address)
                && !server.is_finished()
            {
                panic!("could not shut down fixture: {error}");
            }
            server.join().unwrap();
        }
    }
}

impl Fixture {
    pub(crate) fn start() -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut profile = ConnectionProfile::new(
            ProviderId::OpenAiCompatible,
            "Local fixture".into(),
            AuthMethod::Local,
        );
        let address = server.local_addr().unwrap();
        profile.base_url = Some(format!("http://{address}/v1"));
        profile.model = Some("fixture-piano".into());
        let (send, requests) = async_channel::bounded(8);
        let server = std::thread::spawn(move || {
            for stream in server.incoming() {
                if send.is_closed() || send.send_blocking(read_wire(stream.unwrap())).is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            profile,
            address,
            server: Some(server),
        }
    }

    pub(crate) fn configure(&self, dir: &Path, cx: &mut TestAppContext) {
        // The real provider Tokio runtime wakes GPUI from its worker thread.
        // Replies are released by the test, not by wall-clock timing.
        cx.executor().allow_parking();
        configure_profile(dir, &self.profile, cx);
    }

    pub(crate) async fn receive(
        &self,
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
    ) -> WireRequest {
        cx.wait_for(handle, SHORT, |_, _| !self.requests.is_empty())
            .await;
        self.requests.try_recv().unwrap()
    }
}

fn configure_profile(dir: &Path, profile: &ConnectionProfile, cx: &mut TestAppContext) {
    let settings = dir.join("settings.json");
    std::fs::write(&settings, json!({"version":2,"language":"en","theme":"dark","light":"light","dark":"dark","connections":{"profiles":[profile],"selected":profile.id}}).to_string()).unwrap();
    cx.update(|cx| {
        cx.set_global(Preferences::load(Some(settings), Some("en")));
        cx.set_global(RecoveryDir(Some(dir.join("recovery"))));
    });
}

async fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    cx.update(crate::initialize).unwrap();
    let (engine, output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (handle, view) =
        open_mode(cx, 1440., 900., SessionMode::ManualAudio(Box::new(engine))).await;
    act(cx, handle, |window, cx| {
        view.update(cx, |app, cx| app.side(Some(Side::Assistant), window, cx))
    });
    (handle, view, output)
}

fn act<T>(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    run: impl FnOnce(&mut Window, &mut App) -> T,
) -> T {
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        run(window, cx)
    })
    .unwrap()
}

pub(crate) fn reveal(window: &mut Window, id: impl Into<ElementId>, cx: &mut App) {
    let viewport = window.find("assistant-scroll").bounds();
    let target = window.find(id).bounds().center();
    if target.y <= viewport.top() || target.y >= viewport.bottom() {
        window.scroll(
            "assistant-scroll",
            ScrollDelta::Pixels(point(px(0.), viewport.center().y - target.y)),
            cx,
        );
    }
}

fn disclose(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    view: &Entity<FoilApp>,
    mode: usize,
    text: &str,
) {
    act(cx, handle, |window, cx| {
        if view.read(cx).assistant.mode as usize != mode {
            reveal(window, ("assistant-mode", mode), cx);
            window.click(("assistant-mode", mode), cx);
        }
        view.update(cx, |app, cx| {
            app.assistant
                .draft()
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx))
        });
        window.click("assistant-confirm-scope", cx);
    });
    cx.run_until_parked();
}

fn send(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    act(cx, handle, |window, cx| {
        assert!(
            window
                .find("assistant-disclosure-provider")
                .label()
                .unwrap()
                .contains("fixture-piano")
        );
        if window.try_find("assistant-cost-consent").is_some() {
            window.click("assistant-cost-consent", cx);
        }
        window.click("assistant-send", cx);
    });
}

fn prompt(cx: &mut TestAppContext, handle: AnyWindowHandle, view: &Entity<FoilApp>, mode: usize) {
    disclose(cx, handle, view, mode, "Compose eight bars in B-flat major");
    send(cx, handle);
}

fn proposal(note: Value) -> Value {
    tool_reply(
        "A soft opening on piano.",
        [(
            "create_instrument_clip",
            json!({"start_pulse":0,"length_pulses":32*MIDI_PPQ,"notes":[note],"cc":[]}),
        )],
    )
}

fn note() -> Value {
    json!({"channel":0,"pitch":70,"start_pulse":0,"duration_pulses":MIDI_PPQ,"velocity":80})
}

pub(crate) fn tool_reply<'a>(
    text: &str,
    calls: impl IntoIterator<Item = (&'a str, Value)>,
) -> Value {
    let tool_calls = calls
        .into_iter()
        .enumerate()
        .map(|(index, (name, args))| {
            json!({
                "id": format!("fixture-call-{index}"),
                "type": "function",
                "function": { "name": name, "arguments": args.to_string() },
            })
        })
        .collect::<Vec<_>>();
    json!({ "role": "assistant", "content": text, "tool_calls": tool_calls })
}

fn patch(
    clip: ClipId,
    update_notes: Vec<Value>,
    insert_notes: Vec<Value>,
    insert_cc: Vec<Value>,
    delete_ids: Vec<String>,
) -> (&'static str, Value) {
    let ClipId::Project(id) = clip else {
        panic!("fixture requires real clip");
    };
    (
        "edit_midi",
        json!({ "clip_id": id.to_string(), "insert_notes": insert_notes, "insert_cc": insert_cc, "update_notes": update_notes, "update_cc": [], "delete_ids": delete_ids }),
    )
}

fn answer(calls: Vec<(&'static str, Value)>) -> Value {
    tool_reply("Review the changes.", calls)
}

fn add_fixture_tracks(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> (ClipId, ChannelId) {
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            let edit = MidiEdit::new(
                &app.session,
                vec![
                    MidiOp::AddTrack {
                        name: "PRIVATE-PIANO-NAME".into(),
                        clips: vec![MidiClipInput::new(
                            "PRIVATE-CLIP-NAME",
                            0,
                            32 * MIDI_PPQ,
                            vec![
                                NoteInput::new(0, 70, 0, MIDI_PPQ, 80),
                                NoteInput::new(0, 72, MIDI_PPQ, MIDI_PPQ, 85),
                            ],
                            Vec::new(),
                        )],
                    },
                    MidiOp::AddTrack {
                        name: "Unrelated recording".into(),
                        clips: Vec::new(),
                    },
                ],
            );
            app.execute(Command::Midi(edit), w, cx);
            let clip = app.session.clips()[0].id();
            app.set_clip_selection(Some(Selection::Clips(vec![clip])), Some(clip), w, cx);
            app.assistant_scope_selection(w, cx);
            (clip, app.session.channels()[1].id())
        })
    })
}

fn update_velocity(
    phrase: &foil_project::session::midi::MidiPhrase,
    index: usize,
    velocity: u8,
) -> Value {
    let note = phrase.notes()[index];
    json!({"id": note.id.0.to_string(), "channel":note.channel, "pitch":note.pitch, "start_pulse":note.start_pulse, "duration_pulses":note.duration_pulses, "velocity":velocity})
}

fn notes(app: &FoilApp, clip: ClipId) -> &foil_project::session::midi::MidiPhrase {
    let Material::Midi(phrase) = app.session.clip(clip).unwrap().material() else {
        panic!("expected MIDI");
    };
    phrase
}

fn apply_has_primary_fill(window: &Window, cx: &App) -> bool {
    let button = window
        .find("assistant-apply")
        .bounds()
        .scale(window.scale_factor());
    let accent = gpui_kit::Background::from(crate::theme::palette(cx).accent);
    window
        .painted_quads()
        .iter()
        .any(|quad| quad.bounds == button && quad.background == accent)
}

fn hear_preview(cx: &mut TestAppContext, handle: AnyWindowHandle, output: &mut ManualOutput) {
    act(cx, handle, |w, cx| {
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        reveal(w, "audition-b", cx);
        w.click("audition-b", cx);
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        assert_eq!(w.find("audition-listen").label(), Some("Listen"));
        w.click("audition-listen", cx);
        assert_eq!(w.find("audition-listen").label(), Some("Stop"));
    });
    let mut samples = [0.; 2048];
    let heard = (0..4).any(|_| {
        for _ in 0..8 {
            if !output.pump() {
                break;
            }
        }
        output.render(&mut samples, 2);
        samples.iter().any(|v| v.abs() > 0.001)
    });
    assert!(heard, "preview output remained silent");
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
}

async fn wait_for_status(cx: &mut TestAppContext, handle: AnyWindowHandle, status: &str) {
    cx.wait_for(handle, SHORT, |w, _| {
        w.find("assistant-status").label() == Some(status)
    })
    .await;
}

#[gpui_kit::test]
async fn assistant_default_tempo_follows_the_song_until_the_user_edits_it(cx: &mut TestAppContext) {
    use foil_ai::coordinator::Targets;
    use foil_project::session::versions::{VersionFrom, VersionOp};

    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    cx.update(crate::initialize).unwrap();
    let (engine, _output) = AudioEngine::with_manual_output(48_000).unwrap();
    let (handle, view) =
        open_mode(cx, 1440., 900., SessionMode::ManualAudio(Box::new(engine))).await;
    let main = cx.update(|cx| view.read(cx).session.versions().active_branch());
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            app.request_version(
                VersionOp::CreateBranch {
                    name: "Original tempo".into(),
                    from: VersionFrom::Working,
                    switch: false,
                },
                w,
                cx,
            )
            .unwrap_or_else(|notice| panic!("{}", notice.render(cx)));
        });
    });
    cx.run_until_parked();
    let original = cx.update(|cx| {
        view.read(cx)
            .session
            .versions()
            .branches()
            .find(|branch| branch.name() == "Original tempo")
            .unwrap()
            .id()
    });
    act(cx, handle, |w, cx| {
        w.click("tempo", cx);
        w.input("92", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, handle, |w, cx| {
        assert_eq!(view.read(cx).session.tempo().initial_rate().bpm(), 92.);
        w.click("view", cx);
        let mut menu = w.within("popup-menu");
        let item = menu
            .find_by_label("Assistant")
            .path()
            .last()
            .unwrap()
            .clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
    act(cx, handle, |w, _| {
        assert_eq!(w.find("assistant-tempo").value(), Some("92"));
    });
    disclose(cx, handle, &view, AGENT, "Compose eight bars.");
    act(cx, handle, |w, cx| {
        assert_eq!(
            w.find("assistant-disclosure-scope").label(),
            Some("New Foil Piano · Pulses [0, 30720) · 4/4 · 92 BPM"),
        );
        let app = view.read(cx);
        let music = app.assistant.coordinator.disclosure().unwrap().music;
        assert!(matches!(
            music.targets,
            Targets::NewInstrument { tempo_bpm: None }
        ));
        w.click("assistant-edit-request", cx);
        w.click("undo", cx);
        assert_eq!(w.find("assistant-tempo").value(), Some("120"));
        w.click("redo", cx);
        assert_eq!(w.find("assistant-tempo").value(), Some("92"));
    });

    let change_branch = |cx: &mut TestAppContext, id| {
        act(cx, handle, |w, cx| {
            view.update(cx, |app, cx| {
                app.request_version(VersionOp::Switch(id), w, cx)
                    .unwrap_or_else(|notice| panic!("{}", notice.render(cx)));
            });
        });
        cx.run_until_parked();
        act(cx, handle, |w, cx| {
            assert_eq!(view.read(cx).session.versions().active_branch(), id);
            reveal(w, "assistant-target", cx);
            w.click("assistant-target", cx);
            let mut menu = w.within("popup-menu");
            let item = menu
                .find_by_label("New Foil Piano")
                .path()
                .last()
                .unwrap()
                .clone();
            menu.click(item, cx);
        });
        cx.run_until_parked();
    };
    change_branch(cx, original);
    act(cx, handle, |w, cx| {
        reveal(w, "assistant-tempo", cx);
        assert_eq!(w.find("assistant-tempo").value(), Some("120"));
        w.click("assistant-tempo", cx);
        w.press("secondary-a", cx);
        // Re-enter the same number; it is now an explicit override, not a default.
        w.input("120", cx);
    });
    change_branch(cx, main);
    act(cx, handle, |w, cx| {
        assert_eq!(view.read(cx).session.tempo().initial_rate().bpm(), 92.);
        assert_eq!(w.find("assistant-tempo").value(), Some("120"));
    });
    disclose(
        cx,
        handle,
        &view,
        AGENT,
        "Compose eight bars at the requested tempo.",
    );
    act(cx, handle, |w, cx| {
        assert_eq!(
            w.find("assistant-disclosure-scope").label(),
            Some("New Foil Piano · Pulses [0, 30720) · 4/4 · 120 BPM"),
        );
        let app = view.read(cx);
        let music = app.assistant.coordinator.disclosure().unwrap().music;
        assert!(matches!(
            music.targets,
            Targets::NewInstrument {
                tempo_bpm: Some(120)
            }
        ));
    });
    send(cx, handle);
    fixture.receive(cx, handle).await.reply(proposal(note()));
    wait_for_status(cx, handle, "Proposal ready for review").await;
    cx.update(|cx| {
        let app = view.read(cx);
        let review = app.assistant.review.as_ref().unwrap();
        let candidate = review.proposal().candidate_with(review.checked()).unwrap();
        assert_eq!(candidate.tempo().initial_rate().bpm(), 120.);
        assert_eq!(app.session.tempo().initial_rate().bpm(), 92.);
    });
}

#[gpui_kit::test]
async fn assistant_applies_only_the_auditioned_eight_bar_piano_as_one_edit(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, mut output) = open(cx).await;
    prompt(cx, handle, &view, AGENT);
    let wire = fixture.receive(cx, handle).await;
    let sent = wire.payload.to_string();
    assert!(wire.payload.get("response_format").is_none());
    assert!(
        wire.payload["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| { tool["function"]["name"] == "create_instrument_clip" })
    );
    assert!(sent.contains("Compose eight bars in B-flat major"));
    assert!(sent.contains("30720"));
    assert!(!sent.contains(dir.path().to_str().unwrap()));
    assert!(!sent.contains("Local fixture"));
    cx.update(|cx| {
        assert!(view.read(cx).session.clips().is_empty());
        assert!(dir.path().join("recovery/untitled.foil-recovery").is_file());
    });
    let mut tool_only = proposal(note());
    tool_only["content"] = json!(" \n");
    wire.reply(tool_only);
    cx.wait_for(handle, SHORT, |w, _| w.try_find("audition-match").is_some())
        .await;
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-review-explanation").is_none());
        assert!(!apply_has_primary_fill(w, cx));
    });
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| {
        assert!(view.read(cx).comparison_heard_b());
        assert!(
            apply_has_primary_fill(w, cx),
            "auditioned Apply must paint the primary fill"
        );
        w.click("assistant-apply", cx);
        assert_eq!(
            view.read(cx).session.clips()[0].pulse_range(),
            Some(0..32 * MIDI_PPQ)
        );
        assert!(
            matches!(view.read(cx).session.clips()[0].material(), Material::Midi(phrase) if phrase.notes()[0].pitch == 70)
        );
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        assert!(view.read(cx).session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn assistant_prompt_keys_preserve_newlines_text_undo_and_ime(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    let submit = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    act(cx, handle, |w, cx| {
        let draft = view.read(cx).assistant.draft().clone();
        draft.update(cx, |draft, cx| draft.focus(w, cx));
        w.input("Make a piano phrase", cx);
        w.press("enter", cx);
        assert!(draft.read(cx).value().contains('\n'));
        w.press("secondary-z", cx);
        assert!(!draft.read(cx).value().contains('\n'));
        w.input("!", cx);
        let bounds = w.find_by_label("Your request").bounds();
        let handler = ElementInputHandler::new(bounds, draft.clone());
        let mut ime = TestInput::new(handler, w);
        ime.compose_text(None, "한", Some(0..1), cx);
        assert!(draft.read(cx).is_composing());
        w.press(submit, cx);
        assert!(w.try_find("assistant-disclosure").is_none());
        let mut ime = TestInput::new(ElementInputHandler::new(bounds, draft), w);
        ime.commit_text("한", cx);
        w.press(submit, cx);
        assert!(w.try_find("assistant-disclosure").is_some());
    });
    assert!(fixture.requests.is_empty());
}

#[gpui_kit::test]
async fn tab_leaves_the_assistant_prompt_without_changing_it(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    act(cx, handle, |w, cx| {
        let draft = view.read(cx).assistant.draft().clone();
        let prompt = draft.focus_handle(cx);
        draft.update(cx, |draft, cx| draft.focus(w, cx));
        w.input("Make a piano phrase", cx);
        w.press("enter", cx);
        w.input("in C", cx);

        w.press("tab", cx);
        assert_eq!(w.find("assistant-confirm-scope").focused(), Some(true));
        w.press("shift-tab", cx);
        assert!(prompt.is_focused(w));
        w.press("shift-tab", cx);
        assert!(!prompt.is_focused(w));
        w.press("tab", cx);
        assert!(prompt.is_focused(w));

        w.press("secondary-a", cx);
        w.press("tab", cx);
        assert_eq!(w.find("assistant-confirm-scope").focused(), Some(true));
        assert_eq!(draft.read(cx).value(), "Make a piano phrase\nin C");
    });
}

#[gpui_kit::test]
async fn assistant_readonly_modes_reject_writes_before_any_additional_calls(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    for mode in [
        foil_ai::tools::PermissionMode::Ask,
        foil_ai::tools::PermissionMode::Plan,
        foil_ai::tools::PermissionMode::Review,
    ] {
        act(cx, handle, |w, cx| {
            if w.try_find("assistant-model-selector").is_none() {
                w.click("assistant-request-settings", cx);
            }
        });
        prompt(cx, handle, &view, mode as usize);
        fixture.receive(cx, handle).await.reply(proposal(note()));
        wait_for_status(cx, handle, "Request failed").await;
        assert!(fixture.requests.is_empty());
        cx.update(|cx| assert!(view.read(cx).session.clips().is_empty()));
    }
}

#[gpui_kit::test]
async fn assistant_sends_only_verified_scoped_reads_back_to_the_same_model(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    let (clip, _) = add_fixture_tracks(cx, handle, &view);
    let ClipId::Project(id) = clip else {
        panic!("expected real MIDI clip");
    };
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            app.assistant
                .scope
                .start
                .update(cx, |input, cx| input.set_value(MIDI_PPQ.to_string(), w, cx));
            app.assistant.scope.end.update(cx, |input, cx| {
                input.set_value((2 * MIDI_PPQ).to_string(), w, cx)
            });
        });
    });
    disclose(
        cx,
        handle,
        &view,
        foil_ai::tools::PermissionMode::Ask as usize,
        "이 구간을 알려 줘.",
    );
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    let mut reply = tool_reply(
        "Checking the scoped passage.",
        [
            ("session_summary", json!({})),
            (
                "read_midi",
                json!({"clip_id":id.to_string(),"start_pulse":MIDI_PPQ,"end_pulse":2*MIDI_PPQ}),
            ),
            (
                "measure_range",
                json!({"start_pulse":MIDI_PPQ,"end_pulse":2*MIDI_PPQ}),
            ),
        ],
    );
    reply["reasoning_content"] = json!("fixture reasoning");
    first.reply(reply);
    let second = fixture.receive(cx, handle).await;
    let messages = second.payload["messages"].as_array().unwrap();
    let tool_turn = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    let replayed = tool_turn["tool_calls"].as_array().unwrap();
    assert_eq!(tool_turn["reasoning_content"], "fixture reasoning");
    let results = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 3);
    assert_eq!(replayed.len(), results.len());
    for (call, result) in replayed.iter().zip(&results) {
        assert_eq!(call["id"], result["tool_call_id"]);
    }
    let midi = results[1]["content"].as_str().unwrap();
    assert!(midi.contains("\"pitch\":72"));
    assert!(!midi.contains("\"pitch\":70"));
    assert!(
        results[2]["content"]
            .as_str()
            .unwrap()
            .contains("\"true_peak_dbtp\":")
    );
    let payload = second.payload.to_string();
    assert!(!payload.contains("PRIVATE-PIANO-NAME"));
    assert!(!payload.contains("PRIVATE-CLIP-NAME"));
    second.reply(json!({"role":"assistant","content":"이 구간에는 한 음이 있어요."}));
    wait_for_status(cx, handle, "Ready").await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(
            app.assistant.conversation[0].reply.as_deref(),
            Some("이 구간에는 한 음이 있어요.")
        );
        assert_eq!(notes(app, clip).notes().len(), 2);
    });
    assert!(fixture.requests.is_empty());
}

#[gpui_kit::test]
async fn assistant_replies_load_no_images_and_open_only_web_links(cx: &mut TestAppContext) {
    use gpui_kit::http_client::FakeHttpClient;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let fetched = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&fetched);
    let client = FakeHttpClient::create(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        async { Err(std::io::Error::other("no network").into()) }
    });
    cx.update(|cx| cx.set_http_client(client));
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    add_fixture_tracks(cx, handle, &view);
    let ask = foil_ai::tools::PermissionMode::Ask as usize;
    disclose(cx, handle, &view, ask, "Where can I read more?");
    send(cx, handle);
    // One line each, which Markdown alone would join.
    fixture.receive(cx, handle).await.reply(json!({
        "role": "assistant",
        "content": "[local](file:///etc/hosts)\n\
            ![cover](https://example.com/cover.png)\n\
            [guide](https://example.com/guide)",
    }));
    wait_for_status(cx, handle, "Ready").await;

    let reply = ElementId::from(("assistant-reply", 0_usize));
    let bottom = act(cx, handle, |w, cx| {
        reveal(w, reply.clone(), cx);
        w.click_at(reply.clone(), point(px(8.), px(8.)), cx);
        w.find(reply.clone()).bounds().size.height - px(8.)
    });
    assert_eq!(cx.opened_url(), None);
    act(cx, handle, |w, cx| {
        w.click_at(reply, point(px(8.), bottom), cx)
    });
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.com/guide")
    );
    assert_eq!(fetched.load(Ordering::Relaxed), 0);
}

#[test]
fn only_lines_outside_fenced_code_end_with_a_hard_break() {
    for (text, expected) in [
        ("a\nb", "a  \nb"),
        ("```\na \\\n```\nb\nc", "```\na \\\n```\nb  \nc"),
        (
            "1. ```sh\n   a\n   ```\nb\nc",
            "1. ```sh\n   a\n   ```\nb  \nc",
        ),
        ("> ~~~\n> ```\n> ~~~\nb\nc", "> ~~~\n> ```\n> ~~~\nb  \nc"),
        ("````\n```\na\n````\nb\nc", "````\n```\na\n````\nb  \nc"),
        ("```a``` b\nc", "```a``` b  \nc"),
        ("```\na", "```\na"),
    ] {
        assert_eq!(super::view::markdown_lines(text), expected, "{text:?}");
    }
}

#[gpui_kit::test]
async fn assistant_replies_copy_code_as_written(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    add_fixture_tracks(cx, handle, &view);
    let ask = foil_ai::tools::PermissionMode::Ask as usize;
    disclose(cx, handle, &view, ask, "How do I convert it?");
    send(cx, handle);
    let code = "ffmpeg -i in.wav \\\n  -ar 48000 \\\n  out.wav";
    fixture.receive(cx, handle).await.reply(json!({
        "role": "assistant",
        "content": format!("Run this:\n\n```sh\n{code}\n```"),
    }));
    wait_for_status(cx, handle, "Ready").await;

    let reply = ElementId::from(("assistant-reply", 0_usize));
    act(cx, handle, |w, cx| {
        reveal(w, reply.clone(), cx);
        w.click_at(reply, point(px(8.), px(8.)), cx);
        w.press("secondary-a", cx);
        w.press("secondary-c", cx);
    });
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(
        copied.as_deref().is_some_and(|text| text.contains(code)),
        "{copied:?}"
    );
}

#[gpui_kit::test]
async fn assistant_never_calls_a_provider_when_the_before_agent_checkpoint_cannot_publish(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let blocked = dir.path().join("not-a-folder");
    std::fs::write(&blocked, b"preserve").unwrap();
    cx.update(|cx| cx.set_global(RecoveryDir(Some(blocked.clone()))));
    let (handle, view, _) = open(cx).await;
    prompt(cx, handle, &view, AGENT);
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-notice").is_some()
    })
    .await;
    assert!(fixture.requests.is_empty());
    assert_eq!(std::fs::read(blocked).unwrap(), b"preserve");
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.versions().checkpoints().len(), 0);
        assert!(app.session.clips().is_empty());
        assert!(!app.assistant.draft().read(cx).value().is_empty());
    });
}

#[gpui_kit::test]
async fn assistant_rejects_an_invalid_second_tool_and_protected_or_out_of_range_events(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    let (clip, other) = add_fixture_tracks(cx, handle, &view);
    let (first, last, revision) = cx.update(|cx| {
        let app = view.read(cx);
        (
            update_velocity(notes(app, clip), 0, 60),
            notes(app, clip).notes()[1],
            app.session.revision(),
        )
    });
    let ChannelId::Track(other_id) = other else {
        panic!("expected recording track");
    };
    let add_clip = (
        "add_midi_clip",
        json!({"track_id":other_id.to_string(),"start_pulse":0,"length_pulses":32*MIDI_PPQ,"notes":[note()],"cc":[]}),
    );
    let invalid = [
        patch(
            clip,
            vec![first.clone()],
            vec![],
            vec![],
            vec![last.id.0.to_string()],
        ),
        patch(
            clip,
            vec![first.clone()],
            vec![
                json!({"channel":0,"pitch":73,"start_pulse":31*MIDI_PPQ,"duration_pulses":2*MIDI_PPQ,"velocity":70}),
            ],
            vec![],
            vec![],
        ),
        patch(
            clip,
            vec![first.clone()],
            vec![],
            vec![json!({"channel":0,"controller":64,"pulse":32*MIDI_PPQ,"value":127})],
            vec![],
        ),
    ];
    for rejected in invalid.into_iter().map(|call| vec![call]).chain([vec![
        patch(clip, vec![first], vec![], vec![], vec![]),
        add_clip,
    ]]) {
        act(cx, handle, |w, cx| {
            if w.try_find("assistant-model-selector").is_none() {
                w.click("assistant-request-settings", cx);
            }
            view.update(cx, |app, _| app.assistant.scope.protect_last = true);
        });
        prompt(cx, handle, &view, AGENT);
        let wire = fixture.receive(cx, handle).await;
        let payload = wire.payload.to_string();
        assert!(!payload.contains("PRIVATE-PIANO-NAME"));
        assert!(!payload.contains("PRIVATE-CLIP-NAME"));
        assert!(payload.contains("locked_events"));
        wire.reply(answer(rejected));
        wait_for_status(cx, handle, "Request failed").await;
        cx.update(|cx| {
            let app = view.read(cx);
            assert_eq!(app.session.revision(), revision);
            assert_eq!(notes(app, clip).notes()[0].velocity, 80);
            assert!(app.assistant.review.is_none());
        });
        assert!(fixture.requests.is_empty());
    }
    cx.update(|cx| assert_eq!(view.read(cx).session.versions().checkpoints().len(), 1));
}

#[gpui_kit::test]
async fn assistant_rejects_a_hard_cap_without_a_verified_cost_bound(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    // A fresh connection with no credential; this test cannot reach any provider.
    let mut profile = ConnectionProfile::new(
        ProviderId::OpenAi,
        "Billed fixture".into(),
        AuthMethod::ApiKey,
    );
    profile.model = Some("fixture-piano".into());
    configure_profile(dir.path(), &profile, cx);
    let (handle, view, _) = open(cx).await;
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            app.assistant
                .scope
                .budget
                .update(cx, |input, cx| input.set_value("0.02", w, cx))
        })
    });
    disclose(cx, handle, &view, AGENT, "This request has a hard cap.");
    send(cx, handle);
    act(cx, handle, |w, cx| {
        assert!(
            w.find("assistant-notice")
                .label()
                .unwrap()
                .contains("no verified cost bound")
        );
        assert_eq!(view.read(cx).session.versions().checkpoints().len(), 0);
    });
}

/// The app may drop the connection before a late reply is written. Windows can report that
/// as aborted rather than reset.
#[track_caller]
fn assert_sent_or_closed(sent: std::io::Result<()>) {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
    if let Err(error) = sent {
        assert!(
            matches!(
                error.kind(),
                BrokenPipe | ConnectionAborted | ConnectionReset
            ),
            "{error:?}"
        );
    }
}

#[gpui_kit::test]
async fn assistant_guards_stop_and_replaced_document_against_late_replies(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    prompt(cx, handle, &view, AGENT);
    let late = fixture.receive(cx, handle).await;
    act(cx, handle, |w, cx| w.click("assistant-stop", cx));
    assert_sent_or_closed(late.respond(proposal(note())));
    wait_for_status(cx, handle, "Request stopped").await;
    act(cx, handle, |w, cx| {
        assert!(view.read(cx).assistant.review.is_none());
        w.click("assistant-request-settings", cx);
    });
    prompt(cx, handle, &view, AGENT);
    let late = fixture.receive(cx, handle).await;
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            app.replace_session(foil_project::session::Session::empty(), None, w, cx)
        });
    });
    assert_sent_or_closed(late.respond(proposal(note())));
    wait_for_status(cx, handle, "Ready").await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert!(app.assistant.review.is_none());
        assert!(app.assistant.conversation.is_empty());
        assert!(app.session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn assistant_recompares_after_recording_and_undo_keeps_the_pass(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, mut output) = open(cx).await;
    let (clip, other) = add_fixture_tracks(cx, handle, &view);
    let (first, second, second_id) = cx.update(|cx| {
        let phrase = notes(view.read(cx), clip);
        (
            update_velocity(phrase, 0, 60),
            update_velocity(phrase, 1, 62),
            phrase.notes()[1].id,
        )
    });
    prompt(cx, handle, &view, AGENT);
    let wire = fixture.receive(cx, handle).await;
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            let pass = MidiRecordedPass::new(
                0,
                MIDI_PPQ,
                vec![NoteInput::new(0, 54, 0, MIDI_PPQ, 90)],
                Vec::new(),
            );
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::Record {
                    track: other,
                    pass,
                    mode: MidiRecordMode::Merge,
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
        })
    });
    wire.reply(answer(vec![patch(
        clip,
        vec![first, second],
        vec![],
        vec![],
        vec![],
    )]));
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-needs-review").is_some()
    })
    .await;
    act(cx, handle, |w, cx| {
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        w.click("assistant-recompare", cx);
    });
    cx.wait_for(handle, SHORT, |w, _| w.try_find("audition-match").is_some())
        .await;
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| {
        assert!(view.read(cx).comparison_heard_b());
        let row = crate::comparison::music_id(
            "music-check",
            MusicChangeKey::Note(second_id, NoteProperty::Velocity),
        );
        reveal(w, row.clone(), cx);
        assert_eq!(w.find(row.clone()).checked(), Some(true));
        w.click(row.clone(), cx);
        assert_eq!(w.find(row).checked(), Some(false));
        assert!(!view.read(cx).comparison_heard_b());
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
    });
    cx.wait_for(handle, SHORT, |w, _| w.try_find("audition-match").is_some())
        .await;
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| {
        w.click("assistant-apply", cx);
        let app = view.read(cx);
        assert_eq!(
            notes(app, clip)
                .notes()
                .iter()
                .map(|note| note.velocity)
                .collect::<Vec<_>>(),
            [60, 85]
        );
        assert!(
            app.session
                .clips()
                .iter()
                .any(|clip| clip.channel() == other)
        );
        w.click("assistant-discard", cx);
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        let app = view.read(cx);
        assert_eq!(
            notes(app, clip)
                .notes()
                .iter()
                .map(|note| note.velocity)
                .collect::<Vec<_>>(),
            [80, 85]
        );
        assert!(
            app.session
                .clips()
                .iter()
                .any(|clip| clip.channel() == other)
        );
    });
}

#[gpui_kit::test]
async fn assistant_invalid_follow_up_preserves_the_verified_candidate(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, mut output) = open(cx).await;
    prompt(cx, handle, &view, AGENT);
    fixture.receive(cx, handle).await.reply(proposal(note()));
    cx.wait_for(handle, SHORT, |w, _| w.try_find("audition-match").is_some())
        .await;
    let (clip, first_proposal) = cx.update(|cx| {
        let app = view.read(cx);
        let review = app.assistant.review.as_ref().unwrap();
        let preview = review.proposal().candidate_with(review.checked()).unwrap();
        (preview.clips()[0].id(), review.proposal().id())
    });
    disclose(cx, handle, &view, AGENT, "Make the same piano quieter.");
    send(cx, handle);
    let follow = fixture.receive(cx, handle).await;
    assert!(
        follow
            .payload
            .to_string()
            .contains("Make the same piano quieter.")
    );
    assert!(!follow.payload.to_string().contains("Compose eight bars"));
    follow.reply(answer(vec![patch(
        clip,
        vec![],
        vec![],
        vec![json!({"channel":0,"controller":64,"pulse":32*MIDI_PPQ,"value":127})],
        vec![],
    )]));
    wait_for_status(cx, handle, "Request failed").await;
    cx.update(|cx| {
        assert_eq!(
            view.read(cx)
                .assistant
                .review
                .as_ref()
                .unwrap()
                .proposal()
                .id(),
            first_proposal
        )
    });
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| {
        w.click("assistant-apply", cx);
        assert_eq!(notes(view.read(cx), clip).notes()[0].velocity, 80);
    });
}

#[gpui_kit::test]
async fn assistant_disconnect_cannot_deliver_a_reply_to_another_window(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    prompt(cx, handle, &view, AGENT);
    let wire = fixture.receive(cx, handle).await;
    let (other_handle, other) = cx
        .update(|cx| {
            gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| FoilApp::new(SessionMode::Audio, None, window, cx))
            })
        })
        .await
        .unwrap();
    act(cx, other_handle, |w, cx| {
        other.update(cx, |app, cx| app.side(Some(Side::Assistant), w, cx))
    });
    cx.update(|cx| {
        Preferences::connections(cx)
            .registry()
            .unwrap()
            .revoke_connection_access(fixture.profile.id)
            .unwrap();
    });
    assert_sent_or_closed(wire.respond(proposal(note())));
    wait_for_status(cx, handle, "Request stopped").await;
    cx.update(|cx| {
        assert!(view.read(cx).assistant.review.is_none());
        assert!(other.read(cx).assistant.review.is_none());
        assert!(other.read(cx).assistant.conversation.is_empty());
        assert!(other.read(cx).session.clips().is_empty());
    });
}

#[gpui_kit::test]
async fn assistant_same_note_conflict_keeps_the_original_proposal_on_a_new_branch(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _) = open(cx).await;
    let (clip, _) = add_fixture_tracks(cx, handle, &view);
    let proposal = cx.update(|cx| {
        let phrase = notes(view.read(cx), clip);
        answer(vec![patch(
            clip,
            vec![update_velocity(phrase, 0, 60)],
            vec![],
            vec![],
            vec![],
        )])
    });
    prompt(cx, handle, &view, AGENT);
    let wire = fixture.receive(cx, handle).await;
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            let note = notes(app, clip).notes()[0];
            let edit = MidiEdit::new(
                &app.session,
                vec![MidiOp::Patch {
                    clip,
                    changes: vec![MidiChange::UpdateNote(
                        note.id,
                        NoteInput::new(
                            note.channel,
                            note.pitch,
                            note.start_pulse,
                            note.duration_pulses,
                            100,
                        ),
                    )],
                }],
            );
            app.execute(Command::Midi(edit), w, cx);
        })
    });
    wire.reply(proposal);
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-needs-review").is_some()
    })
    .await;
    act(cx, handle, |w, cx| {
        w.click("assistant-recompare", cx);
        assert!(w.try_find(("assistant-exclude-group", 1_usize)).is_some());
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
        w.click("assistant-keep", cx);
        w.click("assistant-branch-name", cx);
        w.input("Original assistant proposal", cx);
        w.click("assistant-keep-confirm", cx);
    });
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-notice").is_some_and(|notice| {
            notice.label() == Some("Selected changes saved on a separate branch")
        })
    })
    .await;
    cx.update(|cx| {
        let app = view.read(cx);
        assert_eq!(app.session.versions().current().name(), "main");
        assert_eq!(notes(app, clip).notes()[0].velocity, 100);
        let branch = app
            .session
            .versions()
            .branches()
            .find(|branch| branch.name() == "Original assistant proposal")
            .unwrap();
        let snapshot = branch.working().unwrap().open();
        let Material::Midi(phrase) = snapshot.clip(clip).unwrap().material() else {
            panic!("expected piano");
        };
        assert_eq!(phrase.notes()[0].velocity, 60);
    });
}
