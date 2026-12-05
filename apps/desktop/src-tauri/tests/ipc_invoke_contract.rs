//! 前端 ↔ 外壳的**真实 IPC 派发**判据（G-88）。
//!
//! # 为什么需要这一层（它补的是哪一段）
//!
//! G-84 把效果意图的入口做完了，G-88 记的是"前端与外壳之间没有桥"。桥写出来之后，
//! 还有一件事**只有这一层能证明**：前端那些**字符串**（命令名、参数键）在 Tauri 的
//! 真实派发里到底认不认。
//!
//! 为什么不能靠面板的 vitest 判据：那边的 `invoke` 是我们自己写的假函数 ——
//! 它当然接受任何键。而 Tauri v2 的规则是"Rust 形参 `at_us` 在 JS 里必须写成 `atUs`"
//! （`tauri-macros` 默认 `ArgumentCase::Camel`，把标识符转成 lowerCamelCase 再作为
//! payload 的键去 `v.get(key)`）。写成 `at_us` 的后果是运行时一句
//! `invalid args ... missing required key atUs` —— 而那要**在真实窗口里点一下**才会出现。
//!
//! 本文件用 `tauri::test` 的假运行时把这条链路真的跑一遍：**没有窗口、没有事件循环**，
//! 但走的是 `#[tauri::command]` + `generate_handler!` 的**同一份**生成代码
//! （`draftlink_ipc_handler!()` 就是 `main.rs` 用的那个宏）。
//!
//! # 这里判的与不判的（诚实边界）
//!
//! - **判**：命令名可达、参数键的形状（camelCase）、`Option` 可省、返回值是那串 JSON 文本、
//!   以及"标一条 → 立刻在清单里看得见"这条链路里**每条字段名**都是前端解析器要求的那几个。
//! - **不判**：像素与真实 webview（那要真窗口，属 G-48 的人机验证）。
//!   也就是说本文件把"真实窗口里点一下"缩到只剩"渲染与点击"两件事。
//!
//! 追踪条目：WS5、WS4-03、G-84、G-88。

// 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"（与 `ipc.rs` 的测试模块同一条）。
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Mutex;

use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::WebviewWindow;

/// 造一个挂着**真实命令处理器**的假外壳。
///
/// 两个刻意的选择：
/// - `manage(Mutex::new(ShellState::new(..)))`：`main.rs` 是在 `setup` 里 manage 的，
///   而 `setup` 只在 `app.run` 时执行（这里不跑事件循环）⇒ 状态必须在这里显式挂上，
///   否则会得到 "state not managed for field `state`" 而不是我们要判的东西。
/// - `noop_assets()`：不加载任何前端产物 —— 这一层判的是 IPC，不是页面。
fn shell_app() -> tauri::App<tauri::test::MockRuntime> {
    mock_builder()
        .manage(Mutex::new(draftlink_desktop::ShellState::new(
            "local-actor",
        )))
        .invoke_handler(draftlink_desktop::draftlink_ipc_handler!())
        .build(mock_context(noop_assets()))
        .expect("假外壳应当能建起来（没有窗口、没有事件循环）")
}

fn webview(app: &tauri::App<tauri::test::MockRuntime>) -> WebviewWindow<tauri::test::MockRuntime> {
    tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
        .build()
        .expect("假窗口应当能建起来")
}

