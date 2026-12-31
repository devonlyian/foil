//! The one encoding of a scene's pitch settings in the atomic words of a `MixCell`.

use foil_project::session::live::{
    PitchRange, PitchScale, PitchSettings, ScaleKind, Vibrato, VibratoShape,
};

/// Fields of 16 bits each, four to a word.
pub(super) const PITCH_WORDS: usize = 7;

pub(super) fn encode(pitch: &PitchSettings) -> [u64; PITCH_WORDS] {
    // Exhaustive, so a new setting cannot be left out.
    let PitchSettings {
        enabled,
        scale,
        include,
        remove,
        bypass,
        range,
        tracking,
        reference_tenths_hz,
        retune_ms,
        amount,
        flex,
        humanize,
        preserve_formants,
        throat_percent,
        natural_vibrato,
        ignore_vibrato,
        vibrato,
    } = *pitch;
    let Vibrato {
        shape,
        rate_tenths_hz,
        delay_ms,
        onset_ms,
        variation,
        pitch_cents,
        amplitude_percent,
        formant_percent,
    } = vibrato;
    let (scale, root, kind) = match scale {
        PitchScale::FollowSong => (0, 0, 0),
        PitchScale::Manual { root, scale } => (
            1,
            root,
            match scale {
                ScaleKind::Major => 0,
                ScaleKind::NaturalMinor => 1,
                ScaleKind::HarmonicMinor => 2,
                ScaleKind::MelodicMinor => 3,
            },
        ),
        PitchScale::Chromatic => (2, 0, 0),
    };
    let range = match range {
        PitchRange::Auto => 0,
        PitchRange::Low => 1,
        PitchRange::Mid => 2,
        PitchRange::High => 3,
    };
    let shape = match shape {
        VibratoShape::Off => 0,
        VibratoShape::Sine => 1,
        VibratoShape::Saw => 2,
        VibratoShape::Square => 3,
    };
    let fields: [u16; PITCH_WORDS * 4] = [
        enabled.into(),
        scale,
        root.into(),
        kind,
        include,
        remove,
        bypass,
        range,
        tracking.into(),
        reference_tenths_hz,
        retune_ms,
        amount.into(),
        flex.into(),
        humanize.into(),
        preserve_formants.into(),
        throat_percent.into(),
        i16::from(natural_vibrato) as u16,
        ignore_vibrato.into(),
        shape,
        rate_tenths_hz,
        delay_ms,
        onset_ms,
        variation.into(),
        pitch_cents.into(),
        amplitude_percent.into(),
        formant_percent.into(),
        0,
        0,
    ];
    std::array::from_fn(|word| {
        (0..4).fold(0, |bits, lane| {
            bits | u64::from(fields[word * 4 + lane]) << (16 * lane)
        })
    })
}

