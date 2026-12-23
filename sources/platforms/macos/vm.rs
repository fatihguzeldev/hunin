use super::*;

/// The process binding brackets all reads. VM counters and resident gauges
/// reflect adjacent kernel snapshots within the acquisition window.
pub(crate) fn rows(root: &Instance) -> Result<Vec<Value>> {
    let current = sample(root.pid)?;
    root.verify(&current.instance)?;
    let mut task: libc::proc_taskinfo = unsafe { mem::zeroed() };
    let size = mem::size_of_val(&task) as i32;
    // PROC_PIDTASKINFO writes a fixed-size proc_taskinfo, never target bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            root.pid as i32,
            libc::PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut task).cast(),
            size,
        )
    };
    ensure!(
        n == size,
        "task accounting unavailable: {}",
        io::Error::last_os_error()
    );
    let mut rows = vec![
        json!({"kind":"metric","scope":"process","name":"virtual_memory","unit":"bytes","quantity":"gauge","value":task.pti_virtual_size,"provider":"PROC_PIDTASKINFO"}),
        json!({"kind":"metric","scope":"process","name":"resident_memory","unit":"bytes","quantity":"gauge","value":task.pti_resident_size,"provider":"PROC_PIDTASKINFO"}),
        json!({"kind":"metric","scope":"process","name":"physical_footprint","unit":"bytes","quantity":"gauge","value":current.native["phys_footprint"],"provider":"proc_pid_rusage.v4"}),
        json!({"kind":"metric","scope":"process","name":"lifetime_peak_footprint","unit":"bytes","quantity":"gauge","value":current.native["lifetime_max_phys_footprint"],"provider":"proc_pid_rusage.v4","window":"process lifetime through this read"}),
    ];
    for (name, raw) in [
        ("page_faults", task.pti_faults),
        ("cow_faults", task.pti_cow_faults),
        ("pageins", task.pti_pageins),
    ] {
        rows.push(json!({"kind":"metric","scope":"process","name":name,"unit":"count","quantity":"cumulative",
            "value":raw as u32,"native_signed":raw,"provider":"PROC_PIDTASKINFO","counter_width":32,"wraps":"unknown"}));
    }
    let after = sample(root.pid)?;
    current.instance.verify(&after.instance)?;
    ensure!(
        current.instance.image_id == after.instance.image_id
            && current.instance.image == after.instance.image,
        "image changed during VM snapshot"
    );
    Ok(rows)
}
