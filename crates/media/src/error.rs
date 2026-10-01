//! 媒体层错误类型。
//!
//! 纪律（手册 §1.2 修复可见化 / §5.2 D0）：
//! - **任何降级都必须能被调用方看见**：ffprobe 缺失、素材未知、功能未实现，都返回显式错误，
//!   绝不用「返回默认值」把问题吞掉。
//! - 本模块不 panic：所有失败路径都是 `Result`（workspace lint 已 `deny` panic/unwrap/expect）。

use std::path::PathBuf;

use thiserror::Error;

/// 媒体层错误。
///
/// 设计条目：WS3-01（内容寻址）、WS3-02（代理管线）、VS-06（取证：错误信息必须能定位现场）。
#[derive(Debug, Error)]
pub enum MediaError {
    /// 文件 I/O 失败。
    #[error("读取素材失败：{path}（{source}）")]
    Io {
        /// 出问题的路径。
        path: PathBuf,
        /// 底层错误。
        #[source]
        source: std::io::Error,
    },

    /// 哈希过程中文件长度发生变化：说明素材正在被写入/替换，此时登记 asset_id 会写错。
    #[error(
        "素材在计算内容哈希期间被并发修改：{path}（元数据 {metadata_len} 字节，实际读到 {hashed_len} 字节）。已放弃本次登记，避免把内容错误的素材挂到某个 asset_id 上（数据安全优先，§5.2 D0）。"
    )]
    AssetChangedWhileHashing {
        /// 素材路径。
        path: PathBuf,
        /// 文件元数据里的长度。
        metadata_len: u64,
        /// 实际流式读到的字节数。
        hashed_len: u64,
    },

    /// 空文件不建立内容寻址：否则所有空文件会共享同一个 asset_id。
    #[error(
        "素材文件为空：{path}。空内容不建立内容寻址，避免不同空文件被当成同一份素材（WS3-01）。"
    )]
    EmptyAsset {
        /// 素材路径。
        path: PathBuf,
    },

    /// 没有可用的 ffprobe：**优雅降级**，不 panic（WS3-02 判据）。
    #[error(
        "未找到可用的 ffprobe（{hint}）。素材仍可导入，但时长/帧率/分辨率/色彩空间会标记为「未知」，代理与投影需要这些信息时会明确提示而不是静默猜测（WS3-02 / WS4-02）。安装 FFmpeg，或把 {env} 环境变量指到 ffprobe 可执行文件即可恢复。"
    )]
    FfprobeUnavailable {
        /// 中文可读的排查提示（说明在哪里找过）。
        hint: String,
        /// 用于覆盖探测路径的环境变量名。
        env: &'static str,
    },

    /// ffprobe 跑起来了但失败。
    #[error("ffprobe 执行失败（退出码 {code}）：{stderr}")]
    FfprobeFailed {
        /// 进程退出码；被信号杀死时为 -1。
        code: i32,
        /// 截断后的 stderr，便于取证。
        stderr: String,
    },

    /// ffprobe 的输出不是合法 JSON。
    #[error("ffprobe 输出无法解析为 JSON：{detail}")]
    FfprobeOutputInvalid {
        /// 解析器给出的细节。
        detail: String,
    },

    /// 素材里没有视频流（纯音频素材做视频代理时需要显式拒绝，而不是产出空代理）。
    #[error("素材没有视频流：{path}")]
    NoVideoStream {
        /// 素材路径。
        path: PathBuf,
    },

    /// 数值解析失败（例如 ffprobe 给出 "N/A" 或非十进制表示）。
    #[error("数值解析失败：{what}（原始值 {raw:?}）")]
    NumberParse {
        /// 解析的是什么量。
        what: &'static str,
        /// 原始文本。
        raw: String,
    },

    /// 工程级视频设置非法（帧率 <= 0、分辨率 0、未知色彩空间等）。
    ///
    /// 这类问题必须**响亮失败**：静默回退到某个默认分辨率就是「静默统一」，
    /// 正是 WS3-02 明确禁止的行为。
    #[error("工程级视频设置非法：{detail}")]
    InvalidProjectSpec {
        /// 中文可读说明。
        detail: String,
    },

    /// 素材缺少 `asset_id`：内容寻址是素材身份的唯一来源（WS3-01），没有它就无法建缓存键。
    #[error("素材缺少 asset_id：{detail}。内容寻址是素材身份的唯一来源（WS3-01），没有它无法建立可复用的代理缓存键。")]
    MissingAssetId {
        /// 中文可读说明。
        detail: String,
    },

    /// 序列化失败（构造确定性指纹时）。
    #[error("序列化失败：{detail}")]
    Serialization {
        /// 细节。
        detail: String,
    },

    /// 没有可用的 ffmpeg：**显式失败**，绝不"静默不出代理"（WS3-02 / §1.2）。
    ///
    /// 与 [`Self::FfprobeUnavailable`] 的区别是**能不能降级**：ffprobe 缺失只影响"元数据未知"，
    /// 素材仍可导入；而 ffmpeg 缺失意味着**代理生成不了** —— 那必须让调用方与用户看见，
    /// 否则表现为"预览糊/卡，但没人知道为什么"。
    #[error(
        "未找到可用的 ffmpeg（{hint}）。代理生成无法进行 —— 这不是「没有代理也能用」：\
         本次会明确失败，由调用方提示用户（WS3-02 / §1.2 降级可见化）。\
         安装 FFmpeg，或把 {env} 环境变量指到 ffmpeg 可执行文件即可恢复。"
    )]
    FfmpegUnavailable {
        /// 中文可读的排查提示（说明在哪里找过）。
        hint: String,
        /// 用于覆盖 ffmpeg 路径的环境变量名。
        env: &'static str,
    },

    /// ffmpeg 跑起来了但失败（退出码非零）。
    #[error("ffmpeg 执行失败（退出码 {code}）：{stderr}")]
    FfmpegFailed {
        /// 进程退出码；被信号杀死时为 -1。
        code: i32,
        /// 截断后的 stderr，便于取证。
        stderr: String,
    },

    /// ffmpeg 退出码为 0、却没有产出可用的代理文件。
    ///
    /// 单独一条的理由：这比"失败"更危险 —— 缓存里会留下一个"看起来有"的空位，
    /// 之后所有命中它的路径都会拿到一份坏产物，而没有任何一步会报错。
    #[error(
        "ffmpeg 报告成功却没有产出可用的代理文件：{path}。\
         不许把它当成成功 —— 缓存里的空位会让后续每一步都拿到坏产物（WS3-02）。"
    )]
    ProxyOutputMissing {
        /// 期望的代理输出路径。
        path: PathBuf,
    },

    /// 计划里的素材没有给出本地路径（没有输入就无法生成代理，也不许猜）。
    #[error("计划里的素材 {asset_id} 没有给出本地路径 —— 没有输入就无法生成代理（也不许猜）。")]
    ProxyInputMissing {
        /// 素材 id。
        asset_id: String,
    },

    /// 素材里没有音频流：波形**必须显式失败**，绝不返回一条平直的零波形。
    ///
    /// 单独一条的理由：零波形"看起来"就是"这段没有声音"，用户会据此判断素材有问题。
    /// 而"没有音频流"与"有音频流但全程静音"是两件完全不同的事（WS3-02 / §1.2）。
    #[error(
        "素材没有音频流：{path}。波形不会返回一条平直的零线 —— 那看起来像「这段没声音」，\
         会把「素材本身没有音轨」误报成内容问题（WS3-02）。"
    )]
    NoAudioStream {
        /// 素材路径。
        path: PathBuf,
    },

    /// 解码出的 PCM 形状不合法（字节数为奇数、或一个采样都没有）。
    ///
    /// 静默丢掉尾部那半个采样是"看起来在工作"的典型形态：波形会短一丁点、没有任何提示。
    #[error("解码出的 PCM 不合法：{detail}")]
    MalformedPcm {
        /// 中文可读的原因（含实际字节数）。
        detail: String,
    },

    /// 请求参数本身非法（桶数为 0、位置非正、尺寸为 0）—— **不猜默认值**。
    #[error("媒体请求参数非法：{detail}")]
    InvalidMediaRequest {
        /// 中文可读说明。
        detail: String,
    },

    /// 远端取不到数据（连接失败、超时、读中断）。
    ///
    /// 与"素材损坏"必须分开：前者可以重试、可以换源，后者只能换素材。
    #[error("远端素材取用失败：{detail}")]
    RemoteUnavailable {
        /// 中文可读说明（含地址与原因）。
        detail: String,
    },

    /// 服务端**不支持**按范围取用（例如对 `Range` 请求回了 200 整段）。
    ///
    /// 单独一条的理由：如果把它当成"取到了"，调用方会以为自己在按需取用，
    /// 实际每一步都在下载整段 —— 表现是"远端首帧永远 < 2s 不了"，而没有任何错误。
    #[error(
        "服务端不支持按范围取用：{detail}。**不**把它当成成功 —— 否则每一步都在下载整段，\
         而调用方以为自己在按需取用（WS3-04）。"
    )]
    RangeNotSupported {
        /// 中文可读说明（含状态行/头）。
        detail: String,
    },

    /// HTTP 响应无法解析（状态行、`Content-Range`、长度对不上）。
    #[error("远端响应无法解析：{detail}")]
    HttpResponseMalformed {
        /// 中文可读说明。
        detail: String,
    },

    /// 请求的字节范围超出对象长度。
    #[error("字节范围越界：请求 {start}..{end}，对象总长 {total_len}")]
    RangeOutOfBounds {
        /// 起始偏移。
        start: u64,
        /// 结束偏移（含）。
        end: u64,
        /// 对象总长。
        total_len: u64,
    },

    /// ffmpeg 报告成功，但输出不是一个可用的 PNG。
    ///
    /// 与 [`Self::ProxyOutputMissing`] 同一个理由：坏产物一旦进缓存，之后每一次命中都会
    /// 无声地把坏数据交给界面（WS3-02）。
    #[error("缩略图输出不是合法的 PNG：{detail}")]
    ThumbnailMalformed {
        /// 细节（含路径或失败原因）。
        detail: String,
    },

    /// 缩略图的实际尺寸与请求不符。
    ///
    /// 尺寸不符不是"差不多能用"：时间线上的缩略图按请求尺寸排版，尺寸变了画面就会错位，
    /// 而这是**可以**被判定的事实，因此必须响亮失败。
    #[error(
        "缩略图尺寸与请求不符：请求 {requested_width}×{requested_height}，实际 {actual_width}×{actual_height}（WS3-02）"
    )]
    ThumbnailSizeMismatch {
        /// 请求宽。
        requested_width: u32,
        /// 请求高。
        requested_height: u32,
        /// 实际宽。
        actual_width: u32,
        /// 实际高。
        actual_height: u32,
    },

    /// 素材解析不出本地文件：既没有代理、也没有原始路径。
    ///
    /// **不许**静默跳过一个层 —— 用户会看到"这一层没了"，而没有任何解释（§1.2）。
    #[error(
        "解析不出素材的本地文件：{asset_id}。代理缓存里没有它，也没有登记原始路径 —— \
         播放会**显式失败**而不是少画一层（WS3-03）。"
    )]
    AssetUnresolved {
        /// 素材 id。
        asset_id: String,
    },

    /// 解出来的帧不是"宽 × 高 × 3 字节"的 RGB24。
    ///
    /// 这类错误以前表现为"画面花了/被拉伸"，很难归因；现在它是一条**可判定**的事实。
    #[error(
        "解码出的帧尺寸不对：素材 {asset_id} 期望 {expected_width}×{expected_height}×3（RGB24）共 {expected_bytes} 字节，实际 {actual_bytes} 字节"
    )]
    FrameSizeMismatch {
        /// 素材 id。
        asset_id: String,
        /// 期望宽。
        expected_width: u32,
        /// 期望高。
        expected_height: u32,
        /// 期望字节数。
        expected_bytes: usize,
        /// 实际字节数。
        actual_bytes: usize,
    },

    /// 素材没有登记源帧率：**取帧语义的前提不成立**，因此显式失败而不是猜一个帧率。
    ///
    /// 单独一条的理由：取哪一帧（`floor(时刻 × 帧率 ÷ 1e6)`）**完全依赖帧率是真的**。
    /// 猜一个默认值（例如 25fps）不会报错，只会让每一帧静默错位 —— 表现是"能播，但画面
    /// 一直差一帧"，是那种查一整天也查不出来的形态（WS3-02 的"未知 ≠ 一致"）。
    #[error(
        "素材没有登记源帧率：{asset_id}。取帧语义（某一时刻属于哪一帧）完全依赖源帧率是真的，\
         因此这里**不猜**默认帧率 —— 请先用 ffprobe 探测并把帧率登记进 SourceRates（WS3-02 / WS3-03）。"
    )]
    SourceRateUnknown {
        /// 素材 id。
        asset_id: String,
    },

    /// 常驻解码流提前结束（进程退出、素材损坏、读到 EOF）。
    ///
    /// 单独一条的理由：常驻解码与"每帧起一次进程"的失败形态不同 —— 进程是长驻的，
    /// 它死掉之后**后续每一次读都会失败**。若把它当成"读到一帧全零"或直接重试，
    /// 表现是"播到某一刻之后画面冻住/变黑"，而没有任何错误（WS3-03 / §1.2）。
    #[error(
        "常驻解码流提前结束：素材 {asset_id} 已读出 {frames_read} 帧（{hint}）。\
         不把它当成「读到一帧空画面」—— 常驻解码器的失败会一直持续下去，必须让调用方看见（WS3-03）。"
    )]
    FrameStreamEnded {
        /// 素材 id。
        asset_id: String,
        /// 结束前成功读出的帧数。
        frames_read: u64,
        /// 中文可读的原因或排查提示。
        hint: String,
    },

    /// 合成时某一层**没有像素可画**。
    ///
    /// 单独一条的理由：合成最危险的降级就是"少画一层"—— 用户会看到一层画面凭空消失，
    /// 而没有任何解释（§1.2 修复/降级可见化；与 [`Self::AssetUnresolved`] 同一个立场）。
    #[error(
        "合成缺少这一层的像素：轨道 {track_id} / 片段 {clip_id}。宁可显式失败，也不「少画一层」\
         —— 用户会看到一层凭空消失而没有任何解释（WS3-03）。"
    )]
    LayerFrameMissing {
        /// 轨道 id。
        track_id: String,
        /// 片段 id。
        clip_id: String,
    },

    /// MP4 的结构非法（盒子长度越界、两张表对不上、版本不认识）。
    ///
    /// 单独一条的理由：样本表是"时刻 → 字节"的唯一依据，**一张错表会让取回来的字节
    /// 看起来"有数据"却解不出正确的帧** ⇒ 必须响亮失败（WS3-04）。
    #[error("MP4 结构非法：{detail}")]
    Mp4Malformed {
        /// 中文可读的细节（含盒子名/偏移/条数）。
        detail: String,
    },

    /// MP4 里找不到需要的样本表（`moov`/`trak`/`stbl`/`stts`/`stsz`/`stsc`/`stco`）。
    ///
    /// 远端情形最常见的原因是**前缀还没取够**（`moov` 还没到手）——
    /// 因此错误信息要说清"缺哪个盒子"，而不是笼统地说"素材坏了"。
    #[error("MP4 里找不到需要的样本表：缺 {what}（{detail}）")]
    Mp4IndexMissing {
        /// 缺哪个盒子。
        what: String,
        /// 中文可读的上下文。
        detail: String,
    },

    /// MP4 的形态本模块不支持（分片 MP4、非恒等编辑列表、没有视频轨…）。
    ///
    /// 与 [`Self::Mp4Malformed`] 分开：那不是"文件坏了"，而是"这种文件我们**不做**"——
    /// 假装能做会取回错的字节（WS3-04）。
    #[error("不支持的 MP4 形态：{detail}")]
    Mp4Unsupported {
        /// 中文可读的说明（含为什么不能按错的轴去做）。
        detail: String,
    },

    /// 明确标注的未实现功能。
    ///
    /// 阶段 0 **不允许**假装实现（手册 §1.2：修复/降级必须可见）。调用方必须显式处理本错误，
    /// 而不是得到一个空数组当成"没有波形"。
    #[error(
        "未实现：{feature}。计划在 {planned_stage} 阶段关闭（设计条目 {design_item}）。阶段 0 明确不假装实现，调用方必须处理此错误（§1.2 降级可见化）。"
    )]
    NotImplemented {
        /// 功能中文名。
        feature: &'static str,
        /// 计划实现的阶段，如 "B2"。
        planned_stage: &'static str,
        /// 设计条目编号，如 "WS3-02"。
        design_item: &'static str,
    },
}

