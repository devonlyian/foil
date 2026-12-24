use super::*;
use std::f64::consts::TAU;

const RATE: u32 = 48_000;
/// Peak of the test tones, 12 dB above the threshold used with it.
const AMPLITUDE: f32 = 0.25;

fn band(shape: Shape, frequency: f64, placement: Placement) -> Band {
    Band {
        shape,
        frequency,
        gain_db: 0.0,
        q: 1.0,
        sections: 1,
        placement,
    }
}

fn dynamics(range_db: f32) -> Dynamics {
    Dynamics {
        range_db,
        threshold_db: 20.0 * AMPLITUDE.log10() - 12.0,
        ..Dynamics::default()
    }
}

/// One second of a tone, equal in both channels up to the sign of the right one.
fn tone(hz: f64, right: f32) -> Vec<[f32; 2]> {
    (0..RATE)
        .map(|frame| {
            let x = AMPLITUDE * (TAU * hz * f64::from(frame) / f64::from(RATE)).sin() as f32;
            [x, right * x]
        })
        .collect()
}

fn dynamic(band: Band, dynamics: Dynamics) -> DynamicEqualizer {
    let mut equalizer = DynamicEqualizer::new(RATE);
    equalizer.set_band(0, Some(band), dynamics);
    equalizer
}

/// The band's movement after it has heard `input`.
fn movement(band: Band, mut input: Vec<[f32; 2]>) -> f32 {
    let mut equalizer = dynamic(band, dynamics(-12.0));
    equalizer.process(&mut input);
    equalizer.movements()[0]
}

#[test]
fn twelve_db_over_the_threshold_moves_the_gain_by_six_db() {
    for (range_db, expected) in [(-12.0, -6.0), (12.0, 6.0), (-3.0, -3.0)] {
        let bell = band(Shape::Bell, 1000.0, Placement::Stereo);
        let mut equalizer = dynamic(bell, dynamics(range_db));
        let mut audio = tone(1000.0, 1.0);
        equalizer.process(&mut audio);
        let peak = audio[audio.len() - 4800..]
            .iter()
            .fold(0.0f32, |peak, frame| peak.max(frame[0].abs()));
        let gain_db = 20.0 * (peak / AMPLITUDE).log10();
        assert!((gain_db - expected).abs() <= 0.1, "{gain_db} dB");
        assert!((equalizer.movements()[0] - expected).abs() <= 0.1);
    }
}

#[test]
fn below_the_threshold_the_band_is_static() {
    let bell = Band {
        gain_db: 6.0,
        ..band(Shape::Bell, 1000.0, Placement::Stereo)
    };
    let quiet = Dynamics {
        threshold_db: 0.0,
        ..dynamics(-12.0)
    };
    let mut moving = tone(1000.0, 1.0);
    let mut fixed = moving.clone();
    dynamic(bell, quiet).process(&mut moving);
    let mut equalizer = Equalizer::new(RATE);
    equalizer.set_band(0, Some(bell));
    equalizer.process(&mut fixed);
    assert!(moving == fixed);
}

#[test]
fn detectors_ignore_what_their_band_does_not_change() {
    let stereo = |shape, frequency| band(shape, frequency, Placement::Stereo);
    let narrow = Band {
        q: 4.0,
        ..stereo(Shape::Bell, 4000.0)
    };
    assert_eq!(movement(narrow, tone(100.0, 1.0)), 0.0);
    assert_eq!(
        movement(stereo(Shape::LowShelf, 200.0), tone(8000.0, 1.0)),
        0.0
    );
    assert_eq!(
        movement(stereo(Shape::HighShelf, 4000.0), tone(100.0, 1.0)),
        0.0
    );
    assert!(movement(stereo(Shape::LowShelf, 200.0), tone(50.0, 1.0)) < -5.5);
    assert!(movement(stereo(Shape::HighShelf, 2000.0), tone(6000.0, 1.0)) < -5.5);
}

#[test]
fn detectors_listen_only_at_their_placement() {
    let bell = |placement| band(Shape::Bell, 1000.0, placement);
    // Equal channels have no side; opposite channels have no mid.
    assert_eq!(movement(bell(Placement::Side), tone(1000.0, 1.0)), 0.0);
    assert_eq!(movement(bell(Placement::Mid), tone(1000.0, -1.0)), 0.0);
    assert_eq!(movement(bell(Placement::Right), tone(1000.0, 0.0)), 0.0);
    for (placement, right) in [
        (Placement::Mid, 1.0),
        (Placement::Side, -1.0),
        (Placement::Left, 0.0),
    ] {
        let moved = movement(bell(placement), tone(1000.0, right));
        assert!((moved + 6.0).abs() <= 0.1, "{placement:?}: {moved} dB");
    }
}

#[test]
fn detectors_follow_a_separate_signal_when_given_one() {
    let bell = band(Shape::Bell, 1000.0, Placement::Stereo);
    let loud = tone(1000.0, 1.0);
    let silent = vec![[0.0; 2]; loud.len()];

    let mut equalizer = dynamic(bell, dynamics(-12.0));
    let mut block = silent.clone();
    for (block, detector) in block.chunks_mut(33).zip(loud.chunks(33)) {
        equalizer.process_with_detector(block, detector);
    }
    assert!((equalizer.movements()[0] + 6.0).abs() <= 0.1);
    assert!(block == silent);

    let mut equalizer = dynamic(bell, dynamics(-12.0));
    let mut block = loud.clone();
    equalizer.process_with_detector(&mut block, &silent);
    assert_eq!(equalizer.movements()[0], 0.0);
    assert!(
        block
            .iter()
            .zip(&loud)
            .all(|(a, b)| (a[0] - b[0]).abs() <= 1e-6)
    );
}

#[test]
fn output_does_not_depend_on_the_block_size() {
    let mut input = tone(1000.0, -0.5);
    input.truncate(4096);
    input[1024..2048].fill([0.0; 2]);
    let process = |size: usize| {
        let mut equalizer = DynamicEqualizer::new(RATE);
        for (index, placement) in [Placement::Stereo, Placement::Mid, Placement::Side]
            .into_iter()
            .enumerate()
        {
            let bell = band(Shape::Bell, 1000.0, placement);
            equalizer.set_band(index, Some(bell), dynamics(-12.0));
        }
        let mut output = input.clone();
        for block in output.chunks_mut(size) {
            equalizer.process(block);
        }
        output
    };
    let whole = process(input.len());
    for size in [1, 7, 33, 256] {
        assert!(process(size) == whole, "block size {size}");
    }
}

#[test]
fn removing_the_range_or_resetting_returns_to_the_static_band() {
    let bell = band(Shape::Bell, 1000.0, Placement::Stereo);
    let input = tone(1000.0, 1.0);
    let mut equalizer = dynamic(bell, dynamics(-12.0));
    let mut first = input.clone();
    equalizer.process(&mut first);

    equalizer.reset();
    assert_eq!(equalizer.movements()[0], 0.0);
    let mut again = input.clone();
    equalizer.process(&mut again);
    assert!(again == first);

    equalizer.set_band(0, Some(bell), dynamics(0.0));
    equalizer.reset();
    assert_eq!(equalizer.movements()[0], 0.0);
    let mut flat = input.clone();
    equalizer.process(&mut flat);
    assert!(
        flat.iter()
            .zip(&input)
            .all(|(a, b)| (a[0] - b[0]).abs() <= 1e-6)
    );
}
