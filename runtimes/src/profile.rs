//! split exported json arrays on disk before resolving cross-table references.
//! table order is arbitrary. each reader holds only one encoded row at a time.
use crate::{Error, Extraction, Limits, Result};
use serde::{
    Serialize,
    de::{DeserializeOwned, DeserializeSeed, Error as _, Visitor},
};
use serde_json::{Map, Value, value::RawValue};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::Path,
};

fn error(e: impl fmt::Display) -> Error {
    Error(e.to_string())
}

pub(crate) struct Document<'a> {
    pub fields: Map<String, Value>,
    arrays: BTreeMap<String, Rows>,
    pub area: Option<&'a Path>,
}

impl<'a> Document<'a> {
    pub fn bytes(bytes: &[u8], limits: Limits) -> Result<Self> {
        Ok(Self {
            fields: crate::input(bytes, limits)?,
            arrays: BTreeMap::new(),
            area: None,
        })
    }
    pub fn rows(&mut self, key: &str) -> Result<Rows> {
        if let Some(rows) = self.arrays.remove(key) {
            return Ok(rows);
        }
        Ok(Rows::Memory(crate::take_array(&mut self.fields, key)?))
    }
    pub fn has(&self, key: &str) -> bool {
        self.fields.contains_key(key) || self.arrays.contains_key(key)
    }
    pub fn stream(&self, out: &mut Extraction) -> Result<()> {
        if let Some(area) = self.area {
            out.enable_spill(area)?;
        }
        Ok(())
    }
    pub fn file(file: impl Read, area: &'a Path, keys: &[&str]) -> Result<Self> {
        let left = Cell::new(MAX_FIELD);
        let reader = Bounded(BufReader::with_capacity(128 * 1024, file), &left);
        let mut d = serde_json::Deserializer::from_reader(reader);
        let mut document = Self {
            fields: Map::new(),
            arrays: BTreeMap::new(),
            area: Some(area),
        };
        serde::Deserializer::deserialize_map(
            &mut d,
            Split {
                keys,
                document: &mut document,
                left: &left,
                area,
            },
        )
        .map_err(error)?;
        d.end().map_err(error)?;
        Ok(document)
    }
}

// staging can expand far beyond a compressed export before a single record
// reaches the output spool. check each scratch writer as it grows.
#[derive(Default)]
pub(crate) struct Reserve(Cell<usize>);
impl Reserve {
    pub fn charge(&self, area: &Path, size: usize) -> Result<()> {
        if self.0.get() < size {
            hunin_platforms::capacity::check_space(area).map_err(error)?;
            self.0.set(64 << 20);
        }
        self.0.set(self.0.get().saturating_sub(size));
        Ok(())
    }
}

// reject oversized atomic values before raw json buffers can grow without limit.
pub(crate) const MAX_FIELD: usize = 4 * 1024 * 1024;
pub(crate) struct Bounded<'a, R>(pub(crate) BufReader<R>, pub(crate) &'a Cell<usize>);
impl<R: Read> Read for Bounded<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.1.get().min(b.len());
        if n == 0 {
            return Err(io::Error::other("profile field exceeds byte budget"));
        }
        let used = self.0.read(&mut b[..n])?;
        self.1.set(self.1.get() - used);
        Ok(used)
    }
}

