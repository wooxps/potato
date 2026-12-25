#[cfg(not(any(
    all(windows, any(target_arch = "x86", target_pointer_width = "64")),
    all(target_os = "linux", target_pointer_width = "64")
)))]
compile_error!("Potato requires x86 or 64-bit Windows, or 64-bit Linux.");
mod activity;
mod card;
mod conditions;
mod content;
mod demo;
mod diagnose;
mod discovery;
#[cfg(windows)]
mod gui;
#[cfg(target_os = "linux")]
mod gui {
    #[derive(Default)]
    pub struct Probe {
        pub visual: Option<String>,
        pub ready: Option<u64>,
        pub trace: Vec<crate::plan::Click>,
        pub index: usize,
    }
    impl Probe {
        pub fn poll(
            &mut self,
            _: &crate::job::Job,
            _: &crate::plan::Workload,
            _: bool,
            _: u64,
        ) -> anyhow::Result<bool> {
            anyhow::bail!("Desktop recording requires Windows")
        }
    }
}
mod history;
mod insights;
#[cfg(windows)]
mod job;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod job;
mod mcp;
mod outputs;
mod plan;
mod profile;
mod report;
mod runner;
mod signature;
mod suite;
mod timing;
mod trace;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use plan::{Budget, Plan, Stdout, Workload};
use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};
use suite::{Baseline, Engine};

#[derive(Parser)]
#[command(
    version,
    about = "Test a program under memory and CPU limits",
    after_help = "Try potato demo, or potato test -- your-program.exe args..."
)]
struct Cli {
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,
    /// Show the last 4 KiB of stdout and stderr
    #[arg(long, short, global = true)]
    verbose: bool,
    /// Suite file
    #[arg(long, global = true, default_value = "potato.toml")]
    config: PathBuf,
    /// Directory for baselines and reports
    #[arg(long, global = true, default_value = ".potato")]
    state: PathBuf,
    #[command(subcommand)]
    cmd: Action,
}
#[derive(Subcommand)]
enum Action {
    /// List available test commands without running them
    Inspect,
    /// Create a test suite
    Init(Definition),
    /// Record clicks in a desktop app. Press F8 to finish
    Record(Definition),
    /// Run the suite twice or more and save a baseline
    Baseline {
        /// Overwrite the saved baseline
        #[arg(long)]
        replace: bool,
        #[command(flatten)]
        limits: Limits,
    },
    /// Test the suite or a command after --
    Test(Test),
    /// Show the last 100 measurements in this state directory
    History,
    /// Serve local results to MCP clients over stdio
    Mcp {
        /// Let tools run the existing frozen suite
        #[arg(long)]
        allow_test: bool,
    },
    /// Compare buffered and streaming image reads
    Demo,
    /// Rebuild the HTML report from saved JSON
    Report {
        /// Defaults to report.json in the state directory
        file: Option<PathBuf>,
        /// Public title for the share card
        #[arg(long)]
        title: Option<String>,
    },
    #[command(hide = true)]
    Histogram,
}
#[derive(Args, Default)]
struct Definition {
    #[command(flatten)]
    conditions: conditions::Conditions,
    /// Time limit per run, including child processes
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Skip the untimed warmup before each control
    #[arg(long)]
    cold: bool,
    /// Minimum measurements (1 disables adaptive repeats)
    #[arg(long)]
    repeat: Option<u32>,
    /// Control run memory limit in MiB
    #[arg(long)]
    ceiling_mib: Option<u32>,
    /// Require text in stdout (repeatable)
    #[arg(long)]
    expect: Vec<String>,
    /// Check a file under {out} by hash (repeatable)
    #[arg(long)]
    output: Vec<String>,
    /// Only check explicitly declared files
    #[arg(long)]
    declared_only: bool,
    /// Compare the final client area of a Windows app
    #[arg(long, requires = "window_ms")]
    visual: bool,
    /// Match stdout byte for byte
    #[arg(long, conflicts_with = "ignore_stdout")]
    exact: bool,
    /// Skip the full stdout comparison. Keep --expect checks
    #[arg(long)]
    ignore_stdout: bool,
    /// Expand {input} for each matching project file, or use auto for detected samples
    #[arg(long, requires = "command")]
    inputs: Option<String>,
    /// Read stdin from a file and track its hash
    #[arg(long)]
    stdin: Option<String>,
    /// Stop after this many ms with a responsive window
    #[arg(long)]
    window_ms: Option<u64>,
    /// Track a test file or glob relative to the project
    #[arg(long)]
    freeze: Vec<String>,
    /// Command to run after --
    #[arg(last=true,num_args=1..)]
    command: Vec<String>,
}
#[derive(Args)]
struct Test {
    #[command(flatten)]
    def: Definition,
    #[command(flatten)]
    limits: Limits,
    /// Skip extra runs to isolate failed limits
    #[arg(long)]
    no_diagnose: bool,
    /// Require a saved baseline and fail on workload regressions
    #[arg(long)]
    fail_on_regression: bool,
    /// Fail if the reviewed suite or saved baseline is missing
    #[arg(long)]
    require_baseline: bool,
}

