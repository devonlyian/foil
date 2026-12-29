use foil_ai::{coordinator::ContentCategory, tools::PermissionMode};
use foil_project::{review::music::ChannelProperty, session::Param};

use super::*;
use crate::{
    comparison::music_id,
    messages::{Locale, analysis as analysis_messages},
    tests::audio::{
        analysis::{ANALYSIS, import_tracks, steady, tone},
        tab_to,
    },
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
    // A large mastering boost must not change what the assistant sees or measures.
    act(cx, handle, |w, cx| {
        use foil_project::session::{
            DeviceId,
            effects::{BuiltInEffect, MASTERING_LIMITER},
            routing::RoutingOp,
        };
        view.update(cx, |app, cx| {
            app.routing_edit(RoutingOp::Mastering(true), w, cx);
            app.execute(
                Command::SetEffect {
                    device: DeviceId::Plugin(MASTERING_LIMITER),
                    values: vec![(BuiltInEffect::Limiter.parameter(0).unwrap(), 20.)],
                },
                w,
                cx,
            );
            assert!(app.session.mastering_on());
        });
    });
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
    assert_eq!(mixer["channels"].as_array().unwrap().len(), 3);
    assert_eq!(whole["channels"].as_array().unwrap().len(), 3);
    assert_eq!(master["effects"], json!([]));
    assert_eq!(measured(first_half, master)["true_peak_dbtp"], -37.);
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

/// Runs an Agent request up to the reply that should propose something, and names the channels'
/// IDs: Quiet, Loud and Master.
async fn agent_reads(
    fixture: &Fixture,
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    view: &Entity<FoilApp>,
) -> (WireRequest, [String; 3]) {
    disclose(cx, handle, view, AGENT, "Bring Quiet forward.");
    send(cx, handle);
    let first = fixture.receive(cx, handle).await;
    first.reply(tool_reply(
        "",
        [("read_mixer", json!({})), analyze_call(0, SONG_PULSES)],
    ));
    let second = receive_measured(fixture, cx, handle).await;
    let mixer = results(&second).swap_remove(0);
    let ids = ["Quiet", "Loud", "Master"].map(|name| {
        named(&mixer, name)["channel_id"]
            .as_str()
            .unwrap()
            .to_owned()
    });
    (second, ids)
}

fn gain_call(id: &str, gain_db: f64) -> (&'static str, Value) {
    ("set_gain", json!({"channel_id":id,"gain_db":gain_db}))
}

fn bell_call(id: &str, frequency_hz: f64, gain_db: f64) -> (&'static str, Value) {
    (
        "edit_eq",
        json!({"channel_id":id,"bands":[
            {"band":0,"shape":"bell","frequency_hz":frequency_hz,"gain_db":gain_db,"q":1.0}
        ]}),
    )
}

fn track(cx: &mut TestAppContext, view: &Entity<FoilApp>, name: &str) -> ChannelId {
    cx.update(|cx| {
        let mut channels = view.read(cx).session.channels().iter();
        channels
            .find(|channel| channel.name() == name)
            .unwrap()
            .id()
    })
}

fn check(channel: ChannelId, property: ChannelProperty) -> gpui_kit::SharedString {
    music_id("music-check", MusicChangeKey::Channel(channel, property))
}

async fn wait_for_comparison(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    cx.wait_for(handle, ANALYSIS, |w, _| {
        w.try_find("audition-listen")
            .is_some_and(|listen| listen.disabled() != Some(true))
    })
    .await;
}

/// The peak of the first beats as they are heard.
fn played_peak(cx: &mut TestAppContext, handle: AnyWindowHandle, output: &mut ManualOutput) -> f32 {
    act(cx, handle, |w, cx| {
        w.click("return", cx);
        w.click("play", cx);
    });
    let mut samples = [0.; 2_048];
    for _ in 0..16 {
        while output.pump() {}
        output.render(&mut samples, 2);
    }
    act(cx, handle, |w, cx| w.click("stop", cx));
    samples
        .iter()
        .fold(0., |peak: f32, sample| peak.max(sample.abs()))
}

#[gpui_kit::test]
async fn assistant_applies_only_the_chosen_part_of_a_mix_after_listening(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, mut output) = open_mix(cx, dir.path()).await;
    let (quiet, loud) = (track(cx, &view, "Quiet"), track(cx, &view, "Loud"));
    let original = played_peak(cx, handle, &mut output);
    let edits =
        |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.history().past().len());
    let before = edits(cx);

    let (wire, [quiet_id, loud_id, _]) = agent_reads(&fixture, cx, handle, &view).await;
    wire.reply(tool_reply(
        "Loud covers Quiet at 1 kHz.",
        [gain_call(&quiet_id, -2.), bell_call(&loud_id, 1_000., -12.)],
    ));
    wait_for_status(cx, handle, "Proposal ready for review").await;
    wait_for_comparison(cx, handle).await;
    let edit = |w: &Window, ix: usize| {
        let line = w.find(("assistant-mix-edit", ix));
        line.label().unwrap().to_owned()
    };
    act(cx, handle, |w, cx| {
        assert_eq!(edit(w, 0), "Quiet · Gain 0.0 dB → −2.0 dB");
        assert_eq!(edit(w, 1), "Loud · EQ · Bell 1 kHz, −12.0 dB, Q 1");
        assert!(w.try_find("assistant-follow-up").is_none());
        let gain = check(quiet, ChannelProperty::Value(Param::Gain(quiet)));
        w.blur(cx);
        tab_to(w, cx, &gain);
        w.press("space", cx);
        assert_eq!(w.find(gain).checked(), Some(false));
        assert!(!view.read(cx).transport.playing);
    });
    wait_for_comparison(cx, handle).await;
    act(cx, handle, |w, _| {
        assert_eq!(
            w.find("assistant-checked-groups").label(),
            Some("1 of 2 groups selected")
        );
        assert_eq!(edit(w, 0), "Quiet · Gain 0.0 dB → −2.0 dB");
    });
    assert_eq!(edits(cx), before);
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| w.click("assistant-apply", cx));
    cx.update(|cx| {
        let session = &view.read(cx).session;
        let inserts = session.channel(loud).unwrap().inserts();
        assert_eq!(inserts.len(), 1);
        assert_eq!(session.device_name(inserts[0]), Some("EQ"));
        assert_eq!(session.value(Param::Gain(quiet)), Some(0.));
    });
    assert_eq!(edits(cx), before + 1);
    act(cx, handle, |w, _| {
        assert_eq!(edit(w, 0), "Quiet · Gain 0.0 dB → −2.0 dB");
        assert!(w.try_find(("assistant-mix-edit", 1_usize)).is_none());
        assert!(w.try_find("assistant-needs-review").is_none());
        assert_eq!(w.find("assistant-apply").disabled(), Some(true));
    });
    // Both play the same tone, and a quarter of Loud is left.
    let applied = played_peak(cx, handle, &mut output);
    let expected = (1. + 10_f32.powf(-12. / 20.)) / 2.;
    assert!(
        (applied / original - expected).abs() < 0.02,
        "{applied} of {original}"
    );

    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| app.execute(Command::Undo, w, cx));
        let session = &view.read(cx).session;
        assert!(session.channel(loud).unwrap().inserts().is_empty());
    });
    let undone = played_peak(cx, handle, &mut output);
    assert!((undone / original - 1.).abs() < 0.02, "{undone}");
}