/// 构造一次 IPC 调用。
///
/// `url` 必须是**本地来源**：Tauri 会按平台判定"这次调用是不是来自本地页面"，
/// 判成非本地就在命令到达之前挡掉（那看起来像命令不存在）。
/// 平台约定与 tauri 自己的测试一致：Windows/Android 用 `http://tauri.localhost`，
/// 其它平台用 `tauri://localhost` —— 写死一个平台的那种写法会在另一个平台的门禁上红。
fn request(cmd: &str, body: serde_json::Value) -> InvokeRequest {
    #[cfg(any(windows, target_os = "android"))]
    const LOCAL_ORIGIN: &str = "http://tauri.localhost";
    #[cfg(not(any(windows, target_os = "android")))]
    const LOCAL_ORIGIN: &str = "tauri://localhost";
    InvokeRequest {
        cmd: cmd.to_string(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: LOCAL_ORIGIN.parse().expect("这个 URL 是常量，必须能解析"),
        body: InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_string(),
    }
}

/// 调一条命令并把它返回的 **JSON 文本**取出来（外壳的命令统一返回 `Result<String, String>`）。
fn invoke_text(
    webview: &WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: serde_json::Value,
) -> Result<String, serde_json::Value> {
    let response = get_ipc_response(webview, request(cmd, body))?;
    response
        .deserialize::<String>()
        .map_err(|error| serde_json::Value::String(error.to_string()))
}

/// **前端实际发的那一份 payload**（与 `packages/ui/src/shell/shellContract.ts` 逐键一致）。
///
/// 刻意写成字面量而不是由某个函数推导：这份字面量就是"前端会发什么"的**声明**，
/// 它变了就该有人来改这里 —— 而 `scripts/check-ui-shell-contract.mjs` 会比对两端的键名。
fn annotate_payload() -> serde_json::Value {
    serde_json::json!({
        "intentId": "intent-1",
        "kind": "transition",
        "label": "淡入淡出",
        "atUs": 1_250_000,
        "durationUs": 500_000,
        "trackId": "track-video-1",
    })
}

#[test]
fn the_front_end_payload_reaches_the_real_handler() {
    let app = shell_app();
    let window = webview(&app);
    let op_text = invoke_text(&window, "build_set_effect_intent_op", annotate_payload())
        .expect("前端那份 payload 必须被真实处理器接受");
    // 返回的是 op 的 JSON 文本（前端把它交回 `apply_op`），内容里必须有我们标的那条。
    assert!(
        op_text.contains("intent-1"),
        "op 文本里应当有意图 id：{op_text}"
    );
    assert!(
        op_text.contains("transition"),
        "op 文本里应当有效果种类：{op_text}"
    );
}

#[test]
fn annotating_then_listing_shows_exactly_the_fields_the_front_end_demands() {
    let app = shell_app();
    let window = webview(&app);
    invoke_text(&window, "build_set_effect_intent_op", annotate_payload())
        .expect("标注应当被接受（本机角色是主持人）");

    let listing =
        invoke_text(&window, "effect_intents", serde_json::json!({})).expect("清单命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&listing).expect("清单必须是 JSON");

    // `packages/ui/src/effects/effectIntents.ts` 的解析器**要求**这 8 个字段全在，
    // 少一个就在界面上抛错。这里逐条对：两端说的必须是同一件事。
    let items = parsed
        .get("intents")
        .and_then(|value| value.as_array())
        .expect("清单必须有 intents 数组");
    assert_eq!(items.len(), 1, "刚标完就应当在清单里看得见：{listing}");
    let first = items.first().expect("上面刚断言过有一条");
    for key in [
        "intent_id",
        "kind",
        "label",
        "at_us",
        "duration_us",
        "track_hint",
        "draft_segment_name",
        "moment_extended",
    ] {
        assert!(
            first.get(key).is_some(),
            "清单每条必须有 `{key}`（前端解析器缺它就报错）：{listing}"
        );
    }
    assert_eq!(
        first.get("intent_id").and_then(|v| v.as_str()),
        Some("intent-1")
    );
    assert_eq!(first.get("at_us").and_then(|v| v.as_i64()), Some(1_250_000));
    assert_eq!(
        first.get("duration_us").and_then(|v| v.as_i64()),
        Some(500_000)
    );
    assert_eq!(
        first.get("track_hint").and_then(|v| v.as_str()),
        Some("track-video-1")
    );
    // "投到剪映里会写成什么名字"必须由外壳给出（前端自己拼就是第二份真相）。
    assert!(
        first
            .get("draft_segment_name")
            .and_then(|v| v.as_str())
            .is_some_and(|name| name.contains("【效果意图】transition")),
        "占位片段名必须来自投影器：{listing}"
    );
    assert_eq!(parsed.get("count").and_then(|v| v.as_i64()), Some(1));
}

#[test]
fn the_remove_command_takes_the_id_the_front_end_sends() {
    let app = shell_app();
    let window = webview(&app);
    invoke_text(
        &window,
        "build_remove_effect_intent_op",
        serde_json::json!({ "intentId": "intent-1" }),
    )
    .expect("删除命令必须接受前端的 intentId");
}

/// **这一条是"为什么键必须是 camelCase"的判据**（G-88 的核心风险）。
///
/// 它把 Tauri 的规则钉在门禁里：把前端改成 `at_us` / `intent_id` 会被真实派发拒掉，
/// 而不是"看起来发了、其实没发"。错误文本是原样断言 —— 将来规则变了，这里会红，
/// 而红的正好是"要有人去看一眼"的那一条。
#[test]
fn snake_case_keys_are_rejected_with_the_reason_that_proves_the_rule() {
    let app = shell_app();
    let window = webview(&app);
    let error = invoke_text(
        &window,
        "build_set_effect_intent_op",
        serde_json::json!({
            "intent_id": "intent-1",
            "kind": "transition",
            "label": "淡入淡出",
            "at_us": 1_250_000,
            "duration_us": 500_000,
            "track_id": "track-video-1",
        }),
    )
    .expect_err("snake_case 的键必须被拒（Tauri v2 默认 camelCase）");
    assert_eq!(
        error,
        serde_json::json!(
            "invalid args `intentId` for command `build_set_effect_intent_op`: \
             command build_set_effect_intent_op missing required key intentId"
        ),
        "拒绝理由要原样钉住（它是「键写错了」这件事唯一的可见证据）"
    );
}

/// 命令名写错时的真实后果（**B-75** 的形态：声明了但没注册 / 名字写歪）。
///
/// `scripts/check-ui-shell-contract.mjs` 拦的就是这一条：让它在门禁里红，
/// 而不是在真实窗口里变成一句 `not found`。
#[test]
fn an_unregistered_command_name_fails_at_runtime_not_at_compile_time() {
    let app = shell_app();
    let window = webview(&app);
    let error = invoke_text(&window, "effect_intents_v2", serde_json::json!({}))
        .expect_err("没注册的命令必须失败");
    assert!(
        error
            .as_str()
            .is_some_and(|text| text.contains("effect_intents_v2")),
        "错误里必须点名那条命令：{error}"
    );
}

/// `Option<String>` 的参数**可以整条省略**（前端传 `null` 也行）—— 两条都验一次。
///
/// 这条不是理论问题：`track_hint` 为 `None` 表示"由效果师定"，
/// 而"省略"与"传 null"是两种前端写法，两种都得能用。
#[test]
fn the_optional_track_id_may_be_null_or_absent() {
    let app = shell_app();
    let window = webview(&app);
    let mut without_track = annotate_payload();
    without_track
        .as_object_mut()
        .expect("payload 是对象")
        .remove("trackId");
    invoke_text(&window, "build_set_effect_intent_op", without_track)
        .expect("省略 trackId 也必须被接受（Option 可以缺省）");
    let mut null_track = annotate_payload();
    null_track
        .as_object_mut()
        .expect("payload 是对象")
        .insert("trackId".to_string(), serde_json::Value::Null);
    invoke_text(&window, "build_set_effect_intent_op", null_track)
        .expect("trackId = null 也必须被接受");
}

/// G-79 的交付入口（第 75 轮）：**参数键**必须和前端发的那一个对上。
///
/// 这一条判的是"另存到别处"这个动作在**真实派发**里的第一个前提：键名。
/// 前端 `packages/ui/src/shell/anchorDelivery.ts` 发的是 `destDir`。
#[test]
fn the_anchor_delivery_command_takes_the_key_the_front_end_sends() {
    let app = shell_app();
    let window = webview(&app);

    // ① 键写错（snake_case）⇒ 原样的"缺键"错误，而不是一句"命令不存在"。
    let error = invoke_text(
        &window,
        "deliver_anchor_copy",
        serde_json::json!({ "dest_dir": "E:\\" }),
    )
    .expect_err("snake_case 的键必须被拒（Tauri v2 默认 camelCase）");
    assert_eq!(
        error,
        serde_json::json!(
            "invalid args `destDir` for command `deliver_anchor_copy`: \
             command deliver_anchor_copy missing required key destDir"
        ),
        "拒绝理由要原样钉住"
    );

    // ② 键对了 ⇒ 命令**可达**（说明它真的注册进了 `draftlink_ipc_handler!`），
    //    并且请求真的走到了外壳那一层（这里没有工程文件，于是得到那句可照做的拒绝）。
    let error = invoke_text(
        &window,
        "deliver_anchor_copy",
        serde_json::json!({ "destDir": "E:\\" }),
    )
    .expect_err("这个假外壳没有工程文件 ⇒ 必须拒绝，而不是交付一份空的保护");
    assert!(
        error
            .as_str()
            .is_some_and(|text| text.contains("工程还没落盘")),
        "拒绝理由必须是那句可照做的中文（而不是 Command … not found）：{error}"
    );
}

// ---------------------------------------------------------------------------
// 批注（G-86 的 ③ 第一块 / WS5-04；CHG-2026-008 的消费者）
// ---------------------------------------------------------------------------

/// **前端实际发的那一份 payload**（与 `shellContract.ts` 的 `setCommentArgs` 逐键一致）。
///
/// 与效果意图那份一样写成字面量：它就是"前端会发什么"的**声明**，
/// 两端键名的一致性由 `scripts/check-ui-shell-contract.mjs` 判。
fn comment_payload() -> serde_json::Value {
    serde_json::json!({
        "commentId": "c-1",
        "text": "这里再留半秒",
        "atUs": 1_250_000,
        "durationUs": 0,
        "clipId": "clip-7",
        "resolved": false,
    })
}

#[test]
fn the_comment_payload_reaches_the_real_handler_and_lists_the_fields_the_front_end_demands() {
    let app = shell_app();
    let window = webview(&app);
    let op_text = invoke_text(&window, "build_set_comment_op", comment_payload())
        .expect("前端那份 payload 必须被真实处理器接受");
    assert!(
        op_text.contains("c-1") && op_text.contains("这里再留半秒"),
        "op 文本里必须带批注 id 与正文：{op_text}"
    );

    let listing =
        invoke_text(&window, "comments", serde_json::json!({})).expect("清单命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&listing).expect("清单必须是 JSON");
    let items = parsed
        .get("comments")
        .and_then(|value| value.as_array())
        .expect("清单必须有 comments 数组");
    assert_eq!(items.len(), 1, "刚写完就应当在清单里看得见：{listing}");
    let first = items.first().expect("上面刚断言过有一条");
    // `packages/ui/src/comments/commentModel.ts` 的解析器**要求**这 7 个字段全在。
    for key in [
        "comment_id",
        "text",
        "at_us",
        "duration_us",
        "clip_id",
        "resolved",
        "author",
    ] {
        assert!(
            first.get(key).is_some(),
            "清单每条必须有 `{key}`（前端解析器缺它就报错）：{listing}"
        );
    }
    assert_eq!(
        first.get("comment_id").and_then(|v| v.as_str()),
        Some("c-1")
    );
    assert_eq!(
        first.get("text").and_then(|v| v.as_str()),
        Some("这里再留半秒")
    );
    assert_eq!(first.get("at_us").and_then(|v| v.as_i64()), Some(1_250_000));
    assert_eq!(first.get("duration_us").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(
        first.get("clip_id").and_then(|v| v.as_str()),
        Some("clip-7")
    );
    assert_eq!(first.get("resolved").and_then(|v| v.as_bool()), Some(false));
    // 作者 = 最后一次写入的 actor（模型里没有第二个 author 字段）。
    assert_eq!(
        first.get("author").and_then(|v| v.as_str()),
        Some("local-actor")
    );
    assert_eq!(parsed.get("count").and_then(|v| v.as_i64()), Some(1));
}

/// `Option<String>` 的参数**可以整条省略**（前端传 `null` 也行）—— 两条都验一次。
#[test]
fn the_comment_optional_clip_id_may_be_null_or_absent() {
    let app = shell_app();
    let window = webview(&app);
    let mut without_clip = comment_payload();
    without_clip
        .as_object_mut()
        .expect("payload 是对象")
        .remove("clipId");
    invoke_text(&window, "build_set_comment_op", without_clip)
        .expect("省略 clipId 也必须被接受（Option 可以缺省）");

    let mut null_clip = comment_payload();
    null_clip
        .as_object_mut()
        .expect("payload 是对象")
        .insert("clipId".to_string(), serde_json::Value::Null);
    invoke_text(&window, "build_set_comment_op", null_clip).expect("clipId 传 null 也必须被接受");
}

#[test]
fn the_remove_comment_command_takes_the_id_the_front_end_sends() {
    let app = shell_app();
    let window = webview(&app);
    invoke_text(
        &window,
        "build_remove_comment_op",
        serde_json::json!({ "commentId": "c-1" }),
    )
    .expect("删除命令必须接受前端的 commentId");
}

/// **键名必须是 camelCase** —— 与效果意图那条同一条规则，钉在批注上再验一次。
#[test]
fn snake_case_comment_keys_are_rejected_with_the_reason_that_proves_the_rule() {
    let app = shell_app();
    let window = webview(&app);
    let error = invoke_text(
        &window,
        "build_set_comment_op",
        serde_json::json!({
            "comment_id": "c-1",
            "text": "x",
            "at_us": 0,
            "duration_us": 0,
            "resolved": false,
        }),
    )
    .expect_err("snake_case 的键必须被拒（Tauri v2 默认 camelCase）");
    assert_eq!(
        error,
        serde_json::json!(
            "invalid args `commentId` for command `build_set_comment_op`: \
             command build_set_comment_op missing required key commentId"
        ),
        "拒绝理由要原样钉住（它是「键写错了」这件事唯一的可见证据）"
    );
}

// ---------------------------------------------------------------------------
// 时间线快照 + 段落归属（G-86 的 ③ 最后一块；第 89 轮）
// ---------------------------------------------------------------------------

/// `derive_snapshot` 的输出必须带齐**前端渲染一整条时间线**所需的字段。
///
/// 这一条与 `scripts/check-ui-shell-contract.mjs` 互补：脚本只判**入参**（命令名 + 参数键），
/// **出参字段名**只有这里判得了 —— 而"出参少了字段"在界面上的表现是
/// `undefined` / 空徽章，看起来像"还没有数据"而不是"两端没对齐"。
#[test]
fn the_timeline_snapshot_lists_the_fields_the_view_demands() {
    let app = shell_app();
    let window = webview(&app);
    let text = invoke_text(&window, "derive_snapshot", serde_json::json!({}))
        .expect("派生快照命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("快照必须是 JSON");

    // `packages/ui/src/shell/timelineView.ts` 的解析器要求这些字段全在。
    for key in [
        "project_id",
        "project_name",
        "model_version",
        "resolution_width",
        "resolution_height",
        "color_space",
        "frame_rate",
        "pending_intent_count",
        "tracks",
    ] {
        assert!(
            parsed.get(key).is_some(),
            "快照必须有 `{key}`（前端解析器缺它就报错）：{text}"
        );
    }
    assert_eq!(
        parsed.get("project_name").and_then(|v| v.as_str()),
        Some("纵切骨架")
    );
    // 帧率是有理数对象（**不许**是浮点秒）：前端要拿它做精确换算。
    let frame_rate = required(&parsed, "frame_rate");
    assert!(frame_rate.get("num").is_some() && frame_rate.get("den").is_some());

    let tracks = parsed
        .get("tracks")
        .and_then(|value| value.as_array())
        .expect("快照必须有 tracks 数组");
    assert!(!tracks.is_empty(), "骨架至少有两条轨道");
    let first = tracks.first().expect("上面刚断言过非空");
    for key in ["track_id", "kind", "index", "locked", "owner_hint", "spans"] {
        assert!(first.get(key).is_some(), "每条轨道必须有 `{key}`：{text}");
    }
    // 没有归属 = 空串（proto3 的 string 没有 presence；前端把它读成 undefined，
    // 于是"没有归属"不会被画成一个空徽章）。
    assert_eq!(
        first.get("owner_hint").and_then(|value| value.as_str()),
        Some(""),
        "骨架轨道没有段落归属，owner_hint 应当是空串：{text}"
    );
}

/// 设置段落归属：**参数键是 camelCase**，而且 op 被应用之后快照里真的看得见。
#[test]
fn the_segment_owner_command_takes_the_keys_the_front_end_sends_and_lands_in_the_snapshot() {
    let app = shell_app();
    let window = webview(&app);

    // ① 键写成 snake_case ⇒ 原样的"缺键"错误（不是一句"命令不存在"）。
    let error = invoke_text(
        &window,
        "build_set_track_owner_op",
        serde_json::json!({ "track_id": "track-video-1", "owner_hint": "小李" }),
    )
    .expect_err("snake_case 的键必须被拒（Tauri v2 默认 camelCase）");
    assert_eq!(
        error,
        serde_json::json!(
            "invalid args `trackId` for command `build_set_track_owner_op`: \
             command build_set_track_owner_op missing required key trackId"
        ),
        "拒绝理由要原样钉住"
    );

    // ② 键对了 ⇒ 拿到一条 op（由外壳分配 opId/时钟）。
    let op_text = invoke_text(
        &window,
        "build_set_track_owner_op",
        serde_json::json!({ "trackId": "track-video-1", "ownerHint": "小李" }),
    )
    .expect("前端的键必须被真实处理器接受");
    assert!(
        op_text.contains("小李") && op_text.contains("track-video-1"),
        "op 文本里必须带轨道与归属：{op_text}"
    );

    // ③ 把它应用（前端随后调 `apply_op`）⇒ 快照里看得见 —— 段落徽章读的就是这里。
    invoke_text(&window, "apply_op", serde_json::json!({ "op": op_text }))
        .expect("应用这条 op 必须成功");
    let snapshot = invoke_text(&window, "derive_snapshot", serde_json::json!({}))
        .expect("派生快照命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&snapshot).expect("快照必须是 JSON");
    let video = parsed
        .get("tracks")
        .and_then(|value| value.as_array())
        .and_then(|tracks| {
            tracks.iter().find(|track| {
                track.get("track_id").and_then(|v| v.as_str()) == Some("track-video-1")
            })
        })
        .expect("视频轨必须在快照里");
    assert_eq!(
        video.get("owner_hint").and_then(|value| value.as_str()),
        Some("小李"),
        "设置之后快照里必须能读到归属（否则徽章无从显示）：{snapshot}"
    );

    // ④ 省略 ownerHint = 清除归属（`Option` 可以整条缺省）。
    let cleared = invoke_text(
        &window,
        "build_set_track_owner_op",
        serde_json::json!({ "trackId": "track-video-1" }),
    )
    .expect("省略 ownerHint 也必须被接受（Option 可以缺省）");
    invoke_text(&window, "apply_op", serde_json::json!({ "op": cleared }))
        .expect("清除归属的 op 必须能应用");
    let after = invoke_text(&window, "derive_snapshot", serde_json::json!({}))
        .expect("派生快照命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&after).expect("快照必须是 JSON");
    let video = parsed
        .get("tracks")
        .and_then(|value| value.as_array())
        .and_then(|tracks| {
            tracks.iter().find(|track| {
                track.get("track_id").and_then(|v| v.as_str()) == Some("track-video-1")
            })
        })
        .expect("视频轨必须在快照里");
    assert_eq!(
        video.get("owner_hint").and_then(|value| value.as_str()),
        Some(""),
        "清除之后必须回到空串：{after}"
    );
}

/// 拼错轨道 id 时，拒绝理由必须**可照做**（点名那条 + 列出可用的）。
#[test]
fn an_unknown_track_for_the_segment_owner_is_refused_with_the_available_ids() {
    let app = shell_app();
    let window = webview(&app);
    let error = invoke_text(
        &window,
        "build_set_track_owner_op",
        serde_json::json!({ "trackId": "track-nope", "ownerHint": "小李" }),
    )
    .expect_err("不存在的轨道必须被拒绝（否则会存下一条没人看得见的归属）");
    let text = error.as_str().unwrap_or_default().to_string();
    assert!(text.contains("track-nope"), "理由必须点名那条轨道：{text}");
    assert!(
        text.contains("track-video-1"),
        "理由必须列出可用轨道（否则用户只能猜）：{text}"
    );
}

// ---------------------------------------------------------------------------
// 拖动/键盘编辑的提交通路（G-99；第 90 轮）
// ---------------------------------------------------------------------------

/// 把 op 文本应用到外壳状态里（前端随后做的事）。
fn apply(window: &WebviewWindow<tauri::test::MockRuntime>, op_text: &str) {
    invoke_text(window, "apply_op", serde_json::json!({ "op": op_text }))
        .expect("应用这条 op 必须成功");
}

#[test]
fn the_move_command_takes_the_placement_keys_the_front_end_sends() {
    let app = shell_app();
    let window = webview(&app);

    // ① 键写成 snake_case ⇒ 原样的"缺键"错误。
    let error = invoke_text(
        &window,
        "build_move_op",
        serde_json::json!({
            "clip_id": "c1",
            "to_track_id": "track-video-1",
            "to_start_us": 1_000_000,
        }),
    )
    .expect_err("snake_case 的键必须被拒（Tauri v2 默认 camelCase）");
    assert_eq!(
        error,
        serde_json::json!(
            "invalid args `clipId` for command `build_move_op`: \
             command build_move_op missing required key clipId"
        ),
        "拒绝理由要原样钉住"
    );

    // ② 序列型：锚点语义（这里给空锚 + before=true = 轨道头部）。
    let insert_video = invoke_text(
        &window,
        "build_insert_op",
        serde_json::json!({
            "clipId": "c1",
            "trackId": "track-video-1",
            "assetId": "sha256:c1",
            "sourceInUs": 0,
            "sourceOutUs": 1_000_000,
        }),
    )
    .expect("插入命令必须接受前端的键");
    apply(&window, &insert_video);
    let move_video = invoke_text(
        &window,
        "build_move_op",
        serde_json::json!({
            "clipId": "c1",
            "toTrackId": "track-video-1",
            "anchorClipId": "",
            "anchorBefore": true,
        }),
    )
    .expect("序列型移动（给锚点）必须被接受");
    apply(&window, &move_video);

    // ③ 时间型：起点语义。
    let insert_audio = invoke_text(
        &window,
        "build_insert_op",
        serde_json::json!({
            "clipId": "a1",
            "trackId": "track-audio-1",
            "assetId": "sha256:a1",
            "sourceInUs": 0,
            "sourceOutUs": 1_000_000,
        }),
    )
    .expect("插入到时间型轨道必须被接受");
    apply(&window, &insert_audio);
    let move_audio = invoke_text(
        &window,
        "build_move_op",
        serde_json::json!({
            "clipId": "a1",
            "toTrackId": "track-audio-1",
            "toStartUs": 1_500_000,
        }),
    )
    .expect("时间型移动（给起点）必须被接受");
    apply(&window, &move_audio);

    // ④ 快照里真的看得见：时间型片段落在 1.5s（位置是真相）。
    let snapshot = invoke_text(&window, "derive_snapshot", serde_json::json!({}))
        .expect("派生快照命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&snapshot).expect("快照必须是 JSON");
    let audio = parsed
        .get("tracks")
        .and_then(|value| value.as_array())
        .and_then(|tracks| {
            tracks.iter().find(|track| {
                track.get("track_id").and_then(|v| v.as_str()) == Some("track-audio-1")
            })
        })
        .expect("音频轨必须在快照里");
    let span = audio
        .get("spans")
        .and_then(|value| value.as_array())
        .and_then(|spans| {
            spans
                .iter()
                .find(|span| span.get("clip_id").and_then(|v| v.as_str()) == Some("a1"))
        })
        .expect("音频轨上必须有 a1");
    assert_eq!(
        span.get("start")
            .and_then(|start| start.get("num"))
            .and_then(|num| num.as_i64()),
        Some(1_500_000),
        "时间型移动必须改的是起点：{snapshot}"
    );

    // ⑤ 混用语义被拒绝，且理由可照做（点明轨道类型）。
    let error = invoke_text(
        &window,
        "build_move_op",
        serde_json::json!({
            "clipId": "c1",
            "toTrackId": "track-video-1",
            "toStartUs": 5,
        }),
    )
    .expect_err("序列型轨道给绝对起点必须被拒绝");
    assert!(
        error.as_str().is_some_and(|text| text.contains("序列型")),
        "理由必须点名轨道类型：{error}"
    );
}

// ---------------------------------------------------------------------------
// 治理状态通路 + 演示模式（G-86 的 ③ 剩余；第 88 轮）
// ---------------------------------------------------------------------------

/// 取一个**必填字段**（缺了就是断言失败并点名，而不是在一个看不出原因的索引上 panic）。
///
/// 为什么不用 `value["key"]`：`serde_json::Value` 的索引语法也会触发
/// `clippy::indexing_slicing`（本仓 `-D warnings` 下即失败）—— 用 `get` + 显式 `panic`
/// 才能让"缺字段"的失败信息指向字段名。
fn required<'a>(value: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("缺少字段 `{key}`：{value}"))
}

#[test]
fn the_governance_state_lists_the_six_capabilities_and_the_presentation_fields() {
    let app = shell_app();
    let window = webview(&app);
    let text = invoke_text(&window, "governance_state", serde_json::json!({}))
        .expect("治理状态命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("必须是 JSON");
    // 假外壳的默认身份 = 主持人（与生产默认一致）。
    assert_eq!(required(&parsed, "role").as_str(), Some("host"));
    assert!(required(&parsed, "role_label")
        .as_str()
        .is_some_and(|label| label.contains("主持人")));
    // 六列能力**逐列**都在（前端解析器缺任何一列就报错）。
    let capabilities = required(&parsed, "capabilities")
        .as_object()
        .expect("capabilities 必须是对象");
    for key in [
        "edit_structure",
        "edit_properties",
        "comment",
        "annotate_effect_intent",
        "freeze_and_project",
        "open_presentation",
    ] {
        assert!(
            capabilities
                .get(key)
                .and_then(|value| value.as_bool())
                .is_some(),
            "能力里必须有 `{key}`：{text}"
        );
    }
    // 演示模式默认关；只读态 false。
    let presentation = required(&parsed, "presentation");
    assert_eq!(
        presentation.get("active").and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        presentation.get("opened_by"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(
        parsed.get("read_only").and_then(|value| value.as_bool()),
        Some(false)
    );
}

#[test]
fn opening_the_presentation_turns_the_state_read_only_and_closing_restores_it() {
    let app = shell_app();
    let window = webview(&app);

    let opened = invoke_text(&window, "open_presentation", serde_json::json!({}))
        .expect("主持人可开演示模式");
    let parsed: serde_json::Value = serde_json::from_str(&opened).expect("必须是 JSON");
    let presentation = required(&parsed, "presentation");
    assert_eq!(
        presentation.get("active").and_then(|value| value.as_bool()),
        Some(true)
    );
    // 横幅必须写清状态与出口（一键盘退出、不隐藏出口）。
    let banner = presentation
        .get("banner")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        banner.contains("全员只读") && banner.contains("Esc"),
        "横幅要写清状态与出口：{banner}"
    );
    assert_eq!(
        presentation
            .get("opened_by")
            .and_then(|value| value.as_str()),
        Some("local-actor")
    );
    assert_eq!(
        parsed.get("read_only").and_then(|value| value.as_bool()),
        Some(true),
        "演示模式是全局只读（含主持人）"
    );

    let closed = invoke_text(&window, "close_presentation", serde_json::json!({}))
        .expect("退出必须成功（任何角色都能退）");
    let parsed: serde_json::Value = serde_json::from_str(&closed).expect("必须是 JSON");
    assert_eq!(
        required(&parsed, "presentation")
            .get("active")
            .and_then(|value| value.as_bool()),
        Some(false)
    );
    assert_eq!(
        parsed.get("read_only").and_then(|value| value.as_bool()),
        Some(false)
    );
}

/// 协作者栏：`collaborators` 的出参字段逐条对得上前端解析器（G-86 的 ③ / 第 95 轮）。
///
/// 判的是**出参字段名**（`check-ui-shell-contract.mjs` 只判入参）：前端 `parseCollaborators`
/// 缺一个字段就报错，因此这里逐条断言那些字段真的在、类型对。
///
/// 顺带钉住默认外壳的**诚实状态**：没加入过房间 ⇒ `channel = "not_joined"`，
/// 而不是一个看起来像"没有协作者"的空列表。
#[test]
fn the_collaborators_command_lists_the_fields_the_panel_demands() {
    let app = shell_app();
    let window = webview(&app);
    let text =
        invoke_text(&window, "collaborators", serde_json::json!({})).expect("协作者命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("必须是 JSON");

    let me = required(&parsed, "me");
    assert_eq!(
        me.get("actor").and_then(|value| value.as_str()),
        Some("local-actor")
    );
    assert_eq!(
        me.get("role").and_then(|value| value.as_str()),
        Some("host")
    );
    assert!(me
        .get("role_label")
        .and_then(|value| value.as_str())
        .is_some_and(|label| label.contains("主持人")));
    assert_eq!(
        parsed.get("room_id").and_then(|value| value.as_str()),
        Some(draftlink_model::SKELETON_ROOM)
    );
    assert_eq!(
        parsed.get("connected").and_then(|value| value.as_bool()),
        Some(true),
        "连接标志是乐观语义（`ClientSession` 缺省 true）—— 正因为如此，\
         「有没有在房间里」不能读它，只能读 presence.channel"
    );

    let presence = required(&parsed, "presence");
    assert_eq!(
        presence.get("channel").and_then(|value| value.as_str()),
        Some("not_joined"),
        "没加入房间就必须说 not_joined（界面据此显示「原因已知的空」，不是「没有协作者」）"
    );
    assert_eq!(
        presence.get("supported").and_then(|value| value.as_bool()),
        Some(false)
    );
    for key in ["published", "dropped"] {
        assert!(
            presence
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .is_some(),
            "presence 里必须有非负整数 `{key}`：{text}"
        );
    }
    assert!(
        presence
            .get("cursors")
            .and_then(|value| value.as_array())
            .is_some_and(Vec::is_empty),
        "没连上时别人的光标列表必须为空：{text}"
    );

    let authors = parsed
        .get("authors")
        .and_then(|value| value.as_array())
        .unwrap_or_else(|| panic!("必须有 authors 数组：{text}"));
    assert!(
        !authors.is_empty(),
        "骨架 op 的作者必须在里面 —— 历史那一路离线也真实：{text}"
    );
    // 每个作者条目都必须带 `is_me`（布尔）与三个计数；骨架的作者是固定的引导 actor，
    // 不能冒充成"我"（让"作者 ≠ 用户"在出参里也是事实）。
    for author in authors {
        assert!(
            author
                .get("is_me")
                .and_then(serde_json::Value::as_bool)
                .is_some(),
            "作者条目里必须有布尔 `is_me`：{text}"
        );
        for key in ["op_count", "last_lamport", "last_seq"] {
            assert!(
                author
                    .get(key)
                    .and_then(serde_json::Value::as_u64)
                    .is_some(),
                "作者条目里必须有非负整数 `{key}`：{text}"
            );
        }
    }
    assert!(
        authors.iter().any(|author| {
            author.get("actor").and_then(|value| value.as_str()) == Some("__bootstrap__")
        }),
        "骨架 op 的作者是固定的引导 actor，必须照实列出：{text}"
    );

    // 我自己的 op 走**远端回声**（`apply_remote`）进了已确认历史 ⇒ 作者列表里必须标 is_me。
    let my_op = invoke_text(
        &window,
        "build_set_comment_op",
        serde_json::json!({
            "commentId": "c-ipc-collab",
            "text": "我自己的批注",
            "atUs": 0,
            "durationUs": 0,
            "clipId": null,
            "resolved": false,
        }),
    )
    .expect("构造批注必须成功");
    invoke_text(&window, "apply_remote", serde_json::json!({ "op": my_op }))
        .expect("回声到达必须被接受");
    let after =
        invoke_text(&window, "collaborators", serde_json::json!({})).expect("协作者命令必须可达");
    let parsed: serde_json::Value = serde_json::from_str(&after).expect("必须是 JSON");
    let me_entry = parsed
        .get("authors")
        .and_then(|value| value.as_array())
        .and_then(|authors| {
            authors.iter().find(|author| {
                author.get("is_me").and_then(serde_json::Value::as_bool) == Some(true)
            })
        })
        .unwrap_or_else(|| panic!("我自己的回声 op 必须让作者列表出现 is_me=true：{after}"));
    assert_eq!(
        me_entry.get("actor").and_then(|value| value.as_str()),
        Some("local-actor")
    );
    assert_eq!(
        me_entry.get("op_count").and_then(serde_json::Value::as_u64),
        Some(1)
    );
}
