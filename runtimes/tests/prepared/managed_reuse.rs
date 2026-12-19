use hunin_core::execution::PreparedProcess;
use hunin_runtimes::{
    RuntimeKind,
    prepared::{BuildCache, prepare_with_cache},
};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, time::Duration};

#[test]
#[ignore = "requires selected full-JDK HUNIN_JAVA"]
fn java_restores_every_class_and_rebinds_the_source_in_fresh_scratch() {
    check(
        RuntimeKind::HotSpot,
        "HUNIN_JAVA",
        "Work.java",
        r#"class Peer { static int value = VALUE; }
           public class Work {
               static class Inner { int read(){ return Peer.value; } }
               public static Object run(){ return new Inner() {}.read(); }
           }"#,
        &[
            "Work.class",
            "Peer.class",
            "Work$Inner.class",
            "Work$1.class",
        ],
    );
}

#[test]
#[ignore = "requires selected HUNIN_DOTNET and a short HUNIN_CLR_DATA_ROOT"]
fn coreclr_restores_the_assembly_and_its_matching_portable_pdb_together() {
    check(
        RuntimeKind::CoreCLR,
        "HUNIN_DOTNET",
        "Work.cs",
        "public static class Work { public static int Run() => VALUE; }",
        &[
            "bin/Release/net10.0/Workload.dll",
            "bin/Release/net10.0/Workload.pdb",
        ],
    );
}

fn check(kind: RuntimeKind, tool: &str, filename: &str, template: &str, outputs: &[&str]) {
    let executable = PathBuf::from(std::env::var_os(tool).unwrap());
    let root = if kind == RuntimeKind::CoreCLR {
        PathBuf::from(std::env::var_os("HUNIN_CLR_DATA_ROOT").unwrap())
    } else {
        std::env::temp_dir()
    };
    let temp = tempfile::Builder::new()
        .prefix("reuse")
        .tempdir_in(root)
        .unwrap();
    let source = temp.path().join(filename);
    let cache = BuildCache::default();
    let mut baseline = vec![];
    for (i, value) in [1, 2, 1].into_iter().enumerate() {
        let area = temp.path().join(i.to_string());
        fs::create_dir(&area).unwrap();
        let text = template.replace("VALUE", &value.to_string());
        let digest = format!("{:x}", Sha256::digest(&text));
        fs::write(&source, text).unwrap();
        let prepared = prepare_with_cache(kind, &executable, &source, &area, Some(&cache)).unwrap();
        assert_eq!(prepared.compiled_source_sha256.as_ref(), Some(&digest));
        assert_eq!(
            prepared.cache_status,
            Some(if i == 2 { "hit" } else { "miss" })
        );
        let files: Vec<_> = outputs
            .iter()
            .map(|name| fs::read(area.join(name)).unwrap())
            .collect();
        if kind == RuntimeKind::HotSpot {
            let bindings = fs::read_to_string(area.join("class-bindings.txt")).unwrap();
            assert!(bindings.starts_with(&format!("source {digest}\n")));
            for (name, bytes) in outputs.iter().zip(&files) {
                let class = name.strip_suffix(".class").unwrap();
                assert!(bindings.contains(&format!("class {class} {:x}\n", Sha256::digest(bytes))));
            }
        } else {
            assert_eq!(area.join("work").exists(), i != 2);
        }
        if i == 0 {
            baseline = files;
            // changing run-local copies must never poison a later hit.
            for name in outputs {
                fs::write(area.join(name), b"replaced").unwrap();
            }
        } else if i == 1 {
            assert_ne!(files, baseline);
        } else {
            assert_eq!(files, baseline);
            let mut process = PreparedProcess::spawn(&prepared.launch).unwrap();
            process.await_start(Duration::from_secs(60)).unwrap();
            process.await_ready(Duration::from_secs(30)).unwrap();
            process.release().unwrap();
            let outcome = process.wait(Duration::from_secs(30)).unwrap();
            assert!(outcome.success, "{outcome:?}");
            let report: serde_json::Value =
                serde_json::from_slice(&fs::read(prepared.report_path).unwrap()).unwrap();
            assert_eq!(report["output"], value, "{report}");
        }
    }
}
