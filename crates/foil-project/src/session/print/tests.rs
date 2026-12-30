use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::session::{
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation, PluginParameter},
    editing::{ClipEdit, Edge, Operation, Selection},
    effects::BuiltInEffect,
    fixtures::{NEW_TRACK, add, at, recording_source, source},
    midi::{CcInput, MidiClipInput, MidiEdit, MidiOp, MidiRecordMode, MidiRecordedPass, NoteInput},
    routing::{PluginKey, RoutingOp},
    timing::{AudioTempo, FileTiming, TimingChange, TimingEdit},
};

use crate::time::{TempoPoint, TempoRate, Transition};

const RATE: u32 = 48_000;

pub(in crate::session) fn route(session: &mut Session, op: RoutingOp) {
    try_route(session, op).unwrap();
}

fn try_route(session: &mut Session, op: RoutingOp) -> Result<(), EditError> {
    session.execute(Command::Routing(RoutingEdit::new(session, op)))
}

fn edit(session: &mut Session, operation: Operation) {
    let edit = ClipEdit::new(session, operation);
    session.execute(Command::EditClips(edit)).unwrap();
}

/// What the renderer would return for each part of the plan.
fn files(plan: &PrintPlan) -> Vec<(SourceInfo, u64)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let rate = plan.rate_hz();
    let tail = u64::from(plan.tail().seconds()) * u64::from(rate);
    plan.parts()
        .iter()
        .map(|part| {
            let range = part.frames(rate).unwrap();
            let frames = range.end - range.start + tail + part.padding(rate).unwrap();
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let mut file = source(&format!("renders/{id}.wav"), rate, frames);
            file.format = PcmFormat::F32;
            file.channels = part.channels();
            file.byte_len = 58 + frames * 4 * u64::from(part.channels());
            (file, tail)
        })
        .collect()
}

pub(in crate::session) fn print(
    session: &Session,
    kind: PrintKind,
    tracks: &[ChannelId],
) -> Result<Command, EditError> {
    let plan = PrintPlan::tracks(session, kind, tracks, RATE, Tail::Off)?;
    let files = files(&plan);
    Ok(Command::Print(Box::new(plan.complete(files)?)))
}

pub(in crate::session) fn freeze(session: &mut Session, tracks: &[ChannelId]) {
    let command = print(session, PrintKind::Freeze, tracks).unwrap();
    session.execute(command).unwrap();
}

fn unfreeze(session: &mut Session, tracks: &[ChannelId]) -> Result<(), EditError> {
    let edit = PrintEdit::unfreeze(session, tracks)?;
    session.execute(Command::Print(Box::new(edit)))
}

fn on(session: &Session, track: ChannelId) -> Vec<ClipId> {
    let clips = session.clips().iter();
    let clips = clips.filter(|clip| clip.channel() == track);
    clips.map(|clip| clip.id()).collect()
}

fn draw(session: &mut Session, device: DeviceId, pulse: u64) {
    let DeviceId::Plugin(device) = device else {
        panic!("a plug-in")
    };
    let parameter = PluginParameter::new("Depth", "", 0. ..10., false).unwrap();
    let point = AutomationPoint::new(pulse, 0.5, Interpolation::Linear);
    let param = Param::Plugin { device, address: 4 };
    let edit = AutomationEdit::plugin(
        session,
        param,
        parameter.into(),
        AutomationOp::Insert(point),
    );
    session.execute(Command::Automation(edit)).unwrap();
}

/// An audio track with two takes, a comp of both, an insert and its curve, and a plug-in
/// instrument with two parts, controllers, a take and a curve.
pub(in crate::session) fn band() -> (Session, [ChannelId; 2]) {
    let mut session = Session::empty();
    session.execute(Command::AddAudioTrack).unwrap();
    let audio = session.channels()[0].id();
    for name in ["one.wav", "two.wav"] {
        let take = RecordedTrack::new(audio, recording_source(name, RATE as u64 * 10), at(1));
        let (origin, revision) = (session.origin(), session.revision());
        let pass = RecordedPass::new(origin, revision, at(2)..at(6), vec![take]);
        session.execute(Command::RecordPass(pass)).unwrap();
    }
    let first = session.takes()[0].id();
    let comp = CompSelection::new(&session, first, at(2)..at(4));
    session.execute(Command::Comp(comp)).unwrap();
    assert!(!session.crossfades().is_empty());
    let gain = session.clips()[0].param();
    session.execute(Command::Set(gain, -3.)).unwrap();
    let effect = insert(&mut session, audio, BuiltInEffect::Compressor);
    session.execute(Command::Bypass(audio, effect)).unwrap();
    let key = PluginKey::Clap {
        id: "org.foil.echo".into(),
        version: "1.0".into(),
        instrument: false,
    };
    route(
        &mut session,
        RoutingOp::Insert {
            channel: audio,
            index: 1,
            unit: PluginState::new(key, "Echo", Arc::from([7])),
        },
    );
    let echo = session.channel(audio).unwrap().inserts()[1];
    draw(&mut session, echo, 960);

    let key = PluginKey::Clap {
        id: "org.foil.synth".into(),
        version: "1.0".into(),
        instrument: true,
    };
    let part = |start| {
        MidiClipInput::new(
            "Part",
            start,
            1_920,
            vec![NoteInput::new(0, 60, 0, 960, 100)],
            vec![CcInput::new(0, 64, 0, 127)],
        )
    };
    let unit = PluginState::new(key, "Synth", Arc::from([3, 1]));
    let edit = MidiEdit::new_plugin_track(&session, unit, part(0));
    session.execute(Command::Midi(edit)).unwrap();
    let keys = session.clips().last().unwrap().channel();
    let synth = session.channel(keys).unwrap().instrument_device().unwrap();
    draw(&mut session, synth, 480);
    let pass = MidiRecordedPass::new(3_840, 960, vec![NoteInput::new(0, 67, 0, 480, 80)], vec![]);
    let edit = MidiEdit::new(
        &session,
        vec![
            MidiOp::AddClip {
                track: keys,
                clip: part(1_920),
            },
            MidiOp::Record {
                track: keys,
                pass,
                mode: MidiRecordMode::Takes,
            },
        ],
    );
    session.execute(Command::Midi(edit)).unwrap();
    assert!(!session.midi_takes().is_empty());
    (session, [audio, keys])
}

/// The same music, ignoring the media that only Undo still needs.
fn assert_same(before: &SongSnapshot, session: &Session) {
    let changes = crate::review::music::compare(before, &session.song_snapshot());
    assert_eq!(changes, []);
    assert!(before.matches(session));
}

