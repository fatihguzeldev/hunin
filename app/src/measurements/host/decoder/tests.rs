use super::*;
use hunin_core::control::RunIntent;
use std::sync::atomic::Ordering;

#[test]
fn overdue_decoder_stays_owned_until_return_and_never_publishes() {
    static RELEASE: AtomicBool = AtomicBool::new(false);
    let decoder = Decoder {
        sha256: "0".repeat(64),
        format: "test".into(),
        schemas: vec![],
        decode: |_| {
            let until = Instant::now() + Duration::from_secs(10);
            while !RELEASE.load(Ordering::Acquire) {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(5));
            }
            Ok(vec![])
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let project = Project::create(dir.path(), "deadline").unwrap();
    let owner = Controller::new(project.clone());
    let reader = Controller::new(Project::open_bound(dir.path(), &project.binding()).unwrap());
    let home = project
        .create_investigation("test", "decode", json!({}))
        .unwrap();
    let run = project.create_run(&home, "trial", json!({})).unwrap();
    let key = owner
        .submit_known(
            &hunin_core::project::Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let launch = owner.dispatch(&key).unwrap();
    thread::scope(|scope| {
        let task = scope.spawn(|| {
            decoder.import(
                &project,
                &owner,
                &launch,
                (vec![], true),
                &None,
                Duration::from_millis(30),
            )
        });
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let state = reader.lookup(&key).unwrap();
            if state.state == "uncertain" {
                assert_eq!(state.result.unwrap()["cleanup_pending"], true);
                assert!(!task.is_finished());
                break;
            }
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(5));
        }
        RELEASE.store(true, Ordering::Release);
        let out = task.join().unwrap().unwrap();
        assert_eq!(out.state, "reconciled");
        let report = out.result.unwrap();
        assert_eq!(report["cleanup_pending"], false);
        assert_eq!(report["reconciliation"]["timed_out"], true);
        assert!(
            project
                .sources(&run, Default::default(), None)
                .unwrap()
                .items
                .is_empty()
        );
    });
}
