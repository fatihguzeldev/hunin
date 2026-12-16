use super::{Result, Server, profiles};
use hunin_app::{BeginCapture, CaptureMetric, CapturePlan, DeclaredInputs, compare_runs};
use hunin_core::{
    compare::{CheckOutcome, ComparisonStatus},
    control::RequestId,
    project::Project,
};
use hunin_runtimes::RuntimeKind;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

pub(super) fn list(runtime: RuntimeKind) -> Vec<Value> {
    let run = json!({"type":"string","minLength":1,"maxLength":256});
    let group = json!({"type":"array","items":run,"minItems":1,"maxItems":256,"uniqueItems":true});
    let tool = |name: &str, description: &str, properties: Value, required: &[&str]| {
        json!({
            "name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}
        })
    };
    let mut tools = Vec::new();
    let mut fields = json!({"input":{"type":"string","minLength":1,"maxLength":256},"expected":{}});
    fields["function"] = json!({"type":"string","minLength":1,"maxLength":256,"description":"Check the exact profiled name. Sampled collectors count leaf matches only."});
    let description = if runtime == RuntimeKind::CPython {
        "run the trusted cpython workload and retain its cProfile aggregates. input identifies the dataset and is not passed to run(). expected checks the entire json result."
    } else if runtime == RuntimeKind::HotSpot {
        "run the trusted java workload and retain jdk.ExecutionSample events. input identifies the dataset and is not passed to run(). expected checks the entire json result."
    } else if runtime == RuntimeKind::Go {
        "run the trusted go workload and retain pprof CPU samples. input identifies the dataset and is not passed to run(). expected checks the entire json result."
    } else {
        fields["http"] = json!({"type":"boolean","default":false});
        "run the configured trusted node workload once and retain its profile. input identifies the dataset, it is not passed to run(). provide expected to check the entire returned JSON value. set http=true to trace incoming HTTP requests and pg/ioredis calls for the requests tool."
    };
    tools.push(tool("capture", description, fields, &["input"]));
    if runtime == RuntimeKind::Node {
        tools.extend([
            tool(
                "requests",
                "list HTTP requests in arrival order with observed elapsed time and pg/ioredis client time and counts. capture with http=true first. pass request id for call offsets, completion, direct continuations, settlement chains, source sites and operation counts. continue large sequences with offset set to next_offset.",
                json!({"run":run,"request":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0}}),
                &["run"],
            ),
            tool(
                "hotspots",
                "rank functions by leaf sample count for one run. counts include runtime frames and do not imply per-request CPU time.",
                json!({"run":run,"limit":{"type":"integer","minimum":1,"maximum":30,"default":10}}),
                &["run"],
            ),
            tool(
                "evidence",
                "inspect one observed call stack, leaf first. pass a sample from hotspots with its run.",
                json!({"run":run,"sample":{"type":"string"}}),
                &["run", "sample"],
            ),
        ]);
    } else {
        let mut page = json!({"run":run,"offset":{"type":"integer","minimum":0,"default":0},
            "limit":{"type":"integer","minimum":1,"maximum":30,"default":10}});
        if runtime == RuntimeKind::CPython {
            tools.push(tool("functions", "rank retained cProfile functions by self seconds. pass next_offset as offset to continue.", page.clone(), &["run"]));
            page["function_id"] = json!({"type":"integer","minimum":0});
            tools.push(tool("callers", "list resolved direct callers of a function id from this run, ordered by call count. pass next_offset as offset to continue.", page, &["run","function_id"]));
        } else {
            tools.push(tool("functions", "rank functions by self samples across the recording. inclusive counts each function once per sample. pass next_offset as offset to continue.", page, &["run"]));
        }
    }
    tools.push(tool(
        "compare_runs",
        "compare mean process CPU or capture elapsed time across distinct retained runs. check conditions, declared inputs and output checks before drawing conclusions. at most 256 runs total.",
        json!({"baseline":group,"changed":group,"metric":{"type":"string","enum":["cpu","elapsed"],"default":"cpu"}}),
        &["baseline", "changed"],
    ));
    tools
}

