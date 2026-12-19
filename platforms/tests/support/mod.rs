mod toolchain;

pub use toolchain::checked;
#[cfg(target_os = "macos")]
pub use toolchain::coverage_tools;
use toolchain::executable;

use hunin_platforms::{native::Language, tools};
use std::time::Duration;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

pub fn compile(
    language: Language,
    temporary: &Path,
    instrument: bool,
) -> (PathBuf, String, Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("platforms/tests/fixtures/preview");
    let binary = temporary.join(if cfg!(windows) {
        "preview.exe"
    } else {
        "preview"
    });
    let compiler = executable(if language == Language::Rust {
        "rustc"
    } else if cfg!(windows) {
        "cl.exe"
    } else if language == Language::Cpp {
        "clang++"
    } else {
        "clang"
    });
    let mut command = Command::new(&compiler);
    let version = if cfg!(windows) && language != Language::Rust {
        tools::run(
            Command::new(&compiler).arg("/Bv"),
            temporary,
            Duration::from_secs(10),
            65536,
        )
        .unwrap()
        .stderr
    } else {
        checked(Command::new(&compiler).arg("--version"), temporary)
    };
    if language == Language::Rust {
        command.args([
            "--edition=2024",
            "-g",
            "-C",
            "opt-level=1",
            "-C",
            "force-frame-pointers=yes",
        ]);
        if cfg!(target_os = "macos") && instrument {
            command.args(["-C", "instrument-coverage", "--cfg", "hunin_coverage"]);
        } else if cfg!(target_os = "linux") {
            command.args(["-C", "link-arg=-Wl,--build-id=sha1"]);
        }
        command.arg(root.join("preview.rs")).arg("-o").arg(&binary);
    } else if cfg!(windows) {
        command.args(["/nologo", "/Zi", "/Od", "/Oy-"]);
        command
            .arg(if language == Language::Cpp {
                "/TP"
            } else {
                "/TC"
            })
            .arg(root.join("preview.c"))
            .arg(format!("/Fo{}", temporary.join("preview.obj").display()))
            .arg(format!("/Fe{}", binary.display()))
            .args(["/link", "/DEBUG:FULL"])
            .arg(format!("/PDB:{}", temporary.join("preview.pdb").display()));
    } else {
        command.args(["-O1", "-g", "-fno-omit-frame-pointer", "-fno-inline"]);
        if language == Language::Cpp {
            command.args(["-x", "c++"]);
        }
        if cfg!(target_os = "macos") && instrument {
            command.args([
                "-fprofile-instr-generate",
                "-fcoverage-mapping",
                "-DHUNIN_COVERAGE",
            ]);
        } else if cfg!(target_os = "linux") {
            command.arg("-Wl,--build-id=sha1");
        }
        command.arg(root.join("preview.c")).arg("-o").arg(&binary);
    }
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    checked(&mut command, temporary);
    (binary, version, arguments)
}
pub fn assets(directory: &Path) -> Vec<(String, usize, usize, Vec<u8>)> {
    std::fs::create_dir_all(directory).unwrap();
    [("alpha", 79, 41), ("beta", 48, 37), ("gamma", 96, 64)]
        .into_iter()
        .enumerate()
        .map(|(index, (stem, width, height))| {
            let pixels: Vec<_> = (0..height)
                .flat_map(|y| {
                    (0..width).flat_map(move |x| {
                        (0..3).map(move |c| ((x * 17 + y * 29 + c * 71 + index * 13) % 256) as u8)
                    })
                })
                .collect();
            let name = format!("{stem}.ppm");
            let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
            bytes.extend(&pixels);
            std::fs::write(directory.join(&name), bytes).unwrap();
            (name, width, height, pixels)
        })
        .collect()
}
