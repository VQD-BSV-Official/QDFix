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
    if p + l as u64 + 1 > end {
        return Nal::Bad;
    }
    let rem = end - p;
    let want = if rem < (l + 2) as u64 { rem as usize } else { l + 2 };
    let mut buf = [0u8; 8];
    if !src.read_at(p, &mut buf[..want]) {
        return Nal::Bad;
    }
    let mut len = 0u64;
    for b in buf.iter().take(l) {
        len = (len << 8) | *b as u64;
    }
    let h = buf[l];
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
    if !ok || len == 0 || len > 256 * 1024 * 1024 {
        return Nal::Bad;
    }
    let fm0 = (typ == 1 || typ == 5) && want > l + 1 && buf[l + 1] & 0x80 != 0;
    if p + l as u64 + len > end {
        Nal::Trunc { typ, fm0 }
    } else {
        Nal::Ok { len, typ, fm0 }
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
