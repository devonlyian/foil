//! Writes the files of a freeze or bounce. Everything here except `PrintJob::prepare` is for a
//! worker thread.

use std::{
    fs::{self, File},
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

use foil_dsp::wav::{SampleFormat, WavError, WavSpec, WavWriter};
use foil_project::session::{
    EditError, Session, SourceInfo,
    print::{PrintEdit, PrintPart, PrintPlan, Tail},
};

use crate::{
    ExportError, ExportJournal, SourceError,
    export::{TempFile, finish_file, sync_directory},
    probe_wav,
    range_render::{RangeError, RangePlan, RangePlanError, RangeRender},
};

/// The end of a tail fades out over this long, so cutting it cannot click.
const TAIL_FADES_PER_SECOND: u32 = 200;
const SILENCE: [[f32; 2]; 1024] = [[0.; 2]; 1024];

#[derive(Debug, thiserror::Error)]
pub enum PrintError {
    #[error("Rendering was cancelled.")]
    Cancelled,
    #[error("The rendered audio could not be read back: {0}")]
    Probe(SourceError),
    #[error("Media is missing ({0}). Locate it from the Project menu before rendering")]
    MissingMedia(usize),
    #[error(transparent)]
    Render(ExportError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<ExportError> for PrintError {
    fn from(error: ExportError) -> Self {
        match error {
            ExportError::Cancelled => Self::Cancelled,
            ExportError::MissingMedia { count } => Self::MissingMedia(count),
            ExportError::Io(error) => Self::Io(error),
            error => Self::Render(error),
        }
    }
}

impl From<RangePlanError> for PrintError {
    fn from(error: RangePlanError) -> Self {
        ExportError::from(error).into()
    }
}

impl From<RangeError> for PrintError {
    fn from(error: RangeError) -> Self {
        ExportError::from(error).into()
    }
}

impl From<WavError> for PrintError {
    fn from(error: WavError) -> Self {
        Self::Render(error.into())
    }
}

/// The files of one request, checked without touching the disk. Later edits cannot reach them.
pub struct PrintJob {
    plan: PrintPlan,
    session: Session,
    total_frames: u64,
}

impl PrintJob {
    pub fn prepare(plan: PrintPlan) -> Result<Self, PrintError> {
        let session = plan.song().open();
        let mut total_frames = 0_u64;
        for part in plan.parts() {
            let range = RangePlan::for_print(&session, part, plan.rate_hz(), plan.tail())?;
            let spec = file_spec(part, &range, plan.rate_hz())?;
            total_frames = total_frames.saturating_add(spec.frame_count);
        }
        Ok(Self {
            plan,
            session,
            total_frames,
        })
    }

    /// Renders every file into a new folder inside `root`, or none. With a journal, a later launch
    /// removes what a killed process left unfinished. `progress` ends with 1 only on success.
    pub fn run(
        self,
        root: &Path,
        journal: Option<&ExportJournal>,
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(f32),
    ) -> Result<PrintedFiles, PrintError> {
        fs::create_dir_all(root)?;
        let (temp, ()) =
            TempFile::create(&root.join("print"), journal, |path| fs::create_dir(path))?;
        let written = self
            .write(&temp.path, &cancelled, &mut progress)
            .and_then(|tails| Ok((publish(&temp.path, root, tails.len())?, tails)));
        // The published files are links or copies, so the unfinished folder always goes.
        let directory = written
            .as_ref()
            .ok()
            .map(|(directory, _)| directory.clone());
        let path = temp.path.clone();
        if let Err(cleanup) = temp.discard() {
            if let Some(directory) = directory {
                remove_published(&directory, self.plan.parts().len())?;
            }
            let reason = written
                .err()
                .map_or(String::new(), |error| format!("{error}; "));
            return Err(PrintError::Io(io::Error::new(
                cleanup.kind(),
                format!("{reason}could not remove {}: {cleanup}", path.display()),
            )));
        }
        let (directory, tails) = written?;
        let mut printed = PrintedFiles {
            plan: self.plan,
            files: Vec::with_capacity(tails.len()),
            directory,
            owned: true,
        };
        let checked = (|| {
            sync_directory(root)?;
            for (index, tail) in tails.into_iter().enumerate() {
                let path = printed.directory.join(file_name(index));
                printed
                    .files
                    .push((probe_wav(&path).map_err(PrintError::Probe)?, tail));
            }
            if cancelled() {
                return Err(PrintError::Cancelled);
            }
            Ok(())
        })();
        match checked {
            Ok(()) => {
                progress(1.);
                Ok(printed)
            }
            Err(error) => {
                printed.discard()?;
                Err(error)
            }
        }
    }

    /// Writes one file for each part and returns how many frames of tail each kept.
    fn write(
        &self,
        directory: &Path,
        cancelled: &impl Fn() -> bool,
        progress: &mut impl FnMut(f32),
    ) -> Result<Vec<u64>, PrintError> {
        let rate_hz = self.plan.rate_hz();
        let mut tails = Vec::with_capacity(self.plan.parts().len());
        let mut done = 0;
        for (index, part) in self.plan.parts().iter().enumerate() {
            if cancelled() {
                return Err(PrintError::Cancelled);
            }
            let range = RangePlan::for_print(&self.session, part, rate_hz, self.plan.tail())?;
            let spec = file_spec(part, &range, rate_hz)?;
            let file = BufWriter::new(File::create_new(directory.join(file_name(index)))?);
            let writer = if part.channels() == 1 {
                WavWriter::new_mono(file, spec)
            } else {
                WavWriter::new(file, spec)
            }?;
            tails.push(self.write_part(writer, spec, range, cancelled, |frames| {
                // The last hundredth is for publishing and reading back.
                progress(((done + frames) as f64 / self.total_frames as f64 * 0.99) as f32);
            })?);
            done += spec.frame_count;
        }
        sync_directory(directory)?;
        Ok(tails)
    }

    fn write_part(
        &self,
        mut writer: WavWriter<BufWriter<File>>,
        spec: WavSpec,
        range: RangePlan,
        cancelled: &impl Fn() -> bool,
        mut progress: impl FnMut(u64),
    ) -> Result<u64, PrintError> {
        let rate_hz = spec.sample_rate_hz;
        let body = range.content_end - range.frames.start;
        let padding = spec.frame_count - range.frame_count();
        let mut render = RangeRender::prepare(
            &range.plan,
            range.opener,
            range.frames.clone(),
            rate_hz,
            || !cancelled(),
        )?
        .ok_or(PrintError::Cancelled)?;
        let mut written = 0;
        // Where the tail ends is known only once all of it was rendered.
        let mut tail = Vec::new();
        while render.next(|| !cancelled())?.is_some() {
            let block = render.output(0);
            let kept = (body - written).min(block.len() as u64) as usize;
            writer.write_frames(&block[..kept])?;
            written += kept as u64;
            tail.extend_from_slice(&block[kept..]);
            progress(render.done_frames());
        }
        let kept = match self.plan.tail() {
            Tail::Off => 0,
            Tail::Auto(_) => {
                render
                    .heard_until()
                    .clamp(range.content_end, range.frames.end)
                    - range.content_end
            }
            Tail::Fixed(_) => range.frames.end - range.content_end,
        };
        tail.truncate(kept as usize);
        fade_out(&mut tail, (rate_hz / TAIL_FADES_PER_SECOND) as usize);
        writer.write_frames(&tail)?;
        // The writer was promised every frame it might need; `finish_at` cuts the rest off again.
        let mut silent = spec.frame_count - body - kept;
        while silent > 0 {
            let frames = silent.min(SILENCE.len() as u64);
            writer.write_frames(&SILENCE[..frames as usize])?;
            silent -= frames;
        }
        finish_file(writer, body + kept + padding)?;
        Ok(kept)
    }
}

/// The longest the file of `part` can get.
fn file_spec(part: &PrintPart, range: &RangePlan, rate_hz: u32) -> Result<WavSpec, PrintError> {
    let padding = part
        .padding(rate_hz)
        .map_err(|error| ExportError::Audio(error.into()))?;
    let spec = WavSpec {
        sample_rate_hz: rate_hz,
        sample_format: SampleFormat::Float32,
        frame_count: range.frame_count().saturating_add(padding),
    };
    let checked = if part.channels() == 1 {
        spec.validate_mono()
    } else {
        spec.validate()
    };
    match checked {
        Ok(()) => Ok(spec),
        Err(WavError::Overflow(_)) => Err(ExportError::TooLong.into()),
        Err(error) => Err(error.into()),
    }
}

fn fade_out(tail: &mut [[f32; 2]], frames: usize) {
    let frames = frames.min(tail.len());
    let start = tail.len() - frames;
    for (left, frame) in (0..frames).rev().zip(&mut tail[start..]) {
        let gain = left as f32 / frames as f32;
        *frame = frame.map(|sample| sample * gain);
    }
}

fn file_name(index: usize) -> String {
    format!("{:06}.wav", index + 1)
}

/// Moves the finished files into a folder of their own, whose name nothing removes at a later
/// launch. Never replaces a file.
fn publish(from: &Path, root: &Path, files: usize) -> Result<PathBuf, PrintError> {
    let directory = tempfile::Builder::new().prefix("").tempdir_in(root)?;
    for index in 0..files {
        let name = file_name(index);
        let (source, target) = (from.join(&name), directory.path().join(&name));
        // Not every file system has hard links.
        if fs::hard_link(&source, &target).is_err() {
            let mut copy = File::create_new(&target)?;
            io::copy(&mut File::open(&source)?, &mut copy)?;
            copy.sync_all()?;
        }
    }
    sync_directory(directory.path())?;
    Ok(directory.keep())
}

fn remove_published(directory: &Path, files: usize) -> io::Result<()> {
    for index in 0..files {
        match fs::remove_file(directory.join(file_name(index))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    fs::remove_dir(directory)
}

/// Finished files that no song refers to yet. Pass them to [`Self::commit`] or, on a worker
/// thread, to [`Self::discard`]; dropping them leaves the files behind.
pub struct PrintedFiles {
    plan: PrintPlan,
    /// With the frames of tail each kept, in the order of the parts of the plan.
    files: Vec<(SourceInfo, u64)>,
    directory: PathBuf,
    owned: bool,
}

impl PrintedFiles {
    pub fn sources(&self) -> impl Iterator<Item = &SourceInfo> {
        self.files.iter().map(|(source, _)| source)
    }

    /// The edit that puts the files in the song. They still belong to this until
    /// [`Self::commit`].
    pub fn take_edit(&mut self) -> Result<PrintEdit, EditError> {
        self.plan.clone().complete(self.files.clone())
    }

    /// A song refers to the files from now on.
    pub const fn commit(&mut self) {
        self.owned = false;
    }

    /// Removes the files unless a song refers to them.
    pub fn discard(self) -> Result<(), PrintError> {
        if self.owned {
            remove_published(&self.directory, self.plan.parts().len())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
