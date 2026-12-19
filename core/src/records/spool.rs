//! private, replayable staging for validated rows. only a sealed file may outlive the owner.
use super::{MAX_RECORD_BYTES, Record};
use sha2::{Digest, Sha256};
mod seal;
pub use seal::Seal;
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
};

#[derive(Debug)]
struct SpaceCheck {
    area: PathBuf,
    check: fn(&Path) -> io::Result<()>,
    remaining: usize,
}
const CHECK_INTERVAL: usize = 64 << 20;

#[derive(Debug)]
pub struct Spool {
    out: BufWriter<File>,
    path: Option<tempfile::TempPath>,
    digest: Sha256,
    count: usize,
    buffer: Vec<u8>,
    space: Option<SpaceCheck>,
}

impl Spool {
    pub fn new(area: &Path) -> io::Result<Self> {
        let (file, path) = tempfile::NamedTempFile::new_in(area)?.into_parts();
        Ok(Self {
            out: BufWriter::with_capacity(128 * 1024, file),
            path: Some(path),
            digest: Sha256::new(),
            count: 0,
            buffer: Vec::new(),
            space: None,
        })
    }
    pub fn checked(area: &Path, check: fn(&Path) -> io::Result<()>) -> io::Result<Self> {
        check(area)?;
        let mut spool = Self::new(area)?;
        spool.space = Some(SpaceCheck {
            area: area.to_owned(),
            check,
            remaining: CHECK_INTERVAL,
        });
        Ok(spool)
    }
    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn push(&mut self, record: &Record) -> io::Result<()> {
        if self.path.is_none() {
            return Err(io::Error::other("sealed recording"));
        }
        self.buffer.clear();
        crate::project::write_bounded(record, &mut self.buffer).map_err(io::Error::other)?;
        if self.buffer.len() > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "staged record exceeds 1 MiB",
            ));
        }
        if let Some(space) = &mut self.space {
            let bytes = self.buffer.len() + 4;
            if bytes >= space.remaining {
                (space.check)(&space.area)?;
                space.remaining = CHECK_INTERVAL;
            }
            space.remaining -= bytes;
        }
        self.out
            .write_all(&(self.buffer.len() as u32).to_le_bytes())?;
        self.out.write_all(&self.buffer)?;
        self.digest.update((self.buffer.len() as u32).to_le_bytes());
        self.digest.update(&self.buffer);
        self.count += 1;
        Ok(())
    }
    pub fn visit(&mut self, mut f: impl FnMut(Record) -> io::Result<()>) -> io::Result<()> {
        self.try_visit(|r, _| f(r))
    }
    pub fn try_visit<E: From<io::Error>>(
        &mut self,
        mut f: impl FnMut(Record, usize) -> Result<(), E>,
    ) -> Result<(), E> {
        self.out.flush()?;
        let file = self.out.get_mut();
        file.rewind()?;
        let mut reader = BufReader::with_capacity(128 * 1024, &mut *file);
        let result = (|| {
            for _ in 0..self.count {
                let mut header = [0; 4];
                reader.read_exact(&mut header)?;
                let size = u32::from_le_bytes(header) as usize;
                if size > MAX_RECORD_BYTES {
                    return Err(
                        io::Error::new(io::ErrorKind::InvalidData, "bad staged length").into(),
                    );
                }
                self.buffer.resize(size, 0);
                reader.read_exact(&mut self.buffer)?;
                let record = serde_json::from_slice(&self.buffer).map_err(io::Error::from)?;
                f(record, size)?;
            }
            Ok(())
        })();
        file.seek(io::SeekFrom::End(0))?;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exercise(n: usize) {
        let tmp = tempfile::tempdir().unwrap();
        let mut spool = Spool::new(tmp.path()).unwrap();
        let mut row = Record {
            id: String::new(),
            schema: "events".into(),
            schema_version: 1,
            subject: "sample".into(),
            time: None,
            function: None,
            location: None,
            operation: None,
            payload: json!({"weight":1}),
        };
        for i in 0..n {
            row.id = i.to_string();
            spool.push(&row).unwrap();
        }
        assert_eq!(spool.len(), n);
        let mut count = 0;
        spool
            .visit(|r| {
                assert_eq!(r.id, count.to_string());
                count += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(count, n);
        assert!(spool.buffer.capacity() <= 1024);
        assert!(spool.out.capacity() <= 128 * 1024);
        spool.out.get_mut().set_len(2).unwrap();
        assert_eq!(
            spool.visit(|_| Ok(())).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn reserve_failure_precedes_the_next_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = Spool::checked(dir.path(), |area| {
            if area.join("full").exists() {
                return Err(io::ErrorKind::StorageFull.into());
            }
            Ok(())
        })
        .unwrap();
        let row = Record {
            id: "a".into(),
            schema: "events".into(),
            schema_version: 1,
            subject: "sample".into(),
            time: None,
            function: None,
            location: None,
            operation: None,
            payload: json!({"weight":1}),
        };
        spool.push(&row).unwrap();
        spool.space.as_mut().unwrap().remaining = 1;
        File::create(dir.path().join("full")).unwrap();
        assert_eq!(
            spool.push(&row).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(spool.len(), 1);
        spool
            .visit(|r| {
                assert_eq!(r.id, row.id);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn truncation_is_not_a_valid_end() {
        exercise(512);
    }

    #[test]
    #[ignore = "writes one million staged rows"]
    fn scale_million() {
        exercise(1_000_000);
    }
    #[test]
    #[ignore = "writes ten million staged rows"]
    fn scale_ten_million() {
        exercise(10_000_000);
    }
}
