//! The review of a detected or extracted tempo.
//!
//! Nothing reaches the song before Apply, which checks off the UI thread that the file is still
//! the analyzed one and then commits the exact draft that was previewed.
//! Closing the dialog drops the draft and cancels the job through its token.

use std::{cell::Cell, collections::BTreeSet, ops::Range, rc::Rc, time::Instant};

use foil_audio::{BeatEstimate, TempoError, TempoJob, TempoOperation};
use foil_project::{
    session::{
        ClipId, Command, EditError, Material, MediaId, SourceInfo,
        timing::{BeatAnchor, FileTiming, TimingChange, TimingEdit},
        versions::BranchId,
    },
    time::{MIDI_PPQ, MeterChange, TempoPoint, Time, TimeError},
};
use gpui_kit::{
    base::FocusTrapElement as _,
    component::{Disableable as _, button::ButtonVariants as _},
};
use uuid::Uuid;

use super::*;
use crate::{
    arrange::{button, column, row},
    import::{RequestFocus, import_backdrop, import_card},
    messages::{
        Locale, clip_edit::edit_error, editor as editor_copy, print as print_copy,
        tempo_analysis as tm,
    },
    output::choice_row,
    theme::{Palette, unit},
};

actions!(
    foil_tempo_analysis,
    [ApplyTempoAnalysis, PreviousDownbeat, NextDownbeat]
);

const CONTEXT: &str = "FoilTempoAnalysis";
const WAVE_CONTEXT: &str = "FoilTempoWave";
/// Peak columns kept for the preview, more than the card is wide in device pixels.
const COLUMNS: u64 = 1024;
const WAVE_HEIGHT: f32 = 96.;
const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
const DENOMINATORS: [u8; 7] = [1, 2, 4, 8, 16, 32, 64];
const NUMERATORS: u8 = 32;

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", ApplyTempoAnalysis, Some(CONTEXT)),
        KeyBinding::new("left", PreviousDownbeat, Some(WAVE_CONTEXT)),
        KeyBinding::new("right", NextDownbeat, Some(WAVE_CONTEXT)),
    ]);
}

#[derive(Default)]
pub(crate) struct TempoAnalysis {
    dialog: Option<Box<Dialog>>,
}

impl TempoAnalysis {
    pub(crate) fn modal(&self) -> bool {
        self.dialog.is_some()
    }
}

/// The song and the source that the analysis describes.
#[derive(Clone, PartialEq)]
struct Pin {
    origin: u64,
    revision: u64,
    /// Changes when permissions are withdrawn, without a musical revision.
    approval: u64,
    project: Uuid,
    branch: BranchId,
    clip: ClipId,
    media: MediaId,
    source: SourceInfo,
}

#[derive(Clone)]
struct Overview {
    /// The analyzed source frames that the columns cover.
    frames: Range<u64>,
    peaks: Arc<[(f32, f32)]>,
}

struct Draft {
    edit: TimingEdit,
    impact: Notice,
}

/// How the reviewed beats sit in bars.
#[derive(Default)]
struct Layout {
    /// Indices of the beats that start a bar, in order: a bar of the song when extracting,
    /// of the file when detecting.
    downbeats: Arc<[usize]>,
    /// Extraction only.
    landing: Option<Landing>,
    /// Which time signature counts, where the song's differs from the chosen one.
    note: Option<Notice>,
}

/// Where extraction puts the beats, whether or not the draft can be made.
#[derive(Clone, Copy)]
struct Landing {
    /// The bar the first downbeat lands on.
    bar: u64,
    /// Typical quarter-note tempo the song would get.
    bpm: f64,
}

enum Stage {
    Analyzing(u8),
    Reviewing {
        estimate: BeatEstimate,
        beats: Arc<[u64]>,
        layout: Layout,
        draft: Result<Box<Draft>, Notice>,
    },
    Failed(Notice),
}

struct Dialog {
    operation: TempoOperation,
    restore: Option<FocusHandle>,
    pin: Pin,
    /// The analyzed clip's part of the source.
    clip_frames: Range<u64>,
    rate_hz: u32,
    meter: (u8, u8),
    /// A chosen arrival bar. Without one the nearest bar is used.
    bar: Option<u64>,
    overview: Option<Overview>,
    stage: Stage,
    token: Arc<AtomicBool>,
    /// The check of the file that Apply waits for. Dropping it cancels that Apply.
    verifying: Option<Task<()>>,
    wave_focus: FocusHandle,
    wave_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        self.token.store(true, Ordering::Relaxed);
    }
}

enum Report {
    Percent(u8),
    Finished(Result<(BeatEstimate, Overview), TempoError>),
}

