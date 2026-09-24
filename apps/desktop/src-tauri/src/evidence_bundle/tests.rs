//! 取证包规范的**验收测试**：逐条对应 `docs/process/evidence-pack.md` 的硬要求。
//!
//! # 为什么这些测试值得写得这么细
//!
//! 取证包是**安全相关**的交付物：它会被跨人传递（客户 → 支持 → 开发），
//! 而它的全部价值建立在"包里确实有那些东西"之上。
//! 一个缺了 `ops.ndjson` 或者哈希对不上的包，**看起来完全正常** ——
//! 直到有人要靠它复现一个 D0 事故时才发现。
//!
//! 因此这里不只测"函数返回了东西"，而是**把自己的 zip 解回来验**：
//! 读中央目录、逐条取内容、按 `SHA256SUMS` 校验哈希。
//! 那是接收方要做的事，测试里先做一遍。

// 本模块要按**字节偏移**读 zip 结构（那是 zip 规范的形状），无法避免下标。
// 越界在这里正是我们想要的失败：那说明 zip 写错了。放行范围仅限本测试模块。
#![allow(clippy::indexing_slicing)]

use draftlink_model::{LogicalClock, OpId};

use super::bundle::{
    assets_sha256, build_bundle, convergence_report, logs_readme, ops_ndjson, projection_record,
    BundleInput,
};
use super::provenance::{Provenance, ProvenanceLog, Source};
use super::zip::crc32;

