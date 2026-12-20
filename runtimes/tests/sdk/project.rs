//! a probe outside the project must use the selected project, including on profile paths.
use super::{Duration, Limits, Path, Runtime, executable, fs, sdk};
use hunin_core::execution::PreparedLaunch;
use hunin_platforms::process::control::{OwnedScope, spawn_prepared_with_environment};
use hunin_runtimes::{
    RuntimeKind,
    context::{Context, loader},
};

fn execute(cx: &Context, rt: Runtime, launch: &mut PreparedLaunch, area: &Path) {
    launch.directory = cx.cwd().to_owned();
    launch.environment.extend(cx.environment().unwrap());
    loader::configure(cx, rt, launch, area).unwrap();
    let timeout = Duration::from_secs(15);
    let mut child =
        spawn_prepared_with_environment(launch, OwnedScope::ProcessGroup, false).unwrap();
    child.await_ready(timeout).unwrap();
    child.release().unwrap();
    let completed = child.wait_for_work(timeout);
    if matches!(completed, Ok(true)) {
        child.finish().unwrap();
    }
    let outcome = child.wait(timeout).unwrap();
    assert!(outcome.success, "{rt:?} {outcome:?}");
}

fn check(cx: &Context, rt: Runtime, command: &str, language: &str, script: &str) {
    let program = executable(command);
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("probe");
    sdk::scaffold(language, &work).unwrap();
    let entry = work.join(sdk::example(language).unwrap().0);
    fs::write(&entry, script).unwrap();
    for profile in [false, true] {
        let area = tempfile::tempdir().unwrap();
        let extraction = if profile {
            let mut prepared = match rt {
                Runtime::Bun | Runtime::Deno => continue,
                Runtime::Php => sdk::exact::prepare(
                    RuntimeKind::PHP,
                    &program,
                    &entry,
                    area.path(),
                    Some(&executable("xdebug")),
                )
                .unwrap(),
                _ => sdk::prepare_profile(rt, &program, &entry, area.path()).unwrap(),
            };
            execute(cx, rt, &mut prepared.launch, area.path());
            prepared.extract("target", Limits::default()).unwrap()
        } else {
            let mut probe = sdk::prepare(rt, &program, &entry, area.path()).unwrap();
            execute(cx, rt, &mut probe.launch, area.path());
            probe.extract("target", Limits::default()).unwrap()
        };
        let report = extraction
            .records
            .iter()
            .find(|r| r.schema == "prepared.report")
            .unwrap();
        assert_eq!(report.payload["output"], 42, "{profile} {rt:?}");
    }
}

fn context(root: &Path, runtime: &str) -> Context {
    let mut cx = Context {
        root: root.to_owned(),
        ..Default::default()
    };
    loader::discover(&mut cx, runtime).unwrap();
    cx
}

#[test]
#[ignore = "requires python3 and pypy"]
fn python_checks_actual_imports_before_recording_work() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("images.py"), "value = 0").unwrap();
    fs::write(root.join("src/images.py"), "value = 40").unwrap();
    fs::write(root.join("init.py"), "import images; images.value += 2").unwrap();
    let mut cx = context(root, "python");
    cx.bootstrap = Some(root.join("init.py"));
    cx.modules
        .insert("images".into(), root.join("src/images.py"));
    for (program, rt) in [("python3", Runtime::Python), ("pypy", Runtime::Pypy)] {
        check(
            &cx,
            rt,
            program,
            "python",
            "from images import value\ndef run(h): return value",
        );
    }
    // a green exit and the same value would still be wrong evidence for a different file.
    cx.modules.insert("images".into(), root.join("images.py"));
    let area = tempfile::tempdir().unwrap();
    let work = area.path().join("probe.py");
    fs::write(
        &work,
        "import images\ndef run(h): raise RuntimeError('unexpected entry')",
    )
    .unwrap();
    let mut profile =
        sdk::prepare_profile(Runtime::Python, &executable("python3"), &work, area.path()).unwrap();
    loader::configure(&cx, Runtime::Python, &mut profile.launch, area.path()).unwrap();
    let mut child = super::PreparedProcess::spawn(&profile.launch).unwrap();
    let timeout = Duration::from_secs(15);
    child.await_ready(timeout).unwrap();
    child.release().unwrap();
    assert!(child.wait_for_work(timeout).unwrap());
    child.finish().unwrap();
    assert!(!child.wait(timeout).unwrap().success);
    assert!(
        fs::read_to_string(&profile.report_path)
            .unwrap()
            .contains("project module images")
    );
    assert!(!root.join("src/__pycache__").exists());
}

