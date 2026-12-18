use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/native/macos/mach");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let mut native = cc::Build::new();
    native.include("src/native/macos/mach");
    let helper = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("libhunin_launch.dylib");
    let result = native
        .get_compiler()
        .to_command()
        .args([
            "-dynamiclib",
            "-O2",
            "-fvisibility=hidden",
            "-Wl,-install_name,@loader_path/libhunin_launch.dylib",
            "src/native/macos/mach/launch.c",
            "-o",
        ])
        .arg(&helper)
        .status()
        .expect("compile macOS launch helper");
    assert!(result.success(), "macOS launch helper build failed");
    // The sidecar compares bundled and cached helpers with the embedded
    // bytes. Sign the dylib before include_bytes!, then sign the final CLI.
    println!("cargo:rerun-if-env-changed=HUNIN_MACOS_SIGN_IDENTITY");
    if let Some(identity) = env::var_os("HUNIN_MACOS_SIGN_IDENTITY") {
        let result = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "--options", "runtime", "--sign"])
            .arg(identity)
            .arg(&helper)
            .status()
            .expect("sign macOS launch helper");
        assert!(result.success(), "macOS launch helper signing failed");
    }
    native
        .file("src/native/macos/mach/observe.c")
        .compile("hunin_observe");
}
