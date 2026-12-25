//! Files written outside the private output folder.
use crate::{plan::MIB, runner::Sample, signature::Signature};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::Monitor;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::Monitor;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Off,
    Unavailable,
    Notifications,
    Etw,
    Proc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Created,
    Modified,
    Renamed,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Disabled",
            Self::Etw => "Windows process trace",
            Self::Notifications => "Inferred from repeated changes",
            Self::Proc => "Inferred from Linux file events and open files",
            Self::Unavailable => "File watcher unavailable",
        }
    }
}
impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Modified => "Modified",
            Self::Renamed => "Renamed",
        }
    }
}

pub struct Batch {
    source: Source,
    items: BTreeMap<PathBuf, (Change, Option<u32>)>,
    partial: bool,
    written: Option<u64>,
}

impl Batch {
    fn new(source: Source) -> Self {
        Self {
            source,
            items: BTreeMap::new(),
            partial: false,
            written: None,
        }
    }
    fn add(&mut self, path: PathBuf, op: Change, pid: Option<u32>) {
        if self.items.len() >= 4096 {
            self.partial = true;
            return;
        }
        if op == Change::Modified {
            self.items.entry(path).or_insert((op, pid));
        } else {
            self.items.insert(path, (op, pid));
        }
    }

    pub fn finish(self, root: &Path) -> Activity {
        let mut a = Activity {
            source: self.source,
            partial: self.partial,
            ..Activity::default()
        };
        let dirs = Locations::new();
        for (path, (action, pid)) in self.items {
            if a.files.len() >= 512 {
                a.partial = true;
                break;
            }
            if path.starts_with(root) || !path.is_absolute() {
                continue;
            }
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !meta.is_file() || !crate::outputs::regular(&meta) {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
                    FILE_ATTRIBUTE_RECALL_ON_OPEN,
                };
                if meta.file_attributes()
                    & (FILE_ATTRIBUTE_OFFLINE
                        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
                        | FILE_ATTRIBUTE_RECALL_ON_OPEN)
                    != 0
                {
                    a.partial = true;
                    continue;
                }
            }
            if self.written == Some(0) && meta.len() > 0 && action != Change::Renamed {
                continue;
            }
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if path.starts_with(root) {
                continue;
            }
            let Some(key) = dirs.label(&path) else {
                a.partial = true;
                continue;
            };
            a.files.insert(
                key,
                Artifact {
                    action,
                    pid,
                    bytes: meta.len(),
                    signature: None,
                    sha256: None,
                    path,
                },
            );
        }
        a
    }
}

