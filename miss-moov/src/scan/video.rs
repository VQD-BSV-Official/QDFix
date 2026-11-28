//! Nhận biết khung video: H.264 (NAL có tiền tố độ dài) và MPEG-4 Part 2 (VOP).

use super::audio::sg;
use super::Cfg;
use crate::util::Src;

#[derive(Clone, Copy)]
pub enum Nal {
    Ok { len: u64, typ: u8, fm0: bool },
    Trunc { typ: u8, fm0: bool },
    Bad,
}

pub fn nal_at(src: &Src, p: u64, end: u64, cfg: &Cfg) -> Nal {
    if cfg.mp4v {
        return Nal::Bad;
    }
    let l = cfg.len_size;
    let hl = if cfg.hevc { 2usize } else { 1usize }; // độ dài header NAL
    if p + (l + hl) as u64 > end {
        return Nal::Bad;
    }
    let rem = end - p;
    let want = (rem as usize).min(l + hl + 1);
    let mut buf = [0u8; 8];
    if !src.read_at(p, &mut buf[..want]) {
        return Nal::Bad;
    }
    let mut len = 0u64;
    for b in buf.iter().take(l) {
        len = (len << 8) | *b as u64;
    }
    let h = buf[l];
    let typ: u8 = if cfg.hevc {
        // HEVC: forbidden_zero_bit=0, nuh_layer_id=0, nuh_temporal_id_plus1 = 1..7.
        // Quy về mã kiểu H.264 để phần quét dùng chung: 1 = lát thường, 5 = IRAP (sync),
        // 6 = NAL mở đầu AU (VPS/SPS/PPS/AUD/SEI tiền tố), 12 = NAL thuộc AU hiện tại (EOS/EOB/FD/SEI hậu tố).
        let b1 = buf[l + 1];
        if h & 0x81 != 0 || !(1..=7).contains(&b1) {
            return Nal::Bad;
        }
        match (h >> 1) & 63 {
            0..=9 => 1,
            16..=21 => 5,
            32..=35 | 39 => 6,
            36..=38 | 40 => 12,
            _ => return Nal::Bad,
        }
    } else {
        if h & 0x80 != 0 {
            return Nal::Bad;
        }
        let typ = h & 31;
        let ri = (h >> 5) & 3;
        let ok = match typ {
            1 => true,
            5 | 7 | 8 => ri != 0,
            6 | 9 => ri == 0,
            _ => false,
        };
        if !ok {
            return Nal::Bad;
        }
        typ
    };
    if len == 0 || len > 256 * 1024 * 1024 {
        return Nal::Bad;
    }
    // first_mb_in_slice == 0 (H.264) / first_slice_segment_in_pic_flag == 1 (HEVC): bit đầu của slice header
    let fm0 = (typ == 1 || typ == 5) && want > l + hl && buf[l + hl] & 0x80 != 0;
    if p + l as u64 + len > end {
        Nal::Trunc { typ, fm0 }
    } else {
        Nal::Ok { len, typ, fm0 }
    }
}

/// Header NAL (byte đầu của NAL, kèm byte kế nếu có) có thể là NAL mở đầu một khung video không?
/// Thiếu byte thì coi là hợp lệ.
pub fn nal_head_ok(cfg: &Cfg, h: &[u8]) -> bool {
    let Some(&b0) = h.first() else { return true };
    if cfg.hevc {
        b0 & 0x81 == 0
            && matches!((b0 >> 1) & 63, 0..=9 | 16..=21 | 32..=35 | 39)
            && h.get(1).map_or(true, |&b1| (1..=7).contains(&b1))
    } else {
        b0 & 0x80 == 0 && matches!(b0 & 31, 1 | 5 | 6 | 7 | 8 | 9)
    }
}

// ── video MPEG-4 Part 2 ──

/// Start code đầu khung mp4v tại p (B0 = VOS, B3 = GOP, B6 = VOP): trả về byte mã.
pub fn vhead(src: &Src, p: u64, end: u64) -> Option<u8> {
    let mut h = [0u8; 4];
    (p + 4 <= end && src.read_at(p, &mut h) && h[..3] == [0, 0, 1] && matches!(h[3], 0xB0 | 0xB3 | 0xB6)).then(|| h[3])
}

/// Khung mp4v bắt đầu tại p: (độ dài, keyframe). Khung kết thúc ở start code VOP kế tiếp, trừ đoạn audio CBR
/// (khớp chữ ký, căn theo biên mẫu) đứng ngay trước nó. Hết dữ liệu mà không có start code kế: chỉ chấp nhận khi
/// tìm thấy đoạn audio ở cuối, nếu không khung bị cắt dở -> None.
pub fn vop(src: &Src, cfg: &Cfg, p: u64, end: u64) -> Option<(u64, bool)> {
    vhead(src, p, end)?;
    let ik = |q: u64| src.byte(q + 4).map_or(false, |b| b >> 6 == 0); // vop_coding_type == I
    let (mut seen, mut key) = (src.byte(p + 3) == Some(0xB6), false);
    if seen {
        key = ik(p);
    }
    let (mut o, mut q) = (p + 4, end);
    let mut buf = vec![0u8; 1 << 16];
    'w: while o + 4 <= end {
        let n = (end - o).min(buf.len() as u64) as usize;
        if !src.read_at(o, &mut buf[..n]) {
            return None;
        }
        for i in 0..n.saturating_sub(3) {
            if buf[i + 2] == 1 && buf[i] == 0 && buf[i + 1] == 0 && matches!(buf[i + 3], 0xB0 | 0xB3 | 0xB6) {
                if !seen && buf[i + 3] == 0xB6 {
                    (seen, key) = (true, ik(o + i as u64));
                } else if seen {
                    q = o + i as u64;
                    break 'w;
                }
            }
        }
        if n < buf.len() {
            break;
        }
        o += n as u64 - 3;
    }
    if !seen || q - p > 1 << 26 {
        return None;
    }
    let d = src.vec_at(p, (q - p) as usize)?;
    let (cs, l) = (cfg.asz as usize, d.len());
    let e = if cs == 0 || cfg.sig.is_empty() {
        if q == end { return None } else { l }
    } else if q == end {
        (8..=l.checked_sub(cs)?).find(|&s| d[s..].chunks_exact(cs).all(|c| sg(&cfg.sig, c)))?
    } else {
        let mut e = l;
        while e >= 8 + cs && sg(&cfg.sig, &d[e - cs..e]) {
            e -= cs;
        }
        e
    };
    Some((e as u64, key))
}
