use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn server(dir: &TempDir, inputs: Vec<Value>) -> Vec<Value> {
    let node =
        std::env::var_os("HUNIN_NODE").unwrap_or_else(|| std::env::current_exe().unwrap().into());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
    cmd.arg(dir.path())
        .arg(node)
        .arg(dir.path().join("workload.cjs"));
    exchange(cmd, inputs)
}

fn exchange(mut cmd: Command, inputs: Vec<Value>) -> Vec<Value> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for msg in inputs {
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let replies = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert!(child.wait().unwrap().success());
    replies
}

fn request(id: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn init() -> Vec<Value> {
    vec![
        request(
            1,
            "initialize",
            json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        ),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ]
}

fn call(dir: &TempDir, name: &str, args: Value) -> Value {
    let mut requests = init();
    requests.push(request(
        2,
        "tools/call",
        json!({"name":name,"arguments":args}),
    ));
    let replies = server(dir, requests);
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1]["id"], 2);
    replies[1]["result"].clone()
}

#[test]
fn both_sidecar_entry_points_offer_the_same_guidance_without_a_project() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("missing.json");
    let mut hunin = Command::new(env!("CARGO_BIN_EXE_hunin"));
    hunin.arg("mcp");
    let mut guidance = None;
    for mut cmd in [hunin, Command::new(env!("CARGO_BIN_EXE_hunin-mcp"))] {
        cmd.arg(&config);
        let mut requests = vec![request(
            0,
            "server/discover",
            json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
                "io.modelcontextprotocol/clientCapabilities":{}}}),
        )];
        requests.extend(init());
        requests.push(request(2, "tools/list", json!({})));
        let replies = exchange(cmd, requests);
        assert_eq!(replies.len(), 3);
        for reply in &replies[..2] {
            let text = reply["result"]["instructions"].as_str().unwrap();
            assert!(!text.trim().is_empty());
            assert_eq!(guidance.get_or_insert(text.to_owned()), text);
        }
        assert!(replies[2]["result"].get("instructions").is_none());
        assert_eq!(
            replies[2]["result"]["tools"],
            json!(hunin_app::sidecar::list())
        );
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[test]
fn protocol_discovery_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let mut requests = vec![request(0, "tools/list", json!({}))];
    requests.extend(init());
    requests.push(request(2, "tools/list", json!({})));
    requests.push(request(3, "unknown", json!({})));
    requests.push(request(4, "ping", json!({})));
    let r = server(&dir, requests);
    assert_eq!(r.len(), 5);
    assert!(r[0]["error"].is_object());
    assert_eq!(r[1]["result"]["capabilities"]["tools"], json!({}));
    assert!(r[1]["result"].get("instructions").is_none());
    assert_eq!(r[2]["result"]["tools"].as_array().unwrap().len(), 5);
    assert_eq!(r[3]["error"]["code"], -32601);
    assert_eq!(r[4]["result"], json!({}));
    for (name, args) in [
        ("capture", json!({"input":"x","executable":"/tmp/wrong"})),
        ("capture", json!({"input":" "})),
        ("hotspots", json!({"run":"absent","limit":0})),
        ("evidence", json!({"run":"absent","sample":"node:1"})),
        ("compare_runs", json!({"baseline":[],"changed":[]})),
    ] {
        assert_eq!(call(&dir, name, args)["isError"], true);
    }
}

#[test]
#[ignore = "requires HUNIN_NODE"]
fn profile_and_compare_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("workload.cjs"),
        r#"
        exports.run = function work() {
            console.log("any stdout belongs to the workload");
            const until = Date.now()+120;
            while(Date.now()<until) {}
            return {count:42};
        };"#,
    )
    .unwrap();
    let tool = |name: &str, args: Value| {
        let r = call(&dir, name, args);
        assert_eq!(r["isError"], false, "{r}");
        r["structuredContent"].clone()
    };
    let capture = |input: &str| {
        tool("capture", json!({"input":input,"expected":{"count":42}}))["run"].clone()
    };
    let a = capture("same");
    let b = capture("same");
    assert_ne!(a, b);
    let absent = call(&dir, "requests", json!({"run":a}));
    assert_eq!(absent["isError"], true);
    assert!(
        absent["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("http=true")
    );
    let top = tool("hotspots", json!({"run":a}));
    assert!(top["total_samples"].as_u64().unwrap() > 0);
    let first = &top["hotspots"][0];
    let stack = tool("evidence", json!({"run":a,"sample":first["sample"]}));
    assert_eq!(stack["stack"][0]["function"], first["function"]);
    let compare =
        |changed: &Value| tool("compare_runs", json!({"baseline":[a],"changed":[changed]}));
    let same = compare(&b);
    assert_eq!(same["inputs"], "match");
    assert_eq!(same["output_checks_preserved"], true);
    assert_eq!(same["status"], "conditional");
    assert_eq!(compare(&capture("other"))["inputs"], "differ");
    let bad = call(
        &dir,
        "capture",
        json!({"input":"same","expected":{"count":7}}),
    );
    assert_eq!(bad["isError"], true);
    assert_eq!(
        compare(&bad["structuredContent"]["run"])["output_checks_preserved"],
        false
    );
}

