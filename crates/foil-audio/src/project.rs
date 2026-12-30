use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io,
    ops::Range,
    sync::Arc,
};

use foil_dsp::{
    resample::RateReader,
    wav::{SampleFormat, WavInfo, WavReader},
};
use foil_project::{
    session::{
        Channel, ChannelId, ClipId, DeviceId, Material, MediaSource, Param, PcmFormat, Session,
        SourceInfo,
        print::{PrintPart, PrintPoint},
        timing::AudioWarp,
    },
    time::{TempoRate, Time},
};

use crate::{
    AudioError, ClipPlan, ClipSource, FadePlan, INVALID_SOURCE_RANGE, MAX_BUSES, MAX_TRACKS,
    MasterMix, MediaKey, MixSlot, MixState, ProjectPlan, SourceChannels, SourceError, SourceOpener,
    SourceReader, StructureKey, TrackAutomation, TrackKind, TrackMix, TrackPlan,
    piano::MidiScore,
    routing::{Bus, DeviceCurves, Insert, Node, RoutingPlan, Send},
};

mod warp;

pub(crate) fn structure(session: &Session) -> StructureKey {
    StructureKey {
        origin: session.origin(),
        structure_revision: session.structure_revision(),
    }
}

pub(crate) struct SessionMix {
    tracks: Vec<ChannelId>,
    slots: HashMap<ChannelId, usize>,
    send_slots: HashMap<(ChannelId, ChannelId), usize>,
    bus_slots: HashMap<ChannelId, usize>,
    wav_slots: HashMap<ClipId, usize>,
    pub(crate) mix: MixState,
    pub(crate) revision: u64,
}

impl SessionMix {
    pub(crate) fn prepare(
        session: &Session,
    ) -> Result<(Self, ProjectPlan, Arc<dyn SourceOpener>), AudioError> {
        let (binding, tracks, sources) = Self::prepare_sources_for(session, None)?;
        let plan = ProjectPlan {
            structure: binding.mix.structure,
            tracks,
            mix: binding.mix.clone(),
        };
        Ok((binding, plan, Arc::new(sources)))
    }

    pub(crate) fn prepare_offline(
        session: &Session,
    ) -> Result<(ProjectPlan, WavSources), AudioError> {
        Self::offline_plan(session, None)
    }

    /// Only what one printed file hears: its track with the chosen clips and a neutral fader, and
    /// the channels that key its effects.
    pub(crate) fn prepare_print(
        session: &Session,
        part: &PrintPart,
    ) -> Result<(ProjectPlan, WavSources), AudioError> {
        Self::offline_plan(session, Some(part))
    }

    fn offline_plan(
        session: &Session,
        print: Option<&PrintPart>,
    ) -> Result<(ProjectPlan, WavSources), AudioError> {
        let (binding, tracks, sources) = Self::prepare_sources_for(session, print)?;
        Ok((
            ProjectPlan {
                structure: binding.mix.structure,
                tracks,
                mix: binding.mix,
            },
            sources,
        ))
    }