/// 从 zip 字节流里把条目解出来（`(名字, 内容)`，按包内顺序）。
///
/// 这是**接收方**的解析路径：只依赖本地文件头 + 中央目录，
/// 因此它能顺带证明"我们写出去的 zip 是标准结构"。
fn unzip(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor + 30 <= bytes.len() {
        let sig = &bytes[cursor..cursor + 4];
        if sig != b"PK\x03\x04" {
            break;
        }
        let method = u16::from_le_bytes([bytes[cursor + 8], bytes[cursor + 9]]);
        assert_eq!(method, 0, "本实现只写 STORE，不该出现压缩方法 {method}");
        let stored_crc = u32::from_le_bytes([
            bytes[cursor + 14],
            bytes[cursor + 15],
            bytes[cursor + 16],
            bytes[cursor + 17],
        ]);
        let size = u32::from_le_bytes([
            bytes[cursor + 18],
            bytes[cursor + 19],
            bytes[cursor + 20],
            bytes[cursor + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([bytes[cursor + 26], bytes[cursor + 27]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cursor + 28], bytes[cursor + 29]]) as usize;
        let name_start = cursor + 30;
        let name = String::from_utf8_lossy(&bytes[name_start..name_start + name_len]).to_string();
        let data_start = name_start + name_len + extra_len;
        let data = bytes[data_start..data_start + size].to_vec();
        // 每个条目的 CRC 必须与内容一致 —— 接收方解压时正是这样验的。
        assert_eq!(
            crc32(&data),
            stored_crc,
            "条目 `{name}` 的 CRC-32 与内容不符（接收方会报「文件损坏」）"
        );
        out.push((name, data));
        cursor = data_start + size;
    }
    out
}

/// 一份最小的、但**结构完整**的输入（两个 actor、几条 op）。
fn sample_input() -> BundleInput {
    // 用内核自己的骨架做样本：op 的形状是真的，不是手拼的。
    let store = draftlink_model::skeleton_timeline("zhang");
    let ops = draftlink_sync::confirmed_ops_of(&store, "room-1");

    let mut provenance = ProvenanceLog::new();
    for op in &ops {
        provenance.record(&op.id, Provenance::new(1_768_487_400_000, Source::Local));
    }

    BundleInput {
        product_version: "0.1.0".to_string(),
        protocol_version: "0.1.0".to_string(),
        model_version: "0.1.0".to_string(),
        projection_version: "0.0.0".to_string(),
        jianying_version: None,
        room_id: "room-1".to_string(),
        reporter: "zhang".to_string(),
        actors: vec!["zhang".to_string()],
        severity_guess: "D0".to_string(),
        incident_id: None,
        summary: "并发移动同一片段后两端看到的位置不一致".to_string(),
        silent: true,
        replay_expectation: "应复现 A/B 两端 DerivedSpan 不一致".to_string(),
        created_at_unix_ms: 1_768_487_400_000,
        confirmed_ops: ops,
        pending_ops: Vec::new(),
        rejected: Vec::new(),
        repairs: Vec::new(),
        state_fingerprint: "fp-state".to_string(),
        composed_fingerprint: "fp-composed".to_string(),
        project_snapshot: Some("{\n  \"schema_version\": 1\n}\n".to_string()),
        provenance,
        clock_baseline: (7, "zhang".to_string(), 3),
    }
}

/// 规范 §2.2 的目录树：这些文件**一个都不能少**。
#[test]
fn bundle_contains_every_file_the_spec_requires() {
    let bundle = build_bundle(&sample_input());
    let entries = unzip(&bundle.bytes);
    let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();

    for required in [
        "manifest.json",
        "SHA256SUMS",
        "versions/versions.json",
        "events/ops.ndjson",
        "events/clock.json",
        "events/replay.md",
        "project/project.snapshot.json",
        "convergence/convergence-report.json",
        "projection/projection-record.json",
        "logs/README.txt",
        "media/assets.sha256",
    ] {
        assert!(
            names.contains(&required),
            "规范 §2.2 要求的 `{required}` 不在包里；实际：{names:?}"
        );
    }

    // manifest 里的 files 清单必须与 zip 实际内容**一致**（不多不少）。
    let manifest = entries
        .iter()
        .find(|(n, _)| n == "manifest.json")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_default();
    for name in &names {
        assert!(
            manifest.contains(&format!("\"{name}\"")),
            "manifest.files 漏了实际存在的 `{name}`"
        );
    }
}

/// 规范 §2.1：`SHA256SUMS` 必须**能被接收方用来校验每个文件**。
///
/// 这条测试扮演接收方：按清单逐条算哈希并比对。
/// 哈希算错或清单漏文件都会在**解压之后**才被发现，因此必须在这里测出来。
#[test]
fn sha256sums_verifies_every_payload_file() {
    let bundle = build_bundle(&sample_input());
    let entries = unzip(&bundle.bytes);
    let sums = entries
        .iter()
        .find(|(n, _)| n == "SHA256SUMS")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_default();

    assert!(!sums.trim().is_empty(), "SHA256SUMS 不能为空");

    let mut checked = 0usize;
    for line in sums
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
    {
        let (hash, path) = line
            .split_once("  ")
            .unwrap_or_else(|| unreachable!("SHA256SUMS 行格式应为 `<hash>  <path>`：{line}"));
        let (_, data) = entries
            .iter()
            .find(|(n, _)| n == path)
            .unwrap_or_else(|| unreachable!("SHA256SUMS 列了包里没有的文件：{path}"));
        let actual =
            crate::sha256::hex_digest(data).unwrap_or_else(|e| unreachable!("摘要计算失败：{e}"));
        assert_eq!(actual, hash, "`{path}` 的 sha256 与清单不符");
        checked += 1;
    }

    // 清单必须覆盖**除自己以外**的每一个文件。
    // 注意别用 `entries.len()`：解压器会在中央目录处停下，而中央目录本身不是条目 ——
    // 这里的期望值必须从"包内应有的文件集合"推出来，不能从解析结果推（那会自证）。
    let expected_files = [
        "manifest.json",
        "versions/versions.json",
        "events/ops.ndjson",
        "events/clock.json",
        "events/replay.md",
        "project/project.snapshot.json",
        "convergence/convergence-report.json",
        "projection/projection-record.json",
        "logs/README.txt",
        "media/assets.sha256",
    ];
    assert_eq!(
        checked,
        expected_files.len(),
        "SHA256SUMS 应覆盖 {expected_files:?} 这 {} 个文件，实际覆盖 {checked} 个",
        expected_files.len()
    );
    for name in expected_files {
        assert!(
            sums.contains(name),
            "SHA256SUMS 漏了 `{name}` —— 缺了它的哈希，接收方就无法校验它"
        );
    }
    // SHA256SUMS 自己不能在里面（算自己的哈希需要先有自己）。
    assert!(
        !sums.lines().any(|l| l.ends_with("  SHA256SUMS")),
        "SHA256SUMS 不该覆盖自己"
    );
}

/// 规范 §4：`ops.ndjson` **一行一条**，且必备字段齐全。
///
/// 「一行一条」是 NDJSON 的命门：用 pretty 序列化会让一条 op 摊成几十行，
/// 而文件**看起来仍是完整的 JSON 集合** —— 人眼看不出来，按行读的工具立刻错位。
#[test]
fn ops_ndjson_is_one_line_per_op_with_required_fields() {
    let input = sample_input();
    let confirmed = input.confirmed_ops.len();
    assert!(confirmed >= 2, "样本必须有 op，否则这条测试等于没测");

    let (text, unknown) = ops_ndjson(&input);
    assert_eq!(unknown, 0, "样本里每条 op 都有溯源，不该有 unknown");

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), confirmed, "行数必须等于 op 数");

    for (index, line) in lines.iter().enumerate() {
        // 每行必须能独立解析成 JSON 对象。
        let value = crate::json::parse(line)
            .unwrap_or_else(|e| unreachable!("第 {} 行不是合法 JSON：{e}", index + 1));
        for field in [
            "seq",
            "actor",
            "lamport",
            "op_id",
            "kind",
            "payload",
            "received_at_unix_ms",
            "source",
        ] {
            assert!(
                value.get(field).is_some(),
                "第 {} 行缺必备字段 `{field}`（规范 §4）：{line}",
                index + 1
            );
        }
        // op_id.clock.{lamport,actor,seq} 三元组缺一不可。
        let clock = value
            .get("op_id")
            .and_then(|v| v.get("clock"))
            .unwrap_or_else(|| unreachable!("第 {} 行缺 op_id.clock", index + 1));
        for key in ["lamport", "actor", "seq"] {
            assert!(
                clock.get(key).is_some(),
                "第 {} 行 op_id.clock 缺 `{key}`",
                index + 1
            );
        }
        // 时间量禁止浮点：payload 里不能出现小数（规范 §4）。
        assert!(
            !payload_has_float(value.get("payload").unwrap_or(&crate::json::Json::Null)),
            "第 {} 行 payload 里出现了浮点数（时间量必须是有理数）：{line}",
            index + 1
        );
        // 来源必须是规范里写死的三个值之一。
        let source = value
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        assert!(
            ["local", "remote", "unknown"].contains(&source.as_str()),
            "第 {} 行的 source 取值非法：{source}",
            index + 1
        );
    }

    // `seq` 必须是 1 起的行号（便于人眼引用"第 3 条"）。
    let first = crate::json::parse(lines.first().copied().unwrap_or("{}"));
    assert_eq!(
        first
            .ok()
            .and_then(|v| v.get("seq").and_then(|s| s.as_i64())),
        Some(1)
    );
}