#[test]
#[ignore = "requires HUNIN_NODE"]
fn absent_output_does_not_satisfy_a_null_expectation() {
    let dir = tempfile::tempdir().unwrap();
    for (body, expected_error) in [("undefined", true), ("null", false)] {
        std::fs::write(
            dir.path().join("workload.cjs"),
            format!("exports.run = () => {body};"),
        )
        .unwrap();
        let result = call(&dir, "capture", json!({"input":"empty","expected":null}));
        assert_eq!(result["isError"], expected_error, "{result}");
        assert_eq!(
            result["structuredContent"]["output_present"],
            !expected_error
        );
    }
}

#[test]
fn oversized_tool_error_is_bounded_and_the_connection_survives() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let mut requests = init();
    requests.push(request(
        2,
        "tools/call",
        json!({"name":"capture","arguments":{"input":"x",("x".repeat(300_000)):true}}),
    ));
    requests.push(request(3, "ping", json!({})));
    let replies = server(&dir, requests);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(replies[1]["result"]["structuredContent"].to_string().len() <= 256 * 1024);
    assert_eq!(replies[2]["result"], json!({}));
}

#[test]
#[ignore = "requires HUNIN_NODE"]
fn retained_http_calls_are_request_scoped_and_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in [
        (
            "pg",
            "exports.Client=class {query(){return Promise.resolve(42)}}",
        ),
        (
            "ioredis",
            "module.exports=class {sendCommand(){return Promise.resolve(7)}}",
        ),
    ] {
        let pkg = dir.path().join("node_modules").join(name);
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("index.js"), source).unwrap();
    }
    std::fs::write(dir.path().join("workload.cjs"),r#"
        const http=require('node:http'),{once}=require('node:events');
        const pg=new (require('pg').Client)(), redis=new (require('ioredis'))();
        exports.run=async()=>{
          const server=http.createServer(async(req,res)=>{
            req.route={path:'/items/:id'};
            await new Promise(r=>setTimeout(r,5));
            if(req.method==='POST') await pg.query("select * from cart where id='private-value'");
            else await redis.sendCommand({name:'get',args:['private-value']});
            res.end('ok');
          });
          server.listen(0,'127.0.0.1');await once(server,'listening');
          try {
            pg.query('select * from unrelated');
            const url='http://127.0.0.1:'+server.address().port+'/items/private-value';
            return await Promise.all(['GET','POST'].map(async method=>(await fetch(url,{method})).text()));
          } finally {server.close();server.closeAllConnections()}
        };"#).unwrap();
    let cap = call(
        &dir,
        "capture",
        json!({"input":"concurrent","http":true,"expected":["ok","ok"]}),
    );
    assert_eq!(cap["isError"], false, "{cap}");
    let run = &cap["structuredContent"]["run"];
    let summary = call(&dir, "requests", json!({"run":run}));
    let rows = summary["structuredContent"]["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row.get("calls").is_none());
        assert_eq!(row["client_time"]["timed_calls"], 1);
        let post = row["method"] == "POST";
        assert_eq!(row["pg"], u64::from(post));
        assert_eq!(row["redis"], u64::from(!post));
        let details = call(&dir, "requests", json!({"run":run,"request":row["id"]}));
        assert!(!details.to_string().contains("private-value"));
        let detail = &details["structuredContent"]["request"];
        let first = &detail["calls"][0];
        assert_eq!(first["completion"], "promise");
        assert!(first["end_ms"].as_f64().unwrap() >= first["at_ms"].as_f64().unwrap());
        assert!(first["site"].as_str().unwrap().starts_with(if post {
            "workload.cjs:8:"
        } else {
            "workload.cjs:9:"
        }));
        assert_eq!(
            detail["calls"][0]["operation"],
            if post { "select cart" } else { "get" }
        );
    }
    assert_eq!(
        call(&dir, "requests", json!({"run":run,"request":123}))["isError"],
        true
    );
}

