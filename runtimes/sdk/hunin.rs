//! Single-owner recorder. Static names keep per-event allocations out of the workload.
use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufWriter, Write},
    time::Instant,
};

struct Event {
    kind: &'static str,
    name: &'static str,
    unit: &'static str,
    value: Value,
}
enum Value {
    Count(i64),
    Time(u128),
    Number(f64),
}
pub struct Hunin {
    origin: Instant,
    events: Vec<Event>,
    counters: HashMap<&'static str, usize>,
    dropped: u64,
}

#[allow(dead_code)]
impl Hunin {
    fn add(&mut self, kind: &'static str, name: &'static str, unit: &'static str, value: Value) {
        if self.events.len() == 1024 {
            self.dropped += 1;
            return;
        }
        self.events.push(Event {
            kind,
            name,
            unit,
            value,
        });
    }
    pub fn measure(&mut self, name: &'static str, value: f64, unit: &'static str) {
        self.add("measure", name, unit, Value::Number(value));
    }
    pub fn mark(&mut self, name: &'static str) {
        self.add(
            "mark",
            name,
            "ns",
            Value::Time(self.origin.elapsed().as_nanos()),
        );
    }
    pub fn span<T>(&mut self, name: &'static str, work: impl FnOnce(&mut Self) -> T) -> T {
        let start = Instant::now();
        let result = work(self);
        self.add("span", name, "ns", Value::Time(start.elapsed().as_nanos()));
        result
    }
    pub fn counter(&mut self, name: &'static str, delta: i64) {
        if let Some(&index) = self.counters.get(name) {
            let Value::Count(n) = &mut self.events[index].value else {
                unreachable!()
            };
            *n = n.checked_add(delta).expect("counter overflow");
        } else {
            if self.events.len() < 1024 {
                self.counters.insert(name, self.events.len());
            }
            self.add("counter", name, "count", Value::Count(delta));
        }
    }
}

fn gate(label: &str, expected: &str) -> io::Result<()> {
    println!(
        "{} {}",
        label,
        std::env::var("HUNIN_CONTROL_TOKEN").expect("launch with hunin")
    );
    io::stdout().flush()?;
    let mut command = String::new();
    io::stdin().read_line(&mut command)?;
    if command.trim() != expected {
        return Err(io::Error::other("invalid work gate"));
    }
    Ok(())
}

pub fn run(work: impl FnOnce(&mut Hunin) -> bool) -> io::Result<()> {
    let events = Vec::with_capacity(1024);
    gate("HUNIN_READY", "HUNIN_GO")?;
    let mut h = Hunin {
        events,
        counters: HashMap::new(),
        dropped: 0,
        origin: Instant::now(),
    };
    let output = work(&mut h);
    let duration = h.origin.elapsed().as_nanos();
    let file =
        File::create_new(std::env::var_os("HUNIN_SDK_REPORT").expect("missing report path"))?;
    let mut writer = BufWriter::new(file);
    write!(
        writer,
        r#"{{"version":1,"output":{output},"duration_ns":{duration},"dropped":{},"events":["#,
        h.dropped
    )?;
    for (i, event) in h.events.iter().enumerate() {
        for text in [event.name, event.unit] {
            if text.contains(['"', '\\']) || text.chars().any(char::is_control) {
                return Err(io::Error::other("invalid event label"));
            }
        }
        if i > 0 {
            writer.write_all(b",")?;
        }
        write!(writer, r#"["{}","{}", "#, event.kind, event.name)?;
        match event.value {
            Value::Count(n) => write!(writer, "{n}")?,
            Value::Time(n) => write!(writer, "{n}")?,
            Value::Number(n) if n.is_finite() => write!(writer, "{n:e}")?,
            _ => return Err(io::Error::other("non-finite measurement")),
        }
        write!(writer, r#","{}"]"#, event.unit)?;
    }
    writer.write_all(b"]}")?;
    writer.flush()?;
    drop(writer);
    gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
}
