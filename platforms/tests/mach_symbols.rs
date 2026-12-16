#![cfg(target_os = "macos")]

use hunin_platforms::{
    native::{
        Frame, Image, Language, Profile, Sample,
        macos::{parse_uuids, resolve_mach_profile},
    },
    process::ErrorKind,
};
use serde_json::json;
use std::{fs, path::Path, process::Command};

fn compile(directory: &Path, value: u32) {
    fs::create_dir_all(directory).unwrap();
    fs::write(
        directory.join("test.c"),
        format!(
            r#"
__attribute__((always_inline)) static inline int bump(int value) {{
    return value * {value} + 1;
}}
__attribute__((noinline)) int hotspot(int value) {{
    return bump(value) ^ 13;
}}
int main(int argc, char** argv) {{
    return hotspot(argc);
}}
"#
        ),
    )
    .unwrap();
    assert!(
        Command::new("clang")
            .args(["-g", "-O2", "test.c", "-o", "test"])
            .current_dir(directory)
            .status()
            .unwrap()
            .success()
    );
}

fn profile(binary: &Path) -> Profile {
    let output = Command::new("xcrun")
        .args(["dwarfdump", "--uuid"])
        .arg(binary)
        .output()
        .unwrap();
    assert!(output.status.success());
    let (identity, architecture) = parse_uuids(&String::from_utf8(output.stdout).unwrap())
        .unwrap()
        .remove(0);
    let nm = Command::new("nm").arg(binary).output().unwrap();
    assert!(nm.status.success());
    let symbols = String::from_utf8(nm.stdout).unwrap();
    let address = |name: &str| {
        let row = symbols.lines().find(|l| l.ends_with(name)).unwrap();
        u64::from_str_radix(row.split_whitespace().next().unwrap(), 16).unwrap()
    };
    let slide = 0x18_0000;
    let start = address(" _hotspot") + slide;
    let end = address(" _main") + slide;
    assert!(end > start && end - start < 256);
    let frames = (start..end)
        .map(|address| Frame {
            address,
            alternate_addresses: vec![],
            addresses_truncated: false,
            image: Some(0),
            function: None,
            reported_function: Some("raw".into()),
            inline_sites: vec![],
            source: None,
            resolution: "unresolved".into(),
        })
        .collect();
    Profile {
        schema: "macos.test".into(),
        producer: "macos.test".into(),
        language: Language::C,
        images: vec![Image {
            path: binary.into(),
            architecture,
            identity_kind: "mach_uuid".into(),
            identity,
            load_address: 0x1_0000_0000 + slide,
            file_offset: 0,
            mapped_virtual_address: None,
            end_address: Some(end),
        }],
        samples: vec![
            Sample {
                instruction_pointer: start,
                producer_fields: json!({}),
                process_id: 1,
                timestamp: 0,
                thread_id: 3,
                cpu: None,
                weight: 1,
                weight_unit: "samples".into(),
                frames
            };
            2
        ],
        aggregates: vec![],
        clock: None,
        ticks_per_second: 1,
        period: None,
        start: None,
        end: None,
        issues: vec![],
        metadata: json!({}),
    }
}

#[test]
fn mach_resolution_preserves_inline_sites_and_rejects_mismatched_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let binary = dir.join("test");
    compile(dir, 3);
    let captured = profile(&binary);
    let mut p = captured.clone();
    p.samples[1].frames[0].image = None;
    resolve_mach_profile(&mut p, &binary, dir).unwrap();
    assert_eq!(
        p.metadata["symbolizer"]["unique_addresses"],
        p.samples[0].frames.len()
    );
    assert_eq!(p.metadata["symbolizer"]["method"], "addr2line");
    assert_eq!(p.samples[1].frames[0].function, None);
    assert_eq!(p.samples[0].frames[1..], p.samples[1].frames[1..]);
    assert!(
        p.samples[0]
            .frames
            .iter()
            .any(|f| f.function.as_deref() == Some("bump")
                && f.reported_function.as_deref() == Some("raw")
                && f.source
                    .as_ref()
                    .is_some_and(|s| s.file.ends_with("test.c") && s.line > 0)
                && f.inline_sites
                    .iter()
                    .any(|site| site.function.as_deref() == Some("hotspot"))),
        "{:?}",
        p.samples[0].frames
    );

    let link = dir.join("linked");
    std::os::unix::fs::symlink(&binary, &link).unwrap();
    let mut linked = captured.clone();
    linked.images[0].path = link.clone();
    resolve_mach_profile(&mut linked, &link, dir).unwrap();
    assert_eq!(linked.samples[0].frames, p.samples[0].frames);

    let mut wrong = captured.clone();
    wrong.images[0].architecture = "wrong".into();
    assert_eq!(
        resolve_mach_profile(&mut wrong, &binary, dir)
            .unwrap_err()
            .kind,
        ErrorKind::SymbolMismatch
    );
    let other = dir.join("other");
    compile(&other, 19);
    fs::rename(dir.join("test.dSYM"), dir.join("original.dSYM")).unwrap();
    fs::rename(other.join("test.dSYM"), dir.join("test.dSYM")).unwrap();
    let mut wrong = captured.clone();
    assert_eq!(
        resolve_mach_profile(&mut wrong, &binary, dir)
            .unwrap_err()
            .kind,
        ErrorKind::SymbolMismatch
    );
    assert_eq!(wrong.samples[0].frames, captured.samples[0].frames);
    assert_eq!(wrong.metadata, captured.metadata);

    fs::rename(dir.join("test.dSYM"), dir.join("wrong.dSYM")).unwrap();
    let mut no_debug = captured.clone();
    resolve_mach_profile(&mut no_debug, &binary, dir).unwrap();
    let frame = &no_debug.samples[0].frames[0];
    assert_eq!(frame.function.as_deref(), Some("hotspot"));
    assert_eq!(frame.resolution, "matched_build_nearest_symbol");
    assert!(frame.source.is_none());
    fs::rename(other.join("test"), &binary).unwrap();
    assert_eq!(
        resolve_mach_profile(&mut no_debug, &binary, dir)
            .unwrap_err()
            .kind,
        ErrorKind::SymbolMismatch
    );
}

#[test]
fn universal_executable_uses_batched_atos_with_a_matching_slice() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    compile(dir, 3);
    let binary = dir.join("test");
    let mut p = profile(&binary);
    assert!(
        Command::new("xcrun")
            .args(["lipo", "-create", "test", "-output", "universal"])
            .current_dir(dir)
            .status()
            .unwrap()
            .success()
    );
    fs::rename(dir.join("universal"), &binary).unwrap();
    resolve_mach_profile(&mut p, &binary, dir).unwrap();
    assert_eq!(p.metadata["symbolizer"]["method"], "atos");
    assert_eq!(p.samples[0].frames, p.samples[1].frames);
    assert!(p.samples[0].frames.iter().any(|f| {
        f.source
            .as_ref()
            .is_some_and(|s| s.file.ends_with("test.c") && s.line > 0)
    }));
}
