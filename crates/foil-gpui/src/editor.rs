use std::{ops::Range, sync::Arc};

use foil_project::{
    session::{Clip, Command, Material, Note, midi::MidiPhrase},
    time::MIDI_PPQ,
};

use gpui_kit::{component::Disableable as _, prelude::*, *};

use crate::{
    arrange::{FoilApp, button, column, row},
    layout::Layout,
    messages::editor as m,
    theme::{LABEL_SIZE, MONO, Palette, TITLE, palette, unit},
    timeline::TimeAxis,
    waveforms::WaveSpan,
};

pub(crate) mod fades;
pub(crate) mod piano;
pub(crate) mod takes;

impl FoilApp {
    pub(crate) fn editor(
        &self,
        l: Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = palette(cx);
        let dock = column()
            .id("clip-editor")
            .w(unit(l.dock_width))
            .h(unit(l.dock))
            .flex_none()
            .overflow_hidden()
            .bg(colors.panel);
        let dock = if self.has_selected_takes() {
            dock.child(self.editor_tabs(cx))
        } else {
            dock
        };
        if self.showing_takes() {
            return dock
                .child(self.takes_editor(l, window, cx))
                .into_any_element();
        }
        let Some(clip) = self.selected_clip() else {
            return dock
                .child(
                    row()
                        .id("edit-empty")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(m::SELECT_CLIP.text(cx))
                        .flex_1()
                        .justify_center()
                        .text_color(colors.secondary)
                        .child(m::SELECT_CLIP.text(cx)),
                )
                .into_any_element();
        };

        let param = clip.param();
        let Some(value) = self.value(param) else {
            return dock.into_any_element();
        };
        let name = SharedString::from(clip.shared_name());
        let (min, max) = param.bounds();
        let (kind, label, formatted, lower, higher) = if clip.is_audio() {
            (
                m::WAVEFORM.text(cx),
                m::CLIP_GAIN.text(cx),
                m::clip_gain(value),
                m::LOWER_GAIN.text(cx),
                m::RAISE_GAIN.text(cx),
            )
        } else {
            (
                m::PIANO_ROLL.text(cx),
                m::VELOCITY_SCALE.text(cx),
                m::velocity_scale(value),
                m::LOWER_VELOCITY.text(cx),
                m::RAISE_VELOCITY.text(cx),
            )
        };
        let step = |id, glyph, name, direction: f32, disabled| {
            button(id, glyph)
                .accessibility_label(name)
                .tooltip(name)
                .disabled(disabled)
                .on_click(cx.listener(move |app, event: &ClickEvent, window, cx| {
                    let step = if event.modifiers().shift && !param.integral() {
                        0.1
                    } else {
                        1.
                    };
                    if let Some(value) = app.value(param) {
                        let next = (value + direction * step).clamp(min, max);
                        app.execute(Command::Set(param, next), window, cx);
                    }
                }))
        };
        let decrease = step("edit-decrease", "−", lower, -1., value <= min);
        let increase = step("edit-increase", "+", higher, 1., value >= max);
        let formatted = SharedString::from(formatted);
        let measure = div()
            .id("edit-value")
            .role(Role::Status)
            .aria_label(formatted.clone())
            .font_family(MONO)
            .w(unit(72.))
            .text_center()
            .children(
                self.readout(crate::adjustment::Site::Editor, param, value, cx)
                    .map(|button| button.w_full()),
            );
        #[cfg(test)]
        let measure = gpui_kit::test::TestSupportExt::test_support(measure);
        let controls = row()
            .flex_none()
            .gap_1()
            .child(div().pr_1().text_color(colors.secondary).child(label))
            .child(decrease)
            .child(div().w(unit(152.)).h_6().child(self.slider(
                crate::adjustment::Site::Editor,
                param,
                false,
                cx,
            )))
            .child(measure)
            .child(increase);

        let beats = clip.beat_range(self.session.tempo());
        let midi = matches!(clip.material(), Material::Midi(_));
        let wave_handles = self.fade_handles(
            clip,
            beats.clone(),
            l.dock_width - gutter(l.dock_width),
            [0.; 2],
            &cx.weak_entity(),
            cx,
        );
        let device_width = f64::from(
            f32::from(unit(l.dock_width - gutter(l.dock_width)).to_pixels(window.rem_size()))
                * window.scale_factor(),
        );
        let wav = WaveSpan::new(clip, &beats, beats.clone(), device_width);
        let status = wav
            .as_ref()
            .and_then(|span| self.waveform_feedback(span, cx));
        let playhead = Some(self.transport.beat);
        let material = if midi {
            self.piano_roll(clip, value, cx)
        } else if let Some(span) = wav {
            wav_material(Arc::clone(clip), beats, value, span, 0., playhead, cx)
        } else {
            clip_material(Arc::clone(clip), beats, value, playhead, colors, None)
        };
        dock.child(
            row()
                .h_8()
                .flex_none()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(colors.hairline)
                .text_size(LABEL_SIZE)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .font_family(TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(name.clone()),
                )
                .child(div().flex_none().text_color(colors.secondary).child(kind))
                .children(status)
                .child(controls),
        )
        .child(
            div()
                .id("edit-material")
                .relative()
                .when(!midi, |d| {
                    d.role(Role::Image)
                        .aria_label(m::material_name(&name, kind))
                })
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(material)
                .children(wave_handles.map(|handles| {
                    div()
                        .absolute()
                        .left(unit(gutter(l.dock_width)))
                        .right_0()
                        .top(unit(24.))
                        .bottom_0()
                        .child(handles)
                })),
        )
        .into_any_element()
    }
}

