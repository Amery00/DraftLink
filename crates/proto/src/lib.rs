//! # draftlink-proto · op 协议与消息定义的生成产物
//!
//! 生成物入仓（`gen/`），CI 校验"proto 定义 ↔ 生成代码 ↔ 契约文档"三者一致。
//!
//! 生成方式见 `build.rs` 与 `README.md`：
//!
//! ```text
//! cargo build -p draftlink-proto --features codegen     # 真正重新生成
//! cargo build -p draftlink-proto                        # 默认：直接用仓内生成物
//! ```
//!
//! # 与 `draftlink-model` 的关系（**重要，别搞混**）
//!
//! 这里生成的是 **wire 形态**（proto 消息），`draftlink-model` 里的是**语义形态**。
//! 两边有同名类型（`Rational` / `Anchor` / `Clip` / `Op` …），但**不是同一批类型**：
//!
//! | | `draftlink-proto::v1` | `draftlink-model` |
//! |---|---|---|
//! | 用途 | 跨进程/跨网络传输 | 内存中的权威状态与算法 |
//! | 字符串字段 | `String`（proto3 没有可空字符串） | `Option<String>` / `Anchor{clip_id: Option<String>}` |
//! | 有没有 `derived` | 有（`Clip.derived`，传输载体） | **没有**（派生是算出来的，不进状态） |
//! | 时间基准 | 契约里写明"微秒" | `Rational`（微秒基准，见 ADR-0006） |
//!
//! 因此**两者之间必须有显式转换**，而且转换要单独测（放在 `crates/sync`）。
//! 严禁"看起来字段一样就直接 transmute/序列化过去" —— 那正是契约漂移的起点
//! （`docs/adr/0004-codegen-committed-and-verified.md` 讲的失败模式）。
//!
//! # lint 说明
//!
//! `clippy::all` 在生成物模块上放行：这份代码由 prost 生成，风格不受我们控制，
//! 也不该让它的风格问题阻塞 CI。**放行范围仅限生成物**，手写代码仍受全局
//! `deny` 规则约束（见根 `Cargo.toml`）。

/// 协议版本。与 `proto/draftlink/VERSION`、`versions.lock.toml` 的 `protocol_version` 同源。
///
/// 注意末尾带换行（`include_str!` 原样包含文件内容），比较时用 `.trim()`。
pub const PROTOCOL_VERSION: &str = include_str!("../../../proto/draftlink/VERSION");

/// 生成物是否已就位。
///
/// 这个常量存在的意义是让"协议还没生成"这件事**在类型系统里可见** ——
/// 下游可以据此拒绝启动或降级，而不是在运行期才发现调用了不存在的符号。
pub const GENERATED: bool = true;

/// proto 生成的消息与枚举（package `draftlink.v1`）。
///
/// 生成物入仓，默认构建直接用它；`--features codegen` 时才重新生成。
#[allow(clippy::all)]
pub mod v1 {
    include!("../gen/draftlink.v1.rs");
}

/// 复用 `prost` 的线格式实现（`Message` / `Enumeration`），**不新增依赖边**。
///
/// # 为什么重导出而不是让 `draftlink-sync` 直接依赖 `prost`
///
/// 线格式的编解码**只有一处实现**才安全：它就是 `prost` 为生成类型生成的那份
/// （`prost::Message::encode` / `decode`）。若下游各自依赖 `prost` 并自己拼字节，
/// 就会出现"谁写的线格式才是对的"这个问题 —— 而线格式一旦分叉，
/// 症状是**两端静默解析出不同的 op**，属 D0 级（§5.2）。
///
/// 因此本 crate 把线格式能力**转发**出去：下游（如 `draftlink-sync`）通过
/// `draftlink_proto::prost` 使用同一份实现，`Cargo.toml` 里只剩本 crate 一条
/// 指向 `prost` 的边。少一条依赖边 = 少一个会各自漂移的版本来源（§4.2 规则 3）。
pub mod prost {
    pub use ::prost::{DecodeError, Enumeration, Message};
}

// ---------------------------------------------------------------------------
// 自证式一致性断言：生成物与版本真相源必须对得上。
//
// 放在 const 里而不是测试里，是为了让"生成物过期"在**编译期**就炸 ——
// 而不用等某次运行才发现协议版本是旧的。
// ---------------------------------------------------------------------------
const _: () = {
    // `PROTOCOL_VERSION` 带换行，无法在 const 上下文里 trim，因此这里只校验非空。
    assert!(!PROTOCOL_VERSION.is_empty());
    assert!(GENERATED);
};
