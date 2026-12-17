//! Dựng lại stbl/trak/moov từ file tham chiếu và dữ liệu quét được.

use crate::mp4::boxes::{find, parse_boxes};
use crate::mp4::reference::{RefInfo, RefTrack};
use qdcore::io::{be32, be64, put32, put64};
use qdcore::mp4::{self, make_box};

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

fn patch_dur(typ: &[u8], p: &[u8], val: u64) -> Vec<u8> {
    let mut v = p.to_vec();
    if let Ok(t) = typ.try_into() {
        mp4::set_duration(t, &mut v, val);
    }
    v
}

pub fn build_stbl(nt: &NewTrack, rt: &RefTrack, shift: i64, use64: bool) -> Vec<u8> {
    let mut o = make_box(b"stsd", &rt.stsd);
    o.extend(make_box(b"stts", &mp4::stts(&nt.durs)));
    if &rt.kind == b"vide" {
        o.extend(make_box(b"stss", &mp4::stss(&nt.sync)));
    }
    o.extend(make_box(b"stsc", &mp4::stsc(nt.chunks.iter().map(|c| (c.1, 1)))));
    o.extend(make_box(b"stsz", &mp4::stsz(nt.const_size, nt.n as u32, &nt.sizes)));
    let offs: Vec<u64> = nt.chunks.iter().map(|c| (c.0 as i64 + shift) as u64).collect();
    let (typ, p) = mp4::chunk_offsets(&offs, use64);
    o.extend(make_box(&typ, &p));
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
                out.extend(make_box(&b.typ, p));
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
            put32(&mut body, cnt as u32);
            for e in &ents {
                if ver == 0 {
                    put32(&mut body, e.0 as u32);
                    put32(&mut body, e.1 as i32 as u32);
                    put32(&mut body, e.2);
                } else {
                    put64(&mut body, e.0);
                    put64(&mut body, e.1 as u64);
                    put32(&mut body, e.2);
                }
            }
            out.extend(make_box(&b.typ, &body));
        } else {
            out.extend(make_box(&b.typ, p));
        }
    }
    (make_box(b"edts", &out), lead)
}

pub fn build_mdia(payload: &[u8], stbl_new: &[u8], media_dur: u64) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    for b in parse_boxes(payload) {
        if &b.typ == b"mdhd" {
            out.extend(make_box(&b.typ, &patch_dur(&b.typ, b.payload, media_dur)));
        } else if &b.typ == b"minf" {
            let mut m: Vec<u8> = Vec::new();
            for c in parse_boxes(b.payload) {
                if &c.typ == b"stbl" {
                    m.extend(make_box(&c.typ, stbl_new));
                } else {
                    m.extend(make_box(&c.typ, c.payload));
                }
            }
            out.extend(make_box(&b.typ, &m));
        } else {
            out.extend(make_box(&b.typ, b.payload));
        }
    }
    make_box(b"mdia", &out)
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
            res.extend(make_box(&b.typ, &patch_dur(&b.typ, b.payload, tdur)));
        } else if &b.typ == b"edts" {
            res.extend(&edts_bytes);
        } else if &b.typ == b"mdia" {
            res.extend(build_mdia(b.payload, &stbl_new, nt.media_dur));
        } else {
            res.extend(make_box(&b.typ, b.payload));
        }
    }
    (make_box(b"trak", &res), tdur)
}

/// Vị trí track_ID trong tkhd (version 1 dùng mốc thời gian 64 bit).
fn id_at(tkhd: &[u8]) -> usize {
    if tkhd.first() == Some(&1) { 20 } else { 12 }
}

fn track_id(trak: &[crate::mp4::boxes::BoxRef<'_>]) -> u32 {
    find(trak, b"tkhd").and_then(|t| t.get(id_at(t)..id_at(t) + 4)).map_or(0, be32)
}

fn with_track_id(payload: &[u8], id: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for b in parse_boxes(payload) {
        let mut p = b.payload.to_vec();
        if &b.typ == b"tkhd" {
            let i = id_at(&p);
            if let Some(s) = p.get_mut(i..i + 4) {
                s.copy_from_slice(&id.to_be_bytes());
            }
        }
        out.extend(make_box(&b.typ, &p));
    }
    out
}

pub fn build_moov(ri: &RefInfo, vt: &NewTrack, ats: &[&NewTrack], shift: i64, use64: bool) -> Vec<u8> {
    let boxes = parse_boxes(&ri.moov);
    let mut traks: Vec<u8> = Vec::new();
    let mut maxdur = 0u64;
    let mut seen_v = false;
    let mut na = 0usize; // số track audio đã dựng
    let refs: Vec<&RefTrack> = ri.soun.iter().chain(ri.soun2.iter()).collect();
    let mut spare: Option<&[u8]> = None; // trak audio của tham chiếu, để nhân bản khi thiếu
    let mut max_id = 0u32;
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
            spare = Some(b.payload);
            pair
        } else {
            continue; // bỏ các track khác (không có dữ liệu để dựng lại)
        };
        let (bytes, tdur) = build_trak(b.payload, nt, rt, ri.movie_ts, shift, use64);
        max_id = max_id.max(track_id(&tb));
        maxdur = maxdur.max(tdur);
        traks.extend(bytes);
    }
    if let Some(payload) = spare {
        while na < ats.len() && na < refs.len() {
            max_id += 1;
            let copy = with_track_id(payload, max_id);
            let (bytes, tdur) = build_trak(&copy, ats[na], refs[na], ri.movie_ts, shift, use64);
            na += 1;
            maxdur = maxdur.max(tdur);
            traks.extend(bytes);
        }
    }
    let mut body: Vec<u8> = Vec::new();
    for b in &boxes {
        if &b.typ == b"mvhd" {
            let mut mvhd = patch_dur(&b.typ, b.payload, maxdur);
            // next_track_ID (4 byte cuối) phải lớn hơn mọi track_ID đang dùng
            if let Some(tail) = mvhd.len().checked_sub(4).map(|i| &mut mvhd[i..]) {
                let next = be32(tail).max(max_id + 1);
                tail.copy_from_slice(&next.to_be_bytes());
            }
            body.extend(make_box(&b.typ, &mvhd));
        }
    }
    body.extend(traks);
    for b in &boxes {
        if &b.typ != b"mvhd" && &b.typ != b"trak" {
            body.extend(make_box(&b.typ, b.payload));
        }
    }
    make_box(b"moov", &body)
}
