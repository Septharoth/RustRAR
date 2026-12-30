# Builds everything and puts it in dist\: the setup program and a portable ZIP.
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)
$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value

cargo build --release -p rustrar-gui -p rustrar-cli; if ($LASTEXITCODE) { throw 'build failed' }
cargo build --profile sfx -p rustrar-sfx; if ($LASTEXITCODE) { throw 'build failed' }

$stage = "target\stage\RustRAR"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force -Confirm:$false }
New-Item -ItemType Directory -Force $stage, dist | Out-Null
Copy-Item target\release\rustrar-gui.exe, target\release\rustrar.exe, target\sfx\rustrar-sfx.exe, target\sfx\rustrar-sfx-console.exe, README.md $stage
Copy-Item LICENSE "$stage\LICENSE.txt"

# The licenses of all libraries in the programs ask for their text to come along.
$meta = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | ConvertFrom-Json
$packages = @{}; $meta.packages | ForEach-Object { $packages[$_.id] = $_ }
$nodes = @{}; $meta.resolve.nodes | ForEach-Object { $nodes[$_.id] = $_ }
$seen = @{}; $queue = New-Object System.Collections.Queue
$meta.workspace_members | ForEach-Object { $queue.Enqueue($_) }
while ($queue.Count) {
    $id = $queue.Dequeue()
    if ($seen[$id]) { continue }
    $seen[$id] = $true
    foreach ($d in $nodes[$id].deps) {
        # Not those used only by build scripts and tests.
        if ($d.dep_kinds | Where-Object { $null -eq $_.kind }) { $queue.Enqueue($d.pkg) }
    }
}
$out = New-Object System.Text.StringBuilder
[void]$out.AppendLine("RustRAR contains these libraries.`r`n")
foreach ($p in ($seen.Keys | ForEach-Object { $packages[$_] } | Where-Object { $_.source } | Sort-Object name, version)) {
    [void]$out.AppendLine(('=' * 78) + "`r`n$($p.name) $($p.version)   $($p.license)`r`n$($p.repository)`r`n")
    $folder = Split-Path $p.manifest_path
    foreach ($f in Get-ChildItem $folder -File | Where-Object { $_.Name -match '^(LICEN[SC]E|COPYING|NOTICE|UNLICENSE)' }) {
        [void]$out.AppendLine([IO.File]::ReadAllText($f.FullName) + "`r`n")
    }
}
[IO.File]::WriteAllText("$PWD\$stage\THIRD-PARTY.txt", $out.ToString())

# RustRAR packs itself.
$rustrar = "$PWD\target\stage\RustRAR\rustrar.exe"
$zip = "$PWD\dist\RustRAR-$version-portable-x64.zip"; $setup = "$PWD\dist\RustRAR-$version-setup-x64.exe"
foreach ($f in $zip, $setup) { if (Test-Path $f) { Remove-Item $f -Confirm:$false } }
& $rustrar a -r -ep1 -m5 -t -inul $zip target\stage\RustRAR; if ($LASTEXITCODE) { throw 'zip failed' }
$seven = "$PWD\dist\RustRAR-$version-setup-x64.7z"
if (Test-Path $seven) { Remove-Item $seven -Confirm:$false }
& $rustrar a -r -ep1 -m5 -t -inul $seven target\stage\RustRAR\*; if ($LASTEXITCODE) { throw '7z failed' }
& $rustrar s "-z$PWD\tools\setup.txt" -inul $seven; if ($LASTEXITCODE) { throw 'setup failed' }
Remove-Item $seven -Confirm:$false
Get-ChildItem dist | Select-Object Name, Length
Get-FileHash dist\* | ForEach-Object { "$($_.Hash.ToLower())  $(Split-Path $_.Path -Leaf)" }
