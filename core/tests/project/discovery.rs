use std::fs;

use hunin_core::{
    control::{Controller, RunIntent},
    project::{Error, Project, ProjectBinding},
};
use rusqlite::Connection;
use serde_json::json;

#[test]
fn incompatible_stores_are_never_selected_or_rewritten() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let project = Project::create(root, "p").unwrap();
    let path = project.directory().join("project.sqlite");
    let binding = project.binding();
    drop(project);

    let db = Connection::open(path).unwrap();
    let version = || {
        db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let current = version();
    for incompatible in [current - 1, current + 1] {
        db.pragma_update(None, "user_version", incompatible)
            .unwrap();
        assert!(
            Project::discover(root, None, 1, |_| true)
                .unwrap()
                .items
                .is_empty()
        );
        assert!(Project::open_read_only(root, &binding).is_err());
        assert!(matches!(
            Project::open_bound(root, &binding),
            Err(Error::Invalid(_))
        ));
        assert!(Project::create(root, "p").is_err());
        assert!(Project::retire(root, &binding, 0).is_err());
        assert_eq!(version(), incompatible);
    }
    db.pragma_update(None, "user_version", current).unwrap();
    assert_eq!(
        Project::open_bound(root, &binding)
            .unwrap()
            .revision()
            .unwrap(),
        0
    );
}

#[test]
fn readers_require_the_project_lock_without_creating_it() {
    let data = tempfile::tempdir().unwrap();
    let binding = Project::create(data.path(), "p").unwrap().binding();
    let lock = data.path().join("projects/.p.lock");
    fs::remove_file(&lock).unwrap();
    assert!(Project::open_read_only(data.path(), &binding).is_err());
    let page = Project::discover(data.path(), None, 1, |_| true).unwrap();
    assert!(page.items.is_empty());
    assert!(page.unverified);
    assert!(
        !Project::discover(data.path(), None, 1, |_| false)
            .unwrap()
            .unverified
    );
    assert!(!lock.exists());
}

#[test]
fn discovery_pages_only_verified_and_currently_allowed_projects() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let projects = root.join("projects");
    assert!(
        Project::discover(root, None, 2, |_| true)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(!projects.exists());

    let [z, b, a, c] = ["z", "b", "a", "c"].map(|id| Project::create(root, id).unwrap().binding());
    fs::create_dir(projects.join("empty")).unwrap();
    fs::create_dir(projects.join("wrong")).unwrap();
    fs::copy(
        projects.join("a/project.sqlite"),
        projects.join("wrong/project.sqlite"),
    )
    .unwrap();
    fs::create_dir(projects.join("other")).unwrap();
    fs::write(projects.join("other/project.sqlite"), "unrelated").unwrap();

    let first = Project::discover(root, None, 1, |id| id != "a").unwrap();
    assert_eq!(first.items, std::slice::from_ref(&b));
    assert_eq!(first.continuation.as_deref(), Some("b"));
    let next = Project::discover(root, first.continuation.as_deref(), 1, |id| id != "c").unwrap();
    assert_eq!(next.items, std::slice::from_ref(&z));
    assert!(next.continuation.is_none());
    let all = Project::discover(root, None, 4, |_| true).unwrap();
    assert_eq!(all.items, [a, b, c, z]);
    assert!(all.continuation.is_none());
    assert!(
        Project::discover(root, None, 1, |_| false)
            .unwrap()
            .items
            .is_empty()
    );
    assert!(Project::discover(root, None, 0, |_| true).is_err());
    assert!(Project::discover(root, None, 4097, |_| true).is_err());
    assert!(Project::discover(root, Some("../"), 2, |_| true).is_err());
    assert!(!projects.join("empty/project.sqlite").exists());
}

