use foil_audio::AuditionError;
use foil_project::{
    review::music::{
        CcProperty, ChangeSide, ChannelProperty, ClipProperty, ClipSource, MusicChangeKey,
        MusicChangeKind, MusicValue, NoteProperty, TakeProperty,
    },
    session::{Param, TakeKind, automation::Interpolation},
    time::{TempoMap, Time},
};
use std::ops::Range;

use crate::messages::{self, Locale, Message, Notice, sentence};

pub(super) const COMPARE: Message = Message::new("Compare", "비교");
pub(super) const CHECKPOINT: Message = Message::new("Compare checkpoint", "체크포인트 비교");
pub(super) const TRACK: Message = Message::new("Track", "트랙");
pub(super) const LISTEN: Message = Message::new("Listen", "듣기");
pub(super) const CONTEXT: Message = Message::new("Context", "전체 믹스");
pub(super) const LOOP_HINT: Message = Message::new(
    "Stop listening to change the audition loop.",
    "청취를 멈춘 뒤 반복 여부를 바꿀 수 있습니다.",
);
pub(super) const SOLO: Message = Message::new("Solo track", "트랙만 듣기");
pub(super) const HISTORY_CHECKS: Message = Message::new(
    "Checks show changes on the music. B plays the current working mix.",
    "선택한 변경을 악보에 표시합니다. B는 현재 작업본 믹스를 재생합니다.",
);
pub(super) const SELECT_SOLO: Message = Message::new(
    "Select a track to listen to it alone.",
    "따로 들을 트랙을 선택하세요.",
);
pub(super) const ABSENT: Message = Message::new("Track not present · silent", "트랙 없음 · 무음");
pub(super) const SILENT: Message = Message::new("Silent in this range", "이 구간은 무음");
pub(super) const EMPTY_CHANGES: Message = Message::new("No music changes", "음악 변경 없음");
pub(super) const LOADING_ROWS: Message = Message::new("Comparing versions…", "버전 비교 중…");
pub(super) const ORIGINAL: Message = Message::new("Original", "원래 측정값");
pub(super) const ADJUSTED: Message = Message::new("Listening", "청취 보정값");
pub(super) const MATCHED: Message = Message::new("Loudness matched", "라우드니스 매칭됨");
pub(super) const UNMATCHED: Message = Message::new("Loudness not matched", "라우드니스 매칭 안 됨");
pub(super) const CANCELLED: Message =
    Message::new("Comparison render canceled", "비교 렌더링 취소됨");
pub(super) const PLAY_FAILED: Message = Message::new(
    "Couldn’t play the comparison. Check the output and try Listen again.",
    "비교를 재생할 수 없습니다. 출력을 확인하고 다시 듣기를 누르세요.",
);
pub(super) const RENDER_FAILED: Message = Message::new(
    "Couldn’t render the comparison. Check its sources and retry.",
    "비교를 렌더링할 수 없습니다. 소스를 확인하고 다시 시도하세요.",
);
pub(super) const EMPTY: Message = Message::new(
    "Neither version contains playable material in this range.",
    "두 버전 모두 이 구간에 재생할 자료가 없습니다.",
);
pub(super) const EMPTY_RANGE: Message = Message::new(
    "This range is too short to compare. Select a longer range.",
    "비교하기에 구간이 너무 짧습니다. 더 긴 구간을 선택하세요.",
);
pub(super) const RECORDING: Message = Message::new(
    "Finish recording before listening.",
    "녹음이 끝난 뒤 들을 수 있습니다.",
);
pub(super) const LOCATE_RECORDING: Message = Message::new(
    "Finish recording before locating a change.",
    "녹음이 끝난 뒤 변경 위치를 볼 수 있습니다.",
);
pub(super) const MONITORING: Message = Message::new(
    "Turn off input monitoring before listening.",
    "입력 모니터링을 끈 뒤 들을 수 있습니다.",
);
pub(super) const MIDI: Message = Message::new(
    "Turn off live MIDI input before listening.",
    "실시간 MIDI 입력을 끈 뒤 들을 수 있습니다.",
);
pub(super) const OUTPUT: Message = Message::new(
    "Finish changing the output before listening.",
    "출력 설정을 마친 뒤 들을 수 있습니다.",
);
pub(super) const PANIC: Message = Message::new(
    "Resume output before listening.",
    "출력을 재개한 뒤 들을 수 있습니다.",
);
pub(super) const ANALYSIS_ONLY: Message = Message::new(
    "48 kHz analysis only. Select an available output to listen.",
    "48 kHz 분석 전용입니다. 청취하려면 사용 가능한 출력을 선택하세요.",
);
pub(super) const BUFFERING: Message = Message::new("Preparing output…", "출력 준비 중…");
pub(super) const ENDED: Message = Message::new("Listening complete", "청취 완료");
pub(super) const HEARD_B: Message = Message::new("B played", "B 재생됨");

