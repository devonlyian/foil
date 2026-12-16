use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU8, Ordering::Relaxed},
};

use foil_audio::{
    AuditionCache, AuditionError, AuditionJob, AuditionPair, AuditionRate, AuditionSide,
    AuditionState as Playback, AuditionStatus,
};
use foil_project::{
    review::music::{ComparisonCacheKey, ComparisonMode},
    session::versions::SongSnapshot,
};
use gpui_kit::{App, AppContext, Context, Task};

use crate::{arrange::FoilApp, messages::Notice};

use super::music_copy as copy;

#[derive(Default)]
struct RenderProgress {
    cancelled: AtomicBool,
    percent: AtomicU8,
}

enum Render {
    Rendering(Arc<RenderProgress>),
    Ready(AuditionPair),
    Cancelled,
    Failed(Notice),
}

/// Window-owned A/B state. The caller supplies snapshots of the actual A and B
/// mixes and a key identifying their range, routes and selected changes.
#[derive(Default)]
pub(crate) struct AuditionState {
    cache: Option<Arc<Mutex<AuditionCache>>>,
    render: Option<Render>,
    key: Option<ComparisonCacheKey>,
    task: Option<Task<()>>,
    pub(super) side: AuditionSide,
    pub(super) looping: bool,
    pub(super) rate: Option<AuditionRate>,
    pub(super) blocked: Option<Notice>,
    generation: Option<u64>,
    heard_b: bool,
}

impl AuditionState {
    pub(crate) fn heard_b(&self) -> bool {
        self.heard_b
    }

    pub(super) fn observe(&mut self, status: Option<&AuditionStatus>) {
        let Some(generation) = self.generation else {
            return;
        };
        if let Some(status) = status.filter(|status| status.generation == generation) {
            if status.state == Playback::Fault {
                self.clear_playback();
                self.blocked = Some(match &status.failure {
                    Some(detail) => Notice::detail(copy::PLAY_FAILED, detail.clone()),
                    None => copy::PLAY_FAILED.into(),
                });
            } else {
                self.heard_b |= status.heard_b;
            }
        } else {
            self.generation = None;
        }
    }

    pub(super) fn started(&mut self, status: Option<&AuditionStatus>) {
        self.generation = status.map(|status| status.generation);
        self.blocked = None;
    }

    pub(super) fn playback<'a>(
        &self,
        status: Option<&'a AuditionStatus>,
    ) -> Option<&'a AuditionStatus> {
        status.filter(|status| Some(status.generation) == self.generation)
    }

    pub(super) fn clear_playback(&mut self) {
        self.generation = None;
        self.heard_b = false;
        self.blocked = None;
    }

    pub(super) fn has_request(&self) -> bool {
        self.key.is_some()
    }

    pub(super) fn progress(&self) -> Option<u8> {
        match &self.render {
            Some(Render::Rendering(progress)) => Some(progress.percent.load(Relaxed)),
            _ => None,
        }
    }

    pub(super) fn pair(&self) -> Option<&AuditionPair> {
        match &self.render {
            Some(Render::Ready(pair)) => Some(pair),
            _ => None,
        }
    }

    pub(super) fn feedback(&self) -> Option<Notice> {
        match &self.render {
            Some(Render::Failed(error)) => Some(error.clone()),
            Some(Render::Cancelled) => Some(copy::CANCELLED.into()),
            _ => None,
        }
    }

    pub(super) fn invalidate(&mut self, cx: &mut Context<FoilApp>) {
        self.clear_playback();
        self.key = None;
        self.release_render(cx);
    }

    pub(super) fn cancel(&mut self, cx: &mut Context<FoilApp>) {
        self.release_render(cx);
        self.render = Some(Render::Cancelled);
    }

    fn release_render(&mut self, cx: &App) {
        match self.render.take() {
            Some(Render::Rendering(progress)) => progress.cancelled.store(true, Relaxed),
            Some(Render::Ready(pair)) => cx
                .background_executor()
                .spawn(async move { drop(pair) })
                .detach(),
            _ => (),
        }
        if let Some(task) = self.task.take() {
            // An already-completed worker result may hold an unnamed audio file.
            // Let the weak completion reclaim it on the background executor.
            task.detach();
        }
    }

    pub(super) fn release(mut self, cx: &App) {
        self.release_render(cx);
        if let Some(cache) = self.cache.take() {
            cx.background_executor()
                .spawn(async move { drop(cache) })
                .detach();
        }
    }

    pub(super) fn prepare(
        &mut self,
        mut key: ComparisonCacheKey,
        songs: &[SongSnapshot; 2],
        rate: AuditionRate,
        cx: &mut Context<FoilApp>,
    ) -> bool {
        self.rate = Some(rate);
        key.rate_hz = rate.rate_hz;
        if self.key.as_ref() == Some(&key) {
            return false;
        }
        self.invalidate(cx);
        let progress = Arc::new(RenderProgress::default());
        self.render = Some(Render::Rendering(progress.clone()));
        self.key = Some(key.clone());
        let worker_progress = progress.clone();
        let cache = Arc::clone(self.cache.get_or_insert_with(Default::default));
        let songs = songs.clone();
        let work = cx.background_spawn(async move {
            let cancelled = || worker_progress.cancelled.load(Relaxed);
            if cancelled() {
                return Err(AuditionError::Cancelled);
            }
            let solo = match key.mode {
                ComparisonMode::Context => None,
                ComparisonMode::Solo(track) => Some(track),
            };
            let [a, b] = songs.map(|song| song.open());
            let job = AuditionJob::prepare(&a, &b, key.range.time, key.rate_hz, solo)?;
            let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
            job.render(&mut cache, cancelled, |done, total| {
                worker_progress
                    .percent
                    .store((u128::from(done) * 100 / u128::from(total)) as u8, Relaxed);
            })
        });
        let executor = cx.background_executor().clone();
        self.task = Some(cx.spawn(async move |view, cx| {
            let mut result = Some(work.await);
            let _closed_window = view.update(cx, |app, cx| {
                // A selection or output change may have landed before the next UI tick.
                app.refresh_music_comparison(cx);
                let audition = &mut app.comparison.audition;
                if matches!(&audition.render, Some(Render::Rendering(current)) if Arc::ptr_eq(current, &progress)) {
                    audition.render = result.take().map(|result| match result {
                        Ok(pair) => Render::Ready(pair),
                        Err(error) => Render::Failed(copy::render_error(error)),
                    });
                    cx.notify();
                }
            });
            if let Some(result) = result {
                executor.spawn(async move { drop(result) }).detach();
            }
        }));
        true
    }
}

impl Drop for AuditionState {
    fn drop(&mut self) {
        if let Some(Render::Rendering(progress)) = &self.render {
            progress.cancelled.store(true, Relaxed);
        }
    }
}
