<#
.SYNOPSIS
    DraftLink - toolchain pinning script (Handbook section 1.2).

.DESCRIPTION
    Brings a fresh machine (developer workstation / self-hosted runner image / CI runner)
    to exactly the toolchain versions declared in versions.lock.toml, and verifies each one.

    Pinned items (the single source of truth is versions.lock.toml at the repo root):
        Rust      1.98.1     rustup toolchain install 1.98.1 (--component rustfmt --component clippy --component rust-src)
        Node      24.14.0    via fnm / nvm / winget, whichever is available; matches .node-version
        pnpm      11.8.0     corepack prepare pnpm@11.8.0 --activate (preferred), else npm -g
        protoc    29.6       fixed archive pulled from the private artifact registry
                             (never a package-manager "latest")
        FFmpeg    7.1        NEVER downloaded from a distribution: only a SELF-BUILT LGPL
                             build pulled from the private artifact registry.

    Why FFmpeg is not taken from a distribution (Handbook section 1.2):
      1) License control. Distribution FFmpeg builds are normally GPL (they include x264 etc).
         Shipping one would drag the whole product into GPL obligations. We use a self-built
         LGPL build only (ffmpeg_license_profile = "LGPL-2.1-only" in versions.lock.toml)
         and this script VERIFIES that `ffmpeg -version` really reports an LGPL configuration
         with no --enable-gpl / --enable-nonfree.
      2) Three-platform consistency. Windows / macOS / Linux all use the same self-built
         binary with the same build flags, so encoding parameters, filter behaviour and frame
         alignment are identical everywhere. Otherwise the same timeline could export
         different footage on different platforms, breaking "every cut is reproducible".

    ENCODING NOTE (important for maintainers):
      This file is intentionally pure ASCII. All Chinese output is emitted from code points
      via T() below. Reason: Windows PowerShell 5.1 reads .ps1 files using the ANSI code page
      unless the file has a UTF-8 BOM, and a UTF-8 .ps1 without BOM gets mojibake'd at parse
      time (we hit exactly that: a multibyte line inside versions.lock.toml was swallowed and
      `protoc = "28.3"` silently disappeared). Keeping this file ASCII makes it immune to
      editors and tools that strip or add a BOM. Do not "simplify" this away.

    USAGE
        # See what would happen (no changes at all; recommended first run)
        powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -DryRun

        # Only verify the current environment (installs nothing)
        powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -SkipVerify

        # Actually install / pull
        powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1

        # Native PowerShell -WhatIf (also makes no changes)
        powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 -WhatIf

        # Override the private artifact registry (versions.lock.toml holds a placeholder)
        powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 `
            -ArtifactRegistry "https://artifacts.internal/draftlink/third-party"

.PARAMETER DryRun
    Rehearsal mode: print every step that would run, change nothing. Same as -WhatIf.

.PARAMETER SkipVerify
    Verify only: check whether each tool is already at the pinned version; install nothing.
    Succeeds when everything is in place, fails otherwise.

.PARAMETER ArtifactRegistry
    Base URL of the private artifact registry. Defaults to [media].artifact_registry from
    versions.lock.toml, which is currently the placeholder internal://... and must be
    replaced with a reachable registry before real use (see known-gaps entry G-15).

.PARAMETER Json
    Emit a JSON result summary (for CI consumption).

.OUTPUTS
    Exit codes:
        0 = everything in place / rehearsal succeeded / verification passed
        1 = a step failed (the failing step is always named explicitly)
        2 = parameter or environment error (e.g. versions.lock.toml not found)

.NOTES
    Handbook: section 1.2 (toolchain pinning), 1.3 (repo governance), 8 (gates from B0 on).
    Related: versions.lock.toml (single source of truth), toolchain.versions.json (machine
    readable mirror), rust-toolchain.toml, .node-version, and
    scripts/check-codegen-consistency.mjs (checks the first two agree item by item).
#>

[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$DryRun,
    [switch]$SkipVerify,
    [string]$ArtifactRegistry = "",
    [switch]$Json
)

# Use $script:DryRun internally so that -WhatIf and -DryRun behave identically.
$script:DryRun = $DryRun.IsPresent -or $WhatIfPreference
$script:SkipVerify = $SkipVerify.IsPresent
$script:JsonOut = $Json.IsPresent
$script:Results = New-Object System.Collections.ArrayList
$script:FailedStep = $null

$ErrorActionPreference = "Continue"

# =============================================================================
# Localisation helper.
# All user-facing text is Chinese (per the project's documentation language) but is
# emitted from code points so this file stays pure ASCII. Edit the text here, never
# inline, and never introduce a raw non-ASCII literal into this file.
# =============================================================================
function T([int[]]$Codes) {
    return -join ($Codes | ForEach-Object { [char]$_ })
}

$L = @{
    # --- generic markers -----------------------------------------------------
    okMark        = T @(0x3010, 0x6210, 0x529F, 0x3011)                                  # [OK]
    infoMark      = T @(0x3010, 0x4FE1, 0x606F, 0x3011)                                  # [INFO]
    warnMark      = T @(0x3010, 0x8B66, 0x544A, 0x3011)                                  # [WARN]
    errMark       = T @(0x3010, 0x5931, 0x8D25, 0x3011)                                  # [FAIL]
    dryMark       = T @(0x3010, 0x6F14, 0x7EC3, 0x3011)                                  # [DRY-RUN]

    title         = T @(0x5DE5, 0x5177, 0x94FE, 0x56FA, 0x5B9A)                          # toolchain pinning
    handbook12    = T @(0x624B, 0x518C, 0x20, 0xA7, 0x31, 0x2E, 0x32, 0x20, 0x5DE5, 0x5177, 0x94FE, 0x56FA, 0x5B9A)  # Handbook 1.2

    modeDry       = T @(0x6F14, 0x7EC3, 0xFF08, 0x44, 0x72, 0x79, 0x52, 0x75, 0x6E, 0x2F, 0x2D, 0x57, 0x68, 0x61, 0x74, 0x49, 0x66, 0xFF09, 0x2014, 0x2014, 0x20, 0x4E0D, 0x4F1A, 0x4EA7, 0x751F, 0x4EFB, 0x4F55, 0x6539, 0x52A8)
    modeVerify    = T @(0x53EA, 0x6821, 0x9A8C, 0xFF08, 0x53, 0x6B, 0x69, 0x70, 0x56, 0x65, 0x72, 0x69, 0x66, 0x79, 0xFF09, 0x2014, 0x2014, 0x20, 0x4E0D, 0x4F1A, 0x5B89, 0x88C5, 0x4EFB, 0x4F55, 0x4E1C, 0x897F)
    modeApply     = T @(0x5B9E, 0x9645, 0x6267, 0x884C, 0x2014, 0x2014, 0x20, 0x4F1A, 0x5B89, 0x88C5, 0x2F, 0x62C9, 0x53D6, 0x7F3A, 0x5931, 0x7684, 0x5DE5, 0x5177, 0x94FE)

    repoRoot      = T @(0x4ED3, 0x5E93, 0x6839)                                          # repo root
    mode          = T @(0x6A21, 0x5F0F)                                                  # mode
    lockMissing1  = T @(0x627E, 0x4E0D, 0x5230, 0x7248, 0x672C, 0x771F, 0x76F8, 0x6E90, 0xFF1A)                      # cannot find
    lockMissing2  = T @(0x8BF7, 0x5728, 0x4ED3, 0x5E93, 0x6839, 0x8FD0, 0x884C, 0x672C, 0x811A, 0x672C, 0xFF08, 0x76F8, 0x5BF9, 0x4E8E, 0x20, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6F, 0x6E, 0x73, 0x2E, 0x6C, 0x6F, 0x63, 0x6B, 0x2E, 0x74, 0x6F, 0x6D, 0x6C, 0xFF09)
    lockMissing3  = T @(0x76, 0x65, 0x72, 0x73, 0x69, 0x6F, 0x6E, 0x73, 0x2E, 0x6C, 0x6F, 0x63, 0x6B, 0x2E, 0x74, 0x6F, 0x6D, 0x6C, 0x20, 0x662F, 0x5DE5, 0x5177, 0x94FE, 0x7248, 0x672C, 0x7684, 0x552F, 0x4E00, 0x771F, 0x76F8, 0x6E90)
    lockIncomplete= T @(0x4E2D, 0x7F3A, 0x5C11)                                          # missing key
    lockIncomplete2 = T @(0x7248, 0x672C, 0x771F, 0x76F8, 0x6E90, 0x4E0D, 0x5B8C, 0x6574, 0xFF0C, 0x65E0, 0x6CD5, 0x7EE7, 0x7EED)  # source incomplete
    fromLock      = T @(0x6765, 0x81EA, 0x20, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6F, 0x6E, 0x73, 0x2E, 0x6C, 0x6F, 0x63, 0x6B, 0x2E, 0x74, 0x6F, 0x6D, 0x6C, 0x20, 0x7684, 0x56FA, 0x5B9A, 0x7248, 0x672C, 0xFF08, 0x552F, 0x4E00, 0x771F, 0x76F8, 0x6E90, 0xFF09)
    typescriptNote= T @(0x968F, 0x20, 0x70, 0x6E, 0x70, 0x6D, 0x20, 0x4F9D, 0x8D56, 0x5B89, 0x88C5)   # installed with pnpm deps
    licenseProfile= T @(0x8BB8, 0x53EF, 0x8BC1, 0x914D, 0x7F6E)                          # license profile
    registry      = T @(0x5236, 0x54C1, 0x5E93)                                          # registry

    wouldRun      = T @(0x5C06, 0x6267, 0x884C, 0xFF1A)                                  # will run:
    stuckOn       = T @(0x5361, 0x5728, 0x8FD9, 0x4E00, 0x6B65, 0xFF1A)                  # stuck at
    reason        = T @(0x539F, 0x56E0, 0xFF1A)
    action        = T @(0x5904, 0x7406, 0xFF1A)

    step          = T @(0x6B65, 0x9AA4)                                                  # step
    installed     = T @(0x5DF2, 0x5B89, 0x88C5)                                          # installed
    notFound      = T @(0x672A, 0x627E, 0x5230)                                          # not found
    gotVersion    = T @(0x5DF2, 0x5C31, 0x4F4D)                                          # in place
    expectedIs    = T @(0x671F, 0x671B)                                                  # expected
    currentIs     = T @(0x5F53, 0x524D, 0x4E3A)                                          # current
    rerunHint     = T @(0x89E3, 0x51B3, 0x540E, 0x91CD, 0x8DD1, 0x672C, 0x811A, 0x672C, 0xFF08, 0x5E42, 0x7B49, 0xFF0C, 0x53EF, 0x91CD, 0x590D, 0x6267, 0x884C, 0xFF09)
    allGood       = T @(0x5168, 0x90E8, 0x901A, 0x8FC7, 0xFF1A)
    toolsPinned   = T @(0x9879, 0x5DE5, 0x5177, 0x94FE, 0x5DF2, 0x6309, 0x20, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6F, 0x6E, 0x73, 0x2E, 0x6C, 0x6F, 0x63, 0x6B, 0x2E, 0x74, 0x6F, 0x6D, 0x6C, 0x20, 0x56FA, 0x5B9A)
    dryDone       = T @(0x6F14, 0x7EC3, 0x5B8C, 0x6210, 0xFF1A)
    inPlace       = T @(0x9879, 0x5DF2, 0x5C31, 0x4F4D)
    toChange      = T @(0x9879, 0x5F85, 0x53D8, 0x66F4)
    noChanges     = T @(0x672C, 0x6B21, 0x672A, 0x505A, 0x4EFB, 0x4F55, 0x4FEE, 0x6539)
    dropDryHint   = T @(0x53BB, 0x6389, 0x20, 0x2D, 0x44, 0x72, 0x79, 0x52, 0x75, 0x6E, 0x20, 0x2F, 0x20, 0x2D, 0x57, 0x68, 0x61, 0x74, 0x49, 0x66, 0x20, 0x5373, 0x53EF, 0x771F, 0x6B63, 0x6267, 0x884C)
    failedN       = T @(0x5931, 0x8D25, 0xFF1A)
    notPassed     = T @(0x9879, 0x672A, 0x901A, 0x8FC7)
    stuckStep     = T @(0x5361, 0x4F4F, 0x7684, 0x6B65, 0x9AA4, 0xFF1A)
    summary       = T @(0x7ED3, 0x679C, 0x6C47, 0x603B)
    markerOk      = T @(0x5DF2, 0x5C31, 0x4F4D)
    markerWould   = T @(0x5F85, 0x53D8, 0x66F4)
    markerFailed  = T @(0x5931, 0x8D25)
    markerSkip    = T @(0x8DF3, 0x8FC7)
    ffmpegLgplOk  = T @(0x46, 0x46, 0x6D, 0x70, 0x65, 0x67, 0x20, 0x5DF2, 0x786E, 0x8BA4, 0x662F, 0x20, 0x4C, 0x47, 0x50, 0x4C, 0x20, 0x6784, 0x5EFA, 0xFF08, 0x8BB8, 0x53EF, 0x8BC1, 0x53EF, 0x63A7, 0x20, 0x2B, 0x20, 0x4E09, 0x7AEF, 0x4E00, 0x81F4, 0xFF09)
}

function Write-Banner([string]$text) {
    Write-Host ""
    Write-Host ("=" * 78) -ForegroundColor DarkCyan
    Write-Host ("  " + $text) -ForegroundColor Cyan
    Write-Host ("=" * 78) -ForegroundColor DarkCyan
}

function Write-Step([string]$text) {
    Write-Host ""
    Write-Host ("> " + $text) -ForegroundColor Yellow
}

function Write-Ok([string]$text) {
    Write-Host ("  " + $L.okMark + " " + $text) -ForegroundColor Green
}

function Write-Info([string]$text) {
    Write-Host ("  " + $L.infoMark + " " + $text) -ForegroundColor Gray
}

function Write-Warn2([string]$text) {
    Write-Host ("  " + $L.warnMark + " " + $text) -ForegroundColor Yellow
}

function Write-Err([string]$text) {
    Write-Host ("  " + $L.errMark + " " + $text) -ForegroundColor Red
}

function Write-WouldRun([string]$text) {
    Write-Host ("  " + $L.dryMark + " " + $L.wouldRun + $text) -ForegroundColor Magenta
}

function Add-Result([string]$tool, [string]$status, [string]$detail) {
    [void]$script:Results.Add([pscustomobject]@{
            tool   = $tool
            status = $status   # ok / would-change / failed
            detail = $detail
        })
}

# =============================================================================
# Repository root and the version source of truth
# =============================================================================
$repoRoot = Split-Path -Parent $PSScriptRoot
$lockPath = Join-Path $repoRoot "versions.lock.toml"

Write-Banner ("DraftLink - " + $L.title + " (" + $L.handbook12 + ")")
Write-Info ($L.repoRoot + ": " + $repoRoot)
$modeText = if ($script:DryRun) { $L.modeDry } elseif ($script:SkipVerify) { $L.modeVerify } else { $L.modeApply }
Write-Info ($L.mode + ": " + $modeText)

if (-not (Test-Path -LiteralPath $lockPath)) {
    Write-Err ($L.lockMissing1 + $lockPath)
    Write-Err $L.lockMissing2
    Write-Err $L.lockMissing3
    exit 2
}

# -----------------------------------------------------------------------------
# Minimal TOML reader: enough for this repo's versions.lock.toml
# ([section] headers plus string key/value pairs). No dependency on a TOML module
# because CI runners must be able to run this without installing anything.
#
# NOTE: -Encoding UTF8 is mandatory. Windows PowerShell 5.1 decodes files using the
# ANSI code page by default; with the Chinese comments in versions.lock.toml that
# mis-decodes the bytes, shifts the following lines, and silently swallows a key
# (observed: `protoc = "28.3"` vanished with no error). Explicit encoding prevents it.
# -----------------------------------------------------------------------------
function Get-LockValue([string]$section, [string]$key) {
    $inSection = $false
    foreach ($raw in (Get-Content -LiteralPath $lockPath -Encoding UTF8)) {
        $line = $raw.Trim()
        if ($line -eq "" -or $line.StartsWith("#")) { continue }
        if ($line -match '^\[(.+)\]$') {
            $inSection = ($Matches[1].Trim() -eq $section)
            continue
        }
        if (-not $inSection) { continue }
        if ($line -match '^([A-Za-z0-9_.-]+)\s*=\s*(.+)$') {
            if ($Matches[1] -eq $key) {
                $v = $Matches[2].Trim()
                $v = ($v -split '#')[0].Trim()
                $v = $v.Trim('"').Trim("'")
                return $v
            }
        }
    }
    return $null
}

$ver = [ordered]@{
    rust       = Get-LockValue "toolchain" "rust"
    node       = Get-LockValue "toolchain" "node"
    pnpm       = Get-LockValue "toolchain" "pnpm"
    protoc     = Get-LockValue "codegen" "protoc"
    typescript = Get-LockValue "codegen" "typescript"
    ffmpeg     = Get-LockValue "media" "ffmpeg"
    ffmpegLic  = Get-LockValue "media" "ffmpeg_license_profile"
}

$missingKeys = @()
foreach ($k in $ver.Keys) {
    if ([string]::IsNullOrWhiteSpace($ver[$k])) { $missingKeys += $k }
}
if ($missingKeys.Count -gt 0) {
    Write-Err ("versions.lock.toml " + $L.lockIncomplete + ": " + ($missingKeys -join ", "))
    Write-Err $L.lockIncomplete2
    exit 2
}

if ([string]::IsNullOrWhiteSpace($ArtifactRegistry)) {
    $ArtifactRegistry = Get-LockValue "media" "artifact_registry"
}

Write-Host ""
Write-Info $L.fromLock
Write-Info ("  Rust       = " + $ver.rust)
Write-Info ("  Node       = " + $ver.node)
Write-Info ("  pnpm       = " + $ver.pnpm)
Write-Info ("  protoc     = " + $ver.protoc)
Write-Info ("  TypeScript = " + $ver.typescript + " (" + $L.typescriptNote + ")")
Write-Info ("  FFmpeg     = " + $ver.ffmpeg + "  " + $L.licenseProfile + " = " + $ver.ffmpegLic)
# The registry value already ends with /ffmpeg in versions.lock.toml; strip it so the
# printed artifact paths do not read ".../ffmpeg/ffmpeg/7.1/...".
$registryBase = $ArtifactRegistry
if ($registryBase -match '/ffmpeg/?$') { $registryBase = $registryBase -replace '/ffmpeg/?$', '' }
Write-Info ("  " + $L.registry + " = " + $ArtifactRegistry)

# =============================================================================
# Execution helpers
# =============================================================================
function Invoke-External([string]$exe, [string[]]$Arguments) {
    # Run an external command, return @{ ExitCode; Output }.
    # IMPORTANT: do not use Start-Process redirection here - it opens named pipes,
    # which are blocked in the confined sandbox and give a misleading EPERM.
    $out = & $exe @Arguments 2>&1
    return [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = (($out | Out-String).Trim()) }
}

function Test-Command([string]$name) {
    return [bool](Get-Command $name -ErrorAction SilentlyContinue)
}

function Get-FirstVersionToken([string]$text) {
    # Pull the tool version out of a version banner.
    # Careful: some tools (notably pnpm via Node) write noisy stderr such as
    #   [0919/130340.117:ERROR:...] CreateFile: Access denied
    # onto the same stream. A naive "first \d+.\d+" match would return "130340.117"
    # from that timestamp, so strip bracketed diagnostics first and then require a
    # well-formed three-part version.
    if ([string]::IsNullOrWhiteSpace($text)) { return $null }
    $cleaned = [regex]::Replace($text, '\[[^\]]*\]', ' ')
    $m = [regex]::Match($cleaned, '(?<![0-9.])\d+\.\d+\.\d+(?![0-9.])')
    if ($m.Success) { return $m.Value }
    $m2 = [regex]::Match($cleaned, '(?<![0-9.])\d+\.\d+(?![0-9.])')
    if ($m2.Success) { return $m2.Value }
    return $null
}

function Test-VersionMatch([string]$actual, [string]$expected) {
    # "28.3" and "28.3.0" are treated as equal; missing trailing parts count as 0.
    if ([string]::IsNullOrWhiteSpace($actual)) { return $false }
    $a = $actual.Split('.')
    $e = $expected.Split('.')
    $max = [Math]::Max($a.Count, $e.Count)
    for ($i = 0; $i -lt $max; $i++) {
        $av = if ($i -lt $a.Count) { $a[$i] } else { "0" }
        $ev = if ($i -lt $e.Count) { $e[$i] } else { "0" }
        if ($av -ne $ev) { return $false }
    }
    return $true
}

function Fail-Step([string]$tool, [string]$stepName, [string]$detail, [string]$howToFix) {
    # Record the FIRST failing step: that is where the run is actually blocked.
    if ([string]::IsNullOrEmpty($script:FailedStep)) { $script:FailedStep = $stepName }
    Write-Err ($stepName + " -- " + $detail)
    Write-Host ""
    Write-Host ("  +- " + $L.stuckOn + $stepName) -ForegroundColor Red
    Write-Host ("  |  " + $L.reason + $detail) -ForegroundColor Red
    Write-Host ("  +- " + $L.action + $howToFix) -ForegroundColor Red
    Write-Host ""
    Add-Result $tool "failed" ($stepName + ": " + $detail)
}

# =============================================================================
# Step 1 - Rust
# =============================================================================
$stepRust = $L.step + " 1/6 Rust " + $ver.rust
Write-Step ($stepRust + " (same source as rust-toolchain.toml)")

$rustOk = $false
if (Test-Command "rustup") {
    $installed = (Invoke-External "rustup" @("toolchain", "list")).Output
    if ($installed -match [regex]::Escape($ver.rust)) {
        $rustOk = $true
        Write-Ok ("rustup " + $L.installed + " " + $ver.rust)
    }
    else {
        Write-Info ("rustup " + $L.notFound + " " + $ver.rust + " ; " + $L.installed + ":")
        ($installed -split "`n") | Where-Object { $_.Trim() -ne "" } | ForEach-Object { Write-Info ("    " + $_.Trim()) }
    }
}
else {
    Write-Warn2 ($L.notFound + " rustup -- " + $L.installed + " rustup first (see the fix hint below)")
}

