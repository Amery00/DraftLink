/**
 * 协作者栏的**展示模型**与**外壳桥**（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * # 这一层要解决什么
 *
 * 在它之前，界面上的"协作者"**全部是演示数据**（`App.tsx` 里写死的 `peerCursor` /
 * `peerRange` / `softLocks`）—— 屏幕上有一个人在光标旁，而那个人不存在。
 * 外壳里其实早就有两种真数据，只是没有人读：
 *
 * - **在线那一路**：presence 中继（`ClientSession::visible_cursors()`，CHG-2026-002）。
 *   它是**易失观测数据**：20fps 预算、不落库、不参与收敛。
 * - **历史那一路**：已确认 op 的 `(lamport, actor, seq)` —— 谁改过东西、改了多少。
 *
 * # 为什么两块要分开
 *
 * 把两者合成一个"成员列表"会说一句很容易说出口的假话：**"他改过东西"** 看起来像
 * **"他在线"**。所以模型里 `presence.cursors` 才是在线，`authors` 只是历史；
 * 面板的文案也必须分别写清楚（判据逐条钉住这一点）。
 *
 * # 纪律（与其它面板一致）
 *
 * - **严格解析**：字段缺一不可、类型不对就报错，绝不"取个默认值凑合用"；
 * - **不自相矛盾**：`channel` / `connected` / `supported` 三个字段说的是同一件事，
 *   对不上就报错（漂移的两个字段比一个坏字段更难发现）；
 * - **桥可注入**：本文件不 import 任何 Tauri 东西（真实接线在 `tauriHost.ts`）。
 */

import { SHELL_COMMANDS } from './shellContract';

/**
 * presence 的**通路状态**（与外壳 `PresenceChannel::as_str` 逐字一致）。
 *
 * 四种状态必须分开显示，因为它们对用户意味着四件不同的事：
 * - `not_joined`：外壳还没加入房间（今天界面还没有"连接房间"的入口）；
 * - `offline`：加入过房间，但**会话当前离线**（断线期间光标不会更新，恢复后自动继续）；
 * - `unsupported`：连上了，但服务端没自报支持 presence（功能降级，光标不会共享）；
 * - `live`：连上了且服务端支持 presence。
 */
export const PRESENCE_CHANNELS = ['not_joined', 'offline', 'unsupported', 'live'] as const;

export type PresenceChannel = (typeof PRESENCE_CHANNELS)[number];

/** 一条别人的光标（presence 是易失观测数据：丢了不影响正确性）。 */
export interface CollaboratorCursor {
  readonly actor: string;
  /** 他播放头的位置（整数微秒）。 */
  readonly playheadUs: number;
  /** 他聚焦的轨道类型（没说就是 null）。 */
  readonly focusTrackKind: 'sequence' | 'timed' | null;
  readonly focusTrackId: string | null;
  /** 发送时刻（墙钟，展示用；**绝不参与顺序判定**）。 */
  readonly sentAtUnixMs: number;
  /** 那帧光标的逻辑时钟（lamport）；没说就是 null。 */
  readonly lamport: number | null;
}

/** 一位参与者：从**已确认 op** 推导出来的作者，**不是在线状态**。 */
export interface CollaboratorAuthor {
  readonly actor: string;
  readonly opCount: number;
  readonly lastLamport: number;
  readonly lastSeq: number;
  readonly isMe: boolean;
}

/** presence 那一路的完整读数（即使为空，也把"为什么空"说清楚）。 */
export interface CollaboratorPresence {
  readonly channel: PresenceChannel;
  readonly supported: boolean;
  /** 我方累计广播帧数。 */
  readonly published: number;
  /** 我方被 20fps 预算丢弃的帧数（**不是错误**：presence 允许丢帧）。 */
  readonly dropped: number;
  /** 我**看见的**别人的最新光标（协议规定不含我自己）。 */
  readonly cursors: readonly CollaboratorCursor[];
}

