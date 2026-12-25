use crate::{
    plan::{self, MIB, Stdout, Workload},
    runner::Sample,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, io::Cursor, path::Path};

pub const STDOUT: &str = "\0stdout";
pub type Checks = BTreeMap<String, Content>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Content {
    kind: String,
    structure: String,
    values: Vec<Option<String>>,
}

fn json(data: &[u8]) -> Option<Content> {
    fn walk(v: &Value, shape: &mut String, fields: &mut Vec<Option<String>>) -> Option<()> {
        if shape.len() > 32768 || fields.len() > 128 {
            return None;
        }
        match v {
            Value::Object(map) => {
                shape.push('{');
                for (key, item) in map {
                    shape.push_str(&serde_json::to_string(key).ok()?);
                    walk(item, shape, fields)?;
                }
                shape.push('}');
            }
            Value::Array(list) => {
                shape.push('[');
                for item in list {
                    walk(item, shape, fields)?;
                }
                shape.push(']');
            }
            value => {
                shape.push(match value {
                    Value::String(_) => 's',
                    Value::Number(_) => 'n',
                    Value::Bool(_) => 'b',
                    _ => '0',
                });
                fields.push(Some(plan::hash(&serde_json::to_vec(value).ok()?)));
            }
        }
        Some(())
    }
    if data.len() > 256 * 1024
        || !matches!(
            data.iter().find(|v| !v.is_ascii_whitespace()),
            Some(b'{' | b'[')
        )
    {
        return None;
    }
    let value = serde_json::from_slice(data).ok()?;
    // Value keeps the last occurrence of a key. Ambiguous documents need byte checks.
    fn keys(v: &Value) -> usize {
        match v {
            Value::Object(m) => m.len() + m.values().map(keys).sum::<usize>(),
            Value::Array(a) => a.iter().map(keys).sum(),
            _ => 0,
        }
    }
    let mut quoted = false;
    let mut raw_keys = 0;
    let mut bytes = data.iter();
    while let Some(b) = bytes.next() {
        match b {
            b'\\' if quoted => {
                bytes.next();
            }
            b'"' => quoted = !quoted,
            b':' if !quoted => raw_keys += 1,
            _ => {}
        }
    }
    if raw_keys != keys(&value) {
        return None;
    }
    let mut shape = String::new();
    let mut values = vec![];
    if walk(&value, &mut shape, &mut values).is_none() {
        return Some(Content {
            kind: "JSON".into(),
            structure: "whole".into(),
            values: vec![Some(plan::hash(&serde_json::to_vec(&value).ok()?))],
        });
    }
    Some(Content {
        kind: "JSON".into(),
        structure: plan::hash(shape.as_bytes()),
        values,
    })
}

fn inspect(data: &[u8], budget: &mut u64) -> Result<Option<Content>> {
    if let Some(doc) = json(data) {
        return Ok(Some(doc));
    }
    let Ok(format) = image::guess_format(data) else {
        return Ok(None);
    };
    if !format.reading_enabled() {
        return Ok(None);
    }
    // Weak two-byte signatures can match ordinary console output.
    if matches!(format, image::ImageFormat::Pnm | image::ImageFormat::Bmp)
        && data
            .iter()
            .all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace())
    {
        if format == image::ImageFormat::Bmp {
            return Ok(None);
        }
        let first = data[2..]
            .split(|b| *b == b'\n')
            .map(|line| line.split(|b| *b == b'#').next().unwrap_or_default())
            .flat_map(|line| line.iter())
            .find(|b| !b.is_ascii_whitespace());
        if !data.get(2).is_some_and(u8::is_ascii_whitespace)
            || !first.is_some_and(|b| b.is_ascii_digit() || *b == b'W')
        {
            return Ok(None);
        }
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * MIB);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    let mut kind = format!("{format:?}");
    let image = if format == image::ImageFormat::Png {
        let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(data), limits)?;
        if !decoder.is_apng()? {
            kind = "PNG".into()
        }
        decode(decoder, budget)?
    } else {
        let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
        reader.limits(limits);
        decode(reader.into_decoder()?, budget)?
    };
    let Some(image) = image else { return Ok(None) };
    let structure = format!("{}×{} {:?}", image.width(), image.height(), image.color());
    Ok(Some(Content {
        kind,
        structure,
        values: vec![Some(plan::hash(image.as_bytes()))],
    }))
}

fn decode(
    decoder: impl image::ImageDecoder,
    budget: &mut u64,
) -> Result<Option<image::DynamicImage>> {
    let bytes = decoder.total_bytes();
    if bytes > 64 * MIB || bytes > *budget {
        return Ok(None);
    }
    *budget -= bytes;
    Ok(Some(image::DynamicImage::from_decoder(decoder)?))
}

