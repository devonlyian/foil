use super::{Locale, Message, Notice, display_path, sentence};

use std::borrow::Cow;

use foil_project::{
    history::{Edit, Switch},
    review::Status,
    session::{
        Channel, ChannelId, ClipId, DeviceId, Param, Session,
        editing::ClipAction,
        routing::RoutingAction,
        versions::{
            Checkpoint, PassageError, RestoreScope, RestoreSource, VersionError, VersionReason,
        },
    },
};

pub(crate) const BRANCH: Message = Message::new("Branch", "브랜치");
pub(crate) const SWITCH: Message = Message::new("Switch", "전환");
pub(crate) const ACTIVE: Message = Message::new("Active branch", "현재 브랜치");
pub(crate) const NEW_BRANCH: Message = Message::new("New branch…", "새 브랜치…");
pub(crate) const NEW_BRANCH_TITLE: Message = Message::new("New branch", "새 브랜치");
pub(crate) const NEW_CHECKPOINT: Message = Message::new("Checkpoint…", "체크포인트…");
pub(crate) const CHECKPOINT_TITLE: Message = Message::new("Checkpoint", "체크포인트");
pub(crate) const CHECKPOINTS: Message = Message::new("Checkpoints", "체크포인트");
pub(crate) const CHECKPOINTS_EMPTY: Message =
    Message::new("No checkpoints yet.", "아직 체크포인트가 없습니다.");
pub(crate) const BRANCH_NAME: Message = Message::new("Branch name", "브랜치 이름");
pub(crate) const CHECKPOINT_NAME: Message = Message::new("Checkpoint name", "체크포인트 이름");
pub(crate) const WORKING: Message = Message::new("Current working copy", "현재 작업본");
pub(crate) const WORKING_COPY: Message = Message::new("Working copy", "작업본");
pub(crate) const WORKING_COPY_ACTIVE: Message =
    Message::new("Working copy · Active", "작업본 · 현재 브랜치");
pub(crate) const START_FROM: Message = Message::new("Start from", "시작 기준");
pub(crate) const SWITCH_AFTER_CREATE: Message =
    Message::new("Switch to the new branch", "새 브랜치로 전환");
pub(crate) const CREATE_BRANCH: Message = Message::new("Create branch", "브랜치 만들기");
pub(crate) const CREATE_CHECKPOINT: Message =
    Message::new("Create checkpoint", "체크포인트 만들기");
pub(crate) const RESTORE: Message = Message::new("Restore", "복원");
pub(crate) const RESTORE_MENU: Message = Message::new("Restore…", "복원…");
pub(crate) const RESTORE_TITLE: Message =
    Message::new("Restore the whole song?", "곡 전체를 복원할까요?");
pub(crate) const CHANGED: Message =
    Message::new("Changed since checkpoint", "체크포인트 이후 변경됨");
pub(crate) const UNCHANGED: Message = Message::new("Matches checkpoint", "체크포인트와 일치");
pub(crate) const UNSAVED: Message = Message::new("Unsaved", "미저장");
pub(crate) const WRITING_RECOVERY: Message =
    Message::new("Writing recovery copy…", "복구본 저장 중…");
pub(crate) const STALE: Message = Message::new(
    "The project changed. Start the version operation again.",
    "프로젝트가 변경되었습니다. 버전 작업을 다시 시작하세요.",
);
pub(crate) const NO_RECOVERY_FOLDER: Message = Message::new(
    "No recovery folder is available. Save the project and try again.",
    "복구 폴더를 사용할 수 없습니다. 프로젝트를 저장한 뒤 다시 시도하세요.",
);
pub(crate) const RECOVERY_PROTECTED: Message = Message::new(
    "The existing recovery file is protected. Save As to a new folder and try again.",
    "기존 복구 파일이 보호되어 있습니다. 새 폴더에 다른 이름으로 저장한 뒤 다시 시도하세요.",
);
pub(crate) const RECORDING_BLOCKED: Message = Message::new(
    "Finish recording and saving the take before changing versions.",
    "버전을 변경하려면 녹음과 테이크 저장을 마치세요.",
);
pub(crate) const EXPORT_BLOCKED: Message = Message::new(
    "Finish or cancel the export before changing versions.",
    "버전을 변경하려면 내보내기를 마치거나 취소하세요.",
);
pub(crate) const DOCUMENT_BLOCKED: Message = Message::new(
    "Finish the current project operation before changing versions.",
    "버전을 변경하려면 진행 중인 프로젝트 작업을 마치세요.",
);

