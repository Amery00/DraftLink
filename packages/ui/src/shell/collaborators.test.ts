/**
 * 协作者栏模型的判据（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * 这一组判据盯的是**诚实性**，不是"能不能解析"：
 * ① 缺字段 ⇒ 报错（界面不许把"不知道"画成"没有"）；
 * ② `channel` / `connected` / `supported` 三个字段自相矛盾 ⇒ 报错（两端漂移比一个坏字段更难发现）；
 * ③ 光标里出现我自己 ⇒ 报错（协议规定应答不含请求者，出现自己说明外壳混了"我方/别人"）；
 * ④ `authors` 必须是集合（同一个 actor 不能出现两次、`is_me` 只有一个）。
 */
import { describe, expect, it } from 'vitest';
import {
  PRESENCE_CHANNELS,
  authorLineText,
  cursorLineText,
  meLineText,
  parseCollaborators,
  presenceChannelText,
  presenceCountersText,
} from './collaborators';

/** 一份**全部字段都在**的合法载荷（每个用例复制一份再改坏一处）。 */
function basePayload(): Record<string, unknown> {
  return {
    me: { actor: 'alice', role: 'host', role_label: '主持人（主剪/导演）' },
    room_id: 'room-skeleton',
    connected: true,
    presence: {
      channel: 'live',
      supported: true,
      published: 12,
      dropped: 3,
      cursors: [
        {
          actor: 'bob',
          playhead_us: 1_250_000,
          focus_track_kind: 'sequence',
          focus_track_id: 'track-video-1',
          sent_at_unix_ms: 1_700_000_000_000,
          lamport: 7,
        },
      ],
    },
    authors: [
      { actor: 'bob', op_count: 3, last_lamport: 7, last_seq: 2, is_me: false },
      { actor: 'alice', op_count: 5, last_lamport: 9, last_seq: 1, is_me: true },
    ],
  };
}

function json(payload: unknown): string {
  return JSON.stringify(payload);
}

describe('parseCollaborators', () => {
  it('把在线那一路与历史那一路分开解析（两块数据不许混在一起）', () => {
    const view = parseCollaborators(json(basePayload()));
    expect(view.me).toStrictEqual({
      actor: 'alice',
      role: 'host',
      roleLabel: '主持人（主剪/导演）',
    });
    expect(view.roomId).toBe('room-skeleton');
    expect(view.connected).toBe(true);
    expect(view.presence.channel).toBe('live');
    expect(view.presence.published).toBe(12);
    expect(view.presence.dropped).toBe(3);
    expect(view.presence.cursors).toStrictEqual([
      {
        actor: 'bob',
        playheadUs: 1_250_000,
        focusTrackKind: 'sequence',
        focusTrackId: 'track-video-1',
        sentAtUnixMs: 1_700_000_000_000,
        lamport: 7,
      },
    ]);
    // 在线（bob 的光标）与历史（bob/alice 的作者记录）是**两份**数据，不是一份。
    expect(view.authors).toStrictEqual([
      { actor: 'bob', opCount: 3, lastLamport: 7, lastSeq: 2, isMe: false },
      { actor: 'alice', opCount: 5, lastLamport: 9, lastSeq: 1, isMe: true },
    ]);
  });

  it('可空字段接受 null（没说就是没说，不许凑一个值）', () => {
    const payload = basePayload();
    const presence = payload.presence as Record<string, unknown>;
    presence.cursors = [
      {
        actor: 'bob',
        playhead_us: 0,
        focus_track_kind: null,
        focus_track_id: null,
        sent_at_unix_ms: 0,
        lamport: null,
      },
    ];
    const view = parseCollaborators(json(payload));
    expect(view.presence.cursors[0]?.focusTrackKind).toBeNull();
    expect(view.presence.cursors[0]?.focusTrackId).toBeNull();
    expect(view.presence.cursors[0]?.lamport).toBeNull();
  });

  it('缺任何一块都报错（缺 presence 块 / 缺 me 块）', () => {
    const withoutPresence = basePayload();
    delete withoutPresence.presence;
    expect(() => parseCollaborators(json(withoutPresence))).toThrow(/缺少字段 `presence`/);

    const withoutMe = basePayload();
    delete withoutMe.me;
    expect(() => parseCollaborators(json(withoutMe))).toThrow(/缺少字段 `me`/);
  });

  it('不认识的通路状态报错，并列出可用值（绝不把新状态画成空列表）', () => {
    const payload = basePayload();
    (payload.presence as Record<string, unknown>).channel = 'connecting';
    expect(() => parseCollaborators(json(payload))).toThrow(/presence\.channel 不认识：connecting/);
    expect(PRESENCE_CHANNELS).toStrictEqual(['not_joined', 'offline', 'unsupported', 'live']);
  });

  it('channel 与 supported 自相矛盾就报错（同一个事实只能有一种说法）', () => {
    const liveButUnsupported = basePayload();
    (liveButUnsupported.presence as Record<string, unknown>).supported = false;
    expect(() => parseCollaborators(json(liveButUnsupported))).toThrow(
      /channel 是 live，但 supported 是 false/,
    );

    const unsupportedButSupported = basePayload();
    (unsupportedButSupported.presence as Record<string, unknown>).channel = 'unsupported';
    expect(() => parseCollaborators(json(unsupportedButSupported))).toThrow(
      /channel 是 unsupported，但 supported 是 true/,
    );
  });

  it('not_joined 搭配 connected=true **不**算矛盾（缺省就是乐观已连接）', () => {
    // 这条来自实际踩到的坑：`ClientSession::is_connected()` 缺省 true，
    // 若把它当成"入过室"的证据，外壳就会对没连过的房间说"服务端不支持 presence"。
    const payload = basePayload();
    const presence = payload.presence as Record<string, unknown>;
    presence.channel = 'not_joined';
    presence.supported = false;
    presence.cursors = [];
    payload.connected = true;
    const view = parseCollaborators(json(payload));
    expect(view.presence.channel).toBe('not_joined');
    expect(view.connected).toBe(true);
  });

  it('offline 是"加入过房间但当前离线"的独立状态（不是 not_joined）', () => {
    const payload = basePayload();
    const presence = payload.presence as Record<string, unknown>;
    presence.channel = 'offline';
    presence.supported = true; // 断线前的能力位会保留，这是合法的
    presence.cursors = [];
    payload.connected = false;
    const view = parseCollaborators(json(payload));
    expect(view.presence.channel).toBe('offline');
    expect(view.connected).toBe(false);
    expect(presenceChannelText('offline')).toContain('当前离线');
  });

  it('光标列表里出现我自己就报错（协议应答不含请求者）', () => {
    const payload = basePayload();
    const presence = payload.presence as Record<string, unknown>;
    presence.cursors = [
      {
        actor: 'alice',
        playhead_us: 0,
        focus_track_kind: null,
        focus_track_id: null,
        sent_at_unix_ms: 0,
        lamport: null,
      },
    ];
    expect(() => parseCollaborators(json(payload))).toThrow(/出现了我自己的光标/);
  });

  it('authors 必须是集合：重复 actor / 两个 is_me 都报错', () => {
    const duplicate = basePayload();
    duplicate.authors = [
      { actor: 'bob', op_count: 1, last_lamport: 1, last_seq: 1, is_me: false },
      { actor: 'bob', op_count: 1, last_lamport: 1, last_seq: 1, is_me: false },
    ];
    expect(() => parseCollaborators(json(duplicate))).toThrow(/`bob` 出现了两次/);

    const twoMe = basePayload();
    twoMe.authors = [
      { actor: 'alice', op_count: 1, last_lamport: 1, last_seq: 1, is_me: true },
      { actor: 'bob', op_count: 1, last_lamport: 1, last_seq: 1, is_me: true },
    ];
    expect(() => parseCollaborators(json(twoMe))).toThrow(/`is_me` 出现了两次/);
  });

  it('计数必须是非负整数（负数 / 小数 / 字符串都拒绝）', () => {
    const negative = basePayload();
    (negative.presence as Record<string, unknown>).published = -1;
    expect(() => parseCollaborators(json(negative))).toThrow(/`published` 必须是非负整数/);

    const fractional = basePayload();
    fractional.authors = [{ actor: 'bob', op_count: 1.5, last_lamport: 1, last_seq: 1, is_me: false }];
    expect(() => parseCollaborators(json(fractional))).toThrow(/`op_count` 必须是非负整数/);

    const textual = basePayload();
    (textual.presence as Record<string, unknown>).dropped = '0';
    expect(() => parseCollaborators(json(textual))).toThrow(/`dropped` 必须是非负整数/);
  });

  it('不是合法 JSON / 顶层不是对象都报错', () => {
    expect(() => parseCollaborators('not-json')).toThrow(/不是合法 JSON/);
    expect(() => parseCollaborators('[]')).toThrow(/必须是一个对象/);
  });
});

