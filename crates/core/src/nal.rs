//! NAL 打包格式归一化 + Annex B 扫描。
//!
//! Media Foundation 给解码器的样本有两种可能：
//! - **Annex B**：`00 00 01` / `00 00 00 01` 分隔（文档说的就是这种）；
//! - **长度前缀**：MP4 里的存法，每个 NALU 前有 1/2/4 字节大端长度
//!   （实际拿到的就是这种，hvcC 的 `lengthSizeMinusOne` 决定长度宽度）。
//!
//! FFmpeg 的 hevc 解码器只吃 Annex B，所以进解码器之前统一转换。
//! 参数集（VPS/SPS/PPS）从 `MF_MT_MPEG_SEQUENCE_HEADER` 里的 hvcC 解出来，
//! 在 flush 之后重新注入 —— 否则 seek 回来第一批帧会解不出来。

/// hvcC 里解出来的参数集（已经是 Annex B 形式）
#[derive(Debug, Clone)]
pub struct NalConfig {
    pub length_size: usize,
    /// VPS/SPS/PPS，带起始码
    pub params: Vec<u8>,
}

impl Default for NalConfig {
    fn default() -> Self {
        Self {
            length_size: 4,
            params: Vec::new(),
        }
    }
}

/// 解析 `HEVCDecoderConfigurationRecord`（ISO/IEC 14496-15 §8.3.3.1）
pub fn parse_hvcc(blob: &[u8]) -> Option<NalConfig> {
    if blob.len() < 23 || blob[0] != 1 {
        return None;
    }
    let length_size = (blob[21] & 0x3) as usize + 1;
    let num_arrays = blob[22] as usize;
    let mut pos = 23;
    let mut params = Vec::new();
    for _ in 0..num_arrays {
        if pos + 3 > blob.len() {
            break;
        }
        let nal_type = blob[pos] & 0x3F;
        let count = u16::from_be_bytes([blob[pos + 1], blob[pos + 2]]) as usize;
        pos += 3;
        for _ in 0..count {
            if pos + 2 > blob.len() {
                break;
            }
            let len = u16::from_be_bytes([blob[pos], blob[pos + 1]]) as usize;
            pos += 2;
            if pos + len > blob.len() {
                break;
            }
            // 只要参数集：VPS(32) / SPS(33) / PPS(34)
            if matches!(nal_type, 32..=34) {
                params.extend_from_slice(&[0, 0, 0, 1]);
                params.extend_from_slice(&blob[pos..pos + len]);
            }
            pos += len;
        }
    }
    Some(NalConfig {
        length_size,
        params,
    })
}

fn starts_with_start_code(data: &[u8]) -> bool {
    data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
}

/// 把长度前缀的样本转成 Annex B；已经是 Annex B 就原样返回。
pub fn to_annexb(data: &[u8], length_size: usize) -> Vec<u8> {
    if starts_with_start_code(data) {
        return data.to_vec();
    }
    let ls = length_size.clamp(1, 4);
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut i = 0usize;
    while i + ls <= data.len() {
        let mut len = 0usize;
        for k in 0..ls {
            len = (len << 8) | data[i + k] as usize;
        }
        i += ls;
        if len == 0 || i + len > data.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[i..i + len]);
        i += len;
    }
    if out.is_empty() {
        // 解析不出来就别改，原样交给解码器（它至少能报个可读错）
        return data.to_vec();
    }
    out
}

