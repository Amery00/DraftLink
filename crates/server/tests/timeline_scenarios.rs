//! L3 · 时间线时序回放门禁（用例数据在 `tests/timeline-scenarios/`）。
//!
//! 本文件是那批 JSON 用例的入口：它只负责"跑起来 + 把结果说清楚"，
//! 解析/回放/判定的实现都在 [`l3`] 模块里。
//!
//! # 门禁的三个层次（刻意分开，避免"看起来绿"）
//!
//! 1. **schema 层**（可当门禁）：8 组用例必须全部加载成功。加载器本身会校验
//!    schema_version、id 与文件名一致、actors 唯一、delivery 覆盖每个实例、
//!    reconnect 引用的是本人的 offline step 等等 —— 这些是**数据**的正确性。
//! 2. **回放层**：按 `delivery` 把 op 投给每个副本与服务端，收敛判据
//!    （`all_replicas_equal`）必须成立。这是**内核**的正确性。
//! 3. **判定层**：逐条断言。用到 `pending_intents` / `offline_ops_*` 的那几条
//!    依赖 `draftlink-sync` 的 `ClientSession`（缺口 **G-27**），当前**未实现**。
//!
//! 第 3 层的未实现部分**没有被静默跳过**：[`unsupported_assertions_are_listed_not_skipped`]
//! 把"哪些断言还不能当判据"变成一份可读清单。清单变短 = 缺口在关。
//!
//! 相关：`tests/timeline-scenarios/README.md`（schema）、
//! `tests/timeline-scenarios/SEMANTIC-ALIGNMENT.md`（内核与用例的语义对账）、
//! `docs/process/known-gaps.md`（G-13 / G-19 / G-27 / G-29）。

mod l3;

/// 仓库根目录（`crates/server/tests/../../`）。
pub const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

use draftlink_model::{OpStatus, TimelineStore};
use l3::{CaseError, PathValue, Replay};

/// 加载并回放一个用例。
fn run(rel_path: &str) -> Result<(l3::Case, Replay), CaseError> {
    let case = l3::load(rel_path)?;
    let replay = l3::replay(&case)?;
    Ok((case, replay))
}

// ---------------------------------------------------------------------------
// 第 1 层：schema 与数据正确性（可当门禁）
// ---------------------------------------------------------------------------

#[test]
fn scenario_driver_has_a_json_parser_that_refuses_floats() {
    // 解析器自身的门禁：时间量必须走 {num,den}，出现浮点即契约违规（ADR-0006）。
    assert!(l3::json::parse("{\"a\": 1}").is_ok());
    assert!(
        l3::json::parse("{\"a\": 1.5}").is_err(),
        "驱动必须拒绝浮点，否则时间量会以近似值流进模型"
    );
}

#[test]
fn all_scenarios_load_and_validate() {
    let files = l3::scenario_files();
    assert!(
        files.len() >= 20,
        "B1 的交付物是『20+ 时序用例』（手册 §8）。当前只有 {} 组：{files:?}\n\
         新增用例时不要往这个数字上凑数：每组必须守一条**可独立推导**的判据，\n\
         期望值由 `README.md` 的规范推导，而不是由内核输出反填（后者等于把测试变成镜子）。",
        files.len()
    );
    let mut titles = Vec::new();
    for path in &files {
        let case =
            l3::load(path).unwrap_or_else(|e| unreachable!("{path} 必须能被驱动加载与校验：{e}"));
        assert!(!case.actors.is_empty(), "{} 必须有 actor", case.id);
        assert!(!case.instances.is_empty(), "{} 必须有 step", case.id);
        // README §1.1 第 3 条：每个实例必须在每个副本的 delivery 里出现（加载器已强制校验）。
        for actor in &case.actors {
            let list = case.delivery.get(actor).cloned().unwrap_or_default();
            assert!(!list.is_empty(), "{} 的 delivery.{actor} 不能为空", case.id);
        }
        titles.push((case.id, case.title));
    }
    assert!(
        titles.iter().any(|(id, _)| id.as_str() == "S0-01"),
        "必须包含 S0-01：{titles:?}"
    );
}

