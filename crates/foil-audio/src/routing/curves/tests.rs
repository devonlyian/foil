use foil_project::session::{
    Command, Param, Session,
    automation::{AutomationEdit, AutomationOp, AutomationPoint, Interpolation, PluginParameter},
    routing::{PluginKey, PluginState, RoutingEdit, RoutingOp},
};
use foil_project::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

use super::*;

const RATE: u32 = 48_000;
/// At this tempo and rate one pulse is 25 frames.
const BPM: f64 = 120.;
const PULSE: u64 = 25;

/// Two effects in a row. The first delays by 100 frames.
struct Song {
    session: Session,
    devices: Vec<DeviceId>,
    table: Arc<CurveTable>,
}

impl Song {
    fn new() -> Self {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let channel = session.channels()[0].id();
        for index in 0..2 {
            let key = PluginKey::Clap {
                id: "org.foil.fixture".into(),
                version: "1".into(),
                instrument: false,
            };
            let unit = PluginState::new(key, "Fixture", Arc::from([]));
            let op = RoutingOp::Insert {
                channel,
                index,
                unit,
            };
            let edit = RoutingEdit::new(&session, op);
            session.execute(Command::Routing(edit)).unwrap();
        }
        let devices = session.channels()[0].inserts().to_vec();
        Self {
            session,
            devices,
            table: Arc::default(),
        }
    }

    fn draw(&mut self, unit: usize, address: u64, stepped: bool, points: &[(u64, f32)]) {
        let DeviceId::Plugin(device) = self.devices[unit] else {
            unreachable!()
        };
        let parameter = PluginParameter::new("Value", "", 0. ..1000., stepped).unwrap();
        let parameter = Arc::new(parameter);
        for &(pulse, value) in points {
            let point = AutomationPoint::new(pulse, value, Interpolation::Linear);
            let edit = AutomationEdit::plugin(
                &self.session,
                Param::Plugin { device, address },
                Arc::clone(&parameter),
                AutomationOp::Insert(point),
            );
            self.session.execute(Command::Automation(edit)).unwrap();
        }
        let (_, plan, _) = crate::project::SessionMix::prepare(&self.session).unwrap();
        self.table.publish(&plan.mix.routing.curves);
    }

    fn curves(&self) -> BlockCurves {
        let info = |frames: f64| UnitInfo {
            latency_seconds: frames / f64::from(RATE),
            tail_seconds: 0.,
            version: None,
            missing: Vec::new(),
            sidechain: false,
        };
        BlockCurves::new(
            Arc::clone(&self.table),
            Arc::default(),
            &self.devices,
            &[info(100.), info(0.)],
            0,
            RATE,
        )
    }
}

fn clock(timeline: u64, cycle: Option<[u64; 2]>) -> TransportClock {
    TransportClock {
        sample: 0,
        timeline,
        rate_hz: RATE,
        moving: true,
        recording: false,
        cycle,
    }
}

/// Holds each tempo from its pulse on.
fn grid(tempos: &[(u64, f64)]) -> BeatGrid {
    let points = tempos.iter().map(|&(pulse, bpm)| {
        let rate = TempoRate::from_bpm(bpm).unwrap();
        TempoPoint::new(pulse, rate, Transition::Hold)
    });
    let meters = vec![MeterChange::new(1, 4, 4).unwrap()];
    BeatGrid::new(RATE, &TempoMap::new(points.collect(), meters).unwrap())
}

/// Every value with the frame it plays on, counted from the first block.
fn run(
    curves: &mut BlockCurves,
    clock: TransportClock,
    blocks: impl IntoIterator<Item = usize>,
) -> Vec<(usize, u64, f64)> {
    run_on(curves, &grid(&[(0, BPM)]), clock, blocks)
}

fn run_on(
    curves: &mut BlockCurves,
    grid: &BeatGrid,
    mut clock: TransportClock,
    blocks: impl IntoIterator<Item = usize>,
) -> Vec<(usize, u64, f64)> {
    let mut frame = 0;
    let mut events = Vec::new();
    for frames in blocks {
        let block: Vec<_> = curves.block(clock, grid, frames).collect();
        assert!(block.is_sorted_by_key(|event| event.offset));
        assert!(block.iter().all(|event| (event.offset as usize) < frames));
        events.extend(
            block
                .iter()
                .map(|event| (event.unit, frame + u64::from(event.offset), event.value)),
        );
        clock = clock.advance(frames as u64);
        frame += frames as u64;
    }
    events
}