impl MediaError {
    /// 是否属于「ffprobe 不可用」这一可降级情形。
    ///
    /// 调用方（素材导入流程）据此把素材标记为「元数据未知」，而不是中断导入。
    #[must_use]
    pub fn is_ffprobe_unavailable(&self) -> bool {
        matches!(self, Self::FfprobeUnavailable { .. })
    }

    /// 是否属于「明确未实现」。
    #[must_use]
    pub fn is_not_implemented(&self) -> bool {
        matches!(self, Self::NotImplemented { .. })
    }

    /// 是否属于「素材没有音频流」（波形不可用，但**不是**"这段没声音"）。
    #[must_use]
    pub fn is_no_audio_stream(&self) -> bool {
        matches!(self, Self::NoAudioStream { .. })
    }

    /// 是否属于「素材内容不可信」——不允许登记 asset_id 的情形（WS3-01）。
    #[must_use]
    pub fn is_asset_untrusted(&self) -> bool {
        matches!(
            self,
            Self::AssetChangedWhileHashing { .. } | Self::EmptyAsset { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_implemented_message_is_actionable_chinese() {
        let err = MediaError::NotImplemented {
            feature: "波形峰值提取",
            planned_stage: "B2",
            design_item: "WS3-02",
        };
        let text = err.to_string();
        assert!(text.contains("未实现"), "{text}");
        assert!(text.contains("B2"), "{text}");
        assert!(text.contains("WS3-02"), "{text}");
        assert!(err.is_not_implemented());
        assert!(!err.is_ffprobe_unavailable());
    }
}
