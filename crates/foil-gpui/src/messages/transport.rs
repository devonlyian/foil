use super::{Locale, Message, sentence};

use std::time::Duration;

use foil_project::time::{TICKS_PER_SECOND, TempoMap};

pub(crate) const PLAY: Message = Message::new("Play", "재생");
pub(crate) const PAUSE: Message = Message::new("Pause", "일시 정지");
pub(crate) const PLAY_AT_END: Message = Message::new(
    "Return to song start or seek before playing",
    "재생하기 전에 곡의 시작이나 다른 위치로 이동하세요",
);
pub(crate) const STOP: Message = Message::new("Stop", "정지");
pub(crate) const RETURN: Message = Message::new("Return", "처음으로");
pub(crate) const RETURN_TO_START: Message =
    Message::new("Return to song start", "곡 시작으로 이동");
pub(crate) const LOOP: Message = Message::new("Loop", "루프");
pub(crate) const LOOP_ON: Message = Message::new("Loop on", "루프 켜짐");
pub(crate) const LOOP_OFF: Message = Message::new("Loop off", "루프 꺼짐");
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
    "Import a WAV file or record a take to play.",
    "재생하려면 WAV 파일을 가져오거나 테이크를 녹음하세요.",
);
pub(crate) const AUDIO_UNAVAILABLE: Message =
    Message::new("Audio output unavailable", "오디오 출력을 사용할 수 없음");
pub(crate) const RECORD: Message = Message::new("Record", "녹음");
pub(crate) const RECORD_UNAVAILABLE: Message = Message::new(
    "Recording requires an audio engine",
    "녹음에는 오디오 엔진이 필요합니다",
);
pub(crate) const CLICK: Message = Message::new("Click", "메트로놈");
pub(crate) const CLICK_UNAVAILABLE: Message = Message::new(
    "The metronome requires an audio engine",
    "메트로놈에는 오디오 엔진이 필요합니다",
);
pub(crate) const MIDI_PLAYBACK_UNSUPPORTED: Message = Message::new(
    "MIDI playback is not supported in this version of Foil.",
    "이 버전의 Foil에서는 MIDI를 재생할 수 없습니다.",
);
pub(crate) const MIDI_EXPORT_UNSUPPORTED: Message = Message::new(
    "Projects containing MIDI cannot be exported as WAV in this version of Foil.",
    "이 버전의 Foil에서는 MIDI가 포함된 프로젝트를 WAV로 내보낼 수 없습니다.",
);
pub(crate) const TEMPO: Message = Message::new("Tempo (BPM)", "템포(BPM)");
pub(crate) const INVALID_TEMPO: Message = Message::new(
    "Enter a whole number from 1 to 65,535 BPM.",
    "1~65,535 BPM 사이의 정수를 입력하세요.",
);
pub(crate) const METER: Message = Message::new("4/4", "4/4");
pub(crate) const KEY: Message = Message::new("B♭ maj", "B♭ 장조");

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

pub(crate) fn loop_bounds(locale: Locale, tempo: TempoMap, start: f64, end: f64) -> String {
    let position = |beat: f64| {
        let steps = (beat * 4.).round() as usize;
        let base = bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1);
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

    use super::{Locale, loop_bounds};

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
