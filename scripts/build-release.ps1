# Builds a release: compiles in release mode and writes the booster as
# dist\AE-Booster-<version>-Setup.exe (with "Setup" in its name it opens as the installer)
# and its SHA-256 sum next to it. On GitHub the release's tag is v<version> and the file keeps its
# name: that is how an older booster finds it. The notes open with a sentence, which it shows.
#
# usage:  .\scripts\build-release.ps1
# (No $ErrorActionPreference = "Stop": in PowerShell 5.1 the progress cargo writes to
# stderr would turn into an error; cargo's exit code is what counts.)
$root = Split-Path $PSScriptRoot -Parent
# A program keeps the names of its source files, for its error messages. Without this they would
# tell everyone the folders of the computer that built it.
$cargo = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME ".cargo" }
$names = "'--remap-path-prefix=$cargo=cargo', '--remap-path-prefix=$root=ae-booster'"
Push-Location $root
try {
    cmd /c "cargo build --release --config ""target.x86_64-pc-windows-msvc.rustflags=[$names]"" 2>&1" | Out-Host
    if ($LASTEXITCODE) { throw "cargo build failed" }
    $line = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    $version = $line.Matches[0].Groups[1].Value
    New-Item -ItemType Directory -Force "dist" | Out-Null
    $name = "AE-Booster-$version-Setup.exe"
    $setup = Join-Path $root "dist\$name"
    Copy-Item "target\release\ae-booster.exe" $setup -Force
    $hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    [IO.File]::WriteAllText("$setup.sha256", "$hash  $name`n")
    "done: dist\$name"
    "sha256: $hash"
}
finally {
    Pop-Location
}
