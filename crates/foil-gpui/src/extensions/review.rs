//! A tool's proposal between its arrival and the user's decision. The song changes only when
//! the user applies the whole proposal after hearing its B.

use std::collections::BTreeSet;

use foil_project::{
    review::{
        music::{MusicChange, MusicChangeKey, MusicValue},
        proposal::{ApprovalAuthor, EditProposal, GroupId},
    },
    session::{ChannelId, Command},
};
use gpui_kit::{
    base::TestSupportExt as _,
    component::{Disableable as _, button::ButtonVariants as _},
    prelude::*,
    *,
};

use super::{CallPhase, Invocation};
use crate::{
    arrange::{FoilApp, button, column, row},
    comparison::ComparisonInput,
    editor::piano::pitch_name,
    messages::{
        Locale, Notice, assistant as assistant_m, clip_edit,
        extensions::{invoke as invoke_m, review as m},
        history::EXTENSION_PROVIDER,
        notice,
    },
    theme::palette,
};

/// How many pitch changes the summary spells out; the change list has all of them.
const SUMMARY_NOTES: usize = 8;

pub(crate) struct ToolReview {
    pub(crate) call: Invocation,
    proposal: EditProposal,
    /// Every group. A tool proposal is applied as a whole.
    groups: BTreeSet<GroupId>,
    rows: std::sync::Arc<[MusicChange]>,
    /// Bumped whenever B is built again, which also decides which request may still apply.
    generation: u64,
    preview: Option<Preview>,
    focus: FocusHandle,
    /// Why the last comparison or apply did not happen.
    notice: Option<Notice>,
}

/// What must be audible for B to be judged.
struct Preview {
    audible: bool,
    master_muted: bool,
    tracks: BTreeSet<ChannelId>,
}

impl FoilApp {
    /// Takes a proposal that passed the parent's checks. Never moves focus or switches panels.
    pub(crate) fn offer_extension_review(
        &mut self,
        call: Invocation,
        proposal: EditProposal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.extensions.review.is_some() || self.assistant_review_busy() {
            self.extension_status(m::REVIEW_BUSY.into(), cx);
            return;
        }
        if let Err(notice) = self.check_extension_call(&call, CallPhase::Review, window, cx) {
            self.extension_status(notice, cx);
            return;
        }
        let rows = proposal
            .groups()
            .iter()
            .flat_map(|group| group.rows())
            .map(|row| row.change().clone())
            .collect();
        self.extensions.review = Some(ToolReview {
            call,
            groups: proposal.groups().iter().map(|group| group.id()).collect(),
            proposal,
            rows,
            generation: 0,
            preview: None,
            focus: cx.focus_handle(),
            notice: None,
        });
        // Only a user who stayed with the run gets the comparison without asking, and it never
        // replaces one that belongs to something else.
        if self.panels.side == Some(crate::layout::Side::Tools)
            && !self.has_music_comparison()
            && !self.settings.is_open()
        {
            self.install_extension_comparison(cx);
        }
        self.extension_status(m::READY.into(), cx);
    }

