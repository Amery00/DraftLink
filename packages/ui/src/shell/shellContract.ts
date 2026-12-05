/**
 * 前端 ↔ 外壳的**命令契约表**（G-88）。
 *
 * # 这一张表存在的唯一理由：让两端"说的是同一件事"成为判据
 *
 * 面板要通过 IPC 调三条壳里的命令。命令名与参数名在前端是**字符串**，
 * 在外壳是**函数名与形参名** —— 这两份清单之间没有任何编译期联系。
 * 而失配的表现（B-75 已经付过一次代价）是运行时一句
 * `command not found` 或 `invalid args … missing required key`，
 * 读起来像"前端写错了"，实际上只是两端各写了一遍。
 *
 * 因此这里把前端侧的那一份**收在一处**，并让
 * [`scripts/check-ui-shell-contract.mjs`](../../../../scripts/check-ui-shell-contract.mjs)
 * 拿它与 `apps/desktop/src-tauri/src/ipc.rs` 的**声明**逐条比对（名字 + 参数名）。
 *
 * # 参数名为什么是 camelCase
 *
 * Tauri v2 的默认约定是：Rust 形参 `at_us` 在 JS 里写成 `atUs`
 * （`#[tauri::command]` 不做 `rename_all` 时的默认行为）。因此本表的键
 * **必须是外壳形参名的 camelCase**，而不是原样的 `at_us` —— 这一条由上面那个脚本核对。
 */

/** 一条外壳命令：命令名 + 前端会传的参数键（**顺序也要对得上**，因为它是同一份清单）。 */
export interface ShellCommandSpec {
  readonly command: string;
  readonly args: readonly string[];
}

/**
 * 面板用到的全部外壳命令。
 *
 * 键（`list` / `annotate` / `remove`）是前端侧的**角色**，值是命令名与参数键。
 * 新增一条命令时**必须同时**改 `ipc.rs` 的注册表 —— 否则脚本会红
 * （这正是它存在的意义：让"忘了注册/忘了改名"变成一次门禁失败，而不是一次运行时惊讶）。
 */
