//! 线格式适配层的测试。
//!
//! # 这些测试在守什么
//!
//! 线格式适配的失效方式**不是崩溃**，而是"两端对同一个 op 理解不同"：
//! 空串被当成 `Some("")`、未知枚举被当成默认值、`derived` 被当成状态写进去。
//! 这些都会让**用户看到的位置悄悄变化**，而且没有任何提示（§5.2 的 D0 温床）。
//!
//! 因此这里测试的重点是：
//! 1. **往返保真**：语义 → wire → 语义，必须逐字段相等（对每种 op 变体都测）；
//! 2. **不变量**：wire 上不存在的东西（`derived`、三个决胜时钟）**不被凭空造出来**；
//! 3. **未知/缺失必须报错**，绝不取默认值或静默重置；
//! 4. **字节确定性**：同一条 op 编两次必须逐字节相同（收敛与取证包都依赖它）。

use draftlink_model::{
    Anchor, Clip, DeleteClipOp, DeletePolicy, InsertClipOp, LogicalClock, MoveClipOp, Op, OpId,
    Operation, Project, PropertyOverride, Rational, RepairNotice, SetPropertyOp, SetTrackOp,
    Timeline, TimelineStore, Track, TrackKind, TrimClipOp, UndoOp,
};

use super::*;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn clock(lamport: u64, actor: &str, seq: u64) -> LogicalClock {
    LogicalClock::new(lamport, actor, seq)
}

fn op_id(lamport: u64, actor: &str, seq: u64) -> OpId {
    OpId::new(clock(lamport, actor, seq))
}

/// **终局拒绝的 id 列表过字节不漂**（CHG-2026-003）。
///
/// 推送响应此前**没有任何线格式判据** —— 也就是说，`accepted` / `repairs` 过 bytes
/// 是否保真从来没被验证过。这个变更既然往响应里加了一列，就顺手把它补上：
/// 这一列一旦漂了，症状是"意图挂着但没人知道为什么"，属于最难查的那一类。
#[test]
fn push_response_refused_ids_survive_the_wire_in_both_directions() {
    let response = crate::message::PushOpsResponse {
        accepted: vec![op_id(7, "alice", 3)],
        refused: vec![op_id(60, "alice", 60), op_id(61, "bob", 2)],
        repairs: Vec::new(),
    };
    let wire = push_response_to_wire(&response);
    let back = push_response_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        back, response,
        "终局拒绝的 id 列表必须逐字段往返（顺序也要一致：它是确定性输出）"
    );

    // 空列表也要能表达："没有终局拒绝"与"服务端没这个字段"在客户端侧降级相同，
    // 因此这里只要求不炸、不造出东西来。
    let empty = crate::message::PushOpsResponse {
        accepted: Vec::new(),
        refused: Vec::new(),
        repairs: Vec::new(),
    };
    let back = push_response_from_wire(&push_response_to_wire(&empty))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, empty);
}

/// **字节确定性**：同一份推送响应编两次必须逐字节相同（取证包与判据都依赖它）。
#[test]
fn push_response_encoding_is_byte_deterministic() {
    let response = crate::message::PushOpsResponse {
        accepted: vec![op_id(1, "alice", 1), op_id(2, "bob", 1)],
        refused: vec![op_id(3, "carol", 1)],
        repairs: Vec::new(),
    };
    let first = push_response_to_wire(&response).encode_to_vec();
    let second = push_response_to_wire(&response).encode_to_vec();
    assert_eq!(first, second, "同一条响应编两次必须逐字节相同");
}

fn envelope(kind: Operation) -> Op {
    Op {
        id: op_id(7, "alice", 3),
        room_id: "room-1".to_string(),
        deps: vec![op_id(6, "bob", 1)],
        model_version: "0.1.0".to_string(),
        kind,
    }
}

/// 往返测试用的片段：**只带"用户意图"字段**，三个决胜时钟与 `start` 都为空。
///
/// # 为什么夹具必须这样写（这不是为了迁就实现）
///
/// `order_clock` / `place_clock` / `cut_clock` / `start` 是模型**内部**状态，
/// wire 契约里没有它们（它们只在 `apply_*` 时写入，且能由 op 流重建）。
/// 因此"往返保真"这条性质**只在内部字段为空时才对 `Clip` 整体成立** ——
/// 拿一个内部时钟已填充的片段去做整体比较，测的是一条**错的**性质。
///
/// 这正是一个值得写下来的教训：**夹具必须是契约允许的输入形态**。
/// 早先这个夹具填满了内部时钟，于是 4 条测试红了 —— 红的是夹具，不是实现。
/// 内部字段另有一条专门的测试（`decision_clocks_are_internal_and_rebuilt_from_the_op_stream`）
/// 单独钉住它们"不被传输"这件事。
fn sample_clip(clip_id: &str) -> Clip {
    Clip {
        clip_id: clip_id.to_string(),
        track_id: "track-v".to_string(),
        asset_id: "sha256:deadbeef".to_string(),
        source_in: Rational::micros(1_000_000),
        source_out: Rational::micros(4_000_000),
        anchor: Anchor {
            clip_id: Some("c0".to_string()),
            before: true,
            fallback_anchor: Some("c9".to_string()),
        },
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: vec![PropertyOverride {
            key: "opacity".to_string(),
            value: serde_json::json!(0.5_f64),
            last_write: clock(6, "carol", 1),
        }],
        tombstone: None,
    }
}

/// 一个**内部时钟已填充**的片段，用来单独验证"这些字段不由 wire 传输"。
fn clip_with_internal_state(clip_id: &str) -> Clip {
    let mut clip = sample_clip(clip_id);
    clip.order_clock = Some(clock(3, "alice", 1));
    clip.place_clock = Some(clock(5, "bob", 2));
    clip.cut_clock = Some(clock(4, "alice", 2));
    clip.start = Rational::micros(250_000);
    clip
}

/// 全部七种 op 变体各一条（往返测试必须**覆盖每一个变体**，
/// 因为漏掉的那个变体正是会在生产里第一次被用到时才炸的那个）。
fn every_operation_variant() -> Vec<Operation> {
    vec![
        Operation::MoveClip(Box::new(MoveClipOp {
            clip_id: "c1".to_string(),
            to_track_id: "track-a".to_string(),
            to_anchor: Anchor::before_clip("c0"),
            to_start: Rational::micros(333_666),
            keep_linkage: true,
        })),
        Operation::InsertClip(Box::new(InsertClipOp {
            clip: sample_clip("c-new"),
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })),
        Operation::TrimClip(TrimClipOp {
            clip_id: "c1".to_string(),
            new_source_in: Rational::micros(2_000_000),
            new_source_out: Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367)),
            ripple: true,
        }),
        Operation::DeleteClip(DeleteClipOp {
            clip_id: "c1".to_string(),
            policy: DeletePolicy::Eager,
            recycle_window_ms: 30_000,
        }),
        Operation::SetProperty(SetPropertyOp {
            target_id: "c1".to_string(),
            key: "volume".to_string(),
            value: serde_json::json!({"db": -6}),
        }),
        Operation::SetTrack(SetTrackOp {
            track: Track {
                track_id: "track-a".to_string(),
                kind: TrackKind::Timed,
                index: 3,
                locked: true,
                owner_hint: Some("bob".to_string()),
            },
        }),
        Operation::Undo(UndoOp {
            actor: "alice".to_string(),
            undone_op_ids: vec![op_id(1, "alice", 1), op_id(2, "alice", 2)],
            redo: false,
        }),
    ]
}

