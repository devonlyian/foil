//! Songs kept beside the project to compare the mix with. They are not part of the music:
//! every branch shares them, and Undo and exports leave them alone.

use std::path::Path;

use super::*;

pub const MAX_REFERENCES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReferenceId(pub(super) u64);

impl ReferenceId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub(super) id: ReferenceId,
    pub(super) path: Arc<Path>,
    pub(super) start: Time,
}

impl Reference {
    pub const fn id(&self) -> ReferenceId {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where a comparison with part of the song begins in this file.
    pub const fn start(&self) -> Time {
        self.start
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReferenceError {
    #[error("The demo has no references")]
    Demo,
    #[error("The file path cannot be stored in a project")]
    Path,
    #[error("A project can have at most {MAX_REFERENCES} references")]
    Limit,
    #[error("The reference is no longer in the project")]
    Missing,
    #[error("The project has exhausted its edit identifiers")]
    Exhausted,
}

fn storable(path: &Path) -> Result<Arc<Path>, ReferenceError> {
    if path.is_absolute() && path.to_str().is_some() {
        Ok(Arc::from(path))
    } else {
        Err(ReferenceError::Path)
    }
}

impl Session {
    pub fn references(&self) -> &[Reference] {
        &self.versions.references
    }

    pub fn reference(&self, id: ReferenceId) -> Option<&Reference> {
        self.references()
            .iter()
            .find(|reference| reference.id == id)
    }

    /// Adds a file, or returns the reference that already uses it.
    pub fn add_reference(&mut self, path: &Path) -> Result<ReferenceId, ReferenceError> {
        if self.is_demo() {
            return Err(ReferenceError::Demo);
        }
        let path = storable(path)?;
        if let Some(known) = self.references().iter().find(|known| known.path == path) {
            return Ok(known.id);
        }
        if self.references().len() >= MAX_REFERENCES {
            return Err(ReferenceError::Limit);
        }
        let id = ReferenceId(self.versions.next_reference);
        let next = id.0.checked_add(1).ok_or(ReferenceError::Exhausted)?;
        self.versions.touch()?;
        self.versions.next_reference = next;
        self.versions.references.push(Reference {
            id,
            path,
            start: Time::ZERO,
        });
        Ok(id)
    }

    pub fn remove_reference(&mut self, id: ReferenceId) -> Result<(), ReferenceError> {
        let ix = self.reference_index(id)?;
        self.versions.touch()?;
        self.versions.references.remove(ix);
        Ok(())
    }

    pub fn set_reference_start(
        &mut self,
        id: ReferenceId,
        start: Time,
    ) -> Result<(), ReferenceError> {
        let ix = self.reference_index(id)?;
        if self.versions.references[ix].start != start {
            self.versions.touch()?;
            self.versions.references[ix].start = start;
        }
        Ok(())
    }

    /// Points a reference at the file's new place.
    pub fn locate_reference(&mut self, id: ReferenceId, path: &Path) -> Result<(), ReferenceError> {
        let ix = self.reference_index(id)?;
        let path = storable(path)?;
        if self.versions.references[ix].path != path {
            self.versions.touch()?;
            self.versions.references[ix].path = path;
        }
        Ok(())
    }

    fn reference_index(&self, id: ReferenceId) -> Result<usize, ReferenceError> {
        self.references()
            .iter()
            .position(|reference| reference.id == id)
            .ok_or(ReferenceError::Missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{
        fixtures::at,
        versions::{VersionError, VersionFrom, VersionOp},
    };

    fn file(name: &str) -> PathBuf {
        Path::new(if cfg!(windows) { "C:\\" } else { "/" }).join(name)
    }

    fn save(session: &mut Session) {
        let point = session.save_point();
        session.mark_saved(point);
        assert!(!session.dirty());
    }

    #[test]
    fn reference_changes_need_saving_but_are_not_edits() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        save(&mut session);
        let before = (session.history().past().len(), session.revision());

        let id = session.add_reference(&file("a.wav")).unwrap();
        assert!(session.dirty());
        save(&mut session);
        session.set_reference_start(id, at(5)).unwrap();
        assert!(session.dirty());
        save(&mut session);
        session.locate_reference(id, &file("b.wav")).unwrap();
        assert!(session.dirty());
        assert_eq!(session.reference(id).unwrap().path(), file("b.wav"));
        assert_eq!(session.reference(id).unwrap().start(), at(5));
        save(&mut session);

        // The same file, place and position change nothing.
        assert_eq!(session.add_reference(&file("b.wav")), Ok(id));
        session.set_reference_start(id, at(5)).unwrap();
        session.locate_reference(id, &file("b.wav")).unwrap();
        assert!(!session.dirty());

        session.remove_reference(id).unwrap();
        assert!(session.dirty());
        assert!(session.references().is_empty());
        assert_eq!((session.history().past().len(), session.revision()), before);
        assert_eq!(session.remove_reference(id), Err(ReferenceError::Missing));
        assert_ne!(session.add_reference(&file("b.wav")).unwrap(), id);
    }

    #[test]
    fn a_reference_is_refused_without_changing_the_project() {
        let mut session = Session::empty();
        assert_eq!(
            session.add_reference(Path::new("a.wav")),
            Err(ReferenceError::Path)
        );
        assert!(!session.dirty());
        for ix in 0..MAX_REFERENCES {
            session.add_reference(&file(&format!("{ix}.wav"))).unwrap();
        }
        save(&mut session);
        assert_eq!(
            session.add_reference(&file("more.wav")),
            Err(ReferenceError::Limit)
        );
        assert!(!session.dirty());
        assert!(session.add_reference(&file("0.wav")).is_ok());
        assert_eq!(
            Session::demo().add_reference(&file("a.wav")),
            Err(ReferenceError::Demo)
        );
    }

    #[test]
    fn a_reference_added_during_a_save_still_needs_saving() {
        let mut session = Session::empty();
        let point = session.save_point();
        session.add_reference(&file("a.wav")).unwrap();
        session.mark_saved(point);
        assert!(session.dirty());
    }

    #[test]
    fn references_follow_branches_and_outdate_prepared_versions() {
        let mut session = Session::empty();
        let branch = |session: &Session, name: &str| {
            session
                .prepare_version(VersionOp::CreateBranch {
                    name: name.into(),
                    from: VersionFrom::Working,
                    switch: true,
                })
                .unwrap()
        };
        let stale = branch(&session, "Stale");
        let id = session.add_reference(&file("a.wav")).unwrap();
        assert_eq!(session.commit_version(stale), Err(VersionError::Stale));
        assert_eq!(session.references().len(), 1);

        let main = session.versions().active_branch();
        let other = branch(&session, "Other");
        session.commit_version(other).unwrap();
        assert_eq!(session.reference(id).unwrap().path(), file("a.wav"));
        session.set_reference_start(id, at(3)).unwrap();
        let back = session.prepare_version(VersionOp::Switch(main)).unwrap();
        session.commit_version(back).unwrap();
        assert_eq!(session.reference(id).unwrap().start(), at(3));
    }
}
