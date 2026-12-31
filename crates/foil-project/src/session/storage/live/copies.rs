//! Content-addressed backing copies under the bundle's `media` directory.
use super::*;
use cap_fs_ext::DirExt;
use std::io::{Seek, SeekFrom};

const MEDIA: &str = "media";
const CHUNK: usize = 1024 * 1024;

/// A synced, hashed copy that is not yet part of the bundle. Dropping it removes the temporary file.
pub struct StagedMedia {
    dir: Dir,
    temp: String,
    digest: MediaDigest,
    file: File,
}

impl StagedMedia {
    pub fn digest(&self) -> MediaDigest {
        self.digest
    }

    /// A handle to the staged bytes, positioned at the start. Handles share one cursor.
    pub fn reader(&self) -> Result<File, LiveStorageError> {
        let mut file = self.file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    }

    /// Publishes without overwriting. An existing copy is reused only if its bytes match.
    pub fn publish(self, kind: MediaKind) -> Result<(), LiveStorageError> {
        let name = media_name(self.digest, kind);
        match self.dir.hard_link(&self.temp, &self.dir, &name) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let mut existing = open_regular(&self.dir, &name)?;
                if stream(&mut existing, &mut io::sink(), &|| false)?.0 != self.digest {
                    return Err(Conflict);
                }
            }
            Err(e) => return Err(e.into()),
        }
        sync_dir(&self.dir).map_err(LiveStorageError::Unconfirmed)
    }
}

impl Drop for StagedMedia {
    fn drop(&mut self) {
        // A leftover temporary file is never referenced, so failing to remove it is harmless.
        self.dir.remove_file(&self.temp).ok();
    }
}

fn media_name(digest: MediaDigest, kind: MediaKind) -> String {
    format!("{digest}.{}", kind.extension())
}

/// Opens a regular file without following a link in its final component or blocking on a pipe.
fn open_regular(dir: &Dir, name: impl AsRef<Path>) -> Result<File, LiveStorageError> {
    let name = name.as_ref();
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = match dir.open_with(name, &options) {
        Ok(file) => file.into_std(),
        Err(e) => {
            return Err(match dir.symlink_metadata(name) {
                Ok(meta) if !meta.is_file() => Invalid,
                _ => e.into(),
            });
        }
    };
    if !file.metadata()?.is_file() {
        return Err(Invalid);
    }
    Ok(file)
}

fn stream(
    input: &mut impl Read,
    output: &mut impl Write,
    cancel: &dyn Fn() -> bool,
) -> Result<(MediaDigest, u64), LiveStorageError> {
    let mut buffer = vec![0; CHUNK];
    let mut hash = Sha256::new();
    let mut length = 0;
    loop {
        if cancel() {
            return Err(LiveStorageError::Cancelled);
        }
        let read = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        hash.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
        length += read as u64;
    }
    Ok((MediaDigest(hash.finalize().into()), length))
}

