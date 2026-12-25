use crate::{plan::Plan, runner, suite::Report};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{HeapSession, Sampler};
#[cfg(target_os = "linux")]
mod linux;

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub source: String,
    pub hotspots: Vec<Hotspot>,
    pub allocations: Vec<Allocation>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hotspot {
    pub location: String,
    pub weight: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Allocation {
    pub location: String,
    pub bytes: u64,
    pub ms: Option<u64>,
}

pub fn run(plan: &Plan, report: &mut Report, dir: &Path, quiet: bool) -> Result<()> {
    let frozen = plan.frozen()?;
    anyhow::ensure!(
        frozen.digest == report.workload_hash,
        "Inputs changed before profiling"
    );
    for (i, w) in plan.workload.iter().enumerate() {
        if !quiet {
            eprintln!("Profiling   {}", w.name)
        }
        let mut p = Profile {
            name: w.name.clone(),
            ..Profile::default()
        };
        let reference = &report.baseline.cases[i];
        let measure =
            |mut diagnostic: crate::plan::Workload, details: &mut Profile| -> Result<()> {
                diagnostic.declared_only = w.declared_only;
                diagnostic.profile = true;
                let (mut s, _) = runner::run(
                    &diagnostic,
                    &plan.control(),
                    plan,
                    runner::Mode::Measure,
                    false,
                )?;
                if let Some(data) = s.profile.take() {
                    details.hotspots = data.hotspots;
                    details.allocations = data.allocations;
                    details.notes.extend(data.notes);
                }
                crate::suite::compare(&mut s, reference, None);
                if let Some(error) = s.problem {
                    details
                        .notes
                        .push(format!("Diagnostic run differed · {error}"));
                }
                Ok(())
            };
        #[cfg(windows)]
        {
            p.source = "Active thread samples and private memory regions".into();
            let mut diagnostic = w.clone();
            diagnostic.trace_dir = Some(std::path::absolute(dir)?);
            if let Err(e) = measure(diagnostic, &mut p) {
                p.notes.push(format!("{e:#}"))
            }
        }
        #[cfg(target_os = "linux")]
        {
            p.source = "Callgrind instructions and Massif peak heap".into();
            if let Err(e) = linux::run(w, dir, &mut p, measure) {
                p.notes.push(format!("{e:#}"))
            }
        }
        p.hotspots.sort_by_key(|h| std::cmp::Reverse(h.weight));
        p.hotspots.truncate(10);
        p.allocations.sort_by_key(|a| std::cmp::Reverse(a.bytes));
        p.allocations.truncate(10);
        if p.hotspots.is_empty() {
            p.notes.push(
                "No active instruction samples. Short workloads can finish between samples.".into(),
            )
        }
        if !quiet {
            if let Some(h) = p.hotspots.first() {
                eprintln!("  Hotspot   {}", h.location.escape_debug())
            }
            if let Some(a) = p.allocations.first() {
                eprintln!(
                    "  Memory    {:.2} MiB · {}",
                    a.bytes as f64 / crate::plan::MIB as f64,
                    a.location.escape_debug()
                )
            }
            for note in &p.notes {
                eprintln!("  {}", note.escape_debug());
            }
        }
        report.deep.push(p);
        frozen.check(&plan.frozen()?)?;
    }
    Ok(())
}
