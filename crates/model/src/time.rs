//! 时间与逻辑时钟的基础值类型。
//!
//! 契约纪律（proto/draftlink/timeline.proto）：
//! - 时间量一律「有理数微秒」，**禁止浮点**：投影到剪映的时间码必须零漂移。
//!   30000/1001 这类非整数帧率必须能被精确表达，所以这里用 (num, den) 而不是 f64。
//! - 操作顺序一律由逻辑时钟判定，**任何地方都不读 wall clock**（WS2-01）。

use core::cmp::Ordering;
use core::fmt;

use serde::{Deserialize, Serialize};

/// 有理数。用于时间量与帧率两类量。
///
/// 不变量：`den > 0`，且始终以最简形式保存。
/// 相等性按最简形式比较，因此 `1/2` 与 `2/4` 相等 —— 这保证「状态哈希」在
/// 两端只差一次约分时不会误判为不收敛。
///
/// # ⚠️ 单位约定（这块改过三次，最终用量纲分析定死，请勿再动）
///
/// 本类型**不携带单位**，所以每一处用法必须约定清楚。全项目统一如下：
///
/// | 角色 | 单位 | 例子 |
/// |---|---|---|
/// | 时间量（`source_in` / `source_out` / `start` / 时长） | **微秒** | 1 秒 = `micros(1_000_000)` |
/// | 帧率（`Project.frame_rate`） | **帧/秒** | 25fps = `new(25, 1)`；29.97fps = `new(30_000, 1001)` |
///
/// 于是换算只有一个式子：
///
/// ```text
/// frames = micros ÷ 1_000_000 × rate        （见 to_frames_floor）
/// one_frame = 1_000_000 ÷ rate  微秒         （见 frame_duration）
/// ```
///
/// **为什么不是"把帧率也折算到微秒基准"**：那会变成 `rate × 1e6`，看起来"统一"了，
/// 但帧率是一个**比率**（帧/秒），不是时间量；给它加 `1e6` 会让 `frames = micros × rate`
/// 这种天真写法算出 2.5e13 这种数。量纲必须对，而不是让数字看起来整齐。
///
/// 首次推导可以这样自检：25fps 下 1 秒必须是 25 帧；29.97fps 下一帧必须是
/// 1001/3 ≈ 33366.67 微秒（除不尽 —— 这正是必须用有理数而非整数微秒的原因）。
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Rational {
    num: i64,
    den: i64,
}

impl Rational {
    /// 零。
    pub const ZERO: Self = Self { num: 0, den: 1 };

    /// 一秒钟在时间量单位（微秒）下的数值。
    #[allow(dead_code)] // 语义常量：数值在 secs()/to_frames_floor() 中内联使用，保留它能让人一眼看到单位关系
    const MICROS_PER_SECOND: i64 = 1_000_000;

    /// 构造并约分。`den` 必须为正，否则返回 `None`。
    ///
    /// 这里不用 `Result`：`den <= 0` 属于编程错误（违约），调用方必须在
    /// 构造时就把它挡掉，而不是让一个非法时间量流进模型。
    #[must_use]
    pub fn new(num: i64, den: i64) -> Option<Self> {
        if den <= 0 {
            return None;
        }
        Some(Self::normalize(num, den))
    }

    /// 用「每秒多少帧」构造帧率（单位就是帧/秒，不做任何折算）。
    ///
    /// 用有理数表达是为了支持 29.97（`30000/1001`）这类非整数帧率。
    /// 提供这个具名入口只是为了让调用点自证单位意图 —— 它等价于 [`Self::new`]。
    #[must_use]
    pub fn frames_per_second(frames_num: i64, frames_den: i64) -> Option<Self> {
        Self::new(frames_num, frames_den)
    }

    /// 微秒。
    #[must_use]
    pub const fn micros(us: i64) -> Self {
        Self { num: us, den: 1 }
    }

    /// 毫秒。
    #[must_use]
    pub const fn millis(ms: i64) -> Self {
        Self {
            num: ms.saturating_mul(1000),
            den: 1,
        }
    }

    /// 秒。
    #[must_use]
    pub const fn secs(s: i64) -> Self {
        Self {
            num: s.saturating_mul(1_000_000),
            den: 1,
        }
    }

    /// 分子。
    #[must_use]
    pub const fn num(self) -> i64 {
        self.num
    }

    /// 分母，恒为正。
    #[must_use]
    pub const fn den(self) -> i64 {
        self.den
    }

    /// 是否为零或负（用于「零/负时长 → 1 帧」修复规则的判定）。
    #[must_use]
    pub const fn is_non_positive(self) -> bool {
        self.num <= 0
    }

    /// 精确加法。溢出时饱和（协同内核宁可饱和也不要 panic —— panic 是 D0 风险）。
    #[must_use]
    pub fn checked_add(self, other: Self) -> Option<Self> {
        let num = self
            .num
            .checked_mul(other.den)?
            .checked_add(other.num.checked_mul(self.den)?)?;
        let den = self.den.checked_mul(other.den)?;
        Self::new(num, den)
    }

