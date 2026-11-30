# Clean AMD RDNA 4 (RX 9070 XT) launcher for the D3D12 runtime.
# Defaults to the release build and omits NVIDIA-only 32-lane workarounds.
param(
    [string]$Exe = '',
    [string]$Game = $env:LEONIDA_GAME_DIR,
    [string]$Data = '',
    [ValidateSet('series-x', 'series-s')][string]$Console = 'series-x',
    [ValidateSet('2160', '1440', '1080', '720')][string]$Resolution = '1440',
    [ValidateSet('release', 'diag')][string]$Build = 'release',
    [switch]$RayTracing,
    [switch]$HwBvh,
    [switch]$HwBvhCheck,
    [switch]$Ports,
    [switch]$MotionBlur,
    [switch]$SkipWaterVolumetrics,
    [switch]$Panel,
    [switch]$NoPrecompile,
    [switch]$WarmAll,
    [int]$WarmLimit = 0,
    [int]$FpsCap = 0,
    [uint32]$WindowsBarMB = 1024,
    [hashtable]$More = @{}
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

if (-not $Exe) {
    if (-not $Game) {
        throw "Pass -Exe <path-to-title.exe> or -Game <title-dir> (or set LEONIDA_GAME_DIR)."
    }
    $found = Get-ChildItem -Path $Game -Filter '*.exe' -File -ErrorAction SilentlyContinue |
        Sort-Object Length -Descending | Select-Object -First 1
    if (-not $found) { throw "No title executable found in: $Game" }
    $Exe = $found.FullName
}
if (-not (Test-Path $Exe)) { throw "Missing title executable: $Exe" }
if (-not $Game) { $Game = Split-Path -Parent $Exe }

if (-not $Data) {
    $Data = Join-Path $env:LOCALAPPDATA 'mandy-rdna4-rt'
}

$leonida = Join-Path $root "target\$Build\leonida.exe"
if (-not (Test-Path $leonida)) {
    throw "Missing $leonida. Build it first: cargo build $(if ($Build -eq 'release') { '--release' } else { '--profile diag --features diagnostics' }) -p leonida"
}

Get-ChildItem Env:LEONIDA_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" }

New-Item -ItemType Directory -Force -Path $Data | Out-Null
$cacheDir = Join-Path $Data 'cache-rdna4'
$dataDir  = Join-Path $Data 'data'
$logDir   = Join-Path $Data 'logs'
New-Item -ItemType Directory -Force -Path $cacheDir, $dataDir, $logDir | Out-Null

$cfg = Join-Path $Data 'leonida.toml'
if (-not (Test-Path $cfg)) {
    @"
[paths]
game_dir = '$($Game.Replace('\', '/'))'
cache_dir = '$($cacheDir.Replace('\', '/'))'
data_dir = '$($dataDir.Replace('\', '/'))'
"@ | Set-Content -Encoding UTF8 $cfg
}

$env:LEONIDA_CONFIG    = $cfg
$env:LEONIDA_CACHE_DIR = $cacheDir
$env:LEONIDA_DATA_DIR  = $dataDir

$settings = @{
    LEONIDA_TEXTURE_NO_WAIT        = '0'
    LEONIDA_RELAY                  = '2'
    LEONIDA_CARD_STEPS             = '2'
    LEONIDA_WIDE_BACK              = '1'
    LEONIDA_CARD_REHASH_RUNS       = '1'
    LEONIDA_JOIN_COPIES            = '1'
    LEONIDA_INDIRECT_WINDOW        = '1'
    LEONIDA_RELAY_COPY             = '1'
    LEONIDA_FETCH_CHECK            = '1'
    LEONIDA_INDIRECT_BATCH         = '4'
    LEONIDA_MAP_THREADS            = '1'
    LEONIDA_TITLE_PRIORITIES       = '0'
    LEONIDA_CARD_AWAKE             = '0'
    LEONIDA_STORE_BESIDE           = '1'
    LEONIDA_ALIAS_DIRECT           = '1'
    LEONIDA_SHOW_AFTER             = '1'
    LEONIDA_D3D12_DRED             = 'light'
    LEONIDA_THIN                   = '1'
    LEONIDA_JOIN_PARTS             = '8'
    LEONIDA_UPLOAD_AHEAD           = '1'
    LEONIDA_NAN_SCRUB              = '1'
    LEONIDA_STATIC_SAMPLERS_LINEAR = 'PS_Composite'
    LEONIDA_EARLY_DEPTH            = '1'
    LEONIDA_PLACED_TITLE           = '1'
    LEONIDA_PIPELINE_WAIT_MS       = '10000'
    LEONIDA_CARD_BUFFERS_MIN_MB    = '1'
    LEONIDA_CARD_BUFFERS_MIN_KB    = '64'
    LEONIDA_CARD_BUFFERS_MB        = '1536'
    LEONIDA_FILL_TITLE             = '1'
    LEONIDA_WC_NO_BACK             = '1'
    LEONIDA_MEMORY_MAP             = '0'
    LEONIDA_SECTION_MB             = '16'
    LEONIDA_SMALL_BUFFER_POOL      = '1'
    LEONIDA_READ_BACK_POOL         = '1'
    LEONIDA_RAW_VIEW_CLAMP         = '1'
    LEONIDA_COPY_CLIP              = '1'
    LEONIDA_HELD_GREY              = '1'
    LEONIDA_NATIVE_F16             = '1'
    LEONIDA_WINDOWS_BAR_MB         = "$WindowsBarMB"
    LEONIDA_LOG                    = 'info'
}

if ($Console -eq 'series-x' -and [int]$Resolution -le 1440) {
    $settings.LEONIDA_OUTPUT = '2560x1440'
    $settings.LEONIDA_RENDER_SCALE = ([int]$Resolution / 1440.0).ToString('0.####', [Globalization.CultureInfo]::InvariantCulture)
} else {
    $outHeight = if ($Console -eq 'series-x') { 2160 } else { 1080 }
    $settings.LEONIDA_RENDER_SCALE = ([int]$Resolution / [double]$outHeight).ToString('0.####', [Globalization.CultureInfo]::InvariantCulture)
}
$settings.LEONIDA_OWN_UPSCALER = '1'

if ($HwBvh -or $HwBvhCheck) { $RayTracing = $true }
if ($RayTracing) {
    $settings.LEONIDA_BVH_BUILDER = '1'
    $settings.LEONIDA_AMBIENT     = '0'
    if ($HwBvh) {
        $settings.LEONIDA_HW_BVH = '1'
        if ($HwBvhCheck) { $settings.LEONIDA_HW_BVH_CHECK = '1' }
    }
} else {
    $settings.LEONIDA_BVH_MISS      = '1'
    $settings.LEONIDA_RT_RESOLVE    = '1'
    $settings.LEONIDA_ACTIVATE_RAYS = '1'
    $settings.LEONIDA_AMBIENT       = '0.8'
    $settings.LEONIDA_AMBIENT_MOST  = '2'
    $settings.LEONIDA_AMBIENT_AIR   = '1.5'
    $settings.LEONIDA_REFLECT_MOST  = '0.5'
    $settings.LEONIDA_AMBIENT_ALPHA = '4'
}

$skip = @()
if ($SkipWaterVolumetrics) {
    $skip += '6f225b641c5b0708', '5dc3b25986622949', '926c46bab3b86bd6', '6871d6e4b3ac9a10', 'a10179ab7eda0dc3'
}
if (-not $MotionBlur) {
    $skip += '51e19585b4753814', 'aaabcd7a8ec90db8', '9f3ecb8d133084bf', '2a00e6082220d9a5'
}
if ($skip.Count -gt 0) {
    $settings.LEONIDA_SKIP_PIPELINES = $skip -join ','
}

if ($Ports) {
    # Proven zero-PCIe CPU submit-thread wins for discrete RDNA 4 GPUs:
    # - Port #6 (PORT_GUARD): RwLock + per-block BUSY bitset + parallel refresh_front planning
    # - Port #7 (PORT_JOURNAL): early heap-sync round + sharded write-watch journal
    # - WIDE_SPIN=200: 200 us spin before Condvar sleep on helper threads
    # - BATCH_KEPT=1: reuses submission Batch allocations
    # - SEND_BAR=1 + TEARING + ALLOCATOR_TRIM
    # NOTE: PORT_CONSTANTS (#1) and PORT_CBV (#5) are intentionally omitted on discrete RDNA 4
    # to keep hot constant/skinning buffers in local VRAM instead of crossing PCIe.
    $settings.LEONIDA_PORT_GUARD       = '1'
    $settings.LEONIDA_PORT_JOURNAL     = '1'
    $settings.LEONIDA_SYNC_FINE        = '1'
    $settings.LEONIDA_WIDE_SPIN        = '200'
    $settings.LEONIDA_BATCH_KEPT       = '1'
    $settings.LEONIDA_THIN_THREADS     = '14'
    $settings.LEONIDA_SEND_BAR         = '1'
    $settings.LEONIDA_SUBMIT_CCD1      = '1'
    $settings.LEONIDA_TEARING          = '1'
    $settings.LEONIDA_ALLOCATOR_TRIM   = '1'
}

if ($Panel) { $settings.LEONIDA_PANEL = '1' }
if ($FpsCap -gt 0) { $settings.LEONIDA_FRAME_INTERVAL_MS = '{0:F3}' -f (1000.0 / $FpsCap) }
if (-not $NoPrecompile) { $settings.LEONIDA_PIPELINE_BOOK = '1' }

foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }

