//! read through the installed interface, with no active application or writer.
use super::stdio;

use hunin_core::{
    control::{Controller, RunIntent},
    project::Project,
    records::{Record, SourceDefinition, SourceHandle, Spool},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Output},
};

fn call(root: &Path, args: &[&str]) -> Output {
    let config = root.join("test-config.json");
    std::fs::write(
        &config,
        json!({"data_root":root,"project":"renderer"}).to_string(),
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_hunin"))
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .unwrap()
}

fn read(root: &Path, args: &[&str]) -> Value {
    let mut cmd = vec!["--json"];
    cmd.extend_from_slice(args);
    let output = call(root, &cmd);
    assert!(output.status.success(), "{cmd:?} {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn profile(root: &Path) -> (Project, String, SourceHandle, Vec<Record>) {
    let p = Project::create(root, "renderer").unwrap();
    let investigation = p.create_investigation("i", "frame", json!({})).unwrap();
    let id = Project::new_id().unwrap();
    let run = p.create_run(&investigation, &id, json!({})).unwrap();
    let node = |id, name: &str, children: &[u64]| json!({"id":id,"children":children,"callFrame":{"functionName":name,"scriptId":"1","url":"render.js","lineNumber":0,"columnNumber":0}});
    let raw = json!({"nodes":[node(1,"render",&[2]),node(2,"draw",&[])],"samples":[2,2,1],"timeDeltas":[1,1,1],"startTime":0,"endTime":3});
    let v8 = hunin_runtimes::v8::extract(raw.to_string().as_bytes(), "target", Default::default())
        .unwrap();
    let source = p
        .register_source(
            &run,
            SourceDefinition {
                id: "code".into(),
                target: None,
                schemas: v8.schemas,
                clocks: v8.clocks,
                interpretation: "fixture".into(),
                metadata: json!({}),
            },
        )
        .unwrap();
    (p, id, source, v8.records)
}

#[test]
fn sealed_replay_keeps_a_single_authoritative_profile_without_a_new_trial() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (p, id, source, rows) = profile(root);
    source.ready(json!({})).unwrap();
    let mut spool = Spool::new(&p.directory().join("tmp")).unwrap();
    for row in &rows {
        spool.push(row).unwrap();
    }
    let seal = spool.seal(&source).unwrap();
    drop(spool);
    source
        .append_batch("extraction-0", &rows[..rows.len() - 1])
        .unwrap();
    let pinned = source.close(json!({"interrupted":true})).unwrap();
    let summary = read(root, &["inspect", &id, "--sources"]);
    let progress = &summary["data"]["sources"][0]["import"];
    assert_eq!(progress["sealed_file_available_now"], true);
    assert_eq!(progress["committed_rows"], rows.len() - 1);
    let replay = read(root, &["request", "replay", &id, "--source", "code"]);
    assert_eq!(replay["receipt"]["source"], seal.attempt());
    let current = read(root, &["inspect", &id, "--hotspots"]);
    let sources = current["data"]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0]["source"], seal.attempt());
    assert_eq!(sources[0]["items"][0]["total"], 3.);
    assert_eq!(sources[0]["retention_complete"], false);
    let old = read(root, &["inspect", &format!("{id}@{pinned}"), "--hotspots"]);
    assert_eq!(old["data"]["sources"][0]["source"], "code");
    assert_eq!(
        read(root, &["history"])["data"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn retained_profiles_survive_client_exit_and_preserve_citations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (p, id, source, rows) = profile(root);
    let before = p.revision().unwrap();
    source.ready(json!({})).unwrap();
    source.append_batch("batch", &rows).unwrap();
    let live = p.revision().unwrap();
    source
        .close(json!({"supported_retention_complete":false,"warnings":["dropped observations"]}))
        .unwrap();
    drop(source);
    let revision = p.revision().unwrap();
    let prefix = &id[..8];
    assert_eq!(
        read(root, &["history"])["data"]["items"][0]["ref"]["id"],
        id
    );
    assert_eq!(read(root, &["inspect", prefix])["data"]["ref"]["id"], id);
    assert_eq!(
        read(root, &["inspect", prefix, "--sources"])["data"]["sources"][0]["id"],
        "code"
    );
    assert_eq!(
        read(
            root,
            &[
                "inspect",
                prefix,
                "--records",
                "--source",
                "code",
                "--schema",
                "v8.sample"
            ]
        )["data"]["records"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    let old = format!("{prefix}@{before}");
    assert!(
        !call(root, &["inspect", &old, "--hotspots"])
            .status
            .success()
    );
    let top = read(root, &["inspect", prefix, "--hotspots", "--limit", "1"]);
    let at = read(
        root,
        &["inspect", &format!("{prefix}@{live}"), "--hotspots"],
    );
    assert_eq!(at["data"]["sources"][0]["closed"], false);
    assert!(at["data"]["sources"][0]["retention_complete"].is_null());
    assert_eq!(top["data"]["sources"][0]["retention_complete"], false);
    let report = call(root, &["inspect", prefix, "--hotspots"]);
    assert!(
        String::from_utf8(report.stdout)
            .unwrap()
            .contains("dropped observations")
    );
    let group = &top["data"]["sources"][0]["items"][0];
    assert_eq!(group["total"], 3.);
    assert_eq!(group["rows"][0]["value"], 2.);
    assert_eq!(group["rows"][0]["function"], "draw");
    let stack = read(root, &["inspect", prefix, "--stacks"]);
    let frames = &stack["data"]["sources"][0]["items"][0]["frames"];
    assert_eq!(frames[0]["function"], "draw");
    assert_eq!(frames[1]["function"], "render");
    let one = read(
        root,
        &[
            "inspect", prefix, "--source", "code", "--record", "sample:0", "--stack",
        ],
    );
    assert_eq!(one["data"]["stack"][0]["function"], "draw");
    let search = read(root, &["find", "--symbol", "draw", "--run", prefix]);
    assert!(
        !search["data"]["items"].as_array().unwrap().is_empty(),
        "{search}"
    );
    let exported = read(root, &["export", prefix]);
    assert_eq!(exported["data"]["items"][0]["ref"]["id"], id);
    assert!(
        !call(root, &["inspect", prefix, "--hotspots", "--sources"])
            .status
            .success()
    );
    assert!(
        !call(
            root,
            &[
                "inspect",
                prefix,
                "--records",
                "--source",
                "absent",
                "--schema",
                "v8.sample"
            ]
        )
        .status
        .success()
    );
    let key = Project::new_id().unwrap();
    let pin = format!("{prefix}@{live}");
    let args = [
        "inspect",
        &pin,
        "--hotspots",
        "--detach",
        "--request-id",
        &key,
    ];
    let queued = read(root, &args);
    assert_eq!(queued["receipt"]["request_id"], key);
    let done = read(root, &["wait", &key, "--timeout", "30"]);
    assert_eq!(done["view"], live);
    assert_eq!(done["data"], at["data"]);
    assert_eq!(read(root, &args), done);
    assert!(
        !call(
            root,
            &[
                "inspect",
                prefix,
                "--stacks",
                "--detach",
                "--request-id",
                &key
            ]
        )
        .status
        .success()
    );
    let mcp = |name, args: Value| {
        let mut cmd = stdio::cli();
        cmd.arg(root.join("test-config.json"));
        let reply = stdio::call(cmd, name, &args);
        assert_eq!(reply["isError"], false, "{reply}");
        serde_json::from_str::<Value>(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let second = Project::new_id().unwrap();
    let request = json!({"project":p.binding(),"request_id":second,"intent":{
        "kind":"profile","ref":{"kind":"run","id":id,"view":revision.to_string()},"mode":"stacks"
    }});
    let submit = mcp("hunin_measure", request);
    assert_eq!(submit["receipt"]["request_id"], second);
    let finished = read(root, &["wait", &second, "--timeout", "30"]);
    assert_eq!(finished["data"], stack["data"]);
    let fetched = mcp(
        "hunin_open",
        json!({"project":p.binding(),"lookup":{"request_id":second}}),
    );
    assert_eq!(fetched["view"], revision.to_string());
    assert_eq!(fetched["data"]["sources"][0]["items"][0]["frames"], *frames);
    assert_eq!(p.revision().unwrap(), revision);
}

#[test]
fn a_conditional_comparison_is_a_report_but_never_passes_a_gate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "renderer").unwrap();
    let investigation = p.create_investigation("i", "frame", json!({})).unwrap();
    let controller = Controller::new(p.clone());
    let a = Project::new_id().unwrap();
    let b = Project::new_id().unwrap();
    let c = Project::new_id().unwrap();
    let d = Project::new_id().unwrap();
    for (id, time) in [(&a, 100), (&b, 75), (&c, 120), (&d, 85)] {
        let run = p.create_run(&investigation, id, json!({})).unwrap();
        let key = controller
            .submit_known(
                id,
                RunIntent::Launch {
                    run: run.clone(),
                    arguments: json!({"native_command":1,"language":"rust"}),
                },
            )
            .unwrap()
            .outcome
            .request;
        let dispatched = controller.dispatch(&key).unwrap();
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: "code".into(),
                    target: None,
                    schemas: vec![],
                    clocks: vec![],
                    interpretation: "fixture".into(),
                    metadata: json!({}),
                },
            )
            .unwrap();
        source.close(json!({"complete":true})).unwrap();
        controller.complete(&key,dispatched.generation,true,json!({"elapsed_ns":time,"source":"code","application_success":true,"collection_complete":true})).unwrap();
    }
    let revision = p.revision().unwrap();
    let mut args = vec!["compare", &a[..8], &b[..8], "--quantity", "capture_elapsed"];
    let result = read(root, &args);
    assert_eq!(result["data"]["result"]["ratio"], 0.75);
    assert_eq!(result["data"]["result"]["status"], "conditional");
    let groups = read(
        root,
        &[
            "compare",
            &format!("{a},{c}"),
            &format!("{b},{d}"),
            "--quantity",
            "capture_elapsed",
        ],
    );
    assert_eq!(groups["data"]["result"]["baseline_mean"], 110.);
    assert_eq!(groups["data"]["result"]["changed_mean"], 80.);
    args.extend(["--max-increase", "10"]);
    let output = call(root, &args);
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("command spawn through reap"));
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("inconclusive")
    );
    assert_eq!(p.revision().unwrap(), revision);
}