#[derive(Args)]
struct Limits {
    /// Decode outputs and run a separate profiling pass on test
    #[arg(long)]
    deep: bool,
    /// Memory limits in MiB, separated by commas
    #[arg(long, value_delimiter = ',')]
    memory: Vec<u32>,
    /// CPU caps (% of host). Use one value or one per memory limit
    #[arg(long, value_delimiter = ',')]
    cpu: Vec<u32>,
    /// Search for the lowest passing limit in MiB steps at fixed CPU
    #[arg(long,value_name="STEP_MIB",conflicts_with_all=["memory","strict"])]
    find_limit: Option<u32>,
    /// Require every profile to pass
    #[arg(long)]
    strict: bool,
    /// Fail if elapsed time exceeds this multiple of the baseline median
    #[arg(long)]
    max_slowdown: Option<f64>,
}

impl Definition {
    fn has_options(&self) -> bool {
        self.cold
            || self.conditions != conditions::Conditions::default()
            || self.timeout_ms.is_some()
            || self.repeat.is_some()
            || self.ceiling_mib.is_some()
            || !self.expect.is_empty()
            || !self.output.is_empty()
            || self.declared_only
            || self.visual
            || self.exact
            || self.ignore_stdout
            || self.inputs.is_some()
            || self.stdin.is_some()
            || self.window_ms.is_some()
            || !self.freeze.is_empty()
    }
    fn build(&self) -> Result<Plan> {
        let mut p = Plan::default();
        let mut count_pattern = None;
        let (name, command) = if self.command.is_empty() {
            let mut found = plan::discover();
            ensure!(
                found.len() == 1,
                "Found {} test runners. Run potato inspect or specify -- PROGRAM ARGS",
                found.len()
            );
            let d = found.remove(0);
            p.freeze = d.freeze;
            count_pattern = d.count_pattern;
            (d.runner, d.command)
        } else {
            (
                Path::new(&self.command[0])
                    .file_name()
                    .context("Missing program")?
                    .to_string_lossy()
                    .to_string(),
                self.command.clone(),
            )
        };
        p.freeze.extend(self.freeze.clone());
        p.timeout_ms = self.timeout_ms.unwrap_or(p.timeout_ms);
        p.repeat = self.repeat.unwrap_or(p.repeat);
        p.cold = self.cold;
        p.ceiling_mib = self.ceiling_mib.unwrap_or(p.ceiling_mib);
        p.fit_defaults();
        let stdout = if self.exact {
            Stdout::Exact
        } else if self.ignore_stdout || count_pattern.is_some() {
            Stdout::Ignore
        } else {
            Stdout::Auto
        };
        let template = Workload {
            name,
            command,
            count_pattern,
            contains: self.expect.clone(),
            outputs: self.output.clone(),
            declared_only: self.declared_only,
            visual: self.visual,
            timeout_ms: None,
            stdout,
            stdin: self.stdin.clone(),
            conditions: (self.conditions != conditions::Conditions::default())
                .then(|| self.conditions.clone()),
            window_ms: self.window_ms,
            ..Workload::default()
        };
        if let Some(pattern) = &self.inputs {
            discovery::expand(&mut p, template, pattern)?
        } else {
            p.workload.push(template)
        }
        p.validate()?;
        Ok(p)
    }
}

impl Limits {
    fn search(&self) -> Option<(u32, u32)> {
        self.find_limit
            .map(|step| (step, self.cpu.first().copied().unwrap_or(100)))
    }
    fn budgets(&self, p: &Plan) -> Result<Vec<Budget>> {
        ensure!(
            self.max_slowdown.is_none_or(|r| r.is_finite() && r >= 1.),
            "max-slowdown must be finite and at least 1"
        );
        if let Some(step) = self.find_limit {
            ensure!(
                (8..=p.ceiling_mib).contains(&step) && self.cpu.len() <= 1,
                "Use an 8 MiB or larger step within ceiling_mib and a single CPU percentage"
            );
            Budget {
                memory_mib: step,
                cpu_percent: self.cpu.first().copied().unwrap_or(100),
            }
            .check(p.ceiling_mib)?;
            return Ok(vec![]);
        }
        if self.memory.is_empty() && self.cpu.is_empty() {
            return Ok(p.profile.clone());
        }
        let n = self.memory.len().max(self.cpu.len());
        ensure!(
            n <= 24
                && [0, 1, n].contains(&self.memory.len())
                && [0, 1, n].contains(&self.cpu.len()),
            "Pair the lists or give a single value for one dimension (up to 24 profiles)"
        );
        let mut v = Vec::new();
        for i in 0..n {
            let budget = Budget {
                memory_mib: self
                    .memory
                    .get(i)
                    .or(self.memory.first())
                    .copied()
                    .unwrap_or(p.ceiling_mib),
                cpu_percent: self.cpu.get(i).or(self.cpu.first()).copied().unwrap_or(100),
            };
            budget.check(p.ceiling_mib)?;
            ensure!(!v.contains(&budget), "Duplicate resource profile");
            v.push(budget);
        }
        Ok(v)
    }
}

