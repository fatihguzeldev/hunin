// The guidance and the bytes integrated by a target come from the same tree.
use anyhow::{Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub(crate) mod checks;
pub(crate) mod observation;

pub const LANGUAGES: &[&str] = &[
    "go",
    "python",
    "pypy",
    "node",
    "typescript",
    "deno",
    "bun",
    "ruby",
    "php",
    "c",
    "cpp",
    "rust",
    "java",
    "csharp",
    "metal",
    "cuda",
    "chromium",
    "firefox",
    "linux-calls",
    "linux-wall",
    "macos-unwind",
    "browser-typescript",
    "firefox-typescript",
    "safari",
    "safari-typescript",
];

macro_rules! files {
    ($dir:literal,$($file:literal),+) => {
        json!({$($file:include_str!(concat!($dir,"/",$file))),+})
    }
}
pub fn sdk(language: &str) -> Result<Value> {
    let mut guide = example(language)?;
    guide["bundle_sha256"] = json!(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&guide["files"])?)
    ));
    let plan = &guide["plan"];
    let mut reads = vec![];
    for source in plan["sources"].as_array().unwrap() {
        let (query, check) = match source.as_str().unwrap() {
            "sdk" => (
                json!({"where":{"name":"checksum"}}),
                "check the reported value against 1777 and inspect the SDK verdict",
            ),
            "process" => (
                json!({}),
                "compare the target lifetime with the execution and check sampling gaps",
            ),
            "metal.compute" | "cuda.events" => (
                json!({"where":{"name":"gpu_pass_end"}}),
                "check completion for every requested pass on the selected device",
            ),
            "go.cpu" => (
                json!({"op":"fields"}),
                "inspect sample types before choosing a CPU weight for measuredLoop",
            ),
            "chromium.trace" | "firefox.profile" => (
                json!({"anywhere":"checksumLoop"}),
                "look for checksumLoop in the sampled stack and check the source for loss",
            ),
            _ => (
                json!({}),
                "check the source status, coverage and expected observations in the example instructions",
            ),
        };
        reads.push(json!({"operation":"query","arguments":{"id":"<recording-id>","source":source,"query":query,"limit":32},"check":check}));
    }
    guide["verification"] = json!(reads);
    Ok(guide)
}

