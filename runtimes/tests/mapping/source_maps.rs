use hunin_runtimes::{
    Limits,
    source_maps::{Binding, BoundMap, digest},
};

#[test]
fn mapping_is_build_bound_and_does_not_fill_unmapped_gaps_or_other_lines() {
    let generated = b"function a(){return 1}";
    let map = br#"{"version":3,"file":"out.js","sources":["original.ts"],"sourcesContent":["export function resize() { return 1 }"],"names":["resize"],"mappings":"AAAAA,K"}"#;
    let binding = Binding {
        generated_sha256: digest(generated),
        map_sha256: digest(map),
    };
    let bound = BoundMap::parse(generated, map, &binding, Limits::default()).unwrap();
    let original = bound.lookup(0, 0).unwrap();
    assert_eq!(original.source, "original.ts");
    assert_eq!(original.line, 0);
    assert_eq!(original.column, 0);
    assert_eq!(original.name.as_deref(), Some("resize"));
    assert!(bound.lookup(0, 5).is_none());
    assert!(bound.lookup(1, 0).is_none());
    assert!(BoundMap::parse(b"another build", map, &binding, Limits::default()).is_err());
    assert!(
        BoundMap::parse(
            generated,
            br#"{"version":3,"sources":[],"names":[],"mappings":""}"#,
            &binding,
            Limits::default()
        )
        .is_err()
    );
    let records = bound.records("script").unwrap();
    let reopened = BoundMap::from_records(&records.records).unwrap();
    assert_eq!(reopened.lookup(0, 0), Some(original));
    assert!(reopened.lookup(0, 8).is_none());
}

#[test]
fn retained_map_lookup_survives_container_removal_and_database_reopen() {
    use hunin_core::{
        project::Project,
        query::{Query, QueryLimits},
        records::SourceDefinition,
    };
    use serde_json::json;
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "maps").unwrap();
    let investigation = project
        .create_investigation("i", "compiler bindings", json!({}))
        .unwrap();
    let run = project.create_run(&investigation, "r", json!({})).unwrap();
    let generated = b"function resize(){return 7}";
    let map=br#"{"version":3,"sources":["preview.ts"],"sourcesContent":["export function resize(){return 7}"],"names":["resize"],"mappings":"AAAAA,K"}"#;
    let raw = project.directory().join("tmp/build.map");
    std::fs::write(&raw, map).unwrap();
    let binding = Binding {
        generated_sha256: digest(generated),
        map_sha256: digest(map),
    };
    let bound = BoundMap::parse(generated, map, &binding, Limits::default()).unwrap();
    let extraction = bound.records("build").unwrap();
    let source = project
        .register_source(
            &run,
            SourceDefinition {
                id: "compiler-map".into(),
                target: None,
                schemas: extraction.schemas,
                clocks: vec![],
                interpretation: "source-map-v3".into(),
                metadata: extraction.metadata,
            },
        )
        .unwrap();
    source.ready(json!({})).unwrap();
    source.append(&extraction.records).unwrap();
    source.close(json!({})).unwrap();
    std::fs::remove_file(&raw).unwrap();
    drop(source);
    drop(project);
    let reopened = Project::open(directory.path(), "maps").unwrap();
    let mut query = Query::new(run);
    query.source = Some("compiler-map".into());
    let page = reopened
        .query(&query, QueryLimits::default(), None)
        .unwrap();
    let records = page
        .records
        .into_iter()
        .map(|entry| entry.record.unwrap())
        .collect::<Vec<_>>();
    let restored = BoundMap::from_records(&records).unwrap();
    assert_eq!(restored.lookup(0, 0), bound.lookup(0, 0));
    assert!(restored.lookup(0, 5).is_none());
}

fn parse_map(generated: &[u8], map: &[u8], limits: Limits) -> BoundMap {
    let binding = Binding {
        generated_sha256: digest(generated),
        map_sha256: digest(map),
    };
    BoundMap::parse(generated, map, &binding, limits).unwrap()
}

