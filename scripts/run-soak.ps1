# ============================================================================
# DraftLink · 三人多进程浸泡（VS-03 / IT7 的"由人点一下就真跑起来"）
# ============================================================================
# 为什么需要这个脚本（而不是让人照着 README 手敲四条命令）
# ---------------------------------------------------------------------------
# B1 的阶段判据是「三人 1 小时零阻塞零丢失」。在 SimClient 接上真实服务端（G-69）之前，
# "三个客户端各自是一个 OS 进程"这一形态**没有任何执行者**；接上之后它有了，但**没有一处
# 把"起服务端 + 起三个客户端 + 比对三份指纹 + 判零阻塞"收成一条命令**。
# 手敲的后果是实测过的：我前两次手工跑，一次忘了重建二进制（于是"验收"测的是旧代码），
# 一次被中断而差点把"没跑完"当成"跑过了"。
#
# 因此这个脚本把判据**固化**成：起进程 → 等 → 比对 → 给结论（并带非零退出码），
# 而且它自己**先构建**（避免那个"忘了重建"的坑）。
#
# 用法
# ---------------------------------------------------------------------------
#   powershell -ExecutionPolicy Bypass -File scripts/run-soak.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/run-soak.ps1 -Seconds 3600   # 一小时
#   powershell -ExecutionPolicy Bypass -File scripts/run-soak.ps1 -Seconds 60 -KeepData
#
# 判据（任一不满足即退出码非零）
#   · 每个客户端的 **产物判据**：`SIM_NET … pending=0`（这行只在成功路径上打印）+ stderr 为空
#   · 三个进程各自打印的**完整状态指纹逐字节相同**（收敛）
#   · 服务端审计流已落盘且行数 > 5（引导内容的条数）
#
# 为什么判据用"产物"而不是 OS 退出码：`Start-Process -PassThru` 拿到的进程对象，
# 在 `Wait-Process` 之后**可能已经读不到 `ExitCode`**（实测三个里两个读回 `$null`）——
# 把"读不到"当失败会制造假红、当成功会制造假绿。产物（摘要行 + stderr + 审计流）
# 才是这件事真正的证据（本文件第一版就因为这两件事各自误判过一次，见文末说明）。
#
# 本文件**带 UTF-8 BOM**：本机只有 Windows PowerShell 5.1，无 BOM 时中文会被按 ANSI
# 解码而破坏语法（编辑本文件后请确认 BOM 还在 —— 我在这一轮里就踩了两次）。
# ============================================================================

[CmdletBinding()]
param(
    [int]$Seconds = 60,
    [int]$ThrottleMs = 50,
    [int]$SettleSeconds = 10,
    [int]$Port = 47901,
    [string]$Room = "soak-r1",
    [string]$Dir = "",
    [switch]$KeepData
)

$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Dir)) { $Dir = Join-Path $repo ".soak" }

Write-Host "=== DraftLink 三人多进程浸泡 ===" -ForegroundColor Cyan
Write-Host "仓库：$repo"
Write-Host "时长：$Seconds 秒 · 节流：$ThrottleMs ms/轮 · 沉降：$SettleSeconds 秒 · 房间：$Room"

