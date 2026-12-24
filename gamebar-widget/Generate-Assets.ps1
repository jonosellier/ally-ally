<#
.SYNOPSIS
  Generates the placeholder logo/splash PNGs for the Game Bar widget.

.DESCRIPTION
  The PNGs are generated rather than committed (keeps the repo text-only
  and makes rebranding a one-script change). Run before building the
  widget locally; CI runs it automatically. Drawing is deliberately
  simple: dark rounded square, accent ring, "AA" monogram. Replace with
  real artwork before any public release.
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$root = $PSScriptRoot
$assetsDir = Join-Path $root 'Assets'
$gameBarDir = Join-Path $root 'GameBar'
New-Item -ItemType Directory -Path $assetsDir -Force | Out-Null
New-Item -ItemType Directory -Path $gameBarDir -Force | Out-Null

# filename -> @(width, height)
$images = [ordered]@{
    'Assets\StoreLogo.png'                                          = @(50, 50)
    'Assets\Square150x150Logo.scale-200.png'                        = @(300, 300)
    'Assets\Square44x44Logo.scale-200.png'                          = @(88, 88)
    'Assets\Square44x44Logo.targetsize-24_altform-unplated.png'     = @(24, 24)
    'Assets\Square71x71Logo.scale-200.png'                          = @(142, 142)
    'Assets\Square310x310Logo.scale-200.png'                        = @(620, 620)
    'Assets\Wide310x150Logo.scale-200.png'                          = @(620, 300)
    'Assets\SplashScreen.scale-200.png'                             = @(1240, 600)
    'Assets\LockScreenLogo.scale-200.png'                           = @(48, 48)
    'GameBar\icon.png'                                              = @(256, 256)
}

$bg = [System.Drawing.Color]::FromArgb(255, 0x14, 0x16, 0x1E)
$accent = [System.Drawing.Color]::FromArgb(255, 0xFF, 0x3B, 0x5C)
$fg = [System.Drawing.Color]::FromArgb(255, 0xF2, 0xF3, 0xF7)

foreach ($entry in $images.GetEnumerator()) {
    $w = $entry.Value[0]; $h = $entry.Value[1]
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.Clear([System.Drawing.Color]::Transparent)

    $min = [Math]::Min($w, $h)
    $inset = [Math]::Max(1, [int]($min * 0.04))
    $rect = New-Object System.Drawing.Rectangle($inset, $inset, ($w - 2 * $inset), ($h - 2 * $inset))
    $radius = [Math]::Max(2, [int]($min * 0.18))

    # Rounded-rectangle path.
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $d = $radius * 2
    $path.AddArc($rect.X, $rect.Y, $d, $d, 180, 90)
    $path.AddArc($rect.Right - $d, $rect.Y, $d, $d, 270, 90)
    $path.AddArc($rect.Right - $d, $rect.Bottom - $d, $d, $d, 0, 90)
    $path.AddArc($rect.X, $rect.Bottom - $d, $d, $d, 90, 90)
    $path.CloseFigure()

    $brush = New-Object System.Drawing.SolidBrush($bg)
    $g.FillPath($brush, $path)
    $pen = New-Object System.Drawing.Pen($accent, [Math]::Max(1.0, $min * 0.03))
    $g.DrawPath($pen, $path)

    if ($min -ge 40) {
        $fontSize = $min * 0.34
        $font = New-Object System.Drawing.Font('Segoe UI', $fontSize, [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
        $textBrush = New-Object System.Drawing.SolidBrush($fg)
        $format = New-Object System.Drawing.StringFormat
        $format.Alignment = [System.Drawing.StringAlignment]::Center
        $format.LineAlignment = [System.Drawing.StringAlignment]::Center
        $g.DrawString('AA', $font, $textBrush, [System.Drawing.RectangleF]$rect, $format)
        $font.Dispose(); $textBrush.Dispose(); $format.Dispose()
    }

    $out = Join-Path $root $entry.Key
    $bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
    Write-Host "wrote $out (${w}x${h})"

    $pen.Dispose(); $brush.Dispose(); $path.Dispose(); $g.Dispose(); $bmp.Dispose()
}
