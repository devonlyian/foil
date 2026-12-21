use std::sync::Arc;

use foil_project::session::{
    Session,
    midi::{CcInput, MidiClipInput, NoteInput},
};

use crate::{
    ClipPlan, ClipSource,
    project::{SessionMix, tests::add_piano},
};

use super::*;

fn clip(input: MidiClipInput, velocity_percent: u16) -> ClipPlan {
    let mut session = Session::empty();
    add_piano(&mut session, input);
    let (_, mut plan, _) = SessionMix::prepare(&session).unwrap();
    let mut clip = plan.tracks.remove(0).clips.remove(0);
    let ClipSource::Midi(score) = &mut clip.source else {
        unreachable!();
    };
    Arc::get_mut(score).unwrap().velocity_percent = velocity_percent;
    clip
}

fn scored(offset: u32, status: u8, data1: u8, data2: u8) -> SourceEvent {
    source(offset, EventLayer::Score, status, data1, data2)
}

fn source(offset: u32, source: EventLayer, status: u8, data1: u8, data2: u8) -> SourceEvent {
    SourceEvent {
        offset,
        source,
        event: EventKind::Message(message(status, data1, data2)),
    }
}

fn wire(offset: u32, status: u8, data1: u8, data2: u8) -> InstrumentEvent {
    InstrumentEvent::new(offset, message(status, data1, data2))
}

#[test]
fn au_instrument_score_orders_beat_and_adjacent_clip_events() {
    let clips = [
        clip(
            MidiClipInput::new(
                "First",
                0,
                1920,
                vec![
                    NoteInput::new(2, 60, 0, 960, 100),
                    NoteInput::new(2, 62, 960, 960, 80),
                ],
                vec![CcInput::new(2, 71, 960, 48)],
            ),
            50,
        ),
        clip(
            MidiClipInput::new(
                "Second",
                1920,
                960,
                vec![NoteInput::new(2, 65, 0, 960, 100)],
                vec![CcInput::new(2, 64, 0, 127)],
            ),
            100,
        ),
    ];
    for (rate, beat) in [(48_000, 24_000), (44_100, 22_050)] {
        let score = InstrumentScore::prepare(&clips, rate, &|| true).unwrap();
        let mut out = Vec::new();
        assert!(score.append(beat - 1..beat, 0, &mut out, 6));
        assert!(out.is_empty());
        assert!(!score.append(beat..beat + 1, 7, &mut out, 2));
        assert!(score.append(beat..beat + 1, 7, &mut out, 3));
        assert_eq!(
            out,
            [
                scored(7, 0x82, 60, 0),
                scored(7, 0xb2, 71, 48),
                scored(7, 0x92, 62, 40)
            ]
        );
        out.clear();
        assert!(score.append(beat * 2..beat * 2 + 1, 0, &mut out, 4));
        assert_eq!(
            out,
            [
                scored(0, 0x82, 62, 0),
                SourceEvent::score(0, EventKind::Release),
                scored(0, 0xb2, 64, 127),
                scored(0, 0x92, 65, 100),
            ]
        );
    }
}

#[test]
fn au_instrument_score_keeps_pulse_order_when_events_round_to_one_frame() {
    let clip = clip(
        MidiClipInput::new(
            "Rounded pulses",
            0,
            960,
            vec![
                NoteInput::new(0, 61, 1, 1, 100),
                NoteInput::new(0, 62, 1, 3, 100),
                NoteInput::new(0, 63, 1, 3, 100),
            ],
            vec![CcInput::new(0, 70, 2, 17), CcInput::new(0, 69, 2, 18)],
        ),
        100,
    );
    // At this deliberately coarse unit-test rate, pulses 1 and 2 round to frame 1.
    let score = InstrumentScore::prepare(&[clip], 1000, &|| true).unwrap();
    let mut events = Vec::new();
    assert!(score.append(1..2, 0, &mut events, 4));
    assert_eq!(
        events,
        [
            scored(0, 0x90, 62, 100),
            scored(0, 0x90, 63, 100),
            scored(0, 0xb0, 70, 17),
            scored(0, 0xb0, 69, 18),
        ]
    );
}