fn insert(session: &mut Session, channel: ChannelId, effect: BuiltInEffect) -> DeviceId {
    let index = session.channel(channel).unwrap().inserts().len();
    let unit = effect.unit();
    route(
        session,
        RoutingOp::Insert {
            channel,
            index,
            unit,
        },
    );
    session.channel(channel).unwrap().inserts()[index]
}

fn listen(session: &mut Session, channel: ChannelId, source: ChannelId) -> DeviceId {
    let device = insert(session, channel, BuiltInEffect::Compressor);
    route(
        session,
        RoutingOp::SetSidechain {
            channel,
            device,
            source: Some(source),
        },
    );
    device
}

fn piano(session: &mut Session) -> ChannelId {
    let clip = MidiClipInput::new(
        "Part",
        0,
        1_920,
        vec![NoteInput::new(0, 60, 0, 960, 100)],
        vec![],
    );
    let edit = MidiEdit::new(
        session,
        vec![MidiOp::AddTrack {
            name: "Piano".into(),
            clips: vec![clip],
        }],
    );
    session.execute(Command::Midi(edit)).unwrap();
    session.clips().last().unwrap().channel()
}

/// Audio tracks with one clip of two seconds each.
fn tracks(count: usize) -> (Session, Vec<ChannelId>) {
    let mut session = Session::empty();
    for index in 0..count {
        let wav = source(&format!("{index}.wav"), RATE, 96_000);
        add(&mut session, vec![wav], at(1), NEW_TRACK);
    }
    let ids = session.clips().iter().map(|clip| clip.channel()).collect();
    (session, ids)
}

fn plan(session: &Session, tracks: &[ChannelId]) -> Result<PrintPlan, EditError> {
    PrintPlan::tracks(session, PrintKind::Freeze, tracks, RATE, Tail::Auto(10))
}

#[test]
fn a_print_plan_follows_the_song_and_goes_stale_with_it() {
    let (mut session, ids) = tracks(2);
    add(
        &mut session,
        vec![source("earlier.wav", RATE, 4_800)],
        Time::ZERO,
        Placement::Sequence {
            target: Some(ids[0]),
        },
    );
    let plan = plan(&session, &[ids[1], ids[0]]).unwrap();
    let parts = plan.parts();
    assert_eq!([parts[0].track(), parts[1].track()], [ids[0], ids[1]]);
    let first: Vec<_> = parts[0]
        .clips()
        .iter()
        .map(|&id| session.clip(id).unwrap().name())
        .collect();
    assert_eq!(first, ["earlier", "0"]);
    assert_eq!(parts[0].span(), Time::ZERO..at(3));
    assert_eq!(parts[1].span(), at(1)..at(3));
    assert!(plan.is_current(&session));
    session.execute(Command::Mute(ids[0])).unwrap();
    assert!(!plan.is_current(&session));
    session.execute(Command::Undo).unwrap();
    assert!(!plan.is_current(&session), "the revision moved on");
}

#[test]
fn a_print_plan_refuses_what_it_cannot_render() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    let reject = |session: &Session, tracks: &[ChannelId], rate, tail| {
        PrintPlan::tracks(session, PrintKind::Freeze, tracks, rate, tail).unwrap_err()
    };
    let off = Tail::Off;
    assert_eq!(reject(&session, &[], RATE, off), EditError::EmptySelection);
    assert_eq!(
        reject(&session, &[track, track], RATE, off),
        EditError::Invalid
    );
    assert_eq!(
        reject(&session, &[ChannelId::Master], RATE, off),
        EditError::Invalid
    );
    assert_eq!(
        reject(&session, &[ChannelId::Track(99)], RATE, off),
        EditError::Invalid
    );
    assert_eq!(reject(&session, &[track], 44_000, off), EditError::Invalid);
    for tail in [Tail::Auto(3), Tail::Fixed(0), Tail::Auto(31)] {
        assert_eq!(reject(&session, &[track], RATE, tail), EditError::Invalid);
    }
    session.execute(Command::AddAudioTrack).unwrap();
    let empty = session.channels()[1].id();
    assert_eq!(
        reject(&session, &[track, empty], RATE, off),
        EditError::EmptySelection
    );
    let demo = Session::demo();
    assert_eq!(
        reject(&demo, &[ChannelId::Vocal], RATE, off),
        EditError::Unavailable
    );
    for _ in session.channels().len() - 1..MAX_SOURCE_TRACKS {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    assert!(plan(&session, &[track]).is_ok());
    assert_eq!(
        PrintPlan::tracks(&session, PrintKind::BounceTracks, &[track], RATE, off).unwrap_err(),
        EditError::TrackLimit {
            required: MAX_SOURCE_TRACKS + 1,
            limit: MAX_SOURCE_TRACKS
        }
    );
}

#[test]
fn a_print_keeps_mono_only_while_the_fader_still_pans_it() {
    let mut session = Session::empty();
    add(
        &mut session,
        vec![recording_source("mono.wav", 48_000)],
        Time::ZERO,
        NEW_TRACK,
    );
    let track = session.clips()[0].channel();
    let keys = piano(&mut session);
    let channels =
        |session: &Session, track| plan(session, &[track]).map(|plan| plan.parts()[0].channels());
    assert_eq!(channels(&session, track), Ok(1));
    assert_eq!(channels(&session, keys), Ok(1));
    let effect = insert(&mut session, track, BuiltInEffect::Compressor);
    assert_eq!(channels(&session, track), Ok(2));
    session.execute(Command::Bypass(track, effect)).unwrap();
    assert_eq!(channels(&session, track), Ok(1));
    add(
        &mut session,
        vec![source("wide.wav", RATE, 48_000)],
        at(2),
        Placement::Sequence {
            target: Some(track),
        },
    );
    assert_eq!(
        channels(&session, track),
        Err(EditError::MixedPrintChannels(track))
    );
    session.execute(Command::Bypass(track, effect)).unwrap();
    assert_eq!(channels(&session, track), Ok(2));
}

#[test]
fn print_dependencies_follow_active_keys_only() {
    let (mut session, ids) = tracks(5);
    let [track, key, member, sender, bystander] = ids[..] else {
        unreachable!()
    };
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: vec![member],
        },
    );
    let group = session
        .channels()
        .iter()
        .map(Channel::id)
        .find(|id| id.is_group())
        .unwrap();
    // The track hears `key`, which hears the group; `sender` only reaches a return.
    let device = listen(&mut session, track, key);
    listen(&mut session, key, group);
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(sender),
            unit: BuiltInEffect::Delay.unit(),
        },
    );
    let fx = session
        .channels()
        .iter()
        .map(Channel::id)
        .find(|id| matches!(id, ChannelId::Fx(_)))
        .unwrap();
    listen(&mut session, member, fx);
    let all = BTreeSet::from([track, key, group, member, sender, fx]);
    assert_eq!(session.print_dependencies(track), all);
    assert_eq!(
        session.print_dependencies(bystander),
        BTreeSet::from([bystander])
    );

    let mode = SendMode::default();
    route(
        &mut session,
        RoutingOp::SendMode {
            source: sender,
            target: fx,
            enabled: false,
            pre_fader: mode.pre_fader,
            pan_locked: mode.pan_locked,
        },
    );
    assert!(!session.print_dependencies(track).contains(&sender));
    session.execute(Command::Bypass(track, device)).unwrap();
    assert_eq!(session.print_dependencies(track), BTreeSet::from([track]));
}

