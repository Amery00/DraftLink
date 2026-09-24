//! **空闲自动保存**（G-45）。
//!
//! # 它补的是哪个洞
//!
//! 恢复日志（[`crate::journal`]）保证了"没来得及保存的改动**可恢复**"。但它没有
//! 解决一个体验与可靠性上的问题：日志只有在**显式保存**之后才截断，所以用户每次
//! 启动都会被问一次"是否恢复 N 条改动"。
//!
//! 频繁的恢复提示会变成**噪音** —— 而噪音会让用户对真正的提示失去敏感。
//! 这正是 §1.2「修复必须可见」的同一条道理：**提示只有在稀缺时才有效**。
//! 自动保存让恢复提示降级为"只在真正非正常退出时出现"。
//!
//! # 两个刻意做的取舍
//!
//! ## ① 判定函数是**纯函数**
//!
//! `decide()` 不读时钟、不碰文件系统，只接受"从上次保存到现在过了多久"这个**输入**。
//! 因此"该不该自动保存"的全部逻辑都可以被单元测试穷举 —— 而定时器本身
//! （`std::time::Instant`、Tauri 的 `async_runtime`）只在很薄的胶水层里。
//!
//! 这是刻意的：把 `Instant::now()` 藏在判定内部会让它**不可测**，于是"什么时候会
//! 触发自动保存"只能靠人盯着看 —— 而它恰恰是一个"平时不触发、出问题时才重要"的机制，
//! 靠人盯是最不可靠的验证方式。
//!
//! ## ② 有未确认意图时**不**保存
//!
//! 工程文件存的是**已确认状态**（未确认意图不落盘，理由见 `project_file` 的说明）。
//! 如果趁队列非空时保存并截断日志，那些未确认的编辑就会**同时**从"工程文件"
//! 与"恢复日志"里消失 —— 崩一次就真丢了。所以策略是**等**：等队列排空再存。
//!
//! 代价是"编辑完立刻断电"可能不触发自动保存；但那种情况下**恢复日志**兜着，
//! 用户的改动依然在。宁可多恢复一次，也不制造一个真正的丢失窗口。

use std::time::Duration;

/// 自动保存策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoSavePolicy {
    /// 是否启用。默认启用（用户忘记保存是最主要的数据风险入口）。
    pub enabled: bool,
    /// "停止编辑多久"之后才认为可以保存。
    ///
    /// 太短会在连续编辑中反复写盘（用户能感觉到卡顿，且对 SSD 不友好）；
    /// 太长则拉大"最后一次编辑"到"落盘"之间的窗口。30 秒是这两者之间的折中：
    /// 用户停止操作 30 秒，基本可以认为一个小阶段结束了。
    pub idle_threshold: Duration,
    /// 连续自动保存之间的最小间隔。
    ///
    /// 为什么需要它（而不是只有 `idle_threshold`）：反复的"编辑 → 停 30 秒 →
    /// 编辑 → 停 30 秒"会让写盘以 30 秒为周期无限持续。加上最小间隔后，
    /// 写盘频率有硬上界。
    pub min_interval: Duration,
}

impl Default for AutoSavePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            idle_threshold: Duration::from_secs(30),
            min_interval: Duration::from_secs(60),
        }
    }
}

impl AutoSavePolicy {
    /// 关闭自动保存（用户显式选择）。
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            idle_threshold: Duration::from_secs(30),
            min_interval: Duration::from_secs(60),
        }
    }

    /// 自定义阈值（测试与"激进/保守"偏好用）。
    #[must_use]
    pub const fn with_thresholds(idle_threshold: Duration, min_interval: Duration) -> Self {
        Self {
            enabled: true,
            idle_threshold,
            min_interval,
        }
    }
}

/// 判定所需的全部事实（**全部来自调用方**，判定函数不自己去取）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoSaveFacts {
    /// 从上次编辑到现在过了多久。
    pub since_last_edit: Duration,
    /// 从上次保存到现在过了多久（从未保存过则传 `None`）。
    pub since_last_save: Option<Duration>,
    /// 未确认意图数（> 0 时必须等，见模块注释 ②）。
    pub pending_intents: usize,
    /// 是否已经关联到工程文件（没有目标路径就无从保存）。
    pub has_project_path: bool,
    /// 自上次保存以来是否有过编辑（没有就没什么可存的）。
    pub dirty: bool,
}

/// 判定结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoSaveDecision {
    /// 现在保存。
    Save,
    /// 不保存，且**给出理由**。
    ///
    /// 带理由而不是返回 `bool`：定时器是"平时不触发"的机制，
    /// 出问题时唯一能回答"为什么没自动保存"的就是这个理由本身。
    Skip(SkipReason),
}