    fn prepare_sources_for(
        session: &Session,
        print: Option<&PrintPart>,
    ) -> Result<(Self, Vec<TrackPlan>, WavSources), AudioError> {
        if session.is_demo() {
            return Err(AudioError::Plan("The demo has no audio output."));
        }
        let kept = print.map(|part| match part.point() {
            PrintPoint::Events => BTreeSet::from([part.track()]),
            PrintPoint::Inserts | PrintPoint::Fader => session.print_dependencies(part.track()),
        });
        let included = |id: ChannelId| kept.as_ref().is_none_or(|kept| kept.contains(&id));
        let printed: Option<(ChannelId, HashSet<ClipId>)> =
            print.map(|part| (part.track(), part.clips().iter().copied().collect()));
        let channels = || {
            session
                .channels()
                .iter()
                .filter(|channel| included(channel.id()))
        };
        let sources = channels().filter(|channel| channel.id().is_source());
        let count = sources.clone().count();
        if count > MAX_TRACKS {
            return Err(AudioError::TrackLimit { count });
        }
        let mut tracks = Vec::with_capacity(count);
        let mut slots = HashMap::with_capacity(count);
        let mut plans = Vec::with_capacity(count);
        for (slot, channel) in sources.enumerate() {
            let ChannelId::Track(id) = channel.id() else {
                return Err(AudioError::Plan(
                    "The project contains an invalid source track.",
                ));
            };
            let kind = if channel.is_audio_track() {
                TrackKind::Audio
            } else {
                TrackKind::Instrument
            };
            tracks.push(channel.id());
            slots.insert(channel.id(), slot);
            plans.push(TrackPlan {
                id,
                kind,
                play_overlaps: channel.play_overlaps(),
                clips: Vec::new(),
            });
        }
        let mut sources = WavSources::default();
        let mut media_plans = HashMap::with_capacity(session.media_sources().len());
        for source in session.media_sources() {
            let fingerprint = source.fingerprint();
            let mut hash = DefaultHasher::new();
            fingerprint.hash(&mut hash);
            // Relinking can restore the same fingerprint, but cached silence must not survive it.
            source.is_offline().hash(&mut hash);
            let key = MediaKey {
                id: source.id().get(),
                fingerprint: hash.finish(),
            };
            let duration = Time::from_frames(fingerprint.total_frames(), fingerprint.rate_hz())
                .map_err(|_| AudioError::Plan(INVALID_SOURCE_RANGE))?;
            let channels = if fingerprint.channels() == 1 {
                SourceChannels::Mono
            } else {
                SourceChannels::Stereo
            };
            media_plans.insert(source.id(), (key, duration, channels));
            sources.media.insert(key, source.clone());
        }
        for clip in session.clips() {
            // A muted part sends neither notes nor controllers.
            if clip.muted()
                || !included(clip.channel())
                || printed.as_ref().is_some_and(|(track, ids)| {
                    *track == clip.channel() && !ids.contains(&clip.id())
                })
            {
                continue;
            }
            let source = match clip.material() {
                Material::Wav(media) => {
                    let &(media, duration, channels) = media_plans
                        .get(media)
                        .ok_or(AudioError::Plan("A WAV clip refers to missing media."))?;
                    let range = clip
                        .source_time_range()
                        .filter(|range| range.start < range.end && range.end <= duration)
                        .ok_or(AudioError::Plan(INVALID_SOURCE_RANGE))?;
                    let warp = clip
                        .audio_warp()
                        .ok_or(AudioError::Plan(INVALID_SOURCE_RANGE))?;
                    let mut key = media;
                    let mut offset = range.start.ticks();
                    let mut length = duration.ticks();
                    let virtual_pcm = !warp.is_identity();
                    if virtual_pcm {
                        let source = match clip.take_id() {
                            Some(id) => session
                                .take(id)
                                .ok_or(AudioError::Plan(INVALID_SOURCE_RANGE))?
                                .source_time_range(),
                            None => Time::ZERO..duration,
                        };
                        let start = clip
                            .time_range()
                            .ok_or(AudioError::Plan(INVALID_SOURCE_RANGE))?
                            .start;
                        (key, offset, length) =
                            sources.register_warp(media, warp.clone(), source, start)?;
                    }
                    ClipSource::Wav {
                        media: key,
                        channels,
                        source_start_ticks: offset,
                        source_duration_ticks: length,
                        virtual_pcm,
                    }
                }
                Material::Midi(phrase) => {
                    let pulses = clip
                        .pulse_range()
                        .ok_or(AudioError::Plan("A MIDI clip has no musical range."))?;
                    ClipSource::Midi(Arc::new(MidiScore {
                        phrase: Arc::clone(phrase),
                        start_pulse: pulses.start,
                        tempo: session.tempo().clone(),
                        velocity_percent: session.value(clip.param()).unwrap_or(100.0).round()
                            as u16,
                    }))
                }
                Material::Audio(_) | Material::DemoMidi(_) => continue,
            };
            let (ClipId::Project(id), Some(time)) = (clip.id(), clip.time_range()) else {
                return Err(AudioError::Plan("A clip is missing its playback range."));
            };
            let track = slots
                .get(&clip.channel())
                .and_then(|&slot| plans.get_mut(slot))
                .ok_or(AudioError::Plan("A clip has no source track."))?;
            let (fade_in, fade_out) = clip.fades().unwrap_or_default();
            let crossfades = session.crossfades();
            let crossfade = crossfades
                .binary_search_by_key(&clip.id(), |fade| fade.left)
                .ok()
                .map(|ix| {
                    let fade = crossfades[ix];
                    let ClipId::Project(right) = fade.right else {
                        return Err(AudioError::Plan("A crossfade has no incoming clip."));
                    };
                    Ok((right, [fade.before_ticks, fade.after_ticks]))
                })
                .transpose()?;
            track.clips.push(ClipPlan {
                id,
                range_ticks: time.start.ticks()..time.end.ticks(),
                layer: clip.layer(),
                source,
                fades: FadePlan {
                    in_ticks: fade_in.ticks(),
                    out_ticks: fade_out.ticks(),
                    crossfade,
                },
            });
        }
        for track in &mut plans {
            track
                .clips
                .sort_unstable_by_key(|clip| (clip.range_ticks.start, clip.layer, clip.id));
        }
        if print.is_some() {
            let used: HashSet<_> = plans
                .iter()
                .flat_map(|track| &track.clips)
                .filter_map(|clip| match clip.source {
                    ClipSource::Wav { media, .. } => Some(media),
                    ClipSource::Midi(_) => None,
                })
                .collect();
            sources.media.retain(|media, _| used.contains(media));
        }
        let clip_count = plans.iter().map(|track| track.clips.len()).sum();
        let wav_slots = plans
            .iter()
            .flat_map(|track| &track.clips)
            .enumerate()
            .filter_map(|(slot, clip)| {
                matches!(clip.source, ClipSource::Wav { .. })
                    .then_some((ClipId::Project(clip.id), slot))
            })
            .collect();
        let structure = structure(session);
        let mut routing = RoutingPlan {
            tempo: Some(session.tempo().clone()),
            ..RoutingPlan::default()
        };
        let bus_slots: HashMap<_, _> = channels()
            .map(Channel::id)
            .filter(|id| matches!(id, ChannelId::Group(_) | ChannelId::Fx(_)))
            .enumerate()
            .map(|(slot, id)| (id, slot))
            .collect();
        if bus_slots.len() > MAX_BUSES {
            return Err(AudioError::Plan("Too many groups or FX returns."));
        }
        let node = |id| {
            let source = slots.get(&id).copied().map(Node::Source);
            source.or_else(|| bus_slots.get(&id).copied().map(Node::Bus))
        };
        let events_of = print
            .filter(|part| part.point() == PrintPoint::Events)
            .map(PrintPart::track);
        let inserts = |channel: &Channel| {
            let id = channel.id();
            if events_of == Some(id) {
                return Vec::new();
            }
            channel
                .inserts()
                .iter()
                .filter(|&&device| print.is_none() || !session.bypassed(id, device))
                .filter_map(|&device| {
                    session.plugin_state(device).map(|unit| Insert {
                        device,
                        unit: unit.clone(),
                        bypassed: session.bypassed(id, device),
                        key: unit.sidechain().and_then(node),
                    })
                })
                .collect::<Vec<_>>()
        };
        if print.is_none()
            && session.mastering_on()
            && let Some(channel) = session.mastering()
        {
            routing.mastering = inserts(channel);
        }
        let mut send_slots = HashMap::new();
        for channel in channels() {
            let id = channel.id();
            let output = match channel.output() {
                ChannelId::Master => None,
                // A print has no use for what a channel plays into, unless that is a key.
                group if !included(group) => None,
                group => Some(
                    *bus_slots
                        .get(&group)
                        .ok_or(AudioError::Plan("A channel plays into a missing group."))?,
                ),
            };
            let chain = inserts(channel);
            match id {
                ChannelId::Master => routing.master = chain,
                ChannelId::Group(_) | ChannelId::Fx(_) => routing.buses.push(Bus {
                    id,
                    chain,
                    mix: TrackMix::default(),
                    output,
                }),
                _ if id.is_source() => {
                    if let Some(device) = channel.instrument_device() {
                        let unit = session
                            .plugin_state(device)
                            .ok_or(AudioError::Plan("Missing instrument state."))?;
                        if routing.instruments.is_empty() {
                            routing.instruments.resize_with(count, || None);
                        }
                        routing.instruments[routing.sources.len()] = Some(Insert {
                            device,
                            unit: unit.clone(),
                            bypassed: false,
                            key: None,
                        });
                    }
                    routing.sources.push(chain);
                    routing.outputs.push(output);
                }
                _ => {}
            }
        }
        for channel in channels() {
            let id = channel.id();
            let Some(source) = node(id) else {
                continue;
            };
            for &(target, _) in channel.sends() {
                if !included(target) {
                    continue;
                }
                let Some(&target_slot) = bus_slots.get(&target) else {
                    return Err(AudioError::Plan("A send refers to a missing FX return."));
                };
                send_slots.insert((id, target), routing.sends.len());
                routing.sends.push(Send {
                    source,
                    target: target_slot,
                    ..Send::default()
                });
            }
        }
        let enabled = |param| {
            session
                .envelope(param)
                .filter(|curve| curve.enabled())
                .cloned()
        };
        let curves = |id| {
            // Everything ahead of the fader is printed as if the fader were neutral.
            if print.is_some_and(|part| part.track() == id && part.point() != PrintPoint::Fader) {
                return TrackAutomation::default();
            }
            TrackAutomation {
                gain: enabled(Param::Gain(id)),
                pan: enabled(Param::Pan(id)),
            }
        };
        let mut automation: Vec<_> = tracks.iter().map(|&id| curves(id)).collect();
        let mut bus_automation: Vec<_> = routing.buses.iter().map(|bus| curves(bus.id)).collect();
        for curves in [&mut automation, &mut bus_automation] {
            if !curves.iter().any(TrackAutomation::is_active) {
                *curves = Vec::new();
            }
        }
        let mut binding = Self {
            mix: MixState {
                structure,
                tracks: vec![TrackMix::default(); tracks.len()],
                automation,
                bus_automation,
                clip_gains_db: vec![0.; clip_count],
                master: MasterMix::default(),
                tempo: Some(session.tempo().clone()),
                routing,
            },
            tracks,
            slots,
            bus_slots,
            send_slots,
            wav_slots,
            revision: session.revision(),
        };
        binding.read_values(session);
        if let Some(part) = print {
            binding.mix.master = MasterMix::default();
            let slot = binding.slots[&part.track()];
            let mix = &mut binding.mix.tracks[slot];
            if part.point() != PrintPoint::Fader {
                mix.gain_db = 0.;
                // Hard left passes a mono signal through at unity, and its file keeps that side.
                mix.pan_percent = if part.channels() == 1 { -100. } else { 0. };
            }
            mix.audible = true;
            mix.direct = true;
        }
        Ok((binding, plans, sources))
    }

