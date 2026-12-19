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
        serde_json::to_writer(&mut self.buffer, record)?;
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