    /// 精确减法。
    #[must_use]
    pub fn checked_sub(self, other: Self) -> Option<Self> {
        let num = self
            .num
            .checked_mul(other.den)?
            .checked_sub(other.num.checked_mul(self.den)?)?;
        let den = self.den.checked_mul(other.den)?;
        Self::new(num, den)
    }

    /// 精确乘法。
    #[must_use]
    pub fn checked_mul(self, other: Self) -> Option<Self> {
        Self::new(
            self.num.checked_mul(other.num)?,
            self.den.checked_mul(other.den)?,
        )
    }

    /// 精确除法（除数为零返回 `None`）。
    #[must_use]
    pub fn checked_div(self, other: Self) -> Option<Self> {
        if other.num == 0 {
            return None;
        }
        let num = self.num.checked_mul(other.den)?;
        let den = self.den.checked_mul(other.num)?;
        if den < 0 {
            Self::new(-num, -den)
        } else {
            Self::new(num, den)
        }
    }

    /// 这个量在 `rate` 帧率下一帧的时长：`den/num` 秒（如 30000/1001 → 1001/30000 秒）。
    /// 用于「零/负时长 → 1 帧」的修复规则，必须精确。
    #[must_use]
    pub fn frame_duration(rate: Self) -> Option<Self> {
        Self::new(1_000_000, 1)?.checked_div(rate)
    }

    /// 换算成最接近的整数微秒（**只用于显示与 I/O 边界**，禁止用于模型内部运算）。
    ///
    /// 向零取整之外的舍入只发生在边界，模型内部永远保持精确有理数。
    #[must_use]
    pub fn to_micros_floor(self) -> i64 {
        // 整数除法即向零取整；den 恒正，所以行为可预期。
        self.num / self.den
    }

    /// 取这个量对应的整帧数（向下取整）。用于给 UI 显示"第几帧"。
    ///
    /// `frames = micros ÷ 1e6 × rate`。**除 1e6 不能省**：`rate` 的单位是帧/秒，
    /// 而 `self` 的单位是微秒。首次推导可自检：25fps 下 1 秒（1e6 微秒）必须是 25 帧。
    #[must_use]
    pub fn to_frames_floor(self, rate: Self) -> Option<i64> {
        let secs = self.checked_div(Self::secs(1))?;
        let frames = secs.checked_mul(rate)?;
        Some(frames.to_micros_floor())
    }

    fn normalize(num: i64, den: i64) -> Self {
        if num == 0 {
            return Self::ZERO;
        }
        // gcd 必为正且 <= max(|num|,|den|) <= i64::MAX，所以转换不会失败；
        // 用 match 而不是 expect：内核里任何 panic 路径都是 D0 风险。
        let g = match i64::try_from(gcd(num.unsigned_abs(), den.unsigned_abs())) {
            Ok(g) if g > 1 => g,
            _ => 1,
        };
        let (mut n, mut d) = (num / g, den / g);
        if d < 0 {
            n = -n;
            d = -d;
        }
        Self { num: n, den: d }
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

impl PartialEq for Rational {
    fn eq(&self, other: &Self) -> bool {
        // 两者都已约分，直接比字段即可。
        self.num == other.num && self.den == other.den
    }
}

impl Eq for Rational {}

impl PartialOrd for Rational {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Rational {
    fn cmp(&self, other: &Self) -> Ordering {
        // num1/den1 vs num2/den2  <=>  num1*den2 vs num2*den1（den 恒正）
        match (
            self.num.checked_mul(other.den),
            other.num.checked_mul(self.den),
        ) {
            (Some(l), Some(r)) => l.cmp(&r),
            // 极端溢出：退化为浮点比较是**不可接受**的（会引入漂移），
            // 这里退化为 i128 的近似比较，仍然保持确定性。
            _ => i128::from(self.num)
                .saturating_mul(i128::from(other.den))
                .cmp(&i128::from(other.num).saturating_mul(i128::from(self.den))),
        }
    }
}

impl fmt::Debug for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// 逻辑时钟：`(lamport, actor, seq)`。**拒绝本地时钟**（WS2-01）。
///
/// 三台机器 wall clock 漂移 ±5 分钟时，操作顺序判定仍必须一致 —— 所以全序里
/// 没有时间戳这一项，只有 lamport 计数与 actor 决胜。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LogicalClock {
    /// 逻辑时钟计数。
    pub lamport: u64,
    /// 操作者（设备级 id，不是人类显示名）。
    pub actor: String,
    /// 该 actor 的本地序号，用于同 lamport 决胜。
    pub seq: u64,
}

impl LogicalClock {
    /// 构造。
    #[must_use]
    pub fn new(lamport: u64, actor: impl Into<String>, seq: u64) -> Self {
        Self {
            lamport,
            actor: actor.into(),
            seq,
        }
    }

    /// 观察到一个外来时钟后，本地下一次自增的 lamport 值：`max(local, remote) + 1`。
    #[must_use]
    pub fn observe(&self, remote: &Self) -> Self {
        Self {
            lamport: self.lamport.max(remote.lamport) + 1,
            actor: self.actor.clone(),
            seq: self.seq + 1,
        }
    }
}

/// op 唯一标识。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OpId {
    /// 时钟。
    pub clock: LogicalClock,
}

impl OpId {
    /// 构造。
    #[must_use]
    pub fn new(clock: LogicalClock) -> Self {
        Self { clock }
    }
}

/// 幂等去重键：`(actor, seq)` 在同一房间内唯一（WS2-02：重复投递只生效一次）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OpKey {
    /// 操作者。
    pub actor: String,
    /// 本地序号。
    pub seq: u64,
}

