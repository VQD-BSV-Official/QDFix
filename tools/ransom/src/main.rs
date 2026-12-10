//! ransom-repair <bad.mp4> [out]
//!
//! Repairs MP4 files whose head (ftyp / mdat header / first samples) is missing
//! or overwritten, but whose `moov` atom is still intact.
//!
//! What it does:
//!   1. Finds the moov atom anywhere in the file (scans from the end).
//!   2. Parses every track's sample tables (stsz/stco/co64/stsc/stts/ctts/stss).
//!   3. Checks the first video sync frame (H.264/HEVC NAL chain). If the leading
//!      GOP is destroyed, it is dropped (video, audio and meta tracks together).
//!   4. Writes a fresh file: ftyp + mdat header + media data + rebuilt moov,
//!      and keeps any valid boxes that follow moov (e.g. Sony "meta").
//!      Junk after the last valid box (e.g. a ransom note) is discarded.
//!
//! Default output: <input without extension>_R.mp4 (same folder as the input).

use qdcore::io::{be32, be64, check_output, copy_range, default_out, put32, read_vec};
use qdcore::mp4;
use qdlog::{size, SEP};
use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

type R<T> = Result<T, Box<dyn Error>>;

const CONTAINERS: [&[u8; 4]; 7] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf"];

// ---------------------------------------------------------------- byte helpers

fn find_sub(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn new(b: &'a [u8]) -> Self {
        Rd { b, p: 0 }
    }
    fn left(&self) -> usize {
        self.b.len() - self.p
    }
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if n > self.left() {
            return Err("truncated table".into());
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> R<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> R<u64> {
        let s = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(u64::from_be_bytes(a))
    }
}

fn check_count(r: &Rd, n: usize, each: usize) -> R<()> {
    match n.checked_mul(each) {
        Some(x) if x <= r.left() => Ok(()),
        _ => Err("table entry count exceeds table size".into()),
    }
}

// ------------------------------------------------------------------ box tree

#[derive(Clone)]
struct Node {
    typ: [u8; 4],
    cont: bool,
    kids: Vec<Node>,
    data: Vec<u8>,
}

fn parse_boxes(b: &[u8]) -> R<Vec<Node>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= b.len() {
        let rem = (b.len() - p) as u64;
        let h = mp4::header(&b[p..], rem).filter(|h| h.size <= rem).ok_or("bad box size")?;
        let (typ, end) = (h.typ, p + h.size as usize);
        let body = &b[p + h.hdr as usize..end];
        if CONTAINERS.iter().any(|c| **c == typ) {
            out.push(Node { typ, cont: true, kids: parse_boxes(body)?, data: Vec::new() });
        } else {
            out.push(Node { typ, cont: false, kids: Vec::new(), data: body.to_vec() });
        }
        p = end;
    }
    Ok(out)
}

fn write_node(n: &Node, out: &mut Vec<u8>) {
    mp4::write_box(out, &n.typ, |out| {
        if n.cont {
            for k in &n.kids {
                write_node(k, out);
            }
        } else {
            out.extend_from_slice(&n.data);
        }
    });
}

fn find<'a>(n: &'a Node, path: &[[u8; 4]]) -> Option<&'a Node> {
    let mut cur = n;
    for p in path {
        cur = cur.kids.iter().find(|k| k.typ == *p)?;
    }
    Some(cur)
}

fn find_mut<'a>(n: &'a mut Node, path: &[[u8; 4]]) -> Option<&'a mut Node> {
    let mut cur = n;
    for p in path {
        cur = cur.kids.iter_mut().find(|k| k.typ == *p)?;
    }
    Some(cur)
}

fn leaf<'a>(stbl: &'a Node, t: &[u8; 4]) -> Option<&'a Node> {
    stbl.kids.iter().find(|k| &k.typ == t)
}

// -------------------------------------------------------------------- tracks

#[derive(Clone)]
struct Chunk {
    off: u64,
    cnt: u32,
    desc: u32,
}

