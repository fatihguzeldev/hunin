use crate::{
    Error, Result,
    prepared::{BuildCache, cache},
};
use hunin_core::execution::PreparedLaunch;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    process::Command,
    time::Duration,
};

pub fn prepare(
    executable: &Path,
    workload: &Path,
    area: &Path,
) -> Result<crate::prepared::PreparedRuntime> {
    prepare_with_cache(executable, workload, area, None)
}

const SDK: &str = "10.0.404";
const OUTPUT: &str = "bin/Release/net10.0";
const HELPER: [(&str, &[u8]); 3] = [
    (
        "HuninTrace.cs",
        include_bytes!("../../helpers/clr/HuninTrace.cs"),
    ),
    (
        "HuninTrace.csproj",
        include_bytes!("../../helpers/clr/HuninTrace.csproj"),
    ),
    (
        "packages.lock.json",
        include_bytes!("../../helpers/clr/packages.lock.json"),
    ),
];

fn helper_key(executable: &Path) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    hash.update(executable.as_os_str().as_encoded_bytes());
    hash.update(SDK);
    hash.update(std::env::consts::OS);
    hash.update(std::env::consts::ARCH);
    for (_, bytes) in HELPER {
        hash.update(Sha256::digest(bytes));
    }
    for flag in BUILD_FLAGS {
        hash.update(flag);
    }
    let sdk = executable.parent()?.join("sdk").join(SDK);
    for tool in [
        executable,
        &sdk.join("MSBuild.dll"),
        &sdk.join("Roslyn/bincore/csc.dll"),
    ] {
        hash.update(Sha256::digest(
            crate::artifact::bounded_file(tool, 16 * 1024 * 1024).ok()?,
        ));
    }
    Some(hash.finalize().into())
}

pub(crate) fn prepare_with_cache(
    executable: &Path,
    workload: &Path,
    area: &Path,
    cache: Option<&BuildCache>,
) -> Result<crate::prepared::PreparedRuntime> {
    if ![executable, workload, area]
        .iter()
        .all(|path| path.is_absolute())
    {
        return Err(Error("CoreCLR preparation paths must be absolute".into()));
    }
    if !fs::symlink_metadata(area)
        .map_err(|error| Error(error.to_string()))?
        .file_type()
        .is_dir()
    {
        return Err(Error("CoreCLR area must be an owned directory".into()));
    }
    let area = fs::canonicalize(area).map_err(|error| Error(error.to_string()))?;
    let executable = fs::canonicalize(executable).map_err(|error| Error(error.to_string()))?;
    let workload = fs::canonicalize(workload).map_err(|error| Error(error.to_string()))?;
    if cfg!(unix) && area.as_os_str().as_encoded_bytes().len() > 58 {
        return Err(Error("project temporary path is too long for CoreCLR diagnostic sockets; configure a shorter project data root".into()));
    }
    let bytes = fs::read(&workload).map_err(|error| Error(error.to_string()))?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err(Error("CoreCLR workload source exceeds 4 mib".into()));
    }
    let environment = environment(&executable, &area);
    let global = serde_json::json!({"sdk":{"version":SDK,"rollForward":"disable"}}).to_string();
    write(&area.join("global.json"), global.as_bytes())?;
    let output = area.join(OUTPUT);
    fs::create_dir_all(output.parent().unwrap()).map_err(|e| Error(e.to_string()))?;
    let key = cache.and_then(|_| helper_key(&executable));
    cache::helper(
        cache.filter(|_| key.is_some()),
        "clr",
        key.unwrap_or_default(),
        &output,
        || {
            for (name, bytes) in HELPER {
                write(&area.join(name), bytes)?;
            }
            build(&executable, &area, &environment, "HuninTrace.csproj")?;
            if key.is_some() && key != helper_key(&executable) {
                return Err(Error("dotnet sdk changed during helper build".into()));
            }
            Ok(())
        },
    )?;
    // keep user code, its portable pdb and all build intermediates in this run.
    let project = area.join("work");
    fs::create_dir(&project).map_err(|e| Error(e.to_string()))?;
    write(&area.join("Workload.cs"), &bytes)?;
    write(
        &project.join("Workload.csproj"),
        include_bytes!("../../helpers/clr/Workload.csproj"),
    )?;
    build(&executable, &area, &environment, "work/Workload.csproj")?;
    for name in ["Workload.dll", "Workload.pdb"] {
        fs::rename(project.join(OUTPUT).join(name), output.join(name))
            .map_err(|e| Error(e.to_string()))?;
    }
    let profile_path = area.join("runtime-profile.json");
    let report_path = area.join("runtime-report.json");
    if profile_path.exists() || report_path.exists() {
        return Err(Error("CoreCLR prepared outputs already exist".into()));
    }
    let assembly = output.join("HuninTrace.dll");
    let args = [&assembly, &workload, &profile_path, &report_path]
        .map(|path| path.to_string_lossy().into_owned())
        .to_vec();
    Ok(crate::prepared::PreparedRuntime {
        launch: PreparedLaunch {
            program: executable,
            args,
            directory: area,
            environment,
            stdout_limit: 64 * 1024,
        },
        profile_path,
        report_path,
        kind: crate::prepared::RuntimeKind::CoreCLR,
    })
}

fn environment(executable: &Path, area: &Path) -> BTreeMap<String, String> {
    let mut environment = BTreeMap::new();
    environment.insert("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into());
    for name in ["TMPDIR", "TMP", "TEMP"] {
        environment.insert(name.into(), area.to_string_lossy().into_owned());
    }
    for (name, value) in [
        ("DOTNET_ROOT", executable.parent().unwrap().to_path_buf()),
        ("DOTNET_CLI_HOME", area.join("cli-home")),
        ("NUGET_PACKAGES", area.join("nuget")),
    ] {
        environment.insert(name.into(), value.to_string_lossy().into_owned());
    }
    for (name, value) in [
        ("DOTNET_CLI_TELEMETRY_OPTOUT", "1"),
        ("DOTNET_SKIP_FIRST_TIME_EXPERIENCE", "1"),
        ("DOTNET_GENERATE_ASPNET_CERTIFICATE", "false"),
        ("DOTNET_CLI_USE_MSBUILD_SERVER", "0"),
        ("MSBUILDDISABLENODEREUSE", "1"),
    ] {
        environment.insert(name.into(), value.into());
    }
    environment
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| Error(e.to_string()))
}

const BUILD_FLAGS: [&str; 10] = [
    "--configuration",
    "Release",
    // an msvc developer shell otherwise adds its platform to the output path.
    "-p:Platform=AnyCPU",
    "--no-incremental",
    "--disable-build-servers",
    "-p:UseSharedCompilation=false",
    "-p:NuGetAudit=false",
    "-p:ImportDirectoryBuildProps=false",
    "-p:ImportDirectoryBuildTargets=false",
    "-p:ImportDirectoryPackagesProps=false",
];

fn build(
    executable: &Path,
    area: &Path,
    environment: &BTreeMap<String, String>,
    project: &str,
) -> Result<()> {
    let mut command = Command::new(executable);
    command
        .args(["build", project])
        .args(BUILD_FLAGS)
        .current_dir(area)
        .envs(environment);
    if project == "HuninTrace.csproj" {
        command.arg("-p:RestoreLockedMode=true");
    }
    let output = hunin_platforms::tools::run(&mut command, area, Duration::from_secs(120), 65536)
        .map_err(|error| Error(error.to_string()))?;
    if !output.status.success() {
        return Err(Error(format!(
            "CoreCLR {project} build failed: {} {}",
            output.stdout, output.stderr
        )));
    }
    Ok(())
}