#[test]
#[ignore = "requires HUNIN_NODE"]
fn many_unique_tables_keep_the_dispatch_sequence_readable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("node_modules")).unwrap();
    std::fs::write(
        dir.path().join("node_modules/pg.js"),
        "exports.Client=class { query(){} };",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("workload.cjs"),
        r#"
        const http=require('node:http'),{once}=require('node:events');
        const pg=new (require('pg').Client)();
        exports.run=async()=>{
            const s=http.createServer((req,res)=>{
                for(let i=0;i<1500;i++)pg.query('select * from '+String(i).padStart(63,'x'));
                res.end('ok');
            });
            s.listen(0,'127.0.0.1');await once(s,'listening');
            try {return await (await fetch('http://127.0.0.1:'+s.address().port)).text()}
            finally {s.close();s.closeAllConnections()}
        };"#,
    )
    .unwrap();
    let cap = call(
        &dir,
        "capture",
        json!({"input":"many","http":true,"expected":"ok"}),
    );
    assert_eq!(cap["isError"], false, "{cap}");
    let details = call(
        &dir,
        "requests",
        json!({"run":cap["structuredContent"]["run"],"request":1}),
    );
    assert_eq!(
        details["isError"], false,
        "{}",
        details["structuredContent"]["error"]
    );
    let body = &details["structuredContent"];
    let run = &cap["structuredContent"]["run"];
    let page = |offset| {
        call(
            &dir,
            "requests",
            json!({"run":run,"request":1,"offset":offset}),
        )
    };
    let last = page(1495);
    let tail = &last["structuredContent"];
    assert_eq!(tail["request"]["calls"].as_array().unwrap().len(), 5);
    assert_eq!(tail["next_offset"], Value::Null);
    assert_eq!(tail["unaggregated_calls"], 1372);
    assert_eq!(page(1501)["isError"], true);
    assert_eq!(
        call(&dir, "requests", json!({"run":run,"offset":1}))["isError"],
        true
    );
    let mut calls = body["request"]["calls"].as_array().unwrap().clone();
    let mut next = body["next_offset"].as_u64();
    assert!(next.is_some());
    while let Some(offset) = next {
        assert_eq!(offset as usize, calls.len());
        let more = page(offset);
        let more = &more["structuredContent"];
        assert!(more.to_string().len() <= 256 * 1024);
        calls.extend_from_slice(more["request"]["calls"].as_array().unwrap());
        next = more["next_offset"].as_u64();
    }
    assert_eq!(calls.len(), 1500);
    for (i, call) in calls.iter().enumerate() {
        assert_eq!(call["operation"], format!("select {i:x>63}"));
    }
    assert_eq!(body["unaggregated_calls"], 1372);
}

fn python(dir: &TempDir, exe: &std::path::Path, name: &str, args: Value) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
    cmd.arg("--cpython")
        .arg(dir.path())
        .arg(exe)
        .arg(dir.path().join("workload.py"));
    let mut messages = init();
    messages.push(request(
        2,
        "tools/call",
        json!({"name":name,"arguments":args}),
    ));
    exchange(cmd, messages)[1]["result"].clone()
}

#[test]
#[ignore = "requires HUNIN_PYTHON with venv"]
fn python_capture_preserves_venv_checks_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let venv = dir.path().join("venv");
    assert!(
        Command::new(std::env::var_os("HUNIN_PYTHON").unwrap())
            .args(["-m", "venv", "--without-pip"])
            .arg(&venv)
            .status()
            .unwrap()
            .success()
    );
    let exe = venv.join(if cfg!(windows) {
        "Scripts/python.exe"
    } else {
        "bin/python"
    });
    let path = dir.path().join("workload.py");
    std::fs::write(
        &path,
        "import sys\ndef run(): return sys.prefix != sys.base_prefix\n",
    )
    .unwrap();
    let call = |name, args| python(&dir, &exe, name, args);
    for args in [
        json!({"input":"x","http":true}),
        json!({"input":"x","http":false}),
    ] {
        assert_eq!(call("capture", args)["isError"], true);
    }
    let capture = || call("capture", json!({"input":"test","expected":true}));
    let a = capture();
    assert_eq!(a["isError"], false, "{a}");
    let a = &a["structuredContent"]["run"];
    let b = capture();
    assert_eq!(
        call(
            "compare_runs",
            json!({"baseline":[a],"changed":[b["structuredContent"]["run"]]})
        )["structuredContent"]["output_checks_preserved"],
        true
    );
    std::fs::write(path, "def run(): raise ValueError('expected failure')\n").unwrap();
    let failure = capture();
    assert_eq!(failure["isError"], true);
    assert!(
        failure["structuredContent"]["application_error"]
            .as_str()
            .unwrap()
            .contains("expected failure")
    );
}

