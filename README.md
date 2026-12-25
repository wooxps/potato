<h1 align="center"><img src="assets/potato.svg" width="46" align="absmiddle" alt=""> Potato</h1>

<p align="center"><strong>Build apps that run on anything. Even a potato.</strong></p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#use-potato">Usage</a> ·
  <a href="docs/guide.md">CLI guide</a> ·
  <a href="docs/integrations.md">Agents &amp; CI</a>
</p>

Potato lets you test your app with less CPU and memory. Optimize it yourself or with a coding agent, then run the same test to check that the output still matches.

**Can you process a 48 MiB image with just 16 MiB of memory?**

Our Windows test failed at 16 MiB. An AI agent switched to reading 64 KiB at a time. Peak memory dropped from **50.07 MiB to 2.13 MiB**, and Potato verified that the CSV matched byte for byte.

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="assets/demo-still.png">
  <img src="assets/demo.gif" width="800" alt="Illustrated agent workflow. The image processor fails at 16 MiB. An agent switches to 64 KiB reads and runs potato test --strict. All three limits pass with an identical CSV.">
</picture>

## Install

**Ask your AI coding agent**

```text
Install Potato from
https://github.com/wooxps/potato
Follow INSTALL.md, run the demo
and show me the report.
```

**Or use PowerShell** from the repo or extracted Windows ZIP.

```powershell
.\scripts\install.ps1 -SkipSkill
potato demo
```

[Windows (32-bit and 64-bit)](INSTALL.md#windows) · [Linux (x86-64)](INSTALL.md#linux) · [Codex skill](docs/integrations.md#codex)

## Use Potato

**Ask your agent to optimize your app**

```text
Use Potato to optimize this project.
Check that the output still matches.
Compare memory and CPU use before
and after your changes.
```

**In a terminal**, put your command after `--`.

```powershell
potato test -- .\my-app.exe
```

Use test data. Potato repeats the command and leaves external file changes in place.

Open `.potato/quick/report.html` to see which limits passed and [what Potato checked](docs/guide.md#automatic-file-checks).

Add [`--deep`](docs/guide.md#deep-mode) to check decoded outputs and see which functions did the most work. Open `report.card.html` to save a PNG of the result.

Have a folder of test files? [Turn them into separate benchmarks](docs/guide.md#test-a-folder) and see which ones got faster, used more memory or stopped working.

---

Source-available under [MIT with the Commons Clause](LICENSE).