/// 准备一个待送入解码器的 access unit：必要时前置参数集。
pub fn prepare(data: &[u8], cfg: &NalConfig, with_params: bool) -> Vec<u8> {
    let annexb = to_annexb(data, cfg.length_size);
    if !with_params || cfg.params.is_empty() {
        return annexb;
    }
    let mut out = Vec::with_capacity(cfg.params.len() + annexb.len());
    out.extend_from_slice(&cfg.params);
    out.extend_from_slice(&annexb);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_annexb_through() {
        let d = [0u8, 0, 1, 0x26, 0x01, 0xff];
        assert_eq!(to_annexb(&d, 4), d.to_vec());
        let d2 = [0u8, 0, 0, 1, 0x26, 0x01];
        assert_eq!(to_annexb(&d2, 4), d2.to_vec());
    }

    #[test]
    fn converts_length_prefix() {
        // 两个 NALU：[len=3][a b c][len=2][d e]
        let d = [0u8, 0, 0, 3, 1, 2, 3, 0, 0, 0, 2, 4, 5];
        let out = to_annexb(&d, 4);
        assert_eq!(out, vec![0, 0, 0, 1, 1, 2, 3, 0, 0, 0, 1, 4, 5]);
    }

    #[test]
    fn parses_hvcc_params() {
        // 最小 hvcC：22 字节头 + 1 个 VPS 数组
        let mut blob = vec![0u8; 23];
        blob[0] = 1;
        blob[21] = 0x03; // lengthSizeMinusOne = 3
        blob[22] = 1; // 1 个数组
        blob.push(0x20); // nal_type = 32 (VPS)
        blob.extend_from_slice(&1u16.to_be_bytes());
        blob.extend_from_slice(&2u16.to_be_bytes());
        blob.extend_from_slice(&[0x40, 0x01]);
        let cfg = parse_hvcc(&blob).expect("hvcC");
        assert_eq!(cfg.length_size, 4);
        assert_eq!(cfg.params, vec![0, 0, 0, 1, 0x40, 0x01]);
    }

    #[test]
    fn rejects_bad_hvcc() {
        assert!(parse_hvcc(&[0u8; 4]).is_none());
        assert!(parse_hvcc(&[]).is_none());
    }
}
/// HEVC NAL 单元类型（`nal_unit_header` 的 6 bit）
pub fn nal_type(data: &[u8], offset: usize) -> Option<u8> {
    data.get(offset).map(|b| (b >> 1) & 0x3F)
}

/// 遍历 Annex B 流里的每个 NALU，回调 (nal_type, 起始偏移, 长度)。
pub fn for_each_nal<F: FnMut(u8, usize, usize)>(data: &[u8], mut f: F) {
    let mut i = 0usize;
    let mut cur: Option<(u8, usize)> = None; // (nal_type, payload_start)
    while i + 3 <= data.len() {
        let sc3 = data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1;
        let sc4 = i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1;
        if sc3 || sc4 {
            if let Some((ty, start)) = cur.take() {
                f(ty, start, i.saturating_sub(start));
            }
            let hdr = i + if sc4 { 4 } else { 3 };
            if let Some(ty) = nal_type(data, hdr) {
                cur = Some((ty, hdr));
            }
            i = hdr;
        } else {
            i += 1;
        }
    }
    if let Some((ty, start)) = cur {
        f(ty, start, data.len().saturating_sub(start));
    }
}

/// VCL（图像数据）NAL 类型范围：0..=31
pub fn contains_vcl(data: &[u8]) -> bool {
    let mut found = false;
    for_each_nal(data, |ty, _, _| {
        if ty <= 31 {
            found = true;
        }
    });
    found
}

/// 第一个 NALU 的类型（日志用）
pub fn first_type(data: &[u8]) -> Option<u8> {
    let mut first = None;
    for_each_nal(data, |ty, _, _| {
        if first.is_none() {
            first = Some(ty);
        }
    });
    first
}

#[cfg(test)]
mod assemble_tests {
    use super::*;

    #[test]
    fn walks_nals() {
        let d = [
            0u8, 0, 0, 1, 0x40, 0x01, 0xaa, // VPS(32)
            0u8, 0, 1, 0x42, 0x01, 0xbb, // SPS(33)
            0u8, 0, 0, 1, 0x26, 0x01, 0xcc, // IDR_W_RADL(19)
        ];
        let mut types = Vec::new();
        for_each_nal(&d, |ty, _, _| types.push(ty));
        assert_eq!(types, vec![32, 33, 19]);
        assert_eq!(first_type(&d), Some(32));
        assert!(contains_vcl(&d));
    }

    #[test]
    fn params_only_has_no_vcl() {
        let d = [0u8, 0, 0, 1, 0x40, 0x01, 0xaa];
        assert!(!contains_vcl(&d));
        assert_eq!(first_type(&d), Some(32));
    }
}