struct Split<'a, 'b> {
    keys: &'b [&'b str],
    document: &'b mut Document<'a>,
    left: &'b Cell<usize>,
    area: &'a Path,
}
impl<'de> Visitor<'de> for Split<'_, '_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("profile object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<(), A::Error> {
        let mut budget = MAX_FIELD;
        while let Some(k) = map.next_key::<String>()? {
            if self.document.has(&k) {
                return Err(A::Error::custom("duplicate profile field"));
            }
            budget = budget
                .checked_sub(k.len() + 32)
                .ok_or_else(|| A::Error::custom("profile header too large"))?;
            if self.keys.contains(&k.as_str()) {
                let rows = map.next_value_seed(Table(self.area, self.left))?;
                self.document.arrays.insert(k, rows);
            } else {
                let raw = map.next_value::<Box<RawValue>>()?;
                budget = budget
                    .checked_sub(raw.get().len())
                    .ok_or_else(|| A::Error::custom("profile header too large"))?;
                self.document.fields.insert(
                    k,
                    serde_json::from_str(raw.get()).map_err(A::Error::custom)?,
                );
            }
            self.left.set(MAX_FIELD);
        }
        Ok(())
    }
}
struct Table<'a>(&'a Path, &'a Cell<usize>);
impl<'de> DeserializeSeed<'de> for Table<'_> {
    type Value = Rows;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<Rows, D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Table<'_> {
    type Value = Rows;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("profile array")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Rows, A::Error> {
        let mut file = BufWriter::new(tempfile::tempfile_in(self.0).map_err(A::Error::custom)?);
        let reserve = Reserve::default();
        let mut count = 0;
        while let Some(item) = seq.next_element::<Box<RawValue>>()? {
            let bytes = item.get().as_bytes();
            reserve
                .charge(self.0, bytes.len() + 4)
                .map_err(A::Error::custom)?;
            file.write_all(&(bytes.len() as u32).to_le_bytes())
                .and_then(|()| file.write_all(bytes))
                .map_err(A::Error::custom)?;
            count += 1;
            self.1.set(MAX_FIELD);
        }
        Ok(Rows::Disk(
            file.into_inner().map_err(A::Error::custom)?,
            count,
        ))
    }
}

pub(crate) enum Rows {
    Memory(Vec<Value>),
    Disk(File, usize),
}
impl Rows {
    pub fn len(&self) -> usize {
        match self {
            Self::Memory(v) => v.len(),
            Self::Disk(_, n) => *n,
        }
    }
    pub fn iter(&mut self) -> Result<Box<dyn Iterator<Item = Result<Value>> + '_>> {
        match self {
            Self::Memory(rows) => Ok(Box::new(rows.iter().cloned().map(Ok))),
            Self::Disk(file, count) => {
                file.rewind().map_err(error)?;
                let mut file = BufReader::new(file);
                let mut bytes = Vec::new();
                Ok(Box::new((0..*count).map(move |_| {
                    let mut len = [0; 4];
                    file.read_exact(&mut len).map_err(error)?;
                    let size = u32::from_le_bytes(len) as usize;
                    if size > MAX_FIELD {
                        return Err(Error("invalid profile row length".into()));
                    }
                    bytes.resize(size, 0);
                    file.read_exact(&mut bytes).map_err(error)?;
                    serde_json::from_slice(&bytes).map_err(error)
                })))
            }
        }
    }
}

