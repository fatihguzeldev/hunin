use hunin_app::{knowledge::select_ad_hoc, publication::publish};
use hunin_core::project::Project;
use serde_json::{Value, json};

#[test]
fn independent_delivery_is_atomic_replayable_and_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::create(dir.path(), "example").unwrap();
    let i = p
        .create_investigation("i", "publication", json!({}))
        .unwrap();
    let r = p.create_run(&i, "r", json!({})).unwrap();
    let send = |action: &str, details: Value| {
        let mut args = json!({"action":action,"details":details,"run":"r"});
        if matches!(action, "source" | "ready" | "gap" | "deliver" | "close") {
            args["source"] = json!("outside");
        }
        publish(&p, &args, "renderer", action == "check")
    };
    let t = send(
        "target",
        json!({"id":"display","identity":{"device":"test"}}),
    )
    .unwrap();
    let decl = json!({"role":"observer","target":{"kind":"target","run":"r","id":"display","view":t["revision"]},"interpretation":"test","schemas":{"frames":{"$many":{"bytes":{"$type":"unsigned","unit":"bytes"}}},"hits":{"$many":{"name":"string"}},"info":{"x":"boolean"}}});
    let s = send("source", decl.clone()).unwrap();
    assert_eq!(send("source", decl).unwrap(), s);
    let rows = json!({"delivery":"d","records":[{"id":"frame1","schema":"frames","subject":"frame","payload":{"bytes":4096}},{"id":"info","schema":"info","subject":"frame","payload":{"x":true}}]});
    assert!(send("deliver", rows.clone()).is_err());
    send(
        "ready",
        json!({"coverage":{"boundary":"invocation","population":"frames"}}),
    )
    .unwrap();
    let mut invalid = rows.clone();
    invalid["records"][1]["payload"]["x"] = json!("true");
    assert!(send("deliver", invalid.clone()).is_err());
    assert!(
        p.delivery(&r, "outside", "d", p.revision().unwrap())
            .is_err()
    );
    let delivery = send("deliver", rows.clone()).unwrap();
    assert_eq!(delivery["inserted"], 2);
    let view = delivery["revision"].as_u64().unwrap();
    assert_eq!(
        p.delivery(&r, "outside", "d", view).unwrap()["revision"],
        view
    );
    send(
        "gap",
        json!({"id":"lost","detail":"missed one","schemas":["frames"]}),
    )
    .unwrap();
    let mut close = json!({"outcome":"incomplete","schemas":{"frames":{"retained":1,"dropped":1,"complete":false},"hits":{"retained":1,"dropped":0,"complete":true},"info":{"retained":1,"dropped":0,"complete":true}}});
    assert!(send("close", close.clone()).is_err());
    close["schemas"]["hits"]["retained"] = json!(0);
    let cutoff = send("close", close.clone()).unwrap();
    assert_eq!(send("close", close).unwrap(), cutoff);
    assert_eq!(send("deliver", rows).unwrap()["revision"], view);
    assert_eq!(
        p.custom_coverage(&r, "outside", view).unwrap()["hits"]["complete"],
        false
    );
    let coverage = p
        .custom_coverage(&r, "outside", p.revision().unwrap())
        .unwrap();
    assert_eq!(coverage["hits"]["complete"], true);
    assert_eq!(coverage["info"]["complete"], true);
    assert_eq!(coverage["frames"]["complete"], false);
    let q = json!({"source":"outside","schema":"hits","where":{},"derive":"count","unit":"count","population":"frames","boundary":"invocation","evidence":{"kind":"one_per_occurrence","coverage":"exhaustive","zero":"empty_stream","scope":"frame hits"}});
    assert_eq!(
        select_ad_hoc(&p, &r, "hits", &q, view).unwrap()["result"]["value"],
        Value::Null
    );
    assert_eq!(
        select_ad_hoc(&p, &r, "hits", &q, p.revision().unwrap()).unwrap()["result"]["value"],
        0
    );
    let check = send(
        "check",
        json!({"id":"verdict","scope":"saved","outcome":"passed"}),
    )
    .unwrap();
    let predecessor = json!({"kind":"context","run":"r","id":"verdict","view":check["revision"]});
    assert!(
        send(
            "context",
            json!({"id":"correction","subject":"x","value":1,"corrects":predecessor})
        )
        .is_err()
    );
    assert!(
        send(
            "check",
            json!({"id":"different","scope":"new","outcome":"failed","corrects":predecessor})
        )
        .is_err()
    );
    send(
        "check",
        json!({"id":"same","scope":"saved","outcome":"failed","corrects":predecessor}),
    )
    .unwrap();
    let endpoint =
        |id: &str| json!({"kind":"record","run":"r","source":"outside","id":id,"view":view});
    let edge = json!({"id":"link","kind":"parent","from":endpoint("info"),"to":endpoint("frame1")});
    let link = send("relationship", edge.clone()).unwrap();
    send("context", json!({"id":"note","subject":"frame","value":1})).unwrap();
    assert_eq!(send("relationship", edge).unwrap(), link);
}