pub(crate) fn version_error(error: VersionError) -> Notice {
    match error {
        VersionError::InvalidName => Message::new(
            "Enter a name without control characters.",
            "제어 문자가 없는 이름을 입력하세요.",
        ),
        VersionError::DuplicateBranch => Message::new(
            "A branch with that name already exists.",
            "같은 이름의 브랜치가 이미 있습니다.",
        ),
        VersionError::MissingBranch => Message::new(
            "That branch no longer exists.",
            "해당 브랜치가 더 이상 존재하지 않습니다.",
        ),
        VersionError::MissingCheckpoint => Message::new(
            "That checkpoint no longer exists.",
            "해당 체크포인트가 더 이상 존재하지 않습니다.",
        ),
        VersionError::Stale => STALE,
        VersionError::Demo => Message::new(
            "The demo does not have project versions.",
            "데모에는 프로젝트 버전이 없습니다.",
        ),
        VersionError::Exhausted => Message::new(
            "This project has reached its version limit.",
            "이 프로젝트의 버전 한도에 도달했습니다.",
        ),
        VersionError::Passage(error) => match error {
            PassageError::Empty => Message::new(
                "Choose at least one track and one bar.",
                "트랙과 마디를 하나 이상 선택하세요.",
            ),
            PassageError::Track(_) => Message::new(
                "A chosen track is missing from one of the versions. Restore the track first.",
                "선택한 트랙이 한쪽 버전에 없습니다. 먼저 트랙을 복원하세요.",
            ),
            PassageError::Automation(_) => Message::new(
                "The automation outside these bars can’t be kept exactly. Bring the bars without automation or choose bars that start and end at automation points.",
                "이 마디 밖의 자동화를 그대로 유지할 수 없습니다. 자동화 없이 가져오거나 자동화 점에서 시작하고 끝나는 마디를 선택하세요.",
            ),
            PassageError::Position => Message::new(
                "These bars don’t fit in the song.",
                "이 마디를 곡에 놓을 수 없습니다.",
            ),
        },
        VersionError::Blocked(_) => Message::new(
            "The selected changes depend on or conflict with changes you didn’t select.",
            "선택한 변경이 선택하지 않은 다른 변경에 의존하거나 충돌합니다.",
        ),
        VersionError::Unresolved(_) => Message::new(
            "Decide every conflict before merging.",
            "병합하려면 모든 충돌을 결정하세요.",
        ),
    }
    .into()
}

pub(crate) fn checkpoint_label(locale: Locale, checkpoint: &Checkpoint) -> Cow<'_, str> {
    let name = checkpoint.label();
    let message = match checkpoint.reason() {
        VersionReason::Manual => return Cow::Borrowed(name),
        VersionReason::Merge => {
            return Cow::Owned(sentence!(locale, "Merge {name}", "{name} 병합"));
        }
        VersionReason::BranchBase => Message::new("Branch base", "브랜치 기준"),
        VersionReason::BeforeSwitch => Message::new("Before switch", "전환 전"),
        VersionReason::BeforeRestore => Message::new("Before restore", "복원 전"),
        VersionReason::BeforeAgent => Message::new("Before Agent", "Agent 실행 전"),
        VersionReason::BeforeMerge => Message::new("Before merge", "병합 전"),
        VersionReason::MergeSource => Message::new("Merged version", "병합한 버전"),
    };
    Cow::Borrowed(message.in_locale(locale))
}

/// The checkpoint before this one and the branches that it merged.
pub(crate) fn checkpoint_parents<'a>(
    locale: Locale,
    parent: Option<&'a Checkpoint>,
    merged: impl Iterator<Item = &'a str>,
) -> String {
    let parent = parent.map(|parent| checkpoint_label(locale, parent));
    let labels: Vec<_> = parent
        .into_iter()
        .chain(merged.map(Cow::Borrowed))
        .collect();
    let label = labels.join(" + ");
    match labels.len() {
        0 => Message::new("No parent", "상위 체크포인트 없음")
            .in_locale(locale)
            .into(),
        1 => sentence!(locale, "Parent: {label}", "상위 체크포인트: {label}"),
        _ => sentence!(locale, "Parents: {label}", "상위 체크포인트: {label}"),
    }
}

