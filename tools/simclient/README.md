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

## 阶段 0 的边界（**必须知道**，否则会得到假的安全感）

1. **本机器人不做网络**。`Transport` trait 已经有接口，但实现只有 `LocalMemoryTransport`：
   它做幂等登记（同一 `(actor, seq)` 重复投递只登记一次）与 `pull`，**不模拟**并发连接、
   乱序到达、重连、离线合并、服务端权威时钟。
   ⚠️ 这条的**理由**在 B1 变了：真实 TCP 端点、真实服务端进程（`draftlink-server`）、真实
   客户端路径（`ClientSession` + `TcpTransport`）都已具备 —— 缺的是**这台机器人还没接上去**
   （登记为 [`known-gaps.md`](../../docs/process/known-gaps.md) 的 **G-69**：两个参数即可，
   `--connect <addr>` + `--seconds <n>`）。接口保持不变，因此换实现时不必改业务逻辑。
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

## 未编译验证

本机（阶段 0 交付环境）**没有 Rust 工具链**，`cargo build/test/clippy` 未执行。
见 `docs/process/known-gaps.md` 与根 `Cargo.toml` 的同名说明。