#[derive(Clone)]
struct Track {
    handler: [u8; 4],
    ts: u32,
    nal_len: usize, // 0 = not AVC/HEVC
    hevc: bool,
    fixed: u32, // stsz sample_size (0 = per-sample table)
    count: usize,
    sizes: Vec<u32>,
    chunks: Vec<Chunk>,
    stts: Vec<(u32, u32)>,
    ctts: Option<Vec<(u32, u32)>>,
    stss: Option<Vec<u32>>,
}

impl Track {
    fn size_of(&self, i: usize) -> u64 {
        if self.fixed != 0 {
            self.fixed as u64
        } else {
            self.sizes[i] as u64
        }
    }
    fn sum_sizes(&self, from: usize, n: usize) -> u64 {
        if self.fixed != 0 {
            self.fixed as u64 * n as u64
        } else {
            self.sizes[from..from + n].iter().map(|&s| s as u64).sum()
        }
    }
}

fn parse_rle(d: &[u8]) -> R<Vec<(u32, u32)>> {
    let mut r = Rd::new(d);
    r.u32()?;
    let n = r.u32()? as usize;
    check_count(&r, n, 8)?;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let a = r.u32()?;
        let b = r.u32()?;
        v.push((a, b));
    }
    Ok(v)
}

fn parse_track(trak: &Node) -> R<Track> {
    let mdhd = find(trak, &[*b"mdia", *b"mdhd"]).ok_or("track without mdhd")?;
    let md = &mdhd.data;
    if md.is_empty() {
        return Err("bad mdhd".into());
    }
    let need = if md[0] == 1 { 32 } else { 20 };
    if md.len() < need {
        return Err("bad mdhd".into());
    }
    let ts = mp4::timescale(md).ok_or("bad mdhd")?;
    if ts == 0 {
        return Err("track timescale is 0".into());
    }

    let hdlr = find(trak, &[*b"mdia", *b"hdlr"]).ok_or("track without hdlr")?;
    if hdlr.data.len() < 12 {
        return Err("bad hdlr".into());
    }
    let handler = [hdlr.data[8], hdlr.data[9], hdlr.data[10], hdlr.data[11]];

    let stbl = find(trak, &[*b"mdia", *b"minf", *b"stbl"]).ok_or("track without stbl")?;

    // codec / NAL length size
    let mut nal_len = 0usize;
    let mut hevc = false;
    if let Some(sd) = leaf(stbl, b"stsd") {
        if let Some(i) = find_sub(&sd.data, b"avcC") {
            if i + 8 < sd.data.len() {
                nal_len = (sd.data[i + 8] & 3) as usize + 1;
            }
        } else if let Some(i) = find_sub(&sd.data, b"hvcC") {
            if i + 25 < sd.data.len() {
                nal_len = (sd.data[i + 25] & 3) as usize + 1;
                hevc = true;
            }
        }
    }

    // stsz
    let z = leaf(stbl, b"stsz").ok_or("track without stsz")?;
    let mut r = Rd::new(&z.data);
    r.u32()?;
    let fixed = r.u32()?;
    let count = r.u32()? as usize;
    let mut sizes = Vec::new();
    if fixed == 0 {
        check_count(&r, count, 4)?;
        sizes.reserve(count);
        for _ in 0..count {
            sizes.push(r.u32()?);
        }
    }

    // stco / co64
    let (co, is64) = if let Some(c) = leaf(stbl, b"stco") {
        (c, false)
    } else if let Some(c) = leaf(stbl, b"co64") {
        (c, true)
    } else {
        return Err("track without stco/co64".into());
    };
    let mut r = Rd::new(&co.data);
    r.u32()?;
    let n = r.u32()? as usize;
    check_count(&r, n, if is64 { 8 } else { 4 })?;
    let mut offs: Vec<u64> = Vec::with_capacity(n);
    for _ in 0..n {
        offs.push(if is64 { r.u64()? } else { r.u32()? as u64 });
    }

    // stsc -> per-chunk list
    let sc = leaf(stbl, b"stsc").ok_or("track without stsc")?;
    let mut r = Rd::new(&sc.data);
    r.u32()?;
    let m = r.u32()? as usize;
    check_count(&r, m, 12)?;
    let mut ent: Vec<(u32, u32, u32)> = Vec::with_capacity(m);
    for _ in 0..m {
        let a = r.u32()?;
        let b = r.u32()?;
        let c = r.u32()?;
        ent.push((a, b, c));
    }
    let mut chunks = Vec::new();
    for i in 0..m {
        let (fc, spc, di) = ent[i];
        let nf = if i + 1 < m { ent[i + 1].0 } else { offs.len() as u32 + 1 };
        if fc < 1 || nf < fc || nf as usize > offs.len() + 1 {
            return Err("bad stsc".into());
        }
        for c in fc..nf {
            chunks.push(Chunk { off: offs[(c - 1) as usize], cnt: spc, desc: di });
        }
    }
    let total: u64 = chunks.iter().map(|c| c.cnt as u64).sum();
    if total != count as u64 {
        return Err("inconsistent sample tables (stsc vs stsz)".into());
    }

    let stts = parse_rle(&leaf(stbl, b"stts").ok_or("track without stts")?.data)?;
    let ctts = match leaf(stbl, b"ctts") {
        Some(c) => Some(parse_rle(&c.data)?),
        None => None,
    };
    let stss = match leaf(stbl, b"stss") {
        Some(s) => {
            let mut r = Rd::new(&s.data);
            r.u32()?;
            let n = r.u32()? as usize;
            check_count(&r, n, 4)?;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                v.push(r.u32()?);
            }
            Some(v)
        }
        None => None,
    };

    Ok(Track { handler, ts, nal_len, hevc, fixed, count, sizes, chunks, stts, ctts, stss })
}

