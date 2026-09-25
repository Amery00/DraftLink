# proto 生成物的**唯一权威位置**

本目录（`proto/gen/`）是**空的占位目录**，它的存在只是为了让手册 §1.1 的目录表
一目了然（"生成物入仓"这件事有一个看得见的落点）。

**真正的生成物写在 `crates/proto/gen/`** —— 见 `crates/proto/build.rs` 的 `out_dir`
与 `scripts/gen-proto.ps1`。原因：生成物是 Rust 代码，必须与 `crates/proto/src/lib.rs`
的 `include!` 路径在一起，否则每次改路径都要同时改三处。

## 三个引用点必须保持一致

| 位置 | 值 |
|---|---|
| `crates/proto/build.rs` | `out_dir = <manifest_dir>/gen` → `crates/proto/gen` |
| `scripts/gen-proto.ps1` | `$genDir = <repo>/crates/proto/gen` |
| `scripts/check-codegen-consistency.mjs` | 校验 `crates/proto/gen`（并兼容 `proto/gen`） |

口径分歧的代价很实际：脚本写到 A 处、CI 校验 B 处，会得出"生成物从未生成"的假结论，
而人已经在本地生成了。这条已登记在 `docs/process/known-gaps.md`，本文件即为收敛结论。

## 为什么这里不放生成物

`proto/gen/` 与 `crates/proto/gen/` 同时存一份，会立刻产生"哪一份是权威"的问题 ——
而"两个真相源"正是本项目在架构层反复禁止的模式（见 `docs/adr/0004-codegen-committed-and-verified.md`）。
所以这里只留这份说明，不放任何生成物。
