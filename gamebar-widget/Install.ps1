<#
.SYNOPSIS
    Installs the ally-ally Xbox Game Bar quick-settings widget (sideload).

.DESCRIPTION
    Trusts the self-signed signing certificate (subject CN=ally-ally) in
    Local Machine > Trusted People, installs the MSIX/APPX package, and
    optionally claims the OEM Game Bar widget slot
    (HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\GamingConfiguration,
    value OEMGameBarwidget), backing up whatever ASUS put there first.

    Run from an elevated PowerShell, or let the script re-launch itself
    elevated. Examples:

        .\Install.ps1
        .\Install.ps1 -ClaimOemWidget
        .\Install.ps1 -PackagePath .\AllyAllyWidget.msix -CertificatePath .\ally-ally.cer
        .\Install.ps1 -RestoreOemWidget

    The widget is only a view: quick settings need the ally-ally daemon
    running (ally-ally.exe, ideally with autostart enabled).
#>
[CmdletBinding()]
param(
    [string]$PackagePath,
    [string]$CertificatePath,
    [switch]$ClaimOemWidget,
    [switch]$RestoreOemWidget,
    [switch]$SkipCertificate,
    [switch]$Force,
    # Internal: set on the elevated re-launch so we don't loop.
    [switch]$NoElevate
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Transcript so failures are diagnosable when run elevated by the
# installer (whose captured output would otherwise be lost).
try {
    $logDir = Join-Path $env:LOCALAPPDATA 'ally-ally\logs'
    if (-not (Test-Path $logDir)) { New-Item -ItemType Directory -Path $logDir -Force | Out-Null }
    Start-Transcript -Path (Join-Path $logDir 'widget-install.log') -Append | Out-Null
} catch { }

$PackageName = 'AllyAlly.GameBarWidget'
$AppId = 'App'
$GamingConfigKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\GamingConfiguration'
$OemValueName = 'OEMGameBarwidget'
$BackupDir = Join-Path $env:ProgramData 'ally-ally'
$BackupPath = Join-Path $BackupDir 'oem-gamebar-widget-backup.json'

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Invoke-SelfElevate {
    $argList = @(
        '-NoProfile', '-ExecutionPolicy', 'Bypass',
        '-File', "`"$PSCommandPath`"", '-NoElevate'
    )
    if ($PackagePath)     { $argList += @('-PackagePath', "`"$PackagePath`"") }
    if ($CertificatePath) { $argList += @('-CertificatePath', "`"$CertificatePath`"") }
    if ($ClaimOemWidget)    { $argList += '-ClaimOemWidget' }
    if ($RestoreOemWidget)  { $argList += '-RestoreOemWidget' }
    if ($SkipCertificate)   { $argList += '-SkipCertificate' }
    if ($Force)             { $argList += '-Force' }

    Write-Host 'Requesting administrator access (needed for certificate trust and the OEM widget registry value)...'
    $proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $argList `
        -Verb RunAs -Wait -PassThru
    exit $proc.ExitCode
}

function Get-OemWidgetValue {
    if (-not (Test-Path $GamingConfigKey)) { return $null }
    $props = Get-ItemProperty -Path $GamingConfigKey -ErrorAction SilentlyContinue
    if ($null -ne $props -and $props.PSObject.Properties.Name -contains $OemValueName) {
        return [string]$props.$OemValueName
    }
    return $null
}

function Set-OemWidgetValue {
    param([AllowNull()][string]$Value)
    if ($null -eq $Value) {
        if (Test-Path $GamingConfigKey) {
            Remove-ItemProperty -Path $GamingConfigKey -Name $OemValueName `
                -ErrorAction SilentlyContinue
        }
        return
    }
    if (-not (Test-Path $GamingConfigKey)) {
        New-Item -Path $GamingConfigKey -Force | Out-Null
    }
    New-ItemProperty -Path $GamingConfigKey -Name $OemValueName -Value $Value `
        -PropertyType String -Force | Out-Null
}

function Restore-OemWidget {
    if (-not (Test-Path $BackupPath)) {
        throw "No OEM widget backup found at $BackupPath - nothing to restore. " +
              'If ASUS''s widget is missing, reinstall Armoury Crate or set the ' +
              "$OemValueName registry value manually."
    }
    $backup = Get-Content -Path $BackupPath -Raw | ConvertFrom-Json
    if ($backup.existed) {
        Set-OemWidgetValue -Value ([string]$backup.value)
        Write-Host "Restored OEM Game Bar widget to: $($backup.value)"
    } else {
        Set-OemWidgetValue -Value $null
        Write-Host 'Removed OEM Game Bar widget value (there was none before ally-ally claimed it).'
    }
    Remove-Item -Path $BackupPath -Force
}

function Claim-OemWidget {
    $package = Get-AppxPackage -Name $PackageName | Select-Object -First 1
    if ($null -eq $package) {
        throw "Package $PackageName is not installed, so there is no AUMID to claim the OEM slot with."
    }
    $aumid = "$($package.PackageFamilyName)!$AppId"
    $current = Get-OemWidgetValue

    if ($current -eq $aumid) {
        Write-Host "OEM Game Bar widget already points at ally-ally ($aumid)."
        return
    }

    if (Test-Path $BackupPath) {
        # Never overwrite the first backup: it holds the original (ASUS)
        # value, which is the one -RestoreOemWidget must put back.
        Write-Warning "Existing OEM backup at $BackupPath kept as-is."
    } else {
        if (-not (Test-Path $BackupDir)) {
            New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null
        }
        $backup = [ordered]@{
            existed    = ($null -ne $current)
            value      = $current
            claimedBy  = $aumid
            backedUpAt = (Get-Date).ToString('o')
        }
        $backup | ConvertTo-Json | Set-Content -Path $BackupPath -Encoding UTF8
        if ($null -ne $current) {
            Write-Host "Backed up existing OEM Game Bar widget value: $current"
        }
    }

    Set-OemWidgetValue -Value $aumid
    Write-Host "OEM Game Bar widget now points at ally-ally ($aumid)."
    Write-Host "Undo with: .\Install.ps1 -RestoreOemWidget"
}

function Find-PackageFile {
    if ($PackagePath) {
        if (-not (Test-Path $PackagePath)) {
            throw "Package not found: $PackagePath"
        }
        return (Resolve-Path $PackagePath).Path
    }
    $candidates = @(Get-ChildItem -Path $PSScriptRoot -Recurse -File -Include `
        '*.msixbundle', '*.appxbundle', '*.msix', '*.appx' |
        Where-Object { $_.FullName -notmatch '\\Dependencies\\' } |
        Sort-Object LastWriteTime -Descending)
    if (-not $candidates) {
        throw "No .msix/.appx package found under $PSScriptRoot. " +
              'Build one first (see docs\gamebar-widget.md) or pass -PackagePath.'
    }
    return $candidates[0].FullName
}

function Find-CertificateFile {
    if ($CertificatePath) {
        if (-not (Test-Path $CertificatePath)) {
            throw "Certificate not found: $CertificatePath"
        }
        return (Resolve-Path $CertificatePath).Path
    }
    $candidates = @(Get-ChildItem -Path $PSScriptRoot -Recurse -File -Filter '*.cer' |
        Sort-Object LastWriteTime -Descending)
    if ($candidates) { return $candidates[0].FullName }
    return $null
}

function Install-SigningCertificate {
    param([string]$CerPath)
    $cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($CerPath)
    if ($cert.Subject -ne 'CN=ally-ally') {
        Write-Warning "Certificate subject is '$($cert.Subject)', expected 'CN=ally-ally'. " +
                      'Installation will fail unless it matches the package publisher.'
    }
    $existing = Get-ChildItem Cert:\LocalMachine\TrustedPeople |
        Where-Object { $_.Thumbprint -eq $cert.Thumbprint }
    if ($existing) {
        Write-Host 'Signing certificate already trusted (Local Machine > Trusted People).'
        return
    }
    Import-Certificate -FilePath $CerPath `
        -CertStoreLocation Cert:\LocalMachine\TrustedPeople | Out-Null
    Write-Host 'Trusted signing certificate in Local Machine > Trusted People.'
}

# ---- Main ------------------------------------------------------------------

if (-not (Test-IsAdmin)) {
    if ($NoElevate) {
        throw 'This script must run as administrator. Right-click PowerShell, choose "Run as administrator", and try again.'
    }
    Invoke-SelfElevate
}

if ($RestoreOemWidget) {
    Restore-OemWidget
    return
}

$packageFile = Find-PackageFile
Write-Host "Installing package: $packageFile"

if (-not $SkipCertificate) {
    $cerFile = Find-CertificateFile
    if ($cerFile) {
        Install-SigningCertificate -CerPath $cerFile
    } elseif ($Force) {
        Write-Warning 'No .cer found; continuing because -Force was given. ' +
                      'If the package is self-signed and untrusted, installation will fail.'
    } else {
        throw 'No signing certificate (.cer) found. Pass -CertificatePath, place the .cer ' +
              'next to this script, or use -SkipCertificate if it is already trusted.'
    }
}

$dependencyArgs = @{}
$depsDir = Join-Path $PSScriptRoot 'Dependencies\x64'
if (Test-Path $depsDir) {
    $deps = @(Get-ChildItem -Path $depsDir -File -Include '*.appx', '*.msix' |
        ForEach-Object { $_.FullName })
    if ($deps) { $dependencyArgs['DependencyPath'] = $deps }
}

# Same version + different contents (every CI build signs with a fresh
# throwaway cert) is blocked by Windows with 0x80073CFB. The widget
# holds no state, so remove any existing package first.
$existing = Get-AppxPackage -Name $PackageName | Select-Object -First 1
if ($null -ne $existing) {
    Write-Host "Removing existing $($existing.PackageFullName)..."
    $existing | Remove-AppxPackage
}

try {
    Add-AppxPackage -Path $packageFile `
        -ForceApplicationShutdown -ForceUpdateFromAnyVersion @dependencyArgs
} catch {
    throw "Add-AppxPackage failed: $($_.Exception.Message)`n" +
          'Common causes: certificate not trusted (subject must be CN=ally-ally, in ' +
          'Local Machine > Trusted People), a newer version already installed, or ' +
          'Smart App Control blocking the sideload.'
}

$installed = Get-AppxPackage -Name $PackageName | Select-Object -First 1
if ($null -eq $installed) {
    throw "Package $PackageName did not appear after installation."
}
Write-Host "Installed $($installed.PackageFullName)"

if ($ClaimOemWidget) {
    Claim-OemWidget
}

Write-Host ''
Write-Host 'Done. Open Xbox Game Bar (Win+G), open the Widgets menu, and enable "ally-ally".'
Write-Host 'Quick settings need the ally-ally daemon running; if the widget says'
Write-Host '"Daemon not running", start ally-ally.exe first.'