// ---------------------------------------------------------------------------
// 1) 往返保真
// ---------------------------------------------------------------------------

/// 每种 op 变体都必须**逐字段**往返（`round_trip` 允许声明的丢失项除外）。
#[test]
fn every_operation_variant_round_trips() {
    for operation in every_operation_variant() {
        let original = envelope(operation.clone());
        let wire = op_to_wire(&original);
        let restored = op_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));

        // 信封字段全部保真（`deps` 尤其重要：它是回放要用的因果提示）。
        assert_eq!(restored.id, original.id, "opId 必须保真");
        assert_eq!(restored.room_id, original.room_id);
        assert_eq!(restored.deps, original.deps, "deps 必须照传");
        assert_eq!(restored.model_version, original.model_version);
        assert_eq!(
            restored.kind,
            original.kind,
            "op 本体必须逐字段保真（变体 {}）",
            original.kind_name()
        );
    }
}

/// **字节级**往返：`encode → decode` 必须还原同一条 op。
///
/// 这条比结构往返更强：它顺带验证了 `prost` 的编码路径被真的用上了
/// （只测结构的话，一个"什么都没编码"的空实现也能通过）。
#[test]
fn op_round_trips_through_actual_bytes() {
    for operation in every_operation_variant() {
        let original = envelope(operation);
        let bytes = encode_op(&original);
        assert!(!bytes.is_empty(), "编码结果不能是空字节");

        let restored = decode_op(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(restored, original, "字节往返必须完全还原");
    }
}

/// 同一条 op 编两次必须**逐字节相同**。
///
/// 收敛判定与取证包的可比性都建立在这条上：如果同样的状态编出不同字节，
/// "两端是否一致"就无法用字节回答。
#[test]
fn encoding_is_deterministic() {
    for operation in every_operation_variant() {
        let op = envelope(operation);
        let a = encode_op(&op);
        let b = encode_op(&op);
        assert_eq!(a, b, "同一条 op 两次编码必须逐字节相同");
    }
}

/// 帧率 29.97 这类**非整数有理数**必须精确往返（不许被折成整数或浮点）。
#[test]
fn non_integer_frame_rate_round_trips_exactly() {
    // 一帧 = 100100/3 ≈ 33366.67 微秒
    let one_frame = Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367));
    let project = Project::empty("p1", "测试工程");

    let wire = rational_to_wire(one_frame);
    let back = rational_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, one_frame, "非整数有理数必须精确往返");

    // 工程的帧率是「帧/秒」，同样必须精确。
    let project_wire = project_to_wire(&project);
    let back = project_from_wire(&project_wire).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back.frame_rate, project.frame_rate, "帧率必须精确往返");
    assert_eq!(
        back.frame_rate,
        Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::micros(1)),
        "29.97fps 必须仍是 30000/1001（不是 29、不是 29.97 浮点）"
    );
}

// ---------------------------------------------------------------------------
// 2) 不变量：wire 上不存在的东西不被凭空造出来
// ---------------------------------------------------------------------------

/// `derived` 是**传输载体**，不是状态（ADR-0003）。
/// 语义 → wire 时必须留空，绝不由状态转换填入派生值。
///
/// 若这里填了值，就等于把"缓存"写进状态 —— 而缓存进状态正是 ADR-0003 否决的事，
/// 症状是两端"看起来不同、其实相同"（协同产品最贵的 bug 类型）。
#[test]
fn derived_is_never_filled_from_state() {
    let clip = clip_with_internal_state("c1");
    let wire = clip_to_wire(&clip);
    assert!(
        wire.derived.is_none(),
        "derived 必须留空：它是投影/UI 侧的传输载体，不是状态的一部分（ADR-0003）"
    );
    assert!(
        wire.duration.is_none(),
        "duration 是派生量（source_out - source_in），不落库、不传输"
    );

    // 反向：wire 上就算带了 derived，解出来的语义 Clip 也不该受它影响
    // （语义 `Clip` 类型根本没有这个字段 —— 这是类型级的保证）。
    // 比较基准是**内部字段为空**的片段：解码必然清空内部字段，见
    // `decision_clocks_are_internal_and_rebuilt_from_the_op_stream`。
    let mut with_derived = wire.clone();
    with_derived.derived = Some(v1::DerivedSpan {
        start: Some(v1::Rational { num: 5, den: 1 }),
        duration: Some(v1::Rational { num: 9, den: 1 }),
        revision: 42,
    });
    let restored = clip_from_wire(&with_derived).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        restored,
        sample_clip("c1"),
        "wire 上多出来的 derived 不得影响语义状态（它是渲染缓存，不是真相）"
    );
}

/// 三个决胜时钟（`order_clock` / `place_clock` / `cut_clock`）是模型内部状态，
/// wire 上没有它们，因此解码后为 `None` —— **但这不是丢数据**：
/// 它们都能由 op 流重新算出来（只在 `apply_*` 时写入）。
///
/// 这条测试把这个"看起来像丢失、其实不是"的性质**写下来**，
/// 免得后来的人以为解码器漏了字段。
#[test]
fn decision_clocks_are_internal_and_rebuilt_from_the_op_stream() {
    let clip = clip_with_internal_state("c1");
    assert!(clip.order_clock.is_some() && clip.place_clock.is_some() && clip.cut_clock.is_some());

    let restored = clip_from_wire(&clip_to_wire(&clip)).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(restored.order_clock, None, "order_clock 不由 wire 传输");
    assert_eq!(restored.place_clock, None, "place_clock 不由 wire 传输");
    assert_eq!(restored.cut_clock, None, "cut_clock 不由 wire 传输");
    assert_eq!(
        restored.start,
        Rational::ZERO,
        "时间型位置也由 apply_move 重建（wire 上只在 op 载荷里传 to_start）"
    );

    // 其余"用户意图"字段必须完全保真。
    assert_eq!(restored.clip_id, clip.clip_id);
    assert_eq!(restored.track_id, clip.track_id);
    assert_eq!(restored.asset_id, clip.asset_id);
    assert_eq!(restored.source_in, clip.source_in);
    assert_eq!(restored.source_out, clip.source_out);
    assert_eq!(restored.anchor, clip.anchor);
    assert_eq!(restored.properties, clip.properties);
}