/** 协作者栏的完整读数据。 */
export interface CollaboratorsView {
  readonly me: {
    readonly actor: string;
    /** 产品角色的稳定键（`host` / `editor` / …）。 */
    readonly role: string;
    readonly roleLabel: string;
  };
  readonly roomId: string;
  /**
   * 会话连接标志（`ClientSession::is_connected`；**缺省 true = 乐观离线语义**）。
   *
   * 它不是"入过室"的证据：没连过任何房间的会话这里也是 `true`。
   * "能不能看到别人的光标"要读 `presence.channel`。
   */
  readonly connected: boolean;
  readonly presence: CollaboratorPresence;
  /** 从已确认 op 推导出的参与者（最近活跃在前）。 */
  readonly authors: readonly CollaboratorAuthor[];
}

/** 外壳桥：只有一条读命令（协作者栏是只读的；"连接房间"还没有界面入口）。 */
export interface CollaboratorsBridge {
  list(): Promise<string>;
}

/** 宿主注入的真实调用函数（与其它桥同一个形状）。 */
export type CollaboratorsInvokeFn = (
  command: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

/** 把一条 `invoke` 包成 [`CollaboratorsBridge`]（本文件不引 Tauri 依赖）。 */
export function createCollaboratorsBridge(invoke: CollaboratorsInvokeFn): CollaboratorsBridge {
  return {
    async list(): Promise<string> {
      return asText(await invoke(SHELL_COMMANDS.collaborators.command), SHELL_COMMANDS.collaborators.command);
    },
  };
}

/** 外壳给的不是文本 ⇒ 点名这是缺陷（与其它桥同一句纪律）。 */
function asText(value: unknown, command: string): string {
  if (typeof value !== 'string') {
    throw new Error(`外壳命令 ${command} 的返回值必须是 JSON 文本（实际是 ${typeof value}）`);
  }
  return value;
}

// ---------------------------------------------------------------------------
// 严格解析
// ---------------------------------------------------------------------------

function requireObject(value: unknown, what: string): Record<string, unknown> {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new Error(`${what} 必须是一个对象`);
  }
  return value as Record<string, unknown>;
}

function requireField(source: Record<string, unknown>, key: string, what: string): unknown {
  if (!(key in source)) {
    throw new Error(`${what} 缺少字段 \`${key}\` —— 界面不许猜一个默认值凑合用`);
  }
  return source[key];
}

function requireString(source: Record<string, unknown>, key: string, what: string): string {
  const value = requireField(source, key, what);
  if (typeof value !== 'string') {
    throw new Error(`${what} 的 \`${key}\` 必须是字符串（实际是 ${typeof value}）`);
  }
  return value;
}

function requireBoolean(source: Record<string, unknown>, key: string, what: string): boolean {
  const value = requireField(source, key, what);
  if (typeof value !== 'boolean') {
    throw new Error(`${what} 的 \`${key}\` 必须是布尔值（实际是 ${typeof value}）`);
  }
  return value;
}

/** 计数必须是**非负整数**（`1.5` 与 `-1` 都不是计数）。 */
function requireCount(source: Record<string, unknown>, key: string, what: string): number {
  const value = requireField(source, key, what);
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) {
    throw new Error(`${what} 的 \`${key}\` 必须是非负整数（实际是 ${String(value)}）`);
  }
  return value;
}

/** 可空整数（`null` = 没说）。 */
function requireNullableCount(value: unknown, what: string): number | null {
  if (value === null) {
    return null;
  }
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) {
    throw new Error(`${what} 必须是 null 或非负整数（实际是 ${String(value)}）`);
  }
  return value;
}

function requireNullableString(value: unknown, what: string): string | null {
  if (value === null) {
    return null;
  }
  if (typeof value !== 'string') {
    throw new Error(`${what} 必须是 null 或字符串（实际是 ${typeof value}）`);
  }
  return value;
}

function requireArray(source: Record<string, unknown>, key: string, what: string): readonly unknown[] {
  const value = requireField(source, key, what);
  if (!Array.isArray(value)) {
    throw new Error(`${what} 的 \`${key}\` 必须是数组`);
  }
  return value;
}

