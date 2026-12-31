//! The soundcheck in the device panel: it watches audio that is already running and reports
//! what went wrong. It never opens a device, starts the backing or makes a sound.
//!
//! Everything shown is derived from the latest status; a report only counts for the song
//! and devices in use now.

use foil_audio::live::PitchStatus;
use gpui_kit::component::progress::Progress;

use super::*;
use crate::messages;

pub(super) const TITLE: Message = Message::new("Soundcheck", "사운드체크");
const GUIDE: Message = Message::new(
    "Play the loudest part of the backing, looped if needed, and sing at show level. The check only listens: no test sound, no recording.",
    "반주에서 가장 큰 구간을 재생하고 공연 때처럼 노래하세요. 필요하면 구간 반복을 켜세요. 시험음이나 녹음 없이 확인합니다.",
);
const QUICK: Message = Message::new("10 s check", "10초 확인");
const QUICK_AGAIN: Message = Message::new("Repeat 10 s check", "10초 다시 확인");
const ENDURANCE: Message = Message::new("10 min check", "10분 확인");
const ENDURANCE_AGAIN: Message = Message::new("Repeat 10 min check", "10분 다시 확인");
const CANCEL: Message = Message::new("Cancel check", "확인 취소");
const PROGRESS: Message = Message::new("Soundcheck progress", "사운드체크 진행률");

const PREPARING: Message = Message::new(
    "Wait for the song to finish preparing.",
    "곡 준비가 끝날 때까지 기다리세요.",
);
const NO_SONG: Message = Message::new("Choose a song first.", "먼저 곡을 선택하세요.");
const MIC_NEEDED: Message =
    Message::new("Turn the mic on to check.", "확인하려면 마이크를 켜세요.");
const TALK_ON: Message = Message::new("Turn Talk off to check.", "확인하려면 토크를 끄세요.");
const FX_OFF: Message = Message::new("Turn FX on to check.", "확인하려면 FX를 켜세요.");
const SLOT_LEFT_OUT: Message = Message::new(
    "A plug-in of this song is left out. Include it again to check the full chain.",
    "이 곡의 플러그인 하나가 빠져 있습니다. 전체 체인을 확인하려면 다시 포함하세요.",
);
const BYPASSED: Message = Message::new(
    "An effect is bypassed in this scene. Turn it back on to check the full chain.",
    "이 씬에서 이펙트가 바이패스되어 있습니다. 전체 체인을 확인하려면 다시 켜세요.",
);
const MIC_MUTED_NOW: Message = Message::new(
    "The scene mutes the mic. Unmute it to check.",
    "씬에서 마이크가 음소거되어 있습니다. 해제한 뒤 확인하세요.",
);
const VOCAL_FAILED: Message = Message::new(
    "A plug-in failed. Retry or remove it first.",
    "플러그인에 오류가 났습니다. 먼저 다시 시도하거나 제거하세요.",
);
const AUDIO_FAULT: Message = Message::new(
    "Fix the reported audio problem first.",
    "먼저 표시된 오디오 문제를 해결하세요.",
);
const NOT_RUNNING: Message = Message::new(
    "Waiting for the audio engine to run with these devices.",
    "오디오 엔진이 이 장치로 동작하기를 기다리는 중입니다.",
);

const INTERRUPTED: Message = Message::new(
    "Check stopped: the song, mic, Talk, FX, effects or audio changed. Check again.",
    "확인이 중단되었습니다. 곡, 마이크, 토크, FX, 이펙트 또는 오디오 상태가 바뀌었습니다. 다시 확인하세요.",
);
const OUTDATED: Message = Message::new(
    "The setup changed after this check. Check again.",
    "이 확인 이후 설정이 바뀌었습니다. 다시 확인하세요.",
);

/// Below about -40 dBFS a sung peak is too low to have exercised the chain.
const MIC_QUIET: f32 = 0.01;
const SILENT: f32 = Soundcheck::SILENT;
const FULL_SCALE: f32 = 0.99;

