use super::*;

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
