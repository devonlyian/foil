//! Measures the song without and with the checked changes of a mix proposal, as the Analysis panel
//! does. The numbers help the user to decide: they judge nothing, hold nothing up, and are neither
//! saved nor sent to a model.

use std::{collections::BTreeSet, sync::Arc};

use foil_audio::{AnalysisJob, AnalysisReport, ChannelAnalysis};
use foil_project::{
    review::proposal::GroupId,
    session::{ChannelId, versions::SongSnapshot},
};
use gpui_kit::{prelude::*, *};

use super::PendingReview;
use crate::{
    analysis::{decimal, measure, percent},
    arrange::{FoilApp, column},
    assistant::view::{caption, status},
    messages::{Locale, Notice, assistant as m},
    theme::Palette,
};

/// The channels to list besides those that are changed and Master.
const MAX_OTHERS: usize = 6;

#[derive(Default)]
pub(super) struct Remeasured {
    /// The song that the proposal starts from.
    before: Option<Arc<AnalysisReport>>,
    /// The song with these groups.
    after: Option<(BTreeSet<GroupId>, AnalysisReport)>,
    running: Option<Running>,
    error: Option<Notice>,
}

struct Running {
    checked: BTreeSet<GroupId>,
    done_frames: u64,
    total_frames: u64,
    /// Dropping it cancels the measurement.
    _task: Task<()>,
}

/// A channel and its values that differ, as `LUFS`, `−16.1` and `−18.1`.
type Difference = (ChannelId, Vec<(SharedString, [String; 2])>);

fn values(channel: &ChannelAnalysis, masked: &SharedString) -> [(SharedString, Option<String>); 3] {
    let measured = &channel.mix;
    let share = channel.masking.as_ref().and_then(|masking| masking.percent);
    [
        ("LUFS".into(), measured.integrated_lufs.and_then(decimal)),
        (
            "dBTP".into(),
            measured.true_peak.and_then(|spot| decimal(spot.value)),
        ),
        (masked.clone(), share.map(percent)),
    ]
}

/// What differs as it is shown: the changed channels, Master, and then the channels whose masking
/// changes the most.
fn differences(
    before: &AnalysisReport,
    after: &AnalysisReport,
    changed: &BTreeSet<ChannelId>,
    masked: &SharedString,
) -> Vec<Difference> {
    let share = |channel: &ChannelAnalysis| {
        let masking = channel.masking.as_ref();
        masking.and_then(|masking| masking.percent).unwrap_or(0.)
    };
    let mut found: Vec<_> = before
        .channels
        .iter()
        .filter_map(|before| {
            let after = after.channels.iter().find(|after| after.id == before.id)?;
            let lines: Vec<_> = values(before, masked)
                .into_iter()
                .zip(values(after, masked))
                .filter(|((_, before), (_, after))| before != after)
                .map(|((name, before), (_, after))| {
                    let shown = |value: Option<String>| value.unwrap_or_else(|| "—".into());
                    (name, [shown(before), shown(after)])
                })
                .collect();
            let rank = match before.id {
                ChannelId::Master | ChannelId::Mastering => 1,
                id if changed.contains(&id) => 0,
                _ => 2,
            };
            let moved = (share(after) - share(before)).abs();
            (!lines.is_empty()).then_some((rank, moved, (before.id, lines)))
        })
        .collect();
    // Channels of the same rank and change stay in the order of the song.
    found.sort_by(|(a, a_moved, _), (b, b_moved, _)| {
        let others = if *a == 2 {
            b_moved.total_cmp(a_moved)
        } else {
            std::cmp::Ordering::Equal
        };
        a.cmp(b).then(others)
    });
    let listed = found.iter().filter(|(rank, ..)| *rank < 2).count() + MAX_OTHERS;
    found.truncate(listed);
    found.into_iter().map(|(_, _, found)| found).collect()
}

impl PendingReview {
    /// The measured differences of the checked groups, or how far measuring them is.
    pub(in crate::assistant) fn measured(&self, p: Palette, cx: &App) -> Option<Div> {
        let locale = Locale::get(cx);
        let state = &self.remeasured;
        if let Some(error) = &state.error {
            let error = status("assistant-remeasure-failed", error.render(cx), p);
            return Some(column().child(error));
        }
        if let Some(running) = &state.running {
            let text = m::remeasuring(locale, running.done_frames, running.total_frames);
            return Some(column().child(status("assistant-remeasuring", text, p)));
        }
        let ((_, after), before) = state.after.as_ref().zip(state.before.as_ref())?;
        let changed = &self.preview.as_ref()?.tracks;
        let masked = m::MASKED_ESTIMATE.in_locale(locale).into();
        let found = differences(before, after, changed, &masked);
        let mut list = column().gap_1().child(caption(m::REMEASURED.text(cx), p));
        if found.is_empty() {
            let text = m::NO_DIFFERENCE.text(cx);
            return Some(list.child(status("assistant-no-difference", text, p)));
        }
        let channels = self.proposal.base().channels();
        let mut ix = 0_usize;
        for (id, lines) in found {
            let channel = SharedString::from(m::channel_name(locale, channels, id).to_owned());
            list = list.child(caption(channel.clone(), p).truncate());
            for (name, [before, after]) in lines {
                list = list.child(
                    caption(format!("{name} {before} → {after}"), p)
                        .id(("assistant-measured", ix))
                        .pl_3()
                        .role(Role::Status)
                        .test_support()
                        .aria_label(format!("{channel} · {name}: {before} → {after}")),
                );
                ix += 1;
            }
        }
        Some(list)
    }
}