fn analyze(
    job: TempoJob,
    frames: Range<u64>,
    cancelled: &AtomicBool,
    progress: impl FnMut(f32),
) -> Result<(BeatEstimate, Overview), TempoError> {
    let total = frames.end - frames.start;
    let width = total.div_ceil(COLUMNS).max(1);
    let mut peaks = Vec::with_capacity(total.div_ceil(width) as usize);
    let (mut min, mut max, mut filled) = (0f32, 0f32, 0);
    let estimate = job.run_observing(
        || cancelled.load(Ordering::Relaxed),
        progress,
        |chunk| {
            for &[left, right] in chunk {
                min = min.min(left).min(right);
                max = max.max(left).max(right);
                filled += 1;
                if filled == width {
                    peaks.push((min, max));
                    (min, max, filled) = (0., 0., 0);
                }
            }
        },
    )?;
    if filled > 0 {
        peaks.push((min, max));
    }
    Ok((
        estimate,
        Overview {
            frames,
            peaks: peaks.into(),
        },
    ))
}

fn pick_numerator(app: &mut FoilApp, value: u8, window: &mut Window, cx: &mut Context<FoilApp>) {
    app.change_tempo_meter(|meter| meter.0 = value, window, cx);
}

fn pick_denominator(app: &mut FoilApp, value: u8, window: &mut Window, cx: &mut Context<FoilApp>) {
    app.change_tempo_meter(|meter| meter.1 = value, window, cx);
}

fn refused(error: EditError) -> Notice {
    Notice::formatted(move |locale| edit_error(locale, &error))
}

fn failure(error: TempoError) -> Notice {
    Notice::formatted(move |locale| tm::failure(locale, &error))
}

fn timing(error: TimeError) -> Notice {
    refused(EditError::InvalidTiming(error))
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let middle = values.len() / 2;
    Some(*values.select_nth_unstable_by(middle, f64::total_cmp).1)
}

impl FoilApp {
    pub(crate) fn show_tempo_analysis(
        &mut self,
        operation: TempoOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.window_handle() != self.window
            || self.refuse_during_recording(cx)
            || self.document.modal()
        {
            return;
        }
        if self.tempo_conflict() {
            self.error = Some(print_copy::BUSY.into());
            cx.notify();
            return;
        }
        let Some(clip) = self.tempo_analysis_target() else {
            self.error = Some(editor_copy::SELECT_ONE_WAV.into());
            cx.notify();
            return;
        };
        let clip = clip.id();
        let Some(pin) = self.tempo_pin(clip) else {
            self.error = Some(editor_copy::LOCATE_WAV_FIRST.into());
            cx.notify();
            return;
        };
        let Some(clip_frames) = self
            .session
            .clip(clip)
            .and_then(|clip| clip.source_frames())
        else {
            return;
        };
        let start = self.session.clip(clip).and_then(|clip| clip.time_range());
        let tempo = self.session.tempo();
        let Some(Ok(pulse)) = start.map(|range| tempo.pulse_at(range.start)) else {
            return;
        };
        let meter = tempo.meter_at(pulse);
        self.error = None;
        self.document.tempo.dialog = Some(Box::new(Dialog {
            operation,
            restore: window.focused(cx),
            rate_hz: pin.source.rate_hz(),
            pin,
            clip_frames,
            meter: (meter.numerator(), meter.denominator()),
            bar: None,
            overview: None,
            stage: Stage::Analyzing(0),
            token: Arc::default(),
            verifying: None,
            wave_focus: cx.focus_handle().tab_stop(true),
            wave_bounds: Rc::default(),
        }));
        self.document.trap.focus(window, cx);
        self.run_tempo_analysis(window, cx);
    }

