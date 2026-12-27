<#
.SYNOPSIS
  Generates the Game Bar widget logo/splash PNGs from the real artwork
  in ../assets (icon.png + monochrome variants).

.DESCRIPTION
  Generated rather than committed. Run before building the widget
  locally; CI runs it automatically.
    icon.png            colour logo (tiles, splash, Game Bar icon)
    icon-mono-light.png white silhouette (altform-unplated, dark UI)
    icon-mono-dark.png  black silhouette (altform-lightunplated)
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = $PSScriptRoot
$brandDir = Join-Path (Split-Path $root -Parent) 'assets'
$assetsDir = Join-Path $root 'Assets'
$gameBarDir = Join-Path $root 'GameBar'
New-Item -ItemType Directory -Path $assetsDir -Force | Out-Null
New-Item -ItemType Directory -Path $gameBarDir -Force | Out-Null

$icon = [System.Drawing.Image]::FromFile((Join-Path $brandDir 'icon.png'))
$monoLight = [System.Drawing.Image]::FromFile((Join-Path $brandDir 'icon-mono-light.png'))
$monoDark = [System.Drawing.Image]::FromFile((Join-Path $brandDir 'icon-mono-dark.png'))

function Save-Resized($source, $w, $h, $out, $background) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    if ($null -ne $background) { $g.Clear($background) }
    else { $g.Clear([System.Drawing.Color]::Transparent) }
    # Fit source inside canvas preserving aspect, centred.
    $scale = [Math]::Min($w / $source.Width, $h / $source.Height)
    $dw = [int]($source.Width * $scale); $dh = [int]($source.Height * $scale)
    $dx = [int](($w - $dw) / 2); $dy = [int](($h - $dh) / 2)
    $g.DrawImage($source, $dx, $dy, $dw, $dh)
    $bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    Write-Host "wrote $out (${w}x${h})"
}

$dark = [System.Drawing.Color]::FromArgb(255, 0x0A, 0x0A, 0x0A)

# filename -> @(source, width, height, background-or-$null)
$images = [ordered]@{
    'Assets\StoreLogo.png'                                       = @($icon, 50, 50, $null)
    'Assets\Square150x150Logo.scale-200.png'                     = @($icon, 300, 300, $null)
    'Assets\Square44x44Logo.scale-200.png'                       = @($icon, 88, 88, $null)
    'Assets\Square44x44Logo.targetsize-24_altform-unplated.png'  = @($monoLight, 24, 24, $null)
    'Assets\Square44x44Logo.targetsize-24_altform-lightunplated.png' = @($monoDark, 24, 24, $null)
    'Assets\Square44x44Logo.targetsize-48_altform-unplated.png'  = @($monoLight, 48, 48, $null)
    'Assets\Square44x44Logo.targetsize-48_altform-lightunplated.png' = @($monoDark, 48, 48, $null)
    'Assets\Square71x71Logo.scale-200.png'                       = @($icon, 142, 142, $null)
    'Assets\Square310x310Logo.scale-200.png'                     = @($icon, 620, 620, $null)
    'Assets\Wide310x150Logo.scale-200.png'                       = @($icon, 620, 300, $dark)
    'Assets\SplashScreen.scale-200.png'                          = @($icon, 1240, 600, $dark)
    'Assets\LockScreenLogo.scale-200.png'                        = @($monoLight, 48, 48, $null)
    'GameBar\icon.png'                                           = @($icon, 256, 256, $null)
}

foreach ($entry in $images.GetEnumerator()) {
    $src, $w, $h, $bg = $entry.Value
    Save-Resized $src $w $h (Join-Path $root $entry.Key) $bg
}

$icon.Dispose(); $monoLight.Dispose(); $monoDark.Dispose()
