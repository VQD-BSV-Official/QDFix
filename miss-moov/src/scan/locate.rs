//! Tìm vị trí dữ liệu mdat trong file hỏng (3 chiến lược).

use super::audio::head_ok;
use super::{probe, Cfg};
use crate::util::{be32, be64, Src};

pub struct Loc {
    pub data_start: u64, // byte đầu tiên của dữ liệu mẫu
    pub hdr: u64,        // độ dài header mdat gốc (8 hoặc 16)
    pub end: u64,        // giới hạn cuối của dữ liệu
    pub ftyp: Option<Vec<u8>>, // ftyp nguyên vẹn ở đầu file hỏng (nếu có)
    pub clean: bool,     // phần trước mdat chỉ gồm ftyp/free/... (không có moov)
}

pub fn is_known(t: &[u8; 4]) -> bool {
    matches!(t, b"ftyp" | b"free" | b"skip" | b"wide" | b"mdat" | b"moov" | b"junk" | b"uuid" | b"pnot")
}

pub fn locate(src: &Src, cfg: &Cfg) -> Option<Loc> {
    // 1) Duyệt box cấp cao từ đầu file
    let mut pos = 0u64;
    let mut first = true;
    let mut ftyp: Option<Vec<u8>> = None;
    let mut clean = true;
    while pos + 8 <= src.len {
        let mut h = [0u8; 16];
        let n = if pos + 16 <= src.len { 16 } else { 8 };
        if !src.read_at(pos, &mut h[..n]) {
            break;
        }
        let typ = [h[4], h[5], h[6], h[7]];
        if !is_known(&typ) {
            break;
        }
        let mut size = be32(&h) as u64;
        let mut hdr = 8u64;
        if size == 1 {
            if n < 16 {
                break;
            }
            size = be64(&h[8..]);
            hdr = 16;
        }
        if first {
            if &typ == b"ftyp" && (16..=4096).contains(&size) && pos + size <= src.len {
                ftyp = src.vec_at(pos, size as usize);
            }
            first = false;
        }
        if &typ == b"mdat" {
            let end = if size == 0 || size < hdr || pos + size > src.len { src.len } else { pos + size };
            if probe(src, cfg, pos + hdr, end, 4) {
                return Some(Loc { data_start: pos + hdr, hdr, end, clean: clean && ftyp.is_some(), ftyp });
            }
            break;
        }
        if &typ == b"moov" {
            clean = false;
        }
        if size < hdr || pos + size > src.len {
            break;
        }
        pos += size;
    }

    // 2) Header hỏng: quét chữ ký "mdat" trong toàn file
    const BS: u64 = 4 * 1024 * 1024;
    let mut off = 0u64;
    while off + 4 <= src.len {
        let n = (src.len - off).min(BS + 3) as usize;
        let buf = match src.vec_at(off, n) {
            Some(b) => b,
            None => break,
        };
        let mut i = 0usize;
        while i < BS as usize && i + 4 <= buf.len() {
            if &buf[i..i + 4] == b"mdat" {
                let abs = off + i as u64;
                if abs >= 4 {
                    if let Some(sb) = src.vec_at(abs - 4, 4) {
                        let mut sz = be32(&sb) as u64;
                        let start = abs - 4;
                        let mut hdr = 8u64;
                        if sz == 1 {
                            hdr = 16;
                            sz = match src.vec_at(abs + 4, 8) {
                                Some(x) => be64(&x),
                                None => 0,
                            };
                        }
                        let end = if sz == 0 || sz < hdr || start + sz > src.len { src.len } else { start + sz };
                        if probe(src, cfg, start + hdr, end, 4) {
                            return Some(Loc { data_start: start + hdr, hdr, end, ftyp: None, clean: false });
                        }
                    }
                }
            }
            i += 1;
        }
        off += BS;
    }

    // 3) Mất luôn cả header mdat: quét cấu trúc mẫu (audio/video) từ đầu file
    let ov = cfg.asz as usize + 16;
    let mut off = 0u64;
    while off + 8 <= src.len {
        let n = (src.len - off).min(BS + ov as u64) as usize;
        let buf = match src.vec_at(off, n) {
            Some(b) => b,
            None => break,
        };
        let l = cfg.len_size;
        let mut i = 0usize;
        while i < BS as usize && i + l + 1 < buf.len() {
            let mut cand = false;
            // ứng viên video: byte đầu độ dài = 0 và header NAL hợp lý (mp4v: start code VOP)
            if cfg.mp4v {
                cand = buf[i..].starts_with(&[0, 0, 1, 0xB6]);
            } else if buf[i] == 0 {
                let h = buf[i + l];
                let t = h & 31;
                if h & 0x80 == 0 && matches!(t, 1 | 5 | 6 | 7 | 8 | 9) {
                    cand = true;
                }
            }
            // ứng viên audio: 3 bit đầu hợp lệ và khung kế tiếp (nếu nằm trong buffer) cũng hợp lệ
            if !cand && cfg.asz > 0 && cfg.top3[(buf[i] >> 5) as usize] {
                let j = i + cfg.asz as usize;
                cand = match buf.get(j) {
                    Some(b) => cfg.top3[(*b >> 5) as usize] || *b == 0,
                    None => true,
                };
            }
            // ứng viên audio VBR: đầu khung khớp mặt nạ học được
            if !cand {
                if let Some(v) = &cfg.vb {
                    cand = head_ok(v, &buf[i..]);
                }
            }
            if cand {
                let p = off + i as u64;
                if probe(src, cfg, p, src.len, 8) {
                    return Some(Loc { data_start: p, hdr: 16, end: src.len, ftyp: None, clean: false });
                }
            }
            i += 1;
        }
        off += BS;
    }
    None
}
