//! mxf-repair <good.mxf> <bad.mxf> [out]
//!
//! `good.mxf` is an intact file from the same source/settings. It supplies what the
//! bad file cannot: header partition + metadata (when destroyed or empty), edit rate,
//! and the edit-unit layout (element count / first element key).
//!
//! Repairs the *structure* of a damaged / unfinished MXF file (SMPTE 377M):
//!   0. grafts the header partition + metadata from the good file if the bad one lost it
//!   1. walks the KLV stream and re-synchronises after corrupted areas
//!   2. replaces unreadable areas with KLV Fill (so every offset stays valid)
//!   3. trims an unfinished tail (power loss / crash while recording)
//!   4. closes partitions, fixes pointers, sets zero durations
//!   5. rebuilds Footer Partition + Index Table + Random Index Pack
//!
//! It does NOT repair damaged essence payload (picture / sound bits).

use std::env;
use std::error::Error;
use std::fmt::Display;
use std::fs::File;
use std::io::{self, BufWriter, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn Error>>;

const KEY_FILL: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x01, 0x01, 0x01, 0x02, 0x03, 0x01, 0x02, 0x10, 0x01, 0x00, 0x00, 0x00,
];
const KEY_FOOTER: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x04, 0x04, 0x00,
];
const KEY_INDEX: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x53, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x10, 0x01, 0x00,
];
const KEY_RIP: [u8; 16] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01, 0x11, 0x01, 0x00,
];
/// Index entries per segment (11 bytes each; a local-set tag holds max 65535 bytes).
const INDEX_CHUNK: usize = 5000;

// ───────────────────────────── KLV parsing ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Header,
    Body,
    Footer,
    Primer,
    Index,
    Rip,
    Meta,
    Content,
    Fill,
    Other,
}

#[derive(Clone, Copy)]
struct Klv {
    off: u64,
    hdr: u64,
    len: u64,
    kind: Kind,
    key: [u8; 16],
}

impl Klv {
    fn val(&self) -> u64 {
        self.off + self.hdr
    }
    fn end(&self) -> u64 {
        self.off + self.hdr + self.len
    }
}

fn valid_key(k: &[u8; 16]) -> bool {
    k[..4] == [0x06, 0x0e, 0x2b, 0x34]
        && (1..=4).contains(&k[4])
        && matches!(k[5], 0x01 | 0x02 | 0x05 | 0x53)
        && k[6] == 0x01
        && (1..=0x10).contains(&k[7])
}

fn classify(k: &[u8; 16]) -> Kind {
    match &k[8..12] {
        [0x0d, 0x01, 0x02, 0x01] => match k[13] {
            0x02 => Kind::Header,
            0x03 => Kind::Body,
            0x04 => Kind::Footer,
            0x05 => Kind::Primer,
            0x10 => Kind::Index,
            0x11 => Kind::Rip,
            _ => Kind::Other,
        },
        [0x0d, 0x01, 0x01, 0x01] => Kind::Meta,
        [0x0d, 0x01, 0x03, 0x01] => Kind::Content,
        [0x03, 0x01, 0x02, 0x10] => Kind::Fill,
        _ => Kind::Other,
    }
}

/// Parse one KLV triplet at `pos`; `None` if it is not a plausible, complete KLV.
fn parse_klv(f: &mut File, pos: u64, flen: u64) -> Option<Klv> {
    if pos + 17 > flen {
        return None;
    }
    let avail = (flen - pos).min(25) as usize;
    let mut b = [0u8; 25];
    f.seek(SeekFrom::Start(pos)).ok()?;
    f.read_exact(&mut b[..avail]).ok()?;
    let key: [u8; 16] = b[..16].try_into().ok()?;
    if !valid_key(&key) {
        return None;
    }
    let (hdr, len) = if b[16] < 0x80 {
        (17u64, b[16] as u64)
    } else {
        let n = (b[16] & 0x7f) as usize;
        if n == 0 || n > 8 || avail < 17 + n {
            return None;
        }
        let mut x = [0u8; 8];
        x[8 - n..].copy_from_slice(&b[17..17 + n]);
        (17 + n as u64, u64::from_be_bytes(x))
    };
    if len > flen || pos + hdr + len > flen {
        return None;
    }
    Some(Klv { off: pos, hdr, len, kind: classify(&key), key })
}

