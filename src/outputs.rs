use crate::{
    activity::{self, Activity, RuleIndex},
    plan::{MIB, Workload},
    runner::Sample,
    signature::Signature,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub(crate) fn regular(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

fn key(path: &Path) -> Result<String> {
    let s = path.to_str().context("Output name isn't UTF-8")?;
    Ok(s.replace(std::path::MAIN_SEPARATOR, "/"))
}

pub fn collect(
    root: &Path,
    w: &Workload,
    signatures: &mut BTreeMap<String, Signature>,
) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut bytes = 0;
    let mut add = |path: &Path, name: String, required: bool| -> Result<()> {
        let meta = path
            .symlink_metadata()
            .with_context(|| format!("Missing or empty output {name}"))?;
        ensure!(
            regular(&meta) && meta.is_file() && path.canonicalize()?.starts_with(root),
            "Not a regular output file: {name}"
        );
        ensure!(
            !required || meta.len() > 0,
            "Missing or empty output {name}"
        );
        if files.contains_key(&name) {
            return Ok(());
        }
        bytes = u64::saturating_add(bytes, meta.len());
        ensure!(
            bytes <= 512 * MIB && files.len() < 1024,
            "Output scan exceeds 512 MiB or 1024 files. Use declared_only and list required outputs."
        );
        let (digest, sig) = crate::signature::read(path)?;
        signatures.insert(name.clone(), sig);
        files.insert(name, digest);
        Ok(())
    };
    for name in &w.outputs {
        let path = Path::new(name);
        add(&root.join(path), key(path)?, true)?;
    }
    if !w.declared_only {
        let mut pending = vec![root.to_path_buf()];
        let mut entries = 0;
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                entries += 1;
                ensure!(
                    entries <= 4096,
                    "Too many output entries. Use declared_only."
                );
                let meta = path.symlink_metadata()?;
                if !regular(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    pending.push(path);
                } else if meta.is_file() {
                    add(&path, key(path.strip_prefix(root)?)?, false)?;
                }
            }
        }
    }
    Ok(files)
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Contract {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decoded: crate::content::Checks,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_stdout: Option<Signature>,
    pub exact: BTreeSet<String>,
    pub nonempty: BTreeSet<String>,
    pub present: BTreeSet<String>,
    pub intermittent: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stable: BTreeMap<String, Signature>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub renamed: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<activity::Rule>,
}

impl Contract {
    pub fn learn(runs: &[Sample], w: &Workload) -> Result<Self> {
        let mut rules = Self {
            decoded: crate::content::learn(runs),
            ..Default::default()
        };
        let first = &runs[0];
        if w.stdout == crate::plan::Stdout::Auto
            && runs.iter().any(|s| s.stdout_sha256 != first.stdout_sha256)
        {
            rules.binary_stdout = Signature::learn(runs.iter().map(|s| s.binary_stdout.as_ref()));
        }
        for name in runs
            .iter()
            .flat_map(|r| r.files.keys())
            .collect::<BTreeSet<_>>()
        {
            if runs.iter().any(|r| !r.files.contains_key(name)) {
                rules.intermittent.insert(name.clone());
            } else if runs.iter().all(|r| r.files[name] == first.files[name]) {
                rules.exact.insert(name.clone());
            } else if runs.iter().all(|r| r.files[name] != crate::plan::hash(&[])) {
                rules.nonempty.insert(name.clone());
                if let Some(common) = Signature::learn(runs.iter().map(|s| s.signatures.get(name)))
                {
                    rules.stable.insert(name.clone(), common);
                }
            } else {
                rules.present.insert(name.clone());
            }
        }
        if runs.len() >= 2 && !rules.intermittent.is_empty() && !first.signatures.is_empty() {
            let counts = |s: &Sample| {
                let mut counts = BTreeMap::new();
                for (name, digest) in &s.files {
                    if rules.intermittent.contains(name) {
                        *counts.entry(digest.clone()).or_insert(0usize) += 1;
                    }
                }
                counts
            };
            let mut recurring = counts(first);
            for run in &runs[1..] {
                let seen = counts(run);
                recurring.retain(|hash, n| seen.get(hash) == Some(n));
            }
            rules.renamed = recurring;
            let mut variable: Vec<_> = runs
                .iter()
                .map(|s| Sample {
                    activity: Activity::managed(s, |name| rules.intermittent.contains(name)),
                    ..Default::default()
                })
                .collect();
            rules.patterns = activity::learn(&mut variable);
        }
        for file in &w.outputs {
            ensure!(
                rules.exact.contains(&key(Path::new(file))?),
                "Declared output varied across baseline runs: {file}"
            );
        }
        if rules.decoded.contains_key(crate::content::STDOUT) {
            rules.binary_stdout = None;
        }
        for (name, check) in &rules.decoded {
            if check.equivalent()
                && !w
                    .outputs
                    .iter()
                    .any(|v| key(Path::new(v)).as_ref().ok() == Some(name))
            {
                rules.stable.remove(name);
                rules.exact.remove(name);
                rules.nonempty.remove(name);
            }
        }
        Ok(rules)
    }

