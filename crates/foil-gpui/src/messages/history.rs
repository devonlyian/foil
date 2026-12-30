use super::{Locale, Notice, catalog, display_path, sentence};

use std::borrow::Cow;

use foil_project::{
    history::{Edit, Switch},
    review::{Status, proposal::ApprovedDelta},
    session::{
        Channel, ChannelId, ClipId, DeviceId, Param, Session,
        editing::ClipAction,
        print::PrintAction,
        routing::{RoutingAction, RoutingDelta},
        timing::TimingAction,
        versions::{
            Checkpoint, PassageError, RestoreScope, RestoreSource, VersionError, VersionReason,
        },
    },
};

catalog! { "history":
    pub(crate) const BRANCH = "Branch", "브랜치";
    pub(crate) const SWITCH = "Switch", "전환";
    pub(crate) const ACTIVE = "Active branch", "현재 브랜치";
    pub(crate) const NEW_BRANCH = "New branch…", "새 브랜치…";
    pub(crate) const NEW_BRANCH_TITLE = "New branch", "새 브랜치";
    pub(crate) const NEW_CHECKPOINT = "Checkpoint…", "체크포인트…";
    pub(crate) const CHECKPOINT_TITLE = "Checkpoint", "체크포인트";
    pub(crate) const CHECKPOINTS = "Checkpoints", "체크포인트";
    pub(crate) const CHECKPOINTS_EMPTY = "No checkpoints yet.", "아직 체크포인트가 없습니다.";
    pub(crate) const BRANCH_NAME = "Branch name", "브랜치 이름";
    pub(crate) const CHECKPOINT_NAME = "Checkpoint name", "체크포인트 이름";
    pub(crate) const WORKING = "Current working copy", "현재 작업본";
    pub(crate) const WORKING_COPY = "Working copy", "작업본";
    pub(crate) const WORKING_COPY_ACTIVE = "Working copy · Active", "작업본 · 현재 브랜치";
    pub(crate) const START_FROM = "Start from", "시작 기준";
    pub(crate) const SWITCH_AFTER_CREATE = "Switch to the new branch", "새 브랜치로 전환";
    pub(crate) const CREATE_BRANCH = "Create branch", "브랜치 만들기";
    pub(crate) const CREATE_CHECKPOINT = "Create checkpoint", "체크포인트 만들기";
    pub(crate) const RESTORE = "Restore", "복원";
    pub(crate) const RESTORE_MENU = "Restore…", "복원…";
    pub(crate) const RESTORE_TITLE = "Restore the whole song?", "곡 전체를 복원할까요?";
    pub(crate) const CHANGED = "Changed since checkpoint", "체크포인트 이후 변경됨";
    pub(crate) const UNCHANGED = "Matches checkpoint", "체크포인트와 일치";
    pub(crate) const UNSAVED = "Unsaved", "미저장";
    pub(crate) const WRITING_RECOVERY = "Writing recovery copy…", "복구본 저장 중…";
    pub(crate) const STALE =
        "The project changed. Start the version operation again.",
        "프로젝트가 변경되었습니다. 버전 작업을 다시 시작하세요.";
    pub(crate) const NO_RECOVERY_FOLDER =
        "No recovery folder is available. Save the project and try again.",
        "복구 폴더를 사용할 수 없습니다. 프로젝트를 저장한 뒤 다시 시도하세요.";
    pub(crate) const RECOVERY_PROTECTED =
        "The existing recovery file is protected. Save As to a new folder and try again.",
        "기존 복구 파일이 보호되어 있습니다. 새 폴더에 다른 이름으로 저장한 뒤 다시 시도하세요.";
    pub(crate) const RECORDING_BLOCKED =
        "Finish recording and saving the take before changing versions.",
        "버전을 변경하려면 녹음과 테이크 저장을 마치세요.";
    pub(crate) const EXPORT_BLOCKED =
        "Finish or cancel the export before changing versions.",
        "버전을 변경하려면 내보내기를 마치거나 취소하세요.";
    pub(crate) const DOCUMENT_BLOCKED =
        "Finish the current project operation before changing versions.",
        "버전을 변경하려면 진행 중인 프로젝트 작업을 마치세요.";
    const INVALID_NAME =
        "Enter a name without control characters.",
        "제어 문자가 없는 이름을 입력하세요.";
    const DUPLICATE_BRANCH = "A branch with that name already exists.", "같은 이름의 브랜치가 이미 있습니다.";
    const MISSING_BRANCH = "That branch no longer exists.", "해당 브랜치가 더 이상 존재하지 않습니다.";
    const MISSING_CHECKPOINT =
        "That checkpoint no longer exists.",
        "해당 체크포인트가 더 이상 존재하지 않습니다.";
    const DEMO_UNVERSIONED = "The demo does not have project versions.", "데모에는 프로젝트 버전이 없습니다.";
    const VERSION_LIMIT =
        "This project has reached its version limit.",
        "이 프로젝트의 버전 한도에 도달했습니다.";
    const PASSAGE_EMPTY = "Choose at least one track and one bar.", "트랙과 마디를 하나 이상 선택하세요.";
    const PASSAGE_TRACK_MISSING =
        "A chosen track is missing from one of the versions. Restore the track first.",
        "선택한 트랙이 한쪽 버전에 없습니다. 먼저 트랙을 복원하세요.";
    const PASSAGE_AUTOMATION =
        "The automation outside these bars can’t be kept exactly. Bring the bars without automation or choose bars that start and end at automation points.",
        "이 마디 밖의 자동화를 그대로 유지할 수 없습니다. 자동화 없이 가져오거나 자동화 점에서 시작하고 끝나는 마디를 선택하세요.";
    const PASSAGE_POSITION = "These bars don’t fit in the song.", "이 마디를 곡에 놓을 수 없습니다.";
    const CHANGES_BLOCKED =
        "The selected changes depend on or conflict with changes you didn’t select.",
        "선택한 변경이 선택하지 않은 다른 변경에 의존하거나 충돌합니다.";
    const CONFLICTS_UNRESOLVED = "Decide every conflict before merging.", "병합하려면 모든 충돌을 결정하세요.";
    const MERGE_NAMED = "Merge {name}", "{name} 병합";
    const BRANCH_BASE = "Branch base", "브랜치 기준";
    const BEFORE_SWITCH = "Before switch", "전환 전";
    const BEFORE_RESTORE = "Before restore", "복원 전";
    const BEFORE_AGENT = "Before Agent", "Agent 실행 전";
    const BEFORE_MERGE = "Before merge", "병합 전";
    const MERGED_VERSION = "Merged version", "병합한 버전";
    const NO_PARENT = "No parent", "상위 체크포인트 없음";
    const PARENTS_ONE = "Parent: {label}", "상위 체크포인트: {label}";
    const PARENTS_MANY = "Parents: {label}", "상위 체크포인트: {label}";
    const LOCAL_AUTHOR = "Local", "로컬";
    const RESTORE_DETAIL =
        "Replace all music on “{branch}” with “{label}”. You can undo this; other branches and checkpoints stay intact.",
        "‘{branch}’ 브랜치의 곡 전체를 ‘{label}’로 바꿉니다. 실행 취소할 수 있으며 다른 브랜치와 체크포인트는 유지됩니다.";
    const RECOVERY_WRITE_FAILED =
        "Couldn’t write the version recovery copy at {path}. The current version is unchanged.\n{error}",
        "{path}에 버전 복구본을 저장하지 못했습니다. 현재 버전은 그대로 유지됩니다.\n{error}";
    const RECOVERY_REPLACE_FAILED =
        "Couldn’t replace the outdated recovery copy at {path}. Save the current project before closing.\n{error}",
        "{path}에 있는 이전 복구본을 교체하지 못했습니다. 닫기 전에 현재 프로젝트를 저장하세요.\n{error}";
    const VOLUME_AUTOMATION_EDIT = "{channel} · Volume automation", "{channel} · 볼륨 자동화";
    const PAN_AUTOMATION_EDIT = "{channel} · Pan automation", "{channel} · 팬 자동화";
    const PLUGIN_AUTOMATION_EDIT = "{device}: {parameter} automation", "{device}: {parameter} 자동화";
    const EFFECT_SETTINGS_EDIT = "{device} settings", "{device} 설정";
    const GAIN_EDIT = "{channel} gain · {value} dB", "{channel} 게인 · {value} dB";
    const PAN_EDIT = "{channel} pan · {value}", "{channel} 팬 · {value}";
    const SEND_PAN_EDIT = "{channel} → {target} · Send pan {value}", "{channel} → {target} · 센드 팬 {value}";
    const VELOCITY_EDIT = "{clip} velocity · {value}%", "{clip} 벨로시티 · {value}%";
    const CLIP_GAIN_EDIT = "{clip} clip gain · {value} dB", "{clip} 클립 게인 · {value} dB";
    const STATE_OFF = "off", "끔";
    const STATE_ON = "on", "켬";
    const MUTE_EDIT = "{channel} mute {state}", "{channel} 음소거 {state}";
    const SOLO_EDIT = "{channel} solo {state}", "{channel} 솔로 {state}";
    const SOLO_SAFE_EDIT = "{channel} solo safe {state}", "{channel} 솔로 보호 {state}";
    const BYPASS_EDIT = "{channel} {device} bypass {state}", "{channel} {device} 우회 {state}";
    const UNMUTE_ALL = "Unmute all tracks", "모든 트랙 뮤트 해제";
    const RESTORE_MUTES = "Restore track mutes", "트랙 뮤트 복원";
    const UNSOLO_ALL = "Unsolo all tracks", "모든 트랙 솔로 해제";
    const RESTORE_SOLOS = "Restore track solos", "트랙 솔로 복원";
    const DEACTIVATE_INSERTS = "Deactivate all inserts", "모든 인서트 비활성화";
    const REACTIVATE_INSERTS = "Reactivate inserts", "인서트 다시 활성화";
    const APPLY_EQ = "Apply {channels} EQ", "{channels} EQ 적용";
    const DISCARD_EQ = "Discard {channels} EQ", "{channels} EQ 폐기";
    const ADD_INSERT = "Add insert", "인서트 추가";
    const REMOVE_INSERT = "Remove insert", "인서트 제거";
    const MOVE_INSERT = "Move insert", "인서트 이동";
    const CHANGE_INSTRUMENT = "Change instrument", "악기 교체";
    const EDIT_INSTRUMENT = "Edit instrument settings", "악기 설정 편집";
    const EDIT_INSERT = "Edit insert settings", "인서트 설정 편집";
    const ADD_RETURN = "Add FX return", "FX 리턴 추가";
    const REMOVE_RETURN = "Remove FX return", "FX 리턴 제거";
    const CONNECT_SEND = "Connect send", "센드 연결";
    const DISCONNECT_SEND = "Disconnect send", "센드 연결 해제";
    const EDIT_SEND_MODE = "Edit send mode", "센드 모드 편집";
    const ADD_GROUP = "Add group", "그룹 추가";
    const REMOVE_GROUP = "Remove group", "그룹 제거";
    const RENAME_GROUP = "Rename group", "그룹 이름 변경";
    const CHANGE_OUTPUT = "Change output", "출력 변경";
    const CHANGE_SIDECHAIN = "Change sidechain", "사이드체인 변경";
    const RESTORE_SOURCE = "Restore {label}", "{label} 복원";
    const RESTORE_CHANGES_ONE = "Restore 1 change from {label}", "{label}에서 변경 1개 복원";
    const RESTORE_CHANGES_MANY = "Restore {count} changes from {label}", "{label}에서 변경 {count}개 복원";
    const FREEZE = "Freeze", "프리즈";
    const UNFREEZE = "Unfreeze", "프리즈 해제";
    const BOUNCE_TRACKS = "Bounce to new track", "새 트랙으로 바운스";
    const BOUNCE_SELECTION = "Bounce selection", "선택 바운스";
    const PRINT_TRACKS = "{action} · {count} tracks", "{action} · 트랙 {count}개";
    const BRING_BARS = "Bring bars from {label}", "{label}에서 마디 가져오기";
    const TEMPO_EDIT = "Tempo · {before} → {after} BPM", "템포 · {before} → {after} BPM";
    const TEMPO_MAP_EDIT = "Edit tempo map", "템포 맵 편집";
    const METER_EDIT = "Edit time signature", "박자 편집";
    const MARKER_EDIT = "Edit markers", "마커 편집";
    const OVERLAPS_EDIT = "Change overlap playback", "겹친 오디오 재생 변경";
    const FIT_CLIP = "Fit audio to time", "오디오를 시간에 맞추기";
    const DETECT = "Detect file tempo", "파일 템포 감지";
    const EXTRACT = "Extract to tempo track", "템포 트랙으로 추출";
    const TRACK_TEMPO = "Change track tempo mode", "트랙 템포 추종 변경";
    const FILE_TEMPO = "Change file tempo", "파일 템포 변경";
    const CLIP_SPEED = "Change clip speed", "클립 재생 속도 변경";
    const STRETCH_NEW = "Change tempo matching for new tracks", "새 트랙의 템포 맞추기 변경";
    const IMPORT_TIMING = "Import MIDI with file timing", "파일 템포·박자로 MIDI 가져오기";
    const ADD_INSTRUMENT_TRACK = "Add instrument track · {track}", "악기 트랙 추가 · {track}";
    const EDIT_MIDI_CLIP = "Edit MIDI · {clip}", "MIDI 편집 · {clip}";
    const EDIT_MIDI_CLIPS = "Edit {count} MIDI clips", "MIDI 클립 {count}개 편집";
    const ADD_INSTRUMENT_TRACKS = "Add {count} instrument tracks", "악기 트랙 {count}개 추가";
    const ASSISTANT_CHANGES = "Apply assistant changes", "어시스턴트 변경 적용";
    const ADD_AUDIO_TRACK = "Add audio track · {track}", "오디오 트랙 추가 · {track}";
    const MORE_CLIPS = "{label} + {count} more", "{label} 외 {count}개";
    const REPLACED_CLIPS = "{label} · Replaced {count}", "{label} · {count}개 교체";
    const LOCATE_MEDIA = "Locate {file}", "{file} 찾기";
    const LOCATE_MEDIA_FILES = "Locate {count} files", "파일 {count}개 찾기";
    const COLLECT_MEDIA = "Collect {file}", "{file} 모으기";
    const COLLECT_MEDIA_FILES = "Collect {count} files", "파일 {count}개 모으기";
    const IMPORT_WAV = "Import WAV", "WAV 가져오기";
    const IMPORT_CLIP = "Import {clip}", "{clip} 가져오기";
    const IMPORT_FILES = "Import {count} WAV files · {track}", "WAV 파일 {count}개 가져오기 · {track}";
    const IMPORT_MORE = "Import {clip} + {count} more", "{clip} 외 {count}개 가져오기";
    const CLIP_MOVE = "Move", "이동";
    const CLIP_TRIM = "Trim", "트리밍";
    const CLIP_FADE = "Set fades", "페이드 설정";
    const CLIP_CROSSFADE = "Set crossfade", "크로스페이드 설정";
    const CLIP_SPLIT = "Split", "나누기";
    const CLIP_SPLIT_RANGE = "Split range", "범위 경계에서 나누기";
    const CLIP_DUPLICATE = "Duplicate", "복제";
    const CLIP_PASTE = "Paste", "붙여넣기";
    const CLIP_DELETE = "Delete", "삭제";
    const CLIP_RECORD = "Record take", "테이크 녹음";
    const CLIP_COMP = "Comp take", "테이크 컴핑";
}

