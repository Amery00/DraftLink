//! SHA-256（FIPS 180-4）。
//!
//! # 为什么不引第三方 crate
//!
//! 取证包规范（`docs/process/evidence-pack.md` §2.2）要求包内每个文件都有 sha256，
//! 且接收方**先校验哈希再解压**。这条纪律的价值在于"哈希算得对"，
//! 而"算得对"是可以被**机械验证**的 —— [`tests`] 里放了 FIPS 180-4 与
//! NIST 的公开测试向量（含 55/56/64/100 万字节这些恰好卡在填充边界的长度）。
//!
//! 测试向量通过 ⇒ 实现正确。这比"我引了个 crate 所以应该没问题"更强，
//! 因为向量是**外部权威**给的，不是我编的。
//!
//! # 一个刻意的取舍：没有 `std::io::Write` 流式接口
//!
//! 取证包的单文件上限是几十 MB（op 流），一次性 `digest` 足够。
//! 加流式接口会多出一份"部分状态"的复杂度，而目前**没有**调用方需要它 ——
//! 不做未被需要的抽象。
//!
//! # 为什么这个模块允许定长数组下标
//!
//! 本项目默认禁止下标（`clippy::indexing_slicing`），理由是"越界 = panic"。
//! 但 SHA-256 是**逐字节照抄的规范算法**：`w[i-15]`、`K[i]`、`H0[k]` 这些下标
//! 的**上界由算法本身钉死**（`i < 64`、`w` 长度 64），改成迭代器/`windows()`
//! 会让代码与 FIPS 180-4 的伪代码对不上 —— 那才是真正容易抄错的地方。
//!
//! 因此这里**局部**放行该 lint，并用**外部测试向量**（FIPS/NIST，见 `tests`）
//! 而不是"没有 panic"来验收正确性。放行范围仅限本模块，不外溢。
#![allow(clippy::indexing_slicing)]

/// SHA-256 初始向量（FIPS 180-4 §5.3.3）。
const H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// 轮常量（FIPS 180-4 §4.2.2）：前 64 个素数立方根小数部分的前 32 位。
const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// SHA-256 计算失败。
///
/// 这个类型的存在是为了让"算不出来"是一等公民：`chunks_exact(4)` 在数学上
/// 保证不会失败，但与其 `unwrap_or(0)` 把错误**伪装成摘要**（那会产出一个
/// 看起来合法、实际错误的哈希，正是本项目最怕的静默错误），不如让它可返回。
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Sha256Error {
    /// 内部状态与算法不变量不符（分块/字长）。**出现即实现有 bug**。
    #[error("SHA-256 内部状态错误：分块不是 4 字节对齐（实现缺陷，请报单）")]
    MisalignedBlock,
}

/// 计算 `data` 的 SHA-256，返回 32 字节摘要。
pub fn digest(data: &[u8]) -> Result<[u8; 32], Sha256Error> {
    let mut h = H0;

    // --- 填充（FIPS 180-4 §5.1.1）----------------------------------------
    // 消息 || 0x80 || 0x00.. || 64 位大端比特长度，总长 ≡ 0 mod 64。
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    // --- 逐块压缩（§6.2.2）-----------------------------------------------
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (word, chunk) in w.iter_mut().take(16).zip(block.chunks_exact(4)) {
            let bytes = <[u8; 4]>::try_from(chunk).map_err(|_| Sha256Error::MisalignedBlock)?;
            *word = u32::from_be_bytes(bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];

        for i in 0..64 {
            let big_s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(big_s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let big_s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = big_s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (chunk, word) in out.chunks_exact_mut(4).zip(h.iter()) {
        // `chunks_exact_mut(4)` 保证长度，索引被迭代器取代。
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    Ok(out)
}

/// 计算 SHA-256 并返回**小写十六进制**字符串（`SHA256SUMS` 的书写形式）。
///
/// 内部错误（理论不可达）时返回 `Err`，**绝不返回一个假的哈希**：
/// 一个看起来合法的错误哈希会让"校验通过"变成谎话，比直接报错危险得多。
pub fn hex_digest(data: &[u8]) -> Result<String, Sha256Error> {
    let bytes = digest(data)?;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试专用：算不出来就**断言失败**（生产代码里没有这条捷径）。
    ///
    /// 失败用 `unreachable!` 而不是 `panic!`/`expect`：这是本仓既有约定
    /// （见 `crates/sync/src/op_json.rs` 的测试），让"测试失败"与"生产代码 panic"
    /// 用不同的词 —— `rg 'panic!'` 才仍然是"查生产代码有没有崩"的有效手段。
    fn hex(data: &[u8]) -> String {
        hex_digest(data).unwrap_or_else(|e| unreachable!("测试向量必须能算出摘要，实际失败：{e}"))
    }

    /// hex 编码必须定长 64 且全小写 —— `SHA256SUMS` 的校验工具按此解析。
    #[test]
    fn hex_is_lowercase_and_fixed_width() {
        let digest = hex(b"abc");
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "摘要必须全小写十六进制: {digest}"
        );
    }

    /// **外部权威测试向量**（FIPS 180-4 附录 B + NIST CAVP 公开样例）。
    ///
    /// 这些值不是我算出来的 —— 是从标准文档抄来的。所以它们通过意味着
    /// "实现与标准一致"，而不是"实现与自己的输出一致"。
    #[test]
    fn fips_test_vectors() {
        let cases: [(&[u8], &str); 7] = [
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
            // --- 填充边界：55 / 56 字节。56 是"必须再开一个块"的临界点。 ---
            (
                b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            ),
            (
                b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            ),
            // 64 字节：恰好整块。
            (
                b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
        ];

        for (input, expected) in cases {
            let actual = hex(input);
            assert_eq!(actual, expected, "输入长度 {} 的摘要不符", input.len());
        }
    }

    /// 100 万字节 `'a'`（FIPS 180-4 §B.2 的经典长向量）—— 覆盖多块与长度编码高位。
    #[test]
    fn million_a_vector() {
        let data = vec![b'a'; 1_000_000];
        assert_eq!(
            hex(&data),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// 长度字段必须是 **64 位大端**：56 字节是"必须再开一个块"的临界点，
    /// 而 `0x80` 填充后若把长度写成 32 位，这两条断言就会同时崩。
    ///
    /// 期望值来自独立实现（.NET `SHA256`）与 NIST 向量 —— 不是本模块自产的。
    #[test]
    fn length_field_is_eight_bytes() {
        let a = vec![0u8; 55];
        let b = vec![0u8; 56];
        // 同一个内容、两个不同长度 ⇒ 摘要必须不同（长度进哈希）。
        assert_ne!(hex(&a), hex(&b));
        assert_eq!(
            hex(&a),
            "02779466cdec163811d078815c633f21901413081449002f24aa3e80f0b88ef7"
        );
        assert_eq!(
            hex(&b),
            "d4817aa5497628e7c77e6b606107042bbba3130888c5f47a375e6179be789fbb"
        );
    }
}