#[test]
fn scenario_files_are_unique_and_sorted() {
    let files = l3::scenario_files();
    let unique: std::collections::BTreeSet<&String> = files.iter().collect();
    assert_eq!(unique.len(), files.len(), "用例文件名不得重复");
    let mut sorted = files.clone();
    sorted.sort();
    assert_eq!(files, sorted, "回放顺序必须确定（按文件名排序）");
}

// ---------------------------------------------------------------------------
// 第 2 层：回放与收敛
// ---------------------------------------------------------------------------

#[test]
fn every_scenario_converges_across_replicas_and_server() {
    let files = l3::scenario_files();
    assert!(!files.is_empty(), "没有发现用例文件，门禁形同虚设");
    let mut converged = 0usize;
    for path in &files {
        let (case, replay) = run(path).unwrap_or_else(|e| unreachable!("{path} 必须能回放：{e}"));
        assert!(
            replay.all_equal(),
            "{}（{}）回放后各副本必须逐字段收敛：\n{}",
            case.id,
            case.title,
            replay.fingerprint_diff()
        );
        converged += 1;
    }
    assert_eq!(converged, files.len());
}

#[test]
fn replay_is_deterministic_for_the_same_case() {
    // 同一份数据回放两次必须逐字节相同 —— 这是 L3 门禁可用的前提（§4.2 规则 4）。
    let files = l3::scenario_files();
    for path in &files {
        let (case_a, replay_a) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
        let (_, replay_b) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
        let names = replay_a.replica_names();
        assert_eq!(names, replay_b.replica_names());
        for name in names {
            let Some(a) = replay_a.stores.get(&name) else {
                unreachable!("副本 {name} 必须存在")
            };
            let Some(b) = replay_b.stores.get(&name) else {
                unreachable!("副本 {name} 必须存在")
            };
            assert_eq!(
                a.state_fingerprint(),
                b.state_fingerprint(),
                "{} 的副本 {name} 两次回放必须相同",
                case_a.id
            );
        }
    }
}

#[test]
fn replica_delivery_order_does_not_change_the_result() {
    // README §1.4：每个副本的到达顺序可以不同，但**终态**必须相同。
    // 这条把"乱序到达不影响结果"从数据集层面钉死：同一份 op 集合，按交付顺序
    // 与按 step 顺序分别投递，状态指纹必须一致。
    let files = l3::scenario_files();
    for path in &files {
        let (case, replay) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
        for actor in &case.actors {
            let Some(delivered) = replay.stores.get(actor) else {
                unreachable!("副本 {actor} 必须存在")
            };
            // 按 step 展开顺序重投一遍（服务端点口径），先装上与副本相同的起始时间线。
            let mut sequential = TimelineStore::new(case.timeline.project.clone(), actor);
            for op in &case.initial_ops {
                let _ = sequential.apply(op);
            }
            for instance in &case.instances {
                let _ = sequential.apply(&instance.op);
            }
            let _ = sequential.drain_deferred();
            assert_eq!(
                sequential.state_fingerprint(),
                delivered.state_fingerprint(),
                "{}：副本 {actor} 的交付顺序改变后终态必须相同",
                case.id
            );
        }
    }
}