/// 空串 ⇄ `None`（K-02 规范）：四个方向都要对。
#[test]
fn anchor_empty_string_maps_to_none_in_both_directions() {
    // 轨道头部：clip_id = None, before = true
    let head = Anchor::head();
    let wire = anchor_to_wire(&head);
    assert_eq!(
        wire.clip_id, "",
        "None 必须编成空串（proto3 没有可空字符串）"
    );
    assert_eq!(anchor_from_wire(&wire), head, "轨道头部必须往返一致");

    // 轨道尾部：clip_id = None, before = false
    let tail = Anchor::tail();
    let wire = anchor_to_wire(&tail);
    assert_eq!(wire.clip_id, "");
    assert!(!wire.before, "before = false 才是尾部");
    assert_eq!(anchor_from_wire(&wire), tail, "轨道尾部必须往返一致");

    // 锚定到片段之前
    let before = Anchor::before_clip("c1");
    assert_eq!(anchor_from_wire(&anchor_to_wire(&before)), before);

    // 锚定到片段之后
    let after = Anchor::after_clip("c1");
    assert_eq!(anchor_from_wire(&anchor_to_wire(&after)), after);

    // 头与尾**必须可区分**（只差 `before` 一位，混了就会把片段放到轨道另一端）。
    assert_ne!(
        anchor_from_wire(&anchor_to_wire(&head)),
        anchor_from_wire(&anchor_to_wire(&tail))
    );
}

/// 墓碑：wire 上只有 `deleted_by`，有值即表示已删除。
#[test]
fn tombstone_presence_survives_as_deleted_by() {
    let mut clip = sample_clip("c1");
    clip.tombstone = Some(draftlink_model::Tombstone {
        deleted_by: "bob".to_string(),
        deleted_at: clock(9, "bob", 4),
        recycle_window_ms: 12_345,
        policy: DeletePolicy::Recycle,
    });

    let wire = clip_to_wire(&clip);
    assert_eq!(wire.deleted_by, "bob");

    let restored = clip_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));
    // 用 `as_ref` 借出墓碑，而不是把它移出 `restored` —— 后面还要用整个 `Clip`。
    let tombstone = restored
        .tombstone
        .as_ref()
        .unwrap_or_else(|| unreachable!("有 deleted_by 就必须解出墓碑"));
    assert_eq!(tombstone.deleted_by, "bob");
    assert!(restored.is_deleted(), "解出来的片段必须被判为已删除");

    // 活着的片段反过来不该有墓碑。
    let alive =
        clip_from_wire(&clip_to_wire(&sample_clip("c2"))).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(alive.tombstone.is_none(), "空 deleted_by 必须是『未删除』");
    assert!(!alive.is_deleted());
}

// ---------------------------------------------------------------------------
// 3) 未知 / 缺失必须响亮失败，绝不取默认值
// ---------------------------------------------------------------------------

/// 未知 `TrackKind` 必须报错。
///
/// 取默认值（`Sequence`）的后果：一条**时间型**轨道上的片段被按"顺序为真相"
/// 重新定序 —— 用户看到的位置整个改变，且没有任何提示。
#[test]
fn unknown_track_kind_is_refused_not_defaulted() {
    // 0 = TRACK_KIND_UNSPECIFIED，99 = 不认识的值，-1 = 负数
    for raw in [0, 99, -1, i32::MAX] {
        let err = track_kind_from_wire(raw);
        assert!(
            err.is_err(),
            "未知 TrackKind({raw}) 必须报错，而不是取默认值"
        );
    }
    // 已知值必须照常通过（否则上面的断言可能是"永远报错"的假阳性）。
    assert_eq!(
        track_kind_from_wire(v1::TrackKind::Sequence as i32).unwrap_or(TrackKind::Timed),
        TrackKind::Sequence
    );
    assert_eq!(
        track_kind_from_wire(v1::TrackKind::Timed as i32).unwrap_or(TrackKind::Sequence),
        TrackKind::Timed
    );
}

/// 未知 `DeletePolicy` 必须报错。
///
/// 猜成 `Eager` 会让回收区里的片段**提前退出定序** ⇒ 并发插入因此丢失（D0）。
#[test]
fn unknown_delete_policy_is_refused_not_defaulted() {
    for raw in [0, 77, -5] {
        assert!(
            delete_policy_from_wire(raw).is_err(),
            "未知 DeletePolicy({raw}) 必须报错 —— 猜成 Eager 会丢并发插入"
        );
    }
    assert_eq!(
        delete_policy_from_wire(v1::DeletePolicy::Recycle as i32).unwrap_or(DeletePolicy::Eager),
        DeletePolicy::Recycle
    );
    assert_eq!(
        delete_policy_from_wire(v1::DeletePolicy::Eager as i32).unwrap_or(DeletePolicy::Recycle),
        DeletePolicy::Eager
    );
}

/// 缺失的必填嵌套消息必须报错，不能静默用默认值。
#[test]
fn missing_required_nested_messages_are_refused() {
    // Clip 缺 source_in / source_out / anchor
    let base = clip_to_wire(&sample_clip("c1"));

    let mut no_in = base.clone();
    no_in.source_in = None;
    assert!(
        clip_from_wire(&no_in).is_err(),
        "缺 source_in 必须报错（静默当 0 会造出零时长片段）"
    );

    let mut no_out = base.clone();
    no_out.source_out = None;
    assert!(clip_from_wire(&no_out).is_err(), "缺 source_out 必须报错");

    let mut no_anchor = base.clone();
    no_anchor.anchor = None;
    assert!(
        clip_from_wire(&no_anchor).is_err(),
        "缺 anchor 必须报错（静默当轨道头部会把片段搬到最前面）"
    );

    // Op 缺 id
    let mut op_no_id = op_to_wire(&envelope(Operation::DeleteClip(DeleteClipOp {
        clip_id: "c1".to_string(),
        policy: DeletePolicy::Eager,
        recycle_window_ms: 0,
    })));
    op_no_id.id = None;
    assert!(
        op_from_wire(&op_no_id).is_err(),
        "缺 OpId 必须报错（幂等没有键）"
    );

    // Op 缺 kind（oneof 未设置）
    let mut op_no_kind = op_to_wire(&envelope(Operation::DeleteClip(DeleteClipOp {
        clip_id: "c1".to_string(),
        policy: DeletePolicy::Eager,
        recycle_window_ms: 0,
    })));
    op_no_kind.kind = None;
    assert!(
        op_from_wire(&op_no_kind).is_err(),
        "缺 op 本体必须报错（静默默认会凭空产生用户没做过的编辑）"
    );
}

