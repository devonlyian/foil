use super::{Locale, Message, sentence};

use std::time::Duration;

use foil_project::time::{MIDI_PPQ, TICKS_PER_SECOND, TempoMap};

pub(crate) const PLAY: Message = Message::new("Play", "재생");
pub(crate) const PAUSE: Message = Message::new("Pause", "일시 정지");
pub(crate) const PLAY_AT_END: Message = Message::new(
    "Return to song start or seek before playing",
    "재생하기 전에 곡의 시작이나 다른 위치로 이동하세요",
);
pub(crate) const STOP: Message = Message::new("Stop", "정지");
pub(crate) const FOLLOW: Message = Message::new("Follow playhead", "재생 커서 따라가기");
pub(crate) const RETURN_TO_START: Message =
    Message::new("Return to song start", "곡 시작으로 이동");
pub(crate) const LOOP: Message = Message::new("Loop", "루프");
pub(crate) const LOOP_START: Message = Message::new("Loop start", "루프 시작");
pub(crate) const LOOP_END: Message = Message::new("Loop end", "루프 끝");
pub(crate) const LOOP_RANGE: Message = Message::new("Loop bars 5–8", "5–8마디 반복");
pub(crate) const LOOP_WHOLE: Message = Message::new("Loop whole song", "곡 전체 반복");
pub(crate) const SET_LOOP_START: Message = Message::new("Set loop start", "루프 시작 설정");
pub(crate) const SET_LOOP_END: Message = Message::new("Set loop end", "루프 끝 설정");
pub(crate) const LOOP_MINIMUM: Message = Message::new(
    "Choose at least one beat, or loop the whole song.",
    "한 박 이상 선택하거나 곡 전체를 반복하세요.",
);
pub(crate) const LOOP_MARKER: Message = Message::new("Loop range", "루프 범위");
pub(crate) const LOOP_DRAG: Message = Message::new(
    "Drag to set a range. Use the View menu to set a boundary at the cursor.",
    "핸들을 드래그해 루프 범위를 변경하세요.",
);
pub(crate) const EMPTY_PLAY: Message = Message::new(
    "Add a clip to play the project.",
    "프로젝트를 재생하려면 클립을 추가하세요.",
);
pub(crate) const AUDIO_UNAVAILABLE: Message =
    Message::new("Audio output unavailable", "오디오 출력을 사용할 수 없음");
pub(crate) const RECORD: Message = Message::new("Record", "녹음");
pub(crate) const RECORD_UNAVAILABLE: Message = Message::new(
    "Recording requires an audio engine",
    "녹음에는 오디오 엔진이 필요합니다",
);
pub(crate) const CLICK: Message = Message::new("Click", "메트로놈");
pub(crate) const ARRANGEMENT_MONITORING: Message = Message::new(
    "Turn off input monitoring before changing audio track slots.",
    "오디오 트랙 위치를 바꾸려면 먼저 입력 모니터링을 끄세요.",
);
pub(crate) const TEMPO: Message = Message::new("Tempo (BPM)", "템포(BPM)");
pub(crate) const TEMPO_CAPTION: Message = Message::new("Tempo", "템포");
pub(crate) const INVALID_TEMPO: Message = Message::new(
    "Enter a whole number from 1 to 65,535 BPM.",
    "1~65,535 BPM 사이의 정수를 입력하세요.",
);
pub(crate) const METER: Message = Message::new("Meter", "박자");

pub(crate) fn musical_position(tempo: TempoMap, beat: f64) -> Option<String> {
    let time = tempo.time_at(beat).ok()?;
    let pulse = tempo.pulse_at(time).ok()?;
    let pulses_per_step = MIDI_PPQ / 4;
    let beats_per_bar = u64::from(TempoMap::BEATS_PER_BAR);
    let whole_beats = pulse / MIDI_PPQ;
    Some(format!(
        "{:05}.{:02}.{:02}.{:02}",
        whole_beats / beats_per_bar + 1,
        whole_beats % beats_per_bar + 1,
        pulse % MIDI_PPQ / pulses_per_step + 1,
        pulse % pulses_per_step,
    ))
}

pub(crate) fn bar_position(bar: usize, beat: usize, subdivision: usize) -> String {
    format!("{bar:03}.{beat:02}.{subdivision:02}")
}

pub(crate) fn subgrid_time(tempo: TempoMap, beat: f64) -> Option<String> {
    let time = tempo.time_at(beat).ok()?;
    let snapped = tempo.time_at((beat * 4.).round() / 4.);
    (snapped != Ok(time)).then(|| {
        elapsed_time(Duration::from_millis(
            time.ticks() / (TICKS_PER_SECOND / 1000),
        ))
    })
}

pub(crate) fn loop_position(beat: f64) -> String {
    let steps = (beat * 4.).round() as usize;
    bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1)
}

pub(crate) fn loop_bounds(locale: Locale, tempo: TempoMap, start: f64, end: f64) -> String {
    let position = |beat: f64| {
        let base = loop_position(beat);
        if let Some(time) = subgrid_time(tempo, beat) {
            format!("{base} ({time})")
        } else {
            base
        }
    };
    sentence!(
        locale,
        "Loop {} – {}",
        "루프 {} – {}",
        position(start),
        position(end)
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

pub(crate) fn edit_tempo(locale: Locale, bpm: u16) -> String {
    sentence!(locale, "Edit tempo · {bpm} BPM", "템포 편집 · {bpm} BPM")
}

#[cfg(test)]
mod tests {
    use foil_project::time::TempoMap;

    use super::{Locale, loop_bounds, musical_position};

    #[test]
    fn musical_position_preserves_pulses_at_subdivision_and_bar_boundaries() {
        let tempo = TempoMap::demo();
        let beat = tempo.beat_at(tempo.time_at(2.).unwrap());
        assert_eq!(
            musical_position(tempo, beat).as_deref(),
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
            assert_eq!(musical_position(tempo, beat).as_deref(), Some(expected));
        }
    }

    #[test]
    fn invalid_musical_positions_are_unavailable() {
        let tempo = TempoMap::audio();
        for beat in [-1., f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(musical_position(tempo, beat), None);
        }
    }

    #[test]
    fn unsnapped_loop_names_each_free_boundary_without_changing_grid_labels() {
        let tempo = TempoMap::audio();
        assert_eq!(
            loop_bounds(Locale::En, tempo, 1., 3.),
            "Loop 001.02.01 – 001.04.01"
        );
        assert_eq!(
            loop_bounds(Locale::En, tempo, 1.125, 3.),
            "Loop 001.02.02 (00:00.562) – 001.04.01"
        );
    }
}
