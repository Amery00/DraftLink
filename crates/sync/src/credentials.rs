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

/// **凭证台账**：`actor → 有效口令摘要（可多把）`，外加一个"是否一律要求凭证"的开头。
///
/// 默认（[`CredentialStore::open`]）= 空台账 + 不强制：**未配口令的 actor 照常入室**，
/// 行为与 CHG-2026-007 之前逐字相同（这是既有判据、时序用例与长跑都不受影响的全部理由）。
///
/// # 为什么一个 actor 可以有多把有效口令（第 77 轮：轮换）
///
/// 在此之前，改口令的手段是"改启动参数 + 重启"，而那是一次**硬切换**：重启的那一刻，
/// 所有还没拿到新口令的客户端**一起被挡在门外**（生产里这意味着整组人停工，等着运维逐个换）。
/// 轮换窗口把这件事拆成三步、每步都不停机：**先加新的（新旧同时有效）→ 分发 → 再删旧的**。
///
/// 它还顺手压小了一个更严重的洞：明文链路上的摘要可以被**重放**（G-52 的①，TLS 未上）。
/// 一份被嗅探到的摘要在"口令没换"期间一直好用，而轮换是今天**唯一**能让它失效的手段。
/// 也就是说轮换不是运维便利，它是重放风险的**缓解措施**（不是替代品 —— 链路加密仍未做）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CredentialStore {
    /// actor → **有效摘要列表**（`[0]` 是当前口令；其余是轮换期仍然生效的旧口令）。
    ///
    /// 为什么保留顺序：自述里要说清"哪一把是当前的"（读配置的人靠它判断该分发哪一把），
    /// 而"新旧"这件事在摘要里看不出来（摘要不可逆）。**顺序就是配置里的书写顺序。**
    digests: BTreeMap<String, Vec<String>>,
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

    /// 某个 actor 现在有**几把**有效口令（`0` = 没配；`>1` = 轮换窗口开着）。
    #[must_use]
    pub fn valid_secret_count(&self, actor: &str) -> usize {
        self.digests.get(actor).map_or(0, Vec::len)
    }

    /// **正在轮换**的 actor（同时有多把有效口令）与各自把数 —— 启动自述要显眼地说出来。
    ///
    /// 为什么必须可见：轮换窗口的关闭动作是"删掉旧口令 + 重启"，那是一件**人要做**的事。
    /// 而"我加了口令就忘了删旧的"会留下一个静默的长尾状态：旧口令**一直**有效
    /// （被解雇的人、泄漏过的口令都能一直进来）。日志里那行"正在轮换"就是提醒，
    /// 而且它每一轮启动都出现一次 —— 不会被埋进历史。
    #[must_use]
    pub fn rotating_actors(&self) -> Vec<(&str, usize)> {
        self.digests
            .iter()
            .filter(|(_, digests)| digests.len() > 1)
            .map(|(actor, digests)| (actor.as_str(), digests.len()))
            .collect()
    }

    /// 给某个 actor 配口令（服务端启动参数用）。
    ///
    /// **同一个 actor 可以配多把**（轮换：`--actor-secret alice=新 --actor-secret alice=旧`），
    /// 但**同一把口令不能配两次**。
    ///
    /// # Errors
    /// 空 actor、空口令、以及**同一个 actor 配了同一把口令两次**都返回可读的中文理由。
    ///
    /// 为什么"重复同一把"必须报错：它不是轮换 —— 把同一个摘要放进列表两次不会让任何东西
    /// 变得更有效，只会让"我配了两把（以为在做轮换）"变成一个**看起来在轮换、实际没换**的状态。
    /// 配置错误的代价应该是启动失败，不是静默（与第 68 轮"重复即报错"同一条纪律，
    /// 只是把"重复"的判据从"actor 出现两次"精确到"**摘要**出现两次"）。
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
        let digest = credential_digest(actor, secret);
        let entry = self.digests.entry(actor.to_string()).or_default();
        if entry.contains(&digest) {
            return Err(format!(
                "actor `{actor}` 的这把口令已经配过了 —— 重复一遍**不是轮换**\
                 （同一个摘要写两次不会让任何东西更有效，只会让「我以为在轮换」变成事实上的没换）；\
                 轮换请把**新旧两把不同的口令**各写一次"
            ));
        }
        entry.push(digest);
        Ok(())
    }

    /// **入室检查**：`Ok(())` = 放行；`Err(可操作理由)` = 拒绝。
    ///
    /// 四种情形：
    /// 1. 该 actor 配了一口令 ⇒ 出示的摘要必须与**那一把**逐字节相等（常量时间比较）；
    /// 2. 该 actor 配了**多把**（轮换期）⇒ 与**任何一把**相等都放行，但比较**不许短路**
    ///    （见 [`digest_matches_any`]）；
    /// 3. 没配口令 + [`Self::requires_all`] ⇒ 拒绝（并告诉对方怎么配）；
    /// 4. 没配口令 + 不强制 ⇒ 放行（默认：与 CHG-2026-007 之前行为相同）。
    ///
    /// # Errors
    /// 拒绝时返回面向用户的中文理由（**不含**口令与摘要，也**不透露**有几把有效口令）。
    pub fn check(&self, actor: &str, presented: &str) -> Result<(), String> {
        match self.digests.get(actor) {
            Some(expected) => {
                if presented.trim().is_empty() {
                    return Err(format!(
                        "actor `{actor}` 需要身份凭证，而这次加入没有出示 —— \
                         请把口令配到部署侧（客户端用 `DRAFTLINK_ACTOR_SECRET`，见 crates/server/README.md）"
                    ));
                }
                if digest_matches_any(expected, presented.trim()) {
                    Ok(())
                } else {
                    Err(format!(
                        "actor `{actor}` 的身份凭证不正确 —— 请与服务端部署方核对口令\
                         （服务端用 `--actor-secret {actor}=口令` 配置；若正在轮换，\
                         可能同时有多把有效口令，请确认你手上的是**当前**那一把；配置改了要重启服务端）"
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
        let base = format!(
            "{mode}；已配置 {} 个 actor：{}",
            self.digests.len(),
            self.configured_actors().join("、")
        );
        let rotating = self.rotating_actors();
        if rotating.is_empty() {
            return base;
        }
        // 轮换窗口是**人要去关**的东西 ⇒ 这一句必须出现在每一次启动自述里（含心跳）。
        format!(
            "{base}；⚠️ 正在轮换的 actor：{} —— \
             新旧口令**同时有效**，分发完成后请删掉旧口令并重启，否则旧口令一直有效",
            rotating
                .iter()
                .map(|(actor, count)| format!("{actor}（{count} 把）"))
                .collect::<Vec<_>>()
                .join("、")
        )
    }
}

/// **与多把有效口令比较**（轮换期用）：任何一把相等即放行，但**不许短路**。
///
/// # 为什么单独一个函数、而且非短路
///
/// 单把口令时只有一个分支，因此"比较要常量时间"这一条只在**加了轮换之后**才出现新的破口：
/// 写成 `expected.iter().any(|d| digest_matches(d, presented))` 会在**第一把命中时立刻返回**
/// ⇒ "我命中的是第一把还是第二把"可以靠耗时被区分出来。摘要比较是攻击者能反复触发的路径
/// （每次 join 一次），因此这里必须把每一把都比较一遍（逐位或累积，绝不提前返回）。
///
/// 这条性质**从外面看不出来**（计时判据在本仓不可靠），因此由一条**源码形状**判据盯着
/// （`credentials.rs` 测试模块里的 `the_multi_secret_comparison_does_not_short_circuit`，
/// 带自检）—— 与 B-75 / G-87 那一族同一个取舍：能被反复触发的路径，宁可要一条粗糙的哨兵。
#[must_use]
pub fn digest_matches_any(expected: &[String], presented: &str) -> bool {
    let mut hit = false;
    for digest in expected {
        hit |= digest_matches(digest, presented);
    }
    hit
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
        // **同一把口令配两次**：必须报错 —— 它不是轮换（后者静默"以为在轮换"）。
        let err = store.assign("alice", "s").unwrap_err();
        assert!(err.contains("已经配过了"), "{err}");
        assert!(
            err.contains("不是轮换"),
            "拒绝理由必须点明「重复不是轮换」，否则运维会以为自己做对了：{err}"
        );
        // 而且被拒的那一次**不许**改动台账（拒绝之后还是 1 把）。
        assert_eq!(store.valid_secret_count("alice"), 1);
        // 名字两边带空白也要能查到（配置是手写的）。
        store.assign(" bob ", "b").unwrap();
        assert!(store.is_configured("bob"));
        assert_eq!(store.configured_actors(), vec!["alice", "bob"]);
    }

    // --- 轮换（第 77 轮：G-52 的②）-------------------------------------------

    /// **轮换窗口**：新旧两把同时有效，窗口关掉之后旧的那把立刻失效。
    ///
    /// 这条判据按**三步流程**走一遍（就是 README 里写给运维的那三步），
    /// 因为"轮换"这件事的全部内容就是"这三步各自的效果"：
    /// ① 新旧同时有效（分发期）→ ② 删掉旧口令 → ③ 旧口令进不来、新口令照常。
    #[test]
    fn rotation_keeps_both_secrets_valid_until_the_old_one_is_removed() {
        // ① 只有旧口令。
        let mut store = CredentialStore::open();
        store.assign("alice", "old").unwrap();
        assert_eq!(store.valid_secret_count("alice"), 1);
        assert!(store.rotating_actors().is_empty());
        assert_eq!(
            store.check("alice", &credential_digest("alice", "old")),
            Ok(())
        );
        assert!(store
            .check("alice", &credential_digest("alice", "new"))
            .is_err());

        // ② 加上新口令（**第一次出现"同一个 actor 两把"**：这是轮换窗口）。
        store.assign("alice", "new").unwrap();
        assert_eq!(store.valid_secret_count("alice"), 2);
        assert_eq!(store.rotating_actors(), vec![("alice", 2)]);
        assert_eq!(
            store.check("alice", &credential_digest("alice", "old")),
            Ok(()),
            "窗口开着时**旧口令必须照常能进** —— 否则这不是轮换，是一次硬切换"
        );
        assert_eq!(
            store.check("alice", &credential_digest("alice", "new")),
            Ok(()),
            "新口令当然要能进"
        );
        assert!(
            store
                .check("alice", &credential_digest("alice", "other"))
                .is_err(),
            "第三把从来不存在的口令不许进"
        );

        // ③ 关掉窗口（= 部署侧删掉旧口令并重启；这里是"重新配一份台账"）。
        let mut closed = CredentialStore::open();
        closed.assign("alice", "new").unwrap();
        assert!(
            closed.rotating_actors().is_empty(),
            "只剩一把 ⇒ 不再显示「正在轮换」"
        );
        assert_eq!(
            closed.check("alice", &credential_digest("alice", "new")),
            Ok(())
        );
        assert!(
            closed
                .check("alice", &credential_digest("alice", "old"))
                .is_err(),
            "窗口关掉之后旧口令必须**立刻**失效（这正是轮换的目的：把重放的窗口压小）"
        );
    }

    /// **轮换状态必须出现在自述里**（它是"人要记得去关的窗口"，藏起来就等于没做）。
    #[test]
    fn an_open_rotation_window_is_visible_and_still_leaks_nothing() {
        let mut store = CredentialStore::open();
        store.assign("alice", "rot-old-2c7").unwrap();
        store.assign("alice", "rot-new-9f1").unwrap();
        store.assign("bob", "b0b").unwrap();
        let described = store.describe();
        assert!(
            described.contains("正在轮换的 actor") && described.contains("alice（2 把）"),
            "自述必须点出谁在轮换、几把：{described}"
        );
        assert!(
            described.contains("删掉旧口令并重启"),
            "自述必须说清**怎么关掉**这个窗口：{described}"
        );
        assert!(
            !described.contains("bob（2 把）"),
            "没在轮换的 actor 不该被算进去：{described}"
        );
        // 秘密一个字都不许出现（这段文本会进日志、CI 输出与工单）。
        // 夹具刻意用**不可能出现在提示语里**的取值：否则断言会被措辞碰瓷
        // （第一版就撞上了 —— 提示语里本来就有"旧口令"这三个字）。
        for secret in ["rot-old-2c7", "rot-new-9f1"] {
            let digest = credential_digest("alice", secret);
            assert!(!described.contains(secret), "自述里不许有口令：{described}");
            assert!(
                !described.contains(&digest),
                "自述里不许有摘要：{described}"
            );
        }
        // 拒绝理由同样**不透露有几把**（攻击者不该从错误信息里数出轮换状态）。
        let reason = store
            .check("alice", &credential_digest("alice", "other"))
            .unwrap_err();
        assert!(
            !reason.contains("2 把") && !reason.contains("两把"),
            "{reason}"
        );
    }

    /// **多把口令的比较不许短路**（这条性质从外面看不出来，只能用源码形状钉住）。
    ///
    /// 为什么它值一条判据：`expected.iter().any(|d| digest_matches(d, presented))` 写起来更顺眼，
    /// 但它会在**第一把命中时立刻返回** ⇒ "我命中的是第一把还是第二把"可以靠耗时被区分。
    /// 单把口令时不存在这个问题（只有一个分支）—— 也就是说这是**加了轮换之后才出现**的新风险。
    ///
    /// 边界写清（与 B-75 / G-87 那一族同一个取舍）：这是**源码文本**判据，不是计时判据；
    /// 它盯的是"有没有把比较写成短路形态"，而且自带夹具自检（一个永远绿的哨兵比没有更糟）。
    #[test]
    fn the_multi_secret_comparison_does_not_short_circuit() {
        let source = include_str!("credentials.rs");
        let body = function_body(source, "fn digest_matches_any(")
            .unwrap_or_else(|| panic!("源码里必须能找到 `digest_matches_any` 的函数体"));
        // 夹具自检：解析器必须真的取到了那个函数体（不是空串、也不是别的函数）。
        assert!(
            body.contains("digest_matches(") && body.contains("expected"),
            "取到的函数体看起来不对：{body}"
        );
        let hits = short_circuit_forms(body);
        assert!(
            hits.is_empty(),
            "多把口令的比较出现了短路形态 {hits:?} —— 那会让「命中的是第几把」靠耗时泄漏出去：\n{body}"
        );
        assert!(
            body.contains("|="),
            "它必须是**累积式**比较（逐位或不累积、把每一把都比一遍）：\n{body}"
        );

        // **判据自检**：喂一份"短路版"，检查器必须报出它。
        let short_circuited = "fn digest_matches_any(expected: &[String], presented: &str) -> bool {\n    expected.iter().any(|d| digest_matches(d, presented))\n}\n";
        assert!(
            !short_circuit_forms(short_circuited).is_empty(),
            "短路版必须被报出来，否则这条判据没有牙齿"
        );
    }

    /// 取一个函数的函数体（从签名行到与之配对的收尾大括号），供源码形状判据使用。
    fn function_body<'a>(source: &'a str, signature: &str) -> Option<&'a str> {
        let start = source.find(signature)?;
        let rest = source.get(start..)?;
        let mut depth = 0usize;
        let mut seen_open = false;
        for (offset, ch) in rest.char_indices() {
            match ch {
                '{' => {
                    depth = depth.saturating_add(1);
                    seen_open = true;
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    if seen_open && depth == 0 {
                        return rest.get(..offset.saturating_add(1));
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// 一段函数体里出现的**短路形态**（空 = 合格）。
    fn short_circuit_forms(body: &str) -> Vec<&'static str> {
        [
            ".any(",
            ".find(",
            ".position(",
            ".all(",
            "return true",
            "break;",
        ]
        .into_iter()
        .filter(|needle| body.contains(needle))
        .collect()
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
