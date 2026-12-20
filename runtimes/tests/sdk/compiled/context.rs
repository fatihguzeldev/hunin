use super::*;
use hunin_runtimes::context::{Context, compiled};

fn project(lang: &str, files: &[(&str, &str)], edit: impl FnOnce(String) -> String, libs: &[&str]) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("library code");
    let probe = temp.path().join("sdk");
    let area = temp.path().join("capture");
    fs::create_dir(&area).unwrap();
    for (file, value) in files {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }
    let mut cx = Context {
        root: root.clone(),
        compiler: Some(executable(compiled::compiler(lang))),
        libraries: libs.iter().map(PathBuf::from).collect(),
        ..Default::default()
    };
    cx.resolve_paths().unwrap();
    compiled::discover(&mut cx, lang).unwrap();
    let target = sdk::describe(lang, None, None).unwrap();
    sdk::scaffold(lang, &probe).unwrap();
    let entry = probe.join(target.entry);
    fs::write(&entry, edit(fs::read_to_string(&entry).unwrap())).unwrap();
    let output = compiled::prepare(&cx, lang, &entry, &area, None).unwrap();
    assert!(output.starts_with(&area));
    let runtime = match lang {
        "java" => Runtime::Java,
        "csharp" => Runtime::Dotnet,
        _ => Runtime::Executable,
    };
    let tool = if runtime == Runtime::Executable {
        output.clone()
    } else {
        executable(target.runtime.unwrap())
    };
    let mut job = sdk::prepare(runtime, &tool, &output, &area).unwrap();
    compiled::configure(&cx, lang, &mut job.launch).unwrap();
    job.launch.directory = cx.cwd().to_owned();
    let mut child = PreparedProcess::spawn(&job.launch).unwrap();
    let timeout = Duration::from_secs(20);
    child.await_ready(timeout).unwrap();
    child.release().unwrap();
    assert!(child.wait_for_work(timeout).unwrap());
    child.finish().unwrap();
    assert!(child.wait(timeout).unwrap().success);
    let result = job.extract("target", Limits::default()).unwrap();
    assert_eq!(result.records[0].payload["value"].as_f64(), Some(37.0));
    assert_eq!(probe.read_dir().unwrap().count(), target.files.len());
    assert!(!root.join("bin").exists());
    assert!(!root.join("obj").exists());
    assert!(!root.join("target").exists());
    assert!(!root.join("Cargo.lock").exists());
    assert!(!root.join("go.sum").exists());
    assert!(!root.join("go.work.sum").exists());
    for (name, body) in files {
        assert_eq!(&fs::read_to_string(root.join(name)).unwrap(), body);
    }
}

#[test]
#[ignore = "requires cargo"]
fn rust_library_with_transitive_dependency() {
    project(
        "rust",
        &[
            (
                "Cargo.toml",
                "[package]\nname='image'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nsize={path='size'}\n",
            ),
            ("src/lib.rs", "pub fn bytes() -> f64 { size::bytes() }"),
            (
                "size/Cargo.toml",
                "[package]\nname='size'\nversion='0.1.0'\n",
            ),
            ("size/src/lib.rs", "pub fn bytes() -> f64 { 37.0 }"),
        ],
        |s| s.replace("4096.0", "image::bytes()"),
        &[],
    );
}

#[test]
#[ignore = "requires go"]
fn go_replacement() {
    project(
        "go",
        &[
            (
                "go.mod",
                "module example.org/app\ngo 1.23.0\nrequire example.org/size v0.0.0\nreplace example.org/size => ./size\n",
            ),
            ("size/go.mod", "module example.org/size\ngo 1.23.0\n"),
            (
                "size/size.go",
                "package size\nfunc Bytes() float64 {return 37}\n",
            ),
        ],
        |s| {
            s.replace("package main", "package main\nimport \"example.org/size\"")
                .replace("4096", "size.Bytes()")
        },
        &[],
    );
}

#[test]
#[ignore = "requires go"]
fn go_workspace() {
    project(
        "go",
        &[
            ("go.work", "go 1.23.0\nuse ./size\n"),
            ("size/go.mod", "module example.org/size\ngo 1.23.0\n"),
            (
                "size/size.go",
                "package size\nfunc Bytes() float64 {return 37}\n",
            ),
        ],
        |s| {
            s.replace("package main", "package main\nimport \"example.org/size\"")
                .replace("4096", "size.Bytes()")
        },
        &[],
    );
}

