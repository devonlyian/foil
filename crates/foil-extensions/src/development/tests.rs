use std::fs;
use std::path::{Path, PathBuf};

use super::{Development, DevelopmentError};

const MANIFEST: &str = r#"{"id":"studio.transpose","name":"Transpose","version":"1.0.0",
"apiVersion":1,"main":"main.js","permissions":["edits.propose"],
"contributes":{"commands":[{"id":"upOctave","titleKey":"up"}]}}"#;
const MAIN: &str = "export function activate() {}";
const TITLES: &str = r#"{"up":"Up an octave"}"#;

/// A valid tool folder at `<temp>/tool`, leaving `<temp>` for things outside it.
fn folder() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("tool");
    write_package(&root);
    (temp, root)
}

fn write_package(root: &Path) {
    fs::create_dir_all(root.join("l10n")).unwrap();
    fs::write(root.join("foil-extension.json"), MANIFEST).unwrap();
    fs::write(root.join("main.js"), MAIN).unwrap();
    fs::write(root.join("l10n/en.json"), TITLES).unwrap();
}

#[test]
fn digest_follows_package_bytes_only() {
    let (_temp, root) = folder();
    let development = Development::open(&root).unwrap();
    let first = development.snapshot().unwrap();

    fs::write(root.join(".env"), "secret").unwrap();
    fs::write(root.join("l10n/fr.json"), "not read").unwrap();
    // Editors save by renaming over the file, which keeps the folder's identity.
    fs::write(root.join("main.tmp"), MAIN).unwrap();
    fs::rename(root.join("main.tmp"), root.join("main.js")).unwrap();
    assert_eq!(development.snapshot().unwrap().digest, first.digest);

    fs::write(root.join("l10n/ko.json"), r#"{"up":"한 옥타브 위"}"#).unwrap();
    let translated = development.snapshot().unwrap();
    assert_ne!(translated.digest, first.digest);
    assert_eq!(translated.package.commands()[0].title("ko"), "한 옥타브 위");

    fs::write(root.join("main.js"), "export function activate(foil) {}").unwrap();
    assert_ne!(development.snapshot().unwrap().digest, translated.digest);
}

#[test]
fn each_opening_is_a_new_source() {
    let (_temp, root) = folder();
    let first = Development::open(&root).unwrap();
    let second = Development::open(&root).unwrap();
    assert_ne!(first.source(), second.source());
}

#[test]
fn oversized_and_incomplete_packages_are_rejected() {
    let (_temp, root) = folder();
    let development = Development::open(&root).unwrap();

    fs::write(root.join("main.js"), " ".repeat(1024 * 1024) + "x").unwrap();
    assert!(matches!(
        development.snapshot(),
        Err(DevelopmentError::Package(_))
    ));

    fs::write(root.join("main.js"), MAIN).unwrap();
    fs::remove_dir_all(root.join("l10n")).unwrap();
    assert!(matches!(
        development.snapshot(),
        Err(DevelopmentError::Package(_))
    ));
}

#[test]
fn a_folder_in_place_of_a_file_is_rejected() {
    let (_temp, root) = folder();
    fs::remove_file(root.join("main.js")).unwrap();
    fs::create_dir(root.join("main.js")).unwrap();
    let error = Development::open(&root).unwrap().snapshot().unwrap_err();
    assert_eq!(error, DevelopmentError::Unsafe { file: "main.js" });
}

#[test]
fn a_hard_linked_file_is_rejected() {
    let (temp, root) = folder();
    fs::hard_link(root.join("main.js"), temp.path().join("other.js")).unwrap();
    let error = Development::open(&root).unwrap().snapshot().unwrap_err();
    assert_eq!(error, DevelopmentError::Unsafe { file: "main.js" });
}

#[test]
fn a_removed_or_replaced_folder_is_not_the_same_folder() {
    let (temp, root) = folder();
    let development = Development::open(&root).unwrap();

    fs::rename(&root, temp.path().join("moved")).unwrap();
    assert_eq!(development.identity(), Err(DevelopmentError::RootChanged));

    write_package(&root);
    assert_eq!(
        development.snapshot().unwrap_err(),
        DevelopmentError::RootChanged
    );
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    use super::*;

    #[test]
    fn linked_files_and_folders_are_rejected() {
        for (name, file) in [
            ("foil-extension.json", "foil-extension.json"),
            ("main.js", "main.js"),
            ("l10n", "l10n"),
            ("l10n/en.json", "l10n/en.json"),
        ] {
            let (temp, root) = folder();
            let outside = temp.path().join("outside");
            fs::rename(root.join(name), &outside).unwrap();
            symlink(&outside, root.join(name)).unwrap();
            let error = Development::open(&root).unwrap().snapshot().unwrap_err();
            assert_eq!(error, DevelopmentError::Unsafe { file }, "{name}");
        }
    }

    #[test]
    fn a_linked_root_is_rejected() {
        let (temp, root) = folder();
        let link = temp.path().join("link");
        symlink(&root, &link).unwrap();
        assert_eq!(
            Development::open(&link).unwrap_err(),
            DevelopmentError::Unsafe { file: "." }
        );

        let development = Development::open(&root).unwrap();
        fs::rename(&root, temp.path().join("moved")).unwrap();
        symlink(temp.path().join("moved"), &root).unwrap();
        assert_eq!(development.identity(), Err(DevelopmentError::RootChanged));
    }

    #[test]
    fn a_named_pipe_is_rejected_without_waiting_for_a_writer() {
        let (_temp, root) = folder();
        fs::remove_file(root.join("main.js")).unwrap();
        let made = Command::new("mkfifo").arg(root.join("main.js")).status();
        assert!(made.unwrap().success());
        let error = Development::open(&root).unwrap().snapshot().unwrap_err();
        assert_eq!(error, DevelopmentError::Unsafe { file: "main.js" });
    }
}

#[cfg(windows)]
#[test]
fn a_junction_is_rejected() {
    let (temp, root) = folder();
    let outside = temp.path().join("outside");
    fs::rename(root.join("l10n"), &outside).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(root.join("l10n"))
        .arg(&outside)
        .status();
    assert!(made.unwrap().success());
    assert!(Development::open(&root).unwrap().snapshot().is_err());
}
