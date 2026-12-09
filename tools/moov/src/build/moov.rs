//! Dựng lại stbl/trak/moov từ file tham chiếu và dữ liệu quét được.

use crate::mp4::boxes::{find, parse_boxes};
use crate::mp4::reference::{RefInfo, RefTrack};
use crate::util::{be32, be64, mk, p32, p64};

pub struct NewTrack {
    pub n: u64,
    pub sizes: Vec<u32>,
    pub const_size: u32,
    pub chunks: Vec<(u64, u32)>,
    pub sync: Vec<u32>,
    pub durs: Vec<(u32, u32)>,
    pub media_dur: u64,
}

/// Chia đều thời lượng theo tỉ lệ trung bình của file tham chiếu, gom nhóm (RLE).
pub fn durs_rle(n: u64, rt: &RefTrack) -> (Vec<(u32, u32)>, u64) {
    let r = rt.dur as f64 / rt.count as f64;
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut prev = 0u64;
    for i in 1..=n {
        let cur = (i as f64 * r).round() as u64;
        let d = (cur - prev) as u32;
        prev = cur;
        if let Some(l) = out.last_mut() {
            if l.1 == d {
                l.0 += 1;
                continue;
            }
        }
        out.push((1, d));
    }
    (out, prev)
}

pub fn patch_dur(p: &[u8], o0: usize, o1: usize, val: u64) -> Vec<u8> {
    let mut v = p.to_vec();
    if v.is_empty() {
        return v;
    }
    if v[0] == 0 {
        if v.len() >= o0 + 4 {
            let x = val.min(u32::MAX as u64) as u32;
            v[o0..o0 + 4].copy_from_slice(&x.to_be_bytes());
        }
    } else if v.len() >= o1 + 8 {
        v[o1..o1 + 8].copy_from_slice(&val.to_be_bytes());
    }
    v
}

pub fn build_stbl(nt: &NewTrack, rt: &RefTrack, shift: i64, use64: bool) -> Vec<u8> {
    let mut o: Vec<u8> = Vec::new();
    o.extend(mk(b"stsd", &rt.stsd));

    let mut p = Vec::new();
    p32(&mut p, 0);
    p32(&mut p, nt.durs.len() as u32);
    for d in &nt.durs {
        p32(&mut p, d.0);
        p32(&mut p, d.1);
    }
    o.extend(mk(b"stts", &p));

    if &rt.kind == b"vide" {
        let mut p = Vec::new();
        p32(&mut p, 0);
        p32(&mut p, nt.sync.len() as u32);
        for s in &nt.sync {
            p32(&mut p, *s);
        }
        o.extend(mk(b"stss", &p));
    }

    let mut ents: Vec<(u32, u32)> = Vec::new();
    for (i, c) in nt.chunks.iter().enumerate() {
        if ents.last().map_or(true, |e| e.1 != c.1) {
            ents.push((i as u32 + 1, c.1));
        }
    }
    let mut p = Vec::new();
    p32(&mut p, 0);
    p32(&mut p, ents.len() as u32);
    for e in &ents {
        p32(&mut p, e.0);
        p32(&mut p, e.1);
        p32(&mut p, 1);
    }
    o.extend(mk(b"stsc", &p));

    let mut p = Vec::new();
    p32(&mut p, 0);
    p32(&mut p, nt.const_size);
    p32(&mut p, nt.n as u32);
    if nt.const_size == 0 {
        for s in &nt.sizes {
            p32(&mut p, *s);
        }
    }
    o.extend(mk(b"stsz", &p));

    let mut p = Vec::new();
    p32(&mut p, 0);
    p32(&mut p, nt.chunks.len() as u32);
    for c in &nt.chunks {
        let off = (c.0 as i64 + shift) as u64;
        if use64 {
            p64(&mut p, off);
        } else {
            p32(&mut p, off as u32);
        }
    }
    o.extend(mk(if use64 { b"co64" } else { b"stco" }, &p));
    o
}

pub fn patch_edts(edts: &[u8], mdur: u64) -> (Vec<u8>, u64) {
    let mut out: Vec<u8> = Vec::new();
    let mut lead = 0u64;
    for b in parse_boxes(edts) {
        let p = b.payload;
        if &b.typ == b"elst" && p.len() >= 8 {
            let ver = p[0];
            let cnt = be32(&p[4..]) as usize;
            let esz = if ver == 0 { 12 } else { 20 };
            if p.len() < 8 + cnt * esz {
                out.extend(mk(&b.typ, p));
                continue;
            }
            let mut ents: Vec<(u64, i64, u32)> = Vec::new();
            for i in 0..cnt {
                let q = 8 + i * esz;
                if ver == 0 {
                    ents.push((be32(&p[q..]) as u64, be32(&p[q + 4..]) as i32 as i64, be32(&p[q + 8..])));
                } else {
                    ents.push((be64(&p[q..]), be64(&p[q + 8..]) as i64, be32(&p[q + 16..])));
                }
            }
            let nonempty = ents.iter().filter(|e| e.1 != -1).count();
            for e in ents.iter_mut() {
                if e.1 == -1 {
                    lead += e.0;
                } else if nonempty == 1 {
                    e.0 = mdur;
                }
            }
            let mut body = Vec::new();
            body.extend_from_slice(&p[..4]);
            p32(&mut body, cnt as u32);
            for e in &ents {
                if ver == 0 {
                    p32(&mut body, e.0 as u32);
                    p32(&mut body, e.1 as i32 as u32);
                    p32(&mut body, e.2);
                } else {
                    p64(&mut body, e.0);
                    p64(&mut body, e.1 as u64);
                    p32(&mut body, e.2);
                }
            }
            out.extend(mk(&b.typ, &body));
        } else {
            out.extend(mk(&b.typ, p));
        }
    }
    (mk(b"edts", &out), lead)
}