#[test]
fn print_padding_covers_the_ticks_that_rounding_loses() {
    let mut session = Session::empty();
    // 588 ticks are one frame at 48 kHz.
    for (start, end, frames, padding) in [
        (0, 588, 1, 0),
        (293, 588 + 293, 1, 0),
        (293, 588 * 2 + 200, 2, 0),
        (294, 588 * 2 + 293, 1, 1),
        (0, 588 + 100, 1, 1),
    ] {
        let part = PrintPart {
            track: ChannelId::Track(0),
            clips: Vec::new(),
            span: Time::from_ticks(start)..Time::from_ticks(end),
            point: PrintPoint::Inserts,
            channels: 2,
        };
        let range = part.frames(RATE).unwrap();
        assert_eq!(
            (range.end - range.start, part.padding(RATE).unwrap()),
            (frames, padding),
            "{start}..{end}"
        );
    }
    // Absolute time extends beyond the Q32.32 range of a Follow track.
    session.execute(Command::AddAudioTrack).unwrap();
    let track = session.channels()[0].id();
    let fixed =
        TimingEdit::new(&session, TimingChange::TrackMode(track, AudioTempo::Fixed)).unwrap();
    session.execute(Command::Timing(Box::new(fixed))).unwrap();
    add(
        &mut session,
        vec![source("late.wav", RATE, 48_000)],
        Time::from_ticks(u64::MAX - TICKS_PER_SECOND),
        Placement::Sequence {
            target: Some(track),
        },
    );
    assert_eq!(plan(&session, &[track]).unwrap_err(), EditError::ClipBounds);
    assert!(PrintPlan::tracks(&session, PrintKind::Freeze, &[track], RATE, Tail::Off).is_ok());
}

#[test]
fn freezing_sets_everything_aside_and_unfreezing_brings_back_the_same_things() {
    let (mut session, tracks) = band();
    let [audio, keys] = tracks;
    let before = session.song_snapshot();
    let edits = session.history().past().len();
    freeze(&mut session, &[keys, audio]);
    assert_eq!(session.history().past().len(), edits + 1);
    for track in tracks {
        assert!(session.is_frozen(track) && !session.keeps_frozen_edits(track));
        let channel = session.channel(track).unwrap();
        assert!(channel.is_audio_track() && channel.inserts().is_empty());
        assert_eq!(on(&session, track).len(), 1);
    }
    assert!(session.freezes_instrument(keys) && !session.freezes_instrument(audio));
    assert!(session.mix.units.is_empty() && session.mix.envelopes.is_empty());
    assert!(session.takes().is_empty() && session.midi_takes().is_empty());
    assert_eq!(session.crossfades(), []);
    assert_eq!(session.media_for_playback().count(), 2);
    assert_eq!(session.media_in_use().count(), 4);
    assert_eq!(session.channels().len(), before.channels().len());
    let frozen = session.song_snapshot();

    // The mix stays live.
    session
        .execute(Command::Set(Param::Gain(audio), -7.))
        .unwrap();
    session.execute(Command::Mute(keys)).unwrap();
    unfreeze(&mut session, &tracks).unwrap();
    assert!(!session.is_frozen(audio) && !session.is_frozen(keys));
    assert_eq!(session.value(Param::Gain(audio)), Some(-7.));
    assert!(session.muted(keys));
    session.execute(Command::Mute(keys)).unwrap();
    session
        .execute(Command::Set(Param::Gain(audio), 0.))
        .unwrap();
    assert_same(&before, &session);

    for _ in 0..5 {
        session.execute(Command::Undo).unwrap();
    }
    assert_same(&frozen, &session);
    session.execute(Command::Undo).unwrap();
    assert_same(&before, &session);
    session.execute(Command::Redo).unwrap();
    assert_same(&frozen, &session);
    // IDs that Undo gave up are not used again.
    let next = session.next_channel;
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.next_channel, next);
}

#[test]
fn tempo_map_freeze_keeps_layers_and_overlap_playback_and_refuses_hidden_clips() {
    let (mut session, tracks) = tracks(1);
    let track = tracks[0];
    let placement = Placement::Sequence {
        target: Some(track),
    };
    let sources = vec![source("top.wav", RATE, 48_000)];
    let (origin, revision) = (session.origin(), session.revision());
    let batch = ImportBatch::new(origin, revision, sources, at(1), placement).with_layers(true);
    session.execute(Command::Import(batch)).unwrap();
    let top = session.clips()[1].id();
    assert_eq!(
        PrintPlan::selection(&session, &[top], RATE).unwrap_err(),
        EditError::SplitPrintSelection(track)
    );
    let change = TimingChange::PlayOverlaps(track, true);
    let edit = TimingEdit::new(&session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
    let before = session.song_snapshot();
    freeze(&mut session, &[track]);
    assert!(!session.channel(track).unwrap().play_overlaps());
    unfreeze(&mut session, &[track]).unwrap();
    assert!(session.channel(track).unwrap().play_overlaps());
    assert_eq!(session.clips()[1].layer(), 1);
    assert_same(&before, &session);
}

fn time_edit(session: &mut Session, change: TimingChange) {
    let edit = TimingEdit::new(session, change).unwrap();
    session.execute(Command::Timing(Box::new(edit))).unwrap();
}

#[test]
fn tempo_map_prints_stay_fixed_and_the_original_keeps_its_mode() {
    let (mut session, ids) = tracks(2);
    let [frozen, bounced] = [ids[0], ids[1]];
    for track in [frozen, bounced] {
        time_edit(
            &mut session,
            TimingChange::TrackMode(track, AudioTempo::Stretch),
        );
    }
    freeze(&mut session, &[frozen]);
    let command = print(&session, PrintKind::BounceTracks, &[bounced]).unwrap();
    session.execute(command).unwrap();
    let copy = session
        .channels()
        .iter()
        .map(Channel::id)
        .find(|id| ![frozen, bounced, ChannelId::Master].contains(id))
        .unwrap();
    for track in [frozen, copy] {
        assert_eq!(
            session.channel(track).unwrap().tempo_mode(),
            AudioTempo::Fixed
        );
        let clip = session.clip(on(&session, track)[0]).unwrap();
        let Material::Wav(media) = clip.material() else {
            panic!("printed audio");
        };
        let start = clip.time_range().unwrap().start;
        assert_eq!(
            session.media(*media).unwrap().file_timing(),
            Some(&FileTiming::Recorded {
                map: session.tempo().clone(),
                song_start: start,
                source_start: Time::ZERO,
            })
        );
    }
    unfreeze(&mut session, &[frozen]).unwrap();
    assert_eq!(
        session.channel(frozen).unwrap().tempo_mode(),
        AudioTempo::Stretch
    );
}

#[test]
fn tempo_map_a_tempo_change_moves_the_hidden_original_without_editing_it() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    time_edit(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Follow),
    );
    freeze(&mut session, &[track]);
    let before = session.song_snapshot();
    let print = session.clip(on(&session, track)[0]).unwrap().time_range();
    session.execute(Command::SetTempo(60)).unwrap();
    let after = session.song_snapshot();
    let (old, new) = (&before.frozen()[&track], &after.frozen()[&track]);
    assert_ne!(
        old.content.clips[0].time_range(),
        new.content.clips[0].time_range()
    );
    assert!(old.same_original(new, before.tempo()));
    assert!(!session.keeps_frozen_edits(track));
    assert_eq!(
        session.clip(on(&session, track)[0]).unwrap().time_range(),
        print
    );
    let hidden = new.content.clips[0].time_range();
    let id = new.content.clips[0].id();
    unfreeze(&mut session, &[track]).unwrap();
    assert_eq!(session.clip(id).unwrap().time_range(), hidden);
}