fn sample_loc(t: &Track, idx: usize) -> Option<(u64, u64)> {
    let mut s = 0usize;
    for c in &t.chunks {
        let cnt = c.cnt as usize;
        if idx < s + cnt {
            return Some((c.off + t.sum_sizes(s, idx - s), t.size_of(idx)));
        }
        s += cnt;
    }
    None
}

fn nal_chain_ok(b: &[u8], nal_len: usize, hevc: bool) -> bool {
    if b.is_empty() {
        return false;
    }
    let mut p = 0usize;
    while p < b.len() {
        if p + nal_len > b.len() {
            return false;
        }
        let mut l = 0usize;
        for i in 0..nal_len {
            l = (l << 8) | b[p + i] as usize;
        }
        p += nal_len;
        if l == 0 || p + l > b.len() {
            return false;
        }
        let h = b[p];
        if h & 0x80 != 0 {
            return false;
        }
        if hevc {
            if ((h >> 1) & 0x3f) > 47 {
                return false;
            }
        } else {
            let t = h & 0x1f;
            if t == 0 || t > 23 {
                return false;
            }
        }
        p += l;
    }
    true
}

/// Index of the first sync sample whose data is a valid NAL chain.
fn first_good_sync(f: &mut File, t: &Track, limit: u64) -> R<Option<usize>> {
    let mut tried = 0;
    for idx in 0..t.count {
        if let Some(s) = &t.stss {
            if s.binary_search(&((idx + 1) as u32)).is_err() {
                continue;
            }
        }
        tried += 1;
        if tried > 200 {
            break;
        }
        if let Some((o, sz)) = sample_loc(t, idx) {
            if sz > 0 && o + sz <= limit {
                let buf = read_vec(f, o, sz as usize)?;
                if nal_chain_ok(&buf, t.nal_len, t.hevc) {
                    return Ok(Some(idx));
                }
            }
        }
    }
    Ok(None)
}

fn dur_first(t: &Track, mut n: usize) -> u64 {
    let mut s = 0u64;
    for &(c, d) in &t.stts {
        let k = (c as usize).min(n);
        s += k as u64 * d as u64;
        n -= k;
        if n == 0 {
            break;
        }
    }
    s
}

