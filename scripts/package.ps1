[CmdletBinding()]
param(
    [ValidateSet('i686-pc-windows-msvc','x86_64-pc-windows-msvc','aarch64-pc-windows-msvc')]
    [string]$Target = (rustc -vV | Select-String '^host:').Line.Split(' ')[1]
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repo
try {
    cargo build --locked --release --target $Target --target-dir target -j 2
    if ($LASTEXITCODE) { throw 'Build failed' }
    $stage = Join-Path "$repo\target" ("package-" + [guid]::NewGuid().ToString("N"))
    foreach ($sub in 'bin','scripts','assets') {
        New-Item -Path (Join-Path $stage $sub) -ItemType Directory | Out-Null
    }
    Copy-Item -LiteralPath "target\$Target\release\potato.exe" -Destination "$stage\bin"
    (Get-FileHash "$stage\bin\potato.exe").Hash | Set-Content "$stage\bin\sha256.txt" -Encoding ascii
    Copy-Item -LiteralPath 'skills' -Destination $stage -Recurse
    Copy-Item -LiteralPath 'scripts\install.ps1' -Destination "$stage\scripts"
    foreach ($name in 'OFL.txt','potato.svg','demo.gif','demo-still.png','report-light.png','report-dark.png','mobile-light.png','mobile-dark.png') {
        Copy-Item -LiteralPath "assets\$name" -Destination "$stage\assets"
    }
    Copy-Item -LiteralPath 'docs' -Destination $stage -Recurse
    Copy-Item -LiteralPath 'README.md','INSTALL.md','LICENSE' -Destination $stage
    $arch = $Target.Split('-')[0]
    if ($arch -eq 'i686') { $arch = 'x86' }
    $file = Join-Path $repo "target\potato-windows-$arch.zip"
    Compress-Archive -Path "$stage\*" -DestinationPath $file -Force
    Write-Output $file
} finally {Pop-Location}
