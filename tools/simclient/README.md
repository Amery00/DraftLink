# SimClient · 无头测试机器人（阶段 0）

> 手册 §1.1 `tools/simclient`：**复用 `crates/model` 与 `crates/sync`** 的无头客户端。
> 它的存在是为了满足手册 **§4.2 第 4 条**：「任何随机/时序测试失败，必须能输出可回放的事件日志，
> 否则视为测试基建缺陷」。

## 它做什么

- 用 `--seed` 生成**确定性**的操作序列（插入 / 移动 / 裁剪 / 删除 / 属性 / 撤销）。
- 每一步打印**派生状态摘要**（位置一律问内核 `Timeline::derive_track`，机器人不自己算时间）。
- 把每一步写成 **JSONL 事件日志**（`step` / `opId` / `op` / 结果摘要），可用 `--replay` 100% 回放校验。

## 用法

```powershell
# 跑一条确定性场景并落事件日志
cargo run -p draftlink-simclient -- --room room-a --actor alice --scenario mixed --seed 42 --steps 200 --log run.jsonl

# 回放并逐步校验派生摘要与状态指纹（不一致则退出码非 0）
cargo run -p draftlink-simclient -- --replay run.jsonl

# 只跑某一类操作（内部会先放 3 个预热片段，保证有事可做）
cargo run -p draftlink-simclient -- --scenario trim --seed 7 --steps 50 --log trim.jsonl
```

| 参数 | 说明 |
|---|---|
| `--room <id>` | 房间号（默认 `room-skeleton`） |
| `--actor <name>` | 操作者 id（逻辑时钟里的 actor，**不是**人类显示名） |
| `--scenario <name>` | `mixed` / `insert` / `move` / `trim` / `delete` / `property` / `undo` |
| `--seed <u64>` | 随机种子：同 seed → 同操作序列、同派生摘要、**同日志字节** |
| `--steps <n>` | 步数（默认 200） |
| `--log <path>` | 事件日志路径（JSONL；不指定则本次运行不留取证材料，启动时会提示） |
| `--replay <path>` | 回放模式：重建工程设置 → 重放 op → 逐步比对派生摘要与状态指纹 |
| `--quiet` | 只打印最终摘要 |

## 事件日志格式（`simclient-event-v1`）

第一行是 header（回放要靠它**精确重建**工程设置：帧率、分辨率、色彩空间、模型版本），
之后每行一步：

```json
{"record":"header","format_version":"simclient-event-v1","room":"room-a","actor":"alice","scenario":"mixed","seed":42,"steps":200,"model_version":"0.1.0","frame_rate":"30000/1001","resolution_width":1920,"resolution_height":1080,"color_space":"bt709","transport":"local_memory_stub"}
{"record":"step","step":1,"op_kind":"insert_clip","op_id":"4:alice:4","op":{"id":{"clock":{"lamport":4,"actor":"alice","seq":4}},"room_id":"room-a","deps":[],"model_version":"0.1.0","kind":{"InsertClip":{ }}},"status":"applied","transport_ack":"accepted","repairs":[],"derived":{"project_id":"proj-simclient","frame_rate":"30000/1001","tracks":[],"live_clips":4,"deleted_clips":0},"state_fingerprint":"T|1|..."}
```

> 上面 `op` / `derived` 为节省篇幅做了删节；真实日志是完整、可回放的。

## 接真实服务端（`--connect`，B1）

```bash
# 1) 起服务端（另一个进程）
cargo run -p draftlink-server -- --dir ./run/rooms --bind 127.0.0.1:7878
# 2) 三个客户端各自一个进程（这就是 VS-03 要的形态）
cargo run -p draftlink-simclient -- --connect 127.0.0.1:7878 --room r1 --actor alice \
      --scenario mixed --seed 1 --seconds 600 --throttle-ms 50 --settle-seconds 10 --quiet
# …bob / carol 同一条命令换 --actor 与 --seed
```

`--connect` 走的是**与桌面端同一条**客户端路径（`ClientSession` + `TcpTransport`），
因此它判得到桌面端会踩到的东西 —— 接上去的第一次运行就判出了 **B-51**
（服务端"终局拒绝"没有回传通道 ⇒ 意图永久挂起），见
[`CHG-2026-003`](../../docs/contracts/CHG-2026-003-refused-ops-must-be-reported.md)。

**用法要点**：

- `--seconds` 与 `--steps` 同时给时**先到者为准**；只给 `--seconds` 时**不限步数**
  （默认 200 步会让"1 小时浸泡"在第 200 步就结束，而那种"看起来跑了很久"最贵）；
