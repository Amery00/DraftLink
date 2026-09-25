# 取证包规范（手册 §5.3 + §6.1）

> 取证包是**现场问题的标准处理方式**，也是唯一能让"用户环境里的问题"在开发机上复现的载体。
> 一句话纪律：**无法复现，视为取证能力缺陷（VS-06 的缺陷），而不是"偶发问题"。**
> 相关：[`triage.md`](triage.md) D0 应急流 · [`release-checklist.md`](release-checklist.md) 发布清单 ·
> [缺陷模板](../../.github/ISSUE_TEMPLATE/bug-report.md) · [D0 事故模板](../../.github/ISSUE_TEMPLATE/d0-incident.md)

---

## 1. 四条硬纪律

| # | 纪律 | 说明 |
|---|---|---|
| 1 | **版本号必须齐全** | 产品 / 协议 / 模型 / 剪映 **四个**版本号，缺一个即视为无效取证包。它们回答了手册附则的问题："某条成片是从哪个结构版本、哪个精修版本、哪个剪映版本产生的？" |
| 2 | **必须可回放** | 必须含事件日志（op 序列 + 逻辑时钟），能在本地按序重放。只给截图/录屏的取证包无法定位，只能记录现象 |
| 3 | **无法复现 = 取证能力缺陷** | 不是"偶发问题"。必须同时开一张 VS-06 基建缺陷单，改进取证包内容或导出逻辑 |
| 4 | **脱敏但完整** | 用户素材与时间线内容是敏感数据：走私有制品库/内网路径，**不上传公网**，不贴含内容的公网链接。但不得为了脱敏删掉定位所需字段（版本号、时钟、op 序列一个都不能少） |

---

## 2. 格式与结构

### 2.1 容器格式

- **容器**：单个 `.zip`（跨三端、Windows/macOS 都能解）
- **命名**：`evidence-<期望级别 D0|D1|D2|D3>-<产品版本>-<YYYYMMDD-HHMM>-<报告人代号>.zip`
  例：`evidence-D0-0.1.0-20260115-1430-zhang.zip`
- **存放**：私有制品库 / 内网共享路径；
  私有化客户环境导出后由支持人员上传，**不经过公网**。
- **大小上限**：单包 < 2 GB。超限时按 §2.3 分级裁剪（先裁素材，**不裁日志与版本号**）。
- **完整性**：包内必须有 `manifest.json` + `SHA256SUMS`，接收方先校验哈希再解压使用。

### 2.2 目录结构

```
evidence-D0-0.1.0-20260115-1430-zhang.zip
├── manifest.json              # 必需：四版本号 + 环境 + 包内容清单 + 哈希
├── SHA256SUMS                 # 必需：包内每个文件的 sha256
├── versions/
│   └── versions.json          # 必需：四版本号 + 工具链版本（便于对齐构建）
├── events/
│   ├── ops.ndjson             # 必需：op 事件日志，一行一条，按确定性顺序
│   ├── clock.json             # 必需：逻辑时钟快照（lamport / actor / seq 全序基线）
│   └── replay.md              # 必需：如何回放（起始状态、命令、期望结果）
├── project/
│   └── project.snapshot.json  # 必需：涉事工程快照（或最小复现工程）
├── convergence/
│   └── convergence-report.json# 涉及协同：必需；单机：写 "not_applicable"
├── projection/
│   └── projection-record.json # 涉及投影/导出：必需；否则 "not_applicable"
├── logs/
│   ├── server.log             # 涉及服务端：必需
│   ├── client-*.log           # 各端日志（脱敏后）
│   └── crash/                 # 崩溃转储与符号引用（若发生崩溃）
└── media/
    └── assets.sha256          # 必需：素材哈希清单（内容寻址）
                               # 素材本体可选（见 §2.3 裁剪规则）
```

### 2.3 裁剪规则（超限时的取舍顺序）

