//! The host reads bounded, explicitly named inputs. Nothing in a formula is
//! treated as a path. A review job must still use a read-only snapshot.
use super::{Failure, Result};
use locus_formula::{Bar, Inputs};
use serde::{de, Deserialize};
use serde_json::Value;
use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::Path,
};

pub(super) const MAX_DATA: usize = 32 * 1024 * 1024;
pub(super) const MAX_BARS: usize = 100_000;

fn bounded(reader: impl Read, max: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(Failure::io)?;
    if data.len() > max {
        return Err(Failure::limit(format!("Input exceeds {max} bytes")));
    }
    Ok(data)
}

pub(super) fn read(path: &Path, max: usize, package_file: bool) -> Result<Vec<u8>> {
    let before = path.symlink_metadata().map_err(Failure::io)?;
    if !before.is_file() {
        return Err(Failure::io("Expected a regular file without symlinks"));
    }
    if before.len() > max as u64 {
        return Err(Failure::limit(format!("Input exceeds {max} bytes")));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT
        options.custom_flags(0x0020_0000);
    }
    let mut file = options.open(path).map_err(Failure::io)?;
    let opened = file.metadata().map_err(Failure::io)?;
    if !opened.is_file() || opened.len() != before.len() {
        return Err(Failure::io("Input changed while opening"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != before.dev()
            || opened.ino() != before.ino()
            || package_file && (opened.nlink() != 1 || opened.mode() & 0o111 != 0)
        {
            return Err(Failure::io(
                "File changed or package member is linked or executable",
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = package_file;
    let bytes = bounded(&mut file, max)?;
    let after = file.metadata().map_err(Failure::io)?;
    if bytes.len() as u64 != before.len() || before.modified().ok() != after.modified().ok() {
        return Err(Failure::io("Input changed while reading"));
    }
    Ok(bytes)
}

pub(super) fn source(name: &str, max: usize) -> Result<String> {
    let bytes = if name == "-" {
        bounded(io::stdin().lock(), max)?
    } else {
        read(Path::new(name), max, false)?
    };
    String::from_utf8(bytes).map_err(|_| Failure::new(2, "ENCODING", "Expected UTF-8"))
}

// serde_json::Value would silently keep the last of two equal keys. Validate
// object keys after decoding escapes and limit nesting before using a Value.
pub(super) fn document(text: &str) -> Result<Value> {
    let bad = |e: serde_json::Error| Failure::new(2, "JSON", &e).at(e.line(), e.column());
    let value = serde_json::from_str(text).map_err(bad)?;
    let mut levels = Vec::<HashSet<String>>::new();
    let bytes = text.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            b'{' | b'[' => {
                if levels.len() >= 16 {
                    return Err(Failure::limit("JSON exceeds 16 levels"));
                }
                levels.push(HashSet::new());
            }
            b'}' | b']' => {
                levels.pop();
            }
            b'"' => {
                let start = pos;
                pos += 1;
                // A complete JSON parse above guarantees a terminating quote.
                while bytes[pos] != b'"' {
                    pos += if bytes[pos] == b'\\' { 2 } else { 1 };
                }
                if text[pos + 1..].trim_start().starts_with(':') {
                    let key = serde_json::from_str::<String>(&text[start..=pos]).map_err(bad)?;
                    if levels.last_mut().is_some_and(|keys| !keys.insert(key)) {
                        return Err(Failure::new(2, "JSON", "Duplicate JSON key"));
                    }
                }
            }
            _ => {}
        }
        pos += 1;
    }
    Ok(value)
}

pub(super) fn params(raw: &str) -> Result<Inputs> {
    if raw.len() > 32 * 1024 {
        return Err(Failure::limit("Parameters exceed 32 KiB"));
    }
    let params = document(raw)?;
    if !params.is_object() {
        return Err(Failure::usage("--params expects a JSON object"));
    }
    serde_json::from_value(params).map_err(|e| Failure::new(2, "JSON", e))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candle {
    time: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: f64,
}

impl From<Candle> for Bar {
    fn from(c: Candle) -> Self {
        Self {
            time: c.time,
            open: c.open,
            high: c.high,
            low: c.low,
            close: c.close,
            volume: c.volume,
        }
    }
}

// A struct can normally deserialize from a positional JSON tuple. Accept
// named objects only so swapping price fields cannot silently change a bar.
struct ObjectCandle(Candle);
impl<'de> Deserialize<'de> for ObjectCandle {
    fn deserialize<D: de::Deserializer<'de>>(decoder: D) -> std::result::Result<Self, D::Error> {
        struct Fields;
        impl<'de> de::Visitor<'de> for Fields {
            type Value = ObjectCandle;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "a named OHLCV object")
            }
            fn visit_map<M: de::MapAccess<'de>>(
                self,
                m: M,
            ) -> std::result::Result<ObjectCandle, M::Error> {
                Candle::deserialize(de::value::MapAccessDeserializer::new(m)).map(ObjectCandle)
            }
        }
        decoder.deserialize_map(Fields)
    }
}

struct Batch;
impl<'de> de::Visitor<'de> for Batch {
    type Value = Vec<Bar>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "an array of OHLCV objects")
    }

    fn visit_seq<S: de::SeqAccess<'de>>(
        self,
        mut seq: S,
    ) -> std::result::Result<Self::Value, S::Error> {
        let mut data = Vec::new();
        while let Some(ObjectCandle(c)) = seq.next_element::<ObjectCandle>()? {
            if data.len() == MAX_BARS {
                return Err(de::Error::custom("Too many candles"));
            }
            data.push(c.into());
        }
        Ok(data)
    }
}

pub(super) fn bars(name: &str) -> Result<Vec<Bar>> {
    let raw = source(name, MAX_DATA)?;
    let data = if raw.trim_start().starts_with(['[', '{']) {
        use serde::Deserializer;
        let mut parser = serde_json::Deserializer::from_str(&raw);
        parser
            .deserialize_seq(Batch)
            .and_then(|data| parser.end().map(|()| data))
            .map_err(|e| Failure::new(2, "JSON", &e).at(e.line(), e.column()))?
    } else {
        let mut reader = csv::ReaderBuilder::new()
            .trim(csv::Trim::All)
            .from_reader(raw.as_bytes());
        let mut data = vec![];
        for c in reader.deserialize::<Candle>() {
            if data.len() == MAX_BARS {
                return Err(Failure::limit("Too many candles"));
            }
            data.push(c.map_err(|e| Failure::new(2, "CSV", e))?.into());
        }
        data
    };
    if data.is_empty() {
        return Err(Failure::new(
            2,
            "EMPTY_INPUT",
            "Expected at least one candle",
        ));
    }
    for (i, bar) in data.iter().enumerate() {
        if !bar.valid_ohlcv() || !bar.valid_time() {
            return Err(Failure::new(
                4,
                "INVALID_BAR",
                format!("Invalid OHLCV or timestamp at bar {i}"),
            ));
        }
        if i > 0 && data[i - 1].time >= bar.time {
            return Err(Failure::new(
                4,
                "TIME_ORDER",
                format!("Time must increase strictly at bar {i}"),
            ));
        }
    }
    Ok(data)
}
