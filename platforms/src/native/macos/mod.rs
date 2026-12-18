mod atos;
#[cfg(target_os = "macos")]
mod index;
#[cfg(target_os = "macos")]
pub(super) mod mach;
#[cfg(target_os = "macos")]
mod profile;
mod sample;
pub mod xctrace;
pub use atos::{parse_atos_location, resolve_atos, resolve_profile, verify_mach_build};
#[cfg(target_os = "macos")]
pub use profile::resolve_mach_profile;
pub use sample::parse_sample;

use crate::process::{Error, Result};
use regex::Regex;
use std::sync::OnceLock;

fn uuid_regex() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"^[[:xdigit:]]{8}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{12}$",
        )
        .unwrap()
    })
}
pub fn parse_uuids(text: &str) -> Result<Vec<(String, String)>> {
    let mut result = Vec::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 4
            || fields[0] != "UUID:"
            || !uuid_regex().is_match(fields[1])
            || !fields[2].starts_with('(')
            || !fields[2].ends_with(')')
        {
            return Err(Error::invalid("invalid dwarfdump uuid record"));
        }
        result.push((
            fields[1].to_ascii_uppercase(),
            fields[2][1..fields[2].len() - 1].to_owned(),
        ));
    }
    if result.is_empty() {
        return Err(Error::invalid("no Mach-O uuid records"));
    }
    Ok(result)
}
