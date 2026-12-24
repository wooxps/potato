use crate::{
    plan::{MIB, Workload, hash_file},
    runner::Sample,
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

pub fn collect(root: &Path, w: &Workload) -> Result<BTreeMap<String, String>> {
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
        files.insert(name, hash_file(path)?);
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
    pub exact: BTreeSet<String>,
    pub nonempty: BTreeSet<String>,
    pub present: BTreeSet<String>,
    pub intermittent: BTreeSet<String>,
}

impl Contract {
    pub fn learn(runs: &[Sample], w: &Workload) -> Result<Self> {
        let mut rules = Self::default();
        let first = &runs[0];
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
            } else {
                rules.present.insert(name.clone());
            }
        }
        for file in &w.outputs {
            ensure!(
                rules.exact.contains(&key(Path::new(file))?),
                "Declared output varied across baseline runs: {file}"
            );
        }
        Ok(rules)
    }

    pub fn compare(&self, first: &Sample, s: &Sample) -> Result<()> {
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
        Ok(())
    }
}