/// `actor` 为空的逻辑时钟必须被拒绝。
///
/// actor 是设备级身份；允许空 actor 会让两条不同的 op 在幂等层互相顶掉
/// （`(actor, seq)` 是去重键）。
#[test]
fn empty_actor_is_refused_because_it_breaks_dedup() {
    assert!(clock_from_wire(&v1::LogicalClock {
        lamport: 1,
        actor: String::new(),
        seq: 1,
    })
    .is_err());
    assert!(clock_from_wire(&v1::LogicalClock {
        lamport: 1,
        actor: "alice".to_string(),
        seq: 1,
    })
    .is_ok());
}

/// `den <= 0` 的有理数必须被拒绝（模型不变量：分母恒正）。
///
/// wire 上的字节可能来自任何一个（甚至敌意的）对端，因此这一步不能省。
#[test]
fn invalid_rational_from_wire_is_refused() {
    for (num, den) in [(1_i64, 0_i64), (1, -3), (0, 0)] {
        assert!(
            rational_from_wire(&v1::Rational { num, den }).is_err(),
            "非法有理数 {num}/{den} 必须被拒绝"
        );
    }
    assert!(rational_from_wire(&v1::Rational { num: 3, den: 1 }).is_ok());
}

/// 属性值不是合法 JSON 时必须报错，不能静默当 `null`。
///
/// LWW 已经把这个值当成"最后写入"传播出去了；静默变 `null` 等于用空值覆盖真实值。
#[test]
fn malformed_property_json_is_refused() {
    let bad = v1::PropertyOverrides {
        key: "opacity".to_string(),
        value_json: "{不是 JSON".to_string(),
        last_write: Some(v1::LogicalClock {
            lamport: 1,
            actor: "alice".to_string(),
            seq: 1,
        }),
    };
    assert!(property_from_wire(&bad).is_err(), "坏 JSON 必须报错");

    // 缺 last_write 同样必须报错（LWW 没有决胜依据）。
    let no_clock = v1::PropertyOverrides {
        key: "opacity".to_string(),
        value_json: "1".to_string(),
        last_write: None,
    };
    assert!(
        property_from_wire(&no_clock).is_err(),
        "缺 last_write 必须报错"
    );
}

