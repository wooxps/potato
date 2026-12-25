use crate::{
    plan::{self, MIB},
    runner::Sample,
    suite::{Report, Trial},
};
use anyhow::{Context, Result, ensure};
use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

const LOGO: &str = include_str!("../assets/potato.svg");

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / MIB as f64
}

fn icon(path: &str) -> String {
    format!(r#"<svg class="icon" viewBox="0 0 16 16" aria-hidden="true"><path d="{path}"/></svg>"#)
}

fn status(ok: bool) -> &'static str {
    if ok { "good" } else { "bad" }
}

fn mark(state: &str) -> String {
    let symbol = match state {
        "good" => "M5 8l2 2 4-4",
        "warn" => "M5 8h6",
        _ => "M6 6l4 4m0-4-4 4",
    };
    icon(&format!(
        "M14.5 8a6.5 6.5 0 1 1-13 0 6.5 6.5 0 1 1 13 0Z{symbol}"
    ))
}

fn outcome(ok: bool) -> String {
    let state = status(ok);
    let label = if ok { "Pass" } else { "Fail" };
    format!(
        r#"<span class="state {state}">{}{label}</span>"#,
        mark(state)
    )
}

fn title(t: &Trial) -> String {
    if let [single] = t.cases.as_slice() {
        return html(&single.name);
    }
    let prefix = t.cases.first().and_then(|c| c.name.split_once(" · "));
    if let Some((name, _)) = prefix
        && !name.is_empty()
        && t.cases
            .iter()
            .all(|c| c.name.split_once(" · ").is_some_and(|(n, _)| n == name))
    {
        return html(name);
    }
    format!("{} workloads", t.cases.len())
}

fn lowest(trials: &[Trial]) -> Option<&Trial> {
    trials
        .iter()
        .filter(|t| t.ok())
        .min_by_key(|t| (t.budget.memory_mib, t.budget.cpu_percent))
}

