//! 素材内容寻址哈希（设计条目 **WS3-01**：内容寻址去重 / 多人同时导入同一素材只登记一次）。
//!
//! 做什么：
//! - 流式 sha256 + 文件长度，得到稳定的 `asset_id`。4GB 素材的分块读取让内存峰值与素材大小**无关**。
//! - 哈希期间检测「文件被并发修改」，此时**拒绝**登记 asset_id（宁可让用户重试，也不把内容写错的
//!   素材挂到某个 id 上 —— 数据安全优先，§5.2 D0）。
//!
//! 为什么是 sha256 + 长度：长度并入 id 让「同一个哈希前缀不同长度」不可能互撞，
//! 同时给 UI 一个可直接显示的体量；算法名进 id 让将来换算法时旧 id 仍然可解释（WS3-06 重链）。

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::MediaError;

/// 分块大小：1 MiB。块内的 `update` 次数与块大小不影响结果（sha256 是流式的）。
pub const HASH_CHUNK_BYTES: usize = 1024 * 1024;

/// 哈希算法标识（进 asset_id，便于将来换算法时旧 id 仍可解释）。
pub const HASH_ALGORITHM: &str = "sha256";

/// asset_id 方案前缀（方案名 + 算法 + 摘要 + 长度）。
pub const ASSET_ID_SCHEME: &str = "draftlink-asset-v1";

/// UI 展示用的短摘要长度（十六进制字符数）。
const SHORT_DIGEST_CHARS: usize = 12;

/// 素材内容哈希：`(算法, 摘要, 字节长度)`。
///
/// 设计条目：WS3-01。它是「素材」的唯一身份 —— 同一份内容无论被谁、从哪台机器导入，
/// 都必须得到同一个 `asset_id`（这是多人同时导入同一 4GB 素材只登记一次的前提）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContentHash {
    /// 算法名，如 `"sha256"`。
    pub algorithm: String,
    /// 摘要的小写十六进制表示。
    pub digest_hex: String,
    /// 内容字节长度。
    pub byte_len: u64,
}

impl ContentHash {
    /// 由摘要与长度构造（`digest_hex` 由本模块产生时才使用；测试与反序列化场景除外）。
    #[must_use]
    pub fn new(algorithm: impl Into<String>, digest_hex: impl Into<String>, byte_len: u64) -> Self {
        Self {
            algorithm: algorithm.into(),
            digest_hex: digest_hex.into(),
            byte_len,
        }
    }

    /// 内容寻址 id：`draftlink-asset-v1:sha256:<hex>:<len>`。
    ///
    /// 契约：`Clip.asset_id` 引用的是这个字符串（proto/draftlink/timeline.proto：asset_id = 内容哈希）。
    #[must_use]
    pub fn asset_id(&self) -> String {
        format!(
            "{ASSET_ID_SCHEME}:{}:{}:{}",
            self.algorithm, self.digest_hex, self.byte_len
        )
    }

    /// 界面/日志用的短标识（`sha256:abcdef123456…`）。
    #[must_use]
    pub fn short_id(&self) -> String {
        let head = self
            .digest_hex
            .get(..SHORT_DIGEST_CHARS)
            .unwrap_or(self.digest_hex.as_str());
        format!("{}:{}…", self.algorithm, head)
    }

    /// 人类可读大小（如 `3.7 GiB`）。
    ///
    /// 只用整数除法格式化，**不做浮点运算**（契约：禁止浮点）。
    #[must_use]
    pub fn human_len(&self) -> String {
        const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
        let mut value = self.byte_len;
        let mut unit = 0_usize;
        while value >= 1024 && unit + 1 < UNITS.len() {
            value /= 1024;
            unit += 1;
        }
        match UNITS.get(unit) {
            Some(name) => format!("{value} {name}"),
            // `UNITS` 非空且 unit 由上面的循环保证 < UNITS.len()，这里只是防御性分支。
            None => format!("{} B", self.byte_len),
        }
    }
}

/// 计算素材文件的内容哈希（流式，内存占用与文件大小无关）。
///
/// 设计条目：WS3-01。
///
/// # Errors
/// - [`MediaError::EmptyAsset`]：空文件不建立内容寻址。
/// - [`MediaError::AssetChangedWhileHashing`]：哈希期间文件被改写（内容不可信，拒绝登记）。
/// - [`MediaError::Io`]：打开/读取失败。
pub fn content_hash_file(path: &Path) -> Result<ContentHash, MediaError> {
    let metadata = std::fs::metadata(path).map_err(|source| MediaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.len() == 0 {
        return Err(MediaError::EmptyAsset {
            path: path.to_path_buf(),
        });
    }
    let mut file = File::open(path).map_err(|source| MediaError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let hash = content_hash_reader(&mut file, path)?;
    if hash.byte_len != metadata.len() {
        return Err(MediaError::AssetChangedWhileHashing {
            path: path.to_path_buf(),
            metadata_len: metadata.len(),
            hashed_len: hash.byte_len,
        });
    }
    Ok(hash)
}

/// 对任意 `Read` 流做内容哈希。`origin` 只用于错误信息与日志（可以是虚拟路径）。
///
/// 设计条目：WS3-01。抽出来是为了让导入流程可以直接哈希网络流/压缩流，
/// 而不是先落盘再哈希。
///
/// # Errors
/// - [`MediaError::Io`]：读取失败（`Interrupted` 会被自动重试）。
pub fn content_hash_reader<R: Read>(
    reader: &mut R,
    origin: &Path,
) -> Result<ContentHash, MediaError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; HASH_CHUNK_BYTES];
    let mut total: u64 = 0;

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // `get(..n)` 而不是 `&buf[..n]`：避免任何切片 panic 的可能（内核禁止 panic）。
                if let Some(chunk) = buf.get(..n) {
                    hasher.update(chunk);
                }
                total = total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(MediaError::Io {
                    path: origin.to_path_buf(),
                    source,
                })
            }
        }
    }

    Ok(ContentHash {
        algorithm: HASH_ALGORITHM.to_string(),
        digest_hex: hex::encode(hasher.finalize()),
        byte_len: total,
    })
}