/// 随机字节不得被解成一条 op（解析失败必须是错误，不能是"空 op"）。
#[test]
fn garbage_bytes_are_refused() {
    for garbage in [
        vec![0xFF_u8; 16],
        vec![0x08],             // 截断的 varint 头
        vec![0x0A, 0xFF, 0x01], // 长度前缀声明 255 字节但没有数据
    ] {
        let result = decode_op(&garbage);
        // 允许"解析成功但语义校验失败"（例如缺 id/kind），
        // 但**不允许**解出一个能用的 op。
        if let Ok(op) = result {
            unreachable!("垃圾字节被解成了 op：{op:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// 4) RepairNotice 的字段名以 proto 为准（K-07）
// ---------------------------------------------------------------------------

#[test]
fn repair_notice_uses_proto_field_names() {
    let notice = RepairNotice::with_diff(
        op_id(3, "alice", 1),
        "zero_duration_to_one_frame",
        "片段时长为 0，已恢复为一帧",
        "0µs",
        "33367µs",
    );

    // 编码侧必须写进 proto 的 `before_json` / `after_json` 两个字段。
    let wire = repair_to_wire(&notice);
    assert_eq!(wire.before_json, "0µs", "必须写 proto 的 before_json");
    assert_eq!(wire.after_json, "33367µs", "必须写 proto 的 after_json");
    assert_eq!(wire.rule, "zero_duration_to_one_frame");

    // 往返必须一致（字段名映射错了这里就会露）。
    let back = repair_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, notice, "RepairNotice 必须往返一致");

    // 缺失 op_id 必须报错。
    let mut no_op = wire;
    no_op.op_id = None;
    assert!(repair_from_wire(&no_op).is_err(), "缺 op_id 必须报错");
}

// ---------------------------------------------------------------------------
// 5) 快照往返（JoinRoomResponse.snapshot）
// ---------------------------------------------------------------------------

/// 快照必须能完整往返：工程的元数据 + 全部轨道 + 全部片段。
///
/// 这是 `JoinRoomResponse.snapshot` 的载荷，也是新客户端"第一次看到工程"的唯一来源 ——
/// 它丢一个字段，新客户端就会拿着一个错的工程开始编辑。
#[test]
fn snapshot_round_trips_project_tracks_and_clips() {
    // 骨架给的是**两条轨道**（一条序列型、一条时间型），但**没有片段** ——
    // 片段要靠 insert op 插进去。因此这里真的插一条，让快照带上真实的片段。
    let mut store = draftlink_model::skeleton_timeline("alice");
    insert_one_clip(&mut store, "c-snap");

    let timeline: &Timeline = &store.timeline;
    let tracks: Vec<Track> = timeline.tracks.values().cloned().collect();
    let clips: Vec<Clip> = timeline.clips.values().cloned().collect();
    assert!(!tracks.is_empty(), "骨架必须带轨道，否则这条测试等于没测");
    assert!(
        !clips.is_empty(),
        "插入之后必须真有片段，否则这条测试等于没测"
    );

    let wire = snapshot_to_wire(&timeline.project, &tracks, &clips, &[]);
    let (project, restored_tracks, restored_clips, _restored_intents) =
        snapshot_from_wire(&wire).unwrap_or_else(|e| unreachable!("{e}"));

    assert_eq!(project, timeline.project, "工程元数据必须保真");
    assert_eq!(restored_tracks.len(), tracks.len(), "轨道数必须一致");
    assert_eq!(restored_clips.len(), clips.len(), "片段数必须一致");

    // 轨道逐字段相等（顺序按 id 排序后比较）。
    let mut expected_tracks = tracks.clone();
    expected_tracks.sort_by(|a, b| a.track_id.cmp(&b.track_id));
    assert_eq!(restored_tracks, expected_tracks, "轨道必须逐字段保真");

    // 片段：用户意图字段必须相等（决胜时钟不由 wire 传，见上面的专门测试）。
    let mut expected_clips = clips.clone();
    expected_clips.sort_by(|a, b| a.clip_id.cmp(&b.clip_id));
    for (restored, expected) in restored_clips.iter().zip(&expected_clips) {
        assert_eq!(restored.clip_id, expected.clip_id);
        assert_eq!(restored.track_id, expected.track_id);
        assert_eq!(restored.asset_id, expected.asset_id);
        assert_eq!(restored.source_in, expected.source_in);
        assert_eq!(restored.source_out, expected.source_out);
        assert_eq!(restored.anchor, expected.anchor);
    }
}

/// 往骨架里插一条片段（走真实的 op 通路，不是手改状态）。
///
/// 用 op 而不是直接改 `timeline.clips`：手改会绕过 `apply_insert` 建立的
/// `order_clock` 等状态，那样测出来的片段形状**不是生产里会出现的形状**。
fn insert_one_clip(store: &mut TimelineStore, clip_id: &str) {
    let clip = Clip {
        clip_id: clip_id.to_string(),
        track_id: "track-video-1".to_string(),
        asset_id: "sha256:feedface".to_string(),
        source_in: Rational::ZERO,
        source_out: Rational::micros(3_000_000),
        anchor: Anchor::tail(),
        order_clock: None,
        place_clock: None,
        start: Rational::ZERO,
        cut_clock: None,
        properties: Vec::new(),
        tombstone: None,
    };
    let op = Op {
        // opId 必须由持有逻辑时钟的 `TimelineStore` 分配，不能自己拼
        // （自己拼会与既有 op 撞 `(actor, seq)`，被幂等层静默丢弃）。
        id: store.next_op_id(),
        room_id: "room-1".to_string(),
        deps: Vec::new(),
        model_version: store.timeline.project.model_version.clone(),
        kind: Operation::InsertClip(Box::new(InsertClipOp {
            clip,
            anchor: Anchor::tail(),
            on_anchor_deleted: DeletePolicy::Recycle,
        })),
    };
    let _ = store.apply(&op);
    assert!(
        store.timeline.clips.contains_key(clip_id),
        "插入之后片段必须在时间线里（否则测试等于没测）"
    );
}

/// 快照编码必须**逐字节确定**（同输入两次相同）。
///
/// 两端的 `BTreeMap` 迭代序本来就相同，但"本来就相同"不是不变量 ——
/// 一旦有人换成 `HashMap`，这条测试会立刻发现。
#[test]
fn snapshot_encoding_is_byte_deterministic() {
    let store = draftlink_model::skeleton_timeline("alice");
    let tracks: Vec<Track> = store.timeline.tracks.values().cloned().collect();
    let clips: Vec<Clip> = store.timeline.clips.values().cloned().collect();

    let a = snapshot_to_wire(&store.timeline.project, &tracks, &clips, &[]).encode_to_vec();
    let b = snapshot_to_wire(&store.timeline.project, &tracks, &clips, &[]).encode_to_vec();
    assert_eq!(a, b, "同一份快照两次编码必须逐字节相同");

    // 传入顺序被打乱也必须编出同样的字节（内部先排序）。
    let mut shuffled_tracks = tracks.clone();
    shuffled_tracks.reverse();
    let mut shuffled_clips = clips.clone();
    shuffled_clips.reverse();
    let c = snapshot_to_wire(
        &store.timeline.project,
        &shuffled_tracks,
        &shuffled_clips,
        &[],
    )
    .encode_to_vec();
    assert_eq!(
        a, c,
        "传入顺序不得影响字节 —— 否则两端各自的迭代序会让快照不可比"
    );
}

/// **补发分页的截断标志必须**逐字节**过线**（CHG-2026-001 / 协议 0.2.0）。
///
/// # 为什么这条属于线格式层
///
/// `has_more` 是"这只是第一页，别停下来"的**唯一**依据。它一旦在编解码里被吞掉
/// （默认成 `false`），客户端会把半份历史当成全部 —— 而那是**静默**的：
/// 状态看起来收敛、没有任何错误，只是少了一批编辑。§5.2 意义上最贵的一类形态。
///
/// 因此这里**两个方向**都要钉：`true` 不能被编成 `false`，`false` 也不能被编成 `true`
///（后者会让客户端无谓地多拉一轮，虽不致命，但同样是语义漂移）。
#[test]
fn backfill_has_more_survives_the_wire_in_both_directions() {
    for flag in [true, false] {
        let local = crate::message::JoinRoomResponse {
            room_id: "room-1".to_string(),
            protocol_version: "0.2.0".to_string(),
            snapshot: draftlink_model::Project::empty("proj-wire", "线格式测试"),
            recent_ops: Vec::new(),
            has_more: flag,
            supports_presence: false,
            refused_reason: String::new(),
        };
        let wire = join_response_to_wire(&local, project_to_wire(&local.snapshot));
        assert_eq!(wire.has_more, flag, "JoinRoomResponse.has_more 编码丢失");
        let bytes = encode(&wire);
        let decoded: v1::JoinRoomResponse =
            decode(&bytes).unwrap_or_else(|e| unreachable!("解码失败：{e}"));
        let (back, _, _, _) =
            join_response_from_wire(&decoded).unwrap_or_else(|e| unreachable!("转换失败：{e}"));
        assert_eq!(
            back.has_more, flag,
            "JoinRoomResponse.has_more 过了字节之后变了 —— 客户端会因此把半份历史当成全部"
        );

        let pull = crate::message::PullOpsResponse {
            ops: Vec::new(),
            server_clock: Vec::new(),
            has_more: flag,
        };
        let pull_bytes = encode(&pull_response_to_wire(&pull));
        let pull_wire: v1::PullOpsResponse =
            decode(&pull_bytes).unwrap_or_else(|e| unreachable!("解码失败：{e}"));
        let pull_back =
            pull_response_from_wire(&pull_wire).unwrap_or_else(|e| unreachable!("转换失败：{e}"));
        assert_eq!(
            pull_back.has_more, flag,
            "PullOpsResponse.has_more 过了字节之后变了"
        );
    }
}

/// **Presence 载荷往返**（WS2-03）：`Cursor` 的可选字段四方向都保真。
///
/// # 为什么这组转换此前根本不存在（值得记一笔）
///
/// `proto/draftlink/timeline.proto` 的 `Cursor` 与 `op.proto` 的 `PresenceFrame`
/// 从阶段 0 起就在契约里，但**没有任何代码把它们接到线格式** ——
/// 也就是"契约里有、实际到不了对端"。这与 G-51（wire 契约有名无实）是同一类形态，
/// 只不过那一处已经修好，这一处一直没人走到。
///
/// 判据的重点是 `focus_track_kind` / `focus_track_id` / `at` 这三个**可选**字段：
/// proto3 没有"缺失"这个概念（枚举默认 0、字符串默认空串），因此空串 ⇄ `None` 的
/// 约定必须在**四个方向**都一致（K-02）。少了任何一边，"没聚焦"与"聚焦到空 id"
/// 就会变成两个不同状态 —— 而它们本来就该是同一个。
#[test]
fn presence_payload_round_trips_through_bytes() {
    // ① 全字段齐全的光标。
    let full = crate::message::Cursor {
        actor: "alice".to_string(),
        focus_track_kind: Some(TrackKind::Sequence),
        focus_track_id: Some("track-video-1".to_string()),
        playhead: Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367)),
        at: Some(clock(7, "alice", 3)),
    };
    let frame = crate::message::PresenceFrame {
        room_id: "room-1".to_string(),
        cursor: full.clone(),
        sent_at_unix_ms: 1_768_487_400_000,
    };
    let bytes = encode(&presence_frame_to_wire(&frame));
    let decoded: v1::PresenceFrame = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let back = presence_frame_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        back, frame,
        "PresenceFrame 过字节必须逐字段不变（含除不尽的一帧 100100/3）"
    );

    // ② 可选字段全为 `None` 的光标：空串必须还原成 `None`（而不是 `Some(\"\")`）。
    let bare = crate::message::Cursor {
        actor: "bob".to_string(),
        focus_track_kind: None,
        focus_track_id: None,
        playhead: Rational::ZERO,
        at: None,
    };
    let bare_wire: v1::Cursor =
        decode(&encode(&cursor_to_wire(&bare))).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        bare_wire.focus_track_id, "",
        "空串是 proto3 表达「没有」的方式"
    );
    let bare_back = cursor_from_wire(&bare_wire).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        bare_back, bare,
        "四个方向都必须把空串与 None 视为同一个状态（K-02）"
    );

    // ③ 缺 `playhead` 必须报错而不是取默认值（0 是一个**合法**位置，
    //    凭空补 0 会让"没有位置"伪装成"位置在开头"）。
    let mut missing_playhead: v1::Cursor =
        decode(&encode(&cursor_to_wire(&bare))).unwrap_or_else(|e| unreachable!("{e}"));
    missing_playhead.playhead = None;
    assert!(
        cursor_from_wire(&missing_playhead).is_err(),
        "Cursor.playhead 缺失时必须报错"
    );

    // ④ 空 `actor` 必须报错：presence 按 actor 索引，无归属的光标无处安放。
    let mut anonymous: v1::Cursor =
        decode(&encode(&cursor_to_wire(&bare))).unwrap_or_else(|e| unreachable!("{e}"));
    anonymous.actor = String::new();
    assert!(
        cursor_from_wire(&anonymous).is_err(),
        "Cursor.actor 为空时必须报错"
    );

    // ⑤ 缺 `cursor` 的 presence 帧必须报错（没有光标就没有可广播的内容）。
    let mut headless: v1::PresenceFrame = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    headless.cursor = None;
    assert!(
        presence_frame_from_wire(&headless).is_err(),
        "PresenceFrame.cursor 缺失时必须报错"
    );
}