function parseCursor(value: unknown, index: number): CollaboratorCursor {
  const what = `协作者栏的第 ${index + 1} 条光标`;
  const source = requireObject(value, what);
  const actor = requireString(source, 'actor', what);
  if (actor.trim().length === 0) {
    throw new Error(`${what} 的 \`actor\` 是空串 —— 一条没有主人的光标无从显示`);
  }
  const kindValue = requireNullableString(requireField(source, 'focus_track_kind', what), `${what} 的 focus_track_kind`);
  if (kindValue !== null && kindValue !== 'sequence' && kindValue !== 'timed') {
    throw new Error(`${what} 的 \`focus_track_kind\` 不认识的轨道类型：${kindValue}`);
  }
  return {
    actor,
    playheadUs: requireCount(source, 'playhead_us', what),
    focusTrackKind: kindValue,
    focusTrackId: requireNullableString(requireField(source, 'focus_track_id', what), `${what} 的 focus_track_id`),
    sentAtUnixMs: requireCount(source, 'sent_at_unix_ms', what),
    lamport: requireNullableCount(requireField(source, 'lamport', what), `${what} 的 lamport`),
  };
}

function parseAuthor(value: unknown, index: number): CollaboratorAuthor {
  const what = `协作者栏的第 ${index + 1} 位参与者`;
  const source = requireObject(value, what);
  const actor = requireString(source, 'actor', what);
  if (actor.trim().length === 0) {
    throw new Error(`${what} 的 \`actor\` 是空串 —— 一位没有名字的参与者无从显示`);
  }
  return {
    actor,
    opCount: requireCount(source, 'op_count', what),
    lastLamport: requireCount(source, 'last_lamport', what),
    lastSeq: requireCount(source, 'last_seq', what),
    isMe: requireBoolean(source, 'is_me', what),
  };
}

/**
 * 严格解析 `collaborators` 的 JSON。
 *
 * 会**报错**的情形（每一条都有具体后果）：
 * - 缺任何一块（我是谁 / 房间 / presence / 历史）⇒ 面板会把"不知道"画成"没有"；
 * - `channel` 不认识 ⇒ 界面会把一种新状态显示成空列表（"没有协作者"）；
 * - `channel` 与 `supported` **互相矛盾** ⇒ 说明两端对同一件事有两种说法
 *   （注意 `connected` 不参与这条判断：它是乐观的链路标志，缺省就是 true）；
 * - 光标列表里出现**我自己** ⇒ 协议规定应答不含请求者（`PresenceUpdateResponse`），
 *   出现自己意味着外壳把"我方状态"与"别人状态"混了（那正是 G-62 的老坑）；
 * - `authors` 里同一 actor 出现两次、或 `is_me` 出现两次 ⇒ 列表不再是一个集合。
 */
