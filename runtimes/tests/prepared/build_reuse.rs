use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{
    RuntimeKind,
    prepared::{BuildCache, prepare_with_cache},
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

fn check_rebuild(kind: RuntimeKind, tool: &str, name: &str, source: &str) {
    let executable = PathBuf::from(std::env::var_os(tool).unwrap());
    let project = tempfile::tempdir().unwrap();
    let path = project.path().join(name);
    let cache = BuildCache::default();
    let mut helper = None;
    for value in [1, 1, 2] {
        let area = tempfile::tempdir().unwrap();
        fs::write(&path, source.replace("VALUE", &value.to_string())).unwrap();
        let start = Instant::now();
        let prepared =
            prepare_with_cache(kind, &executable, &path, area.path(), Some(&cache)).unwrap();
        eprintln!("{kind:?} preparation {:?}", start.elapsed());
        if kind == RuntimeKind::Go {
            assert!(!area.path().join("go-cache").exists());
            assert!(area.path().join("go-mod-cache").is_dir());
            assert!(area.path().join("go-tmp").is_dir());
        } else {
            let bytes = fs::read(area.path().join("HuninJfr.class")).unwrap();
            assert_eq!(helper.get_or_insert_with(|| bytes.clone()), &bytes);
        }
        let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
        process.await_start(Duration::from_secs(60)).unwrap();
        process.await_ready(Duration::from_secs(10)).unwrap();
        process.release().unwrap();
        assert!(process.wait(Duration::from_secs(30)).unwrap().success);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(prepared.report_path).unwrap()).unwrap();
        assert_eq!(report["output"], value);
    }
    if kind == RuntimeKind::HotSpot {
        let area = tempfile::tempdir().unwrap();
        fs::write(&path, "class HuninJfr {} public class Work {}").unwrap();
        assert!(prepare_with_cache(kind, &executable, &path, area.path(), Some(&cache)).is_err());
    }
    assert_eq!(fs::read_dir(project.path()).unwrap().count(), 1);
}

#[test]
#[ignore = "requires selected HUNIN_GO"]
fn go_rebuilds_changed_workloads_with_a_session_cache() {
    check_rebuild(
        RuntimeKind::Go,
        "HUNIN_GO",
        "work.go",
        "package main\nfunc run() any { return VALUE }",
    );
}

#[test]
#[ignore = "requires selected full-JDK HUNIN_JAVA"]
fn java_rebuilds_changed_workloads_with_a_precompiled_helper() {
    check_rebuild(
        RuntimeKind::HotSpot,
        "HUNIN_JAVA",
        "Work.java",
        "public class Work { public static Object run(){ return VALUE; } }",
    );
}

#[test]
#[ignore = "requires selected HUNIN_GO"]
fn go_project_images_reuse_the_executable_but_never_the_capture() {
    use hunin_core::project::Project;
    use sha2::{Digest, Sha256};

    let tool = PathBuf::from(std::env::var_os("HUNIN_GO").unwrap());
    let store = tempfile::tempdir().unwrap();
    let project = Project::create(store.path(), "go").unwrap();
    let root = project.build_cache_directory().join("go-exec");
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().join("main.go");
    let capture = |value: u8, expected: &str| {
        let source = format!("package main\nfunc run() any {{ return {value} }}");
        fs::write(&path, &source).unwrap();
        let area = tempfile::tempdir().unwrap();
        let prepared = prepare_with_cache(
            RuntimeKind::Go,
            &tool,
            &path,
            area.path(),
            Some(&BuildCache::for_project(&project)),
        )
        .unwrap();
        assert_eq!(prepared.cache_status, Some(expected));
        assert_eq!(
            prepared.compiled_source_sha256,
            Some(format!("{:x}", Sha256::digest(&source)))
        );
        let image = &prepared.launch.program;
        assert_eq!(prepared.artifact_lease.is_some(), expected != "bypass");
        if expected == "bypass" {
            assert_eq!(image.parent().unwrap(), area.path().canonicalize().unwrap());
        } else {
            assert!(image.starts_with(&root));
        }
        assert!(!root.join("src").exists());
        assert!(!root.join("stage").exists());
        let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
        process.await_start(Duration::from_secs(60)).unwrap();
        process.await_ready(Duration::from_secs(10)).unwrap();
        process.release().unwrap();
        assert!(process.wait(Duration::from_secs(30)).unwrap().success);
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(prepared.report_path).unwrap()).unwrap();
        assert_eq!(report["output"], value);
        assert!(
            prepared
                .profile_path
                .starts_with(area.path().canonicalize().unwrap())
        );
        assert!(prepared.profile_path.metadata().unwrap().len() > 0);
        image.clone()
    };

    let first = capture(1, "miss");
    let original = first.metadata().unwrap();
    assert_eq!(capture(1, "hit"), first);
    assert_ne!(capture(2, "miss"), first);
    assert_eq!(capture(1, "hit"), first);
    assert_eq!(
        original.modified().unwrap(),
        first.metadata().unwrap().modified().unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(original.ino(), first.metadata().unwrap().ino());
    }
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(root.join("lock"))
        .unwrap();
    lock.try_lock().unwrap();
    capture(1, "bypass");
    drop(lock);
    fs::remove_file(&first).unwrap();
    fs::write(&first, b"corrupt").unwrap();
    assert_eq!(capture(1, "miss"), first);
    assert_eq!(fs::read_dir(repo.path()).unwrap().count(), 1);
}
