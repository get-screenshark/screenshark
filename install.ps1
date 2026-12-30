# Installs ScreenShark's command line on Windows, or updates it:
#   irm https://raw.githubusercontent.com/get-screenshark/screenshark/main/install.ps1 | iex
# It goes in %LOCALAPPDATA%\Programs\screenshark-cli, with `screenshark` in the user's
# WindowsApps folder (on the PATH by default). Nothing needs an administrator.
# $env:SCREENSHARK_VERSION = '0.1.0' picks a version; the newest otherwise.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    $repo = 'get-screenshark/screenshark'
    $version = "$env:SCREENSHARK_VERSION" -replace '^v', ''
    if (-not $version) {
        $version = (Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest").tag_name -replace '^v', ''
    }
    $name = "screenshark-cli-$version-windows-x64"
    $from = "https://github.com/$repo/releases/download/v$version"
    $tmp = Join-Path $env:TEMP "screenshark-$([guid]::NewGuid())"
    New-Item -ItemType Directory $tmp | Out-Null
    try {
        Write-Host "Downloading ScreenShark $version…"
        Invoke-WebRequest -UseBasicParsing "$from/$name.zip" -OutFile "$tmp\$name.zip"
        Invoke-WebRequest -UseBasicParsing "$from/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
        $sum = (Get-FileHash "$tmp\$name.zip" -Algorithm SHA256).Hash.ToLower()
        if (-not (Select-String -Path "$tmp\SHA256SUMS" -SimpleMatch "$sum  $name.zip")) {
            throw "The download doesn't match its checksum"
        }
        Expand-Archive "$tmp\$name.zip" $tmp
        $dir = "$env:LOCALAPPDATA\Programs\screenshark-cli"
        if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        New-Item -ItemType Directory -Force (Split-Path $dir) | Out-Null
        Move-Item "$tmp\$name" $dir
        $bin = "$env:LOCALAPPDATA\Microsoft\WindowsApps"
        New-Item -ItemType Directory -Force $bin | Out-Null
        Set-Content "$bin\screenshark.cmd" "@echo off`r`n`"$dir\screenshark-cli.exe`" %*" -Encoding ascii
        Write-Host "Installed: $dir"
        Write-Host 'Next: `screenshark setup` connects your AI agents; `screenshark help` lists every command.'
    } finally { Remove-Item -Recurse -Force $tmp }
}