// keys preserve the full unsigned range through a bijective cast. the
// scratch index can always be rebuilt from the original export.
pub(crate) struct Index<T> {
    db: rusqlite::Connection,
    file: Option<tempfile::NamedTempFile>,
    reserve: Reserve,
    _type: std::marker::PhantomData<T>,
}
impl<T: Serialize + DeserializeOwned> Index<T> {
    pub fn new(area: Option<&Path>) -> Result<Self> {
        let file = area
            .map(tempfile::NamedTempFile::new_in)
            .transpose()
            .map_err(error)?;
        let db = match &file {
            Some(f) => rusqlite::Connection::open(f.path()),
            None => rusqlite::Connection::open_in_memory(),
        }
        .map_err(error)?;
        db.execute_batch("pragma journal_mode=off;pragma temp_store=memory;pragma cache_size=-4096;create table entries(id integer primary key, value blob not null);begin").map_err(error)?;
        Ok(Self {
            db,
            file,
            reserve: Reserve::default(),
            _type: std::marker::PhantomData,
        })
    }
    pub fn get(&self, key: u64) -> Result<Option<T>> {
        use rusqlite::OptionalExtension;
        let bytes: Option<Vec<u8>> = self
            .db
            .prepare_cached("select value from entries where id=?")
            .map_err(error)?
            .query_row([key as i64], |row| row.get(0))
            .optional()
            .map_err(error)?;
        bytes
            .map(|v| serde_json::from_slice(&v))
            .transpose()
            .map_err(error)
    }
    pub fn insert(&self, key: u64, value: T) -> Result<bool> {
        let bytes = serde_json::to_vec(&value).map_err(error)?;
        if let Some(file) = &self.file {
            self.reserve.charge(
                file.path()
                    .parent()
                    .ok_or_else(|| Error("missing scratch area".into()))?,
                bytes.len() + 32,
            )?;
        }
        self.db
            .prepare_cached("insert or ignore into entries values(?,?)")
            .map_err(error)?
            .execute((key as i64, bytes))
            .map(|n| n == 1)
            .map_err(error)
    }
    pub fn keys(&self, mut visit: impl FnMut(u64) -> Result<()>) -> Result<()> {
        let mut stmt = self.db.prepare("select id from entries").map_err(error)?;
        let mut rows = stmt.query([]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            visit(row.get::<_, i64>(0).map_err(error)? as u64)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ruby, v8};

    #[test]
    fn unordered_tables_replay_with_bounded_tail() {
        replay_v8(1025);
    }

    #[test]
    #[ignore = "large profile scale suite"]
    fn large_v8_profile() {
        if let Ok(n) = std::env::var("HUNIN_V8_SCALE_ROWS") {
            let count = n.parse().expect("positive v8 sample count");
            assert!(count >= 100_001);
            replay_v8(count);
        } else {
            for count in [1_000_000, 10_000_000] {
                replay_v8(count);
            }
        }
    }

    fn replay_v8(n: usize) {
        let dir = tempfile::tempdir().unwrap();
        let mut f = BufWriter::new(tempfile::tempfile_in(dir.path()).unwrap());
        write!(f, "{{\"endTime\":{n},\"timeDeltas\":[").unwrap();
        for i in 0..n {
            f.write_all(if i == 0 { b"1" } else { b",1" }).unwrap();
        }
        f.write_all(b"],\"samples\":[").unwrap();
        for i in 0..n {
            f.write_all(if i == 0 { b"7" } else { b",7" }).unwrap();
        }
        f.write_all(br#"],"startTime":0,"nodes":[{"id":7,"callFrame":{"functionName":"hot","scriptId":"1","url":"f","lineNumber":3,"columnNumber":1}}]}"#).unwrap();
        let mut f = f.into_inner().unwrap();
        f.rewind().unwrap();
        let doc = Document::file(f, dir.path(), &["nodes", "samples", "timeDeltas"]).unwrap();
        let mut result = v8::extract_doc(doc, "v8", Limits::profile()).unwrap();
        assert!(result.records.len() <= hunin_core::records::MAX_BATCH_RECORDS);
        assert_eq!(result.record_count(), n + 2);
        result.flush_spill().unwrap();
        let mut seen = 0;
        result
            .spill
            .as_mut()
            .unwrap()
            .visit(|r| {
                if r.schema == "v8.sample" {
                    assert_eq!(r.function.as_deref(), Some("hot"));
                    assert_eq!(r.id, format!("sample:{seen}"));
                    seen += 1;
                    assert_eq!(r.time.unwrap().start, seen as i64);
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, n);
    }

    #[test]
    fn reject_duplicate_truncated_and_oversize_rows() {
        let d = tempfile::tempdir().unwrap();
        let parse = |bytes: &[u8]| {
            let mut f = tempfile::tempfile_in(d.path()).unwrap();
            f.write_all(bytes).unwrap();
            f.rewind().unwrap();
            Document::file(f, d.path(), &["events"])
        };
        assert!(parse(br#"{"events":[],"events":[]}"#).is_err());
        assert!(parse(br#"{"events":[0,{"foo":"unfinished"#).is_err());
        assert!(
            parse(format!(r#"{{"events":["{}"]}}"#, "a".repeat(MAX_FIELD)).as_bytes()).is_err()
        );
        let doc =
            parse(br#"{"runtime":"ruby","version":"4","events":[],"lost_events":1}"#).unwrap();
        assert_eq!(doc.fields["version"], "4");
        let result = ruby::extract_doc(doc, "ruby", Limits::profile()).unwrap();
        assert!(!result.capture_complete);
    }
}
