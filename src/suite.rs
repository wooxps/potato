use crate::{
    plan::{Budget, Frozen, Plan, Stdout, Workload},
    runner::{self, Sample},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Case {
    pub name: String,
    pub runs: Vec<Sample>,
    pub compare_stdout: bool,
    pub checks: Vec<String>,
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<crate::outputs::Contract>,
    #[serde(default)]
    pub warmups: u32,
    #[serde(default)]
    pub outside: Vec<crate::activity::Rule>,
}
impl Case {
    pub fn ok(&self) -> bool {
        !self.runs.is_empty() && self.runs.iter().all(|r| r.problem.is_none())
    }
    pub fn median(&self, metric: fn(&Sample) -> u64) -> u64 {
        let mut values: Vec<_> = self.runs.iter().map(metric).collect();
        values.sort_unstable();
        let n = values.len();
        if n == 0 {
            return 0;
        }
        values[(n - 1) / 2].midpoint(values[n / 2])
    }
    fn normalize_old_paths(&mut self) {
        for run in &mut self.runs {
            run.files = std::mem::take(&mut run.files)
                .into_iter()
                .map(|(k, v)| (k.replace(std::path::MAIN_SEPARATOR, "/"), v))
                .collect();
        }
    }
    pub fn verified(&self) -> bool {
        !self.checks.is_empty()
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Trial {
    pub budget: Budget,
    pub cases: Vec<Case>,
}
impl Trial {
    pub fn ok(&self) -> bool {
        !self.cases.is_empty() && self.cases.iter().all(Case::ok)
    }
    pub fn peak(&self) -> u64 {
        self.cases
            .iter()
            .flat_map(|c| c.runs.iter())
            .map(|r| r.peak_bytes)
            .max()
            .unwrap_or_default()
    }
    pub fn time(&self) -> u64 {
        self.cases
            .iter()
            .map(|c| c.median(|s| s.elapsed_ms))
            .fold(0, u64::saturating_add)
    }
    pub fn cpu(&self) -> u64 {
        self.cases
            .iter()
            .map(|c| c.median(|s| s.cpu_us))
            .fold(0, u64::saturating_add)
    }
    pub fn passed(&self) -> usize {
        self.cases.iter().filter(|c| c.ok()).count()
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Baseline {
    pub schema: u32,
    pub frozen: Frozen,
    pub reference: Trial,
    #[serde(default)]
    pub profiles: Vec<Trial>,
    #[serde(default)]
    pub max_slowdown: Option<f64>,
}
impl Baseline {
    pub fn check(&self, plan: &Plan, freeze: &Frozen) -> Result<()> {
        ensure!(matches!(self.schema, 1 | 2), "Unsupported baseline version");
        self.frozen.check(freeze)?;
        let t = &self.reference;
        ensure!(
            t.ok() && t.budget == plan.control() && t.cases.len() == plan.workload.len(),
            "Invalid baseline"
        );
        for (w, c) in plan.workload.iter().zip(&t.cases) {
            ensure!(
                c.name == w.name && (plan.repeat.max(2) as usize..=10).contains(&c.runs.len()),
                "Invalid baseline workload"
            );
            let mut derived = c.clone();
            if self.schema == 1 {
                derived.normalize_old_paths();
            }
            establish(&mut derived, w);
            ensure!(
                derived.ok()
                    && derived.checks == c.checks
                    && derived.outside == c.outside
                    && (self.schema == 1 || derived.outputs == c.outputs)
                    && derived.compare_stdout == c.compare_stdout,
                "Invalid reference checks"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deep: Vec<crate::profile::Profile>,
    #[serde(default)]
    pub workloads: Vec<crate::insights::ResultRow>,
    #[serde(default)]
    pub regression_gate: bool,
    pub schema: u32,
    pub engine: String,
    pub workload_hash: String,
    pub baseline: Trial,
    pub current: Trial,
    pub profiles: Vec<Trial>,
    pub previous_profiles: Vec<Trial>,
    pub passed: bool,
    pub output_checked: bool,
    pub same_control: bool,
    pub summary: String,
    pub strict: bool,
    pub search: bool,
    #[serde(default)]
    pub timing: crate::timing::Verdict,
    #[serde(default)]
    pub cpu_timing: crate::timing::Verdict,
    #[serde(default)]
    pub diagnoses: Vec<crate::diagnose::Diagnosis>,
    pub max_slowdown: Option<f64>,
}

fn establish(c: &mut Case, w: &Workload) {
    c.checks.clear();
    c.note = None;
    c.outside = crate::activity::learn(&mut c.runs);
    if !c.outside.is_empty() {
        c.checks
            .push(format!("{} external file checks", c.outside.len()));
    }
    let first = &c.runs[0];
    let stable = c
        .runs
        .iter()
        .all(|r| r.stdout_sha256 == first.stdout_sha256);
    c.compare_stdout = match w.stdout {
        Stdout::Exact => true,
        Stdout::Auto => stable && first.stdout_sha256.is_some(),
        Stdout::Ignore => false,
    };
    let contract = crate::outputs::Contract::learn(&c.runs, w);
    let decoded_stdout = contract
        .as_ref()
        .ok()
        .and_then(|r| r.decoded.get(crate::content::STDOUT))
        .is_some_and(|rule| rule.equivalent());
    if w.stdout == Stdout::Auto && decoded_stdout {
        c.compare_stdout = false;
    }
    if !decoded_stdout && !stable && w.stdout == Stdout::Auto {
        c.note = Some("Baseline stdout varied. Skipped the full stdout comparison.".into());
    }
    if c.compare_stdout && first.stdout_sha256.is_some() {
        c.checks.push("stable stdout".into());
    }
    if let Some(n) = first.reported_count {
        c.checks.push(format!("{n} reported tests"));
    }
    if !w.contains.is_empty() {
        c.checks
            .push(format!("{} stdout assertions", w.contains.len()));
    }
    if !w.verify.is_empty() {
        c.checks.push("external verifier".into());
    }
    if w.visual && first.visual.is_some() {
        c.checks.push("window pixels".into());
    }
    match contract {
        Ok(rules) => {
            for (name, rule) in &rules.decoded {
                let label = if name == crate::content::STDOUT {
                    "stdout"
                } else {
                    name
                };
                c.checks.push(format!("{} · {}", label, rule.label()));
            }
            if rules.binary_stdout.is_some() {
                c.checks
                    .push("Stable size or regions of binary stdout".into());
            }
            if !rules.exact.is_empty() {
                c.checks.push(format!("{} file hashes", rules.exact.len()));
            }
            let variable = rules.nonempty.len() + rules.present.len();
            if !rules.stable.is_empty() {
                c.checks.push(format!(
                    "{} variable outputs with stable size or regions",
                    rules.stable.len()
                ));
            }
            if !rules.patterns.is_empty() {
                c.checks
                    .push(format!("{} filename patterns", rules.patterns.len()));
            }
            if !rules.renamed.is_empty() {
                c.checks.push(format!(
                    "{} hashes across changing filenames",
                    rules.renamed.len()
                ));
            }
            let variable = variable - rules.stable.len();
            if variable > 0 {
                c.checks
                    .push(format!("{variable} variable outputs (presence only)"));
            }
            if !rules.intermittent.is_empty() || variable > 0 {
                let msg = format!(
                    "{} variable files, {} intermittent files. Add a verifier for content.",
                    variable,
                    rules.intermittent.len()
                );
                let previous = c.note.take().unwrap_or_default();
                c.note = Some(format!("{previous} {msg}").trim().into());
            }
            c.outputs = Some(rules);
        }
        Err(e) => c.runs[0].fail(e.to_string()),
    }
    let (first, rest) = c.runs.split_first_mut().unwrap();
    for r in rest {
        if r.reported_count != first.reported_count {
            r.fail("Test count changed across reference runs");
        }
        if w.visual && (r.visual.is_none() || r.visual != first.visual) {
            r.fail("Window pixels varied across baseline runs");
        }
        if c.compare_stdout && r.stdout_sha256 != first.stdout_sha256 {
            r.fail("Exact stdout varied across baseline runs");
        }
    }
}

pub(crate) fn compare(sample: &mut Sample, reference: &Case, max_slowdown: Option<f64>) {
    let first = &reference.runs[0];
    if let Some(rules) = &reference.outputs
        && let Err(e) = rules.compare(first, sample)
    {
        if let Some(reason) = sample
            .problem
            .as_mut()
            .filter(|s| s.starts_with("Verifier failed"))
        {
            reason.push_str(&format!(". {e}"));
        } else {
            sample.fail(e.to_string());
        }
    }
    sample.signatures.clear();
    sample.binary_stdout = None;
    if let Err(e) = sample.activity.compare(&reference.outside) {
        sample.fail(e.to_string());
    }
    if sample.reported_count != first.reported_count {
        sample.fail("Test count differs from the baseline");
    }
    if first.visual != sample.visual {
        sample.fail("Window pixels differ from the baseline");
    }
    if reference.compare_stdout && sample.stdout_sha256 != first.stdout_sha256 {
        sample.fail("Stdout differs from the baseline");
    }
    if let Some(ratio) = max_slowdown {
        let ms = reference.median(|s| s.elapsed_ms).max(1);
        if sample.elapsed_ms as f64 > ms as f64 * ratio {
            sample.fail(format!("Exceeded {ratio:.2}x the baseline of {ms} ms"));
        }
    }
}

pub struct Engine<'a> {
    pub plan: &'a Plan,
    pub verbose: bool,
    pub quiet: bool,
    pub diagnose: bool,
    pub max_slowdown: Option<f64>,
}
impl Engine<'_> {
    fn trial(&self, tag: &str, b: Budget, base: Option<&Trial>) -> Result<Trial> {
        if !self.quiet {
            eprintln!("\n{tag}   {} MiB  /  {}% CPU", b.memory_mib, b.cpu_percent);
        }
        let mut trial = Trial {
            budget: b.clone(),
            cases: Vec::new(),
        };
        for (i, w) in self.plan.workload.iter().enumerate() {
            let reference = base.map(|t| &t.cases[i]);
            let mut case = Case {
                name: w.name.clone(),
                outside: reference.map(|r| r.outside.clone()).unwrap_or_default(),
                outputs: None,
                warmups: 0,
                runs: Vec::new(),
                compare_stdout: reference.is_some_and(|c| c.compare_stdout),
                checks: reference.map(|c| c.checks.clone()).unwrap_or_default(),
                note: reference.and_then(|c| c.note.clone()),
            };
            let control = base.is_none() || tag == "CURRENT";
            let mut minimum = self.plan.repeat as usize;
            if base.is_none() {
                minimum = minimum.max(2);
            }
            let adaptive = self.plan.repeat > 1;
            if adaptive {
                minimum = minimum.max(3);
            }
            let mut warmup = control && !self.plan.cold;
            let mut prior = None;
            loop {
                let mode = if reference.is_none() && case.runs.is_empty() && !warmup {
                    runner::Mode::Discover
                } else {
                    runner::Mode::Measure
                };
                let (mut s, _) = runner::run(w, &b, self.plan, mode, self.verbose)
                    .with_context(|| format!("Running {}", w.name))?;
                if let Some(r) = reference {
                    compare(&mut s, r, if warmup { None } else { self.max_slowdown });
                } else {
                    s.activity.resolve(prior.as_ref());
                    if case.runs.is_empty() {
                        prior = Some(s.activity.clone());
                    } else if minimum == 2 && s.activity.needs_confirmation(&case.runs[0].activity)
                    {
                        minimum = 3;
                    }
                }
                if warmup && s.problem.is_none() {
                    case.warmups += 1;
                    warmup = false;
                    continue;
                }
                let stop = s.problem.is_some();
                case.runs.push(s);
                let n = case.runs.len();
                if stop || (n >= minimum && (!adaptive || n >= 7 || !crate::timing::noisy(&case))) {
                    break;
                }
            }
            if base.is_none() {
                establish(&mut case, w);
            }
            if !self.quiet {
                let label = if case.ok() { "PASS" } else { "FAIL" };
                let reason = case
                    .runs
                    .iter()
                    .find_map(|r| r.problem.as_deref())
                    .unwrap_or("");
                let mib =
                    case.runs.iter().map(|r| r.peak_bytes).max().unwrap_or(0) as f64 / 1048576.;
                eprintln!(
                    "  {label}   {}   {} ms   {mib:.1} MiB   {reason}",
                    case.name,
                    case.median(|s| s.elapsed_ms)
                );
                if base.is_none() {
                    if !case.outside.is_empty() {
                        eprintln!("         {}", case.runs[0].activity.source.label());
                        for rule in case.outside.iter().take(6) {
                            let check = if rule.hashes.is_some() {
                                "hash"
                            } else {
                                "write"
                            };
                            eprintln!("         {check}   {}", rule.path.escape_debug());
                        }
                        if case.outside.len() > 6 {
                            eprintln!("         + {} more", case.outside.len() - 6);
                        }
                    }
                    if case.runs.iter().any(|r| {
                        r.activity.partial
                            || r.activity.source == crate::activity::Source::Unavailable
                    }) {
                        eprintln!("         External file coverage is incomplete.");
                    }
                    if let Some(note) = &case.note {
                        eprintln!("         {note}");
                    }
                    if !case.verified() {
                        eprintln!("         No output checks.");
                    }
                }
            }
            trial.cases.push(case);
        }
        Ok(trial)
    }

    pub fn baseline(&self, frozen: Frozen) -> Result<Baseline> {
        let reference = self.trial("BASELINE", self.plan.control(), None)?;
        if let Some(c) = reference.cases.iter().find(|c| !c.ok()) {
            let issue = c
                .runs
                .iter()
                .find_map(|s| s.problem.as_deref())
                .unwrap_or("Incomplete");
            anyhow::bail!("No usable baseline for {}. {issue}", c.name);
        }
        let baseline = Baseline {
            schema: 2,
            profiles: Vec::new(),
            max_slowdown: None,
            frozen,
            reference,
        };
        baseline.check(self.plan, &self.plan.frozen()?)?;
        Ok(baseline)
    }

    pub fn test(
        &self,
        base: Baseline,
        just_recorded: bool,
        profiles: Vec<Budget>,
        search: Option<(u32, u32)>,
        strict: bool,
    ) -> Result<Report> {
        // A new reference was checked immediately after its last control run.
        if !just_recorded {
            base.check(self.plan, &self.plan.frozen()?)?;
        }
        let mut reference = base.reference;
        if base.schema == 1 {
            for (c, w) in reference.cases.iter_mut().zip(&self.plan.workload) {
                c.normalize_old_paths();
                c.outputs = Some(crate::outputs::Contract::learn(&c.runs, w)?);
                let note = c.note.take().unwrap_or_default();
                c.note = Some(
                    format!("{note} Older baseline. Only declared files were tracked.")
                        .trim()
                        .into(),
                );
            }
        }
        let current = if just_recorded {
            reference.clone()
        } else {
            self.trial("CURRENT", self.plan.control(), Some(&reference))?
        };
        let mut trials = vec![];
        if current.ok() {
            if let Some((step, cpu)) = search {
                // Retest the ceiling here because the control ran at full CPU.
                let mut hi = self.plan.ceiling_mib.div_ceil(step);
                let mut lo = 0;
                let mut next = hi;
                loop {
                    let budget = Budget {
                        memory_mib: (next * step).min(self.plan.ceiling_mib),
                        cpu_percent: cpu,
                    };
                    let t = self.trial("SEARCH", budget, Some(&reference))?;
                    if t.ok() {
                        hi = next;
                    } else {
                        lo = next;
                    }
                    trials.push(t);
                    if hi <= lo + 1 {
                        break;
                    }
                    next = lo + (hi - lo) / 2;
                }
            } else {
                for budget in profiles {
                    trials.push(self.trial("PROFILE", budget, Some(&reference))?);
                }
            }
        }
        base.frozen.check(&self.plan.frozen()?)?;
        let best = trials
            .iter()
            .filter(|t| t.ok())
            .min_by_key(|t| (t.budget.memory_mib, t.budget.cpu_percent));
        let passed = current.ok() && best.is_some() && (!strict || trials.iter().all(Trial::ok));
        let summary = if !current.ok() {
            "Control failed. Skipped limit tests.".into()
        } else if !passed && best.is_some() {
            "A required profile failed.".into()
        } else if let Some(t) = best {
            format!(
                "{}/{} profiles · lowest pass at {} MiB and {}% CPU.",
                trials.iter().filter(|t| t.ok()).count(),
                trials.len(),
                t.budget.memory_mib,
                t.budget.cpu_percent
            )
        } else {
            "No profiles passed.".into()
        };
        let output_checked = reference.cases.iter().all(Case::verified);
        let diagnoses = if self.diagnose && trials.iter().any(|trial| !trial.ok()) {
            let results = self.diagnose(&trials, &reference)?;
            base.frozen.check(&self.plan.frozen()?)?;
            results
        } else {
            vec![]
        };
        let timing = |cpu| {
            if just_recorded {
                crate::timing::Verdict::Unavailable
            } else {
                crate::timing::verdict(&reference, &current, cpu)
            }
        };
        let previous_profiles = if base.schema == 2 && base.max_slowdown == self.max_slowdown {
            base.profiles
                .into_iter()
                .filter(|p| trials.iter().any(|t| t.budget == p.budget))
                .collect()
        } else {
            vec![]
        };
        let mut report = Report {
            deep: vec![],
            workloads: vec![],
            regression_gate: false,
            schema: 1,
            timing: timing(false),
            cpu_timing: timing(true),
            diagnoses,
            engine: format!(
                "potato {} / {}",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS
            ),
            workload_hash: base.frozen.digest,
            baseline: reference,
            current,
            profiles: trials,
            previous_profiles,
            passed,
            output_checked,
            same_control: just_recorded,
            summary,
            strict,
            search: search.is_some(),
            max_slowdown: self.max_slowdown,
        };
        report.analyze();
        Ok(report)
    }
}
