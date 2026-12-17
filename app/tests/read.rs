use base64::{Engine, engine::general_purpose::STANDARD};
use hunin_app::read::{find, open};
use hunin_core::{
    knowledge::Store,
    project::Project,
    records::{CustomSchemas, Record, SourceDefinition},
};
use serde_json::json;

#[test]
fn schema_declarations_and_rows_have_independent_pinned_reads() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let p = Project::create(root, "p").unwrap();
    let b = p.binding();
    let i = p.create_investigation("i", "question", json!({})).unwrap();
    let run = p.create_run(&i, "r", json!({})).unwrap();
    let schema = CustomSchemas::parse(
        &json!({"cache_release":{"$many":{"cache":"string","tags":["string"]}}}),
    )
    .unwrap();
    let source = p
        .register_source(
            &run,
            SourceDefinition {
                id: "s".into(),
                target: None,
                schemas: vec![],
                clocks: vec![],
                interpretation: "release".into(),
                metadata: json!({}),
            }
            .with_custom_schemas(schema)
            .unwrap(),
        )
        .unwrap();
    let store = Store::new(p.clone());
    let selector = json!({"selector":{"kind":"schema","key":"cache_release"},"mode":"browse"});
    let mut request = selector.clone();
    request["filters"] = json!({"run":"r"});
    let cold = find(root, &b, &request).unwrap();
    assert_eq!(cold["data"]["items"][0]["origin"], "declaration", "{cold}");
    let before = cold["view"].clone();
    while !store.maintain(false).unwrap().complete {}
    assert_eq!(
        find(root, &b, &selector).unwrap()["data"]["items"],
        cold["data"]["items"]
    );
    source.ready(json!({})).unwrap();
    let rows: Vec<_> = (0..66)
        .map(|i| Record {
            id: format!("id{i}"),
            schema: "cache_release".into(),
            schema_version: 1,
            subject: "s".into(),
            time: None,
            function: None,
            location: None,
            operation: None,
            payload: json!({"cache":"images","tags":[if i==65{"a".repeat(48000)}else{"a".into()}]}),
        })
        .collect();
    source.append_batch("d", &rows).unwrap();
    while !store.maintain(false).unwrap().complete {}
    let rev = p.revision().unwrap();
    let filters = json!({"run":"r","source":"s","schema":"cache_release"});
    let suggestion = find(root,&b,&json!({"selector":{"kind":"schema","key":"cache_releas"},"match":"fuzzy","filters":filters})).unwrap();
    let exact = &suggestion["data"]["items"][0]["next"]["arguments"];
    assert_eq!(exact["filters"], filters, "{suggestion}");
    assert_eq!(
        find(root, &b, exact).unwrap()["data"]["items"][0]["origin"],
        "record"
    );
    let hits = find(root, &b, &selector).unwrap();
    assert_eq!(hits["data"]["items"][0]["origin"], "record");
    let more = find(root, &b, &json!({"cursor":hits["cursor"]})).unwrap();
    assert_eq!(more["data"]["items"].as_array().unwrap().len(), 3);
    let details = json!({"source":"s","schema":"cache_release","filter":{"cache":"images"}});
    let earlier = open(
        root,
        &b,
        &json!({"action":"records","ref":{"kind":"run","id":"r","view":before},"details":details}),
    )
    .unwrap();
    assert_eq!(earlier["data"]["records"], json!([]));
    let first = open(
        root,
        &b,
        &json!({"action":"records","lookup":{"run":"r"},"details":details}),
    )
    .unwrap();
    assert_eq!(first["data"]["records"][0]["payload"]["cache"], "images");
    assert_eq!(first["data"]["coverage"]["complete"], false);
    let pos = first["cursor"].as_str().unwrap();
    assert!(find(root, &b, &json!({"cursor":pos})).is_err());
    assert!(open(root, &b, &json!({"cursor":format!("{pos}0")})).is_err());
    assert!(open(root, &b, &json!({"cursor":pos,"details":{}})).is_err());
    let last = open(root, &b, &json!({"cursor":pos})).unwrap();
    let hit = last["data"]["records"].as_array().unwrap().last().unwrap();
    assert_eq!(hit["details"], "value");
    let mut bytes = vec![];
    loop {
        let chunk=open(root,&b,&json!({"action":"value","ref":hit["ref"],"details":{"offset":bytes.len(),"length":24000}})).unwrap();
        bytes.extend(
            STANDARD
                .decode(chunk["data"]["base64"].as_str().unwrap())
                .unwrap(),
        );
        if chunk["data"]["next_offset"].is_null() {
            break;
        }
    }
    assert_eq!(
        serde_json::from_slice::<Record>(&bytes).unwrap().payload,
        rows[65].payload
    );
    let sources = open(root, &b, &json!({"action":"sources","lookup":{"run":"r"}})).unwrap();
    assert_eq!(
        sources["data"]["sources"][0]["coverage"]["cache_release"]["retained"],
        66
    );
    assert_eq!(
        open(
            root,
            &b,
            &json!({"lookup":{"run":"r","source":"s","delivery":"d"}})
        )
        .unwrap()["data"]["records"],
        66
    );
    assert_eq!(p.revision().unwrap(), rev);
}