    /// Cancels the job, discards the draft and returns the focus.
    pub(crate) fn close_tempo_analysis(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut dialog) = self.document.tempo.dialog.take() else {
            return false;
        };
        RequestFocus(dialog.restore.take()).restore(&self.focus, window, cx);
        cx.notify();
        true
    }

    fn tempo_conflict(&self) -> bool {
        self.session.is_demo()
            || self.version_pending()
            || self.version_dialog_open()
            || self.replacing()
            || self.time.gesturing()
            || self.recording_busy()
    }

    /// `None` without an online WAV clip of that ID.
    fn tempo_pin(&self, clip: ClipId) -> Option<Pin> {
        let Material::Wav(media) = *self.session.clip(clip)?.material() else {
            return None;
        };
        let source = self.session.media(media)?;
        if source.is_offline() {
            return None;
        }
        Some(Pin {
            origin: self.session.origin(),
            revision: self.session.revision(),
            approval: self.session.approval_generation(),
            project: self.session.versions().project_id(),
            branch: self.session.versions().active_branch(),
            clip,
            media,
            source: source.fingerprint().clone(),
        })
    }

    fn tempo_current(&self, pin: &Pin) -> bool {
        self.tempo_pin(pin.clip).as_ref() == Some(pin)
    }

    /// Starts over from the current song, for the first run, a retry and a new meter.
    fn run_tempo_analysis(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.document.tempo.dialog.take() else {
            return;
        };
        dialog.token.store(true, Ordering::Relaxed);
        dialog.token = Arc::default();
        dialog.verifying = None;
        cx.notify();
        let clip = dialog.pin.clip;
        let prepared = self
            .tempo_pin(clip)
            .zip(
                self.session
                    .clip(clip)
                    .and_then(|clip| clip.source_frames()),
            )
            .ok_or(TempoError::Missing)
            .and_then(|(pin, clip_frames)| {
                let job = TempoJob::prepare(&self.session, clip, dialog.operation)?
                    .with_meter(dialog.meter.0, dialog.meter.1)?;
                Ok((pin, clip_frames, job))
            });
        let (pin, clip_frames, job) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                dialog.stage = Stage::Failed(failure(error));
                self.document.tempo.dialog = Some(dialog);
                return;
            }
        };
        dialog.overview = None;
        let frames = match dialog.operation {
            TempoOperation::Detect => 0..pin.source.total_frames(),
            TempoOperation::Extract => clip_frames.clone(),
        };
        dialog.rate_hz = job.rate_hz();
        dialog.pin = pin;
        dialog.clip_frames = clip_frames;
        dialog.stage = Stage::Analyzing(0);
        let token = Arc::clone(&dialog.token);
        self.document.tempo.dialog = Some(dialog);
        self.document.trap.focus(window, cx);

        let (sender, reports) = async_channel::unbounded();
        let cancelled = Arc::clone(&token);
        cx.background_spawn(async move {
            let mut shown = (0, Instant::now());
            let result = analyze(job, frames, &cancelled, |done| {
                let percent = (done * 100.) as u8;
                if percent > shown.0 && shown.1.elapsed() >= PROGRESS_INTERVAL {
                    shown = (percent, Instant::now());
                    sender.try_send(Report::Percent(percent)).ok();
                }
            });
            sender.try_send(Report::Finished(result)).ok();
        })
        .detach();
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(report) = reports.recv().await {
                let shown = view.update_in(cx, |app, _, cx| {
                    app.accept_tempo_report(&token, report, cx);
                });
                if shown.is_err() {
                    token.store(true, Ordering::Relaxed);
                    return;
                }
            }
        })
        .detach();
    }

    fn accept_tempo_report(
        &mut self,
        token: &Arc<AtomicBool>,
        report: Report,
        cx: &mut Context<Self>,
    ) {
        let Some(mut dialog) = self
            .document
            .tempo
            .dialog
            .take_if(|dialog| Arc::ptr_eq(&dialog.token, token))
        else {
            return;
        };
        match report {
            Report::Percent(percent) => dialog.stage = Stage::Analyzing(percent),
            _ if !self.tempo_current(&dialog.pin) => {
                dialog.stage = Stage::Failed(tm::CHANGED.into());
            }
            Report::Finished(Ok((estimate, overview))) => {
                dialog.overview = Some(overview);
                self.review_tempo(&mut dialog, estimate);
            }
            Report::Finished(Err(error)) => dialog.stage = Stage::Failed(failure(error)),
        }
        self.document.tempo.dialog = Some(dialog);
        cx.notify();
    }

    fn review_tempo(&self, dialog: &mut Dialog, estimate: BeatEstimate) {
        dialog.verifying = None;
        let (layout, draft) = match dialog.operation {
            TempoOperation::Detect => (
                self.detect_layout(dialog, &estimate),
                self.detect_draft(dialog, &estimate),
            ),
            TempoOperation::Extract => self.extract_review(dialog, &estimate),
        };
        dialog.stage = Stage::Reviewing {
            beats: estimate.frames().into(),
            estimate,
            layout,
            draft: draft.map(Box::new),
        };
    }

    /// The file's own bars, counted in the chosen time signature.
    fn detect_layout(&self, dialog: &Dialog, estimate: &BeatEstimate) -> Layout {
        let downbeats = (estimate.first_downbeat()..estimate.frames().len())
            .step_by(usize::from(dialog.meter.0))
            .collect();
        let tempo = self.session.tempo();
        let song = self
            .session
            .clip(dialog.pin.clip)
            .and_then(|clip| clip.time_range())
            .and_then(|time| tempo.pulse_at(time.start).ok())
            .map(|pulse| tempo.meter_at(pulse))
            .map(|meter| (meter.numerator(), meter.denominator()));
        let file = dialog.meter;
        Layout {
            downbeats,
            landing: None,
            note: song
                .filter(|&song| song != file)
                .map(|song| Notice::formatted(move |locale| tm::detect_meter(locale, file, song))),
        }
    }

    fn detect_draft(&self, dialog: &Dialog, estimate: &BeatEstimate) -> Result<Draft, Notice> {
        let beat_pulses = MeterChange::new(1, dialog.meter.0, dialog.meter.1)
            .map_err(timing)?
            .beat_pulses();
        let anchors = estimate.frames()[estimate.first_downbeat()..]
            .iter()
            .zip(0..)
            .map(|(&frame, index): (&u64, u64)| {
                Time::from_frames(frame, dialog.rate_hz)
                    .map(|source| BeatAnchor::new(source, index * beat_pulses))
            })
            .collect::<Result<Arc<[_]>, _>>()
            .map_err(timing)?;
        let Pin { clip, media, .. } = dialog.pin;
        let edit = TimingEdit::new(
            &self.session,
            TimingChange::Detect {
                clip,
                timing: FileTiming::Grid(anchors),
            },
        )
        .map_err(refused)?;

        let uses = self
            .session
            .clips()
            .iter()
            .filter(|clip| matches!(clip.material(), Material::Wav(id) if *id == media));
        let (mut events, mut tracks) = (0, BTreeSet::new());
        for clip in uses {
            events += 1;
            tracks.insert(clip.channel());
        }
        let (moved, others) = self.moved_events(&edit, clip);
        let impact = tm::DetectImpact {
            events,
            tracks: tracks.len(),
            frozen: self.session.frozen_tracks_using(media).count(),
            replaces: self
                .session
                .media(media)
                .is_some_and(|media| media.file_timing().is_some()),
            moved,
            others,
        };
        Ok(Draft {
            edit,
            impact: Notice::formatted(move |locale| tm::detect_impact(locale, impact)),
        })
    }

    /// The layout survives a refused draft, so that another bar or downbeat can be chosen.
    fn extract_review(
        &self,
        dialog: &Dialog,
        estimate: &BeatEstimate,
    ) -> (Layout, Result<Draft, Notice>) {
        let prepared = self.heard_beats(dialog, estimate).and_then(|beats| {
            let layout = self.extract_layout(dialog, estimate, &beats)?;
            Ok((beats, layout))
        });
        match prepared {
            Ok((beats, layout)) => {
                let draft = match layout.landing {
                    Some(landing) => self.extract_draft(dialog.pin.clip, landing.bar, &beats),
                    None => Err(failure(TempoError::Unmeasurable)),
                };
                (layout, draft)
            }
            Err(notice) => (Layout::default(), Err(notice)),
        }
    }

    /// The song times at which the clip plays the beats now, from the first downbeat on.
    fn heard_beats(&self, dialog: &Dialog, estimate: &BeatEstimate) -> Result<Vec<Time>, Notice> {
        let warp = self
            .session
            .clip(dialog.pin.clip)
            .and_then(|clip| clip.audio_warp())
            .ok_or_else(|| refused(EditError::ClipBounds))?;
        estimate.frames()[estimate.first_downbeat()..]
            .iter()
            .map(|&frame| {
                Time::from_frames(frame, dialog.rate_hz).and_then(|source| warp.song_at(source))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(timing)
    }

    /// Where extraction puts `beats`: one beat of the song's time signature each, whatever
    /// time signature grouped the analysis.
    fn extract_layout(
        &self,
        dialog: &Dialog,
        estimate: &BeatEstimate,
        beats: &[Time],
    ) -> Result<Layout, Notice> {
        let first = *beats
            .first()
            .ok_or_else(|| failure(TempoError::Unmeasurable))?;
        let tempo = self.session.tempo();
        let bar = match dialog.bar {
            Some(bar) => bar,
            None => {
                let bar = tempo.position(tempo.pulse_at(first).map_err(timing)?).bar();
                let distance = |bar| -> Result<u64, Notice> {
                    let start = tempo
                        .time_at_pulse(tempo.bar_start(bar).map_err(timing)?)
                        .map_err(timing)?;
                    Ok(start.ticks().abs_diff(first.ticks()))
                };
                if distance(bar + 1)? < distance(bar)? {
                    bar + 1
                } else {
                    bar
                }
            }
        };
        let mut pulse = tempo.bar_start(bar).map_err(timing)?;
        let mut downbeats = Vec::new();
        let mut tempos = Vec::with_capacity(beats.len() - 1);
        let mut differs = None;
        for (index, &time) in beats.iter().enumerate() {
            let meter = tempo.meter_at(pulse);
            let position = tempo.position(pulse);
            if position.beat() == 1 {
                downbeats.push(estimate.first_downbeat() + index);
            }
            if differs.is_none() && (meter.numerator(), meter.denominator()) != dialog.meter {
                differs = Some((position.bar(), (meter.numerator(), meter.denominator())));
            }
            let Some(&next) = beats.get(index + 1) else {
                break;
            };
            let quarters = meter.beat_pulses() as f64 / MIDI_PPQ as f64;
            tempos.push(60. * quarters / (next.seconds() - time.seconds()));
            pulse = pulse
                .checked_add(meter.beat_pulses())
                .ok_or_else(|| timing(TimeError::Overflow))?;
        }
        let chosen = dialog.meter;
        Ok(Layout {
            downbeats: downbeats.into(),
            landing: Some(Landing {
                bar,
                bpm: median(tempos).unwrap_or_else(|| estimate.bpm()),
            }),
            note: differs.map(|(bar, song)| {
                Notice::formatted(move |locale| tm::extract_meter(locale, bar, song, chosen))
            }),
        })
    }

    fn extract_draft(&self, id: ClipId, bar: u64, beats: &[Time]) -> Result<Draft, Notice> {
        let edit =
            TimingEdit::extract(&self.session, id, bar, beats).map_err(|error| match error {
                EditError::InvalidTiming(TimeError::InvalidTempo) => {
                    Notice::formatted(move |locale| tm::unreachable_bar(locale, bar))
                }
                error => refused(error),
            })?;

        let tempo = self.session.tempo();
        let after = edit.song().tempo();
        let replaced = tempo
            .points()
            .iter()
            .filter(|point| {
                after
                    .points()
                    .binary_search_by_key(&point.pulse(), |point| point.pulse())
                    .map_or(true, |index| after.points()[index] != **point)
            })
            .count();
        let total = after.points().len();
        // Past the last point of both maps every position has moved by the same amount.
        let end = tempo
            .points()
            .last()
            .map_or(0, |point: &TempoPoint| point.pulse())
            .max(after.points().last().map_or(0, |point| point.pulse()));
        let shift = after.time_at_pulse(end).map_err(timing)?.seconds()
            - tempo.time_at_pulse(end).map_err(timing)?.seconds();
        let (_, others) = self.moved_events(&edit, id);
        Ok(Draft {
            edit,
            impact: Notice::formatted(move |locale| {
                tm::extract_impact(locale, replaced, total, shift, others)
            }),
        })
    }

    /// The old and new start of `target` if it moves, and how many other events change.
    fn moved_events(&self, edit: &TimingEdit, target: ClipId) -> (Option<(f64, f64)>, usize) {
        let (mut moved, mut others) = (None, 0);
        for after in edit.song().clips() {
            let Some(before) = self.session.clip(after.id()) else {
                continue;
            };
            let (Some(old), Some(new)) = (before.time_range(), after.time_range()) else {
                continue;
            };
            if old == new {
                continue;
            }
            if after.id() == target {
                if old.start != new.start {
                    moved = Some((old.start.seconds(), new.start.seconds()));
                }
            } else {
                others += 1;
            }
        }
        (moved, others)
    }

    /// Replaces the reviewed beats, then drafts again from the result.
    fn change_tempo_beats(
        &mut self,
        change: impl FnOnce(&BeatEstimate) -> Result<BeatEstimate, TempoError>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut dialog) = self.document.tempo.dialog.take() else {
            return;
        };
        if let Stage::Reviewing { estimate, .. } = &dialog.stage {
            if !self.tempo_current(&dialog.pin) {
                dialog.stage = Stage::Failed(tm::CHANGED.into());
            } else {
                match change(estimate) {
                    Ok(estimate) => self.review_tempo(&mut dialog, estimate),
                    Err(error) => {
                        if let Stage::Reviewing { draft, .. } = &mut dialog.stage {
                            *draft = Err(failure(error));
                        }
                    }
                }
            }
        }
        self.document.tempo.dialog = Some(dialog);
        cx.notify();
    }

    fn set_first_downbeat(&mut self, index: usize, cx: &mut Context<Self>) {
        self.change_tempo_beats(
            |estimate| {
                estimate
                    .with_first_downbeat(index)
                    .map_err(TempoError::from)
            },
            cx,
        );
    }

    fn step_first_downbeat(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(Stage::Reviewing { estimate, .. }) =
            self.document.tempo.dialog.as_ref().map(|d| &d.stage)
        else {
            return;
        };
        let current = estimate.first_downbeat();
        let next = if forward {
            (current + 1).min(estimate.frames().len().saturating_sub(1))
        } else {
            current.saturating_sub(1)
        };
        self.set_first_downbeat(next, cx);
    }

    /// Chooses the beat nearest to a click on the waveform.
    fn pick_first_downbeat(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(dialog) = &self.document.tempo.dialog else {
            return;
        };
        let (Some(overview), Stage::Reviewing { beats, .. }) = (&dialog.overview, &dialog.stage)
        else {
            return;
        };
        let bounds = dialog.wave_bounds.get();
        if bounds.size.width <= Pixels::ZERO {
            return;
        }
        let fraction = f64::from((x - bounds.left()) / bounds.size.width).clamp(0., 1.);
        let frame = overview.frames.start
            + (fraction * (overview.frames.end - overview.frames.start) as f64) as u64;
        let after = beats.partition_point(|&beat| beat < frame);
        let nearest = [after.checked_sub(1), (after < beats.len()).then_some(after)]
            .into_iter()
            .flatten()
            .min_by_key(|&index| beats[index].abs_diff(frame));
        if let Some(index) = nearest {
            self.set_first_downbeat(index, cx);
        }
    }

    fn change_tempo_meter(
        &mut self,
        change: impl FnOnce(&mut (u8, u8)),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.document.tempo.dialog else {
            return;
        };
        let before = dialog.meter;
        change(&mut dialog.meter);
        if dialog.meter != before {
            self.run_tempo_analysis(window, cx);
        }
    }

    fn step_tempo_bar(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.document.tempo.dialog else {
            return;
        };
        let Stage::Reviewing {
            estimate, layout, ..
        } = &dialog.stage
        else {
            return;
        };
        let Some(Landing { bar: shown, .. }) = layout.landing else {
            return;
        };
        dialog.bar = Some(if forward {
            shown.saturating_add(1)
        } else {
            shown.saturating_sub(1).max(1)
        });
        let estimate = estimate.clone();
        self.change_tempo_beats(|_| Ok(estimate), cx);
    }

    fn apply_tempo_analysis(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut dialog) = self.document.tempo.dialog.take() else {
            return;
        };
        cx.notify();
        let ready = matches!(&dialog.stage, Stage::Reviewing { estimate, draft: Ok(_), .. }
            if estimate.downbeat_certain());
        if ready
            && dialog.verifying.is_none()
            && window.window_handle() == self.window
            && self.tempo_applicable(&mut dialog)
        {
            let token = Arc::clone(&dialog.token);
            let source = dialog.pin.source.clone();
            let check = cx.background_spawn(async move { TempoJob::verify_source(&source) });
            dialog.verifying = Some(cx.spawn_in(window, async move |view, cx| {
                let verified = check.await;
                view.update_in(cx, |app, window, cx| {
                    app.commit_tempo_analysis(&token, verified, window, cx);
                })
                .ok();
            }));
        }
        self.document.tempo.dialog = Some(dialog);
    }

    /// Reports on the dialog why the reviewed draft can no longer be applied.
    fn tempo_applicable(&self, dialog: &mut Dialog) -> bool {
        if !self.tempo_current(&dialog.pin) {
            dialog.stage = Stage::Failed(tm::CHANGED.into());
        } else if self.tempo_conflict() {
            if let Stage::Reviewing { draft, .. } = &mut dialog.stage {
                *draft = Err(print_copy::BUSY.into());
            }
        } else {
            return true;
        }
        false
    }

    /// Commits the reviewed draft once the file has proved to be the analyzed one.
    fn commit_tempo_analysis(
        &mut self,
        token: &Arc<AtomicBool>,
        verified: Result<(), TempoError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut dialog) = self
            .document
            .tempo
            .dialog
            .take_if(|dialog| Arc::ptr_eq(&dialog.token, token))
        else {
            return;
        };
        cx.notify();
        // This is the running task; it ends here.
        if let Some(task) = dialog.verifying.take() {
            task.detach();
        }
        if let Err(error) = verified {
            dialog.stage = Stage::Failed(Notice::formatted(move |locale| {
                tm::source_failure(locale, &error)
            }));
            self.document.trap.focus(window, cx);
        } else if self.tempo_applicable(&mut dialog)
            && let Stage::Reviewing {
                draft: Ok(draft), ..
            } = &dialog.stage
        {
            let edit = draft.edit.clone();
            // The dialog is out of the way while the edit updates the view behind it.
            self.focus.focus(window, cx);
            self.error = None;
            self.execute(Command::Timing(Box::new(edit)), window, cx);
            match self.error.take() {
                None => {
                    RequestFocus(dialog.restore.take()).restore(&self.focus, window, cx);
                    return;
                }
                Some(error) => {
                    dialog.stage = Stage::Failed(error);
                    self.document.trap.focus(window, cx);
                }
            }
        }
        self.document.tempo.dialog = Some(dialog);
    }

    /// Leaves the review for the form that takes the same values by hand.
    fn enter_tempo_manually(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(operation) = self.document.tempo.dialog.as_ref().map(|d| d.operation) else {
            return;
        };
        self.close_tempo_analysis(window, cx);
        match operation {
            TempoOperation::Detect => self.open_clip_fit(true, None, window, cx),
            TempoOperation::Extract => self.open_bar_fit(window, cx),
        }
    }

    pub(crate) fn tempo_analysis_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.document.tempo.dialog.as_ref()?;
        let p = palette(cx);
        let locale = Locale::get(cx);
        let title = match dialog.operation {
            TempoOperation::Detect => tm::DETECT_TITLE,
            TempoOperation::Extract => tm::EXTRACT_TITLE,
        }
        .text(cx);
        let line = |id: &'static str, role, text: SharedString| {
            div()
                .id(id)
                .role(role)
                .test_support()
                .aria_label(text.clone())
                .child(text)
        };
        let action = |id: &'static str, label: &'static str| button(id, label).tab_stop(true);
        let body = column()
            .id("tempo-body")
            .min_h_0()
            .overflow_y_scroll()
            .gap_2();
        let mut can_apply = false;
        let verifying = dialog.verifying.is_some();
        let body = match &dialog.stage {
            Stage::Analyzing(percent) => body.child(line(
                "tempo-progress",
                Role::Status,
                tm::analyzing(locale, *percent).into(),
            )),
            Stage::Failed(notice) => body
                .child(line("tempo-error", Role::Alert, notice.render(cx)))
                .child(
                    row()
                        .gap_2()
                        .child(action("tempo-retry", tm::RETRY.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.run_tempo_analysis(window, cx)),
                        ))
                        .child(action("tempo-manual", tm::MANUAL.text(cx)).on_click(
                            cx.listener(|app, _, window, cx| app.enter_tempo_manually(window, cx)),
                        )),
                ),
            Stage::Reviewing {
                estimate,
                beats,
                layout,
                draft,
            } => {
                can_apply = !verifying && draft.is_ok() && estimate.downbeat_certain();
                let bpm = layout
                    .landing
                    .map_or_else(|| estimate.bpm(), |landing| landing.bpm);
                let first = estimate.first_downbeat();
                let meter = dialog.meter;
                let mut numerators: Vec<u8> = (1..=NUMERATORS).collect();
                if meter.0 > NUMERATORS {
                    numerators.push(meter.0);
                }
                let numerators = numerators
                    .into_iter()
                    .map(|n| (n.to_string(), n == meter.0, Some(n)))
                    .collect();
                let denominators = DENOMINATORS
                    .into_iter()
                    .map(|n| (n.to_string(), n == meter.1, Some(n)))
                    .collect();
                body.child(line(
                    "tempo-summary",
                    Role::Status,
                    tm::summary(locale, bpm, estimate.confidence()).into(),
                ))
                .children(dialog.overview.as_ref().map(|overview| {
                    let marks = (first, Arc::clone(&layout.downbeats));
                    self.tempo_waveform(dialog, overview, beats, marks, p, cx)
                }))
                .child(
                    row()
                        .gap_2()
                        .child(
                            action("tempo-first-previous", tm::PREVIOUS.text(cx)).on_click(
                                cx.listener(|app, _, _, cx| app.step_first_downbeat(false, cx)),
                            ),
                        )
                        .child(line(
                            "tempo-first",
                            Role::Status,
                            tm::beat(locale, first + 1, beats.len()).into(),
                        ))
                        .child(action("tempo-first-next", tm::NEXT.text(cx)).on_click(
                            cx.listener(|app, _, _, cx| app.step_first_downbeat(true, cx)),
                        )),
                )
                .children((!estimate.downbeat_certain()).then(|| {
                    column()
                        .gap_1()
                        .items_start()
                        .child(div().text_color(p.warn).child(tm::CONFIRM_HINT.text(cx)))
                        .child(
                            action("tempo-first-confirm", tm::CONFIRM.text(cx))
                                .outline()
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.set_first_downbeat(first, cx);
                                })),
                        )
                }))
                .child(
                    row()
                        .gap_2()
                        .child(
                            action("tempo-half", tm::HALF.text(cx)).on_click(cx.listener(
                                |app, _, _, cx| {
                                    app.change_tempo_beats(
                                        |e| e.half().map_err(TempoError::from),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            action("tempo-double", tm::DOUBLE.text(cx)).on_click(cx.listener(
                                |app, _, _, cx| {
                                    app.change_tempo_beats(
                                        |e| e.double().map_err(TempoError::from),
                                        cx,
                                    );
                                },
                            )),
                        ),
                )
                .child(choice_row(
                    "tempo-numerator",
                    tm::NUMERATOR.text(cx),
                    meter.0.to_string(),
                    numerators,
                    false,
                    pick_numerator,
                    cx,
                ))
                .child(choice_row(
                    "tempo-denominator",
                    tm::DENOMINATOR.text(cx),
                    meter.1.to_string(),
                    denominators,
                    false,
                    pick_denominator,
                    cx,
                ))
                .children(layout.landing.map(|Landing { bar, .. }| {
                    row()
                        .gap_2()
                        .child(
                            action("tempo-bar-previous", tm::PREVIOUS_BAR.text(cx)).on_click(
                                cx.listener(|app, _, _, cx| {
                                    app.step_tempo_bar(false, cx);
                                }),
                            ),
                        )
                        .child(line("tempo-bar", Role::Status, tm::bar(locale, bar).into()))
                        .child(action("tempo-bar-next", tm::NEXT_BAR.text(cx)).on_click(
                            cx.listener(|app, _, _, cx| {
                                app.step_tempo_bar(true, cx);
                            }),
                        ))
                }))
                .children(layout.note.as_ref().map(|note| {
                    line("tempo-meter-note", Role::Status, note.render(cx)).text_color(p.warn)
                }))
                .child(match draft {
                    Ok(draft) => line("tempo-impact", Role::Status, draft.impact.render(cx))
                        .text_color(p.secondary),
                    Err(notice) => {
                        line("tempo-error", Role::Alert, notice.render(cx)).text_color(p.danger)
                    }
                })
            }
        };
        let trap = self.document.trap.clone();
        let wave = dialog.wave_focus.clone();
        Some(
            import_backdrop(p)
                .id("tempo-analysis")
                .role(Role::Dialog)
                .test_support()
                .aria_label(title)
                .p_4()
                .child(
                    import_card(p)
                        .max_h_full()
                        .key_context(CONTEXT)
                        .focus_trap("tempo-analysis", &self.document.trap)
                        .on_action(cx.listener(move |app, _: &ApplyTempoAnalysis, window, cx| {
                            // A focused button keeps Enter for itself.
                            if trap.is_focused(window) || wave.is_focused(window) {
                                app.apply_tempo_analysis(window, cx);
                            } else {
                                cx.propagate();
                            }
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(body)
                        .child(
                            row()
                                .gap_2()
                                .justify_end()
                                .child(action("tempo-cancel", m::CANCEL.text(cx)).on_click(
                                    cx.listener(|app, _, window, cx| {
                                        app.close_tempo_analysis(window, cx);
                                    }),
                                ))
                                .child(
                                    action("tempo-apply", tm::APPLY.text(cx))
                                        .primary()
                                        .loading(verifying)
                                        .disabled(!can_apply)
                                        .on_click(cx.listener(|app, _, window, cx| {
                                            app.apply_tempo_analysis(window, cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The analyzed audio with its beats; downbeats are taller and the first one is marked.
    fn tempo_waveform(
        &self,
        dialog: &Dialog,
        overview: &Overview,
        beats: &Arc<[u64]>,
        (first, downbeats): (usize, Arc<[usize]>),
        p: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let overview = overview.clone();
        let beats = Arc::clone(beats);
        let clip = (dialog.operation == TempoOperation::Detect).then(|| dialog.clip_frames.clone());
        let stored = Rc::clone(&dialog.wave_bounds);
        div()
            .id("tempo-waveform")
            .role(Role::Group)
            .test_support()
            .aria_label(tm::WAVEFORM.text(cx))
            .flex_none()
            .h(unit(WAVE_HEIGHT))
            .rounded_md()
            .border_1()
            .border_color(p.outline)
            .bg(p.well)
            .key_context(WAVE_CONTEXT)
            .track_focus(&dialog.wave_focus)
            .focus_visible(|style| style.border_color(p.accent))
            .on_action(cx.listener(|app, _: &PreviousDownbeat, _, cx| {
                app.step_first_downbeat(false, cx);
            }))
            .on_action(cx.listener(|app, _: &NextDownbeat, _, cx| {
                app.step_first_downbeat(true, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, event: &MouseDownEvent, _, cx| {
                    app.pick_first_downbeat(event.position.x, cx);
                }),
            )
            .child(
                canvas(
                    move |bounds, _, _| stored.set(bounds),
                    move |bounds, (), window, _| {
                        paint_overview(
                            window,
                            bounds,
                            &overview,
                            &beats,
                            (first, &downbeats),
                            clip.as_ref(),
                            p,
                        );
                    },
                )
                .size_full(),
            )
    }
}

fn paint_overview(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    overview: &Overview,
    beats: &[u64],
    (first, downbeats): (usize, &[usize]),
    clip: Option<&Range<u64>>,
    p: Palette,
) {
    let frames = &overview.frames;
    let total = (frames.end - frames.start) as f64;
    let x = |frame: u64| {
        let fraction = (frame.saturating_sub(frames.start)) as f64 / total;
        bounds.left() + bounds.size.width * fraction.min(1.) as f32
    };
    let pixel = px(1.);
    // Where the clip sits inside a whole-file analysis.
    if let Some(clip) = clip {
        window.paint_quad(fill(
            Bounds::from_corners(
                point(x(clip.start), bounds.top()),
                point(x(clip.end), bounds.bottom()),
            ),
            p.selected,
        ));
    }
    let center = bounds.center().y;
    let radius = bounds.size.height / 2.;
    let step = bounds.size.width / overview.peaks.len().max(1) as f32;
    for (index, &(min, max)) in overview.peaks.iter().enumerate() {
        let (min, max) = (min.max(-1.), max.min(1.));
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + step * index as f32, center - radius * max),
                size(step.max(pixel), (radius * (max - min)).max(pixel)),
            ),
            p.secondary,
        ));
    }
    for (index, &beat) in beats.iter().enumerate() {
        let (height, width, color) = if index == first {
            (bounds.size.height, pixel * 2., p.accent)
        } else if downbeats.binary_search(&index).is_ok() {
            (bounds.size.height, pixel, p.value)
        } else {
            (bounds.size.height / 4., pixel, p.value)
        };
        window.paint_quad(fill(
            Bounds::new(point(x(beat), bounds.top()), size(width, height)),
            color,
        ));
    }
}