struct Locations(Vec<(&'static str, PathBuf)>);
impl Locations {
    fn new() -> Self {
        let home =
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        let dirs = [
            ("$project", env::current_dir().ok()),
            ("$temp", Some(env::temp_dir())),
            ("$home", home),
        ];
        Self(
            dirs.into_iter()
                .filter_map(|(key, p)| Some((key, p?.canonicalize().ok()?)))
                .collect(),
        )
    }

    fn label(&self, path: &Path) -> Option<String> {
        for (name, base) in &self.0 {
            if let Ok(relative) = path.strip_prefix(base) {
                return Some(format!(
                    "{name}/{}",
                    relative.to_str()?.replace(std::path::MAIN_SEPARATOR, "/")
                ));
            }
        }
        Some(
            path.to_str()?
                .trim_start_matches(r"\\?\")
                .replace(std::path::MAIN_SEPARATOR, "/"),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub action: Change,
    pub pid: Option<u32>,
    pub bytes: u64,
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<Signature>,
    #[serde(skip)]
    path: PathBuf,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Activity {
    pub source: Source,
    pub partial: bool,
    pub files: BTreeMap<String, Artifact>,
}

fn shape(name: &str) -> String {
    static PART: OnceLock<regex::Regex> = OnceLock::new();
    let regex = PART.get_or_init(|| {
        regex::Regex::new(concat!(
            r"[a-fA-F0-9]{8}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{4}-[a-fA-F0-9]{12}",
            r"|[a-fA-F0-9]{12,}|[0-9]+"
        ))
        .unwrap()
    });
    let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
    let mut path = String::with_capacity(name.len());
    if name.starts_with('/') {
        path.push('/');
    }
    for part in dir.split('/').filter(|s| !s.is_empty()) {
        if regex.find_iter(part).any(|m| m.len() >= 10) {
            path.push_str(&regex.replace_all(part, "*"));
        } else {
            path.push_str(part);
        }
        path.push('/');
    }
    path.push_str(&regex.replace_all(file, "*"));
    path
}

impl Activity {
    // Reuse the same filename and content rules for private and observed writes.
    pub(crate) fn managed(s: &Sample, keep: impl Fn(&str) -> bool) -> Self {
        let mut activity = Self::default();
        for (name, hash) in &s.files {
            if keep(name)
                && let Some(sig) = s.signatures.get(name)
            {
                activity.files.insert(
                    name.clone(),
                    Artifact {
                        action: Change::Created,
                        pid: None,
                        bytes: sig.bytes,
                        sha256: Some(hash.clone()),
                        signature: Some(sig.clone()),
                        path: PathBuf::new(),
                    },
                );
            }
        }
        activity
    }

    pub fn resolve(&mut self, previous: Option<&Self>) {
        let seen: BTreeSet<_> = previous
            .into_iter()
            .flat_map(|a| a.files.keys().map(|key| shape(key)))
            .collect();
        let mut left = 128 * MIB;
        for (key, item) in &mut self.files {
            // A directory event has no writer ID. Never read ambient files on first sight.
            if item.pid.is_none() && !seen.contains(&shape(key)) {
                continue;
            }
            if !item.digest(&mut left) {
                self.partial = true;
            }
        }
    }

    // Cold runs only record paths on first sight. A single digest can't show stability.
    pub fn needs_confirmation(&self, first: &Self) -> bool {
        let missing: BTreeSet<_> = first
            .files
            .iter()
            .filter(|(_, f)| f.pid.is_none() && f.sha256.is_none())
            .map(|(name, _)| shape(name))
            .collect();
        !missing.is_empty()
            && self
                .files
                .iter()
                .any(|(name, f)| f.sha256.is_some() && missing.contains(&shape(name)))
    }

    fn prune(&mut self, index: &RuleIndex<'_>) {
        self.files
            .retain(|name, item| item.pid.is_some() || index.find(name).is_some());
    }

    pub fn compare(&mut self, rules: &[Rule]) -> Result<()> {
        let index = RuleIndex::new(rules);
        let mut left = 128 * MIB;
        self.files.retain(|name, item| {
            let Some(i) = index.find(name) else {
                return item.pid.is_some();
            };
            if (rules[i].hashes.is_some() || rules[i].stable.is_some()) && !item.digest(&mut left) {
                self.partial = true;
            }
            true
        });
        for (rule, files) in rules.iter().zip(index.group(self).matched) {
            rule.check(&files)?;
        }
        Ok(())
    }
}

impl Artifact {
    fn digest(&mut self, left: &mut u64) -> bool {
        if self.bytes > *left {
            return false;
        }
        *left -= self.bytes;
        self.sha256 = None;
        self.signature = None;
        let Ok((hash, sig)) = crate::signature::read(&self.path) else {
            return false;
        };
        self.sha256 = Some(hash);
        self.signature = Some(sig);
        true
    }
}

type Entry<'a> = (&'a str, &'a Artifact);

pub struct Groups<'a> {
    pub matched: Vec<Vec<Entry<'a>>>,
    pub other: Vec<Entry<'a>>,
}

// Exact names take precedence over their numbered siblings.
pub struct RuleIndex<'a> {
    rules: &'a [Rule],
    exact: BTreeMap<&'a str, usize>,
    patterns: BTreeMap<&'a str, usize>,
}

impl<'a> RuleIndex<'a> {
    pub fn new(rules: &'a [Rule]) -> Self {
        let mut exact = BTreeMap::new();
        let mut patterns = BTreeMap::new();
        for (i, rule) in rules.iter().enumerate() {
            let map = if rule.pattern {
                &mut patterns
            } else {
                &mut exact
            };
            map.insert(rule.path.as_str(), i);
        }
        Self {
            rules,
            exact,
            patterns,
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        if let Some(&i) = self.exact.get(name) {
            return Some(i);
        }
        if self.patterns.is_empty() {
            return None;
        }
        let &i = self.patterns.get(shape(name).as_str())?;
        (!self.rules[i].except.iter().any(|n| n == name)).then_some(i)
    }

    pub fn group<'b>(&self, activity: &'b Activity) -> Groups<'b> {
        let mut groups = Groups {
            matched: vec![Vec::new(); self.rules.len()],
            other: Vec::new(),
        };
        for (name, file) in &activity.files {
            let entry = (name.as_str(), file);
            if let Some(i) = self.find(name) {
                groups.matched[i].push(entry);
            } else {
                groups.other.push(entry);
            }
        }
        groups
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rule {
    pub path: String,
    pub pattern: bool,
    pub count: usize,
    pub attributed: bool,
    pub nonempty: bool,
    pub hashes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stable: Option<Signature>,
    #[serde(default)]
    pub except: Vec<String>,
}

fn hashes(items: &[Entry<'_>]) -> Option<Vec<String>> {
    let mut values = items
        .iter()
        .map(|(_, f)| f.sha256.clone())
        .collect::<Option<Vec<_>>>()?;
    values.sort();
    Some(values)
}

impl Rule {
    pub fn check(&self, files: &[Entry<'_>]) -> Result<()> {
        if files.is_empty() {
            anyhow::bail!("No fresh write to {}", self.path);
        }
        ensure!(
            files.len() == self.count,
            "Expected {} files matching {}. Observed {}",
            self.count,
            self.path,
            files.len()
        );
        ensure!(
            !self.attributed || files.iter().all(|(_, f)| f.pid.is_some()),
            "Writer could not be confirmed for {}",
            self.path
        );
        ensure!(
            !self.nonempty || files.iter().all(|(_, f)| f.bytes > 0),
            "Empty output {}",
            self.path
        );
        if let Some(rule) = &self.stable {
            rule.check(
                files.first().and_then(|(_, f)| f.signature.as_ref()),
                &self.path,
            )?;
        }
        if let Some(expected) = &self.hashes {
            ensure!(
                hashes(files).as_ref() == Some(expected),
                "Output files differ from the baseline: {}",
                self.path
            );
        }
        Ok(())
    }
}

pub fn learn(samples: &mut [Sample]) -> Vec<Rule> {
    if samples.len() < 2 || samples.iter().any(|s| s.problem.is_some()) {
        for s in samples {
            s.activity.prune(&RuleIndex::new(&[]))
        }
        return vec![];
    }
    let first = &samples[0].activity.files;
    let fixed: BTreeSet<_> = first
        .keys()
        .filter(|p| samples.iter().all(|s| s.activity.files.contains_key(*p)))
        .cloned()
        .collect();
    let mut specs: Vec<_> = fixed.iter().map(|n| (n.clone(), false)).collect();
    let patterns: BTreeSet<_> = first
        .keys()
        .filter(|n| !fixed.contains(*n))
        .map(|n| shape(n))
        .filter(|n| n.contains('*'))
        .collect();
    specs.extend(patterns.into_iter().map(|p| (p, true)));
    let mut exclusions = BTreeMap::<String, Vec<String>>::new();
    for path in fixed {
        exclusions.entry(shape(&path)).or_default().push(path);
    }
    let candidates: Vec<_> = specs
        .into_iter()
        .map(|(path, pattern)| Rule {
            except: if pattern {
                exclusions.remove(&path).unwrap_or_default()
            } else {
                vec![]
            },
            path,
            pattern,
            count: 0,
            attributed: true,
            nonempty: true,
            hashes: None,
            stable: None,
        })
        .collect();
    let index = RuleIndex::new(&candidates);
    let runs: Vec<_> = samples
        .iter()
        .map(|s| index.group(&s.activity).matched)
        .collect();
    let mut rules = vec![];
    for (i, mut rule) in candidates.into_iter().enumerate() {
        rule.count = runs[0][i].len();
        if rule.count == 0 || runs.iter().any(|g| g[i].len() != rule.count) {
            continue;
        }
        let files = || runs.iter().flat_map(|g| &g[i]);
        rule.attributed = files().all(|(_, f)| f.pid.is_some());
        rule.nonempty = files().all(|(_, f)| f.bytes > 0);
        let measured: Vec<_> = runs.iter().filter_map(|g| hashes(&g[i])).collect();
        if measured.len() >= 2 && measured.iter().all(|m| m == &measured[0]) {
            rule.hashes = measured.into_iter().next();
        } else if rule.count == 1 {
            rule.stable = Signature::learn(files().map(|(_, f)| f.signature.as_ref()));
        }
        rules.push(rule);
    }
    let index = RuleIndex::new(&rules);
    for s in samples {
        s.activity.prune(&index);
    }
    rules
}

#[cfg(test)]
mod tests {
    use super::*;
    fn check(rule: &Rule, a: &Activity) -> Result<()> {
        rule.check(&RuleIndex::new(std::slice::from_ref(rule)).group(a).matched[0])
    }

    fn sample(file: &str, writer: Option<u32>) -> Sample {
        let mut s = Sample::default();
        s.activity.files.insert(
            file.into(),
            Artifact {
                action: Change::Created,
                pid: writer,
                bytes: 5,
                signature: None,
                sha256: Some("same".into()),
                path: PathBuf::new(),
            },
        );
        s
    }

    #[test]
    fn requires_the_same_number_of_files_and_preserves_provenance() {
        let mut a = sample("output/frame1.png", Some(42));
        let b = sample("output/frame2.png", Some(42));
        a.activity
            .files
            .extend(sample("noise", None).activity.files);
        let mut runs = [a, b];
        let rules = learn(&mut runs);
        assert_eq!(rules.len(), 1);
        assert!(!runs[0].activity.files.contains_key("noise"));
        let rule = &rules[0];
        assert_eq!(rule.path, "output/frame*.png");
        assert!(check(rule, &sample("output/frame15.png", None).activity).is_err());
        let mut next = sample("output/frame15.png", Some(77));
        assert!(check(rule, &next.activity).is_ok());
        next.activity
            .files
            .extend(sample("output/frame16.png", Some(77)).activity.files);
        assert!(check(rule, &next.activity).is_err());
    }
    #[test]
    fn a_fixed_filename_is_never_replaced_by_its_numbered_siblings() {
        let mut a = sample("output/frame1.png", None);
        let mut b = sample("output/frame1.png", None);
        a.activity
            .files
            .extend(sample("output/frame2.png", None).activity.files);
        b.activity
            .files
            .extend(sample("output/frame3.png", None).activity.files);
        let rules = learn(&mut [a, b]);
        assert_eq!(rules.len(), 2);
        let next = sample("output/frame4.png", None);
        assert!(!rules.iter().all(|r| check(r, &next.activity).is_ok()));
    }
}