fn load_plan(cli: &Cli, d: &Definition) -> Result<Plan> {
    if !d.command.is_empty() {
        return d.build();
    }
    if cli.config.try_exists()? {
        ensure!(
            !d.has_options(),
            "Suite settings are frozen. Edit the suite before baselining or supply an ad hoc command after --"
        );
        return plan::read(&cli.config);
    }
    ensure!(cli.config == Path::new("potato.toml"), "Config not found");
    d.build()
}
fn save_plan(cli: &Cli, mut p: Plan, record: bool) -> Result<()> {
    ensure!(
        !cli.config.try_exists()?,
        "{} already exists. Choose another --config.",
        cli.config.display()
    );
    if record {
        ensure!(p.workload.len() == 1, "Record one workload at a time");
        eprintln!(
            "Use the launched app on test data. Only left clicks are captured. Press F8 in its window to finish and stop the app."
        );
        let (s, clicks) = runner::run(
            &p.workload[0],
            &p.control(),
            &p,
            runner::Mode::Record,
            cli.verbose,
        )?;
        if let Some(reason) = s.problem {
            bail!("Recording failed: {reason}");
        }
        ensure!(
            !clicks.is_empty(),
            "No clicks recorded. Use potato init --window-ms 500 for a window probe."
        );
        p.workload[0].clicks = clicks;
        p.workload[0].window_ms.get_or_insert(500);
        p.validate()?;
    }
    plan::write(&cli.config, toml::to_string_pretty(&p)?.as_bytes(), false)?;
    if cli.json {
        println!("{}", serde_json::to_string(&p)?);
    } else {
        println!(
            "Created {}. Check the workload, then run potato baseline.",
            cli.config.display()
        );
    }
    Ok(())
}
fn lock(state: &Path) -> Result<fs::File> {
    fs::create_dir_all(state)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join("run.lock"))?;
    file.try_lock()
        .context("Potato is already running in this state directory")?;
    Ok(file)
}
fn results_dir(cli: &Cli) -> PathBuf {
    let state = &cli.state;
    let quick = state.join("quick");
    if !cli.config.exists()
        && !state.join("baseline.json").exists()
        && !state.join("report.json").exists()
        && !state.join("history.json").exists()
        && quick.join("report.json").is_file()
    {
        quick
    } else {
        state.clone()
    }
}

