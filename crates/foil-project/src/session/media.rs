use super::versions::VersionMediaDelta;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelinkAction {
    Locate,
    Collect,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct MediaRelink {
    origin: u64,
    base_revision: u64,
    action: RelinkAction,
    sources: Vec<(MediaId, SourceInfo)>,
    collected: Vec<storage::MediaRelocation>,
}

impl MediaRelink {
    pub fn new(
        session: &Session,
        action: RelinkAction,
        sources: Vec<(MediaId, SourceInfo)>,
    ) -> Self {
        Self {
            origin: session.origin,
            base_revision: session.revision,
            action,
            sources,
            collected: Vec::new(),
        }
    }

    pub fn collect(session: &Session, sources: Vec<storage::MediaRelocation>) -> Self {
        Self {
            origin: session.origin,
            base_revision: session.revision,
            action: RelinkAction::Collect,
            sources: Vec::new(),
            collected: sources,
        }
    }
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RelinkDelta {
    action: RelinkAction,
    changes: MediaChanges,
    versions: VersionMediaDelta,
}

#[derive(Debug, Clone, Default)]
pub(super) struct MediaChanges(pub(super) Vec<(MediaSource, MediaSource)>);

impl MediaChanges {
    pub(super) fn prepare(
        media: &[MediaSource],
        collected: &RecordingRebases<'_>,
    ) -> Result<Self, EditError> {
        let mut changes = Vec::new();
        for before in media {
            if let Some(replacement) = collected.replacement(before) {
                replacement.duration()?;
                if replacement.rate_hz() != before.fingerprint().rate_hz()
                    || replacement.channels() != before.fingerprint().channels()
                    || replacement.total_frames() != before.fingerprint().total_frames()
                    || replacement.format() != before.fingerprint().format()
                    || replacement.byte_len() != before.fingerprint().byte_len()
                {
                    return Err(EditError::MediaMismatch(replacement.path().to_owned()));
                }
                let mut after = before.clone();
                collected.apply(&mut after);
                changes.push((before.clone(), after));
            }
        }
        Ok(Self(changes))
    }

    pub(super) fn applies_to(&self, source: &[MediaSource], forward: bool) -> bool {
        self.0.iter().any(|(before, after)| {
            let previous = if forward { before } else { after };
            source
                .binary_search_by_key(&previous.id(), MediaSource::id)
                .is_ok_and(|ix| &source[ix] == previous)
        })
    }

    pub(super) fn write(&self, source: &mut [MediaSource], forward: bool) {
        for (before, after) in &self.0 {
            let (before, after) = if forward {
                (before, after)
            } else {
                (after, before)
            };
            if let Ok(ix) = source.binary_search_by_key(&before.id(), MediaSource::id)
                && &source[ix] == before
            {
                source[ix] = after.clone();
            }
        }
    }

    pub(super) fn references(&self, changes: &RecordingRebases<'_>) -> bool {
        self.0.iter().any(|(before, after)| {
            changes.replacement(before).is_some() || changes.replacement(after).is_some()
        })
    }

    pub(super) fn rebase_recordings(&mut self, changes: &RecordingRebases<'_>) {
        for (before, after) in &mut self.0 {
            changes.apply(before);
            changes.apply(after);
        }
    }
}

impl RelinkDelta {
    pub(crate) fn rebase_recordings(delta: &mut Arc<Self>, changes: &RecordingRebases<'_>) {
        if delta.changes.references(changes) || delta.versions.references(changes) {
            let delta = Arc::make_mut(delta);
            delta.changes.rebase_recordings(changes);
            delta.versions.rebase_recordings(changes);
        }
    }

    pub const fn action(&self) -> RelinkAction {
        self.action
    }

    pub fn changes(&self) -> &[(MediaSource, MediaSource)] {
        &self.changes.0
    }

    pub fn count(&self) -> usize {
        self.changes.0.len() + self.versions.count()
    }
}

impl Session {
    pub(super) fn prepare_relink(
        &self,
        relink: MediaRelink,
    ) -> Result<Option<RelinkDelta>, EditError> {
        if self.is_demo() {
            return Err(EditError::Unavailable);
        }
        let MediaRelink {
            origin,
            base_revision,
            action,
            mut sources,
            collected,
        } = relink;
        if origin != self.origin || base_revision != self.revision {
            return Err(EditError::StaleRelink);
        }
        if !collected.is_empty() {
            let relocations = RecordingRebases::new(&collected);
            let changes = MediaChanges::prepare(&self.media, &relocations)?;
            let versions = self.versions.prepare_collection(&relocations)?;
            let delta = RelinkDelta {
                action,
                changes,
                versions,
            };
            return Ok((delta.count() > 0).then_some(delta));
        }
        sources.sort_unstable_by_key(|(id, _)| *id);
        if sources.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || sources.iter().any(|(id, _)| self.media(*id).is_none())
        {
            return Err(EditError::Invalid);
        }

        let mut changes = Vec::new();
        for (id, source) in sources {
            let before = self.media(id).expect("validated media ID");
            let original = before.fingerprint();
            source.duration()?;
            if source.rate_hz != original.rate_hz
                || source.channels != original.channels
                || source.total_frames != original.total_frames
            {
                return Err(EditError::MediaMismatch(source.canonical_path));
            }
            if source.format() != PcmFormat::F32 && (before.rendered || self.recorded_as_take(id)) {
                return Err(EditError::InvalidSource(source.canonical_path));
            }
            if !before.offline && *original == source {
                continue;
            }
            let after = MediaSource {
                id,
                fingerprint: Arc::new(source),
                offline: false,
                rendered: before.rendered,
                file_timing: before.file_timing.clone(),
            };
            changes.push((before.clone(), after));
        }
        Ok((!changes.is_empty()).then_some(RelinkDelta {
            action,
            changes: MediaChanges(changes),
            versions: VersionMediaDelta::default(),
        }))
    }

    /// Whether a recorded take plays this file, on a track or set aside by a freeze.
    fn recorded_as_take(&self, id: MediaId) -> bool {
        let frozen = self.mix.frozen.values();
        self.takes
            .iter()
            .chain(frozen.flat_map(|frozen| &frozen.content.takes))
            .any(|take| take.media() == id && take.kind() == TakeKind::Recorded)
    }

    pub(super) fn write_relink(&mut self, delta: &RelinkDelta, forward: bool) {
        if delta.changes.applies_to(&self.media, forward) {
            delta
                .changes
                .write(Arc::make_mut(&mut self.media).as_mut_slice(), forward);
        }
        self.versions.write_collection(&delta.versions, forward);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::fixtures::{NEW_TRACK, add, at, batch, media, recording_source, source},
        *,
    };

    #[test]
    fn relink_round_trips_with_the_import_that_created_its_media() {
        let mut session = Session::empty();
        let original = source("original.wav", 48_000, 48_000);
        let located = source("located.wav", 48_000, 48_000);
        add(&mut session, vec![original.clone()], Time::ZERO, NEW_TRACK);
        let id = media(&session.clips()[0]);
        let revision = session.structure_revision();
        let relink = MediaRelink::new(&session, RelinkAction::Locate, vec![(id, located.clone())]);
        session.execute(Command::RelinkMedia(relink)).unwrap();
        assert_eq!(session.media(id).unwrap().fingerprint(), &located);
        assert_eq!(session.structure_revision(), revision + 1);
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.media(id).unwrap().fingerprint(), &original);
        session.execute(Command::Undo).unwrap();
        assert!(session.media(id).is_none());
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.media(id).unwrap().fingerprint(), &original);
        session.execute(Command::Redo).unwrap();
        assert_eq!(session.media(id).unwrap().fingerprint(), &located);
        assert_eq!(session.structure_revision(), revision + 5);
    }

    #[test]
    fn tempo_map_relink_keeps_the_file_tempo() {
        let mut session = Session::empty();
        let original = source("original.wav", 48_000, 48_000);
        let batch = ImportBatch::new(
            session.origin(),
            session.revision(),
            vec![original],
            Time::ZERO,
            NEW_TRACK,
        )
        .with_tempos(vec![Some(crate::time::TempoRate::from_bpm(92.5).unwrap())])
        .unwrap();
        session.execute(Command::Import(batch)).unwrap();
        let id = media(&session.clips()[0]);
        let timing = session.media(id).unwrap().file_timing().cloned();
        assert!(timing.is_some());
        let located = source("located.wav", 48_000, 48_000);
        let relink = MediaRelink::new(&session, RelinkAction::Locate, vec![(id, located)]);
        session.execute(Command::RelinkMedia(relink)).unwrap();
        assert_eq!(session.media(id).unwrap().file_timing(), timing.as_ref());
        session.execute(Command::Undo).unwrap();
        assert_eq!(session.media(id).unwrap().file_timing(), timing.as_ref());
    }

    #[test]
    fn relink_is_atomic_and_checks_ids_before_sources() {
        let mut session = Session::empty();
        let a = source("a.wav", 48_000, 48_000);
        let b = source("b.wav", 48_000, 48_000);
        add(&mut session, vec![a.clone(), b], Time::ZERO, NEW_TRACK);
        let first = media(&session.clips()[0]);
        let second = media(&session.clips()[1]);
        let located = source("located.wav", 48_000, 48_000);
        let shorter = source("short.wav", 48_000, 24_000);
        let revision = session.revision();
        for (sources, error) in [
            (
                vec![(first, shorter.clone()), (MediaId(99), located.clone())],
                EditError::Invalid,
            ),
            (
                vec![(first, shorter.clone()), (first, located.clone())],
                EditError::Invalid,
            ),
            (
                vec![(second, shorter.clone()), (first, located.clone())],
                EditError::MediaMismatch(shorter.canonical_path.clone()),
            ),
        ] {
            let relink = MediaRelink::new(&session, RelinkAction::Locate, sources);
            assert_eq!(session.execute(Command::RelinkMedia(relink)), Err(error));
            assert_eq!(session.revision(), revision);
            assert_eq!(session.media(first).unwrap().fingerprint(), &a);
        }

        let stale = MediaRelink::new(&session, RelinkAction::Locate, vec![(first, located)]);
        session.execute(Command::Mute(ChannelId::Master)).unwrap();
        assert_eq!(
            session.execute(Command::RelinkMedia(stale.clone())),
            Err(EditError::StaleRelink)
        );
        assert_eq!(
            Session::demo().execute(Command::RelinkMedia(stale)),
            Err(EditError::Unavailable)
        );
    }

    #[test]
    fn locating_an_inactive_recording_requires_a_float_source() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let original = recording_source("missing.wav", 48_000);
        session
            .execute(Command::RecordPass(
                RecordedPass::new(
                    session.origin(),
                    session.revision(),
                    Time::ZERO..at(1),
                    vec![RecordedTrack::new(track, original.clone(), Time::ZERO)],
                )
                .with_activation(false),
            ))
            .unwrap();
        let id = session.takes()[0].media();
        let mut restored =
            Session::from_project_file(session.to_project_file().unwrap(), None, vec![None])
                .unwrap();
        let mut wrong = original.clone();
        wrong.format = PcmFormat::I32;
        let relink = |session: &Session, source| {
            Command::RelinkMedia(MediaRelink::new(
                session,
                RelinkAction::Locate,
                vec![(id, source)],
            ))
        };
        assert!(matches!(
            restored.execute(relink(&restored, wrong)),
            Err(EditError::InvalidSource(_))
        ));
        assert!(restored.media(id).unwrap().is_offline());
        let right = recording_source("located.wav", 48_000);
        restored.execute(relink(&restored, right.clone())).unwrap();
        assert_eq!(
            restored.media_in_use().next().unwrap().fingerprint(),
            &right
        );
        assert_eq!(restored.media_for_playback().count(), 0);
        restored.execute(Command::Undo).unwrap();
        assert!(restored.media(id).unwrap().is_offline());
    }

    #[test]
    fn identical_online_media_is_a_no_op_but_identical_offline_media_can_be_located() {
        let mut session = Session::empty();
        let take = source("take.wav", 48_000, 48_000);
        add(&mut session, vec![take.clone()], Time::ZERO, NEW_TRACK);
        let id = media(&session.clips()[0]);
        let relink = |session: &Session| {
            MediaRelink::new(session, RelinkAction::Locate, vec![(id, take.clone())])
        };
        let history_len = session.history().past().len();
        session
            .execute(Command::RelinkMedia(relink(&session)))
            .unwrap();
        assert_eq!(session.history().past().len(), history_len);

        Arc::make_mut(&mut session.media)[0].offline = true;
        session
            .execute(Command::RelinkMedia(relink(&session)))
            .unwrap();
        assert!(!session.media(id).unwrap().is_offline());
        session.execute(Command::Undo).unwrap();
        assert!(session.media(id).unwrap().is_offline());

        let import = batch(&session, vec![take], Time::ZERO, NEW_TRACK);
        session.execute(import).unwrap();
        let new_id = media(&session.clips()[1]);
        assert_ne!(id, new_id);
        assert!(!session.media(new_id).unwrap().is_offline());
        assert!(session.media(id).unwrap().is_offline());
    }
}