    pub(crate) fn preview(
        &self,
        session: &Session,
        live: Option<(Param, f32)>,
    ) -> Result<Option<(MixSlot, f32)>, AudioError> {
        if self.mix.structure != structure(session) {
            return Err(AudioError::Plan(
                "The mix belongs to a different project structure.",
            ));
        }
        live.filter(|(param, _)| !matches!(param, Param::Velocity(_) | Param::MasteringTarget))
            .map(|(param, value)| {
                let slot = match param {
                    Param::Gain(ChannelId::Master) => Some(MixSlot::MasterGain),
                    Param::Pan(ChannelId::Master) => Some(MixSlot::MasterBalance),
                    Param::Gain(channel @ (ChannelId::Group(_) | ChannelId::Fx(_))) => {
                        self.bus_slots.get(&channel).copied().map(MixSlot::BusGain)
                    }
                    Param::Pan(channel @ (ChannelId::Group(_) | ChannelId::Fx(_))) => {
                        self.bus_slots.get(&channel).copied().map(MixSlot::BusPan)
                    }
                    Param::Gain(channel) => {
                        self.slots.get(&channel).copied().map(MixSlot::TrackGain)
                    }
                    Param::Pan(channel) => self.slots.get(&channel).copied().map(MixSlot::TrackPan),
                    Param::Send(source, target) => self
                        .send_slots
                        .get(&(source, target))
                        .copied()
                        .map(MixSlot::SendLevel),
                    Param::SendPan(source, target) => self
                        .send_slots
                        .get(&(source, target))
                        .copied()
                        .map(MixSlot::SendPan),
                    Param::ClipGain(clip) => {
                        self.wav_slots.get(&clip).copied().map(MixSlot::ClipGain)
                    }
                    _ => None,
                };
                slot.filter(|&slot| !self.mix.automation_reads(slot))
                    .map(|slot| (slot, value))
                    .ok_or(AudioError::Plan(
                        "The live adjustment is not an audio parameter in this project.",
                    ))
            })
            .transpose()
    }

