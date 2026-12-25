use crate::{
    Cli, history, plan,
    suite::{Baseline, Report},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Write},
    process::{Command, Stdio},
};

fn tools(run: bool) -> Value {
    let mut items = vec![];
    for (name, description) in [
        (
            "potato_inspect",
            "List test runners, local fixtures and untrusted examples. Review examples before use. Nothing is executed.",
        ),
        (
            "potato_results",
            "Read the last benchmark, verification coverage and failure evidence",
        ),
        ("potato_history", "Read recent optimization measurements"),
    ] {
        items.push(json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":{},"additionalProperties":false}}));
    }
    if run {
        items.push(json!({"name":"potato_test","description":"Run the reviewed, frozen local suite. May execute project code multiple times.",
            "inputSchema":{"type":"object","properties":{
                "deep":{"type":"boolean","description":"Run extra profiling passes"},"memory_mib":{"type":"integer","minimum":8,"maximum":plan::MAX_MEMORY_MIB},
                "cpu_percent":{"type":"integer","minimum":1,"maximum":100}
            },"additionalProperties":false}}));
    }
    json!({"tools":items})
}

fn summary(mut r: Report) -> Value {
    r.analyze();
    let row = |t: &crate::suite::Trial| {
        json!({
            "budget":t.budget,"passed":t.ok(),"peak_bytes":t.peak(),"elapsed_ms":t.time(),
            "workloads":t.cases.iter().map(|c|json!({"name":c.name,"checks":c.checks,"note":c.note,
            "external":c.outside,"conditions":c.runs.first().map(|s|&s.conditions),"watcher":c.runs.first().map(|r|r.activity.source),
            "partial":c.runs.iter().any(|s|s.activity.partial),
                "error":c.runs.iter().find_map(|s|s.problem.as_ref())})).collect::<Vec<_>>()
        })
    };
    json!({"passed":r.passed,"summary":r.summary,"workloads":r.workloads,"deep":r.deep,"output_checked":r.output_checked,"timing":r.timing,
        "baseline":row(&r.baseline),"current":row(&r.current),
        "previous_profiles":r.previous_profiles.iter().map(row).collect::<Vec<_>>(),
        "profiles":r.profiles.iter().map(row).collect::<Vec<_>>(),"diagnoses":r.diagnoses})
}

fn call(cli: &Cli, run: bool, params: &Value) -> Result<Value> {
    let name = params["name"].as_str().context("Missing tool name")?;
    let args = params
        .get("arguments")
        .map(|v| {
            v.as_object()
                .context("Expected an object for tool arguments")
        })
        .transpose()?;
    ensure!(
        name == "potato_test" || args.is_none_or(|a| a.is_empty()),
        "This tool accepts no arguments"
    );
    match name {
        "potato_inspect" => Ok(
            json!({"detected":plan::discover(),"suggestions":crate::discovery::inspect(),"config":cli.config.is_file()}),
        ),
        "potato_history" => Ok(serde_json::to_value(history::read(&crate::results_dir(
            cli,
        ))?)?),
        "potato_results" => Ok(summary(serde_json::from_slice(&fs::read(
            crate::results_dir(cli).join("report.json"),
        )?)?)),
        "potato_test" if run => {
            let plan = plan::read(&cli.config)?;
            let base: Baseline = serde_json::from_slice(
                &fs::read(cli.state.join("baseline.json"))
                    .context("Create a baseline before enabling test runs")?,
            )?;
            base.check(&plan, &plan.frozen()?)?;
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg("--config")
                .arg(&cli.config)
                .arg("--state")
                .arg(&cli.state)
                .args(["test", "--json", "--strict", "--require-baseline"]);
            if let Some(args) = args {
                for (key, value) in args {
                    if key == "deep" {
                        if value.as_bool().context("deep requires a boolean")? {
                            cmd.arg("--deep");
                        }
                        continue;
                    }
                    let flag = match key.as_str() {
                        "memory_mib" => "--memory",
                        "cpu_percent" => "--cpu",
                        _ => bail!("Unknown argument"),
                    };
                    let n = value.as_u64().context("Use integer limits")?;
                    match key.as_str() {
                        "cpu_percent" => ensure!((1..=100).contains(&n), "Invalid CPU limit"),
                        _ => ensure!(
                            (8..=u64::from(plan.ceiling_mib)).contains(&n),
                            "Invalid memory limit"
                        ),
                    }
                    cmd.arg(flag).arg(n.to_string());
                }
            }
            let output = cmd.stdin(Stdio::null()).output()?;
            if !matches!(output.status.code(), Some(0 | 1)) {
                let error: Value = serde_json::from_slice(&output.stdout)
                    .context("Potato test failed to start")?;
                bail!(
                    "{}",
                    error["error"].as_str().unwrap_or("Potato test failed")
                )
            }
            Ok(summary(serde_json::from_slice(&output.stdout)?))
        }
        _ => bail!("Unknown or disabled tool"),
    }
}

fn response(cli: &Cli, run: bool, msg: Value) -> Option<Value> {
    let id = msg.get("id")?;
    let result = match msg["method"].as_str()? {
        "initialize" => json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},
            "serverInfo":{"name":"potato","version":env!("CARGO_PKG_VERSION")}}),
        "ping" => json!({}),
        "tools/list" => tools(run),
        "tools/call" => {
            let (error, text) = match call(cli, run, &msg["params"]) {
                Ok(value) => (false, value.to_string()),
                Err(e) => (true, format!("{e:#}")),
            };
            json!({"isError":error,"content":[{"type":"text","text":text}]})
        }
        _ => {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}}),
            );
        }
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub fn serve(cli: &Cli, run: bool) -> Result<()> {
    if run {
        ensure!(
            cli.config.is_file() && cli.state.join("baseline.json").is_file(),
            "Create a suite and baseline before --allow-test"
        );
    }
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let reply = match serde_json::from_str(&line?) {
            Ok(value) => response(cli, run, value),
            Err(_) => Some(
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            ),
        };
        if let Some(v) = reply {
            writeln!(out, "{v}")?;
            out.flush()?;
        }
    }
    Ok(())
}
