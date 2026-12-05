/**
 * 协作者栏的渲染判据（G-86 的 ③：协作者栏数据通路；第 95 轮）。
 *
 * 用 `react-dom/server` 判"这一屏说了什么"。最要紧的一条：
 * **没有在线数据时不许渲染成一个空成员列表** —— 那与"有人但都离线"长得一模一样，
 * 用户会得到一句从来没被验证过的"没有协作者"。
 */
import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { CollaboratorsSection } from './CollaboratorsSection';
import { parseCollaborators } from './collaborators';

function payload(channel: 'not_joined' | 'unsupported' | 'live'): Record<string, unknown> {
  const connected = channel !== 'not_joined';
  return {
    me: { actor: 'alice', role: 'host', role_label: '主持人（主剪/导演）' },
    room_id: 'room-skeleton',
    connected,
    presence: {
      channel,
      supported: channel === 'live',
      published: 0,
      dropped: 0,
      cursors:
        channel === 'live'
          ? [
              {
                actor: 'bob',
                playhead_us: 1_250_000,
                focus_track_kind: 'sequence',
                focus_track_id: 'track-video-1',
                sent_at_unix_ms: 1_700_000_000_000,
                lamport: 7,
              },
            ]
          : [],
    },
    authors: [
      { actor: 'alice', op_count: 5, last_lamport: 9, last_seq: 1, is_me: true },
      { actor: 'bob', op_count: 3, last_lamport: 7, last_seq: 2, is_me: false },
    ],
  };
}

function render(channel: 'not_joined' | 'unsupported' | 'live'): string {
  return renderToStaticMarkup(
    <CollaboratorsSection view={parseCollaborators(JSON.stringify(payload(channel)))} />,
  );
}

describe('CollaboratorsSection', () => {
  it('拿不到外壳会话时显示"为什么"，而不是一个空成员列表', () => {
    const html = renderToStaticMarkup(
      <CollaboratorsSection
        view={null}
        bridgeReason="当前页面拿不到外壳 IPC 通道（浏览器预览）"
      />,
    );
    expect(html).toContain('当前页面拿不到外壳 IPC 通道');
    expect(html).toContain('尚未读取外壳会话');
    // 关键：**没有**成员列表 —— 空列表会被读成"没有协作者"。
    expect(html).not.toContain('data-testid="collaborators-authors"');
    expect(html).not.toContain('data-testid="collaborators-me"');
  });

  it('还没加入房间时把原因说出来（不是"没有协作者"），历史那一路照常显示', () => {
    const html = render('not_joined');
    expect(html).toContain('还没有加入房间');
    expect(html).toContain('原因已知');
    expect(html).toContain('alice');
    expect(html).toContain('data-testid="collaborators-authors"');
    // 历史那一路必须自己标明"不是在线状态"（这一栏最容易说的假话）。
    expect(html).toContain('不是在线状态');
    // 没有在线数据 ⇒ 不渲染光标清单。
    expect(html).not.toContain('data-testid="collaborators-cursors"');
    // 也不显示"已接通"。
    expect(html).toContain('presence 未接通');
    expect(html).toContain('已发布 0 帧');
  });

  it('presence 接通且有别人的光标时逐条画出来（位置用整数微秒）', () => {
    const html = render('live');
    expect(html).toContain('presence 已接通');
    expect(html).toContain('data-testid="collaborators-cursors"');
    expect(html).toContain('bob');
    expect(html).toContain('播放头 1250000 µs');
    expect(html).toContain('track-video-1');
    // 有光标时不该再显示"还没收到"。
    expect(html).not.toContain('还没收到别人的光标');
  });

  it('接通了但此刻没有别人的光标：说清楚为什么可能是空的（搭车送达）', () => {
    const empty = payload('live');
    (empty.presence as Record<string, unknown>).cursors = [];
    const html = renderToStaticMarkup(
      <CollaboratorsSection view={parseCollaborators(JSON.stringify(empty))} />,
    );
    expect(html).toContain('还没收到别人的光标');
    expect(html).toContain('搭车送达');
    expect(html).not.toContain('data-testid="collaborators-cursors"');
  });

  it('服务端不支持 presence 时说"降级"而不是"没人"', () => {
    const html = render('unsupported');
    expect(html).toContain('没有自报支持 presence');
    expect(html).toContain('降级');
    expect(html).not.toContain('data-testid="collaborators-cursors"');
  });

  it('读失败的理由原样显示（不静默变成空列表）', () => {
    const html = renderToStaticMarkup(
      <CollaboratorsSection view={null} reason="协作者栏数据不是合法 JSON" />,
    );
    expect(html).toContain('协作者栏数据不是合法 JSON');
    expect(html).not.toContain('data-testid="collaborators-authors"');
  });
});
