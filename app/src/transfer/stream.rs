//! A bounded large-recording encoding. The header carries the counts. Each
//! original metadata document, original payload and observation is length
//! prefixed. The footer checks the byte sequence for accidental
//! damage, and the caller can independently pin the whole-file digest.
use super::*;
use hunin_project::View;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read},
};

const MAGIC: &[u8] = b"HUNIN-RECORDING-3\n";
const MAX_FILE: u64 = 2 << 30;
const MAX_ROWS: u64 = 1_000_000;
const MAX_ORIGINALS: u64 = 10_000;

// Small JSON bundles can be reformatted by a transport. Check the decoded
// content. The caller's independent file digest still pins the exact bytes.
pub(super) fn projection(record: &Value, rows: &[Value]) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(record, rows))?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn large(v: &View, subject: &str, record: &Value, originals: &[Value]) -> Result<bool> {
    ensure!(
        originals.len() as u64 <= MAX_ORIGINALS,
        "too many portable originals"
    );
    let (rows, mut bytes) = v.observation_size(subject)?;
    bytes += serde_json::to_vec(record)?.len() as u64 + serde_json::to_vec(originals)?.len() as u64;
    for meta in originals {
        let size = meta["size"].as_u64().context("missing original size")?;
        ensure!(size <= MAX_BYTES as u64, "invalid original size");
        bytes += size.div_ceil(3) * 4 + 128;
    }
    Ok(rows > 500_000 || bytes + rows + 1024 >= MAX_BYTES as u64)
}

struct Output<W> {
    dest: W,
    hash: Sha256,
    bytes: u64,
}
impl<W: Write> Output<W> {
    fn append(&mut self, data: &[u8]) -> Result<()> {
        self.bytes += data.len() as u64;
        ensure!(self.bytes <= MAX_FILE, "portable recording exceeds 2 GiB");
        self.hash.update(data);
        self.dest.write_all(data)?;
        Ok(())
    }
    fn block(&mut self, data: &[u8]) -> Result<()> {
        ensure!(data.len() <= MAX_BYTES, "portable block exceeds 64 MiB");
        self.append(&(data.len() as u64).to_le_bytes())?;
        self.append(data)
    }
}
pub(super) fn encode(v: &View, subject: &str, dest: impl Write) -> Result<(String, u64)> {
    let originals = v.originals(subject)?;
    let (rows, _) = v.observation_size(subject)?;
    ensure!(
        rows <= MAX_ROWS && originals.len() as u64 <= MAX_ORIGINALS,
        "recording count exceeds portable limit"
    );
    let record = v.get(subject)?;
    ensure!(
        record["kind"] == "recording" && !workspace::active(&record["status"]),
        "expected a closed recording"
    );
    let mut out = Output {
        dest,
        hash: Sha256::new(),
        bytes: 0,
    };
    out.append(MAGIC)?;
    out.block(&serde_json::to_vec(
        &json!({"recording":record,"revision":v.revision,"originals":originals.len(),"rows":rows}),
    )?)?;
    for meta in originals {
        let data = super::portable_bytes(v, subject, &meta)?;
        out.block(&serde_json::to_vec(&meta)?)?;
        out.block(&data)?;
    }
    v.visit_observations(subject, |row| out.block(row))?;
    let footer = out.hash.clone().finalize();
    out.append(&footer)?;
    out.dest.flush()?;
    Ok((format!("{:x}", out.hash.finalize()), out.bytes))
}

struct Input {
    file: BufReader<File>,
    hash: Sha256,
    remaining: u64,
}
impl Input {
    fn read(&mut self, size: u64) -> Result<Vec<u8>> {
        ensure!(
            size <= MAX_BYTES as u64 && size <= self.remaining,
            "invalid portable block length"
        );
        let mut buf = vec![0; size as usize];
        self.file.read_exact(&mut buf)?;
        self.hash.update(&buf);
        self.remaining -= size;
        Ok(buf)
    }
    fn block(&mut self) -> Result<Vec<u8>> {
        let mut size = [0; 8];
        size.copy_from_slice(&self.read(8)?);
        self.read(u64::from_le_bytes(size))
    }
    fn value(&mut self) -> Result<Value> {
        Ok(serde_json::from_slice(&self.block()?)?)
    }
}

