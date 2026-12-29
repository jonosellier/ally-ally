<#
.SYNOPSIS
  Debug-build everything: main app + daemon, installer, Game Bar widget.
  Outputs land in target\debug, installer\target\debug, and
  gamebar-widget\AppPackages (sideload package, installable via
  gamebar-widget\Install.ps1).

.EXAMPLE
  .\scripts\build-debug.ps1            # everything
  .\scripts\build-debug.ps1 -SkipWidget
  .\scripts\build-debug.ps1 -Run       # build, then launch the UI (spawns daemon)
#>
[CmdletBinding()]
param(
    [switch]$SkipWidget,
    [switch]$Run
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

function Invoke-Step([string]$Name, [scriptblock]$Body) {
    Write-Host "`n=== $Name ===" -ForegroundColor Cyan
    & $Body
    if ($LASTEXITCODE -ne 0) { throw "$Name failed (exit $LASTEXITCODE)" }
}

# --- main app + daemon -----------------------------------------------------
Invoke-Step 'ally-ally + ally-ally-daemon (debug)' {
    cargo build
}

# --- installer -------------------------------------------------------------
Invoke-Step 'ally-ally-installer (debug)' {
    cargo build --manifest-path installer/Cargo.toml
}

# --- Game Bar widget -------------------------------------------------------
if (-not $SkipWidget) {
    Invoke-Step 'Game Bar widget (Debug, x64, sideload)' {
        & ./gamebar-widget/Generate-Assets.ps1

        # Locate MSBuild via vswhere (ships with VS / Build Tools).
        $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
        if (-not (Test-Path $vswhere)) { throw 'vswhere not found; install VS Build Tools' }
        $msbuild = & $vswhere -latest -requires Microsoft.Component.MSBuild `
            -find 'MSBuild\**\Bin\MSBuild.exe' | Select-Object -First 1
        if (-not $msbuild) { throw 'MSBuild not found via vswhere' }

        if (Get-Command nuget -ErrorAction SilentlyContinue) {
            nuget restore gamebar-widget/AllyAllyWidget.sln
            if ($LASTEXITCODE -ne 0) { throw 'nuget restore failed' }
        } else {
            Write-Warning 'nuget not on PATH; skipping restore (build may fail if packages are missing)'
        }

        # Throwaway signing cert, same recipe as CI. Reused across runs so
        # reinstalls do not churn the trusted cert.
        $certDir = Join-Path $env:TEMP 'ally-ally-widget-cert'
        $pfx = Join-Path $certDir 'ally-ally.pfx'
        $cer = Join-Path $certDir 'ally-ally.cer'
        $pwFile = Join-Path $certDir 'password.txt'
        if (-not (Test-Path $pfx)) {
            New-Item -ItemType Directory -Force $certDir | Out-Null
            $password = [guid]::NewGuid().ToString()
            $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=ally-ally' `
                -KeyUsage DigitalSignature `
                -FriendlyName 'ally-ally Game Bar widget (dev)' `
                -CertStoreLocation 'Cert:\CurrentUser\My' `
                -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
            $secure = ConvertTo-SecureString $password -AsPlainText -Force
            Export-PfxCertificate -Cert $cert -FilePath $pfx -Password $secure | Out-Null
            Export-Certificate -Cert $cert -FilePath $cer | Out-Null
            Set-Content $pwFile $password
        }
        $password = Get-Content $pwFile -Raw

        & $msbuild gamebar-widget/AllyAllyWidget.csproj `
            /p:Configuration=Debug `
            /p:Platform=x64 `
            /p:AppxBundle=Never `
            /p:UapAppxPackageBuildMode=SideloadOnly `
            /p:GenerateAppxPackageOnBuild=true `
            /p:AppxPackageSigningEnabled=true `
            "/p:PackageCertificateKeyFile=$pfx" `
            "/p:PackageCertificatePassword=$password"
        if ($LASTEXITCODE -ne 0) { throw 'widget build failed' }

        # Install.ps1 expects the .cer next to the package.
        $pkg = Get-ChildItem gamebar-widget/AppPackages -Directory |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($pkg) {
            Copy-Item $cer (Join-Path $pkg.FullName 'ally-ally.cer') -Force
            Write-Host "Widget package: $($pkg.FullName)"
            $msix = Get-ChildItem $pkg.FullName -Filter *.msix | Select-Object -First 1
            if (-not $msix) { $msix = Get-ChildItem $pkg.FullName -Filter *.appx | Select-Object -First 1 }
            if ($msix) {
                Write-Host "Install it with: .\gamebar-widget\Install.ps1 -PackagePath `"$($msix.FullName)`" -CertificatePath `"$($pkg.FullName)\ally-ally.cer`""
            }""
        }
    }
}

Write-Host "`nDebug builds done:" -ForegroundColor Green
Write-Host "  target\debug\ally-ally.exe"
Write-Host "  target\debug\ally-ally-daemon.exe"
Write-Host "  installer\target\debug\ally-ally-installer.exe"
if (-not $SkipWidget) { Write-Host "  gamebar-widget\AppPackages\<...>\ (sideload package)" }

if ($Run) {
    Write-Host "`nLaunching ally-ally (quit the installed daemon first if testing daemon changes)..."
    Start-Process (Join-Path $root 'target\debug\ally-ally.exe')
}
