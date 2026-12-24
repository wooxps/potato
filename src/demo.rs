use crate::{
    plan::{Budget, Plan, Stdout, Workload},
    report,
    suite::Engine,
};
use anyhow::{Result, ensure};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
};

const SIZE: usize = 8192 * 6144;
pub fn histogram() -> Result<()> {
    let stream = Path::new("streaming.mode").exists();
    let mut reader = io::stdin().lock();
    let mut counts = [0u32; 256];
    let mut buf = Vec::new();
    let chunk = if stream { 65536 } else { SIZE };
    buf.try_reserve_exact(chunk)?;
    buf.resize(chunk, 0);
    let mut total = 0;
    while total < SIZE {
        reader.read_exact(&mut buf)?;
        for &px in &buf {
            counts[px as usize] += 1;
        }
        total += chunk;
    }
    let dest = env::var_os("POTATO_OUT").ok_or_else(|| anyhow::anyhow!("Internal benchmark"))?;
    let mut file = io::BufWriter::new(fs::File::create(Path::new(&dest).join("histogram.csv"))?);
    writeln!(file, "intensity,pixels")?;
    for (i, c) in counts.iter().enumerate() {
        writeln!(file, "{i},{c}")?;
    }
    file.flush()?;
    println!("{total} pixels");
    Ok(())
}
pub fn run(state: &Path, json: bool, verbose: bool) -> Result<bool> {
    let temp = tempfile::tempdir()?;
    crate::job::headroom(Some(192), temp.path())?;
    let prev = env::current_dir()?;
    env::set_current_dir(temp.path())?;
    let result = experiment(state, json, verbose);
    env::set_current_dir(prev)?;
    result
}
fn experiment(state: &Path, json: bool, verbose: bool) -> Result<bool> {
    let block: Vec<u8> = (0u32..65536)
        .map(|i| i.wrapping_mul(7919).wrapping_mul(i).rotate_right(9) as u8)
        .collect();
    let mut f = fs::File::create("image.raw")?;
    for _ in 0..(SIZE / block.len()) {
        f.write_all(&block)?;
    }
    drop(f);
    let p = Plan {
        ceiling_mib: 192,
        repeat: 2,
        cold: false,
        timeout_ms: 15000,
        freeze: vec![],
        profile: [(96, 50), (32, 25), (16, 10)]
            .into_iter()
            .map(|(memory_mib, cpu_percent)| Budget {
                memory_mib,
                cpu_percent,
            })
            .collect(),
        workload: vec![Workload {
            name: "48 MiB image histogram".into(),
            command: vec![
                env::current_exe()?.to_string_lossy().into_owned(),
                "histogram".into(),
            ],
            stdout: Stdout::Exact,
            stdin: Some("image.raw".into()),
            contains: vec![format!("{SIZE} pixels")],
            outputs: vec!["histogram.csv".into()],
            ..Workload::default()
        }],
    };
    p.validate()?;
    let engine = Engine {
        plan: &p,
        verbose,
        quiet: json,
        diagnose: true,
        max_slowdown: None,
    };
    if !json {
        eprintln!("Before · Whole image");
    }
    let mut base = engine.baseline(p.frozen()?)?;
    let old = engine.test(base.clone(), true, p.profile.clone(), None, false)?;
    ensure!(old.current.ok(), "Cannot run the original histogram");
    fs::write("streaming.mode", b"read in 64 KiB blocks")?;
    if !json {
        eprintln!("\nAfter · 64 KiB chunks");
    }
    base.profiles = old.profiles;
    let report = engine.test(base, false, p.profile.clone(), None, true)?;
    report::save(&report, state, json)?;
    Ok(report.passed)
}
