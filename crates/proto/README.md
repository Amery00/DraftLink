# crates/proto · 契约生成物

## 这个 crate 的职责

`proto/draftlink/*.proto` 是 **model 契约与 op 协议的唯一真相源**（手册 §3）。
本 crate 存放由它生成的 Rust 代码，并把生成物**入仓**（§1.2）。

## 为什么生成物要入仓

两个原因，都很实际：

1. **防止手改生成物**：如果生成物不入仓，CI 每次都重新生成，"有人手改生成物"这件事
   就永远不会被发现 —— 而手改生成物会让协议在没有变更单的情况下悄悄漂移。
   入仓之后，CI 可以校验"proto 定义 ↔ 生成代码 ↔ 契约文档"三者一致（§4.2 第 3 条）。
2. **三端构建一致**：客户端、服务端、SimClient 必须由同一份定义生成，
   否则会出现"服务端认的字段客户端不认"这类只能在联调时暴露的问题。

## 怎么生成

```powershell
# 需要本机已装 protoc（版本见 versions.lock.toml 的 codegen.protoc）
pwsh scripts/gen-proto.ps1

# 或直接走 cargo（会调用 build.rs 的 codegen 分支）
cargo build -p draftlink-proto --features codegen
```

生成后：

1. 把 `src/lib.rs` 里 `GENERATED` 改成 `true`，并打开 `pub mod v1 { include!(...) }`；
2. 生成 TS 类型到 `packages/ui/src/model/`（阶段 0 手写，尚无 `generated/` 子目录；正式方案见手册 §1.2）；
3. 跑 `node scripts/check-codegen-consistency.mjs` 确认三者一致；
4. 若本次改动触碰了字段/op 类型/投影映射规则 → **必须先有 `docs/contracts/CHG-*.md` 变更单**（§3）。

## 阶段 0 状态（诚实登记）

- `gen/` 为空，`GENERATED = false`。
- **下游 crate 不要依赖本 crate**：会因缺模块编译失败。
  `crates/model` 因此自己定义了同名同语义的类型，并在 proto 生成物落地后改为从本 crate 转换。
- 本机无 protoc，未做过生成验证。详见 `docs/process/known-gaps.md`。

## 版本纪律

| 版本 | 位置 | 不兼容时的后果 |
|---|---|---|
| 协议版本 protocol | `proto/draftlink/VERSION` + `versions.lock.toml` | 新旧客户端互操作 |
| 模型版本 model | `versions.lock.toml` | 存量工程能否打开 |
| 投影版本 projection | `versions.lock.toml` | 投影产物是否可复现 |

这三个版本号**必须分开管理**（§6.1），改动任一都走契约变更流。
