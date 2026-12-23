// The guidance and the bytes integrated by a target come from the same tree.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const LANGUAGES: &[&str] = &[
    "go", "python", "pypy", "node", "deno", "bun", "ruby", "php", "c", "cpp", "rust", "java",
    "csharp", "metal", "cuda",
];

macro_rules! files {
    ($dir:literal,$($file:literal),+) => {
        json!({$($file:include_str!(concat!($dir,"/",$file))),+})
    }
}
pub fn sdk(language: &str) -> Result<Value> {
    if let Some(example) = crate::sources::gpu::example(language) {
        return Ok(example);
    }
    let (files, build, argv) = match language {
        "go" => (
            files!("go", "hunin.go", "cpu.go", "probe.go"),
            json!([
                "go", "build", "-o", "probe", "hunin.go", "cpu.go", "probe.go"
            ]),
            json!(["./probe"]),
        ),
        "python" | "cpython" | "pypy" => (
            files!("python", "hunin.py", "probe.py"),
            Value::Null,
            json!([
                if language == "pypy" {
                    "pypy3"
                } else {
                    "python3"
                },
                "probe.py"
            ]),
        ),
        "node" | "nodejs" | "javascript" | "typescript" | "deno" | "bun" => {
            let mut files = files!("javascript", "hunin.mjs", "probe.mjs");
            let argv = match language {
                "deno" => json!([
                    "deno",
                    "run",
                    "--allow-env=HUNIN_SDK",
                    "--allow-write",
                    "probe.mjs"
                ]),
                "bun" => json!(["bun", "probe.mjs"]),
                "typescript" => {
                    files["probe.mts"] =
                        files.as_object_mut().unwrap().remove("probe.mjs").unwrap();
                    json!(["node", "--experimental-strip-types", "probe.mts"])
                }
                _ => json!(["node", "probe.mjs"]),
            };
            (files, Value::Null, argv)
        }
        "ruby" => (
            files!("ruby", "hunin.rb", "probe.rb"),
            Value::Null,
            json!(["ruby", "probe.rb"]),
        ),
        "php" => (
            files!("php", "hunin.php", "probe.php"),
            Value::Null,
            json!(["php", "probe.php"]),
        ),
        "c" | "cpp" | "c++" => {
            let mut bundle = files!("c", "hunin.h", "probe.c");
            let build = if language == "c" {
                json!(["cc", "-g", "probe.c", "-o", "probe"])
            } else {
                bundle["probe.cpp"] = bundle.as_object_mut().unwrap().remove("probe.c").unwrap();
                json!(["c++", "-g", "probe.cpp", "-o", "probe"])
            };
            (bundle, build, json!(["./probe"]))
        }
        "rust" => (
            files!("rust", "hunin.rs", "probe.rs"),
            json!(["rustc", "--edition=2024", "-g", "probe.rs", "-o", "probe"]),
            json!(["./probe"]),
        ),
        "java" => (
            files!("java", "Hunin.java", "Probe.java"),
            json!(["javac", "Hunin.java", "Probe.java"]),
            json!(["java", "Probe"]),
        ),
        "csharp" | "dotnet" => (
            files!("csharp", "Hunin.cs", "Probe.cs", "Probe.csproj"),
            json!(["dotnet", "build", "-o", "out", "Probe.csproj"]),
            json!(["dotnet", "out/Probe.dll"]),
        ),
        _ => bail!("unknown language, expected one of {}", LANGUAGES.join(", ")),
    };
    let mut sources = vec!["process", "sdk"];
    if language == "go" {
        sources.push("go.cpu")
    }
    let mut inputs: Vec<_> = files
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    if language == "java" {
        inputs.extend(["Hunin.class", "Probe.class"])
    }
    let sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&files)?));
    Ok(json!({
        "language":language,"version":1,"files":files,"bundle_sha256":sha256,"build":build,
        "instructions":"Copy files into an empty directory. Execute the build argument array there if present. Preview the plan in that directory, authorize one recording and read its sdk rows. Expect checksum 1777 and matching stdout. Every line appends immediately to HUNIN_SDK. Limits are 16 MiB per stream. Use your own JSON serializer for encoded member lists.",
        "signals":["event","mark","start","end","increment","total","gauge","value","custom","check"],
        "plan":{"mode":"prepared","argv":argv,"inputs":inputs,"sources":sources,"checks":{"exit_code":0,"stdout":if cfg!(windows)&& matches!(language,"c"|"cpp"|"c++"|"python"|"pypy"|"java"|"csharp"){"1777\r\n"}else{"1777\n"},"sdk":{"checksum":1777}}}
    }))
}