#[test]
fn history_paging_keeps_process_local_tokens_out_of_output() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "renderer").unwrap();
    let i = p.create_investigation("i", "runs", json!({})).unwrap();
    for n in 0..65 {
        p.create_run(&i, &format!("r{n}"), json!({})).unwrap();
    }
    let first = read(root, &["history"]);
    assert_eq!(first["next_page"], 2);
    assert!(first.get("cursor").is_none());
    let second = read(root, &["history", "--page", "2"]);
    assert_eq!(second["data"]["items"][0]["ref"]["id"], "r64");
    assert!(second.get("next_page").is_none());
    assert!(!call(root, &["history", "--page", "3"]).status.success());
}

#[test]
#[ignore = "large profile, run with the scale suite"]
fn large_profile_reopens_and_ranks_all_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (p, id, source, rows) = profile(root);
    source.ready(json!({})).unwrap();
    source.append_batch("batch", &rows).unwrap();
    let pinned = p.revision().unwrap();
    let sample = rows.iter().find(|r| r.id == "sample:2").unwrap();
    for start in (0..100_001).step_by(256) {
        let rows: Vec<_> = (start..(start + 256).min(100_001))
            .map(|i| {
                let mut row = sample.clone();
                row.id = format!("sample:{}", i + 3);
                row
            })
            .collect();
        source
            .append_batch(&format!("more-{start}"), &rows)
            .unwrap();
    }
    source
        .close(json!({"supported_retention_complete":true}))
        .unwrap();
    drop(source);
    drop(p);
    let old = read(root, &["inspect", &format!("{id}@{pinned}"), "--hotspots"]);
    let old = &old["data"]["sources"][0];
    assert_eq!(old["closed"], false);
    assert_eq!(old["items"][0]["total"], 3.);
    assert_eq!(old["items"][0]["rows"][0]["function"], "draw");
    let latest = read(root, &["inspect", &id, "--hotspots"]);
    let latest = &latest["data"]["sources"][0];
    assert_eq!(latest["retention_complete"], true);
    assert_eq!(latest["items"][0]["total"], 100_004.);
    assert_eq!(latest["items"][0]["rows"][0]["function"], "render");
    assert_eq!(latest["items"][0]["rows"][0]["value"], 100_002.);
}
