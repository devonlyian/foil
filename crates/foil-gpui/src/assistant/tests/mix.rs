use foil_ai::{coordinator::ContentCategory, tools::PermissionMode};

use super::*;
use crate::{
    messages::{Locale, analysis as analysis_messages},
    tests::audio::analysis::{ANALYSIS, import_tracks, steady, tone},
};

const ASK: usize = PermissionMode::Ask as usize;
/// Eight seconds at 120 BPM.
const SONG_PULSES: u64 = 16 * MIDI_PPQ;

/// Opens the Assistant with Quiet, which Loud covers from the fourth second on.
async fn open_mix(
    cx: &mut TestAppContext,
    dir: &Path,
) -> (AnyWindowHandle, Entity<FoilApp>, ManualOutput) {
    let (handle, view, output) = open(cx).await;
    let files = [steady(dir, "Quiet.wav"), tone(dir, "Loud.wav")];
    import_tracks(cx, handle, &view, &files);
    choose(cx, handle, "assistant-target", "Whole mix");
    (handle, view, output)
}

fn choose(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str, item: &str) {
    act(cx, handle, |w, cx| {
        reveal(w, id, cx);
        w.click(id, cx);
        let mut menu = w.within("popup-menu");
        let item = menu.find_by_label(item).path().last().unwrap().clone();
        menu.click(item, cx);
    });
    cx.run_until_parked();
}

fn analyze_call(start: u64, end: u64) -> (&'static str, Value) {
    ("analyze_mix", json!({"start_pulse":start,"end_pulse":end}))
}

/// The next request, which follows an analysis.
async fn receive_measured(
    fixture: &Fixture,
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
) -> WireRequest {
    cx.wait_for(handle, ANALYSIS, |_, _| !fixture.requests.is_empty())
        .await;
    fixture.requests.try_recv().unwrap()
}

/// What the tools returned, in the order of the calls.
fn results(wire: &WireRequest) -> Vec<Value> {
    wire.payload["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect()
}

fn named<'a>(mixer: &'a Value, name: &str) -> &'a Value {
    let mut channels = mixer["channels"].as_array().unwrap().iter();
    channels.find(|channel| channel["name"] == name).unwrap()
}

fn measured<'a>(analysis: &'a Value, channel: &Value) -> &'a Value {
    let mut channels = analysis["channels"].as_array().unwrap().iter();
    let id = &channel["channel_id"];
    channels
        .find(|channel| channel["channel_id"] == *id)
        .unwrap()
}

#[gpui_kit::test]
async fn assistant_reads_the_mixer_and_measures_the_whole_mix(cx: &mut TestAppContext) {
    use ContentCategory as Content;

    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    let state = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let session = &view.read(cx).session;
            (session.revision(), session.history().past().len())
        })
    };
    let before = state(cx);
    act(cx, handle, |w, _| {
        assert_eq!(
            w.find("assistant-mix-range").label(),
            Some("Range: Whole song")
        );
        for id in ["assistant-range-start", "assistant-locks", "assistant-key"] {
            assert!(w.try_find(id).is_none(), "{id}");
        }
    });
    disclose(cx, handle, &view, ASK, "Why is Quiet buried?");
    act(cx, handle, |w, cx| {
        assert_eq!(
            w.find("assistant-disclosure-scope").label(),
            Some("Whole mix · Pulses [0, 15360) · 4/4 · 120 BPM")
        );
        let disclosure = view.read(cx).assistant.coordinator.disclosure().unwrap();
        assert_eq!(
            disclosure.categories,
            [
                Content::Request,
                Content::TempoMeterAndRange,
                Content::MixerAndAnalysis
            ]
        );
    });
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    assert!(!first.payload.to_string().contains("Loud"));
    first.reply(tool_reply(
        "",
        [
            ("read_mixer", json!({})),
            analyze_call(0, SONG_PULSES),
            analyze_call(0, SONG_PULSES / 2),
        ],
    ));

    let second = receive_measured(&fixture, cx, handle).await;
    let answers = results(&second);
    let [mixer, whole, first_half] = answers.as_slice() else {
        panic!("one result for each call: {answers:?}");
    };
    let (quiet, loud) = (named(mixer, "Quiet"), named(mixer, "Loud"));
    let master = named(mixer, "Master");
    for channel in [quiet, loud] {
        assert_eq!(channel["kind"], "audio");
        assert_eq!(channel["gain_db"], 0.);
        assert_eq!(channel["heard"], true);
        assert_eq!(channel["output_id"], master["channel_id"]);
        assert_eq!(channel["effects"], json!([]));
    }
    assert_eq!(master["output_id"], Value::Null);
    let masking = &measured(whole, quiet)["masking"];
    assert_eq!(masking["masked_percent"], 50);
    assert_eq!(
        masking["by"],
        json!([{"channel_id":loud["channel_id"],"percent":50}])
    );
    let passages = masking["passages"].as_array().unwrap();
    let start = passages[0]["start_pulse"].as_u64().unwrap();
    assert!(start.abs_diff(SONG_PULSES / 2) < 200, "{start}");
    assert_eq!(passages[0]["channel_id"], loud["channel_id"]);
    assert_eq!(measured(whole, loud)["true_peak_dbtp"], -23.);
    assert_eq!(measured(whole, master)["masking"], Value::Null);
    assert_eq!(first_half["end_pulse"], SONG_PULSES / 2);
    assert_eq!(measured(first_half, quiet)["masking"]["masked_percent"], 0);
    assert_eq!(measured(first_half, loud)["true_peak_dbtp"], -43.);

    second.reply(json!({"role":"assistant","content":"Loud covers Quiet."}));
    wait_for_status(cx, handle, "Ready").await;
    act(cx, handle, |w, _| {
        assert_eq!(
            w.find("assistant-tools").label(),
            Some("Read mixer · Analyze mix locally · Analyze mix locally")
        );
    });
    assert_eq!(state(cx), before);
}