#[gpui_kit::test]
async fn assistant_refuses_mixes_it_may_not_or_cannot_make(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    let revision = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.revision());
    let before = revision(cx);
    let settings = |cx: &mut TestAppContext| {
        act(cx, handle, |w, cx| {
            if w.try_find("assistant-target").is_none() {
                reveal(w, "assistant-request-settings", cx);
                w.click("assistant-request-settings", cx);
            }
        });
    };
    for mode in [
        PermissionMode::Ask,
        PermissionMode::Review,
        PermissionMode::Plan,
    ] {
        settings(cx);
        disclose(cx, handle, &view, mode as usize, "Turn Quiet down.");
        send(cx, handle);
        let wire = fixture.receive(cx, handle).await;
        wire.reply(tool_reply("", [gain_call("0", -2.)]));
        wait_for_status(cx, handle, "Request failed").await;
        assert!(fixture.requests.is_empty());
    }
    for calls in [
        vec![gain_call("0", -2.), ("read_mixer", json!({}))],
        vec![gain_call("0", -2.), gain_call("9", -2.)],
        vec![gain_call("0", -2.), gain_call("1", 6.5)],
        vec![gain_call("0", -2.), bell_call("1", 9., -3.)],
    ] {
        settings(cx);
        disclose(cx, handle, &view, AGENT, "Turn Quiet down.");
        send(cx, handle);
        fixture
            .receive(cx, handle)
            .await
            .reply(tool_reply("", calls));
        wait_for_status(cx, handle, "Request failed").await;
        act(cx, handle, |w, _| {
            let notice = w.find("assistant-notice");
            let notice = notice.label().unwrap();
            assert!(
                notice.starts_with("The proposal did not pass validation."),
                "{notice}"
            );
            assert!(w.try_find("assistant-apply").is_none());
        });
    }
    assert!(fixture.requests.is_empty());
    assert_eq!(revision(cx), before);
}

