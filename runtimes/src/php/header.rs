use crate::{Error, Extraction, Result, record};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Header {
    entries: Vec<Value>,
    bytes: usize,
    version: Option<String>,
    creator: Option<String>,
    positions: Option<String>,
    events: Vec<String>,
    summary: Option<Vec<u64>>,
}

impl Header {
    pub(super) fn ended(&self) -> bool {
        self.summary.is_some()
    }

    pub(super) fn read(&mut self, key: &str, value: &str) -> Result<()> {
        self.bytes += key.len() + value.len() + 32;
        if self.bytes > hunin_core::records::MAX_RECORD_BYTES {
            return Err(Error("xdebug header exceeds record limit".into()));
        }
        match key {
            "version" => {
                if self.version.replace(value.into()).is_some() {
                    return Err(Error(
                        "multiple xdebug profile parts are unsupported".into(),
                    ));
                }
            }
            "creator" => self.creator = Some(value.into()),
            "positions" => self.positions = Some(value.into()),
            "events" => {
                if !self.events.is_empty() {
                    return Err(Error("multiple event definitions are unsupported".into()));
                }
                self.events = value.split_whitespace().map(String::from).collect();
            }
            "summary" => self.summary = Some(numbers(value).collect::<Result<_>>()?),
            _ => {}
        }
        self.entries.push(json!({"name": key, "value": value}));
        Ok(())
    }

    fn time_first(&self) -> Result<bool> {
        if self.version.as_deref() != Some("1")
            || !self
                .creator
                .as_deref()
                .is_some_and(|value| value.starts_with("xdebug 3.5.3 (PHP "))
            || self.positions.as_deref() != Some("line")
        {
            return Err(Error(
                "supported input requires xdebug 3.5.3, cachegrind version 1 and line positions"
                    .into(),
            ));
        }
        match self.events.as_slice() {
            [time, memory] if time == "Time_(10ns)" && memory == "Memory_(bytes)" => Ok(true),
            [memory, time] if time == "Time_(10ns)" && memory == "Memory_(bytes)" => Ok(false),
            _ => Err(Error(
                "unsupported xdebug event units; expected Time_(10ns) and Memory_(bytes)".into(),
            )),
        }
    }

    pub(super) fn cost(&self, line: &str, number: usize) -> Result<(u64, u64, u64)> {
        let time_first = self.time_first()?;
        let mut values = numbers(line);
        let (Some(position), Some(first), Some(second), None) =
            (values.next(), values.next(), values.next(), values.next())
        else {
            return Err(Error(format!(
                "xdebug cost at line {number} requires one position and two exact counters"
            )));
        };
        let (position, first, second) = (position?, first?, second?);
        Ok(if time_first {
            (position, first, second)
        } else {
            (position, second, first)
        })
    }

    pub(super) fn finish(self, subject: &str, extraction: &mut Extraction) -> Result<()> {
        self.time_first()?;
        let complete = self.ended();
        if self
            .summary
            .as_ref()
            .is_some_and(|values| values.len() != self.events.len())
        {
            return Err(Error(
                "xdebug summary counter count does not match events".into(),
            ));
        }
        extraction.capture_complete = complete;
        if !complete {
            extraction.warnings.push("xdebug profile lacks a final summary or ends inside a call association; retained prefix is incomplete".into());
        }
        let mut payload = json!({
            "creator": self.creator,
            "events": self.events,
            "summary": self.summary.unwrap_or_default(),
            "complete": complete,
        });
        payload["headers"] = Value::Array(self.entries);
        extraction.push(record("profile".into(), "xdebug.profile", subject, payload))
    }
}

pub(super) fn numbers(value: &str) -> impl Iterator<Item = Result<u64>> + '_ {
    value.split_whitespace().map(|value| {
        value
            .parse()
            .map_err(|_| Error(format!("unsupported xdebug counter or position: {value}")))
    })
}
