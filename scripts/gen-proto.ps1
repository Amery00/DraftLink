# =============================================================================
# proto 生成（手册 §1.2：protoc/代码生成版本固定，生成物入仓并在 CI 校验一致性）
#
# 用法：
#   pwsh scripts/gen-proto.ps1              # 生成 Rust 生成物到 crates/proto/gen
#   pwsh scripts/gen-proto.ps1 -Check       # 只校验"生成物与定义一致"，不写盘（CI 用）
#   pwsh scripts/gen-proto.ps1 -WhatIf      # 只打印将要做什么
#
# 说明：
#   - protoc 版本必须与 versions.lock.toml 的 codegen.protoc 一致；
#   - 本机若没有 protoc，脚本会明确报错并给出版本要求，不会静默跳过；
#   - 阶段 0 本机无 protoc、无 cargo，所以本脚本在 CI 环境才会真正执行。
# =============================================================================
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [switch]$Check,
    [switch]$WhatIf
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$protoDir = Join-Path $repoRoot 'proto'
$genDir = Join-Path $repoRoot 'crates/proto/gen'
$lockFile = Join-Path $repoRoot 'versions.lock.toml'

function Get-LockedProtocVersion {
    if (-not (Test-Path $lockFile)) { throw "找不到版本真相源：$lockFile" }
    $line = Select-String -Path $lockFile -Pattern '^\s*protoc\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $line) { throw "versions.lock.toml 里没有 codegen.protoc，版本真相源不完整" }
    return $line.Matches[0].Groups[1].Value
}

$lockedProtoc = Get-LockedProtocVersion
Write-Host "[i] 锁定 protoc 版本：$lockedProtoc" -ForegroundColor Cyan

$protoc = Get-Command protoc -ErrorAction SilentlyContinue
if (-not $protoc) {
    Write-Host "[x] 未找到 protoc。请先运行 scripts/pin-toolchain.ps1 安装固定版本 $lockedProtoc。" -ForegroundColor Red
    Write-Host "    §1.2 要求：protoc 版本固定，生成物入仓 —— 不允许用任意版本的 protoc 生成。" -ForegroundColor Yellow
    exit 1
}

$actual = (& protoc --version) -replace '^libprotoc\s+', ''
if ($actual.Trim() -ne $lockedProtoc) {
    Write-Host "[x] protoc 版本不匹配：本机 $actual，锁定 $lockedProtoc" -ForegroundColor Red
    Write-Host "    版本不一致会让生成物与 CI 的不一致，属于流程缺陷。" -ForegroundColor Yellow
    exit 1
}

$protoFiles = @(
    (Join-Path $protoDir 'draftlink/timeline.proto'),
    (Join-Path $protoDir 'draftlink/op.proto')
)
foreach ($f in $protoFiles) {
    if (-not (Test-Path $f)) { throw "缺少 proto 定义：$f" }
}

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    Write-Host "[x] 未找到 cargo。生成需要 prost-build/tonic-build，请先装 Rust（scripts/pin-toolchain.ps1）。" -ForegroundColor Red
    exit 1
}

if ($WhatIf) {
    Write-Host "[WhatIf] 将执行：cargo build -p draftlink-proto --features codegen" -ForegroundColor Yellow
    Write-Host "[WhatIf] 输出目录：$genDir" -ForegroundColor Yellow
    Write-Host "[WhatIf] 生成后必须：node scripts/check-codegen-consistency.mjs（CI 门禁）" -ForegroundColor Yellow
    exit 0
}

if ($Check) {
    # 校验模式：CI 用。不写盘，只比较"重新生成的输出"与仓内生成物是否一致。
    Write-Host "[i] 校验模式：生成到临时目录后与仓内生成物比对" -ForegroundColor Cyan
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("draftlink-codegen-check-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $tmp | Out-Null
    try {
        $env:DRAFTLINK_CODEGEN_OUT = $tmp
        & cargo build -p draftlink-proto --features codegen
        if ($LASTEXITCODE -ne 0) { throw "cargo 生成失败（exit $LASTEXITCODE）" }

        if (-not (Test-Path $genDir)) {
            Write-Host "[x] 仓内生成物目录不存在：$genDir（生成物必须入仓）" -ForegroundColor Red
            exit 1
        }
        $diff = Compare-Object (Get-ChildItem $genDir -Recurse -File | ForEach-Object { $_.Name }) `
                               (Get-ChildItem $tmp -Recurse -File | ForEach-Object { $_.Name })
        if ($diff) {
            Write-Host "[x] 生成物与定义不一致（这通常意味着有人手改了生成物，或忘了重新生成）" -ForegroundColor Red
            $diff | Format-Table | Out-String | Write-Host
            exit 1
        }
        Write-Host "[ok] 生成物与定义一致" -ForegroundColor Green
    }
    finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
    exit 0
}

if ($PSCmdlet.ShouldProcess($genDir, '生成 proto 生成物')) {
    New-Item -ItemType Directory -Force -Path $genDir | Out-Null
    & cargo build -p draftlink-proto --features codegen
    if ($LASTEXITCODE -ne 0) { throw "cargo 生成失败（exit $LASTEXITCODE）" }
    Write-Host "[ok] 生成完成：$genDir" -ForegroundColor Green
    Write-Host "[!] 别忘了：把 crates/proto/src/lib.rs 的 GENERATED 改成 true，并打开 v1 模块。" -ForegroundColor Yellow
    Write-Host "[!] 再跑：node scripts/check-codegen-consistency.mjs" -ForegroundColor Yellow
}
