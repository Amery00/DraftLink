//! zip 容器的**极小子集**（STORE，不压缩），用于产出取证包。
//!
//! # 为什么是 STORE 而不是 deflate
//!
//! 1. **取证包以文本为主**，deflate 的收益远小于"多一个压缩实现"的风险；
//! 2. 不压缩 ⇒ 出问题时可以用任何工具直接看内容，**取证包必须能被独立检查**；
//! 3. 少一份需要外部向量才能自证正确的代码（CRC-32 已经要验一次了，不必再加 inflate）。
//!
//! 如果将来 op 流真的涨到几百 MB，再引入 deflate ——**那时**才有理由，
//! 而不是现在"以防万一"。
//!
//! # 确定性（同内容 → 同字节）
//!
//! - 时间戳一律写**固定值**（见 [`DOS_EPOCH`]），不用"当前时间"：
//!   否则同一现场导两次得到不同字节，"这份和上次那份一样吗"就无法机械判定；
//! - 条目顺序 = 调用方给的顺序（由上层按固定目录顺序给出）。
//!
//! # CRC-32 的正确性怎么保证
//!
//! zip 要求每个条目带 CRC-32。CRC 是**不能靠"看起来对"来验收**的：
//! 算错的话，解压工具报"文件已损坏"，而内容其实完好 —— 这种错误极难定位。
//! 因此 `crc32` 用标准反射多项式 `0xEDB88320`，并在测试里用
//! **公开向量**（`"123456789"` → `0xCBF43926`）钉住。

use std::fmt::Write as _;

/// zip 条目的 DOS 时间戳：`1980-01-01 00:00:00`（DOS 时间的零点）。
///
/// 固定它 = 让产出**逐字节可复现**。取证包的价值之一就是"同一现场两次导出是否一致"，
/// 而写入真实时间会让这个判断永远为假。
const DOS_EPOCH: (u16, u16) = (0x0021, 0x0000); // 日期 1980-01-01，时间 00:00:00

/// 一帧 zip 条目（已算好 CRC 与长度）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    /// 包内路径，一律用 `/` 分隔（zip 规范），**不带**前导 `/`。
    pub name: String,
    /// 文件内容。
    pub data: Vec<u8>,
}

impl ZipEntry {
    /// 新建条目。名字里的反斜杠会被换成 `/` —— Windows 上拼路径极易带进 `\`，
    /// 而 zip 规范要求 `/`；不换的话 macOS/Linux 解压会得到一个名字里带反斜杠的文件。
    #[must_use]
    pub fn new(name: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into().replace('\\', "/"),
            data: data.into(),
        }
    }
}

/// CRC-32（IEEE 802.3，反射多项式 `0xEDB88320`）—— zip 用的就是它。
///
/// 逐位实现（不用查表）：取证包的条目数是个位数、总量是 MB 级，
/// 逐位在这里是微秒级的开销，而**少一张表就少一处可能抄错的地方**。
#[must_use]
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            // 反射算法：最低位为 1 则右移后异或多项式。
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// 把条目列表打成 zip 字节流（STORE，无压缩，无数据描述符）。
#[must_use]
pub fn write_zip(entries: &[ZipEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for entry in entries {
        let name = entry.name.as_bytes();
        let crc = crc32(&entry.data);
        let size = u32::try_from(entry.data.len()).unwrap_or(u32::MAX);
        let name_len = u16::try_from(name.len()).unwrap_or(u16::MAX);
        let offset = u32::try_from(out.len()).unwrap_or(u32::MAX);

        // --- 本地文件头 ---------------------------------------------------
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes()); // 签名 "PK\3\4"
        out.extend_from_slice(&20u16.to_le_bytes()); // 版本：2.0
        out.extend_from_slice(&0u16.to_le_bytes()); // 通用标志位
        out.extend_from_slice(&0u16.to_le_bytes()); // 压缩方法 0 = STORE
        out.extend_from_slice(&DOS_EPOCH.1.to_le_bytes()); // 修改时间
        out.extend_from_slice(&DOS_EPOCH.0.to_le_bytes()); // 修改日期
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes()); // 压缩后大小 == 原始大小（STORE）
        out.extend_from_slice(&size.to_le_bytes()); // 原始大小
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // 扩展字段长度
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.data);

        // --- 中央目录条目 -------------------------------------------------
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes()); // "PK\1\2"
        central.extend_from_slice(&20u16.to_le_bytes()); // 生成版本
        central.extend_from_slice(&20u16.to_le_bytes()); // 所需版本
        central.extend_from_slice(&0u16.to_le_bytes()); // 通用标志位
        central.extend_from_slice(&0u16.to_le_bytes()); // 压缩方法
        central.extend_from_slice(&DOS_EPOCH.1.to_le_bytes());
        central.extend_from_slice(&DOS_EPOCH.0.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // 扩展字段
        central.extend_from_slice(&0u16.to_le_bytes()); // 注释
        central.extend_from_slice(&0u16.to_le_bytes()); // 起始磁盘号
        central.extend_from_slice(&0u16.to_le_bytes()); // 内部属性
        central.extend_from_slice(&0u32.to_le_bytes()); // 外部属性
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }

    let central_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
    let central_size = u32::try_from(central.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&central);
    let count = u16::try_from(entries.len()).unwrap_or(u16::MAX);

    // --- 中央目录结束记录 -------------------------------------------------
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes()); // "PK\5\6"
    out.extend_from_slice(&0u16.to_le_bytes()); // 本磁盘号
    out.extend_from_slice(&0u16.to_le_bytes()); // 中央目录起始磁盘号
    out.extend_from_slice(&count.to_le_bytes()); // 本磁盘条目数
    out.extend_from_slice(&count.to_le_bytes()); // 总条目数
    out.extend_from_slice(&central_size.to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // 注释长度

    out
}

