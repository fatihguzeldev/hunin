use hunin_platforms::{ProcessInstance, inspect_process, read_resources};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{Receiver, sync_channel},
    thread,
    time::{Duration, Instant},
};

pub const BINARY: &str = env!("CARGO_BIN_EXE_hunin");

pub struct Client {
    child: Child,
    replies: Receiver<String>,
    id: u64,
    instance: ProcessInstance,
}

impl Client {
    pub fn open(root: &Path, name: &str, project: &str, probe: Value) -> Self {
        hunin_core::project::Project::create(root, project).unwrap();
        let path = root.join(format!("{name}.json"));
        fs::write(
            &path,
            json!({"data_root":root,"project":project,"producers":{"fixture":probe}}).to_string(),
        )
        .unwrap();
        let mut child = Command::new(BINARY)
            .arg("mcp")
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, replies) = sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let instance = inspect_process(child.id()).unwrap();
        let mut client = Self {
            child,
            replies,
            id: 0,
            instance,
        };
        let hello = client.rpc(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"benchmark","version":"1"}
            }),
        );
        assert_eq!(hello["protocolVersion"], "2025-11-25");
        client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        assert_eq!(client.rpc("ping", json!({})), json!({}));
        client
    }

    fn send(&mut self, message: Value) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{message}").unwrap();
        input.flush().unwrap();
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params,"id":self.id}));
        let line = self
            .replies
            .recv_timeout(Duration::from_secs(90))
            .expect("MCP reply");
        let mut response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.id, "{response}");
        assert!(response.get("error").is_none(), "{response}");
        response["result"].take()
    }

    pub fn tool(&mut self, name: &str, args: Value) -> Value {
        let reply = self.rpc("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(reply["isError"], false, "{name} failed: {reply}");
        wire::decode(&reply)
    }

    pub fn prepare(&mut self) -> Value {
        self.tool(
            "hunin_find",
            json!({"catalog":"producers","filters":{"producer":"fixture"}}),
        )
    }

    pub fn runs(&mut self) -> Value {
        self.tool("hunin_find", json!({"catalog":"runs"}))["data"].take()
    }

    pub fn recover(&mut self, key: Value) -> Value {
        let receipt = self.tool("hunin_open", key.clone());
        self.finish(key, receipt)
    }

    fn finish(&mut self, key: Value, mut receipt: Value) -> Value {
        let start = Instant::now();
        while matches!(receipt["status"].as_str(), Some("accepted" | "pending")) {
            assert!(start.elapsed() < Duration::from_secs(90), "{receipt}");
            receipt = self.tool("hunin_open", key.clone());
        }
        assert_eq!(receipt["status"], "terminal", "{receipt}");
        self.tool("hunin_open",json!({"project":key["project"],"action":"measurements","lookup":{"run":receipt["receipt"]["run"]}}))["data"].take()
    }

    pub fn snapshot(&self) -> Snapshot {
        let r = read_resources(&self.instance).unwrap();
        Snapshot {
            cpu_ns: r.system_cpu.nanoseconds().unwrap() + r.user_cpu.nanoseconds().unwrap(),
            memory: r.memory,
        }
    }

    pub fn close(mut self) {
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}");
                break;
            }
            assert!(Instant::now() < deadline, "MCP shutdown timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(serde::Serialize)]
pub struct Snapshot {
    pub cpu_ns: u64,
    memory: Vec<hunin_platforms::process::MemoryReading>,
}

impl Client {
    pub fn capture(&mut self) -> (Value, Value, Value) {
        let before = self.snapshot();
        let start = Instant::now();
        let key = self.prepare();
        let data = &key["data"];
        let lookup = json!({"project":key["project"],"lookup":{"request_id":data["request_id"]},"wait_ms":2000});
        let initial=self.tool("hunin_measure",json!({"project":key["project"],"request_id":data["request_id"],"wait_ms":2000,
            "intent":{"kind":"producer","producer":"fixture","digest":data["digest"],"input":"fixed"}}));
        let reply = self.finish(lookup.clone(), initial);
        let elapsed = start.elapsed();
        let after = self.snapshot();
        assert_eq!(reply["request_id"], data["request_id"]);
        assert_eq!(reply["state"], "succeeded");
        assert_eq!(reply["collection_complete"], true);
        assert_eq!(reply["application_success"], true);
        assert_eq!(reply["report"]["dropped"], 0);
        let metrics = json!({
            "run":reply["run"],"rpc_ns":elapsed.as_nanos(),
            "server_cpu_ns":after.cpu_ns.checked_sub(before.cpu_ns).unwrap(),
            "server_memory_after":after.memory,
            "target_cpu_ns":reply["cpu_ns"].as_str().unwrap().parse::<u64>().unwrap(),
            "capture_ns":reply["capture_elapsed_ns"].as_str().unwrap().parse::<u64>().unwrap(),
            "controller_ns":reply["controller_elapsed_ns"].as_str().unwrap().parse::<u64>().unwrap(),
            "probe_ns":reply["report"]["duration_ns"].as_u64().unwrap(),
        });
        (metrics, lookup, reply)
    }
}

#[path = "../support/wire.rs"]
mod wire;
