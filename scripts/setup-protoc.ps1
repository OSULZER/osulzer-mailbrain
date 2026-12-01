# Installs protoc (needed at build time by the lance crates) into the git-ignored tools/protoc.
# Idempotent: does nothing but print the version when protoc is already there.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'tools/protoc'
$exe = Join-Path $dest 'bin/protoc.exe'

if (-not (Test-Path $exe)) {
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("mailbrain-protoc-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path (Join-Path $tmp 'src') | Out-Null
    try {
        Set-Content -Encoding ascii -Path (Join-Path $tmp 'Cargo.toml') -Value @'
[package]
name = "fetch-protoc"
version = "0.0.0"
edition = "2021"

[dependencies]
protoc-bin-vendored-win32 = "=3.3.0"
'@
        Set-Content -Encoding ascii -Path (Join-Path $tmp 'src/lib.rs') -Value ''
        $manifest = Join-Path $tmp 'Cargo.toml'
        cargo fetch --manifest-path $manifest
        if ($LASTEXITCODE -ne 0) { throw 'cargo fetch failed' }
        $meta = cargo metadata --format-version 1 --manifest-path $manifest | ConvertFrom-Json
        $pkg = $meta.packages | Where-Object { $_.name -eq 'protoc-bin-vendored-win32' } | Select-Object -First 1
        if (-not $pkg) { throw 'protoc-bin-vendored-win32 not found' }
        $src = Split-Path -Parent $pkg.manifest_path
        New-Item -ItemType Directory -Force -Path (Join-Path $dest 'bin') | Out-Null
        Copy-Item (Join-Path $src 'bin/protoc.exe') (Join-Path $dest 'bin/protoc.exe') -Force
        Copy-Item (Join-Path $src 'include') $dest -Recurse -Force
    }
    finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}
& $exe --version
