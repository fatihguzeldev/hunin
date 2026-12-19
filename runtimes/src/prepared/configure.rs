use std::{collections::BTreeMap, fs, path::PathBuf};

use super::{PreparedRuntime, RuntimeKind};
use crate::{Error, Result};

const HTTP_OBSERVER: &str = "--http";

impl PreparedRuntime {
    pub(super) fn observes_requests(&self) -> bool {
        self.kind == RuntimeKind::Node
            && self
                .launch
                .args
                .last()
                .is_some_and(|arg| arg == HTTP_OBSERVER)
    }

    /// grants only the caller's explicit target environment and filesystem paths.
    pub fn configure(
        &mut self,
        environment: &BTreeMap<String, String>,
        read_paths: &[PathBuf],
        write_paths: &[PathBuf],
    ) -> Result<()> {
        let same_key = |left: &str, right: &str| {
            if cfg!(windows) {
                left.eq_ignore_ascii_case(right)
            } else {
                left == right
            }
        };
        for (key, value) in environment {
            if [
                "HUNIN_FINALIZE_GATE",
                "HUNIN_CONTROL_PROTOCOL",
                "HUNIN_CONTROL_TOKEN",
            ]
            .iter()
            .any(|owned| key.eq_ignore_ascii_case(owned))
            {
                return Err(Error(
                    "control environment is owned by the prepared process lifecycle".into(),
                ));
            }
            if self
                .launch
                .environment
                .iter()
                .any(|(owned, current)| same_key(owned, key) && current != value)
            {
                return Err(Error(format!(
                    "prepared environment {key} is owned by its collector"
                )));
            }
        }
        if environment.iter().any(|(key, value)| {
            key.is_empty()
                || key.contains(['=', '\0'])
                || (self.kind == RuntimeKind::Deno && key.contains(','))
                || value.contains('\0')
        }) {
            return Err(Error("invalid prepared environment key/value".into()));
        }
        let mut reads = vec![];
        let mut writes = vec![];
        for (paths, grants) in [(read_paths, &mut reads), (write_paths, &mut writes)] {
            for path in paths {
                if !path.is_absolute() {
                    return Err(Error("prepared filesystem grants must be absolute".into()));
                }
                if self.kind == RuntimeKind::Deno {
                    let lexical = path
                        .to_str()
                        .ok_or_else(|| Error("prepared permission path is not UTF-8".into()))?;
                    if lexical.contains(',') {
                        return Err(Error("Deno permission paths containing commas need a separately encoded grant".into()));
                    }
                    grants.push(lexical.to_string());
                }
                let path = fs::canonicalize(path).map_err(|e| Error(e.to_string()))?;
                let text = path
                    .to_str()
                    .ok_or_else(|| Error("prepared permission path is not UTF-8".into()))?;
                if self.kind == RuntimeKind::Deno && text.contains(',') {
                    return Err(Error(
                        "Deno permission paths containing commas need a separately encoded grant"
                            .into(),
                    ));
                }
                grants.push(text.to_string());
            }
        }
        if self.kind == RuntimeKind::Deno {
            let mut args = self.launch.args.clone();
            for (prefix, additional) in [
                (
                    "--allow-env=",
                    environment.keys().cloned().collect::<Vec<_>>(),
                ),
                ("--allow-read=", reads),
                ("--allow-write=", writes),
            ] {
                let arg = args
                    .iter_mut()
                    .find(|arg| arg.starts_with(prefix))
                    .ok_or_else(|| Error("missing prepared Deno permission declaration".into()))?;
                let mut all = arg[prefix.len()..]
                    .split(',')
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                all.extend(additional);
                all.sort();
                all.dedup();
                *arg = format!("{prefix}{}", all.join(","));
            }
            self.launch.args = args;
        }
        if self.kind == RuntimeKind::Node
            && !self.observes_requests()
            && environment
                .get("HUNIN_HTTP_REQUESTS")
                .is_some_and(|v| v == "1")
        {
            let area = self
                .report_path
                .parent()
                .ok_or_else(|| Error("missing report directory".into()))?;
            crate::artifact::stage_helpers(
                area,
                &[
                    (
                        "requests.cjs",
                        include_str!("../../helpers/node/requests.cjs"),
                    ),
                    (
                        "callsite.cjs",
                        include_str!("../../helpers/node/callsite.cjs"),
                    ),
                ],
            )
            .map_err(|e| Error(e.to_string()))?;
            self.launch.args.push(HTTP_OBSERVER.into());
        }
        self.launch.environment.extend(environment.clone());
        Ok(())
    }
}