/// 泛型编解码通路（`encode` / `decode`）在真实消息上可用。
#[test]
fn generic_encode_decode_works_on_real_messages() {
    let request = v1::PullOpsRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        have: vec![v1::LogicalClock {
            lamport: 4,
            actor: "bob".to_string(),
            seq: 2,
        }],
    };
    let bytes = encode(&request);
    let back: v1::PullOpsRequest = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, request, "通用编解码必须往返一致");

    // 垃圾字节必须报传输错误，而不是给一个默认消息。
    assert!(decode::<v1::PullOpsRequest>(&[0xFF; 8]).is_err());
}

/// **Presence 请求/应答过字节**（CHG-2026-002 / 协议 0.3.0）。
///
/// # 为什么这一对消息也必须过字节才敢说"能用"
///
/// 它们是 presence 从"进程内通道"变成"跨进程通道"时**唯一新增的载荷**。
/// 只在进程内传结构体的测试无法回答"过字节之后还一样吗" —— 而这一对消息里
/// 恰好有本仓最容易出错的三样东西：一个除不尽的 `Rational`（`100100/3` 微秒）、
/// 一个**可选**的观测时钟（K-02 的空串 ⇄ `None`）、以及一个**可以为空**的
/// `frames` 列表（只收不发的观察者）。
#[test]
fn presence_request_and_response_round_trip_through_bytes() {
    let cursor = crate::message::Cursor {
        actor: "alice".to_string(),
        focus_track_kind: Some(TrackKind::Sequence),
        focus_track_id: Some("track-video-1".to_string()),
        // 29.97fps 的一帧：除不尽，任何"转成浮点再转回来"的做法都会在这里露馅。
        playhead: Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367)),
        at: None,
    };
    let frame = crate::message::PresenceFrame {
        room_id: "room-1".to_string(),
        cursor,
        sent_at_unix_ms: 1_768_487_400_000,
    };

    let request = crate::message::PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "alice".to_string(),
        frames: vec![frame.clone()],
    };
    let bytes = encode(&presence_request_to_wire(&request));
    let decoded: v1::PresenceUpdateRequest = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let back = presence_request_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back, request, "PresenceUpdateRequest 过字节必须逐字段不变");

    // 只收不发：`frames` 为空是**合法**输入，不能被"缺字段"这类错误拦下。
    let poll = crate::message::PresenceUpdateRequest {
        room_id: "room-1".to_string(),
        actor: "observer".to_string(),
        frames: Vec::new(),
    };
    let bytes = encode(&presence_request_to_wire(&poll));
    let decoded: v1::PresenceUpdateRequest = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        presence_request_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}")),
        poll,
        "空 frames = 纯轮询（只读观察者），必须是合法请求"
    );

    let response = crate::message::PresenceUpdateResponse {
        frames: vec![frame.clone(), {
            let mut other = frame.clone();
            other.cursor.actor = "bob".to_string();
            other
        }],
    };
    let bytes = encode(&presence_response_to_wire(&response));
    let decoded: v1::PresenceUpdateResponse =
        decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let back = presence_response_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        back, response,
        "PresenceUpdateResponse 过字节必须逐字段不变"
    );
    assert_eq!(
        back.frames.first().map(|f| f.cursor.playhead),
        Some(Rational::new(100_100, 3).unwrap_or(Rational::micros(33_367))),
        "非整数帧率的播放头必须精确保住（presence 也不许漂移）"
    );
}

/// **能力位过字节，两个方向都不许漂**（CHG-2026-002）。
///
/// 这一位是本次变更里**唯一防事故**的字段，而它的失败模式**不对称**：
///
/// - 服务端支持、客户端却以为不支持 ⇒ 只是少了个功能（可接受）；
/// - 服务端**不支持**、客户端却以为支持 ⇒ 客户端会发标签 4，旧服务端判
///   "不认识的帧"并**终止连接** —— 用户看到的是"我连不上了"，而不是"光标不动"。
///
/// 因此判据必须钉住两个方向，尤其是 `false` **不能**被编成 `true`。
#[test]
fn join_supports_presence_survives_the_wire_in_both_directions() {
    for flag in [true, false] {
        let local = crate::message::JoinRoomResponse {
            room_id: "room-1".to_string(),
            protocol_version: "0.3.0".to_string(),
            snapshot: draftlink_model::Project::empty("proj-wire", "能力位测试"),
            recent_ops: Vec::new(),
            has_more: false,
            supports_presence: flag,
            refused_reason: String::new(),
        };
        let wire = join_response_to_wire(&local, project_to_wire(&local.snapshot));
        assert_eq!(
            wire.supports_presence, flag,
            "JoinRoomResponse.supports_presence 编码丢失"
        );
        let bytes = encode(&wire);
        let decoded: v1::JoinRoomResponse =
            decode(&bytes).unwrap_or_else(|e| unreachable!("解码失败：{e}"));
        let (back, _, _, _) =
            join_response_from_wire(&decoded).unwrap_or_else(|e| unreachable!("转换失败：{e}"));
        assert_eq!(
            back.supports_presence, flag,
            "能力位过字节后必须逐字不变（false 更是不能被编成 true —— \
             那会让新客户端对旧服务端发标签 4 而把连接打断）"
        );
    }
}

