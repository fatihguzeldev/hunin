//! private, replayable staging for validated rows. only the owner holds the file.
use super::{MAX_RECORD_BYTES, Record};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::Path,
};

#[derive(Debug)]
pub struct Spool {
    out: BufWriter<File>,
    count: usize,
    buffer: Vec<u8>,
}

impl Spool {
    pub fn new(area: &Path) -> io::Result<Self> {
        Ok(Self {
            out: BufWriter::with_capacity(128 * 1024, tempfile::tempfile_in(area)?),
            count: 0,
            buffer: Vec::new(),
        })
    }
    pub fn len(&self) -> usize {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    pub fn push(&mut self, record: &Record) -> io::Result<()> {
        self.buffer.clear();
        crate::project::write_bounded(record, &mut self.buffer).map_err(io::Error::other)?;
        if self.buffer.len() > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "staged record exceeds 1 MiB",
            ));
        }
        self.out
            .write_all(&(self.buffer.len() as u32).to_le_bytes())?;
        self.out.write_all(&self.buffer)?;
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