#[test]
fn tempo_map_a_faster_print_is_an_edit_that_unfreezing_keeps() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    freeze(&mut session, &[track]);
    let print = on(&session, track)[0];
    time_edit(&mut session, TimingChange::Speed(print, 2_000_000));
    assert!(session.keeps_frozen_edits(track));
    let played = session.clip(print).unwrap().time_range();
    unfreeze(&mut session, &[track]).unwrap();
    let kept = session.clip(print).unwrap();
    assert_ne!(kept.channel(), track);
    assert_eq!(kept.time_range(), played);
    assert_eq!(
        session.channel(kept.channel()).unwrap().tempo_mode(),
        AudioTempo::Fixed
    );
}

#[test]
fn edits_of_frozen_audio_stay_on_a_muted_track() {
    let (mut session, [audio, keys]) = band();
    let before = session.song_snapshot();
    freeze(&mut session, &[keys]);
    let print = on(&session, keys)[0];
    let split = Operation::Split {
        clips: vec![print],
        at: at(1),
    };
    edit(&mut session, split);
    session.execute(Command::Solo(keys)).unwrap();
    assert!(session.keeps_frozen_edits(keys));
    let edited = on(&session, keys);
    unfreeze(&mut session, &[keys]).unwrap();
    let ix = session.channels().iter().position(|row| row.id() == keys);
    let copy = &session.channels()[ix.unwrap() + 1];
    assert_eq!(copy.name(), "Synth (Freeze)");
    let copy = copy.id();
    assert_eq!(on(&session, copy), edited);
    assert!(session.muted(copy) && !session.solo(copy));
    assert!(session.solo(keys));
    let restored: Vec<_> = before
        .clips()
        .iter()
        .filter(|clip| clip.channel() == keys)
        .map(|clip| clip.id())
        .collect();
    assert_eq!(on(&session, keys), restored);

    // A clip that moved to another track is there already.
    session.execute(Command::Undo).unwrap();
    edit(
        &mut session,
        Operation::Trim {
            clip: edited[1],
            edge: Edge::End,
            at: Time::from_ticks(at(2).ticks() - 1),
        },
    );
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(edited.clone()),
            at: at(20),
            track: audio,
        },
    );
    assert!(!session.keeps_frozen_edits(keys));
    let count = session.channels().len();
    unfreeze(&mut session, &[keys]).unwrap();
    assert_eq!(session.channels().len(), count);
    assert_eq!(on(&session, keys), restored);
    assert!(
        edited
            .iter()
            .all(|&id| session.clip(id).unwrap().channel() == audio)
    );
}

#[test]
fn any_change_of_the_first_print_counts_as_an_edit() {
    let (mut session, [_, keys]) = band();
    freeze(&mut session, &[keys]);
    let print = on(&session, keys)[0];
    let time = session.clip(print).unwrap().time_range().unwrap();
    let fades = Operation::SetFades {
        clip: print,
        fade_in: Time::from_ticks(9),
        fade_out: Time::ZERO,
    };
    let trim = Operation::Trim {
        clip: print,
        edge: Edge::End,
        at: Time::from_ticks(time.end.ticks() - 1),
    };
    let shift = Operation::Move {
        selection: Selection::Clips(vec![print]),
        at: Time::from_ticks(1),
        track: keys,
    };
    for operation in [fades, trim, shift] {
        edit(&mut session, operation);
        assert!(session.keeps_frozen_edits(keys));
        session.execute(Command::Undo).unwrap();
        assert!(!session.keeps_frozen_edits(keys));
    }
    session
        .execute(Command::Set(Param::ClipGain(print), -1.))
        .unwrap();
    assert!(session.keeps_frozen_edits(keys));
    session.execute(Command::Undo).unwrap();
    edit(
        &mut session,
        Operation::Delete(Selection::Clips(vec![print])),
    );
    assert!(!session.keeps_frozen_edits(keys));
    let count = session.channels().len();
    unfreeze(&mut session, &[keys]).unwrap();
    assert_eq!(session.channels().len(), count);
}

#[test]
fn unfreezing_without_room_for_the_edits_changes_nothing() {
    let (mut session, [_, keys]) = band();
    freeze(&mut session, &[keys]);
    while session.source_count() < MAX_SOURCE_TRACKS {
        session.execute(Command::AddAudioTrack).unwrap();
    }
    assert!(PrintEdit::unfreeze(&session, &[keys]).is_ok());
    let print = on(&session, keys)[0];
    session
        .execute(Command::Set(Param::ClipGain(print), -1.))
        .unwrap();
    let limit = EditError::TrackLimit {
        required: MAX_SOURCE_TRACKS + 1,
        limit: MAX_SOURCE_TRACKS,
    };
    assert_eq!(unfreeze(&mut session, &[keys]), Err(limit));
    assert!(session.is_frozen(keys));
}

