//! top-level fields can arrive in any order. retain one message at a time
//! and replay each table in wire order once its dependencies are known.
use super::wire::varint;
use crate::{Error, Limits, Result, profile::Index};
use flate2::bufread::GzDecoder;
use std::{
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::Path,
};

const FIELD: usize = hunin_core::records::MAX_RECORD_BYTES;
fn error(e: impl std::fmt::Display) -> Error {
    Error(e.to_string())
}

pub(super) struct Profile {
    pub header: Vec<u8>,
    pub names: Index<String>,
    pub count: u64,
    pub inline: Option<Vec<String>>,
    pub groups: [Group; 4],
}
pub(super) enum Group {
    Heap(Vec<Vec<u8>>),
    Disk(BufWriter<File>, usize),
}
impl Group {
    fn new(area: Option<&Path>) -> Result<Self> {
        match area {
            Some(path) => Ok(Self::Disk(
                BufWriter::new(tempfile::tempfile_in(path).map_err(error)?),
                0,
            )),
            None => Ok(Self::Heap(vec![])),
        }
    }
    fn push(&mut self, data: Vec<u8>) -> Result<()> {
        match self {
            Self::Heap(rows) => rows.push(data),
            Self::Disk(writer, count) => {
                writer
                    .write_all(&(data.len() as u32).to_le_bytes())
                    .and_then(|()| writer.write_all(&data))
                    .map_err(error)?;
                *count += 1;
            }
        }
        Ok(())
    }
    pub fn rows(self) -> Result<Box<dyn Iterator<Item = Result<Vec<u8>>>>> {
        match self {
            Self::Heap(rows) => Ok(Box::new(rows.into_iter().map(Ok))),
            Self::Disk(writer, count) => {
                let mut file = writer.into_inner().map_err(error)?;
                file.rewind().map_err(error)?;
                let mut reader = BufReader::new(file);
                Ok(Box::new((0..count).map(move |_| {
                    let mut length = [0; 4];
                    reader.read_exact(&mut length).map_err(error)?;
                    read(&mut reader, u32::from_le_bytes(length) as usize)
                })))
            }
        }
    }
}
fn read(reader: &mut impl Read, len: usize) -> Result<Vec<u8>> {
    if len > FIELD {
        return Err(Error("pprof field exceeds record limit".into()));
    }
    let mut data = vec![0; len];
    reader.read_exact(&mut data).map_err(error)?;
    Ok(data)
}
fn integer(reader: &mut impl Read, raw: &mut Vec<u8>) -> Result<u64> {
    let mut pos = raw.len();
    for _ in 0..10 {
        let mut b = [0];
        reader.read_exact(&mut b).map_err(error)?;
        raw.push(b[0]);
        if b[0] < 128 {
            return varint(raw, &mut pos);
        }
    }
    Err(Error("protobuf varint overflow".into()))
}
pub(super) fn split(input: impl BufRead, limits: Limits, area: Option<&Path>) -> Result<Profile> {
    let mut decoder = GzDecoder::new(input);
    let mut reader =
        BufReader::new((&mut decoder).take((limits.max_input_bytes as u64).saturating_add(1)));
    let mut groups = [
        Group::new(area)?,
        Group::new(area)?,
        Group::new(area)?,
        Group::new(area)?,
    ];
    let mut header = Vec::new();
    let mut bytes = 0usize;
    let mut inline = Some(Vec::new());
    let names = Index::new(area)?;
    let mut count = 0;
    let mut rows = 0usize;
    let reserve = crate::profile::Reserve::default();
    let mut raw = Vec::new();
    while !reader.fill_buf().map_err(error)?.is_empty() {
        raw.clear();
        let key = integer(&mut reader, &mut raw)?;
        let tag = key >> 3;
        if (2..=6).contains(&tag) && key & 7 != 2 {
            return Err(Error("invalid pprof field type".into()));
        }
        let size = match key & 7 {
            0 => {
                integer(&mut reader, &mut raw)?;
                0
            }
            1 => 8,
            2 => usize::try_from(integer(&mut reader, &mut raw)?).map_err(error)?,
            5 => 4,
            _ => return Err(Error("unsupported protobuf wire type".into())),
        };
        let data = read(&mut reader, size)?;
        match tag {
            2..=5 => {
                rows += 1;
                if rows >= limits.max_records {
                    return Err(Error("pprof record budget exceeded".into()));
                }
                if let Some(area) = area {
                    reserve.charge(area, data.len() + 4)?;
                }
                groups[tag as usize - 2].push(data)?;
            }
            6 => {
                if size > limits.max_string_bytes {
                    return Err(Error("pprof string budget exceeded".into()));
                }
                let name = String::from_utf8(data).map_err(error)?;
                bytes = bytes.saturating_add(size + 8);
                if bytes > FIELD / 16 {
                    inline = None;
                }
                if let Some(strings) = inline.as_mut() {
                    strings.push(name.clone());
                }
                names.insert(count, name)?;
                count += 1;
            }
            _ => {
                if header.len() + raw.len() + size > FIELD {
                    return Err(Error("pprof header exceeds record limit".into()));
                }
                header.extend_from_slice(&raw);
                header.extend_from_slice(&data);
            }
        }
    }
    if reader.into_inner().limit() == 0 {
        return Err(Error("decompressed pprof byte budget exceeded".into()));
    }
    if !decoder.into_inner().fill_buf().map_err(error)?.is_empty() {
        return Err(Error("trailing bytes after pprof gzip member".into()));
    }
    if names.get(0)?.as_deref() != Some("") {
        return Err(Error("pprof string_table[0] must be empty".into()));
    }
    Ok(Profile {
        header,
        names,
        count,
        inline,
        groups,
    })
}
