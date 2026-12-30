fn main() {
    println!("cargo:rerun-if-changed=src/plugin/host.m");
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut host = cc::Build::new();
        host.file("src/plugin/host.m")
            .flags(["-fobjc-arc", "-fblocks"]);
        if std::env::var_os("CARGO_FEATURE_TEST_SUPPORT").is_some() {
            host.define("FOIL_TEST_SUPPORT", None);
        }
        host.compile("foil_au_host");
        for framework in [
            "AppKit",
            "AVFAudio",
            "CoreAudioKit",
            "AudioToolbox",
            "CoreAudio",
            "Foundation",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
