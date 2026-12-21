use foil_project::{
    session::automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation},
    time::MIDI_PPQ,
};

use crate::tests::audio::{document::save_untitled, editing::*};

#[gpui_kit::test]
async fn automation_faders_follow_consumed_playback_and_wrap_without_editing(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    let track = import_at_start(
        cx,
        h,
        &view,
        wav(dir.path(), "Automated.wav", 48_000, 96_000),
    )
    .await;
    let ChannelId::Track(number) = track else {
        panic!("expected a source track");
    };
    let gain = Param::Gain(track);
    let pan = Param::Pan(track);
    let strip_gain = format!("readout-strip-audio-{number}-gain");
    let strip_pan = format!("readout-strip-audio-{number}-pan");
    let inspector_gain = format!("readout-inspector-audio-{number}-gain");
    let inspector_pan = format!("readout-inspector-audio-{number}-pan");
    let header = format!("header-gain-{track:?}");
    let slider = format!("slider-strip-audio-{number}-gain");
    let read = format!("automation-read-{track:?}");

    act(cx, h, |w, cx| {
        view.update(cx, |app, cx| {
            for (param, base, start, end) in [(gain, -3., -12., 0.), (pan, 25., -100., 100.)] {
                app.execute(Command::Set(param, base), w, cx);
                for (pulse, value) in [(0, start), (2 * MIDI_PPQ, end)] {
                    let op = AutomationOp::Insert(AutomationPoint::new(
                        pulse,
                        value,
                        Interpolation::Linear,
                    ));
                    app.execute(
                        Command::Automation(AutomationEdit::new(&app.session, param, op)),
                        w,
                        cx,
                    );
                }
            }
            app.set_audio_loop_beats(0., 2., cx);
        });
    });
    save_untitled(cx, h, dir.path()).await;
    let revision_and_history = |app: &FoilApp| {
        (
            app.session.revision(),
            app.session.history().past().len(),
            app.session.history().future().len(),
            app.session.dirty(),
        )
    };
    let saved = act(cx, h, |w, cx| {
        w.press("f3", cx);
        assert!(w.find(strip_gain.clone()).visible());
        w.press("f4", cx);
        assert!(w.find(inspector_gain.clone()).visible());
        let pos = ruler_at_beat(w, view.read(cx), 0.);
        let origin = w.find("timeline-ruler").bounds().origin;
        w.click_at("timeline-ruler", pos - origin, cx);
        w.click("loop", cx);
        w.click("play", cx);
        let app = view.read(cx);
        assert!(app.transport.looping);
        assert!(!app.session.dirty());
        revision_and_history(app)
    });

    let middle = render(&mut output, 24_000);
    let expected = 0.25 * std::f32::consts::FRAC_1_SQRT_2 * 10_f32.powf(-6. / 20.);
    assert!((middle - expected).abs() < 1e-5, "{middle} != {expected}");
    awaiting_playback(cx, h, &view, 1.).await;
    act(cx, h, |w, cx| {
        let app = view.read(cx);
        assert_eq!(app.value(gain), Some(-6.));
        assert_eq!(app.value(pan), Some(0.));
        assert_eq!(w.find(header.clone()).value(), Some("−6.0 dB"));
        assert_eq!(w.find(slider.clone()).value(), Some("−6.0 dB"));
        for id in [&strip_gain, &inspector_gain] {
            let readout = w.find(id.clone());
            assert_eq!(readout.disabled(), Some(true));
            assert!(readout.label().unwrap().contains("−6.0 dB"));
        }
        for id in [&strip_pan, &inspector_pan] {
            let readout = w.find(id.clone());
            assert_eq!(readout.disabled(), Some(true));
            assert!(readout.label().unwrap().ends_with(" C"));
        }
        assert_eq!(revision_and_history(app), saved);
    });

    let wrapped = render(&mut output, 24_001);
    let expected = 0.25 * 10_f32.powf(-12. / 20.);
    assert!((wrapped - expected).abs() < 1e-5, "{wrapped} != {expected}");
    awaiting_playback(cx, h, &view, 1. / 24_000.).await;
    act(cx, h, |w, cx| {
        assert!(w.find(strip_pan.clone()).label().unwrap().contains("L100"));
        assert_eq!(w.find(header.clone()).value(), Some("−12.0 dB"));
        assert!(view.read(cx).transport.playing);
        assert_eq!(revision_and_history(view.read(cx)), saved);
        w.click("stop", cx);
        let fader = w.find(slider.clone()).bounds();
        w.drag(
            fader.center(),
            point(fader.center().x, fader.bottom() - px(8.)),
            cx,
        );
        w.double_click(slider.clone(), cx);
        w.press("down", cx);
        w.click(inspector_gain.clone(), cx);
        w.click(strip_gain.clone(), cx);
        w.click(strip_pan.clone(), cx);
        assert!(w.try_find("adjustment-input").is_none());
        let app = view.read(cx);
        assert_eq!(app.session.value(gain), Some(-3.));
        assert_eq!(app.session.value(pan), Some(25.));
        assert_eq!(revision_and_history(app), saved);
    });

    act(cx, h, |w, cx| w.click("arrange-automation", cx));
    cx.wait_for(h, TIMEOUT, |w, _| {
        w.try_find(read.clone())
            .is_some_and(|element| element.visible())
    })
    .await;
    act(cx, h, |w, cx| w.click(read.clone(), cx));
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert_eq!(view.read(cx).value(gain), Some(-3.));
        assert_eq!(w.find(header).value(), Some("−3.0 dB"));
        assert_eq!(w.find(strip_pan.clone()).disabled(), Some(true));
        w.click(strip_gain.clone(), cx);
        w.input("-9", cx);
        assert_eq!(w.find("adjustment-input").value(), Some("-9"));
        w.press("enter", cx);
    });
    cx.run_until_parked();
    act(cx, h, |w, cx| {
        assert!(w.try_find("adjustment-input").is_none());
        assert_eq!(view.read(cx).session.value(gain), Some(-9.));
        assert_eq!(view.read(cx).value(gain), Some(-9.));
        assert_eq!(view.read(cx).session.history().past().len(), saved.1 + 2);
        w.press(UNDO, cx);
        assert_eq!(view.read(cx).value(gain), Some(-3.));
        w.press(UNDO, cx);
        let app = view.read(cx);
        assert!(app.session.envelope(gain).unwrap().enabled());
        assert_eq!(app.session.value(gain), Some(-3.));
        assert!(!app.session.dirty());
        assert_eq!(w.find(strip_gain.clone()).disabled(), Some(true));
        w.press(REDO, cx);
        assert!(!view.read(cx).session.envelope(gain).unwrap().enabled());
        assert_eq!(view.read(cx).value(gain), Some(-3.));
        w.press(REDO, cx);
        assert_eq!(view.read(cx).value(gain), Some(-9.));
    });
}
