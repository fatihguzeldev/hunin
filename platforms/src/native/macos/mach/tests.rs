use super::*;
#[test]
fn publish_once_and_reject_changed_helper() {
    let area = tempfile::tempdir().unwrap();
    let path = cached(area.path()).unwrap();
    let ino = fs::metadata(&path).unwrap().ino();
    assert_eq!(
        fs::metadata(cached(area.path()).unwrap()).unwrap().ino(),
        ino
    );
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"wrong").unwrap();
    assert!(cached(area.path()).is_err());
}

#[test]
#[ignore = "build with HUNIN_MACOS_SIGN_IDENTITY=- for ad hoc release verification"]
fn published_helper_retains_hardened_signature() {
    let area = tempfile::tempdir().unwrap();
    let helper = cached(area.path()).unwrap();
    let signature = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "--verbose=4"])
        .arg(&helper)
        .output()
        .unwrap();
    assert!(signature.status.success(), "{signature:?}");
    let details = Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=4"])
        .arg(&helper)
        .output()
        .unwrap();
    let description = String::from_utf8_lossy(&details.stderr);
    assert!(
        description
            .lines()
            .any(|line| line.starts_with("CodeDirectory ") && line.contains("runtime")),
        "{description}"
    );
}

#[test]
fn stop_interrupts_startup_when_the_child_never_announces_itself() {
    let mut command = Command::new("/bin/sleep");
    let launch = Launch::prepare(&mut command).unwrap();
    command
        .env_remove("DYLD_INSERT_LIBRARIES")
        .env_remove("DYLD_HUNIN_LAUNCH");
    let mut child = command.arg("10").spawn().unwrap();
    let stop = AtomicBool::new(false);
    let start = std::time::Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            stop.store(true, Ordering::Release);
        });
        launch.accept(
            child.id(),
            start,
            Duration::from_secs(60),
            Some(&stop),
            &mut Duration::default(),
        )
    });
    let elapsed = start.elapsed();
    let _ = child.kill();
    child.wait().unwrap();
    assert!(result.is_err_and(|e| e.message.contains("startup cancelled")));
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn handshake_binds_the_launched_process() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "no-such-test"])
        .stdout(std::process::Stdio::null());
    let launch = Launch::prepare(&mut command).unwrap();
    let mut child = command.spawn().unwrap();
    let task = launch.accept(
        child.id(),
        Instant::now(),
        Duration::from_secs(60),
        None,
        &mut Duration::default(),
    );
    assert!(child.wait().unwrap().success());
    assert_ne!(task.unwrap().uuid, [0; 16]);
}

#[test]
fn child_exit_ends_startup_without_consuming_the_status() {
    let mut command = Command::new("/usr/bin/false");
    let launch = Launch::prepare(&mut command).unwrap();
    let mut child = command.env_remove("DYLD_INSERT_LIBRARIES").spawn().unwrap();
    let launched = Instant::now();
    while !crate::os::leader_exited(&child).unwrap() {
        assert!(launched.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(5));
    }
    let start = Instant::now();
    let result = launch.accept(
        child.id(),
        start,
        Duration::from_secs(60),
        None,
        &mut Duration::default(),
    );
    assert_eq!(child.wait().unwrap().code(), Some(1));
    assert!(result.is_err_and(|e| e.message.contains("startup child exited")));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn startup_cannot_extend_the_command_deadline() {
    let mut command = Command::new("/bin/sleep");
    let launch = Launch::prepare(&mut command).unwrap();
    let mut child = command
        .env_remove("DYLD_INSERT_LIBRARIES")
        .arg("10")
        .spawn()
        .unwrap();
    let start = Instant::now();
    let result = launch.accept(
        child.id(),
        start,
        Duration::from_millis(80),
        None,
        &mut Duration::default(),
    );
    let _ = child.kill();
    child.wait().unwrap();
    assert!(result.is_err_and(|e| e.message.contains("startup deadline exceeded")));
    assert!(start.elapsed() < Duration::from_secs(2));
}

fn fixture(area: &Path) -> PathBuf {
    let binary = area.join("startup");
    assert!(
        Command::new("cc")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args([
                "-Isrc/native/macos/mach",
                "-g",
                "-O2",
                "tests/fixtures/native/mach_startup.c",
                "-o"
            ])
            .arg(&binary)
            .status()
            .unwrap()
            .success()
    );
    binary
}

#[test]
fn a_missing_image_has_its_own_short_deadline() {
    let area = tempfile::tempdir().unwrap();
    let mut command = Command::new(fixture(area.path()));
    let launch = Launch::prepare(&mut command).unwrap();
    let mut child = command
        .env_remove("DYLD_INSERT_LIBRARIES")
        .arg("stall")
        .spawn()
        .unwrap();
    let start = Instant::now();
    let mut startup = Duration::ZERO;
    let result = launch.accept(
        child.id(),
        start,
        Duration::from_secs(90),
        None,
        &mut startup,
    );
    let elapsed = start.elapsed() - startup;
    let _ = child.kill();
    child.wait().unwrap();
    assert!(result.is_err_and(|e| e.message.contains("image handshake deadline exceeded")));
    assert!(
        (Duration::from_secs(5)..Duration::from_secs(10)).contains(&elapsed),
        "{elapsed:?}"
    );
}

#[test]
fn cold_start_still_observes_the_original_work_and_exit() {
    use crate::native::{Language, macos::resolve_mach_profile};
    let area = tempfile::tempdir().unwrap();
    let dir = area.path();
    let binary = fixture(dir);
    let program = Program::read(&binary).unwrap();
    let mut command = Command::new(&binary);
    let launch = Launch::prepare(&mut command).unwrap();
    command
        .current_dir(dir)
        .env_remove("DYLD_INSERT_LIBRARIES")
        .arg(installed().unwrap());
    let start = Instant::now();
    let mut child = command.spawn().unwrap();
    let mut startup = Duration::ZERO;
    let task = launch
        .accept(
            child.id(),
            start,
            Duration::from_secs(60),
            None,
            &mut startup,
        )
        .unwrap();
    assert!(startup > Duration::from_secs(5), "{startup:?}");
    let mut recorder = program
        .arm(task, &binary, child.id(), Language::C, dir)
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        recorder.scan().unwrap();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(child.wait().unwrap().code(), Some(17));
    assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "once\n");
    let mut profile = recorder.stop().unwrap().into_profile().unwrap();
    resolve_mach_profile(&mut profile, &binary, dir).unwrap();
    assert!(
        profile
            .samples
            .iter()
            .flat_map(|s| &s.frames)
            .any(|frame| frame.function.as_deref() == Some("calculate")),
        "{:?}",
        profile.metadata
    );
}
