# Descarga e instala el binario sidecar ffmpeg para Tauri v2 en Windows
# Ubicación esperada por tauri.conf.json ("externalBin": ["binaries/ffmpeg"]):
#   src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13
} catch {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
}

Add-Type -AssemblyName System.IO.Compression.FileSystem

$rootDir = Split-Path -Parent $PSScriptRoot
$binDir = Join-Path $rootDir 'src-tauri\binaries'
if (-not (Test-Path -LiteralPath $binDir)) {
    New-Item -ItemType Directory -Path $binDir -Force | Out-Null
}

$targetTriple = 'x86_64-pc-windows-msvc'
if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') {
    $targetTriple = 'aarch64-pc-windows-msvc'
}

$destExe = Join-Path $binDir "ffmpeg-$targetTriple.exe"
if (Test-Path -LiteralPath $destExe) {
    Write-Host "[OK] Sidecar ya presente: $destExe" -ForegroundColor Green
    exit 0
}

# Reutilizar FFmpeg existente si ya fue descargado en runtime o vendor
$existingCandidates = @(
    (Join-Path $rootDir 'tools\vendor\ffmpeg.exe'),
    (Join-Path $env:LocalAppData 'XuperTV\runtime\ffmpeg.exe'),
    'C:\ffmpeg\bin\ffmpeg.exe'
)
foreach ($c in $existingCandidates) {
    if ($c -and (Test-Path -LiteralPath $c)) {
        Copy-Item -LiteralPath $c -Destination $destExe -Force
        Write-Host "[OK] Copiado desde $c -> $destExe" -ForegroundColor Green
        exit 0
    }
}

$zipPath = Join-Path $env:TEMP 'hydra-tauri-ffmpeg.zip'
$urls = if ($targetTriple -like 'aarch64*') {
    @('https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-winarm64-gpl.zip')
} else {
    @(
        'https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip',
        'https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip'
    )
}

$curlCmd = Get-Command curl.exe -ErrorAction SilentlyContinue

foreach ($url in $urls) {
    try {
        Write-Host "[*] Descargando FFmpeg desde $url ..." -ForegroundColor Cyan
        if ($curlCmd) {
            & $curlCmd.Source -fL --connect-timeout 15 --max-time 180 --progress-bar -o $zipPath $url
            if ($LASTEXITCODE -ne 0) { throw "curl finalizo con codigo $LASTEXITCODE" }
        } else {
            $ProgressPreference = 'Continue'
            Invoke-WebRequest -Uri $url -OutFile $zipPath -UseBasicParsing -TimeoutSec 120
        }
        $zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
        try {
            $entry = $zip.Entries | Where-Object { $_.FullName -match '(^|/)bin/ffmpeg\.exe$' -and $_.Length -gt 0 } | Select-Object -First 1
            if (-not $entry) { throw 'No se encontro bin/ffmpeg.exe dentro del zip' }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $destExe, $true)
            Write-Host "[OK] Sidecar listo en: $destExe" -ForegroundColor Green
            exit 0
        } finally {
            $zip.Dispose()
        }
    } catch {
        Write-Host "[!] Fallo espejo ($($_.Exception.Message))" -ForegroundColor Yellow
    } finally {
        Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
    }
}

throw 'No se pudo descargar ffmpeg.exe para Tauri.'
