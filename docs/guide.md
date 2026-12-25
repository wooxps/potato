# Potato CLI

[README](../README.md) · [Compare builds](#compare-builds) · [File checks](#automatic-file-checks) · [Suites](#write-a-suite) · [Reports](#read-the-results) · [Integrations](integrations.md)

## Try the demo

Run `potato demo` to generate a 48 MiB grayscale image and count the pixels at each intensity. One implementation loads the whole file. The other reads 64 KiB at a time. Both must report the same pixel count and produce identical CSV files. Open `.potato/demo/report.html` to see the results.

To skip installation, use `cargo run --release --locked -- demo` from a source checkout or `.\bin\potato.exe demo` from an extracted Windows package.

The README animation illustrates a separate run with a Rust image processor. An agent changed its read buffer from 48 MiB to 64 KiB between `potato baseline` and `potato test --strict`. The built-in demo includes both versions so you can try the comparison without an agent. Your measurements will vary.

<picture>
  <source media="(max-width: 540px) and (prefers-color-scheme: dark)" srcset="../assets/mobile-dark.png">
  <source media="(max-width: 540px)" srcset="../assets/mobile-light.png">
  <source media="(prefers-color-scheme: dark)" srcset="../assets/report-dark.png">
  <img src="../assets/report-light.png" width="800" alt="Example Windows demo report. Peak memory dropped from 50.62 to 2.48 MiB. The streaming version passed all three limits. Timing was inconclusive.">
</picture>

## Test a command

Everything after `--` belongs to the program. This PowerShell example fails if the command stops printing `ready`.

```powershell
potato test --memory 256 --cpu 25 --expect "ready" -- cmd.exe /d /c "echo ready"
```

Quick runs establish a new reference and write to `.potato/quick/`. They leave a project's saved baseline alone. Commands run multiple times in the current directory. Use test data and commands that can be safely repeated.

| Goal | Options for `potato test` |
| --- | --- |
| Cap memory and leave CPU unrestricted | `--memory 128` |
| Try three limits at the same CPU cap | `--memory 512,256,128 --cpu 25` |
| Require both pairs to pass | `--memory 256,128 --cpu 50,25 --strict` |
| Search in 16 MiB steps | `--find-limit 16 --cpu 25` |
| Fail any measured run over twice the baseline median | `--max-slowdown 2` |

Supply equal-length lists or one value for a whole dimension. CPU alone uses the control memory ceiling. Search assumes lower budgets are harder. Repeat the lowest passing profile on its own to confirm it.

## Compare builds

Start with a working build. This example assumes a renderer that takes a scene file and an output path.

```powershell
potato init --freeze "fixtures/**" --output result.png -- .\bin\renderer.exe fixtures\scene.json "{out}\result.png"
# Review potato.toml before recording the reference.
potato baseline --memory 512,256,128 --cpu 25
```

The control must pass. Failed resource limits are useful, so Potato saves them too. Now change the code, rebuild the same executable and run the same limits.

```powershell
potato test --require-baseline --memory 512,256,128 --cpu 25
Invoke-Item .potato\report.html
potato history
```

The report pairs limits only when the memory, CPU and slowdown policy match. A dash means there’s no comparable measurement.

`potato inspect` reads project markers, documentation examples and sample paths. It never runs those commands. Treat examples as untrusted project text. `potato init` without a command creates a suite when exactly one runner is detected. Discovery covers Cargo, npm, pnpm, Yarn, pytest, Go, .NET and Make. Review the command and build dependencies first. A test runner's overhead, compilation and subprocesses count toward its budget. To measure just the app, build it first and run the release binary directly.

A first `potato test` with a suite creates its baseline if absent. With no suite or explicit command it can run a single detected test runner as a quick check. Use `--config name.toml --state .potato/name` to keep suites separate.

## Test a folder

```powershell
potato inspect
potato init --inputs "fixtures/*" -- .\converter.exe "{input}" "{out}/result"
potato baseline
potato test --fail-on-regression
```

Each input gets its own workload and a pinned hash. The command stays the same across runs. Use `--stdin "{input}"` for standard input or `--http-file "{input}"` for a downloadable fixture. Use `--inputs auto` to pick up files in examples, samples, fixtures, inputs, datasets, corpus and testdata directories. Inspect the generated `potato.toml` before running it. Choose disposable data and pass the input as an argument to a fixed program. Avoid interpolating filenames into shell scripts.

Discovery respects project ignore files and skips hidden folders, symlinks and dependency or build directories. It scans up to eight levels, 10,000 entries for automatic discovery and 50,000 for a glob. A suite can have up to 64 workloads. Use a narrower glob for large collections. The same suggestions appear in the MCP inspect tool.

## Deep mode

```powershell
potato test --deep -- .\my-app.exe sample "{out}/result"
```

For a saved suite, use `potato baseline --deep` to learn content checks. Run `potato test --deep` after a change. A plain `potato test` still enforces checks from a deep baseline. Adding `--deep` to an existing byte-based baseline keeps its original checks. To learn new comparisons, record a separate reviewed baseline.

### What gets checked

Potato inspects stdout and regular files in the private output folder by content. It tries to decode recognized images and compares pixel hashes, dimensions and color type. Auto-discovered single images in supported formats can pass after a compression change. For containers that can hold multiple images, the first decoded image supplements byte checks. Explicit `outputs` and exact stdout still require identical bytes. Unknown formats use the normal hash and region checks. External files stay on the normal file watcher.

For JSON objects and arrays, Potato compares structure, field types and values. Object key order and whitespace can change. With three or more reference runs it keeps stable values and allows changing fields, such as timestamps. Arrays retain their order. Large structures use a whole-document digest. A wrong value that already varies in the baseline can escape detection. Add a verifier for domain rules, metadata or exact numeric representations.

Decoding is bounded. Potato inspects up to 64 private files of at most 16 MiB each, up to 32 MiB total. The decoded pixel budget is 64 MiB per image and 128 MiB per run. JSON parsing covers up to 256 KiB per document. Review the reported checks for actual coverage.

### Where time and memory went

Deep mode runs extra diagnostics after benchmarking. Those measurements stay out of the timing verdicts. The workload can write files again, so use disposable data. See **Deep profile** in the report or `deep[]` in JSON and MCP results.

- **Windows** samples active threads in the job and resolves functions and lines using local symbols. Keep matching PDBs next to binaries. For Rust, enable release debug information and disable symbol stripping in your benchmark build. A private memory region growing during a sample does not identify a heap call. For allocation stacks Potato also attempts a process-specific, circular 64 MiB ETL trace when the Windows Performance Toolkit is installed in its standard location. That capture needs tracing permissions. Open the ETL in Windows Performance Analyzer. Keep traces private.
- **Linux** uses `/usr/bin/valgrind` when installed. Callgrind ranks instruction counts by function and line. Massif reports allocation sites in the peak heap snapshot. Both passes run under the control budget. Instrumentation can exceed tight time or memory limits. Install matching debug symbols for useful names.
- Short tasks can finish before a sample lands. Missing tools, differing diagnostic results and unavailable samples appear in the report. The benchmarks still run.

## Automatic file checks

Potato watches for files created, modified or renamed outside `{out}`. An old file must be written again. Stable contents get a hash check. Changing outputs get a fresh-write and, where appropriate, nonempty check. If names vary across the baseline, Potato can learn a pattern such as `frame-*.png` and check the count and stable hashes. Files that disappear by the end are ignored. A name that stays fixed during measurement remains an exact requirement.

With at least three observations, Potato also learns consistent lengths and stable regions of changing files or binary stdout. It samples eight regions including both ends. For varying lengths, only the end regions qualify. When filenames in `{out}` change, recurring content hashes still have to appear the same number of times. Numbered filenames can also share checks for counts and stable content regions. These checks catch many truncations and substitutions. They cannot establish whether the original output was correct or detect every change in an unchecked region. Use a verifier for content rules.

Expand **External files** in a run. In JSON, see `cases[].outside` for learned rules and `runs[].activity` for observations. Project, temp and home folders are abbreviated. Review filenames before sharing.

- **Windows** uses [file I/O tracing](https://learn.microsoft.com/en-us/windows/win32/etw/fileio) when Windows permits it. Potato filters events against process IDs in the workload's job. There is no driver, service or elevation prompt.
- **Standard Windows sessions** use [directory change notifications](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-readdirectorychangesw) on accessible fixed and removable drive letters. These events cover other apps too and carry no writer ID. Potato filters out changes observed while idle and learns recurring paths. Those checks are labeled **inferred**. Concurrent writes can cause false matches or failures.
- **Linux** watches the project, home, temporary directory and paths in the command with inotify. It also watches user-owned folders up to two levels below the project and temporary directory, subject to a 256-directory limit. Potato samples writable file descriptors in the workload and filters out files still changing after it exits. Writes are inferred. Short writes elsewhere can go undetected.
- **Coverage** is best effort. Network drives, links, inaccessible volumes, independent services and bursts of events can leave gaps. The external watcher limits each run to 4,096 pending paths, 512 surviving files and 128 MiB of hashing. A partial capture gets a warning. An inferred match cannot satisfy a process-attributed requirement. Reports omit file contents.
- **External changes persist**. Potato observes files without restoring them. Your app can overwrite data on each repetition. Use disposable inputs. Use `--declared-only` on an ad hoc command or during initialization to disable automatic discovery. For a saved suite, set `declared_only = true` before baselining.

Older baselines keep their original checks. In v0.3.0, `cold = true` with `repeat = 1` could leave inferred files without a content hash. To learn additional checks, create a fresh baseline on the original build in a new state directory.

## Write a suite

The main command must exit successfully and the process tree must finish before the deadline. A launcher that ignores a child’s error can still exit successfully. Check the child’s output or use a verifier in that case. A window probe must remain responsive. Potato reports basic probes separately when no output check is available.

A baseline can preserve a bug. If a particular result matters, add an independent check. This renderer checks the PNG by hash and runs a separate pixel test.

```toml
ceiling_mib = 1024
repeat = 3
timeout_ms = 15000
freeze = ["fixtures/**", "checks/**"]

[[profile]]
memory_mib = 512
cpu_percent = 50

[[profile]]
memory_mib = 128
cpu_percent = 25

[[workload]]
name = "Render fixture"
command = ["bin/renderer.exe", "fixtures/scene.json", "{out}/result.png"]
outputs = ["result.png"]
stdout = "auto"
verify = ["node.exe", "checks/check-pixels.mjs", "{out}/result.png"]
```

### Files and verifiers

- Add more `[[workload]]` sections for more scenarios. Each gets a fresh temporary folder on every run, passed via `{out}` in arguments and `POTATO_OUT` in the environment. Files there are removed at the end. Files elsewhere are the command's responsibility.
- Potato also scans regular files in the fresh output directory before running a verifier. Stable files must match, changing files must still exist and stay nonempty if they always were, and intermittent paths get a warning. Extra files are allowed. Use `{out}` or `POTATO_OUT` when possible to keep test files separate from real data.
- Links and Windows reparse points are skipped during discovery. Scans stop at 4,096 entries, 1,024 files or 512 MiB total. Set `declared_only = true` or initialize with `--declared-only` to skip discovery and check only the files you list. This also lets a custom verifier judge files that vary across valid implementations.
- `outputs` lists relative, nonempty files whose SHA-256 digests must match the reference. Omit byte checks for nondeterministic formats and validate their decoded contents with a verifier.
- `verify` is an optional separate command. It gets the same output folder and can inspect captured stdout in `{out}/.potato-stdout`. It must exit successfully. It runs under the control ceiling outside the timed workload. Pin its code and inputs.

If valid PNGs can differ in their metadata, set `declared_only = true`, omit the PNG from `outputs` and have the verifier compare decoded pixels.

### Text and test counts

- `stdout = "auto"` compares nonempty stdout if the baseline runs agree. A variable stream gets a warning. Use `"exact"` to reject variability or `"ignore"` to skip the full-stream comparison. `contains = ["expected message"]` always applies. `stdin = "fixtures/sample.txt"` supplies a pinned input file. Environment overrides go in `env = { MODE = "test" }`.
- `count_pattern` accepts a regex with one numeric capture. Potato sums all matches and rejects missing, zero or changed totals. Cargo and pytest discovery supply patterns. A count alone cannot establish which behaviors a test suite covers.

### Pinned inputs

The suite fingerprint covers parsed settings, matching `freeze` files, stdin and project-relative verifier file arguments. Freeze globs skip `.git`, `.potato`, `target`, `node_modules`, `.venv` and `__pycache__`. Keep test files separate from source being optimized. A changed definition or pinned file invalidates the comparison. Use `potato baseline --replace` only when intentionally changing the reference. Review tests embedded in the application separately.

## Record a desktop workflow

```powershell
potato record -- .\bin\app.exe
# Use left clicks in the launched app, then press F8 while it has focus.
potato baseline
potato test --memory 512 --cpu 30
```

The experimental Windows recorder captures left-click locations and timing, window and control classes. It stores neither typed text nor screenshots. F8 stops the launched process tree. Use a disposable session with no unsaved work. Playback uses window messages scoped to that job. It waits for matching classes and a responsive window, then stops the process tree. A layout change can still direct a click to the wrong control. Add a file or verifier check before trusting the result.

For a startup probe alone use `potato test --window-ms 500 -- .\bin\app.exe`. This measures the first responsive window and a short hold period. Apps using custom input handling, drag gestures, elevated or existing single-instance windows may need a dedicated test driver. For an exact Windows visual check, add `visual = true` to a window workload or run `potato test --window-ms 500 --visual -- .\bin\app.exe`. Potato asks the app to draw the final client area into memory and saves only a hash and dimensions. Animated content, scaling changes, GPU surfaces and solid-color windows may produce unstable or unavailable results. Use a verifier for semantic comparisons.

## Slow input and unreliable downloads

```powershell
potato test --stdin fixtures/data --stdin-kib-s 256 -- .\reader.exe
potato test --http-file fixtures/data --http-delay-ms 200 --http-kib-s 128 --http-cut-after 1024 -- .\client.exe "{url}"
```

The first command feeds a pinned file into stdin at 256 KiB/s. The second serves one pinned file on a temporary loopback HTTP endpoint. Use `{url}` or read `POTATO_URL` in the app. A GET must reach the server. With `--http-cut-after`, the first download ends early and a retry can fetch the whole file. Choose a byte count smaller than the file. The server handles one request at a time, up to 64 connections per run. No external service is contacted by the fixture server.

For a saved workload, use e.g. `conditions = { http_file = "fixtures/data", http_kib_s = 128, http_delay_ms = 200, http_cut_after = 1024 }`. Add conditions before recording the baseline. They apply to both controls and all profiles.

- `--upload-kib-s` on Windows sets the [job's outbound bandwidth cap](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_net_rate_control_information). Nested jobs may prevent it.
- Without `--virtual-disk`, `--disk-kib-s` on Linux sets [cgroup v2 io.max](https://docs.kernel.org/admin-guide/cgroup-v2.html#io) for reads and writes on the project's block device. This needs the delegated io controller and a supported device. Cached reads may bypass the device. Windows [doesn't support job I/O rate caps on current versions](https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-setioratecontrolinformationjobobject).
- Startup fails if a requested native cap cannot be set. The portable stdin and fixture options affect only the streams they supply.

## Virtual disk

```powershell
potato test --virtual-disk --http-file fixtures/data --disk-kib-s 512 --disk-latency-ms 30 -- curl.exe -fsS "{disk_url}/input"
```

This starts a disposable, loopback-only WebDAV fixture for each run. It supports a flat directory with simple ASCII filenames, GET including byte ranges, HEAD, PUT with a content length, DELETE and basic PROPFIND. Use `{disk_url}` for HTTP clients. Windows clients with a working WebClient redirector can try `{disk}\input`. When WebClient is unavailable, Windows programs that read a file sequentially in one open can use `{disk_input}`, a local named pipe. Programs that seek, reopen the file or require a regular disk file need a different input method. No services or drivers are installed.

- `--http-file` seeds the read-only file `input` (up to 32 MiB). Output files appear in `{out}/disk/` for verification.
- `--disk-kib-s` paces transfers. `--disk-latency-ms` adds a delay per read or write.
- `--disk-capacity-kib` sets a writable quota up to 32 MiB. Oversized PUTs get HTTP 507.
- `--disk-cut-after 1024` drops the first PUT larger than 1,024 bytes before committing it. A retry can complete.

Only operations through the fixture are simulated. Normal paths and other apps keep using the host disk. For example, a saved workload can set `conditions = { virtual_disk = true, disk_capacity_kib = 512, disk_latency_ms = 20 }`.

## Read the results

Open `report.html` offline. Expand a workload to compare peak memory, elapsed and CPU time and its lowest passing tested budget. A process that grew during the largest sampled memory increase is a lead. Sampling can miss short spikes and cannot locate a source allocation.

Potato flags regressions per workload. An existing control or matching limit can start failing even when the overall suite passes. A slowdown needs at least three measurements on each build, a slower timing verdict and a median increase over both 10% and 2 ms. A memory warning needs three or more runs on each build and every new peak must exceed the previous maximum by both 10% and 1 MiB. Warnings appear in `workloads[].regressions`. Use `potato test --fail-on-regression` to require a saved baseline and exit 1 on a regression. Timing stays inconclusive for noisy runs.

`report.card.svg` is ready to embed. Open `report.card.html` offline to save a PNG. Cards omit file paths, workload names, commands and process names. Use `potato report --title "My application"` to give a card a public name. Inspect it before sharing.

Expand a limit to see individual runs, errors and file hashes. **Run details** shows the control measurements. The first run sets the baseline. Later runs show the changes.

```powershell
potato report                            # Rebuild the saved report
potato report .potato\demo\report.json   # Rebuild the demo report
```

This writes HTML beside the JSON file without running the workload. Check filenames and workload names before sharing. Keep `.potato/` out of Git unless you plan to publish the results.

- `report.json` contains the raw measurements and errors. `badge.svg` shows the lowest passing limit or failure.
- Default sweeps require a passing control and at least one passing selected profile. A partial sweep shows which budgets failed. Use `--strict` to require every selection or specify a single target for CI. A failed current control skips the sweep. Exit codes are **0** for the requested policy passing, **1** for missed targets and **2** for setup or baseline failure.
- `--verbose` prints the tail of each text stream locally. JSON output goes to stdout. Check exit status before using a saved report because setup failures can leave a previous report in place.

`potato history` lists the last 100 measurements in the state directory. Add `--json` to get suite IDs, timestamps, per-limit outcomes and measurements. Set `POTATO_REVISION` to label a run, or use the default `GITHUB_SHA` in CI. Compare entries with the same suite and environment. For ad hoc tests, `potato history` and `potato report` find `.potato/quick` automatically when there is no saved suite or project run. Use `--state .potato/quick` to select it explicitly.

### Measurement rules

- Each control gets one warmup. Successful warmups don’t affect timing. A failed warmup still fails the control. Set `cold = true` in the suite or use `--cold` at initialization to measure cold starts.
- By default, Potato takes at least three measurements. If the elapsed range exceeds 20% of the median and 2 ms, it repeats up to seven times. At five samples it drops the two extremes from the spread calculation only. Set `repeat` to raise the minimum up to ten. Use `repeat = 1` to disable adaptive timing. Learning a baseline still takes at least two measurements. When a file is first seen during measurement, Potato may need a third run to confirm its contents.
- **Inconclusive** means fewer than three measurements, too much variation, or overlapping ranges within 1 ms. CPU time is assessed separately. This is a conservative heuristic. The pass/fail result still follows your checks, deadlines and optional slowdown limit.
- For a failed limit, Potato tries more memory at the same CPU cap and more CPU at the same memory limit. It reuses matching measurements and allows up to four extra runs across the sweep. Treat these as clues. They never change the scored result. Use `--no-diagnose` to skip extra runs.
- Expand a profile and then a run to see observed processes and a timeline. Sampling starts at 25 ms intervals and thins out for long runs. Short-lived processes can be missed. Windows process samples use private bytes. The job’s peak is measured separately. Linux reports resident memory per process and cgroup memory for the group.

## Limits and safety

The 32-bit Windows build accepts a maximum `ceiling_mib` of 4,095 MiB. The 64-bit builds accept up to 65,536 MiB. If the default control run needs more free memory than you have, try `potato test --ceiling-mib 512 -- my-app.exe` with a small workload.

Windows Job Objects cap committed memory for the launched process tree and throttle CPU as a percentage of the host's total capacity. Elapsed time starts when the suspended target is resumed. Peak commit differs from resident memory. Failed allocations can affect the reported high-water mark. CPU time is aggregate process time. These limits approximate resource pressure. Hardware speed, operating system, GPU, storage and network behavior still depend on the host.

Potato sets limits before launching user code, runs workloads sequentially, and terminates the private job on timeout or handle closure. It checks system memory headroom and scratch disk space, uses a 2,048 MiB default control ceiling, and limits each worker to 96 processes and 8 MiB per captured stream. Individual compared files are limited to 512 MiB. Low limits **can crash the tested process**. Use trusted programs and disposable inputs. Programs retain your normal user permissions and can still change data, contact services and use hardware outside the job limits.
