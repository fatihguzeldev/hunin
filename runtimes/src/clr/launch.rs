use crate::{
    Error, Result,
    artifact::bounded_file,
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
pub(crate) const OUTPUT: &str = "bin/Release/net10.0";
const WORKLOAD: &[u8] = include_bytes!("../../helpers/clr/Workload.csproj");
const PAIR: [&str; 2] = ["Workload.dll", "Workload.pdb"];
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
    let root = executable.parent()?;
    let sdk = root.join("sdk").join(SDK);
    for tool in [
        executable,
        &sdk.join("MSBuild.dll"),
        &sdk.join("Roslyn/bincore/csc.dll"),
        &sdk.join("Roslyn/bincore/Microsoft.CodeAnalysis.dll"),
        &sdk.join("Roslyn/bincore/Microsoft.CodeAnalysis.CSharp.dll"),
    ] {
        hash.update(Sha256::digest(bounded_file(tool, 32 * 1024 * 1024).ok()?));
    }
    hash_references(
        &mut hash,
        &root.join("packs/Microsoft.NETCore.App.Ref/10.0.15/ref/net10.0"),
    )?;
    Some(hash.finalize().into())
}

fn hash_references(hash: &mut Sha256, path: &Path) -> Option<()> {
    let mut files = Vec::new();
    for entry in fs::read_dir(path).ok()? {
        let path = entry.ok()?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            if files.len() >= 512 {
                return None;
            }
            files.push(path);
        }
    }
    if files.is_empty() {
        return None;
    }
    files.sort_unstable();
    for path in files {
        hash.update(Sha256::digest(path.file_name()?.as_encoded_bytes()));
        hash.update(Sha256::digest(bounded_file(&path, 32 * 1024 * 1024).ok()?));
    }
    Some(())
}

fn workload_key(
    helper: [u8; 32],
    output: &Path,
    workload: &Path,
    digest: &str,
) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    hash.update(helper);
    hash.update(Sha256::digest(WORKLOAD));
    hash_references(&mut hash, output)?;
    hash.update(workload.as_os_str().as_encoded_bytes());
    hash.update(digest);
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
    cache::check_cancelled(cache)?;
    let bytes = bounded_file(&workload, 4 * 1024 * 1024)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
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
            build(&executable, &area, &environment, "HuninTrace.csproj", cache)?;
            if key.is_some() && key != helper_key(&executable) {
                return Err(Error("dotnet sdk changed during helper build".into()));
            }
            Ok(())
        },
    )?;
    let snapshot = area.join("Workload.cs");
    write(&snapshot, &bytes)?;
    let project = area.join("work");
    let compiled = project.join(OUTPUT);
    let pair = area.join("workload-output");
    let image = key.and_then(|helper| workload_key(helper, &output, &workload, &digest));
    let status = cache::workload(
        cache.filter(|_| image.is_some()),
        "dotnet",
        image.unwrap_or_default(),
        &pair,
        || {
            fs::create_dir(&project).map_err(|e| Error(e.to_string()))?;
            write(&project.join("Workload.csproj"), WORKLOAD)?;
            build(
                &executable,
                &area,
                &environment,
                "work/Workload.csproj",
                cache,
            )?;
            if image.is_some()
                && image
                    != helper_key(&executable)
                        .and_then(|helper| workload_key(helper, &output, &workload, &digest))
            {
                return Err(Error(
                    "CoreCLR workload dependencies changed during compilation".into(),
                ));
            }
            if bounded_file(&snapshot, 4 * 1024 * 1024)? != bytes {
                return Err(Error("CoreCLR source changed during compilation".into()));
            }
            // only publish the matching assembly and portable symbols, never obj or nuget.
            fs::create_dir(&pair).map_err(|e| Error(e.to_string()))?;
            for name in PAIR {
                fs::rename(compiled.join(name), pair.join(name))
                    .map_err(|e| Error(e.to_string()))?;
            }
            Ok(())
        },
    )?;
    for name in PAIR {
        if output.join(name).exists() {
            return Err(Error(
                "CoreCLR workload collides with a helper dependency".into(),
            ));
        }
        fs::rename(pair.join(name), output.join(name)).map_err(|e| Error(e.to_string()))?;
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
        sdk_output: false,
        artifact_lease: None,
        cache_status: Some(status),
        compiled_source_sha256: Some(digest),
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
    environment.insert("HUNIN_CONTROL_PROTOCOL".into(), "nonce-start-lines".into());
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
    cache: Option<&BuildCache>,
) -> Result<()> {
    let mut command = Command::new(executable);
    // msbuild imports arbitrary environment variables as project properties.
    // keep host discovery and package transport, isolate compiler inputs.
    command.env_clear();
    for name in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "ComSpec",
        "WINDIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .args(["build", project])
        .args(BUILD_FLAGS)
        .current_dir(area)
        .envs(environment);
    if project == "HuninTrace.csproj" {
        command.arg("-p:RestoreLockedMode=true");
    }
    let output = hunin_platforms::tools::run_cancellable(
        &mut command,
        area,
        Duration::from_secs(120),
        65536,
        cache.and_then(BuildCache::stop),
    )
    .map_err(|error| Error(error.to_string()))?;
    if !output.status.success() {
        return Err(Error(format!(
            "CoreCLR {project} build failed: {} {}",
            output.stdout, output.stderr
        )));
    }
    Ok(())
}
