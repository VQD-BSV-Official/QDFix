//! File generic (moov mẫu, không có mdat): lấy VPS/SPS/PPS trong file hỏng, ghi ra file mẫu mới.
//! File generic gốc chỉ được đọc.

use std::path::Path;

use super::boxes::parse_boxes;
use crate::util::{Res, Src};
use qdcore::io::{be32, check_output, tagged_out};
use qdcore::mp4::{file_boxes, make_box};

/// Bộ đọc bit trên RBSP; hết dữ liệu thì trả 0.
struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn u(&mut self, n: usize) -> u32 {
        (0..n).fold(0, |v, _| {
            let b = self.0.get(self.1 / 8).map_or(0, |b| b >> (7 - self.1 % 8) & 1);
            self.1 += 1;
            v << 1 | b as u32
        })
    }
    fn flag(&mut self) -> bool {
        self.u(1) != 0
    }
    fn skip(&mut self, n: usize) {
        self.1 += n;
    }
    fn ue(&mut self) -> u32 {
        let mut z = 0;
        while z < 31 && !self.flag() {
            z += 1;
        }
        (1u32 << z) - 1 + self.u(z)
    }
    fn se(&mut self) -> i64 {
        let v = self.ue() as i64;
        if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) }
    }
}

/// Bỏ emulation prevention byte (00 00 03).
fn rbsp(n: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(n.len());
    for &b in n {
        if !(b == 3 && o.ends_with(&[0, 0])) {
            o.push(b);
        }
    }
    o
}

struct Video {
    w: u32,
    h: u32,
    fps: Option<(u32, u32)>, // (timescale, thời lượng mỗi khung)
    cfg: Vec<u8>,            // box avcC / hvcC
}

fn timing(b: &mut Bits, ticks: u32) -> Option<(u32, u32)> {
    if !b.flag() {
        return None;
    }
    let (units, scale) = (b.u(32), b.u(32));
    let d = units.checked_mul(ticks)?;
    (d != 0 && (1..=1000).contains(&(scale / d))).then_some((scale, d))
}