#[test]
#[ignore = "requires HUNIN_PYTHON"]
fn python_functions_and_callers_are_retained_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::path::PathBuf::from(std::env::var_os("HUNIN_PYTHON").unwrap());
    let workload = dir.path().join("workload.py");
    std::fs::write(
        &workload,
        r#"def leaf(n):
    if n: return leaf(n-1)
    return sum(i*i for i in range(50000))
def parent(): return leaf(2)
def run():
    parent()
    parent()
    leaf(0)
    return 3
"#,
    )
    .unwrap();
    let call = |name, args| python(&dir, &exe, name, args);
    let cap = call("capture", json!({"input":"calls","expected":3}));
    assert_eq!(cap["isError"], false, "{cap}");
    let run = &cap["structuredContent"]["run"];
    std::fs::write(workload, "raise RuntimeError('must not reload')").unwrap();
    let mut offset = 0;
    let mut rows = Vec::new();
    loop {
        let page = call("functions", json!({"run":run,"limit":30,"offset":offset}));
        assert_eq!(page["isError"], false, "{page}");
        let body = &page["structuredContent"];
        assert_eq!(body["thread_coverage"], "unknown");
        rows.extend_from_slice(body["functions"].as_array().unwrap());
        let Some(next) = body["next_offset"].as_u64() else {
            break;
        };
        assert!(next > offset);
        assert_eq!(next as usize, rows.len());
        offset = next;
    }
    assert!(
        rows.windows(2)
            .all(|pair| pair[0]["self_seconds"].as_f64() >= pair[1]["self_seconds"].as_f64())
    );
    let leaf = rows.iter().find(|r| r["function"] == "leaf").unwrap();
    assert_eq!(leaf["calls"], 7);
    assert_eq!(leaf["recursive_calls"], 4);
    assert!(
        leaf["location"]
            .as_str()
            .unwrap()
            .ends_with("workload.py:1")
    );
    let callers = |offset| {
        call(
            "callers",
            json!({"run":run,"function_id":leaf["id"],"limit":1,"offset":offset}),
        )
    };
    let first = callers(0);
    assert_eq!(first["isError"], false, "{first}");
    let first = &first["structuredContent"];
    assert_eq!(first["callers"][0]["function"], "leaf");
    assert_eq!(first["callers"][0]["calls"], 4);
    assert_eq!(first["next_offset"], 1);
    let next = callers(1);
    assert_eq!(
        next["structuredContent"]["callers"][0]["function"],
        "parent"
    );
    assert_eq!(next["structuredContent"]["callers"][0]["calls"], 2);
    assert_eq!(callers(2)["structuredContent"]["next_offset"], Value::Null);
    assert_eq!(callers(4)["isError"], true);
    assert_eq!(
        call("functions", json!({"run":run,"limit":0}))["isError"],
        true
    );
    assert_eq!(
        call("callers", json!({"run":run,"function_id":999999}))["isError"],
        true
    );
}

