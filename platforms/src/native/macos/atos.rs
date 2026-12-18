use super::{parse_uuids, uuid_regex};
use crate::native::{Image, InlineSite, Profile, SourceLocation};
use crate::{
    process::{Error, ErrorKind, Result},
    tools,
};
use std::{path::Path, process::Command, time::Duration};

pub fn parse_atos_location(text: &str) -> Option<SourceLocation> {
    let (_, suffix) = text.trim().rsplit_once(") (")?;
    let (file, line) = suffix.strip_suffix(')')?.rsplit_once(':')?;
    let line: u32 = line.parse().ok()?;
    if line == 0 || file.is_empty() {
        return None;
    }
    Some(SourceLocation {
        file: file.into(),
        line,
        column: None,
    })
}

pub fn verify_mach_build(
    binary: &Path,
    debug: &Path,
    expected_uuid: &str,
    architecture: &str,
    temporary: &Path,
) -> Result<()> {
    if !uuid_regex().is_match(expected_uuid) {
        return Err(Error::invalid("invalid expected Mach-O uuid"));
    }
    for path in [binary, debug] {
        let result = tools::require_success(tools::run(
            Command::new("xcrun")
                .arg("dwarfdump")
                .arg("--uuid")
                .arg(path),
            temporary,
            Duration::from_secs(10),
            65_536,
        )?)?;
        if !parse_uuids(&result.stdout)?.iter().any(|(uuid, arch)| {
            uuid.eq_ignore_ascii_case(expected_uuid) && arch.eq_ignore_ascii_case(architecture)
        }) {
            return Err(Error::new(
                ErrorKind::SymbolMismatch,
                format!(
                    "binary/debug uuid or architecture mismatch: {}",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

pub fn resolve_atos(
    image: &Image,
    binary: &Path,
    debug: &Path,
    addresses: &[u64],
    temporary: &Path,
) -> Result<Vec<InlineSite>> {
    let architecture = if image
        .architecture
        .replace('-', "")
        .eq_ignore_ascii_case("ARM64")
    {
        "arm64"
    } else if image.architecture.eq_ignore_ascii_case("X86-64") {
        "x86_64"
    } else {
        image.architecture.as_str()
    };
    verify_mach_build(binary, debug, &image.identity, architecture, temporary)?;
    if addresses.is_empty() || addresses.len() > 4096 {
        return Err(Error::invalid(
            "atos address batch must have 1..4096 entries",
        ));
    }
    let mut command = Command::new("atos");
    command
        .arg("-o")
        .arg(debug)
        .arg("-arch")
        .arg(architecture)
        .arg("-l")
        .arg(format!("0x{:x}", image.load_address))
        .arg("-fullPath");
    for address in addresses {
        command.arg(format!("0x{address:x}"));
    }
    let result = tools::require_success(tools::run(
        &mut command,
        temporary,
        Duration::from_secs(15),
        4 * 1024 * 1024,
    )?)?;
    let lines: Vec<_> = result.stdout.lines().collect();
    if lines.len() != addresses.len() {
        return Err(Error::new(
            ErrorKind::UnsupportedFormat,
            "atos returned an unexpected number of address results",
        ));
    }
    let debug_lines = tools::require_success(tools::run(
        Command::new("xcrun")
            .arg("dwarfdump")
            .arg("--debug-line=0")
            .arg(debug),
        temporary,
        Duration::from_secs(10),
        4 * 1024 * 1024,
    )?)?;
    let has_lines = debug_lines.stdout.contains("Line table prologue:");
    Ok(lines
        .into_iter()
        .map(|line| InlineSite {
            function: line
                .split_once(" (in ")
                .map(|(name, _)| name.to_string())
                .filter(|name| !name.starts_with("0x") && name != "???"),
            source: if has_lines {
                parse_atos_location(line)
            } else {
                None
            },
        })
        .collect())
}

pub fn resolve_profile(
    profile: &mut Profile,
    binary: &Path,
    debug: &Path,
    uuid: &str,
    temporary: &Path,
) -> Result<()> {
    let image_index = profile
        .images
        .iter()
        .position(|image| image.identity.eq_ignore_ascii_case(uuid))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::SymbolMismatch,
                "expected executable uuid is absent from recording",
            )
        })?;
    let image = &profile.images[image_index];
    let indices: Vec<_> = profile
        .aggregates
        .iter()
        .enumerate()
        .filter(|(_, node)| node.frame.image == Some(image_index))
        .map(|(i, _)| i)
        .collect();
    for chunk in indices.chunks(4096) {
        let addresses: Vec<_> = chunk
            .iter()
            .map(|&i| profile.aggregates[i].frame.address)
            .collect();
        let resolved = resolve_atos(image, binary, debug, &addresses, temporary)?;
        for (&index, resolved) in chunk.iter().zip(resolved) {
            let frame = &mut profile.aggregates[index].frame;
            frame.source = resolved.source;
            frame.function = resolved.function;
            frame.resolution = if frame.source.is_some() {
                "matched_build_primary_address"
            } else {
                "matched_build_no_source"
            }
            .into();
        }
    }
    if indices.is_empty() {
        return Err(Error::new(
            ErrorKind::CollectorFailure,
            "recording has no frames in the expected image",
        ));
    }
    Ok(())
}
