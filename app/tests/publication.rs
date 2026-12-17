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