fn example(language: &str) -> Result<Value> {
    if language == "macos-unwind" {
        return Ok(json!({
            "language":language,"version":1,
            "files":{"unwind.c":include_str!("../sources/platforms/macos/unwind.c").replace("#include \"../arm.h\"", include_str!("../sources/platforms/arm.h")),"probe.rs":include_str!("../sources/platforms/probe.rs")},
            "prepare":["cc","-O2","-c","unwind.c","-o","unwind.o"],
            "build":["rustc","--edition=2024","-O","-g","-Cforce-frame-pointers=no","-Cforce-unwind-tables=yes","-Clink-arg=unwind.o","probe.rs","-o","probe"],
            "plan":{"mode":"prepared","argv":["./probe"],"interval_ms":10,"sources":["process","macos.unwind"],"inputs":["unwind.c","unwind.o","probe.rs","probe.dSYM/Contents/Resources/DWARF/probe"],"checks":{"stdout":"1777\n","exit_code":0}},
            "instructions":"Run prepare and build in an empty directory on native macOS arm64 or x86-64. For C and C++ link unwind.o directly and run dsymutil. List matching dSYM files and additional dylibs in inputs. The linked helper periodically suspends its own program threads for bounded stack copies. Expect measured_parent and measured_leaf in wall samples. No CPU or invocation counts."
        }));
    }
    if language == "linux-wall" {
        return Ok(json!({
            "language":language,"version":1,
            "files":{"wall.c":include_str!("../sources/platforms/linux/wall.c").replace("#include \"../arm.h\"", include_str!("../sources/platforms/arm.h")),"probe.rs":include_str!("../sources/platforms/probe.rs")},
            "prepare":["cc","-O2","-fPIC","-c","wall.c","-o","wall.o"],
            "build":["rustc","--edition=2024","-g","-C","force-frame-pointers=yes","-C","link-arg=wall.o","-C","link-arg=-lc","probe.rs","-o","probe"],
            "plan":{"mode":"prepared","argv":["./probe"],"interval_ms":10,"sources":["process","linux.wall"],"inputs":["wall.c","wall.o","probe.rs"],"checks":{"stdout":"1777\n","exit_code":0}},
            "instructions":"Linux glibc on aarch64 and x86_64. Run prepare and then build in an empty directory. For C and C++ compile with -fno-omit-frame-pointer and link wall.o -lrt. Reserve SIGRTMIN+7 throughout, including in libraries. Expect measured_parent and measured_leaf in initial-thread wall/count samples. No attribution for other threads."
        }));
    }
    if language == "linux-calls" {
        return Ok(
            json!({"language":language,"version":1,"files":{"calls.c":include_str!("../sources/platforms/linux/calls.c").replace("#include \"../arm.h\"", include_str!("../sources/platforms/arm.h")),"probe.c":include_str!("../sources/platforms/linux/probe.c")},
            "build":["cc","-g","-rdynamic","-finstrument-functions","calls.c","probe.c","-ldl","-o","probe"],
            "plan":{"mode":"prepared","argv":["./probe"],"sources":["process","linux.calls","linux.images"],"inputs":["calls.c","probe.c"],"checks":{"stdout":"1777\n","exit_code":0}},
            "instructions":"Build on Linux. Expect eight entries into recurse and a maximum instrumented depth of nine. Addresses without a loaded matching symbol remain unresolved. Excludes functions compiled without hooks."}),
        );
    }
    if matches!(
        language,
        "chromium"
            | "firefox"
            | "browser"
            | "browser-typescript"
            | "firefox-typescript"
            | "safari"
            | "safari-typescript"
    ) {
        let safari = language.starts_with("safari");
        let firefox = language.starts_with("firefox");
        let typescript = language.ends_with("-typescript");
        let mut bundle = files!(
            "browser",
            "probe.html",
            "probe.js",
            "hunin.js",
            "hunin.d.ts"
        );
        let build = if typescript {
            let js = bundle.as_object_mut().unwrap().remove("probe.js").unwrap();
            bundle["probe.ts"] = json!(
                js.as_str()
                    .unwrap()
                    .replace("let checksum", "let checksum: number")
            );
            json!([
                "tsc",
                "--strict",
                "--inlineSourceMap",
                "--inlineSources",
                "--target",
                "ES2020",
                "probe.ts",
                "hunin.d.ts"
            ])
        } else {
            Value::Null
        };
        let (argv, source) = if safari {
            (json!(["node", "{page}"]), "safari.timeline")
        } else if firefox {
            (
                json!([
                    "firefox",
                    "--headless",
                    "--screenshot",
                    "hunin-firefox-probe.png",
                    "{page}"
                ]),
                "firefox.profile",
            )
        } else {
            (
                json!([
                    "chrome-headless-shell",
                    "--headless",
                    "--dump-dom",
                    "{page}"
                ]),
                "chromium.trace",
            )
        };
        let mut checks = json!({"exit_code":0,"sdk":{"checksum":1777}});
        let inputs = if typescript {
            json!(["probe.ts", "hunin.d.ts"])
        } else {
            json!([])
        };
        if safari {
            checks["stdout"] = json!("1777\n");
        }
        return Ok(
            json!({"language":language,"version":1,"files":bundle,"build":build,
            "plan":{"mode":"prepared","argv":argv,"inputs":inputs,"browser_page":"probe.html","browser_script":"probe.js","preparation_ms":30000,"sources":["process","sdk",source],"checks":checks},
            "instructions":if safari {"Run build if present in a new directory. Select Node 22 or later. Requires macOS Safari automation permission already enabled. Opens and closes only a fresh visible WebDriver session. Process metrics distinguish Node and the shared Safari application, excluding WebContent. Set browser_instrument to an explicitly trusted standalone Acorn 8 CommonJS path for function body entry events in classic scripts. This runs the supplied parser in Node and adds synchronous calls to block-bodied functions, limited to 1024 per script context. Compare body.innerText on stdout and SDK checksum against 1777."} else {"Use a new directory. Run build if present. Set argv[0] to the selected browser executable. The recording serves the page, generated script and embedded hunin.js only on a temporary loopback origin. Synchronous delivery can delay the page. Firefox writes a PNG, Chromium returns the DOM. Check the document checksum against 1777."}}),
        );
    }
    if let Some(example) = crate::sources::gpu::example(language) {
        return Ok(example);
    }
    let executable = if cfg!(windows) { "probe.exe" } else { "probe" };
    let command = format!("./{executable}");
    let (files, build, argv) = match language {
        "go" => (
            files!("go", "hunin.go", "cpu.go", "probe.go", "http.go", "io.go"),
            json!([
                "go", "build", "-o", executable, "hunin.go", "cpu.go", "probe.go"
            ]),
            json!([command]),
        ),
        "python" | "cpython" | "pypy" => (
            files!("python", "hunin.py", "probe.py"),
            Value::Null,
            json!([
                if language == "pypy" {
                    "pypy3"
                } else if cfg!(windows) {
                    "python"
                } else {
                    "python3"
                },
                "probe.py"
            ]),
        ),
        "node" | "nodejs" | "javascript" | "typescript" | "deno" | "bun" => {
            let mut files = files!("javascript", "hunin.mjs", "probe.mjs");
            if matches!(language, "deno" | "bun") {
                files["worker-profile.mjs"] = json!(include_str!("javascript/worker-profile.mjs"));
            }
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
                    let js = files.as_object_mut().unwrap().remove("probe.mjs").unwrap();
                    files["probe.mts"] = json!(
                        js.as_str()
                            .unwrap()
                            .replace("let checksum", "let checksum: number")
                    );
                    files["hunin.d.mts"] = json!(include_str!("javascript/hunin.d.mts"));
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
            let (compiler, source) = if language == "c" {
                ("cc", "probe.c")
            } else {
                bundle["probe.cpp"] = bundle.as_object_mut().unwrap().remove("probe.c").unwrap();
                ("c++", "probe.cpp")
            };
            let build = if cfg!(all(windows, target_env = "msvc")) {
                json!([
                    "cl.exe",
                    "/nologo",
                    "/Od",
                    "/Zi",
                    "/Feprobe.exe",
                    source,
                    "/link",
                    "/INCREMENTAL:NO",
                    "/DEBUG",
                    "/PDB:probe.pdb"
                ])
            } else {
                json!([compiler, "-g", source, "-o", executable])
            };
            (bundle, build, json!([command]))
        }
        "rust" => (
            files!("rust", "hunin.rs", "probe.rs"),
            json!([
                "rustc",
                "--edition=2024",
                "-g",
                "probe.rs",
                "-o",
                executable
            ]),
            json!([command]),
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
    if matches!(language, "csharp" | "dotnet") {
        inputs.extend(["out/Probe.deps.json", "out/Probe.runtimeconfig.json"]);
    }
    Ok(json!({
        "language":language,"version":1,"files":files,"build":build,
        "instructions":"Copy files into an empty directory. Execute the build argument array there if present. Preview the plan in that directory, authorize one recording and read its sdk rows. Expect checksum 1777 and matching stdout. Every line appends immediately to HUNIN_SDK. Limits are 16 MiB per stream. Use your own JSON serializer for encoded member lists.",
        "signals":["event","mark","start","end","increment","total","gauge","value","custom","check"],
        "plan":{"mode":"prepared","argv":argv,"inputs":inputs,"sources":sources,"checks":{"exit_code":0,"stdout":if cfg!(windows)&& matches!(language,"c"|"cpp"|"c++"|"python"|"cpython"|"pypy"|"java"|"csharp"|"dotnet"){"1777\r\n"}else{"1777\n"},"sdk":{"checksum":1777}}}
    }))
}