#[test]
fn a_print_applies_only_to_the_song_it_was_rendered_from() {
    let (mut session, [audio, keys]) = band();
    let stale = print(&session, PrintKind::Freeze, &[audio]).unwrap();
    session.execute(Command::Mute(keys)).unwrap();
    assert_eq!(session.execute(stale.clone()), Err(EditError::StalePrint));
    session.execute(Command::Undo).unwrap();
    assert_eq!(session.execute(stale), Err(EditError::StalePrint));

    let twice = print(&session, PrintKind::Freeze, &[audio]).unwrap();
    session.execute(twice.clone()).unwrap();
    assert_eq!(session.execute(twice), Err(EditError::StalePrint));
    assert_eq!(
        print(&session, PrintKind::Freeze, &[keys, audio]).unwrap_err(),
        EditError::FrozenTrack(audio)
    );
    assert_eq!(unfreeze(&mut session, &[keys]), Err(EditError::Invalid));
    let thaw = Command::Print(Box::new(PrintEdit::unfreeze(&session, &[audio]).unwrap()));
    session.execute(Command::Mute(keys)).unwrap();
    assert_eq!(session.execute(thaw), Err(EditError::StalePrint));
}

#[test]
fn a_print_takes_only_the_files_its_plan_asked_for() {
    let (session, tracks) = band();
    let plan =
        || PrintPlan::tracks(&session, PrintKind::Freeze, &tracks, RATE, Tail::Auto(2)).unwrap();
    let good = files(&plan());
    assert!(plan().complete(good.clone()).is_ok());
    assert!(matches!(
        plan().complete(good[..1].to_vec()),
        Err(EditError::Invalid)
    ));
    let known = session.media_sources()[0].fingerprint().path().to_owned();
    let change = |edit: &dyn Fn(&mut (SourceInfo, u64))| {
        let mut files = good.clone();
        edit(&mut files[1]);
        let path = files[1].0.path().to_owned();
        assert_eq!(
            plan().complete(files).unwrap_err(),
            EditError::InvalidSource(path)
        );
    };
    change(&|(file, _)| file.format = PcmFormat::I32);
    change(&|(file, _)| file.rate_hz = 96_000);
    change(&|(file, _)| file.total_frames -= 1);
    change(&|(file, _)| file.channels = 1);
    change(&|(file, _)| file.canonical_path = "relative.wav".into());
    change(&|(file, _)| file.canonical_path.clone_from(&known));
    change(&|(file, _)| file.canonical_path.clone_from(&good[0].0.canonical_path));
    change(&|(_, tail)| *tail += 1);
    change(&|(file, _)| (file.total_frames, file.byte_len) = (0, 58));
}

#[test]
fn a_frozen_track_refuses_edits_of_what_it_set_aside() {
    let (mut session, [audio, keys]) = band();
    freeze(&mut session, &[audio, keys]);
    let revision = session.revision();
    let unit = BuiltInEffect::Compressor.unit();
    assert_eq!(
        try_route(
            &mut session,
            RoutingOp::Insert {
                channel: audio,
                index: 0,
                unit
            }
        ),
        Err(EditError::FrozenTrack(audio))
    );
    let instrument = RoutingOp::SetInstrument {
        channel: keys,
        unit: None,
    };
    assert_eq!(
        try_route(&mut session, instrument),
        Err(EditError::FrozenTrack(keys))
    );
    let take = RecordedTrack::new(audio, recording_source("x.wav", 480_000), at(0));
    let (origin, base) = (session.origin(), session.revision());
    let pass = RecordedPass::new(origin, base, at(0)..at(1), vec![take]);
    assert_eq!(
        session.execute(Command::RecordPass(pass)),
        Err(EditError::FrozenTrack(audio))
    );
    let pass = MidiRecordedPass::new(0, 960, vec![NoteInput::new(0, 67, 0, 480, 80)], vec![]);
    let record = MidiOp::Record {
        track: keys,
        pass,
        mode: MidiRecordMode::Merge,
    };
    let record = MidiEdit::new(&session, vec![record]);
    assert_eq!(
        session.execute(Command::Midi(record)),
        Err(EditError::FrozenTrack(keys))
    );
    assert_eq!(session.revision(), revision);
    session.execute(Command::BypassAllInserts).unwrap();
    assert_eq!(session.revision(), revision);
}

#[test]
fn hidden_keys_still_decide_what_routing_allows() {
    let (mut session, ids) = tracks(3);
    let [track, key, other] = ids[..] else {
        unreachable!()
    };
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: vec![key],
        },
    );
    let group = session.channels()[3].id();
    listen(&mut session, track, group);
    freeze(&mut session, &[track]);
    assert_eq!(
        try_route(&mut session, RoutingOp::RemoveGroup(group)),
        Err(EditError::PrintDependency(track))
    );
    // Unfreezing would close the loop group -> track -> group.
    assert!(!session.can_route(track, group));
    assert_eq!(
        try_route(
            &mut session,
            RoutingOp::SetOutput {
                channel: track,
                output: group
            }
        ),
        Err(EditError::RoutingCycle)
    );
    let device = insert(&mut session, key, BuiltInEffect::Compressor);
    let listen_back = RoutingOp::SetSidechain {
        channel: key,
        device,
        source: Some(track),
    };
    assert_eq!(
        try_route(&mut session, listen_back),
        Err(EditError::RoutingCycle)
    );
    assert!(session.can_route(other, group));
    unfreeze(&mut session, &[track]).unwrap();
}

#[test]
fn hidden_midi_follows_the_tempo_and_limits_it() {
    let (mut session, [_, keys]) = band();
    let before = session.song_snapshot();
    freeze(&mut session, &[keys]);
    let print = on(&session, keys)[0];
    let time = session.clip(print).unwrap().time_range();
    session.execute(Command::SetTempo(60)).unwrap();
    assert_eq!(session.clip(print).unwrap().time_range(), time);
    unfreeze(&mut session, &[keys]).unwrap();
    for id in on(&session, keys) {
        let clip = session.clip(id).unwrap();
        let old = &before.clips()[before.clips().iter().position(|c| c.id() == id).unwrap()];
        assert_eq!(clip.pulse_range(), old.pulse_range());
        assert_eq!(
            clip.time_range().unwrap().end.ticks(),
            2 * old.time_range().unwrap().end.ticks()
        );
    }
    for _ in 0..3 {
        session.execute(Command::Undo).unwrap();
    }
    assert_same(&before, &session);

    let mut session = Session::empty();
    let far = 600_000_000_000_000;
    let clip = MidiClipInput::new("Far", far, 960, vec![], vec![]);
    let add = MidiEdit::new(
        &session,
        vec![MidiOp::AddTrack {
            name: "Far".into(),
            clips: vec![clip],
        }],
    );
    session.execute(Command::Midi(add)).unwrap();
    assert!(session.execute(Command::SetTempo(1)).is_err());
    let keys = session.channels()[0].id();
    freeze(&mut session, &[keys]);
    assert!(session.execute(Command::SetTempo(1)).is_err());
}