#[test]
#[ignore = "requires node, bun and deno"]
fn javascript_imports_target_modules_with_a_separate_working_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app with #");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("src/dep.mjs"), "export const value = 40").unwrap();
    fs::write(root.join("src/answer.cjs"), "module.exports = 40").unwrap();
    fs::write(root.join("init.mjs"), "globalThis.offset = 2").unwrap();
    for (program, rt) in [
        ("node", Runtime::Node),
        ("bun", Runtime::Bun),
        ("deno", Runtime::Deno),
    ] {
        let entry = if rt == Runtime::Deno {
            fs::write(
                root.join("deno.json"),
                r#"{"imports":{"dep":"./src/dep.mjs"}}"#,
            )
            .unwrap();
            "export { value } from 'dep'"
        } else {
            "export { value } from './dep.mjs'"
        };
        fs::write(root.join("src/images.mjs"), entry).unwrap();
        let mut cx = context(&root, program);
        cx.bootstrap = Some(root.join("init.mjs"));
        cx.directory = Some(root.join("other"));
        for language in ["javascript", "typescript"] {
            check(
                &cx,
                rt,
                program,
                language,
                r#"
import { project } from './project.mjs'
const images = await project('src/images.mjs')
export function run(h) {return images.value + globalThis.offset}"#,
            );
        }
        if rt != Runtime::Deno {
            check(
                &cx,
                rt,
                program,
                "javascript",
                r#"
import { projectRequire } from './project.mjs'
const value = projectRequire('./src/answer.cjs')
export function run(h) { return value + globalThis.offset }"#,
            );
        }
        assert!(!root.join("deno.lock").exists());
        assert!(!root.join("node_modules").exists());
    }
}

#[test]
#[ignore = "requires ruby"]
fn ruby_uses_locked_bundle_and_project_lib() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("lib/images.rb"), "IMAGE_VALUE = 40").unwrap();
    fs::write(root.join("init.rb"), "OFFSET = 2").unwrap();
    fs::write(root.join("Gemfile"), "").unwrap();
    let lock = "GEM\n  specs:\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n";
    fs::write(root.join("Gemfile.lock"), lock).unwrap();
    let mut cx = context(root, "ruby");
    cx.bootstrap = Some(root.join("init.rb"));
    check(
        &cx,
        Runtime::Ruby,
        "ruby",
        "ruby",
        "require 'images'\ndef run(h); IMAGE_VALUE + OFFSET; end",
    );
    assert_eq!(fs::read_to_string(root.join("Gemfile.lock")).unwrap(), lock);
}

#[test]
#[ignore = "requires php and xdebug"]
fn php_loads_the_existing_composer_autoloader() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("vendor")).unwrap();
    fs::write(
        root.join("vendor/autoload.php"),
        "<?php function imageValue() { return 42; }",
    )
    .unwrap();
    check(
        &context(root, "php"),
        Runtime::Php,
        "php",
        "php",
        "<?php function run(Hunin $h) { return imageValue(); }",
    );
}

#[test]
fn discovery_requires_an_explicit_deno_config_for_conflicting_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cx = Context {
        root: tmp.path().to_owned(),
        ..Default::default()
    };
    for file in ["deno.json", "deno.jsonc", "deno.lock"] {
        fs::write(cx.root.join(file), "{}").unwrap();
    }
    assert!(loader::discover(&mut cx, "deno").is_err());
    cx.config = Some(cx.root.join("deno.jsonc"));
    loader::discover(&mut cx, "deno").unwrap();
    loader::discover(&mut cx, "deno").unwrap();
    assert_eq!(cx.inputs, vec![cx.root.join("deno.lock")]);
    assert!(loader::discover(&mut cx, "node").is_err());
}
