use base64::{Engine as _, engine::general_purpose::STANDARD};
use hunin_cpuprofile::decode;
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