#[gpui_kit::test]
async fn assistant_measures_only_the_loop_of_the_mix(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    // Loud is loud from the ninth beat on.
    act(cx, handle, |_, cx| {
        view.update(cx, |app, cx| app.set_audio_loop_beats(9., 16., cx))
    });
    act(cx, handle, |w, cx| {
        reveal(w, "assistant-mix-range", cx);
        w.click("assistant-mix-range", cx);
        w.press("down", cx);
        w.press("down", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    disclose(cx, handle, &view, ASK, "Why is Quiet buried?");
    act(cx, handle, |w, _| {
        assert_eq!(
            w.find("assistant-disclosure-scope").label(),
            Some("Whole mix · Pulses [8640, 15360) · 4/4 · 120 BPM")
        );
    });
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    first.reply(tool_reply(
        "",
        [
            ("read_mixer", json!({})),
            analyze_call(9 * MIDI_PPQ, SONG_PULSES),
        ],
    ));
    let second = receive_measured(&fixture, cx, handle).await;
    let answers = results(&second);
    let quiet = measured(&answers[1], named(&answers[0], "Quiet"));
    assert_eq!(quiet["masking"]["masked_percent"], 100);
}

#[gpui_kit::test]
async fn assistant_never_measures_the_mix_outside_the_approved_range(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    disclose(cx, handle, &view, ASK, "Why is Quiet buried?");
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    first.reply(tool_reply(
        "",
        [
            ("read_mixer", json!({})),
            analyze_call(0, SONG_PULSES + MIDI_PPQ),
        ],
    ));
    wait_for_status(cx, handle, "Request failed").await;
    assert!(fixture.requests.is_empty());
}

#[gpui_kit::test]
async fn assistant_discloses_nothing_about_a_mix_that_cannot_be_measured(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open(cx).await;
    let refused = |cx: &mut TestAppContext, notice: crate::messages::Message| {
        disclose(cx, handle, &view, ASK, "Is it too loud?");
        act(cx, handle, |w, _| {
            assert!(w.try_find("assistant-disclosure").is_none());
            assert_eq!(
                w.find("assistant-notice").label(),
                Some(notice.in_locale(Locale::En))
            );
        });
    };
    choose(cx, handle, "assistant-target", "Whole mix");
    refused(cx, analysis_messages::EMPTY);

    import_tracks(cx, handle, &view, &[steady(dir.path(), "Quiet.wav")]);
    let mute = |cx: &mut TestAppContext| {
        act(cx, handle, |w, cx| {
            view.update(cx, |app, cx| {
                app.execute(Command::Mute(ChannelId::Master), w, cx)
            });
        });
    };
    mute(cx);
    refused(cx, analysis_messages::MASTER_MUTED);
    mute(cx);
    disclose(cx, handle, &view, ASK, "Is it too loud?");
    act(cx, handle, |w, cx| {
        assert!(w.find("assistant-disclosure").visible());
        w.click("assistant-edit-request", cx);
    });

    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            let file = app.session.to_project_file().unwrap();
            let offline = file.open(None, |_| None).unwrap();
            app.replace_session(offline, None, w, cx);
            app.side(Some(Side::Assistant), w, cx);
        });
    });
    cx.run_until_parked();
    choose(cx, handle, "assistant-target", "Whole mix");
    refused(cx, analysis_messages::MISSING_MEDIA);
    assert!(fixture.requests.is_empty());
}

#[gpui_kit::test]
async fn assistant_stop_drops_an_analysis_in_progress(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    disclose(cx, handle, &view, ASK, "Why is Quiet buried?");
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    first.reply(tool_reply("", [analyze_call(0, SONG_PULSES)]));
    // One task at a time, to stop between the reply and the analysis.
    let deadline = std::time::Instant::now() + SHORT;
    let verifying = |cx: &mut TestAppContext| {
        act(cx, handle, |w, _| {
            w.find("assistant-status").label() == Some("Validating scoped tool results")
        })
    };
    while !verifying(cx) {
        assert!(std::time::Instant::now() < deadline, "no reply arrived");
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
    }
    act(cx, handle, |w, cx| w.click("assistant-stop", cx));
    cx.run_until_parked();
    wait_for_status(cx, handle, "Request stopped").await;
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-tools").is_none());
        assert!(view.read(cx).assistant.conversation[0].reply.is_none());
    });
    assert!(fixture.requests.is_empty());
}