/// 不保存的理由（每一条都是"为什么现在不该写盘"）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// 策略被关闭。
    Disabled,
    /// 还没关联工程文件。
    NoProjectPath,
    /// 自上次保存以来没有编辑。
    NotDirty,
    /// 用户还在连续编辑（未达空闲阈值）。
    StillEditing,
    /// 距上次保存太近（未达最小间隔）。
    TooSoonAfterSave,
    /// 还有未确认意图 —— **必须等**，否则会制造真正的丢失窗口。
    PendingIntents,
}

/// 判定现在该不该自动保存。
///
/// **纯函数**：同样的输入必然得到同样的结论，不读时钟、不碰文件系统。
#[must_use]
pub fn decide(policy: AutoSavePolicy, facts: AutoSaveFacts) -> AutoSaveDecision {
    if !policy.enabled {
        return AutoSaveDecision::Skip(SkipReason::Disabled);
    }
    if !facts.has_project_path {
        return AutoSaveDecision::Skip(SkipReason::NoProjectPath);
    }
    if !facts.dirty {
        return AutoSaveDecision::Skip(SkipReason::NotDirty);
    }
    // 顺序很重要：**先判未确认意图**，再判时间。
    // 反过来的话，"停够 30 秒但队列非空"会走到时间判断并可能命中
    // `TooSoonAfterSave`，于是理由显示成"距上次保存太近" —— 那是**假理由**，
    // 会把人引向错误的排查方向（去调阈值，而真正该等的是队列）。
    if facts.pending_intents > 0 {
        return AutoSaveDecision::Skip(SkipReason::PendingIntents);
    }
    if facts.since_last_edit < policy.idle_threshold {
        return AutoSaveDecision::Skip(SkipReason::StillEditing);
    }
    if let Some(since_save) = facts.since_last_save {
        if since_save < policy.min_interval {
            return AutoSaveDecision::Skip(SkipReason::TooSoonAfterSave);
        }
    }
    AutoSaveDecision::Save
}