#[test]
fn tempo_map_retimes_hidden_midi_through_later_changes() {
    let (mut session, [_, keys]) = band();
    let before = session.song_snapshot();
    freeze(&mut session, &[keys]);
    let rate = |bpm| TempoRate::from_bpm(bpm).unwrap();
    let map = TempoMap::new(
        vec![
            TempoPoint::new(0, rate(120.), Transition::Hold),
            TempoPoint::new(480, rate(60.), Transition::Hold),
        ],
        session.tempo().meters().to_vec(),
    )
    .unwrap();
    let delta = session.prepare_tempo(&map).unwrap();
    session.write_midi(&delta, true);
    unfreeze(&mut session, &[keys]).unwrap();
    for id in on(&session, keys) {
        let clip = session.clip(id).unwrap();
        let old = before.clips().iter().find(|old| old.id() == id).unwrap();
        let pulses = old.pulse_range().unwrap();
        assert_eq!(clip.pulse_range(), Some(pulses.clone()));
        assert_eq!(
            clip.time_range(),
            Some(map.time_at_pulse(pulses.start).unwrap()..map.time_at_pulse(pulses.end).unwrap())
        );
    }
}

#[test]
fn takes_shared_between_tracks_refuse_a_freeze() {
    let (mut session, [audio, _]) = band();
    session.execute(Command::AddAudioTrack).unwrap();
    let other = session
        .channels()
        .iter()
        .rfind(|row| row.is_audio_track())
        .unwrap()
        .id();
    let clip = on(&session, audio)[0];
    edit(
        &mut session,
        Operation::Move {
            selection: Selection::Clips(vec![clip]),
            at: at(2),
            track: other,
        },
    );
    assert!(session.clip(clip).unwrap().take_id().is_some());
    for track in [audio, other] {
        assert_eq!(
            print(&session, PrintKind::Freeze, &[track]).unwrap_err(),
            EditError::SharedTakes(track)
        );
    }
}

#[test]
fn a_missing_original_must_be_located_before_unfreezing_but_a_missing_print_need_not() {
    let (mut session, [audio, _]) = band();
    freeze(&mut session, &[audio]);
    let print = session.media_for_playback().last().unwrap().id();
    let offline = |session: &mut Session, id| {
        let media = Arc::make_mut(&mut session.media);
        media.iter_mut().find(|row| row.id == id).unwrap().offline = true;
    };
    offline(&mut session, print);
    assert!(PrintEdit::unfreeze(&session, &[audio]).is_ok());
    let original = session.media_sources()[0].id();
    offline(&mut session, original);
    assert_eq!(
        unfreeze(&mut session, &[audio]),
        Err(EditError::OfflineOriginal(audio))
    );
}

#[test]
fn a_bounce_replaces_its_track_in_the_mix() {
    let (mut session, ids) = tracks(3);
    let [track, listener, soloed] = ids[..] else {
        unreachable!()
    };
    let device = listen(&mut session, listener, track);
    let unit = BuiltInEffect::Delay.unit();
    route(
        &mut session,
        RoutingOp::AddReturn {
            source: Some(track),
            unit,
        },
    );
    let fx = session.channels()[3].id();
    route(
        &mut session,
        RoutingOp::SendMode {
            source: track,
            target: fx,
            enabled: true,
            pre_fader: true,
            pan_locked: false,
        },
    );
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: vec![track],
        },
    );
    let group = session.channel(track).unwrap().output();
    for (param, value) in [
        (Param::Gain(track), -6.),
        (Param::Pan(track), 30.),
        (Param::Send(track, fx), -12.),
        (Param::SendPan(track, fx), 20.),
    ] {
        session.execute(Command::Set(param, value)).unwrap();
    }
    session.execute(Command::Solo(track)).unwrap();
    session.execute(Command::Solo(soloed)).unwrap();
    let before = session.song_snapshot();
    let bounce = print(&session, PrintKind::BounceTracks, &[track]).unwrap();
    session.execute(bounce).unwrap();
    let copy = &session.channels()[1];
    assert_eq!((copy.name(), copy.output()), ("0 (Bounce)", group));
    assert!(copy.inserts().is_empty());
    let copy = copy.id();
    assert!(session.solo(copy) && session.solo(soloed) && !session.solo(track));
    assert!(session.muted(track) && session.silenced(track) && !session.silenced(copy));
    session.execute(Command::ClearSolo).unwrap();
    assert!(session.silenced(track) && !session.silenced(copy));
    for (param, value) in [
        (Param::Gain(copy), -6.),
        (Param::Pan(copy), 30.),
        (Param::Send(copy, fx), -12.),
        (Param::SendPan(copy, fx), 20.),
    ] {
        assert_eq!(session.value(param), Some(value));
    }
    assert_eq!(session.send_mode(copy, fx), session.send_mode(track, fx));
    let heard = session.plugin_state(device).unwrap().sidechain();
    assert_eq!(heard, Some(copy));
    session.execute(Command::Undo).unwrap();
    session.execute(Command::Undo).unwrap();
    assert_same(&before, &session);

    // Its key would come back from the freeze pointing at a silent track.
    freeze(&mut session, &[listener]);
    assert_eq!(
        print(&session, PrintKind::BounceTracks, &[track]).unwrap_err(),
        EditError::PrintDependency(listener)
    );
    // A frozen track itself bounces as the audio it plays.
    let bounce = print(&session, PrintKind::BounceTracks, &[listener]).unwrap();
    session.execute(bounce).unwrap();
    assert!(session.is_frozen(listener) && session.muted(listener));
}

#[test]
fn a_bounced_original_stays_silent_in_a_muted_group() {
    let (mut session, ids) = tracks(2);
    route(
        &mut session,
        RoutingOp::AddGroup {
            name: "Bus".into(),
            members: ids.clone(),
        },
    );
    let group = session.channels()[2].id();
    session.execute(Command::Mute(group)).unwrap();
    session.execute(Command::Mute(ids[0])).unwrap();
    session.execute(Command::SoloSafe(ids[0])).unwrap();
    assert!(!session.silenced(ids[0]));
    let bounce = print(&session, PrintKind::BounceTracks, &ids[..1]).unwrap();
    session.execute(bounce).unwrap();
    let copy = session.channels()[1].id();
    assert!(session.silenced(ids[0]) && !session.silenced(copy));
    session.execute(Command::Solo(ids[1])).unwrap();
    assert!(session.silenced(ids[0]) && !session.silenced(copy));
}

