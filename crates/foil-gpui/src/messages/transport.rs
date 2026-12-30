use super::{Locale, Message, catalog, sentence};

use std::time::Duration;

use foil_project::time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap};

catalog! { "transport":
    pub(crate) const PLAY = "Play", "재생";
    pub(crate) const PAUSE = "Pause", "일시 정지";
    pub(crate) const PLAY_AT_END =
        "Return to song start or seek before playing",
        "재생하기 전에 곡의 시작이나 다른 위치로 이동하세요";
    pub(crate) const STOP = "Stop", "정지";
    pub(crate) const FOLLOW = "Follow playhead", "재생 커서 따라가기";
    pub(crate) const RETURN_TO_START = "Return to song start", "곡 시작으로 이동";
    pub(crate) const LOOP = "Loop", "루프";
    pub(crate) const LOOP_START = "Loop start", "루프 시작";
    pub(crate) const LOOP_END = "Loop end", "루프 끝";
    pub(crate) const LOOP_RANGE = "Loop bars 5–8", "5–8마디 반복";
    pub(crate) const LOOP_WHOLE = "Loop whole song", "곡 전체 반복";
    pub(crate) const SET_LOOP_START = "Set loop start", "루프 시작 설정";
    pub(crate) const SET_LOOP_END = "Set loop end", "루프 끝 설정";
    pub(crate) const LOOP_MINIMUM =
        "Choose at least one beat, or loop the whole song.",
        "한 박 이상 선택하거나 곡 전체를 반복하세요.";
    pub(crate) const LOOP_DISABLED =
        "Loop is off because the range no longer fits the song timing. Adjust the range or loop the whole song.",
        "곡의 템포 정보에 루프 범위가 맞지 않아 루프를 껐습니다. 범위를 조정하거나 곡 전체를 반복하세요.";
    pub(crate) const LOOP_MARKER = "Loop range", "루프 범위";
    pub(crate) const LOOP_DRAG =
        "Drag to set a range. Use the View menu to set a boundary at the cursor.",
        "핸들을 드래그해 루프 범위를 변경하세요.";
    pub(crate) const EMPTY_PLAY = "Add a clip to play the project.", "프로젝트를 재생하려면 클립을 추가하세요.";
    pub(crate) const AUDIO_UNAVAILABLE = "Audio output unavailable", "오디오 출력을 사용할 수 없음";
    pub(crate) const CLICK = "Click", "메트로놈";
    pub(crate) const ARRANGEMENT_MONITORING =
        "Turn off input monitoring before changing audio track slots.",
        "오디오 트랙 위치를 바꾸려면 먼저 입력 모니터링을 끄세요.";
    pub(crate) const TEMPO = "Tempo (BPM)", "템포(BPM)";
    pub(crate) const TEMPO_CAPTION = "Tempo", "템포";
    pub(crate) const TAP_TEMPO = "Tap tempo", "탭 템포";
    pub(crate) const APPLY_TEMPO = "Apply", "적용";
    pub(crate) const INVALID_TEMPO =
        "Enter 1 to 65,535 BPM with up to three decimals.",
        "1~65,535 BPM을 소수 셋째 자리까지 입력하세요.";
    pub(crate) const METER = "Meter", "박자";
    pub(crate) const LOOP_BOUNDS = "Loop {start} – {end}", "루프 {start} – {end}";
    pub(crate) const EDIT_TEMPO = "Edit tempo · {bpm} BPM", "템포 편집 · {bpm} BPM";
    pub(crate) const EDIT_TEMPO_FROM_BAR =
        "Edit tempo · {bpm} BPM from bar {bar}",
        "템포 편집 · {bar}마디부터 {bpm} BPM";
    pub(crate) const TEMPO_BAR_CAPTION = "Tempo · bar {bar}", "템포 · {bar}마디";
    pub(crate) const EDIT_METER = "Edit time signature · {meter}", "박자 편집 · {meter}";
}

pub(crate) const RECORD: Message = Message::new("Record", "녹음");
pub(crate) const RECORD_UNAVAILABLE: Message = Message::new(
    "Recording requires an audio engine",
    "녹음에는 오디오 엔진이 필요합니다",
);

pub(crate) fn musical_position(tempo: &TempoMap, beat: f64) -> Option<String> {
    let time = tempo.time_at(beat).ok()?;
    let pulse = tempo.pulse_at(time).ok()?;
    let position = tempo.position(pulse);
    // Every denominator beat divides into four whole-pulse steps.
    let pulses_per_step = tempo.meter_at(pulse).beat_pulses() / 4;
    let offset = u64::from(position.offset());
    Some(format!(
        "{:05}.{:02}.{:02}.{:02}",
        position.bar(),
        position.beat(),
        offset / pulses_per_step + 1,
        offset % pulses_per_step,
    ))
}

/// The pulse of the nearest quarter of a denominator beat.
pub(super) fn step_pulse(tempo: &TempoMap, beat: f64) -> u64 {
    // Round once: rounding to a pulse first would lift 119.6 of a 240 step to its midpoint.
    let exact = beat * MIDI_PPQ as f64;
    let pulse = exact as u64;
    let step = tempo.meter_at(pulse).beat_pulses() / 4;
    let rest = u64::from(tempo.position(pulse).offset()) % step;
    if (rest as f64 + exact.fract()) * 2. < step as f64 {
        pulse - rest
    } else {
        pulse.saturating_add(step - rest)
    }
}

pub(crate) fn bar_position(bar: usize, beat: usize, subdivision: usize) -> String {
    format!("{bar:03}.{beat:02}.{subdivision:02}")
}

