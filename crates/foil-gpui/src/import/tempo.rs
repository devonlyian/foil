//! File tempo guesses for audio that carries no tempo metadata.

use foil_project::time::{MIDI_PPQ, TempoMap, TempoRate};

/// A guess the user has to approve before it becomes the file tempo.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TempoCandidate {
    pub(crate) rate: TempoRate,
    /// Bar count the length was read as, or `None` when the file name states the tempo.
    pub(crate) bars: Option<u8>,
}

/// Guesses for a file placed at `pulse`, best first. A `120BPM` marker in the name wins,
/// otherwise the length is read as a whole number of bars, closest to the song tempo first.
pub(crate) fn tempo_candidates(
    file_name: &str,
    seconds: f64,
    map: &TempoMap,
    pulse: u64,
) -> Vec<TempoCandidate> {
    if let Some(rate) = named_tempo(file_name) {
        return vec![TempoCandidate { rate, bars: None }];
    }
    let meter = map.meter_at(pulse);
    let quarters = (u64::from(meter.numerator()) * meter.beat_pulses()) as f64 / MIDI_PPQ as f64;
    let song = map.bpm_at_pulse(pulse);
    let mut candidates: Vec<_> = [1_u8, 2, 4, 8, 16, 32, 64]
        .into_iter()
        .filter_map(|bars| {
            let rate = TempoRate::from_bpm(f64::from(bars) * quarters * 60. / seconds).ok()?;
            Some(TempoCandidate {
                rate,
                bars: Some(bars),
            })
        })
        .collect();
    // Stable: a tie keeps the shorter bar count first.
    candidates.sort_by(|a, b| {
        (a.rate.bpm() - song)
            .abs()
            .total_cmp(&(b.rate.bpm() - song).abs())
    });
    candidates
}

/// A standalone `number[.decimal]BPM` in the file name, ignoring case.
fn named_tempo(file_name: &str) -> Option<TempoRate> {
    let name = file_name.to_ascii_lowercase();
    name.match_indices("bpm").find_map(|(at, marker)| {
        if name[at + marker.len()..].starts_with(char::is_alphanumeric) {
            return None;
        }
        let head = &name[..at];
        let before = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        // A dot ahead of the number is a separator, not a decimal point.
        let token = &head[before.len()..];
        if !token.starts_with('.') && before.ends_with(char::is_alphanumeric) {
            return None;
        }
        let number = token.trim_start_matches('.');
        if !number.starts_with(|c: char| c.is_ascii_digit()) || number.ends_with('.') {
            return None;
        }
        TempoRate::from_bpm(number.parse().ok()?).ok()
    })
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::tempo_candidates;

    fn guesses(name: &str, seconds: f64) -> Vec<(f64, Option<u8>)> {
        tempo_candidates(name, seconds, &TempoMap::audio(), 0)
            .into_iter()
            .map(|candidate| (candidate.rate.bpm(), candidate.bars))
            .collect()
    }

    #[test]
    fn tempo_map_file_name_tempo_must_stand_alone() {
        assert_eq!(guesses("Loop_92.5bpm.wav", 2.), [(92.5, None)]);
        assert_eq!(guesses("take.128BPM.wav", 2.), [(128., None)]);
        for name in ["Loop120BPM.wav", "Loop_120BPMix.wav", "BPM.wav"] {
            assert!(guesses(name, 2.).iter().all(|(_, bars)| bars.is_some()));
        }
    }

    #[test]
    fn tempo_map_length_guesses_start_nearest_the_song_tempo() {
        // Four 4/4 bars in eight seconds is 120 BPM, the tempo of a new audio song.
        assert_eq!(guesses("Bed.wav", 8.)[0], (120., Some(4)));
        // 80 and 160 BPM are equally far from 120: the shorter reading comes first.
        assert_eq!(
            guesses("Bed.wav", 3.)[..2],
            [(80., Some(1)), (160., Some(2))]
        );
    }
}
