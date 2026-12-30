//! The beat period of each stretch of a recording and the onsets that follow it.

use super::onsets::{HOPS_PER_SECOND, Hop, Onset};

/// 8 s windows every 2 s.
const WINDOW_HOPS: usize = 8 * HOPS_PER_SECOND as usize;
const STEP_HOPS: usize = 2 * HOPS_PER_SECOND as usize;
const SLOWEST_BPM: f64 = 40.0;
const FASTEST_BPM: f64 = 240.0;
/// Periods scoring this close to the best one count as equal.
const NEARLY_BEST: f64 = 0.95;
const SHORTEST_STEP: f64 = 0.6;
const LONGEST_STEP: f64 = 1.6;
const PERIOD_PENALTY: f64 = 4.0;
const CHANGE_PENALTY: f64 = 2.0;

#[derive(Debug, Clone, Copy)]
pub(super) struct Window {
    /// Hops the window covers.
    start: usize,
    end: usize,
    /// Beat period in frames.
    period: f64,
    pub correlation: f64,
}

/// A peak of the autocorrelation.
#[derive(Debug, Clone, Copy)]
struct Peak {
    /// In hops, between whole lags.
    lag: f64,
    score: f64,
}

/// The period of every window with a repeating pattern. `beat_frames` is the frames of one beat at
/// one quarter note per minute.
pub(super) fn periods(
    hops: &[Hop],
    hop_frames: u32,
    beat_frames: f64,
    reference_bpm: f64,
) -> Vec<Window> {
    // Hops of one beat at one quarter note per minute.
    let beat_hops = beat_frames / f64::from(hop_frames);
    let shortest = ((beat_hops / FASTEST_BPM).floor() as usize).max(2);
    let longest = (beat_hops / SLOWEST_BPM).ceil() as usize;

    // The root keeps an accent from outweighing the beats between two accents, and the smoothing
    // lets periods between whole lags match.
    let flux = |index: usize| {
        hops.get(index)
            .map_or(0.0, |hop| f64::from(hop.flux).sqrt())
    };
    let envelope: Vec<f64> = (0..hops.len())
        .map(|index| {
            let before = index.checked_sub(1).map_or(0.0, flux);
            (before + 2.0 * flux(index) + flux(index + 1)) / 4.0
        })
        .collect();

    let mut windows = Vec::new();
    let mut centered = Vec::new();
    let mut scores = Vec::new();
    let mut peaks = Vec::new();
    let mut start = 0;
    loop {
        let end = (start + WINDOW_HOPS).min(hops.len());
        // The last window keeps its full length by overlapping the one before it.
        let start_of_window = end.saturating_sub(WINDOW_HOPS);
        let values = &envelope[start_of_window..end];
        let mean = values.iter().sum::<f64>() / values.len().max(1) as f64;
        centered.clear();
        centered.extend(values.iter().map(|value| value - mean));

        // A period must repeat within the window.
        let longest = longest.min(centered.len() * 3 / 4);
        scores.clear();
        if shortest <= longest {
            scores.extend((shortest - 1..=longest + 1).map(|lag| correlation(&centered, lag)));
        }
        peaks.clear();
        for (lag, around) in (shortest..).zip(scores.windows(3)) {
            let [below, score, above] = [around[0], around[1], around[2]];
            if score > 0.0 && score > below && score >= above {
                let curve = below - 2.0 * score + above;
                let offset = if curve < 0.0 {
                    0.5 * (below - above) / curve
                } else {
                    0.0
                };
                peaks.push(Peak {
                    lag: lag as f64 + offset,
                    score,
                });
            }
        }
        if let Some(peak) = choose(&peaks, beat_hops, reference_bpm) {
            windows.push(Window {
                start: start_of_window,
                end,
                period: peak.lag * f64::from(hop_frames),
                correlation: peak.score,
            });
        }

        if end == hops.len() {
            return windows;
        }
        start += STEP_HOPS;
    }
}

