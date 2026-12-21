fn main() {
    println!("cargo:rerun-if-changed=native/macos.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let mut build = cc::Build::new();
        build
            .file("native/macos.m")
            .flag("-fobjc-arc")
            .flag("-fblocks");
        // LLVM <= 14's AArch64CollectLOH emits bogus AdrpAdrp hints across
        // ObjC ARC CALL_RVMARKER calls, causing LLD to turn post-call `adrp`
        // loads into `nop` and SIGSEGV on Apple Silicon.
        let has_loh_flag = [
            "CFLAGS",
            "TARGET_CFLAGS",
            "CFLAGS_aarch64_apple_darwin",
            "CFLAGS_aarch64-apple-darwin",
        ]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .any(|v| v.contains("aarch64-enable-collect-loh"));
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64")
            && !cfg!(target_os = "macos")
            && !has_loh_flag
            && build.get_compiler().is_like_clang()
        {
            build
                .flag("-mllvm")
                .flag("-aarch64-enable-collect-loh=false");
        }
        build.compile("ps5_platform");
        for framework in [
            "AppKit",
            "WebKit",
            "AVFoundation",
            "CoreMedia",
            "Security",
            "ImageIO",
            "UniformTypeIdentifiers",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