/// A candidate is accepted only if it and its next two neighbours parse cleanly.
fn chain_ok(f: &mut File, pos: u64, flen: u64) -> bool {
    let mut p = pos;
    for i in 0..3 {
        if p == flen {
            return i > 0;
        }
        match parse_klv(f, p, flen) {
            Some(k) => p = k.end(),
            None => return false,
        }
    }
    true
}

/// Find the next trustworthy KLV start at or after `from`.
fn resync(f: &mut File, from: u64, flen: u64) -> Option<u64> {
    let mut buf = vec![0u8; 4 << 20];
    let mut pos = from;
    while pos + 17 <= flen {
        let n = (flen - pos).min(buf.len() as u64) as usize;
        f.seek(SeekFrom::Start(pos)).ok()?;
        f.read_exact(&mut buf[..n]).ok()?;
        for i in 0..n.saturating_sub(3) {
            if buf[i] == 0x06
                && buf[i + 1] == 0x0e
                && buf[i + 2] == 0x2b
                && buf[i + 3] == 0x34
                && chain_ok(f, pos + i as u64, flen)
            {
                return Some(pos + i as u64);
            }
        }
        if pos + n as u64 >= flen {
            break;
        }
        pos += (n - 3) as u64;
    }
    None
}

struct Scan {
    klvs: Vec<Klv>,
    gaps: Vec<(u64, u64)>,
    run_in: u64,
    tail: u64,
}

fn scan(f: &mut File, flen: u64) -> Scan {
    let mut bar = Bar::new(flen);
    let (mut klvs, mut gaps) = (Vec::new(), Vec::new());
    let (mut pos, mut run_in, mut tail) = (0u64, 0u64, 0u64);
    while pos < flen {
        if let Some(k) = parse_klv(f, pos, flen) {
            pos = k.end();
            klvs.push(k);
            bar.tick(pos);
            continue;
        }
        match resync(f, pos + 1, flen) {
            Some(next) => {
                if klvs.is_empty() {
                    run_in = next;
                } else {
                    gaps.push((pos, next));
                }
                pos = next;
            }
            None => {
                tail = flen - pos;
                break;
            }
        }
    }
    bar.finish();
    Scan { klvs, gaps, run_in, tail }
}

// ───────────────────────────── Partition packs ─────────────────────────────

#[derive(Clone)]
struct Part {
    klv: Klv,
    status: u8,
    this: u64,
    footer: u64,
    hbc: u64,
    ibc: u64,
    isid: u32,
    boff: u64,
    bsid: u32,
    val: Vec<u8>,
}

fn be64(v: &[u8], o: usize) -> u64 {
    u64::from_be_bytes(v[o..o + 8].try_into().unwrap())
}
fn be32(v: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(v[o..o + 4].try_into().unwrap())
}
fn put64(v: &mut [u8], o: usize, x: u64) {
    v[o..o + 8].copy_from_slice(&x.to_be_bytes());
}
fn put32(v: &mut [u8], o: usize, x: u32) {
    v[o..o + 4].copy_from_slice(&x.to_be_bytes());
}

fn read_part(f: &mut File, k: &Klv) -> Option<Part> {
    if k.len < 88 || k.len > (1 << 20) {
        return None;
    }
    let mut v = vec![0u8; k.len as usize];
    f.seek(SeekFrom::Start(k.val())).ok()?;
    f.read_exact(&mut v).ok()?;
    Some(Part {
        klv: *k,
        status: k.key[14],
        this: be64(&v, 8),
        footer: be64(&v, 24),
        hbc: be64(&v, 32),
        ibc: be64(&v, 40),
        isid: be32(&v, 48),
        boff: be64(&v, 52),
        bsid: be32(&v, 60),
        val: v,
    })
}

// ───────────────────────────── Header metadata ─────────────────────────────