# --- 0. 先构建（这一步是判据的一部分：测的必须是**当前代码**）------------
Push-Location $repo
try {
    Write-Host "`n[0/5] 构建 draftlink-server 与 simclient …"
    # 原生命令的 stderr 在 PowerShell 5.1 里会被当成错误流：`$ErrorActionPreference = "Stop"` 下
    # 一次**成功**的 `cargo build`（它把进度写 stderr）就会把脚本打断。因此原生调用局部放宽，
    # 并**显式检查退出码** —— 这比"把输出管进 Select-Object 里看起来没报错"诚实得多。
    $nativePref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    cargo build -p draftlink-server --bin draftlink-server
    if ($LASTEXITCODE -ne 0) { throw "构建 draftlink-server 失败（exit $LASTEXITCODE）" }
    cargo build -p draftlink-simclient --bin simclient
    if ($LASTEXITCODE -ne 0) { throw "构建 simclient 失败（exit $LASTEXITCODE）" }
    $ErrorActionPreference = $nativePref
    $serverExe = Join-Path $repo "target\debug\draftlink-server.exe"
    $clientExe = Join-Path $repo "target\debug\simclient.exe"
    foreach ($exe in @($serverExe, $clientExe)) {
        if (-not (Test-Path $exe)) { throw "构建产物不存在：$exe" }
    }

    # --- 1. 起服务端（另起一个 OS 进程）----------------------------------
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    New-Item -ItemType Directory -Force -Path $Dir | Out-Null
    Write-Host "`n[1/5] 起服务端（127.0.0.1:$Port，数据目录 $Dir）…"
    $server = Start-Process -FilePath $serverExe `
        -ArgumentList "--dir", $Dir, "--bind", "127.0.0.1:$Port", "--heartbeat-seconds", "60" `
        -RedirectStandardOutput (Join-Path $Dir "server.log") `
        -RedirectStandardError (Join-Path $Dir "server.err") `
        -PassThru -WindowStyle Hidden
    $deadline = (Get-Date).AddSeconds(30)
    $listening = $false
    while ((Get-Date) -lt $deadline) {
        if (Test-Path (Join-Path $Dir "server.log")) {
            if (Select-String -Path (Join-Path $Dir "server.log") -Pattern "listening=" -Quiet) { $listening = $true; break }
        }
        Start-Sleep -Milliseconds 200
    }
    if (-not $listening) { Stop-Process -Id $server.Id -Force; throw "服务端 30 秒内没有自报 listening=" }
    (Select-String -Path (Join-Path $Dir "server.log") -Pattern "listening=").Line | ForEach-Object { Write-Host "      $_" }

    # --- 2. 起三个客户端（各是一个 OS 进程）------------------------------
    Write-Host "`n[2/5] 起三个客户端进程 …"
    $actors = @(@{ name = "alice"; seed = 1 }, @{ name = "bob"; seed = 2 }, @{ name = "carol"; seed = 3 })
    $clients = @()
    foreach ($a in $actors) {
        $argline = "--connect 127.0.0.1:$Port --room $Room --actor $($a.name) --scenario mixed --seed $($a.seed) " +
                   "--seconds $Seconds --throttle-ms $ThrottleMs --settle-seconds $SettleSeconds --quiet"
        $p = Start-Process -FilePath $clientExe -ArgumentList $argline `
            -RedirectStandardOutput (Join-Path $Dir "$($a.name).log") `
            -RedirectStandardError (Join-Path $Dir "$($a.name).err") `
            -PassThru -WindowStyle Hidden
        $clients += [pscustomobject]@{ actor = $a.name; proc = $p }
        Write-Host "      $($a.name) pid=$($p.Id)"
    }

    # --- 3. 等它们跑完（上限 = 时长 + 沉降 + 余量）------------------------
    $budget = [Math]::Max(60, $Seconds + $SettleSeconds + 60)
    Write-Host "`n[3/5] 等待（上限 $budget 秒）…"
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    foreach ($c in $clients) {
        $c.proc | Wait-Process -Timeout $budget -ErrorAction SilentlyContinue
        # **退出码在这一刻就读**：进程对象的句柄在某些情况下会被回收，事后再读会拿到 `$null`
        # （第一版就是这样，于是 bob/carol 被判成"未取到退出码"—— 又是一次"判据自己出错"）。
        $code = $null
        try { $c.proc.Refresh(); $code = $c.proc.ExitCode } catch { $code = $null }
        $c | Add-Member -NotePropertyName code -NotePropertyValue $code -Force
    }
    $sw.Stop()

    # --- 4. 收结果 -------------------------------------------------------
    Write-Host "`n[4/5] 收集结果（墙钟 $([Math]::Round($sw.Elapsed.TotalSeconds,1)) 秒）…"
    $failures = @()
    $fingerprints = @()
    foreach ($c in $clients) {
        $c.proc.Refresh()
        $log = Join-Path $Dir "$($c.actor).log"
        $text = if (Test-Path $log) { Get-Content $log -Raw } else { "" }
        $summary = ([regex]::Match($text, "SIM_NET .*")).Value
        if ([string]::IsNullOrWhiteSpace($summary)) {
            $failures += "$($c.actor)：没有 SIM_NET 摘要（进程退出码 $($c.proc.ExitCode)）"
        }
        if ($summary -notmatch "pending=0") { $failures += "$($c.actor)：pending 不为 0（零阻塞判据不成立）" }
        # 退出码在 [3/5] 那一步就读好了（见那里的说明）。**但判据不依赖它**：
        # `SIM_NET … pending=0` 这一行**只在成功路径上打印**（打印之后唯一的失败分支要求
        # pending>0），而 stderr 为空说明没有报错 —— 这两条**产物证据**比 OS 的退出码更直接；
        # 而在 PowerShell 里读退出码本来就不可靠（实测三个进程里有两个读回 `$null`：
        # `Wait-Process` 之后进程句柄可能已被回收）。把"读不到"当失败会制造假红，
        # 把"读不到"当成功会制造假绿 —— 因此改用**产物判据**，退出码只作参考打印。
        $exitCode = $c.code
        $errFile = Join-Path $Dir "$($c.actor).err"
        $errText = if (Test-Path $errFile) { Get-Content $errFile -Raw } else { "" }
        if (-not (($summary -match "pending=0") -and [string]::IsNullOrWhiteSpace($errText))) {
            $failures += "$($c.actor)：产物判据不成立（摘要里 pending 不为 0，或 stderr 非空）"
        }
        if ($null -ne $exitCode -and $exitCode -ne 0) {
            $failures += "$($c.actor)：退出码 $exitCode（非零；与产物判据矛盾，需查）"
        }
        Write-Host "        $($c.actor) 退出码=$(if ($null -eq $exitCode) { '（读不到，以产物判据为准）' } else { $exitCode })"
        if ($summary -match "have=(\d+)") {
            Write-Host "        $($c.actor) 已确认 op 集合大小 = $($Matches[1])"
        }
        $rules = ([regex]::Match($text, "SIM_NET_RULES .*")).Value
        Write-Host "      $($c.actor)：$(if ($summary) { $summary.Substring(0, [Math]::Min(120, $summary.Length)) + '…' } else { '(无摘要)' })"
        if ($rules) { Write-Host "        $rules" }
        $idx = $text.IndexOf("fingerprint=")
        if ($idx -ge 0) {
            $rest = $text.Substring($idx + 12)
            # **只取指纹本身**：它后面还跟着一行 `SIM_NET_RULES …`，而那一行里带 `actor=`
            # （每个进程不同）。第一版把整段都算进去，于是三份**本来相同**的指纹被算成三个
            # 不同的哈希 —— 脚本当场报"三端没有收敛"，而实际是**判据自己错了**。
            # 这一类"失败的是判据，不是被判断的东西"必须靠对账（把三份日志直接 diff）才能识破。
            $cut = $rest.IndexOf("SIM_NET_RULES")
            if ($cut -ge 0) { $rest = $rest.Substring(0, $cut) }
            $fingerprints += $rest.Trim()
        }
    }
    if ($fingerprints.Count -ne $clients.Count) {
        $failures += "有客户端没有打印完整指纹（拿到 $($fingerprints.Count) 份，期望 $($clients.Count) 份）"
    } else {
        $hashes = $fingerprints | ForEach-Object {
            $bytes = [System.Text.Encoding]::UTF8.GetBytes($_)
            ([System.BitConverter]::ToString(([System.Security.Cryptography.SHA256]::Create()).ComputeHash($bytes))).Replace("-", "").Substring(0, 16)
        }
        $unique = $hashes | Select-Object -Unique
        Write-Host "      指纹长度：$($fingerprints[0].Length) 字符 · SHA-256 前 16 位：$($unique -join ', ')"
        if ($unique.Count -ne 1) { $failures += "三份状态指纹**不相同**（三端没有收敛）" }
    }

    # 零丢失的必要条件：盘上的审计流不少于"各端已确认条数之和 / 端数"这一量级的下界。
    $ops = Get-ChildItem $Dir -Recurse -Filter ops.ndjson -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($ops) {
        $lines = (Get-Content $ops.FullName | Measure-Object -Line).Lines
        Write-Host "      服务端审计流：$lines 行 / $($ops.Length) 字节"
        if ($lines -le 5) { $failures += "审计流只有 $lines 行（引导内容就 5 条）—— 三端可能一条都没落进权威流" }
    } else {
        $failures += "找不到服务端的 ops.ndjson（权威流没有落盘）"
    }

    # 收尾：停服务端
    if (-not $server.HasExited) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
    $server.WaitForExit(5000) | Out-Null

    # --- 5. 结论 ---------------------------------------------------------
    Write-Host "`n[5/5] 结论"
    if ($failures.Count -eq 0) {
        Write-Host "  ✓ PASS：三个客户端进程的**产物判据**全部成立（SIM_NET 摘要 pending=0 且 stderr 为空）、三份完整指纹逐字节相同、审计流已落盘" -ForegroundColor Green
        exit 0
    }
    Write-Host "  ✗ FAIL：" -ForegroundColor Red
    foreach ($f in $failures) { Write-Host "    · $f" -ForegroundColor Red }
    exit 1
}
finally {
    Pop-Location
    if (-not $KeepData -and (Test-Path $Dir)) {
        Remove-Item -Recurse -Force $Dir -ErrorAction SilentlyContinue
    } elseif ($KeepData) {
        Write-Host "`n（-KeepData：日志与数据保留在 $Dir）"
    }
}