fn avc(sps: &[u8], pps: &[u8]) -> Option<Video> {
    let r = rbsp(sps);
    let mut b = Bits(&r, 8);
    let profile = b.u(8);
    b.skip(16);
    b.ue();
    let (mut chroma, mut bdl, mut bdc) = (1, 0, 0);
    if matches!(profile, 44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 244) {
        chroma = b.ue();
        if chroma == 3 {
            b.skip(1);
        }
        (bdl, bdc) = (b.ue(), b.ue());
        b.skip(1);
        if b.flag() {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if !b.flag() {
                    continue;
                }
                let (mut last, mut next) = (8i64, 8i64);
                for _ in 0..if i < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + b.se()).rem_euclid(256);
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    b.ue();
    match b.ue() {
        0 => {
            b.ue();
        }
        1 => {
            b.skip(1);
            b.se();
            b.se();
            for _ in 0..b.ue().min(255) {
                b.se();
            }
        }
        _ => {}
    }
    b.ue();
    b.skip(1);
    let (mbw, mbh) = (b.ue() + 1, b.ue() + 1);
    let fr = b.flag() as u32;
    if fr == 0 {
        b.skip(1);
    }
    b.skip(1);
    let c = if b.flag() { [b.ue(), b.ue(), b.ue(), b.ue()] } else { [0; 4] };
    let (cx, cy) = (if matches!(chroma, 1 | 2) { 2 } else { 1 }, if chroma == 1 { 2 } else { 1 });
    let w = mbw.checked_mul(16)?.checked_sub((c[0] + c[1]) * cx)?;
    let h = mbh.checked_mul(16 * (2 - fr))?.checked_sub((c[2] + c[3]) * cy * (2 - fr))?;
    let mut fps = None;
    if b.flag() {
        if b.flag() && b.u(8) == 255 {
            b.skip(32);
        }
        if b.flag() {
            b.skip(1);
        }
        if b.flag() {
            b.skip(4);
            if b.flag() {
                b.skip(24);
            }
        }
        if b.flag() {
            b.ue();
            b.ue();
        }
        fps = timing(&mut b, 2);
    }
    let mut p = vec![1, *sps.get(1)?, *sps.get(2)?, *sps.get(3)?, 0xFF, 0xE1];
    for (i, n) in [sps, pps].into_iter().enumerate() {
        if i == 1 {
            p.push(1);
        }
        p.extend((n.len() as u16).to_be_bytes());
        p.extend_from_slice(n);
    }
    if matches!(profile, 100 | 110 | 122 | 144) {
        p.extend([0xFC | chroma as u8, 0xF8 | bdl as u8, 0xF8 | bdc as u8, 0]);
    }
    Some(Video { w, h, fps, cfg: make_box(b"avcC", &p) })
}

/// profile_tier_level: phần general (96 bit) và các sub-layer.
fn skip_ptl(b: &mut Bits, subs: u32) {
    b.skip(96);
    let f: Vec<(bool, bool)> = (0..subs).map(|_| (b.flag(), b.flag())).collect();
    if subs > 0 {
        b.skip(2 * (8 - subs as usize));
    }
    for (p, l) in f {
        b.skip(88 * p as usize + 8 * l as usize);
    }
}

fn vps_fps(vps: &[u8]) -> Option<(u32, u32)> {
    let r = rbsp(vps);
    let mut b = Bits(&r, 16);
    b.skip(12);
    let subs = b.u(3);
    b.skip(17);
    skip_ptl(&mut b, subs);
    let first = if b.flag() { 0 } else { subs };
    for _ in first..=subs {
        b.ue();
        b.ue();
        b.ue();
    }
    let max_id = b.u(6) as usize;
    for _ in 0..b.ue().min(1023) {
        b.skip(max_id + 1);
    }
    timing(&mut b, 1)
}

fn hevc(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Video> {
    let r = rbsp(sps);
    let mut b = Bits(&r, 20);
    let subs = b.u(3);
    let nested = b.u(1);
    skip_ptl(&mut b, subs);
    b.ue();
    let chroma = b.ue();
    if chroma == 3 {
        b.skip(1);
    }
    let (mut w, mut h) = (b.ue(), b.ue());
    if b.flag() {
        let c = [b.ue(), b.ue(), b.ue(), b.ue()];
        w = w.checked_sub((c[0] + c[1]) * if matches!(chroma, 1 | 2) { 2 } else { 1 })?;
        h = h.checked_sub((c[2] + c[3]) * if chroma == 1 { 2 } else { 1 })?;
    }
    let (bdl, bdc) = (b.ue() as u8, b.ue() as u8);
    let mut p = vec![1];
    p.extend_from_slice(r.get(3..15)?);
    p.extend([0xF0, 0, 0xFC, 0xFC | chroma as u8, 0xF8 | bdl, 0xF8 | bdc, 0, 0]);
    p.extend([((subs + 1) << 3 | nested << 2 | 3) as u8, 3]);
    for (t, n) in [(0xA0, vps), (0xA1, sps), (0xA2, pps)] {
        p.extend([t, 0, 1]);
        p.extend((n.len() as u16).to_be_bytes());
        p.extend_from_slice(n);
    }
    Some(Video { w, h, fps: vps_fps(vps), cfg: make_box(b"hvcC", &p) })
}

/// Chuỗi NAL có tiền tố độ dài 4 byte bắt đầu tại d[0]: đủ bộ tham số thì dựng cấu hình.
fn param_chain(d: &[u8], is_hevc: bool) -> Option<Video> {
    let mut set: [Option<&[u8]>; 3] = [None; 3]; // VPS, SPS, PPS
    let mut p = 0;
    for _ in 0..8 {
        let len = be32(d.get(p..p + 4)?) as usize;
        if !(2..=4096).contains(&len) {
            return None;
        }
        let n = d.get(p + 4..p + 4 + len)?;
        let slot = match (is_hevc, if is_hevc { n[0] >> 1 } else { n[0] & 31 }) {
            (true, t @ 32..=34) => Some(t as usize - 32),
            (false, t @ 7..=8) => Some(t as usize - 6),
            (true, 35 | 39) | (false, 6 | 9) => None,
            _ => return None,
        };
        if let Some(i) = slot {
            set[i] = Some(n);
        }
        match set {
            [Some(v), Some(s), Some(pp)] if is_hevc => return hevc(v, s, pp),
            [_, Some(s), Some(pp)] if !is_hevc => return avc(s, pp),
            _ => p += 4 + len,
        }
    }
    None
}

fn find_params(src: &Src, is_hevc: bool) -> Option<Video> {
    const BS: usize = 4 << 20;
    const OV: usize = 32 << 10;
    let mut off = 0u64;
    while off < src.len {
        let d = src.vec_at(off, (src.len - off).min((BS + OV) as u64) as usize)?;
        for i in 0..d.len().saturating_sub(6).min(BS) {
            // lọc nhanh: độ dài nhỏ + header VPS (HEVC) hoặc SPS (H.264)
            let h = &d[i..i + 6];
            let start = h[0] == 0 && h[1] == 0 && if is_hevc { h[4] == 0x40 && h[5] == 1 } else { matches!(h[4], 0x27 | 0x47 | 0x67) };
            if start {
                if let Some(v) = param_chain(&d[i..], is_hevc) {
                    return Some(v);
                }
            }
        }
        off += BS as u64;
    }
    None
}

/// Chép cây box mẫu, thay thông số video; bỏ edts, dref luôn trỏ vào chính file.
fn patch(data: &[u8], v: &Video) -> Vec<u8> {
    let mut out = Vec::new();
    for b in parse_boxes(data) {
        let mut p = b.payload.to_vec();
        match &b.typ {
            b"edts" => continue,
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"dinf" => p = patch(&p, v),
            b"dref" => p = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &make_box(b"url ", &[0, 0, 0, 1])].concat(),
            b"tkhd" if p.len() >= 84 => {
                let n = p.len() - 8;
                p[n..n + 4].copy_from_slice(&(v.w << 16).to_be_bytes());
                p[n + 4..].copy_from_slice(&(v.h << 16).to_be_bytes());
            }
            // version 0: timescale @12, duration @16
            b"mdhd" if p.len() >= 20 && p[0] == 0 => {
                if let Some((ts, d)) = v.fps {
                    p[12..16].copy_from_slice(&ts.to_be_bytes());
                    p[16..20].copy_from_slice(&d.to_be_bytes());
                }
            }
            b"stts" if p.len() >= 16 => {
                if let Some((_, d)) = v.fps {
                    p[12..16].copy_from_slice(&d.to_be_bytes());
                }
            }
            b"stsd" if p.len() > 8 => {
                if let Some(e) = parse_boxes(&p[8..]).first().filter(|e| e.payload.len() >= 78) {
                    let mut s = e.payload[..78].to_vec();
                    s[24..26].copy_from_slice(&(v.w as u16).to_be_bytes());
                    s[26..28].copy_from_slice(&(v.h as u16).to_be_bytes());
                    s.extend_from_slice(&v.cfg);
                    for c in parse_boxes(&e.payload[78..]) {
                        if !matches!(&c.typ, b"avcC" | b"hvcC") {
                            s.extend(make_box(&c.typ, c.payload));
                        }
                    }
                    p = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &make_box(&e.typ, &s)].concat();
                }
            }
            _ => {}
        }
        out.extend(make_box(&b.typ, &p));
    }
    out
}

