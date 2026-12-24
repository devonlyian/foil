use super::compressor::{add_effect, readout, slider};
use super::window::{drive, open_editor};
use super::*;

/// Parameter addresses.
const GAIN: u64 = 0;
const PARAMETERS: u64 = 3;
const QUALITY: u64 = 3;
const STANDARD: &str = "limiter-quality-standard";
const HIGH: &str = "limiter-quality-high";
const WARNING: &str = "limiter-quality-warning";
const PEAKS: [(&str, &str); 2] = [
    ("limiter-input-peak", "Input true peak"),
    ("limiter-output-peak", "Output true peak"),
];
const SILENT: &str = "−∞ dBTP";

fn reading(w: &Window, id: &'static str) -> String {
    w.find(id).value().unwrap().to_owned()
}

fn dbtp(text: &str) -> f32 {
    text.strip_suffix(" dBTP")
        .unwrap()
        .replace('−', "-")
        .parse()
        .unwrap()
}

#[gpui_kit::test]
async fn the_limiter_window_fits_its_controls_and_bypasses(cx: &mut TestAppContext) {
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Limiter);
    let editor = open_editor(cx, h, &view, track, device);

    act(cx, editor, |w, _| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(360.)));
        for id in ["dynamics-bypass", "dynamics-meter"] {
            assert_on_screen(w, id);
        }
        for (id, label) in PEAKS {
            assert_on_screen(w, id);
            assert_eq!(w.find(id).label(), Some(label));
            assert_eq!(reading(w, id), SILENT);
        }
        for address in 0..PARAMETERS {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        assert!(w.try_find("dynamics-curve").is_none());
        assert_eq!(w.find("dynamics-meter").value(), Some("0.0 dB"));
    });

    drive(cx, editor, |w, cx| w.click("dynamics-bypass", cx));
    cx.update(|cx| assert!(view.read(cx).session.bypassed(track, device)));
    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    cx.update(|cx| assert!(!view.read(cx).session.bypassed(track, device)));
}

#[gpui_kit::test]
async fn the_limiter_reads_true_peaks_while_playing(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (h, view, mut output) = open_manual(cx).await;
    // A steady -12 dBFS.
    let track = import_at_start(cx, h, &view, wav(dir.path(), "Level.wav", 48_000, 96_000)).await;
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Limiter);
    let editor = open_editor(cx, h, &view, track, device);
    // 24 dB of gain puts the signal well over the default -1 dBTP ceiling.
    drive(cx, editor, |w, cx| w.click(readout(uuid, GAIN), cx));
    drive(cx, editor, |w, cx| {
        w.input("24", cx);
        w.press("enter", cx);
    });

    drive(cx, editor, |w, cx| w.press("space", cx));
    for _ in 0..4 {
        render(&mut output, 4096);
        advance_meter(cx);
    }
    act(cx, editor, |w, _| {
        // The mono fixture enters each side at equal power. The interpolated
        // step onset must read above that sample peak.
        let sample_db = 20. * (0.25 * std::f32::consts::FRAC_1_SQRT_2).log10();
        let input = dbtp(&reading(w, "limiter-input-peak"));
        assert!((0.5..1.5).contains(&(input - sample_db)), "{input}");
        let limited = dbtp(&reading(w, "limiter-output-peak"));
        assert!((-2.0..=-0.9).contains(&limited), "{limited}");
        let held = w.find("dynamics-meter").value().unwrap().to_owned();
        assert!(held.starts_with('−') && held.ends_with(" dB"), "{held}");
    });

    // Stopped, the readings leave once their hold runs out.
    drive(cx, editor, |w, cx| w.press("space", cx));
    for _ in 0..40 {
        advance_meter(cx);
    }
    act(cx, editor, |w, _| {
        for (id, _) in PEAKS {
            assert_eq!(reading(w, id), SILENT);
        }
        assert_eq!(w.find("dynamics-meter").value(), Some("0.0 dB"));
    });
}

/// Tabs to a control of the editor and activates it with the keyboard.
pub(super) fn press_control(cx: &mut TestAppContext, editor: AnyWindowHandle, id: &'static str) {
    for _ in 0..32 {
        let mut focused = false;
        act(cx, editor, |w, _| {
            focused = w.find(id).focused() == Some(true)
        });
        if focused {
            drive(cx, editor, |w, cx| w.press("enter", cx));
            return;
        }
        drive(cx, editor, |w, cx| w.press("tab", cx));
    }
    panic!("{id} is not reachable with Tab");
}

async fn switches_quality(cx: &mut TestAppContext, system_tag: &'static str, warning: &str) {
    cx.update(|cx| {
        cx.set_global(crate::preferences::Preferences::load(
            None,
            Some(system_tag),
        ));
    });
    let (h, view) = unavailable_audio(cx).await;
    let track = add_track(cx, h, &view);
    let (device, uuid) = add_effect(cx, h, &view, track, BuiltInEffect::Limiter);
    let editor = open_editor(cx, h, &view, track, device);
    let param = Param::Effect {
        device: uuid,
        parameter: BuiltInEffect::Limiter.parameter(QUALITY).unwrap(),
    };
    let quality = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).session.value(param));
    assert_eq!(quality(cx), Some(1.));
    let edits = history_len(cx, &view);

    // Choosing the current mode edits nothing.
    drive(cx, editor, |w, cx| w.click(HIGH, cx));
    assert_eq!(history_len(cx, &view), edits);
    act(cx, editor, |w, _| assert!(w.try_find(WARNING).is_none()));

    press_control(cx, editor, STANDARD);
    assert_eq!(quality(cx), Some(0.));
    assert_eq!(history_len(cx, &view), edits + 1);
    // The warning leaves everything on screen at the window's fixed size.
    act(cx, editor, |w, _| {
        assert_eq!(w.viewport_size(), gpui_kit::size(px(480.), px(360.)));
        assert_eq!(w.find(WARNING).label(), Some(warning));
        for id in ["dynamics-bypass", "dynamics-meter", STANDARD, HIGH, WARNING] {
            assert_on_screen(w, id);
        }
        for (id, _) in PEAKS {
            assert_on_screen(w, id);
        }
        for address in 0..PARAMETERS {
            assert_on_screen(w, slider(uuid, address));
            assert_on_screen(w, readout(uuid, address));
        }
        assert!(w.try_find(slider(uuid, QUALITY)).is_none());
    });

    drive(cx, editor, |w, cx| w.press(UNDO, cx));
    assert_eq!(quality(cx), Some(1.));
    assert_eq!(history_len(cx, &view), edits);
    act(cx, editor, |w, _| assert!(w.try_find(WARNING).is_none()));
}

#[gpui_kit::test]
async fn the_limiter_quality_switches_and_undoes_in_english(cx: &mut TestAppContext) {
    switches_quality(
        cx,
        "en-US",
        "Peaks near Nyquist may exceed the ceiling. Use High Quality for export.",
    )
    .await;
}

#[gpui_kit::test]
async fn the_limiter_quality_switches_and_undoes_in_korean(cx: &mut TestAppContext) {
    switches_quality(
        cx,
        "ko-KR",
        "나이퀴스트 근처 피크는 실링을 넘을 수 있습니다. 내보낼 때는 고품질을 사용하세요.",
    )
    .await;
}
