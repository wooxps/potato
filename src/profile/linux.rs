use super::{Allocation, Hotspot, Profile};
use crate::plan::Workload;
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};

pub fn run(
    w: &Workload,
    dir: &Path,
    p: &mut Profile,
    measure: impl Fn(Workload, &mut Profile) -> Result<()>,
) -> Result<()> {
    let binary = Path::new("/usr/bin/valgrind");
    ensure!(
        binary.is_file(),
        "Install Valgrind to collect function and heap profiles on Linux"
    );
    let scratch = tempfile::tempdir_in(std::path::absolute(dir)?)?;
    for tool in ["callgrind", "massif"] {
        let mut job = w.clone();
        let output = scratch.path().join(tool);
        let mut prefix = vec![
            binary.to_string_lossy().into_owned(),
            format!("--tool={tool}"),
            format!("--{tool}-out-file={}", output.display()),
            "--quiet".into(),
        ];
        if tool == "callgrind" {
            prefix.extend(["--compress-strings=no".into(), "--compress-pos=no".into()]);
        }
        job.command.splice(0..0, prefix);
        measure(job, p)?;
        if !output.is_file() {
            p.notes
                .push(format!("{tool} produced no trace under the control limits"));
            continue;
        }
        let f = File::open(output)?;
        let lines = BufReader::new(f.take(16 << 20))
            .lines()
            .map_while(Result::ok);
        if tool == "callgrind" {
            cpu(lines, p)
        } else {
            heap(lines, p)
        }
    }
    Ok(())
}

fn cpu(lines: impl Iterator<Item = String>, p: &mut Profile) {
    let (mut file, mut function) = (String::new(), String::new());
    let mut costs = HashMap::<String, u64>::new();
    let mut callee = false;
    for line in lines {
        if let Some(f) = line.strip_prefix("fl=") {
            file = f.rsplit('/').next().unwrap_or("").to_string()
        } else if let Some(f) = line.strip_prefix("fn=") {
            function = f.chars().take(180).collect()
        } else if line.starts_with("calls=") {
            callee = true
        } else if line.starts_with(|v: char| v.is_ascii_digit()) {
            if std::mem::take(&mut callee) {
                continue;
            }
            let mut parts = line.split_whitespace();
            if let (Some(n), Some(cost)) = (
                parts.next(),
                parts.next().and_then(|x| x.parse::<u64>().ok()),
            ) && costs.len() < 65536
            {
                let entry = costs.entry(format!("{function} · {file}:{n}")).or_default();
                *entry = entry.saturating_add(cost);
            }
        }
    }
    p.hotspots = costs
        .into_iter()
        .map(|(location, weight)| Hotspot { location, weight })
        .collect();
}

fn heap(lines: impl Iterator<Item = String>, p: &mut Profile) {
    let mut peak = false;
    for line in lines {
        if line.starts_with("snapshot=") {
            peak = false
        }
        if line == "heap_tree=peak" {
            peak = true
        }
        if peak
            && line.starts_with(" n")
            && let Some((_, data)) = line.split_once(": ")
            && let Some((size, frame)) = data.split_once(' ')
            && let Ok(bytes) = size.parse::<u64>()
        {
            p.allocations.push(Allocation {
                bytes,
                location: frame.chars().take(220).collect(),
                ms: None,
            })
        }
    }
}
