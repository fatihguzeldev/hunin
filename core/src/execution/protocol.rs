use std::collections::BTreeMap;
use std::io::{self, Read};
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use super::{ExecutionError, output::retain_output};

pub struct ControlProtocol {
    token: Option<String>,
    pub(super) reports_start: bool,
}

impl ControlProtocol {
    pub(super) fn legacy() -> Self {
        Self {
            token: None,
            reports_start: false,
        }
    }

    /// built-in helpers opt in; an unmarked launch explicitly keeps the legacy line protocol.
    pub fn prepare(environment: &mut BTreeMap<String, String>) -> Result<Self, ExecutionError> {
        for key in environment.keys() {
            if key.eq_ignore_ascii_case("HUNIN_CONTROL_TOKEN") {
                return Err(ExecutionError::Invalid(
                    "control token is owned by the launch factory",
                ));
            }
            if key.eq_ignore_ascii_case("HUNIN_CONTROL_PROTOCOL") && key != "HUNIN_CONTROL_PROTOCOL"
            {
                return Err(ExecutionError::Invalid(
                    "control protocol environment aliases are reserved",
                ));
            }
        }
        match environment
            .get("HUNIN_CONTROL_PROTOCOL")
            .map(String::as_str)
        {
            None => Ok(Self::legacy()),
            Some(mode @ ("nonce-lines-v1" | "nonce-start-lines")) => {
                let reports_start = mode == "nonce-start-lines";
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes)
                    .map_err(|error| ExecutionError::Io(io::Error::other(error.to_string())))?;
                let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                environment.insert("HUNIN_CONTROL_TOKEN".into(), token.clone());
                Ok(Self {
                    token: Some(token),
                    reports_start,
                })
            }
            Some(_) => Err(ExecutionError::Invalid(
                "unsupported prepared control protocol",
            )),
        }
    }

    fn marker(&self, name: &str) -> Vec<u8> {
        match &self.token {
            Some(token) => format!("{name} {token}").into_bytes(),
            None => name.as_bytes().to_vec(),
        }
    }
}

pub(super) fn read_stdout(
    stdout: impl Read,
    limit: usize,
    protocol: ControlProtocol,
    ready: SyncSender<Result<Instant, String>>,
    completion: SyncSender<Result<Instant, String>>,
    output: SyncSender<(Vec<u8>, bool)>,
) {
    if protocol.token.is_some() {
        nonce_stdout(stdout, limit, protocol, ready, completion, output);
    } else {
        legacy_stdout(stdout, limit, ready, completion, output);
    }
}

