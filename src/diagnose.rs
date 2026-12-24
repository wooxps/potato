use crate::{
    plan::Budget,
    runner,
    suite::{Engine, Trial},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Probe {
    pub budget: Budget,
    pub passed: bool,
    pub elapsed_ms: u64,
    pub peak_bytes: u64,
    pub problem: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Diagnosis {
    pub budget: Budget,
    pub workload: String,
    pub elapsed_ms: u64,
    pub peak_bytes: u64,
    pub largest_process: Option<crate::trace::Process>,
    pub likely: String,
    pub probes: Vec<Probe>,
}

fn cause(memory: Option<bool>, cpu: Option<bool>) -> &'static str {
    match (memory, cpu) {
        (Some(true), Some(false) | None) => "Likely memory limit",
        (Some(false) | None, Some(true)) => "Likely CPU limit",
        (Some(true), Some(true)) => "Either limit helped",
        (Some(false), Some(false)) => "Neither limit alone resolved it",
        _ => "Cause unclear",
    }
}

impl Engine<'_> {
    pub fn diagnose(&self, trials: &[Trial], reference: &Trial) -> Result<Vec<Diagnosis>> {
        let mut remaining = 4;
        let mut results = vec![];
        for t in trials {
            for (i, c) in t.cases.iter().enumerate() {
                let Some(run) = c.runs.iter().find(|r| r.problem.is_some()) else {
                    continue;
                };
                let mut probes = vec![];
                let mut try_budget = |budget: Budget| -> Result<Option<bool>> {
                    if budget == t.budget {
                        return Ok(None);
                    }
                    let extra;
                    let sample: &[runner::Sample] = if let Some(other) =
                        trials.iter().find(|p| p.budget == budget)
                    {
                        &other.cases[i].runs
                    } else if remaining > 0 {
                        remaining -= 1;
                        let (mut sample, _) = runner::run(
                            &self.plan.workload[i],
                            &budget,
                            self.plan,
                            runner::Mode::Measure,
                            self.verbose,
                        )?;
                        crate::suite::compare(&mut sample, &reference.cases[i], self.max_slowdown);
                        extra = sample;
                        std::slice::from_ref(&extra)
                    } else {
                        return Ok(None);
                    };
                    let Some(r) = sample
                        .iter()
                        .find(|s| s.problem.is_some())
                        .or_else(|| sample.first())
                    else {
                        return Ok(None);
                    };
                    probes.push(Probe {
                        budget,
                        passed: r.problem.is_none(),
                        elapsed_ms: r.elapsed_ms,
                        peak_bytes: r.peak_bytes,
                        problem: r.problem.clone(),
                    });
                    Ok(Some(r.problem.is_none()))
                };
                let memory = try_budget(Budget {
                    memory_mib: self.plan.ceiling_mib,
                    ..t.budget
                })?;
                let cpu = try_budget(Budget {
                    cpu_percent: 100,
                    ..t.budget
                })?;
                results.push(Diagnosis {
                    workload: c.name.clone(),
                    budget: t.budget.clone(),
                    peak_bytes: run.peak_bytes,
                    elapsed_ms: run.elapsed_ms,
                    largest_process: run.trace.processes.iter().max_by_key(|p| p.bytes).cloned(),
                    likely: cause(memory, cpu).into(),
                    probes,
                });
            }
        }
        Ok(results)
    }
}