/// Fill the parent's content box with the full clip. Arrange owns the clip bed,
/// name and any viewport cropping; Edit adds scales and separate data lanes.
pub(crate) fn material(clip: Arc<Clip>, beats: Range<f64>, value: f32, cx: &App) -> AnyElement {
    clip_material(clip, beats, value, None, palette(cx), None)
}

pub(crate) fn gutter(width: f32) -> f32 {
    76_f32.min(width / 4.)
}

/// `zoom_db` scales only the drawn waveform (Studio Pro's Data Zoom), never the clip gain.
pub(crate) fn wav_material(
    clip: Arc<Clip>,
    beats: Range<f64>,
    value: f32,
    span: WaveSpan,
    zoom_db: f32,
    playhead: Option<f64>,
    cx: &Context<FoilApp>,
) -> AnyElement {
    clip_material(
        clip,
        beats,
        value,
        playhead,
        palette(cx),
        Some((span, zoom_db, cx.weak_entity())),
    )
}

fn clip_material(
    clip: Arc<Clip>,
    beats: Range<f64>,
    value: f32,
    playhead: Option<f64>,
    colors: Palette,
    wave: Option<(WaveSpan, f32, WeakEntity<FoilApp>)>,
) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let rem = window.rem_size();
            let pixel = px(1. / window.scale_factor());
            if bounds.size.width <= Pixels::ZERO || bounds.size.height <= Pixels::ZERO {
                return;
            }
            let editing = playhead.is_some();
            let plot = Plot::new(bounds, &clip, &beats, editing, rem);
            let locale = crate::messages::Locale::get(cx);
            let mut painter = Painter {
                window,
                cx,
                colors,
                rem,
                pixel,
            };
            painter.clip(&plot, &clip, &beats, value, editing, locale);
            if let Some((span, zoom_db, view)) = &wave
                && let Some(view) = view.upgrade()
            {
                let app = view.read(cx);
                if let Some(waves) = app.waveforms.as_ref()
                    && waves.status(span).is_none()
                {
                    let detail = colors.track(clip.channel()).0;
                    paint_wav(
                        window,
                        plot.notes,
                        pixel,
                        colors.secondary,
                        detail,
                        value + zoom_db,
                        |ix, len| span.peak(ix, len, waves).map(|peak| (peak.min, peak.max)),
                    );
                }
                app.paint_clip_fades(&clip, &beats, plot.notes, colors, window);
            }
            if let Some(beat) = playhead.filter(|beat| beats.contains(beat)) {
                window.paint_quad(fill(
                    Bounds::new(
                        point(plot.x(beat), bounds.top()),
                        size(pixel, bounds.size.height),
                    ),
                    colors.text,
                ));
            }
        },
    )
    .size_full()
    .into_any_element()
}