export function parseCollaborators(json: string): CollaboratorsView {
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch (error) {
    throw new Error(`协作者栏数据不是合法 JSON：${String(error)}`);
  }
  const what = '协作者栏数据';
  const source = requireObject(raw, what);
  const meSource = requireObject(requireField(source, 'me', what), '协作者栏数据的 me');
  const me = {
    actor: requireString(meSource, 'actor', '协作者栏数据的 me'),
    role: requireString(meSource, 'role', '协作者栏数据的 me'),
    roleLabel: requireString(meSource, 'role_label', '协作者栏数据的 me'),
  };

  const presenceSource = requireObject(requireField(source, 'presence', what), '协作者栏数据的 presence');
  const channelText = requireString(presenceSource, 'channel', '协作者栏数据的 presence');
  const channel = PRESENCE_CHANNELS.find((candidate) => candidate === channelText);
  if (channel === undefined) {
    throw new Error(
      `协作者栏数据的 presence.channel 不认识：${channelText}（可用：${PRESENCE_CHANNELS.join(' / ')}）`,
    );
  }
  const supported = requireBoolean(presenceSource, 'supported', '协作者栏数据的 presence');
  const connected = requireBoolean(source, 'connected', what);
  // `channel` 与 `supported` 说的是同一件事（能不能发标签 4）：对不上说明两端已漂移。
  // 但 `connected` **不参与**这条判断 —— 它是乐观的链路标志（缺省 true），
  // 而 `channel` 把"入过室"也算进去了，两者本来就不是同一个问题。
  if (channel === 'live' && !supported) {
    throw new Error('协作者栏数据自相矛盾：channel 是 live，但 supported 是 false');
  }
  if (channel === 'unsupported' && supported) {
    throw new Error('协作者栏数据自相矛盾：channel 是 unsupported，但 supported 是 true');
  }

  const cursors = requireArray(presenceSource, 'cursors', '协作者栏数据的 presence').map(
    (entry, index) => parseCursor(entry, index),
  );
  for (const cursor of cursors) {
    if (cursor.actor === me.actor) {
      throw new Error(
        `协作者栏数据里出现了我自己的光标（${me.actor}）—— 服务端应答不该含请求者，` +
          '这条数据说明外壳把「我方状态」与「别人状态」混了',
      );
    }
  }

  const authors = requireArray(source, 'authors', what).map((entry, index) => parseAuthor(entry, index));
  const seenActors = new Set<string>();
  let seenMe = 0;
  for (const author of authors) {
    if (seenActors.has(author.actor)) {
      throw new Error(`协作者栏数据的 authors 里 \`${author.actor}\` 出现了两次 —— 它不是集合`);
    }
    seenActors.add(author.actor);
    if (author.isMe) {
      seenMe += 1;
    }
  }
  if (seenMe > 1) {
    throw new Error('协作者栏数据的 authors 里 `is_me` 出现了两次 —— 我只有一个');
  }

  return {
    me,
    roomId: requireString(source, 'room_id', what),
    connected,
    presence: {
      channel,
      supported,
      published: requireCount(presenceSource, 'published', '协作者栏数据的 presence'),
      dropped: requireCount(presenceSource, 'dropped', '协作者栏数据的 presence'),
      cursors,
    },
    authors,
  };
}

// ---------------------------------------------------------------------------
// 文案（集中在一处：面板只负责摆位置）
// ---------------------------------------------------------------------------

/** presence 通路状态的一句话（**必须能回答"为什么看不到别人的光标"**）。 */
export function presenceChannelText(channel: PresenceChannel): string {
  switch (channel) {
    case 'not_joined':
      return 'presence 未接通：外壳还没有加入房间（「连接房间」还没有界面入口）—— 看不到别人的光标是**原因已知**的空，不是"没有协作者"';
    case 'offline':
      return 'presence 暂时断开：会话当前离线（加入过房间，但此刻不在线）—— 光标不会更新，恢复连接后自动继续';
    case 'unsupported':
      return 'presence 未接通：服务端没有自报支持 presence —— 这一项降级了（光标不会共享），其余功能不受影响';
    case 'live':
      return 'presence 已接通：下面列出的是别人**此刻**的光标（易失观测，丢了不影响协作正确性）';
  }
}

/** 我方的 presence 计数（**丢帧不是错误**，把这句话写在数字旁边）。 */
export function presenceCountersText(presence: CollaboratorPresence): string {
  return `我方已发布 ${presence.published} 帧 · 被 20fps 预算丢弃 ${presence.dropped} 帧（丢帧不是错误：presence 允许降帧）`;
}

/** 一行"我是谁"。 */
export function meLineText(view: CollaboratorsView): string {
  return `我：${view.me.actor}（${view.me.roleLabel}，角色键 ${view.me.role}）· 房间 ${view.roomId}`;
}

/** 一条光标的显示文本（位置用整数微秒 —— 界面不自己算帧号）。 */
export function cursorLineText(cursor: CollaboratorCursor): string {
  const where =
    cursor.focusTrackKind === null
      ? ''
      : ` · 聚焦 ${cursor.focusTrackKind === 'sequence' ? '序列型' : '时间型'}轨道 ${
          cursor.focusTrackId ?? '（未说）'
        }`;
  return `${cursor.actor} · 播放头 ${cursor.playheadUs} µs${where}`;
}

/** 一位参与者的显示文本；**注明它不是在线状态**。 */
export function authorLineText(author: CollaboratorAuthor): string {
  const me = author.isMe ? '（我）' : '';
  return `${author.actor}${me} · ${author.opCount} 条 op · 最后一次 lamport ${author.lastLamport}.${author.lastSeq}`;
}