/// `SHA256SUMS` 的文本形式：每行 `<sha256>  <相对路径>`。
///
/// 两个空格是 **GNU coreutils `sha256sum -c` 的格式**，刻意与它一致 ——
/// 支持人员可以用系统自带工具直接校验，不需要我们发一个校验器。
/// 用我们的格式但校验不了，等于没写这一行。
#[must_use]
pub fn sha256sums_text(files: &[(String, Vec<u8>)]) -> String {
    let mut out = String::new();
    for (name, data) in files {
        // 算不出来时写 `-` 占位（**不是**假哈希）：`sha256sum -c` 会把 `-`
        // 判为格式错误，于是"校验没做成"是响亮的，而不是悄悄通过。
        let digest = crate::sha256::hex_digest(data).unwrap_or_else(|_| "-".to_string());
        let _ = writeln!(out, "{digest}  {name}");
    }
    out
}

#[cfg(test)]
// 测试里对**自己刚产出的字节**做定长切片是合理的：越界就说明 zip 格式写错了，
// 那时我们**要**一个响亮失败（而不是一个被吞掉的断言）。
// 失败用 `unreachable!` 而不是 `panic!`/`expect`：这是本仓既有约定
// （见 `crates/sync/src/op_json.rs` 的测试），让"测试失败"与"生产代码 panic"用不同的词。
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    /// CRC-32 的**公开测试向量**（`"123456789"` → `0xCBF43926`）。
    ///
    /// 这条向量是 CRC-32/ISO-HDLC 的标准校验值，到处都是；用它是因为
    /// **算错的 CRC 只会表现为"解压报文件损坏"**，从现象根本看不出是 CRC 错了。
    #[test]
    fn crc32_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0x0000_0000);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    /// zip 头部必须是标准签名，且**逐字节可复现**（同内容两次导出结果相同）。
    #[test]
    fn zip_is_deterministic_and_well_formed() {
        let entries = vec![
            ZipEntry::new("manifest.json", b"{}".to_vec()),
            ZipEntry::new("SHA256SUMS", b"abc  manifest.json\n".to_vec()),
        ];
        let a = write_zip(&entries);
        let b = write_zip(&entries);
        assert_eq!(a, b, "同内容必须产出同字节（取证包的可比性依赖它）");

        // 本地文件头签名 "PK\x03\x04"
        assert_eq!(&a[0..4], b"PK\x03\x04");
        // 中央目录结束记录签名 "PK\x05\x06"（最后 22 字节起）
        let eocd = a.len() - 22;
        assert_eq!(&a[eocd..eocd + 4], b"PK\x05\x06");
        // 条目数写在 EOCD 里
        assert_eq!(u16::from_le_bytes([a[eocd + 10], a[eocd + 11]]), 2);
        // 中央目录偏移必须指向 "PK\x01\x02"
        let cd_off = u32::from_le_bytes([a[eocd + 16], a[eocd + 17], a[eocd + 18], a[eocd + 19]]);
        let cd = cd_off as usize;
        assert_eq!(&a[cd..cd + 4], b"PK\x01\x02");
    }

    /// 反斜杠必须被换成 `/`：否则 Windows 上产出的包在 macOS/Linux 上
    /// 会解出一个**名字里带反斜杠的单文件**，目录结构整个塌掉。
    #[test]
    fn backslashes_are_normalised_to_slashes() {
        let entry = ZipEntry::new("events\\ops.ndjson", b"x".to_vec());
        assert_eq!(entry.name, "events/ops.ndjson");
    }

    /// 空条目列表也要产出**合法**的 zip（只有 EOCD），而不是空文件。
    #[test]
    fn empty_zip_is_valid() {
        let z = write_zip(&[]);
        assert_eq!(z.len(), 22);
        assert_eq!(&z[0..4], b"PK\x05\x06");
        assert_eq!(u16::from_le_bytes([z[10], z[11]]), 0);
    }

    /// `SHA256SUMS` 必须是 coreutils 能校验的格式（两个空格 + 相对路径）。
    #[test]
    fn sha256sums_uses_coreutils_format() {
        let files = vec![
            ("manifest.json".to_string(), b"{}".to_vec()),
            ("versions/versions.json".to_string(), b"{\"a\":1}".to_vec()),
        ];
        let text = sha256sums_text(&files);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        // 每行 = 64 位小写 hex + 两个空格 + 路径
        for (line, (name, data)) in lines.iter().zip(&files) {
            let (hash, path) = line
                .split_once("  ")
                .unwrap_or_else(|| unreachable!("必须有两个空格分隔符: {line}"));
            assert_eq!(hash.len(), 64);
            assert_eq!(path, name);
            assert_eq!(
                hash,
                crate::sha256::hex_digest(data)
                    .unwrap_or_else(|e| unreachable!("摘要计算失败: {e}"))
            );
        }
    }
}