fn paint_wav(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    pixel: Pixels,
    center_color: Hsla,
    detail: Hsla,
    db: f32,
    mut peak: impl FnMut(usize, usize) -> Option<(f32, f32)>,
) {
    let center = bounds.center().y;
    let radius = bounds.size.height / 2.;
    window.paint_quad(fill(
        Bounds::new(point(bounds.left(), center), size(bounds.size.width, pixel)),
        center_color.opacity(0.28),
    ));
    let columns = (bounds.size.width / pixel).ceil() as usize;
    let step = bounds.size.width / columns as f32;
    let gain = gain_amplitude(db);
    for ix in 0..columns {
        let Some(peak) = peak(ix, columns) else {
            continue;
        };
        let (min, max) = scaled_peaks(peak, gain);
        if min != 0. || max != 0. {
            let origin = point(bounds.left() + step * ix as f32, center - radius * max);
            window.paint_quad(fill(
                Bounds::new(origin, size(step, (radius * (max - min)).max(pixel))),
                detail,
            ));
        }
    }
}

struct Plot {
    bounds: Bounds<Pixels>,
    grid: Bounds<Pixels>,
    notes: Bounds<Pixels>,
    velocity: Option<Bounds<Pixels>>,
    volume: Option<Bounds<Pixels>>,
    axis: TimeAxis,
}

impl Plot {
    fn new(
        bounds: Bounds<Pixels>,
        clip: &Clip,
        beats: &Range<f64>,
        editing: bool,
        rem: Pixels,
    ) -> Self {
        let (ruler, gutter, velocity, volume) = if editing {
            let row = unit(32.).to_pixels(rem);
            let ruler = unit(24.).to_pixels(rem).min(bounds.size.height / 4.);
            let gutter = unit(76.).to_pixels(rem).min(bounds.size.width / 4.);
            let lane = row.min((bounds.size.height - ruler) / 4.);
            (
                ruler,
                gutter,
                if clip.is_audio() { px(0.) } else { lane },
                if clip.volume().is_empty() {
                    px(0.)
                } else {
                    lane
                },
            )
        } else {
            (px(0.), px(0.), px(0.), px(0.))
        };
        let grid = Bounds::new(
            bounds.origin + point(gutter, ruler),
            size(bounds.size.width - gutter, bounds.size.height - ruler),
        );
        let notes = Bounds::new(
            grid.origin,
            size(grid.size.width, grid.size.height - velocity - volume),
        );
        Self {
            bounds,
            grid,
            notes,
            velocity: (velocity > px(0.))
                .then(|| Bounds::new(notes.bottom_left(), size(grid.size.width, velocity))),
            volume: (volume > px(0.)).then(|| {
                Bounds::new(
                    point(grid.left(), grid.bottom() - volume),
                    size(grid.size.width, volume),
                )
            }),
            axis: TimeAxis::new(
                beats.start,
                beats.end - beats.start,
                f32::from(grid.size.width),
            ),
        }
    }

    fn x(&self, beat: f64) -> Pixels {
        self.grid.left() + px(self.axis.x(beat))
    }
}

struct Painter<'a> {
    window: &'a mut Window,
    cx: &'a mut App,
    colors: Palette,
    rem: Pixels,
    // Hairlines and the finest waveform columns correspond to device pixels.
    pixel: Pixels,
}

