use super::*;

#[test]
fn disconnected_background_workers_finish_or_accept_one_routed_cancellation() {
    use hunin_app::measurements::Cancellation;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let recovered = Store::new(Project::open_bound(root, &project).unwrap());
    let controller = Controller::new(recovered.project().clone());
    let wait = |key: &str| finished(&controller, key, Duration::from_secs(12));
    let key = id();
    {
        let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
        let h = host(&store, &project, std::slice::from_ref(&b));
        let worker = h
            .background(root, key.clone(), invocation(&def, &b))
            .unwrap();
        assert_eq!(worker.launch().state, "accepted");
    }
    let completion = wait(&key);
    assert_eq!(completion.state, "succeeded");
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let script = "from pathlib import Path\nimport time\ndef run(h):\n    Path(__file__).with_name('running').write_text('released')\n    time.sleep(30)\n";
    fs::write(root.join("export.py"), script).unwrap();
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let h = host(&store, &project, std::slice::from_ref(&b));
    for after_release in [false, true] {
        let key = id();
        let worker = h
            .background(root, key.clone(), invocation(&def, &b))
            .unwrap();
        let remaining = Instant::now() + Duration::from_secs(10);
        if after_release {
            while !root.join("running").exists() {
                assert!(Instant::now() < remaining);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let stop = id();
        let before = Instant::now();
        let status = worker
            .cancel(&recovered, stop.clone(), Duration::ZERO)
            .unwrap();
        assert!(before.elapsed() < Duration::from_secs(1));
        assert!(matches!(
            status,
            Cancellation::Unconfirmed | Cancellation::Pending | Cancellation::Recorded(_)
        ));
        let cancelled = wait(&stop);
        assert_eq!(cancelled.state, "succeeded", "{cancelled:?}");
        assert_eq!(cancelled.result.unwrap()["cleanup_pending"], false);
        let replay = worker
            .cancel(&recovered, stop, Duration::from_secs(5))
            .unwrap();
        assert!(matches!(replay,Cancellation::Recorded(out) if out.state=="succeeded"));
        let terminal = wait(&key);
        assert!(matches!(
            terminal.state.as_str(),
            "cancelled" | "reconciled"
        ));
        assert_eq!(worker.launch().run, terminal.run);
        assert_eq!(
            controller.lookup_request(&key).unwrap().run,
            worker.launch().run
        );
        assert_eq!(
            h.background(root, key.clone(), invocation(&def, &b))
                .unwrap()
                .launch()
                .run,
            terminal.run
        );
        assert!(h.invoke(&key, &invocation(&def, &b)).is_err());
        assert_eq!(
            recovered
                .project()
                .requests(&terminal.run, Default::default(), None)
                .unwrap()
                .items
                .len(),
            2
        );
        let _ = fs::remove_file(root.join("running"));
    }
}