#[test]
fn retained_maps_detect_lost_trailing_segments_even_when_ordinals_are_contiguous() {
    let map = br#"{"version":3,"sources":["a.ts"],"names":[],"mappings":"AAAA,K"}"#;
    let bound = parse_map(b"f()", map, Limits::default());
    let mut rows = bound.records("script").unwrap().records;
    let gap = rows.pop().unwrap();
    assert_eq!(gap.payload["ordinal"], 1);
    assert!(bound.lookup(0, 5).is_none());
    assert!(BoundMap::from_records(&rows).is_err());
}

#[test]
fn retained_maps_check_source_counts_and_still_read_legacy_headers() {
    let map = br#"{"version":3,"sources":["a.ts","unused.ts"],"names":[],"mappings":"AAAA"}"#;
    let bound = parse_map(b"f()", map, Limits::default());
    let mut rows = bound.records("script").unwrap().records;
    rows.reverse();
    let restored = BoundMap::from_records(&rows).unwrap();
    assert_eq!(restored.lookup(0, 0), bound.lookup(0, 0));
    rows.retain(|row| row.id != "source:1");
    assert!(BoundMap::from_records(&rows).is_err());
    let header = rows.last_mut().unwrap().payload.as_object_mut().unwrap();
    header.remove("source_count").unwrap();
    assert!(BoundMap::from_records(&rows).is_err());
    rows.last_mut()
        .unwrap()
        .payload
        .as_object_mut()
        .unwrap()
        .remove("segment_count")
        .unwrap();
    let legacy = BoundMap::from_records(&rows).unwrap();
    assert_eq!(legacy.lookup(0, 0), bound.lookup(0, 0));
}

#[test]
fn bun_projection_charges_wrapper_identity_before_accepting_a_location() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use hunin_runtimes::v8;
    use serde_json::json;

    let generated = b"f()";
    let map = br#"{"version":3,"sources":["a.ts"],"names":[],"mappings":"AAAA"}"#;
    let wrapper = br#"{"version":3,"sources":["a.js"],"sourcesContent":["f()"],"names":[],"mappings":"AAAA"}"#;
    let source = format!(
        "//# sourceMappingURL=data:application/json;base64,{}",
        STANDARD.encode(wrapper)
    );
    let report = json!({
        "runtime": {"bun": "1.4.4"},
        "scripts": [{"source": source, "sha256": digest(source.as_bytes()), "scriptId": "7"}]
    });
    let profile = json!({
        "startTime": 1, "endTime": 2,
        "nodes": [{"id": 1, "callFrame": {
            "functionName": "f", "scriptId": "7", "url": "a.js",
            "lineNumber": 0, "columnNumber": 0
        }}]
    });
    let records = v8::extract(
        &serde_json::to_vec(&profile).unwrap(),
        "p",
        Limits::default(),
    )
    .unwrap()
    .records;
    let project = |max_output_bytes| {
        let limits = Limits {
            max_output_bytes,
            ..Limits::default()
        };
        parse_map(generated, map, limits).project_bun(&report, &records, "p")
    };
    let result = project(usize::MAX).unwrap();
    assert_eq!(result.records.len(), 1);
    let row = &result.records[0];
    assert_eq!(row.payload["runtime_map_sha256"], digest(wrapper));
    let required = serde_json::to_vec(row).unwrap().len();
    project(required).unwrap();
    assert!(project(required - 1).is_err());
}

#[test]
fn repeated_source_names_and_resolved_roots_are_bounded_during_decode() {
    use serde_json::json;
    let generated = b"f()";
    let repeated = "a".repeat(512);
    for map in [
        json!({"version": 3, "sources": ["a.ts"], "names": [repeated], "mappings": "AAAAA,CAAAA,CAAAA"}),
        json!({"version": 3, "sources": ["a.ts", "b.ts", "c.ts"], "sourceRoot": repeated, "names": [], "mappings": "AAAA"}),
    ] {
        let bytes = serde_json::to_vec(&map).unwrap();
        let binding = Binding {
            generated_sha256: digest(generated),
            map_sha256: digest(&bytes),
        };
        let limits = Limits {
            max_output_bytes: 1024,
            ..Limits::default()
        };
        let error = BoundMap::parse(generated, &bytes, &binding, limits).unwrap_err();
        assert!(error.to_string().contains("budget"), "{error}");
    }
}
