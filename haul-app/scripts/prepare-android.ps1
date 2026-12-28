<#
.SYNOPSIS
  Patches the Tauri-generated Android project (src-tauri/gen/android) with:
  - Share -> Haul intent filter (YouTube, Chrome, Telegram, etc.)
  - magnet: deep link intent filter
  - Storage, notification & cleartext HTTP permissions
  - MainActivity.kt URL forwarding into Haul's WebView
  Run this once on your Android SDK/NDK PC right after `npx tauri android init`.
#>
$ErrorActionPreference = "Stop"

$AppRoot = Split-Path -Parent $PSScriptRoot
$AndroidRoot = Join-Path $AppRoot "src-tauri\gen\android\app\src\main"
$ManifestPath = Join-Path $AndroidRoot "AndroidManifest.xml"
$MainActDir = Join-Path $AndroidRoot "java\app\haul\downloader"
$MainActDst = Join-Path $MainActDir "MainActivity.kt"
$MainActSrc = Join-Path $PSScriptRoot "android\MainActivity.kt"

if (-not (Test-Path $ManifestPath)) {
  Write-Error "Android project not found at $AndroidRoot. Run 'npx tauri android init' first."
  exit 1
}

# 1. Install MainActivity.kt with Share & Magnet intent forwarding
New-Item -ItemType Directory -Force -Path $MainActDir | Out-Null
Copy-Item -Force $MainActSrc $MainActDst
Write-Host "[OK] Installed Share-to-Haul MainActivity.kt" -ForegroundColor Green

# 2. Patch AndroidManifest.xml idempotently
[xml]$xml = Get-Content -Raw -Path $ManifestPath
$androidNs = "http://schemas.android.com/apk/res/android"
$manifest = $xml.manifest

function Ensure-Permission([string]$name, [string]$maxSdk = "") {
  $exists = $manifest."uses-permission" | Where-Object { $_.GetAttribute("name", $androidNs) -eq $name }
  if (-not $exists) {
    $el = $xml.CreateElement("uses-permission")
    $el.SetAttribute("name", $androidNs, $name) | Out-Null
    if ($maxSdk -ne "") {
      $el.SetAttribute("maxSdkVersion", $androidNs, $maxSdk) | Out-Null
    }
    $manifest.InsertBefore($el, $manifest.application) | Out-Null
  }
}

Ensure-Permission "android.permission.INTERNET"
Ensure-Permission "android.permission.ACCESS_NETWORK_STATE"
Ensure-Permission "android.permission.WAKE_LOCK"
Ensure-Permission "android.permission.POST_NOTIFICATIONS"
Ensure-Permission "android.permission.READ_MEDIA_VIDEO"
Ensure-Permission "android.permission.READ_MEDIA_AUDIO"
Ensure-Permission "android.permission.WRITE_EXTERNAL_STORAGE" "29"
Ensure-Permission "android.permission.READ_EXTERNAL_STORAGE" "32"

$app = $manifest.application
$app.SetAttribute("usesCleartextTraffic", $androidNs, "true") | Out-Null
$app.SetAttribute("requestLegacyExternalStorage", $androidNs, "true") | Out-Null

$activity = $app.activity | Select-Object -First 1
if ($null -eq $activity) {
  Write-Error "Could not locate <activity> in AndroidManifest.xml"
  exit 1
}
$activity.SetAttribute("launchMode", $androidNs, "singleTask") | Out-Null

# Share -> Haul (text/plain URLs from YouTube, Chrome, etc.)
$hasSend = $activity."intent-filter" | Where-Object {
  $_.action | Where-Object { $_.GetAttribute("name", $androidNs) -eq "android.intent.action.SEND" }
}
if (-not $hasSend) {
  $f = $xml.CreateElement("intent-filter")
  $a = $xml.CreateElement("action"); $a.SetAttribute("name", $androidNs, "android.intent.action.SEND") | Out-Null
  $c = $xml.CreateElement("category"); $c.SetAttribute("name", $androidNs, "android.intent.category.DEFAULT") | Out-Null
  $d = $xml.CreateElement("data"); $d.SetAttribute("mimeType", $androidNs, "text/plain") | Out-Null
  $f.AppendChild($a) | Out-Null; $f.AppendChild($c) | Out-Null; $f.AppendChild($d) | Out-Null
  $activity.AppendChild($f) | Out-Null
}

# magnet: links
$hasMagnet = $activity."intent-filter" | Where-Object {
  $_.data | Where-Object { $_.GetAttribute("scheme", $androidNs) -eq "magnet" }
}
if (-not $hasMagnet) {
  $f = $xml.CreateElement("intent-filter")
  $a = $xml.CreateElement("action"); $a.SetAttribute("name", $androidNs, "android.intent.action.VIEW") | Out-Null
  $c1 = $xml.CreateElement("category"); $c1.SetAttribute("name", $androidNs, "android.intent.category.DEFAULT") | Out-Null
  $c2 = $xml.CreateElement("category"); $c2.SetAttribute("name", $androidNs, "android.intent.category.BROWSABLE") | Out-Null
  $d = $xml.CreateElement("data"); $d.SetAttribute("scheme", $androidNs, "magnet") | Out-Null
  $f.AppendChild($a) | Out-Null; $f.AppendChild($c1) | Out-Null; $f.AppendChild($c2) | Out-Null; $f.AppendChild($d) | Out-Null
  $activity.AppendChild($f) | Out-Null
}

$settings = New-Object System.Xml.XmlWriterSettings
$settings.Indent = $true
$settings.Encoding = New-Object System.Text.UTF8Encoding($false)
$writer = [System.Xml.XmlWriter]::Create($ManifestPath, $settings)
$xml.Save($writer)
$writer.Close()

Write-Host "[OK] Patched AndroidManifest.xml (Share -> Haul, magnet:, permissions, cleartext HTTP)" -ForegroundColor Green
Write-Host ""
Write-Host "Next step: build your APK with:" -ForegroundColor Cyan
Write-Host "  npm run android:build" -ForegroundColor White