pub(super) fn render_error(error: AuditionError) -> Notice {
    match error {
        AuditionError::Empty => EMPTY.into(),
        AuditionError::EmptyRange => EMPTY_RANGE.into(),
        AuditionError::Cancelled => CANCELLED.into(),
        _ => Notice::detail(RENDER_FAILED, error.to_string()),
    }
}

pub(super) fn progress(locale: Locale, percent: u8) -> String {
    sentence!(
        locale,
        "Rendering comparison · {percent}%",
        "비교 렌더링 중 · {percent}%"
    )
}

pub(super) fn position(time: Time, tempo: &TempoMap) -> String {
    let steps = (tempo.beat_at(time) * 4.).round() as usize;
    messages::transport::bar_position(steps / 16 + 1, steps / 4 % 4 + 1, steps % 4 + 1)
}

pub(super) fn range(locale: Locale, range: &Range<Time>, tempo: &TempoMap) -> String {
    let start = position(range.start, tempo);
    let end = position(range.end, tempo);
    let [from, to] = [range.start.seconds(), range.end.seconds()];
    sentence!(
        locale,
        "{start}–{end}\n{from:.3}–{to:.3} s",
        "{start}–{end}\n{from:.3}–{to:.3}초"
    )
}

pub(super) fn listening(locale: Locale, offset_frames: u64, rate_hz: u32) -> String {
    let seconds = offset_frames as f64 / f64::from(rate_hz);
    sentence!(
        locale,
        "Listening · +{seconds:.2} s",
        "청취 중 · +{seconds:.2}초"
    )
}

pub(super) const fn sign(kind: MusicChangeKind) -> &'static str {
    match kind {
        MusicChangeKind::Added => "+",
        MusicChangeKind::Removed => "−",
        MusicChangeKind::Changed => "Δ",
    }
}

fn param(param: Param) -> Message {
    use messages::adjustment as a;
    match param {
        Param::Gain(_) => a::GAIN,
        Param::Send(..) => Message::new("Send level", "센드 레벨"),
        Param::SendPan(..) => Message::new("Send pan", "센드 팬"),
        Param::Pan(_) => a::PAN,
        Param::ClipGain(_) => a::CLIP_GAIN,
        Param::Velocity(_) => a::VELOCITY,
    }
}

pub(super) fn property(key: MusicChangeKey) -> Message {
    let name = Message::new("Name", "이름");
    let instrument = Message::new("Instrument", "악기");
    let position = Message::new("Position", "위치");
    let length = Message::new("Duration", "길이");
    let source = Message::new("Source", "소스");
    let channel = Message::new("MIDI channel", "MIDI 채널");
    match key {
        MusicChangeKey::Tempo => Message::new("Tempo", "템포"),
        MusicChangeKey::Channel(_, property) => match property {
            ChannelProperty::Presence => TRACK,
            ChannelProperty::Name => name,
            ChannelProperty::Instrument => instrument,
            ChannelProperty::Order => Message::new("Track order", "트랙 순서"),
            ChannelProperty::Inserts => messages::mixer::INSERTS,
            ChannelProperty::InsertOrder(_) => Message::new("Insert position", "인서트 위치"),
            ChannelProperty::InsertBypass(_) => messages::mixer::BYPASS,
            ChannelProperty::InsertState(_) => Message::new("Insert settings", "인서트 설정"),
            ChannelProperty::SendMode(_) => Message::new("Send mode", "센드 모드"),
            ChannelProperty::Value(value) => param(value),
            ChannelProperty::Automation(Param::Gain(_)) => {
                Message::new("Volume automation", "볼륨 자동화")
            }
            ChannelProperty::Automation(Param::Pan(_)) => {
                Message::new("Pan automation", "팬 자동화")
            }
            ChannelProperty::Automation(_) => Message::new("Automation", "자동화"),
            ChannelProperty::Mute => messages::timeline::MUTE,
            ChannelProperty::Solo => messages::timeline::SOLO,
        },
        MusicChangeKey::Clip(_, property) => match property {
            ClipProperty::Presence => Message::new("Clip", "클립"),
            ClipProperty::Name => name,
            ClipProperty::Position => position,
            ClipProperty::Source => source,
            ClipProperty::Value(value) => param(value),
            ClipProperty::FadeIn => messages::adjustment::FADE_IN,
            ClipProperty::FadeOut => messages::adjustment::FADE_OUT,
        },
        MusicChangeKey::Crossfade(..) => messages::adjustment::CROSSFADE,
        MusicChangeKey::Take(_, property) => match property {
            TakeProperty::Presence | TakeProperty::Kind => Message::new("Take", "테이크"),
            TakeProperty::Position => position,
            TakeProperty::Source => source,
            TakeProperty::Gain => messages::adjustment::GAIN,
        },
        MusicChangeKey::Note(_, property) => match property {
            NoteProperty::Presence => Message::new("Note", "음표"),
            NoteProperty::Position => position,
            NoteProperty::Duration => length,
            NoteProperty::Channel => channel,
            NoteProperty::Pitch => Message::new("Pitch", "음높이"),
            NoteProperty::Velocity => messages::editor::VELOCITY,
        },
        MusicChangeKey::Cc(_, property) => match property {
            CcProperty::Presence => Message::new("MIDI CC", "MIDI CC"),
            CcProperty::Position => position,
            CcProperty::Channel => channel,
            CcProperty::Controller => Message::new("CC number", "CC 번호"),
            CcProperty::Value => Message::new("CC value", "CC 값"),
        },
    }
}