# Sync UI/fullscreen resolution in settings.xml so menus scale cleanly at 1440p.
if ("$($settings.LEONIDA_OUTPUT)" -match '^(\d+)x(\d+)$') {
    $outW = $Matches[1]; $outH = $Matches[2]
    Get-ChildItem (Join-Path $dataDir '*\storage\settings\settings.xml') -ErrorAction SilentlyContinue | ForEach-Object {
        $file = $_.FullName
        $text = [IO.File]::ReadAllText($file)
        $new = $text
        foreach ($block in 'uiResolution', 'resolutionFullscreen') {
            $new = [regex]::Replace($new, "(<$block>\s*<width value=`")[^`"]*(`" />\s*<height value=`")[^`"]*(`" />)", "`${1}$outW`${2}$outH`${3}")
        }
        if ($new -ne $text) {
            if (-not (Test-Path "$file.original")) { Copy-Item $file "$file.original" }
            [IO.File]::WriteAllText($file, $new, (New-Object Text.UTF8Encoding $false))
            Write-Host "Updated title UI/fullscreen resolution to ${outW}x$outH in $file"
        }
    }
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$log = Join-Path $logDir "rdna4-$stamp.log"
$head = (& git -C (Split-Path $root) log -1 --format='%h %s' 2>$null)
"launch: $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') | build=$Build | console=$Console | res=$Resolution | RT=$RayTracing | HwBvh=$HwBvh | HwBvhCheck=$HwBvhCheck | Ports=$Ports | BarMB=$WindowsBarMB | HEAD $head" | Tee-Object -FilePath $log

if (-not $NoPrecompile) {
    $archive = Join-Path $Game 'shaders.rpf'
    $from = if (Test-Path $archive) { $archive } else { $Game }
    $logWas = $env:LEONIDA_LOG; $env:LEONIDA_LOG = 'error'
    $stopWas = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    Push-Location $root
    try {
        Write-Host "Precompiling shaders into $cacheDir (first run takes ~1-2 min, seconds after; -NoPrecompile skips)..."
        & $leonida shaders $from | Where-Object { $_ -match 'shaders in the cache|do not translate' } | ForEach-Object { Write-Host "  $_" }
        $warmArgs = @('warm')
        if (-not $WarmAll) { $warmArgs += '--used' }
        if ($WarmLimit -gt 0) { $warmArgs += '--limit', "$WarmLimit" }
        Write-Host "Precompiling known pipelines ($(if ($WarmAll) { 'all' } else { 'used' }))..."
        & $leonida @warmArgs | Where-Object { $_ -match 'pipelines known|^\d+ of |made in' } | ForEach-Object { Write-Host "  $_" }
    } finally {
        $ErrorActionPreference = $stopWas
        if ($null -eq $logWas) { Remove-Item Env:LEONIDA_LOG -ErrorAction SilentlyContinue } else { $env:LEONIDA_LOG = $logWas }
        Pop-Location
    }
}

Write-Host "Launching d3d12 runtime ($Build, $Console, res=${Resolution}p, RT=$RayTracing, HwBvh=$HwBvh) -> $log"
$runArgs = @('run', "`"$Exe`"", '--execute', '--console', $Console)
Push-Location $root
try {
    Start-Process -FilePath $leonida -ArgumentList $runArgs -NoNewWindow -Wait -RedirectStandardError $log
} finally {
    Pop-Location
}
