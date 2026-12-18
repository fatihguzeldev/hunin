use std::io::Read;
use std::process::ChildStderr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

pub(super) fn retain_output(bytes: &mut Vec<u8>, truncated: &mut bool, input: &[u8], limit: usize) {
    let remaining = limit.saturating_sub(bytes.len());
    bytes.extend_from_slice(&input[..input.len().min(remaining)]);
    *truncated |= input.len() > remaining;
}

type Capture = (Vec<u8>, bool);

pub(super) enum Pipe {
    Pending(Receiver<Capture>),
    Captured(Capture),
    Finished,
}

impl Pipe {
    pub(super) fn stderr(stderr: Option<ChildStderr>, limit: usize) -> Self {
        let Some(mut stderr) = stderr else {
            return Self::Captured((Vec::new(), false));
        };
        let (errors_tx, errors) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            let mut truncated = false;
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        retain_output(&mut bytes, &mut truncated, &buffer[..n], limit);
                    }
                    Err(_) => {
                        truncated = true;
                        break;
                    }
                }
            }
            let _ = errors_tx.send((bytes, truncated));
        });
        Self::Pending(errors)
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    fn collect(&mut self, timeout: Duration) {
        if let Self::Pending(receiver) = self {
            match receiver.recv_timeout(timeout) {
                Ok(capture) => *self = Self::Captured(capture),
                Err(RecvTimeoutError::Disconnected) => *self = Self::Finished,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub(super) fn diagnostic(&mut self) -> String {
        self.collect(Duration::from_millis(100));
        match self {
            Self::Captured((bytes, _)) => String::from_utf8_lossy(bytes).into_owned(),
            _ => String::new(),
        }
    }

    pub(super) fn take(&mut self, timeout: Duration) -> Option<Capture> {
        self.collect(timeout);
        if let Self::Captured(capture) = self {
            let output = std::mem::take(capture);
            *self = Self::Finished;
            Some(output)
        } else {
            None
        }
    }
}
