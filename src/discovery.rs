use crate::plan::{MIB, Plan, Workload, relative};
use anyhow::{Result, ensure};
use ignore::WalkBuilder;
use serde::Serialize;
use std::{fs, io::Read, path::Path};

#[derive(Default, Serialize)]
pub struct Ideas {
    pub examples: Vec<Example>,
    pub inputs: Vec<String>,
    pub partial: bool,
}

#[derive(Serialize)]
pub struct Example {
    pub source: String,
    pub command: Vec<String>,
}

fn example(line: &str) -> Option<Vec<String>> {
    let raw = line.trim().trim_start_matches("$ ");
    if raw.len() > 256
        || raw.contains([
            '|', '&', ';', '>', '<', '$', '%', '#', '"', '\'', '\u{60}', '=', '{', '}', ':', '@',
        ])
        || raw.contains(char::is_control)
    {
        return None;
    }
    let args: Vec<_> = raw.split_whitespace().map(String::from).collect();
    if !(2..=20).contains(&args.len())
        || args
            .iter()
            .any(|s| s.starts_with('/') || s.contains("..") || s.starts_with('~'))
    {
        return None;
    }
    let program = args[0].as_str();
    if program.starts_with('-')
        || !program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "./_-\\".contains(c))
    {
        return None;
    }
    if args.iter().any(|s| {
        let arg = s.trim_start_matches('-').to_ascii_lowercase();
        [
            "install",
            "uninstall",
            "publish",
            "deploy",
            "delete",
            "remove",
            "clean",
            "login",
            "token",
            "secret",
            "key",
            "password",
            "sudo",
            "rm",
            "rmdir",
            "del",
            "push",
            "upload",
            "reset",
            "force",
        ]
        .contains(&arg.as_str())
            || arg.len() > 100
    }) {
        return None;
    }
    if !args.iter().skip(1).any(|s| {
        s.starts_with('-')
            || s.contains(['.', '/', '\\'])
            || matches!(s.as_str(), "test" | "bench" | "check" | "run" | "smoke")
    }) {
        return None;
    }
    Some(args)
}

impl Ideas {
    fn read_examples(&mut self, path: &Path, source: &str) {
        let Ok(file) = fs::File::open(path) else {
            return;
        };
        let mut text = String::new();
        if file.take(128 * 1024).read_to_string(&mut text).is_err() {
            return;
        }
        let mut block = false;
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("```") || line.starts_with("~~~") {
                block = !block;
            } else if (block || line.starts_with("$ "))
                && let Some(command) = example(line)
                && !self.examples.iter().any(|e| e.command == command)
            {
                self.examples.push(Example {
                    source: format!("{source}:{}", i + 1),
                    command,
                });
                if self.examples.len() >= 24 {
                    break;
                }
            }
        }
    }
}

fn walk() -> ignore::Walk {
    WalkBuilder::new(".")
        .max_depth(Some(8))
        .follow_links(false)
        .parents(false)
        .require_git(false)
        .git_global(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            e.depth() == 0
                || (!name.starts_with('.')
                    && !matches!(
                        name.as_ref(),
                        "node_modules" | "target" | "vendor" | "__pycache__"
                    )
                    && e.path()
                        .symlink_metadata()
                        .is_ok_and(|m| crate::outputs::regular(&m)))
        })
        .build()
}

pub fn inspect() -> Ideas {
    let mut found = Ideas::default();
    let mut documents = 0;
    for (i, item) in walk().enumerate() {
        if i >= 10000 {
            found.partial = true;
            break;
        }
        let Ok(e) = item else {
            found.partial = true;
            continue;
        };
        if !e.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(p) = e.path().strip_prefix(".") else {
            continue;
        };
        let Some(name) = p.to_str() else { continue };
        if name.contains(char::is_control) || name.len() > 240 {
            continue;
        }
        let name = name.replace('\\', "/");
        let lower = name.to_ascii_lowercase();
        let leaf = lower.rsplit('/').next().unwrap_or_default();
        if leaf.starts_with("readme") || lower.starts_with("docs/") {
            if documents < 24 && found.examples.len() < 24 {
                found.read_examples(p, &name);
                documents += 1;
            }
        } else if lower.split('/').any(|s| {
            matches!(
                s,
                "samples" | "fixtures" | "testdata" | "corpus" | "examples" | "inputs" | "datasets"
            )
        }) && e
            .metadata()
            .is_ok_and(|m| m.len() > 0 && m.len() <= 512 * MIB)
        {
            if found.inputs.len() < 64 {
                found.inputs.push(name)
            } else {
                found.partial = true
            }
        }
    }
    found
}

// Expand once, so a generated suite can be reviewed and rerun without rediscovery.
pub fn expand(plan: &mut Plan, template: Workload, pattern: &str) -> Result<()> {
    ensure!(
        template
            .command
            .iter()
            .skip(1)
            .any(|arg| arg.contains("{input}"))
            || template.stdin.as_deref() == Some("{input}")
            || template
                .conditions
                .as_ref()
                .and_then(|c| c.http_file.as_deref())
                == Some("{input}"),
        "Use {{input}} in an argument, --http-file or --stdin"
    );
    ensure!(
        !template.command[0].contains("{input}"),
        "Choose a fixed program"
    );
    let files = if pattern == "auto" {
        inspect().inputs
    } else {
        ensure!(
            relative(Path::new(pattern)),
            "Use a project-relative input glob"
        );
        let glob = globset::Glob::new(pattern.replace('\\', "/").trim_start_matches("./"))?
            .compile_matcher();
        let mut files = Vec::new();
        for (i, item) in walk().enumerate() {
            ensure!(
                i < 50000,
                "Too many project entries. Run from a smaller directory."
            );
            let e = item?;
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = e.path().strip_prefix(".")?;
            if glob.is_match(path) {
                files.push(
                    path.to_str()
                        .ok_or_else(|| anyhow::anyhow!("Non-UTF-8 input"))?
                        .replace('\\', "/"),
                );
                ensure!(files.len() <= 64, "Over 64 inputs. Narrow the glob.");
            }
        }
        files
    };
    ensure!(
        !files.is_empty(),
        "No inputs found. Use a glob like 'samples/*'."
    );
    for (i, file) in files.into_iter().enumerate() {
        ensure!(
            !file.contains(['{', '}']) && !file.contains(char::is_control),
            "Invalid input path"
        );
        let mut w = template.clone();
        w.name = if file.len() <= 120 {
            file.clone()
        } else {
            format!(
                "Input {} · {}",
                i + 1,
                file.chars().take(24).collect::<String>()
            )
        };
        for arg in w.command.iter_mut().skip(1) {
            *arg = arg.replace("{input}", &format!("./{file}"));
        }
        if w.stdin.as_deref() == Some("{input}") {
            w.stdin = Some(file.clone())
        }
        if let Some(c) = &mut w.conditions
            && c.http_file.as_deref() == Some("{input}")
        {
            c.http_file = Some(file.clone())
        }
        plan.freeze.push(globset::escape(&file));
        plan.workload.push(w);
    }
    Ok(())
}
