use super::{Locale, Message, catalog, sentence};

use foil_registry::packs::PackError;

use crate::preferences::PackProblem;

catalog! { "extensions":
    pub(crate) const OPEN = "Extensions…", "확장…";
    pub(crate) const TITLE = "Extensions", "확장";
    pub(crate) const INSTALL_FROM_FILE = "Install from File…", "파일에서 설치…";
    pub(crate) const PICKER = "Choose an extension", "확장 파일 선택";
    pub(crate) const INSTALL = "Install", "설치";
    pub(crate) const REMOVE = "Remove", "제거";
    pub(crate) const EMPTY = "No extensions installed.", "설치된 확장이 없습니다.";
    pub(crate) const WHERE_TO_CHOOSE =
        "Choose an installed language in General and an installed theme in Display.",
        "설치한 언어는 일반에서, 테마는 화면에서 선택하세요.";
    pub(crate) const FILE = "File", "파일";
    pub(crate) const NAME = "Name", "이름";
    pub(crate) const VERSION = "Version", "버전";
    pub(crate) const CONTENTS = "Contents", "내용";
    pub(crate) const LANGUAGES_ONE = "1 language", "언어 1개";
    pub(crate) const LANGUAGES_MANY = "{count} languages", "언어 {count}개";
    pub(crate) const THEMES_ONE = "1 theme", "테마 1개";
    pub(crate) const THEMES_MANY = "{count} themes", "테마 {count}개";
    pub(crate) const DARK_THEME = "Dark theme", "어두운 테마";
    pub(crate) const LIGHT_THEME = "Light theme", "밝은 테마";
    pub(crate) const BUILT_IN_THEME = "Built-in", "내장";
}

// A pack must not be able to describe its own origin, permissions or failures.
pub(crate) const ID: Message = Message::new("ID", "ID");
pub(crate) const SOURCE: Message = Message::new("Source", "출처");
pub(crate) const NOT_VERIFIED: Message = Message::new("Not verified", "확인되지 않음");
pub(crate) const PERMISSIONS: Message = Message::new("Permissions", "권한");
pub(crate) const NO_PERMISSIONS: Message = Message::new("None", "없음");
pub(crate) const REPLACES: Message = Message::new("Replaces", "교체");

pub(crate) fn contents(locale: Locale, languages: usize, themes: usize) -> String {
    let languages = match languages {
        0 => None,
        1 => Some(LANGUAGES_ONE.in_locale(locale).to_owned()),
        count => Some(sentence!(locale, LANGUAGES_MANY, count)),
    };
    let themes = match themes {
        0 => None,
        1 => Some(THEMES_ONE.in_locale(locale).to_owned()),
        count => Some(sentence!(locale, THEMES_MANY, count)),
    };
    [languages, themes]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(crate) fn replaces(locale: Locale, version: &str) -> String {
    sentence!(locale, "Version {version}", "버전 {version}")
}

pub(crate) fn language_fallback(locale: Locale, name: &str) -> String {
    sentence!(
        locale,
        "“{name}” can’t be used. Foil is using its built-in language.",
        "‘{name}’ 팩을 쓸 수 없어 내장 언어로 표시합니다."
    )
}

pub(crate) fn theme_fallback(locale: Locale, name: &str) -> String {
    sentence!(
        locale,
        "“{name}” can’t be used. Foil is using its built-in theme.",
        "‘{name}’ 팩을 쓸 수 없어 내장 테마로 표시합니다."
    )
}

pub(crate) fn pack_error(locale: Locale, error: &PackError) -> String {
    match error {
        PackError::TooLarge => sentence!(
            locale,
            "The file is larger than 4 MiB or contains more than 64 files.",
            "파일이 4 MiB보다 크거나 64개가 넘는 파일을 담고 있습니다."
        ),
        PackError::Archive => sentence!(
            locale,
            "This isn’t a readable .foil-ext file. Download it again or ask its creator.",
            "읽을 수 있는 .foil-ext 파일이 아닙니다. 다시 내려받거나 제작자에게 문의하세요."
        ),
        PackError::MissingManifest => sentence!(
            locale,
            "The file has no foil-extension.json at its top level.",
            "파일의 최상위에 foil-extension.json이 없습니다."
        ),
        PackError::ApiVersion(version) => sentence!(
            locale,
            "foil-extension.json needs apiVersion {version}. This version of Foil supports 1.",
            "foil-extension.json의 apiVersion이 {version}입니다. 이 버전의 Foil은 1만 지원합니다."
        ),
        PackError::RunsCode => sentence!(
            locale,
            "This extension runs code or asks for permissions. Foil can install only language and theme packs.",
            "코드를 실행하거나 권한을 요구하는 확장입니다. 언어 팩과 테마 팩만 설치할 수 있습니다."
        ),
        PackError::Field { file, field } => sentence!(
            locale,
            "{file}: “{field}” is missing or invalid.",
            "{file}: ‘{field}’ 값이 없거나 잘못되었습니다."
        ),
        PackError::File { file } => sentence!(
            locale,
            "{file} is missing, damaged or too large.",
            "{file} 파일이 없거나 손상되었거나 너무 큽니다."
        ),
    }
}

pub(crate) fn problem(locale: Locale, problem: &PackProblem) -> String {
    match problem {
        PackProblem::Pack(error) => pack_error(locale, error),
        PackProblem::Placeholders { file, key } => sentence!(
            locale,
            "{file}: “{key}” must keep the same {{placeholders}} as the original text.",
            "{file}: ‘{key}’에는 원문과 같은 {{자리표시자}}가 있어야 합니다."
        ),
        PackProblem::Contrast { file, token } => sentence!(
            locale,
            "{file}: “{token}” makes text, status colors or control edges too hard to see.",
            "{file}: ‘{token}’ 색 때문에 글자나 상태 색, 컨트롤 경계가 잘 보이지 않습니다."
        ),
        PackProblem::Read(error) => sentence!(
            locale,
            "Couldn’t read the file. Check that it’s accessible and try again.\n{error}",
            "파일을 읽을 수 없습니다. 접근할 수 있는지 확인한 뒤 다시 시도하세요.\n{error}"
        ),
        PackProblem::List(error) => sentence!(
            locale,
            "Couldn’t read the extensions folder.\n{error}",
            "확장 폴더를 읽을 수 없습니다.\n{error}"
        ),
        PackProblem::Write(error) => sentence!(
            locale,
            "Couldn’t change the installed extensions. Check that the folder is writable and try again.\n{error}",
            "설치된 확장을 바꿀 수 없습니다. 폴더에 쓸 수 있는지 확인한 뒤 다시 시도하세요.\n{error}"
        ),
        PackProblem::NoFolder => sentence!(
            locale,
            "Foil’s extensions folder is unavailable. Check your system’s user data folder and restart Foil.",
            "Foil 확장 폴더에 접근할 수 없습니다. 시스템의 사용자 데이터 폴더를 확인하고 Foil을 다시 시작하세요."
        ),
        PackProblem::Picker(error) => sentence!(
            locale,
            "Couldn’t open the file picker.\n{error}",
            "파일 선택기를 열 수 없습니다.\n{error}"
        ),
    }
}