/// Number of samples whose decode start time is < lim.
fn count_before(t: &Track, lim: u64) -> usize {
    let mut cum = 0u64;
    let mut n = 0usize;
    for &(c, d) in &t.stts {
        if cum >= lim {
            break;
        }
        if d == 0 {
            n += c as usize;
            continue;
        }
        let k = ((lim - cum + d as u64 - 1) / d as u64).min(c as u64);
        n += k as usize;
        if k < c as u64 {
            break;
        }
        cum += c as u64 * d as u64;
    }
    n
}

fn trim_rle(v: &[(u32, u32)], n: usize) -> Vec<(u32, u32)> {
    let mut skip = n as u64;
    let mut out = Vec::new();
    for &(c, d) in v {
        if skip >= c as u64 {
            skip -= c as u64;
            continue;
        }
        out.push(((c as u64 - skip) as u32, d));
        skip = 0;
    }
    out
}

/// Returns a copy of the track without its first `n` samples.
fn trim_track(t: &Track, n: usize) -> Track {
    let mut u = t.clone();
    if n == 0 {
        return u;
    }
    let mut skip = n;
    let mut idx = 0usize;
    let mut ch = Vec::new();
    for c in &t.chunks {
        let cnt = c.cnt as usize;
        if skip >= cnt {
            skip -= cnt;
            idx += cnt;
            continue;
        }
        let mut c2 = c.clone();
        if skip > 0 {
            c2.off += t.sum_sizes(idx, skip);
            c2.cnt = (cnt - skip) as u32;
            skip = 0;
        }
        idx += cnt;
        ch.push(c2);
    }
    u.chunks = ch;
    if t.fixed != 0 {
        u.count = t.count - n;
    } else {
        u.sizes = t.sizes[n..].to_vec();
        u.count = u.sizes.len();
    }
    u.stts = trim_rle(&t.stts, n);
    if let Some(c) = &t.ctts {
        u.ctts = Some(trim_rle(c, n));
    }
    if let Some(s) = &t.stss {
        u.stss = Some(s.iter().filter(|&&x| x as usize > n).map(|&x| x - n as u32).collect());
    }
    u
}

/// (lowest chunk offset, end of last chunk) of the media data the track uses.
fn track_range(t: &Track) -> Option<(u64, u64)> {
    if t.chunks.is_empty() {
        return None;
    }
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut idx = 0usize;
    for c in &t.chunks {
        let cnt = c.cnt as usize;
        let ln = t.sum_sizes(idx, cnt);
        idx += cnt;
        lo = lo.min(c.off);
        hi = hi.max(c.off + ln);
    }
    Some((lo, hi))
}

// -------------------------------------------------------- moov rewriting