pub(super) struct Package {
    pub record: Value,
    pub revision: String,
    input: Option<Input>,
    originals: std::vec::IntoIter<Value>,
    rows: std::vec::IntoIter<Value>,
    remaining_originals: u64,
    remaining_rows: u64,
    hash: String,
}
impl Package {
    pub fn open(args: &Value) -> Result<Self> {
        let file = workspace::regular_file(args)?;
        let stat = file.metadata()?;
        ensure!(
            stat.is_file() && stat.len() <= MAX_FILE,
            "expected a regular portable recording up to 2 GiB"
        );
        let mut input = Input {
            file: BufReader::new(file),
            hash: Sha256::new(),
            remaining: stat.len(),
        };
        let start = input.read(stat.len().min(MAGIC.len() as u64))?;
        if start == MAGIC {
            let mut header = input.value()?;
            let remaining_originals = header["originals"]
                .as_u64()
                .context("missing original count")?;
            let remaining_rows = header["rows"].as_u64().context("missing row count")?;
            ensure!(
                remaining_originals <= MAX_ORIGINALS && remaining_rows <= MAX_ROWS,
                "invalid portable counts"
            );
            let revision = text(&header, "revision")?.to_owned();
            return Ok(Self {
                record: header["recording"].take(),
                revision,
                input: Some(input),
                originals: vec![].into_iter(),
                rows: vec![].into_iter(),
                remaining_originals,
                remaining_rows,
                hash: String::new(),
            });
        }
        ensure!(
            stat.len() <= MAX_BYTES as u64,
            "JSON recording exceeds 64 MiB"
        );
        let mut data = start;
        data.extend_from_slice(&input.read(input.remaining)?);
        ensure!(input.file.read(&mut [0])? == 0, "input grew while reading");
        let mut package: Value = serde_json::from_slice(&data)?;
        ensure!(
            package["format"] == "hunin.recording/3",
            "unsupported recording format"
        );
        let revision = text(&package, "revision")?.to_owned();
        let originals = std::mem::take(
            package["originals"]
                .as_array_mut()
                .context("missing originals")?,
        );
        let rows = std::mem::take(package["rows"].as_array_mut().context("missing rows")?);
        ensure!(
            originals.len() as u64 <= MAX_ORIGINALS && rows.len() as u64 <= MAX_ROWS,
            "invalid portable counts"
        );
        if let Some(expected) = package.get("projection_sha256") {
            ensure!(
                expected == &projection(&package["recording"], &rows)?,
                "invalid portable projection digest"
            );
        }
        Ok(Self {
            record: package["recording"].take(),
            revision,
            input: None,
            originals: originals.into_iter(),
            rows: rows.into_iter(),
            remaining_originals: 0,
            remaining_rows: 0,
            hash: digest(&data),
        })
    }
    pub fn original(&mut self) -> Result<Option<(Value, Vec<u8>)>> {
        if let Some(input) = self.input.as_mut() {
            if self.remaining_originals == 0 {
                return Ok(None);
            }
            self.remaining_originals -= 1;
            return Ok(Some((input.value()?, input.block()?)));
        }
        self.originals
            .next()
            .map(|mut entry| {
                Ok((
                    entry["metadata"].take(),
                    STANDARD.decode(text(&entry, "base64")?)?,
                ))
            })
            .transpose()
    }
    pub fn row(&mut self) -> Result<Option<Value>> {
        if let Some(input) = self.input.as_mut() {
            if self.remaining_rows == 0 {
                return Ok(None);
            }
            self.remaining_rows -= 1;
            return Ok(Some(input.value()?));
        }
        Ok(self.rows.next())
    }
    pub fn finish(self, args: &Value) -> Result<String> {
        let hash = if let Some(mut input) = self.input {
            let expected = input.hash.clone().finalize();
            let footer = input.read(32)?;
            ensure!(
                footer[..] == expected[..]
                    && input.remaining == 0
                    && input.file.read(&mut [0])? == 0,
                "invalid portable digest or trailing data"
            );
            format!("{:x}", input.hash.finalize())
        } else {
            self.hash
        };
        if let Some(expected) = args.get("sha256") {
            ensure!(expected == &hash, "input changed since inspection");
        }
        Ok(hash)
    }
}