#[test]
fn au_instrument_score_chases_sustain_without_replaying_channel_modes() {
    let clip = clip(
        MidiClipInput::new(
            "Chase",
            0,
            2400,
            vec![
                NoteInput::new(0, 60, 0, 480, 100),
                NoteInput::new(0, 60, 720, 720, 76),
                NoteInput::new(1, 61, 0, 1200, 110),
                NoteInput::new(2, 62, 0, 1440, 110),
                NoteInput::new(3, 63, 0, 960, 110),
                NoteInput::new(4, 64, 960, 960, 110),
            ],
            vec![
                CcInput::new(0, 64, 120, 127),
                CcInput::new(2, 123, 480, 0),
                CcInput::new(1, 120, 720, 0),
                CcInput::new(0, 74, 840, 95),
            ],
        ),
        100,
    );
    let score = InstrumentScore::prepare(&[clip], 48_000, &|| true).unwrap();
    assert_eq!(
        score.chase(24_000),
        [
            scored(0, 0xb0, 64, 127),
            scored(0, 0xb0, 74, 95),
            scored(0, 0x90, 60, 100),
            scored(0, 0x80, 60, 0),
            scored(0, 0x90, 60, 76),
        ]
    );
    assert_eq!(
        score.chase(60_001),
        [scored(0, 0xb0, 74, 95), scored(0, 0xb0, 64, 0)]
    );

    let mut exact_off = score.chase(12_000);
    assert!(score.append_chased(12_000..12_001, 0, &mut exact_off, 16));
    assert_eq!(
        InstrumentEvents::new().translate(&exact_off).unwrap(),
        [
            wire(0, 0xb0, 64, 127),
            wire(0, 0x90, 60, 100),
            wire(0, 0x91, 61, 110),
            wire(0, 0x93, 63, 110),
            wire(0, 0x80, 60, 0),
            wire(0, 0xb2, 123, 0),
        ]
    );
}

#[test]
fn au_instrument_score_ending_off_does_not_cancel_chased_overlap() {
    let clip = clip(
        MidiClipInput::new(
            "Overlap",
            0,
            1920,
            vec![
                NoteInput::new(0, 60, 0, 960, 70),
                NoteInput::new(0, 60, 480, 960, 100),
            ],
            vec![],
        ),
        100,
    );
    let score = InstrumentScore::prepare(&[clip], 48_000, &|| true).unwrap();
    let mut chase = score.chase(24_000);
    assert!(score.append_chased(24_000..24_256, 0, &mut chase, 256));
    let mut events = InstrumentEvents::new();
    assert_eq!(events.translate(&chase).unwrap(), [wire(0, 0x90, 60, 100)]);
    let mut end = Vec::new();
    assert!(score.append(36_000..36_256, 0, &mut end, 256));
    assert_eq!(events.translate(&end).unwrap(), [wire(0, 0x80, 60, 0)]);
}

#[test]
fn au_instrument_score_mode_explicitly_clears_old_same_pitch_offs() {
    let clip = clip(
        MidiClipInput::new(
            "Cleared key",
            0,
            1920,
            vec![
                NoteInput::new(0, 60, 0, 960, 70),
                NoteInput::new(0, 60, 720, 720, 100),
            ],
            vec![CcInput::new(0, 120, 480, 0)],
        ),
        100,
    );
    let score = InstrumentScore::prepare(&[clip], 48_000, &|| true).unwrap();
    let mut input = Vec::new();
    assert!(score.append(0..36_001, 0, &mut input, 10));
    assert_eq!(
        InstrumentEvents::new().translate(&input).unwrap(),
        [
            wire(0, 0x90, 60, 70),
            wire(12_000, 0x80, 60, 0),
            wire(12_000, 0xb0, 120, 0),
            wire(18_000, 0x90, 60, 100),
            wire(36_000, 0x80, 60, 0),
        ]
    );
}