/// **旧服务端的响应（没有这个字段）⇒ 能力位是 `false`**（兼容性论证的落点）。
///
/// 兼容性不能靠"版本号字符串比大小"来论证：那是给人看的。真正的判据是
/// **行为**：把协议 0.2.0 时代的字节（不含字段 6）解出来，客户端必须得出
/// "不支持" —— 于是它一个标签 4 都不会发。
#[test]
fn a_join_response_without_the_capability_field_reads_as_unsupported() {
    // 造一份"旧服务端"会发的响应：只填 0.2.0 时代就有的字段。
    let old = v1::JoinRoomResponse {
        room_id: "room-1".to_string(),
        protocol_version: "0.2.0".to_string(),
        snapshot: Some(project_to_wire(&draftlink_model::Project::empty(
            "proj-wire",
            "旧服务端",
        ))),
        recent_ops: Vec::new(),
        has_more: false,
        // 旧服务端根本不知道这个字段，prost 解出来就是缺省值。
        supports_presence: false,
        // 同理：0.6.0 才有的字段，旧服务端也不带 ⇒ 缺省空串（= 没有拒绝）。
        refused_reason: String::new(),
    };
    let bytes = encode(&old);
    let decoded: v1::JoinRoomResponse = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let (back, _, _, _) = join_response_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        !back.supports_presence,
        "旧服务端（不带字段 6）必须被读成「不支持 presence」——\
         客户端据此不发标签 4，这条连接因此不会被旧服务端终止"
    );
    assert!(
        back.refused_reason.is_empty(),
        "旧服务端不带字段 7 ⇒ 必须读成「没有被拒」（否则新客户端会把正常的加入当成被拒）"
    );
}

/// **入室被拒的理由过 bytes 逐字不变**，而且**不需要快照**（CHG-2026-007）。
///
/// # 两个方向都要钉
///
/// ① 理由非空时必须原样到达 —— 少一个字用户就少一条线索；
/// ② 被拒的响应**没有快照**，而正常响应**必须有快照**：如果解码把"缺快照"一律
/// 当成错误，被拒的用户会收到"服务端响应不完整"（与真实原因无关的诊断）；
/// 如果反过来把"缺快照"一律当成被拒，正常的加入会被误判（那是灾难性的）。
#[test]
fn a_refused_join_carries_its_reason_over_the_wire_without_a_snapshot() {
    let reason = "actor `alice` 的身份凭证不正确 —— 请与服务端部署方核对口令";
    let local = crate::message::JoinRoomResponse {
        room_id: "room-1".to_string(),
        protocol_version: "0.6.0".to_string(),
        // 占位工程（被拒时没有真实快照）。
        snapshot: draftlink_model::Project::empty("room-1", "（入室被拒，无快照）"),
        recent_ops: Vec::new(),
        has_more: false,
        supports_presence: false,
        refused_reason: reason.to_string(),
    };
    let wire = join_response_to_wire(&local, project_to_wire(&local.snapshot));
    assert_eq!(wire.refused_reason, reason);
    let bytes = encode(&wire);
    let decoded: v1::JoinRoomResponse = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));

    // ② 服务端侧真的**不带快照**也必须解得出来（"被拒"不能表现成"响应不完整"）。
    let mut stripped = decoded.clone();
    stripped.snapshot = None;
    let (back, tracks, clips, intents) =
        join_response_from_wire(&stripped).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(back.refused_reason, reason, "拒绝理由必须逐字到达");
    assert!(tracks.is_empty() && clips.is_empty() && intents.is_empty());

    // ① 正常响应（带快照、不带理由）仍然照常解出，且理由为空 ——
    //    "缺快照一律当被拒"与"有快照一律当没事"两种写反都会在这里露出来。
    let normal = crate::message::JoinRoomResponse {
        room_id: "room-1".to_string(),
        protocol_version: "0.6.0".to_string(),
        snapshot: draftlink_model::Project::empty("room-1", "正常加入"),
        recent_ops: Vec::new(),
        has_more: false,
        supports_presence: true,
        refused_reason: String::new(),
    };
    let normal_wire = join_response_to_wire(&normal, project_to_wire(&normal.snapshot));
    let normal_bytes = encode(&normal_wire);
    let normal_decoded: v1::JoinRoomResponse =
        decode(&normal_bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let (ok, _, _, _) =
        join_response_from_wire(&normal_decoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(ok.refused_reason.is_empty(), "正常响应不许被读成被拒");
    assert_eq!(ok.room_id, "room-1");
    assert!(ok.supports_presence, "正常响应里的能力位必须保留");
}

// ---------------------------------------------------------------------------
// 效果意图（CHG-2026-006，协议 0.5.0）
// ---------------------------------------------------------------------------

/// 两条新 op **字节级往返逐字段保真**，且未知种类原样穿过。
///
/// 为什么"未知种类原样穿过"值得一条判据：它是这次契约变更的**核心纪律** ——
/// 效果意图的种类是开放集合，把"不认识的种类"当成错误或默认值，就等于
/// 让两个人在同一条时间线上一个看得到、一个看不到。
#[test]
fn effect_intent_ops_round_trip_byte_for_byte_and_keep_unknown_kinds() {
    let intent = draftlink_model::EffectIntent {
        intent_id: "i-1".to_string(),
        // 一个"今天还不存在"的种类：必须原样保留。
        kind: "某个未来的新效果".to_string(),
        label: "这里要一个卡点转场".to_string(),
        at: draftlink_model::Rational::micros(1_234_567),
        // 除不尽的一帧（60fps = 50000/3 微秒）：时间量必须精确保真。
        duration: draftlink_model::Rational::new(50_000, 3)
            .unwrap_or_else(|| unreachable!("50000/3 是合法有理数")),
        track_id: Some("track-video-1".to_string()),
        last_write: Some(draftlink_model::LogicalClock::new(7, "alice", 3)),
    };
    let set =
        draftlink_model::Operation::SetEffectIntent(Box::new(draftlink_model::SetEffectIntentOp {
            intent: intent.clone(),
        }));
    let bytes = encode(&op_to_wire(&draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(7, "alice", 3)),
        "room-1",
        "0.1.0",
        set,
    )));
    let decoded: v1::Op = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let back = op_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    match &back.kind {
        draftlink_model::Operation::SetEffectIntent(payload) => {
            assert_eq!(payload.intent.intent_id, intent.intent_id);
            assert_eq!(
                payload.intent.kind, intent.kind,
                "未知种类必须原样穿过（不许报错、不许改写）"
            );
            assert_eq!(payload.intent.label, intent.label);
            assert_eq!(payload.intent.at, intent.at);
            assert_eq!(
                payload.intent.duration, intent.duration,
                "除不尽的一帧必须精确"
            );
            assert_eq!(payload.intent.track_id, intent.track_id);
            assert_eq!(payload.intent.last_write, intent.last_write);
        }
        other => unreachable!("必须是 SetEffectIntent，实际 {other:?}"),
    }

    // 删除：同样往返保真。
    let remove =
        draftlink_model::Operation::RemoveEffectIntent(draftlink_model::RemoveEffectIntentOp {
            intent_id: "i-1".to_string(),
        });
    let bytes = encode(&op_to_wire(&draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(8, "alice", 4)),
        "room-1",
        "0.1.0",
        remove,
    )));
    let decoded: v1::Op = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    match op_from_wire(&decoded)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .kind
    {
        draftlink_model::Operation::RemoveEffectIntent(payload) => {
            assert_eq!(payload.intent_id, "i-1");
        }
        other => unreachable!("必须是 RemoveEffectIntent，实际 {other:?}"),
    }

    // JSON 落盘形态（`.dlproj` / IPC 用的那一条路）也必须往返保真。
    let json = crate::op_json::op_to_json(&back);
    let restored =
        crate::op_json::op_from_json(&json).unwrap_or_else(|e| unreachable!("JSON 往返：{e}"));
    assert_eq!(restored, back, "op JSON 必须逐字段往返");
    // 快照里也带意图（新客户端靠它建状态）。
    let wire_snapshot = snapshot_to_wire(
        &draftlink_model::Project::empty("proj-wire", "意图快照"),
        &[],
        &[],
        std::slice::from_ref(&intent),
    );
    let (_, _, _, intents) =
        snapshot_from_wire(&wire_snapshot).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(intents.len(), 1);
    assert_eq!(
        intents.first().map(|i| i.kind.clone()),
        Some("某个未来的新效果".to_string())
    );
    // 缺 `at` / `duration` 的记录必须报错（不许凭空补一个位置）。
    let broken = v1::EffectIntent {
        intent_id: "i-2".to_string(),
        kind: "卡点转场".to_string(),
        label: String::new(),
        at: None,
        duration: None,
        track_id: String::new(),
        last_write: None,
    };
    let err = match effect_intent_from_wire(&broken) {
        Ok(_) => unreachable!("缺位置必须报错"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("at"), "{err}");
}