/// Returns (edit rate, (file offset, value) of every 8-byte Duration field).
fn scan_meta(f: &mut File, region: &[Klv]) -> Res<(Option<(i32, i32)>, Vec<(u64, i64)>)> {
    let mut rate = None;
    let mut zero = Vec::new();
    for k in region.iter().filter(|k| k.kind == Kind::Meta) {
        if k.len > (16 << 20) {
            continue;
        }
        let mut v = vec![0u8; k.len as usize];
        f.seek(SeekFrom::Start(k.val()))?;
        f.read_exact(&mut v)?;
        let mut p = 0usize;
        while p + 4 <= v.len() {
            let tag = u16::from_be_bytes([v[p], v[p + 1]]);
            let l = u16::from_be_bytes([v[p + 2], v[p + 3]]) as usize;
            p += 4;
            if p + l > v.len() {
                break;
            }
            if l == 8 {
                match tag {
                    // TimelineTrack::EditRate
                    0x4b01 if rate.is_none() => {
                        let n = i32::from_be_bytes(v[p..p + 4].try_into().unwrap());
                        let d = i32::from_be_bytes(v[p + 4..p + 8].try_into().unwrap());
                        if n > 0 && d > 0 && (n as i64) <= 480 * d as i64 {
                            rate = Some((n, d));
                        }
                    }
                    // StructuralComponent::Duration, FileDescriptor::ContainerDuration
                    0x0202 | 0x4406 => {
                        zero.push((k.val() + p as u64, i64::from_be_bytes(v[p..p + 8].try_into().unwrap())));
                    }
                    _ => {}
                }
            }
            p += l;
        }
    }
    Ok((rate, zero))
}

// ───────────────────────────── Reference (good) file ─────────────────────────────

struct Refr {
    part: Part,
    /// header partition pack + primer + header metadata + fill, verbatim
    img: Vec<u8>,
    pack_len: usize,
    run_in: u64,
    rate: Option<(i32, i32)>,
    /// (offset inside `img`, value) of Duration fields
    durs: Vec<(u64, i64)>,
    fk: [u8; 16],
    elems: u32,
}

/// Reads only the head of the good file: header + the first edit unit.
fn load_ref(path: &Path) -> Res<Refr> {
    let mut f = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let flen = f.metadata()?.len();
    let mut pos = if parse_klv(&mut f, 0, flen).is_some() {
        0
    } else {
        resync(&mut f, 1, flen).ok_or("good file: no KLV found")?
    };
    let (mut ks, mut fk, mut starts) = (Vec::new(), None, 0);
    while let Some(k) = parse_klv(&mut f, pos, flen) {
        if k.kind == Kind::Content && *fk.get_or_insert(k.key) == k.key {
            starts += 1;
            if starts == 2 {
                break;
            }
        }
        ks.push(k);
        pos = k.end();
    }
    let hp = *ks.first().filter(|k| k.kind == Kind::Header).ok_or("good file: header partition not found")?;
    let fk = fk.ok_or("good file: no essence found")?;
    let hreg: Vec<Klv> = ks[1..]
        .iter()
        .take_while(|k| matches!(k.kind, Kind::Primer | Kind::Meta | Kind::Fill))
        .copied()
        .collect();
    let end = hreg.last().map_or(hp.end(), |k| k.end());
    let mut img = vec![0u8; (end - hp.off) as usize];
    f.seek(SeekFrom::Start(hp.off))?;
    f.read_exact(&mut img)?;
    let (rate, durs) = scan_meta(&mut f, &hreg)?;
    Ok(Refr {
        part: read_part(&mut f, &hp).ok_or("good file: header partition pack is unreadable")?,
        pack_len: (hp.hdr + hp.len) as usize,
        run_in: hp.off,
        elems: ks.iter().filter(|k| k.kind == Kind::Content).count() as u32,
        durs: durs.into_iter().map(|(o, d)| (o - hp.off, d)).collect(),
        img,
        rate,
        fk,
    })
}

// ───────────────────────────── Index table ─────────────────────────────

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn new_uid(s: &mut u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&xorshift(s).to_be_bytes());
    b[8..].copy_from_slice(&xorshift(s).to_be_bytes());
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    b
}

fn ber4(n: usize) -> [u8; 4] {
    [0x83, (n >> 16) as u8, (n >> 8) as u8, n as u8]
}

fn put_tag(v: &mut Vec<u8>, tag: u16, d: &[u8]) {
    v.extend_from_slice(&tag.to_be_bytes());
    v.extend_from_slice(&(d.len() as u16).to_be_bytes());
    v.extend_from_slice(d);
}