fn mute(session: &mut Session, clips: &[ClipId], muted: bool) {
    let edit = PrintEdit::mute_parts(session, clips, muted).unwrap();
    session.execute(Command::Print(Box::new(edit))).unwrap();
}

#[test]
fn a_muted_part_stays_muted_through_edits_and_prints_without_it() {
    let (mut session, [audio, keys]) = band();
    let parts = on(&session, keys);
    let [first, second, third] = parts[..] else {
        panic!("{parts:?}")
    };
    let state = |session: &Session, id| session.clip(id).unwrap().muted();
    let before = session.song_snapshot();
    mute(&mut session, &[first], true);
    assert!(state(&session, first) && !state(&session, second));
    let revision = session.revision();
    mute(&mut session, &[first], true);
    assert_eq!(session.revision(), revision, "nothing changed");
    session.execute(Command::Undo).unwrap();
    assert_same(&before, &session);
    session.execute(Command::Redo).unwrap();

    for clips in [vec![], vec![first, first], vec![on(&session, audio)[0]]] {
        assert!(PrintEdit::mute_parts(&session, &clips, true).is_err());
    }

    // The plan leaves it out, and a track of muted parts has nothing to print.
    let parts = plan(&session, &[keys]).unwrap().parts()[0].clips().to_vec();
    assert_eq!(parts, [second, third]);
    mute(&mut session, &[third, second], true);
    assert!(matches!(
        plan(&session, &[keys]),
        Err(EditError::EmptySelection)
    ));
    mute(&mut session, &[second, third], false);
    let muted = session.song_snapshot();
    freeze(&mut session, &[keys]);
    unfreeze(&mut session, &[keys]).unwrap();
    assert_same(&muted, &session);

    // The first part lasts one second.
    edit(
        &mut session,
        Operation::Split {
            clips: vec![first],
            at: Time::from_ticks(TICKS_PER_SECOND / 2),
        },
    );
    let ids = on(&session, keys);
    assert_eq!(ids.len(), 4);
    for &id in &ids {
        let plays = [second, third].contains(&id);
        assert_eq!(state(&session, id), !plays, "{id:?}");
    }
    let copied = session.copy_clips(&Selection::Clips(vec![first])).unwrap();
    edit(
        &mut session,
        Operation::Paste {
            content: Arc::new(copied),
            at: at(20),
            track: keys,
        },
    );
    let pasted = *on(&session, keys).last().unwrap();
    assert!(state(&session, pasted));
    session.execute(Command::SetTempo(90)).unwrap();
    assert!(state(&session, pasted) && !state(&session, second));
}

#[test]
fn recording_over_a_muted_print_source_keeps_what_plays() {
    let (mut session, [_, keys]) = band();
    let first = on(&session, keys)[0];
    mute(&mut session, &[first], true);
    let record = |session: &mut Session, start, mode| {
        let note = NoteInput::new(0, 72, 0, 240, 90);
        let op = MidiOp::Record {
            track: keys,
            pass: MidiRecordedPass::new(start, 480, vec![note], vec![]),
            mode,
        };
        let edit = MidiEdit::new(session, vec![op]);
        session.execute(Command::Midi(edit)).unwrap();
    };
    record(&mut session, 480, MidiRecordMode::Merge);
    assert!(session.clip(first).unwrap().muted());
    record(&mut session, 480, MidiRecordMode::Takes);
    let kept = session.midi_takes().iter().flat_map(|take| take.clips());
    assert!(
        kept.filter(|clip| clip.id() == first)
            .any(|clip| clip.muted())
    );
}

fn bounce(session: &Session, clips: &[ClipId]) -> Result<Command, EditError> {
    let plan = PrintPlan::selection(session, clips, RATE)?;
    let files = files(&plan);
    Ok(Command::Print(Box::new(plan.complete(files)?)))
}

/// One track with a one-second clip at each of `starts`.
fn row(starts: &[u64]) -> (Session, ChannelId, Vec<ClipId>) {
    let mut session = Session::empty();
    let mut target = NEW_TRACK;
    for (index, &start) in starts.iter().enumerate() {
        let wav = source(&format!("{index}.wav"), RATE, u64::from(RATE));
        add(&mut session, vec![wav], at(start), target);
        let track = session.channels()[0].id();
        target = Placement::Sequence {
            target: Some(track),
        };
    }
    let track = session.channels()[0].id();
    let ids = on(&session, track);
    (session, track, ids)
}

#[test]
fn a_selection_prints_one_clip_in_place_of_the_chosen_ones() {
    let (mut session, track, ids) = row(&[0, 2, 5]);
    session
        .execute(Command::Set(Param::Gain(track), -6.))
        .unwrap();
    insert(&mut session, track, BuiltInEffect::Compressor);
    let before = session.song_snapshot();
    let plan = PrintPlan::selection(&session, &[ids[1], ids[0]], RATE).unwrap();
    let [part] = plan.parts() else {
        panic!("{:?}", plan.parts())
    };
    assert_eq!(part.point(), PrintPoint::Events);
    assert_eq!((part.span(), part.channels()), (at(0)..at(3), 2));
    assert_eq!(part.clips(), [ids[0], ids[1]]);

    session
        .execute(bounce(&session, &ids[..2]).unwrap())
        .unwrap();
    let clips = on(&session, track);
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0], ids[2]);
    let print = session.clip(clips[1]).unwrap();
    assert_eq!(print.time_range(), Some(at(0)..at(3)));
    assert_eq!(session.value(Param::Gain(track)), Some(-6.));
    assert_eq!(session.channel(track).unwrap().inserts().len(), 1);
    assert_eq!(session.value(Param::ClipGain(ids[0])), None);
    session.execute(Command::Undo).unwrap();
    assert_same(&before, &session);

    // A clip in between would be lost.
    assert!(matches!(
        bounce(&session, &[ids[0], ids[2]]),
        Err(EditError::SplitPrintSelection(id)) if id == track
    ));
    for clips in [vec![], vec![ids[0], ids[0]], vec![ClipId::Project(99)]] {
        assert!(bounce(&session, &clips).is_err());
    }
    assert!(matches!(
        PrintPlan::tracks(
            &session,
            PrintKind::BounceSelection,
            &[track],
            RATE,
            Tail::Off
        ),
        Err(EditError::Invalid)
    ));
}

#[test]
fn a_selection_print_needs_both_sides_of_a_crossfade_and_keeps_the_takes() {
    let (mut session, [audio, _]) = band();
    let fade = session.crossfades()[0];
    let takes = session.takes().to_vec();
    let clips = on(&session, audio);
    assert!(matches!(
        bounce(&session, &[fade.left]),
        Err(EditError::SplitPrintSelection(id)) if id == audio
    ));
    session.execute(bounce(&session, &clips).unwrap()).unwrap();
    assert_eq!(session.crossfades(), []);
    assert_eq!(on(&session, audio).len(), 1);
    assert_eq!(session.takes(), takes);

    // Printing the audio of a frozen track counts as an edit of it.
    freeze(&mut session, &[audio]);
    let print = on(&session, audio);
    session.execute(bounce(&session, &print).unwrap()).unwrap();
    assert!(session.is_frozen(audio) && session.keeps_frozen_edits(audio));
}