impl Painter<'_> {
    fn clip(
        &mut self,
        plot: &Plot,
        clip: &Clip,
        beats: &Range<f64>,
        value: f32,
        editing: bool,
        locale: crate::messages::Locale,
    ) {
        let bounds = plot.bounds;
        let (detail, bed) = self.colors.track(clip.channel());
        if editing {
            self.window.paint_quad(fill(bounds, self.colors.panel));
            self.window.paint_quad(fill(plot.notes, bed));
            for (lane, label) in [
                (plot.velocity, m::VELOCITY.in_locale(locale)),
                (plot.volume, m::VOLUME.in_locale(locale)),
            ] {
                if let Some(lane) = lane {
                    self.window.paint_quad(fill(lane, self.colors.well));
                    self.rect(
                        lane.origin,
                        size(lane.size.width, self.pixel),
                        self.colors.hairline,
                    );
                    self.label(
                        label,
                        point(bounds.left() + unit(8.).to_pixels(self.rem), lane.top()),
                        lane.size.height,
                    );
                }
            }
            self.ruler(plot, beats);
        }
        match clip.material() {
            Material::Audio(peaks) => self.waveform(plot.notes, peaks, value, detail),
            Material::DemoMidi(notes) => self.demo_midi(plot, notes, value, detail, editing),
            Material::Midi(phrase) => {
                if let Some(pulses) = clip.pulse_range() {
                    self.midi(plot, phrase, pulses.start, value, detail);
                }
            }
            Material::Wav(_) => {}
        }
        if !clip.volume().is_empty() {
            self.automation(plot, clip.volume());
        }
    }

    fn ruler(&mut self, plot: &Plot, beats: &Range<f64>) {
        let unit_width = plot.axis.x(beats.start + 1.);
        let min_spacing = f32::from(unit(8.).to_pixels(self.rem));
        let step = if unit_width >= min_spacing {
            1
        } else {
            // Use bar multiples, growing by powers of two as the clip gets longer.
            ((min_spacing / (unit_width * 4.)).ceil() as u64)
                .max(1)
                .next_power_of_two()
                * 4
        };
        let ruler = plot.grid.top() - plot.bounds.top();
        let label_space = f32::from(unit(24.).to_pixels(self.rem));
        let first = (beats.start.ceil() as u64).next_multiple_of(step);
        for beat in (first..beats.end.ceil() as u64).step_by(step as usize) {
            let bar = beat % 4 == 0;
            let x = plot.x(beat as f64);
            self.rect(
                point(x, plot.grid.top()),
                size(self.pixel, plot.grid.size.height),
                if bar {
                    self.colors.outline.opacity(0.8)
                } else {
                    self.colors.outline.opacity(0.38)
                },
            );
            if bar && unit_width * (step.max(4) as f32) >= label_space {
                self.label(
                    format!("{}", beat / 4 + 1),
                    point(x + unit(4.).to_pixels(self.rem), plot.bounds.top()),
                    ruler,
                );
            }
        }
        self.rect(
            plot.grid.origin,
            size(plot.grid.size.width, self.pixel),
            self.colors.hairline,
        );
    }

    fn waveform(&mut self, bounds: Bounds<Pixels>, peaks: &[(f32, f32)], db: f32, detail: Hsla) {
        let center = bounds.center().y;
        self.rect(
            point(bounds.left(), center),
            size(bounds.size.width, self.pixel),
            self.colors.secondary.opacity(0.28),
        );
        let columns = (bounds.size.width / self.pixel).ceil() as usize;
        let advance = bounds.size.width / peaks.len().max(1) as f32;
        let gain = gain_amplitude(db);
        let radius = bounds.size.height / 2.;
        for (first, end, peaks) in peak_columns(peaks, columns) {
            let (min, max) = scaled_peaks(peaks, gain);
            if min == max {
                continue;
            }
            self.rect(
                point(
                    bounds.left() + advance * first as f32,
                    center - radius * max,
                ),
                size(
                    (advance * (end - first) as f32 - self.pixel / 2.).max(advance.min(self.pixel)),
                    radius * (max - min),
                ),
                detail,
            );
        }
    }

    fn midi(&mut self, plot: &Plot, phrase: &MidiPhrase, start: u64, percent: f32, detail: Hsla) {
        let to_beat = |pulse| (start + pulse) as f64 / MIDI_PPQ as f64;
        for note in phrase.notes() {
            let x = plot.x(to_beat(note.start_pulse)).max(plot.notes.left());
            let end = plot
                .x(to_beat(note.start_pulse + note.duration_pulses))
                .min(plot.notes.right());
            if x >= plot.notes.right() {
                break;
            }
            if end <= x {
                continue;
            }
            let height = (plot.notes.size.height / 128.).max(self.pixel);
            let y = plot.notes.top()
                + (plot.notes.size.height - height) * (f32::from(127 - note.pitch) / 127.);
            let velocity = f32::from(velocity_level(note.velocity, percent)) / 127.;
            self.rect(
                point(x, y),
                size(
                    (end - x).max(self.pixel).min(plot.notes.right() - x),
                    height,
                ),
                detail.opacity(0.38 + 0.62 * velocity),
            );
        }
    }

    fn demo_midi(
        &mut self,
        plot: &Plot,
        notes: &[Note],
        percent: f32,
        detail: Hsla,
        editing: bool,
    ) {
        let Some(first) = notes.first() else { return };
        let (lowest, highest) = notes
            .iter()
            .fold((first.pitch, first.pitch), |(low, high), note| {
                (low.min(note.pitch), high.max(note.pitch))
            });
        let lowest = lowest.saturating_sub(1);
        let highest = highest.saturating_add(1).min(127);
        let pitch_height = plot.notes.size.height / f32::from(highest - lowest + 1);
        let pitch_top = |pitch| plot.notes.top() + pitch_height * f32::from(highest - pitch);
        if editing {
            let gutter = plot.grid.left() - plot.bounds.left();
            let label_height = unit(16.).to_pixels(self.rem);
            for pitch in lowest..=highest {
                let y = pitch_top(pitch);
                if matches!(pitch % 12, 1 | 3 | 6 | 8 | 10) {
                    self.rect(
                        point(plot.bounds.left(), y),
                        size(gutter, pitch_height),
                        self.colors.well,
                    );
                }
                if pitch % 12 == 0 {
                    self.rect(
                        point(plot.bounds.left(), y),
                        size(gutter + plot.grid.size.width, self.pixel),
                        self.colors.secondary.opacity(0.22),
                    );
                    if pitch_height * 12. >= label_height && y + label_height <= plot.notes.bottom()
                    {
                        self.label(
                            format!("C{}", i16::from(pitch / 12) - 1),
                            point(plot.bounds.left() + unit(8.).to_pixels(self.rem), y),
                            label_height,
                        );
                    }
                }
            }
        }
        for note in notes {
            let x = plot.x(note.start);
            let end = plot.x(note.start + note.duration);
            let velocity = velocity_level(note.velocity, percent);
            let strength = f32::from(velocity) / 127.;
            let height = (pitch_height * 0.72).max(self.pixel.min(pitch_height));
            self.rect(
                point(x, pitch_top(note.pitch) + (pitch_height - height) / 2.),
                size(
                    (end - x).max(self.pixel).min(plot.notes.right() - x),
                    height,
                ),
                detail.opacity(0.38 + 0.62 * strength),
            );
            if let Some(lane) = plot.velocity {
                let height = velocity_height(lane.size.height, velocity);
                let stem = (unit(2.).to_pixels(self.rem)).min(lane.right() - x);
                self.rect(
                    point(x, lane.bottom() - height),
                    size(stem, height),
                    detail.opacity(0.45),
                );
                self.rect(
                    point(x, lane.bottom() - height),
                    size(stem, self.pixel.min(height)),
                    detail,
                );
            }
        }
    }

    fn automation(&mut self, plot: &Plot, points: &[(f64, f32)]) {
        let color = self
            .colors
            .text
            .opacity(if plot.volume.is_some() { 0.85 } else { 0.68 });
        let lane = plot.volume.unwrap_or(plot.notes);
        let position =
            |(beat, db)| point(plot.x(beat), lane.center().y - lane.size.height * (db / 7.));
        let mut path = PathBuilder::stroke(self.pixel);
        path.move_to(position(points[0]));
        for &sample in &points[1..] {
            path.line_to(position(sample));
        }
        if let Ok(path) = path.build() {
            self.window.paint_path(path, color);
        }
        let dot = unit(if plot.volume.is_some() { 3. } else { 2. }).to_pixels(self.rem);
        for &sample in points {
            let mut origin = position(sample) - point(dot / 2., dot / 2.);
            origin.x = origin.x.max(lane.left()).min(lane.right() - dot);
            self.rect(origin, size(dot, dot), color);
        }
    }

    fn rect(&mut self, origin: Point<Pixels>, size: Size<Pixels>, color: Hsla) {
        self.window
            .paint_quad(fill(Bounds::new(origin, size), color));
    }

    fn label(&mut self, text: impl Into<SharedString>, origin: Point<Pixels>, height: Pixels) {
        let text = text.into();
        let run = TextRun {
            len: text.len(),
            font: font(MONO),
            color: self.colors.secondary,
            ..TextRun::default()
        };
        let line = self.window.text_system().shape_line(
            text,
            LABEL_SIZE.to_pixels(self.rem),
            &[run],
            None,
        );
        if let Err(error) = line.paint(origin, height, TextAlign::Left, None, self.window, self.cx)
        {
            eprintln!("Could not draw an Edit scale label; reopen Edit to retry: {error}");
        }
    }
}

