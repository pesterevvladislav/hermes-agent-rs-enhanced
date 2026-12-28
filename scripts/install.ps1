# Installs the `hermes-rs` command for the current Windows user. It does not need administrator rights.
#
#   irm https://github.com/@REPO@/releases/latest/download/install.ps1 | iex
#
# This file holds no repository name. The release build (.github/workflows/release.yml) writes the name
# into the copy that it adds to each release.
# A fixed version in place of the latest release: $env:HERMES_VERSION = '0.2.1' before the command.
# The body is one script block: a download that stops in the middle runs nothing.
& {
    $ErrorActionPreference = 'Stop'
    # Windows PowerShell 5.1 downloads many times slower with its progress bar, and it can start without TLS 1.2.
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $repo = '@REPO@'
    if ($repo -like '@*') {
        throw 'This copy of the installer has no repository name. Take install.ps1 from a release of the project.'
    }
    $asset = 'hermes-windows-x86_64.zip'
    $tag = $env:HERMES_VERSION
    $url = "https://github.com/$repo/releases/latest/download/$asset"
    if ($tag) { $url = "https://github.com/$repo/releases/download/$tag/$asset" }

    $root = Join-Path $env:LOCALAPPDATA 'hermes-rs'
    $bin = Join-Path $root 'bin'
    $launcher = Join-Path $bin 'hermes-rs.cmd'
    $zip = Join-Path $env:TEMP "hermes-rs-$PID.zip"
    New-Item -ItemType Directory -Force -Path $bin | Out-Null

    Write-Host "`n  Hermes Agent RS`n"
    Write-Host '==> ' -ForegroundColor Cyan -NoNewline
    Write-Host "Downloading $url"
    try {
        Invoke-WebRequest -Uri $url -OutFile $zip -UseBasicParsing
    } catch {
        throw "This release has no program for Windows: $url"
    }
    Expand-Archive -Path $zip -DestinationPath $root -Force
    Remove-Item $zip

    # The program alone would use %USERPROFILE%\.hermes, the folder of the Python Hermes. The launcher gives it
    # %USERPROFILE%\.hermes-rs. It is a .cmd file, because the default execution policy stops .ps1 files.
    Set-Content -Path $launcher -Encoding ASCII -Value @(
        '@echo off'
        'setlocal'
        'if not defined HERMES_HOME set "HERMES_HOME=%USERPROFILE%\.hermes-rs"'
        '"%~dp0..\hermes.exe" %*'
    )

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $bin) {
        $newPath = if ($userPath) { "$userPath;$bin" } else { $bin }
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    }
    if (($env:Path -split ';') -notcontains $bin) { $env:Path = "$env:Path;$bin" }

    $version = & $launcher --version
    if ($LASTEXITCODE -ne 0) {
        throw "The program does not start on this system. Report it: https://github.com/$repo/issues"
    }

    Write-Host '==> ' -ForegroundColor Green -NoNewline
    Write-Host "Installed: $version`n"
    Write-Host "  Command   $launcher"
    Write-Host "  Settings  $env:USERPROFILE\.hermes-rs (the Python Hermes keeps $env:USERPROFILE\.hermes)`n"
    Write-Host '  Next steps'
    Write-Host '    hermes-rs setup   connect a model'
    Write-Host "    hermes-rs         start the agent`n"
}
