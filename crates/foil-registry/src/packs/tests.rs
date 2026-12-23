use std::fs;
use std::io::{self, Cursor, Write};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::*;

// The documented example: `docs/extensions.md` and `docs/customization.md`.
const COLORS: &str = r#"{
  "id": "studio.colors",
  "name": "Studio Colors",
  "version": "1.0.0",
  "apiVersion": 1,
  "contributes": {
    "themes": [{ "id": "slate", "label": "Slate", "path": "themes/slate.json" }],
    "languages": [{ "locale": "fr", "path": "messages/fr.json" }]
  }
}"#;
const SLATE: &str = r##"{"base":"dark","colors":{"--bg":"#15171C"}}"##;
const FRENCH: &str = r#"{"transport.play":"Lire"}"#;

fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, contents) in files {
        writer.start_file(*name, options).unwrap();
        writer.write_all(contents.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn colors_with(manifest: &str, slate: &str, french: &str) -> Vec<u8> {
    zip(&[
        (MANIFEST, manifest),
        ("themes/slate.json", slate),
        ("messages/fr.json", french),
    ])
}

fn colors() -> Vec<u8> {
    colors_with(COLORS, SLATE, FRENCH)
}

/// Rewrites the uncompressed size that the central directory declares for `name`.
fn declare_size(archive: &mut [u8], name: &str, size: u32) {
    let header = (0..archive.len())
        .find(|&at| {
            archive[at..].starts_with(b"PK\x01\x02")
                && archive[at + 46..].starts_with(name.as_bytes())
        })
        .unwrap();
    archive[header + 24..header + 28].copy_from_slice(&size.to_le_bytes());
}

fn rename_everywhere(archive: &mut [u8], from: &str, to: &str) {
    assert_eq!(from.len(), to.len());
    for at in 0..=archive.len() - from.len() {
        if archive[at..].starts_with(from.as_bytes()) {
            archive[at..at + to.len()].copy_from_slice(to.as_bytes());
        }
    }
}

fn bad_field(file: &str, field: &'static str) -> PackError {
    PackError::Field {
        file: file.into(),
        field,
    }
}

fn bad_file(file: &str) -> PackError {
    PackError::File { file: file.into() }
}

#[test]
fn documented_example_reads() {
    let pack = Pack::read(&colors()).unwrap();
    assert_eq!(
        pack,
        Pack {
            id: "studio.colors".into(),
            name: "Studio Colors".into(),
            version: "1.0.0".into(),
            languages: vec![Language {
                locale: "fr".into(),
                path: "messages/fr.json".into(),
                messages: [("transport.play".into(), "Lire".into())].into(),
            }],
            themes: vec![Theme {
                id: "slate".into(),
                label: "Slate".into(),
                path: "themes/slate.json".into(),
                base: Base::Dark,
                colors: Colors {
                    bg: Some(0x15171C),
                    ..Colors::default()
                },
            }],
        }
    );
}

#[test]
fn language_tags_are_lowercased_and_messages_keep_newlines() {
    let manifest = COLORS.replace(r#""fr""#, r#""fr-CA""#);
    let pack = Pack::read(&colors_with(&manifest, SLATE, r#"{"a.b":"un\ndeux"}"#)).unwrap();
    assert_eq!(pack.languages[0].locale, "fr-ca");
    assert_eq!(pack.languages[0].messages["a.b"], "un\ndeux");
}

#[test]
fn damaged_or_foreign_archives_are_rejected() {
    let whole = colors();
    assert_eq!(
        Pack::read(&whole[..whole.len() - 10]),
        Err(PackError::Archive)
    );
    assert_eq!(Pack::read(b"not a zip"), Err(PackError::Archive));
    assert_eq!(
        Pack::read(&zip(&[("themes/slate.json", SLATE)])),
        Err(PackError::MissingManifest)
    );
    assert_eq!(
        Pack::read(&zip(&[("pack/foil-extension.json", COLORS)])),
        Err(PackError::MissingManifest)
    );

    let mut twice = zip(&[
        (MANIFEST, COLORS),
        ("themes/slate.json", SLATE),
        ("messages/fr.json", FRENCH),
        ("messages/de.json", FRENCH),
    ]);
    rename_everywhere(&mut twice, "messages/de.json", "messages/fr.json");
    assert_eq!(Pack::read(&twice), Err(PackError::Archive));

    assert_eq!(
        Pack::read(&zip(&[(MANIFEST, COLORS), ("themes/slate.json", SLATE)])),
        Err(bad_file("messages/fr.json"))
    );
    assert_eq!(
        Pack::read(&colors_with(COLORS, "{\"base\":", FRENCH)),
        Err(bad_file("themes/slate.json"))
    );
}

#[test]
fn size_and_count_limits_apply_to_actual_bytes() {
    assert_eq!(
        Pack::read(&vec![0; MAX_ARCHIVE_BYTES + 1]),
        Err(PackError::TooLarge)
    );

    let names: Vec<String> = (0..MAX_ENTRIES).map(|n| format!("extra/{n}")).collect();
    let mut files = vec![(MANIFEST, COLORS)];
    files.extend(names.iter().map(|name| (name.as_str(), "")));
    assert_eq!(Pack::read(&zip(&files)), Err(PackError::TooLarge));

    // Valid JSON, so only the size limit can refuse it.
    let padded = format!("{FRENCH}{}", " ".repeat(MAX_RESOURCE_BYTES as usize));
    let honest = colors_with(COLORS, SLATE, &padded);
    assert_eq!(Pack::read(&honest), Err(bad_file("messages/fr.json")));

    let mut understated = honest;
    declare_size(&mut understated, "messages/fr.json", FRENCH.len() as u32);
    assert_eq!(Pack::read(&understated), Err(bad_file("messages/fr.json")));

    // Within the limit, yet longer than the archive claims.
    let mut longer = colors();
    declare_size(&mut longer, "messages/fr.json", 2);
    assert_eq!(Pack::read(&longer), Err(bad_file("messages/fr.json")));

    let manifest = format!("{COLORS}{}", " ".repeat(MAX_MANIFEST_BYTES as usize));
    assert_eq!(
        Pack::read(&colors_with(&manifest, SLATE, FRENCH)),
        Err(bad_file(MANIFEST))
    );
}

#[test]
fn manifests_that_are_newer_run_code_or_break_a_rule_are_rejected() {
    let change = |from: &str, to: &str| {
        assert!(COLORS.contains(from), "{from}");
        Pack::read(&colors_with(&COLORS.replace(from, to), SLATE, FRENCH))
    };
    let top = r#""apiVersion": 1,"#;
    let contributes = r#""contributes": {"#;

    assert_eq!(
        change(top, r#""apiVersion": 2, "future": true,"#),
        Err(PackError::ApiVersion(2))
    );
    assert_eq!(change(top, ""), Err(bad_field(MANIFEST, "apiVersion")));
    for code in [r#""main": "main.js","#, r#""permissions": [],"#] {
        assert_eq!(
            change(top, &format!("{top} {code}")),
            Err(PackError::RunsCode),
            "{code}"
        );
    }
    for code in ["commands", "menus", "views"] {
        assert_eq!(
            change(contributes, &format!("{contributes} \"{code}\": [],")),
            Err(PackError::RunsCode),
            "{code}"
        );
    }
    assert_eq!(
        change(top, &format!("{top} \"homepage\": \"x\",")),
        Err(bad_field(MANIFEST, "structure"))
    );
    for id in ["con.pack", "lpt1.pack", "Studio.colors", "studio", "a.b.c"] {
        assert_eq!(
            change("studio.colors", id),
            Err(bad_field(MANIFEST, "id")),
            "{id}"
        );
    }
    assert_eq!(
        change("Studio Colors", "Studio\\tColors"),
        Err(bad_field(MANIFEST, "name"))
    );
    assert_eq!(change("1.0.0", "1.0"), Err(bad_field(MANIFEST, "version")));
    for path in [
        "../x.json",
        "/themes/slate.json",
        "themes\\\\slate.json",
        "C:/x.json",
    ] {
        assert_eq!(
            change("themes/slate.json", path),
            Err(bad_field(MANIFEST, "path")),
            "{path}"
        );
    }
    assert_eq!(
        Pack::read(&zip(&[(
            MANIFEST,
            r#"{"id":"a.b","name":"Empty","version":"1.0.0","apiVersion":1,"contributes":{}}"#
        )])),
        Err(bad_field(MANIFEST, "contributes"))
    );
}

#[test]
fn repeated_language_or_theme_ids_are_rejected() {
    let themes = COLORS.replace(
        r#""themes": ["#,
        r#""themes": [{ "id": "slate", "label": "Other", "path": "themes/slate.json" },"#,
    );
    assert_eq!(
        Pack::read(&colors_with(&themes, SLATE, FRENCH)),
        Err(bad_field(MANIFEST, "id"))
    );
    let languages = COLORS.replace(
        r#""languages": ["#,
        r#""languages": [{ "locale": "FR", "path": "messages/fr.json" },"#,
    );
    assert_eq!(
        Pack::read(&colors_with(&languages, SLATE, FRENCH)),
        Err(bad_field(MANIFEST, "locale"))
    );
}

#[test]
fn theme_and_message_values_outside_the_rules_are_rejected() {
    let theme = |slate: &str| Pack::read(&colors_with(COLORS, slate, FRENCH));
    let file = "themes/slate.json";
    assert_eq!(
        theme(r##"{"base":"dark","colors":{"--text":"#FFFFFF"}}"##),
        Err(bad_field(file, "colors"))
    );
    for color in ["#FFF", "15171C", "#15171CFF", "#+5171C"] {
        assert_eq!(
            theme(&format!(
                r#"{{"base":"dark","colors":{{"--bg":"{color}"}}}}"#
            )),
            Err(bad_field(file, "--bg")),
            "{color}"
        );
    }
    assert_eq!(theme(r#"{"base":"sepia"}"#), Err(bad_field(file, "base")));

    let long = format!(r#"{{"a":"{}"}}"#, "가".repeat(MAX_MESSAGE_CHARS + 1));
    for french in [r#"{"a":""}"#, r#"{"a":"x\ty"}"#, r#"{"a":1}"#, &long] {
        assert_eq!(
            Pack::read(&colors_with(COLORS, SLATE, french)),
            Err(bad_field("messages/fr.json", "message")),
            "{french}"
        );
    }
    // The limit counts characters, not bytes.
    let longest = format!(r#"{{"a":"{}"}}"#, "가".repeat(MAX_MESSAGE_CHARS));
    assert!(Pack::read(&colors_with(COLORS, SLATE, &longest)).is_ok());
}

/// Installs only what reads, as the app does.
fn offer(store: &PackStore, archive: &[u8]) {
    if let Ok(pack) = Pack::read(archive) {
        store.install(&pack, archive).unwrap();
    }
}

fn versions(store: &PackStore) -> Vec<(String, String)> {
    store
        .list()
        .unwrap()
        .into_iter()
        .map(|stored| (stored.id, stored.pack.unwrap().version))
        .collect()
}

#[test]
fn packs_install_replace_and_remove() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("extensions");
    let store = PackStore::new(dir.clone());
    assert!(store.list().unwrap().is_empty());
    store.remove("studio.colors").unwrap();

    offer(&store, &colors());
    let other = COLORS.replace("studio.colors", "another.pack");
    offer(&store, &colors_with(&other, SLATE, FRENCH));
    assert_eq!(
        versions(&store),
        [
            ("another.pack".into(), "1.0.0".into()),
            ("studio.colors".into(), "1.0.0".into()),
        ]
    );

    offer(&store, &colors_with(COLORS, "{", FRENCH));
    assert_eq!(
        fs::read(dir.join("studio.colors.foil-ext")).unwrap(),
        colors()
    );

    let newer = COLORS.replace("1.0.0", "1.1.0");
    offer(&store, &colors_with(&newer, SLATE, FRENCH));
    assert_eq!(
        versions(&store)[1],
        ("studio.colors".into(), "1.1.0".into())
    );

    store.remove("studio.colors").unwrap();
    store.remove("studio.colors").unwrap();
    assert_eq!(versions(&store), [("another.pack".into(), "1.0.0".into())]);
}

#[test]
fn stored_files_are_checked_again_and_others_are_ignored() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::write(dir.join("studio.renamed.foil-ext"), colors()).unwrap();
    fs::write(
        dir.join("studio.huge.foil-ext"),
        vec![0; MAX_ARCHIVE_BYTES * 2],
    )
    .unwrap();
    fs::write(dir.join("studio.broken.foil-ext"), b"PK").unwrap();
    fs::write(dir.join("notes.txt"), b"").unwrap();
    fs::write(dir.join("Studio.Colors.foil-ext"), colors()).unwrap();
    fs::write(dir.join("con.pack.foil-ext.bak"), colors()).unwrap();
    fs::create_dir(dir.join("studio.folder.foil-ext")).unwrap();

    let found: Vec<_> = PackStore::new(dir.to_path_buf())
        .list()
        .unwrap()
        .into_iter()
        .map(|stored| (stored.id, stored.pack.unwrap_err()))
        .collect();
    assert_eq!(
        found,
        [
            ("studio.broken".into(), PackError::Archive),
            ("studio.huge".into(), PackError::TooLarge),
            ("studio.renamed".into(), bad_field(MANIFEST, "id")),
        ]
    );
}

#[test]
fn ids_cannot_reach_outside_the_folder() {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("keep.me.foil-ext");
    fs::write(&outside, b"mine").unwrap();
    let store = PackStore::new(root.path().join("extensions"));
    let mut pack = Pack::read(&colors()).unwrap();
    pack.id = "../keep.me".into();

    for result in [store.remove("../keep.me"), store.install(&pack, &colors())] {
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }
    assert_eq!(fs::read(outside).unwrap(), b"mine");
}