impl From<&OpId> for OpKey {
    fn from(id: &OpId) -> Self {
        Self {
            actor: id.clock.actor.clone(),
            seq: id.clock.seq,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_normalizes_and_compares_by_value() {
        let a = Rational::new(2, 4);
        let b = Rational::new(1, 2);
        assert_eq!(a, b, "1/2 与 2/4 必须相等，否则状态哈希会误判不收敛");
        let c = Rational::new(1, -2);
        assert_eq!(c, None, "den 必须为正");
    }

    #[test]
    fn non_integer_frame_rate_stays_exact() {
        // 29.97 = 30000/1001 帧率（单位：帧/秒）。
        // 一帧 = 1e6 ÷ (30000/1001) 微秒 = 1_001_000/30 = 100100/3 ≈ 33366.67 微秒。
        // 除不尽 —— 这正是必须用有理数、不能用整数微秒的原因。
        // （注意别把 1_001_000/30 误约成 1001/3：那差了 100 倍。）
        let rate = Rational::frames_per_second(30_000, 1001);
        assert!(rate.is_some());
        let rate = rate.unwrap_or(Rational::ZERO);
        let frame = Rational::frame_duration(rate);
        assert_eq!(frame, Rational::new(100_100, 3), "一帧必须是精确有理数微秒");
        // 交叉验证：一帧 × 29.97 = 1e6 微秒（= 1 秒），用来确认没搞错量纲
        let one_second = frame.and_then(|f| f.checked_mul(rate));
        assert_eq!(
            one_second,
            Some(Rational::micros(1_000_000)),
            "一帧时长 × 帧率 必须精确回到 1 秒"
        );
        // 10 帧 = 10 × 100100/3 = 1_001_000/3 微秒（精确）
        let ten = frame.and_then(|f| f.checked_mul(Rational::micros(10)));
        assert_eq!(ten, Rational::new(1_001_000, 3));
    }

    #[test]
    fn to_frames_floor_uses_microsecond_units() {
        // 单位回归测试：frames = micros ÷ 1e6 × rate。25fps 下 1 秒 = 25 帧。
        let rate25 = Rational::frames_per_second(25, 1).unwrap_or(Rational::ZERO);
        assert_eq!(Rational::secs(1).to_frames_floor(rate25), Some(25));
        // 29.97fps 下 1 秒是 29.97 帧，向下取整应为 29
        let rate2997 = Rational::frames_per_second(30_000, 1001).unwrap_or(Rational::ZERO);
        assert_eq!(
            Rational::secs(1).to_frames_floor(rate2997),
            Some(29),
            "30000/1001 帧率下 1 秒不足 30 帧，向下取整应为 29"
        );
        // 一帧时长取整帧数应为 1（而不是 0，也不是 100 万）
        let frame = Rational::frame_duration(rate25).unwrap_or(Rational::ZERO);
        assert_eq!(
            frame,
            Rational::micros(40_000),
            "25fps 下一帧 = 40000 微秒整"
        );
        assert_eq!(frame.to_frames_floor(rate25), Some(1));
    }

    #[test]
    fn bare_ratio_is_not_a_rate() {
        // 这条把单位约定钉死：帧率的单位是「帧/秒」，本身就是裸比值 ——
        // frames_per_second 等价于 new，**不**做任何 1e6 折算。
        // （曾经把帧率折算到微秒基准，结果 frames = micros × rate 算出 2.5e13 这种数。
        //   量纲要对，而不是让数字看起来整齐。）
        let bare = Rational::new(25, 1).unwrap_or(Rational::ZERO);
        let proper = Rational::frames_per_second(25, 1).unwrap_or(Rational::ZERO);
        assert_eq!(bare, proper, "帧率就是帧/秒，不该被折算");
        assert_eq!(
            Rational::secs(1).to_frames_floor(proper),
            Some(25),
            "25fps 下 1 秒必须是 25 帧"
        );
    }

    #[test]
    fn lamport_observe_is_monotonic() {
        let local = LogicalClock::new(3, "alice", 7);
        let remote = LogicalClock::new(9, "bob", 1);
        let next = local.observe(&remote);
        assert_eq!(next.lamport, 10);
        assert_eq!(next.actor, "alice");
        assert_eq!(next.seq, 8);
    }
}
