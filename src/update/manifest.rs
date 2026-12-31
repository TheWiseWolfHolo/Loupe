// SPDX-License-Identifier: GPL-3.0-only
//! 更新清单：`latest.json` 的结构与签名校验。
//!
//! 防篡改靠**签名**而不是 hash：清单与安装包放在同一个 Release 里，能改包的人也能顺手
//! 改清单里的 sha256，两者一起改就校验不出来了。因此发布机用离线私钥对
//! `payload()` 产出的规范化文本签名，程序内置公钥验签，验签不过直接拒绝。
//!
//! 签名同时绑定版本号（防降级/拼接：把「新版本号 + 旧包」拼一起会验签失败）。

use ed25519_dalek::{Signature, VerifyingKey};
use fips204::ml_dsa_65;
use fips204::traits::{SerDes, Verifier};

/// 签名载荷的格式版本前缀：将来改格式时一并改它，旧客户端会直接判定为无效。
const PAYLOAD_TAG: &str = "loupe-update-v1";

/// 默认内置更新公钥（Ed25519，32 字节，十六进制）。
const DEFAULT_UPDATE_PUBKEY_HEX: &str = "4efaf84874002fd48960ac27753d35a72882f10ac46d0b250ad5e1cf7997b2a4";

/// 内置更新公钥（Ed25519，32 字节，十六进制）。
///
/// 对应私钥不入库，由发布者在离线环境或 CI Secret 中保管。
/// 编译期可通过 `LOUPE_UPDATE_ED25519_PUBKEY` 环境变量替换为自定义公钥。
pub const UPDATE_PUBKEY_HEX: &str = match option_env!("LOUPE_UPDATE_ED25519_PUBKEY") {
    Some(v) => {
        if v.is_empty() {
            DEFAULT_UPDATE_PUBKEY_HEX
        } else {
            v
        }
    }
    None => DEFAULT_UPDATE_PUBKEY_HEX,
};

