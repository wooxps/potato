# Install Potato

[Windows](#windows) · [Linux](#linux) · [Verify the install](#verify-the-install) · [README](README.md)

## For coding agents

Install Potato for the current user. The demo generates its own input, so you can verify the install without running or changing the user’s project.

1. Check the operating system and whether `potato --version` already identifies Potato. If a working copy is installed, [verify it](#verify-the-install). If another program uses that name, report the conflict before replacing it.
2. Use a local package that matches the operating system and architecture, or look in [Potato releases](https://github.com/wooxps/potato/releases). On 32-bit Windows, use the x86 ZIP. If building from source, use an existing checkout or clone into a separate tools directory outside the user’s project.

   ```sh
   git clone https://github.com/wooxps/potato.git
   cd potato
   ```

3. Follow the platform instructions below. In Codex on Windows, include the skill unless the user wants only the CLI. Other agents can use the CLI directly. Leave MCP and project configuration alone.
4. Verify the install and show the user the version and report path. If a prerequisite is missing, explain which one. Don’t change system policies or request administrator access to run the demo.

## Windows

On Windows 10 or later, pick the ZIP for your operating system. In PowerShell, run `[Environment]::Is64BitOperatingSystem` if you’re unsure.

| PowerShell result | Windows | ZIP |
| --- | --- | --- |
| `True` | 64-bit (x64) | `potato-windows-x86_64.zip` |
| `False` | 32-bit (x86) | `potato-windows-x86.zip` |

**Run without installing** by extracting the ZIP and running `.\bin\potato.exe demo` from that folder. This also works when PowerShell blocks scripts. Leave the execution policy unchanged.

**Install for your user account** with one of these commands from the extracted folder or source checkout. Building from source requires 64-bit Windows, Rust 1.90 or newer and the MSVC C++ build tools.

```powershell
.\scripts\install.ps1 -SkipSkill    # CLI only
```

```powershell
.\scripts\install.ps1               # CLI and Codex skill
```

The installer puts `potato.exe` in your Cargo bin directory, usually `$HOME\.cargo\bin`. The optional [skill](skills/potato/SKILL.md) goes in `$CODEX_HOME\skills\potato` or `$HOME\.codex\skills\potato`. Open a new Codex chat to use it.

If PowerShell can’t find `potato`, open a new terminal and check that your Cargo bin directory is on `PATH`.

## Linux

The `potato-linux-x86_64.tar.gz` package supports x86-64 Linux commands. Running benchmarks and the demo requires a [delegated cgroup v2 subtree](docs/integrations.md#linux) with CPU, memory and PID controls. `potato inspect` and `potato report` work without it. Desktop recording and visual checks require Windows.

From the source checkout with Rust 1.90 or newer, run `cargo install --locked --path .`. From an extracted Linux package, run `./potato --version` and `./potato demo` directly, or install the binary into a user-owned directory on `PATH`.

## Verify the install

Run these commands in a scratch directory.

```sh
potato --version
potato demo
```

Check the final exit status and open `.potato/demo/report.html`. The demo first runs an image processor that loads the entire file. Failures at low memory limits are expected for that version. The second version reads in chunks and must produce an identical CSV under all three limits.

For your own project, see the [CLI guide](docs/guide.md) or [agent examples](docs/integrations.md).
