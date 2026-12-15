use crate::demo;
use crate::{
    history::{DecisionEdit, Edit, History, Switch},
    review::{self, Decision, Proposal, Status},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

pub(crate) const SONG: &str = "밤의 편지";
pub(crate) const BRANCH: &str = "main";
pub(crate) const BPM: f64 = 92.;
pub(crate) const BARS: usize = 64;
pub(crate) const RANGE: std::ops::Range<f64> = 16.0..32.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ChannelId {
    Vocal,
    Piano,
    Strings,
    Bass,
    Drums,
    Guitar,
    Pad,
    Harmony,
    Reverb,
    Delay,
    Master,
}
impl ChannelId {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vocal => "Vocal",
            Self::Piano => "Piano",
            Self::Strings => "Strings",
            Self::Bass => "Bass",
            Self::Drums => "Drums",
            Self::Guitar => "Guitar",
            Self::Pad => "Pad",
            Self::Harmony => "Harmony",
            Self::Reverb => "Reverb",
            Self::Delay => "Delay",
            Self::Master => "Master",
        }
    }
    pub(crate) fn is_source(self) -> bool {
        !matches!(self, Self::Reverb | Self::Delay | Self::Master)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ClipId {
    Take3,
    Take4,
    Piano,
    Strings,
    Bass,
    Drums,
    Guitar,
    Pad,
    Harmony,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum DeviceId {
    Eq,
    Comp,
    Glue,
    Plate,
    Tape,
    Limiter,
}
impl DeviceId {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Eq => "EQ",
            Self::Comp => "Compressor",
            Self::Glue => "Glue",
            Self::Plate => "Plate",
            Self::Tape => "Tape",
            Self::Limiter => "Limiter",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum ChangeId {
    VocalEq,
    PianoEq,
}

pub(crate) struct Channel {
    pub id: ChannelId,
    pub inserts: &'static [DeviceId],
    pub gain_db: f32,
    pub pan: f32,
    pub sends: &'static [(ChannelId, f32)],
    pub peak_dbfs: Option<f32>,
    pub instrument: Option<&'static str>,
    pub overview: Vec<(f64, f64)>,
}
impl Channel {
    pub fn levels(&self) -> [Option<f32>; 2] {
        [self.peak_dbfs, self.peak_dbfs.map(|db| db - 2.)]
    }
    pub fn input(&self) -> &'static str {
        self.instrument.unwrap_or(match self.id {
            ChannelId::Master => "Mix bus",
            ChannelId::Delay | ChannelId::Reverb => "FX return",
            ChannelId::Vocal => "In 1",
            ChannelId::Harmony => "In 2",
            ChannelId::Guitar => "In 3",
            _ => "MIDI",
        })
    }
}
pub(crate) struct Clip {
    pub id: ClipId,
    pub channel: ChannelId,
    pub name: &'static str,
    pub start: f64,
    pub end: f64,
    pub material: Material,
    pub volume: Vec<(f64, f32)>,
}
pub(crate) enum Material {
    Audio(Vec<(f32, f32)>),
    Midi(Vec<Note>),
}
pub(crate) struct Note {
    pub pitch: u8,
    pub start: f64,
    pub duration: f64,
    pub velocity: u8,
}
impl Clip {
    pub fn is_audio(&self) -> bool {
        matches!(self.material, Material::Audio(_))
    }
    pub fn param(&self) -> Param {
        if self.is_audio() {
            Param::ClipGain(self.id)
        } else {
            Param::Velocity(self.id)
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Param {
    Gain(ChannelId),
    Send(ChannelId, ChannelId),
    Pan(ChannelId),
    ClipGain(ClipId),
    Velocity(ClipId),
}
impl Param {
    pub fn bounds(self) -> (f32, f32) {
        match self {
            Self::Gain(_) | Self::ClipGain(_) => (-48., 6.),
            Self::Send(..) => (-48., 0.),
            Self::Pan(_) => (-100., 100.),
            Self::Velocity(_) => (1., 200.),
        }
    }
    pub fn integral(self) -> bool {
        matches!(self, Self::Pan(_) | Self::Velocity(_))
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Automation {
    pub channel: ChannelId,
    pub hz: u16,
    pub start: f64,
    pub end: f64,
    pub db: f32,
}
#[derive(Default, Clone, PartialEq)]
struct Mix {
    values: BTreeMap<Param, f32>,
    muted: BTreeSet<ChannelId>,
    solo: BTreeSet<ChannelId>,
    bypassed: BTreeSet<(ChannelId, DeviceId)>,
    eq: BTreeMap<ChangeId, Automation>,
}

pub(crate) struct Session {
    origin: u64,
    pub(crate) proposals: [Proposal; 2],
    pub(crate) preview: bool,
    history: History,
    channels: Vec<Channel>,
    clips: Vec<Rc<Clip>>,
    saved: Mix,
    mix: Mix,
}
impl Session {
    pub fn demo() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let origin = NEXT.fetch_add(1, Ordering::Relaxed);
        let channels = demo::channels();
        let clips: Vec<_> = demo::clips().into_iter().map(Rc::new).collect();
        let mut saved = Mix::default();
        for c in &channels {
            saved.values.insert(Param::Gain(c.id), c.gain_db);
            saved.values.insert(Param::Pan(c.id), c.pan);
            for &(target, db) in c.sends {
                saved.values.insert(Param::Send(c.id, target), db);
            }
        }
        for clip in &clips {
            saved
                .values
                .insert(clip.param(), if clip.is_audio() { 0. } else { 100. });
        }
        Self {
            channels,
            clips,
            mix: saved.clone(),
            origin,
            proposals: review::proposals(origin),
            preview: true,
            history: History::default(),
            saved,
        }
    }
    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }
    pub fn channel(&self, id: ChannelId) -> &Channel {
        self.channels
            .iter()
            .find(|c| c.id == id)
            .expect("every demo channel has a source")
    }
    pub fn clips(&self) -> &[Rc<Clip>] {
        &self.clips
    }
    pub fn clip(&self, id: ClipId) -> &Rc<Clip> {
        self.clips
            .iter()
            .find(|c| c.id == id)
            .expect("every demo clip has a source")
    }
    pub fn value(&self, p: Param) -> f32 {
        self.mix.values[&p]
    }
    pub fn reset_value(&self, p: Param) -> f32 {
        match p {
            Param::Send(..) | Param::Velocity(_) => self.saved.values[&p],
            _ => 0.,
        }
    }
    pub fn muted(&self, id: ChannelId) -> bool {
        self.mix.muted.contains(&id)
    }
    pub fn solo(&self, id: ChannelId) -> bool {
        self.mix.solo.contains(&id)
    }
    pub fn bypassed(&self, id: ChannelId, d: DeviceId) -> bool {
        self.mix.bypassed.contains(&(id, d))
    }
    pub fn dirty(&self) -> bool {
        self.mix != self.saved
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Command {
    Set(Param, f32),
    Mute(ChannelId),
    Solo(ChannelId),
    Bypass(ChannelId, DeviceId),
    ApplySelected,
    Discard,
    Undo,
    Redo,
}
#[derive(Debug, PartialEq)]
pub(crate) enum EditError {
    Invalid,
    Unavailable,
    Blocked(ChangeId),
}
impl Session {
    pub fn origin(&self) -> u64 {
        self.origin
    }
    pub fn automation(&self, id: ChangeId) -> Option<Automation> {
        self.mix.eq.get(&id).copied()
    }
    pub fn has_solo(&self) -> bool {
        !self.mix.solo.is_empty()
    }
    pub fn history(&self) -> &History {
        &self.history
    }
    pub fn execute(&mut self, command: Command) -> Result<(), EditError> {
        use Command::*;
        let edit = match command {
            Set(param, after) => {
                let (min, max) = param.bounds();
                if !(min..=max).contains(&after) || (param.integral() && after.fract() != 0.) {
                    return Err(EditError::Invalid);
                }
                let before = *self.mix.values.get(&param).ok_or(EditError::Invalid)?;
                if before == after {
                    return Ok(());
                }
                Edit::Value {
                    param,
                    before,
                    after,
                }
            }
            Mute(c) => Edit::Toggle {
                switch: Switch::Mute(c),
                before: self.muted(c),
            },
            Solo(c) if c.is_source() => Edit::Toggle {
                switch: Switch::Solo(c),
                before: self.solo(c),
            },
            Bypass(c, d) if self.channel(c).inserts.contains(&d) => Edit::Toggle {
                switch: Switch::Bypass(c, d),
                before: self.bypassed(c, d),
            },
            Solo(_) | Bypass(..) => return Err(EditError::Invalid),
            Undo | Redo => {
                let forward = matches!(command, Redo);
                let edit = self.history.step(forward).ok_or(EditError::Unavailable)?;
                self.write(edit, forward);
                return Ok(());
            }
            ApplySelected | Discard => {
                // Eligibility depends on the path and the base revision, never the playhead.
                let review = self.review(RANGE.start);
                let apply = matches!(command, ApplySelected);
                if apply && !review.can_apply {
                    return Err(review
                        .rows
                        .iter()
                        .find(|r| r.checked && r.block.is_some())
                        .map_or(EditError::Unavailable, |r| EditError::Blocked(r.id)));
                }
                if review.pending == 0 {
                    return Err(EditError::Unavailable);
                }
                let changes = review.rows.map(|r| {
                    (r.status == Status::Pending && (!apply || r.checked)).then(|| DecisionEdit {
                        id: r.id,
                        before: Decision {
                            status: r.status,
                            checked: r.checked,
                        },
                        original: self.automation(r.id),
                        proposal: r.proposed,
                    })
                });
                Edit::Batch {
                    status: if apply {
                        Status::Applied
                    } else {
                        Status::Discarded
                    },
                    changes,
                }
            }
        };
        self.write(edit, true);
        self.history.push(edit);
        Ok(())
    }
    fn write(&mut self, edit: Edit, forward: bool) {
        fn set<T: Ord>(set: &mut BTreeSet<T>, key: T, on: bool) {
            if on {
                set.insert(key);
            } else {
                set.remove(&key);
            }
        }
        match edit {
            Edit::Value {
                param,
                before,
                after,
            } => {
                self.mix
                    .values
                    .insert(param, if forward { after } else { before });
            }
            Edit::Toggle { switch, before } => {
                let on = forward != before;
                match switch {
                    Switch::Mute(c) => set(&mut self.mix.muted, c, on),
                    Switch::Solo(c) => set(&mut self.mix.solo, c, on),
                    Switch::Bypass(c, d) => set(&mut self.mix.bypassed, (c, d), on),
                }
            }
            Edit::Batch { status, changes } => {
                for e in changes.into_iter().flatten() {
                    let proposal = self.proposal_mut(e.id);
                    proposal.decision = if forward {
                        Decision {
                            status,
                            checked: false,
                        }
                    } else {
                        e.before
                    };
                    if status == Status::Applied {
                        if let Some(value) = if forward {
                            Some(e.proposal)
                        } else {
                            e.original
                        } {
                            self.mix.eq.insert(e.id, value);
                        } else {
                            self.mix.eq.remove(&e.id);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_approval_and_discard_share_history() {
        use Command::*;
        let mut s = Session::demo();
        let gain = Param::Gain(ChannelId::Vocal);
        s.set_preview(false);
        assert_eq!(s.review(18.).selected, 1);
        assert!(!s.dirty());
        s.execute(Set(gain, -4.)).unwrap();
        s.execute(ApplySelected).unwrap();
        let r = s.review(18.);
        assert_eq!((r.selected, r.pending), (0, 1));
        assert_eq!(s.automation(ChangeId::VocalEq).unwrap().db, -1.5);
        assert!(s.automation(ChangeId::PianoEq).is_none());
        s.execute(Discard).unwrap();
        assert_eq!(s.review(18.).pending, 0);
        s.execute(Undo).unwrap();
        assert_eq!(s.review(18.).pending, 1);
        s.set_checked(ChangeId::PianoEq, true);
        s.execute(Undo).unwrap();
        assert_eq!(s.review(18.).selected, 2);
        assert_eq!(s.value(gain), -4.);
        s.execute(Undo).unwrap();
        assert!(!s.dirty());
        assert!(!s.review(18.).preview);
        s.execute(Redo).unwrap();
        for value in [f32::NAN, 7., f32::INFINITY] {
            assert!(s.execute(Set(gain, value)).is_err());
        }
        s.execute(Set(gain, -4.)).unwrap();
        assert_eq!(s.history().future().len(), 2);
        s.execute(Set(gain, -3.)).unwrap();
        assert!(s.execute(Redo).is_err());
    }
    #[test]
    fn batch_is_atomic_and_discard_is_not_dirty() {
        use Command::*;
        let mut s = Session::demo();
        s.execute(Discard).unwrap();
        assert!(!s.dirty());
        s.execute(Undo).unwrap();
        s.set_checked(ChangeId::PianoEq, true);
        s.execute(ApplySelected).unwrap();
        assert_eq!(s.mix.eq.len(), 2);
        s.execute(Undo).unwrap();
        assert!(!s.dirty());
        assert_eq!(s.review(18.).selected, 2);
        s.execute(Redo).unwrap();
        assert_eq!(s.review(18.).pending, 0);
    }
    #[test]
    fn captured_mix_and_clip_defaults() {
        let s = Session::demo();
        assert!(!s.dirty());
        assert_eq!(
            s.channel(ChannelId::Vocal).levels(),
            [Some(-6.2), Some(-8.2)]
        );
        for id in [ChannelId::Harmony, ChannelId::Strings] {
            assert_eq!(s.channel(id).levels(), [None, None]);
        }
        assert_eq!(s.value(Param::Gain(ChannelId::Vocal)), -2.4);
        assert_eq!(
            s.value(Param::Send(ChannelId::Vocal, ChannelId::Delay)),
            -18.
        );
        assert_eq!(s.value(Param::Velocity(ClipId::Piano)), 100.);
        let take = s.clip(ClipId::Take3);
        assert_eq!(take.start..take.end, RANGE);
        assert_eq!(s.value(take.param()), 0.);
    }
}
