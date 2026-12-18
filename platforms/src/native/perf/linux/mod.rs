mod events;
#[cfg(test)]
mod replacement;
mod ring;

use super::bindings::{bind_sample_images, invalidate_mappings};
use super::{
    SAMPLE_TYPE, callchain_coverage, decode_lifetime, decode_sample, parse_maps, reconcile_loss,
};
use crate::native::{Image, Language, Profile, symbols};
use crate::process::{Error, ErrorKind, ProcessInstance, Result, inspect_process};
use events::Events;
use std::fs;

fn mapped_build_id(
    pid: u32,
    image: &Image,
    maps: &str,
    page_size: u64,
) -> Result<(String, u16, u64)> {
    use std::os::unix::fs::MetadataExt;
    let row = maps
        .lines()
        .find(|line| line.starts_with(&format!("{:x}-", image.load_address)))
        .ok_or_else(|| Error::invalid("mapped image missing from initial snapshot"))?;
    let fields: Vec<_> = row.split_whitespace().take(5).collect();
    let inode: u64 = fields[4]
        .parse()
        .map_err(|_| Error::invalid("invalid maps inode"))?;
    let (major, minor) = fields[3]
        .split_once(':')
        .ok_or_else(|| Error::invalid("invalid maps device"))?;
    let major =
        u64::from_str_radix(major, 16).map_err(|_| Error::invalid("invalid maps device"))?;
    let minor =
        u64::from_str_radix(minor, 16).map_err(|_| Error::invalid("invalid maps device"))?;
    let mapped = std::path::PathBuf::from(format!(
        "/proc/{pid}/map_files/{:x}-{:x}",
        image.load_address,
        image.end_address.unwrap() + 1
    ));
    for path in [
        mapped,
        std::path::PathBuf::from(format!("/proc/{pid}/exe")),
        image.path.clone(),
    ] {
        if let Ok(metadata) = fs::metadata(&path)
            && metadata.ino() == inode
            && libc::major(metadata.dev()) as u64 == major
            && libc::minor(metadata.dev()) as u64 == minor
        {
            let (id, kind) = symbols::elf_build_id(&path)?;
            let virtual_address =
                symbols::elf_virtual_address(&path, image.file_offset, Some(page_size))?;
            return Ok((id, kind, virtual_address));
        }
    }
    Err(Error::new(
        ErrorKind::SymbolMismatch,
        "cannot verify loaded mapping backing-file inode and device",
    ))
}

fn issue_once(profile: &mut Profile, issue: &str) {
    if !profile.issues.iter().any(|s| s == issue) {
        profile.issues.push(issue.into());
    }
}

