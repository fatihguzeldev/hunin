//! Guide content and the stage receipt refer to the same embedded bytes.
use super::{Result, text, tools};
use hunin_runtimes::sdk;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const LANGUAGES: &[&str] = &[
    "javascript",
    "typescript",
    "python",
    "php",
    "ruby",
    "go",
    "rust",
    "c",
    "cpp",
    "java",
    "csharp",
    "browser",
];
pub fn digest(language: &str) -> Result<String> {
    let mut files = sdk::bundle(language)?.to_vec();
    files.sort_by_key(|(name, _)| *name);
    let mut sha = Sha256::new();
    for (name, contents) in files {
        for s in [name, contents] {
            sha.update((s.len() as u64).to_be_bytes());
            sha.update(s.as_bytes());
        }
    }
    Ok(format!("{:x}", sha.finalize()))
}

pub fn guide(a: &Value) -> Result<Value> {
    if a.get("tool").is_some() {
        if ["language", "runtime", "browser", "topic"]
            .iter()
            .any(|k| a.get(k).is_some())
        {
            return Err("choose tool or language".into());
        }
        return tools::guide(a);
    }
    if a.get("action").is_some() {
        return Err("action needs tool".into());
    }
    if a.get("language").is_none() {
        if ["runtime", "browser", "topic"]
            .iter()
            .any(|k| a.get(k).is_some())
        {
            return Err("language required".into());
        }
        return Ok(
            json!({"languages":LANGUAGES,"topics":["quickstart","api","records","build","limits","troubleshoot"],"tools":tools::list().iter().map(|t|&t["name"]).collect::<Vec<_>>()}),
        );
    }
    let language = text(a, "language")?;
    let topic = a["topic"].as_str().unwrap_or("quickstart");
    if !matches!(
        topic,
        "api"
            | "quickstart"
            | "records"
            | "build"
            | "limits"
            | "troubleshoot"
            | "verify"
            | "execution"
    ) {
        return Err("unknown guide topic".into());
    }
    let browser = a["browser"].as_str();
    if browser.is_some_and(|b| !matches!(b, "chromium" | "firefox"))
        || browser.is_some() && !matches!(language, "javascript" | "browser")
    {
        return Err("unsupported browser SDK target".into());
    }
    let lang = if browser.is_some() {
        "browser"
    } else {
        language
    };
    let (runtimes, build, record, finish) = match lang {
        "typescript" | "javascript" | "browser" => (
            if lang == "browser" {
                "node"
            } else {
                "node deno bun"
            },
            "export run(h) in the staged module. Node must support the selected file extension.",
            r#"h.record("cache_release",{cache:"images",bytes:4096})"#,
            r#"h.complete("cache_release")"#,
        ),
        "python" => (
            "python pypy",
            "define run(h) in probe.py",
            r#"h.record("cache_release", {"cache":"images","bytes":4096})"#,
            r#"h.complete("cache_release")"#,
        ),
        "php" => (
            "php",
            "define run(Hunin $h) in probe.php",
            r#"$h->record("cache_release", ["cache"=>"images","bytes"=>4096]);"#,
            r#"$h->complete("cache_release");"#,
        ),
        "ruby" => (
            "ruby",
            "define run(h) in probe.rb",
            r#"h.record("cache_release", {"cache"=>"images","bytes"=>4096})"#,
            r#"h.complete("cache_release")"#,
        ),
        "go" => (
            "executable",
            "go build -o probe probe.go hunin.go",
            r#"h.Record("cache_release", map[string]any{"cache":"images","bytes":4096})"#,
            r#"h.Complete("cache_release")"#,
        ),
        "rust" => (
            "executable",
            "rustc --edition=2024 probe.rs",
            r#"h.record("cache_release", hunin::object([("cache","images".into()),("bytes",4096_u64.into())]));"#,
            r#"h.complete("cache_release");"#,
        ),
        "java" => (
            "java",
            "javac Hunin.java Probe.java",
            r#"h.record("cache_release", java.util.Map.of("cache","images","bytes",4096L));"#,
            r#"h.complete("cache_release");"#,
        ),
        "csharp" => (
            "dotnet",
            "dotnet build Probe.csproj",
            r#"h.Record("cache_release", new Dictionary<string,object>{{"cache","images"},{"bytes",4096}});"#,
            r#"h.Complete("cache_release");"#,
        ),
        "c" | "cpp" => (
            "executable",
            if lang == "c" {
                "cc probe.c -o probe"
            } else {
                "c++ probe.cpp -o probe"
            },
            r#"hunin_field fields[] = {{"cache",hunin_string("images")},{"bytes",hunin_unsigned(4096)}}; hunin_record(h,"cache_release",hunin_object(fields,2));"#,
            r#"hunin_complete(h,"cache_release");"#,
        ),
        _ => return Err("unsupported language".into()),
    };
    if let Some(runtime) = a["runtime"].as_str()
        && !runtimes.split_whitespace().any(|r| r == runtime)
    {
        return Err("incompatible language and runtime".into());
    }
    let files = sdk::bundle(lang)?;
    let (entry, example) = files
        .iter()
        .find(|(n, _)| n.to_lowercase().starts_with("probe.") && !n.ends_with("csproj"))
        .ok_or("missing bundled example")?;
    let example = if lang == "browser" {
        include_str!("../../../runtimes/sdk/probe.mjs")
    } else {
        example
    };
    let bundle = digest(lang)?;
    let mut result = json!({"language":lang,"runtimes":runtimes.split_whitespace().collect::<Vec<_>>(),"topic":topic,
        "files":files.iter().map(|f|f.0).collect::<Vec<_>>(),"entry":entry,"example":example,
        "build":build,"bundle":bundle,"next":{"name":"hunin_configure","arguments":{"action":"stage_sdk","details":{"language":lang,"bundle":bundle}},"missing":["project","request_id"]},
        "limits":{"events":1024,"output_bytes":65536,"custom_records":256,"report_bytes":1048576},
        "verify":"Check application outcome, collection, drops and expected event fields separately. The input label supplies no fixture data."});
    if matches!(topic, "records" | "api") {
        result["records"] = json!({"schemas":{"cache_release":{"$many":{"cache":"string","bytes":{"$type":"unsigned","unit":"bytes"}}}},
            "record":record,"complete":finish,
            "contract":"Declare details.schemas before binding. record snapshots a local row. Call complete once for a finished $many traversal, even if empty. No complete for a singleton. Check retained, dropped and completion after delivery."});
    }
    Ok(result)
}
