use hunin_platforms::native::{Language, direct};
use std::{fs, os::unix::process::ExitStatusExt, path::Path, process::Command, time::Duration};

fn fixture(dir: &Path, flags: &[&str]) -> std::path::PathBuf {
    let source = dir.join("busy.c");
    fs::write(
        &source,
        r#"
#include <stdio.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
__attribute__((noinline)) unsigned long hot_loop(unsigned long x){
    for (unsigned long i=0;i<180000000;i++) {
        x=x*1664525+1013904223;
        __asm__ volatile("" : "+r"(x));
    }
    return x;
}
__attribute__((noinline)) unsigned long caller(unsigned long x){
    return hot_loop(x)^123;
}
int main(int argc,char** argv){
    const char *launch = getenv("DYLD_HUNIN_LAUNCH");
    if(getenv("DYLD_INSERT_LIBRARIES"))return 81;
    if(strcmp(argv[1],"reserved")==0){
        if(!launch || strcmp(launch,"caller")!=0)return 82;
    }else if(launch)return 83;
    printf("%s\n",argv[1]);
    fflush(stdout);
    if(argc==3)sleep(10);
    return caller(3)==0?2:17;
}
"#,
    )
    .unwrap();
    let binary = dir.join("native app");
    assert!(
        Command::new("cc")
            .args(["-O2", "-g", "-fno-omit-frame-pointer"])
            .args(flags)
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .status()
            .unwrap()
            .success()
    );
    binary
}
#[test]
fn unmodified_command_has_separate_status_and_build_matched_samples() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = fixture(tmp.path(), &[]);
    let before = fs::read(&exe).unwrap();
    let out = tmp.path().join("out");
    let mut command = Command::new(&exe);
    command.arg("a b").stdout(fs::File::create(&out).unwrap());
    let captured = direct::run(
        &mut command,
        Language::C,
        Duration::from_secs(5),
        tmp.path(),
        None,
    )
    .unwrap();
    assert_eq!(captured.status.code(), Some(17));
    assert!(!captured.timed_out);
    assert_eq!(fs::read_to_string(&out).unwrap(), "a b\n");
    assert_eq!(fs::read(&exe).unwrap(), before);
    let profile = captured.profile.unwrap();
    assert!(
        profile.samples.iter().any(|s| s
            .frames
            .iter()
            .any(|f| f.function.as_deref() == Some("hot_loop") && f.source.is_some())
            && s.frames
                .iter()
                .any(|f| f.function.as_deref() == Some("caller"))),
        "{:?}",
        profile.samples.first()
    );
    assert!(
        command
            .get_envs()
            .all(|(k, v)| k != "DYLD_INSERT_LIBRARIES" || v.is_none())
    );
    command.arg("wait");
    let stopped = direct::run(
        &mut command,
        Language::C,
        Duration::from_millis(50),
        tmp.path(),
        None,
    )
    .unwrap();
    assert!(stopped.timed_out);
    assert!(stopped.status.signal().is_some());
}

#[test]
fn hardened_launch_does_not_replay_or_replace_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = fixture(tmp.path(), &[]);
    assert!(
        Command::new("codesign")
            .args(["-f", "-s", "-", "--options", "runtime"])
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    let out = tmp.path().join("out");
    let mut command = Command::new(&exe);
    command.arg("once").stdout(fs::File::create(&out).unwrap());
    let result = direct::run(
        &mut command,
        Language::C,
        Duration::from_secs(5),
        tmp.path(),
        None,
    )
    .unwrap();
    assert_eq!(result.status.code(), Some(17));
    // hardened runtime enforcement varies across hosts. if the helper was
    // admitted, the samples must still belong to the signed executable.
    if let Ok(profile) = result.profile {
        assert!(
            profile
                .samples
                .iter()
                .flat_map(|s| &s.frames)
                .any(|f| f.function.as_deref() == Some("hot_loop"))
        );
    }
    assert_eq!(fs::read_to_string(out).unwrap(), "once\n");
}

#[test]
fn conflicting_helper_environment_does_not_replay_or_replace_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = fixture(tmp.path(), &[]);
    let out = tmp.path().join("out");
    let mut command = Command::new(&exe);
    command
        .env("DYLD_HUNIN_LAUNCH", "caller")
        .arg("reserved")
        .stdout(fs::File::create(&out).unwrap());
    let result = direct::run(
        &mut command,
        Language::C,
        Duration::from_secs(5),
        tmp.path(),
        None,
    )
    .unwrap();
    assert_eq!(result.status.code(), Some(17));
    assert!(
        matches!(result.profile, Err(e) if e.message.contains("existing launch helper environment"))
    );
    assert_eq!(fs::read_to_string(out).unwrap(), "reserved\n");
}

#[test]
fn universal_executable_samples_the_running_slice() {
    let tmp = tempfile::tempdir().unwrap();
    let exe = fixture(tmp.path(), &["-arch", "x86_64", "-arch", "arm64"]);
    let mut command = Command::new(exe);
    command.arg("test").stdout(std::process::Stdio::null());
    let result = direct::run(
        &mut command,
        Language::C,
        Duration::from_secs(5),
        tmp.path(),
        None,
    )
    .unwrap();
    assert_eq!(result.status.code(), Some(17));
    let profile = result.profile.unwrap_or_else(|error| {
        panic!(
            "universal launch exited after {:?}: {error}",
            result.elapsed
        )
    });
    assert!(
        profile
            .samples
            .iter()
            .flat_map(|s| &s.frames)
            .any(|f| f.function.as_deref() == Some("hot_loop")),
        "{:?}",
        profile.samples.first()
    );
}