#[test]
fn non_node_protocol_only_offers_runtime_tools() {
    for flag in ["--cpython", "--go", "--java"] {
        let dir = tempfile::tempdir().unwrap();
        let workload = dir.path().join("workload.py");
        std::fs::write(&workload, "").unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
        cmd.arg(flag)
            .arg(dir.path())
            .arg(std::env::current_exe().unwrap())
            .arg(workload);
        let mut inputs = init();
        inputs.push(request(2, "tools/list", json!({})));
        inputs.push(request(
            3,
            "tools/call",
            json!({"name":"requests","arguments":{"run":"absent"}}),
        ));
        inputs.push(request(
            4,
            "tools/call",
            json!({"name":"capture","arguments":{"input":"a","http":false}}),
        ));
        let r = exchange(cmd, inputs);
        let tools = r[1]["result"]["tools"].as_array().unwrap();
        let expected: &[&str] = if flag == "--cpython" {
            &["capture", "functions", "callers", "compare_runs"]
        } else {
            &["capture", "functions", "compare_runs"]
        };
        assert_eq!(
            tools
                .iter()
                .map(|t| t["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(r[3]["result"]["isError"], true);
        assert!(
            r[3]["result"]["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("http")
        );
        assert!(tools[0]["inputSchema"]["properties"].get("http").is_none());
        assert_eq!(r[2]["error"]["code"], -32602);
    }
}

fn sampled_capture(flag: &str, env: &str, file: &str, source: &str) {
    let dir = tempfile::tempdir().unwrap();
    let workload = dir.path().join(file);
    std::fs::write(&workload, source).unwrap();
    let call = |name: &str, args: Value| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_hunin-mcp"));
        cmd.arg(flag)
            .arg(dir.path())
            .arg(std::env::var_os(env).unwrap())
            .arg(&workload);
        let mut inputs = init();
        inputs.push(request(
            2,
            "tools/call",
            json!({"name":name,"arguments":args}),
        ));
        let reply = &exchange(cmd, inputs)[1];
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        reply["result"]["structuredContent"].clone()
    };
    let capture = call(
        "capture",
        json!({"input":"cpu","expected":true,"function":"absent_from_workload"}),
    );
    let quality = &capture["evidence_quality"];
    assert_eq!(quality["status"], "target_not_observed", "{capture}");
    assert_eq!(quality["matches"], 0);
    assert!(quality["observed"].as_u64().unwrap() > 0);
    assert_eq!(capture["output_check"], "passed");
    let run = &capture["run"];
    std::fs::write(&workload, "not a valid program").unwrap();
    let result = call("functions", json!({"run":run,"limit":30}));
    let rows = result["functions"].as_array().unwrap();
    assert_eq!(
        result["unit"],
        if flag == "--java" {
            "events"
        } else {
            "samples"
        }
    );
    let page = call("functions", json!({"run":run,"limit":1}));
    assert_eq!(page["functions"][0], rows[0]);
    if rows.len() > 1 {
        assert_eq!(page["next_offset"], 1);
        assert_eq!(
            call("functions", json!({"run":run,"offset":1,"limit":1}))["functions"][0],
            rows[1]
        );
    }
    assert!(result["total_samples"].as_u64().unwrap() > 0, "{result}");
    assert!(
        rows.windows(2)
            .all(|pair| pair[0]["self_samples"].as_u64() >= pair[1]["self_samples"].as_u64())
    );
    let method = rows
        .iter()
        .find(|r| {
            r["function"]
                == if flag == "--java" {
                    "Workload.run"
                } else {
                    "main.run"
                }
        })
        .unwrap();
    assert!(method["inclusive_samples"].as_u64().unwrap() > 0);
    assert!(method["self_samples"].as_u64() <= method["inclusive_samples"].as_u64());
    if flag == "--java" {
        assert_eq!(method["descriptor"], "()Ljava/lang/Object;");
    }
}

#[test]
#[ignore = "requires HUNIN_GO"]
fn go_sample_weights_survive_reopening() {
    sampled_capture(
        "--go",
        "HUNIN_GO",
        "workload.go",
        r#"package main
import "time"
var sink uint64
func run() any {
    end:=time.Now().Add(500*time.Millisecond)
    for time.Now().Before(end) { for i:=0;i<100000;i++ { sink=sink*7+1 } }
    return true
}"#,
    );
}

#[test]
#[ignore = "requires HUNIN_JAVA from a full jdk"]
fn java_sample_weights_survive_reopening() {
    sampled_capture(
        "--java",
        "HUNIN_JAVA",
        "Workload.java",
        r#"public class Workload {
    static volatile long sink;
    public static Object run(){
        long end=System.nanoTime()+500000000L;
        while(System.nanoTime()<end) for(int i=0;i<100000;i++) sink=sink*7+1;
        return true;
    }
}"#,
    );
}

#[test]
fn per_request_negotiation_does_not_establish_ambient_authority() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("workload.cjs"), "").unwrap();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}});
    let r = server(
        &dir,
        vec![
            request(1, "server/discover", json!({"_meta":meta})),
            request(2, "tools/list", json!({"_meta":meta})),
            request(3, "tools/list", json!({})),
            request(
                4,
                "tools/call",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}),
            ),
            request(
                5,
                "tools/call",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"unsupported"}}),
            ),
        ],
    );
    assert_eq!(r[0]["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(r[1]["result"]["resultType"], "complete");
    assert!(r[2]["error"].is_object());
    assert_eq!(r[3]["error"]["code"], -32602);
    assert_eq!(r[4]["error"]["code"], -32022);
}
