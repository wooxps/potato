use crate::{
    plan::{self, MIB},
    suite::Report,
};
use anyhow::{Result, ensure};
use std::{fs, path::Path};

const MARK: &str = "<!-- Potato benchmark card -->";

fn svg(r: &Report, title: Option<&str>) -> String {
    let (a, b) = (&r.baseline, &r.current);
    let count = b.cases.len();
    let passed = r.profiles.iter().filter(|t| t.ok()).count();
    let tested = r.profiles.len();
    let n = r
        .workloads
        .iter()
        .filter(|w| !w.regressions.is_empty())
        .count();
    let regressions = format!("{n} workload{} regressed", if n == 1 { "" } else { "s" });
    let label = if !b.ok() {
        "Control failed"
    } else if r.regressed() {
        &regressions
    } else if !r.passed {
        "Failed"
    } else if !r.output_checked {
        "Probe only"
    } else {
        "Passed"
    };
    let accent = if !r.passed || r.regressed() {
        "#b42f1c"
    } else if r.output_checked {
        "#196242"
    } else {
        "#864800"
    };
    let name = title
        .map(|value| {
            value
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        })
        .unwrap_or_else(|| format!("{count} workload{}", if count == 1 { "" } else { "s" }));
    let low = r
        .profiles
        .iter()
        .filter(|p| p.ok())
        .min_by_key(|p| (p.budget.memory_mib, p.budget.cpu_percent))
        .map(|p| {
            format!(
                "{} MiB at {}% CPU",
                p.budget.memory_mib, p.budget.cpu_percent
            )
        })
        .unwrap_or_else(|| "None".into());
    let peak = |n: u64| format!("{:.1} MiB", n as f64 / MIB as f64);
    let compare = !r.same_control && b.ok() && a.peak() > 0;
    let headline = if !b.ok() {
        "Control failed".into()
    } else if compare {
        let change = 100. * (b.peak() as f64 / a.peak() as f64 - 1.);
        if change.abs() < 0.05 {
            "Same peak memory".into()
        } else {
            format!(
                "{:.1}% {} peak memory",
                change.abs(),
                if change > 0. { "more" } else { "less" }
            )
        }
    } else {
        format!("{} peak memory", peak(b.peak()))
    };
    let (left, right, left_value, right_value, before, after) = if compare {
        (
            "Baseline",
            "Current",
            peak(a.peak()),
            peak(b.peak()),
            a.peak(),
            b.peak(),
        )
    } else {
        (
            "Control peak",
            "Control limit",
            peak(b.peak()),
            format!("{} MiB", b.budget.memory_mib),
            b.peak(),
            b.budget.memory_mib as u64 * MIB,
        )
    };
    let width = |n: u64| (745. * n as f64 / before.max(after).max(1) as f64).max(1.);
    let logo = include_str!("../assets/potato.svg");
    let checked = if r.output_checked {
        "Output checks on"
    } else {
        "Partial or no output checks"
    };
    format!(
        r##"{MARK}
<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="630" viewBox="0 0 1200 630">
<title>Potato · {name} · {headline}</title>
<rect width="1200" height="630" fill="#fff8e8"/>
<path fill="#ffc335" d="M0 0h1200v12H0z"/>
<g font-family="Arial, DejaVu Sans, sans-serif" fill="#231b14">
<svg x="35" y="15" width="135" height="135">{logo}</svg>
<text x="185" y="101" font-size="53" font-family="Georgia, DejaVu Serif, serif" font-style="italic" font-weight="700">Potato</text>
<text x="1136" y="92" text-anchor="end" fill="{accent}" font-size="29" font-weight="700">{label}</text>
<text x="64" y="189" font-size="30" fill="#675c4b">{name}</text>
<text x="60" y="267" font-size="68" font-weight="700" letter-spacing="-2">{headline}</text>
<g font-size="24"><text x="64" y="341">{left}</text><text x="64" y="399">{right}</text>
<rect x="245" y="319" width="{}" height="24" rx="6" fill="#d7cbb4"/>
<rect x="245" y="377" width="{}" height="24" rx="6" fill="#ec7624"/>
<g font-weight="700" text-anchor="end"><text x="1136" y="341">{left_value}</text><text x="1136" y="399">{right_value}</text></g></g>
<path stroke="#ddcfb6" stroke-width="2" d="M64 455H1136"/>
<g fill="#675c4b" font-size="22"><text x="64" y="508">Lowest passing limit</text><text x="523" y="508">Profiles passed</text><text x="1136" y="508" text-anchor="end">Verification</text></g>
<g font-size="26" font-weight="700"><text x="64" y="554">{low}</text><text x="523" y="554">{passed} / {tested}</text><text x="1136" y="554" text-anchor="end">{checked}</text></g>
</g></svg>"##,
        width(before),
        width(after)
    )
}

pub fn save(r: &Report, input: &Path, title: Option<&str>) -> Result<()> {
    ensure!(
        title.is_none_or(|s| !s.contains(char::is_control) && s.chars().count() <= 32),
        "Use a card title up to 32 characters"
    );
    let svg = svg(r, title);
    let html = include_str!("card.html").replace("<!--CARD-->", &svg);
    for (ext, content) in [("card.svg", svg), ("card.html", html)] {
        let path = input.with_extension(ext);
        if path.try_exists()? {
            let old = fs::read_to_string(&path)?;
            ensure!(
                old.contains(MARK),
                "Refusing to overwrite {}",
                path.display()
            );
        }
        plan::write(&path, content.as_bytes(), true)?;
    }
    Ok(())
}