fn nonce_stdout(
    mut stdout: impl Read,
    limit: usize,
    protocol: ControlProtocol,
    ready: SyncSender<Result<Instant, String>>,
    completion: SyncSender<Result<Instant, String>>,
    output: SyncSender<(Vec<u8>, bool)>,
) {
    let terminated = |marker: Vec<u8>| {
        let mut lf = marker.clone();
        lf.push(b'\n');
        let mut crlf = marker;
        crlf.extend_from_slice(b"\r\n");
        [lf, crlf]
    };
    let mut start_markers = protocol
        .reports_start
        .then(|| terminated(protocol.marker("HUNIN_STARTED")));
    let ready_markers = terminated(protocol.marker("HUNIN_READY"));
    let completion_markers = terminated(protocol.marker("HUNIN_WORK_COMPLETE"));
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut pending = Vec::new();
    let mut acknowledged = false;
    let mut completed = false;
    let mut buffer = [0; 8192];
    let failure = loop {
        match stdout.read(&mut buffer) {
            Ok(0) => break "stdout closed".to_owned(),
            Ok(count) => {
                let mut offset = 0;
                while offset < count {
                    if completed {
                        retain_output(&mut bytes, &mut truncated, &buffer[offset..count], limit);
                        break;
                    }
                    let markers = if let Some(markers) = &start_markers {
                        markers
                    } else if acknowledged {
                        &completion_markers
                    } else {
                        &ready_markers
                    };
                    if pending.is_empty() {
                        let ordinary = buffer[offset..count]
                            .iter()
                            .position(|byte| *byte == markers[0][0])
                            .unwrap_or(count - offset);
                        if ordinary != 0 {
                            retain_output(
                                &mut bytes,
                                &mut truncated,
                                &buffer[offset..offset + ordinary],
                                limit,
                            );
                            offset += ordinary;
                            continue;
                        }
                    }
                    pending.push(buffer[offset]);
                    offset += 1;
                    // only a marker prefix stays pending; ordinary output needs no newline.
                    while !markers.iter().any(|marker| marker.starts_with(&pending)) {
                        retain_output(&mut bytes, &mut truncated, &pending[..1], limit);
                        pending.remove(0);
                    }
                    if markers.iter().any(|marker| marker == &pending) {
                        pending.clear();
                        if start_markers.take().is_some() {
                            let _ = ready.send(Ok(Instant::now()));
                        } else if acknowledged {
                            let _ = completion.send(Ok(Instant::now()));
                            completed = true;
                        } else {
                            let _ = ready.send(Ok(Instant::now()));
                            acknowledged = true;
                        }
                    }
                }
            }
            Err(error) => {
                truncated = true;
                break error.to_string();
            }
        }
    };
    retain_output(&mut bytes, &mut truncated, &pending, limit);
    if !acknowledged {
        let diagnostic = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
        let phase = if start_markers.is_some() {
            "runtime startup"
        } else {
            "readiness"
        };
        let _ = ready.send(Err(format!(
            "{failure} before {phase}; startup stdout: {diagnostic}"
        )));
    } else if !completed {
        let _ = completion.send(Err(format!(
            "{failure} before work completion acknowledgment"
        )));
    }
    let _ = output.send((bytes, truncated));
}