#[test]
#[ignore = "requires cc and c++"]
fn headers_and_link_inputs() {
    for lang in ["c", "cpp"] {
        let file = format!("image.{lang}");
        project(
            lang,
            &[
                ("include/image.h", "int bytes(void);"),
                (&file, "int bytes(void) { return 37; }"),
            ],
            |s| {
                s.replace(
                    "#include \"hunin.h\"",
                    "#include \"hunin.h\"\n#include <image.h>",
                )
                .replace("4096", "bytes()")
            },
            &[&file],
        );
    }
}

#[test]
#[ignore = "requires java and javac"]
fn java_source_tree() {
    project(
        "java",
        &[(
            "src/main/java/image/Size.java",
            "package image; public class Size {public static int bytes() { return 37; }}",
        )],
        |s| s.replace("4096", "image.Size.bytes()"),
        &[],
    );
}

#[test]
#[ignore = "requires dotnet"]
fn csharp_project_reference() {
    project(
        "csharp",
        &[
            (
                "Image.csproj",
                r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net10.0</TargetFramework></PropertyGroup></Project>"#,
            ),
            (
                "Image.cs",
                "public static class Image { public static int Bytes() => 37; }",
            ),
        ],
        |s| s.replace("4096", "Image.Bytes()"),
        &[],
    );
}

#[test]
fn ambiguous_builds_need_an_explicit_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("A.csproj"), "").unwrap();
    fs::write(root.join("B.csproj"), "").unwrap();
    let mut cx = Context {
        root: root.to_owned(),
        ..Default::default()
    };
    assert!(compiled::discover(&mut cx, "csharp").is_err());
    cx.libraries = vec![root.join("B.csproj")];
    compiled::discover(&mut cx, "csharp").unwrap();
    assert_eq!(cx.libraries, [root.join("B.csproj")]);
    cx.libraries.clear();
    fs::create_dir_all(root.join("target/classes")).unwrap();
    fs::create_dir_all(root.join("build/classes/java/main")).unwrap();
    assert!(compiled::discover(&mut cx, "java").is_err());
}

#[test]
#[ignore = "requires cc"]
fn custom_build_requires_private_fresh_output_and_honors_cancellation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let area = temp.path().join("capture");
    fs::create_dir(&area).unwrap();
    sdk::scaffold("c", &root).unwrap();
    let cx = Context {
        root: root.clone(),
        compiler: Some(executable("cc")),
        build: vec!["cc".into(), "probe.c".into(), "-o".into(), PROBE.into()],
        ..Default::default()
    };
    assert!(compiled::prepare(&cx, "c", &root.join("probe.c"), &area, None).is_err());
    let build = area.join("private copy");
    sdk::scaffold("c", &build).unwrap();
    let entry = build.join("probe.c");
    let flag = std::sync::atomic::AtomicBool::new(true);
    assert!(compiled::prepare(&cx, "c", &entry, &area, Some(&flag)).is_err());
    assert!(!build.join(PROBE).exists());
    let out = compiled::prepare(&cx, "c", &entry, &area, None).unwrap();
    assert_eq!(out, build.join(PROBE));
    assert!(compiled::prepare(&cx, "c", &entry, &area, None).is_err());
}

#[test]
fn only_a_single_static_library_from_the_selected_cmake_tree_is_automatic() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let build = root.join("build");
    let reply = build.join(".cmake/api/v1/reply");
    fs::create_dir_all(&reply).unwrap();
    fs::write(build.join("libsize.a"), "").unwrap();
    let discover = || {
        let mut cx = Context {
            root: root.to_owned(),
            ..Default::default()
        };
        compiled::discover(&mut cx, "cpp").map(|_| cx.libraries)
    };
    let model = |targets: usize| {
        fs::write(
            reply.join("model.json"),
            json!({"paths":{"source":root,"build":build},
            "configurations":[{"targets":vec![json!({"jsonFile":"size.json"});targets]}]})
            .to_string(),
        )
        .unwrap();
    };
    let artifact = |path: &str| {
        fs::write(
            reply.join("size.json"),
            json!({"type":"STATIC_LIBRARY","artifacts":[{"path":path}]}).to_string(),
        )
        .unwrap();
    };
    model(1);
    artifact("libsize.a");
    assert!(discover().unwrap().is_empty());
    fs::write(
        reply.join("index-test.json"),
        json!({"objects":[{"kind":"codemodel","version":{"major":2},"jsonFile":"model.json"}]})
            .to_string(),
    )
    .unwrap();
    assert_eq!(discover().unwrap(), [build.join("libsize.a")]);
    model(2);
    assert!(discover().is_err());
    model(1);
    fs::write(root.join("other.a"), "").unwrap();
    artifact("../other.a");
    assert!(discover().is_err());
}