#[test]
fn au_instrument_render_preserves_other_layers_keys_and_pedals() {
    let mut events = InstrumentEvents::new();
    let live = EventLayer::Live;
    let overdub = EventLayer::Overdub(42);
    let input = [
        scored(0, 0x94, 60, 100),
        scored(1, 0x94, 60, 100),
        source(2, live, 0x94, 60, 90),
        scored(3, 0xb4, 64, 127),
        source(4, live, 0xb4, 64, 75),
        source(5, overdub, 0x94, 65, 90),
        source(6, overdub, 0x95, 65, 90),
        scored(7, 0x94, 60, 0),
        scored(8, 0xb4, 123, 0),
        source(9, live, 0x84, 60, 45),
        source(10, overdub, 0xb4, 120, 0),
        SourceEvent {
            offset: 11,
            source: live,
            event: EventKind::Release,
        },
        source(12, overdub, 0x85, 65, 0),
        source(13, overdub, 0xb5, 123, 0),
    ];
    assert_eq!(
        events.translate(&input).unwrap(),
        [
            wire(0, 0x94, 60, 100),
            wire(3, 0xb4, 64, 127),
            wire(5, 0x94, 65, 90),
            wire(6, 0x95, 65, 90),
            wire(9, 0x84, 60, 45),
            wire(10, 0x84, 65, 0),
            wire(11, 0xb4, 64, 0),
            wire(12, 0x85, 65, 0),
            wire(13, 0xb5, 123, 0),
        ]
    );
}

#[test]
fn au_instrument_render_muting_passes_keeps_live_keys_and_lifts_pedal() {
    let mut events = InstrumentEvents::new();
    let input = [
        source(0, EventLayer::Overdub(1), 0x90, 60, 80),
        source(0, EventLayer::Overdub(2), 0x90, 62, 80),
        source(0, EventLayer::Live, 0x90, 62, 80),
        source(1, EventLayer::Overdub(2), 0xb0, 64, 127),
        SourceEvent {
            offset: 2,
            source: EventLayer::AllOverdubs,
            event: EventKind::Release,
        },
        source(3, EventLayer::Live, 0x80, 62, 0),
    ];
    assert_eq!(
        events.translate(&input).unwrap(),
        [
            wire(0, 0x90, 60, 80),
            wire(0, 0x90, 62, 80),
            wire(1, 0xb0, 64, 127),
            wire(2, 0x80, 60, 0),
            wire(2, 0xb0, 64, 0),
            wire(3, 0x80, 62, 0),
        ]
    );
}

#[test]
fn au_instrument_render_reports_active_and_translated_event_overflow() {
    let mut events = InstrumentEvents::new();
    let on = scored(0, 0x90, 60, 100);
    let repeated = vec![on; MAX_INSTRUMENT_EVENTS];
    assert_eq!(
        events.translate(&repeated).unwrap(),
        [wire(0, 0x90, 60, 100)]
    );
    assert_eq!(events.translate(&[on]), Err(INSTRUMENT_OVERFLOW));
    events.reset();
    assert_eq!(events.translate(&[on]).unwrap(), [wire(0, 0x90, 60, 100)]);
    let controls = vec![scored(5, 0xb0, 7, 99); MAX_INSTRUMENT_EVENTS + 1];
    let out = events
        .translate(&controls[..MAX_INSTRUMENT_EVENTS])
        .unwrap();
    assert_eq!(out.len(), MAX_INSTRUMENT_EVENTS);
    assert!(out.iter().all(|event| *event == wire(5, 0xb0, 7, 99)));
    assert_eq!(events.translate(&controls), Err(INSTRUMENT_OVERFLOW));
}