/// Có moov nhưng không có mdat: file generic.
pub fn is_template(src: &Src) -> bool {
    file_boxes(&mut src.f.borrow_mut(), src.len)
        .is_ok_and(|t| t.iter().any(|b| &b.1.typ == b"moov") && !t.iter().any(|b| &b.1.typ == b"mdat"))
}

/// Tạo `<bad>_generic.mov`; None: file hỏng không chứa bộ tham số.
pub fn make(tpl: &Src, bad: &Src, good_path: &str, bad_path: &str) -> Res<Option<String>> {
    let d = tpl.vec_at(0, tpl.len as usize).ok_or("cannot read generic file")?;
    let has = |t: &[u8]| d.windows(4).any(|w| w == t);
    let is_hevc = has(b"hvc1") && has(b"hvcC") || has(b"hev1");
    let Some(v) = find_params(bad, is_hevc) else {
        if find_params(bad, !is_hevc).is_some() {
            return Err(format!("file has {} headers: choose the matching generic file", if is_hevc { "H.264" } else { "H.265" }));
        }
        return Ok(None);
    };
    let mut out = Vec::new();
    for b in parse_boxes(&d) {
        match &b.typ {
            b"ftyp" => out.extend(make_box(&b.typ, b.payload)),
            b"moov" => out.extend(make_box(&b.typ, &patch(b.payload, &v))),
            _ => {}
        }
    }
    let path = tagged_out(bad_path, "generic", "mov");
    check_output(&path, &[Path::new(good_path), Path::new(bad_path)])?;
    std::fs::write(&path, out).map_err(|e| format!("cannot write generic file: {e}"))?;
    qdlog::row("Generic", &format!("{}x{} {}", v.w, v.h, path.display()));
    if v.fps.is_none() {
        qdlog::note("no frame rate in headers: keeping the generic file timing");
    }
    Ok(Some(path.to_string_lossy().into_owned()))
}