/// VBR index (one entry per edit unit), assumes intra-coded essence (every frame is a key frame).
fn build_index(
    stream: &[u64],
    rate: (i32, i32),
    isid: u32,
    bsid: u32,
    deltas: &[u32],
    rng: &mut u64,
) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut segs = 0usize;
    while start < stream.len() {
        let chunk = &stream[start..(start + INDEX_CHUNK).min(stream.len())];
        let mut v = Vec::new();
        put_tag(&mut v, 0x3c0a, &new_uid(rng));
        put_tag(&mut v, 0x3f0b, &[rate.0.to_be_bytes(), rate.1.to_be_bytes()].concat());
        put_tag(&mut v, 0x3f0c, &(start as i64).to_be_bytes());
        put_tag(&mut v, 0x3f0d, &(chunk.len() as i64).to_be_bytes());
        put_tag(&mut v, 0x3f05, &0u32.to_be_bytes());
        put_tag(&mut v, 0x3f06, &isid.to_be_bytes());
        put_tag(&mut v, 0x3f07, &bsid.to_be_bytes());
        put_tag(&mut v, 0x3f08, &[0]);
        put_tag(&mut v, 0x3f0e, &[0]);
        let mut d = Vec::new();
        d.extend_from_slice(&(deltas.len() as u32).to_be_bytes());
        d.extend_from_slice(&6u32.to_be_bytes());
        for x in deltas {
            d.extend_from_slice(&[0, 0]);
            d.extend_from_slice(&x.to_be_bytes());
        }
        put_tag(&mut v, 0x3f09, &d);
        let mut e = Vec::new();
        e.extend_from_slice(&(chunk.len() as u32).to_be_bytes());
        e.extend_from_slice(&11u32.to_be_bytes());
        for off in chunk {
            e.extend_from_slice(&[0, 0, 0x80]);
            e.extend_from_slice(&off.to_be_bytes());
        }
        put_tag(&mut v, 0x3f0a, &e);
        out.extend_from_slice(&KEY_INDEX);
        out.extend_from_slice(&ber4(v.len()));
        out.extend_from_slice(&v);
        start += chunk.len();
        segs += 1;
    }
    (out, segs)
}

fn build_rip(entries: &[(u32, u64)]) -> Vec<u8> {
    let vlen = entries.len() * 12 + 4;
    let mut v = Vec::with_capacity(20 + vlen);
    v.extend_from_slice(&KEY_RIP);
    v.extend_from_slice(&ber4(vlen));
    for (sid, off) in entries {
        v.extend_from_slice(&sid.to_be_bytes());
        v.extend_from_slice(&off.to_be_bytes());
    }
    v.extend_from_slice(&((20 + vlen) as u32).to_be_bytes());
    v
}

// ───────────────────────────── Edits & copying ─────────────────────────────

enum Act {
    Put(Vec<u8>),
    Fill,
}

/// Replace file range [start, end) by `act` (same length) while copying.
struct Edit {
    start: u64,
    end: u64,
    act: Act,
}

fn put_edit(start: u64, data: Vec<u8>) -> Edit {
    Edit { start, end: start + data.len() as u64, act: Act::Put(data) }
}

fn write_fill(dst: &mut dyn Write, size: u64) -> io::Result<()> {
    if size < 17 {
        return dst.write_all(&vec![0u8; size as usize]);
    }
    let mut h = Vec::with_capacity(25);
    h.extend_from_slice(&KEY_FILL);
    let len;
    if size - 17 <= 127 {
        len = size - 17;
        h.push(len as u8);
    } else if size - 20 < (1 << 24) {
        len = size - 20;
        h.extend_from_slice(&[0x83, (len >> 16) as u8, (len >> 8) as u8, len as u8]);
    } else {
        len = size - 25;
        h.push(0x88);
        h.extend_from_slice(&len.to_be_bytes());
    }
    dst.write_all(&h)?;
    let z = vec![0u8; 1 << 20];
    let mut left = len;
    while left > 0 {
        let n = left.min(z.len() as u64) as usize;
        dst.write_all(&z[..n])?;
        left -= n as u64;
    }
    Ok(())
}

