[CmdletBinding()]
param([switch]$SkipSkill, [switch]$Build)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$codex = if ($env:CODEX_HOME) { $env:CODEX_HOME } else { Join-Path $HOME '.codex' }
$dest = Join-Path $codex 'skills\potato'
$marker = Join-Path $dest '.potato-source'
if (!$SkipSkill -and (Test-Path -LiteralPath $dest)) {
    if (!(Test-Path -LiteralPath $marker) -or (Get-Content -LiteralPath $marker -Raw).Trim() -ne $repo) {
        throw "An unrelated skill already exists at $dest. Use -SkipSkill for the CLI alone."
    }
}
$binary = Join-Path $repo 'bin\potato.exe'
if (!$Build -and (Test-Path -LiteralPath $binary)) {
    $expected = (Get-Content -Raw (Join-Path $repo 'bin\sha256.txt')).Trim()
    if ((Get-FileHash -LiteralPath $binary).Hash -ne $expected) {throw 'Unexpected binary checksum'}
    if (![Environment]::Is64BitOperatingSystem) {
        # The PE machine field follows the four-byte signature.
        $image = [IO.File]::ReadAllBytes($binary)
        $header = [BitConverter]::ToInt32($image, 0x3c)
        if ([BitConverter]::ToUInt16($image, $header + 4) -ne 0x014c) {
            throw '32-bit Windows needs the potato-windows-x86.zip package.'
        }
    }
    $bin = if ($env:CARGO_HOME) {Join-Path $env:CARGO_HOME 'bin'} else {Join-Path $HOME '.cargo\bin'}
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    Copy-Item -LiteralPath $binary -Destination (Join-Path $bin 'potato.exe') -Force
    if ($env:Path.Split(';') -notcontains $bin) {
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if (!$userPath -or $userPath.Split(';') -notcontains $bin) {
            [Environment]::SetEnvironmentVariable('Path', "$bin;$userPath", 'User')
        }
        $env:Path = "$bin;$env:Path"
    }
} else {
    cargo install --locked --path $repo --target-dir (Join-Path $repo 'target') -j 2
    if ($LASTEXITCODE) {throw 'Potato installation failed'}
}
if (!$SkipSkill) {
    New-Item -ItemType Directory -Force -Path (Join-Path $dest 'agents') | Out-Null
    Set-Content -LiteralPath $marker -Value $repo -Encoding utf8
    foreach ($name in @('SKILL.md','agents\openai.yaml')) {
        Copy-Item -LiteralPath (Join-Path $repo "skills\potato\$name") -Destination (Join-Path $dest $name)
    }
    Write-Output ('Installed $potato in ' + $dest)
}
Write-Output 'Try potato demo in a new terminal.'