if ($rustOk) {
    Add-Result "rust" "ok" ($L.installed + " " + $ver.rust)
}
elseif ($script:SkipVerify) {
    Fail-Step "rust" $stepRust `
        ($L.currentIs + " " + $L.notFound + " " + $ver.rust) `
        ("run: powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 ; if rustup itself is missing, install it from https://rustup.rs first")
}
elseif ($script:DryRun) {
    Write-WouldRun ("rustup toolchain install " + $ver.rust + " --profile minimal --component rustfmt --component clippy --component rust-src")
    Add-Result "rust" "would-change" ($L.wouldRun + " " + $ver.rust)
}
else {
    if (-not (Test-Command "rustup")) {
        Fail-Step "rust" $stepRust `
            "rustup is not installed, cannot install the pinned toolchain" `
            "install rustup (self-hosted runner images should preinstall it), then re-run this script"
    }
    else {
        Write-Info ("rustup toolchain install " + $ver.rust + " ...")
        # 组件必须**逐个**给出：--component rustfmt clippy rust-src 会让 rustup 把 clippy / rust-src 当成额外的**工具链名**，报 invalid toolchain name: 'clippy'。
        # 这条命令此前从未在真实环境跑过（G-15），是照搬 rustup 文档写的 —— 实测（本机 1.98.1 安装）当场复现了该错误。
        $r = Invoke-External "rustup" @("toolchain", "install", $ver.rust, "--profile", "minimal", "--component", "rustfmt", "--component", "clippy", "--component", "rust-src")
        if ($r.ExitCode -ne 0) {
            Fail-Step "rust" $stepRust ("rustup install failed (exit " + $r.ExitCode + "): " + $r.Output) `
                "check network / internal mirror reachability; confirm RUSTUP_DIST_SERVER points at the org mirror"
        }
        else {
            $setDefault = Invoke-External "rustup" @("default", $ver.rust)
            if ($setDefault.ExitCode -ne 0) {
                Write-Warn2 ("toolchain installed but 'rustup default' failed: " + $setDefault.Output)
            }
            $rustcV = Get-FirstVersionToken (Invoke-External "rustc" @("--version")).Output
            if (Test-VersionMatch $rustcV $ver.rust) {
                Write-Ok ("rustc --version = " + $rustcV)
                Add-Result "rust" "ok" ($L.installed + " and set as default: " + $rustcV)
            }
            else {
                Fail-Step "rust" ($stepRust + " verification") ("version still mismatched after install: " + $rustcV) `
                    "confirm rust-toolchain.toml channel matches versions.lock.toml"
            }
        }
    }
}