pub struct PerfCollector {
    target: ProcessInstance,
    events: Events,
    profile: Profile,
    maximum_samples: usize,
    maximum_frames: usize,
    extracted_bytes: usize,
    captured_bytes: u64,
    invalid_images: std::collections::BTreeSet<usize>,
    images_valid_after: u64,
}
impl PerfCollector {
    pub fn start(
        target: &ProcessInstance,
        language: Language,
        frequency: u32,
        maximum_samples: usize,
        maximum_frames: usize,
    ) -> Result<Self> {
        Self::start_with_barrier(
            target,
            language,
            frequency,
            maximum_samples,
            maximum_frames,
            || {},
        )
    }
    fn start_with_barrier(
        target: &ProcessInstance,
        language: Language,
        frequency: u32,
        maximum_samples: usize,
        maximum_frames: usize,
        before_enable: impl FnOnce(),
    ) -> Result<Self> {
        if frequency == 0
            || frequency > 10_000
            || maximum_samples == 0
            || maximum_frames == 0
            || maximum_frames > 1024
        {
            return Err(Error::invalid("invalid perf limits"));
        }
        if !target.same_instance(&inspect_process(target.pid)?) {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "perf target changed",
            ));
        }

        let (mut events, config) = Events::open(target.pid, frequency, maximum_frames)?;
        before_enable();
        let enabled_start = crate::os::monotonic_ns()?;
        events.enable()?;
        // initial bindings are acquired only while every ring can report mapping changes.
        let image_snapshot_start = crate::os::monotonic_ns()?;
        let maps = fs::read_to_string(format!("/proc/{}/maps", target.pid))?;
        let mut images = parse_maps(&maps)?;
        let mut issues = Vec::new();
        for image in &mut images {
            match mapped_build_id(target.pid, image, &maps, config.page as u64) {
                Ok((id, _, virtual_address)) => {
                    image.identity = id;
                    image.mapped_virtual_address = Some(virtual_address);
                }
                Err(error) => issues.push(format!(
                    "image build identity unavailable for {}: {error}",
                    image.path.display()
                )),
            }
        }
        if !target.same_instance(&inspect_process(target.pid)?) {
            return Err(Error::new(
                ErrorKind::InstanceChanged,
                "perf target changed while acquiring armed image bindings",
            ));
        }
        let images_valid_after = crate::os::monotonic_ns()?;
        Ok(Self {
            target: target.clone(),
            profile: Profile {
                schema: "linux.perf.cpu-clock.callchain.v1".into(),
                producer: "perf_event_open".into(),
                language,
                images,
                samples: Vec::new(),
                aggregates: Vec::new(),
                clock: Some(crate::os::clock_identity(target)?),
                ticks_per_second: 1_000_000_000,
                period: Some(1_000_000_000 / frequency as u64),
                start: Some(enabled_start),
                end: None,
                issues,
                metadata: serde_json::json!({
                    "sample_type": SAMPLE_TYPE, "lifetime_events": [], "frequency": frequency,
                    "inherit": true, "inherit_thread": true, "exclude_kernel": true,
                    "read_format": config.read_format,
                    "loss_accounting": if config.read_format == 0 { "inline records only, final losses may be unreported" } else { "inline records and final event counters" },
                    "ring_count": config.cpus.len(), "event_count": config.event_count,
                    "ring_data_bytes_per_cpu": config.data_size, "cpus": config.cpus,
                    "callchain": "frame_pointer", "sample_max_stack": config.requested_stack,
                    "kernel_perf_event_max_stack": config.kernel_stack_limit,
                    "mapping_page_size": config.page, "pid": target.pid,
                    "armed_image_snapshot_start_ns": image_snapshot_start,
                    "images_valid_after_ns": images_valid_after,
                    "image_binding_scope": "initial snapshot acquired after all rings enabled; earlier sample addresses remain unbound; later overlapping mapping events invalidate bindings"
                }),
            },
            maximum_samples,
            maximum_frames,
            events,
            extracted_bytes: 0,
            captured_bytes: 0,
            invalid_images: std::collections::BTreeSet::new(),
            images_valid_after,
        })
    }
    pub fn drain(&mut self) -> Result<usize> {
        let before = self.profile.samples.len();

        for ring in &mut self.events.rings {
            ring.drain(&mut self.captured_bytes, |kind, data| {
                self.extracted_bytes = self.extracted_bytes
                    .checked_add(data.len() * 8 + 256)
                    .ok_or_else(|| Error::invalid("native extraction size overflow"))?;
                if self.extracted_bytes > 64 * 1024 * 1024 {
                    return Err(Error::new(
                        ErrorKind::LimitExceeded,
                        "perf extracted profile exceeds 64 mib",
                    ));
                }
                match kind {
                    9 => {
                        if self.profile.samples.len() >= self.maximum_samples {
                            return Err(Error::new(
                                ErrorKind::LimitExceeded,
                                "perf sample budget exceeded",
                            ));
                        }
                        let mut sample = decode_sample(data, self.maximum_frames)?;
                        if !bind_sample_images(
                            &mut sample,
                            self.target.pid,
                            self.images_valid_after,
                            &self.profile.images,
                            &self.invalid_images,
                        ) {
                            issue_once(&mut self.profile, "sample process differs from target; foreign addresses remain unbound");
                        } else if sample.timestamp < self.images_valid_after {
                            issue_once(&mut self.profile, "samples precede armed image snapshot; retained addresses have no image attribution");
                        }
                        self.profile.samples.push(sample);
                    }
                    1 | 2 | 3 | 4 | 7 | 10 | 13 => {
                        let event = decode_lifetime(kind, data)?;
                        if kind == 1 || kind == 10 {
                            let properties = &event["properties"];
                            invalidate_mappings(
                                &self.profile.images,
                                &mut self.profile.samples,
                                &mut self.invalid_images,
                                properties["address"].as_u64().unwrap(),
                                properties["length"].as_u64().unwrap(),
                            )?;
                            issue_once(&mut self.profile, "mapping changed; overlapping initial mappings remain unresolved because event timestamps were not requested");
                        }
                        if kind == 2 || kind == 13 {
                            self.profile.issues.push(format!("perf_lost:{}", event["properties"]["lost"]));
                        }
                        self.profile.metadata["lifetime_events"]
                            .as_array_mut()
                            .ok_or_else(|| Error::invalid("missing perf event list"))?
                            .push(event);
                    }
                    other => issue_once(&mut self.profile, &format!("unsupported perf record type:{other}")),
                }
                Ok(())
            })?;
        }
        Ok(self.profile.samples.len() - before)
    }
    pub fn stop(mut self) -> Result<Profile> {
        self.events.disable()?;
        self.drain()?;
        self.profile.end = Some(crate::os::monotonic_ns()?);
        let total = self.events.lost()?;
        let missing = reconcile_loss(&mut self.profile.metadata, total)?;
        if missing > 0 {
            self.profile.issues.push(format!("perf_lost:{missing}"));
        }
        if self.profile.metadata["lost_records"] != 0 {
            // mapping events share the ring. loss can hide executable replacements.
            for frame in self.profile.samples.iter_mut().flat_map(|s| &mut s.frames) {
                if frame.image.take().is_some() {
                    frame.resolution =
                        "perf record loss prevents verifying mapping lifetime".into();
                }
            }
        }
        self.profile.metadata["callchain_coverage"] = callchain_coverage(
            &self.profile.samples,
            self.profile.metadata["sample_max_stack"].as_u64().unwrap() as usize,
        );
        self.profile.metadata["captured_recording_bytes"] = self.captured_bytes.into();
        self.profile.metadata["kernel_ring_capacity_bytes"] = self.recording_buffer_bytes().into();

        Ok(self.profile)
    }
    pub fn recording_buffer_bytes(&self) -> u64 {
        self.events
            .rings
            .iter()
            .map(|ring| ring.length() as u64)
            .sum()
    }
    pub fn definition(
        &self,
        id: &str,
        target: hunin_core::project::TargetRef,
    ) -> hunin_core::records::SourceDefinition {
        self.profile.definition(id, target)
    }
    pub fn target(&self) -> &ProcessInstance {
        &self.target
    }
}
