/**
 * 批注展示模型的判据（G-86 的 ③ 第一块 / WS5-04）。
 *
 * 三条主线，与效果意图那份同构（不另立一套判据纪律）：
 * ① **严格解析**：缺字段/类型不对/`count` 不一致/空正文/负时间量都**报错**；
 * ② **桥的键**：发出去的命令名与参数键与 `SHELL_COMMANDS` 逐键一致（漂移会变成运行时缺键）；
 * ③ **提交**：空正文在本地就被拦下（给可照做的理由），外壳拒绝的理由**原样**传回。
 */

import { describe, expect, it } from 'vitest';
import {
  commentRowText,
  createCommentBridge,
  parseComments,
  submitComment,
} from './commentModel';
import type { CommentBridge, CommentDraft } from './commentModel';
import { SHELL_COMMANDS, removeCommentArgs, setCommentArgs } from '../shell/shellContract';

const listing = {
  count: 2,
  comments: [
    {
      comment_id: 'c1',
      text: '这里再留半秒',
      at_us: 1_250_000,
      duration_us: 0,
      clip_id: 'clip-7',
      resolved: false,
      author: 'alice',
    },
    {
      comment_id: 'c2',
      text: '这段颜色偏暖',
      at_us: 4_000_000,
      duration_us: 500_000,
      clip_id: null,
      resolved: true,
      author: null,
    },
  ],
};

describe('parseComments', () => {
  it('逐字段解析（含 null 的 clip_id / author，它们是合法值）', () => {
    const parsed = parseComments(JSON.stringify(listing));
    expect(parsed.count).toBe(2);
    const first = parsed.comments[0];
    const second = parsed.comments[1];
    expect(first).toBeDefined();
    expect(second).toBeDefined();
    if (first !== undefined) {
      expect(first.commentId).toBe('c1');
      expect(first.atUs).toBe(1_250_000);
      expect(first.clipId).toBe('clip-7');
      expect(first.resolved).toBe(false);
      expect(first.author).toBe('alice');
    }
    if (second !== undefined) {
      expect(second.clipId).toBeNull();
      expect(second.author).toBeNull();
      expect(second.resolved).toBe(true);
    }
  });

  it('缺字段 ⇒ 报错并点名（界面不许猜默认值）', () => {
    const broken = {
      count: 1,
      comments: [{ ...listing.comments[0], comment_id: undefined }],
    };
    expect(() => parseComments(JSON.stringify(broken))).toThrow(/comment_id/);
  });

  it('count 与数组长度不一致 ⇒ 报错（两侧说的不是同一件事）', () => {
    const broken = { ...listing, count: 3 };
    expect(() => parseComments(JSON.stringify(broken))).toThrow(/自相矛盾/);
  });

  it('空正文 ⇒ 报错（内核只会终局拒绝空批注，它不该出现在清单里）', () => {
    const broken = {
      count: 1,
      comments: [{ ...listing.comments[0], text: '   ' }],
    };
    expect(() => parseComments(JSON.stringify(broken))).toThrow(/正文是空的/);
  });

  it('负时间量 ⇒ 报错（时间量是整数微秒且不许为负）', () => {
    const broken = {
      count: 1,
      comments: [{ ...listing.comments[0], at_us: -1 }],
    };
    expect(() => parseComments(JSON.stringify(broken))).toThrow(/时间量是负的/);
  });

  it('resolved 不是布尔 ⇒ 报错', () => {
    const broken = {
      count: 1,
      comments: [{ ...listing.comments[0], resolved: 'yes' }],
    };
    expect(() => parseComments(JSON.stringify(broken))).toThrow(/resolved/);
  });
});