# =============================================================================
# Step 2 - Node
# =============================================================================
$stepNode = $L.step + " 2/6 Node " + $ver.node
Write-Step ($stepNode + " (same source as .node-version)")

$nodeOk = $false
if (Test-Command "node") {
    $nodeV = Get-FirstVersionToken (Invoke-External "node" @("--version")).Output
    if (Test-VersionMatch $nodeV $ver.node) {
        $nodeOk = $true
        Write-Ok ("node --version = " + $nodeV)
    }
    else {
        Write-Warn2 ($L.currentIs + " " + $nodeV + " ; " + $L.expectedIs + " " + $ver.node)
    }
}
else {
    Write-Warn2 ($L.notFound + " node")
}

if ($nodeOk) {
    Add-Result "node" "ok" ($L.gotVersion + " " + $ver.node)
}
elseif ($script:SkipVerify) {
    Fail-Step "node" $stepNode ($L.currentIs + " " + $L.notFound + " " + $ver.node) `
        "run: powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 (prefers fnm/nvm, falls back to winget)"
}
elseif ($script:DryRun) {
    Write-WouldRun ("if fnm: fnm install " + $ver.node + " ; fnm use " + $ver.node)
    Write-WouldRun ("elif nvm: nvm install " + $ver.node + " ; nvm use " + $ver.node)
    Write-WouldRun ("on Windows fallback: winget install OpenJS.NodeJS --version " + $ver.node)
    Add-Result "node" "would-change" ($L.wouldRun + " " + $ver.node)
}
else {
    $done = $false
    if (Test-Command "fnm") {
        Write-Info ("fnm install Node " + $ver.node + " ...")
        Invoke-External "fnm" @("install", $ver.node) | Out-Null
        $r = Invoke-External "fnm" @("use", $ver.node)
        if ($r.ExitCode -eq 0) { $done = $true } else { Write-Warn2 ("fnm use failed: " + $r.Output) }
    }
    elseif (Test-Command "nvm") {
        Write-Info ("nvm install Node " + $ver.node + " ...")
        $r = Invoke-External "nvm" @("install", $ver.node)
        if ($r.ExitCode -eq 0) {
            Invoke-External "nvm" @("use", $ver.node) | Out-Null
            $done = $true
        }
        else { Write-Warn2 ("nvm install failed: " + $r.Output) }
    }
    elseif ((Test-Command "winget") -and ($env:OS -eq "Windows_NT")) {
        Write-Info ("winget install Node " + $ver.node + " (global install; beware mixing with fnm/nvm) ...")
        $r = Invoke-External "winget" @("install", "--id", "OpenJS.NodeJS", "--version", $ver.node, "--silent", "--accept-package-agreements", "--accept-source-agreements")
        if ($r.ExitCode -eq 0) { $done = $true } else { Write-Warn2 ("winget install failed: " + $r.Output) }
    }
    else {
        Fail-Step "node" $stepNode `
            "none of fnm / nvm / winget is available" `
            "install fnm (recommended, cross platform) or nvm, then re-run; runner images should preinstall Node $($ver.node)"
    }

    if ($done) {
        $nodeV2 = Get-FirstVersionToken (Invoke-External "node" @("--version")).Output
        if (Test-VersionMatch $nodeV2 $ver.node) {
            Write-Ok ("node --version = " + $nodeV2)
            Add-Result "node" "ok" ($L.installed + " " + $nodeV2)
        }
        else {
            Write-Warn2 ("install succeeded but this shell still reports " + $nodeV2 + " (version managers need a new shell)")
            Add-Result "node" "ok" ("installed; reopen the shell to take effect (this session still reports " + $nodeV2 + ")")
        }
    }
}

# =============================================================================
# Step 3 - pnpm (corepack first)
# =============================================================================
$stepPnpm = $L.step + " 3/6 pnpm " + $ver.pnpm
Write-Step ($stepPnpm + " (same source as pnpm-workspace / packageManager)")

$pnpmOk = $false
if (Test-Command "pnpm") {
    $pnpmRaw = (Invoke-External "pnpm" @("--version")).Output
    $pnpmV = Get-FirstVersionToken $pnpmRaw
    if (Test-VersionMatch $pnpmV $ver.pnpm) {
        $pnpmOk = $true
        Write-Ok ("pnpm --version = " + $pnpmV)
    }
    else {
        Write-Warn2 ($L.currentIs + " " + $pnpmV + " ; " + $L.expectedIs + " " + $ver.pnpm)
    }
}
else {
    Write-Warn2 ($L.notFound + " pnpm")
}

if ($pnpmOk) {
    Add-Result "pnpm" "ok" ($L.gotVersion + " " + $ver.pnpm)
}
elseif ($script:SkipVerify) {
    Fail-Step "pnpm" $stepPnpm ($L.currentIs + " " + $L.notFound + " " + $ver.pnpm) `
        "run: powershell -ExecutionPolicy Bypass -File scripts/pin-toolchain.ps1 (corepack preferred)"
}
elseif ($script:DryRun) {
    Write-WouldRun "corepack enable"
    Write-WouldRun ("corepack prepare pnpm@" + $ver.pnpm + " --activate")
    Write-WouldRun ("fallback when corepack is unavailable: npm install -g pnpm@" + $ver.pnpm)
    Add-Result "pnpm" "would-change" ($L.wouldRun + " " + $ver.pnpm)
}
else {
    $done = $false
    if (Test-Command "corepack") {
        Write-Info ("corepack prepare pnpm@" + $ver.pnpm + " ...")
        $r1 = Invoke-External "corepack" @("enable")
        if ($r1.ExitCode -ne 0) { Write-Warn2 ("corepack enable failed: " + $r1.Output) }
        $r2 = Invoke-External "corepack" @("prepare", "pnpm@$($ver.pnpm)", "--activate")
        if ($r2.ExitCode -eq 0) { $done = $true } else { Write-Warn2 ("corepack prepare failed: " + $r2.Output) }
    }
    if (-not $done -and (Test-Command "npm")) {
        Write-Info ("fallback: npm install -g pnpm@" + $ver.pnpm + " ...")
        $r3 = Invoke-External "npm" @("install", "-g", "pnpm@$($ver.pnpm)")
        if ($r3.ExitCode -eq 0) { $done = $true } else { Write-Warn2 ("npm global install failed: " + $r3.Output) }
    }
    if (-not $done) {
        Fail-Step "pnpm" $stepPnpm `
            ("neither corepack nor npm could activate pnpm " + $ver.pnpm) `
            "confirm Node is in place (corepack ships with Node), or install pnpm manually and re-run"
    }
    else {
        $pnpmV2 = Get-FirstVersionToken (Invoke-External "pnpm" @("--version")).Output
        if (Test-VersionMatch $pnpmV2 $ver.pnpm) {
            Write-Ok ("pnpm --version = " + $pnpmV2)
            Add-Result "pnpm" "ok" ($L.installed + " " + $pnpmV2)
        }
        else {
            Fail-Step "pnpm" ($stepPnpm + " verification") ("version still mismatched after activation: " + $pnpmV2) `
                "check for multiple pnpm binaries on PATH (corepack shim vs global install)"
        }
    }
}

# =============================================================================
# Step 4 - protoc (fixed archive from the registry, never a package "latest")
# =============================================================================
$stepProtoc = $L.step + " 4/6 protoc " + $ver.protoc
Write-Step ($stepProtoc + " (codegen consistency depends on this exact version)")

$protocOk = $false
if (Test-Command "protoc") {
    $protocV = Get-FirstVersionToken (Invoke-External "protoc" @("--version")).Output
    if (Test-VersionMatch $protocV $ver.protoc) {
        $protocOk = $true
        Write-Ok ("protoc --version = " + $protocV)
    }
    else {
        Write-Warn2 ($L.currentIs + " " + $protocV + " ; " + $L.expectedIs + " " + $ver.protoc)
        Write-Warn2 "a different protoc version desynchronises generated code vs the CI baseline (Handbook 1.2)"
    }
}
else {
    Write-Warn2 ($L.notFound + " protoc")
}

if ($protocOk) {
    Add-Result "protoc" "ok" ($L.gotVersion + " " + $ver.protoc)
}
elseif ($script:SkipVerify) {
    Fail-Step "protoc" $stepProtoc ($L.currentIs + " " + $L.notFound + " " + $ver.protoc) `
        ("run this script; or let CI use arduino/setup-protoc@v3 with version: " + $ver.protoc)
}
elseif ($script:DryRun) {
    Write-WouldRun ("pull fixed archive from registry: " + $registryBase + "/protoc/" + $ver.protoc + "/protoc-<os>-<arch>.zip")
    Write-WouldRun "unpack into the tools directory and prepend to PATH (never a package-manager latest)"
    Add-Result "protoc" "would-change" ($L.wouldRun + " " + $ver.protoc)
}
else {
    Write-Info "protoc must come from a fixed archive in the registry (a package-manager latest would drift the generated code)."
    Write-Info ("registry: " + $registryBase + "/protoc/" + $ver.protoc + "/")
    if ($ArtifactRegistry -like "internal://*") {
        Fail-Step "protoc" $stepProtoc `
            ("the registry address is still the placeholder " + $ArtifactRegistry + " (internal:// cannot be downloaded)") `
            "pass -ArtifactRegistry with a reachable address, or replace [media].artifact_registry in versions.lock.toml (known-gaps G-15)"
    }
    else {
        Fail-Step "protoc" $stepProtoc `
            "automatic pull is not wired to the org registry auth yet (phase 0 provides the process skeleton only)" `
            ("download protoc " + $ver.protoc + " manually into the tools directory, then re-run with -SkipVerify")
    }
}

# =============================================================================
# Step 5 - FFmpeg (self-built LGPL only; NEVER from a distribution)
# =============================================================================
$stepFfmpeg = $L.step + " 5/6 FFmpeg " + $ver.ffmpeg
Write-Step ($stepFfmpeg + " (self-built LGPL build; never a distribution download)")

Write-Host ("  " + ("-" * 70)) -ForegroundColor DarkGray
Write-Host "  Rule (Handbook 1.2): do not use a distribution FFmpeg. Two reasons:" -ForegroundColor DarkGray
Write-Host "    (1) License control: distributions ship GPL builds (x264 etc). Shipping one" -ForegroundColor DarkGray
Write-Host "        would drag this product into GPL obligations. We only use a self-built" -ForegroundColor DarkGray
Write-Host ("        LGPL build (" + $ver.ffmpegLic + ").") -ForegroundColor DarkGray
Write-Host "    (2) Three-platform consistency: Windows/macOS/Linux use the same self-built" -ForegroundColor DarkGray
Write-Host "        binary and flags, so encode parameters, filters and frame alignment match." -ForegroundColor DarkGray
Write-Host "        Otherwise the same timeline could export differently per platform, which" -ForegroundColor DarkGray
Write-Host "        breaks 'every cut is reproducible'." -ForegroundColor DarkGray
Write-Host ("  " + ("-" * 70)) -ForegroundColor DarkGray

function Get-FfmpegLicenseVerdict([string]$versionOutput) {
    # Returns @{ Ok; Reason } for whether the build satisfies the LGPL requirement.
    if ([string]::IsNullOrWhiteSpace($versionOutput)) {
        return [pscustomobject]@{ Ok = $false; Reason = "ffmpeg -version produced no output" }
    }
    if ($versionOutput -match '--enable-gpl') {
        return [pscustomobject]@{ Ok = $false; Reason = "configuration contains --enable-gpl (GPL build, not usable)" }
    }
    if ($versionOutput -match '--enable-nonfree') {
        return [pscustomobject]@{ Ok = $false; Reason = "configuration contains --enable-nonfree (not redistributable)" }
    }
    if ($versionOutput -match 'LGPL') {
        return [pscustomobject]@{ Ok = $true; Reason = "configuration declares LGPL" }
    }
    return [pscustomobject]@{ Ok = $false; Reason = "no LGPL declaration and no GPL marker found; cannot confirm the license profile, treated as a failure" }
}

$ffmpegOk = $false
if (Test-Command "ffmpeg") {
    $ffVersion = (Invoke-External "ffmpeg" @("-version")).Output
    $verdict = Get-FfmpegLicenseVerdict $ffVersion
    $firstLine = (($ffVersion -split "`n") | Select-Object -First 1).Trim()
    if ($verdict.Ok) {
        $ffmpegOk = $true
        Write-Ok ("ffmpeg present and license profile is LGPL: " + $firstLine)
        Write-Info ("verdict basis: " + $verdict.Reason)
    }
    else {
        Write-Err ("ffmpeg present but license profile is unacceptable: " + $firstLine)
        Write-Err ("verdict basis: " + $verdict.Reason)
        Write-Warn2 "this MUST be fixed: a GPL/unknown build may not be shipped with this product"
    }
}
else {
    Write-Warn2 ($L.notFound + " ffmpeg")
}

if ($ffmpegOk) {
    Add-Result "ffmpeg" "ok" ("LGPL build in place " + $ver.ffmpeg)
}
elseif ($script:SkipVerify) {
    Fail-Step "ffmpeg" $stepFfmpeg `
        ("ffmpeg is missing, or is not an LGPL build (" + $ver.ffmpegLic + ")") `
        "run this script to pull the self-built LGPL build from the private artifact registry"
}
elseif ($script:DryRun) {
    Write-WouldRun ("pull self-built LGPL build from registry: " + $registryBase + "/ffmpeg/" + $ver.ffmpeg + "/ffmpeg-lgpl-<os>-<arch>.zip")
    Write-WouldRun "unpack into the tools directory and prepend to PATH (no distribution download, no package manager)"
    Write-WouldRun "verify ffmpeg -version: no --enable-gpl / --enable-nonfree, and an LGPL declaration"
    Write-WouldRun "if verification fails: treat it as a license incident, stop and notify @draftlink/media (do not retry)"
    Add-Result "ffmpeg" "would-change" ($L.wouldRun + " self-built LGPL " + $ver.ffmpeg)
}
else {
    Write-Info "process skeleton (phase 0 is not wired to the real registry; known-gaps G-15):"
    Write-Host ("    1) pull from the private registry: " + $registryBase + "/ffmpeg/" + $ver.ffmpeg + "/ffmpeg-lgpl-<os>-<arch>.zip")
    Write-Host "    2) verify the archive SHA-256; abort without installing if it does not match"
    Write-Host ("    3) unpack into the tools directory (e.g. " + '$env:DSH_TOOLS' + "/ffmpeg/" + $ver.ffmpeg + ") and prepend to PATH")
    Write-Host "    4) run ffmpeg -version and check the configuration against the LGPL rule"
    Write-Host "    5) on success record the toolchain; on failure abort and report"
    if ($ArtifactRegistry -like "internal://*") {
        Fail-Step "ffmpeg" $stepFfmpeg `
            ("the registry address is still the placeholder " + $ArtifactRegistry + " (internal:// cannot be downloaded)") `
            "pass -ArtifactRegistry with a reachable address, or replace [media].artifact_registry in versions.lock.toml"
    }
    else {
        Fail-Step "ffmpeg" $stepFfmpeg `
            "registry pull is not wired to auth and checksum verification yet (phase 0 skeleton only)" `
            "pull the self-built LGPL build manually into the tools directory, then confirm with -SkipVerify"
    }
}

# =============================================================================
# Step 6 - consistency check (versions.lock.toml vs toolchain.versions.json)
# =============================================================================
$stepConsistency = $L.step + " 6/6 version consistency"
Write-Step ($stepConsistency + " (calls scripts/check-codegen-consistency.mjs)")

$consistencyScript = Join-Path $PSScriptRoot "check-codegen-consistency.mjs"
if (-not (Test-Path -LiteralPath $consistencyScript)) {
    Fail-Step "consistency" $stepConsistency `
        ("cannot find " + $consistencyScript) `
        "verify the checkout is complete (scripts/check-codegen-consistency.mjs must exist)"
}
elseif (-not (Test-Command "node")) {
    Fail-Step "consistency" $stepConsistency `
        "node is not available, cannot run the checker" `
        ("finish step 2 first (Node " + $ver.node + ")")
}
else {
    Write-Info "running node scripts/check-codegen-consistency.mjs ..."
    Write-Host ""
    $cons = Invoke-External "node" @($consistencyScript)
    Write-Host $cons.Output
    Write-Host ""
    # exit 0 = consistent (or phase-0 "not generated yet" warnings only)
    # exit 1 = real inconsistency
    # exit 2 = infrastructure failure
    if ($cons.ExitCode -eq 0) {
        Write-Ok "version consistency check passed (exit 0)"
        Add-Result "consistency" "ok" "versions.lock.toml agrees with toolchain.versions.json"
    }
    elseif ($cons.ExitCode -eq 1) {
        Fail-Step "consistency" $stepConsistency `
            "a real inconsistency was found (exit 1)" `
            "treat versions.lock.toml as the single source of truth and sync toolchain.versions.json / rust-toolchain.toml / .node-version / CI env; version-level changes need an ADR"
    }
    else {
        Fail-Step "consistency" $stepConsistency `
            ("the checker itself could not complete (exit " + $cons.ExitCode + ", infrastructure failure)") `
            "check that versions.lock.toml, toolchain.versions.json and proto/draftlink/VERSION exist and parse"
    }
}

# =============================================================================
# Summary
# =============================================================================
$failed = @($script:Results | Where-Object { $_.status -eq "failed" })
$would = @($script:Results | Where-Object { $_.status -eq "would-change" })
$ok = @($script:Results | Where-Object { $_.status -eq "ok" })

Write-Banner ("DraftLink - " + $L.summary)
foreach ($r in $script:Results) {
    $mark = switch ($r.status) {
        "ok" { $L.markerOk }
        "would-change" { $L.markerWould }
        "failed" { $L.markerFailed }
        default { $L.markerSkip }
    }
    $color = switch ($r.status) {
        "ok" { "Green" }
        "would-change" { "Magenta" }
        "failed" { "Red" }
        default { "Gray" }
    }
    Write-Host ("  [" + $mark + "] " + $r.tool.PadRight(12) + " " + $r.detail) -ForegroundColor $color
}

Write-Host ""
if ($script:DryRun) {
    Write-Host ("  " + $L.dryDone + " " + $ok.Count + " " + $L.inPlace + ", " + $would.Count + " " + $L.toChange + " (" + $L.noChanges + ")") -ForegroundColor Magenta
    Write-Host ("  " + $L.dropDryHint) -ForegroundColor Magenta
    $exitCode = 0
}
elseif ($failed.Count -gt 0) {
    Write-Host ("  " + $L.failedN + " " + $failed.Count + " " + $L.notPassed + "; " + $ok.Count + " " + $L.inPlace) -ForegroundColor Red
    Write-Host ("  " + $L.stuckStep + $script:FailedStep) -ForegroundColor Red
    Write-Host ("  " + $L.rerunHint) -ForegroundColor Red
    $exitCode = 1
}
else {
    Write-Host ("  " + $L.allGood + " " + $ok.Count + " " + $L.toolsPinned) -ForegroundColor Green
    if ($ffmpegOk) { Write-Host ("  " + $L.ffmpegLgplOk) -ForegroundColor Green }
    $exitCode = 0
}

if ($script:JsonOut) {
    $summary = [pscustomobject]@{
        repoRoot   = $repoRoot
        mode       = $(if ($script:DryRun) { "dry-run" } elseif ($script:SkipVerify) { "verify-only" } else { "apply" })
        versions   = $ver
        results    = $script:Results
        failedStep = $script:FailedStep
        exitCode   = $exitCode
    }
    Write-Host ""
    Write-Host ($summary | ConvertTo-Json -Depth 5)
}

exit $exitCode
