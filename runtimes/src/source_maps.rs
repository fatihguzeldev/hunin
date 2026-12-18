mod projection;
mod storage;

use crate::{Error, Limits, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Binding {
    pub generated_sha256: String,
    pub map_sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Source {
    id: u32,
    name: String,
    content: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Segment {
    generated_line: u32,
    generated_column: u32,
    source: Option<u32>,
    original_line: u32,
    original_column: u32,
    name: Option<String>,
}

#[derive(Debug)]
pub struct BoundMap {
    binding: Binding,
    sources: Vec<Source>,
    segments: Vec<Segment>,
    header: Map<String, Value>,
    limits: Limits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalPosition {
    pub source: String,
    pub line: u32,
    pub column: u32,
    pub name: Option<String>,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl BoundMap {
    pub fn binding(&self) -> &Binding {
        &self.binding
    }

    /// accepts an embedded map only from bytes returned for the executed script.
    pub fn embedded(executed: &[u8], executed_sha256: &str, limits: Limits) -> Result<Self> {
        if executed.len() > limits.max_input_bytes || digest(executed) != executed_sha256 {
            return Err(Error("executed source identity mismatch".into()));
        }
        let source = std::str::from_utf8(executed).map_err(|e| Error(e.to_string()))?;
        let encoded = source
            .lines()
            .rev()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("//# sourceMappingURL=data:application/json;base64,")
            })
            .ok_or_else(|| Error("executed script has no supported embedded map".into()))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| Error(e.to_string()))?;
        let binding = Binding {
            generated_sha256: executed_sha256.into(),
            map_sha256: digest(&bytes),
        };
        Self::decode(&bytes, binding, limits)
    }

    pub fn parse(
        generated: &[u8],
        bytes: &[u8],
        expected: &Binding,
        limits: Limits,
    ) -> Result<Self> {
        if generated.len() > limits.max_input_bytes || bytes.len() > limits.max_input_bytes {
            return Err(Error("source-map input budget exceeded".into()));
        }
        if digest(generated) != expected.generated_sha256 || digest(bytes) != expected.map_sha256 {
            return Err(Error(
                "source map does not match its declared build binding".into(),
            ));
        }
        Self::decode(bytes, expected.clone(), limits)
    }

    fn decode(bytes: &[u8], binding: Binding, limits: Limits) -> Result<Self> {
        let mut header = crate::input(bytes, limits)?;
        let mappings = header
            .get("mappings")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Error(
                    "expected a regular source map; indexed maps need separate interpretation"
                        .into(),
                )
            })?;
        let source_count = header
            .get("sources")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let segment_count = mappings.split([',', ';']).filter(|s| !s.is_empty()).count();
        if source_count + segment_count + 1 > limits.max_records {
            return Err(Error("source-map record budget exceeded".into()));
        }
        // the decoder expands the source root once per relative source. check the
        // repeated prefix before handing it the compressed representation.
        let mut remaining = limits.max_output_bytes;
        if let (Some(root), Some(sources)) = (
            header
                .get("sourceRoot")
                .and_then(Value::as_str)
                .filter(|root| !root.is_empty()),
            header.get("sources").and_then(Value::as_array),
        ) {
            let prefix = root.strip_suffix('/').unwrap_or(root).len() + 1;
            for source in sources.iter().filter_map(Value::as_str) {
                if !source.starts_with('/')
                    && !source.starts_with("http:")
                    && !source.starts_with("https:")
                {
                    remaining = remaining.checked_sub(prefix).ok_or_else(|| {
                        Error("source-map root expansion exceeds byte budget".into())
                    })?;
                }
            }
        }
        header.remove("mappings");
        header.remove("sources");
        header.remove("sourcesContent");
        let map = sourcemap::SourceMap::from_slice(bytes).map_err(|e| Error(e.to_string()))?;
        let mut sources = Vec::with_capacity(source_count);
        for id in 0..map.get_source_count() {
            let name = map
                .get_source(id)
                .ok_or_else(|| Error("missing source-map source".into()))?
                .to_string();
            let content = map.get_source_contents(id).map(str::to_string);
            if name.len() > limits.max_string_bytes
                || content
                    .as_ref()
                    .is_some_and(|s| s.len() > limits.max_string_bytes)
            {
                return Err(Error(
                    "source-map source/content exceeds its record budget".into(),
                ));
            }
            sources.push(Source { id, name, content });
        }
        let mut segments = Vec::with_capacity(map.get_token_count() as usize);
        for token in map.tokens() {
            let name = token.get_name();
            if let Some(name) = name {
                if name.len() > limits.max_string_bytes {
                    return Err(Error(
                        "source-map segment name exceeds string budget".into(),
                    ));
                }
                remaining = remaining
                    .checked_sub(name.len())
                    .ok_or_else(|| Error("source-map name expansion exceeds byte budget".into()))?;
            }
            segments.push(Segment {
                generated_line: token.get_dst_line(),
                generated_column: token.get_dst_col(),
                source: token.has_source().then(|| token.get_src_id()),
                original_line: token.get_src_line(),
                original_column: token.get_src_col(),
                name: name.map(str::to_owned),
            });
        }
        let result = Self {
            binding,
            sources,
            segments,
            header,
            limits,
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<()> {
        if self.segments.len() + self.sources.len() + 1 > self.limits.max_records {
            return Err(Error("source-map record budget exceeded".into()));
        }
        for (id, source) in self.sources.iter().enumerate() {
            if source.id as usize != id {
                return Err(Error("source-map source ids are not contiguous".into()));
            }
            if source.name.len() > self.limits.max_string_bytes
                || source
                    .content
                    .as_ref()
                    .is_some_and(|v| v.len() > self.limits.max_string_bytes)
            {
                return Err(Error(
                    "source-map source/content exceeds its record budget".into(),
                ));
            }
        }
        for segment in &self.segments {
            if segment
                .source
                .is_some_and(|s| s as usize >= self.sources.len())
            {
                return Err(Error("source-map segment has unknown source".into()));
            }
        }
        if self.segments.windows(2).any(|w| {
            (w[0].generated_line, w[0].generated_column)
                > (w[1].generated_line, w[1].generated_column)
        }) {
            return Err(Error("source-map positions are unordered".into()));
        }
        Ok(())
    }

    pub fn lookup(&self, line: u32, column: u32) -> Option<OriginalPosition> {
        let index = self
            .segments
            .partition_point(|s| (s.generated_line, s.generated_column) <= (line, column));
        let segment = self.segments.get(index.checked_sub(1)?)?;
        if segment.generated_line != line {
            return None;
        }
        let source = self.sources.get(segment.source? as usize)?;
        Some(OriginalPosition {
            source: source.name.clone(),
            line: segment.original_line,
            column: segment.original_column,
            name: segment.name.clone(),
        })
    }
}