describe('createCommentBridge', () => {
  it('发出去的命令名与参数键与契约表逐键一致', async () => {
    const calls: { command: string; args?: Record<string, unknown> }[] = [];
    const bridge = createCommentBridge(async (command, args) => {
      calls.push(args === undefined ? { command } : { command, args });
      return '"ok"';
    });
    await bridge.listComments();
    await bridge.comment({
      commentId: 'c1',
      text: '这里再留半秒',
      atUs: 1_250_000,
      durationUs: 0,
      clipId: null,
      resolved: false,
    });
    await bridge.removeComment('c1');

    expect(calls.map((call) => call.command)).toStrictEqual([
      SHELL_COMMANDS.listComments.command,
      SHELL_COMMANDS.comment.command,
      SHELL_COMMANDS.removeComment.command,
    ]);
    // 键集（与顺序）必须等于契约表 —— 否则 Tauri 会以"缺键"拒掉。
    const commentCall = calls[1];
    expect(commentCall?.args).toStrictEqual(
      setCommentArgs({
        commentId: 'c1',
        text: '这里再留半秒',
        atUs: 1_250_000,
        durationUs: 0,
        clipId: null,
        resolved: false,
      }),
    );
    expect(Object.keys(commentCall?.args ?? {})).toStrictEqual([...SHELL_COMMANDS.comment.args]);
    expect(calls[2]?.args).toStrictEqual(removeCommentArgs('c1'));
    expect(Object.keys(calls[2]?.args ?? {})).toStrictEqual([
      ...SHELL_COMMANDS.removeComment.args,
    ]);
  });

  it('返回值不是字符串 ⇒ 报错（外壳的契约是 JSON 文本）', async () => {
    const bridge = createCommentBridge(async () => 42);
    await expect(bridge.listComments()).rejects.toThrow(/JSON 文本/);
  });
});

describe('submitComment', () => {
  function draft(overrides: Partial<CommentDraft> = {}): CommentDraft {
    return {
      commentId: 'c1',
      text: '这里再留半秒',
      atUs: 0,
      durationUs: 0,
      clipId: null,
      resolved: false,
      ...overrides,
    };
  }

  it('空正文在本地就被拦下（理由可照做），而且**不调外壳**', async () => {
    const bridge: CommentBridge = {
      listComments: async () => {
        throw new Error('不该被调用');
      },
      comment: async () => {
        throw new Error('空正文不该发到外壳');
      },
      removeComment: async () => {
        throw new Error('不该被调用');
      },
      applyOp: async () => {
        throw new Error('空正文不该应用到外壳');
      },
    };
    const outcome = await submitComment(bridge, draft({ text: '   ' }));
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toContain('空批注');
    }
  });

  it('成功 ⇒ 返回外壳的 op JSON，正文被 trim，而且 op **真的被应用**（G-98）', async () => {
    // 用对象持有"发出去的那一份"：`let x = null` 在闭包里赋值时，TS 会把外面的 x
    // 窄化成 `null`（这里踩过一次 typecheck 红）。
    const seen: { draft?: CommentDraft; applied?: readonly string[] } = { applied: [] };
    const bridge: CommentBridge = {
      listComments: async () => '{"count":0,"comments":[]}',
      comment: async (input) => {
        seen.draft = input;
        return '"op-json"';
      },
      removeComment: async () => '"op"',
      applyOp: async (opJson) => {
        // 没有这一步，批注只存在于一段没人消费的 JSON 里（第 89 轮修掉的那条缺陷）。
        seen.applied = [...(seen.applied ?? []), opJson];
      },
    };
    const outcome = await submitComment(bridge, draft({ text: '  这里再留半秒  ' }));
    expect(outcome).toEqual({ ok: true, opJson: '"op-json"' });
    expect(seen.draft?.text).toBe('这里再留半秒');
    expect(seen.applied).toStrictEqual(['"op-json"']);
  });

  it('外壳拒绝 ⇒ 理由**原样**传回（不包第二层话术）', async () => {
    const bridge: CommentBridge = {
      listComments: async () => '{"count":0,"comments":[]}',
      comment: async () => {
        throw new Error('观众 没有「批注」权限（测试注入的理由）');
      },
      removeComment: async () => '"op"',
      applyOp: async () => {},
    };
    const outcome = await submitComment(bridge, draft());
    expect(outcome.ok).toBe(false);
    if (!outcome.ok) {
      expect(outcome.reason).toBe('观众 没有「批注」权限（测试注入的理由）');
    }
  });
});

describe('commentRowText', () => {
  it('一行里必须有：谁说的 / 在哪儿 / 处理了吗 / 挂在哪', () => {
    const parsed = parseComments(JSON.stringify(listing));
    const first = parsed.comments[0];
    expect(first).toBeDefined();
    if (first !== undefined) {
      const text = commentRowText(first);
      expect(text).toContain('这里再留半秒');
      expect(text).toContain('@1.250s');
      expect(text).toContain('alice');
      expect(text).toContain('挂在 clip-7');
    }
    const second = parsed.comments[1];
    if (second !== undefined) {
      const text = commentRowText(second);
      expect(text).toContain('已处理');
      expect(text).not.toContain('挂在');
    }
  });
});
