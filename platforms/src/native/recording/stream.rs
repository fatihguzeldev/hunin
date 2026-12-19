//! keep the live sampler off the disk and only resolve after final loss accounting.
use crate::{
    native::{Profile, Sample},
    process::{Error, ErrorKind, Result},
};
use hunin_core::records::Spool;
use serde_json::Value;
use std::{
    fs::File,
    io::{BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::AtomicBool,
        mpsc::{SyncSender, sync_channel},
    },
    thread::{self, JoinHandle},
};

// cap both shallow and deep stacks. raw batches contain only sampler fields,
// never expanded symbols. an oversized resolved batch stays an explicit error.
const FRAMES: usize = 8192;

type Worker = (SyncSender<Vec<Sample>>, JoinHandle<Result<File>>);

pub(in crate::native) struct Writer {
    area: PathBuf,
    writer: Option<Worker>,
    frames: usize,
    saved: usize,
    lost: usize,
    events: Option<Spool>,
}

impl Writer {
    pub(in crate::native) fn new(area: &Path) -> Self {
        Self {
            area: area.to_owned(),
            writer: None,
            frames: 0,
            saved: 0,
            lost: 0,
            events: None,
        }
    }

    pub(in crate::native) fn push(
        &mut self,
        profile: &mut Profile,
        sample: Sample,
        live: bool,
    ) -> Result<()> {
        self.frames += sample.frames.len().max(1);
        profile.samples.push(sample);
        if self.frames < FRAMES {
            return Ok(());
        }
        if self.writer.is_none() {
            let area = self.area.clone();
            let file = tempfile::tempfile_in(&area)?;
            let (send, receive) = sync_channel::<Vec<Sample>>(2);
            let handle = thread::Builder::new().spawn(move || {
                let mut output = BufWriter::with_capacity(128 * 1024, file);
                for chunk in receive {
                    crate::capacity::check_space(&area)?;
                    serde_json::to_writer(&mut output, &chunk).map_err(std::io::Error::from)?;
                    output.write_all(b"\n")?;
                }
                output.flush()?;
                Ok(output.into_inner().map_err(|e| e.into_error())?)
            })?;
            self.writer = Some((send, handle));
        }
        let sender = &self.writer.as_ref().unwrap().0;
        self.frames = 0;
        let batch = std::mem::take(&mut profile.samples);
        let n = batch.len();
        if live {
            use std::sync::mpsc::TrySendError;
            match sender.try_send(batch) {
                Ok(()) => (),
                Err(TrySendError::Full(_)) => {
                    self.lost += n;
                    return Ok(());
                }
                Err(TrySendError::Disconnected(_)) => return Err(self.failure()),
            }
        } else if sender.send(batch).is_err() {
            return Err(self.failure());
        }
        self.saved += n;
        Ok(())
    }

    fn failure(&mut self) -> Error {
        self.join()
            .err()
            .unwrap_or_else(|| Error::invalid("native staging stopped"))
    }

    fn join(&mut self) -> Result<Option<File>> {
        let Some((sender, handle)) = self.writer.take() else {
            return Ok(None);
        };
        drop(sender);
        handle
            .join()
            .map_err(|_| {
                Error::new(
                    ErrorKind::CollectorFailure,
                    "native staging worker panicked",
                )
            })?
            .map(Some)
    }

    #[cfg(any(target_os = "linux", windows, test))]
    pub(in crate::native) fn event(&mut self, value: Value) -> Result<()> {
        if self.events.is_none() {
            self.events = Some(Spool::checked(&self.area, crate::capacity::check_space)?);
        }
        let events = self.events.as_mut().unwrap();
        events.push(&super::record(
            format!("event-{}", events.len()),
            "native.event",
            "pending",
            None,
            None,
            value,
        ))?;
        Ok(())
    }

