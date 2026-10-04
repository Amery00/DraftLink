//! **媒体边界的单位**：把"这个数是秒还是微秒"从注释变成**类型**（G-75 / B-57）。
//!
//! # 为什么需要一个独立类型（而不是一句注释）
//!
//! `draftlink_model::Rational` **不携带单位**：在模型里它的数值一律表示**微秒**
//! （`Rational::micros(us)`、`to_micros_floor()`），而 ffprobe 给的时长是**秒**
//! （`"12.345000"`）。同一个类型两种单位，`to_micros_floor()` 就成了一个**静默**的陷阱：
//! 它不报错，只是把 2 秒读成 **2 微秒** —— B-57 的实况正是如此
//! （"1 秒正弦 + 1 秒静音"的素材被判成一条**零线**波形，全部采样挤进最后一个桶）。
//!
//! 本仓已经在"单位"上付过六次代价（B-01 / B-02 / B-11 / B-29 / B-31 / B-57），
//! 因此这里不再用"具名构造函数 + 注释"（`Rational::frames_per_second` 那一档还不够：
//! 单位在 `let x = probe.duration;` 这一行就丢了），而是让它**不可表达**：
//!
//! - [`Seconds`] 里装着 `Rational`，但**不实现 `Deref`**、也**没有** `to_micros_floor`；
//! - 唯一的换算是 [`Seconds::to_micros`]，名字里写着目标单位；
//! - 于是 B-57 那种写法（拿探测到的时长直接 `to_micros_floor()`）**编译不过** ——
//!   这一条在本轮被实测过一次（见 `known-gaps.md` 第 75/76 轮的证伪实验）。
//!
//! 序列化与原来**逐字节相同**（`#[serde(transparent)]`）：探测结果进过 JSON 的形状不变。

use draftlink_model::Rational;
use serde::{Deserialize, Serialize};

/// 一段时间量，单位是**秒**（ffprobe 的十进制秒，如 `"12.345000"`）。
///
/// # 怎么用
///
/// - 探测结果里出现这个类型（[`crate::probe::MediaProbe::duration`] 等）⇒ 它是**秒**；
/// - 要拿微秒必须显式换算（[`Self::to_micros`]）——"忘了换算"这件事再也写不出来；
/// - 要把它当成裸秒数（诊断输出、与 ffprobe 文本对账）用 [`Self::value`]。
///
/// # 刻意**没有**的东西
///
/// 没有 `Deref<Target = Rational>`、没有 `From<Rational>`、没有 `to_micros_floor`。
/// 三者都会把 B-57 的错误重新变得可写（`Rational` 的 `to_micros_floor` 在秒值上
/// 恰好是那个 10⁻⁶ 倍的错）。**方便是这里的敌人。**
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seconds(Rational);

impl Seconds {
    /// 零秒。
    pub const ZERO: Self = Self(Rational::ZERO);

    /// **数值即秒**（名字长是刻意的：写下 `seconds_value` 的人会先想一下单位）。
    #[must_use]
    pub const fn seconds_value(value: Rational) -> Self {
        Self(value)
    }

    /// **唯一的换算处**：秒 → 整数**微秒**（下取整）。
    ///
    /// `None` 只在**溢出**时出现。有效性的判断（"必须 > 0 才是有效时长"）属于消费方
    /// —— 例如 [`crate::waveform::duration_us_of`] —— 因为"0 秒"与"不知道"是两件事，
    /// 而这里只回答"这个数换算出来是多少"。
    ///
    /// 为什么用 `checked_mul` 而不是 `saturating_mul`：饱和会把一个荒谬的输入
    /// 变成一个"看起来正常"的极大时长，而本仓的口径是"不知道就说不知道"。
    #[must_use]
    pub fn to_micros(self) -> Option<i64> {
        let micros = self.0.checked_mul(Rational::secs(1))?;
        Some(micros.to_micros_floor())
    }

    /// 是否为正（严格大于 0 秒）。
    #[must_use]
    pub fn is_positive(self) -> bool {
        !self.0.is_non_positive()
    }
}

/// 人可读的形态：**精确有理数 + 单位后缀**（`"12345/1000s"`）。
///
/// 为什么不实现成裸数字：那会让人把它的输出当成微秒（本仓其余地方的数字都是微秒）。
/// 单位跟着数字走。
impl std::fmt::Display for Seconds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}s", self.0.num(), self.0.den())
    }
}

// ⚠️ **刻意没有** `From<Seconds> for Rational`、没有 `Deref`、没有 `value()`：
// 只要能拿到裸 `Rational`，`to_micros_floor()` 就又能写出来 —— 而那正是 B-57。
// 要微秒只有 [`Seconds::to_micros`] 一条路（这几条"没有"由 `known-gaps.md` 第 76 轮的
// 证伪实验证明：写 `seconds.to_micros_floor()` 得到 E0599）。