fn legacy_stdout(
    mut stdout: impl Read,
    limit: usize,
    ready: SyncSender<Result<Instant, String>>,
    completion: SyncSender<Result<Instant, String>>,
    output: SyncSender<(Vec<u8>, bool)>,
) {
    let mut first = Vec::with_capacity(32);
    let mut byte = [0];
    let readiness = loop {
        match stdout.read(&mut byte) {
            Ok(0) => break Err("stdout closed before readiness".to_owned()),
            Ok(_) if byte[0] == b'\n' => {
                if first.last() == Some(&b'\r') {
                    first.pop();
                }
                break if first == b"HUNIN_READY" {
                    Ok(Instant::now())
                } else {
                    Err("invalid readiness line".to_owned())
                };
            }
            Ok(_) if first.len() < 1024 => first.push(byte[0]),
            Ok(_) => break Err("readiness line exceeds 1024 bytes".to_owned()),
            Err(e) => break Err(e.to_string()),
        }
    };
    let accepted = readiness.is_ok();
    let _ = ready.send(readiness);
    if !accepted {
        return;
    }
    let mut bytes = Vec::new();
    let mut truncated = false;
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    let mut long_line = false;
    let mut completed = false;
    loop {
        match stdout.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                for byte in &buffer[..n] {
                    if *byte == b'\n' {
                        if line.last() == Some(&b'\r') {
                            line.pop();
                        }
                        if !long_line && !completed && line == b"HUNIN_WORK_COMPLETE" {
                            let _ = completion.send(Ok(Instant::now()));
                            completed = true;
                        }
                        line.clear();
                        long_line = false;
                    } else if line.len() < 1024 {
                        line.push(*byte);
                    } else {
                        long_line = true;
                    }
                }
                retain_output(&mut bytes, &mut truncated, &buffer[..n], limit);
            }
            Err(_) => {
                truncated = true;
                break;
            }
        }
    }
    if !completed {
        let _ = completion.send(Err(
            "stdout closed before work completion acknowledgment".into()
        ));
    }
    let _ = output.send((bytes, truncated));
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::mpsc::sync_channel;

    fn capture(input: impl Read, limit: usize, protocol: ControlProtocol) -> (Vec<u8>, bool) {
        let (ready, readiness) = sync_channel(1);
        let (completion, completed) = sync_channel(1);
        let (output, captured) = sync_channel(1);
        read_stdout(input, limit, protocol, ready, completion, output);
        readiness.try_recv().unwrap().unwrap();
        completed.try_recv().unwrap().unwrap();
        captured.try_recv().unwrap()
    }

    #[test]
    fn nonce_markers_can_cross_any_read_boundary_after_output_fills() {
        let input = b"HHUNIN_READY t\r\nHUNIN_WORK_COMPLETE x\nHUNIN_WORK_COMPLETE t\nend";
        let expected = b"HHUNIN_WORK_COMPLETE x\nend";
        for offset in 0..=input.len() {
            for limit in [0, 1, expected.len()] {
                let protocol = ControlProtocol {
                    token: Some("t".into()),
                    reports_start: false,
                };
                let stream = input[..offset].chain(&input[offset..]);
                let (output, truncated) = capture(stream, limit, protocol);
                assert_eq!(output, &expected[..limit], "split at {offset}");
                assert_eq!(truncated, limit < expected.len());
            }
        }
    }

    #[test]
    fn startup_and_readiness_are_ordered_even_when_both_are_buffered() {
        let (ready, markers) = sync_channel(2);
        let (completion, _) = sync_channel(1);
        let (output, captured) = sync_channel(1);
        let stream = b"HUNIN_READY t\nHUNIN_STARTED x\nHUNIN_STARTED t\r\nHUNIN_READY t\n";
        read_stdout(
            &stream[..],
            1024,
            ControlProtocol {
                token: Some("t".into()),
                reports_start: true,
            },
            ready,
            completion,
            output,
        );
        let first = markers.try_recv().unwrap().unwrap();
        assert!(first <= markers.try_recv().unwrap().unwrap());
        assert_eq!(
            captured.try_recv().unwrap().0,
            b"HUNIN_READY t\nHUNIN_STARTED x\n"
        );
    }

    #[test]
    fn legacy_completion_and_ordinary_lines_remain_in_output() {
        let input = b"HUNIN_READY\r\npartial HUNIN_WORK_COMPLETE\nHUNIN_WORK_COMPLETE\r\n";
        let payload = &input[b"HUNIN_READY\r\n".len()..];
        let (output, truncated) = capture(&input[..], payload.len(), ControlProtocol::legacy());
        assert_eq!(output, payload);
        assert!(!truncated);
    }

    #[test]
    fn launch_factories_create_fresh_tokens_and_reject_reserved_environment_aliases() {
        let prepare = || {
            let mut environment =
                BTreeMap::from([("HUNIN_CONTROL_PROTOCOL".into(), "nonce-lines-v1".into())]);
            ControlProtocol::prepare(&mut environment).unwrap();
            environment.remove("HUNIN_CONTROL_TOKEN").unwrap()
        };
        let token = prepare();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(token, prepare());
        for key in [
            "HUNIN_CONTROL_TOKEN",
            "hunin_control_token",
            "Hunin_Control_Token",
            "hunin_control_protocol",
        ] {
            assert!(
                ControlProtocol::prepare(&mut BTreeMap::from([(
                    key.into(),
                    "caller value".into()
                )]))
                .is_err()
            );
        }
        assert!(
            ControlProtocol::prepare(&mut BTreeMap::from([(
                "HUNIN_CONTROL_PROTOCOL".into(),
                "unknown-version".into()
            )]))
            .is_err()
        );
        let mut legacy = BTreeMap::new();
        assert!(
            ControlProtocol::prepare(&mut legacy)
                .unwrap()
                .token
                .is_none()
        );
        assert!(!legacy.contains_key("HUNIN_CONTROL_TOKEN"));
    }
}
