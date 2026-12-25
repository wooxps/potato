use crate::{
    plan::{Budget, MIB},
    suite::{Case, Report, Trial},
    timing::{self, Verdict},
    trace::{Process, Spike},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct Metrics {
    pub passed: bool,
    pub peak_bytes: u64,
    pub elapsed_ms: u64,
    pub cpu_us: u64,
}
impl From<&Case> for Metrics {
    fn from(c: &Case) -> Self {
        Self {
            passed: c.ok(),
            peak_bytes: c
                .runs
                .iter()
                .map(|s| s.peak_bytes)
                .max()
                .unwrap_or_default(),
            elapsed_ms: c.median(|s| s.elapsed_ms),
            cpu_us: c.median(|s| s.cpu_us),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ResultRow {
    pub name: String,
    pub baseline: Metrics,
    pub current: Metrics,
    pub timing: Verdict,
    pub cpu_timing: Verdict,
    pub lowest_pass: Option<Budget>,
    pub spike: Option<Spike>,
    pub top_cpu: Option<Process>,
    pub regressions: Vec<String>,
}

fn grew(old: u64, new: u64, floor: u64) -> bool {
    new.saturating_sub(old) > floor.max(old / 10)
}

fn case(t: &Trial, name: &str) -> Option<bool> {
    t.cases.iter().find(|c| c.name == name).map(Case::ok)
}

impl Report {
    pub fn analyze(&mut self) {
        self.workloads = self
            .current
            .cases
            .iter()
            .filter_map(|now| {
                let old = self.baseline.cases.iter().find(|c| c.name == now.name)?;
                let comparable = !self.same_control && self.current.budget == self.baseline.budget;
                let verdict = |cpu| {
                    if comparable {
                        timing::case(old, now, cpu)
                    } else {
                        Verdict::Unavailable
                    }
                };
                let timing = verdict(false);
                let cpu_timing = verdict(true);
                let baseline = Metrics::from(old);
                let current = Metrics::from(now);
                let mut regressions = Vec::new();
                if comparable && old.ok() {
                    if !now.ok() {
                        regressions.push("Control failed".into());
                    } else {
                        if timing == Verdict::Slower
                            && grew(baseline.elapsed_ms, current.elapsed_ms, 2)
                        {
                            regressions.push("Elapsed time increased".into())
                        }
                        if cpu_timing == Verdict::Slower
                            && grew(baseline.cpu_us, current.cpu_us, 2000)
                        {
                            regressions.push("CPU time increased".into())
                        }
                        if old.runs.len() >= 3
                            && now.runs.len() >= 3
                            && now
                                .runs
                                .iter()
                                .all(|s| grew(baseline.peak_bytes, s.peak_bytes, MIB))
                        {
                            regressions.push("Memory increased".into())
                        }
                    }
                    for prev in &self.previous_profiles {
                        if case(prev, &now.name) == Some(true)
                            && self.profiles.iter().any(|p| {
                                p.budget == prev.budget && case(p, &now.name) == Some(false)
                            })
                        {
                            regressions.push(format!(
                                "Lost {} MiB at {}% CPU",
                                prev.budget.memory_mib, prev.budget.cpu_percent
                            ));
                        }
                    }
                }
                let lowest_pass = self
                    .profiles
                    .iter()
                    .filter(|p| case(p, &now.name) == Some(true))
                    .min_by_key(|p| (p.budget.memory_mib, p.budget.cpu_percent))
                    .map(|p| p.budget.clone());
                let spike = now
                    .runs
                    .iter()
                    .filter_map(|s| s.trace.spike.as_ref())
                    .max_by_key(|s| s.growth_bytes)
                    .cloned();
                let top_cpu = now
                    .runs
                    .iter()
                    .flat_map(|s| &s.trace.processes)
                    .filter(|p| p.cpu_us > 0)
                    .max_by_key(|p| p.cpu_us)
                    .cloned();
                Some(ResultRow {
                    name: now.name.clone(),
                    baseline,
                    current,
                    timing,
                    cpu_timing,
                    lowest_pass,
                    spike,
                    top_cpu,
                    regressions,
                })
            })
            .collect();
    }

    pub fn regressed(&self) -> bool {
        self.workloads.iter().any(|w| !w.regressions.is_empty())
    }
}