- `--settle-seconds`：停止编辑之后**继续推拉**的窗口。并发浸泡靠它收敛到同一指纹；
  它同时是"未确认意图的最后一次重试机会"（服务端的暂缓 op 可能这时才等到依赖）；
- 摘要行是**一行、字段固定、可 grep** 的：`SIM_NET room=… actor=… rounds=… accepted=…
  pulled=… repairs=… rejected=… pending=… elapsed_ms=… fingerprint=…`。
  **`pending` 不为零 ⇒ 退出码非零**（零阻塞是 B1 的硬判据）；
  `rejected>0` **不是失败**：生成器有 1/4 概率把属性写向工程本身（工程级设置属契约级，
  内核判终局拒绝），而它已经被**当场结清并留下可见原因**；
- 三个进程的**最终指纹必须相同**（拿 `SIM_NET` 行的 `fingerprint=` 直接比）。
- **沉降期会在"连续 25 轮一条都没拉到且 pending=0"时提前结束**：三端要比的是
  "大家都静下来之后"的状态 —— 各自按自己的时钟停下并打印，本来就会得到不同指纹
  （那不是不收敛，是**比指纹的时刻不对**）。

## 三人多进程浸泡（一条命令）

```powershell
# 默认 60 秒；一小时：-Seconds 3600
powershell -ExecutionPolicy Bypass -File scripts/run-soak.ps1 -Seconds 60
```

它自己**先构建**（避免"验收测的是旧二进制"这个坑）、起**一个服务端进程 + 三个客户端进程**、
等它们跑完、给结论并带非零退出码：产物判据（`SIM_NET … pending=0` + stderr 为空）、
**三份完整状态指纹逐字节相同**、审计流已落盘（`-KeepData` 保留日志与数据以便对账）。

**为什么要有这个脚本**（而不是让人照着手敲四条命令）：手敲的两次实测各踩了一个坑 ——
一次忘了重建二进制（"验收"测的是旧代码），一次被中断而差点把"没跑完"当成"跑过了"。
脚本把判据固化成一条命令。**它的判据自身也验过会红**：写脚本时它误报过两次 ——
一次把下一行 `SIM_NET_RULES` 也算进指纹（那一行带 `actor=`，于是三份**本相同**的指纹
被算成三个哈希），一次把读不到的退出码当成失败。两次都是**判据自己错了**，
靠把三份日志直接 diff 才识破。

## 阶段 0 的边界（**必须知道**，否则会得到假的安全感）

1. **默认仍然是本地内存模式**（`LocalMemoryTransport`）：它做幂等登记（同一 `(actor, seq)`
   重复投递只登记一次）与 `pull`，**不模拟**并发连接、乱序到达、重连、离线合并、服务端权威时钟。
   ⚠️ 这条的**理由**在 B1 变了两次：先是真实 TCP 端点/真实服务端进程/真实客户端路径都已具备，
   而"这台机器人还没接上去"（G-69）；**现在它已经接上去了**（`--connect`，见上一节）——
   本地模式保留是因为"跑一次机器人"不该**必须**先有个服务端。
2. **单客户端**。VS-03 要求的「3 客户端 8 小时长跑」是 B1 之后的事；
   本工具当前只验证「序列可复现 + 日志可回放 + 修复可见」。
3. **随机数自研**（SplitMix64）。workspace 依赖表里没有 `rand`，且"不新增第三方依赖"是硬纪律；
   自研还顺带保证了跨平台、跨 Rust 版本的序列稳定性 —— 这对"同 seed 复现"是必需条件。
4. **复用 `draftlink-model`**，不重写工程模型、不重写派生引擎（手册 §1.1 纪律）。

## 与其他工作包的关系

| 设计条目 | 关系 |
|---|---|
| VS-02 | 并发时序库的**回放能力**：本工具的日志格式就是回放格式的雏形 |
| VS-03 | 长跑测试的**客户端**：B1 接真传输后由本工具充当 3 个客户端 |
| VS-06 | 会话取证包的操作流部分：事件日志可直接进取证包 |
| WS2-02 | 真传输（Push/Pull/重连/去重）在 B1 落地，本工具是它的第一个消费者 |

## 编译与验证状态

**已编译并纳入门禁**（阶段 0 的"本机无 Rust 工具链"早已不成立）：`cargo test -p draftlink-simclient`
在四道门禁里跑，且它的网络模式（`--connect`）真的连过真实服务端（首次运行时判出了 B-51）。
缺口登记见 `docs/process/known-gaps.md`。
