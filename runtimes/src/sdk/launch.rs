//! prepare sdk processes and declare what they may deliver.
use super::{Observation, Probe, Runtime, bundles, exact};
use crate::{Error, Result, RuntimeKind};
use hunin_core::execution::PreparedLaunch;
use std::path::Path;

pub(super) fn as_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error("SDK paths must be UTF-8".into()))
}

fn configure_node(args: &mut Vec<String>, workload: &Path) {
    if workload
        .extension()
        .is_some_and(|e| e == "mts" || e == "ts")
    {
        args.insert(0, "--experimental-strip-types".into());
    }
}

pub fn prepare(runtime: Runtime, executable: &Path, workload: &Path, area: &Path) -> Result<Probe> {
    let report = area.join("sdk.json");
    let script_path = |path: &Path| {
        let value = as_string(path)?;
        // php fopen cannot create reports through verbatim windows paths.
        Ok::<_, Error>(if runtime == Runtime::Php {
            crate::php::php_path(path)
        } else {
            value
        })
    };
    let mut launch = PreparedLaunch {
        program: executable.to_owned(),
        args: vec![],
        directory: area.to_owned(),
        stdout_limit: 64 * 1024,
        environment: [
            ("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into()),
            ("HUNIN_SDK_REPORT".into(), script_path(&report)?),
        ]
        .into(),
    };
    if matches!(runtime, Runtime::Python | Runtime::Pypy | Runtime::Ruby) {
        launch
            .environment
            .insert("HUNIN_STACK_SAMPLING".into(), "0".into());
    }
    if matches!(runtime, Runtime::Python | Runtime::Pypy) {
        launch.environment.insert(
            "HUNIN_PYTHON_IMPLEMENTATION".into(),
            if runtime == Runtime::Pypy { "pypy" } else { "" }.into(),
        );
    }
    if runtime == Runtime::Php {
        launch
            .environment
            .insert("HUNIN_PHP_MONITOR".into(), String::new());
    }
    let args = &mut launch.args;
    match runtime {
        Runtime::Node | Runtime::Bun | Runtime::Deno => {
            bundles::install(area, bundles::JAVASCRIPT)?;
            let driver = bundles::install(
                area,
                (
                    "driver.mjs",
                    include_str!("../../sdk/javascript/driver.mjs"),
                ),
            )?;
            if runtime == Runtime::Deno {
                let root = workload
                    .parent()
                    .ok_or_else(|| Error("probe directory missing".into()))?;
                let read = as_string(root)?;
                let scratch = as_string(area)?;
                if read.contains(',') || scratch.contains(',') {
                    return Err(Error("Deno grants cannot contain commas".into()));
                }
                args.extend([
                    "run".into(),
                    "--no-prompt".into(),
                    "--no-config".into(),
                    "--allow-env=HUNIN_CONTROL_TOKEN,HUNIN_RECORDS".into(),
                    format!("--allow-read={scratch},{read}"),
                    format!("--allow-write={scratch}"),
                ]);
            } else if runtime == Runtime::Node {
                configure_node(args, workload);
            }
            args.push(as_string(&driver)?);
        }
        Runtime::Python | Runtime::Pypy => {
            bundles::install(area, bundles::PYTHON)?;
            let driver = bundles::install(
                area,
                ("driver.py", include_str!("../../sdk/python/driver.py")),
            )?;
            args.extend(["-B".into(), as_string(&driver)?]);
        }
        Runtime::Ruby | Runtime::Php => {
            let (helper, driver) = if runtime == Runtime::Ruby {
                (
                    bundles::RUBY,
                    ("driver.rb", include_str!("../../sdk/ruby/driver.rb")),
                )
            } else {
                (
                    bundles::PHP,
                    ("driver.php", include_str!("../../sdk/php/driver.php")),
                )
            };
            bundles::install(area, helper)?;
            let path = bundles::install(area, driver)?;
            args.extend([script_path(&path)?, script_path(workload)?]);
        }
        Runtime::Java => {
            let parent = workload
                .parent()
                .ok_or_else(|| Error("missing class directory".into()))?;
            let class = workload
                .file_stem()
                .and_then(|p| p.to_str())
                .ok_or_else(|| Error("invalid class".into()))?;
            args.extend(["-cp".into(), as_string(parent)?, class.into()]);
        }
        Runtime::Dotnet => args.push(as_string(workload)?),
        Runtime::Executable => launch.program = workload.to_owned(),
    }
    if matches!(
        runtime,
        Runtime::Node | Runtime::Bun | Runtime::Deno | Runtime::Python | Runtime::Pypy
    ) {
        args.extend([as_string(workload)?, as_string(&report)?]);
    }
    Ok(Probe {
        observation: Observation::Metrics,
        launch,
        report,
        runtime,
    })
}

pub fn prepare_profile(
    runtime: Runtime,
    executable: &Path,
    workload: &Path,
    area: &Path,
) -> Result<crate::PreparedRuntime> {
    let kind = match runtime {
        Runtime::Python => RuntimeKind::CPython,
        Runtime::Pypy => RuntimeKind::PyPy,
        Runtime::Ruby => RuntimeKind::CRuby,
        Runtime::Node => RuntimeKind::Node,
        _ => return Err(Error("unsupported SDK profile".into())),
    };
    if kind != RuntimeKind::Node {
        return exact::prepare(kind, executable, workload, area, None);
    }
    bundles::install(area, bundles::JAVASCRIPT)?;
    let entry = bundles::install(
        area,
        (
            "profile.cjs",
            include_str!("../../sdk/javascript/profile.cjs"),
        ),
    )?;
    let mut prepared = crate::prepare(kind, executable, &entry, area)?;
    configure_node(&mut prepared.launch.args, workload);
    prepared.launch.environment.extend([
        ("HUNIN_PROBE_PATH".into(), as_string(workload)?),
        ("HUNIN_SDK_V1".into(), "1".into()),
        ("HUNIN_FINALIZE_GATE".into(), "1".into()),
    ]);
    Ok(prepared)
}

/// the launch owns this value even when empty. a schema name cannot contain
/// a newline. each line starts with the cardinality marker, then the exact name.
pub fn configure_custom(launch: &mut PreparedLaunch, schemas: &hunin_core::records::CustomSchemas) {
    let declarations = schemas
        .iter()
        .map(|(name, schema)| format!("{}{name}", if schema.many() { '+' } else { '1' }))
        .collect::<Vec<_>>();
    launch
        .environment
        .insert("HUNIN_RECORDS".into(), declarations.join("\n"));
}
