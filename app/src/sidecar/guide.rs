//! Guide content and the stage receipt refer to the same embedded bytes.
use super::{Result, text, tools};
use hunin_runtimes::sdk;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

mod example;
pub(super) const LIFETIME: &str = "private host scratch until explicit release_sdk. review the digest again after edits. approved snapshots live separately until unbind.";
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
    if a["topic"] == "host" {
        super::only(a, "topic project")?;
        return Ok(json!({
            "purpose":"pass a trusted host configuration to hunin mcp. keep the private data root separate from editable workloads. use absolute paths and grant only the tools and effects required.",
            "example":{
                "data_root":"/srv/hunin/private",
                "project":"example",
                "grants":["hunin_open","hunin_find","hunin_plan","hunin_configure.bind","hunin_measure.method","hunin_measure.one_off"],
                "producers":{
                    "fixture":{"runtime":"python","executable":"/usr/bin/python3","workload":"/srv/tests/fixture.py"},
                    "profile":{"capture":"node","executable":"/usr/bin/node","workload":"/srv/tests/profile.js"},
                    "native":{"language":"rust","executable":"/srv/tests/bench","directory":"/srv/tests","arguments":[],"timeout_ms":60000},
                    "records":{"parser":super::import::parser()}
                }
            },
            "binding":"use an exact producer key in hunin_configure bind with a reviewed proposal or a method definition and case. only probes accept one-off proposals.",
            "capture":"use node, deno, bun, python, pypy, ruby, java, go, php or csharp. PHP also needs xdebug_extension.",
            "records":"retain hunin.records/1 as a JSON array of {id,schema,subject,payload} objects. bind a method with driver kind import and the installed parser name, version and sha256. direct import uses the full parser identity and source role import.",
            "grants":"each grant names a whole tool or a specific action. add verify_inputs for a live readiness check. observation requires an exact target instance under targets. set publisher for an independent producer. a probe runs with host permissions."
        }));
    }
    if a.get("language").is_none() {
        if ["runtime", "browser", "topic"]
            .iter()
            .any(|k| a.get(k).is_some())
        {
            return Err("language required".into());
        }
        return Ok(
            json!({"languages":sdk::languages().collect::<Vec<_>>(),"topics":["host","quickstart","api","records","build","verify","limits","troubleshoot"],"tools":tools::list().iter().map(|t|&t["name"]).collect::<Vec<_>>()}),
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
    let (runtimes, build, binding_entry, api) = match lang {
        "javascript" | "typescript" => (
            "node deno bun",
            "export run(h) and return JSON or a promise. for TypeScript on Node use a build with type stripping. the driver sets the flag. Deno uses scoped file access without prompts or config. Node supports CPU profiling.",
            "",
            "h.measure(name,value,unit='1'), h.counter(name,delta=1), h.mark(name), h.span(name) returns an end function. h.record(name,object), h.complete(name). use safe integer numbers, dense arrays and plain objects. labels are limited in UTF-16 code units.",
        ),
        "browser" => (
            "node",
            "edit only the inline run(h,input) function in probe.html. one-off input is null. use the browser collector with a configured Chromium executable or Firefox and geckodriver. Safari needs the separate classic-script capture route.",
            "",
            "h.measure(name,value,unit='1'), h.counter(name,delta=1), h.mark(name), h.span(name) returns an end function. h.record(name,object), h.complete(name). use dense arrays, safe integers and plain objects.",
        ),
        "python" => (
            "python pypy",
            "define synchronous run(h) in probe.py. optional wall or calls collector.",
            "",
            "h.measure(name,value,unit='1'), h.counter(name,delta=1), h.mark(name), h.span(name) returns an end function. h.record(name,dict), h.complete(name). use lists and dictionaries with string keys.",
        ),
        "php" => (
            "php",
            "define run(Hunin $h) in probe.php. use PHP 8.1 or newer. costs and monitor require configured Xdebug. monitor needs develop mode and one case-sensitive function.",
            "",
            "$h->measure(name,value,unit='1'), $h->counter(name,delta=1), $h->mark(name), $h->span(name,callable), $h->record(name,payload), $h->complete(name). use string-keyed arrays, (object)[] for an empty object and [] for an empty list.",
        ),
        "ruby" => (
            "ruby",
            "define top-level run(h) in probe.rb. optional wall or events collector.",
            "",
            "h.measure(name,value,unit='1'), h.counter(name,delta=1), h.mark(name), h.span(name) { work }, h.record(name,hash), h.complete(name). use arrays and hashes with string keys.",
        ),
        "go" => (
            "executable",
            "go build -o probe probe.go hunin.go",
            "probe",
            "run(h *Hunin) any. h.Measure(name,value,unit), h.Counter(name,delta), h.Mark(name), h.Span(name) returns an end function. h.Record(name,map[string]any), h.Complete(name). use []any and one goroutine.",
        ),
        "rust" => (
            "executable",
            "rustc --edition=2024 probe.rs",
            "probe",
            "hunin::run takes a closure returning bool. static labels for h.measure(name,value,unit), h.counter(name,delta), h.mark(name), h.span(name,|h| work). h.record(name,hunin::object(fields)), h.complete(name). use hunin::array, hunin::Value::Null and .into() for strings, bool, i64, u64 and f64.",
        ),
        "java" => (
            "java",
            "javac Hunin.java Probe.java",
            "Probe.class",
            "Hunin.run takes a boolean predicate. h.measure(name,value,unit), h.counter(name,delta), h.mark(name), h.span(name,Runnable), h.record(name,Map<String,?>), h.complete(name). use List for arrays. keep all class files together in the default package.",
        ),
        "csharp" => (
            "dotnet",
            "dotnet build Probe.csproj",
            "bin/Debug/net10.0/Probe.dll",
            "Hunin.Run takes a function returning JSON-serializable output. h.Measure(name,value,unit=\"1\"), h.Counter(name,delta=1), h.Mark(name), h.Span(name,Action), h.Record(name,Dictionary<string,object>), h.Complete(name). use arrays or List<T> with .NET 10.",
        ),
        "c" | "cpp" => (
            "executable",
            if lang == "c" {
                "cc probe.c -o probe"
            } else {
                "c++ probe.cpp -o probe"
            },
            "probe",
            "hunin_run(run) uses an int result. hunin_measure(h,name,value,unit), hunin_counter(h,name,delta), hunin_mark(h,name), hunin_span(h,name,hunin_now() start). keep metric labels alive through export. hunin_record(h,name,hunin_object(fields,count)), hunin_complete(h,name) return 1 or 0. keep views alive through the call. use hunin_array(values,count), hunin_string, hunin_unsigned, hunin_signed, hunin_boolean, hunin_float or hunin_null().",
        ),
        _ => return Err("unsupported language".into()),
    };
    let runtimes = runtimes.split_whitespace().collect::<Vec<_>>();
    let runtime = a["runtime"]
        .as_str()
        .or_else(|| (runtimes.len() == 1).then_some(runtimes[0]));
    if runtime.is_some_and(|r| !runtimes.contains(&r)) {
        return Err("incompatible language and runtime".into());
    }
    let files = sdk::bundle(lang)?;
    let (entry, example) = sdk::example(lang)?;
    let binding_entry = if binding_entry.is_empty() {
        entry
    } else {
        binding_entry
    };
    // Use the same explicit name for compilers that add .exe and those that don't.
    let (build, binding_entry) = if cfg!(windows) && binding_entry == "probe" {
        let command = match lang {
            "go" => "go build -o probe.exe probe.go hunin.go",
            "rust" => "rustc --edition=2024 probe.rs -o probe.exe",
            "c" => "cc probe.c -o probe.exe",
            "cpp" => "c++ probe.cpp -o probe.exe",
            _ => unreachable!(),
        };
        (command, "probe.exe")
    } else {
        (build, binding_entry)
    };
    let bundle = digest(lang)?;
    let mut details = json!({"language":lang,"bundle":bundle});
    let mut missing = vec!["project", "request_id"];
    if let Some(r) = runtime {
        details["runtime"] = json!(r);
    } else {
        missing.push("runtime");
    }
    if lang == "browser" {
        if let Some(b) = browser {
            details["browser"] = json!(b);
        } else {
            missing.push("browser");
        }
    }
    let output = if matches!(lang, "javascript" | "typescript" | "browser" | "python") {
        json!({"ok":true})
    } else {
        json!(true)
    };
    let mut result = json!({"language":lang,"runtimes":runtimes,"topic":topic,"entry":entry,"binding_entry":binding_entry,
        "files":files.iter().map(|f|f.0).collect::<Vec<_>>(),"bundle":bundle,"lifetime":LIFETIME,
        "next":{"name":"hunin_configure","arguments":{"action":"stage_sdk","details":details},"missing":missing},
        "limits":{"events":1024,"output_bytes":65536,"custom_records":256,"payload_bytes":65536,"report_bytes":1048576}});
    if lang == "browser" {
        result["browsers"] = json!(["chromium", "firefox"]);
    }
    if matches!(
        topic,
        "quickstart" | "verify" | "records" | "build" | "execution"
    ) {
        result["build"] = json!(build);
        result["verify"] = json!(
            "check application success, complete collection, report delivery, zero drops and output independently. the input label supplies no fixture data. bind actual inputs and compare to an independent oracle."
        );
        result["expected_output"] = output;
    }
    if matches!(topic, "quickstart" | "verify") {
        result["example"] = json!(example);
        result["expected_event"] =
            json!({"kind":"measure","name":"image.bytes","value":4096,"unit":"bytes"});
        result["metrics"] = json!(
            "measure records one value. use a counter for a total, mark for an offset and span for a duration. end each span once. to establish overlap, record identities and paired timestamps on compatible clocks."
        );
    }
    if matches!(topic, "api" | "records") {
        result["api"] = json!(api);
        result["contract"] = json!(
            "record snapshots plain data before returning. complete once after traversing a $many population, including an empty one. never complete a singleton. true acknowledges local buffering. false indicates loss, a sealed recorder or invalid data. invalid calls invalidate all custom rows, even if ignored. join work before returning. event labels must be nonblank, up to 128 characters for names and 32 for units. mark and span use local nanoseconds."
        );
    }
    if topic == "records" {
        result["example"] = json!(example::records(lang, runtime.unwrap_or("fixture")));
        result["records"] = json!({
            "schemas":{"cache_retention":{"runtime":"string","trials":[{"cleared":["string"],"released":"boolean"}],"minimal_clear_sets":[["string"]]},"cache_release":{"$many":{"cache":"string","bytes":{"$type":"unsigned","unit":"bytes"}}}},
            "plan":"include this map in details.schemas at hunin_plan or method.schemas. approve the same contract before measuring. replace the fixture literals with your own observations.",
            "expected":"one cache_retention row with two trials and two cache_release rows in call order. 4096 + 2048 = 6144 bytes. read each schema by name.",
            "read":{"name":"hunin_open","arguments":{"action":"records","lookup":{"run":"R"},"details":{"source":"A","schema":"cache_release"}},"missing":["project","run R","collection source A"]}
        });
    }
    if matches!(topic, "execution" | "build") {
        result["bind"] = json!({"producer":{"workspace":"W","entry":binding_entry},"instructions":"edit the staged entry. for compiled probes run the build command in the workspace with approved tools. include dependencies. submit the producer to hunin_plan and review bind arguments before hunin_configure. replan with the approved producer. use the returned hunin_measure arguments."});
    }
    if topic == "verify" {
        result["checks"] = json!(
            "compare the event kind, name, unit and value within the declared boundary and population. use the counter value, never its row count. emit zero explicitly. a missing event is unobserved. verify custom retention, drops and completion per schema."
        );
    }
    if topic == "troubleshoot" {
        result["remedies"] = json!({"conflict":"refresh the guide and review the bundle or binding again. retry unchanged requests with the original key.","denied":"request the required grant or fixture access from the host.","invalid_argument":"check the language, runtime, browser, entry and helper files. rebuild compiled probes.","limit":"reduce payloads, return a digest or aggregate with a counter."});
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::{state::State, workspace};
    use hunin_core::{execution::PreparedProcess, project::Project, records::CustomSchemas};
    use std::{fs, path::PathBuf, process::Command, time::Duration};

    #[test]
    fn quickstarts_identify_the_editable_code_in_each_scaffold() {
        let root = tempfile::tempdir().unwrap();
        for (language, entry) in [
            ("javascript", "probe.mjs"),
            ("typescript", "probe.mts"),
            ("python", "probe.py"),
            ("php", "probe.php"),
            ("ruby", "probe.rb"),
            ("go", "probe.go"),
            ("rust", "probe.rs"),
            ("c", "probe.c"),
            ("cpp", "probe.cpp"),
            ("java", "Probe.java"),
            ("csharp", "Probe.cs"),
            ("browser", "probe.html"),
        ] {
            let dir = root.path().join(language);
            sdk::scaffold(language, &dir).unwrap();
            let guide = guide(&json!({"language":language,"topic":"quickstart"})).unwrap();
            assert_eq!(guide["entry"], entry);
            let source = fs::read_to_string(dir.join(entry)).unwrap();
            let example = guide["example"].as_str().unwrap();
            assert!(!example.is_empty());
            if language == "browser" {
                assert_eq!(source.matches(example).count(), 1);
                assert!(!example.contains("<script"));
            } else {
                assert_eq!(source, example);
            }
        }
    }

    #[test]
    fn loader_choices_and_topics() {
        let js = guide(&json!({"language":"javascript"})).unwrap();
        assert!(js["next"]["arguments"]["details"].get("runtime").is_none());
        assert!(
            js["next"]["missing"]
                .as_array()
                .unwrap()
                .contains(&json!("runtime"))
        );
        assert!(guide(&json!({"language":"python","runtime":"node"})).is_err());
        assert!(guide(&json!({"language":"javascript","browser":"safari"})).is_err());
        for lang in ["c", "cpp", "go", "rust"] {
            let g = guide(&json!({"language":lang,"topic":"build"})).unwrap();
            let output = format!("probe{}", std::env::consts::EXE_SUFFIX);
            assert_eq!(g["binding_entry"], output);
            if cfg!(windows) {
                assert!(g["build"].as_str().unwrap().contains("-o probe.exe"));
            }
        }
        for lang in sdk::languages() {
            for topic in ["api", "build", "records", "verify", "troubleshoot"] {
                let r = guide(&json!({"language":lang,"topic":topic})).unwrap();
                assert!(r.to_string().len() <= 65536);
                assert_eq!(r["bundle"], digest(lang).unwrap());
                if topic == "records" {
                    CustomSchemas::parse(&r["records"]["schemas"]).unwrap();
                    assert!(r["example"].as_str().unwrap().contains("cache_retention"));
                }
            }
        }
    }

    #[test]
    #[ignore = "requires all SDK compilers and loaders on PATH or HUNIN_<RUNTIME>"]
    fn execute_staged_record_examples() {
        let tmp = tempfile::tempdir().unwrap();
        let p = Project::create(tmp.path(), "guides").unwrap();
        let state = State::writer(tmp.path(), Some(&p.binding())).unwrap();
        for language in sdk::languages().filter(|lang| *lang != "browser") {
            let options = guide(&json!({"language":language})).unwrap();
            for runtime in options["runtimes"].as_array().unwrap() {
                let g = guide(&json!({"language":language,"runtime":runtime,"topic":"records"}))
                    .unwrap();
                let stage = workspace::stage(&p, &g["next"]["arguments"], &state).unwrap();
                let data = &stage["data"];
                let dir = PathBuf::from(data["path"].as_str().unwrap());
                fs::write(
                    dir.join(g["entry"].as_str().unwrap()),
                    g["example"].as_str().unwrap(),
                )
                .unwrap();
                if matches!(runtime.as_str().unwrap(), "java" | "dotnet" | "executable") {
                    let mut build = g["build"].as_str().unwrap().split_whitespace();
                    let mut command = Command::new(build.next().unwrap());
                    command.args(build).current_dir(&dir);
                    if runtime == "dotnet" {
                        command.args(["--disable-build-servers", "-p:NuGetAudit=false"]);
                    }
                    let output = command.output().unwrap();
                    assert!(output.status.success(), "{language} {output:?}");
                }
                let producer = &data["producer"];
                let digest = workspace::fingerprint(&state, producer).unwrap();
                let (loader, entry) = workspace::snapshot(&p, &state, producer, &digest).unwrap();
                let exe = if loader == "executable" {
                    entry.clone()
                } else {
                    std::env::var_os(format!("HUNIN_{}", loader.to_uppercase()))
                        .map(PathBuf::from)
                        .or_else(|| {
                            std::env::split_paths(&std::env::var_os("PATH")?)
                                .map(|dir| {
                                    dir.join(format!("{loader}{}", std::env::consts::EXE_SUFFIX))
                                })
                                .find(|exe| exe.is_file())
                        })
                        .unwrap()
                };
                let scratch = tempfile::tempdir().unwrap();
                let mut probe = sdk::prepare(
                    serde_json::from_value(runtime.clone()).unwrap(),
                    &exe,
                    &entry,
                    scratch.path(),
                )
                .unwrap();
                let schemas = CustomSchemas::parse(&g["records"]["schemas"]).unwrap();
                sdk::configure_custom(&mut probe.launch, &schemas);
                let mut process = PreparedProcess::spawn(&probe.launch).unwrap();
                let timeout = Duration::from_secs(20);
                process.await_ready(timeout).unwrap();
                process.release().unwrap();
                assert!(process.wait_for_work(timeout).unwrap());
                process.finish().unwrap();
                assert!(process.wait(timeout).unwrap().success);
                let report = probe.extract("target", Default::default()).unwrap();
                let delivery = report.custom.unwrap().unwrap();
                delivery.validate(&schemas).unwrap();
                assert!(delivery.complete());
                assert_eq!(delivery.records.len(), 3);
                assert_eq!(
                    delivery.records[0].payload,
                    json!({"runtime":runtime,"trials":[{"cleared":[],"released":false},{"cleared":["images"],"released":true}],"minimal_clear_sets":[["images"]]})
                );
                assert_eq!(
                    delivery.records[1].payload,
                    json!({"cache":"images","bytes":4096})
                );
                assert_eq!(
                    delivery.records[2].payload,
                    json!({"cache":"fonts","bytes":2048})
                );
                assert_eq!(report.records[0].payload["output"], g["expected_output"]);
                workspace::verified_snapshot(&state, &entry).unwrap();
                workspace::cleanup(&state, &entry).unwrap();
            }
        }
    }
}

#[cfg(test)]
mod browser_tests {
    use super::*;
    use crate::probe::{ProbeInput, ProbePlan};
    use hunin_core::project::Project;
    use std::fs;

    #[test]
    #[ignore = "requires HUNIN_NODE, HUNIN_CHROMIUM, HUNIN_FIREFOX and HUNIN_GECKODRIVER"]
    fn execute_inline_examples() {
        let env = |key: &str| std::env::var(key).expect(key);
        let tmp = tempfile::tempdir().unwrap();
        for kind in ["chromium", "firefox"] {
            let g = guide(&json!({"language":"browser","browser":kind,"topic":"records"})).unwrap();
            let work = tmp.path().join(kind);
            sdk::scaffold("browser", &work).unwrap();
            let file = work.join("probe.html");
            let page = fs::read_to_string(&file).unwrap().replace(
                sdk::example("browser").unwrap().1,
                g["example"].as_str().unwrap(),
            );
            fs::write(&file, page).unwrap();
            let project = Project::create(tmp.path(), &format!("test{kind}")).unwrap();
            let plan:ProbePlan=serde_json::from_value(json!({"runtime":"node","executable":env("HUNIN_NODE"),"profile":true,"workload":file,"browser":{"kind":kind,"executable":env(&format!("HUNIN_{}",kind.to_uppercase())),"driver":(kind=="firefox").then(||env("HUNIN_GECKODRIVER"))}})).unwrap();
            let out = plan
                .measure_custom(
                    &project,
                    project.binding(),
                    Project::new_id().unwrap(),
                    ProbeInput {
                        input: "fixture".into(),
                        collector: None,
                        function: None,
                        selectors: vec![],
                        verified: Default::default(),
                    },
                    json!({"schemas":g["records"]["schemas"]}),
                )
                .unwrap();
            let result = out.result.unwrap();
            assert_eq!(result["application_success"], true, "{result}");
            let source = project
                .source(&out.run, result["collection_source"].as_str().unwrap())
                .unwrap();
            let row = |index| {
                project
                    .record(&source.record_ref(format!("sdk-custom-{index}")), None)
                    .unwrap()
                    .payload
            };
            assert_eq!(
                row(0)["trials"],
                json!([{"cleared":[],"released":false},{"cleared":["images"],"released":true}])
            );
            assert_eq!(row(1)["bytes"], 4096);
            assert_eq!(row(2)["bytes"], 2048);
            assert_eq!(
                result["custom"]["status"]["cache_release"]["complete"],
                true
            );
        }
    }
}
