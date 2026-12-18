//! decode procfs text without requiring a live linux process.
use super::{Error, ErrorKind, MemoryReading, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxStat {
    pub pid: u32,
    pub name: String,
    pub parent_pid: u32,
    pub user_ticks: u64,
    pub system_ticks: u64,
    pub start_ticks: u64,
}

pub fn parse_linux_stat(input: &str) -> Result<LinuxStat> {
    if input.len() > 64 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "proc stat exceeds 64 kib",
        ));
    }
    let open = input
        .find('(')
        .ok_or_else(|| Error::invalid("missing proc comm opening parenthesis"))?;
    let close = input
        .rfind(')')
        .ok_or_else(|| Error::invalid("missing proc comm closing parenthesis"))?;
    if close <= open {
        return Err(Error::invalid("invalid proc comm"));
    }
    let pid = input[..open]
        .trim()
        .parse()
        .map_err(|_| Error::invalid("invalid proc pid"))?;
    let fields: Vec<_> = input[close + 1..].split_whitespace().collect();
    if fields.len() < 20 || fields[0].len() != 1 {
        return Err(Error::invalid("short or invalid proc stat"));
    }
    let number = |index: usize| -> Result<u64> {
        fields[index]
            .parse()
            .map_err(|_| Error::invalid(format!("invalid proc stat field {}", index + 3)))
    };
    Ok(LinuxStat {
        pid,
        name: input[open + 1..close].into(),
        parent_pid: u32::try_from(number(1)?).map_err(|_| Error::invalid("parent pid overflow"))?,
        user_ticks: number(11)?,
        system_ticks: number(12)?,
        start_ticks: number(19)?,
    })
}

pub fn parse_smaps_rollup(input: &str) -> Result<Vec<MemoryReading>> {
    if input.len() > 256 * 1024 {
        return Err(Error::new(
            ErrorKind::LimitExceeded,
            "smaps rollup exceeds 256 kib",
        ));
    }
    let mut result = Vec::new();
    let mut names = std::collections::HashSet::new();
    for line in input.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        if let Some((left, right)) = fields.next().and_then(|first| first.split_once('-'))
            && u64::from_str_radix(left, 16).is_ok()
            && u64::from_str_radix(right, 16).is_ok()
            && fields.next().is_some_and(|permissions| {
                permissions.len() == 4 && permissions.ends_with(['p', 's'])
            })
        {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Error::invalid("unrecognized smaps record"))?;
        if name.len() > 128 || !names.insert(name) {
            return Err(Error::invalid("duplicate or oversized smaps field"));
        }
        let bytes = kibibytes(value, name)?;
        result.push(MemoryReading {
            definition: format!("linux.proc.smaps_rollup.{name}"),
            bytes,
            approximate: false,
        });
        if result.len() > 256 {
            return Err(Error::new(
                ErrorKind::LimitExceeded,
                "too many smaps fields",
            ));
        }
    }
    if !names.contains("Rss") {
        return Err(Error::invalid("smaps rollup has no Rss"));
    }
    Ok(result)
}

fn kibibytes(value: &str, name: &str) -> Result<u64> {
    let mut fields = value.split_whitespace();
    let amount = fields
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| Error::invalid(format!("invalid {name} value")))?;
    if fields.next() != Some("kB") || fields.next().is_some() {
        return Err(Error::invalid(format!("unsupported units for {name}")));
    }
    amount
        .checked_mul(1024)
        .ok_or_else(|| Error::invalid(format!("{name} byte conversion overflow")))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_status_rss(status: &str) -> Result<MemoryReading> {
    let mut rows = status
        .lines()
        .filter_map(|line| line.strip_prefix("VmRSS:"));
    let value = rows.next().ok_or_else(|| {
        Error::new(
            ErrorKind::CollectorFailure,
            "both rollup and resident fallback are unavailable",
        )
    })?;
    if rows.next().is_some() {
        return Err(Error::invalid("duplicate VmRSS"));
    }
    Ok(MemoryReading {
        definition: "linux.proc.status.VmRSS".into(),
        bytes: kibibytes(value, "VmRSS")?,
        approximate: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_fallback_requires_one_unambiguous_kibibyte_value() {
        let rss = parse_status_rss(
            "Name:	worker
VmRSS:	42 kB
VmData: 1 kB",
        )
        .unwrap();
        assert_eq!(rss.bytes, 42 * 1024);
        assert!(rss.approximate);
        assert_eq!(rss.definition, "linux.proc.status.VmRSS");
        for input in [
            "VmData: 1 kB",
            "VmRSS: 1 kB
VmRSS: 2 kB",
            "VmRSS: 1 MB",
            "VmRSS: 1 kB 2",
            "VmRSS: 18446744073709551615 kB",
        ] {
            assert!(parse_status_rss(input).is_err(), "{input}");
        }
    }
}
