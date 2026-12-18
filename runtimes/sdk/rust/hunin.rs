//! single-owner recorder. static names keep per-event allocations out of the workload.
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
    value: Metric,
}
enum Metric {
    Count(i64),
    Time(u128),
    Number(f64),
}
#[allow(dead_code)]
pub enum Value {
    Null,
    Bool(bool),
    Unsigned(u64),
    Signed(i64),
    Float(f64),
    Text(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}
impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::Unsigned(value)
    }
}
impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Signed(value)
    }
}
impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

#[allow(dead_code)]
pub fn object<'a>(items: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    Value::Object(
        items
            .into_iter()
            .map(|(name, v)| (name.to_owned(), v))
            .collect(),
    )
}
#[allow(dead_code)]
pub fn array(items: impl IntoIterator<Item = Value>) -> Value {
    Value::Array(items.into_iter().collect())
}

fn string(out: &mut String, value: &str) -> std::fmt::Result {
    use std::fmt::Write;
    out.push('"');
    for ch in value.chars() {
        if out.len() > 65536 {
            return Err(std::fmt::Error);
        }
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            ch if ch < ' ' => write!(out, "\\u{:04x}", ch as u32)?,
            ch => out.push(ch),
        }
    }
    out.push('"');
    Ok(())
}
fn encode(out: &mut String, value: &Value, depth: u8) -> std::fmt::Result {
    use std::fmt::Write;
    if out.len() > 65536 {
        return Err(std::fmt::Error);
    }
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(v) => write!(out, "{}", v)?,
        Value::Unsigned(v) => write!(out, "{}", v)?,
        Value::Signed(v) => write!(out, "{}", v)?,
        Value::Float(v) if v.is_finite() => write!(out, "{:?}", v)?,
        Value::Text(v) => string(out, v)?,
        Value::Array(items) if depth <= 8 => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode(out, item, depth + 1)?;
            }
            out.push(']');
        }
        Value::Object(fields) if depth <= 8 && fields.len() <= 256 => {
            out.push('{');
            let mut keys = std::collections::HashSet::new();
            for (i, (key, item)) in fields.iter().enumerate() {
                if key.len() > 128 || !keys.insert(key) {
                    return Err(std::fmt::Error);
                }
                if i > 0 {
                    out.push(',');
                }
                string(out, key)?;
                out.push(':');
                encode(out, item, depth + 1)?;
            }
            out.push('}');
        }
        _ => return Err(std::fmt::Error),
    }
    Ok(())
}
struct Status {
    many: bool,
    complete: bool,
    retained: u64,
    dropped: u64,
    key: String,
}

#[allow(dead_code)]
impl Hunin {
    fn fail(&mut self) -> bool {
        self.invalid = true;
        false
    }
    pub fn record(&mut self, name: &str, payload: Value) -> bool {
        let Some(s) = self.status.get_mut(name) else {
            return self.fail();
        };
        let mut data = String::new();
        if self.invalid
            || s.complete
            || (!s.many && s.dropped > 0)
            || !matches!(payload, Value::Object(_))
            || encode(&mut data, &payload, 1).is_err()
            || data.len() > 65536
        {
            return self.fail();
        }
        let size = data.len() + s.key.len() + 4;
        if self.rows.len() == 256 || size > self.remaining {
            let Some(n) = s.dropped.checked_add(1) else {
                return self.fail();
            };
            s.dropped = n;
            return false;
        }
        self.remaining -= size;
        self.rows.push(format!("[{},{}]", s.key, data));
        s.retained += 1;
        s.complete = !s.many;
        true
    }
    pub fn complete(&mut self, name: &str) -> bool {
        let Some(s) = self.status.get_mut(name) else {
            return self.fail();
        };
        if self.invalid || !s.many || s.complete {
            return self.fail();
        }
        s.complete = true;
        true
    }
    fn custom(&self, out: &mut impl Write) -> io::Result<()> {
        if self.invalid {
            return out.write_all(b",\"custom\":null");
        }
        if self.status.is_empty() {
            return Ok(());
        }
        out.write_all(b",\"custom\":{\"rows\":[")?;
        for (i, row) in self.rows.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            out.write_all(row.as_bytes())?;
        }
        out.write_all(b"],\"status\":{")?;
        for (i, s) in self.status.values().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            write!(
                out,
                r#"{}:{{"retained":{},"dropped":{},"complete":{}}}"#,
                s.key, s.retained, s.dropped, s.complete
            )?;
        }
        out.write_all(b"}}")
    }
}

pub struct Hunin {
    status: HashMap<String, Status>,
    invalid: bool,
    rows: Vec<String>,
    remaining: usize,
    origin: Instant,
    events: Vec<Event>,
    counters: HashMap<&'static str, usize>,
    dropped: u64,
}

#[allow(dead_code)]
impl Hunin {
    fn add(&mut self, kind: &'static str, name: &'static str, unit: &'static str, value: Metric) {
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
        self.add("measure", name, unit, Metric::Number(value));
    }
    pub fn mark(&mut self, name: &'static str) {
        self.add(
            "mark",
            name,
            "ns",
            Metric::Time(self.origin.elapsed().as_nanos()),
        );
    }
    pub fn span<T>(&mut self, name: &'static str, work: impl FnOnce(&mut Self) -> T) -> T {
        let start = Instant::now();
        let result = work(self);
        self.add("span", name, "ns", Metric::Time(start.elapsed().as_nanos()));
        result
    }
    pub fn counter(&mut self, name: &'static str, delta: i64) {
        if let Some(&index) = self.counters.get(name) {
            let Metric::Count(n) = &mut self.events[index].value else {
                unreachable!()
            };
            *n = n.checked_add(delta).expect("counter overflow");
        } else {
            if self.events.len() < 1024 {
                self.counters.insert(name, self.events.len());
            }
            self.add("counter", name, "count", Metric::Count(delta));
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
    let mut status = HashMap::new();
    for line in std::env::var("HUNIN_RECORDS").unwrap_or_default().lines() {
        let mut key = String::new();
        string(&mut key, &line[1..]).expect("bounded schema name");
        status.insert(
            line[1..].to_string(),
            Status {
                many: line.starts_with('+'),
                key,
                complete: false,
                retained: 0,
                dropped: 0,
            },
        );
    }
    let mut h = Hunin {
        status,
        rows: Vec::new(),
        invalid: false,
        remaining: 960 * 1024,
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
            Metric::Count(n) => write!(writer, "{n}")?,
            Metric::Time(n) => write!(writer, "{n}")?,
            Metric::Number(n) if n.is_finite() => write!(writer, "{n:e}")?,
            _ => return Err(io::Error::other("non-finite measurement")),
        }
        write!(writer, r#","{}"]"#, event.unit)?;
    }
    writer.write_all(b"]")?;
    h.custom(&mut writer)?;
    writer.write_all(b"}")?;
    writer.flush()?;
    drop(writer);
    gate("HUNIN_WORK_COMPLETE", "HUNIN_EXIT")
}
