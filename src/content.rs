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
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * MIB);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    let mut reader = image::ImageReader::with_format(Cursor::new(data), format);
    reader.limits(limits.clone());
    use image::ImageDecoder;
    let single_png = format == image::ImageFormat::Png
        && !image::codecs::png::PngDecoder::with_limits(Cursor::new(data), limits)?.is_apng()?;
    let decoder = reader.into_decoder()?;
    let bytes = decoder.total_bytes();
    if bytes > 64 * MIB || bytes > *budget {
        return Ok(None);
    }
    *budget -= bytes;
    let image = image::DynamicImage::from_decoder(decoder)?;
    let structure = format!("{}×{} {:?}", image.width(), image.height(), image.color());
    Ok(Some(Content {
        kind: if single_png {
            "PNG".into()
        } else {
            format!("{format:?}")
        },
        structure,
        values: vec![Some(plan::hash(image.as_bytes()))],
    }))
}

pub fn collect(sample: &mut Sample, w: &Workload, root: &Path, stdout: &[u8]) -> Result<()> {
    let mut budget = 128 * MIB;
    let mut count = 0;
    let mut add = |name: &str, bytes: &[u8]| -> Result<()> {
        let label = if name == STDOUT { "stdout" } else { name };
        if let Some(rule) =
            inspect(bytes, &mut budget).with_context(|| format!("Cannot decode {label}"))?
        {
            sample.decoded.insert(name.to_string(), rule);
        }
        Ok(())
    };
    if w.stdout != Stdout::Ignore {
        add(STDOUT, stdout)?
    }
    let mut left = 32 * MIB;
    for (name, sig) in &sample.signatures {
        if sig.bytes > left || sig.bytes > 16 * MIB || count >= 64 {
            continue;
        }
        count += 1;
        left -= sig.bytes;
        let path = root.join(name);
        ensure!(
            path.canonicalize()?.starts_with(root),
            "Output moved outside the scratch directory"
        );
        use std::io::Read;
        let mut data = Vec::new();
        std::fs::File::open(path)?
            .take(sig.bytes + 1)
            .read_to_end(&mut data)?;
        ensure!(
            plan::hash(&data) == sample.files[name],
            "Output changed during verification"
        );
        add(name, &data)?;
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