fn correlation(values: &[f64], lag: usize) -> f64 {
    let Some(overlap) = values.len().checked_sub(lag) else {
        return 0.0;
    };
    let (mut product, mut early, mut late) = (0.0, 0.0, 0.0);
    for (&first, &second) in values[..overlap].iter().zip(&values[lag..]) {
        product += first * second;
        early += first * first;
        late += second * second;
    }
    let scale = (early * late).sqrt();
    if scale > 0.0 { product / scale } else { 0.0 }
}

/// The shortest nearly best period, or its double or half when that is nearly best too and closer
/// to the reference tempo. A tie goes to the slower one.
fn choose(peaks: &[Peak], beat_hops: f64, reference_bpm: f64) -> Option<Peak> {
    let best = peaks.iter().map(|peak| peak.score).fold(0.0, f64::max);
    let enough = best * NEARLY_BEST;
    let nearly = peaks.iter().filter(move |peak| peak.score >= enough);
    let shortest = *nearly.clone().next()?;
    let distance = |peak: &Peak| (beat_hops / peak.lag / reference_bpm).ln().abs();
    nearly
        .filter(|peak| {
            [0.5, 1.0, 2.0].into_iter().any(|factor| {
                let lag = shortest.lag * factor;
                (peak.lag - lag).abs() <= (lag * 0.04).max(2.0)
            })
        })
        .copied()
        // Peaks ascend by lag, so the later of two equally distant ones is the slower.
        .reduce(|chosen, peak| {
            if distance(&peak) <= distance(&chosen) + 1e-3 {
                peak
            } else {
                chosen
            }
        })
}

/// The chain of onsets, as indices, that best keeps the period of its surroundings.
pub(super) fn path(onsets: &[Onset], windows: &[Window]) -> Vec<usize> {
    // Strength relative to the strongest onset of the window around.
    let mut loudest = vec![0.0_f32; windows.len()];
    for (loudest, window) in loudest.iter_mut().zip(windows) {
        let first = onsets.partition_point(|onset| onset.hop < window.start);
        *loudest = onsets[first..]
            .iter()
            .take_while(|onset| onset.hop < window.end)
            .map(|onset| onset.strength)
            .fold(0.0, f32::max);
    }

    let mut scores: Vec<f64> = Vec::with_capacity(onsets.len());
    let mut previous: Vec<Option<usize>> = Vec::with_capacity(onsets.len());
    let mut nearest = 0;
    let mut best_end: Option<usize> = None;
    for (index, onset) in onsets.iter().enumerate() {
        // Twice the distance from the onset to a window's center, in hops.
        let distance =
            |window: &Window| (window.start + window.end).abs_diff(onset.hop.saturating_mul(2));
        while nearest + 1 < windows.len()
            && distance(&windows[nearest + 1]) < distance(&windows[nearest])
        {
            nearest += 1;
        }
        let period = windows[nearest].period;
        let strength = f64::from(onset.strength) / f64::from(loudest[nearest].max(onset.strength));

        let first = onsets.partition_point(|other| {
            (onset.frame.saturating_sub(other.frame)) as f64 > period * LONGEST_STEP
        });
        let mut link: Option<(usize, f64)> = None;
        for (before, other) in onsets.iter().enumerate().take(index).skip(first) {
            let step = (onset.frame - other.frame) as f64;
            if step < period * SHORTEST_STEP {
                break;
            }
            let mut score = scores[before] - PERIOD_PENALTY * (step / period).ln().powi(2);
            if let Some(earlier) = previous[before] {
                let last_step = (other.frame - onsets[earlier].frame) as f64;
                score -= CHANGE_PENALTY * (step / last_step).ln().powi(2);
            }
            if link.is_none_or(|(_, linked)| score > linked) {
                link = Some((before, score));
            }
        }
        // Starting a new chain beats a link that costs more than it brings.
        let link = link.filter(|&(_, score)| score > 0.0);
        scores.push(strength + link.map_or(0.0, |(_, score)| score));
        previous.push(link.map(|(before, _)| before));
        if best_end.is_none_or(|end| scores[index] > scores[end]) {
            best_end = Some(index);
        }
    }

    let mut path = Vec::new();
    let mut next = best_end;
    while let Some(index) = next {
        path.push(index);
        next = previous[index];
    }
    path.reverse();
    path
}