    pub(crate) fn read_values(&mut self, session: &Session) {
        let master = ChannelId::Master;
        let value = |param| session.value(param).unwrap_or_default();
        // An automated axis has a neutral base.
        let fader = |id, curves: Option<&TrackAutomation>, audible| TrackMix {
            gain_db: if curves.is_some_and(|curves| curves.gain.is_some()) {
                0.
            } else {
                value(Param::Gain(id))
            },
            pan_percent: if curves.is_some_and(|curves| curves.pan.is_some()) {
                0.
            } else {
                value(Param::Pan(id))
            },
            audible,
            direct: !session.send_only(id),
        };
        for (slot, (&id, track)) in self.tracks.iter().zip(&mut self.mix.tracks).enumerate() {
            let curves = self.mix.automation.get(slot);
            *track = fader(id, curves, session.source_audible(id));
        }
        let refresh_state = |insert: &mut Insert| {
            if let Some(unit) = session.plugin_state(insert.device)
                && &insert.unit != unit
            {
                insert.unit = unit.clone();
            }
        };
        for instrument in self.mix.routing.instruments.iter_mut().flatten() {
            refresh_state(instrument);
        }
        let refresh = |id, chain: &mut Vec<Insert>| {
            for insert in chain {
                insert.bypassed = session.bypassed(id, insert.device);
                refresh_state(insert);
            }
        };
        for (&id, chain) in self.tracks.iter().zip(&mut self.mix.routing.sources) {
            refresh(id, chain);
        }
        refresh(master, &mut self.mix.routing.master);
        refresh(ChannelId::Mastering, &mut self.mix.routing.mastering);
        for (slot, entry) in self.mix.routing.buses.iter_mut().enumerate() {
            let id = entry.id;
            refresh(id, &mut entry.chain);
            let curves = self.mix.bus_automation.get(slot);
            entry.mix = fader(id, curves, session.source_audible(id));
        }
        let mut curves: Vec<_> = self
            .mix
            .routing
            .devices()
            .filter_map(|insert| {
                let DeviceId::Plugin(id) = insert.device else {
                    return None;
                };
                let curves: Vec<_> = session
                    .device_curves(id)
                    .filter(|(_, envelope)| envelope.enabled())
                    .map(|(address, envelope)| (address, envelope.clone()))
                    .collect();
                (!curves.is_empty()).then_some(DeviceCurves {
                    device: insert.device,
                    curves,
                })
            })
            .collect();
        curves.sort_unstable_by_key(|entry| entry.device);
        self.mix.routing.curves = curves;
        for (&(source, target), &slot) in &self.send_slots {
            let send = &mut self.mix.routing.sends[slot];
            send.level_db = value(Param::Send(source, target));
            send.pan = value(Param::SendPan(source, target));
            if let Some(mode) = session.send_mode(source, target) {
                send.enabled = mode.enabled && !session.silenced(source);
                send.pre = mode.pre_fader;
                send.locked = mode.pan_locked;
            }
        }
        // MIDI clip slots stay at unity; velocity is compiled into their score.
        for (&id, &slot) in &self.wav_slots {
            self.mix.clip_gains_db[slot] = value(Param::ClipGain(id));
        }
        self.mix.master = MasterMix {
            gain_db: value(Param::Gain(master)),
            balance_percent: value(Param::Pan(master)),
            mute: session.silenced(master),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VirtualPcm {
    warp: AudioWarp,
    source: Range<Time>,
}

fn virtual_bounds(warp: &AudioWarp, source: &Range<Time>) -> Result<Range<i128>, AudioError> {
    let bounds = warp.song_ticks(source.start)?..warp.song_ticks(source.end)?;
    if bounds.is_empty() {
        return Err(AudioError::Plan(INVALID_SOURCE_RANGE));
    }
    Ok(bounds)
}

#[derive(Default)]
pub(crate) struct WavSources {
    media: HashMap<MediaKey, MediaSource>,
    warps: HashMap<MediaKey, VirtualPcm>,
    require_online: bool,
}

impl WavSources {
    fn register_warp(
        &mut self,
        original: MediaKey,
        warp: AudioWarp,
        source: Range<Time>,
        start: Time,
    ) -> Result<(MediaKey, u64, u64), AudioError> {
        let bounds = virtual_bounds(&warp, &source)?;
        let offset = u64::try_from(i128::from(start.ticks()) - bounds.start)
            .map_err(|_| AudioError::Plan(INVALID_SOURCE_RANGE))?;
        let length = u64::try_from(bounds.end - bounds.start)
            .map_err(|_| AudioError::Plan(INVALID_SOURCE_RANGE))?;
        let pcm = VirtualPcm { warp, source };
        let mut hash = DefaultHasher::new();
        (b"foil-warp-v1", original, &pcm).hash(&mut hash);
        let key = MediaKey {
            id: original.id,
            fingerprint: hash.finish(),
        };
        if self.media.contains_key(&key) {
            if self.warps.get(&key) != Some(&pcm) {
                return Err(AudioError::Plan("Conflicting virtual WAV sources."));
            }
        } else {
            let file = self
                .media
                .get(&original)
                .ok_or(AudioError::Plan(INVALID_SOURCE_RANGE))?
                .clone();
            self.media.insert(key, file);
            self.warps.insert(key, pcm);
        }
        Ok((key, offset, length))
    }

    pub(crate) fn require_online(mut self) -> Self {
        self.require_online = true;
        self
    }

    fn source(&self, media: MediaKey) -> Result<&MediaSource, SourceError> {
        let source = self
            .media
            .get(&media)
            .ok_or("The source is not in this playback plan")?;
        if self.require_online && source.is_offline() {
            return Err(media_error(
                source,
                &"Offline media must be located before comparing.",
            ));
        }
        Ok(source)
    }

    /// How many files of this plan are missing.
    pub(crate) fn offline(&self) -> usize {
        self.media
            .values()
            .filter(|media| media.is_offline())
            .map(MediaSource::id)
            .collect::<HashSet<_>>()
            .len()
    }

    pub(crate) fn same_source(&self, other: &Self, key: MediaKey) -> bool {
        self.media
            .get(&key)
            .zip(other.media.get(&key))
            .is_some_and(|(a, b)| {
                a.fingerprint() == b.fingerprint()
                    && a.is_offline() == b.is_offline()
                    && self.warps.get(&key) == other.warps.get(&key)
            })
    }
}

pub fn probe_wav(path: &std::path::Path) -> Result<SourceInfo, SourceError> {
    probe_wav_timing(path).map(|(fingerprint, _)| fingerprint)
}

/// `probe_wav` with the tempo the file's header declares, when it declares one reliably.
pub fn probe_wav_timing(
    path: &std::path::Path,
) -> Result<(SourceInfo, Option<TempoRate>), SourceError> {
    let path = path.canonicalize()?;
    let before = path.metadata()?;
    if !before.is_file() {
        return Err("The WAV source is not a regular file".into());
    }
    let file = File::open(&path)?;
    let modified = before.modified()?;
    let opened = file.metadata()?;
    let wav = WavReader::from_reader(file)?;
    let info = wav.info();
    let fingerprint = SourceInfo::new(
        path,
        info.file_len_bytes,
        modified,
        info.sample_rate_hz,
        info.channels,
        info.frame_count,
        pcm_format(*info),
    );
    verify_wav_metadata(&fingerprint, &before)?;
    verify_wav_metadata(&fingerprint, &opened)?;
    verify_wav_metadata(&fingerprint, &fingerprint.path().metadata()?)?;
    let tempo = info
        .acid_nano_bpm
        .map(|nano| TempoRate::from_bpm(nano as f64 / 1e9))
        .transpose()?;
    Ok((fingerprint, tempo))
}

pub fn pcm_format(info: WavInfo) -> PcmFormat {
    match info.sample_format {
        SampleFormat::PcmU8 => PcmFormat::U8,
        SampleFormat::PcmI16 => PcmFormat::I16,
        SampleFormat::PcmI24 => PcmFormat::I24,
        SampleFormat::PcmI32 => PcmFormat::I32,
        SampleFormat::Float32 => PcmFormat::F32,
    }
}

fn changed_wav() -> io::Error {
    io::Error::other("The WAV no longer matches the checked original")
}

fn verify_wav_metadata(fingerprint: &SourceInfo, meta: &fs::Metadata) -> io::Result<()> {
    if !meta.is_file()
        || meta.len() != fingerprint.byte_len()
        || meta.modified()? != fingerprint.modified()
    {
        return Err(changed_wav());
    }
    Ok(())
}

pub(crate) fn checked_wav(fingerprint: &SourceInfo) -> Result<WavReader, SourceError> {
    let path = fingerprint.path();
    if fs::canonicalize(path)? != path {
        return Err(changed_wav().into());
    }
    // Check the path as well as the handle we will actually read.
    verify_wav_metadata(fingerprint, &path.metadata()?)?;
    let file = File::open(path)?;
    verify_wav_metadata(fingerprint, &file.metadata()?)?;
    let wav = WavReader::from_reader(file)?;
    let info = wav.info();
    if info.file_len_bytes != fingerprint.byte_len()
        || info.sample_rate_hz != fingerprint.rate_hz()
        || info.channels != fingerprint.channels()
        || info.frame_count != fingerprint.total_frames()
        || pcm_format(*info) != fingerprint.format()
    {
        return Err(changed_wav().into());
    }
    verify_wav_metadata(fingerprint, &path.metadata()?)?;
    Ok(wav)
}

fn media_error(source: &MediaSource, reason: &dyn std::fmt::Display) -> SourceError {
    format!("{}: {reason}", source.fingerprint().path().display()).into()
}

impl SourceOpener for WavSources {
    fn validate(&self, media: MediaKey) -> Result<(), SourceError> {
        let source = self.source(media)?;
        if !source.is_offline() {
            checked_wav(source.fingerprint()).map_err(|reason| media_error(source, &reason))?;
        }
        Ok(())
    }

    fn open(&self, media: MediaKey, output_hz: u32) -> Result<Box<dyn SourceReader>, SourceError> {
        let source = self.source(media)?;
        if source.is_offline() {
            let info = source.fingerprint();
            let frames = Time::from_frames(info.total_frames(), info.rate_hz())
                .and_then(|duration| duration.frame_at(output_hz))
                .map_err(|reason| media_error(source, &reason))?;
            let frames = if let Some(pcm) = self.warps.get(&media) {
                let bounds = virtual_bounds(&pcm.warp, &pcm.source)?;
                (crate::signed_frame_at(bounds.end, output_hz)
                    - crate::signed_frame_at(bounds.start, output_hz)) as u64
            } else {
                frames
            };
            return Ok(Box::new(SilentReader { frames }));
        }
        let wav =
            checked_wav(source.fingerprint()).map_err(|reason| media_error(source, &reason))?;
        let reader =
            RateReader::new(wav, output_hz).map_err(|reason| media_error(source, &reason))?;
        let reader = Box::new(WavRateReader {
            reader,
            source: source.clone(),
        });
        if let Some(pcm) = self.warps.get(&media) {
            return Ok(Box::new(warp::WarpReader::new(
                reader,
                pcm.warp.clone(),
                source.fingerprint().channels(),
                output_hz,
                pcm.source.clone(),
            )?));
        }
        Ok(reader)
    }
}

struct SilentReader {
    frames: u64,
}

impl SourceReader for SilentReader {
    fn read_at(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
    ) -> Result<usize, SourceError> {
        let remaining = self.frames.saturating_sub(first_output_frame);
        let count = out
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        out[..count].fill([0.; 2]);
        Ok(count)
    }
}

struct WavRateReader {
    reader: RateReader,
    source: MediaSource,
}

impl SourceReader for WavRateReader {
    fn read_at(
        &mut self,
        first_output_frame: u64,
        out: &mut [[f32; 2]],
    ) -> Result<usize, SourceError> {
        self.reader
            .read_at(first_output_frame, out)
            .map_err(|reason| media_error(&self.source, &reason))
    }
}

#[cfg(test)]
pub(crate) mod tests;
