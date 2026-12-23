use base64::{Engine as _, engine::general_purpose::STANDARD};
use hunin_cpuprofile::{decode, decode_bound};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn digest(bytes: &str) -> String {
    format!("{:x}", Sha256::digest(bytes.as_bytes()))
}
fn profile() -> Value {
    let map = json!({"version":3,"mappings":"AAAAA","sources":["app.ts"],"names":["original"]})
        .to_string();
    let code = "function m(){}";
    json!({"nodes":[{"id":1,"callFrame":{"scriptId":"42","url":"app.js","functionName":"m","lineNumber":0,"columnNumber":4}}],
        "samples":[1],"scripts":[{"scriptId":"42","url":"app.js","sha256":digest(code),"source":code,"map":map,"map_sha256":digest(&map)}]})
}
fn decoded(input: &Value) -> Vec<Value> {
    decode(&serde_json::to_vec(input).unwrap()).unwrap()
}

#[test]
fn generated_location_survives_wrong_build_map_url_or_conflicting_script() {
    let input = profile();
    let matched = decoded(&input);
    let frame = &matched.last().unwrap()["stack"][0];
    assert_eq!(frame["original"]["file"], "app.ts");
    assert_eq!(frame["original"]["name"], "original");
    assert_eq!(frame["name"], "m");
    assert_eq!(frame["file"], "app.js");
    assert_eq!(frame["build"], input["scripts"][0]["sha256"]);
    assert_eq!(frame["mapping"], input["scripts"][0]["map_sha256"]);
    for setting in ["url", "source", "map", "sha256", "map_sha256", "duplicate"] {
        let mut bad = input.clone();
        if setting == "duplicate" {
            bad["scripts"]
                .as_array_mut()
                .unwrap()
                .push(input["scripts"][0].clone());
        } else {
            bad["scripts"][0][setting] = json!("different");
        }
        let rows = decoded(&bad);
        assert!(rows[2]["reason"].is_string());
        let frame = &rows.last().unwrap()["stack"][0];
        assert!(frame.get("original").is_none());
        assert_eq!(frame["columnNumber"], 4);
    }
}

#[test]
fn separately_supplied_map_cannot_name_another_bound_module() {
    for (field, file) in [
        ("javascript_file", "/project/app.js"),
        ("loader_file", r"C:\project\app.js"),
    ] {
        let mut input = profile();
        input["scripts"][0][field] = json!(file);
        for name in [file, "app.js", "other.js", "elsewhere/app.js"] {
            let mut map: Value =
                serde_json::from_str(input["scripts"][0]["map"].as_str().unwrap()).unwrap();
            map["file"] = json!(name);
            let text = map.to_string();
            input["scripts"][0]["map"] = json!(text);
            input["scripts"][0]["map_sha256"] = json!(digest(&text));
            let rows = decoded(&input);
            let frame = &rows.last().unwrap()["stack"][0];
            assert_eq!(frame["build"], input["scripts"][0]["sha256"]);
            assert_eq!(frame["columnNumber"], 4);
            if name == file || name == "app.js" {
                assert_eq!(frame["original"]["file"], "app.ts");
            } else {
                assert_eq!(rows[2]["reason"], "map names a different generated file");
                assert!(frame.get("original").is_none());
                assert!(frame.get("mapping").is_none());
            }
        }
    }
}

#[test]
fn embedded_map_is_bound_to_script_and_does_not_cross_generated_lines() {
    let mut input = profile();
    let encoded = STANDARD.encode(input["scripts"][0]["map"].as_str().unwrap());
    let source =
        format!("function m(){{}}\n//# sourceMappingURL=data:application/json;base64,{encoded}");
    input["scripts"][0] =
        json!({"scriptId":"42","url":"app.js","sha256":digest(&source),"source":source});
    assert_eq!(decoded(&input)[3]["stack"][0]["original"]["file"], "app.ts");
    input["nodes"][0]["callFrame"]["lineNumber"] = json!(1);
    assert!(decoded(&input)[3]["stack"][0].get("original").is_none());
}

#[test]
fn one_generated_line_can_span_two_original_modules() {
    let mut input = profile();
    let map = json!({"version":3,"mappings":"AAAAA,KCCEC","sources":["one.ts","two.ts"],
        "names":["one","two"]})
    .to_string();
    input["scripts"][0]["map"] = json!(map);
    input["scripts"][0]["map_sha256"] = json!(digest(&map));
    for (column, file, line, original_column) in [(4, "one.ts", 0, 0), (5, "two.ts", 1, 2)] {
        input["nodes"][0]["callFrame"]["columnNumber"] = json!(column);
        let rows = decoded(&input);
        let original = &rows.last().unwrap()["stack"][0]["original"];
        assert_eq!(original["file"], file);
        assert_eq!(original["lineNumber"], line);
        assert_eq!(original["columnNumber"], original_column);
    }
}

#[test]
fn engine_context_depends_on_an_unambiguous_script_and_matching_url() {
    let mut input = profile();
    input["scripts"][0]["executionContextId"] = json!(41);
    input["scripts"][0]["reason"] = json!("source not requested");
    for challenge in ["ok", "renamed", "ambiguous"] {
        let mut test = input.clone();
        if challenge == "renamed" {
            test["scripts"][0]["url"] = json!("other.js");
        } else if challenge == "ambiguous" {
            test["scripts"][0]["executionContextId"] = json!(42);
            test["scripts"]
                .as_array_mut()
                .unwrap()
                .push(input["scripts"][0].clone());
        }
        let rows = decoded(&test);
        let frame = &rows.last().unwrap()["stack"][0];
        assert!(frame.get("original").is_none());
        assert_eq!(frame["execution_context"] == 41, challenge == "ok");
        assert_eq!(frame.get("engine_sha256").is_some(), challenge == "ok");
    }
}

#[test]
fn javascriptcore_preserves_fractional_sample_start_and_missing_frames() {
    let binding = json!({"runtime":"bun","engine":"javascriptcore","worker":0,"pid":73});
    let input = json!({"startTime":1_798_020_654_634_960.5,"nodes":[{"id":1,"callFrame":{
      "scriptId":"0","functionName":"","url":"","lineNumber":-1,"columnNumber":-1}}],
      "samples":[1,1],"timeDeltas":[0,1111]});
    let rows = decode_bound(&serde_json::to_vec(&input).unwrap(), Some(&binding)).unwrap();
    assert_eq!(rows[2]["time_ns"], 1_798_020_654_634_960_500_i64);
    assert_eq!(rows[3]["time_ns"], 1_798_020_654_636_071_500_i64);
    assert_eq!(rows[3]["clock"], "javascriptcore.profile");
    assert_eq!(rows[3]["stack"][0]["name"], "");
    assert_eq!(rows[3]["stack"][0]["scope"], "engine");
}