/// The provider recorded for edits from an external tool.
pub(crate) const EXTERNAL_PROVIDER: &str = "mcp";
/// The provider recorded for edits an extension proposed. The author is its command key.
pub(crate) const EXTENSION_PROVIDER: &str = "foil-extension";

pub(crate) fn version_error(error: VersionError) -> Notice {
    match error {
        VersionError::InvalidName => INVALID_NAME,
        VersionError::DuplicateBranch => DUPLICATE_BRANCH,
        VersionError::MissingBranch => MISSING_BRANCH,
        VersionError::MissingCheckpoint => MISSING_CHECKPOINT,
        VersionError::Stale => STALE,
        VersionError::Demo => DEMO_UNVERSIONED,
        VersionError::Exhausted => VERSION_LIMIT,
        VersionError::Passage(error) => match error {
            PassageError::Empty => PASSAGE_EMPTY,
            PassageError::Track(_) => PASSAGE_TRACK_MISSING,
            PassageError::Automation(_) => PASSAGE_AUTOMATION,
            PassageError::Position => PASSAGE_POSITION,
        },
        VersionError::Blocked(_) => CHANGES_BLOCKED,
        VersionError::Unresolved(_) => CONFLICTS_UNRESOLVED,
    }
    .into()
}

pub(crate) fn checkpoint_label(locale: Locale, checkpoint: &Checkpoint) -> Cow<'_, str> {
    let name = checkpoint.label();
    let message = match checkpoint.reason() {
        VersionReason::Manual => return Cow::Borrowed(name),
        VersionReason::Merge => {
            return Cow::Owned(sentence!(locale, MERGE_NAMED, name));
        }
        VersionReason::BranchBase => BRANCH_BASE,
        VersionReason::BeforeSwitch => BEFORE_SWITCH,
        VersionReason::BeforeRestore => BEFORE_RESTORE,
        VersionReason::BeforeAgent => BEFORE_AGENT,
        VersionReason::BeforeMerge => BEFORE_MERGE,
        VersionReason::MergeSource => MERGED_VERSION,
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
        0 => NO_PARENT.in_locale(locale).into(),
        1 => sentence!(locale, PARENTS_ONE, label),
        _ => sentence!(locale, PARENTS_MANY, label),
    }
}

