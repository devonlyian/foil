use std::{ops::Range, sync::Arc};

use foil_project::{
    session::{Clip, ClipId, Material, Note, midi::MidiPhrase},
    time::{MIDI_PPQ, MusicalPosition},
};

use gpui_kit::{prelude::*, *};

use crate::{
    arrange::FoilApp,
    messages::editor as m,
    theme::{CAPTION_SIZE, LABEL_SIZE, MONO, Palette, RULER_TEXT_SIZE, palette, unit},
    timeline::{Grid, TimeAxis},
    waveforms::WaveSpan,
};

mod audio;
pub(crate) mod fades;
pub(crate) mod piano;
mod shell;
pub(crate) mod takes;

pub(crate) use audio::AudioNavigationTarget;
pub(crate) use shell::gutter;

const MIN_AUDIO_SPAN: f64 = 0.25;

/// WAV navigation is relative to the selected clip, independent of the song view.
#[derive(Default, PartialEq)]
pub(crate) struct AudioView {
    clip: Option<ClipId>,
    first: f64,
    span: Option<f64>,
}

impl AudioView {
    pub(crate) fn visible(&self, clip: ClipId, full: Range<f64>) -> Range<f64> {
        if self.clip != Some(clip) || self.span.is_none() {
            return full;
        }
        let length = full.end - full.start;
        let clamped = Self::new(clip, length, self.first, self.span);
        match clamped.span {
            Some(span) => {
                let first = full.start + clamped.first;
                let end = if clamped.first == length - span {
                    full.end
                } else {
                    (first + span).min(full.end)
                };
                first..end
            }
            None => full,
        }
    }

    fn new(clip: ClipId, length: f64, first: f64, span: Option<f64>) -> Self {
        let Some(span) = span.filter(|_| length > 0.) else {
            return Self::default();
        };
        let span = span.clamp(MIN_AUDIO_SPAN.min(length), length);
        if span == length {
            return Self::default();
        }
        Self {
            clip: Some(clip),
            first: first.clamp(0., length - span),
            span: Some(span),
        }
    }
}

impl FoilApp {
    pub(crate) fn reconcile_audio_view(&mut self) {
        let Some(id) = self.audio_view.clip else {
            return;
        };
        self.audio_view = self
            .selected_clip()
            .filter(|clip| clip.id() == id && matches!(clip.material(), Material::Wav(_)))
            .map_or_else(AudioView::default, |clip| {
                let full = clip.beat_range(self.session.tempo());
                AudioView::new(
                    id,
                    full.end - full.start,
                    self.audio_view.first,
                    self.audio_view.span,
                )
            });
    }
}

fn navigation_thumb(width: Pixels, rem: Pixels, visible_fraction: Option<f64>) -> (Pixels, Pixels) {
    let inset = unit(4.).to_pixels(rem);
    let width = (width - inset * 2.).max(Pixels::ZERO);
    let minimum = unit(8.).to_pixels(rem).min(width);
    let thumb = visible_fraction.map_or(minimum, |fraction| {
        (width * fraction.clamp(0., 1.) as f32).max(minimum)
    });
    (thumb, inset)
}

/// Fill the parent's content box with the part of the clip `axis` spans. Arrange
/// owns the clip bed, name and any viewport cropping; Edit adds scales and
/// separate data lanes.
pub(crate) fn material(clip: Arc<Clip>, axis: TimeAxis, value: f32, cx: &App) -> AnyElement {
    clip_material(clip, axis, value, None, palette(cx), None)
}

/// `zoom_db` scales only the drawn waveform (Studio Pro's Data Zoom), never the clip gain.
pub(crate) fn wav_material(
    clip: Arc<Clip>,
    axis: TimeAxis,
    value: f32,
    span: WaveSpan,
    zoom_db: f32,
    playhead: Option<f64>,
    cx: &Context<FoilApp>,
) -> AnyElement {
    clip_material(
        clip,
        axis,
        value,
        playhead,
        palette(cx),
        Some((span, zoom_db, cx.weak_entity())),
    )
}