impl FoilApp {
    /// Measures the checked changes unless that is done or running.
    pub(super) fn remeasure_proposal(&mut self, cx: &mut Context<Self>) {
        let Some(review) = &mut self.assistant.review else {
            return;
        };
        let (Some(mix), Some(preview)) = (&review.mix, &review.preview) else {
            return;
        };
        let state = &mut review.remeasured;
        let running = state.running.as_ref();
        if running.is_some_and(|running| running.checked == review.checked) {
            return;
        }
        state.running = None;
        state.error = None;
        let after = state.after.as_ref();
        if after.is_some_and(|(checked, _)| *checked == review.checked) {
            return;
        }
        state.after = None;
        if review.checked.is_empty() {
            return;
        }
        let prepare = |song: &SongSnapshot| {
            AnalysisJob::prepare(&song.open(), &mix.range, mix.rate_hz, false)
        };
        let before = match state.before {
            Some(_) => Ok(None),
            None => prepare(review.proposal.base()).map(Some),
        };
        let jobs = before.and_then(|before| Ok((before, prepare(&preview.song)?)));
        let (before, after) = match jobs {
            Ok(jobs) => jobs,
            Err(error) => {
                state.error = Some(Notice::detail(m::REMEASURE_FAILED, error));
                return;
            }
        };
        let before_frames = before.as_ref().map_or(0, AnalysisJob::frame_count);
        let total_frames = before_frames + after.frame_count();
        let task = cx.spawn(async move |view, cx| {
            let progress = |done_frames, cx: &mut AsyncApp| {
                view.update(cx, |app, cx| app.remeasure_progress(done_frames, cx))
                    .unwrap_or(false)
            };
            let measured = async {
                if let Some(job) = before {
                    let Some(report) = measure(job, cx, progress).await? else {
                        return Ok(None);
                    };
                    view.update(cx, |app, _| {
                        if let Some(review) = &mut app.assistant.review {
                            review.remeasured.before = Some(Arc::new(report));
                        }
                    })
                    .ok();
                }
                let progress =
                    |done_frames, cx: &mut AsyncApp| progress(before_frames + done_frames, cx);
                measure(after, cx, progress).await
            }
            .await;
            view.update(cx, |app, cx| {
                let revision = app.session.revision();
                let Some(review) = &mut app.assistant.review else {
                    return;
                };
                let stale = review.stale(revision);
                let state = &mut review.remeasured;
                let Some(running) = state.running.take() else {
                    return;
                };
                match measured {
                    Ok(Some(report)) if !stale => state.after = Some((running.checked, report)),
                    Ok(_) => {}
                    Err(error) => state.error = Some(Notice::detail(m::REMEASURE_FAILED, error)),
                }
                cx.notify();
            })
            .ok();
        });
        state.running = Some(Running {
            checked: review.checked.clone(),
            done_frames: 0,
            total_frames,
            _task: task,
        });
        cx.notify();
    }

    /// Whether to go on. An edit of the song makes the proposal and its numbers out of date.
    fn remeasure_progress(&mut self, done_frames: u64, cx: &mut Context<Self>) -> bool {
        let revision = self.session.revision();
        let Some(review) = &mut self.assistant.review else {
            return false;
        };
        if review.stale(revision) {
            return false;
        }
        if let Some(running) = &mut review.remeasured.running {
            running.done_frames = done_frames;
            cx.notify();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use foil_audio::{AnalysisReport, ChannelAnalysis};
    use foil_dsp::{analysis::MixMeasurement, masking::Masking};
    use foil_project::session::ChannelId;

    use super::differences;

    fn report(channels: &[(ChannelId, Option<f64>, Option<f64>)]) -> AnalysisReport {
        let channels = channels.iter().map(|&(id, lufs, share)| ChannelAnalysis {
            id,
            mix: MixMeasurement {
                integrated_lufs: lufs,
                short_term_lufs: Vec::new(),
                loudest: None,
                true_peak: None,
                rms_db: None,
                crest_db: None,
                correlation: None,
                lowest_correlation: None,
                width_percent: None,
                octaves_db: None,
                overs: Vec::new(),
            },
            masking: Some(Masking {
                percent: share,
                maskers: Vec::new(),
                octaves_percent: Default::default(),
                passages: Vec::new(),
            }),
        });
        AnalysisReport {
            frames: 0..1,
            rate_hz: 48_000,
            channels: channels.collect(),
        }
    }

    #[test]
    fn differences_lead_with_the_changed_channels_and_the_largest_changes_of_masking() {
        let track = ChannelId::Track;
        let master = ChannelId::Master;
        let mut before = vec![(master, Some(-14.), None)];
        let mut after = vec![(master, Some(-14.5), None)];
        // Tracks 0 to 7 change by as many percent, and 0 by less than is shown.
        for ix in 0..8 {
            before.push((track(ix), Some(-20.), Some(50.)));
            after.push((track(ix), Some(-20.04), Some(50. - ix as f64)));
        }
        before.push((track(8), Some(-20.), Some(0.)));
        after.push((track(8), None, Some(0.)));
        let found = differences(
            &report(&before),
            &report(&after),
            &[track(8)].into(),
            &"Masked".into(),
        );
        let order: Vec<_> = found.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            order,
            [
                track(8),
                master,
                track(7),
                track(6),
                track(5),
                track(4),
                track(3),
                track(2)
            ]
        );
        assert_eq!(
            found[0].1,
            [("LUFS".into(), ["−20.0".to_owned(), "—".to_owned()])]
        );
        assert_eq!(
            found[2].1,
            [("Masked".into(), ["50 %".to_owned(), "43 %".to_owned()])]
        );
    }
}
