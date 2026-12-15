# Install the `codewiki` program on Windows from a GitHub release.
#
#   irm https://raw.githubusercontent.com/FSoft-AI4Code/CodeWiki/main/install.ps1 | iex
#
# What you can set (environment variables):
#   CODEWIKI_VERSION       a release tag such as v3.0.0 (default: the latest release)
#   CODEWIKI_INSTALL_DIR   where the program goes (default: %LOCALAPPDATA%\Programs\codewiki)
#   CODEWIKI_DOWNLOAD_BASE where the archives are (default: the GitHub release; for mirrors)
#
# Linux and macOS: use install.sh. The Python version (2.x): see the `python` branch.

$ErrorActionPreference = 'Stop'

$repo = 'FSoft-AI4Code/CodeWiki'
$version = if ($env:CODEWIKI_VERSION) { $env:CODEWIKI_VERSION } else { 'latest' }
$installDir = if ($env:CODEWIKI_INSTALL_DIR) { $env:CODEWIKI_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\codewiki' }

if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITECTURE -ne 'ARM64') {
    throw "No prebuilt program for $env:PROCESSOR_ARCHITECTURE. Build from source with 'cargo install --path .'"
}
# Windows on ARM runs the x86_64 program through its built-in emulation.
$name = 'codewiki-x86_64-pc-windows-msvc'
$archive = "$name.zip"

if ($env:CODEWIKI_DOWNLOAD_BASE) {
    $base = $env:CODEWIKI_DOWNLOAD_BASE
} elseif ($version -eq 'latest') {
    $base = "https://github.com/$repo/releases/latest/download"
} else {
    $base = "https://github.com/$repo/releases/download/$version"
}

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("codewiki-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Write-Host "Downloading $base/$archive"
    Invoke-WebRequest -Uri "$base/$archive" -OutFile (Join-Path $tmp $archive) -UseBasicParsing
    Invoke-WebRequest -Uri "$base/$archive.sha256" -OutFile (Join-Path $tmp "$archive.sha256") -UseBasicParsing

    $want = ((Get-Content (Join-Path $tmp "$archive.sha256") -Raw).Trim() -split '\s+')[0].ToLower()
    $have = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $archive)).Hash.ToLower()
    if (-not $want -or $want -ne $have) {
        throw "The checksum of $archive does not match."
    }

    Expand-Archive -Path (Join-Path $tmp $archive) -DestinationPath $tmp -Force
    New-Item -ItemType Directory -Path $installDir -Force | Out-Null
    Copy-Item (Join-Path $tmp "$name\codewiki.exe") (Join-Path $installDir 'codewiki.exe') -Force
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$exe = Join-Path $installDir 'codewiki.exe'
Write-Host "Installed $(& $exe --version) to $exe"

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if ($null -eq $userPath) { $userPath = '' }
if (-not (($userPath -split ';') -contains $installDir)) {
    [Environment]::SetEnvironmentVariable('Path', (($userPath.TrimEnd(';') + ';' + $installDir).TrimStart(';')), 'User')
    Write-Host "Added $installDir to your PATH. Open a new terminal to run 'codewiki'."
}