fn peak_columns(
    peaks: &[(f32, f32)],
    columns: usize,
) -> impl Iterator<Item = (usize, usize, (f32, f32))> + '_ {
    let columns = columns.min(peaks.len());
    (0..columns).map(move |ix| {
        let first = ix * peaks.len() / columns;
        let end = (ix + 1) * peaks.len() / columns;
        let extrema = peaks[first..end]
            .iter()
            .fold((0_f32, 0_f32), |(low, high), &(min, max)| {
                (low.min(min), high.max(max))
            });
        (first, end, extrema)
    })
}

fn gain_amplitude(db: f32) -> f32 {
    10_f32.powf(db / 20.)
}

fn scaled_peaks((min, max): (f32, f32), amplitude: f32) -> (f32, f32) {
    ((min * amplitude).max(-1.), (max * amplitude).min(1.))
}

fn velocity_level(original: u8, percent: f32) -> u8 {
    (f32::from(original) * percent / 100.)
        .round()
        .clamp(1., 127.) as u8
}

fn velocity_height(height: Pixels, velocity: u8) -> Pixels {
    height * (f32::from(velocity) / 127.)
}

#[cfg(test)]
mod tests {
    use super::{
        Plot, gain_amplitude, peak_columns, scaled_peaks, velocity_height, velocity_level,
    };
    use foil_project::session::{ClipId, Command, Material, Session};
    use gpui_kit::{Bounds, point, px, size};
    use std::sync::Arc;

