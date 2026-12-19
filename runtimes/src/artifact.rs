use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

use crate::{Error, Result};

/// install a fixed set of helpers in owned scratch before starting a workload.
pub(crate) fn stage_helpers(directory: &Path, files: &[(&str, &str)]) -> std::io::Result<()> {
    let mut created = Vec::with_capacity(files.len());
    for (name, body) in files {
        let path = directory.join(name);
        let result = fs::File::create_new(&path).and_then(|mut file| {
            created.push(path);
            file.write_all(body.as_bytes())
        });
        if let Err(error) = result {
            for path in created {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
    }
    Ok(())
}

/// digest exactly the bytes consumed by a decoder, including trailing whitespace.
pub struct Export {
    file: fs::File,
    hash: Sha256,
    bytes: u64,
}
impl Export {
    pub fn new(file: fs::File) -> Self {
        Self {
            file,
            hash: Sha256::new(),
            bytes: 0,
        }
    }

    pub fn finish(self) -> Result<(u64, String)> {
        let length = self
            .file
            .metadata()
            .map_err(|e| Error(e.to_string()))?
            .len();
        if self.bytes != length {
            return Err(Error("export size changed or decode ended early".into()));
        }
        Ok((length, format!("{:x}", self.hash.finalize())))
    }
}
impl Read for Export {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.file.read(buf)?;
        self.hash.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
}

pub fn open_regular(path: &Path) -> Result<fs::File> {
    if !fs::symlink_metadata(path)
        .map_err(|e| Error(e.to_string()))?
        .file_type()
        .is_file()
    {
        return Err(Error(
            "runtime output must be a regular file, not a symlink".into(),
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).map_err(|e| Error(e.to_string()))?;
    if !file.metadata().map_err(|e| Error(e.to_string()))?.is_file() {
        return Err(Error("runtime output is not a regular file".into()));
    }
    Ok(file)
}

pub(crate) fn bounded_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = open_regular(path)?;
    let mut bytes = vec![];
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| Error(e.to_string()))?;
    if bytes.len() > limit {
        return Err(Error("runtime output byte budget exceeded".into()));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_file_must_fit_the_exact_input_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report");
        fs::write(&path, b"data").unwrap();
        assert_eq!(bounded_file(&path, 4).unwrap(), b"data");
        assert_eq!(bounded_file(&path, usize::MAX).unwrap(), b"data");
        assert!(bounded_file(&path, 3).is_err());
        assert!(bounded_file(dir.path(), 4).is_err());
        fs::write(&path, b"").unwrap();
        assert!(bounded_file(&path, 0).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_rejected_even_when_the_target_is_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report");
        let link = dir.path().join("link");
        fs::write(&path, b"data").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(bounded_file(&link, 4).is_err());
    }
}