/// Writes the trimmed tables of `nt` into the trak node. Returns the new tkhd duration.
fn apply_track(
    trak: &mut Node,
    nt: &Track,
    ot: &Track,
    n: usize,
    base: u64,
    pstart: u64,
    mvts: u32,
) -> R<u64> {
    {
        let stbl = find_mut(trak, &[*b"mdia", *b"minf", *b"stbl"]).ok_or("no stbl")?;
        for k in stbl.kids.iter_mut() {
            let typ = k.typ;
            if typ == *b"stsz" {
                k.data = mp4::stsz(nt.fixed, nt.count as u32, &nt.sizes);
            } else if typ == *b"stsc" {
                k.data = mp4::stsc(nt.chunks.iter().map(|c| (c.cnt, c.desc)));
            } else if typ == *b"stco" || typ == *b"co64" {
                let offs: Vec<u64> = nt.chunks.iter().map(|c| c.off - base + pstart).collect();
                let big = offs.iter().any(|&o| o > u32::MAX as u64);
                (k.typ, k.data) = mp4::chunk_offsets(&offs, big);
            } else if typ == *b"stts" {
                k.data = mp4::stts(&nt.stts);
            } else if typ == *b"ctts" {
                if let Some(c) = &nt.ctts {
                    k.data = mp4::ctts(&k.data, c); // keep version/flags
                }
            } else if typ == *b"stss" {
                if let Some(s) = &nt.stss {
                    k.data = mp4::stss(s);
                }
            }
        }
    }

    let dropped = dur_first(ot, n); // in track timescale
    let dm = ((dropped as u128 * mvts as u128) / ot.ts as u128) as u64; // in movie timescale

    // mdhd duration
    {
        let md = find_mut(trak, &[*b"mdia", *b"mdhd"]).ok_or("no mdhd")?;
        let o = mp4::duration(b"mdhd", &md.data).ok_or("bad mdhd")?;
        mp4::set_duration(b"mdhd", &mut md.data, o.saturating_sub(dropped));
    }

    // tkhd duration
    let new_dur;
    {
        let tk = find_mut(trak, &[*b"tkhd"]).ok_or("no tkhd")?;
        new_dur = mp4::duration(b"tkhd", &tk.data).ok_or("bad tkhd")?.saturating_sub(dm);
        mp4::set_duration(b"tkhd", &mut tk.data, new_dur);
    }

    // edit list (only the simple single-entry case)
    if n > 0 {
        if let Some(el) = find_mut(trak, &[*b"edts", *b"elst"]) {
            let v1 = !el.data.is_empty() && el.data[0] == 1;
            let need = if v1 { 8 + 20 } else { 8 + 12 };
            if el.data.len() >= need && be32(&el.data[4..]) == 1 {
                let delta: i64 = match (&ot.ctts, &nt.ctts) {
                    (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
                        b[0].1 as i32 as i64 - a[0].1 as i32 as i64
                    }
                    _ => 0,
                };
                if v1 {
                    let seg = be64(&el.data[8..]);
                    let mt = be64(&el.data[16..]) as i64;
                    let nseg = seg.saturating_sub(dm);
                    let nmt = if mt >= 0 { (mt + delta).max(0) } else { mt };
                    el.data[8..16].copy_from_slice(&nseg.to_be_bytes());
                    el.data[16..24].copy_from_slice(&(nmt as u64).to_be_bytes());
                } else {
                    let seg = be32(&el.data[8..]) as u64;
                    let mt = be32(&el.data[12..]) as i32 as i64;
                    let nseg = seg.saturating_sub(dm);
                    let nmt = if mt >= 0 { (mt + delta).max(0) } else { mt };
                    el.data[8..12].copy_from_slice(&(nseg as u32).to_be_bytes());
                    el.data[12..16].copy_from_slice(&(nmt as i32).to_be_bytes());
                }
            }
        }
    }
    Ok(new_dur)
}

// ------------------------------------------------------------ file scanning

fn try_moov(f: &mut File, bs: u64, len: u64) -> R<Option<(u64, u64, Node)>> {
    if bs + 8 > len {
        return Ok(None);
    }
    let h = read_vec(f, bs, (len - bs).min(16) as usize)?;
    let Some(size) = mp4::header(&h, len - bs).map(|h| h.size) else {
        return Ok(None);
    };
    if size < 16 || size > len - bs || size > (512u64 << 20) {
        return Ok(None);
    }
    let bytes = read_vec(f, bs, size as usize)?;
    let mut v = match parse_boxes(&bytes) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    if v.len() != 1 || v[0].typ != *b"moov" {
        return Ok(None);
    }
    let moov = v.remove(0);
    if find(&moov, &[*b"mvhd"]).is_none() || !moov.kids.iter().any(|k| k.typ == *b"trak") {
        return Ok(None);
    }
    Ok(Some((bs, size, moov)))
}

/// Scans the file backwards for a parsable moov atom.
fn find_moov(f: &mut File, len: u64) -> R<(u64, u64, Node)> {
    let win: u64 = 8 << 20;
    let mut end = len;
    loop {
        let start = end.saturating_sub(win);
        let buf = read_vec(f, start, (end - start) as usize)?;
        let mut hi = buf.len();
        while hi >= 4 {
            let pos = match buf[..hi].windows(4).rposition(|w| w == b"moov") {
                Some(p) => p,
                None => break,
            };
            hi = pos + 3;
            let q = start + pos as u64;
            if q < 4 {
                continue;
            }
            if let Some(r) = try_moov(f, q - 4, len)? {
                return Ok(r);
            }
        }
        if start == 0 {
            break;
        }
        end = start + 8;
    }
    Err("no valid moov atom found in the file".into())
}