export const SHELL_COMMANDS = {
  list: { command: 'effect_intents', args: [] },
  annotate: {
    command: 'build_set_effect_intent_op',
    args: ['intentId', 'kind', 'label', 'atUs', 'durationUs', 'trackId'],
  },
  remove: { command: 'build_remove_effect_intent_op', args: ['intentId'] },
  /**
   * 把外部锚另存一份到别处（G-79 的外壳入口，第 75 轮）。
   *
   * **只有一个参数**：目标目录。这不是省事 —— 目标目录**没有默认值**是刻意的
   * （默认放在工程旁边正好是零保护的那个位置），因此界面必须让用户给出它。
   */
  deliverAnchors: { command: 'deliver_anchor_copy', args: ['destDir'] },

  // --- 批注（G-86 的 ③ 第一块 / WS5-04；CHG-2026-008 的消费者，第 87 轮）--------
  /**
   * 批注清单（外壳读**合成视图** ⇒ 刚写完就能看到）。
   *
   * 键名（`listComments` / `comment` / `removeComment`）与效果意图那三条刻意**不共用**：
   * 它们的 op 种类不同（`Capability::Comment` vs `Capability::AnnotateEffectIntent`），
   * 混用一对键会让"批注被当成效果意图"在权限层悄悄发生。
   */
  listComments: { command: 'comments', args: [] },
  comment: {
    command: 'build_set_comment_op',
    args: ['commentId', 'text', 'atUs', 'durationUs', 'clipId', 'resolved'],
  },
  removeComment: { command: 'build_remove_comment_op', args: ['commentId'] },

  // --- 治理状态（G-86 的 ③ 剩余：横幅 / 只读态；第 88 轮）----------------------
  /**
   * 读治理状态（角色 / 六列能力 / 演示模式 / 只读态 / 助理范围）。
   *
   * **没有"设置角色"的命令**：角色是启动配置的事实（`DRAFTLINK_GOVERNANCE_ROLE`），
   * 运行期改授权是治理模块明令禁止的 fail-open 形态。
   */
  governanceState: { command: 'governance_state', args: [] },
  openPresentation: { command: 'open_presentation', args: [] },
  closePresentation: { command: 'close_presentation', args: [] },

  // --- 协作者栏（G-86 的 ③：协作者栏数据通路；第 95 轮）--------------------------
  /**
   * 读协作者栏数据（外壳 `collaborators`）。
   *
   * 两块分开给：`presence`（在线：别人的光标 / 我方的发布计数 / **通路状态**）
   * 与 `authors`（从已确认 op 推导的参与者 —— 不是在线状态）。
   * **没有参数**：读的是本会话的事实，不是某个房间的查询。
   */
  collaborators: { command: 'collaborators', args: [] },

  // --- 时间线快照 + 段落归属（G-86 的 ③ 最后一块；第 89 轮）--------------------
  /**
   * 读派生快照（外壳 `derive_snapshot`：工程元数据 + 轨道/归属 + 派生区间）。
   *
   * 它是 **ADR-0003 说的"前端渲染的唯一位置来源"**，在 2026-10 之前**没有消费者** ——
   * 时间线一直画 `demoProject.ts` 的演示数据。第 89 轮把它接上，"段落徽章"才有真数据。
   */
  timelineSnapshot: { command: 'derive_snapshot', args: [] },
  /**
   * 设置/清除一条轨道的**段落归属**（徽章显示的那个名字）。
   *
   * `ownerHint` 传 `null` = 清除归属（空串语义由外壳归一，界面不另立一套）。
   */
  setTrackOwner: { command: 'build_set_track_owner_op', args: ['trackId', 'ownerHint'] },
  /**
   * **应用**一条已构造好的 op（入参是 op 的 JSON 文本）。
   *
   * # 为什么它是第 89 轮才补上的（G-98）
   *
   * 此前界面上所有写入口都只调 `build_*` 命令拿到 op 文本就结束了 ——
   * **op 从未被交给外壳**。症状是"点了标注/批注，清单永远不变"，
   * 而界面当时还写着"op 已交给外壳"（一句假话）。缺的就是这一条命令。
   */
  applyOp: { command: 'apply_op', args: ['op'] },

  // --- 拖动/键盘编辑的提交（G-99；第 90 轮）------------------------------------
  /**
   * 把片段移到某处。
   *
   * **二选一**（§1.1 双轨道语义）：目标轨道是序列型 ⇒ 给锚点（`anchorClipId` +
   * `anchorBefore`，空串 = 轨道头/尾）；时间型 ⇒ 给起点（`toStartUs`，整数微秒）。
   * 混用会被外壳**拒绝**并给出可操作理由（静默忽略一半参数会让"我给的落点"与
   * "实际落点"不一致，而那种缺陷没有任何报错）。
   */
  moveClip: {
    command: 'build_move_op',
    args: ['clipId', 'toTrackId', 'toStartUs', 'anchorClipId', 'anchorBefore'],
  },
} as const;

/** 标注一条意图时实际发出去的参数（微秒已在调用方换算好）。 */
export interface SetEffectIntentArgsInput {
  readonly intentId: string;
  readonly kind: string;
  readonly label: string;
  readonly atUs: number;
  readonly durationUs: number;
  readonly trackHint: string | null;
}

/**
 * 构造 `build_set_effect_intent_op` 的参数对象。
 *
 * 单独一个函数而不是写在 `invoke(...)` 的字面量里：判据要能**问出实际的键**
 * （`Object.keys(setEffectIntentArgs(...))`）并与上面的 `args` 比 ——
 * 否则表与实际发出的东西会各自漂移。
 */
export function setEffectIntentArgs(input: SetEffectIntentArgsInput): Record<string, unknown> {
  return {
    intentId: input.intentId,
    kind: input.kind,
    label: input.label,
    atUs: input.atUs,
    durationUs: input.durationUs,
    trackId: input.trackHint,
  };
}

