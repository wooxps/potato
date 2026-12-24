$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$exe = (Get-Command $env:POTATO_BIN -CommandType Application).Source
$state = if ($env:POTATO_STATE) { [IO.Path]::GetFullPath($env:POTATO_STATE, $pwd.Path) } else { Join-Path $env:RUNNER_TEMP 'potato-state' }
Push-Location -LiteralPath $env:POTATO_PROJECT
try {
    if ($env:POTATO_STAGE -eq 'baseline') {
        & $exe baseline --state $state
        if ($LASTEXITCODE) { throw 'Could not record initial build' }
        return
    }
    if ($env:POTATO_STAGE -ne 'test') { throw 'Use baseline or test' }
    & $exe test --require-baseline --strict --state $state
    $code = $LASTEXITCODE
    if ($code -notin 0,1) { throw 'Benchmark setup failed' }
    $r = Get-Content -Raw -LiteralPath (Join-Path $state 'report.json') | ConvertFrom-Json
    $lines = @("## Potato", "", "| MiB | CPU | Base | Head |", "| ---: | ---: | :--- | :--- |")
    function Format-PotatoOutcome($trial) {
        if (!$trial) { return 'Unmeasured' }
        foreach ($case in $trial.cases) {
            foreach ($sample in $case.runs) { if ($sample.problem) { return 'Fail' } }
        }
        return 'Pass'
    }
    foreach ($t in $r.profiles) {
        $mem = $t.budget.memory_mib
        $cpu = $t.budget.cpu_percent
        $old = $r.previous_profiles | Where-Object { $_.budget.memory_mib -eq $mem -and $_.budget.cpu_percent -eq $cpu }
        $lines += "| $mem | $cpu% | $(Format-PotatoOutcome $old) | $(Format-PotatoOutcome $t) |"
    }
    $lines += ''
    if ($r.profiles.Count -eq 0) { $lines += 'Control failed. Resource tests skipped.' }
    else {
        $a = ($r.baseline.cases.runs.peak_bytes | Measure-Object -Maximum).Maximum
        $b = ($r.current.cases.runs.peak_bytes | Measure-Object -Maximum).Maximum
        $lines += 'Peak memory **{0:N2} → {1:N2} MiB** · Elapsed **{2}**' -f ($a/1MB), ($b/1MB), $r.timing
    }
    if (!$r.output_checked) { $lines += 'Some workloads lack output checks.' }
    Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Value $lines -Encoding utf8
    if ($code) {throw 'One or more required checks failed'}
} finally { Pop-Location }