fn perform(cli: &Cli) -> Result<bool> {
    let path = cli.state.join("baseline.json");
    match &cli.cmd {
        Action::Mcp { allow_test } => mcp::serve(cli, *allow_test)?,
        Action::History => history::show(&results_dir(cli), cli.json)?,
        Action::Histogram => demo::histogram()?,
        Action::Inspect => {
            let list = plan::discover();
            let ideas = discovery::inspect();
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string(
                        &serde_json::json!({"config":cli.config.exists(),"detected":list,"suggestions":ideas})
                    )?
                );
            } else {
                if cli.config.exists() {
                    println!("Suite: {}", cli.config.display());
                }
                for d in &list {
                    println!("{}   {}", d.runner, d.command.join(" "));
                }
                for e in &ideas.examples {
                    println!("Example   {}   ({})", e.command.join(" "), e.source);
                }
                if !ideas.inputs.is_empty() {
                    println!("Inputs    {} found", ideas.inputs.len());
                    for file in &ideas.inputs {
                        println!("          {file}");
                    }
                    println!("Try       potato init --inputs auto -- PROGRAM '{{input}}'");
                }
                if ideas.partial {
                    println!("Scan incomplete. Use --inputs with a specific glob.");
                }
                if list.is_empty() && ideas.examples.is_empty() && ideas.inputs.is_empty() {
                    println!("No built-in test runner detected. Use potato init -- PROGRAM ARGS");
                }
            }
        }
        Action::Init(d) => save_plan(cli, d.build()?, false)?,
        Action::Record(d) => {
            ensure!(cfg!(windows), "Desktop recording requires Windows");
            ensure!(!d.command.is_empty(), "Use potato record -- app.exe");
            let mut p = d.build()?;
            if d.timeout_ms.is_none() {
                p.timeout_ms = 120000;
            }
            save_plan(cli, p, true)?;
        }
        Action::Baseline { replace, limits } => {
            let _lock = lock(&cli.state)?;
            ensure!(
                *replace || !path.try_exists()?,
                "Reference exists. Use potato test or intentionally replace it with potato baseline --replace"
            );
            ensure!(
                cli.config.try_exists()?,
                "Run potato init first to review and freeze the test command"
            );
            let mut p = plan::read(&cli.config)?;
            for w in &mut p.workload {
                w.deep = limits.deep;
            }
            let engine = Engine {
                plan: &p,
                verbose: cli.verbose,
                quiet: cli.json,
                max_slowdown: limits.max_slowdown,
                diagnose: false,
            };
            let budgets = limits.budgets(&p)?;
            let mut base = engine.baseline(p.frozen()?)?;
            let report =
                engine.test(base.clone(), true, budgets, limits.search(), limits.strict)?;
            base.profiles = report.profiles;
            base.max_slowdown = limits.max_slowdown;
            p.check_config(&cli.config)?;
            plan::write_json(&path, &base, *replace)?;
            if cli.json {
                println!("{}", serde_json::to_string(&base)?);
            } else {
                println!(
                    "Reference saved to {} ({} pinned files).",
                    path.display(),
                    base.frozen.files.len()
                );
            }
        }
        Action::Test(t) => {
            let adhoc = !t.def.command.is_empty() || !cli.config.try_exists()?;
            ensure!(
                !t.def.command.is_empty() || !adhoc || !path.try_exists()?,
                "A baseline exists but the suite is missing. Restore the config before testing"
            );
            let state = if adhoc {
                cli.state.join("quick")
            } else {
                cli.state.clone()
            };
            let _lock = lock(&state)?;
            let mut p = load_plan(cli, &t.def)?;
            let fresh = adhoc || !path.try_exists()?;
            let saved: Option<Baseline> = if fresh {
                None
            } else {
                Some(serde_json::from_slice(&fs::read(&path)?).context("Reading baseline.json")?)
            };
            let deep = t.limits.deep
                || saved.as_ref().is_some_and(|b| {
                    b.reference
                        .cases
                        .iter()
                        .flat_map(|c| &c.runs)
                        .any(|s| s.deep)
                });
            for w in &mut p.workload {
                w.deep = deep;
            }
            let budgets = t.limits.budgets(&p)?;
            let engine = Engine {
                plan: &p,
                verbose: cli.verbose,
                quiet: cli.json,
                max_slowdown: t.limits.max_slowdown,
                diagnose: !t.no_diagnose,
            };
            ensure!(
                !(t.require_baseline || t.fail_on_regression) || !fresh,
                "A saved suite and baseline are required"
            );
            let base = match saved {
                Some(base) => base,
                None => engine.baseline(p.frozen()?)?,
            };
            let pending = (fresh && !adhoc).then(|| base.clone());
            let mut report =
                engine.test(base, fresh, budgets, t.limits.search(), t.limits.strict)?;
            if t.limits.deep {
                crate::profile::run(&p, &mut report, &state, cli.json)?;
            }
            if t.fail_on_regression && report.regressed() {
                report.passed = false;
                report.regression_gate = true;
                report.summary.push_str(" Workload regression detected.");
            }
            if !adhoc {
                p.check_config(&cli.config)?;
                if let Some(mut base) = pending {
                    base.profiles = report.profiles.clone();
                    base.max_slowdown = t.limits.max_slowdown;
                    plan::write_json(&path, &base, false)?;
                }
            }
            report::save(&report, &state, cli.json)?;
            return Ok(report.passed);
        }
        Action::Report { file, title } => {
            let input = file
                .clone()
                .unwrap_or_else(|| results_dir(cli).join("report.json"));
            let output = report::render(&input, title.as_deref())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({"html":output,"card":input.with_extension("card.html"),"svg":input.with_extension("card.svg")})
                );
            } else {
                println!("{}", output.display());
                println!("Card      {}", input.with_extension("card.html").display());
            }
        }
        Action::Demo => {
            let dir = cli.state.join("demo");
            let _lock = lock(&dir)?;
            return demo::run(&std::path::absolute(&dir)?, cli.json, cli.verbose);
        }
    }
    Ok(true)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match perform(&cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({"error":format!("{e:#}"),"passed":false})
                );
            } else {
                eprintln!("Potato stopped. {e:#}");
            }
            ExitCode::from(2)
        }
    }
}
