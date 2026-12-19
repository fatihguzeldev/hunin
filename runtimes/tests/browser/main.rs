mod control;
mod launch;
mod mapping;
mod profiles;
mod safari_decode;
#[cfg(target_os = "macos")]
mod safari_instrument;
mod scope;
use hunin_core::{
    project::Project,
    query::{Query, QueryLimits},
    records::SourceDefinition,
};
use hunin_runtimes::{Limits, browser};
use serde_json::{Value, json};

fn synthetic_gecko() -> Value {
    json!({"kind":"firefox","profile":{"meta":{"version":36,"sampleUnits":{"time":"ms","threadCPUDelta":"µs"}},"threads":[{"pid":7,"tid":9,"name":"GeckoMain","stringTable":["resize (file:///preview.js:3:2)[1]"],"frameTable":{"schema":{"location":0},"data":[[0]]},"stackTable":{"schema":{"prefix":0,"frame":1},"data":[[null,0]]},"samples":{"schema":{"stack":0,"time":1},"data":[[0,1.2345]]},"markers":{"schema":{"name":0},"data":[]}}],"processes":[]}})
}

fn seal(descriptor: &mut Value, area: &std::path::Path, name: &str) {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(area.join(name)).unwrap();
    let mut hash = Sha256::new();
    descriptor["profileBytes"] = json!(std::io::copy(&mut file, &mut hash).unwrap());
    descriptor["profileFile"] = json!(name);
    descriptor["profileSha256"] = json!(format!("{:x}", hash.finalize()));
}
