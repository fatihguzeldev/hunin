use super::*;

#[cfg(target_os = "macos")]
pub(crate) mod apple;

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
        #[cfg(target_os = "macos")]
        let rows = apple::rows(&before);
        #[cfg(not(target_os = "macos"))]
        let mut rows = vec![];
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
