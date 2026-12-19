use crate::{Error, Limits, Result, artifact::open_regular};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

struct Export {
    file: File,
    hash: Sha256,
    bytes: u64,
}
impl Read for Export {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.file.read(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

// hash what the parser actually consumes, including trailing whitespace.
// do not expose a staged table until the helper's export seal matches.
pub(super) fn decode<T>(
    area: &Path,
    descriptor: &Value,
    name: &str,
    limits: Limits,
    parse: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    if descriptor["profileFile"] != name || descriptor.get("profile").is_some() {
        return Err(Error("invalid browser profile binding".into()));
    }
    let file = open_regular(&area.join(name))?;
    let size = file.metadata().map_err(|e| Error(e.to_string()))?.len();
    if size > limits.max_input_bytes as u64 {
        return Err(Error("browser input byte budget exceeded".into()));
    }
    if descriptor["profileBytes"] != size {
        return Err(Error("browser export length changed".into()));
    }
    let mut reader = Export {
        file,
        hash: Sha256::new(),
        bytes: 0,
    };
    let result = parse(&mut reader)?;
    if reader.bytes != size
        || descriptor["profileSha256"] != format!("{:x}", reader.hash.finalize())
    {
        return Err(Error("browser export digest mismatch".into()));
    }
    Ok(result)
}
