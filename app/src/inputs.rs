use crate::Error;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) fn file_digest(path: &Path) -> Result<String, Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

// hash exactly the tree being copied. limit work before reading or creating
// any file from an editor-controlled tree and never follow links.
pub(crate) fn tree(
    root: &Path,
    destination: Option<&Path>,
) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let mut paths = vec![PathBuf::new()];
    let mut hash = Sha256::new();
    let mut budget = 128 * 1024 * 1024u64;
    let mut count = 0;
    while let Some(dir) = paths.pop() {
        let mut files = vec![];
        for entry in fs::read_dir(root.join(&dir))? {
            count += 1;
            if count > 4096 {
                return Err("workspace file count limit".into());
            }
            files.push(dir.join(entry?.file_name()));
        }
        files.sort();
        for rel in files {
            let path = root.join(&rel);
            let info = fs::symlink_metadata(&path)?;
            let name = rel.to_str().ok_or("workspace filenames must be UTF-8")?;
            if name.len() > 4096 || path.canonicalize()? != path {
                return Err("invalid workspace path or link".into());
            }
            hash.update((name.len() as u64).to_be_bytes());
            hash.update(name.as_bytes());
            if info.is_dir() {
                hash.update(b"d");
                if let Some(dest) = destination {
                    fs::create_dir(dest.join(&rel))?;
                }
                paths.push(rel);
            } else if info.is_file() {
                budget = budget
                    .checked_sub(info.len())
                    .ok_or("workspace byte limit")?;
                let mut input = fs::File::open(&path)?.take(info.len() + 1);
                let mut data = Vec::new();
                input.read_to_end(&mut data)?;
                if data.len() as u64 != info.len() {
                    return Err("workspace changed during review".into());
                }
                hash.update(b"f");
                hash.update(info.len().to_be_bytes());
                hash.update(&data);
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    let executable = info.permissions().mode() & 0o100 != 0;
                    hash.update([executable as u8]);
                    executable
                };
                if let Some(dest) = destination {
                    let output = dest.join(rel);
                    fs::write(&output, data)?;
                    #[cfg(unix)]
                    if executable {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(output, fs::Permissions::from_mode(0o700))?;
                    }
                }
            } else {
                return Err("workspace must contain regular files and directories only".into());
            }
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

// pin declared files, including resolved symlink destinations. directories
// identify lookup roots, not a claim to have captured every dynamic import.
pub(crate) fn context_digest(cx: &hunin_runtimes::context::Context) -> Result<String, Error> {
    let mut checked = cx.clone();
    checked.resolve_paths()?;
    if &checked != cx {
        return Err(Error::Invalid("expected resolved context paths"));
    }
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(cx)?);
    for path in [&cx.root]
        .into_iter()
        .chain(cx.directory.iter())
        .chain(&cx.sources)
        .chain(&cx.libraries)
        .chain(&cx.inputs)
        .chain(cx.modules.values())
        .chain(&cx.config)
        .chain(&cx.bootstrap)
        .chain(&cx.compiler)
        .chain(&cx.executable)
        .chain(&cx.xdebug_extension)
    {
        hash.update(serde_json::to_vec(&path.canonicalize()?)?);
        if path.is_file() {
            hash.update(file_digest(path)?);
        } else if !path.is_dir() {
            return Err(Error::Invalid("expected regular context files"));
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}
