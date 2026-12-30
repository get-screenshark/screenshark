# Builds the command line for Windows and packs it, with the FFmpeg libraries it loads (an LGPL
# build) and the licenses of what's in it:
#   packaging\package.ps1      → dist\screenshark-cli-<version>-windows-x64.zip
# Needs FFMPEG_DIR (an unpacked shared LGPL build), Visual Studio and cargo-about
# (cargo install cargo-about --features cli).
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\.."
$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
if (-not $env:FFMPEG_DIR) { throw 'Set FFMPEG_DIR to an unpacked shared LGPL build of FFmpeg 8' }
$name = "screenshark-cli-$version-windows-x64"
$stage = "dist\$name"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force "$stage\licenses" | Out-Null

cargo build --release --locked -p screenshark-agent
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
Copy-Item "$target\release\screenshark-cli.exe" $stage
foreach ($lib in 'avcodec', 'avformat', 'avutil', 'swscale', 'swresample') {
    Copy-Item "$env:FFMPEG_DIR\bin\$lib-*.dll" $stage
}

# The Visual C++ runtime, beside it.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -property installationPath
$crt = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory |
    Sort-Object FullName -Descending | Select-Object -First 1
if (-not $crt) { throw "Visual C++ redistributable files not found under $vs" }
foreach ($dll in 'vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll') {
    Copy-Item "$($crt.FullName)\$dll" $stage
}

Copy-Item LICENSE, README.md $stage
Copy-Item "$env:FFMPEG_DIR\LICENSE.txt" "$stage\licenses\FFmpeg.txt"
@'
The av*.dll and sw*.dll files are FFmpeg (https://ffmpeg.org), under the LGPL: see FFmpeg.txt.
Source: https://github.com/BtbN/FFmpeg-Builds
You may replace these files with your own build of the same version.
'@ | Set-Content "$stage\licenses\FFmpeg-source.txt"
cargo about generate --locked -m agent/Cargo.toml -c packaging/about.toml packaging/about.hbs -o "$stage\licenses\third-party.html"
if ($LASTEXITCODE -ne 0) { throw 'cargo about failed' }

# It runs from where it's unpacked, without FFmpeg or Visual Studio on the PATH.
$path = $env:PATH
$env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
try {
    & "$stage\screenshark-cli.exe" --version
    if ($LASTEXITCODE -ne 0) { throw "It doesn't start ($LASTEXITCODE)" }
    & "$stage\screenshark-cli.exe" tools | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "tools failed ($LASTEXITCODE)" }
} finally { $env:PATH = $path }
Compress-Archive -Force -Path $stage -DestinationPath "dist\$name.zip"
Write-Host "Built dist\$name.zip"
