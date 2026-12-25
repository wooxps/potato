use crate::{plan, suite::Report};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub timestamp_ms: u128,
    pub suite: String,
    pub revision: Option<String>,
    pub passed: bool,
    pub checked: bool,
    pub peak_bytes: u64,
    pub elapsed_ms: u64,
    pub timing: crate::timing::Verdict,
    #[serde(default)]
    pub regressions: Vec<String>,
    pub limits: Vec<(u32, u32, bool)>,
}

pub fn read(dir: &Path) -> Result<Vec<Entry>> {
    let f = dir.join("history.json");
    if !f.try_exists()? {
        return Ok(vec![]);
    }
    Ok(serde_json::from_slice(&fs::read(f)?)?)
}

pub fn record(dir: &Path, r: &Report) -> Result<()> {
    let mut entries = read(dir)?;
    entries.push(Entry {
        timestamp_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        suite: r.workload_hash.clone(),
        revision: std::env::var("POTATO_REVISION")
            .or_else(|_| std::env::var("GITHUB_SHA"))
            .ok(),
        passed: r.passed,
        checked: r.output_checked,
        peak_bytes: r.current.peak(),
        elapsed_ms: r.current.time(),
        timing: r.timing,
        regressions: r
            .workloads
            .iter()
            .filter(|w| !w.regressions.is_empty())
            .map(|w| w.name.clone())
            .collect(),
        limits: r
            .profiles
            .iter()
            .map(|t| (t.budget.memory_mib, t.budget.cpu_percent, t.ok()))
            .collect(),
    });
    let keep = &entries[entries.len().saturating_sub(100)..];
    plan::write_json(&dir.join("history.json"), &keep, true)
}

pub fn show(dir: &Path, json: bool) -> Result<()> {
    let entries = read(dir)?;
    if json {
        println!("{}", serde_json::to_string(&entries)?);
    } else {
        for (i, e) in entries.iter().enumerate() {
            println!(
                "{:3}  {:4}  {:8.2} MiB  {:7} ms  {:13}  {}",
                i + 1,
                if e.passed { "PASS" } else { "FAIL" },
                e.peak_bytes as f64 / plan::MIB as f64,
                e.elapsed_ms,
                e.timing.label(),
                e.revision.as_deref().unwrap_or("-")
            );
            if !e.regressions.is_empty() {
                println!("       Regressions   {}", e.regressions.join(", "));
            }
        }
        if entries.is_empty() {
            println!("No saved runs in {}", dir.display());
        }
    }
    Ok(())
}
