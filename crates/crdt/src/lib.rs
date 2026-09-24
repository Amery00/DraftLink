// 未编译验证：本机无 Rust 工具链（见 docs/process/known-gaps.md）
//! DraftLink 协同支撑层（`draftlink-crdt`）。
//!
//! # 类型归属（手册 §1.1：任何一端需要"再写一遍工程模型"的设计，一律否决）
//!
//! 工程模型的**唯一定义处**是 `draftlink_model`（`types.rs` / `time.rs` /
//! `operations.rs` / `timeline.rs`）。本 crate **不再定义任何**与 model 重名的类型，
//! 只做两件事：
//!
//! 1. **re-export** 内核类型，让上层（`draftlink-sync` / `draftlink-server` / 投影器）
//!    只需要依赖一个入口；
//! 2. 提供 model **没有**的真正增量件：
//!    - [`clock::VersionVector`]：proto `repeated LogicalClock have` 的本地表示
//!      （断线重连「只补发缺失部分」与回收窗口判定都要它）；
//!    - [`clock`] 里的时钟纯函数（`tick_local` / `join` / `observe` / `compare_clock`）；
//!    - [`diagnostic`] 的诊断流（§1.2 修复可见化的统一载体）；
//!    - [`error`] 的显式 `NotImplemented` 错误口径。
//!
//! # 本轮返工说明（诚实记录）
//!
//! 本 crate 最初在「`crates/model` 尚未落盘」的前提下写成，因此**镜像**了一套
//! `Clip` / `Track` / `Anchor` / `Rational` / `LogicalClock` / `Op` / `OpKind` 等本地类型，
//! 并实现了自己的 `CrdtState`（LWW 写入集、锚点分组定序、回收区墓碑）。
//! 这在 model 落盘后变成**两个真相源**，违反 §1.1，必须消除。
//!
//! ## 已删除的重复实现（不是改名，是删除）
//!
//! 下列内容曾被写入本 crate，现已**整体删除**（连同 9 个未编译的 `*.rs.parked` 素材，
//! 共约 149 KB）：`document` / `time` / `op` / `lww` / `order` / `recycle` / `state` /
//! `traits` 模块与一份自写的 `tests/convergence.rs`。
//!
//! **为什么整份删掉而不是改名保留**：它们**从未被编译过**，且与 model 的语义有多处
//! 不一致（`Anchor` 字段形状、`DeletePolicy` 缺 `Ord`、LWW 依赖 `V: Ord` 而
//! `serde_json::Value` 不满足、独立墓碑集合 vs `Tombstone` 在 `Clip` 内）。
//! 留着它们只会让后来的人以为"这是待接线的实现"，而实际上接不上。
//! 其中**值得保留的设计判断**已改用文字记在
//! `tests/timeline-scenarios/SEMANTIC-ALIGNMENT.md` 的「crdt 裁决记录」一节 ——
//! 留下判断比留下未编译的代码更有价值。
//!
//! 结论：**op 的应用、收敛指纹、锚点保持、重叠推后、撤销栈全部由 `TimelineStore` 承担**，
//! 本 crate 不再持有任何状态。
//!
//! # crate 的存在理由（已裁决，见 SEMANTIC-ALIGNMENT.md）
//!
//! 「顺序 CRDT / 回收窗口 / LWW 写入集」**归 `draftlink_model`**（它们是模型语义，
//! 而 `TimelineStore` 已经是唯一的状态真相源）。因此本 crate 的定位收窄为
//! **"传输层需要的时钟工具"**：版本向量、时钟纯函数、诊断流。
//!
//! 若这些内容最终被证实只服务于 `draftlink-sync`，正确做法是**把本 crate 并入
//! `draftlink-sync`**，而不是为几个纯函数维护一个独立 manifest（需同步改根
//! `Cargo.toml`，属架构变更，须走 ADR）。在裁决落地前，保留独立 crate 是更保守的选择。

pub mod clock;
pub mod diagnostic;
pub mod error;

// ---------------------------------------------------------------------------
// 内核类型 re-export：唯一定义处在 draftlink_model
// ---------------------------------------------------------------------------
pub use draftlink_model::{
    clock_total_order, Anchor, Clip, DeletePolicy, DerivedSpan, Intent, IntentState, LogicalClock,
    Op, OpId, OpKey, Operation, Project, PropertyOverride, PropertyValue, Rational, RepairNotice,
    Timeline, TimelineStore, Tombstone, Track, TrackKind,
};

pub use clock::{compare_clock, join, observe, tick_local, LocalClock, VersionVector};
pub use diagnostic::Diagnostic;
pub use error::{CrdtError, CrdtResult};
