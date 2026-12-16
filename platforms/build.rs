use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/native/mach");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let mut native = cc::Build::new();
    native.include("src/native/mach");
    let helper = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("libhunin_launch.dylib");
    let result = native
        .get_compiler()
        .to_command()
        .args([
            "-dynamiclib",
            "-O2",
            "-fvisibility=hidden",
            "-Wl,-install_name,@loader_path/libhunin_launch.dylib",
            "src/native/mach/launch.c",
            "-o",
        ])
        .arg(&helper)
        .status()
        .expect("compile macOS launch helper");
    assert!(result.success(), "macOS launch helper build failed");
    native
        .file("src/native/mach/observe.c")
        .compile("hunin_observe");
}