pub(crate) fn checkpoint_author(locale: Locale, author: &str) -> &str {
    if author == "Local" {
        LOCAL_AUTHOR.in_locale(locale)
    } else {
        author
    }
}

pub(crate) fn restore_scope(locale: Locale, label: &str, branch: &str) -> String {
    sentence!(locale, RESTORE_DETAIL, branch, label)
}

pub(crate) fn recovery_error(locale: Locale, path: &std::path::Path, error: &str) -> String {
    let path = display_path(path);
    sentence!(locale, RECOVERY_WRITE_FAILED, path, error)
}

pub(crate) fn repair_error(locale: Locale, path: &std::path::Path, error: &str) -> String {
    let path = display_path(path);
    sentence!(locale, RECOVERY_REPLACE_FAILED, path, error)
}

/// The routing edits of an approved mix.
fn routed(delta: &ApprovedDelta) -> impl Iterator<Item = &RoutingDelta> {
    delta.edits().iter().filter_map(|edit| match edit {
        Edit::Routing(delta) => Some(delta.as_ref()),
        _ => None,
    })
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
                    Edit::Approved(delta) => delta.midi().map_or_else(
                        || routed(delta).find_map(|delta| delta.find_channel(id)),
                        |delta| delta.channels().iter().find(|channel| channel.id() == id),
                    ),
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
                    Edit::Approved(delta) => routed(delta).find_map(|delta| delta.find_channel(id)),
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
                    Edit::Approved(delta) => {
                        routed(delta).find_map(|delta| delta.find_device_name(device))
                    }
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
                    Edit::Midi(delta) => delta
                        .before()
                        .iter()
                        .chain(delta.after())
                        .find(|clip| clip.id() == id),
                    Edit::Approved(delta) => {
                        let delta = delta.midi()?;
                        delta
                            .before()
                            .iter()
                            .chain(delta.after())
                            .find(|clip| clip.id() == id)
                    }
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

pub(crate) fn plugin_automation(locale: Locale, device: &str, parameter: &str) -> String {
    sentence!(locale, PLUGIN_AUTOMATION_EDIT, device, parameter)
}

pub(crate) fn description(locale: Locale, session: &Session, edit: &Edit) -> String {
    let name = |id| channel_name(session, id);
    match edit {
        Edit::Automation(delta) => match delta.param() {
            Param::Gain(id) => sentence!(locale, VOLUME_AUTOMATION_EDIT, channel = name(id)),
            Param::Pan(id) => sentence!(locale, PAN_AUTOMATION_EDIT, channel = name(id)),
            Param::Plugin { device, .. } => plugin_automation(
                locale,
                device_name(session, DeviceId::Plugin(device), locale),
                delta.parameter().map_or("", |parameter| parameter.name()),
            ),
            _ => unreachable!("only track lanes edit automation"),
        },
        Edit::Value { param, after, .. } => match *param {
            Param::Gain(id) => sentence!(
                locale,
                GAIN_EDIT,
                channel = name(id),
                value = format_args!("{after:.1}")
            ),
            Param::Pan(id) => sentence!(
                locale,
                PAN_EDIT,
                channel = name(id),
                value = format_args!("{after:.0}")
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
                SEND_PAN_EDIT,
                channel = name(id),
                target = name(to),
                value = format_args!("{after:.0}")
            ),
            Param::Velocity(clip) => sentence!(
                locale,
                VELOCITY_EDIT,
                clip = clip_name(session, clip),
                value = format_args!("{after:.0}")
            ),
            Param::ClipGain(clip) => sentence!(
                locale,
                CLIP_GAIN_EDIT,
                clip = clip_name(session, clip),
                value = format_args!("{after:.1}")
            ),
            Param::Plugin { .. } => unreachable!("only curves set plug-in parameters"),
            Param::Effect { .. } => unreachable!("effect values have their own edit"),
            Param::MasteringTarget => sentence!(
                locale,
                super::mastering::TARGET_EDIT,
                value = crate::analysis::decimal(f64::from(*after)).unwrap_or_default()
            ),
        },
        Edit::Effect(delta) => {
            let device = device_name(session, delta.device, locale);
            let mut changes = delta.changes();
            let single = match (changes.next(), changes.next()) {
                (Some((parameter, _, after)), None) => parameter
                    .description()
                    .ok()
                    .map(|description| (parameter, description, after)),
                _ => None,
            };
            match single {
                Some((parameter, description, after)) => {
                    match super::effects::mode_name(locale, parameter, after) {
                        Some(mode) => format!("{device} · {mode}"),
                        None => format!(
                            "{device} · {} {}",
                            description.name(),
                            super::adjustment::effect_value(parameter, after, true)
                        ),
                    }
                }
                None => sentence!(locale, EFFECT_SETTINGS_EDIT, device),
            }
        }
        Edit::Toggle { switch, .. } | Edit::Press { switch, .. } => {
            let off = matches!(
                edit,
                Edit::Toggle { before: true, .. } | Edit::Press { on: false, .. }
            );
            let state = if off { STATE_OFF } else { STATE_ON }.in_locale(locale);
            match *switch {
                Switch::Mute(id) | Switch::Open(id) => {
                    sentence!(locale, MUTE_EDIT, channel = name(id), state)
                }
                Switch::Solo(id) => sentence!(locale, SOLO_EDIT, channel = name(id), state),
                Switch::SoloSafe(id) => {
                    sentence!(locale, SOLO_SAFE_EDIT, channel = name(id), state)
                }
                Switch::Bypass(id, device) => sentence!(
                    locale,
                    BYPASS_EDIT,
                    channel = name(id),
                    device = device_name(session, device, locale),
                    state
                ),
            }
        }
        Edit::Switches { switches, on } => match (switches[0], *on) {
            (Switch::Mute(_), false) | (Switch::Open(_), true) => UNMUTE_ALL,
            (Switch::Mute(_), true) | (Switch::Open(_), false) => RESTORE_MUTES,
            (Switch::Solo(_), false) | (Switch::SoloSafe(_), true) => UNSOLO_ALL,
            (Switch::Solo(_), true) | (Switch::SoloSafe(_), false) => RESTORE_SOLOS,
            (Switch::Bypass(..), true) => DEACTIVATE_INSERTS,
            (Switch::Bypass(..), false) => REACTIVATE_INSERTS,
        }
        .in_locale(locale)
        .into(),
        Edit::Batch { status, changes } => {
            let names: Vec<_> = changes
                .iter()
                .flatten()
                .map(|change| name(change.proposal().channel))
                .collect();
            let channels = names.join(" + ");
            if *status == Status::Applied {
                sentence!(locale, APPLY_EQ, channels)
            } else {
                sentence!(locale, DISCARD_EQ, channels)
            }
        }
        Edit::Routing(delta) => {
            let channel = delta.channel().name();
            let command = match delta.action() {
                RoutingAction::Insert => ADD_INSERT,
                RoutingAction::Remove => REMOVE_INSERT,
                RoutingAction::Move => MOVE_INSERT,
                RoutingAction::SetInstrument => CHANGE_INSTRUMENT,
                RoutingAction::State if delta.is_instrument_state() => EDIT_INSTRUMENT,
                RoutingAction::State => EDIT_INSERT,
                RoutingAction::AddReturn => ADD_RETURN,
                RoutingAction::RemoveReturn => REMOVE_RETURN,
                RoutingAction::Connect => CONNECT_SEND,
                RoutingAction::Disconnect => DISCONNECT_SEND,
                RoutingAction::SendMode => EDIT_SEND_MODE,
                RoutingAction::AddGroup => ADD_GROUP,
                RoutingAction::RemoveGroup => REMOVE_GROUP,
                RoutingAction::RenameGroup => RENAME_GROUP,
                RoutingAction::SetOutput => CHANGE_OUTPUT,
                RoutingAction::SetSidechain => CHANGE_SIDECHAIN,
                RoutingAction::Mastering => {
                    let message = if delta.mastering_on() {
                        super::mastering::TURNED_ON
                    } else {
                        super::mastering::TURNED_OFF
                    };
                    return message.in_locale(locale).into();
                }
            }
            .in_locale(locale);
            // A sidechain's target is its source; the row names the effect that changed.
            if let Some(target) = delta
                .target()
                .filter(|_| delta.action() != RoutingAction::SetSidechain)
            {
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
                RestoreScope::Song => sentence!(locale, RESTORE_SOURCE, label),
                RestoreScope::Changes(1) => sentence!(locale, RESTORE_CHANGES_ONE, label),
                RestoreScope::Changes(count) => {
                    sentence!(locale, RESTORE_CHANGES_MANY, count, label)
                }
                RestoreScope::Passage => sentence!(locale, BRING_BARS, label),
                RestoreScope::Merge => sentence!(locale, MERGE_NAMED, name = label),
            }
        }
        Edit::Print(delta) => {
            let action = match delta.action() {
                PrintAction::Freeze => FREEZE,
                PrintAction::Unfreeze => UNFREEZE,
                PrintAction::BounceTracks => BOUNCE_TRACKS,
                PrintAction::BounceSelection => BOUNCE_SELECTION,
                PrintAction::MuteParts => super::print::MUTE_PARTS,
                PrintAction::UnmuteParts => super::print::UNMUTE_PARTS,
            }
            .in_locale(locale);
            match delta.tracks() {
                [track] => {
                    let name = delta.channel(*track).map_or("—", Channel::name);
                    format!("{action} · {name}")
                }
                tracks => sentence!(locale, PRINT_TRACKS, action, count = tracks.len()),
            }
        }
        Edit::Tempo(delta) | Edit::Markers(delta) if delta.action() == TimingAction::Import => {
            IMPORT_TIMING.in_locale(locale).into()
        }
        Edit::Tempo(delta) if delta.action() == TimingAction::Extract => {
            EXTRACT.in_locale(locale).into()
        }
        Edit::Tempo(delta) if matches!(delta.action(), TimingAction::Meter) => {
            METER_EDIT.in_locale(locale).into()
        }
        Edit::Tempo(delta) => {
            let (before, after) = delta.tempo();
            let (before, after) = (before.initial_rate(), after.initial_rate());
            // A later point can change while the song still starts at the same tempo.
            if before == after {
                TEMPO_MAP_EDIT.in_locale(locale).into()
            } else {
                sentence!(
                    locale,
                    TEMPO_EDIT,
                    before = before.bpm(),
                    after = after.bpm()
                )
            }
        }
        Edit::Markers(_) => MARKER_EDIT.in_locale(locale).into(),
        Edit::AudioTiming(delta) => match delta.action() {
            TimingAction::TrackMode => TRACK_TEMPO,
            TimingAction::FitClip => FIT_CLIP,
            TimingAction::Detect => DETECT,
            TimingAction::File => FILE_TEMPO,
            TimingAction::Speed => CLIP_SPEED,
            TimingAction::StretchNewTracks => STRETCH_NEW,
            TimingAction::PlayOverlaps => OVERLAPS_EDIT,
            TimingAction::Tempo
            | TimingAction::Extract
            | TimingAction::Meter
            | TimingAction::Markers
            | TimingAction::Import => unreachable!("song timing edit"),
        }
        .in_locale(locale)
        .into(),
        Edit::Midi(delta) => {
            if let Some(track) = delta.recording_track() {
                return format!(
                    "{} · {}",
                    clip_action(locale, ClipAction::Record),
                    name(track)
                );
            }
            let label = match delta.channels() {
                [track] => sentence!(locale, ADD_INSTRUMENT_TRACK, track = track.name()),
                [] => match delta.after() {
                    [clip] => sentence!(locale, EDIT_MIDI_CLIP, clip = clip.name()),
                    clips => sentence!(locale, EDIT_MIDI_CLIPS, count = clips.len()),
                },
                tracks => sentence!(locale, ADD_INSTRUMENT_TRACKS, count = tracks.len()),
            };
            let (before, after) = delta.tempo();
            if before != after {
                format!(
                    "{label} · {} → {} BPM",
                    before.initial_rate().bpm(),
                    after.initial_rate().bpm()
                )
            } else {
                label
            }
        }
        Edit::Approved(delta) => {
            let author = delta.record().attribution();
            if author.provider() == EXTERNAL_PROVIDER {
                super::external::applied(locale, author.author())
            } else if author.provider() == EXTENSION_PROVIDER {
                super::extensions::review::applied(locale, author.author())
            } else {
                ASSISTANT_CHANGES.in_locale(locale).into()
            }
        }
        Edit::AddAudioTrack(channel) => {
            sentence!(locale, ADD_AUDIO_TRACK, track = channel.name())
        }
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
                    label = sentence!(locale, MORE_CLIPS, label, count = others.len());
                }
            }
            if delta.replacement_count() > 0 {
                label = sentence!(
                    locale,
                    REPLACED_CLIPS,
                    label,
                    count = delta.replacement_count()
                );
            }
            label
        }
        Edit::Relink(delta) => {
            use foil_project::session::media::RelinkAction;
            match delta.changes() {
                [(before, _)] => {
                    let file = crate::messages::import::file_name(before.fingerprint().path());
                    match delta.action() {
                        RelinkAction::Locate => sentence!(locale, LOCATE_MEDIA, file),
                        RelinkAction::Collect => sentence!(locale, COLLECT_MEDIA, file),
                    }
                }
                _ => {
                    let count = delta.count();
                    match delta.action() {
                        RelinkAction::Locate => sentence!(locale, LOCATE_MEDIA_FILES, count),
                        RelinkAction::Collect => sentence!(locale, COLLECT_MEDIA_FILES, count),
                    }
                }
            }
        }
        Edit::Import(delta) => {
            let clips = delta.clips();
            let Some(first) = clips.first() else {
                return IMPORT_WAV.in_locale(locale).into();
            };
            let destination = delta.channels().first().map(Channel::name);
            if clips.len() == 1 {
                sentence!(locale, IMPORT_CLIP, clip = first.name())
            } else if let Some(track) = destination.filter(|_| delta.channels().len() == 1) {
                sentence!(locale, IMPORT_FILES, count = clips.len(), track)
            } else {
                sentence!(
                    locale,
                    IMPORT_MORE,
                    clip = first.name(),
                    count = clips.len() - 1
                )
            }
        }
    }
}

fn clip_action(locale: Locale, action: ClipAction) -> &'static str {
    match action {
        ClipAction::Move => CLIP_MOVE,
        ClipAction::Trim => CLIP_TRIM,
        ClipAction::Fade => CLIP_FADE,
        ClipAction::Crossfade => CLIP_CROSSFADE,
        ClipAction::Split => CLIP_SPLIT,
        ClipAction::SplitRange => CLIP_SPLIT_RANGE,
        ClipAction::Duplicate => CLIP_DUPLICATE,
        ClipAction::Paste => CLIP_PASTE,
        ClipAction::Delete => CLIP_DELETE,
        ClipAction::Record => CLIP_RECORD,
        ClipAction::Comp => CLIP_COMP,
    }
    .in_locale(locale)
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
