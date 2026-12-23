use super::*;

#[cfg(target_os = "macos")]
pub(crate) mod apple;

#[cfg(target_os = "macos")]
pub(crate) use apple::events;

#[cfg(windows)]
pub(crate) fn events() -> Value {
    json!([{"name":"cycles","native":"QueryProcessCycleTime","core_type":"all","scope":"process"}])
}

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
            let raw = super::cycles(instance.pid)?;
            rows.push(json!({"kind":"metric","name":"cycles","value":raw,"raw_count":raw,
                "quantity":"cumulative","unit":"count","provider":"QueryProcessCycleTime",
                "frequency":super::frequency(),"power":super::power(),"scope":"process","core_type":"all",
                "mode":"counting","window":"process lifetime","reported_width":64,"scaled":false,
                "counter_width":"unknown","overflow":"unknown","reset_reporting":"unavailable",
                "privilege_filter":"unknown","multiplexing":"unknown","enabled_ns":null,"running_ns":null,
                "group":"fixed process accounting","sample_period":null}));
        }
        #[cfg(target_os = "linux")]
        self.events.read(instance.pid, &mut rows);
        instance.verify(&sample(instance.pid)?.instance)?;
        Ok(rows)
    }
}
