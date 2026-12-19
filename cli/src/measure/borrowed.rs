use crate::Result;
use hunin_core::project::Project;

pub(crate) fn summary(project: &Project, run: &str) -> Result<String> {
    let observed = hunin_app::borrowed::summary(project, run)?;
    let cpu = observed.cpu_ns.map_or_else(
        || "unavailable".into(),
        |ns| format!("{:.3} ms", ns as f64 / 1_000_000.),
    );
    let mut text = format!(
        "samples          {}\ncpu time         {cpu}",
        observed.samples
    );
    if let Some(m) = observed.resident {
        let mib = |bytes: u64| bytes as f64 / 1_048_576.;
        let prefix = if m.approximate { "~" } else { "" };
        text.push_str(&format!("\nresident memory  {prefix}{:.2} → {prefix}{:.2} MiB\npeak observed    {prefix}{:.2} MiB",mib(m.first),mib(m.last),mib(m.peak)));
    } else {
        text.push_str("\nresident memory  unavailable");
    }
    Ok(text)
}