#[test]
fn server_rechecks_each_grant_and_producer_even_on_replay() {
    use hunin_app::sidecar::Server;
    use hunin_core::control::{Action, Controller, RequestId};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let server = Server(tmp.path().join("config.json"));
    let project = Project::create(&root, "example").unwrap();
    let investigation = project
        .create_investigation("i", "test", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let call = |tool: &str, grant: &str, publisher: &str, args: Value| -> Value {
        std::fs::write(
            &server.0,
            json!({"data_root":root,"project":"example","grants":[grant],"publisher":publisher})
                .to_string(),
        )
        .unwrap();
        let reply = server.call(tool, args);
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let publish = |action: &str, details: Value, expected: &str| {
        let mut args =
            json!({"action":action,"project":project.binding(),"run":"r","details":details});
        let source = matches!(action, "source" | "ready" | "gap" | "close" | "deliver");
        if source {
            args["source"] = json!("renderer");
        }
        let grant = format!("hunin_publish.{action}");
        let before = project.revision().unwrap();
        let denied = call("hunin_publish", "hunin_open", "renderer", args.clone());
        assert_eq!(denied["status"], "error", "{denied}");
        if expected == "committed" {
            assert_eq!(denied["error"]["code"], "unavailable", "{denied}");
        }
        if source && action != "source" {
            let wrong = call("hunin_publish", &grant, "different", args.clone());
            assert_eq!(wrong["error"]["code"], "unavailable", "{wrong}");
        }
        assert_eq!(project.revision().unwrap(), before);
        let r = call("hunin_publish", &grant, "renderer", args);
        assert_eq!(r["status"], expected, "{action}: {r}");
        if expected == "committed" {
            assert_eq!(r["receipt"]["action"], action);
            assert!(r["receipt"]["revision"].is_string());
        } else {
            assert_eq!(project.revision().unwrap(), before);
        }
        r["receipt"].clone()
    };
    let target = publish(
        "target",
        json!({"id":"screen","identity":{"display":"external"}}),
        "committed",
    );
    let mut source = json!({"target":{"kind":"target","run":"r","id":"screen","view":target["revision"]},
        "role":"observer","interpretation":"test","schemas":{"frame":{"$many":{"bytes":"unsigned"}}}});
    source["producer"] = json!("forged");
    publish("source", source.clone(), "error");
    source.as_object_mut().unwrap().remove("producer");
    publish("source", source, "committed");
    publish(
        "ready",
        json!({"coverage":{"population":"frames","boundary":"display"}}),
        "committed",
    );
    let rows = json!({"delivery":"frames","records":[
        {"id":"a","schema":"frame","subject":"view","payload":{"bytes":100}},
        {"id":"b","schema":"frame","subject":"view","payload":{"bytes":200}}
    ]});
    let mut invalid = rows.clone();
    invalid["records"][1]["payload"]["bytes"] = json!("private payload");
    let error = call(
        "hunin_publish",
        "hunin_publish.deliver",
        "renderer",
        json!({"project":project.binding(),"run":"r","source":"renderer","action":"deliver","details":invalid}),
    );
    assert_eq!(
        error["error"]["field"],
        json!(["details", "records", 1, "payload", "bytes"]),
        "{error}"
    );
    assert!(!error.to_string().contains("private payload"));
    let original = publish("deliver", rows.clone(), "committed");
    assert_eq!(original["inserted"], 2);
    let lookup = call(
        "hunin_open",
        "hunin_open",
        "renderer",
        json!({"project":project.binding(),"lookup":{"run":"r","source":"renderer","delivery":"frames"}}),
    );
    assert_eq!(lookup["status"], "complete", "{lookup}");
    assert_eq!(lookup["data"]["revision"], original["revision"], "{lookup}");
    let mut changed = rows.clone();
    changed["records"][1]["payload"]["bytes"] = json!(300);
    publish("deliver", changed.clone(), "error");
    publish(
        "gap",
        json!({"id":"missed","detail":"dropped one","schemas":["frame"]}),
        "committed",
    );
    publish(
        "close",
        json!({"outcome":"incomplete","schemas":{"frame":{"retained":2,"dropped":1,"complete":false}}}),
        "committed",
    );
    let verdict = publish(
        "check",
        json!({"id":"oracle","scope":"display","outcome":"passed"}),
        "committed",
    );
    publish(
        "context",
        json!({"id":"override","subject":"screen","value":true,
        "corrects":{"kind":"context","id":"oracle","run":"r","view":verdict["revision"]}}),
        "error",
    );
    publish(
        "context",
        json!({"id":"description","subject":"screen","value":"test"}),
        "committed",
    );
    let endpoint = |id: &str| json!({"kind":"record","run":"r","id":id,"source":"renderer","view":original["revision"]});
    publish(
        "relationship",
        json!({"id":"link","kind":"next","from":endpoint("a"),"to":endpoint("b")}),
        "committed",
    );

    let controller = Controller::new(project.clone());
    let key = RequestId {
        project: run.project.clone(),
        caller: "test".into(),
        id: "finish".into(),
    };
    controller
        .accept(&key, &run, Action::Finalize, json!({}))
        .unwrap();
    let job = controller.dispatch(&key).unwrap();
    controller
        .complete(&key, job.generation, true, json!({}))
        .unwrap();
    let final_view = project.revision().unwrap();
    let replay = publish("deliver", rows, "committed");
    assert_eq!(replay["revision"], original["revision"]);
    publish("deliver", changed, "error");
    publish(
        "deliver",
        json!({"delivery":"late","records":[{"id":"c","schema":"frame","subject":"view","payload":{"bytes":100}}]}),
        "error",
    );
    assert_eq!(project.revision().unwrap(), final_view);
}