#[test]
fn blocks_of_any_size_play_the_same_curve_and_wait_for_delayed_material() {
    let mut song = Song::new();
    // 0 to 1000 over 1000 frames from the start.
    let ramp = [(0, 0.), (1000 / PULSE, 1.)];
    song.draw(0, 1, false, &ramp);
    song.draw(1, 1, false, &ramp);
    let whole = run(&mut song.curves(), clock(0, None), [1280]);
    let parts = [1, 63, 200, 7, 256, 753];
    assert_eq!(run(&mut song.curves(), clock(0, None), parts), whole);

    for unit in [0, 1] {
        let delay = [0, 100][unit];
        let values: Vec<_> = whole.iter().filter(|event| event.0 == unit).collect();
        assert_eq!((values[0].1, values[0].2), (0, 0.));
        assert_eq!(values.len(), 17, "one value for every 64 frames of change");
        for &&(_, frame, value) in &values[1..] {
            let expected = ((frame - delay) as f64).min(1000.);
            assert!((value - expected).abs() < 1e-3, "{unit}: {frame} {value}");
            assert_eq!((frame - delay) % STEP, 0);
        }
    }
}

#[test]
fn a_loop_returns_to_its_first_value_on_its_first_frame() {
    let mut song = Song::new();
    song.draw(0, 1, false, &[(0, 0.), (1000 / PULSE, 1.)]);
    let curves = &mut song.curves();
    let events = run(curves, clock(500, Some([100, 550])), [300, 300, 300]);
    let at = |frame: u64| {
        let latest = events.iter().rfind(|event| event.1 <= frame);
        latest.map(|event| event.2.round()).unwrap()
    };
    // Fifty frames until the end, then 450 for every pass.
    assert_eq!(
        (at(0), at(49), at(50), at(499), at(500)),
        (500., 512., 100., 512., 100.)
    );
}

#[test]
fn a_stepped_curve_changes_on_the_frame_of_each_point() {
    let mut song = Song::new();
    song.draw(0, 1, true, &[(0, 0.1), (3, 0.2), (7, 0.2), (11, 0.9)]);
    let events = run(&mut song.curves(), clock(0, None), [70, 5, 1, 400]);
    let expected = [(0, 100.), (3 * PULSE, 200.), (11 * PULSE, 900.)];
    assert_eq!(events, expected.map(|(frame, value)| (0, frame, value)));

    // Far more points than a block can carry still end on the right value.
    let mut dense = Song::new();
    let points: Vec<_> = (0..400).map(|p| (p, (p % 7) as f32 / 10.)).collect();
    dense.draw(0, 1, true, &points);
    let events = run(&mut dense.curves(), clock(0, None), [8192, 8192]);
    assert_eq!(
        events[MAX_CURVE_EVENTS - 1].1 / PULSE,
        MAX_CURVE_EVENTS as u64 - 1
    );
    let resumed = &events[MAX_CURVE_EVENTS];
    let expected = f64::from(points[8192 / PULSE as usize].1) * 1000.;
    assert_eq!((resumed.1, resumed.2), (8192, expected.round()));
}

#[test]
fn seeks_edits_and_stops_send_exactly_what_the_plugin_must_hear() {
    let mut song = Song::new();
    song.draw(0, 1, false, &[(0, 0.5)]);
    let mut curves = song.curves();
    assert_eq!(run(&mut curves, clock(0, None), [256, 256]), [(0, 0, 500.)]);
    // The same place again, reached by a seek.
    curves.reset();
    assert_eq!(run(&mut curves, clock(0, None), [256]), [(0, 0, 500.)]);
    // A jump without a reset.
    assert_eq!(run(&mut curves, clock(9000, None), [256]), [(0, 0, 500.)]);

    // A second curve arrives while playing, and both are sent again.
    song.draw(0, 2, false, &[(0, 0.25)]);
    let next = clock(9256, None);
    assert_eq!(
        run(&mut curves, next, [256, 256]),
        [(0, 0, 500.), (0, 0, 250.)]
    );
    // The host lost what it had, as after its settings were restored.
    curves.accepted.fetch_add(1, Release);
    assert_eq!(run(&mut curves, clock(9768, None), [256]).len(), 2);

    let still = TransportClock {
        moving: false,
        ..clock(0, None)
    };
    assert!(run(&mut curves, still, [256]).is_empty());
    assert_eq!(run(&mut curves, clock(0, None), [256]).len(), 2);
}

#[test]
fn tempo_map_places_curve_values_by_the_song_across_a_tempo_change() {
    let mut song = Song::new();
    // Stepped points before, on, and after the change from 25 to 50 frames a pulse.
    song.draw(0, 1, true, &[(0, 0.1), (10, 0.2), (20, 0.9)]);
    let grid = grid(&[(0, 120.), (10, 60.)]);
    let events = run_on(&mut song.curves(), &grid, clock(0, None), [250, 7, 700]);
    let expected = [(0, 100.), (250, 200.), (750, 900.)];
    assert_eq!(events, expected.map(|(frame, value)| (0, frame, value)));

    let mut song = Song::new();
    song.draw(0, 1, false, &[(0, 0.), (100, 1.)]);
    let events = run_on(&mut song.curves(), &grid, clock(0, None), [256, 512]);
    // A change of tempo alone does not send the values again.
    assert_eq!(events.len(), 12);
    for (_, frame, value) in events {
        let pulse = if frame < 250 {
            frame as f64 / 25.
        } else {
            10. + (frame - 250) as f64 / 50.
        };
        assert!((value - 10. * pulse).abs() < 1e-3, "{frame} {value}");
    }
}