fn raw_copy(
    src: &mut File,
    dst: &mut dyn Write,
    pos: &mut u64,
    to: u64,
    buf: &mut [u8],
    prog: &mut dyn FnMut(u64),
) -> io::Result<()> {
    src.seek(SeekFrom::Start(*pos))?;
    while *pos < to {
        let n = (to - *pos).min(buf.len() as u64) as usize;
        src.read_exact(&mut buf[..n])?;
        dst.write_all(&buf[..n])?;
        *pos += n as u64;
        prog(*pos);
    }
    Ok(())
}

fn copy_range(
    src: &mut File,
    dst: &mut dyn Write,
    start: u64,
    end: u64,
    edits: &[Edit],
    prog: &mut dyn FnMut(u64),
) -> io::Result<()> {
    let mut buf = vec![0u8; 4 << 20];
    let mut pos = start;
    for e in edits.iter().filter(|e| e.start >= start && e.end <= end) {
        raw_copy(src, dst, &mut pos, e.start, &mut buf, prog)?;
        match &e.act {
            Act::Put(d) => dst.write_all(d)?,
            Act::Fill => write_fill(dst, e.end - e.start)?,
        }
        pos = e.end;
    }
    raw_copy(src, dst, &mut pos, end, &mut buf, prog)?;
    prog(end);
    Ok(())
}

// ───────────────────────────── Console output ─────────────────────────────

struct Bar {
    total: u64,
    last: i64,
    on: bool,
}

impl Bar {
    fn new(total: u64) -> Self {
        Bar { total: total.max(1), last: -1, on: io::stdout().is_terminal() }
    }
    fn tick(&mut self, done: u64) {
        if !self.on {
            return;
        }
        let pct = (done.min(self.total) as u128 * 100 / self.total as u128) as i64;
        if pct == self.last {
            return;
        }
        self.last = pct;
        let filled = (pct / 5) as usize;
        print!("\r      [{}{}] {:>3}%", "#".repeat(filled), "-".repeat(20 - filled), pct);
        let _ = io::stdout().flush();
    }
    fn finish(&mut self) {
        if self.on {
            print!("\r{}\r", " ".repeat(40));
            let _ = io::stdout().flush();
        }
    }
}

fn kv(k: &str, v: impl Display) {
    println!("      {:<11} {}", k, v);
}

fn num(x: u64) -> String {
    let s = x.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push(',');
        }
        o.push(c);
    }
    o
}

fn size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (b as f64, 0usize);
    while v >= 1024.0 && i < 4 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.2} {}", U[i])
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", num(n as u64), if n == 1 { one } else { many })
}

// ───────────────────────────── Main logic ─────────────────────────────

fn default_out(inp: &Path) -> PathBuf {
    let stem = inp.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "out".into());
    inp.with_file_name(format!("{stem}_R.mxf"))
}