**先裁素材，最后才裁日志** —— 素材可以靠哈希重新取得，日志无法重建。

| 顺序 | 可裁内容 | 条件 |
|---|---|---|
| 1 | 素材本体（`media/` 下的大文件） | 保留 `assets.sha256` 哈希清单即可（内容寻址，可按哈希重取） |
| 2 | 非涉事工程的快照 | 只保留涉事工程与最小复现工程 |
| 3 | 非涉事时间段的日志 | 保留涉事时间窗前后各 10 分钟 |
| ❌ 永不裁剪 | `versions/`、`manifest.json`、`events/ops.ndjson`、`events/clock.json` | 裁掉这些 = 取证包作废 |

---

## 3. 四个版本号（必填，缺一无效）

| 版本 | 含义 | 从哪读 | 不填的后果 |
|---|---|---|---|
| **产品版本** | 客户端/服务端发布版本 | 客户端"关于"面板 / 服务端健康接口 | 不知道用户装的是哪一版，无法定位 |
| **协议版本** | op 协议版本 | 与 `proto/draftlink/VERSION` 对应 | 无法判断新旧端互操作行为 |
| **模型版本** | 工程数据结构版本 | 工程文件头 / 客户端信息面板 | 无法判断存量工程能否被正确打开 |
| **剪映版本** | 剪映精确版本号 | 剪映"关于"（如 `6.0.1.12234`，要完整四段） | 投影问题无法归因到版本矩阵 |

补充（建议但非强制）：OS 与设备型号、部署形态（自用/试点/灰度/私有化）、工具链版本（rust/node/protoc/ffmpeg）。

### 3.1 `versions/versions.json` 示例

```json
{
  "product_version": "0.1.0",
  "protocol_version": "0.1.0",
  "model_version": "0.1.0",
  "jianying_version": "6.0.1.12234",
  "projection_version": "0.0.0",
  "os": "Windows 11 23H2 (26100.2314)",
  "deployment": "pilot",
  "toolchain": { "rust": "1.98.1", "node": "24.14.0", "protoc": "29.6", "ffmpeg": "7.1" }
}
```

> `protocol_version` / `model_version` / `projection_version` 的真值在
> [`versions.lock.toml`](../../versions.lock.toml)；取证包里记的是**事发当时**的值，
> 与当前 lock 不一致是正常现象（正是靠这个差异回溯）。

### 3.2 `manifest.json` 必需字段

```json
{
  "package_id": "evidence-D0-0.1.0-20260115-1430-zhang",
  "created_at_unix_ms": 1768458600000,
  "reporter": "zhang",
  "severity_guess": "D0",
  "incident_id": "INC-2026-001",
  "room_id": "room-demo-001",
  "actors": ["zhang", "li"],
  "client_count": 2,
  "summary": "并发移动同一片段后，A 端看到片段回到原位，B 端看到片段已移动",
  "silent": true,
  "versions_file": "versions/versions.json",
  "ops_file": "events/ops.ndjson",
  "files": ["manifest.json", "SHA256SUMS", "..."],
  "replay_expectation": "在本机按 ops.ndjson 回放，应复现 A/B 两端 DerivedSpan 不一致"
}
```

- `silent`（是否静默发生）是 D0 分级的关键字段：**静默 = 用户无法察觉 = 更严重**。
- `incident_id` 若尚未开单，先填 `null` 并在 30 分钟内补齐（见 [`triage.md`](triage.md) 第 3 步）。

---

## 4. 事件日志格式（`events/ops.ndjson`）

**一行一条 JSON，禁止换行折行；按确定性顺序排列。** 这是回放的唯一依据。

```json
{"seq":1,"actor":"zhang","lamport":1,"op_id":{"clock":{"lamport":1,"actor":"zhang","seq":1}},"kind":"MoveClipOp","payload":{...},"received_at_unix_ms":1768458000000,"source":"local"}
```

必需字段：

