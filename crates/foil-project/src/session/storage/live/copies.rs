//! Content-addressed backing copies under the bundle's `media` directory.
use super::*;
use std::io::{Seek, SeekFrom};

pub(super) const MEDIA: &str = "media";
const CHUNK: usize = 1024 * 1024;
/// Above the largest supported backing: 20 minutes of 192 kHz stereo 32-bit WAV is under 1.8 GiB.
const MAX_MEDIA_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// A synced, hashed copy that is not yet part of the bundle. Dropping it removes the temporary file.
pub struct StagedMedia {
    dir: Dir,
    temp: String,
    digest: MediaDigest,
}

impl StagedMedia {
    pub fn digest(&self) -> MediaDigest {
        self.digest
    }

    /// A new read-only handle to the staged bytes, positioned at the start.
    pub fn reader(&self) -> Result<File, LiveStorageError> {
        open_regular(&self.dir, &self.temp)
    }

    /// Publishes without overwriting, after checking the staged bytes again. An existing copy is
    /// reused only if its bytes match.
    pub fn publish(self, kind: MediaKind) -> Result<(), LiveStorageError> {
        self.publish_unless(kind, &|| false)
    }

    /// [`Self::publish`] that gives up with [`LiveStorageError::Cancelled`] while it still checks
    /// bytes. Nothing is added to the bundle then.
    pub fn publish_unless(
        self,
        kind: MediaKind,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), LiveStorageError> {
        self.link(kind, cancel)?;
        self.sync()
    }

    /// Returns whether this call created the stored file.
    fn link(&self, kind: MediaKind, cancel: &dyn Fn() -> bool) -> Result<bool, LiveStorageError> {
        verify(&self.dir, &self.temp, self.digest, cancel)?;
        let name = media_name(self.digest, kind);
        let created = publish_new(&self.dir, &self.temp, &name, hard_link)?;
        if !created {
            verify(&self.dir, &name, self.digest, cancel)?;
        }
        Ok(created)
    }

    fn sync(&self) -> Result<(), LiveStorageError> {
        sync_dir(&self.dir).map_err(LiveStorageError::Unconfirmed)
    }
}

impl Drop for StagedMedia {
    fn drop(&mut self) {
        // A leftover temporary file is never referenced, so failing to remove it is harmless.
        self.dir.remove_file(&self.temp).ok();
    }
}

/// A backing file to read. Only [`LiveFile::open_media`] records the digest its bytes matched.
#[derive(Debug)]
pub struct MediaFile {
    file: File,
    verified: Option<MediaDigest>,
}

impl From<File> for MediaFile {
    fn from(file: File) -> Self {
        Self {
            file,
            verified: None,
        }
    }
}

impl MediaFile {
    pub fn verified(&self) -> Option<MediaDigest> {
        self.verified
    }

    /// Gives up the proof, because the handle can change the bytes it was made for.
    pub fn into_file(self) -> File {
        self.file
    }
}

fn media_name(digest: MediaDigest, kind: MediaKind) -> String {
    format!("{digest}.{}", kind.extension())
}

fn verify(
    dir: &Dir,
    name: &str,
    digest: MediaDigest,
    cancel: &dyn Fn() -> bool,
) -> Result<(), LiveStorageError> {
    let mut file = open_regular(dir, name)?;
    if stream(&mut file, &mut io::sink(), MAX_MEDIA_BYTES, cancel)?.0 != digest {
        return Err(Conflict);
    }
    Ok(())
}

pub(super) fn hard_link(dir: &Dir, from: &str, to: &str) -> io::Result<()> {
    dir.hard_link(from, dir, to)
}