/// 默认内置后量子更新公钥（FIPS 204 ML-DSA-65，1952 字节，十六进制）。
const DEFAULT_UPDATE_MLDSA65_PUBKEY_HEX: &str = concat!(
    "ebd7edbe83ab7e632b2a6ae544c60777a7c0137e805d7b698c81780cda15256c",
    "7ee4a92b6f76854c388e5e1bff8cd6a2bc3f881dd0cfa1474f2a43a38502b266",
    "ec9c80f4c1628ff10069d96321dee97755ba6ddd4eed48621a870dd47cd9a1a6",
    "84b0dd8c234d116be1f457015ea7b7b22edf5e81aabb855bf3c4bdbfeb012d21",
    "1212b9e4256164a62cd806c1f78c3643bd7d7d851014d55a37e159a324d946ad",
    "6302243d4640c924acc866e7b4d81f6aeceab41692093ea4f58930372ca561e0",
    "1dc02f5d21c6bcf51490bd159199444848eb6d7c0b3e734f44d8a56c948b3b62",
    "80bce56a612aebf8414993f1a4cba0b226f22e181d891b62d29ce7e32952f452",
    "c3bb316187af2d4e06ea649489b83e2aa8805d8625d94ca481bf1cb5068816e0",
    "5ee67d3c28293fb16a9dd5306634625f54aebcaa33b4227b8ae0e2818b89a746",
    "d35a978803165a205e5438a8eaaf323117988a990eb5c2e18d9372ac3e480027",
    "dfbcb1747b6149b6abce94b3f8faf4872c776fe626faacb17bd4bb336b9d88ce",
    "61fbc03005977793aa4bee41c49aa9a60d28b80b509c8bf17d8030b88cb832d7",
    "a17a916633426d2c38df43de8835bbcba537431928f3f36f6ca5b80b08411f57",
    "714b93d8514ff0f1e93cd41edbc2087077a343277b5151cd6982f85e47c08b0d",
    "50f5a997f18165a5e19cbaf58f5b506897fc65e472472627b94f6b61fb40b193",
    "ad34d28f352a8bf472545e74d09ef295ba057db428f799fcc7e7a3b6372bd165",
    "41dc7eed3f7558749b766fce34c43224b4865112cfad0cbab76bf072255eda35",
    "eafe5fd828585660aecf733b5236358a669cdf846a0cf0ed3171ea2773894231",
    "2d2dde05a308f3c895d7c7c887171e73eee2d27f7d312e287d36f4e4055211b1",
    "59b08b827f71c8a02094a8579747c059663505b3e1994f8f85e33f111d7d2173",
    "0baf9abcdf6d6295272ec76b54b2093889e28d7c094e50f5b92b52b9f655f4f1",
    "e9205cf9ee8e0c04d38cf61afcbf0456ad2cff986ad49fc24abafb3000568adc",
    "793547843cd1ceec89ffa5355320b5051e0100a762f6bf40d365e7eb0b75686e",
    "34d7d915c16f86a63d13d4ee2821f12e421631ae04abe172d457a77f55a87e56",
    "dbd1d8487f547bee5525df5616859690b2a818d7996c67cacc035405659f304a",
    "be69ce6bf34f4b7b630245674ab2588e25aaae0800e58eebab3bfa43c1bcdebd",
    "c2aee38923406800dd8ef28e23d96ae437a1cff9e7bd57e605d687689efdd364",
    "e15e2cd98d7859d1eb9e13bf29dc2794d7d0888462128e324a424197503c524f",
    "2e09421c05bd317ba1e8bfe3dfd2d93603ae500831f42efc07b91af9b4811229",
    "f9f189ba34277d49b2e5226517b6db546dda602de4ad688a7b013760215858a2",
    "a229e314beb2579fe8fede2bc1f7d061dad48ec6df5f884df4d43f382d438e00",
    "31ae2ae26b7ce06b557b0cac738aba5c2442c1afa37034672645f1a83455d8c5",
    "8a8825cc57904538748b83a3f32c49a49945c4a4ccae58e24397f47354e676fb",
    "12008d1d29d2c59c6cbe22a6792d1c250888477cf93b128c91d38b1e529a1f02",
    "30cae5f14f06f33955559b72fd028ae8ac16b399ba0584ad35660f90d380a982",
    "b6242dc67acbcac7062ddd693b7b3cf2472d8c3ac26ec849283f2e1e02dcf5f7",
    "cceb985b13fd5ff0079dba17ade8b3ccc97021f8d2329d7ff92e5ea1eee482f2",
    "5eb96cadc67a8b3e0ea94245d14a9bc5b4847cb2d7fb60c6f7c21a6f4c637c5a",
    "8a4d5bb9830d1aa3d550de7712c8bced4ec252b17c655ef0148df12b97630c0f",
    "4afbd80d237b50aaac71e2a208ebc49a6f02b5af4f2d35e0d1210879b1601873",
    "8229dffbf94872c28a7f5d361f2437d2f27dee5380b554f2ecdb528a58d654f4",
    "f7ee2cabd18e5138dbc7006509962a830a38ebaef56a9ba8830ec04aaca3f9d2",
    "e656cf3d06f47775a97bc620a2106e1e2f2c3aa62944ab65919faf37482e8d58",
    "b1f88cc3717705783d7a05078afc6ae3efbdba038718520e49f8276e84ba33c1",
    "daf11cd4ac4a1749c6d19556fb1085e4e81a9b80bdcb7c112ab5eb2463f7f8fc",
    "6e03ae96929d48e37b58fc8f59f00ee7ab393358266a87ee1875a6786489e606",
    "67e6705c14d6313ce004afaa542da3e92913b727dbba40f1599e602bb9b21185",
    "f95a9fdb071f5c2dee84928fd434cd7da82312e3b56987abe0d873fe3e8030bb",
    "c678c52e0c552c3ffd714f205b0247360565386fdb29fecdea95198a4a807535",
    "d70a1b1da2237de35a0e3badb997b55cfe373de63b19c18582239a5531dfe661",
    "99b3410af13a8860b41b2d26fca8a00bd68c9f22cd0cdc533f77e5b2e874b909",
    "041f735315e5d7d551f22e2f5cf2d1dc47c7b98453cab4bbb5011710c46b1785",
    "72af74956a8aa2570e39e8f714064255c17426a0013b97f8a8c52f54b2489e5d",
    "bc84e8c80f630231a816a90e017a55043cf8fb3fecac8733985465bf4b0a93f5",
    "de24b02bface67be29f63bec1a7f8f431f61fc75610eb1bda4e5cd9ef0ef1821",
    "69c87d9afae9873a0277c4f716ec685b30450f36ebe649e93d6fc581fc4fda95",
    "26441e2893ebc3170bc9acd081700fe193673f931f7d6a7cf9a91f384b09943c",
    "6f23689e24987acd52cb68aff786603f61d75702f6e4d0e6079e940bfc033cc2",
    "c441e0863829d7816be53137a89573c72929fc6565f14454eb9e689c39080f43",
    "dcfd1087b03b6dc481676b20c47dac4c7708be935290b59cefdc41d51ff07230",
);