/// None for a tag [`encode`] never writes.
pub(super) fn decode(words: [u64; PITCH_WORDS]) -> Option<PitchSettings> {
    let fields: [u16; PITCH_WORDS * 4] =
        std::array::from_fn(|index| (words[index / 4] >> (16 * (index % 4))) as u16);
    let [
        enabled,
        scale,
        root,
        kind,
        include,
        remove,
        bypass,
        range,
        tracking,
        reference_tenths_hz,
        retune_ms,
        amount,
        flex,
        humanize,
        preserve_formants,
        throat_percent,
        natural_vibrato,
        ignore_vibrato,
        shape,
        rate_tenths_hz,
        delay_ms,
        onset_ms,
        variation,
        pitch_cents,
        amplitude_percent,
        formant_percent,
        _,
        _,
    ] = fields;
    let scale = match scale {
        0 => PitchScale::FollowSong,
        1 => PitchScale::Manual {
            root: root as u8,
            scale: match kind {
                0 => ScaleKind::Major,
                1 => ScaleKind::NaturalMinor,
                2 => ScaleKind::HarmonicMinor,
                3 => ScaleKind::MelodicMinor,
                _ => return None,
            },
        },
        2 => PitchScale::Chromatic,
        _ => return None,
    };
    let range = match range {
        0 => PitchRange::Auto,
        1 => PitchRange::Low,
        2 => PitchRange::Mid,
        3 => PitchRange::High,
        _ => return None,
    };
    let shape = match shape {
        0 => VibratoShape::Off,
        1 => VibratoShape::Sine,
        2 => VibratoShape::Saw,
        3 => VibratoShape::Square,
        _ => return None,
    };
    Some(PitchSettings {
        enabled: enabled != 0,
        scale,
        include,
        remove,
        bypass,
        range,
        tracking: tracking as u8,
        reference_tenths_hz,
        retune_ms,
        amount: amount as u8,
        flex: flex as u8,
        humanize: humanize as u8,
        preserve_formants: preserve_formants != 0,
        throat_percent: throat_percent as u8,
        natural_vibrato: natural_vibrato as i16 as i8,
        ignore_vibrato: ignore_vibrato != 0,
        vibrato: Vibrato {
            shape,
            rate_tenths_hz,
            delay_ms,
            onset_ms,
            variation: variation as u8,
            pitch_cents: pitch_cents as u8,
            amplitude_percent: amplitude_percent as u8,
            formant_percent: formant_percent as u8,
        },
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    use super::super::{MixCell, valid_mix};
    use super::*;
    use crate::live::LiveMix;

    /// Every field differs from `PitchSettings::default()`.
    fn unusual() -> PitchSettings {
        PitchSettings {
            enabled: true,
            scale: PitchScale::Manual {
                root: 11,
                scale: ScaleKind::MelodicMinor,
            },
            include: 0x002,
            remove: 0x008,
            bypass: 0x800,
            range: PitchRange::High,
            tracking: 100,
            reference_tenths_hz: 4800,
            retune_ms: 400,
            amount: 1,
            flex: 99,
            humanize: 98,
            preserve_formants: false,
            throat_percent: 125,
            natural_vibrato: -100,
            ignore_vibrato: false,
            vibrato: Vibrato {
                shape: VibratoShape::Square,
                rate_tenths_hz: 120,
                delay_ms: 2000,
                onset_ms: 1999,
                variation: 97,
                pitch_cents: 96,
                amplitude_percent: 50,
                formant_percent: 20,
            },
        }
    }

    fn mix(generation: u64, pitch: PitchSettings) -> LiveMix {
        let level = -(generation as f32);
        LiveMix {
            generation,
            mic_db: level,
            mic_muted: generation % 2 == 0,
            backing_db: level,
            backing_muted: generation % 2 == 0,
            reverb_send_db: level,
            delay_send_db: level,
            bypass: generation as u8,
            fx: generation % 2 == 0,
            click: generation % 2 == 0,
            pitch,
        }
    }

    #[test]
    fn live_mix_cell_returns_the_pitch_settings_written() {
        let cell = MixCell::default();
        let mut seen = 0;
        for (generation, pitch) in [
            (1, unusual()),
            (2, PitchSettings::default()),
            (
                3,
                PitchSettings {
                    scale: PitchScale::Chromatic,
                    natural_vibrato: 100,
                    ..unusual()
                },
            ),
        ] {
            assert_eq!(pitch.validate(), Ok(()));
            cell.write(&mix(generation, pitch));
            assert_eq!(cell.read(&mut seen), Some(mix(generation, pitch)));
            assert_eq!(cell.read(&mut seen), None);
        }
    }

    #[test]
    fn live_mix_cell_never_mixes_the_levels_of_one_scene_with_the_pitch_of_another() {
        let scenes = [mix(1, unusual()), mix(2, PitchSettings::default())];
        let cell = MixCell::default();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for scene in scenes.iter().cycle().take(100_000) {
                    cell.write(scene);
                }
                done.store(true, Relaxed);
            });
            let mut seen = 0;
            while !done.load(Relaxed) {
                if let Some(read) = cell.read(&mut seen) {
                    assert!(scenes.contains(&read), "{read:?}");
                }
            }
        });
    }

    #[test]
    fn live_mix_with_pitch_settings_outside_their_range_is_refused() {
        assert!(valid_mix(&mix(1, unusual())));
        for pitch in [
            PitchSettings {
                retune_ms: 401,
                ..unusual()
            },
            PitchSettings {
                scale: PitchScale::Manual {
                    root: 12,
                    scale: ScaleKind::Major,
                },
                ..unusual()
            },
            PitchSettings {
                scale: PitchScale::Chromatic,
                include: 0,
                remove: 0xfff,
                bypass: 0,
                ..unusual()
            },
        ] {
            assert!(!valid_mix(&mix(1, pitch)), "{pitch:?}");
        }
    }
}