pub(crate) fn subgrid_time(tempo: &TempoMap, beat: f64) -> Option<String> {
    let time = tempo.time_at(beat).ok()?;
    let snapped = tempo.time_at_pulse(step_pulse(tempo, beat));
    (snapped != Ok(time)).then(|| {
        elapsed_time(Duration::from_millis(
            time.ticks() / (TICKS_PER_SECOND / 1000),
        ))
    })
}

pub(crate) fn loop_position(tempo: &TempoMap, beat: f64) -> String {
    let pulse = step_pulse(tempo, beat);
    let position = tempo.position(pulse);
    let step = tempo.meter_at(pulse).beat_pulses() / 4;
    bar_position(
        position.bar() as usize,
        usize::from(position.beat()),
        usize::from(position.offset()) / step as usize + 1,
    )
}

pub(crate) fn loop_bounds(locale: Locale, tempo: &TempoMap, start: f64, end: f64) -> String {
    let position = |beat: f64| {
        let base = loop_position(tempo, beat);
        if let Some(time) = subgrid_time(tempo, beat) {
            format!("{base} ({time})")
        } else {
            base
        }
    };
    sentence!(
        locale,
        LOOP_BOUNDS,
        start = position(start),
        end = position(end)
    )
}

pub(crate) fn elapsed_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds >= 3600 {
        return format!(
            "{:02}:{:02}:{:02}.{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            elapsed.subsec_millis()
        );
    }
    format!(
        "{:02}:{:02}.{:03}",
        seconds / 60,
        seconds % 60,
        elapsed.subsec_millis(),
    )
}

/// Two decimals, or three when the third carries a value.
pub(crate) fn tempo_value(bpm: f64) -> String {
    if (bpm * 1000.).round() % 10. == 0. {
        format!("{bpm:.2}")
    } else {
        format!("{bpm:.3}")
    }
}

/// Names a tempo point; `bar` is given when the song has more than one.
pub(crate) fn edit_tempo(locale: Locale, bpm: f64, bar: Option<u64>) -> String {
    let bpm = if bpm.fract() == 0. {
        format!("{bpm:.0}")
    } else {
        tempo_value(bpm)
    };
    match bar {
        Some(bar) => sentence!(locale, EDIT_TEMPO_FROM_BAR, bpm, bar),
        None => sentence!(locale, EDIT_TEMPO, bpm),
    }
}

pub(crate) fn tempo_bar_caption(locale: Locale, bar: u64) -> String {
    sentence!(locale, TEMPO_BAR_CAPTION, bar)
}

pub(crate) fn edit_meter(locale: Locale, meter: &str) -> String {
    sentence!(locale, EDIT_METER, meter)
}

#[cfg(test)]
mod tests {
    use foil_project::time::{MeterChange, TempoMap, TempoPoint, TempoRate, Transition};

    use super::{Locale, loop_bounds, loop_position, musical_position};

    #[test]
    fn musical_position_preserves_pulses_at_subdivision_and_bar_boundaries() {
        let tempo = TempoMap::demo();
        let beat = tempo.beat_at(tempo.time_at(2.).unwrap());
        assert_eq!(
            musical_position(&tempo, beat).as_deref(),
            Some("00001.03.01.00")
        );
        for (pulse, expected) in [
            (0, "00001.01.01.00"),
            (239, "00001.01.01.239"),
            (240, "00001.01.02.00"),
            (959, "00001.01.04.239"),
            (960, "00001.02.01.00"),
            (3839, "00001.04.04.239"),
            (3840, "00002.01.01.00"),
            (384_000_000, "100001.01.01.00"),
        ] {
            let beat = tempo.beat_at(tempo.time_at_pulse(pulse).unwrap());
            assert_eq!(musical_position(&tempo, beat).as_deref(), Some(expected));
        }
    }

    #[test]
    fn tempo_map_positions_count_denominator_beats_across_meter_changes() {
        let rate = TempoRate::from_bpm(120.).unwrap();
        let tempo = TempoMap::new(
            vec![TempoPoint::new(0, rate, Transition::Hold)],
            vec![
                MeterChange::new(1, 4, 4).unwrap(),
                MeterChange::new(3, 6, 8).unwrap(),
            ],
        )
        .unwrap();
        for (pulse, position, range) in [
            (7_680, "00003.01.01.00", "003.01.01"),
            (8_160, "00003.02.01.00", "003.02.01"),
            (8_280, "00003.02.02.00", "003.02.02"),
            (10_560, "00004.01.01.00", "004.01.01"),
        ] {
            let beat = pulse as f64 / 960.;
            assert_eq!(musical_position(&tempo, beat).as_deref(), Some(position));
            assert_eq!(loop_position(&tempo, beat), range);
        }
    }

    #[test]
    fn tempo_map_review_free_positions_round_once_to_the_nearest_step() {
        let tempo = TempoMap::audio();
        for (pulses, label) in [
            (119.6, "001.01.01"),
            (120., "001.01.02"),
            (3_839.6, "002.01.01"),
        ] {
            assert_eq!(loop_position(&tempo, pulses / 960.), label);
        }
    }

    #[test]
    fn invalid_musical_positions_are_unavailable() {
        let tempo = TempoMap::audio();
        for beat in [-1., f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(musical_position(&tempo, beat), None);
        }
    }

    #[test]
    fn unsnapped_loop_names_each_free_boundary_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(
            loop_bounds(Locale::En, &tempo, 1., 3.),
            "Loop 001.02.01 – 001.04.01"
        );
        assert_eq!(
            loop_bounds(Locale::En, &tempo, 1.125, 3.),
            "Loop 001.02.02 (00:00.562) – 001.04.01"
        );
    }
}