pub fn build_mdia(payload: &[u8], stbl_new: &[u8], media_dur: u64) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for b in parse_boxes(payload) {
        if &b.typ == b"mdhd" {
            out.extend(mk(&b.typ, &patch_dur(b.payload, 16, 24, media_dur)));
        } else if &b.typ == b"minf" {
            let mut m: Vec<u8> = Vec::new();
            for c in parse_boxes(b.payload) {
                if &c.typ == b"stbl" {
                    m.extend(mk(&c.typ, stbl_new));
                } else {
                    m.extend(mk(&c.typ, c.payload));
                }
            }
            out.extend(mk(&b.typ, &m));
        } else {
            out.extend(mk(&b.typ, b.payload));
        }
    }
    mk(b"mdia", &out)
}

pub fn build_trak(payload: &[u8], nt: &NewTrack, rt: &RefTrack, movie_ts: u32, shift: i64, use64: bool) -> (Vec<u8>, u64) {
    let tb = parse_boxes(payload);
    let mts = rt.media_ts.max(1) as u128;
    let mdur = ((nt.media_dur as u128 * movie_ts as u128 + mts / 2) / mts) as u64;
    let stbl_new = build_stbl(nt, rt, shift, use64);

    let mut has_edts = false;
    let mut edts_bytes: Vec<u8> = Vec::new();
    let mut lead = 0u64;
    if let Some(e) = find(&tb, b"edts") {
        has_edts = true;
        let (b, l) = patch_edts(e, mdur);
        edts_bytes = b;
        lead = l;
    }
    let tdur = if has_edts { lead + mdur } else { mdur };

    let mut res: Vec<u8> = Vec::new();
    for b in &tb {
        if &b.typ == b"tkhd" {
            res.extend(mk(&b.typ, &patch_dur(b.payload, 20, 28, tdur)));
        } else if &b.typ == b"edts" {
            res.extend(&edts_bytes);
        } else if &b.typ == b"mdia" {
            res.extend(build_mdia(b.payload, &stbl_new, nt.media_dur));
        } else {
            res.extend(mk(&b.typ, b.payload));
        }
    }
    (mk(b"trak", &res), tdur)
}

pub fn build_moov(ri: &RefInfo, vt: &NewTrack, ats: &[&NewTrack], shift: i64, use64: bool) -> Vec<u8> {
    let boxes = parse_boxes(&ri.moov);
    let mut traks: Vec<u8> = Vec::new();
    let mut maxdur = 0u64;
    let mut seen_v = false;
    let mut na = 0usize; // số track audio đã dựng
    let refs: Vec<&RefTrack> = ri.soun.iter().chain(ri.soun2.iter()).collect();
    for b in &boxes {
        if &b.typ != b"trak" {
            continue;
        }
        let tb = parse_boxes(b.payload);
        let mdia = match find(&tb, b"mdia") {
            Some(m) => parse_boxes(m),
            None => continue,
        };
        let kind = match find(&mdia, b"hdlr") {
            Some(h) if h.len() >= 12 => [h[8], h[9], h[10], h[11]],
            _ => continue,
        };
        let (nt, rt): (&NewTrack, &RefTrack) = if &kind == b"vide" && !seen_v {
            seen_v = true;
            (vt, &ri.vide)
        } else if &kind == b"soun" && na < ats.len() && na < refs.len() {
            let pair = (ats[na], refs[na]);
            na += 1;
            pair
        } else {
            continue; // bỏ các track khác (không có dữ liệu để dựng lại)
        };
        let (bytes, tdur) = build_trak(b.payload, nt, rt, ri.movie_ts, shift, use64);
        maxdur = maxdur.max(tdur);
        traks.extend(bytes);
    }
    let mut body: Vec<u8> = Vec::new();
    for b in &boxes {
        if &b.typ == b"mvhd" {
            body.extend(mk(&b.typ, &patch_dur(b.payload, 16, 24, maxdur)));
        }
    }
    body.extend(traks);
    for b in &boxes {
        if &b.typ != b"mvhd" && &b.typ != b"trak" {
            body.extend(mk(&b.typ, b.payload));
        }
    }
    mk(b"moov", &body)
}
