use super::*;

#[test]
fn malformed_or_unapproved_inputs_leave_no_head_or_revision() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(dir.path(), "images").unwrap());
    let project = store.project().binding();
    let r = registry(&store, &project);
    let v = store.project().revision().unwrap();
    let key = id();
    for (pointer, bad) in [
        ("/driver/collector", json!("magic")),
        ("/driver/version", json!("")),
        ("/format", json!("measurement/2")),
        ("/cases", json!({})),
        ("/controls", json!(["input", "input"])),
        ("/variables", json!(["collector"])),
        ("/variables", json!(["input"])),
        ("/quantities/encodes/derive", json!("count")),
        ("/quantities/encodes/version", json!(1.0)),
        ("/quantities/encodes/where/unit", json!("ms")),
        ("/quantities/encodes/where/name", json!(["encodes"])),
        ("/key", json!("é".repeat(129))),
        ("/operation", json!("\nexport")),
        ("/operation", json!("x".repeat(513))),
        (
            "/checks",
            json!([manifest()["checks"][0], manifest()["checks"][0]]),
        ),
        (
            "/selectors",
            json!([manifest()["selectors"][0], manifest()["selectors"][0]]),
        ),
    ] {
        let mut m = manifest();
        *m.pointer_mut(pointer).unwrap() = bad;
        assert!(
            r.register(&key, Value::Null, Origin::Direct(m)).is_err(),
            "{pointer}"
        );
    }
    for field in ["argv", "include", "path", "environment"] {
        let mut m = manifest();
        m["driver"][field] = json!("untrusted");
        assert!(validate(&m).is_err());
    }
    let mut m = manifest();
    m["key"] = json!("é".repeat(128));
    m["operation"] = json!("x".repeat(512));
    m["cases"] = json!({});
    m["quantities"] = json!({});
    m["selectors"] = json!([]);
    m["checks"] = json!([]);
    for n in 0..65 {
        if n <= 16 {
            m["selectors"]
                .as_array_mut()
                .unwrap()
                .push(json!({"kind":"test","key":n.to_string()}));
            if n == 16 {
                assert!(validate(&m).is_err());
                m["selectors"].as_array_mut().unwrap().pop();
            }
        }
        m["cases"][n.to_string()] = json!({"expected":{"consumer":"canvas"}});
        m["quantities"][n.to_string()] = manifest()["quantities"]["encodes"].clone();
        m["checks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"scope":n.to_string(),"mode":"output_equals","expected":null}));
        if n == 63 {
            validate(&m).unwrap();
        }
    }
    assert!(validate(&m).is_err());
    for field in ["cases", "checks", "quantities"] {
        assert!(validate(&m).is_err());
        if field == "checks" {
            m[field].as_array_mut().unwrap().pop();
        } else {
            m[field].as_object_mut().unwrap().remove("64");
        }
    }
    validate(&m).unwrap();
    for bytes in [
        vec![255],
        br#"{"key":1,"key":2}"#.to_vec(),
        vec![b' '; 65537],
    ] {
        let source = Origin::Manifest {
            sha256: &digest(&bytes),
            length: bytes.len() as u64,
            bytes: Some(&bytes),
        };
        assert!(r.register(&key, Value::Null, source).is_err());
    }
    assert_eq!(v, store.project().revision().unwrap());
    assert!(store.head("image.export", v).unwrap().is_none());
    assert!(store.receipt(&key).unwrap().is_none());
    let mut bytes = serde_json::to_vec(&manifest()).unwrap();
    bytes.resize(65536, b' ');
    let source = Origin::Manifest {
        sha256: &digest(&bytes),
        length: 65536,
        bytes: Some(&bytes),
    };
    r.register(&key, Value::Null, source).unwrap();
}

#[test]
fn pin_workload_build_and_approval_and_recover_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let old = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let req = invocation(&def, &old);
    let before = host(&store, &project, std::slice::from_ref(&old));
    assert_eq!(
        before.discover(&def, "canvas", false).unwrap()["readiness"],
        "unchecked"
    );
    let v = store.project().revision().unwrap();
    let key = id();
    fs::write(root.join("export.py"), "raise Exception()").unwrap();
    assert_eq!(
        before.discover(&def, "canvas", true).unwrap()["readiness"],
        "stale"
    );
    assert!(before.invoke(&key, &req).is_err());
    fs::write(root.join("export.py"), EXPORT).unwrap();
    #[cfg(unix)]
    {
        fs::rename(root.join("build"), root.join("renamed")).unwrap();
        std::os::unix::fs::symlink(root.join("renamed"), root.join("build")).unwrap();
        assert!(before.invoke(&key, &req).is_err());
        fs::remove_file(root.join("build")).unwrap();
    }
    fs::write(root.join("build"), "B").unwrap();
    assert!(before.invoke(&key, &req).is_err());
    assert_eq!(v, store.project().revision().unwrap());
    assert!(!root.join("starts").exists());
    let new = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    assert_ne!(old.revision(), new.revision());
    let req2 = invocation(&def, &new);
    let bound = host(&store, &project, std::slice::from_ref(&new));
    assert!(bound.invoke(&key, &req).is_err());
    let b = bound.invoke(&key, &req2).unwrap();
    let third = Host {
        name: "host-c",
        execute: false,
        ..host(&store, &project, &[])
    };
    let denied = third.discover(&def, "canvas", true).unwrap();
    assert!(denied.get("binding_revision").is_none() && denied.get("effects").is_none());
    assert!(third.invoke(&id(), &req2).is_err());
    fs::remove_file(root.join("export.py")).unwrap();
    let r = registry(&store, &project);
    let retirement = r.retire(&id(), "image.export", def.clone()).unwrap();
    assert!(bound.invoke(&id(), &req2).is_err());
    assert!(third.invoke(&key, &req).is_err());
    let later = Store::new(Project::open_bound(root, &project).unwrap());
    let recovered = Host {
        store: &later,
        ..third
    }
    .invoke(&key, &req2)
    .unwrap();
    assert_eq!(recovered.run, b.run);
    assert_eq!(recovered.result, b.result);
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let restored = r
        .register(&id(), reference(&retirement), Origin::Direct(manifest()))
        .unwrap();
    assert_ne!(reference(&restored), def);
}

