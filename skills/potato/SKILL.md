---
name: potato
description: Use Potato to measure a Windows app or Linux command under hard memory and CPU budgets, find its smallest passing workload profile, or optimize code while preserving behavior. Use when asked to run Potato, check low-resource behavior, or meet a performance budget.
---

# Potato

Use the installed `potato.exe` from the project root on 32-bit or 64-bit Windows, or `potato` on Linux with a delegated cgroup v2 subtree. If unavailable, check `$HOME\.cargo\bin\potato.exe` and the Potato checkout's `target\release` directory. The Windows x86 build accepts at most 4,095 MiB per job. Start with `potato inspect --json` and read any existing potato.toml. Discovery suggests commands and inputs without running them.

## Choose evidence before changing code

- Determine the user's actual workload and success criteria. Read relevant code and existing tests. For an optimization request with missing coverage, create a small deterministic test harness using the project's own test framework or a standalone command. Use local synthetic inputs. Keep the harness independent of the implementation.
- Exercise a meaningful result. For a converter, decode an output and assert content and dimensions. For a service, have the harness launch a fresh instance, wait for readiness, check responses, and stop it. For a GUI workflow, use the app's existing automation or a test driver and check a resulting state. Include important negative cases. Show that a broken or missing result would fail.
- Build in release mode outside the measured workload and warm caches consistently. Launch the actual executable directly if the target is app memory. A test runner and its children all count against the same budget. A successful test command could run zero tests. Check the test count. If the only check is responsiveness or exit code, disclose the limited evidence.
- Run trusted, repeatable, non-destructive commands with disposable data. The worker has the caller's file and network permissions. Avoid persistent services, sign-ins, external mutations and live user data. Do not record someone's desktop without a specific request.

## Set up the run

`potato init -- PROGRAM ARGS` writes a starter potato.toml. With a single detected runner, `potato init` can infer the command. Use an existing suite when appropriate. For a separate suite, pass both `--config perf.toml` and `--state .potato/perf` consistently. Commands are argument arrays. Repeat the workload block as needed.

```toml
ceiling_mib = 1024
timeout_ms = 10000
repeat = 3
freeze = ["tests/perf/**", "fixtures/input.png"]

[[workload]]
name = "Render fixture"
command = ["target/release/renderer.exe", "fixtures/input.png", "{out}/result.png"]
outputs = ["result.png"]
stdout = "auto"
```

Use `freeze` for test drivers, fixtures, expected results, and test-only files. Keep changing application code out of these globs. The fresh output directory is available as `{out}` in arguments or as POTATO_OUT. Prefer that folder for disposable files when possible. External file tracking is on by default and requires no app adapter. Inspect cases[].outside and runs[].activity in JSON. Distinguish process-attributed writes from inferred changes. Inference can miss writes or include background activity. A partial capture or inferred write alone cannot establish correctness. Review the learned paths before optimizing. Never expose personal file paths or assume external files are rolled back. Older baselines only cover their original checks. Check whether hashes are present before claiming byte-level verification. A baseline needs at least two measured runs and may take an extra run to confirm an inferred file hash. Declare important deterministic outputs explicitly. If a valid optimization changes the bytes, define a semantic verifier before baselining and use `declared_only = true` for that workload. For deterministic Windows client rendering use the optional `visual = true` with a window probe. Never assume a responsive window proves the task completed. For nondeterministic formats, use semantic assertions in a frozen harness and print a stable summary. Use `contains = ["specific expected result"]` for required stdout and `stdout = "exact"` for deterministic output. A file named in `stdin` is automatically pinned.

Use a separate `verify = ["node", "checks/check.mjs", "{out}"]` for domain-specific acceptance checks outside the timed job. It must fail with a nonzero exit for bad results. It can examine `{out}/.potato-stdout` and files the app created there. Pin its sources and dependencies under `freeze`. A `count_pattern` with a single numeric capture group totals reported test counts, rejecting missing, zero or changed counts. Discovery supplies this for Cargo and pytest.

## Compare multiple inputs

Review `potato inspect --json` for sample inputs and untrusted example commands. To create one workload per file, use `potato init --inputs "fixtures/*" -- PROGRAM "{input}" "{out}/result"` with arguments the app actually supports. Check the generated suite. To probe slow input or retry handling, see the local fixture options in the CLI guide.

## Deep diagnostics

Use `potato baseline --deep` to learn image and JSON checks when establishing a new reference. Use `potato test --deep --json` to collect per-workload hotspots and memory observations. These diagnostic passes repeat the workload. Respect existing checks and side effects. Inspect `deep[].notes` before interpreting results. Symbols and optional profilers affect coverage. Treat sampled private regions as evidence of memory growth only. A shareable SVG and offline PNG exporter are saved alongside the report.

## Measure and improve

1. Verify the starting build and use `potato baseline --memory 256 --cpu 25 --json` with the user's actual limits, or use the existing baseline. Match the limits and slowdown policy across both builds. The baseline includes the original build’s outcome at each measured limit. Record the suite fingerprint and control metrics. Do not silently refresh a broken reference, change checks, weaken the budget, or modify the baseline to get a pass.
2. Run `potato test --memory 256 --cpu 25 --json` for a specific goal. For exploration, use `potato test --find-limit 16 --cpu 25 --json` and confirm the best passing profile separately. A default sweep succeeds if at least one profile passes. Use `--strict` to require every selected profile. Exit 1 means a missed goal, 2 means setup or baseline failure.
3. Check `workloads[]` for individual timing verdicts, memory spikes, lowest passing budgets and regressions. Use sampled process growth to narrow the investigation. Only claim an allocation site when independent evidence confirms it. Use `--fail-on-regression` to enforce the saved baseline in CI. Inspect `diagnoses` and the failing samples’ `trace` data. Check whether relaxing a single limit resolved the failure. If asked to optimize, identify a likely bottleneck using that evidence, make a focused change, rebuild, and repeat the same command. Keep changes only when the behavior checks still pass and the targeted metric improves reproducibly. Check `potato history --json` across iterations (add `--state .potato/quick` for ad hoc results alongside a saved suite) and compare only measurements from the same suite. A timing verdict of `inconclusive` does not establish a speedup. Check run counts and variation. Revert only your own unsuccessful changes. Stop when the goal is met, evidence is unstable, or further gains require a product tradeoff. If only a measurement was requested, leave implementation code untouched.
4. Rerun normal regression tests. Compare the original and current control measurements under the same ceiling. Report the tested workload, verification gaps, lowest passing tested profile, failures, and path to report.html. Job commit differs from working set. CPU is a fraction of total host capacity. Tests cannot prove an entire app will run on a specific computer.