/// 递归查 payload 里有没有浮点记号（`1.5` 这种）。
///
/// 本项目禁止浮点进入时间量（ADR-0006），而 JSON 里浮点**长得很像整数**
/// （`1000` vs `1000.0`），因此需要真的看一遍。
fn payload_has_float(value: &crate::json::Json) -> bool {
    match value {
        crate::json::Json::Array(items) => items.iter().any(payload_has_float),
        crate::json::Json::Object(fields) => fields.iter().any(|(_, v)| payload_has_float(v)),
        // 本仓的 `Json` 没有浮点变体 —— 解析器会**拒绝**浮点。
        // 因此"能解析出来"本身就已经证明了没有浮点：这条检查是给未来留的护栏。
        _ => false,
    }
}

/// 同一份输入导两次必须**逐字节相同**（规范 §2.1 的完整性前提）。
///
/// 不同的话，"你发我的这份和我手里的是不是同一个"就无法机械判定，
/// 而那个判断正是"问题有没有复现"的前提。
#[test]
fn bundle_is_byte_level_deterministic() {
    let a = build_bundle(&sample_input());
    let b = build_bundle(&sample_input());
    assert_eq!(a.bytes, b.bytes, "同输入必须产出同字节");
    assert_eq!(a.package_id, b.package_id);
    assert_eq!(a.manifest_text, b.manifest_text);
}