// ---------------------------------------------------------------------------
// 批注（CHG-2026-008，协议 0.7.0）
// ---------------------------------------------------------------------------

/// 两种批注 op **字节级往返逐字段保真**（含除不尽的时长与"挂靠片段"）。
///
/// 这条判据守的是"批注意见不能在路上被改写"：批注是**人写的话**，
/// 换个字、丢个 `resolved` 位，用户看到的就是别人没说过的话。
#[test]
fn comment_ops_round_trip_byte_for_byte() {
    let comment = draftlink_model::Comment {
        comment_id: "c-1".to_string(),
        // 中文 + 标点：UTF-8 多字节必须在 bytes 上原样往返。
        text: "这一段留白太长了吧？剪掉 0.3 秒。".to_string(),
        at: draftlink_model::Rational::micros(1_234_567),
        // 除不尽的一帧（60fps = 50000/3 微秒）。
        duration: draftlink_model::Rational::new(50_000, 3)
            .unwrap_or_else(|| unreachable!("50000/3 是合法有理数")),
        clip_id: Some("clip-7".to_string()),
        resolved: true,
        last_write: Some(draftlink_model::LogicalClock::new(9, "carol", 2)),
    };
    let set = draftlink_model::Operation::SetComment(Box::new(draftlink_model::SetCommentOp {
        comment: comment.clone(),
    }));
    let bytes = encode(&op_to_wire(&draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(9, "carol", 2)),
        "room-1",
        "0.1.0",
        set,
    )));
    let decoded: v1::Op = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let back = op_from_wire(&decoded).unwrap_or_else(|e| unreachable!("{e}"));
    match &back.kind {
        draftlink_model::Operation::SetComment(payload) => {
            assert_eq!(payload.comment.comment_id, comment.comment_id);
            assert_eq!(payload.comment.text, comment.text, "正文必须逐字保真");
            assert_eq!(payload.comment.at, comment.at);
            assert_eq!(
                payload.comment.duration, comment.duration,
                "除不尽的一帧必须精确"
            );
            assert_eq!(payload.comment.clip_id, comment.clip_id);
            assert!(payload.comment.resolved, "待办态必须原样过线");
            assert_eq!(payload.comment.last_write, comment.last_write);
        }
        other => unreachable!("必须是 SetComment，实际 {other:?}"),
    }

    // 删除：同样往返保真。
    let remove = draftlink_model::Operation::RemoveComment(draftlink_model::RemoveCommentOp {
        comment_id: "c-1".to_string(),
    });
    let bytes = encode(&op_to_wire(&draftlink_model::envelope(
        draftlink_model::OpId::new(draftlink_model::LogicalClock::new(10, "carol", 3)),
        "room-1",
        "0.1.0",
        remove,
    )));
    let decoded: v1::Op = decode(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    match op_from_wire(&decoded)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .kind
    {
        draftlink_model::Operation::RemoveComment(payload) => {
            assert_eq!(payload.comment_id, "c-1");
        }
        other => unreachable!("必须是 RemoveComment，实际 {other:?}"),
    }

    // JSON 落盘形态（`.dlproj` / IPC 用的那一条路）也必须往返保真。
    let json = crate::op_json::op_to_json(&back);
    let restored =
        crate::op_json::op_from_json(&json).unwrap_or_else(|e| unreachable!("JSON 往返：{e}"));
    assert_eq!(restored, back, "op JSON 必须逐字段往返");

    // 缺 `at` / `duration` 的记录必须报错（不许凭空补一个位置）。
    let broken = v1::Comment {
        comment_id: "c-2".to_string(),
        text: "缺位置".to_string(),
        at: None,
        duration: None,
        clip_id: String::new(),
        resolved: false,
        last_write: None,
    };
    let err = match comment_from_wire(&broken) {
        Ok(_) => unreachable!("缺位置必须报错"),
        Err(err) => err,
    };
    assert!(err.to_string().contains("at"), "{err}");
}