/// 内置后量子更新公钥（FIPS 204 ML-DSA-65，1952 字节，十六进制）。
///
/// 对应离线私钥不入库；发布清单同时提供 `signature`（Ed25519）与 `signature_mldsa65`（ML-DSA-65），
/// 客户端强制要求两把签名同时通过。编译期可通过 `LOUPE_UPDATE_MLDSA65_PUBKEY` 环境变量替换。
pub const UPDATE_MLDSA65_PUBKEY_HEX: &str = match option_env!("LOUPE_UPDATE_MLDSA65_PUBKEY") {
    Some(v) => {
        if v.is_empty() {
            DEFAULT_UPDATE_MLDSA65_PUBKEY_HEX
        } else {
            v
        }
    }
    None => DEFAULT_UPDATE_MLDSA65_PUBKEY_HEX,
};

/// 更新清单。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Manifest {
    /// 新版本号（如 `0.7.0`）。
    pub version: String,
    /// 发布时间（ISO 8601，仅展示用，不参与验签语义）。
    #[serde(default)]
    pub pub_date: String,
    /// 更新说明（可选，展示在关于页）。
    #[serde(default)]
    pub notes: String,
    /// 安装包下载地址（GitHub 规范地址，加速前缀由客户端按可用镜像套用）。
    pub url: String,
    /// 安装包 SHA-256（小写十六进制）。
    pub sha256: String,
    /// 对 `payload()` 的 Ed25519 签名（十六进制，128 字符）。
    pub signature: String,
    /// 对 `payload()` 的 FIPS 204 ML-DSA-65 签名（十六进制，6618 字符）。
    pub signature_mldsa65: String,
}

impl Manifest {
    /// 被签名的规范化文本：标签 + 版本 + 摘要，一行一项。
    /// 版本参与签名，篡改版本号必须重新签名（否则防降级失效）。
    pub fn payload(&self) -> String {
        format!("{PAYLOAD_TAG}\n{}\n{}", self.version, self.sha256.to_ascii_lowercase())
    }

    /// 双签验签：内置 Ed25519 与 ML-DSA-65 两把公钥，必须同时验签通过。
    pub fn verify(&self) -> Result<(), String> {
        self.verify_with(UPDATE_PUBKEY_HEX, UPDATE_MLDSA65_PUBKEY_HEX)
    }

