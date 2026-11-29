//! 8bit（NV12）与 10bit（P010）之间的位深转换。
//!
//! 客户端只认某一种输出 subtype，而码流的位深由视频决定；当两者不一致
//! 且客户端不肯重新协商时，软件路径自己转，保证"永远至少能播"。
//!
//! 两个格式都是 Y 平面后紧跟交错的 UV 平面，逐采样换算即可。

/// P010（10bit 高位对齐）→ NV12（8bit）
pub fn p010_to_nv12(src: &[u8]) -> Vec<u8> {
    debug_assert_eq!(src.len() % 2, 0);
    src.chunks_exact(2)
        .map(|c| {
            let v = u16::from_le_bytes([c[0], c[1]]);
            (v >> 6).min(255) as u8
        })
        .collect()
}

/// NV12（8bit）→ P010（10bit 高位对齐）
pub fn nv12_to_p010(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len() * 2);
    for b in src {
        out.extend_from_slice(&((*b as u16) << 6).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_8bit() {
        let nv12: Vec<u8> = vec![0, 16, 128, 235, 255];
        let p010 = nv12_to_p010(&nv12);
        assert_eq!(p010.len(), nv12.len() * 2);
        assert_eq!(p010_to_nv12(&p010), nv12);
    }

    #[test]
    fn p010_high_bits_used() {
        // 10bit 值 512 存在高 10 位 → 左移 6 后是 0x8000
        let p = nv12_to_p010(&[128]);
        assert_eq!(u16::from_le_bytes([p[0], p[1]]), 128 << 6);
        let back = p010_to_nv12(&[0x00, 0x20]);
        assert_eq!(back, vec![128]);
    }

    #[test]
    fn clamps_overshoot() {
        // 0xFFFF >> 6 = 1023 → 截到 255
        assert_eq!(p010_to_nv12(&[0xFF, 0xFF]), vec![255]);
    }
}