fn run() -> Res<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() < 2 || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("mxf-repair <good.mxf> <bad.mxf> [out]");
        return Ok(());
    }
    let good = PathBuf::from(&args[0]);
    let inp = PathBuf::from(&args[1]);
    let out = args.get(2).map(PathBuf::from).unwrap_or_else(|| default_out(&inp));
    if out == inp || out == good {
        return Err("output must differ from both inputs".into());
    }
    let t0 = Instant::now();
    let mut f = File::open(&inp).map_err(|e| format!("cannot open {}: {e}", inp.display()))?;
    let flen = f.metadata()?.len();

    println!("mxf-repair {}", env!("CARGO_PKG_VERSION"));
    println!("  Good    {}", good.display());
    println!("  Bad     {}  ({})", inp.display(), size(flen));
    println!("  Output  {}\n", out.display());

    // ── 1. scan ────────────────────────────────────────────────────────
    println!("[1/3] Scanning KLV structure");
    let rf = load_ref(&good)?;
    kv("Good", format!("{} per edit unit, header {}", plural(rf.elems as usize, "element", "elements"), size(rf.img.len() as u64)));
    let Scan { klvs, gaps, run_in, tail } = scan(&mut f, flen);
    if klvs.is_empty() {
        return Err("no valid KLV packets found (not an MXF file, or header destroyed)".into());
    }
    let has_hdr = klvs[0].kind == Kind::Header;
    let h0 = has_hdr as usize;

    let mut parts: Vec<Part> = klvs
        .iter()
        .filter(|k| matches!(k.kind, Kind::Header | Kind::Body | Kind::Footer))
        .filter_map(|k| read_part(&mut f, k))
        .collect();
    // header metadata region = KLVs right after the header pack
    let hreg: Vec<Klv> = klvs[h0..]
        .iter()
        .take_while(|k| matches!(k.kind, Kind::Primer | Kind::Meta | Kind::Fill))
        .copied()
        .collect();
    // header partition lost / unreadable / metadata empty -> take it from the good file
    let graft = if parts.first().map_or(true, |p| p.klv.kind != Kind::Header) || !hreg.iter().any(|k| k.kind == Kind::Meta) {
        let rs = if has_hdr { klvs[0].off } else { rf.run_in };
        let re = klvs.get(h0 + hreg.len()).map_or(flen, |k| k.off);
        let (need, room) = (rf.img.len() as u64, re.saturating_sub(rs));
        if need > room || (room > need && room - need < 17) {
            return Err(format!("good file's header ({}) does not fit the damaged area ({})", size(need), size(room)).into());
        }
        parts.retain(|p| p.klv.kind != Kind::Header);
        let mut p = rf.part.clone();
        p.klv.off = rs;
        parts.insert(0, p);
        Some((rs, re))
    } else {
        None
    };
    let base = graft.map_or(klvs[0].off, |g| g.0); // partition offsets are relative to the header partition (run-in excluded)
    let footer_off = parts.iter().find(|p| p.klv.kind == Kind::Footer).map(|p| p.klv.off);
    let complete = footer_off.is_some();
    let count = |k: Kind| parts.iter().filter(|p| p.klv.kind == k).count();

    let pack_end = klvs[0].end();
    let hdr_end = hreg.last().map_or(pack_end, |k| k.end());

    // edit units: a new unit starts whenever the first element key repeats
    let mut units: Vec<(u64, u32)> = Vec::new();
    let mut n_elems = 0u64;
    for k in klvs.iter().filter(|k| k.kind == Kind::Content) {
        n_elems += 1;
        if k.key == rf.fk {
            units.push((k.off, 1));
        } else if let Some(u) = units.last_mut() {
            u.1 += 1;
        }
    }
    if n_elems > 0 && units.is_empty() {
        return Err("essence does not match the good file (different element keys)".into());
    }
    let deltas: Vec<u32> = if units.len() >= 2 {
        klvs.iter()
            .filter(|k| k.kind == Kind::Content && k.off >= units[0].0 && k.off < units[1].0)
            .map(|k| (k.off - units[0].0) as u32)
            .collect()
    } else {
        Vec::new()
    };

    let (rate, zero_durs): (_, Vec<u64>) = match graft {
        // good file's total duration fields -> to be rewritten with this file's frame count
        Some((rs, _)) => {
            let m = rf.durs.iter().map(|d| d.1).max().unwrap_or(0);
            (rf.rate, rf.durs.iter().filter(|d| d.1 == m).map(|d| rs + d.0).collect())
        }
        None => {
            let (r, d) = scan_meta(&mut f, &hreg)?;
            if r.is_some() && rf.rate.is_some() && r != rf.rate {
                return Err("good and bad files have different frame rates".into());
            }
            (r.or(rf.rate), d.into_iter().filter(|d| d.1 <= 0).map(|d| d.0).collect())
        }
    };
    let (rate_v, rate_found) = match rate {
        Some(r) => (r, true),
        None => ((25, 1), false),
    };

    kv(
        "Partitions",
        format!("{} header, {} body, {} footer", count(Kind::Header), count(Kind::Body), count(Kind::Footer)),
    );
    kv("Essence", format!("{} elements in {}", num(n_elems), plural(units.len(), "edit unit", "edit units")));
    kv(
        "Frame rate",
        format!("{}/{} fps{}", rate_v.0, rate_v.1, if rate_found { "" } else { " (not found in header, assumed)" }),
    );
    if has_hdr && run_in > 0 {
        kv("Run-in", format!("{} (kept)", size(run_in)));
    }
    if gaps.is_empty() && tail == 0 {
        kv("Damage", "none detected");
    } else {
        let gap_bytes: u64 = gaps.iter().map(|g| g.1 - g.0).sum();
        let mut d = Vec::new();
        if !gaps.is_empty() {
            d.push(format!("{} ({})", plural(gaps.len(), "gap", "gaps"), size(gap_bytes)));
        }
        if tail > 0 {
            d.push(format!("unreadable tail {}", size(tail)));
        }
        kv("Damage", d.join(", "));
        for g in gaps.iter().take(5) {
            kv("", format!("gap @ {:#x}  {}", g.0, size(g.1 - g.0)));
        }
        if gaps.len() > 5 {
            kv("", format!("... {} more", gaps.len() - 5));
        }
    }

    // ── 2. plan ────────────────────────────────────────────────────────
    println!("[2/3] Planning repair");
    let mut partial = false;
    let cut: u64;
    if complete {
        cut = klvs.last().unwrap().end();
        kv("Mode", "PATCH (footer present, fixing damaged areas only)");
    } else {
        kv("Mode", "REBUILD (no footer partition - recording was cut short)");
        if units.len() >= 2 && units.last().unwrap().1 < rf.elems {
            partial = true;
            let (start, got) = units.pop().unwrap();
            cut = start;
            kv("Tail", format!("last edit unit incomplete ({}/{} elements), trimmed @ {:#x}", got, rf.elems, cut));
        } else {
            let lc = klvs
                .iter()
                .rposition(|k| k.kind == Kind::Content)
                .ok_or("no essence found - nothing to rebuild")?;
            let mut c = klvs[lc].end();
            let mut j = lc + 1;
            while j < klvs.len() && klvs[j].kind == Kind::Fill {
                c = klvs[j].end();
                j += 1;
            }
            cut = c;
            kv("Tail", format!("trimmed after last complete edit unit @ {:#x}", cut));
        }
    }

    let mut edits: Vec<Edit> = Vec::new();
    let mut n_fill = 0usize;
    for g in gaps.iter().filter(|g| g.1 <= cut && graft.map_or(true, |r| g.1 <= r.0 || g.0 >= r.1)) {
        edits.push(Edit { start: g.0, end: g.1, act: Act::Fill });
        n_fill += 1;
    }
    if n_fill > 0 {
        kv("Gaps", format!("{} replaced by KLV fill (all offsets preserved)", num(n_fill as u64)));
    }

    let kept: Vec<&Part> = parts.iter().filter(|p| p.klv.off < cut && p.klv.kind != Kind::Footer).collect();
    let target_footer = footer_off.map_or(cut - base, |o| o - base);
    let (mut n_status, mut n_ptr) = (0usize, 0usize);
    for p in &kept {
        if p.status != 0x04 {
            edits.push(put_edit(p.klv.off + 14, vec![0x04]));
            n_status += 1;
        }
        if p.footer != target_footer {
            edits.push(put_edit(p.klv.val() + 24, target_footer.to_be_bytes().to_vec()));
            n_ptr += 1;
        }
        if p.this != p.klv.off - base {
            edits.push(put_edit(p.klv.val() + 8, (p.klv.off - base).to_be_bytes().to_vec()));
            n_ptr += 1;
        }
    }
    if n_status + n_ptr > 0 {
        kv("Partitions", format!("{} marked Closed/Complete, {} pointers fixed", n_status, n_ptr));
    }

    let mut n_dur = 0usize;
    if (!complete || graft.is_some()) && !units.is_empty() {
        for &o in zero_durs.iter().filter(|&&o| o < cut) {
            edits.push(put_edit(o, (units.len() as i64).to_be_bytes().to_vec()));
            n_dur += 1;
        }
        if n_dur > 0 {
            kv("Durations", format!("{} fields set to {} frames", n_dur, num(units.len() as u64)));
        }
    }
    let mut meta_img = Vec::new();
    if let Some((rs, re)) = graft {
        let mut img = rf.img.clone();
        let end = rs + img.len() as u64;
        // patches that fall inside the grafted header go straight into the image
        edits.retain(|e| match &e.act {
            Act::Put(d) if e.start >= rs && e.end <= end => {
                img[(e.start - rs) as usize..][..d.len()].copy_from_slice(d);
                false
            }
            _ => true,
        });
        meta_img = img[rf.pack_len..].to_vec();
        edits.push(Edit { start: rs, end, act: Act::Put(img) });
        if re > end {
            edits.push(Edit { start: end, end: re, act: Act::Fill });
        }
        kv("Header", format!("{} taken from good file @ {:#x}", size(end - rs), rs));
    }
    edits.sort_by_key(|e| e.start);

    if complete && edits.is_empty() && tail == 0 {
        println!("\nNothing to repair: file structure is intact.");
        println!("(Damage inside essence payload cannot be detected or fixed by this tool.)");
        return Ok(());
    }

    // footer + index + RIP (rebuild mode only)
    let mut footer_block: Vec<u8> = Vec::new();
    if !complete {
        let meta = if graft.is_some() {
            meta_img
        } else {
            let mut m = Vec::new();
            copy_range(&mut f, &mut m, pack_end, hdr_end, &edits, &mut |_| {})?;
            m
        };

        let has_index = klvs.iter().any(|k| k.kind == Kind::Index && k.off < cut);
        let mut index = Vec::new();
        let mut isid = kept.iter().map(|p| p.isid).find(|&s| s != 0).unwrap_or(0);
        if has_index {
            kv("Index", "existing index tables kept");
        } else if units.len() >= 2 && !deltas.is_empty() {
            let mut stream = Vec::with_capacity(units.len());
            let (mut body_sid, mut pi) = (0u32, 0usize);
            for u in &units {
                while pi + 1 < kept.len() && kept[pi + 1].klv.off <= u.0 {
                    pi += 1;
                }
                let p = kept[pi];
                if p.bsid == 0 {
                    continue;
                }
                let es = p.klv.end() + p.hbc + p.ibc;
                if u.0 < es {
                    continue;
                }
                if body_sid == 0 {
                    body_sid = p.bsid;
                }
                stream.push(p.boff + (u.0 - es));
            }
            if stream.len() >= 2 && body_sid != 0 {
                if isid == 0 {
                    isid = if body_sid == 2 { 129 } else { 2 };
                }
                let mut rng = (SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1)
                    ^ ((std::process::id() as u64) << 32))
                    | 1;
                let (idx, segs) = build_index(&stream, rate_v, isid, body_sid, &deltas, &mut rng);
                index = idx;
                kv(
                    "Index",
                    format!("{} entries in {} (assumes intra-only essence)", num(stream.len() as u64), plural(segs, "segment", "segments")),
                );
            } else {
                kv("Index", "skipped (could not map edit units to the body stream)");
            }
        } else {
            kv("Index", "skipped (clip-wrapped essence or too few edit units)");
        }

        let last_part = kept.last().unwrap();
        let mut fv = parts[0].val.clone();
        put64(&mut fv, 8, cut - base);
        put64(&mut fv, 16, last_part.klv.off - base);
        put64(&mut fv, 24, cut - base);
        put64(&mut fv, 32, meta.len() as u64);
        put64(&mut fv, 40, index.len() as u64);
        put32(&mut fv, 48, if index.is_empty() { 0 } else { isid });
        put64(&mut fv, 52, 0);
        put32(&mut fv, 60, 0);
        footer_block.extend_from_slice(&KEY_FOOTER);
        footer_block.extend_from_slice(&ber4(fv.len()));
        footer_block.extend_from_slice(&fv);
        footer_block.extend_from_slice(&meta);
        footer_block.extend_from_slice(&index);

        let mut rip: Vec<(u32, u64)> = kept.iter().map(|p| (p.bsid, p.klv.off - base)).collect();
        rip.push((0, cut - base));
        footer_block.extend_from_slice(&build_rip(&rip));
        kv("Footer", format!("footer partition + header metadata copy + RIP ({} partitions)", rip.len()));
    }
    let _ = partial;

    // ── 3. write ───────────────────────────────────────────────────────
    println!("[3/3] Writing repaired file");
    let mut w = BufWriter::with_capacity(8 << 20, File::create(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?);
    let mut bar = Bar::new(cut);
    copy_range(&mut f, &mut w, 0, cut, &edits, &mut |d| bar.tick(d))?;
    bar.finish();
    w.write_all(&footer_block)?;
    w.flush()?;
    let new_len = cut + footer_block.len() as u64;

    kv("Size", format!("{} -> {}", size(flen), size(new_len)));
    println!("\nDone in {:.1} s  ->  {}", t0.elapsed().as_secs_f64(), out.display());
    println!("Note: structure repaired only; damaged picture/sound data is not reconstructed.");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\nError: {e}");
            ExitCode::FAILURE
        }
    }
}