fn sync_dir(dir: &Dir) -> io::Result<()> {
    #[cfg(unix)]
    dir.try_clone()?.into_std_file().sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

impl LiveFile {
    fn media_dir(&self) -> Result<Dir, LiveStorageError> {
        Ok(self.root.open_dir_nofollow(MEDIA)?)
    }

    fn stage(
        &self,
        mut input: File,
        cancel: &dyn Fn() -> bool,
    ) -> Result<StagedMedia, LiveStorageError> {
        if self.is_read_only() {
            return Err(ReadOnly);
        }
        match self.root.create_dir(MEDIA) {
            Ok(()) => sync_dir(&self.root)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let before = input.metadata()?;
        let dir = self.media_dir()?;
        let temp = format!(".{}.tmp", Uuid::new_v4());
        let file = dir
            .open_with(
                &temp,
                OpenOptions::new().read(true).write(true).create_new(true),
            )?
            .into_std();
        // Owns the temporary file from here on, so every early return removes it.
        let mut staged = StagedMedia {
            dir,
            temp,
            digest: MediaDigest([0; 32]),
            file,
        };
        let (digest, length) = stream(&mut input, &mut staged.file, cancel)?;
        let after = input.metadata()?;
        if length != before.len()
            || after.len() != before.len()
            || after.modified()? != before.modified()?
        {
            return Err(Conflict);
        }
        staged.file.sync_all()?;
        staged.digest = digest;
        Ok(staged)
    }

    /// Copies a user-selected regular file into a temporary file inside the bundle.
    pub fn stage_media(
        &self,
        path: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<StagedMedia, LiveStorageError> {
        let name = path.file_name().ok_or(Invalid)?;
        let parent = Dir::open_ambient_dir(parent_dir(path), ambient_authority())?;
        self.stage(open_regular(&parent, name)?, cancel)
    }

    /// Returns a private, verified snapshot, so later changes to the bundle cannot reach the reader.
    pub fn open_media(
        &self,
        digest: MediaDigest,
        kind: MediaKind,
    ) -> Result<File, LiveStorageError> {
        let mut source = open_regular(&self.media_dir()?, media_name(digest, kind))?;
        let mut snapshot = tempfile::tempfile()?;
        if stream(&mut source, &mut snapshot, &|| false)?.0 != digest {
            return Err(Conflict);
        }
        snapshot.seek(SeekFrom::Start(0))?;
        Ok(snapshot)
    }

    pub(super) fn copy_media(
        &self,
        target: &LiveFile,
        digest: MediaDigest,
        kind: MediaKind,
    ) -> Result<(), LiveStorageError> {
        let source = open_regular(&self.media_dir()?, media_name(digest, kind))?;
        let staged = target.stage(source, &|| false)?;
        if staged.digest != digest {
            return Err(Conflict);
        }
        staged.publish(kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: MediaKind = MediaKind::Wav;

    fn bundle(dir: &Path, name: &str) -> LiveFile {
        LiveFile::create(&dir.join(name), &LiveSet::new(name).unwrap()).unwrap()
    }

    fn source(dir: &Path) -> PathBuf {
        let path = dir.join("backing.wav");
        fs::write(&path, b"backing bytes").unwrap();
        path
    }

    fn entries(file: &LiveFile) -> usize {
        fs::read_dir(file.path().with_file_name(MEDIA))
            .unwrap()
            .count()
    }

    fn add(file: &LiveFile, path: &Path) -> MediaDigest {
        let staged = file.stage_media(path, &|| false).unwrap();
        let digest = staged.digest();
        staged.publish(KIND).unwrap();
        digest
    }

    fn read(mut file: File) -> Vec<u8> {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn copies_are_verified_deduplicated_and_portable() {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        let digest = add(&file, &input);
        assert_eq!(add(&file, &input), digest);
        assert_eq!(entries(&file), 1);
        let other = bundle(dir.path(), "Other");
        file.copy_media(&other, digest, KIND).unwrap();
        fs::remove_file(input).unwrap();
        assert_eq!(
            read(other.open_media(digest, KIND).unwrap()),
            b"backing bytes"
        );
    }

    #[test]
    fn changed_copy_is_rejected_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        let digest = add(&file, &input);
        let stored = file
            .path()
            .with_file_name(MEDIA)
            .join(media_name(digest, KIND));
        let snapshot = file.open_media(digest, KIND).unwrap();
        fs::write(&stored, b"tampered").unwrap();
        assert_eq!(read(snapshot), b"backing bytes");
        assert!(matches!(file.open_media(digest, KIND), Err(Conflict)));
        let other = bundle(dir.path(), "Other");
        assert!(matches!(
            file.copy_media(&other, digest, KIND),
            Err(Conflict)
        ));
        assert_eq!(entries(&other), 0);
        let staged = file.stage_media(&input, &|| false).unwrap();
        assert!(matches!(staged.publish(KIND), Err(Conflict)));
        assert_eq!(fs::read(&stored).unwrap(), b"tampered");
        assert_eq!(entries(&file), 1);
    }

    #[test]
    fn cancelled_and_read_only_staging_leave_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        assert!(matches!(
            file.stage_media(&input, &|| true),
            Err(LiveStorageError::Cancelled)
        ));
        let (reader, _) = LiveFile::open(file.path()).unwrap();
        assert!(matches!(
            reader.stage_media(&input, &|| false),
            Err(ReadOnly)
        ));
        assert_eq!(entries(&file), 0);
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_are_never_followed() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        let link = dir.path().join("link.wav");
        symlink(&input, &link).unwrap();
        assert!(file.stage_media(&link, &|| false).is_err());

        let digest = add(&file, &input);
        let media = file.path().with_file_name(MEDIA);
        let outside = dir.path().join("outside");
        fs::rename(&media, &outside).unwrap();
        symlink(&outside, &media).unwrap();
        assert!(file.open_media(digest, KIND).is_err());
        assert!(file.stage_media(&input, &|| false).is_err());
    }
}