/// Gives the synced temporary file `name` without replacing anything, and returns `false` if the
/// name is taken. Volumes without hard links first claim the name with a new empty file, so that
/// the complete bytes still appear in one rename.
pub(super) fn publish_new(
    dir: &Dir,
    temp: &str,
    name: &str,
    link: impl FnOnce(&Dir, &str, &str) -> io::Result<()>,
) -> io::Result<bool> {
    match link(dir, temp, name) {
        // A leftover temporary file is never referenced.
        Ok(()) => {
            dir.remove_file(temp).ok();
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(_) => {
            match dir.open_with(name, OpenOptions::new().write(true).create_new(true)) {
                Ok(claim) => drop(claim),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
                Err(e) => return Err(e),
            }
            if let Err(error) = dir.rename(temp, dir, name) {
                // The empty claim is ours; the failed rename is the error to report.
                dir.remove_file(name).ok();
                return Err(error);
            }
        }
    }
    Ok(true)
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

/// Copies at most `limit` bytes; a longer input is refused before the excess is written.
fn stream(
    input: &mut impl Read,
    output: &mut impl Write,
    limit: u64,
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
        length += read as u64;
        if length > limit {
            return Err(Invalid);
        }
        hash.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    Ok((MediaDigest(hash.finalize().into()), length))
}

pub(super) fn sync_dir(dir: &Dir) -> io::Result<()> {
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
        if before.len() > MAX_MEDIA_BYTES {
            return Err(Invalid);
        }
        let dir = self.media_dir()?;
        let temp = format!(".{}.tmp", Uuid::new_v4());
        let mut file = dir.open_with(&temp, OpenOptions::new().write(true).create_new(true))?;
        // Owns the temporary file from here on, so every early return removes it.
        let mut staged = StagedMedia {
            dir,
            temp,
            digest: MediaDigest([0; 32]),
        };
        let (digest, length) = stream(&mut input, &mut file, MAX_MEDIA_BYTES, cancel)?;
        let after = input.metadata()?;
        if length != before.len()
            || after.len() != before.len()
            || after.modified()? != before.modified()?
        {
            return Err(Conflict);
        }
        file.sync_all()?;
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
        cancel: &dyn Fn() -> bool,
    ) -> Result<MediaFile, LiveStorageError> {
        let mut source = open_regular(&self.media_dir()?, media_name(digest, kind))?;
        if source.metadata()?.len() > MAX_MEDIA_BYTES {
            return Err(Invalid);
        }
        let mut snapshot = tempfile::tempfile()?;
        if stream(&mut source, &mut snapshot, MAX_MEDIA_BYTES, cancel)?.0 != digest {
            return Err(Conflict);
        }
        snapshot.seek(SeekFrom::Start(0))?;
        Ok(MediaFile {
            file: snapshot,
            verified: Some(digest),
        })
    }

    pub(super) fn copy_media(
        &self,
        target: &LiveFile,
        digest: MediaDigest,
        kind: MediaKind,
        cancel: &dyn Fn() -> bool,
        created: &mut Vec<String>,
    ) -> Result<(), LiveStorageError> {
        let source = open_regular(&self.media_dir()?, media_name(digest, kind))?;
        let staged = target.stage(source, cancel)?;
        if staged.digest != digest {
            return Err(Conflict);
        }
        if staged.link(kind, cancel)? {
            created.push(media_name(digest, kind));
        }
        staged.sync()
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

    fn open(file: &LiveFile, digest: MediaDigest) -> Result<MediaFile, LiveStorageError> {
        file.open_media(digest, KIND, &|| false)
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
        file.copy_media(&other, digest, KIND, &|| false, &mut Vec::new())
            .unwrap();
        fs::remove_file(input).unwrap();
        let copy = open(&other, digest).unwrap();
        assert_eq!(copy.verified(), Some(digest));
        assert_eq!(read(copy.into_file()), b"backing bytes");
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
        let snapshot = open(&file, digest).unwrap();
        fs::write(&stored, b"tampered").unwrap();
        assert_eq!(read(snapshot.into_file()), b"backing bytes");
        assert!(matches!(open(&file, digest), Err(Conflict)));
        let other = bundle(dir.path(), "Other");
        assert!(matches!(
            file.copy_media(&other, digest, KIND, &|| false, &mut Vec::new()),
            Err(Conflict)
        ));
        assert_eq!(entries(&other), 0);
        let staged = file.stage_media(&input, &|| false).unwrap();
        assert!(matches!(staged.publish(KIND), Err(Conflict)));
        assert_eq!(fs::read(&stored).unwrap(), b"tampered");
        assert_eq!(entries(&file), 1);
    }

    #[test]
    fn staged_bytes_cannot_be_changed_through_the_reader_or_published_after_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        let staged = file.stage_media(&input, &|| false).unwrap();
        let mut reader = staged.reader().unwrap();
        assert!(reader.write_all(b"changed").is_err());
        assert!(reader.set_len(0).is_err());
        fs::write(
            file.path().with_file_name(MEDIA).join(&staged.temp),
            b"swapped",
        )
        .unwrap();
        assert!(matches!(staged.publish(KIND), Err(Conflict)));
        assert_eq!(entries(&file), 0);
    }

    #[test]
    fn publishing_without_hard_links_never_replaces_a_file() {
        fn unsupported(_: &Dir, _: &str, _: &str) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        let path = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(path.path(), ambient_authority()).unwrap();
        dir.write("temp", b"first").unwrap();
        assert!(publish_new(&dir, "temp", "name", unsupported).unwrap());
        assert!(dir.symlink_metadata("temp").is_err());
        assert_eq!(dir.read("name").unwrap(), b"first");
        dir.write("temp", b"second").unwrap();
        assert!(!publish_new(&dir, "temp", "name", unsupported).unwrap());
        assert_eq!(dir.read("name").unwrap(), b"first");
        // A failed rename leaves no empty claim behind.
        assert!(publish_new(&dir, "missing", "other", unsupported).is_err());
        assert!(dir.symlink_metadata("other").is_err());
    }

    #[test]
    fn oversized_input_is_refused_and_copies_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let input = source(dir.path());
        let file = bundle(dir.path(), "Set");
        let digest = add(&file, &input);
        assert!(matches!(
            file.open_media(digest, KIND, &|| true),
            Err(LiveStorageError::Cancelled)
        ));
        let other = bundle(dir.path(), "Other");
        assert!(matches!(
            file.copy_media(&other, digest, KIND, &|| true, &mut Vec::new()),
            Err(LiveStorageError::Cancelled)
        ));
        assert_eq!(entries(&other), 0);
        let staged = other.stage_media(&input, &|| false).unwrap();
        assert!(matches!(
            staged.publish_unless(KIND, &|| true),
            Err(LiveStorageError::Cancelled)
        ));
        assert_eq!(entries(&other), 0);
        // Sparse files: the length is refused without reading gigabytes.
        let stored = file
            .path()
            .with_file_name(MEDIA)
            .join(media_name(digest, KIND));
        for path in [&input, &stored] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(MAX_MEDIA_BYTES + 1)
                .unwrap();
        }
        assert!(matches!(file.stage_media(&input, &|| false), Err(Invalid)));
        assert!(matches!(open(&file, digest), Err(Invalid)));
        assert_eq!(entries(&file), 1);
        // An input that keeps growing is stopped at the limit.
        assert!(matches!(
            stream(&mut io::repeat(0), &mut io::sink(), 16, &|| false),
            Err(Invalid)
        ));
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
        assert!(open(&file, digest).is_err());
        assert!(file.stage_media(&input, &|| false).is_err());
    }
}