/// Valid top-level boxes directly after moov (e.g. Sony "meta"); stops at the first junk.
fn valid_tail(f: &mut File, from: u64, len: u64) -> R<Vec<u8>> {
    let n = len.saturating_sub(from).min(16 << 20) as usize;
    let buf = read_vec(f, from, n)?;
    let mut p = 0usize;
    while p + 8 <= buf.len() {
        let sz = be32(&buf[p..]) as usize;
        let ty = &buf[p + 4..p + 8];
        if sz < 8 || p + sz > buf.len() || !ty.iter().all(|&c| (32..=126).contains(&c)) {
            break;
        }
        p += sz;
    }
    Ok(buf[..p].to_vec())
}

fn make_ftyp(head: &[u8]) -> Vec<u8> {
    if head.len() >= 16 && &head[4..8] == b"ftyp" {
        let sz = be32(&head) as usize;
        if sz >= 16 && sz <= 256 && sz <= head.len() {
            return head[..sz].to_vec();
        }
    }
    let mut v = Vec::new();
    put32(&mut v, 24);
    v.extend_from_slice(b"ftyp");
    v.extend_from_slice(b"mp42");
    put32(&mut v, 0);
    v.extend_from_slice(b"mp42");
    v.extend_from_slice(b"isom");
    v
}

// ---------------------------------------------------------------------- main