#[test]
fn duplicate_delivery_is_idempotent_in_every_scenario() {
    // 对每个副本：把交付序列再投一遍，状态与重复计数都必须不变。
    // 这条守的是 WS2-02 的幂等判据，且是用**真实用例数据**守的。
    let files = l3::scenario_files();
    let mut checked = 0usize;
    for path in &files {
        let (case, _) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
        for actor in &case.actors {
            let mut store = TimelineStore::new(case.timeline.project.clone(), actor);
            let mut first_pass = Vec::new();
            for instance in &case.instances {
                first_pass.push(store.apply(&instance.op).status);
            }
            let _ = store.drain_deferred();
            let fingerprint = store.state_fingerprint();

            let mut duplicates = 0usize;
            for instance in &case.instances {
                if store.apply(&instance.op).status == OpStatus::Duplicate {
                    duplicates += 1;
                }
            }
            assert_eq!(
                store.state_fingerprint(),
                fingerprint,
                "{}：副本 {actor} 重复投递不得改变状态",
                case.id
            );
            // 每个已生效的 op 重投一次必然被判幂等（除非它当初就被拒绝）。
            let applied = first_pass
                .iter()
                .filter(|s| **s == OpStatus::Applied)
                .count();
            assert_eq!(
                duplicates, applied,
                "{}：副本 {actor} 重投后应恰好有 {applied} 次被判幂等",
                case.id
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "至少要检查一个副本人次");
}

// ---------------------------------------------------------------------------
// 第 3 层：断言判定
// ---------------------------------------------------------------------------

#[test]
fn unsupported_assertions_are_listed_not_skipped() {
    // 这一条**故意会随着 G-27 关闭而缩短**。它是"哪些用例还不能当门禁判据"的
    // 唯一书面答案 —— 没有它，未实现的判定会以"测试恰好没跑到"的形式隐身。
    //
    // 清单是**精确断言**（不是"非空即可"）：多出一条会失败、少一条也会失败。
    // 前者意味着出现了新的未支持路径（要么补驱动，要么登记缺口），
    // 后者意味着 G-27 已落地 —— 那时应当删掉期望里的那一项，而不是让它悄悄变绿。
    let files = l3::scenario_files();
    let mut evaluated = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    for path in &files {
        let (case, replay) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
        let judge = l3::Judge { replay: &replay };

        // 先把该用例**全部**未支持的 path 收齐（而不是等判定走到第一条就停）：
        // `evaluate` 是"遇错即停"的（门禁要的是第一条失败），若直接用它，
        // 一个用例里有几条未支持断言就只会暴露第一条 —— 清单会随判定顺序变化，
        // 那样它就不可信了。这里把"未支持"与"不成立"明确分开。
        let mut case_unsupported = false;
        for expectation in &case.expectations {
            if let PathValue::Unsupported(gap) =
                judge.value(expectation.actor.as_deref(), &expectation.path)
            {
                // 去重：同一个 path 可能被多条断言引用（例如 alice 与 bob 各一条）。
                let entry = format!("{}:{}:{gap}", case.id, expectation.path);
                if !unsupported.contains(&entry) {
                    unsupported.push(entry);
                }
                case_unsupported = true;
            }
        }

        match l3::evaluate(&case, &replay) {
            Ok(()) => evaluated.push(case.id),
            Err(CaseError::Unsupported { .. }) if case_unsupported => {
                // 未支持的断言已登记，跳过其余判定。
            }
            Err(other) => {
                // 其它失败是**真实失败**，必须让门禁红，不能混进"未实现"里。
                // 附加的解析路径诊断只在用例真的用到 `resolved.*` 时有意义。
                let mut detail = String::new();
                if case
                    .expectations
                    .iter()
                    .any(|e| e.path.starts_with("resolved."))
                {
                    for replica in replay.replica_names() {
                        for clip in ["cNew", "cLate"] {
                            let target =
                                judge.value(Some(&replica), &format!("resolved.{clip}.target"));
                            let via = judge.value(Some(&replica), &format!("resolved.{clip}.via"));
                            detail.push_str(&format!(
                                "\n    {replica:>8} {clip:>6} target={target:?} via={via:?}"
                            ));
                        }
                    }
                }
                unreachable!("{} 的断言判定失败（不是未实现）：{other}{detail}", case.id);
            }
        }
    }
    println!(
        "L3 判定层：{} 组用例已可判定（{evaluated:?}），未支持路径 {} 条：\n  {}",
        evaluated.len(),
        unsupported.len(),
        unsupported.join("\n  ")
    );

    // 阶段 0 的现状：只有依赖 ClientSession（G-27）的路径未支持。
    // 说明（历史）：驱动第一次跑起来时，`S0-05` 的 `bob.duplicates_skipped` 报出 5 而用例
    // 写的是 4 —— 那是**用例数据算错了**（bob 的列表有 6 条、2 个唯一 op），已按 README §4
    // 第 4 条改正 `expect` 并在文件 `notes` 里写明原因。这类差异只有"驱动真的跑起来"才能发现。
    //
    // **G-27/G-35 已关闭**：`ClientSession` 落地后，那四条曾未支持的断言（`pending_intents`
    // ×2、`offline_ops_created`、`offline_ops_merged`）已能判定，清单归零。
    // 清单**保持精确断言**：将来若又出现未支持的 path，这条会立刻变红。
    assert!(
        unsupported.is_empty(),
        "判定表已全部实现，不该再出现未支持的 path：{unsupported:?}"
    );
    assert_eq!(
        evaluated.len(),
        files.len(),
        "8 组用例必须全部可判定（已判定 {} / {}）",
        evaluated.len(),
        files.len()
    );
}

#[test]
fn assertion_engine_evaluates_the_paths_it_claims_to_support() {
    // 断言引擎自身的最小门禁：把一个用例的确定性 path 单独求值，避免"整条用例失败
    // 导致连引擎是否工作都看不出来"。
    let path = "tests/timeline-scenarios/scenarios/S0-02-concurrent-insert-same-anchor.json";
    let (_case, replay) = run(path).unwrap_or_else(|e| unreachable!("{path}: {e}"));
    let judge = l3::Judge { replay: &replay };

    match judge.value(Some("alice"), "order.v1") {
        PathValue::Value(l3::json::Json::Array(items)) => {
            let ids: Vec<String> = items
                .iter()
                .filter_map(l3::json::Json::as_str)
                .map(str::to_string)
                .collect();
            assert_eq!(
                ids,
                vec!["cA".to_string(), "cB".to_string(), "c1".to_string()],
                "S0-02：并发插入同一锚点必须按 OpId 全序定序"
            );
        }
        other => unreachable!("order.v1 必须可求值，实际 {other:?}"),
    }

    match judge.value(None, "all_replicas_equal") {
        PathValue::Value(l3::json::Json::Bool(value)) => assert!(value),
        other => unreachable!("all_replicas_equal 必须返回 bool，实际 {other:?}"),
    }

    // 会话口径的 path：走真实的 `ClientSession`（乐观意图 + 离线记账），
    // 这条守的是"它确实被接到了驱动里"，而不是返回一个恒为 0 的占位值。
    match judge.value(Some("alice"), "pending_intents") {
        PathValue::Value(l3::json::Json::Int(n)) => {
            assert!(n >= 0, "pending_intents 必须是非负整数，实际 {n}");
        }
        other => unreachable!("pending_intents 必须可求值，实际 {other:?}"),
    }
    // S0-02 没有离线步骤，因此离线计数必须是 0（而不是"路径不存在"）。
    assert!(
        matches!(
            judge.value(Some("alice"), "offline_ops_created"),
            PathValue::Value(l3::json::Json::Int(0))
        ),
        "S0-02 无 offline step，offline_ops_created 必须是 0"
    );
    // 服务端口径没有会话，因此这些 path 在服务端口径下是 BadPath（不是静默 0）。
    assert!(
        matches!(judge.value(None, "pending_intents"), PathValue::BadPath),
        "服务端口径没有客户端会话，pending_intents 必须是 BadPath"
    );
    // **判定表之外**的 path 必须报 Unsupported（不是 BadPath）：
    // 前者是"驱动缺能力"，后者是"用例写错了"。混为一谈会让缺能力伪装成笔误。
    assert!(
        matches!(
            judge.value(Some("alice"), "frobnicate.x"),
            PathValue::Unsupported(_)
        ),
        "判定表之外的 path 必须报 Unsupported，而不是被当成 BadPath"
    );
    assert!(
        matches!(
            judge.value(Some("alice"), "resolved.c1.nonexistent_field"),
            PathValue::Unsupported(_)
        ),
        "resolved.* 的未知字段必须报 Unsupported"
    );
    assert!(
        matches!(
            judge.value(Some("alice"), "clip.cA.anchor.clip_id"),
            PathValue::Value(_)
        ),
        "确定性 path 必须可求值"
    );
    assert!(
        matches!(
            judge.value(Some("alice"), "clip.不存在的片段.track_id"),
            PathValue::BadPath
        ),
        "引用不存在的对象必须是 BadPath，而不是静默返回空值"
    );
}
