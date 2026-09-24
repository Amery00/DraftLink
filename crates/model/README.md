# crates/model · 时间线内核

> 手册依据：§1.1「**纪律**：任何一端需要"再写一遍工程模型"的设计，一律否决。」
> 本 crate 是那个**唯一一份**工程模型 —— 客户端、服务端、SimClient、投影器全部复用它。

## 为什么它必须存在且只能有一份

协同剪辑的 bug 里最贵的一类，不是崩溃，而是**两端对"现在是什么"有不同理解**：
用户看到片段在第 7 位，协作者看到在第 5 位，两个人各自继续编辑，数据就错乱了。
只要"位置怎么算"这件事在代码里存在两份实现，这个 bug 就迟早会发生。

所以：派生引擎在这里，投影器不再算时间；约束修复在这里，UI 不再自己纠正。

## 模块地图

| 文件 | 内容 | 对应设计条目 |
|---|---|---|
| `src/time.rs` | `Rational`（有理数时间量）、`LogicalClock`（逻辑时钟全序）、`OpId`/`OpKey` | WS2-01、§6.1 零漂移 |
| `src/types.rs` | `Clip`/`Track`/`Anchor`/`Tombstone`/`DerivedSpan` 等公共类型（**唯一定义处**） | §1.1 数据模型 |
| `src/operations.rs` | op 协议的内核侧表示（与 `proto/draftlink/op.proto` 一一对应） | WS1-06 |
| `src/timeline.rs` | `Timeline`（状态）、`derive_*`（派生引擎）、`TimelineStore`（唯一 `apply` 入口） | WS1-01 |
| `src/apply.rs` | 每条 op 的应用规则、锚点保持、重叠推后、撤销栈、`History` | WS1-02/03/04/05 |

## 三条硬性质（违反其一，协同结论全部失效）

1. **幂等**：同一 `opId` 重复投递只生效一次（去重键 `(actor, seq)`）。
2. **收敛与到达顺序无关**：同一 op 集合，任意到达顺序 → 相同 `state_fingerprint()`。
3. **修复必须可见**：夹取、推后、锚点降级全部产出 `RepairNotice`，绝不静默。

这三条不是"设计目标"，是**可测的判据**，见 `tests/convergence.rs`（L1）与后续 L2 属性测试。

## 两个容易犯的设计错误（已经踩过，记在这）

- **不要用 `HashMap`**：迭代顺序不确定 → 状态指纹变成运气 → 收敛测试变成随机失败。
  状态一律 `BTreeMap`/`BTreeSet`。
- **不要把派生位置存成字段**：那会让两端"看起来不同、其实相同"。
  派生结果永远现算（`derive_track` / `derive_all`）。

## 时间量的纪律

时间一律 `Rational`（有理数微秒），**禁止浮点**。原因很实际：29.97fps 是 30000/1001，
一帧 = 1001/30000 秒。用 f64 累加几百个片段后，投影到剪映的时间码就会漂移若干毫秒，
成片对不上帧。`clippy::float_arithmetic` 在 workspace 层是 **deny**，这条纪律由编译器执行。

## 阶段 0 的能力边界（诚实登记）

| 能力 | 状态 | 关闭阶段 |
|---|---|---|
| 数据模型 / 派生引擎 / 锚点保持 / 重叠推后 / 属性 LWW | 已实现 | — |
| 幂等与到达顺序无关 | 已实现 + 测试 | — |
| 按人独立撤销 | **仅 `InsertClip` 可逆**（逆 = 进回收区删除）。移动/裁剪/删除/属性的逆需要 op 载荷带 before 值 —— 那是契约变更，要走变更单 | B1 |
| `TimelineStore` 序列化 | 已实现（`history` 字段 `#[serde(skip)]`） | — |
| proto 生成物对接 | 未接（`crates/proto` 阶段 0 只生成骨架，`proto/gen` 为空） | 阶段 0 收尾 |
| 本 crate 的编译验证 | **未验证**（本机无 Rust 工具链） | 首次 CI 运行 |

## 怎么验证

```bash
cargo test -p draftlink-model          # L1 单元 + 集成
cargo clippy -p draftlink-model --all-targets -- -D warnings
```

## 被谁使用（改公共 API 前先看这里）

- `crates/crdt`：逻辑时钟与顺序语义
- `crates/sync`：op 的收发与去重（**不做**派生与修复）
- `crates/jianying`：投影器（**必须调用 `derive_track`**，不许自己算时间）
- `apps/desktop` / `tools/simclient`：通过 `TimelineStore::apply` 唯一入口改状态