/** 构造 `build_remove_effect_intent_op` 的参数对象。 */
export function removeEffectIntentArgs(intentId: string): Record<string, unknown> {
  return { intentId };
}

/**
 * 构造 `deliver_anchor_copy` 的参数对象（**唯一一处**：判据要能问出实际的键）。
 *
 * 这里**不 trim**：空串与"全是空格"该不该算"没给"，是外壳那条规则的判断
 * （`jianying_bridge::deliver_anchor_copy` 里归一化，规则只住一处）。
 */
export function deliverAnchorCopyArgs(destDir: string): Record<string, unknown> {
  return { destDir };
}

/**
 * 写一条批注时实际发出去的参数（判定量已在调用方换算成**整数微秒**）。
 *
 * 与效果意图那份同一个形态：单独一个函数，判据才能**问出实际的键**并与上表比 ——
 * 否则表与实际发出的东西会各自漂移。
 */
export interface SetCommentArgsInput {
  readonly commentId: string;
  readonly text: string;
  /** 位置（整数微秒）。 */
  readonly atUs: number;
  /** 跨度（整数微秒）；`0` = 一个时刻的批注。 */
  readonly durationUs: number;
  /** 可选：挂在哪条片段上（`null` = 只针对时间点）。 */
  readonly clipId: string | null;
  /** 待办态：`true` = 已处理。 */
  readonly resolved: boolean;
}

export function setCommentArgs(input: SetCommentArgsInput): Record<string, unknown> {
  return {
    commentId: input.commentId,
    text: input.text,
    atUs: input.atUs,
    durationUs: input.durationUs,
    clipId: input.clipId,
    resolved: input.resolved,
  };
}

/** 删除一条批注时实际发出去的参数。 */
export function removeCommentArgs(commentId: string): Record<string, unknown> {
  return { commentId };
}

/**
 * 设置段落归属时实际发出去的参数（**唯一一处**：判据要能问出实际的键）。
 *
 * `ownerHint` 传 `null` = 清除归属。"空串算不算没给"由外壳归一（规则只住一处），
 * 这里不 trim —— 与 [`deliverAnchorCopyArgs`] 同一条纪律。
 */
export function setTrackOwnerArgs(
  trackId: string,
  ownerHint: string | null,
): Record<string, unknown> {
  return { trackId, ownerHint };
}

/** 应用一条 op 时实际发出去的参数（op 的 JSON 文本由外壳的 `build_*` 命令产生）。 */
export function applyOpArgs(opJson: string): Record<string, unknown> {
  return { op: opJson };
}

/**
 * 移动片段的落点（**二选一**，与外壳 `build_place_clip_op` 的校验是同一条语义）。
 *
 * 用联合类型而不是"五个可选参数"：混用（序列型给起点 / 时间型给锚点）在**类型层**
 * 就写不出来，而不是等到外壳拒绝。
 */
export type MovePlacementArgs =
  | {
      /** 序列型：锚向哪个片段；空串 = 轨道头/尾。 */
      readonly anchorClipId: string;
      /** `true` = 插在锚点之前。 */
      readonly anchorBefore: boolean;
    }
  | {
      /** 时间型：新的起点（整数微秒）。 */
      readonly toStartUs: number;
    };

/** 构造 `build_move_op` 的参数对象（**唯一一处**：判据要能问出实际的键）。 */
export function moveClipArgs(
  clipId: string,
  toTrackId: string,
  placement: MovePlacementArgs,
): Record<string, unknown> {
  if ('toStartUs' in placement) {
    return {
      clipId,
      toTrackId,
      toStartUs: placement.toStartUs,
      anchorClipId: null,
      anchorBefore: null,
    };
  }
  return {
    clipId,
    toTrackId,
    toStartUs: null,
    anchorClipId: placement.anchorClipId,
    anchorBefore: placement.anchorBefore,
  };
}