| 字段 | 说明 |
|---|---|
| `op_id.clock.{lamport,actor,seq}` | 决胜全序的三元组（`lamport → actor → seq`），缺一不可 |
| `actor` | 操作者 id（设备级，**不是**人类显示名） |
| `kind` | op 类型，对应 `proto/draftlink/op.proto` 的 `oneof kind` 分支名 |
| `payload` | op 内容（与 proto 字段一致；时间量用有理数 `{num, den}`，**不得用浮点**） |
| `received_at_unix_ms` | 该端**收到**的时间（用于判断乱序到达，不参与顺序判定） |
| `source` | `local` / `remote`（区分本地产出与远端到达） |

回放纪律：

- 回放必须以 `project/project.snapshot.json` 为**起始状态**，不能从空工程开始；
- 回放必须**同时**给出两种到达顺序（原序 + 一组变异序），因为收敛性缺陷往往只在某个顺序出现
  （对应 L2 属性测试与 L3 时序回放）；
- `events/replay.md` 必须写清：起始状态、回放命令、期望结果、以及**实际观察到的结果**。

---

## 5. 从取证包到时序用例（手册 §5.3）

```
一键导出取证包 → 支持人员本地回放（应 100% 复现） → 定位 → 转成时序用例 → 入回归
```

| 步 | 动作 | 出口条件 |
|---|---|---|
| 1 | 导出取证包 | 四版本号齐全 + 可回放日志 |
| 2 | 本地回放 | 结论为"100% 复现 / 部分复现 / 未复现"；**未复现 → 开 VS-06 缺陷单** |
| 3 | 定位 | 指到具体代码路径 / 契约条款 / 映射规则 |
| 4 | **转成时序用例** | 落地到 `tests/timeline-scenarios/scenarios/`，在修复前**确实失败**（附证据） |
| 5 | 入回归 | 用例进入 PR 门禁的 `test-l3`，长期稳定运行（不允许 flaky） |

**这一步是取证包存在的意义**：只修代码不补用例，同一个缺陷会以另一个面貌回来（手册 §5.1）。

---

## 6. 一键导出的产品要求（客户端侧要实现的能力）

| 要求 | 说明 |
|---|---|
| 一键导出 | 用户/支持人员一个动作即可产出符合本规范的 zip，不需要手工翻日志目录 |
| 默认脱敏 | 导出时默认不含素材本体（保留哈希），敏感字段按规则遮蔽 |
| 版本号自动带入 | 四个版本号由客户端自动采集，**不允许用户手填**（手填必有错漏） |
| 默认包含可回放日志 | op 序列与逻辑时钟随包导出，且导出本身不得改变本地状态 |
| 大小提示 | 超 2 GB 时提示按裁剪规则缩小，而不是直接失败 |
| 校验 | 导出后自动生成 `SHA256SUMS` 并做一次自校验 |

> **阶段 0 已实现**（`apps/desktop/src-tauri/src/evidence_bundle/`）：目录树、zip 容器（STORE）、
> `manifest.json`、`SHA256SUMS`、到达溯源（`source` / `received_at_unix_ms`）全部落地，
> 规范验收测试见 `evidence_bundle/tests.rs`（自作 zip 解回来逐条校验哈希，扮演接收方）。
>
> **仍不完整的四项**（登记在 [`known-gaps.md`](known-gaps.md) 的 G-44b / G-44c，均非裁剪所致）：
> ① `media/assets.sha256` 为**空清单**（模型里还没有素材内容哈希）；
> ② `jianying_version` 恒为 `null`（投影环境未探测 —— 而 §3 把它列为"缺一无效"的四版本号之一，
> 因此**涉及投影归因的包目前不完整**）；③ `logs/` 只有 `README.txt`（两端都还没落结构化日志）；
> ④ 溯源只活在内存里，崩溃重启后退化为 `source: "unknown"`（计数在 manifest 里可见）。
