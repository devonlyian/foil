fn main() {
    println!("cargo:rerun-if-changed=src/plugin/host.m");
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/plugin/host.m")
            .flags(["-fobjc-arc", "-fblocks"])
            .compile("foil_au_host");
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