#[test]
fn chosen_parts_print_onto_one_track_and_fall_silent() {
    let (mut session, [audio, keys]) = band();
    let parts = on(&session, keys);
    session
        .execute(Command::Set(Param::Gain(keys), -6.))
        .unwrap();
    session
        .execute(Command::Set(Param::Pan(keys), 30.))
        .unwrap();
    let before = session.song_snapshot();
    let mut chosen = on(&session, audio);
    chosen.extend([parts[2], parts[0]]);
    let plan = PrintPlan::selection(&session, &chosen, RATE).unwrap();
    let points: Vec<_> = plan.parts().iter().map(PrintPart::point).collect();
    assert_eq!(
        points,
        [PrintPoint::Events, PrintPoint::Fader, PrintPoint::Fader]
    );
    session.execute(bounce(&session, &chosen).unwrap()).unwrap();
    let ids = session.channels().iter().map(Channel::id);
    let ids: Vec<_> = ids.filter(|id| id.is_source()).collect();
    assert_eq!(ids.len(), 3);
    let copy = ids[2];
    assert_eq!(ids[..2], [audio, keys]);
    let clips = on(&session, copy);
    assert_eq!(clips.len(), 2);
    for (print, part) in clips.iter().zip([parts[0], parts[2]]) {
        let [print, part] = [*print, part].map(|id| session.clip(id).unwrap());
        assert_eq!(print.time_range(), part.time_range());
        assert!(part.muted());
    }
    assert!(!session.clip(parts[1]).unwrap().muted());
    assert!(!session.silenced(keys));
    // The fader is in the file already.
    assert_eq!(session.value(Param::Gain(copy)), Some(0.));
    assert_eq!(session.value(Param::Pan(copy)), Some(0.));
    session.execute(Command::Undo).unwrap();
    assert_same(&before, &session);

    mute(&mut session, &[parts[0]], true);
    assert!(matches!(
        bounce(&session, &parts),
        Err(EditError::MutedPart(id)) if id == keys
    ));
}

#[test]
fn parts_that_feed_something_before_the_fader_refuse_a_selection_print() {
    let (mut session, [audio, keys]) = band();
    let part = on(&session, keys)[0];
    let key = listen(&mut session, audio, keys);
    assert!(matches!(
        bounce(&session, &[part]),
        Err(EditError::PrintSends(id)) if id == keys
    ));
    freeze(&mut session, &[audio]);
    assert!(matches!(
        bounce(&session, &[part]),
        Err(EditError::PrintDependency(id)) if id == audio
    ));
    unfreeze(&mut session, &[audio]).unwrap();
    route(
        &mut session,
        RoutingOp::SetSidechain {
            channel: audio,
            device: key,
            source: None,
        },
    );
    let unit = BuiltInEffect::Compressor.unit();
    let source = Some(keys);
    route(&mut session, RoutingOp::AddReturn { source, unit });
    let target = session.channel(keys).unwrap().sends()[0].0;
    session.execute(bounce(&session, &[part]).unwrap()).unwrap();
    let copy = session.channels()[2].id();
    assert_eq!(session.channel(copy).unwrap().sends()[0].0, target);
    session.execute(Command::Undo).unwrap();
    let send = |pre_fader, enabled| RoutingOp::SendMode {
        source: keys,
        target,
        enabled,
        pre_fader,
        pan_locked: true,
    };
    route(&mut session, send(true, false));
    assert!(bounce(&session, &[part]).is_ok(), "the send is off");
    route(&mut session, send(true, true));
    assert!(matches!(
        bounce(&session, &[part]),
        Err(EditError::PrintSends(id)) if id == keys
    ));
}

#[test]
fn tempo_map_review_switching_a_frozen_tracks_tempo_mode_is_not_an_edit() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    time_edit(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Fixed),
    );
    let before = session.song_snapshot();
    freeze(&mut session, &[track]);
    for mode in [AudioTempo::Follow, AudioTempo::Stretch] {
        time_edit(&mut session, TimingChange::TrackMode(track, mode));
        assert!(!session.keeps_frozen_edits(track), "{mode:?}");
    }
    unfreeze(&mut session, &[track]).unwrap();
    assert_same(&before, &session);
}

#[test]
fn tempo_map_review_a_tempo_change_cannot_break_a_hidden_crossfade() {
    let (mut session, ids) = tracks(1);
    let track = ids[0];
    time_edit(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Fixed),
    );
    // Two four-second pieces of eight-second files, with unused source on the joined sides.
    let placement = Placement::Sequence {
        target: Some(track),
    };
    for (name, start) in [("left.wav", 10), ("right.wav", 30)] {
        let wav = source(name, RATE, 8 * u64::from(RATE));
        add(&mut session, vec![wav], at(start), placement);
    }
    let [left, right] = [session.clips()[1].id(), session.clips()[2].id()];
    for (clip, edge, seconds) in [
        (left, Edge::End, 14),
        (right, Edge::Start, 32),
        (right, Edge::End, 36),
    ] {
        let trim = Operation::Trim {
            clip,
            edge,
            at: at(seconds),
        };
        edit(&mut session, trim);
    }
    let shift = Operation::Move {
        selection: Selection::Clips(vec![right]),
        at: at(14),
        track,
    };
    edit(&mut session, shift);
    let crossfade = Operation::SetCrossfade {
        left,
        right,
        duration: at(3),
    };
    edit(&mut session, crossfade);
    time_edit(
        &mut session,
        TimingChange::TrackMode(track, AudioTempo::Stretch),
    );
    let media: Vec<_> = session.media_sources().iter().map(|m| m.id()).collect();
    for media in media {
        let file = FileTiming::Constant(TempoRate::from_bpm(120.).unwrap());
        time_edit(&mut session, TimingChange::File(media, Some(file)));
    }
    freeze(&mut session, &[track]);

    // At four times the tempo each hidden piece is shorter than its half of the transition.
    let fast = TimingChange::Map(TempoMap::with_bpm(480));
    assert_eq!(
        TimingEdit::new(&session, fast).unwrap_err(),
        EditError::TimingFade(left, right)
    );
    time_edit(&mut session, TimingChange::Map(TempoMap::with_bpm(150)));
    unfreeze(&mut session, &[track]).unwrap();
    assert!(session.valid_fades());
}