    #[test]
    fn waveform_downsampling_keeps_transients_and_breaths() {
        let samples = [
            (-0.2, 0.1),
            (0., 0.8),
            (0., 0.),
            (0., 0.),
            (-0.9, 0.2),
            (-0.3, 0.5),
        ];
        let rendered: Vec<_> = peak_columns(&samples, 3).collect();
        assert_eq!(
            rendered,
            [(0, 2, (-0.2, 0.8)), (2, 4, (0., 0.)), (4, 6, (-0.9, 0.5))]
        );
    }

    #[test]
    fn gain_scales_both_lobes_from_original_and_clips_only_the_projection() {
        let original = (-0.8, 0.4);
        let scaled = scaled_peaks(original, gain_amplitude(-6.));
        assert!((scaled.0 + 0.40095).abs() < 0.00001);
        assert!((scaled.1 - 0.20047).abs() < 0.00001);
        let boosted = scaled_peaks(original, gain_amplitude(6.));
        assert_eq!(boosted.0, -1.);
        assert!((boosted.1 - 0.7981).abs() < 0.00001);
    }

    #[test]
    fn piano_uses_song_positions_and_scales_original_velocity_not_volume() {
        let mut session = Session::demo();
        let clip = Arc::clone(session.clip(ClipId::Piano).expect("demo Piano clip"));
        let plot = Plot::new(
            Bounds::new(point(px(16.), px(40.)), size(px(716.), px(200.))),
            &clip,
            &clip.beat_range(session.tempo()),
            true,
            px(16.),
        );
        let Material::DemoMidi(notes) = clip.material() else {
            panic!("Piano has MIDI notes")
        };
        let d4 = notes
            .iter()
            .find(|note| note.pitch == 62 && note.start == 16.)
            .unwrap();
        assert_eq!(plot.x(d4.start), px(252.));
        assert_eq!(plot.x(d4.start + d4.duration), px(262.));
        let volume = clip
            .volume()
            .iter()
            .find(|&&(beat, _)| plot.x(beat) == px(252.))
            .unwrap();
        assert_eq!(*volume, (16., -1.));
        assert_eq!(plot.velocity.unwrap().left(), plot.volume.unwrap().left());

        let param = clip.param();
        session.execute(Command::Set(param, 50.)).unwrap();
        let level = velocity_level(d4.velocity, session.value(param).expect("demo velocity"));
        assert_eq!(level, 44);
        assert_eq!(velocity_height(px(127.), level), px(44.));
        session.execute(Command::Set(param, 200.)).unwrap();
        assert_eq!(
            velocity_level(d4.velocity, session.value(param).expect("demo velocity")),
            127
        );
        session.execute(Command::Undo).unwrap();
        assert_eq!(
            velocity_level(d4.velocity, session.value(param).expect("demo velocity")),
            44
        );
        assert_eq!(velocity_level(d4.velocity, 1.), 1);
        assert_eq!(
            session
                .clip(ClipId::Piano)
                .expect("demo Piano clip")
                .volume()[3],
            *volume
        );
    }

