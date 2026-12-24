# Using Potato with other tools

[README](../README.md) · [CLI guide](guide.md) · [Codex](#codex) · [MCP](#mcp) · [GitHub Actions](#github-actions) · [Linux](#linux)

## Coding agents

Any coding agent with terminal access can use the [Potato CLI](guide.md). Start with [installation](../INSTALL.md). Then open the project you want to test and give the agent a task.

> Use Potato to find out how little memory this app needs. Pick a common task, test it with sample data and tell me what failed first. Leave the code alone for now.

For an optimization, ask the agent to [save a baseline](guide.md#compare-builds) and repeat the same checks after each change. Review what the agent tested. Passing a startup check says little about the rest of the app.

## Codex

On Windows, [install the CLI with the Codex skill](../INSTALL.md#windows) and open a new chat in your project. Mention `$potato` to use the [skill](../skills/potato/SKILL.md).

> Use $potato to reduce this app’s memory use. Test the same task before and after, check the results still match and show me the report.

Potato runs locally. The CLI works offline without a model or API key.

## JSON

Use `--json` for the full report on stdout. Here’s a PowerShell example for a project with a [saved baseline](guide.md#compare-builds).

```powershell
$json = potato test --require-baseline --memory 128 --cpu 25 --json
$code = $LASTEXITCODE
if ($code -eq 2) { throw ($json -join " ") }
$report = $json | ConvertFrom-Json
$report.summary
$report.current.cases | Select-Object name, checks, note
$report.profiles.cases.runs | Where-Object problem | Select-Object problem
```

A command that misses the target still produces a report. Check the exit code before using any files from an earlier run.

| Exit | Meaning |
| --- | --- |
| `0` | The requested policy passed |
| `1` | The current control or a required limit failed |
| `2` | Invalid options, setup error or unusable baseline |

Check `output_checked` and each workload’s `checks` before calling a result correct. An inferred file change or matching test count tells you less than a content check. `timing` and `cpu_timing` compare the controls. Treat `inconclusive` as an unresolved comparison.

## MCP

Start `potato mcp` in the project directory. It uses stdio. By default, clients can inspect the project and read results.

| Tool | Purpose |
| --- | --- |
| `potato_inspect` | List detected test commands without running them |
| `potato_results` | Read the latest comparison, checks and failures |
| `potato_history` | Read recent measurements |
| `potato_test` | Run the saved suite, only with `--allow-test` |

To enable execution, review the suite, create its baseline and start `potato mcp --allow-test`. The test tool accepts only `memory_mib` and `cpu_percent`. It runs in strict mode with your user permissions. Check the returned `passed` field even if the tool call succeeds.

## GitHub Actions

Build the base and head revisions in separate directories on the same runner. Install Potato on the runner and check out the Potato source at `tools/potato`. The composite action lives in `action.yml` at the repo root. Keep the suite, relative executable paths and pinned files identical in both builds.

```yaml
- uses: ./tools/potato
  with:
    phase: baseline
    directory: base
- uses: ./tools/potato
  with:
    phase: test
    directory: head
```

The second step requires the saved baseline and every requested limit to pass. It writes a table to the job summary. Set the same `state` input on both steps to use a different directory under the runner. Use disposable, isolated runners when testing untrusted code.

## Linux

The Linux package runs command-line workloads on x86-64. It was tested on Ubuntu 24.04 under WSL 2. Use a delegated cgroup v2 subtree. The memory, CPU and PID controllers must be active and `memory.peak` and `cgroup.kill` must be available. Set `POTATO_CGROUP` to the absolute path of that subtree. Start Potato in a child group within the delegation. Each workload runs in a separate sibling group. The user running Potato needs permission to create those groups and move the workloads into them.

With that setup, run `./potato demo` from an extracted Linux package or `cargo run --release --locked -- demo` from source. The Linux job in `.github/workflows/ci.yml` shows a disposable runner setup.

Potato refuses to run without resource enforcement. Linux limits each workload to 96 tasks including threads. File detection combines inotify with samples of writable file descriptors. It can miss short-lived writes outside watched directories. Keep baselines separate across machines and operating systems. Desktop recording and visual checks require Windows.