fn source_label(source: ClipSource) -> String {
    match source {
        ClipSource::Midi => "MIDI".into(),
        ClipSource::Wav { source, .. } => {
            format!(
                "WAV · {:.3}s · {} Hz",
                source.start.seconds(),
                source.fingerprint.rate_hz
            )
        }
    }
}

fn take_label(locale: Locale, kind: TakeKind) -> &'static str {
    match kind {
        TakeKind::Original => Message::new("Original", "원본"),
        _ => Message::new("Recorded", "녹음"),
    }
    .in_locale(locale)
}

pub(super) fn value(
    key: MusicChangeKey,
    side: &ChangeSide,
    tempo: &TempoMap,
    locale: Locale,
) -> String {
    match &side.value {
        MusicValue::Tempo(tempo) => format!("{} BPM", tempo.bpm()),
        MusicValue::Channel { name, .. }
        | MusicValue::Clip { name, .. }
        | MusicValue::Name(name) => name.to_string(),
        MusicValue::Instrument {
            name,
            state_changed,
        } => {
            let change = if *state_changed {
                Message::new("Settings changed", "음색 변경")
            } else {
                Message::new("Instrument changed", "악기 교체")
            };
            format!(
                "{} · {}",
                name.as_deref().unwrap_or("—"),
                change.in_locale(locale)
            )
        }
        MusicValue::Order(order) => (order + 1).to_string(),
        MusicValue::Inserts(inserts) => inserts.join(", "),
        MusicValue::InsertOrder { name, index } => format!("{name} · {}", index + 1),
        MusicValue::InsertBypass { name, bypassed } => {
            format!(
                "{name} · {}",
                messages::mixer::device_status(locale, *bypassed)
            )
        }
        MusicValue::InsertState { name, updated } => {
            let state = if *updated {
                Message::new("Updated settings", "변경된 설정")
            } else {
                Message::new("Previous settings", "이전 설정")
            }
            .in_locale(locale);
            format!("{name} · {state}")
        }
        MusicValue::SendMode { target, mode } => {
            let enabled = if mode.enabled {
                messages::mixer::ON
            } else {
                messages::mixer::OFF
            }
            .in_locale(locale);
            let tap = if mode.pre_fader {
                Message::new("Pre-fader", "페이더 전")
            } else {
                Message::new("Post-fader", "페이더 후")
            }
            .in_locale(locale);
            let pan = if mode.pan_locked {
                Message::new("Pan locked", "팬 연동")
            } else {
                Message::new("Independent pan", "팬 개별 조정")
            }
            .in_locale(locale);
            format!("{target} · {enabled} · {tap} · {pan}")
        }
        MusicValue::Level(value) => match key {
            MusicChangeKey::Channel(
                _,
                ChannelProperty::Value(Param::Pan(_) | Param::SendPan(..)),
            ) => {
                format!("{value:+.0}")
            }
            MusicChangeKey::Channel(_, ChannelProperty::Value(param))
                if param.is_silent_send(*value) =>
            {
                "−∞ dB".into()
            }
            MusicChangeKey::Clip(_, ClipProperty::Value(Param::Velocity(_))) => {
                format!("{value:.0}%")
            }
            _ => messages::comparison::db(*value),
        },
        MusicValue::Automation {
            enabled,
            points,
            changed,
        } => {
            let read = if *enabled {
                Message::new("Read on", "읽기 켜짐")
            } else {
                Message::new("Read off", "읽기 꺼짐")
            }
            .in_locale(locale);
            let point_unit = if *points == 1 { "point" } else { "points" };
            if let Some(point) = changed {
                let pulse = point.pulse();
                let value = if matches!(
                    key,
                    MusicChangeKey::Channel(_, ChannelProperty::Automation(Param::Pan(_)))
                ) {
                    format!("{:+.0}", point.value())
                } else {
                    messages::comparison::db(point.value())
                };
                let shape = match point.interpolation() {
                    Interpolation::Linear => Message::new("Linear", "직선"),
                    Interpolation::Smooth => Message::new("Smooth", "부드럽게"),
                }
                .in_locale(locale);
                sentence!(
                    locale,
                    "{read} · {points} {point_unit} · Pulse {pulse}: {value} · {shape}",
                    "{read} · 점 {points}개 · {pulse}펄스: {value} · {shape}"
                )
            } else {
                sentence!(
                    locale,
                    "{read} · {points} {point_unit}",
                    "{read} · 점 {points}개"
                )
            }
        }
        MusicValue::Toggle(on) => if *on {
            Message::new("On", "켜짐")
        } else {
            Message::new("Off", "꺼짐")
        }
        .in_locale(locale)
        .into(),
        MusicValue::Position => side.range.as_ref().map_or_else(
            || "—".into(),
            |span| {
                format!(
                    "{}–{}",
                    position(span.time.start, tempo),
                    position(span.time.end, tempo)
                )
            },
        ),
        MusicValue::ClipSource(source) => source_label(*source),
        MusicValue::Fade(time) => format!("{:.2} ms", time.seconds() * 1000.),
        MusicValue::Crossfade(fade) => format!(
            "{:.2} ms",
            Time::from_ticks(fade.before_ticks + fade.after_ticks).seconds() * 1000.
        ),
        MusicValue::TakeKind(kind) => take_label(locale, *kind).into(),
        MusicValue::WavTake { kind, gain_db, .. } => format!(
            "{} · {}",
            take_label(locale, *kind),
            messages::comparison::db(*gain_db)
        ),
        MusicValue::WavSource(source) => source_label(ClipSource::Wav {
            source: *source,
            take: None,
        }),
        MusicValue::MidiTake(take) => take_label(locale, take.kind()).into(),
        MusicValue::Note { note, .. } => match key {
            MusicChangeKey::Note(_, NoteProperty::Duration) => format!(
                "{:.3} ♩",
                note.duration_pulses as f64 / foil_project::time::MIDI_PPQ as f64
            ),
            MusicChangeKey::Note(_, NoteProperty::Channel) => (note.channel + 1).to_string(),
            MusicChangeKey::Note(_, NoteProperty::Pitch) => {
                crate::editor::piano::pitch_name(note.pitch)
            }
            MusicChangeKey::Note(_, NoteProperty::Velocity) => note.velocity.to_string(),
            MusicChangeKey::Note(_, NoteProperty::Position) => side
                .range
                .as_ref()
                .map_or_else(|| "—".into(), |span| position(span.time.start, tempo)),
            _ => format!(
                "{} · v{}",
                crate::editor::piano::pitch_name(note.pitch),
                note.velocity
            ),
        },
        MusicValue::Cc { point, .. } => match key {
            MusicChangeKey::Cc(_, CcProperty::Position) => side
                .range
                .as_ref()
                .map_or_else(|| "—".into(), |span| position(span.time.start, tempo)),
            MusicChangeKey::Cc(_, CcProperty::Channel) => (point.channel + 1).to_string(),
            MusicChangeKey::Cc(_, CcProperty::Controller) => point.controller.to_string(),
            MusicChangeKey::Cc(_, CcProperty::Value) => point.value.to_string(),
            _ => format!("CC{} · {}", point.controller, point.value),
        },
    }
}