pub(crate) fn checkpoint_author(locale: Locale, author: &str) -> &str {
    if author == "Local" {
        Message::new("Local", "로컬").in_locale(locale)
    } else {
        author
    }
}

pub(crate) fn restore_scope(locale: Locale, label: &str, branch: &str) -> String {
    sentence!(
        locale,
        "Replace all music on “{branch}” with “{label}”. You can undo this; other branches and checkpoints stay intact.",
        "‘{branch}’ 브랜치의 곡 전체를 ‘{label}’로 바꿉니다. 실행 취소할 수 있으며 다른 브랜치와 체크포인트는 유지됩니다."
    )
}

pub(crate) fn recovery_error(locale: Locale, path: &std::path::Path, error: &str) -> String {
    let path = display_path(path);
    sentence!(
        locale,
        "Couldn’t write the version recovery copy at {path}. The current version is unchanged.\n{error}",
        "{path}에 버전 복구본을 저장하지 못했습니다. 현재 버전은 그대로 유지됩니다.\n{error}"
    )
}

pub(crate) fn repair_error(locale: Locale, path: &std::path::Path, error: &str) -> String {
    let path = display_path(path);
    sentence!(
        locale,
        "Couldn’t replace the outdated recovery copy at {path}. Save the current project before closing.\n{error}",
        "{path}에 있는 이전 복구본을 교체하지 못했습니다. 닫기 전에 현재 프로젝트를 저장하세요.\n{error}"
    )
}

fn channel_name(session: &Session, id: ChannelId) -> Cow<'_, str> {
    session
        .channel(id)
        .or_else(|| {
            session
                .history()
                .future()
                .iter()
                .find_map(|edit| match edit {
                    Edit::Import(delta) => {
                        delta.channels().iter().find(|channel| channel.id() == id)
                    }
                    Edit::AddAudioTrack(channel) if channel.id() == id => Some(channel.as_ref()),
                    Edit::Routing(delta) => delta.find_channel(id),
                    Edit::Midi(delta) => delta.channels().iter().find(|channel| channel.id() == id),
                    Edit::ApprovedMidi(delta) => delta
                        .midi()
                        .channels()
                        .iter()
                        .find(|channel| channel.id() == id),
                    _ => None,
                })
        })
        .or_else(|| {
            session
                .history()
                .past()
                .iter()
                .rev()
                .find_map(|edit| match edit {
                    Edit::Routing(delta) => delta.find_channel(id),
                    _ => None,
                })
        })
        .map_or_else(
            || Cow::Owned(format!("{id:?}")),
            |channel| Cow::Borrowed(channel.name()),
        )
}

fn device_name(session: &Session, device: DeviceId, locale: Locale) -> &str {
    session
        .device_name(device)
        .or_else(|| {
            let history = session.history();
            history
                .past()
                .iter()
                .rev()
                .chain(history.future())
                .find_map(|edit| match edit {
                    Edit::Routing(delta) => delta.find_device_name(device),
                    _ => None,
                })
        })
        .unwrap_or_else(|| super::mixer::MISSING_DEVICE.in_locale(locale))
}

fn clip_name(session: &Session, id: ClipId) -> Cow<'_, str> {
    session
        .clip(id)
        .or_else(|| {
            let history = session.history();
            history
                .past()
                .iter()
                .rev()
                .chain(history.future())
                .find_map(|edit| match edit {
                    Edit::Import(delta) => delta.clips().iter().find(|clip| clip.id() == id),
                    Edit::Midi(delta) | Edit::Tempo(delta) => delta
                        .before()
                        .iter()
                        .chain(delta.after())
                        .find(|clip| clip.id() == id),
                    Edit::ApprovedMidi(delta) => delta
                        .midi()
                        .before()
                        .iter()
                        .chain(delta.midi().after())
                        .find(|clip| clip.id() == id),
                    edit => {
                        if let Edit::RecordCombined(_, midi) = edit
                            && let Some(clip) = midi
                                .before()
                                .iter()
                                .chain(midi.after())
                                .find(|clip| clip.id() == id)
                        {
                            return Some(clip);
                        }
                        let delta = match edit {
                            Edit::Clips(delta) => delta.as_ref(),
                            Edit::RecordPass(delta)
                            | Edit::RecordCombined(delta, _)
                            | Edit::Comp(delta) => delta.clips()?,
                            _ => return None,
                        };
                        delta
                            .before()
                            .iter()
                            .chain(delta.after())
                            .find_map(|(clip, _)| (clip.id() == id).then_some(clip))
                    }
                })
        })
        .map_or_else(
            || Cow::Owned(format!("{id:?}")),
            |clip| Cow::Borrowed(clip.name()),
        )
}

