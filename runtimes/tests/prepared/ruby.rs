use super::{run, run_to_exit};
use hunin_runtimes::{Limits, RuntimeKind, prepare, ruby};
use serde_json::json;
use std::{fs, path::PathBuf};

#[test]
#[ignore = "requires HUNIN_RUBY absolute runtime"]
fn real_ruby_vm_events_record_calls_independently_of_operation_markers() {
    let (bytes, report) = run("HUNIN_RUBY", "preview.rb");
    let extracted = ruby::extract(&bytes, "ruby-process", Limits::default()).unwrap();
    let work = report["work_start_ns"].as_u64().unwrap()..=report["work_end_ns"].as_u64().unwrap();
    for record in extracted
        .records
        .iter()
        .filter(|r| r.schema == "ruby.event")
    {
        assert!(
            work.contains(&record.payload["timestamp_ns"].as_u64().unwrap()),
            "{record:?}"
        );
    }
    assert_eq!(
        extracted
            .records
            .iter()
            .filter(|r| r.schema == "ruby.event"
                && r.payload["event"] == "call"
                && r.function.as_deref() == Some("resize"))
            .count(),
        7
    );
    let header = extracted.records.iter().find(|r| r.id == "trace").unwrap();
    assert_eq!(header.payload["lost_events"], 0);
}

#[test]
#[ignore = "requires HUNIN_RUBY absolute runtime"]
fn ruby_keeps_vm_labels_and_rechecks_relative_helper_aliases_after_chdir() {
    let exe = PathBuf::from(std::env::var("HUNIN_RUBY").unwrap());
    let area = tempfile::tempdir().unwrap();
    let path = area.path().join("work.rb");
    fs::write(
        &path,
        r#"module HuninWorkload
  def self.run
    Dir.mkdir('child')
    files = ['./tracepoint.rb', '<internal:numeric>', $0]
    ['.', 'child', '.'].flat_map do |dir|
      Dir.chdir(dir) do
        files.each do |file|
          module_eval('def self.tagged; end', file)
          tagged
        end
        files.reject { |file| File.expand_path(file) == File.expand_path($0) }
      end
    end
  end
end"#,
    )
    .unwrap();
    let prepared = prepare(RuntimeKind::CRuby, &exe, &path, area.path()).unwrap();
    let (extraction, report) = run_to_exit(&prepared, "ruby");
    let calls: Vec<_> = extraction
        .records
        .iter()
        .filter(|r| r.payload["event"] == "call" && r.function.as_deref() == Some("tagged"))
        .map(|r| r.payload["file"].as_str().unwrap())
        .collect();
    assert_eq!(json!(calls), report["output"]);
}

#[test]
#[ignore = "requires selected HUNIN_RUBY"]
fn ruby_recursion_exception_thread_and_fiber_events_preserve_the_program_result() {
    let exe = PathBuf::from(std::env::var("HUNIN_RUBY").unwrap());
    let area = tempfile::tempdir().unwrap();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prepared/control.rb");
    let prepared = prepare(RuntimeKind::CRuby, &exe, &path, area.path()).unwrap();
    let (extraction, report) = run_to_exit(&prepared, "ruby");
    assert_eq!(
        report["output"],
        json!({"recursion":4,"rescued":true,"thread":28,"fiber_first":13,"fiber_second":16})
    );
    assert_eq!(
        extraction
            .records
            .iter()
            .filter(|r| r.schema == "ruby.event"
                && r.function.as_deref() == Some("recurse")
                && r.payload["event"] == "call")
            .count(),
        5
    );
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.payload["event"] == "raise" && r.function.as_deref() == Some("fail_once"))
    );
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.payload["event"] == "thread_begin")
    );
    assert!(
        extraction
            .records
            .iter()
            .any(|r| r.payload["event"] == "fiber_switch")
    );
    let work = extraction
        .records
        .iter()
        .filter(|r| r.function.as_deref() == Some("work") && r.payload["event"] == "call")
        .collect::<Vec<_>>();
    assert_eq!(work.len(), 3);
    assert!(
        work.iter()
            .map(|r| r.payload["thread"].as_u64().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            > 1
    );
    assert!(
        work.iter()
            .map(|r| r.payload["fiber"].as_u64().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            > 1
    );
}