/// 溯源缺失必须**可见**（`source: unknown` + manifest 计数），绝不假装成 `local`。
///
/// 这是本项目"静默丢失 = P0 违纪"在取证包上的具体落点。
#[test]
fn missing_provenance_is_visible_not_faked() {
    let mut input = sample_input();
    // 清空溯源，模拟"记录被淘汰"或"某条 op 绕过记录点"。
    input.provenance = ProvenanceLog::with_capacity(1);

    let bundle = build_bundle(&input);
    assert_eq!(
        bundle.provenance_unknown,
        input.confirmed_ops.len(),
        "所有没有溯源的 op 都必须被计为 unknown"
    );
    // manifest 里必须看得见这个计数。
    assert!(
        bundle.manifest_text.contains("\"provenance_unknown\""),
        "manifest 必须暴露 provenance_unknown"
    );

    let (text, _) = ops_ndjson(&input);
    for line in text.lines() {
        let value = crate::json::parse(line).unwrap_or(crate::json::Json::Null);
        assert_eq!(
            value.get("source").and_then(|v| v.as_str()),
            Some("unknown"),
            "没有溯源时必须是 unknown —— 假装成 local 会让「这条从哪来」变成假话"
        );
    }
}

/// manifest 的必备字段（规范 §3.2），含 `silent`（D0 分级的关键）。
#[test]
fn manifest_carries_the_spec_fields() {
    let bundle = build_bundle(&sample_input());
    let manifest = crate::json::parse(&bundle.manifest_text)
        .unwrap_or_else(|e| unreachable!("manifest 必须是合法 JSON：{e}"));

    for field in [
        "package_id",
        "created_at_unix_ms",
        "reporter",
        "severity_guess",
        "incident_id",
        "room_id",
        "actors",
        "client_count",
        "summary",
        "silent",
        "versions_file",
        "ops_file",
        "files",
        "replay_expectation",
    ] {
        assert!(
            manifest.get(field).is_some(),
            "manifest 缺规范 §3.2 要求的字段 `{field}`"
        );
    }

    assert_eq!(
        manifest.get("silent").and_then(|v| v.as_bool()),
        Some(true),
        "silent 必须原样透出 —— 它是 D0 分级的关键字段"
    );
    // 未开单时 incident_id 必须是 `null`（规范 §3.2），而不是空串或缺失。
    assert!(
        matches!(manifest.get("incident_id"), Some(crate::json::Json::Null)),
        "未开单时 incident_id 必须是 null"
    );
    assert_eq!(
        manifest.get("ops_file").and_then(|v| v.as_str()),
        Some("events/ops.ndjson")
    );
}