#[gpui_kit::test]
async fn assistant_recompares_a_mix_after_an_edit_and_keeps_it_on_a_branch(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, mut output) = open_mix(cx, dir.path()).await;
    let (quiet, loud) = (track(cx, &view, "Quiet"), track(cx, &view, "Loud"));
    let (wire, [_, loud_id, _]) = agent_reads(&fixture, cx, handle, &view).await;
    act(cx, handle, |w, cx| {
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Pan(quiet), 10.), w, cx)
        });
    });
    wire.reply(tool_reply(
        "Loud covers Quiet.",
        [bell_call(&loud_id, 1_000., -6.)],
    ));
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-needs-review").is_some()
    })
    .await;
    act(cx, handle, |w, cx| w.click("assistant-recompare", cx));
    wait_for_comparison(cx, handle).await;
    act(cx, handle, |w, _| {
        assert!(w.try_find("assistant-needs-review").is_none());
    });
    hear_preview(cx, handle, &mut output);
    act(cx, handle, |w, cx| {
        assert_ne!(w.find("assistant-apply").disabled(), Some(true));
        w.click("assistant-keep", cx);
        w.click("assistant-branch-name", cx);
        w.input("Softer Loud", cx);
        w.click("assistant-keep-confirm", cx);
    });
    cx.wait_for(handle, SHORT, |w, _| {
        w.try_find("assistant-notice").is_some_and(|notice| {
            notice.label() == Some("Selected changes saved on a separate branch")
        })
    })
    .await;
    cx.update(|cx| {
        let session = &view.read(cx).session;
        assert!(session.channel(loud).unwrap().inserts().is_empty());
        let mut branches = session.versions().branches();
        let kept = branches
            .find(|branch| branch.name() == "Softer Loud")
            .unwrap();
        let kept = kept.working().unwrap().open();
        assert_eq!(kept.channel(loud).unwrap().inserts().len(), 1);
    });
}

#[gpui_kit::test]
async fn assistant_runs_a_plan_for_the_mix_only_after_a_new_confirmation(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    disclose(
        cx,
        handle,
        &view,
        PermissionMode::Plan as usize,
        "How would you bring Quiet forward?",
    );
    send(cx, handle);
    fixture.receive(cx, handle).await.reply(tool_reply(
        "",
        [("submit_plan", json!({"steps":["Turn Loud down by 6 dB"]}))],
    ));
    wait_for_status(cx, handle, "Ready").await;
    act(cx, handle, |w, cx| {
        reveal(w, "assistant-run-plan", cx);
        w.click("assistant-run-plan", cx);
    });
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-disclosure").is_none());
        w.click("assistant-confirm-scope", cx);
    });
    cx.run_until_parked();
    assert!(fixture.requests.is_empty());
    act(cx, handle, |w, cx| {
        let disclosure = view.read(cx).assistant.coordinator.disclosure().unwrap();
        assert_eq!(disclosure.mode, PermissionMode::Agent);
        assert_eq!(
            w.find("assistant-disclosure-scope").label(),
            Some("Whole mix · Pulses [0, 15360) · 4/4 · 120 BPM")
        );
    });
}