/// 对内存字节做内容哈希（小文件、测试、以及「计划指纹」复用同一个算法）。
#[must_use]
pub fn content_hash_bytes(bytes: &[u8]) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    ContentHash {
        algorithm: HASH_ALGORITHM.to_string(),
        digest_hex: hex::encode(hasher.finalize()),
        byte_len: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
    }
}

/// 纯粹的 sha256 十六进制摘要（用于计划指纹、状态哈希等非素材场景）。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// 校验一个字符串是否是本模块产生的 asset_id 形态。
///
/// 用于 WS3-06「重链」流程：先从命名的 id 里取出算法与长度，再回磁盘重新哈希比对。
#[must_use]
pub fn parse_asset_id(asset_id: &str) -> Option<ContentHash> {
    let rest = asset_id.strip_prefix(ASSET_ID_SCHEME)?.strip_prefix(':')?;
    let mut parts = rest.split(':');
    let algorithm = parts.next()?.to_string();
    let digest_hex = parts.next()?.to_string();
    let byte_len = parts.next()?.parse::<u64>().ok()?;
    // 多出来的段说明 id 形态不对，宁可返回 None 也不要猜。
    if parts.next().is_some() {
        return None;
    }
    if digest_hex.is_empty() || digest_hex.len() % 2 != 0 {
        return None;
    }
    if !digest_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(ContentHash {
        algorithm,
        digest_hex,
        byte_len,
    })
}

/// 一个只用于测试的「每次只吐几个字节」的读取器，用来验证分块无关性。
#[cfg(test)]
struct DribbleReader<'a> {
    data: &'a [u8],
    pos: usize,
}

#[cfg(test)]
impl Read for DribbleReader<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self.data.len().saturating_sub(self.pos);
        let want = out.len().min(remaining).min(7);
        if let (Some(dst), Some(src)) = (
            out.get_mut(..want),
            self.data.get(self.pos..self.pos.saturating_add(want)),
        ) {
            dst.copy_from_slice(src);
        }
        self.pos = self.pos.saturating_add(want);
        Ok(want)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn sha256_matches_known_vector() {
        // NIST 向量：sha256("abc")
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn chunking_does_not_change_digest() {
        let data = vec![0x5a_u8; HASH_CHUNK_BYTES * 2 + 3];
        let whole = content_hash_bytes(&data);
        let mut reader = DribbleReader {
            data: &data,
            pos: 0,
        };
        let streamed = content_hash_reader(&mut reader, Path::new("<dribble>"));
        // 注意：MediaError 含 io::Error，不实现 PartialEq，所以比 Result 的内容而不是 Result 本身。
        assert_eq!(
            streamed.as_ref().ok(),
            Some(&whole),
            "分块读取不得改变摘要（流式哈希）"
        );
    }

    #[test]
    fn asset_id_round_trips() {
        let hash = content_hash_bytes(b"hello draftlink");
        let id = hash.asset_id();
        assert!(id.starts_with("draftlink-asset-v1:sha256:"));
        assert_eq!(parse_asset_id(&id), Some(hash));
        assert_eq!(parse_asset_id("not-an-asset-id"), None);
    }

    #[test]
    fn empty_file_is_refused() {
        let dir =
            std::env::temp_dir().join(format!("draftlink-media-empty-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let path = dir.join("empty.bin");
        assert!(std::fs::write(&path, b"").is_ok());
        let result = content_hash_file(&path);
        assert!(
            matches!(result, Err(MediaError::EmptyAsset { .. })),
            "空文件必须被拒绝，避免所有空文件共用一个 asset_id"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn file_hash_reports_length_and_is_stable() {
        let dir = std::env::temp_dir().join(format!("draftlink-media-hash-{}", std::process::id()));
        assert!(std::fs::create_dir_all(&dir).is_ok());
        let path = dir.join("payload.bin");
        let payload = vec![7_u8; 4096];
        assert!(std::fs::write(&path, &payload).is_ok());
        let first = content_hash_file(&path);
        let second = content_hash_file(&path);
        assert_eq!(
            first.as_ref().ok(),
            second.as_ref().ok(),
            "同一文件两次哈希必须一致（去重前提）"
        );
        assert_eq!(
            first.as_ref().ok().map(|h| h.byte_len),
            Some(4096),
            "长度必须进 asset_id"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    proptest! {
        #[test]
        fn hash_is_deterministic_and_length_tagged(
            data in proptest::collection::vec(any::<u8>(), 0..4096),
        ) {
            let a = content_hash_bytes(&data);
            let b = content_hash_bytes(&data);
            prop_assert_eq!(&a, &b);
            prop_assert_eq!(a.byte_len, u64::try_from(data.len()).unwrap_or(u64::MAX));
            prop_assert_eq!(a.digest_hex.len(), 64);
        }
    }
}
