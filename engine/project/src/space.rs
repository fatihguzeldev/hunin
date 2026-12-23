//! A filesystem sample is advisory. SQLite and the final publish remain the
//! authority when a different writer consumes space after admission.
use super::*;

#[cfg(unix)]
fn available(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is terminated, and the call fills stat on success.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    u64::try_from(u128::from(stat.f_bavail) * u128::from(stat.f_frsize)).ok()
}

#[cfg(windows)]
fn available(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: the path and result live across the call, unused outputs are optional.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut bytes, null_mut(), null_mut()) };
    (ok != 0).then_some(bytes)
}

pub fn require_space(dir: &Path, minimum: u64) -> Result<()> {
    if let Some(free) = available(dir) {
        ensure!(
            free >= minimum,
            "insufficient filesystem space for {minimum} bytes"
        );
    }
    Ok(())
}

impl View<'_> {
    pub fn capacity(&self) -> Result<Value> {
        let file = Path::new(self.db.path().context("database path unavailable")?);
        let dir = file.parent().context("project directory unavailable")?;
        let mut report = self.space()?;
        let file_size = |name: &str| {
            dir.join(name)
                .symlink_metadata()
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len())
        };
        let (reusable, originals, workers, controls): (i64, i64, i64, i64) = self.db.query_row(
            "SELECT freelist_count*page_size, (SELECT coalesce(sum(length(bytes)),0) FROM originals),
            (SELECT count(*) FROM owners), (SELECT count(*) FROM controls)
            FROM pragma_freelist_count, pragma_page_size", [],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        report["project_file_bytes"] = json!(file_size("project.sqlite"));
        report["dispatch_file_bytes"] = json!(file_size("dispatch.sqlite"));
        report["reusable_bytes"] = json!(reusable);
        report["original_payload_bytes"] = json!(originals);
        report["filesystem_available_bytes"] = json!(available(dir));
        report["temporary_filesystem_available_bytes"] = json!(available(&std::env::temp_dir()));
        report["outstanding_owners"] = json!(workers);
        report["pending_controls"] = json!(controls);
        // Report the last durable observations only. Never follow paths from
        // project history when opening a store on another machine.
        let (pending,unknown,retained,bytes,traces,trace_bytes):(i64,i64,i64,i64,i64,i64)=self.db.query_row(
            "WITH cleanup AS (
             SELECT json_extract(body,'$.cleanup.status') AS state, json_extract(body,'$.cleanup.late_files') AS files,
                    json_extract(body,'$.cleanup.instruments') AS trace
             FROM history WHERE (id,rev) IN (SELECT id,max(rev) FROM history WHERE rev<=? GROUP BY id))
             SELECT count(*) FILTER (WHERE state='pending'),count(*) FILTER (WHERE state='unconfirmed'),
             count(*) FILTER (WHERE state='retained'),
             coalesce((SELECT sum(json_extract(f.value,'$.size')) FROM cleanup c,json_each(c.files) f WHERE c.state='retained'),0),
             count(trace),coalesce(sum(json_extract(trace,'$.size')),0)
             FROM cleanup", [self.seq],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)))?;
        report["cleanup"] = json!({"pending":pending,"unconfirmed":unknown,"retained":retained,
            "last_reported_late_file_bytes":bytes,"instruments":traces,"last_reported_instruments_bytes":trace_bytes,
            "scope":"last recorded state, staging paths not checked"});
        report["limits"] = json!(
            "current filesystem sample only. quota counts in-use project pages. journals, external outputs and temporary staging are outside it"
        );
        Ok(report)
    }
}
