//! Installs the test plug-ins into a folder of a test's own.
//!
//! `cargo test -p foil-gpui` builds the plug-ins too. To run only one test file, first run
//! `cargo build -p foil-gpui --example clap_fixture`: naming one test target skips examples.

use std::path::{Path, PathBuf};

/// Makes a plug-in file, or on macOS a bundle, as an installer would leave it.
pub fn install(folder: &Path, name: &str) -> PathBuf {
    let app = Path::new(env!("CARGO_BIN_EXE_foil-app"));
    let library = app.with_file_name("examples").join(format!(
        "{}clap_fixture{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let bundle = folder.join(name).with_extension("clap");
    let target = if cfg!(target_os = "macos") {
        let contents = bundle.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>"#,
                "<key>CFBundleExecutable</key><string>fixture</string>",
                "<key>CFBundleIdentifier</key><string>org.foil.fixture</string>",
                "<key>CFBundlePackageType</key><string>BNDL</string></dict></plist>",
            ),
        )
        .unwrap();
        contents.join("MacOS").join("fixture")
    } else {
        bundle.clone()
    };
    std::fs::copy(&library, target).unwrap_or_else(|error| {
        panic!(
            "{}: {error}. Run `cargo build -p foil-gpui --example clap_fixture`",
            library.display()
        )
    });
    bundle
}