fn clock(duration: Duration) -> String {
    let seconds = duration.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn level(peak: f32) -> String {
    if peak < 0.001 {
        "−∞".to_owned()
    } else {
        format!("{:.0} dBFS", 20. * peak.log10())
    }
}

/// What `report` found, each with what to do about it. Levels are judged only once the whole
/// run was heard.
fn issues(locale: Locale, report: &Soundcheck) -> Vec<(&'static str, String)> {
    let processing = report.processing_latency;
    let mut found = Vec::new();
    let lost = report.interruptions;
    macro_rules! issue {
        ($when:expr, $key:literal, $en:literal, $ko:literal $(, $args:expr)*) => {
            if $when {
                found.push((
                    concat!("live-soundcheck-issue-", $key),
                    messages::sentence!(locale, $en, $ko $(, $args)*),
                ));
            }
        };
    }
    issue!(
        lost.backing > 0,
        "backing",
        "Backing dropouts: {}. Close other apps and keep the set on a local disk.",
        "반주 끊김 {}회. 다른 앱을 닫고 세트를 로컬 디스크에 두세요.",
        lost.backing
    );
    issue!(
        lost.output > 0,
        "output",
        "Output dropouts: {}. Use a larger buffer and check the output connection.",
        "출력 끊김 {}회. 버퍼를 늘리고 출력 연결을 확인하세요.",
        lost.output
    );
    issue!(
        lost.input > 0 || lost.monitor > 0 || lost.discarded_frames > 0,
        "input",
        "Mic dropouts: {} input, {} monitoring, {} frames discarded. Use a larger buffer, ideally with input and output on one interface.",
        "마이크 끊김: 입력 {}회, 모니터 {}회, 버린 프레임 {}개. 버퍼를 늘리고 가능하면 입출력을 한 인터페이스로 쓰세요.",
        lost.input,
        lost.monitor,
        lost.discarded_frames
    );
    issue!(
        lost.plugins > 0,
        "plugins",
        "Plug-in dropouts: {}. Use a larger buffer or replace the heavy plug-in.",
        "플러그인 끊김 {}회. 버퍼를 늘리거나 무거운 플러그인을 교체하세요.",
        lost.plugins
    );
    issue!(
        lost.overruns > 0,
        "overruns",
        "Missed processing deadlines: {}. Use a larger buffer or fewer effects.",
        "처리 마감 초과 {}회. 버퍼를 늘리거나 이펙트를 줄이세요.",
        lost.overruns
    );
    issue!(
        lost.invalid_samples > 0,
        "invalid",
        "Invalid samples blocked: {}. Replace the effect that produces them.",
        "잘못된 샘플 {}개를 차단했습니다. 원인 이펙트를 교체하세요.",
        lost.invalid_samples
    );
    issue!(
        lost.block_mismatches > 0,
        "blocks",
        "The device changed its block size {} times. Choose the buffer again.",
        "장치의 블록 크기가 {}회 달라졌습니다. 버퍼를 다시 선택하세요.",
        lost.block_mismatches
    );
    issue!(
        processing.is_some_and(|latency| latency > PROCESSING_BUDGET),
        "processing",
        "Processing latency {} is over the 30 ms budget. Use a smaller buffer or fewer plug-ins.",
        "처리 지연 {}: 30 ms 예산 초과. 버퍼나 플러그인을 줄이세요.",
        milliseconds(processing.unwrap_or_default())
    );
    issue!(
        report
            .max_latency
            .is_some_and(|latency| latency > ROUND_TRIP_TARGET),
        "round-trip",
        "Round trip reached {}, over the 50 ms target. Use a smaller buffer or fewer plug-ins.",
        "최장 왕복 지연 {}: 50 ms 목표 초과. 버퍼나 플러그인을 줄이세요.",
        milliseconds(report.max_latency.unwrap_or_default())
    );
    issue!(
        report.missing_timing,
        "timing",
        "Round-trip time was not measured throughout, so the 50 ms target is unconfirmed. Try other devices or drivers.",
        "왕복 지연을 계속 측정하지 못해 50 ms 목표를 확인할 수 없습니다. 다른 장치나 드라이버를 사용해 보세요."
    );
    let heard = report.complete();
    let long_rest = Duration::from_secs(3);
    issue!(
        heard && report.mic_peak >= MIC_QUIET && report.voice_peak < SILENT,
        "voice-silent",
        "Mic input was present but the vocal was silent after effects. Check plug-in gain and the vocal level.",
        "마이크 입력은 있지만 이펙트 처리 후 보컬이 들리지 않습니다. 플러그인 게인과 보컬 레벨을 확인하세요."
    );
    issue!(
        heard && report.voice_peak >= SILENT && report.voice_quiet >= long_rest,
        "voice-gap",
        "The processed vocal went quiet for at least 3 seconds. Check the vocal chain and repeat with continuous singing.",
        "처리된 보컬이 3초 이상 들리지 않았습니다. 보컬 체인을 확인하고 쉬지 않고 노래하며 다시 점검하세요."
    );
    issue!(
        heard && report.backing_peak >= SILENT && report.backing_quiet >= long_rest,
        "backing-gap",
        "The backing went quiet for at least 3 seconds. Loop a loud section throughout the check.",
        "반주가 3초 이상 들리지 않았습니다. 음량이 큰 구간을 점검이 끝날 때까지 반복하세요."
    );
    issue!(
        heard && report.output_peak >= SILENT && report.output_quiet >= long_rest,
        "output-gap",
        "The output went quiet for at least 3 seconds. Check scene levels and repeat.",
        "출력이 3초 이상 들리지 않았습니다. 씬 레벨을 확인한 뒤 다시 점검하세요."
    );
    issue!(
        heard && report.mic_peak < MIC_QUIET,
        "mic-quiet",
        "The mic was barely heard. Check its channel and gain, then sing during the check.",
        "마이크 소리가 거의 들리지 않았습니다. 채널과 게인을 확인하고 확인 중에 노래하세요."
    );
    issue!(
        heard && report.mic_peak >= FULL_SCALE,
        "mic-clip",
        "The mic reached full scale. Lower the interface gain or mic pre-gain.",
        "마이크 입력이 최대치에 닿았습니다. 인터페이스 게인이나 마이크 입력 게인을 낮추세요."
    );
    issue!(
        heard && report.backing_peak < SILENT,
        "backing-silent",
        "No backing was heard. Press Play, check the scene's backing level and repeat.",
        "반주가 들리지 않았습니다. 시작을 누르고 씬의 반주 레벨을 확인한 뒤 다시 하세요."
    );
    issue!(
        heard && report.output_peak < SILENT,
        "output-silent",
        "Nothing reached the output. Check the scene's levels and mutes.",
        "출력에 소리가 없었습니다. 씬의 레벨과 음소거를 확인하세요."
    );
    issue!(
        heard && report.max_reduction_db > 0.1,
        "output-limit",
        "Limiter reduction reached {:.1} dB. Lower the backing or mic level.",
        "리미터가 최대 {:.1} dB 줄였습니다. 반주나 마이크 레벨을 낮추세요.",
        report.max_reduction_db
    );
    found
}

impl FoilApp {
    /// The status that speaks for the song in use, not one left from an earlier selection.
    fn soundcheck_status(&self) -> Option<&LiveStatus> {
        let active = self.live.active.as_ref()?;
        self.live.status.as_ref().filter(|status| {
            status.song == Some(active.id) && status.generation == active.generation
        })
    }

    /// Why a check cannot start now, or `None` when it can.
    fn soundcheck_blocked(&self) -> Option<Message> {
        if self.live.pending.is_some() {
            return Some(PREPARING);
        }
        let Some(active) = &self.live.active else {
            return Some(NO_SONG);
        };
        let Some(status) = self
            .soundcheck_status()
            .filter(|status| status.mic_on && self.live_mic_on())
        else {
            return Some(if self.live_mic_on() {
                NOT_RUNNING
            } else {
                MIC_NEEDED
            });
        };
        if self.live.talk || status.talk {
            return Some(TALK_ON);
        }
        if !self.live.fx || !status.fx {
            return Some(FX_OFF);
        }
        let left_out = self
            .live
            .set()
            .and_then(|set| set.song(active.id))
            .is_none_or(|song| song.preset().inserts().len() != active.preset.inserts().len());
        if left_out {
            return Some(SLOT_LEFT_OUT);
        }
        if status.bypass != 0 {
            return Some(BYPASSED);
        }
        if status.mic_muted {
            return Some(MIC_MUTED_NOW);
        }
        if status.vocal_failed {
            return Some(VOCAL_FAILED);
        }
        match status.pitch {
            PitchStatus::NoKey => {
                return Some(Message::new(
                    "Key unknown. Choose a key or use chromatic correction.",
                    "키 미확정 · 직접 지정하거나 반음계를 선택하세요.",
                ));
            }
            PitchStatus::Unavailable => {
                return Some(Message::new(
                    "Pitch correction unavailable. Reconnect the parameters or use the plug-in settings.",
                    "피치 보정 불가 · 다시 연결하거나 원본 설정으로 전환하세요.",
                ));
            }
            PitchStatus::Bypassed => {
                return Some(Message::new(
                    "Pitch correction is bypassed. Wait for the processor or enable correction.",
                    "피치 보정 우회 중 · 준비를 기다리거나 보정을 켜세요.",
                ));
            }
            _ => {}
        }
        if status.error.is_some() || status.input_error.is_some() || status.backing_error.is_some()
        {
            return Some(AUDIO_FAULT);
        }
        let same_input = self.live_input().is_some_and(|(choice, route)| {
            status.input.as_ref().map(|input| input.choice()) == Some(&choice)
                && status.input_route == Some(route)
        });
        let same_output = self.live_output_choice().as_ref()
            == status.output.as_ref().map(|output| &output.choice);
        (!same_input || !same_output || !status.can_check()).then_some(NOT_RUNNING)
    }

    fn start_soundcheck(&mut self, length: CheckLength, cx: &mut Context<Self>) {
        if self.soundcheck_blocked().is_none() {
            self.live_send(LiveCommand::Soundcheck(Some(length)), cx);
        }
    }

    pub(super) fn render_soundcheck(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let locale = Locale::get(cx);
        let status = self.soundcheck_status();
        let report = status.and_then(|status| status.health.check);
        let running = report.is_some_and(|report| report.running());
        let blocked = self.soundcheck_blocked();
        let start = |id: &'static str, length: CheckLength, first: Message, again: Message| {
            let repeat = report.is_some_and(|report| !running && report.length == length);
            button(id, if repeat { again } else { first }.text(cx))
                .outline()
                .tab_stop(true)
                .disabled(running || blocked.is_some())
                .on_click(cx.listener(move |app, _, _, cx| app.start_soundcheck(length, cx)))
        };
        let quick = start(
            "live-soundcheck-quick",
            CheckLength::Quick,
            QUICK,
            QUICK_AGAIN,
        );
        let endurance = start(
            "live-soundcheck-endurance",
            CheckLength::Endurance,
            ENDURANCE,
            ENDURANCE_AGAIN,
        );
        let cancel = running.then(|| {
            button("live-soundcheck-cancel", CANCEL.text(cx))
                .tab_stop(true)
                .on_click(cx.listener(|app, _, _, cx| {
                    app.live_send(LiveCommand::Soundcheck(None), cx);
                }))
        });
        let line = |id: &'static str, text: String, color: Hsla| {
            div()
                .id(id)
                .role(if id == "live-soundcheck-state" && !running {
                    Role::Status
                } else {
                    Role::Label
                })
                .test_support()
                .aria_label(text.clone())
                .whitespace_normal()
                .text_color(color)
                .child(text)
        };
        let group = settings_group(p)
            .child(
                div()
                    .whitespace_normal()
                    .text_color(p.secondary)
                    .child(GUIDE.text(cx)),
            )
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(quick)
                    .child(endurance)
                    .children(cancel),
            )
            .when(
                self.soundcheck_status()
                    .is_some_and(|s| s.pitch == PitchStatus::ExternalManual),
                |group| {
                    group.child(line(
                        "live-soundcheck-plugin-pitch",
                        Message::new(
                            "Check pitch in the plug-in.",
                            "음정은 플러그인에서 확인하세요.",
                        )
                        .text(cx)
                        .to_owned(),
                        p.secondary,
                    ))
                },
            )
            .when_some(blocked.filter(|_| !running), |group, reason| {
                group.child(line(
                    "live-soundcheck-blocked",
                    reason.text(cx).to_owned(),
                    p.secondary,
                ))
            });
        let Some(report) = report else {
            return group;
        };
        let found = issues(locale, &report);
        let total = Duration::from_secs(report.length.seconds());
        let (verdict, color) = if running {
            (
                messages::sentence!(
                    locale,
                    "Checking… {} of {}",
                    "확인 중… {} / {}",
                    clock(report.elapsed),
                    clock(total)
                ),
                p.text,
            )
        } else if !report.complete() {
            (INTERRUPTED.text(cx).to_owned(), p.warn)
        } else if report.interrupted || blocked.is_some() {
            (OUTDATED.text(cx).to_owned(), p.warn)
        } else if !found.is_empty() {
            (
                messages::sentence!(
                    locale,
                    "Problems found in this {} check: {}",
                    "{} 확인에서 발견한 문제: {}건",
                    clock(total),
                    found.len()
                ),
                p.warn,
            )
        } else {
            (
                messages::sentence!(
                    locale,
                    "No problems seen in this {} check. This is not a hardware certification.",
                    "{} 확인에서 문제가 관찰되지 않았습니다. 하드웨어 적합성 인증은 아닙니다.",
                    clock(total)
                ),
                p.ok,
            )
        };
        let summary = messages::sentence!(
            locale,
            "{} external effects · peaks: mic {}, processed vocal {}, backing {}, output {} · peak render load {:.0}% · longest round trip {}",
            "외부 이펙트 {}개 · 피크: 마이크 {}, 처리 후 보컬 {}, 반주 {}, 출력 {} · 최대 렌더 부하 {:.0}% · 최장 왕복 지연 {}",
            report.external_slots,
            level(report.mic_peak),
            level(report.voice_peak),
            level(report.backing_peak),
            level(report.output_peak),
            report.peak_percent,
            report
                .max_latency
                .map_or_else(|| UNMEASURED.text(cx).to_owned(), milliseconds)
        );
        group
            .child(line("live-soundcheck-state", verdict, color))
            .when(running, |group| {
                group.child(
                    Progress::new("live-soundcheck-progress")
                        .value(report.elapsed.as_secs_f32() / total.as_secs_f32() * 100.)
                        .accessibility_label(PROGRESS.text(cx)),
                )
            })
            .child(line("live-soundcheck-summary", summary, p.secondary))
            .children(found.into_iter().map(|(id, text)| line(id, text, p.danger)))
    }
}