#[test]
fn concurrent_replacement_retirement_and_invocation_have_one_order() {
    use std::{sync::Barrier, thread};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let reg = registry(&store, &project);
    let other = Store::new(Project::open_bound(root, &project).unwrap());
    let r = registry(&other, &project);
    let b = Binding::approve(&store, "host-a", &def, "canvas", grant(root)).unwrap();
    let req = invocation(&def, &b);
    let first = host(&store, &project, std::slice::from_ref(&b));
    let second = host(&other, &project, std::slice::from_ref(&b));
    let key = id();
    let same = Barrier::new(2);
    thread::scope(|scope| {
        let a = scope.spawn(|| {
            same.wait();
            first.invoke(&key, &req).unwrap()
        });
        same.wait();
        let b = second.invoke(&key, &req).unwrap();
        assert_eq!(a.join().unwrap().run, b.run);
    });
    let log = || {
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count()
    };
    assert_eq!(log(), 1);
    let race = Barrier::new(3);
    let fresh = id();
    thread::scope(|scope| {
        let retire = scope.spawn(|| {
            race.wait();
            reg.retire(&id(), "image.export", def.clone())
        });
        let replace = scope.spawn(|| {
            let mut updated = manifest();
            updated["checks"][0]["expected"]["previews"] = json!(20);
            race.wait();
            r.register(&id(), def.clone(), Origin::Direct(updated))
        });
        race.wait();
        let started = first.invoke(&fresh, &req);
        let retired = retire.join().unwrap();
        let replaced = replace.join().unwrap();
        assert_ne!(retired.is_ok(), replaced.is_ok());
        let head = retired.or(replaced).unwrap();
        let revision = head["revision"].as_u64().unwrap();
        match started {
            Ok(out) => {
                let original = store
                    .resolve(&json!({"kind":"run","id":out.run.id,"view":revision-1}))
                    .unwrap();
                assert_eq!(original["id"], out.run.id);
                assert_eq!(log(), 2);
            }
            Err(_) => assert_eq!(log(), 1),
        }
        assert!(second.invoke(&id(), &req).is_err());
    });
}

#[test]
fn distinguish_two_hosts_and_reopen_on_a_third() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let project = store.project().binding();
    let def = register(&store, Origin::Direct(manifest()));
    let mut runs = vec![];
    for name in ["host-a", "host-b"] {
        let mut approved = grant(root);
        if name == "host-b" {
            let Plan::Probe(p) = &mut approved.plan else {
                unreachable!()
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let exe = root.join("runtime");
                fs::write(
                    &exe,
                    format!("#!/bin/sh\nexec '{}' \"$@\"\n", p.executable.display()),
                )
                .unwrap();
                fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
                p.executable = exe;
            }
            #[cfg(windows)]
            {
                fs::write(&p.workload, format!("# second driver\n{EXPORT}")).unwrap();
            }
        }
        let b = Binding::approve(&store, name, &def, "canvas", approved).unwrap();
        let bound = Host {
            name,
            ..host(&store, &project, std::slice::from_ref(&b))
        };
        runs.push(bound.invoke(&id(), &invocation(&def, &b)).unwrap());
    }
    #[cfg(unix)]
    let component = "runtime";
    #[cfg(windows)]
    let component = "driver";
    let identity = |idx: usize| &runs[idx].arguments["measurement"]["verified"][component];
    assert_ne!(identity(0), identity(1));
    drop(store);
    let store = Store::new(Project::open_bound(root, &project).unwrap());
    let third = Host {
        name: "host-c",
        ..host(&store, &project, &[])
    };
    assert_eq!(
        third.discover(&def, "canvas", true).unwrap()["binding"],
        "missing"
    );
    for run in runs {
        assert_eq!(
            select(
                store.project(),
                &run.run,
                "encodes",
                store.project().revision().unwrap()
            )
            .unwrap()["result"]["value"],
            13
        );
    }
    assert_eq!(
        fs::read_to_string(root.join("starts"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn restoring_a_revision_requires_the_approved_path_contents_and_effects() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    files(root);
    let store = Store::new(Project::create(root, "images").unwrap());
    let definition = register(&store, Origin::Direct(manifest()));
    let approve = |grant| Binding::approve(&store, "host-a", &definition, "canvas", grant).unwrap();
    let original = approve(grant(root));
    let restore =
        |grant| approve(grant).restore_revision(original.revision(), original.plan_sha256());
    assert_eq!(
        restore(grant(root)).unwrap().revision(),
        original.revision()
    );

    let mut changed = grant(root);
    changed.effects.push_str(" and write a log");
    assert!(restore(changed).is_err());

    let copy = root.join("copy");
    fs::copy(root.join("build"), &copy).unwrap();
    let mut relocated = grant(root);
    assert!(relocated.inputs.insert("build".into(), copy).is_some());
    assert!(restore(relocated).is_err());

    fs::write(root.join("build"), "changed").unwrap();
    assert!(restore(grant(root)).is_err());
    assert!(!root.join("starts").exists());
}