impl SkipReason {
    /// 稳定的字符串名（日志与诊断用）。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::NoProjectPath => "no_project_path",
            Self::NotDirty => "not_dirty",
            Self::StillEditing => "still_editing",
            Self::TooSoonAfterSave => "too_soon_after_save",
            Self::PendingIntents => "pending_intents",
        }
    }

    /// 面向用户/日志的中文说明。
    #[must_use]
    pub const fn message_zh(self) -> &'static str {
        match self {
            Self::Disabled => "自动保存已关闭",
            Self::NoProjectPath => "尚未关联工程文件",
            Self::NotDirty => "自上次保存以来没有改动",
            Self::StillEditing => "用户仍在连续编辑",
            Self::TooSoonAfterSave => "距上次保存过近",
            Self::PendingIntents => "还有未确认的编辑（必须等它们被确认，否则会丢掉）",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(
        since_edit_secs: u64,
        since_save_secs: Option<u64>,
        pending: usize,
        dirty: bool,
    ) -> AutoSaveFacts {
        AutoSaveFacts {
            since_last_edit: Duration::from_secs(since_edit_secs),
            since_last_save: since_save_secs.map(Duration::from_secs),
            pending_intents: pending,
            has_project_path: true,
            dirty,
        }
    }

    fn policy() -> AutoSavePolicy {
        AutoSavePolicy::default()
    }

    #[test]
    fn saves_after_the_idle_threshold_when_everything_is_settled() {
        // 正常路径：停够 30 秒、队列空、有改动、距上次保存够久 ⇒ 保存。
        assert_eq!(
            decide(policy(), mk(31, Some(120), 0, true)),
            AutoSaveDecision::Save
        );
        // 从未保存过（新会话）：只要能保存就该保存（没有"距上次保存太近"这回事）。
        assert_eq!(
            decide(policy(), mk(31, None, 0, true)),
            AutoSaveDecision::Save
        );
    }

    #[test]
    fn does_not_save_while_the_user_is_still_editing() {
        assert_eq!(
            decide(policy(), mk(5, Some(120), 0, true)),
            AutoSaveDecision::Skip(SkipReason::StillEditing),
            "连续编辑期间不该写盘（卡顿 + 无意义 IO）"
        );
    }

    #[test]
    fn never_saves_with_pending_intents_and_says_so() {
        // 这是本模块最重要的一条：有未确认意图时**必须等**。
        // 因为它一旦保存并截断日志，那些编辑会同时从工程文件与恢复日志里消失 ——
        // 崩一次就真丢了（制造了一个真正的丢失窗口）。
        assert_eq!(
            decide(policy(), mk(300, Some(600), 1, true)),
            AutoSaveDecision::Skip(SkipReason::PendingIntents)
        );
        // 且理由必须是 PendingIntents，**不是** TooSoonAfterSave：
        // 报假理由会把排查方向引偏（去调阈值，而真正该等的是队列）。
        assert_eq!(
            decide(policy(), mk(300, Some(10), 1, true)),
            AutoSaveDecision::Skip(SkipReason::PendingIntents),
            "队列非空时，理由必须是『还有未确认的编辑』而不是『距上次保存过近』"
        );
    }

    #[test]
    fn respects_the_minimum_interval_between_saves() {
        // 反复的"编辑 → 停 30 秒"不该让写盘以 30 秒为周期无限持续。
        assert_eq!(
            decide(policy(), mk(60, Some(20), 0, true)),
            AutoSaveDecision::Skip(SkipReason::TooSoonAfterSave)
        );
        assert_eq!(
            decide(policy(), mk(60, Some(61), 0, true)),
            AutoSaveDecision::Save,
            "超过最小间隔后应当保存"
        );
    }

    #[test]
    fn skips_for_every_documented_reason() {
        // 每条理由都要**可达** —— 不可达的理由是死代码，而它会掩盖
        // "某个判断其实永远不会命中"这类问题。
        let mut seen = Vec::new();
        seen.push(
            match decide(AutoSavePolicy::disabled(), mk(999, None, 0, true)) {
                AutoSaveDecision::Skip(r) => r,
                AutoSaveDecision::Save => unreachable!("关闭时不该保存"),
            },
        );
        let no_path = AutoSaveFacts {
            has_project_path: false,
            ..mk(999, None, 0, true)
        };
        seen.push(match decide(policy(), no_path) {
            AutoSaveDecision::Skip(r) => r,
            AutoSaveDecision::Save => unreachable!("没有路径时不该保存"),
        });
        seen.push(match decide(policy(), mk(999, None, 0, false)) {
            AutoSaveDecision::Skip(r) => r,
            AutoSaveDecision::Save => unreachable!("没有改动时不该保存"),
        });
        seen.push(match decide(policy(), mk(1, None, 0, true)) {
            AutoSaveDecision::Skip(r) => r,
            AutoSaveDecision::Save => unreachable!("仍在编辑时不该保存"),
        });
        seen.push(match decide(policy(), mk(999, Some(1), 0, true)) {
            AutoSaveDecision::Skip(r) => r,
            AutoSaveDecision::Save => unreachable!("距上次保存太近时不该保存"),
        });
        seen.push(match decide(policy(), mk(999, None, 3, true)) {
            AutoSaveDecision::Skip(r) => r,
            AutoSaveDecision::Save => unreachable!("有未确认意图时不该保存"),
        });

        let mut names: Vec<&str> = seen.iter().map(|r| r.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names.len(),
            6,
            "六条理由都必须可达且互不相同，实际 {names:?}"
        );
        // 每条理由都必须有面向用户的中文说明（"为什么没自动保存"要给得出话）。
        for reason in seen {
            assert!(!reason.message_zh().is_empty());
        }
    }

    #[test]
    fn decision_is_pure_so_timing_is_testable_without_a_clock() {
        // 这是本模块的设计要点：判定不读时钟，因此同样的输入必然同样的结论。
        // 若把 `Instant::now()` 藏进判定内部，"什么时候会触发自动保存"
        // 就只能靠人盯着看 —— 而它恰恰是"平时不触发、出问题时才重要"的机制。
        let policy = policy();
        let settled = mk(31, Some(120), 0, true);
        for _ in 0..5 {
            assert_eq!(decide(policy, settled), AutoSaveDecision::Save);
        }
        let blocked = mk(5, Some(120), 0, true);
        for _ in 0..5 {
            assert_eq!(
                decide(policy, blocked),
                AutoSaveDecision::Skip(SkipReason::StillEditing)
            );
        }
    }

    #[test]
    fn custom_thresholds_are_honoured() {
        // "激进"策略（1 秒空闲、2 秒间隔）在测试与交互式调参里有用。
        let eager = AutoSavePolicy::with_thresholds(Duration::from_secs(1), Duration::from_secs(2));
        assert_eq!(
            decide(eager, mk(2, Some(3), 0, true)),
            AutoSaveDecision::Save
        );
        assert_eq!(
            decide(eager, mk(2, Some(1), 0, true)),
            AutoSaveDecision::Skip(SkipReason::TooSoonAfterSave)
        );
    }
}
