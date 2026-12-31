//! The waveform with its beat lines, repeat range and position. Clicking or the arrow keys seek.

use super::*;
use crate::timeline::paint_focus;

/// Closest spacing at which neighboring grid lines are still told apart.
const MIN_LINE_SPACING: f32 = 4.;
const HEIGHT: f32 = 140.;

struct Drawing {
    peaks: Option<Arc<[Peak]>>,
    duration: Time,
    position: Time,
    repeat: Option<std::ops::Range<Time>>,
    looping: bool,
    beats: Option<BeatMap>,
    selected: Option<usize>,
}

impl FoilApp {
    pub(super) fn live_wave(&self, song: &LiveSong, p: Palette, cx: &mut Context<Self>) -> Div {
        let state = &self.live.backing;
        let digest = song.media().digest();
        let peaks = self
            .live
            .peaks()
            .filter(|(media, _)| *media == digest)
            .map(|(_, peaks)| peaks);
        let unprepared = peaks.is_none();
        let draft = state
            .grid
            .as_ref()
            .filter(|draft| draft.edits(song.media()));
        let drawing = Drawing {
            peaks,
            duration: song.media().duration(),
            position: self.live.position(),
            repeat: song.loop_range(),
            looping: self.live.looping(),
            beats: draft
                .map_or(&song.media().analysis().beats, |draft| {
                    &draft.analysis.beats
                })
                .clone(),
            selected: draft.map(|draft| draft.selected),
        };
        let position = clock(drawing.position);
        let bounds = Rc::clone(&state.bounds);
        let focus = state.fields.as_ref().map(|fields| fields.focus.clone());
        let painted_focus = focus.clone();
        let graph = div()
            .id("live-wave")
            .test_support()
            .role(Role::Slider)
            .aria_label(WAVEFORM.text(cx))
            .aria_value(SharedString::from(position))
            .w_full()
            .h(unit(HEIGHT))
            .bg(p.well)
            .border_1()
            .border_color(p.hairline)
            .when_some(focus, |graph, focus| graph.track_focus(&focus))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, window, cx| {
                    app.point_live_wave(event.position.x, window, cx)
                }),
            )
            .on_key_down(cx.listener(|app, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                if keys.modifiers.platform || keys.modifiers.control || keys.modifiers.alt {
                    return;
                }
                let step = if keys.modifiers.shift {
                    LONG_STEP_SECONDS
                } else {
                    STEP_SECONDS
                };
                match keys.key.as_str() {
                    "left" => app.step_live(-step, window, cx),
                    "right" => app.step_live(step, window, cx),
                    "home" => app.seek_live_wave(Time::default(), window, cx),
                    "end" => app.seek_live_wave(Time::from_ticks(u64::MAX), window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                canvas(
                    move |measured, _, _| bounds.set(measured),
                    move |bounds, _, window, _| {
                        paint(bounds, &drawing, p, window);
                        if let Some(focus) = &painted_focus {
                            paint_focus(bounds, focus, p, window);
                        }
                    },
                )
                .size_full(),
            );
        column()
            .flex_none()
            .gap_1()
            .child(graph)
            .when(unprepared, |wave| {
                wave.child(div().text_color(p.secondary).child(NO_WAVEFORM.text(cx)))
            })
    }
}

fn paint(bounds: Bounds<Pixels>, drawing: &Drawing, p: Palette, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let duration = drawing.duration.ticks() as f64;
    if width < 1. || duration <= 0. {
        return;
    }
    let x = |time: Time| (time.ticks() as f64 / duration) as f32 * width;
    let line = |window: &mut Window, at: f32, width: f32, color: Hsla| {
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(at), bounds.top()),
                size(px(width), bounds.size.height),
            ),
            color,
        ));
    };
    if let Some(repeat) = &drawing.repeat {
        let (start, end) = (x(repeat.start), x(repeat.end));
        if drawing.looping {
            line(window, start, end - start, p.selected);
        }
        line(window, start, 2., p.accent);
        line(window, end - 2., 2., p.accent);
    }
    if let Some(beats) = &drawing.beats {
        let all = beats.beats();
        let spacing = width / all.len() as f32;
        let numerator = usize::from(beats.meter().numerator());
        let bar_offset = beats.first_downbeat() % numerator;
        for (index, &beat) in all.iter().enumerate() {
            let downbeat = index % numerator == bar_offset;
            let shown = spacing >= MIN_LINE_SPACING
                || downbeat && spacing * numerator as f32 >= MIN_LINE_SPACING;
            if shown {
                let color = if downbeat { p.grid_bar } else { p.grid_beat };
                line(window, x(beat), 1., color);
            }
        }
    }
    if let Some(peaks) = drawing.peaks.as_ref().filter(|peaks| !peaks.is_empty()) {
        let columns = width as usize;
        let middle = height / 2.;
        for column in 0..columns {
            let first = column * peaks.len() / columns;
            let end = ((column + 1) * peaks.len() / columns).max(first + 1);
            let (low, high) = peaks[first..end]
                .iter()
                .fold((0f32, 0f32), |(low, high), peak| {
                    (low.min(peak.min), high.max(peak.max))
                });
            let top = middle - high.min(1.) * middle;
            let bottom = middle - low.max(-1.) * middle;
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left() + px(column as f32), bounds.top() + px(top)),
                    size(px(1.), px((bottom - top).max(1.))),
                ),
                p.secondary,
            ));
        }
    }
    if let Some(&beat) = drawing
        .beats
        .as_ref()
        .zip(drawing.selected)
        .and_then(|(beats, index)| beats.beats().get(index))
    {
        line(window, x(beat), 2., p.accent);
    }
    line(window, x(drawing.position).min(width - 1.), 1., p.playhead);
}
