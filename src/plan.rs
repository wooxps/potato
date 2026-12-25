use anyhow::{Context, Result, bail, ensure};
use globset::{Glob, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

pub const MIB: u64 = 1 << 20;
// Windows stores the job limit in a SIZE_T, in bytes.
pub const MAX_MEMORY_MIB: u32 = if cfg!(target_pointer_width = "32") {
    (u32::MAX as u64 / MIB) as u32
} else {
    65_536
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub memory_mib: u32,
    pub cpu_percent: u32,
}
impl Budget {
    pub fn check(&self, ceiling: u32) -> Result<()> {
        ensure!(
            (8..=ceiling).contains(&self.memory_mib),
            "Memory must be between 8 and {ceiling} MiB"
        );
        ensure!(
            (1..=100).contains(&self.cpu_percent),
            "CPU must be between 1 and 100 percent"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Plan {
    pub ceiling_mib: u32,
    pub repeat: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cold: bool,
    pub timeout_ms: u64,
    pub freeze: Vec<String>,
    pub profile: Vec<Budget>,
    pub workload: Vec<Workload>,
}
impl Default for Plan {
    fn default() -> Self {
        Self {
            ceiling_mib: 2048,
            repeat: 2,
            cold: false,
            timeout_ms: 30000,
            freeze: vec![],
            profile: [(1024, 75), (512, 50), (256, 25), (128, 12), (64, 5)]
                .into_iter()
                .map(|(memory_mib, cpu_percent)| Budget {
                    memory_mib,
                    cpu_percent,
                })
                .collect(),
            workload: vec![],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stdout {
    #[default]
    Auto,
    Exact,
    Ignore,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Click {
    pub after_ms: u64,
    pub class: String,
    pub control: String,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Workload {
    #[serde(skip)]
    pub deep: bool,
    #[serde(skip)]
    pub profile: bool,
    #[cfg(windows)]
    #[serde(skip)]
    pub trace_dir: Option<std::path::PathBuf>,
    pub name: String,
    pub command: Vec<String>,
    pub stdout: Stdout,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count_pattern: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contains: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub declared_only: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub visual: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub verify: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<crate::conditions::Conditions>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub clicks: Vec<Click>,
}

impl Plan {
    pub fn fit_defaults(&mut self) {
        self.profile.retain(|b| b.memory_mib <= self.ceiling_mib);
        if self.profile.is_empty() {
            self.profile.push(Budget {
                memory_mib: self.ceiling_mib,
                cpu_percent: 50,
            });
        }
    }
    pub fn control(&self) -> Budget {
        Budget {
            memory_mib: self.ceiling_mib,
            cpu_percent: 100,
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (8..=MAX_MEMORY_MIB).contains(&self.ceiling_mib),
            "Set ceiling_mib between 8 and {MAX_MEMORY_MIB} MiB for this build"
        );
        ensure!((1..=10).contains(&self.repeat), "repeat must be 1 to 10");
        ensure!(
            (1..=24).contains(&self.profile.len()),
            "Use 1 to 24 profiles"
        );
        ensure!(
            (1..=64).contains(&self.workload.len()),
            "Use 1 to 64 workloads"
        );
        ensure!(
            (10..=3_600_000).contains(&self.timeout_ms),
            "Invalid timeout_ms"
        );
        for (i, b) in self.profile.iter().enumerate() {
            b.check(self.ceiling_mib)?;
            ensure!(!self.profile[..i].contains(b), "Duplicate resource profile");
        }
        for (i, w) in self.workload.iter().enumerate() {
            ensure!(
                !w.name.trim().is_empty()
                    && !w.name.contains(char::is_control)
                    && w.name.len() <= 120,
                "Use a short workload name"
            );
            ensure!(
                !self.workload[..i].iter().any(|o| o.name == w.name),
                "Duplicate workload name"
            );
            ensure!(
                w.verify.first().is_none_or(|s| !s.trim().is_empty()),
                "Empty verifier command"
            );
            ensure!(
                w.command.first().is_some_and(|s| !s.trim().is_empty()),
                "Empty command for {}",
                w.name
            );
            ensure!(
                w.contains.iter().all(|s| !s.is_empty()),
                "Empty stdout assertion"
            );
            ensure!(
                w.outputs
                    .iter()
                    .all(|s| relative(Path::new(s)) && !s.contains(':')),
                "Output paths must be relative to the fresh output folder"
            );
            if let Some(c) = &w.conditions {
                c.validate(w.stdin.is_some())?;
            }
            if let Some(file) = &w.stdin {
                ensure!(
                    relative(Path::new(file)),
                    "Use a project-relative stdin file"
                );
            }
            if let Some(pattern) = &w.count_pattern {
                ensure!(
                    pattern.len() <= 4096 && regex::Regex::new(pattern)?.captures_len() == 2,
                    "count_pattern needs one numeric capture group"
                );
            }
            ensure!(
                !w.visual || w.window_ms.is_some(),
                "Visual checks need window_ms"
            );
            #[cfg(not(windows))]
            ensure!(w.window_ms.is_none(), "Desktop checks require Windows");
            let timeout = w.timeout_ms.unwrap_or(self.timeout_ms);
            ensure!(
                (10..=3_600_000).contains(&timeout),
                "Invalid workload timeout"
            );
            ensure!(
                w.window_ms.is_none_or(|t| t > 0 && t < timeout),
                "window_ms must be positive and below timeout"
            );
            ensure!(
                w.clicks.is_empty() || w.window_ms.is_some(),
                "Clicks require window_ms"
            );
            ensure!(
                w.clicks.len() <= 256
                    && w.clicks.iter().all(|c| c.x <= 10000
                        && c.y <= 10000
                        && !c.class.is_empty()
                        && !c.control.is_empty()
                        && c.after_ms <= timeout),
                "Invalid click sequence"
            );
        }
        Ok(())
    }

    fn definition(&self) -> Result<String> {
        Ok(hash(&serde_json::to_vec(self)?))
    }

    pub fn check_config(&self, path: &Path) -> Result<()> {
        ensure!(
            read(path)?.definition()? == self.definition()?,
            "Workload definitions changed during the run"
        );
        Ok(())
    }

    // Pin the tests and their inputs. The program under test can change.
    pub fn frozen(&self) -> Result<Frozen> {
        let mut paths = BTreeMap::new();
        let mut pin = |path: &Path| -> Result<()> {
            if let std::collections::btree_map::Entry::Vacant(slot) = paths.entry(normal(path)) {
                slot.insert(hash_file(path)?);
            }
            Ok(())
        };
        for w in &self.workload {
            for arg in &w.verify {
                let path = Path::new(arg);
                if relative(path) && path.is_file() {
                    pin(path)?;
                }
            }
            if let Some(input) = w.conditions.as_ref().and_then(|c| c.http_file.as_ref()) {
                pin(Path::new(input))?;
            }
            if let Some(input) = &w.stdin {
                pin(Path::new(input))?;
            }
        }

        // Generated suites usually list individual fixtures. Only globs need a tree walk.
        let mut builder = GlobSetBuilder::new();
        let mut patterns = Vec::new();
        let mut selected = BTreeMap::new();
        for raw in &self.freeze {
            ensure!(
                relative(Path::new(raw)),
                "Freeze paths must be project-relative"
            );
            #[cfg(windows)]
            let cleaned = raw.replace('\\', "/");
            #[cfg(not(windows))]
            let cleaned = raw;
            let pattern = cleaned.trim_start_matches("./");
            ensure!(
                relative(Path::new(pattern)),
                "Freeze paths must be project-relative"
            );
            if pattern.contains(['*', '?', '[', '{', '\\']) {
                builder.add(Glob::new(pattern)?);
                patterns.push(raw);
            } else {
                let path = Path::new(pattern);
                let mut current = PathBuf::new();
                for component in path.components() {
                    current.push(component);
                    ensure!(
                        !excluded(&current)
                            && current
                                .symlink_metadata()
                                .is_ok_and(|m| crate::outputs::regular(&m)),
                        "No files matched freeze pattern {raw}"
                    );
                }
                ensure!(path.is_file(), "No files matched freeze pattern {raw}");
                selected.insert(normal(path), path.to_owned());
            }
        }
        if !patterns.is_empty() {
            let matcher = builder.build()?;
            let mut seen = vec![false; patterns.len()];
            let mut matches = Vec::new();
            let entries = WalkDir::new(".")
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| !excluded(e.path()));
            for entry in entries {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let path = entry.path().strip_prefix(".")?;
                let name = normal(path);
                matcher.matches_into(&name, &mut matches);
                if !matches.is_empty() {
                    for &i in &matches {
                        seen[i] = true;
                    }
                    selected.insert(name, path.to_owned());
                    ensure!(
                        selected.len() <= 10000,
                        "Freeze scope too large. Narrow the patterns."
                    );
                }
            }
            for (raw, found) in patterns.iter().zip(seen) {
                ensure!(found, "No files matched freeze pattern {raw}");
            }
        }
        let mut total = 0u64;
        for path in selected.values() {
            total = total.saturating_add(path.metadata()?.len());
            ensure!(
                total <= 512 * MIB,
                "Freeze scope too large. Narrow the patterns."
            );
            pin(path)?;
        }
        ensure!(
            paths.len() <= 10000,
            "Freeze scope too large. Narrow the patterns."
        );
        let definition = self.definition()?;
        let digest = hash(&serde_json::to_vec(&(&definition, &paths))?);
        Ok(Frozen {
            digest,
            definition,
            files: paths,
        })
    }
}

pub fn relative(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}
fn excluded(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some(".git" | ".potato" | "target" | "node_modules" | ".venv" | "__pycache__")
    )
}
fn normal(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Frozen {
    pub definition: String,
    pub files: BTreeMap<String, String>,
    pub digest: String,
}
impl Frozen {
    pub fn check(&self, current: &Frozen) -> Result<()> {
        if self.definition != current.definition {
            bail!(
                "Workload definitions changed. Restore potato.toml or intentionally run potato baseline --replace"
            );
        }
        if self.files != current.files {
            for k in self.files.keys().chain(current.files.keys()) {
                ensure!(
                    self.files.get(k) == current.files.get(k),
                    "Frozen test or fixture changed: {k}"
                );
            }
        }
        ensure!(
            self.digest == current.digest,
            "Baseline fingerprint mismatch"
        );
        Ok(())
    }
}
pub fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
pub fn hash_file(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    let file = fs::File::open(path).with_context(|| format!("Cannot read {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Expected a file: {}", path.display());
    let len = meta.len();
    ensure!(len <= 512 * MIB, "File over 512 MiB: {}", path.display());
    let n = io::copy(&mut file.take(len + 1), &mut h)?;
    ensure!(n == len, "File changed while hashing");
    Ok(format!("{:x}", h.finalize()))
}

pub fn write(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    persist(path, replace, |file| Ok(file.write_all(bytes)?))
}

pub fn write_json(path: &Path, value: &impl Serialize, replace: bool) -> Result<()> {
    persist(path, replace, |file| {
        let mut out = io::BufWriter::with_capacity(64 * 1024, file);
        serde_json::to_writer_pretty(&mut out, value)?;
        out.flush()?;
        Ok(())
    })
}

fn persist(
    path: &Path,
    replace: bool,
    fill: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    fill(tmp.as_file_mut())?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)
            .with_context(|| format!("Cannot create {}. It may already exist.", path.display()))?;
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Plan> {
    let contents =
        fs::read_to_string(path).with_context(|| format!("Reading {}", path.display()))?;
    let table = contents.parse::<toml::Table>()?;
    let defaults = !table.contains_key("profile");
    let mut p: Plan = table.try_into()?;
    if defaults {
        p.fit_defaults();
    }
    p.validate()?;
    Ok(p)
}

#[derive(Serialize, Debug)]
pub struct Discovery {
    pub runner: String,
    pub count_pattern: Option<String>,
    pub command: Vec<String>,
    pub freeze: Vec<String>,
}
pub fn discover() -> Vec<Discovery> {
    let mut found = vec![];
    let file = |s: &str| PathBuf::from(s).is_file();
    let mut add = |runner: &str, cmd: &[&str], patterns: &[(&str, &str)]| {
        let freeze = patterns
            .iter()
            .filter(|(probe, _)| Path::new(probe).exists())
            .map(|(_, pat)| pat.to_string())
            .collect();
        found.push(Discovery {
            count_pattern: match cmd.first() {
                Some(&"cargo") => Some(r"(?m)^test result: ok\. ([0-9]+) passed;".into()),
                _ if cmd.contains(&"pytest") => Some("([0-9]+) passed".into()),
                _ => None,
            },
            runner: runner.into(),
            command: cmd.iter().map(|s| s.to_string()).collect(),
            freeze,
        });
    };
    if file("Cargo.toml") {
        add(
            "Rust tests",
            &[
                "cargo",
                "test",
                "--quiet",
                "--release",
                "--",
                "--test-threads=1",
            ],
            &[("tests", "tests/**")],
        );
    }
    if let Ok(pkg) = fs::read_to_string("package.json")
        && let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&pkg)
        && let Some(script) = pkg["scripts"]["test"].as_str()
        && !script.is_empty()
        && !script.contains("no test specified")
    {
        let bin = if file("pnpm-lock.yaml") {
            "pnpm.cmd"
        } else if file("yarn.lock") {
            "yarn.cmd"
        } else {
            "npm.cmd"
        };
        let bin = if cfg!(windows) {
            bin
        } else {
            bin.trim_end_matches(".cmd")
        };
        add(
            "Node tests",
            &[bin, "test"],
            &[
                ("package.json", "package.json"),
                ("tests", "tests/**"),
                ("test", "test/**"),
            ],
        );
    }
    if file("go.mod") {
        add("Go tests", &["go", "test", "-count=1", "./..."], &[]);
    }
    if file("pytest.ini") || file("pyproject.toml") || file("setup.py") || file("requirements.txt")
    {
        let py = if cfg!(unix) {
            if file(".venv/bin/python") {
                ".venv/bin/python"
            } else {
                "python3"
            }
        } else if file(".venv/Scripts/python.exe") {
            ".venv/Scripts/python.exe"
        } else {
            "python"
        };
        add(
            "Python tests",
            &[py, "-m", "pytest", "-q", "-p", "no:cacheprovider"],
            &[("tests", "tests/**"), ("pytest.ini", "pytest.ini")],
        );
    }
    if file("Makefile")
        && fs::read_to_string("Makefile").is_ok_and(|s| s.lines().any(|l| l.starts_with("test:")))
    {
        add("Make tests", &["make", "test"], &[]);
    }
    if fs::read_dir(".").is_ok_and(|mut d| {
        d.any(|e| {
            e.is_ok_and(|e| {
                matches!(
                    e.path().extension().and_then(|s| s.to_str()),
                    Some("csproj" | "sln" | "slnx")
                )
            })
        })
    }) {
        add(
            ".NET tests",
            &["dotnet", "test", "--no-build", "--configuration", "Release"],
            &[],
        );
    }
    found
}