/// The measured differences of the proposal, in order.
fn differences(w: &Window) -> Vec<String> {
    (0_usize..)
        .map_while(|ix| w.try_find(("assistant-measured", ix)))
        .map(|line| line.label().unwrap().to_owned())
        .collect()
}

/// Waits until the checked changes are measured.
async fn remeasured(cx: &mut TestAppContext, handle: AnyWindowHandle) -> Vec<String> {
    cx.wait_for(handle, ANALYSIS, |w, _| {
        w.try_find("assistant-remeasuring").is_none() && !differences(w).is_empty()
    })
    .await;
    cx.update_window(handle, |_, w, _| differences(w)).unwrap()
}

fn before_and_after(lines: &[String], name: &str) -> [f64; 2] {
    let line = lines.iter().find_map(|line| line.strip_prefix(name));
    let line = line.unwrap_or_else(|| panic!("{name} in {lines:?}"));
    let (before, after) = line.split_once(" → ").unwrap();
    [before, after].map(|value| value.replace('−', "-").parse().unwrap())
}

#[gpui_kit::test]
async fn assistant_measures_the_checked_changes_until_the_song_changes(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::start();
    fixture.configure(dir.path(), cx);
    let (handle, view, _output) = open_mix(cx, dir.path()).await;
    let (quiet, loud) = (track(cx, &view, "Quiet"), track(cx, &view, "Loud"));
    let (wire, [_, loud_id, master_id]) = agent_reads(&fixture, cx, handle, &view).await;
    wire.reply(tool_reply(
        "Loud covers Quiet.",
        [gain_call(&loud_id, -20.), gain_call(&master_id, -1.)],
    ));
    wait_for_status(cx, handle, "Proposal ready for review").await;
    let both = remeasured(cx, handle).await;
    let [before, after] = before_and_after(&both, "Loud · LUFS: ");
    assert!((before - after - 20.).abs() < 0.11, "{both:?}");
    assert!(
        both.contains(&"Quiet · Masked (estimate): 50 % → 0 %".into()),
        "{both:?}"
    );
    // The changed channels come first, and values that stay as they were are left out.
    let mut channels: Vec<_> = both
        .iter()
        .map(|line| line.split(" · ").next().unwrap())
        .collect();
    channels.dedup();
    assert_eq!(channels, ["Loud", "Master", "Quiet"]);
    let revision = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.revision());
    let unchanged = revision(cx);

    let toggle = |cx: &mut TestAppContext| {
        act(cx, handle, |w, cx| {
            let gain = check(loud, ChannelProperty::Value(Param::Gain(loud)));
            reveal(w, gain.clone(), cx);
            w.click(gain, cx);
        });
    };
    toggle(cx);
    let master = remeasured(cx, handle).await;
    assert_eq!(master.len(), 2, "{master:?}");
    let [old, lower] = before_and_after(&master, "Master · LUFS: ");
    assert!((old - lower - 1.).abs() < 0.11, "{master:?}");
    toggle(cx);
    act(cx, handle, |w, _| assert!(differences(w).is_empty()));
    assert_eq!(remeasured(cx, handle).await, both);
    assert_eq!(revision(cx), unchanged);

    // An edit during the measurement leaves nothing of it behind.
    toggle(cx);
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-remeasuring").is_some());
        view.update(cx, |app, cx| {
            app.execute(Command::Set(Param::Gain(quiet), 6.), w, cx)
        });
    });
    cx.run_until_parked();
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-needs-review").is_some());
        assert!(differences(w).is_empty());
        w.click("assistant-recompare", cx);
    });
    // The edited song is what the proposal is measured against now.
    let recompared = remeasured(cx, handle).await;
    let [new, _] = before_and_after(&recompared, "Master · LUFS: ");
    assert!((new - old).abs() > 0.5, "{old}: {recompared:?}");
    assert!(fixture.requests.is_empty());

    toggle(cx);
    act(cx, handle, |w, cx| {
        assert!(w.try_find("assistant-remeasuring").is_some());
        reveal(w, "assistant-discard", cx);
        w.click("assistant-discard", cx);
    });
    cx.run_until_parked();
    act(cx, handle, |w, _| {
        assert!(w.try_find("assistant-remeasuring").is_none());
        assert!(differences(w).is_empty());
    });
}