pub(crate) fn description(locale: Locale, session: &Session, edit: &Edit) -> String {
    let name = |id| channel_name(session, id);
    match edit {
        Edit::Automation(delta) => match delta.param() {
            Param::Gain(id) => sentence!(
                locale,
                "{} · Volume automation",
                "{} · 볼륨 자동화",
                name(id)
            ),
            Param::Pan(id) => sentence!(locale, "{} · Pan automation", "{} · 팬 자동화", name(id)),
            _ => unreachable!("only source faders support automation"),
        },
        Edit::Value { param, after, .. } => match *param {
            Param::Gain(id) => sentence!(
                locale,
                "{} gain · {after:.1} dB",
                "{} 게인 · {after:.1} dB",
                name(id)
            ),
            Param::Pan(id) => sentence!(
                locale,
                "{} pan · {after:.0}",
                "{} 팬 · {after:.0}",
                name(id)
            ),
            Param::Send(id, to) => {
                let level = if param.is_silent_send(*after) {
                    "−∞ dB".into()
                } else {
                    format!("{after:.1} dB")
                };
                format!("{} → {} · {level}", name(id), name(to))
            }
            Param::SendPan(id, to) => sentence!(
                locale,
                "{} → {} · Send pan {after:.0}",
                "{} → {} · 센드 팬 {after:.0}",
                name(id),
                name(to)
            ),
            Param::Velocity(clip) => sentence!(
                locale,
                "{} velocity · {after:.0}%",
                "{} 벨로시티 · {after:.0}%",
                clip_name(session, clip)
            ),
            Param::ClipGain(clip) => {
                sentence!(
                    locale,
                    "{} clip gain · {after:.1} dB",
                    "{} 클립 게인 · {after:.1} dB",
                    clip_name(session, clip)
                )
            }
        },
        Edit::Toggle { switch, before } => {
            let state = if *before {
                Message::new("off", "끔").in_locale(locale)
            } else {
                Message::new("on", "켬").in_locale(locale)
            };
            match *switch {
                Switch::Mute(id) => {
                    sentence!(locale, "{} mute {state}", "{} 음소거 {state}", name(id))
                }
                Switch::Solo(id) => {
                    sentence!(locale, "{} solo {state}", "{} 솔로 {state}", name(id))
                }
                Switch::Bypass(id, device) => {
                    sentence!(
                        locale,
                        "{} {} bypass {state}",
                        "{} {} 우회 {state}",
                        name(id),
                        device_name(session, device, locale)
                    )
                }
            }
        }
        Edit::Switches { switches, on } => match (switches[0], *on) {
            (Switch::Mute(_), false) => Message::new("Unmute all tracks", "모든 트랙 뮤트 해제"),
            (Switch::Mute(_), true) => Message::new("Restore track mutes", "트랙 뮤트 복원"),
            (Switch::Solo(_), false) => Message::new("Unsolo all tracks", "모든 트랙 솔로 해제"),
            (Switch::Solo(_), true) => Message::new("Restore track solos", "트랙 솔로 복원"),
            (Switch::Bypass(..), true) => {
                Message::new("Deactivate all inserts", "모든 인서트 비활성화")
            }
            (Switch::Bypass(..), false) => Message::new("Reactivate inserts", "인서트 다시 활성화"),
        }
        .in_locale(locale)
        .into(),
        Edit::Batch { status, changes } => {
            let verb = if *status == Status::Applied {
                Message::new("Apply", "적용").in_locale(locale)
            } else {
                Message::new("Discard", "폐기").in_locale(locale)
            };
            let names: Vec<_> = changes
                .iter()
                .flatten()
                .map(|change| name(change.proposal().channel))
                .collect();
            sentence!(locale, "{verb} {} EQ", "{} EQ {verb}", names.join(" + "))
        }
        Edit::Routing(delta) => {
            let channel = delta.channel().name();
            let command = match delta.action() {
                RoutingAction::Insert => Message::new("Add insert", "인서트 추가"),
                RoutingAction::Remove => Message::new("Remove insert", "인서트 제거"),
                RoutingAction::Move => Message::new("Move insert", "인서트 이동"),
                RoutingAction::SetInstrument => Message::new("Change instrument", "악기 교체"),
                RoutingAction::State if delta.is_instrument_state() => {
                    Message::new("Edit instrument settings", "악기 설정 편집")
                }
                RoutingAction::State => Message::new("Edit insert settings", "인서트 설정 편집"),
                RoutingAction::AddReturn => Message::new("Add FX return", "FX 리턴 추가"),
                RoutingAction::RemoveReturn => Message::new("Remove FX return", "FX 리턴 제거"),
                RoutingAction::Connect => Message::new("Connect send", "센드 연결"),
                RoutingAction::Disconnect => Message::new("Disconnect send", "센드 연결 해제"),
                RoutingAction::SendMode => Message::new("Edit send mode", "센드 모드 편집"),
            }
            .in_locale(locale);
            if let Some(target) = delta.target() {
                format!("{command} · {channel} → {}", target.name())
            } else if let Some(device) = delta
                .device_name()
                .filter(|_| delta.action() != RoutingAction::AddReturn)
            {
                format!("{command} · {channel} · {device}")
            } else {
                format!("{command} · {channel}")
            }
        }
        Edit::Restore(delta) => {
            let versions = session.versions();
            let (label, id) = match delta.source() {
                RestoreSource::Checkpoint(id) => (
                    versions
                        .checkpoint(id)
                        .map(|checkpoint| checkpoint_label(locale, checkpoint)),
                    id.get(),
                ),
                RestoreSource::Branch(id) => (
                    versions
                        .branch(id)
                        .map(|branch| Cow::Borrowed(branch.name())),
                    id.get(),
                ),
            };
            let label = label.unwrap_or_else(|| Cow::Owned(format!("#{id}")));
            match delta.scope() {
                RestoreScope::Song => sentence!(locale, "Restore {label}", "{label} 복원"),
                RestoreScope::Changes(1) => sentence!(
                    locale,
                    "Restore 1 change from {label}",
                    "{label}에서 변경 1개 복원"
                ),
                RestoreScope::Changes(count) => sentence!(
                    locale,
                    "Restore {count} changes from {label}",
                    "{label}에서 변경 {count}개 복원"
                ),
                RestoreScope::Passage => {
                    sentence!(
                        locale,
                        "Bring bars from {label}",
                        "{label}에서 마디 가져오기"
                    )
                }
                RestoreScope::Merge => sentence!(locale, "Merge {label}", "{label} 병합"),
            }
        }
        Edit::Tempo(delta) => {
            let (before, after) = delta.tempo();
            sentence!(
                locale,
                "Tempo · {} → {} BPM",
                "템포 · {} → {} BPM",
                before.bpm(),
                after.bpm()
            )
        }
        Edit::Midi(delta) => {
            if let Some(track) = delta.recording_track() {
                return format!(
                    "{} · {}",
                    clip_action(locale, ClipAction::Record),
                    name(track)
                );
            }
            let label = match delta.channels() {
                [track] => sentence!(
                    locale,
                    "Add instrument track · {}",
                    "악기 트랙 추가 · {}",
                    track.name()
                ),
                [] => match delta.after() {
                    [clip] => sentence!(locale, "Edit MIDI · {}", "MIDI 편집 · {}", clip.name()),
                    clips => sentence!(
                        locale,
                        "Edit {} MIDI clips",
                        "MIDI 클립 {}개 편집",
                        clips.len()
                    ),
                },
                tracks => sentence!(
                    locale,
                    "Add {} instrument tracks",
                    "악기 트랙 {}개 추가",
                    tracks.len()
                ),
            };
            let (before, after) = delta.tempo();
            if before != after {
                format!("{label} · {} → {} BPM", before.bpm(), after.bpm())
            } else {
                label
            }
        }
        Edit::ApprovedMidi(_) => {
            sentence!(locale, "Apply assistant changes", "어시스턴트 변경 적용")
        }
        Edit::AddAudioTrack(channel) => sentence!(
            locale,
            "Add audio track · {}",
            "오디오 트랙 추가 · {}",
            channel.name()
        ),
        Edit::RecordPass(delta) | Edit::RecordCombined(delta, _) | Edit::Comp(delta) => {
            let verb = if matches!(edit, Edit::RecordPass(_) | Edit::RecordCombined(..)) {
                clip_action(locale, ClipAction::Record)
            } else {
                clip_action(locale, ClipAction::Comp)
            };
            let midi = match edit {
                Edit::RecordCombined(_, midi) => midi.recording_track(),
                _ => None,
            };
            let tracks = delta
                .tracks()
                .iter()
                .copied()
                .chain(midi)
                .map(name)
                .collect::<Vec<_>>();
            format!("{verb} · {}", tracks.join(" + "))
        }
        Edit::Clips(delta) => {
            let verb = clip_action(locale, delta.action());
            let ids = if matches!(delta.action(), ClipAction::Paste) {
                delta.result_ids()
            } else {
                delta.input_ids()
            };
            let mut label = verb.to_owned();
            if let Some((id, others)) = ids.split_first() {
                label.push(' ');
                label.push_str(&clip_name(session, *id));
                if !others.is_empty() {
                    label.push_str(&sentence!(locale, " + {} more", " 외 {}개", others.len()));
                }
            }
            if delta.replacement_count() > 0 {
                label.push_str(&sentence!(
                    locale,
                    " · Replaced {}",
                    " · {}개 교체",
                    delta.replacement_count()
                ));
            }
            label
        }
        Edit::Relink(delta) => {
            use foil_project::session::media::RelinkAction;
            let verb = match delta.action() {
                RelinkAction::Locate => Message::new("Locate", "찾기").in_locale(locale),
                RelinkAction::Collect => Message::new("Collect", "모으기").in_locale(locale),
            };
            match delta.changes() {
                [(before, _)] => sentence!(
                    locale,
                    "{verb} {}",
                    "{} {verb}",
                    crate::messages::import::file_name(before.fingerprint().path())
                ),
                _ => sentence!(locale, "{verb} {} files", "파일 {}개 {verb}", delta.count()),
            }
        }
        Edit::Import(delta) => {
            let clips = delta.clips();
            let Some(first) = clips.first() else {
                return Message::new("Import WAV", "WAV 가져오기")
                    .in_locale(locale)
                    .into();
            };
            let destination = delta.channels().first().map(Channel::name);
            if clips.len() == 1 {
                sentence!(locale, "Import {}", "{} 가져오기", first.name())
            } else if let Some(track) = destination.filter(|_| delta.channels().len() == 1) {
                sentence!(
                    locale,
                    "Import {} WAV files · {track}",
                    "WAV 파일 {}개 가져오기 · {track}",
                    clips.len()
                )
            } else {
                sentence!(
                    locale,
                    "Import {} + {} more",
                    "{} 외 {}개 가져오기",
                    first.name(),
                    clips.len() - 1
                )
            }
        }
    }
}

