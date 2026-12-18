mod export;
mod write;

use hunin_core::{knowledge::Store, project::Project};

fn fresh() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(Project::create(root.path(), "project").unwrap());
    (root, store)
}