    #[gpui_kit::test]
    async fn edit_step_controls_keep_other_takes_unchanged(cx: &mut gpui_kit::TestAppContext) {
        use foil_project::session::Param;
        use gpui_kit::{AppContext, WindowBounds, WindowOptions, test::TestWindowExt};

        cx.update(crate::initialize).unwrap();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Default::default(),
                size(px(1280.), px(800.)),
            ))),
            ..Default::default()
        };
        let (handle, view) = cx
            .update(|cx| crate::open_app(options, crate::SessionMode::Demo, cx))
            .await
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.click("edit", cx);
            assert_eq!(window.find("edit-value").label(), Some("0.0 dB"));
            window.click("edit-decrease", cx);
            window.click("edit-decrease", cx);
            window.click("edit-increase", cx);
            assert_eq!(window.find("edit-value").label(), Some("−1.0 dB"));
            window.click("edit", cx);
            assert!(window.try_find("edit-value").is_none());
            window.click("edit", cx);
            assert_eq!(window.find("edit-value").label(), Some("−1.0 dB"));
            assert_eq!(
                view.read(cx).value(Param::ClipGain(ClipId::Take4)),
                Some(0.)
            );
            assert_eq!(
                view.read(cx).value(Param::ClipGain(ClipId::Take3)),
                Some(-1.)
            );
        })
        .unwrap();
    }
}
