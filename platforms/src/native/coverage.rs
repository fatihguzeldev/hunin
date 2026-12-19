mod export;
mod reader;
mod schema;

pub use export::parse_export;

use super::Language;
use crate::{
    process::{Error, ErrorKind, Result},
    tools,
};
use hunin_core::records::{Record, Spool};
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
    hash_file(path, 1024 * 1024 * 1024)
}

fn hash_file(path: &Path, limit: u64) -> Result<String> {
    let mut input = File::open(path)?;
    let length = input.metadata()?.len();
    if !input.metadata()?.is_file() {
        return Err(Error::invalid("hash input must be a regular file"));
    }
    if length > limit {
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
        if total > limit {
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
        // callers that request an in-memory snapshot retain the small-input
        // guard. prepared captures use stage_owned_capture and stream the export.
        if !raw.is_absolute() || std::fs::symlink_metadata(raw)?.len() > 256 << 20 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "in-memory coverage requires an absolute raw file of at most 256 mib",
            ));
        }
        let mut rows = super::recording::RecordBuffer::default();
        let mut snapshot = self.export(raw, phase, temporary, None, &mut |row| rows.push(row))?;
        snapshot.records = rows.finish();
        Ok(snapshot)
    }
    pub fn stage_owned_capture(
        &self,
        raw: &Path,
        phase: &str,
        temporary: &Path,
        subject: &str,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(CoverageSnapshot, Spool)> {
        super::check_cancelled(stop)?;
        let mut rows = Spool::checked(temporary, crate::capacity::check_space)?;
        let snapshot = self.export(raw, phase, temporary, stop, &mut |mut row| {
            super::check_cancelled(stop)?;
            row.subject = subject.to_owned();
            rows.push(&row)?;
            Ok(())
        })?;
        Ok((snapshot, rows))
    }
    fn export(
        &self,
        raw: &Path,
        phase: &str,
        temporary: &Path,
        stop: Option<&std::sync::atomic::AtomicBool>,
        rows: &mut dyn FnMut(Record) -> Result<()>,
    ) -> Result<CoverageSnapshot> {
        if self.sha256 != sha256(&self.binary)? {
            return Err(Error::new(
                ErrorKind::SymbolMismatch,
                "coverage target binary changed after capture binding",
            ));
        }
        if !raw.is_absolute() || !std::fs::symlink_metadata(raw)?.is_file() {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "coverage raw input must be an absolute regular file",
            ));
        }
        let raw_sha256 = hash_file(raw, u64::MAX)?;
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
            let mut next_check = 64 << 20;
            tools::run_file(
                Command::new(&self.cov)
                    .arg("export")
                    .arg(&self.binary)
                    .arg(format!("-instr-profile={}", merged.display())),
                temporary,
                Duration::from_secs(300),
                crate::capacity::usable_bytes(temporary)?,
                |produced| {
                    super::check_cancelled(stop)?;
                    if produced >= next_check {
                        crate::capacity::check_space(temporary)?;
                        next_check = produced.saturating_add(64 << 20);
                    }
                    Ok(())
                },
                |status, out, err| {
                    let mut diagnostics = String::new();
                    err.take(64 * 1024).read_to_string(&mut diagnostics)?;
                    if !status.success() || !diagnostics.trim().is_empty() {
                        return Err(Error::new(
                            ErrorKind::CollectorFailure,
                            format!("llvm coverage export exited {status}: {diagnostics}"),
                        ));
                    }
                    if raw_sha256 != hash_file(raw, u64::MAX)? {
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
                    export::decode(
                        out,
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
                        rows,
                    )
                },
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
