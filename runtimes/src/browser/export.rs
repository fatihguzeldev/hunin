use crate::{
    Error, Limits, Result,
    artifact::{Export, open_regular},
};
use serde_json::Value;
use std::{io::Read, path::Path};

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
    let mut reader = Export::new(file);
    let result = parse(&mut reader)?;
    let (bytes, digest) = reader.finish()?;
    if bytes != size || descriptor["profileSha256"] != digest {
        return Err(Error("browser export digest mismatch".into()));
    }
    Ok(result)
}