#[test]
fn a_binding_survives_reopen_but_rejects_replacement_and_identical_copies_in_other_roots() {
    let data = tempfile::tempdir().unwrap();
    let root = data.path();
    let project = Project::create(root, "p").unwrap();
    let binding: ProjectBinding =
        serde_json::from_value(serde_json::to_value(project.binding()).unwrap()).unwrap();
    project.clone().check_binding(&binding).unwrap();
    project.set_metadata(json!({"path": "moved"})).unwrap();
    let dir = project.directory().to_owned();
    drop(project);
    assert_eq!(
        Project::open_bound(root, &binding).unwrap().binding(),
        binding
    );

    let other = tempfile::tempdir().unwrap();
    assert!(Project::open_bound(other.path(), &binding).is_err());
    assert!(!other.path().join("projects").exists());
    let copy = other.path().join("projects/p");
    fs::create_dir_all(&copy).unwrap();
    fs::copy(dir.join("project.sqlite"), copy.join("project.sqlite")).unwrap();
    assert!(matches!(
        Project::open_bound(other.path(), &binding),
        Err(Error::ForeignProject)
    ));
    assert!(!copy.join("tmp").exists());
    let peer = Project::open(other.path(), "p").unwrap();
    assert_ne!(peer.binding(), binding);
    assert!(matches!(
        peer.check_binding(&binding),
        Err(Error::ForeignProject)
    ));

    fs::rename(&dir, root.join("previous")).unwrap();
    let replacement = Project::create(root, "p").unwrap();
    assert!(matches!(
        Project::open_bound(root, &binding),
        Err(Error::ForeignProject)
    ));
    assert!(matches!(
        replacement.check_binding(&binding),
        Err(Error::ForeignProject)
    ));
    assert_eq!(replacement.revision().unwrap(), 0);
}

#[test]
fn offline_restore_invalidates_old_bindings_and_preserves_records() {
    let data = tempfile::tempdir().unwrap();
    let project = Project::create(data.path(), "p").unwrap();
    let investigation = project
        .create_investigation("i", "work", json!({}))
        .unwrap();
    let run = project
        .create_run(&investigation, "r", json!({"fixture":"same"}))
        .unwrap();
    let original = project.binding();
    assert!(matches!(
        project.clone().invalidate_bindings(),
        Err(Error::Conflict(_))
    ));
    let controller = Controller::new(project.clone());
    let request = controller
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run: run.clone(),
                arguments: json!({}),
            },
        )
        .unwrap()
        .outcome
        .request;
    let second = Project::open(data.path(), "p").unwrap();
    assert!(matches!(
        second.invalidate_bindings(),
        Err(Error::Conflict(_))
    ));
    let dispatched = controller.dispatch(&request).unwrap();
    controller
        .complete(&request, dispatched.generation, true, json!({}))
        .unwrap();
    drop(controller);
    project.invalidate_bindings().unwrap();
    assert!(matches!(
        Project::open_bound(data.path(), &original),
        Err(Error::ForeignProject)
    ));
    let reopened = Project::open(data.path(), "p").unwrap();
    assert_ne!(reopened.binding(), original);
    assert_eq!(
        reopened.run_conditions(&run).unwrap(),
        json!({"fixture":"same"})
    );
}

#[test]
fn discovery_and_stale_retries_do_not_recover_other_stores() {
    let data = tempfile::tempdir().unwrap();
    let p = Project::create(data.path(), "p").unwrap();
    let inv = p.create_investigation("i", "pending", json!({})).unwrap();
    let run = p.create_run(&inv, "r", json!({})).unwrap();
    let db = p.directory().join("project.sqlite");
    let binding = p.binding();
    Controller::new(p)
        .submit_known(
            &Project::new_id().unwrap(),
            RunIntent::Launch {
                run,
                arguments: json!({}),
            },
        )
        .unwrap();
    let other = tempfile::tempdir().unwrap();
    let foreign = Project::create(other.path(), "p").unwrap().binding();
    assert_eq!(
        Project::discover(data.path(), None, 1, |_| true)
            .unwrap()
            .items,
        [binding]
    );
    assert!(matches!(
        Project::open_bound(data.path(), &foreign),
        Err(Error::ForeignProject)
    ));
    let db = Connection::open(db).unwrap();
    let state: String = db
        .query_row("SELECT state FROM control_requests", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state, "accepted");
}

#[cfg(unix)]
#[test]
fn linked_project_trees_are_not_selected() {
    use std::os::unix::fs::symlink;
    let data = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let p = Project::create(data.path(), "p").unwrap();
    symlink(data.path().join("projects"), other.path().join("projects")).unwrap();
    assert!(Project::discover(other.path(), None, 1, |_| true).is_err());
    assert!(Project::open_bound(other.path(), &p.binding()).is_err());
    assert!(Project::open(other.path(), "p").is_err());
}