#[cfg(test)]
mod tests {
    // 测试代码允许 unwrap/expect/panic —— 它们失败的方式就是"测试红"。
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// B-57 的实况就是这条判据要防的事：**12.345 秒必须是 12345000 微秒**。
    ///
    /// 同一个数若被当成微秒（`Rational::new(12345, 1000).to_micros_floor()`），
    /// 结果是 **12** —— 差 10⁶ 倍，而且不报错。两条断言一起把这个差异钉住。
    #[test]
    fn seconds_convert_to_the_micros_the_rest_of_the_model_speaks() {
        let seconds = Seconds::seconds_value(Rational::new(12_345, 1000).unwrap());
        assert_eq!(seconds.to_micros(), Some(12_345_000));
        assert_eq!(
            Rational::new(12_345, 1000).unwrap().to_micros_floor(),
            12,
            "**这就是 B-57**：把一个秒值直接当微秒读，得到 12（而且不报错）。\
             第 76 轮起探测结果的时长是 `Seconds`，拿不到裸 `Rational` ⇒ 这种写法编译不过"
        );
        // 2 秒（整）与 29.97fps 的一帧时长（除不尽）都对得上。
        assert_eq!(
            Seconds::seconds_value(Rational::new(2, 1).unwrap()).to_micros(),
            Some(2_000_000)
        );
        assert_eq!(
            Seconds::seconds_value(Rational::new(1001, 30_000).unwrap()).to_micros(),
            Some(33_366),
            "一帧 1001/30000 秒 ⇒ 33366.67 微秒，下取整 33366"
        );
        // 显示形态带着单位（否则输出会被当成微秒 —— 本仓其余地方的数字都是微秒）。
        // 有理数在构造时已约分：12345/1000 = 2469/200（同一个数，同一个瞬间）。
        assert_eq!(seconds.to_string(), "2469/200s");
        assert_eq!(
            Rational::new(2_469, 200).unwrap(),
            Rational::new(12_345, 1000).unwrap(),
            "夹具自检：约分前后的两个写法必须是同一个数"
        );
    }

    /// **`Rational::secs(1)` 不是"一秒"这个数值** —— 它是"一秒在微秒单位下的数值"。
    ///
    /// 这一条是单位纪律本身：想写"一秒"必须说清是哪一种（`Rational::secs(1)` = 1000000 微秒，
    /// `Rational::new(1,1)` = 1 秒）。不做换算而把两者混用，就是 B-57。
    #[test]
    fn secs_and_new_are_different_numbers_for_the_same_instant() {
        assert_ne!(Rational::secs(1), Rational::new(1, 1).unwrap());
        assert_eq!(Rational::secs(1), Rational::micros(1_000_000));
        assert_eq!(
            Seconds::seconds_value(Rational::new(1, 1).unwrap()).to_micros(),
            Some(1_000_000)
        );
    }

    /// 边界：0 秒、负秒、溢出。
    ///
    /// 0 与负数**换算得出来**（这是算术），"算不算有效时长"由消费方判断；
    /// 溢出返回 `None`（不饱和 —— 饱和会把荒谬输入变成一个"看起来正常"的极大值）。
    #[test]
    fn zero_negative_and_overflow_are_told_apart() {
        assert_eq!(Seconds::ZERO.to_micros(), Some(0));
        assert!(!Seconds::ZERO.is_positive());
        let negative = Seconds::seconds_value(Rational::new(-3, 2).unwrap());
        assert_eq!(negative.to_micros(), Some(-1_500_000));
        assert!(!negative.is_positive());
        assert_eq!(
            Seconds::seconds_value(Rational::micros(i64::MAX)).to_micros(),
            None,
            "溢出必须是「不知道」，不是饱和出来的极大值"
        );
        assert!(Seconds::seconds_value(Rational::new(1, 1).unwrap()).is_positive());
    }

    /// 序列化形态**不许变**（`#[serde(transparent)]`）：探测结果进 JSON 的形状与
    /// 加这个类型之前逐字节相同。
    #[test]
    fn the_json_shape_is_unchanged() {
        let seconds = Seconds::seconds_value(Rational::new(12_345, 1000).unwrap());
        let text = serde_json::to_string(&seconds).unwrap();
        assert_eq!(
            text,
            serde_json::to_string(&Rational::new(12_345, 1000).unwrap()).unwrap(),
            "透明序列化：加类型不该改变任何盘上/线上格式"
        );
        let back: Seconds = serde_json::from_str(&text).unwrap();
        assert_eq!(back, seconds);
    }
}