    pub(crate) fn install_extension_comparison(&mut self, cx: &mut Context<Self>) {
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            return;
        }
        let rate = self
            .audio
            .as_ref()
            .and_then(|audio| audio.engine.as_ref())
            .map_or(48_000, |engine| engine.audition_rate().rate_hz);
        let Some(review) = &mut self.extensions.review else {
            return;
        };
        let Some(generation) = review.generation.checked_add(1) else {
            return;
        };
        review.generation = generation;
        review.preview = None;
        let built = ComparisonInput::proposal(
            &self.session,
            &review.proposal,
            &review.groups,
            review.rows.clone(),
            generation,
            rate,
        );
        match built {
            Ok((input, candidate, rows)) => {
                let tracks = review.proposal.targets(rows.iter().map(|row| row.change()));
                review.preview = Some(Preview {
                    audible: tracks.iter().all(|&track| candidate.is_audible(track)),
                    master_muted: candidate.silenced(ChannelId::Master),
                    tracks,
                });
                review.notice = None;
                let input = input.with_extension(review.call.request_id);
                self.set_music_comparison(input, cx);
            }
            Err(notice) => {
                review.notice = Some(notice);
                self.invalidate_music_comparison(cx);
            }
        }
        cx.notify();
    }

    /// Drops the proposal and anything waiting to apply it, leaving other approvals alone.
    /// Never resumes playback, so it is safe after Panic.
    pub(crate) fn discard_extension_review(&mut self, cx: &mut Context<Self>) {
        self.extensions.applying = None;
        let Some(review) = self.extensions.review.take() else {
            return;
        };
        if self.extension_owns_comparison(review.call.request_id) {
            self.clear_music_comparison(cx);
        }
        cx.notify();
    }

    fn dismiss_extension_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &self.extensions.review else {
            return;
        };
        if self.extension_owns_comparison(review.call.request_id) {
            self.close_music_comparison(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        self.discard_extension_review(cx);
    }

    fn extension_review_stale(&self, review: &ToolReview) -> bool {
        let song = review.call.song();
        song.origin != self.session.origin()
            || song.project_id != self.session.versions().project_id()
            || review.call.request().revision() != self.session.revision()
    }

    /// The reasons that can be shown while drawing. Applying also rechecks the whole invocation.
    fn extension_apply_blocked(&self) -> Option<Notice> {
        let review = self.extensions.review.as_ref()?;
        if self.extension_review_stale(review) {
            return Some(m::SONG_CHANGED.into());
        }
        if self.recording_busy() || self.recording_permission_pending() || self.recording_modal() {
            return Some(m::RECORDING.into());
        }
        if self.version_pending() || self.version_dialog_open() || self.replacing() {
            return Some(m::WAIT_DOCUMENT.into());
        }
        if !self.extension_overlap_current(&review.call) {
            return Some(invoke_m::OVERLAP_CHANGED.into());
        }
        let Some(preview) = review
            .preview
            .as_ref()
            .filter(|_| self.extension_owns_comparison(review.call.request_id))
        else {
            return Some(m::HEAR_B.into());
        };
        let blocked =
            self.proposal_audition_blocked(preview.master_muted, preview.audible, &preview.tracks)?;
        // A tool proposal has no rows to uncheck.
        Some(if blocked.is(assistant_m::TARGET_EXCLUDED) {
            m::TARGET_EXCLUDED.into()
        } else {
            blocked
        })
    }

    fn apply_extension_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extensions.applying.is_some() {
            return;
        }
        let Some(review) = &self.extensions.review else {
            return;
        };
        if let Some(notice) = self.extension_apply_blocked().or_else(|| {
            self.check_extension_call(&review.call, CallPhase::Apply, window, cx)
                .err()
        }) {
            self.fail_extension_apply(notice, cx);
            return;
        }
        let Some(review) = &self.extensions.review else {
            return;
        };
        let (request_id, generation) = (review.call.request_id, review.generation);
        let policy = self.extension_policy_check(&review.call, cx);
        self.extensions.applying = Some(cx.spawn_in(window, async move |app, cx| {
            let policy = policy.await;
            app.update_in(cx, |app, window, cx| {
                app.finish_extension_apply(request_id, generation, policy, window, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn finish_extension_apply(
        &mut self,
        request_id: uuid::Uuid,
        generation: u64,
        policy: Result<(), Notice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extensions.applying = None;
        cx.notify();
        let Some(review) = self.extensions.review.as_ref().filter(|review| {
            review.call.request_id == request_id && review.generation == generation
        }) else {
            return;
        };
        // `execute` would redirect an edit from another window to the main one.
        if window.window_handle() != self.window {
            return;
        }
        if let Some(notice) = policy
            .err()
            .or_else(|| self.extension_apply_blocked())
            .or_else(|| {
                self.check_extension_call(&review.call, CallPhase::Apply, window, cx)
                    .err()
            })
        {
            self.fail_extension_apply(notice, cx);
            return;
        }
        let approval = self
            .session
            .candidate_with(&review.proposal, &review.groups)
            .and_then(|_| {
                review.proposal.approval(
                    review.groups.clone(),
                    ApprovalAuthor::new(
                        review.call.key.as_str(),
                        EXTENSION_PROVIDER,
                        review.call.lease.package().version(),
                    ),
                )
            });
        let approval = match approval {
            Ok(approval) => approval,
            Err(error) => {
                self.fail_extension_apply(notice!(clip_edit::edit_error, cause = error => ref), cx);
                return;
            }
        };
        let revision = self.session.revision();
        // Taken while the song changes, so that the change can't discard it as stale.
        let Some(mut review) = self.extensions.review.take() else {
            return;
        };
        self.execute(Command::Approve(approval), window, cx);
        if self.session.revision() > revision
            && self
                .session
                .approvals()
                .iter()
                .any(|record| record.request_id() == request_id)
        {
            if self.extension_owns_comparison(request_id) {
                self.close_music_comparison(window, cx);
            }
            self.extension_status(m::APPLIED.into(), cx);
        } else {
            review.notice = Some(self.error.clone().unwrap_or_else(|| m::APPLY_FAILED.into()));
            self.extensions.review = Some(review);
        }
    }

    /// A proposal for a song that has moved on is dropped; anything else can be retried.
    fn fail_extension_apply(&mut self, notice: Notice, cx: &mut Context<Self>) {
        let Some(review) = &self.extensions.review else {
            return;
        };
        if self.extension_review_stale(review) {
            self.discard_extension_review(cx);
            self.extension_status(m::SONG_CHANGED.into(), cx);
        } else if let Some(review) = &mut self.extensions.review {
            review.notice = Some(notice);
            cx.notify();
        }
    }

    pub(crate) fn extension_review(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(review) = &self.extensions.review else {
            return div().into_any_element();
        };
        let p = palette(cx);
        let locale = Locale::get(cx);
        let call = &review.call;
        let package = call.lease.package();
        let title = package
            .commands()
            .iter()
            .find(|command| command.key() == &call.key)
            .map_or(call.key.as_str(), |command| command.title(locale.tag()))
            .to_owned();
        let request = call.request();
        let track = request
            .tracks()
            .first()
            .and_then(|&track| self.session.channel(track))
            .map_or("", |channel| channel.name());
        let tempo = review.proposal.base().tempo();
        let pulses = request.pulses();
        let [first, last] = [pulses.start, pulses.end.saturating_sub(1).max(pulses.start)]
            .map(|pulse| tempo.position(pulse).bar());
        let mut pitches = review.rows.iter().filter_map(pitch_change);
        let shown: Vec<_> = pitches
            .by_ref()
            .take(SUMMARY_NOTES)
            .map(|(_, before, after)| format!("{} → {}", pitch_name(before), pitch_name(after)))
            .collect();
        let more = pitches.count();
        let notes = shown.len() + more;
        let mut pitches = shown.join(" · ");
        if more > 0 {
            pitches.push_str(&format!(" · +{more}"));
        }
        let applying = self.extensions.applying.is_some();
        let owns = self.extension_owns_comparison(call.request_id);
        let stale = self.extension_review_stale(review);
        let blocked = self.extension_apply_blocked();
        let problem = review.notice.clone();
        let focus = review.focus.clone();

        let mut body = column()
            .id("extension-review")
            .track_focus(&focus)
            .test_support()
            .min_w_0()
            .w_full()
            .p_3()
            .gap_2()
            .child(
                div()
                    .id("extension-review-title")
                    .role(Role::Heading)
                    .test_support()
                    .aria_label(title.clone())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(label(
                "extension-review-source",
                m::source(
                    locale,
                    call.key.as_str(),
                    package.version(),
                    &call.source_name,
                ),
                p.secondary,
            ))
            .child(label(
                "extension-review-target",
                m::target(locale, track, first, last, notes),
                p.secondary,
            ))
            .child(label("extension-review-notes", pitches, p.text));
        if owns && !stale {
            body = body.child(self.music_audition_controls(p, cx));
        } else if !stale {
            body = body.child(
                row().child(
                    button("extension-show-comparison", m::SHOW_COMPARISON.text(cx))
                        .outline()
                        .on_click(cx.listener(move |app, _, window, cx| {
                            app.install_extension_comparison(cx);
                            focus.focus(window, cx);
                        })),
                ),
            );
        }
        if let Some(problem) = &problem {
            body = body.child(label(
                "extension-review-problem",
                problem.render(cx),
                p.text,
            ));
        }
        if let Some(blocked) = &blocked {
            body = body.child(label(
                "extension-apply-blocked",
                blocked.render(cx),
                p.secondary,
            ));
        }
        body.child(
            row()
                .gap_2()
                .flex_wrap()
                .child(
                    button("extension-apply", m::APPLY_ALL.text(cx))
                        .primary()
                        .loading(applying)
                        .disabled(applying || blocked.is_some())
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.apply_extension_review(window, cx);
                        })),
                )
                .child(
                    button("extension-discard", m::DISCARD.text(cx))
                        .outline()
                        .on_click(cx.listener(|app, _, window, cx| {
                            app.dismiss_extension_review(window, cx);
                        })),
                ),
        )
        .when(owns && !stale, |body| {
            body.child(self.music_change_list(p, None, cx).h_48().flex_none())
        })
        .into_any_element()
    }
}

fn pitch_change(row: &MusicChange) -> Option<(MusicChangeKey, u8, u8)> {
    match (&row.before()?.value, &row.after()?.value) {
        (MusicValue::Note { note: before, .. }, MusicValue::Note { note: after, .. })
            if before.pitch != after.pitch =>
        {
            Some((row.key(), before.pitch, after.pitch))
        }
        _ => None,
    }
}

fn label(
    id: &'static str,
    text: impl Into<SharedString>,
    color: Hsla,
) -> impl IntoElement + Styled {
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        .text_color(color)
        .child(text)
}