fn clip_action(locale: Locale, action: ClipAction) -> &'static str {
    match action {
        ClipAction::Move => Message::new("Move", "이동").in_locale(locale),
        ClipAction::Trim => Message::new("Trim", "트리밍").in_locale(locale),
        ClipAction::Fade => Message::new("Set fades", "페이드 설정").in_locale(locale),
        ClipAction::Crossfade => {
            Message::new("Set crossfade", "크로스페이드 설정").in_locale(locale)
        }
        ClipAction::Split => Message::new("Split", "나누기").in_locale(locale),
        ClipAction::SplitRange => {
            Message::new("Split range", "범위 경계에서 나누기").in_locale(locale)
        }
        ClipAction::Duplicate => Message::new("Duplicate", "복제").in_locale(locale),
        ClipAction::Paste => Message::new("Paste", "붙여넣기").in_locale(locale),
        ClipAction::Delete => Message::new("Delete", "삭제").in_locale(locale),
        ClipAction::Record => Message::new("Record take", "테이크 녹음").in_locale(locale),
        ClipAction::Comp => Message::new("Comp take", "테이크 컴핑").in_locale(locale),
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::SystemTime};

    use foil_project::{
        session::{
            Command, CompSelection, ImportBatch, PcmFormat, Placement, RecordedPass, RecordedTrack,
            SourceInfo,
        },
        time::Time,
    };

    use super::*;

    fn imported() -> Session {
        let mut session = Session::empty();
        let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
        let source = SourceInfo::new(
            root.join("밤의 편지.wav"),
            46,
            SystemTime::UNIX_EPOCH,
            48_000,
            1,
            1,
            PcmFormat::I16,
        );
        session
            .execute(Command::Import(ImportBatch::new(
                session.origin(),
                session.revision(),
                vec![source],
                Time::ZERO,
                Placement::Sequence { target: None },
            )))
            .unwrap();
        session
    }

    #[test]
    fn replacement_and_deleted_clip_history_keep_names() {
        use foil_project::session::editing::{ClipEdit, Operation, Selection};
        let mut session = imported();
        let clip = &session.clips()[0];
        let track = clip.channel();
        let selection = Selection::Clips(vec![clip.id()]);
        let content = session.copy_clips(&selection).unwrap();
        session.execute(Command::Set(clip.param(), -3.)).unwrap();
        let paste = ClipEdit::new(
            &session,
            Operation::Paste {
                content: content.into(),
                at: Time::ZERO,
                track,
            },
        );
        session.execute(Command::EditClips(paste)).unwrap();
        let delete = ClipEdit::new(
            &session,
            Operation::Delete(Selection::Clips(vec![session.clips()[0].id()])),
        );
        session.execute(Command::EditClips(delete)).unwrap();
        let past = session.history().past();
        assert_eq!(
            description(Locale::En, &session, &past[1]),
            "밤의 편지 clip gain · -3.0 dB"
        );
        assert_eq!(
            description(Locale::En, &session, &past[2]),
            "Paste 밤의 편지 (2) · Replaced 1"
        );
        assert_eq!(
            description(Locale::En, &session, &past[3]),
            "Delete 밤의 편지 (2)"
        );
    }

    #[test]
    fn undone_recording_and_comp_keep_track_and_clip_names() {
        let mut session = Session::empty();
        session.execute(Command::AddAudioTrack).unwrap();
        let track = session.channels()[0].id();
        let root = Path::new(if cfg!(windows) { "C:\\" } else { "/" });
        let end = Time::from_frames(1, 48_000).unwrap();
        for (name, active) in [("a.wav", true), ("b.wav", false)] {
            let sample = SourceInfo::new(
                root.join(name),
                62,
                SystemTime::UNIX_EPOCH,
                48_000,
                1,
                1,
                PcmFormat::F32,
            );
            session
                .execute(Command::RecordPass(
                    RecordedPass::new(
                        session.origin(),
                        session.revision(),
                        Time::ZERO..end,
                        vec![RecordedTrack::new(track, sample, Time::ZERO)],
                    )
                    .with_activation(active),
                ))
                .unwrap();
        }
        let select = CompSelection::new(&session, session.takes()[1].id(), Time::ZERO..end);
        session.execute(Command::Comp(select)).unwrap();
        let clip = &session.clips()[0];
        let name = clip.name().to_owned();
        session.execute(Command::Set(clip.param(), -3.)).unwrap();
        for _ in 0..5 {
            session.execute(Command::Undo).unwrap();
        }
        let labels: Vec<_> = session
            .history()
            .future()
            .iter()
            .map(|edit| description(Locale::En, &session, edit))
            .collect();
        assert_eq!(
            labels,
            [
                "Add audio track · Audio 1",
                "Record take · Audio 1",
                "Record take · Audio 1",
                "Comp take · Audio 1",
                &format!("{name} clip gain · -3.0 dB"),
            ]
        );
    }

    #[test]
    fn undone_import_and_its_edits_keep_their_display_name() {
        let mut session = imported();
        let clip = &session.clips()[0];
        let clip_gain = clip.param();
        let track_gain = Param::Gain(clip.channel());
        session.execute(Command::Set(track_gain, -4.)).unwrap();
        session.execute(Command::Set(clip_gain, -6.)).unwrap();
        for _ in 0..3 {
            session.execute(Command::Undo).unwrap();
        }
        let labels: Vec<_> = session
            .history()
            .future()
            .iter()
            .map(|edit| description(Locale::En, &session, edit))
            .collect();
        assert_eq!(
            labels,
            [
                "Import 밤의 편지",
                "밤의 편지 gain · -4.0 dB",
                "밤의 편지 clip gain · -6.0 dB"
            ]
        );
    }
}