describe('文案（面板只负责摆位置）', () => {
  it('三种通路状态各有一句能回答"为什么看不到光标"的话', () => {
    expect(presenceChannelText('not_joined')).toContain('还没有加入房间');
    expect(presenceChannelText('not_joined')).toContain('原因已知');
    expect(presenceChannelText('unsupported')).toContain('没有自报支持 presence');
    expect(presenceChannelText('live')).toContain('此刻');
  });

  it('丢帧旁边必须写着"这不是错误"（否则会被读成故障）', () => {
    const text = presenceCountersText({
      channel: 'live',
      supported: true,
      published: 10,
      dropped: 2,
      cursors: [],
    });
    expect(text).toContain('已发布 10 帧');
    expect(text).toContain('丢弃 2 帧');
    expect(text).toContain('丢帧不是错误');
  });

  it('参与者那一行必须标出"我"与逻辑时钟（不是在线状态）', () => {
    expect(
      authorLineText({ actor: 'alice', opCount: 5, lastLamport: 9, lastSeq: 1, isMe: true }),
    ).toBe('alice（我） · 5 条 op · 最后一次 lamport 9.1');
    expect(
      authorLineText({ actor: 'bob', opCount: 3, lastLamport: 7, lastSeq: 2, isMe: false }),
    ).toBe('bob · 3 条 op · 最后一次 lamport 7.2');
  });

  it('光标那一行带播放头位置与聚焦轨道；没聚焦轨道时不硬编一个', () => {
    expect(
      cursorLineText({
        actor: 'bob',
        playheadUs: 1_250_000,
        focusTrackKind: 'timed',
        focusTrackId: 'track-audio-1',
        sentAtUnixMs: 0,
        lamport: null,
      }),
    ).toBe('bob · 播放头 1250000 µs · 聚焦 时间型轨道 track-audio-1');
    expect(
      cursorLineText({
        actor: 'bob',
        playheadUs: 0,
        focusTrackKind: null,
        focusTrackId: null,
        sentAtUnixMs: 0,
        lamport: null,
      }),
    ).toBe('bob · 播放头 0 µs');
  });

  it('"我是谁"那一行带角色键与房间（"协作者"必须有坐标）', () => {
    const view = parseCollaborators(json(basePayload()));
    const text = meLineText(view);
    expect(text).toContain('alice');
    expect(text).toContain('主持人');
    expect(text).toContain('room-skeleton');
  });
});