    #[cfg(windows)]
    pub(in crate::native) fn events(
        &mut self,
        mut visit: impl FnMut(usize, &Value) -> Result<()>,
    ) -> Result<()> {
        let mut index = 0;
        if let Some(events) = &mut self.events {
            events.try_visit(|row, _| {
                visit(index, &row.payload)?;
                index += 1;
                Ok::<_, Error>(())
            })?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub(in crate::native) fn directory(&self) -> &Path {
        &self.area
    }

    #[cfg(any(target_os = "macos", test))]
    pub(in crate::native) fn attempted(&self, profile: &Profile) -> usize {
        self.saved + self.lost + profile.samples.len()
    }

    pub(in crate::native) fn finish(mut self, mut profile: Profile) -> Result<Recording> {
        let file = self.join()?;
        if self.lost != 0 {
            profile.issues.push(format!(
                "native staging queue dropped {} samples",
                self.lost
            ));
            profile.metadata["dropped_samples"] = self.lost.into();
        }
        Ok(Recording {
            profile,
            file,
            saved: self.saved,
            events: self.events.take(),
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

pub struct Recording {
    pub profile: Profile,
    events: Option<Spool>,
    file: Option<File>,
    saved: usize,
}

impl Recording {
    // apply symbol updates only in bounded windows. no partially rewritten file
    // becomes visible to a reader if a temporary write fails.
    pub(in crate::native) fn transform(
        &mut self,
        area: &Path,
        mut update: impl FnMut(&mut Profile) -> Result<()>,
    ) -> Result<()> {
        let Some(file) = &mut self.file else {
            return update(&mut self.profile);
        };
        let mut output = BufWriter::with_capacity(128 * 1024, tempfile::tempfile_in(area)?);
        let tail = std::mem::take(&mut self.profile.samples);
        let rewritten = chunks(file, self.saved, |chunk| {
            crate::capacity::check_space(area)?;
            self.profile.samples = chunk;
            update(&mut self.profile)?;
            serde_json::to_writer(&mut output, &self.profile.samples)
                .map_err(std::io::Error::from)?;
            output.write_all(b"\n")?;
            Ok(())
        });
        self.profile.samples = tail;
        rewritten?;
        if !self.profile.samples.is_empty() {
            update(&mut self.profile)?;
        }
        self.file = Some(output.into_inner().map_err(|e| e.into_error())?);
        Ok(())
    }

    pub fn resolve(
        &mut self,
        area: &Path,
        stop: Option<&AtomicBool>,
        mut resolve: impl FnMut(&mut Profile) -> Result<()>,
    ) -> Result<()> {
        let multiple = self.file.is_some();
        let mut cache = super::symbols::Symbols::default();
        let mut terminal = false;
        let mut reported = false;
        self.transform(area, |chunk| {
            crate::native::check_cancelled(stop)?;
            if terminal || (multiple && cache.reuse(chunk)) {
                return Ok(());
            }
            if let Err(error) = resolve(chunk) {
                // an unmapped or oversized batch cannot invalidate later mappings.
                terminal = !matches!(
                    error.kind,
                    ErrorKind::CollectorFailure | ErrorKind::LimitExceeded
                );
                if !reported {
                    reported = true;
                    chunk.issues.push(format!("symbol resolution: {error}"));
                    chunk.metadata["symbol_resolution_incomplete"] = true.into();
                }
            } else if multiple {
                cache.remember(chunk);
            }
            if multiple && let Some(info) = chunk.metadata["symbolizer"].as_object_mut() {
                info.remove("unique_addresses");
                info.insert("scope".into(), "bounded sample batches".into());
            }
            Ok(())
        })
    }

    pub fn into_profile(mut self) -> Result<Profile> {
        if let Some(file) = &mut self.file {
            let mut samples = Vec::new();
            chunks(file, self.saved, |chunk| {
                samples.extend(chunk);
                Ok(())
            })?;
            samples.append(&mut self.profile.samples);
            self.profile.samples = samples;
        }
        if let Some(mut events) = self.events {
            let mut rows = Vec::new();
            events.visit(|row| {
                rows.push(row.payload);
                Ok(())
            })?;
            self.profile.metadata["lifetime_events"] = Value::Array(rows);
        }
        Ok(self.profile)
    }

    pub fn stage(
        &mut self,
        area: &Path,
        subject: &str,
        pid: u32,
        stop: Option<&AtomicBool>,
    ) -> Result<(Spool, bool)> {
        let mut out = Spool::checked(area, crate::capacity::check_space)?;
        let mut observed = false;
        let mut index = 0;
        let mut push = |row| {
            crate::native::check_cancelled(stop)?;
            out.push(&row)?;
            Ok(())
        };
        if let Some(events) = &mut self.events {
            events.try_visit(|mut row, _| {
                row.subject = subject.to_owned();
                push(row)
            })?;
        }
        self.profile.header(subject, &mut push)?;
        let mut write = |samples: &[Sample]| {
            observed |= samples.iter().any(|s| s.process_id == pid);
            self.profile
                .write_samples(subject, samples, index, &mut push)?;
            index += samples.len();
            Ok(())
        };
        if let Some(file) = &mut self.file {
            chunks(file, self.saved, |chunk| write(&chunk))?;
        }
        write(&self.profile.samples)?;
        Ok((out, observed))
    }
}

fn chunks(
    file: &mut File,
    expected: usize,
    mut accept: impl FnMut(Vec<Sample>) -> Result<()>,
) -> Result<()> {
    file.rewind()?;
    let input = BufReader::with_capacity(128 * 1024, file);
    let mut count = 0;
    for part in serde_json::Deserializer::from_reader(input).into_iter::<Vec<Sample>>() {
        let part = part.map_err(std::io::Error::from)?;
        count += part.len();
        accept(part)?;
    }
    if count != expected {
        return Err(Error::invalid("native staging sample count mismatch"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{Frame, Language, etw};
    use serde_json::json;

    fn sample(timestamp: u64) -> Sample {
        Sample {
            process_id: 22,
            thread_id: 1,
            timestamp,
            weight: 1,
            weight_unit: "sample".into(),
            instruction_pointer: 7,
            producer_fields: json!({"raw":timestamp}),
            cpu: None,
            frames: vec![
                Frame {
                    address: 7,
                    alternate_addresses: vec![],
                    addresses_truncated: false,
                    image: None,
                    function: None,
                    reported_function: None,
                    inline_sites: vec![],
                    source: None,
                    resolution: "unresolved".into()
                };
                64
            ],
        }
    }
    #[test]
    fn full_live_queue_reports_the_entire_dropped_window() {
        let area = tempfile::tempdir().unwrap();
        let mut profile = etw::profile::new(Path::new("fixture"), Language::Rust, vec![], 1);
        let mut writer = Writer::new(area.path());
        // no waiting receiver on a rendezvous channel guarantees a full queue.
        let (sender, _receiver) = sync_channel(0);
        let file = tempfile::tempfile_in(area.path()).unwrap();
        writer.writer = Some((sender, thread::spawn(move || Ok(file))));
        for i in 0..=FRAMES / 64 {
            writer.push(&mut profile, sample(i as u64), true).unwrap();
        }
        assert_eq!(writer.attempted(&profile), FRAMES / 64 + 1);
        let result = writer.finish(profile).unwrap();
        assert_eq!(result.profile.samples.len(), 1);
        assert_eq!(result.profile.metadata["dropped_samples"], FRAMES / 64);
        assert_eq!(result.profile.issues.len(), 1);
    }

    #[test]
    fn later_windows_resolve_after_a_miss_and_reuse_only_verified_mappings() {
        let area = tempfile::tempdir().unwrap();
        let image = crate::native::Image {
            path: "fixture".into(),
            architecture: "x64".into(),
            identity_kind: "test".into(),
            identity: "a".into(),
            load_address: 0,
            file_offset: 0,
            mapped_virtual_address: None,
            end_address: Some(8),
        };
        let mut profile = etw::profile::new(Path::new("fixture"), Language::Rust, vec![image], 1);
        let mut writer = Writer::new(area.path());
        let batch = FRAMES / 64;
        for i in 0..(2 * batch + 1) {
            let mut row = sample(i as u64);
            if i >= batch {
                for frame in &mut row.frames {
                    frame.image = Some(0);
                    frame.alternate_addresses.push(i as u64);
                }
            }
            writer.push(&mut profile, row, false).unwrap();
        }
        let mut recording = writer.finish(profile).unwrap();
        let stop = AtomicBool::new(false);
        let cancelled = recording.resolve(area.path(), Some(&stop), |_| {
            stop.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        });
        assert!(cancelled.is_err());
        assert_eq!(recording.profile.samples.len(), 1);
        assert_eq!(recording.profile.samples[0].timestamp, (2 * batch) as u64);
        let mut calls = 0;
        recording
            .resolve(area.path(), None, |p| {
                calls += 1;
                if calls == 1 {
                    return Err(Error::new(ErrorKind::CollectorFailure, "no mapped samples"));
                }
                for frame in p.samples.iter_mut().flat_map(|s| &mut s.frames) {
                    frame.function = Some("render".into());
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(
            recording.profile.metadata["symbol_resolution_incomplete"],
            true
        );
        let tail = &recording.profile.samples[0].frames[0];
        assert_eq!(tail.function.as_deref(), Some("render"));
        assert_eq!(tail.alternate_addresses, vec![(2 * batch) as u64]);
    }

    #[test]
    fn spilled_frames_keep_global_ids_and_late_resolution() {
        let area = tempfile::tempdir().unwrap();
        let mut profile = etw::profile::new(Path::new("fixture"), Language::Rust, vec![], 1);
        let mut writer = Writer::new(area.path());
        writer.event(json!({"event":"ready"})).unwrap();
        let count = FRAMES * 2 / 64 + 1;
        for i in 0..count {
            writer.push(&mut profile, sample(i as u64), false).unwrap();
        }
        assert_eq!(profile.samples.len(), 1);
        let mut recording = writer.finish(profile).unwrap();
        assert!(recording.file.is_some());
        let mut batches = 0;
        recording
            .resolve(area.path(), None, |p| {
                batches += 1;
                for s in &mut p.samples {
                    s.frames[0].function = Some("render".into());
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(batches, 3);
        let stop = AtomicBool::new(true);
        assert!(
            recording
                .stage(area.path(), "target", 22, Some(&stop))
                .is_err()
        );
        let (mut spool, observed) = recording.stage(area.path(), "target", 22, None).unwrap();
        assert!(observed);
        assert_eq!(spool.len(), 2 + 65 * count);
        let mut i = 0;
        spool
            .visit(|r| {
                assert_eq!(r.subject, "target");
                if r.schema == "native.sample" {
                    assert_eq!(r.id, format!("sample-{i}"));
                    assert_eq!(r.payload["producer_fields"]["raw"], i);
                    i += 1;
                }
                if r.schema == "native.frame" && r.payload["position"] == 0 {
                    assert_eq!(r.function.as_deref(), Some("render"));
                    assert_eq!(r.payload["sample"], format!("sample-{}", i - 1));
                }
                Ok(())
            })
            .unwrap();
        assert_eq!(i, count);
        recording.file.as_mut().unwrap().set_len(0).unwrap();
        assert!(recording.stage(area.path(), "target", 22, None).is_err());
    }
}