    pub fn compare(&self, first: &Sample, s: &Sample) -> Result<()> {
        crate::content::compare(&self.decoded, &s.decoded)?;
        for name in self.exact.iter().chain(&self.nonempty).chain(&self.present) {
            let digest = s
                .files
                .get(name)
                .with_context(|| format!("Missing output {name}"))?;
            if self.exact.contains(name) {
                ensure!(
                    first.files.get(name) == Some(digest),
                    "Output files differ from the baseline: {name}"
                );
            } else if self.nonempty.contains(name) {
                ensure!(digest != &crate::plan::hash(&[]), "Empty output {name}");
            }
        }
        if let Some(rule) = &self.binary_stdout {
            rule.check(s.binary_stdout.as_ref(), "binary stdout")?
        }
        for (name, rule) in &self.stable {
            rule.check(s.signatures.get(name), name)?;
        }
        if !self.renamed.is_empty() {
            let mut found = BTreeMap::new();
            for (name, digest) in &s.files {
                if !self.exact.contains(name)
                    && !self.decoded.contains_key(name)
                    && !self.nonempty.contains(name)
                    && !self.present.contains(name)
                {
                    *found.entry(digest).or_insert(0usize) += 1;
                }
            }
            for (hash, count) in &self.renamed {
                ensure!(
                    found.get(hash) == Some(count),
                    "Missing or changed output with a varying filename (expected {count} copies)"
                );
            }
        }
        if !self.patterns.is_empty() {
            let candidates = Activity::managed(s, |name| {
                !self.exact.contains(name)
                    && !self.decoded.contains_key(name)
                    && !self.nonempty.contains(name)
                    && !self.present.contains(name)
            });
            let index = RuleIndex::new(&self.patterns);
            for (pattern, files) in self.patterns.iter().zip(index.group(&candidates).matched) {
                pattern.check(&files)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_files_keep_their_stable_parts_when_both_name_and_content_vary() {
        let sample = |id: u8, damage: bool| {
            let mut s = Sample::default();
            let name = format!("job-{id}");
            let mut bytes = [0u8; 144];
            bytes[74] = id;
            if damage {
                bytes[0] = 1
            }
            s.files.insert(name.clone(), crate::plan::hash(&bytes));
            s.signatures
                .insert(name, Signature::binary(&bytes).unwrap());
            s
        };
        let runs = [sample(1, false), sample(2, false), sample(3, false)];
        let rules = Contract::learn(&runs, &Workload::default()).unwrap();
        assert!(rules.compare(&runs[0], &sample(4, false)).is_ok());
        assert!(rules.compare(&runs[0], &sample(4, true)).is_err());
        assert!(rules.compare(&runs[0], &Sample::default()).is_err());
    }
}
