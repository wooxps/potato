<h1 align="center"><img src="assets/potato.svg" width="46" align="absmiddle" alt=""> Potato</h1>

<p align="center"><strong>Will your app run on a potato?</strong></p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#use-potato">Usage</a> ·
  <a href="docs/guide.md">CLI guide</a> ·
  <a href="docs/integrations.md">Agents &amp; CI</a>
</p>

Potato tests how little memory and CPU your app needs. It repeats a task under tighter limits and checks for missing or incorrect output, even when the app reports success.

Reading an image in chunks cut peak memory from **50.62 MiB to 2.48 MiB** in the demo. The output matched byte for byte.

<picture>
  <source media="(max-width: 540px) and (prefers-color-scheme: dark)" srcset="assets/mobile-dark.png">
  <source media="(max-width: 540px)" srcset="assets/mobile-light.png">
  <source media="(prefers-color-scheme: dark)" srcset="assets/report-dark.png">
  <img src="assets/report-light.png" width="800" alt="Windows demo report. Peak memory dropped from 50.62 to 2.48 MiB. The streaming version passed all three limits. Timing was inconclusive.">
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

---

Source-available under [MIT with the Commons Clause](LICENSE).