pub fn collect(
    sample: &mut Sample,
    w: &Workload,
    root: &Path,
    stdout: &[u8],
    files: BTreeMap<String, u64>,
) -> Result<()> {
    use std::io::Read;
    let mut budget = 128 * MIB;
    if w.deep
        && w.stdout != Stdout::Ignore
        && let Some(rule) = inspect(stdout, &mut budget).context("Cannot decode stdout")?
    {
        sample.decoded.insert(STDOUT.to_string(), rule);
    }
    let mut left = 32 * MIB;
    let mut count = 0;
    let mut data = Vec::new();
    for (name, len) in files {
        let path = root.join(&name);
        ensure!(
            path.canonicalize()?.starts_with(root),
            "Output moved outside the scratch directory"
        );
        let (digest, sig) = if w.deep && len <= left && len <= 16 * MIB && count < 64 {
            count += 1;
            left -= len;
            let mut file = std::fs::File::open(&path)?;
            ensure!(file.metadata()?.is_file(), "Expected a regular file");
            data.resize(len as usize, 0);
            file.read_exact(&mut data)?;
            ensure!(
                file.read(&mut [0])? == 0,
                "Output changed during verification"
            );
            if let Some(rule) =
                inspect(&data, &mut budget).with_context(|| format!("Cannot decode {name}"))?
            {
                sample.decoded.insert(name.clone(), rule);
            }
            (
                plan::hash(&data),
                crate::signature::Signature::from_bytes(&data),
            )
        } else {
            crate::signature::read(&path)?
        };
        ensure!(sig.bytes == len, "Output changed during verification");
        sample.signatures.insert(name.clone(), sig);
        sample.files.insert(name, digest);
    }
    Ok(())
}

pub fn learn(samples: &[Sample]) -> Checks {
    let mut rules = samples[0].decoded.clone();
    rules.retain(|key, first| {
        for s in &samples[1..] {
            let Some(next) = s.decoded.get(key) else {
                return false;
            };
            if first.kind != next.kind
                || first.structure != next.structure
                || first.values.len() != next.values.len()
            {
                return false;
            }
            for (a, b) in first.values.iter_mut().zip(&next.values) {
                if a != b {
                    if first.kind != "JSON" || samples.len() < 3 || first.structure == "whole" {
                        return false;
                    }
                    *a = None;
                }
            }
        }
        true
    });
    rules
}

pub fn compare(rules: &Checks, actual: &Checks) -> Result<()> {
    for (name, expected) in rules {
        let label = if name == STDOUT { "stdout" } else { name };
        let found = actual
            .get(name)
            .with_context(|| format!("Missing or unreadable {} in {label}", expected.kind))?;
        ensure!(
            found.kind == expected.kind
                && found.structure == expected.structure
                && found.values.len() == expected.values.len(),
            "Structure changed in {label}"
        );
        ensure!(
            expected
                .values
                .iter()
                .zip(&found.values)
                .all(|(a, b)| a.is_none() || a == b),
            "Decoded {} content changed in {label}",
            expected.kind
        );
    }
    Ok(())
}

// A single decoded frame cannot establish equivalence for a multi-frame container.
impl Content {
    pub fn equivalent(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "PNG" | "JSON" | "Jpeg" | "Bmp" | "Qoi" | "Pnm"
        )
    }
    pub fn label(&self) -> String {
        if self.kind == "JSON" {
            format!(
                "JSON · {} stable fields, {} variable",
                self.values.iter().flatten().count(),
                self.values.iter().filter(|v| v.is_none()).count()
            )
        } else {
            format!("{} · {}", self.kind, self.structure)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_json_keys_fall_back_to_bytes() {
        assert!(json(br#"{"value":1,"value":2}"#).is_none());
        assert!(json(br#"{"key:1":[{"value":"quoted \"a:b\""}]}"#).is_some());
    }

    #[test]
    fn large_json_integers_remain_distinct() {
        let a = json(br#"{"total":123456789012345678901}"#).unwrap();
        let b = json(br#"{"total":123456789012345678902}"#).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn text_with_an_image_prefix_is_still_text() {
        let mut budget = MIB;
        for log in [
            "P1 ticket confirmed",
            "P2 processing",
            "BMX results",
            "P6_done",
        ] {
            assert_eq!(inspect(log.as_bytes(), &mut budget).unwrap(), None);
        }
        assert!(inspect(b"P1\n2 1\n0 1\n", &mut budget).unwrap().is_some());
        assert!(inspect(b"BM\0\0", &mut budget).is_err());
    }

    #[test]
    fn compares_pixels_and_rejects_truncated_images() {
        let encode = |level| {
            use image::ImageEncoder;
            use image::codecs::png::{FilterType, PngEncoder};
            let mut buf = vec![];
            PngEncoder::new_with_quality(&mut buf, level, FilterType::NoFilter)
                .write_image(&[21; 64 * 64], 64, 64, image::ExtendedColorType::L8)
                .unwrap();
            buf
        };
        use image::codecs::png::CompressionType;
        let a = encode(CompressionType::Fast);
        let b = encode(CompressionType::Best);
        assert_ne!(a, b);
        let mut budget = MIB;
        let first = inspect(&a, &mut budget).unwrap().unwrap();
        assert!(first.equivalent());
        assert_eq!(first, inspect(&b, &mut budget).unwrap().unwrap());
        assert!(inspect(&a[..20], &mut budget).is_err());
    }
}
