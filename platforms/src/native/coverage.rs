mod export;
mod reader;
mod schema;

pub use export::parse_export;

use super::Language;
use crate::{
    process::{Error, ErrorKind, Result},
    tools,
};
use hunin_core::records::Record;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Debug, Clone)]
pub struct CoverageBuild {
    pub binary: PathBuf,
    pub sha256: String,
    pub language: Language,
    pub profdata: PathBuf,
    pub cov: PathBuf,
    pub profdata_version: String,
    pub cov_version: String,
}

#[derive(Debug, Clone)]
pub struct CoverageSnapshot {
    pub format_version: String,
    pub binary_sha256: String,
    pub language: Language,
    pub phase: String,
    pub producer: Value,
    records: Vec<Record>,
}

pub fn sha256(path: &Path) -> Result<String> {
    let mut input = File::open(path)?;
    let length = input.metadata()?.len();
    if !input.metadata()?.is_file() {
        return Err(Error::invalid("hash input must be a regular file"));
    }
    if length > 1024 * 1024 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "binary exceeds 1 gib hashing budget",
        ));
    }
    let mut hash = Sha256::new();
    let mut bytes = [0; 65536];
    let mut total = 0u64;
    loop {
        let count = input.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > 1024 * 1024 * 1024 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "hash input grew beyond 1 gib",
            ));
        }
        hash.update(&bytes[..count]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

impl CoverageBuild {
    pub fn bind(
        binary: &Path,
        language: Language,
        profdata: &Path,
        cov: &Path,
        temporary: &Path,
    ) -> Result<Self> {
        if !binary.is_absolute() || !profdata.is_absolute() || !cov.is_absolute() {
            return Err(Error::invalid(
                "coverage tools and binary must have absolute paths",
            ));
        }
        let profdata_version = tools::require_success(tools::run(
            Command::new(profdata).arg("--version"),
            temporary,
            Duration::from_secs(10),
            65536,
        )?)?
        .stdout;
        let cov_version = tools::require_success(tools::run(
            Command::new(cov).arg("--version"),
            temporary,
            Duration::from_secs(10),
            65536,
        )?)?
        .stdout;
        Ok(Self {
            binary: binary.into(),
            sha256: sha256(binary)?,
            language,
            profdata: profdata.into(),
            cov: cov.into(),
            profdata_version,
            cov_version,
        })
    }
    pub fn export_owned_capture(
        &self,
        raw: &Path,
        phase: &str,
        temporary: &Path,
    ) -> Result<CoverageSnapshot> {
        if self.sha256 != sha256(&self.binary)? {
            return Err(Error::new(
                ErrorKind::SymbolMismatch,
                "coverage target binary changed after capture binding",
            ));
        }
        if !raw.is_absolute() || std::fs::metadata(raw)?.len() > 256 * 1024 * 1024 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "coverage raw input must be absolute and at most 256 mib",
            ));
        }
        let raw_sha256 = sha256(raw)?;
        let id =
            hunin_core::project::Project::new_id().map_err(|e| Error::invalid(e.to_string()))?;
        let merged = temporary.join(format!("coverage-{id}.profdata"));
        let result = (|| {
            tools::require_success(tools::run(
                Command::new(&self.profdata)
                    .args(["merge", "-sparse"])
                    .arg(raw)
                    .arg("-o")
                    .arg(&merged),
                temporary,
                Duration::from_secs(30),
                1024 * 1024,
            )?)?;
            let export = tools::require_success(tools::run(
                Command::new(&self.cov)
                    .arg("export")
                    .arg(&self.binary)
                    .arg(format!("-instr-profile={}", merged.display())),
                temporary,
                Duration::from_secs(30),
                64 * 1024 * 1024,
            )?)?;
            if !export.stderr.trim().is_empty() {
                return Err(Error::new(
                    ErrorKind::CollectorFailure,
                    format!(
                        "llvm coverage export diagnostics require explicit interpretation: {}",
                        export.stderr
                    ),
                ));
            }
            if raw_sha256 != sha256(raw)? {
                return Err(Error::new(
                    ErrorKind::CollectorFailure,
                    "coverage raw capture changed during extraction",
                ));
            }
            if self.sha256 != sha256(&self.binary)? {
                return Err(Error::new(
                    ErrorKind::SymbolMismatch,
                    "coverage binary changed during extraction",
                ));
            }
            parse_export(
                &export.stdout,
                &self.sha256,
                self.language,
                phase,
                json!({
                    "profdata": self.profdata,
                    "profdata_version": self.profdata_version,
                    "llvm_cov": self.cov,
                    "llvm_cov_version": self.cov_version,
                    "raw_sha256": raw_sha256,
                    "raw_origin": "caller-owned capture from the hash-bound executable; arbitrary external raw files do not establish build provenance"
                }),
            )
        })();
        let _ = std::fs::remove_file(merged);
        result
    }
}

impl CoverageSnapshot {
    pub fn records(&self, subject: &str) -> Vec<Record> {
        self.records
            .iter()
            .map(|record| {
                let mut record = record.clone();
                record.subject = subject.into();
                record
            })
            .collect()
    }
}