fn clip_material(
    clip: Arc<Clip>,
    axis: TimeAxis,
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
            let plot = Plot::new(bounds, &clip, &axis, editing, rem);
            let locale = crate::messages::Locale::get(cx);
            let mut painter = Painter {
                window,
                cx,
                colors,
                rem,
                pixel,
            };
            painter.clip(&plot, &clip, value, editing, locale);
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
                app.paint_clip_fades(&clip, &axis, plot.notes, colors, window);
            }
            if let Some(beat) = playhead.filter(|beat| (axis.first()..axis.last()).contains(beat)) {
                window.paint_quad(fill(
                    Bounds::new(
                        point(plot.x(beat), bounds.top()),
                        size(pixel, bounds.size.height),
                    ),
                    colors.playhead,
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
    notes: Bounds<Pixels>,
    velocity: Option<Bounds<Pixels>>,
    volume: Option<Bounds<Pixels>>,
    axis: TimeAxis,
}

impl Plot {
    fn new(
        bounds: Bounds<Pixels>,
        clip: &Clip,
        axis: &TimeAxis,
        editing: bool,
        rem: Pixels,
    ) -> Self {
        let lane = data_lane_height(bounds.size.height, rem);
        let velocity = if editing && !clip.is_audio() {
            lane
        } else {
            Pixels::ZERO
        };
        let volume = if editing && !clip.volume().is_empty() {
            lane
        } else {
            Pixels::ZERO
        };
        let notes = Bounds::new(
            bounds.origin,
            size(bounds.size.width, bounds.size.height - velocity - volume),
        );
        Self {
            notes,
            velocity: (velocity > Pixels::ZERO)
                .then(|| Bounds::new(notes.bottom_left(), size(bounds.size.width, velocity))),
            volume: (volume > Pixels::ZERO).then(|| {
                Bounds::new(
                    point(bounds.left(), bounds.bottom() - volume),
                    size(bounds.size.width, volume),
                )
            }),
            axis: axis.for_bounds(bounds),
        }
    }

    fn x(&self, beat: f64) -> Pixels {
        self.notes.left() + px(self.axis.x(beat))
    }
}

fn position(axis: &TimeAxis, beat: f64) -> MusicalPosition {
    axis.map().position((beat * MIDI_PPQ as f64).round() as u64)
}

fn starts_bar(at: MusicalPosition) -> bool {
    at.beat() == 1 && at.offset() == 0
}

fn data_lane_height(height: Pixels, rem: Pixels) -> Pixels {
    unit(32.).to_pixels(rem).min(height / 4.)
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
        value: f32,
        editing: bool,
        locale: crate::messages::Locale,
    ) {
        let (detail, bed) = self.colors.track(clip.channel());
        if editing {
            self.window.paint_quad(fill(plot.notes, bed.opacity(0.55)));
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
                        point(lane.left() + unit(8.).to_pixels(self.rem), lane.top()),
                        lane.size.height,
                    );
                }
            }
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

    fn time_grid(&mut self, bounds: Bounds<Pixels>, axis: &TimeAxis, grid: Grid) {
        let colors = self.colors;
        let spacing = f64::from(f32::from(unit(8.).to_pixels(self.rem)));
        let step = axis.grid_step(grid.beats(), spacing);
        for (beat, color) in axis
            .grid_ticks(step)
            .filter_map(|beat| {
                let at = position(axis, beat);
                (!starts_bar(at)).then_some(if at.offset() == 0 {
                    (beat, colors.grid_beat)
                } else {
                    (beat, colors.grid_subdivision)
                })
            })
            .chain(axis.bar_ticks(spacing).map(|beat| (beat, colors.grid_bar)))
        {
            self.rect(
                point(bounds.left() + px(axis.x(beat)), bounds.top()),
                size(self.pixel, bounds.size.height),
                color,
            );
        }
    }

    fn ruler_ticks(&mut self, bounds: Bounds<Pixels>, axis: &TimeAxis, grid: Grid) {
        let rem = self.rem;
        let spacing = |units| f64::from(f32::from(unit(units).to_pixels(rem)));
        let tick_step = axis.grid_step(grid.beats(), spacing(8.));
        for (beat, length) in axis
            .grid_ticks(tick_step)
            .filter_map(|beat| {
                let at = position(axis, beat);
                (!starts_bar(at)).then_some((beat, if at.offset() == 0 { 4. } else { 2. }))
            })
            .chain(axis.bar_ticks(spacing(8.)).map(|beat| (beat, 8.)))
        {
            let x = bounds.left() + px(axis.x(beat));
            let length = unit(length).to_pixels(rem);
            self.rect(
                point(x, bounds.bottom() - length),
                size(self.pixel, length),
                self.colors.secondary,
            );
        }
        let origin = |beat| {
            point(
                bounds.left() + px(axis.x(beat)) + unit(4.).to_pixels(rem),
                bounds.top(),
            )
        };
        for beat in axis.bar_ticks(spacing(40.)) {
            let label = position(axis, beat).bar().to_string();
            self.paint_label(label, origin(beat), bounds.size.height, RULER_TEXT_SIZE);
        }
        let label_width = spacing(36.);
        for beat in axis.beat_ticks(label_width) {
            let at = position(axis, beat);
            if starts_bar(at) {
                continue;
            }
            let pulses = (beat * MIDI_PPQ as f64).round() as u64;
            let length = axis.map().meter_at(pulses).beat_pulses() as f64 / MIDI_PPQ as f64;
            // Beat numbers appear only where a whole beat has room for one.
            if f64::from(axis.x(beat + length) - axis.x(beat)) < label_width {
                continue;
            }
            let label = format!("{}.{}", at.bar(), at.beat());
            self.paint_label(label, origin(beat), bounds.size.height, CAPTION_SIZE);
        }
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
            let label_height = unit(16.).to_pixels(self.rem);
            for pitch in lowest..=highest {
                let y = pitch_top(pitch);
                if matches!(pitch % 12, 1 | 3 | 6 | 8 | 10) {
                    self.rect(
                        point(plot.notes.left(), y),
                        size(plot.notes.size.width, pitch_height),
                        self.colors.well.opacity(0.3),
                    );
                }
                if pitch % 12 == 0 {
                    self.rect(
                        point(plot.notes.left(), y),
                        size(plot.notes.size.width, self.pixel),
                        self.colors.secondary.opacity(0.22),
                    );
                    if pitch_height * 12. >= label_height && y + label_height <= plot.notes.bottom()
                    {
                        self.label(
                            format!("C{}", i16::from(pitch / 12) - 1),
                            point(plot.notes.left() + unit(8.).to_pixels(self.rem), y),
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
        self.paint_label(text, origin, height, LABEL_SIZE);
    }

    fn paint_label(
        &mut self,
        text: impl Into<SharedString>,
        origin: Point<Pixels>,
        height: Pixels,
        text_size: Rems,
    ) {
        self.paint_label_color(text, origin, height, text_size, self.colors.secondary);
    }

    fn paint_label_color(
        &mut self,
        text: impl Into<SharedString>,
        origin: Point<Pixels>,
        height: Pixels,
        text_size: Rems,
        color: Hsla,
    ) {
        let text = text.into();
        let run = TextRun {
            len: text.len(),
            font: font(MONO),
            color,
            ..TextRun::default()
        };
        let line =
            self.window
                .text_system()
                .shape_line(text, text_size.to_pixels(self.rem), &[run], None);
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
    use crate::timeline::{AxisScale, TimeAxis};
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
        let beats = clip.beat_range(session.tempo());
        let axis = TimeAxis::new(
            beats.start,
            beats.end - beats.start,
            716.,
            session.tempo(),
            AxisScale::Beats,
        );
        let plot = Plot::new(
            Bounds::new(point(px(16.), px(40.)), size(px(716.), px(200.))),
            &clip,
            &axis,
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
        assert_eq!(
            plot.x(clip.beat_range(session.tempo()).start),
            plot.notes.left()
        );
        assert!(plot.x(d4.start + d4.duration) > plot.x(d4.start));
        let volume = clip
            .volume()
            .iter()
            .find(|&&(beat, _)| plot.x(beat) == plot.x(d4.start))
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
