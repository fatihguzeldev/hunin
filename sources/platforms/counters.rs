use super::*;

#[derive(Default)]
pub(crate) struct Counters {
    #[cfg(target_os = "linux")]
    pub events: events::Set,
}
impl Counters {
    pub fn fresh(&self) -> Self {
        #[cfg(target_os = "linux")]
        {
            let mut counters = Self::default();
            counters.events.selected.clone_from(&self.events.selected);
            counters
        }
        #[cfg(not(target_os = "linux"))]
        Self::default()
    }
    pub fn read(&mut self, instance: &Instance) -> Result<Vec<Value>> {
        let before = sample(instance.pid)?;
        instance.verify(&before.instance)?;
        let mut rows = vec![];
        #[cfg(target_os = "macos")]
        {
            for name in ["cycles", "instructions"] {
                let value = &before.native[format!("{name}_raw")];
                ensure!(
                    value.as_u64().is_some_and(|n| n > 0),
                    "rusage hardware counter unavailable or unconfirmed zero"
                );
                rows.push(json!({"kind":"metric","name":name,"value":value,"quantity":"cumulative","unit":"count","scope":"process","provider":"proc_pid_rusage.v4","multiplexing":"unknown","privilege_filter":"unknown","counter_width":"unknown"}))
            }
        }
        #[cfg(windows)]
        {
            rows.push(json!({"kind":"metric","name":"cycles","value":super::cycles(instance.pid)?,"quantity":"cumulative","unit":"count","provider":"QueryProcessCycleTime","frequency":super::frequency(),"scope":"process"}));
        }
        #[cfg(target_os = "linux")]
        self.events.read(instance.pid, &mut rows);
        instance.verify(&sample(instance.pid)?.instance)?;
        Ok(rows)
    }
}