    /// 指定双公钥验签（单测用，便于注入测试密钥而不碰发布密钥）。
    pub fn verify_with(&self, ed25519_pubkey_hex: &str, mldsa65_pubkey_hex: &str) -> Result<(), String> {
        let payload = self.payload();
        let payload_bytes = payload.as_bytes();

        // 1. Ed25519 验签（经典防线）
        let ed_key = decode_hex(ed25519_pubkey_hex).ok_or("内置 Ed25519 更新公钥格式非法")?;
        let ed_key: [u8; 32] = ed_key
            .as_slice()
            .try_into()
            .map_err(|_| "内置 Ed25519 更新公钥长度非法")?;
        let ed_vk = VerifyingKey::from_bytes(&ed_key).map_err(|e| format!("Ed25519 更新公钥无效：{e}"))?;
        let ed_sig = decode_hex(&self.signature).ok_or("清单 Ed25519 签名不是合法十六进制")?;
        let ed_sig: [u8; 64] = ed_sig
            .as_slice()
            .try_into()
            .map_err(|_| "清单 Ed25519 签名长度应为 64 字节")?;
        let ed_sig = Signature::from_bytes(&ed_sig);
        ed_vk
            .verify_strict(payload_bytes, &ed_sig)
            .map_err(|_| "更新清单 Ed25519 验签失败（可能被篡改，或公钥与本版本不匹配）".to_string())?;

        // 2. FIPS 204 ML-DSA-65 验签（后量子防线，纯 ML-DSA 空上下文）
        let pq_key = decode_hex(mldsa65_pubkey_hex).ok_or("内置 ML-DSA-65 更新公钥格式非法")?;
        let pq_key: [u8; ml_dsa_65::PK_LEN] = pq_key
            .as_slice()
            .try_into()
            .map_err(|_| "内置 ML-DSA-65 更新公钥长度非法")?;
        let pq_vk = ml_dsa_65::PublicKey::try_from_bytes(pq_key).map_err(|e| format!("ML-DSA-65 更新公钥无效：{e}"))?;
        let pq_sig = decode_hex(&self.signature_mldsa65).ok_or("清单 ML-DSA-65 签名不是合法十六进制")?;
        let pq_sig: [u8; ml_dsa_65::SIG_LEN] = pq_sig
            .as_slice()
            .try_into()
            .map_err(|_| "清单 ML-DSA-65 签名长度应为 3309 字节")?;
        if !pq_vk.verify(payload_bytes, &pq_sig, b"") {
            return Err("更新清单 ML-DSA-65 验签失败（可能被篡改，或公钥与本版本不匹配）".to_string());
        }

        Ok(())
    }
}

/// 十六进制 → 字节。非法字符或奇数长度返回 None。
pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi as u8) << 4 | lo as u8);
    }
    Some(out)
}

