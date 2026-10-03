//! **身份凭证**（CHG-2026-007；G-52 的身份那一半）。
//!
//! # 这一步补的是什么（以及不补什么）
//!
//! 帧里原来只有客户端**自报**的 `room_id` 与 `actor`：任何能连上端口的人都可以声称
//! 自己是任意 actor —— 于是第 67 轮刚接上的权限台账（按 actor 查角色）与 §5.3 的审计流
//! （"谁在什么时候改了什么"）**都建立在一个没人验证过的名字上**。
//!
//! 现在：**入室要出示凭证**。补上的是"**没有口令就进不来、冒充不了配了口令的 actor**"；
//! **没有**补上的是"链路不可窃听" —— 明文链路上的摘要可以被**重放**，
//! 那需要 TLS（登记在 G-52 的剩余部分，B4 交付前决定"上 TLS"还是"明确内网假设"）。
//!
//! # 摘要怎么算，为什么绑 actor
//!
//! ```text
//! credential = hex(sha256("draftlink-v1:" + actor + ":" + 口令))
//! ```
//!
//! - **线上传的是摘要，不是口令本身**：口令只出现在客户端的进程内与服务端的启动配置里。
//! - **绑 `actor`**：一份摘要只对**那一个** actor 有效 —— 泄漏一份不等于泄漏一片
//!   （否则"拿到自己的凭证"就等于"拿到所有人的凭证"）。
//! - 服务端启动时把配置里的口令算成同样的摘要放进内存：**用过的口令不留在内存里**，
//!   而内存里的那份摘要即便被读走，也只是"能进这个房间"，不是"能用于别处"的口令。
//! - 比较是**常量时间**的（逐字节异或累加，不短路）：短路的比较会把"前几个字节对不对"
//!   通过耗时泄漏出去，而这条路径是攻击者能反复触发的（每次 join 一次）。
//!
//! # 台账是**配置**，不是状态（与第 67 轮的角色台账同一条纪律）
//!
//! 谁有口令、口令是什么，只来自部署配置（服务端启动参数）。刻意**没有**运行期接口：
//! 运行期能改的凭证会在重启后悄悄回到配置值 —— 那种失效形态（"我明明吊销了"）比不做更糟。
//!
//! # 两条诚实的边界
//!
//! 1. **没配口令的 actor 仍然没有保护**：默认是"按 actor 的白名单式保护"，不是"一律关门"。
//!    要"一律关门"得显式打开 [`CredentialStore::require_all`]（`--require-credentials`）。
//!    为什么默认不能是关门：本仓几百条判据、20 组时序用例与 L5 长跑都建立在
//!    "未配凭证即照常入室"之上，把默认改成关门会让它们一起红 —— 那不是安全变严，
//!    那是把默认值改坏（与"角色台账默认仍是剪辑师"同一条纪律）。
//! 2. **拒绝会告诉对方"这个 actor 需要口令"**：这是刻意的取舍 ——
//!    "拒绝必须可操作"是本仓的硬规矩（用户得知道找谁要口令），而攻击者本来就
//!    能通过尝试发现谁受保护。真正不能泄漏的是**口令与摘要**，那两样一个字都不出现。

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

/// 摘要方案标识：进摘要前缀的一部分。
///
/// 它为什么必须存在：将来换方案（更强的 KDF、加盐、HMAC）时，新旧摘要**不能**互相通过 ——
/// 有一个显式前缀，"换方案"就是一件可以被判据判出来的事，而不是"看起来都对"。
pub const CREDENTIAL_SCHEME: &str = "draftlink-v1";