fn run(input: &Path, output: &Path) -> R<()> {
    let mut f = File::open(input)?;
    let len = f.metadata()?.len();
    qdlog::head(None, &input.display().to_string(), len);
    qdlog::step(1, 2, "SCAN");

    let (moov_off, moov_len, mut moov) = find_moov(&mut f, len)?;
    if moov.kids.iter().any(|k| k.typ == *b"mvex") {
        return Err("fragmented MP4 (mvex) is not supported".into());
    }

    let mvts = {
        let mvhd = find(&moov, &[*b"mvhd"]).ok_or("no mvhd")?;
        if mvhd.data.is_empty() {
            return Err("bad mvhd".into());
        }
        let need = if mvhd.data[0] == 1 { 32 } else { 20 };
        if mvhd.data.len() < need {
            return Err("bad mvhd".into());
        }
        mp4::timescale(&mvhd.data).ok_or("bad mvhd")?
    };
    if mvts == 0 {
        return Err("movie timescale is 0".into());
    }

    let mut tracks = Vec::new();
    for k in moov.kids.iter().filter(|k| k.typ == *b"trak") {
        tracks.push(parse_track(k)?);
    }
    qdlog::row("Found", &format!("moov @ 0x{:X} ({}){}{} tracks", moov_off, size(moov_len), SEP, tracks.len()));

    let head = read_vec(&mut f, 0, len.min(256) as usize)?;

    // --- find out how many leading samples are destroyed
    let mut drops = vec![0usize; tracks.len()];
    let vi = tracks.iter().position(|t| &t.handler == b"vide" && t.nal_len > 0);
    match vi {
        None => qdlog::note("no AVC/HEVC track, frame validation skipped"),
        Some(vi) => match first_good_sync(&mut f, &tracks[vi], moov_off)? {
            None => qdlog::warn("no decodable sync frame found, keeping everything"),
            Some(0) => qdlog::note("first frame is intact, nothing to trim"),
            Some(g) => {
                let dur = dur_first(&tracks[vi], g);
                let vts = tracks[vi].ts as u128;
                for i in 0..tracks.len() {
                    if i == vi {
                        drops[i] = g;
                    } else {
                        let lim = (dur as u128 * tracks[i].ts as u128 / vts) as u64;
                        drops[i] = count_before(&tracks[i], lim).min(tracks[i].count);
                    }
                }
                qdlog::row(
                    "Skipped",
                    &format!(
                        "first {} frames ({:.2} s) undecodable, audio/meta trimmed to match",
                        g,
                        dur as f64 / tracks[vi].ts as f64
                    ),
                );
            }
        },
    }

    let nt: Vec<Track> = tracks.iter().zip(drops.iter()).map(|(t, &n)| trim_track(t, n)).collect();
    if let Some(vi) = vi {
        if nt[vi].count == 0 {
            return Err("no video samples left after trimming".into());
        }
    }

    // --- media data extent
    let mut base = u64::MAX;
    let mut end = 0u64;
    for t in &nt {
        if let Some((lo, hi)) = track_range(t) {
            base = base.min(lo);
            end = end.max(hi);
        }
    }
    if base == u64::MAX {
        return Err("no media data referenced by the tracks".into());
    }
    if end > moov_off {
        return Err("sample data extends past moov (unsupported layout or truncated file)".into());
    }
    let plen = end - base;

    qdlog::step(2, 2, "REBUILD");

    // --- new header layout
    let ftyp = make_ftyp(&head);
    let hl: u64 = if plen + 8 > u32::MAX as u64 { 16 } else { 8 };
    let pstart = ftyp.len() as u64 + hl;

    // --- rewrite moov
    let mut tk_durs: Vec<u64> = Vec::new();
    let mut ti = 0usize;
    for k in moov.kids.iter_mut() {
        if k.typ != *b"trak" {
            continue;
        }
        let d = apply_track(k, &nt[ti], &tracks[ti], drops[ti], base, pstart, mvts)?;
        tk_durs.push(d);
        ti += 1;
    }
    {
        let mv = find_mut(&mut moov, &[*b"mvhd"]).ok_or("no mvhd")?;
        let maxd = tk_durs.iter().cloned().max().unwrap_or(0);
        mp4::set_duration(b"mvhd", &mut mv.data, maxd);
    }
    let mut moov_bytes = Vec::new();
    write_node(&moov, &mut moov_bytes);

    let tail = valid_tail(&mut f, moov_off + moov_len, len)?;
    let junk = len.saturating_sub(moov_off + moov_len) - tail.len() as u64;
    if junk > 0 {
        qdlog::row("Skipped", &format!("{} (junk after the last valid box)", size(junk)));
    }

    qdlog::row("Build", &format!("ftyp + {}-byte mdat header + moov at end", hl));

    // --- write output
    check_output(output, &[input])?;
    let res = write_output(&mut f, output, &ftyp, hl, base, plen, &moov_bytes, &tail);
    if let Err(e) = res {
        let _ = fs::remove_file(output);
        return Err(e);
    }
    qdlog::saved(&output.display().to_string(), 0.0);
    Ok(())
}

fn write_output(
    f: &mut File,
    output: &Path,
    ftyp: &[u8],
    hl: u64,
    base: u64,
    plen: u64,
    moov_bytes: &[u8],
    tail: &[u8],
) -> R<()> {
    let mut w = BufWriter::with_capacity(1 << 20, File::create(output)?);
    w.write_all(ftyp)?;
    w.write_all(&mp4::mdat_header(plen, hl == 16))?;
    copy_range(f, &mut w, base, plen)?;
    w.write_all(moov_bytes)?;
    w.write_all(tail)?;
    w.flush()?;
    Ok(())
}

fn usage() {
    eprintln!("ransom-repair <bad.mp4> [out]");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || args.len() > 2 {
        usage();
        std::process::exit(2);
    }
    if args[0] == "-h" || args[0] == "--help" {
        usage();
        return;
    }
    let input = PathBuf::from(&args[0]);
    let default = default_out(&input, "mp4");
    let output = if args.len() == 2 {
        let o = PathBuf::from(&args[1]);
        if o.is_dir() { o.join(default.file_name().unwrap_or_default()) } else { o }
    } else {
        default
    };
    qdlog::run(|| run(&input, &output).map_err(|e| e.to_string()));
}