fn overview(r: &Report) -> String {
    let total = r.profiles.len();
    let passed = r.profiles.iter().filter(|t| t.ok()).count();
    let (state, label) = if !r.current.ok() {
        ("bad", "Control failed".into())
    } else if r.regression_gate {
        ("bad", "Regression".into())
    } else if !r.passed {
        ("bad", format!("{}/{} failed", total - passed, total))
    } else if passed < total {
        ("warn", format!("{passed}/{total} passed"))
    } else {
        ("good", format!("{passed}/{total} passed"))
    };
    let mut s = format!(
        r#"<div class="row headline"><h1>{}</h1><span class="verdict {state}">{}{label}</span></div>"#,
        title(&r.current),
        mark(state)
    );
    if !r.current.ok() {
        let reason = r
            .current
            .cases
            .iter()
            .flat_map(|c| &c.runs)
            .find_map(|run| run.problem.as_deref())
            .unwrap_or("Incomplete control run");
        let _ = write!(
            s,
            r#"<p class="notice bad">{}</p><p class="subtitle">Limit tests skipped</p>"#,
            html(reason)
        );
    } else if let Some(t) = lowest(&r.profiles) {
        let _ = write!(
            s,
            r#"<p class="subtitle">Lowest passing limit <strong>{} MiB · {}% CPU</strong></p>"#,
            t.budget.memory_mib, t.budget.cpu_percent
        );
    } else {
        s.push_str(r#"<p class="subtitle">No passing limit</p>"#);
    }
    if !r.output_checked {
        let warning = if r.current.cases.iter().any(|c| c.verified()) {
            "Some workloads lack output checks"
        } else {
            "No output checks"
        };
        let _ = write!(s, r#"<p class="notice warn">{warning}</p>"#);
    }
    s
}

fn delta(before: f64, after: f64) -> String {
    if before == after {
        return "0%".into();
    }
    if before == 0. {
        return "—".into();
    }
    let change = (100. * (after / before - 1.)).abs();
    let amount = if change < 0.05 {
        "&lt;0.1".into()
    } else {
        format!("{change:.1}")
    };
    let (state, sign, path) = if after < before {
        ("good", "Down", "M8 2v12m-5-5 5 5 5-5")
    } else {
        ("bad", "Up", "M8 14V2M3 7l5-5 5 5")
    };
    format!(
        r#"<span class="delta {state}" role="img" aria-label="{sign} {amount}%">{}{amount}%</span>"#,
        icon(path)
    )
}

fn performance(r: &Report) -> String {
    let (a, b) = (&r.baseline, &r.current);
    let metrics = [
        ("Peak memory", mib(a.peak()), mib(b.peak()), "MiB", 2),
        ("Elapsed", a.time() as f64, b.time() as f64, "ms", 0),
        (
            "CPU time",
            a.cpu() as f64 / 1000.,
            b.cpu() as f64 / 1000.,
            "ms",
            1,
        ),
    ];
    let mut s = format!(
        r#"<section><div class="row"><h2>Performance</h2><small>At {} MiB · {}% CPU</small></div>"#,
        b.budget.memory_mib, b.budget.cpu_percent
    );
    if r.same_control {
        s.push_str(r#"<dl class="panel single">"#);
        for (name, _, value, unit, digits) in metrics {
            let _ = write!(
                s,
                "<div><dt>{name}</dt><dd>{value:.digits$} {unit}</dd></div>"
            );
        }
        s.push_str("</dl>");
    } else {
        s.push_str(
            r#"<div class="panel"><table class="compare" aria-label="Performance">
            <thead><tr><th>Metric</th><th><i class="key before"></i>Baseline</th>
            <th><i class="key after"></i>Current</th><th>Change</th></tr></thead><tbody>"#,
        );
        for (index, (name, before, after, unit, digits)) in metrics.into_iter().enumerate() {
            let uncertain = match index {
                1 => crate::timing::verdict(a, b, false) == crate::timing::Verdict::Inconclusive,
                2 => crate::timing::verdict(a, b, true) == crate::timing::Verdict::Inconclusive,
                _ => false,
            };
            let max = before.max(after).max(f64::EPSILON);
            let _ = write!(
                s,
                r#"<tr>
                <th scope="row"><div class="measure"><span>{name}</span>
                <div class="chart" aria-hidden="true">
                    <i class="before" style="width:{:.2}%"></i>
                    <i class="after" style="width:{:.2}%"></i>
                </div></div></th>
                <td>{before:.digits$} {unit}</td><td><strong>{after:.digits$} {unit}</strong></td>
                <td>{}</td></tr>"#,
                100. * before / max,
                100. * after / max,
                if uncertain {
                    r#"<span class="uncertain" title="Too few runs, overlapping times or high variation">Inconclusive</span>"#.into()
                } else {
                    delta(before, after)
                }
            );
        }
        s.push_str("</tbody></table></div>");
    }
    s.push_str("</section>");
    s
}

fn check_label(check: &str) -> String {
    match check {
        "stable stdout" => "stdout match".into(),
        "1 stdout assertions" => "1 stdout check".into(),
        "1 external file checks" => "1 external file check".into(),
        "1 file hashes" => "1 file hash".into(),
        "1 reported tests" => "1 reported test".into(),
        other => html(other),
    }
}

fn files(runs: &[Sample]) -> String {
    if runs.iter().all(|r| r.files.is_empty()) {
        return String::new();
    }
    let same = runs.windows(2).all(|pair| pair[0].files == pair[1].files);
    let mut s = String::from("<details class=\"files\"><summary>File hashes (SHA-256)</summary>");
    for (i, run) in runs.iter().enumerate() {
        if !same {
            let _ = write!(s, "<p>Run {}</p>", i + 1);
        }
        for (path, digest) in &run.files {
            let _ = write!(s, "<code>{} · {}</code>", html(path), html(digest));
        }
        if same {
            break;
        }
    }
    s.push_str("</details>");
    s
}

fn activity(runs: &[Sample]) -> String {
    let mut s = String::new();
    for (i, r) in runs.iter().enumerate() {
        if r.trace.processes.is_empty() {
            continue;
        }
        let _ = write!(
            s,
            r#"<details class="files"><summary>Run {} · Processes &amp; timeline</summary>"#,
            i + 1
        );
        if let Some(spike) = &r.trace.spike {
            s.push_str(&spike_text(spike));
        }
        let points = &r.trace.points;
        if points.len() >= 2 {
            let max = points.iter().map(|p| p.bytes).max().unwrap_or(1).max(1) as f64;
            let cpu = points.last().map(|p| p.cpu_us).unwrap_or(1).max(1) as f64;
            let mut memory = String::new();
            let mut work = String::new();
            for p in points {
                let x = 500. * p.ms as f64 / r.elapsed_ms.max(1) as f64;
                let _ = write!(memory, "{x:.1},{:.1} ", 60. - 56. * p.bytes as f64 / max);
                let _ = write!(work, "{x:.1},{:.1} ", 60. - 56. * p.cpu_us as f64 / cpu);
            }
            let _ = write!(
                s,
                r#"<div class="row"><span>Memory · {:.1} MiB max</span><span class="cpu">CPU · {:.1} ms total sampled</span></div>
                <svg viewBox="0 0 500 64" preserveAspectRatio="none" class="spark" aria-label="Memory and cumulative CPU time" role="img">
                <polyline points="{memory}"/><polyline class="cpu" points="{work}"/></svg>
                <div class="row"><span>0 ms</span><span>{} ms</span></div>"#,
                max / MIB as f64,
                cpu / 1000.,
                r.elapsed_ms
            );
        }
        s.push_str(r#"<table class="runs"><thead><tr><th>Process</th><th>PID</th><th>Sampled peak</th><th>CPU</th></tr></thead><tbody>"#);
        for p in &r.trace.processes {
            let _ = write!(
                s,
                "<tr><th>{}</th><td>{}</td><td>{:.1} MiB</td><td>{:.1} ms</td></tr>",
                html(&p.name),
                p.pid,
                mib(p.bytes),
                p.cpu_us as f64 / 1000.
            );
        }
        s.push_str("</tbody></table></details>");
    }
    s
}

fn diagnosis(d: &crate::diagnose::Diagnosis) -> String {
    let mut s = format!(
        r#"<div class="notes"><strong>{}</strong> · {} · {} ms · {:.2} MiB reported peak"#,
        html(&d.likely),
        html(&d.workload),
        d.elapsed_ms,
        mib(d.peak_bytes)
    );
    if d.peak_bytes > u64::from(d.budget.memory_mib) * MIB {
        s.push_str(r#"<p class="muted">The peak can include a rejected allocation.</p>"#);
    }
    if let Some(p) = &d.largest_process {
        let _ = write!(
            s,
            "<p>Largest sampled process · {} · {:.1} MiB</p>",
            html(&p.name),
            mib(p.bytes)
        );
    }
    if !d.probes.is_empty() {
        s.push_str(r#"<div class="probes">"#);
    }
    for p in &d.probes {
        let _ = write!(
            s,
            r#"<div class="row"><span>{} MiB · {}% CPU</span>{}</div>"#,
            p.budget.memory_mib,
            p.budget.cpu_percent,
            outcome(p.passed)
        );
    }
    if !d.probes.is_empty() {
        s.push_str("</div>");
    }
    s.push_str("</div>");
    s
}

fn external(case: &crate::suite::Case) -> String {
    use crate::activity::Source;
    let Some(first) = case.runs.first() else {
        return String::new();
    };
    let partial = case
        .runs
        .iter()
        .any(|s| s.activity.partial || s.activity.source == Source::Unavailable);
    let mut result = String::new();
    if partial {
        result.push_str(r#"<p class="warn">Some file changes may have been missed.</p>"#);
    }
    if case.outside.is_empty() && case.runs.iter().all(|s| s.activity.files.is_empty()) {
        return result;
    }
    let _ = write!(
        result,
        r#"<details class="files outside"><summary>External files</summary><p>{}</p>"#,
        first.activity.source.label()
    );
    if case.outside.iter().any(|r| !r.attributed) {
        result.push_str(r#"<p class="muted">The writer could not be confirmed. Other apps can change these files.</p>"#);
    }
    let index = crate::activity::RuleIndex::new(&case.outside);
    let groups: Vec<_> = case.runs.iter().map(|s| index.group(&s.activity)).collect();
    for (j, rule) in case.outside.iter().enumerate() {
        let check = if rule.hashes.is_some() {
            "Content hash"
        } else if rule.stable.is_some() {
            "Stable size or regions"
        } else if rule.nonempty {
            "Nonempty file"
        } else {
            "Fresh write"
        };
        let mark = if case.outputs.is_some() {
            String::from(r#"<span class="muted">Learned</span>"#)
        } else {
            outcome(groups.iter().all(|g| rule.check(&g.matched[j]).is_ok()))
        };
        let _ = write!(
            result,
            r#"<div class="observed"><div class="row"><strong>{check}</strong>{mark}</div><code>{}</code>"#,
            html(&rule.path)
        );
        for (i, group) in groups.iter().enumerate() {
            for (name, file) in &group.matched[j] {
                let _ = write!(
                    result,
                    "<p>Run {} · {} · {} bytes",
                    i + 1,
                    file.action.label(),
                    file.bytes
                );
                if let Some(pid) = file.pid {
                    let _ = write!(result, " · PID {pid}");
                }
                result.push_str("</p>");
                if rule.pattern {
                    let _ = write!(result, "<code>{}</code>", html(name));
                }
            }
        }
        result.push_str("</div>");
    }
    for (name, item) in groups.iter().flat_map(|g| &g.other) {
        let _ = write!(
            result,
            "<code>{} · {} · observed only</code>",
            html(name),
            item.action.label()
        );
    }
    result.push_str("</details>");
    result
}

fn checks(t: &Trial, label: &str) -> String {
    let mut s = String::from(r#"<div class="notes">"#);
    for c in &t.cases {
        let name = if t.cases.len() == 1 {
            label.into()
        } else if label.is_empty() {
            html(&c.name)
        } else {
            format!("{label} · {}", html(&c.name))
        };
        let state = status(c.ok());
        let _ = write!(
            s,
            r#"<div class="case"><strong class="state {state}">{} {name}</strong>"#,
            mark(state)
        );
        for run in &c.runs {
            if let Some(reason) = &run.problem {
                let _ = write!(s, r#"<p class="bad">{}</p>"#, html(reason));
            }
        }
        let checks = if c.verified() {
            let items = c
                .checks
                .iter()
                .map(|s| check_label(s))
                .collect::<Vec<_>>()
                .join(" · ");
            format!("Checks · {items}")
        } else {
            "No output checks".into()
        };
        let _ = write!(s, r#"<p class="muted">{checks}</p>"#);
        if let Some(run) = c.runs.first()
            && !run.conditions.is_empty()
        {
            let _ = write!(s, "<p>{}</p>", html(&run.conditions.join(" · ")));
        }
        if let Some(note) = &c.note {
            let _ = write!(s, "<p>{}</p>", html(note));
        }

        s.push_str(
            r#"<table class="runs"><thead><tr><th>Run</th><th>Elapsed</th>
            <th>CPU time</th><th>Peak</th><th>Processes</th></tr></thead><tbody>"#,
        );
        for (i, run) in c.runs.iter().enumerate() {
            let _ = write!(
                s,
                r#"<tr><th scope="row">{}</th><td>{} ms</td><td>{:.1} ms</td>
                <td>{:.2} MiB</td><td>{}</td></tr>"#,
                i + 1,
                run.elapsed_ms,
                run.cpu_us as f64 / 1000.,
                mib(run.peak_bytes),
                run.processes
            );
            if let Some(ready) = run.ready_ms {
                let _ = write!(
                    s,
                    r#"<tr><td colspan="5">Window ready in {ready} ms · {} clicks</td></tr>"#,
                    run.clicks
                );
            }
        }
        s.push_str("</tbody></table>");
        s.push_str(&external(c));
        s.push_str(&files(&c.runs));
        s.push_str(&activity(&c.runs));
        if c.warmups > 0 {
            let _ = write!(s, r#"<p class="muted">{} warmup excluded</p>"#, c.warmups);
        }
        s.push_str("</div>");
    }
    s.push_str("</div>");
    s
}

fn limits(r: &Report) -> String {
    let paired = !r.previous_profiles.is_empty();
    let mode = if r.search {
        "Memory search"
    } else if r.profiles.len() == 1 {
        ""
    } else if r.strict {
        "All must pass"
    } else {
        "One pass required"
    };
    let mut s = format!(
        r#"<section><div class="row"><h2>Resource limits</h2><small>{mode}</small></div>
        <div class="panel limits"><div class="limit labels"><span>Memory</span><span>CPU</span>
        <span>Elapsed</span><span>{}</span><span>{}</span></div>"#,
        if paired { "Baseline" } else { "Workloads" },
        if paired { "Current" } else { "Result" }
    );
    for t in &r.profiles {
        let baseline = r.previous_profiles.iter().find(|o| o.budget == t.budget);
        let detail = if paired {
            baseline
                .map(|o| outcome(o.ok()))
                .unwrap_or_else(|| "—".into())
        } else {
            format!("{}/{}", t.passed(), t.cases.len())
        };
        let time = if t.ok() {
            format!("{} ms", t.time())
        } else {
            "—".into()
        };
        let _ = write!(
            s,
            r#"<details><summary class="limit"><strong>{} MiB</strong><span>{}%</span>
            <span>{time}</span><span>{detail}</span>{}</summary>"#,
            t.budget.memory_mib,
            t.budget.cpu_percent,
            outcome(t.ok())
        );
        for d in r.diagnoses.iter().filter(|d| d.budget == t.budget) {
            s.push_str(&diagnosis(d));
        }
        let label = if !paired && t.cases.len() > 1 {
            ""
        } else {
            "Current"
        };
        s.push_str(&checks(t, label));
        if let Some(old) = baseline {
            s.push_str(&checks(old, "Baseline"));
        }
        s.push_str("</details>");
    }
    s.push_str("</div></section>");
    s
}

fn spike_text(s: &crate::trace::Spike) -> String {
    let mut label = format!(
        "Largest sampled rise · +{:.1} MiB at {}–{} ms",
        mib(s.growth_bytes),
        s.from_ms,
        s.to_ms
    );
    if let Some(p) = &s.process {
        let _ = write!(
            label,
            " · {} grew by {:.1} MiB",
            html(&p.name),
            mib(p.bytes)
        );
    }
    format!("<p>{label}</p>")
}

fn workloads(r: &Report) -> String {
    if r.workloads.is_empty() {
        return String::new();
    }
    let mut body = String::from(
        r#"<section><div class="row"><h2>Workloads</h2><small>Control runs</small></div><div class="panel breakdown">"#,
    );
    for w in &r.workloads {
        let (a, b) = (&w.baseline, &w.current);
        let cost = |before: String, now: String| {
            if !b.passed {
                "—".to_string()
            } else if r.same_control {
                now
            } else {
                format!("{before} → {now}")
            }
        };
        let mem = cost(
            format!("{:.1}", mib(a.peak_bytes)),
            format!("{:.1} MiB", mib(b.peak_bytes)),
        );
        let elapsed = cost(a.elapsed_ms.to_string(), format!("{} ms", b.elapsed_ms));
        let cpu = cost(
            format!("{:.1}", a.cpu_us as f64 / 1000.),
            format!("{:.1} ms", b.cpu_us as f64 / 1000.),
        );
        let limit = w.lowest_pass.as_ref().map_or("None".to_string(), |b| {
            format!("{} MiB · {}% CPU", b.memory_mib, b.cpu_percent)
        });
        let label = if !b.passed {
            outcome(false)
        } else if !w.regressions.is_empty() {
            r#"<span class="bad">Regression</span>"#.into()
        } else if r.same_control {
            outcome(true)
        } else {
            w.timing.label().to_string()
        };
        let _ = write!(
            body,
            r#"<details><summary><strong>{}</strong><span>{mem}</span><span>{elapsed}</span><span>{label}</span></summary><div class="notes"><p>Lowest pass · {limit}</p><p>CPU · {cpu} · {}</p>"#,
            html(&w.name),
            w.cpu_timing.label()
        );
        if let Some(spike) = &w.spike {
            body.push_str(&spike_text(spike))
        }
        if let Some(p) = &w.top_cpu {
            let _ = write!(
                body,
                "<p>Most sampled CPU · {} · {:.1} ms</p>",
                html(&p.name),
                p.cpu_us as f64 / 1000.
            );
        }
        body.push_str("</div></details>");
        if !w.regressions.is_empty() {
            let _ = write!(
                body,
                r#"<p class="bad flags">{}</p>"#,
                html(&w.regressions.join(" · "))
            );
        }
    }
    body.push_str("</div></section>");
    body
}

fn deep(r: &Report) -> String {
    if r.deep.is_empty() {
        return String::new();
    }
    let mut s = String::from(
        r#"<section><div class="row"><h2>Deep profile</h2><small>Separate runs · excluded from timing</small></div><div class="panel">"#,
    );
    for p in &r.deep {
        let _ = write!(
            s,
            r#"<div class="notes"><strong>{}</strong><p class="muted">{}</p>"#,
            html(&p.name),
            html(&p.source)
        );
        for h in p.hotspots.iter().take(5) {
            let _ = write!(
                s,
                r#"<div class="row"><code>{}</code><strong>{}</strong></div>"#,
                html(&h.location),
                h.weight
            );
        }
        for a in p.allocations.iter().take(4) {
            let time = a.ms.map(|ms| format!(" at {ms} ms")).unwrap_or_default();
            let _ = write!(
                s,
                r#"<div class="row"><code>{}</code><span>{:.2} MiB{time}</span></div>"#,
                html(&a.location),
                mib(a.bytes)
            );
        }
        for note in &p.notes {
            let _ = write!(s, r#"<p class="muted">{}</p>"#, html(note));
        }
        s.push_str("</div>");
    }
    s.push_str("</div></section>");
    s
}

fn page(r: &Report) -> String {
    let mut body = overview(r);
    if r.current.ok() {
        body.push_str(&performance(r));
    }
    body.push_str(&workloads(r));
    body.push_str(&deep(r));
    if r.current.ok() && !r.profiles.is_empty() {
        body.push_str(&limits(r));
    }
    body.push_str("<footer><details><summary>Run details</summary>");
    body.push_str(&checks(
        &r.current,
        if r.same_control {
            "Control"
        } else {
            "Current control"
        },
    ));
    if !r.same_control {
        body.push_str(&checks(&r.baseline, "Baseline control"));
    }
    body.push_str(
        r#"<div class="notes"><dl class="metadata">
        <dt>Memory</dt><dd>Peak usage for the process tree</dd>
        <dt>Time</dt><dd>Sum of workload medians</dd>
        <dt>CPU limit</dt><dd>Share of total CPU capacity</dd>"#,
    );
    if let Some(ratio) = r.max_slowdown {
        let _ = write!(body, "<dt>Time limit</dt><dd>{ratio}× baseline</dd>");
    }
    body.push_str("</dl>");
    let _ = write!(
        body,
        "<code>{}</code><code>Suite · {}</code></div></details></footer>",
        html(&r.engine),
        html(&r.workload_hash)
    );
    include_str!("report.html")
        .replace("{{VERSION}}", concat!("v", env!("CARGO_PKG_VERSION")))
        .replace("{{LOGO}}", LOGO)
        .replace("{{OFL}}", include_str!("../assets/OFL.txt"))
        .replace(
            "{{GEIST}}",
            include_str!("../assets/geist-latin.woff2.b64").trim(),
        )
        .replace("<!--RESULT-->", &body)
}

pub fn render(input: &Path, title: Option<&str>) -> Result<PathBuf> {
    ensure!(
        input
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json")),
        "Expected a .json report"
    );
    let bytes = fs::read(input)?;
    let mut report: Report = match serde_json::from_slice(&bytes) {
        Ok(report) => report,
        Err(err) => {
            let mut data: serde_json::Value = serde_json::from_slice(&bytes)?;
            // Early reports didn't record whether the control was reused.
            if let Some(fields) = data.as_object_mut()
                && !fields.contains_key("same_control")
            {
                let same = fields.get("baseline") == fields.get("current");
                fields.insert("same_control".into(), same.into());
                serde_json::from_value(data).context("Invalid Potato report")?
            } else {
                return Err(err).context("Invalid Potato report");
            }
        }
    };
    drop(bytes);
    ensure!(report.schema == 1, "Unsupported report version");
    report.analyze();
    let output = input.with_extension("html");
    if output.try_exists()? {
        let existing = fs::read_to_string(&output)?;
        ensure!(
            existing.contains("<title>Potato · Workload report</title>"),
            "Refusing to overwrite {}",
            output.display()
        );
    }
    crate::card::save(&report, input, title)?;
    plan::write(&output, page(&report).as_bytes(), true)?;
    Ok(output)
}

fn badge(r: &Report) -> String {
    let best = lowest(&r.profiles);
    let (label, col) = match best {
        Some(t) if r.passed => {
            let label = format!(
                "{} MiB / {}% CPU",
                t.budget.memory_mib, t.budget.cpu_percent
            );
            if r.output_checked {
                (label, "#176145")
            } else {
                (format!("probe · {label}"), "#775410")
            }
        }
        _ => ("failed".into(), "#9c3324"),
    };
    let width = 91 + label.chars().count() * 7;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="24" role="img" aria-label="Potato workload · {label}">
    <title>Potato workload · {label}</title>
    <rect width="100%" height="24" rx="5" fill="{col}"/><path fill="#24251e" d="M5 0H78V24H5Q0 24 0 19V5Q0 0 5 0"/>
    <svg x="3" width="24" height="24">{LOGO}</svg>
    <g font-size="12" fill="white" font-family="Verdana,Arial,sans-serif"><text x="30" y="16" font-weight="bold">Potato</text><text x="86" y="16">{label}</text></g></svg>"##
    )
}
pub fn save(r: &Report, dir: &Path, json: bool) -> Result<()> {
    plan::write_json(&dir.join("report.json"), r, true)?;
    plan::write(&dir.join("report.html"), page(r).as_bytes(), true)?;
    plan::write(&dir.join("badge.svg"), badge(r).as_bytes(), true)?;
    crate::card::save(r, &dir.join("report.json"), None)?;
    crate::history::record(dir, r)?;
    if json {
        println!("{}", serde_json::to_string(r)?);
    } else {
        let verdict = if r.passed { "PASS" } else { "FAIL" };
        println!("\n{verdict}   {}", r.summary);
        let (a, b) = (&r.baseline, &r.current);
        if r.same_control {
            println!("Control   {:.2} MiB · {} ms", mib(b.peak()), b.time());
        } else if b.ok() {
            println!("Peak      {:.2} -> {:.2} MiB", mib(a.peak()), mib(b.peak()));
            println!(
                "Elapsed   {} -> {} ms ({})",
                a.time(),
                b.time(),
                r.timing.label()
            );
        }
        for w in &r.workloads {
            if !r.same_control && w.current.passed {
                println!(
                    "  {}   {:.1} -> {:.1} MiB   {} -> {} ms ({})",
                    w.name,
                    mib(w.baseline.peak_bytes),
                    mib(w.current.peak_bytes),
                    w.baseline.elapsed_ms,
                    w.current.elapsed_ms,
                    w.timing.label()
                );
            }
            for problem in &w.regressions {
                println!("  Regression   {}   {problem}", w.name)
            }
            if let Some(spike) = &w.spike
                && let Some(p) = &spike.process
            {
                println!(
                    "  {}   {} grew {:.1} MiB at {}-{} ms",
                    w.name,
                    p.name.escape_debug(),
                    mib(p.bytes),
                    spike.from_ms,
                    spike.to_ms
                );
            }
        }
        for d in &r.diagnoses {
            println!(
                "{} MiB / {}% CPU   {} · {} · {} ms",
                d.budget.memory_mib, d.budget.cpu_percent, d.likely, d.workload, d.elapsed_ms
            );
        }
        if !r.output_checked {
            println!("Check output coverage in the report.");
        }
        println!("Report    {}", dir.join("report.html").display());
        println!("Card      {}", dir.join("report.card.html").display());
    }
    Ok(())
}