#[derive(Deserialize)]
#[serde(
    tag = "name",
    content = "arguments",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Tool {
    Capture {
        input: String,
        function: Option<String>,
        #[serde(default)]
        expected: Option<Value>,
        #[serde(default)]
        http: bool,
    },
    Requests {
        run: String,
        request: Option<u64>,
        offset: Option<usize>,
    },
    Hotspots {
        run: String,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Functions {
        run: String,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Callers {
        run: String,
        function_id: u64,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    Evidence {
        run: String,
        sample: String,
    },
    CompareRuns {
        baseline: Vec<String>,
        changed: Vec<String>,
        #[serde(default)]
        metric: Metric,
    },
}

fn default_limit() -> usize {
    10
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Metric {
    #[default]
    Cpu,
    Elapsed,
}

pub(super) fn call(server: &Server, name: &str, args: Value) -> Value {
    let (mut body, mut failed) = match execute(server, name, args) {
        Ok(v) => {
            let failed = name == "capture"
                && (v["application_success"] != true
                    || v["collection_complete"] != true
                    || v["output_check"] == "failed");
            (v, failed)
        }
        Err(e) => (json!({"error":e.to_string()}), true),
    };
    let mut text = body.to_string();
    if text.len() > 256 * 1024 {
        body = json!({"error":"result exceeds 256 KiB, reduce arguments, return a digest or request fewer rows","run":body["run"]});
        text = body.to_string();
        failed = true;
    }
    json!({"isError":failed,"content":[{"type":"text","text":text}],"structuredContent":body})
}

fn execute(server: &Server, name: &str, args: Value) -> Result<Value> {
    if !args.is_object() {
        return Err("tool arguments must be an object".into());
    }
    if server.runtime != RuntimeKind::Node && args.get("http").is_some() {
        return Err("http is only supported for node workloads".into());
    }
    let has_expected = args.get("expected").is_some();
    let tool: Tool = serde_json::from_value(json!({"name":name,"arguments":args}))?;
    let project = &server.project;
    match tool {
        Tool::Capture {
            input,
            function,
            expected,
            http,
        } => capture(
            server,
            input,
            has_expected.then(|| expected.unwrap_or(Value::Null)),
            http,
            function.as_deref(),
        ),
        Tool::Requests {
            run,
            request,
            offset,
        } => profiles::requests(project, &run, request, offset),
        Tool::Functions { run, offset, limit } if server.runtime == RuntimeKind::CPython => {
            profiles::python(project, &run, None, offset, limit)
        }
        Tool::Functions { run, offset, limit } => {
            profiles::sampled(project, &run, server.runtime, offset, limit)
        }
        Tool::Callers {
            run,
            function_id,
            offset,
            limit,
        } => profiles::python(project, &run, Some(function_id), offset, limit),
        Tool::Hotspots { run, limit } => profiles::hotspots(project, &run, limit),
        Tool::Evidence { run, sample } => profiles::evidence(project, &run, &sample),
        Tool::CompareRuns {
            baseline,
            changed,
            metric,
        } => {
            let refs = |ids: Vec<String>| {
                ids.into_iter()
                    .map(|id| project.reference(id))
                    .collect::<Vec<_>>()
            };
            let metric = match metric {
                Metric::Cpu => CaptureMetric::ProcessCpu,
                Metric::Elapsed => CaptureMetric::CaptureElapsed,
            };
            let cmp = compare_runs(project, &refs(baseline), &refs(changed), metric)?;
            let s = cmp.summary;
            let meaning = cmp.baseline.meaning;
            Ok(json!({
                "metric":meaning.quantity,"method":meaning.method,"population":meaning.population,
                "baseline_mean_ms":s.baseline_mean/1e6,"changed_mean_ms":s.changed_mean/1e6,
                "changed_over_baseline":s.ratio,"conditions":s.conditions,
                "inputs": match cmp.inputs {
                    DeclaredInputs::Match=>"match", DeclaredInputs::Differ=>"differ", DeclaredInputs::Unknown=>"unknown"
                },
                "scope":"input identity is caller-declared. the executable and workload entry are hashed, imported modules are not.",
                "status": match s.status {
                    ComparisonStatus::Compatible=>"compatible", ComparisonStatus::Conditional=>"conditional",
                    ComparisonStatus::Incompatible=>"incompatible", ComparisonStatus::UndefinedRatio=>"undefined_ratio"
                },
                "output_checks_preserved":s.declared_output_checks_preserved
            }))
        }
    }
}

fn capture(
    server: &Server,
    input: String,
    expected: Option<Value>,
    http: bool,
    function: Option<&str>,
) -> Result<Value> {
    if function.is_some_and(|f| f.trim().is_empty() || f.len() > 256) {
        return Err("expected a nonblank function up to 256 bytes".into());
    }
    if input.trim().is_empty() || input.len() > 256 {
        return Err("input requires 1..=256 nonblank bytes".into());
    }
    let project = &server.project;
    let (language, error_field) = match server.runtime {
        RuntimeKind::Node => ("node", "applicationError"),
        RuntimeKind::CPython => ("cpython", "application_error"),
        RuntimeKind::Go => ("go", "failure"),
        RuntimeKind::HotSpot => ("java", "application_error"),
        _ => return Err("unsupported mcp runtime".into()),
    };
    let inv = project.create_investigation(language, &format!("{language} workload"), json!({}))?;
    let id = Project::new_id()?;
    let run = project.create_run(&inv, &id, json!({"input":input}))?;
    let plan = CapturePlan {
        request: RequestId {
            project: project.id().into(),
            caller: "mcp".into(),
            id: id.clone(),
        },
        run: run.clone(),
        runtime: server.runtime,
        executable: server.executable.clone(),
        workload: server.workload.clone(),
        conditions: json!({}),
        environment: if http {
            [("HUNIN_HTTP_REQUESTS".into(), "1".into())].into()
        } else {
            Default::default()
        },
        read_paths: vec![],
        write_paths: vec![],
        xdebug_extension: None,
    };
    let BeginCapture::Started(mut session) =
        hunin_app::begin_with_cache(project.clone(), plan, &server.cache)?
    else {
        return Err("run already exists".into());
    };
    session.release()?;
    let report = session.finish_for(Duration::from_secs(60), function)?;
    let output = report.application.get("output");
    let check = if let Some(expected) = expected {
        let outcome = if report.application_success && output == Some(&expected) {
            CheckOutcome::Passed
        } else {
            CheckOutcome::Failed
        };
        let scope = format!(
            "exact json output sha256 {:x}",
            Sha256::digest(expected.to_string().as_bytes())
        );
        project.record_output_check(&run, "expected", &scope, outcome)?;
        outcome
    } else {
        CheckOutcome::Missing
    };
    Ok(
        json!({"run":id,"cpu_ns":report.cpu_ns,"capture_elapsed_ns":report.elapsed_ns,
        "output":output,"output_present":output.is_some(),"output_check":check,"application_success":report.application_success,
        "application_error":report.application[error_field],"collection_complete":report.collection_complete,
        "http":report.application["http"],"warnings":report.warnings,"evidence_quality":report.request.result.as_ref().and_then(|r|r.get("evidence_quality"))}),
    )
}
