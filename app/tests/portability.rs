use anyhow::Result;
use hunin_app::run;
use serde_json::{Value, json};
use std::{fs, path::Path};

fn package(data: &[u8]) -> Result<Value> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    run(path, "init", json!({}))?;
    let source = path.join("input.json");
    fs::write(&source, data)?;
    let item = run(
        path,
        "import",
        json!({"request":"import","format":"json","path":source}),
    )?;
    let export = path.join("portable.json");
    run(
        path,
        "export",
        json!({"request":"export","id":item["id"],"path":export}),
    )?;
    Ok(serde_json::from_slice(&fs::read(export)?)?)
}

fn restore(path: &Path, name: &str, contents: &Value) -> Result<Value> {
    let file = path.join(format!("{name}.json"));
    fs::write(&file, serde_json::to_vec(contents)?)?;
    let receipt = run(path, "restore", json!({"request":name,"path":file}))?;
    run(path, "get", json!({"id":receipt["id"]}))
}

#[test]
fn restored_projections_use_local_ids_with_historical_interpretations() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    run(path, "init", json!({}))?;
    let mut data = package(br#"[{"value":1},{"value":2}]"#)?;
    let original = &mut data["originals"][0]["metadata"];
    original["tables"] = json!(["sample"]);
    let original = original.clone();
    let item = restore(path, "first", &data)?;
    let meta = &item["originals"][0];
    assert_ne!(meta["id"], original["id"]);
    assert_ne!(meta["revision"], original["revision"]);
    assert_eq!(meta["projected_rows"], 2);
    assert!(meta.get("delivery").is_none());
    assert!(meta.get("interpretation").is_none());
    for key in ["delivery", "interpretation", "tables", "source", "revision"] {
        assert_eq!(meta["historical"][key], original[key]);
    }
    let input = json!({"id":item["id"],"artifact":meta["id"]});
    let rows = run(path, "query", input.clone())?;
    assert_eq!(rows["rows"][0]["_artifact"], meta["id"]);
    assert_eq!(
        rows["rows"][0]["_portable_origin"]["_artifact"],
        original["id"]
    );
    assert_ne!(
        rows["rows"][0]["_delivery"],
        original["delivery"]["delivery"]
    );
    assert!(
        run(
            path,
            "query",
            json!({"id":item["id"],"artifact":original["id"]})
        )
        .is_err()
    );
    let file = path.join("again.json");
    run(
        path,
        "export",
        json!({"id":item["id"],"request":"export","path":file}),
    )?;
    let again = restore(path, "second", &serde_json::from_slice(&fs::read(file)?)?)?;
    let next = &again["originals"][0];
    assert_eq!(next["projected_rows"], 2);
    assert_eq!(next["historical"]["previous"], meta["historical"]);
    let save = |name: &str, record: &Value| {
        run(
            path,
            "save",
            json!({"request":name,"id":record["id"],
        "revision":record["revision"],"title":name,"artifact":record["originals"][0]["id"],"query":{"op":"count"}}),
        )
    };
    let a = save("a", &item)?;
    let b = save("b", &again)?;
    let report = run(
        path,
        "compare_saved",
        json!({"a":[{"selection":a["id"]}],"b":[{"selection":b["id"]}],"method":{}}),
    )?;
    assert_eq!(report["inputs"][0]["artifact"], meta["id"]);
    assert_eq!(report["inputs"][1]["artifact"], next["id"]);
    Ok(())
}

#[test]
fn an_unavailable_projection_is_distinct_from_no_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    run(path, "init", json!({}))?;
    for (label, input) in [("empty", &b"[]"[..]), ("invalid", &b"truncated"[..])] {
        let item = restore(path, label, &package(input)?)?;
        let meta = &item["originals"][0];
        let query = run(
            path,
            "query",
            json!({"id":item["id"],"artifact":meta["id"],"query":{"op":"count"}}),
        );
        if label == "empty" {
            assert_eq!(meta["projected_rows"], 0);
            assert_eq!(query?["rows"][0]["count"], 0);
        } else {
            assert!(meta.get("projected_rows").is_none());
            assert_eq!(meta["historical"]["interpretation"], "unavailable");
            assert!(meta["historical"]["reason"].is_string());
            assert!(query.is_err());
        }
    }
    Ok(())
}

#[test]
fn mismatched_references_and_missing_rows_fail_atomically() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let start = run(path, "init", json!({}))?;
    let data = package(br#"[{"value":1},{"value":2}]"#)?;
    for (pointer, value) in [
        ("/rows/0/_artifact", json!("dangling")),
        ("/rows/0/_source", json!("another")),
        ("/rows/0/_delivery", json!("other")),
        ("/rows/0/_index", json!(1)),
        ("/originals/0/metadata/delivery/rows", json!(3)),
        ("/originals/0/metadata/interpretation", json!("unavailable")),
        ("/originals/0/metadata/delivery/recording", json!("other")),
        ("/rows", json!([])),
    ] {
        let mut changed = data.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        assert!(restore(path, "bad", &changed).is_err(), "{pointer}");
        assert_eq!(
            run(path, "status", json!({}))?["revision"],
            start["revision"]
        );
    }
    Ok(())
}
