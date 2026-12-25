use crate::plan::{MIB, hash};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    pub bytes: u64,
    pub regions: Vec<Option<String>>,
}

// Eight short samples, anchored to both ends. Never store output bytes in a report.
pub fn read(path: &Path) -> Result<(String, Signature)> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let len = meta.len();
    ensure!(
        meta.is_file() && len <= 512 * MIB,
        "Invalid or oversized output"
    );
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut h = Sha256::new();
    let mut regions = Vec::new();
    let mut buf = [0u8; 64];
    let mut position = 0;
    if len >= 32 {
        for i in 0..8 {
            let (start, width) = window(len, i);
            let copied = std::io::copy(&mut reader.by_ref().take(start - position), &mut h)?;
            ensure!(copied == start - position, "File changed while hashing");
            let chunk = &mut buf[..width as usize];
            reader.read_exact(chunk)?;
            h.update(&*chunk);
            regions.push(Some(hash(chunk)));
            position = start + width;
        }
    }
    let n = std::io::copy(&mut reader.take(len - position + 1), &mut h)?;
    ensure!(n == len - position, "File changed while hashing");
    Ok((
        format!("{:x}", h.finalize()),
        Signature {
            bytes: len,
            regions,
        },
    ))
}

fn window(len: u64, i: u64) -> (u64, u64) {
    let width = if i == 0 || i == 7 {
        (len / 8).min(8)
    } else {
        (len / 8).min(64)
    };
    (i * (len - width) / 7, width)
}

impl Signature {
    pub fn binary(data: &[u8]) -> Option<Self> {
        if data.len() < 32 || (!data.contains(&0) && std::str::from_utf8(data).is_ok()) {
            return None;
        }
        Some(Self::from_bytes(data))
    }

    pub fn from_bytes(data: &[u8]) -> Self {
        let bytes = data.len() as u64;
        if bytes < 32 {
            return Self {
                bytes,
                regions: vec![],
            };
        }
        let regions = (0..8)
            .map(|i| {
                let (start, width) = window(bytes, i);
                Some(hash(&data[start as usize..(start + width) as usize]))
            })
            .collect();
        Self { bytes, regions }
    }

    pub fn learn<'a>(samples: impl Iterator<Item = Option<&'a Self>>) -> Option<Self> {
        let all = samples.collect::<Option<Vec<_>>>()?;
        if all.len() < 3 {
            return None;
        }
        let mut common = all[0].clone();
        let min = all.iter().map(|s| s.bytes).min()?;
        if min < 32 {
            return None;
        }
        let same_length = all.iter().all(|s| s.bytes == min);
        // For changing sizes only the two end positions have a fixed meaning.
        for (i, region) in common.regions.iter_mut().enumerate() {
            if (!same_length && i != 0 && i != 7)
                || all.iter().any(|s| s.regions.get(i) != Some(region))
            {
                *region = None
            }
        }
        common.bytes = if same_length { min } else { 0 };
        (common.bytes > 0 || common.regions.iter().any(Option::is_some)).then_some(common)
    }

    pub fn check(&self, found: Option<&Self>, name: &str) -> Result<()> {
        let Some(found) = found else {
            anyhow::bail!("Could not verify {name}")
        };
        ensure!(
            self.bytes == 0 || found.bytes == self.bytes,
            "Output length changed for {name} (expected {} bytes, got {})",
            self.bytes,
            found.bytes
        );
        for (i, r) in self.regions.iter().enumerate() {
            ensure!(
                r.is_none() || Some(r) == found.regions.get(i),
                "Stable region {} changed in {name}",
                i + 1
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signatures_preserve_the_full_hash_and_agree_across_streams() {
        for len in [0, 1, 31, 32, 33, 42, 64, 72, 123, 512, 925, 65536, 130003] {
            let data: Vec<_> = (0..len).map(|i| (i % 253) as u8).collect();
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), &data).unwrap();
            let (digest, sig) = read(file.path()).unwrap();
            assert_eq!(digest, hash(&data));
            if len >= 32 {
                assert_eq!(Some(sig), Signature::binary(&data))
            }
        }
    }
}