/// 字节 → 小写十六进制。
pub fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            version: "0.14.0".into(),
            pub_date: "2026-11-22T10:00:00Z".into(),
            notes: String::new(),
            url: "https://github.com/TheWiseWolfHolo/Loupe/releases/download/v0.14.0/loupe-v0.14.0-x86_64-windows.exe"
                .into(),
            sha256: "aBcD".into(),
            signature: String::new(),
            signature_mldsa65: String::new(),
        }
    }

    #[test]
    fn payload_binds_version_and_digest() {
        let m = manifest();
        assert_eq!(
            m.payload(),
            "loupe-update-v1\n0.14.0\nabcd",
            "摘要应统一小写，版本必须进载荷"
        );
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(decode_hex("00ff10"), Some(vec![0x00, 0xff, 0x10]));
        assert_eq!(decode_hex("0"), None, "奇数长度应拒绝");
        assert_eq!(decode_hex("zz"), None, "非法字符应拒绝");
        assert_eq!(encode_hex(&[0x00, 0xff, 0x10]), "00ff10");
    }

    /// 双签验签：两把签名均正确时通过；篡改版本、摘要或任一签名都会被拒绝。
    #[test]
    fn signature_detects_tampering() {
        use ed25519_dalek::{Signer as EdSigner, SigningKey};
        use fips204::traits::{KeyGen, Signer as PqSigner};

        // 固定测试密钥（非发布密钥）：只用于验证双签逻辑，不涉及发布安全
        let ed_sk = SigningKey::from_bytes(&[7u8; 32]);
        let ed_pub_hex = encode_hex(&ed_sk.verifying_key().to_bytes());

        let (pq_pk, pq_sk) = ml_dsa_65::KG::keygen_from_seed(&[9u8; 32]);
        let pq_pub_hex = encode_hex(&pq_pk.into_bytes());

        let mut m = manifest();
        let payload = m.payload();
        m.signature = encode_hex(&ed_sk.sign(payload.as_bytes()).to_bytes());
        let pq_sig = pq_sk
            .try_sign_with_seed(&[11u8; 32], payload.as_bytes(), b"")
            .expect("测试 ML-DSA-65 签名应成功");
        m.signature_mldsa65 = encode_hex(&pq_sig);
        assert!(m.verify_with(&ed_pub_hex, &pq_pub_hex).is_ok(), "双签均正确应通过");

        // 改版本号（把新版本号配旧包）
        let mut tampered = m.clone();
        tampered.version = "0.6.0".into();
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "改版本号应验签失败"
        );

        // 改摘要（换包）
        let mut tampered = m.clone();
        tampered.sha256 = "deadbeef".into();
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "改摘要应验签失败"
        );

        // 仅篡改 Ed25519 签名（ML-DSA-65 完好）
        let mut tampered = m.clone();
        tampered.signature = encode_hex(&[0u8; 64]);
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "篡改 Ed25519 签名应验签失败"
        );

        // Ed25519 签名为空（ML-DSA-65 完好）
        let mut tampered = m.clone();
        tampered.signature.clear();
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "缺少 Ed25519 签名应验签失败"
        );

        // 仅篡改 ML-DSA-65 签名（翻转首字节，Ed25519 完好）
        let mut tampered = m.clone();
        let mut bad_pq = pq_sig;
        bad_pq[0] ^= 0xff;
        tampered.signature_mldsa65 = encode_hex(&bad_pq);
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "篡改 ML-DSA-65 签名应验签失败"
        );

        // ML-DSA-65 签名为空（Ed25519 完好）
        let mut tampered = m.clone();
        tampered.signature_mldsa65.clear();
        assert!(
            tampered.verify_with(&ed_pub_hex, &pq_pub_hex).is_err(),
            "缺少 ML-DSA-65 签名应验签失败"
        );
    }

    /// 内置双公钥必须均为合法公钥（占位全 0 或长度错误会被这里拦住）。
    #[test]
    fn builtin_pubkey_is_valid() {
        let ed_bytes = decode_hex(UPDATE_PUBKEY_HEX).expect("Ed25519 公钥应为十六进制");
        assert_eq!(ed_bytes.len(), 32, "Ed25519 公钥应为 32 字节");
        assert!(
            VerifyingKey::from_bytes(&ed_bytes.try_into().unwrap()).is_ok(),
            "Ed25519 公钥应能解析"
        );

        let pq_bytes = decode_hex(UPDATE_MLDSA65_PUBKEY_HEX).expect("ML-DSA-65 公钥应为十六进制");
        assert_eq!(pq_bytes.len(), ml_dsa_65::PK_LEN, "ML-DSA-65 公钥应为 1952 字节");
        assert!(
            ml_dsa_65::PublicKey::try_from_bytes(pq_bytes.try_into().unwrap()).is_ok(),
            "ML-DSA-65 公钥应能解析"
        );
    }

    /// 端到端：本地生成的 `dist/latest.json` 必须能用内置双公钥验签。
    /// 验证「离线双私钥 → update-sign 双签 → 客户端内置双公钥」完整链路。
    #[test]
    #[ignore = "需要先构建产物并生成最新清单"]
    fn verifies_generated_manifest() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dist/latest.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()));
        let m: Manifest = serde_json::from_str(&text).expect("清单应为合法 JSON");
        m.verify()
            .unwrap_or_else(|e| panic!("发布脚本生成的清单未通过内置双公钥验签：{e}"));
        assert!(
            crate::update::version::Version::parse(&m.version).is_some(),
            "清单版本号应可解析：{}",
            m.version
        );
    }
}