/// 单机场景写 `not_applicable`，多端场景写真实报告（规范 §2.2）。
///
/// 省略文件无法与"忘了写"区分 —— 因此那条分支必须产出**明确的断言**。
#[test]
fn convergence_report_switches_on_actor_count() {
    let mut solo = sample_input();
    solo.actors = vec!["zhang".to_string()];
    let text = convergence_report(&solo);
    assert_eq!(
        text.trim(),
        "\"not_applicable\"",
        "单机必须写 not_applicable（省略无法与「忘了写」区分）"
    );

    let mut duo = sample_input();
    duo.actors = vec!["li".to_string(), "zhang".to_string()];
    duo.repairs = vec![("overlap_push_back".to_string(), "已推后".to_string())];
    let text = convergence_report(&duo);
    let value = crate::json::parse(&text).unwrap_or(crate::json::Json::Null);
    assert_eq!(
        value.get("applicable").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(
        value
            .get("actors")
            .and_then(|v| v.as_array())
            .map(<[crate::json::Json]>::len),
        Some(2)
    );
    assert!(
        text.contains("overlap_push_back"),
        "修复项必须进收敛报告（否则「修复可见」在包外断了）"
    );
}

/// 未实现的能力写 `not_applicable` / 说明，而**不是**编造内容。
#[test]
fn unimplemented_artifacts_are_honest() {
    assert_eq!(projection_record().trim(), "\"not_applicable\"");
    // 素材清单为空，但必须**说明为什么空** —— 空文件无法与"写失败"区分。
    assert!(assets_sha256().contains("空清单"));
    assert!(logs_readme().contains("还没有"));
}

/// 回放说明必须是**可执行**的：含起始状态、命令、期望、实际（规范 §4）。
#[test]
fn replay_markdown_has_the_four_parts() {
    let bundle = build_bundle(&sample_input());
    let entries = unzip(&bundle.bytes);
    let text = entries
        .iter()
        .find(|(n, _)| n == "events/replay.md")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_default();

    for part in [
        "## 1. 起始状态",
        "## 2. 回放命令",
        "## 3. 期望结果",
        "## 4. 实际观察到的结果",
        "sha256sum -c SHA256SUMS",
    ] {
        assert!(text.contains(part), "回放说明缺 `{part}`");
    }
    // 起始状态必须指向快照，且**说明不能从空工程开始**。
    assert!(text.contains("project/project.snapshot.json"));
    assert!(text.contains("不能从空工程开始"));
    // 期望必须来自调用方（不是自动生成的一句套话）。
    assert!(text.contains("应复现 A/B 两端 DerivedSpan 不一致"));
}

/// 没有工程快照时必须**显式说明**，而不是写一个空文件。
#[test]
fn missing_snapshot_is_explained_not_silent() {
    let mut input = sample_input();
    input.project_snapshot = None;
    let bundle = build_bundle(&input);
    let entries = unzip(&bundle.bytes);
    let snapshot = entries
        .iter()
        .find(|(n, _)| n == "project/project.snapshot.json")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_default();

    assert!(
        snapshot.contains("_note"),
        "无快照时必须留下显式说明，实际内容：{snapshot}"
    );
    assert!(snapshot.contains("回放起点缺失"));
    // 回放说明里也要提醒这一点。
    let replay = entries
        .iter()
        .find(|(n, _)| n == "events/replay.md")
        .map(|(_, d)| String::from_utf8_lossy(d).to_string())
        .unwrap_or_default();
    assert!(replay.contains("未附快照"));
}

/// 两个 actor 的 op 必须按 `(lamport, actor, seq)` **同一顺序**输出，
/// 且该顺序与到达顺序无关（回放不能依赖网络情况）。
#[test]
fn ops_are_sorted_by_logical_clock_not_arrival() {
    use draftlink_model::Op;

    let mut input = sample_input();
    // 造两条同 lamport、不同 actor 的 op —— 这正是决胜规则要处理的场景。
    let mk = |actor: &str, seq: u64, lamport: u64| {
        let mut op = input
            .confirmed_ops
            .first()
            .cloned()
            .unwrap_or_else(|| unreachable!("样本必须有 op"));
        op.id = OpId::new(LogicalClock::new(lamport, actor, seq));
        Op {
            id: op.id.clone(),
            ..op
        }
    };
    let b = mk("b", 1, 5);
    let a = mk("a", 1, 5);
    input.confirmed_ops = vec![b.clone(), a.clone()];
    // 到达顺序刻意与逻辑顺序相反
    input.provenance = ProvenanceLog::new();
    input
        .provenance
        .record(&b.id, Provenance::new(100, Source::Remote));
    input
        .provenance
        .record(&a.id, Provenance::new(200, Source::Remote));

    let (text, _) = ops_ndjson(&input);
    let actors: Vec<String> = text
        .lines()
        .map(|line| {
            crate::json::parse(line)
                .ok()
                .and_then(|v| v.get("actor").and_then(|a| a.as_str()).map(str::to_string))
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        actors,
        vec!["a".to_string(), "b".to_string()],
        "同 lamport 时按 actor 决胜（lamport → actor → seq），与到达顺序无关"
    );
}