/// 口令 → 摘要。
///
/// 这是**唯一**的摘要计算处：客户端与服务端各自调用它，
/// 两边各写一遍摘要公式是"两份真相"（迟早有一处漂移，而漂移的表现是所有人都进不去）。
#[must_use]
pub fn credential_digest(actor: &str, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(CREDENTIAL_SCHEME.as_bytes());
    hasher.update(b":");
    hasher.update(actor.as_bytes());
    hasher.update(b":");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

/// 常量时间相等（长度不同直接不等 —— 长度不是秘密，摘要长度是固定值）。
///
/// 为什么不用 `==`：字符串比较在第一个不同的字节就返回，于是"前 n 个字节猜对了"
/// 可以通过耗时被逐字节试出来。摘要比较是攻击者**能反复触发**的路径（每次 join 一次），
/// 因此这里必须不短路。
#[must_use]
pub fn digest_matches(expected: &str, presented: &str) -> bool {
    let a = expected.as_bytes();
    let b = presented.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// **凭证台账**：`actor → 口令摘要`，外加一个"是否一律要求凭证"的开头。
///
/// 默认（[`CredentialStore::open`]）= 空台账 + 不强制：**未配口令的 actor 照常入室**，
/// 行为与 CHG-2026-007 之前逐字相同（这是既有判据、时序用例与长跑都不受影响的全部理由）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialStore {
    /// actor → 摘要（**不是**口令）。
    digests: BTreeMap<String, String>,
    /// `true` = 未配口令的 actor **也**被拒（显式关门）。
    require_all: bool,
}

impl CredentialStore {
    /// 空台账 + 不强制（默认：谁都没配口令，行为与以前一样）。
    #[must_use]
    pub fn open() -> Self {
        Self::default()
    }

    /// 显式关门：**未配口令的 actor 一律被拒**。
    #[must_use]
    pub fn require_all(mut self) -> Self {
        self.require_all = true;
        self
    }

    /// 是否为某个 actor 配了口令（**只回答"配了没"，不回答"是什么"**）。
    #[must_use]
    pub fn is_configured(&self, actor: &str) -> bool {
        self.digests.contains_key(actor)
    }

    /// 是否一律要求凭证。
    #[must_use]
    pub const fn requires_all(&self) -> bool {
        self.require_all
    }

    /// **这个 actor 需不需要先入室**（即它受不受凭证保护）。
    ///
    /// 为什么需要它：凭证只在 `join` 里检查的话，"入室要凭证"就只是一句关于**入室**的话 ——
    /// 任何能连上端口的人都可以**跳过 join 直接推 op 或拉 op 流**（协议里 push/pull
    /// 各自带 `actor`，服务端不要求先 join）。那样一来这一整条链就是**看起来在工作的保护**
    /// （B-75 那一族），因此受保护的 actor 必须在 `members` 里出现过（= 当初带着正确凭证进来的）
    /// 才允许推/拉。
    ///
    /// 范围刻意只有"受保护的 actor"：没配凭证的 actor 保持今天的行为
    /// （几百条判据、时序用例与长跑都建立在"直接推也能生效"之上 —— 把默认改成"一律要求先入室"
    /// 会让它们一起红，那不是安全变严而是把默认值改坏）。
    #[must_use]
    pub fn requires_admission(&self, actor: &str) -> bool {
        self.require_all || self.is_configured(actor)
    }

    /// 配了口令的 actor 名单（**排序**，用于启动自述与诊断）。
    ///
    /// 它刻意只给名字：启动自述会在日志里留下痕迹，而"谁有口令"是运维事实、
    /// "口令/摘要是什么"是秘密 —— 后者一个字都不该出现在日志里。
    #[must_use]
    pub fn configured_actors(&self) -> Vec<&str> {
        self.digests.keys().map(String::as_str).collect()
    }

    /// 给某个 actor 配口令（服务端启动参数用）。
    ///
    /// # Errors
    /// 空 actor、空口令、以及**同一个 actor 配两次**都返回可读的中文理由。
    /// 重复配置必须报错而不是"后者覆盖前者"：那会让"我改了口令但服务端还用旧的"
    /// 以"看起来生效了"的方式发生（配置错误的代价应该是启动失败，不是静默）。
    pub fn assign(&mut self, actor: &str, secret: &str) -> Result<(), String> {
        let actor = actor.trim();
        if actor.is_empty() {
            return Err("凭证的 actor 不能为空 —— 空 actor 永远匹配不到任何参与者".to_string());
        }
        if secret.is_empty() {
            return Err(format!(
                "actor `{actor}` 的口令不能为空 —— 空口令等于没有凭证，请改用「不配置」来表达"
            ));
        }
        if self.digests.contains_key(actor) {
            return Err(format!(
                "actor `{actor}` 配了两次凭证 —— 后者会静默覆盖前者，因此这里直接报错"
            ));
        }
        self.digests
            .insert(actor.to_string(), credential_digest(actor, secret));
        Ok(())
    }

    /// **入室检查**：`Ok(())` = 放行；`Err(可操作理由)` = 拒绝。
    ///
    /// 三种情形：
    /// 1. 该 actor 配了口令 ⇒ 出示的摘要必须**逐字节**相等（常量时间比较）；
    /// 2. 没配口令 + [`Self::requires_all`] ⇒ 拒绝（并告诉对方怎么配）；
    /// 3. 没配口令 + 不强制 ⇒ 放行（默认：与 CHG-2026-007 之前行为相同）。
    ///
    /// # Errors
    /// 拒绝时返回面向用户的中文理由（**不含**口令与摘要）。
    pub fn check(&self, actor: &str, presented: &str) -> Result<(), String> {
        match self.digests.get(actor) {
            Some(expected) => {
                if presented.trim().is_empty() {
                    return Err(format!(
                        "actor `{actor}` 需要身份凭证，而这次加入没有出示 —— \
                         请把口令配到部署侧（客户端用 `DRAFTLINK_ACTOR_SECRET`，见 crates/server/README.md）"
                    ));
                }
                if digest_matches(expected, presented.trim()) {
                    Ok(())
                } else {
                    Err(format!(
                        "actor `{actor}` 的身份凭证不正确 —— 请与服务端部署方核对口令\
                         （服务端用 `--actor-secret {actor}=口令` 配置；口令变了要重启服务端）"
                    ))
                }
            }
            None => {
                if self.require_all {
                    Err(format!(
                        "本服务端要求身份凭证（`--require-credentials`），而 actor `{actor}` 没有配置口令 —— \
                         请让部署方用 `--actor-secret {actor}=口令` 为你配一个"
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// 一段**不含秘密**的自我描述（启动自述用）。
    #[must_use]
    pub fn describe(&self) -> String {
        let mode = if self.require_all {
            "一律要求凭证"
        } else {
            "按 actor 白名单"
        };
        if self.digests.is_empty() {
            return format!("{mode}；已配置 0 个 actor（谁都没配口令 ⇒ 与以前行为相同）");
        }
        format!(
            "{mode}；已配置 {} 个 actor：{}",
            self.digests.len(),
            self.configured_actors().join("、")
        )
    }
}

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 生产路径由 workspace lint 禁止。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn the_digest_binds_the_actor_and_is_stable() {
        let digest = credential_digest("alice", "s3cret");
        assert_eq!(digest.len(), 64, "sha256 的十六进制是 64 个字符");
        assert!(
            digest
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "必须是**小写**十六进制（大小写不一致会让两端算出不同的凭证）：{digest}"
        );
        // 稳定：同输入同输出（客户端与服务端各算一次，必须一致）。
        assert_eq!(digest, credential_digest("alice", "s3cret"));
        // 绑 actor：同一个口令换了 actor 就是另一份摘要。
        assert_ne!(digest, credential_digest("bob", "s3cret"));
        // 换口令就是另一份摘要。
        assert_ne!(digest, credential_digest("alice", "s3cret2"));
        // 不许出现"口令原文"。
        assert!(!digest.contains("s3cret"));
        // 方案前缀是显式的：换方案必须让新旧摘要互不通过。
        assert_eq!(CREDENTIAL_SCHEME, "draftlink-v1");
    }

    #[test]
    fn the_default_store_lets_everyone_in_but_a_configured_actor_needs_the_secret() {
        let store = CredentialStore::open();
        // ① 空台账 + 不强制 ⇒ 谁都能进（既有行为不变）。
        assert_eq!(store.check("alice", ""), Ok(()));
        assert_eq!(store.check("alice", "whatever"), Ok(()));
        assert!(!store.is_configured("alice"));

        // ② 配了口令的 actor：空凭证、错凭证都被拒，对凭证放行。
        let mut store = CredentialStore::open();
        store.assign("alice", "s3cret").unwrap();
        assert!(store.is_configured("alice"));
        assert!(store.check("alice", "").is_err());
        assert!(store.check("alice", "wrong").is_err());
        assert_eq!(
            store.check("alice", &credential_digest("alice", "s3cret")),
            Ok(())
        );
        // 名单外的人不受影响（白名单式保护）。
        assert_eq!(store.check("bob", ""), Ok(()));

        // ③ 显式关门：未配凭证的 actor 也被拒，理由必须点名怎么办。
        let strict = CredentialStore::open().require_all();
        let reason = strict.check("bob", "").unwrap_err();
        assert!(reason.contains("--actor-secret bob="), "{reason}");
        assert!(strict.requires_all());
    }

    #[test]
    fn refusal_reasons_never_leak_the_secret_or_the_digest() {
        let mut store = CredentialStore::open();
        store.assign("alice", "s3cret").unwrap();
        let digest = credential_digest("alice", "s3cret");
        for reason in [
            store.check("alice", "").unwrap_err(),
            store.check("alice", "wrong").unwrap_err(),
            CredentialStore::open()
                .require_all()
                .check("bob", "")
                .unwrap_err(),
        ] {
            assert!(!reason.contains("s3cret"), "理由里不许有口令：{reason}");
            assert!(!reason.contains(&digest), "理由里不许有摘要：{reason}");
            assert!(!reason.trim().is_empty());
        }
        // 自我描述同样不含秘密（它会被打进启动日志）。
        let described = store.describe();
        assert!(described.contains("alice"), "{described}");
        assert!(!described.contains("s3cret") && !described.contains(&digest));
        // 空台账的自述也要如实说"谁都没配"（不然读日志的人会以为已经保护了）。
        assert!(CredentialStore::open()
            .describe()
            .contains("谁都没配口令 ⇒ 与以前行为相同"));
        assert!(CredentialStore::open()
            .require_all()
            .describe()
            .contains("一律要求凭证"));
    }

    #[test]
    fn malformed_credential_assignments_are_refused_loudly() {
        let mut store = CredentialStore::open();
        assert!(store.assign("", "s").unwrap_err().contains("不能为空"));
        assert!(store.assign("  ", "s").unwrap_err().contains("不能为空"));
        assert!(store
            .assign("alice", "")
            .unwrap_err()
            .contains("口令不能为空"));
        store.assign("alice", "s").unwrap();
        // 同一个 actor 配两次：必须报错（后者静默覆盖前者是"配置错误的静默形态"）。
        let err = store.assign("alice", "s2").unwrap_err();
        assert!(err.contains("配了两次"), "{err}");
        // 名字两边带空白也要能查到（配置是手写的）。
        store.assign(" bob ", "b").unwrap();
        assert!(store.is_configured("bob"));
        assert_eq!(store.configured_actors(), vec!["alice", "bob"]);
    }

    #[test]
    fn digest_comparison_is_constant_time_in_shape_and_rejects_length_mismatch() {
        let a = credential_digest("alice", "s");
        assert!(digest_matches(&a, &a));
        // 改任意一个字符都必须不等（含首字符与末字符 —— 短路比较的经典漏洞）。
        for index in [0usize, 31, 63] {
            let mut bytes = a.clone().into_bytes();
            if let Some(cell) = bytes.get_mut(index) {
                *cell = if *cell == b'0' { b'1' } else { b'0' };
            }
            let mutated = String::from_utf8(bytes).unwrap_or_default();
            assert!(
                !digest_matches(&a, &mutated),
                "第 {index} 个字符改了却仍然相等"
            );
        }
        // 长度不同直接不等（不许 panic、不许读越界）。
        assert!(!digest_matches(&a, ""));
        assert!(!digest_matches(&a, "abcd"));
        assert!(!digest_matches(&a, &format!("{a}0")));
    }
}
