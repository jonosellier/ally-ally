<#
.SYNOPSIS
    Removes the ally-ally Xbox Game Bar quick-settings widget.

.DESCRIPTION
    Removes the AllyAlly.GameBarWidget package for all users. If ally-ally
    claimed the OEM Game Bar widget slot, the backed-up ASUS value is
    restored first (same backup Install.ps1 -RestoreOemWidget uses).

    The signing certificate is left in Local Machine > Trusted People by
    default; pass -RemoveCertificate to remove CN=ally-ally certificates
    from that store as well (only do this if nothing else you sideload is
    signed with the same certificate).
#>
[CmdletBinding()]
param(
    [switch]$RemoveCertificate,
    # Internal: set on the elevated re-launch so we don't loop.
    [switch]$NoElevate
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$PackageName = 'AllyAlly.GameBarWidget'
$GamingConfigKey = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\GamingConfiguration'
$OemValueName = 'OEMGameBarwidget'
$BackupPath = Join-Path $env:ProgramData 'ally-ally\oem-gamebar-widget-backup.json'

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-IsAdmin)) {
    if ($NoElevate) {
        throw 'This script must run as administrator.'
    }
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass',
                 '-File', "`"$PSCommandPath`"", '-NoElevate')
    if ($RemoveCertificate) { $argList += '-RemoveCertificate' }
    Write-Host 'Requesting administrator access...'
    $proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $argList `
        -Verb RunAs -Wait -PassThru
    exit $proc.ExitCode
}

# Restore the OEM slot first, while we can still tell whether it points at us.
$package = Get-AppxPackage -AllUsers -Name $PackageName | Select-Object -First 1
$currentOem = $null
if (Test-Path $GamingConfigKey) {
    $props = Get-ItemProperty -Path $GamingConfigKey -ErrorAction SilentlyContinue
    if ($null -ne $props -and $props.PSObject.Properties.Name -contains $OemValueName) {
        $currentOem = [string]$props.$OemValueName
    }
}
$pointsAtUs = $false
if ($null -ne $package -and $null -ne $currentOem) {
    $pointsAtUs = $currentOem -like "$($package.PackageFamilyName)*"
}

if ($pointsAtUs -and (Test-Path $BackupPath)) {
    $backup = Get-Content -Path $BackupPath -Raw | ConvertFrom-Json
    if ($backup.existed) {
        New-ItemProperty -Path $GamingConfigKey -Name $OemValueName `
            -Value ([string]$backup.value) -PropertyType String -Force | Out-Null
        Write-Host "Restored OEM Game Bar widget to: $($backup.value)"
    } else {
        Remove-ItemProperty -Path $GamingConfigKey -Name $OemValueName `
            -ErrorAction SilentlyContinue
        Write-Host 'Removed OEM Game Bar widget value (none existed before ally-ally).'
    }
    Remove-Item -Path $BackupPath -Force
} elseif ($pointsAtUs) {
    Write-Warning 'OEM Game Bar widget points at ally-ally but no backup was found; ' +
                  'leaving the registry value in place. Reinstall Armoury Crate or ' +
                  'clear it manually if the OEM slot misbehaves.'
}

if ($null -eq $package) {
    Write-Host "Package $PackageName is not installed; nothing to remove."
} else {
    Get-AppxPackage -AllUsers -Name $PackageName | Remove-AppxPackage -AllUsers
    Write-Host "Removed $PackageName."
}

if ($RemoveCertificate) {
    $certs = Get-ChildItem Cert:\LocalMachine\TrustedPeople |
        Where-Object { $_.Subject -eq 'CN=ally-ally' }
    foreach ($cert in $certs) {
        Remove-Item -Path $cert.PSPath -Force
        Write-Host "Removed certificate $($cert.Thumbprint) from Trusted People."
    }
    if (-not $certs) {
        Write-Host 'No CN=ally-ally certificate found in Trusted People.'
    }
}

Write-Host 'Done. The ally-ally daemon/full app are unaffected.'
