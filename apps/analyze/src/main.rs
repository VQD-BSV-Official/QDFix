//! analyze: phân tích cấu trúc MP4/MOV (box, track, bảng mẫu, NAL) để đọc và sửa tay file hỏng.
//!
//! Cách dùng: analyze <file> [-s] [-x OFFSET[:LEN]]
//! Các bước: 1 BOX TREE, 2 TRACKS, 3 CHECKS (-s: SAMPLES, -x: HEX).
//! Dòng `@P` (tiến trình) và `@S` (tóm tắt) dành cho UI.

use qdcore::io::{read_full, read_vec, u16_at, u32_at, u64_at};
use qdcore::mp4::{duration, file_boxes, header, timescale};
use qdlog::{head, note, row, size, step, summary, warn, SEP};
use std::fs::File;
use std::{env, process};

type Res<T> = Result<T, String>;

const CONT: [&[u8; 4]; 8] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts", b"dinf", b"mvex"];
const MAX_MOOV: u64 = 512 << 20;
const MAX_ISSUES: usize = 50;
const CAP: usize = 20_000_000; // chặn số mẫu bất hợp lý khi stsz dùng cỡ cố định

struct Bx<'a> {
    pos: usize,
    size: u64,
    typ: [u8; 4],
    p: &'a [u8],
}

fn boxes(d: &[u8]) -> Vec<Bx<'_>> {
    let (mut v, mut o) = (Vec::new(), 0usize);
    while let Some(h) = header(&d[o..], (d.len() - o) as u64) {
        if h.size > (d.len() - o) as u64 {
            break;
        }
        v.push(Bx { pos: o, size: h.size, typ: h.typ, p: &d[o + h.hdr as usize..o + h.size as usize] });
        o += h.size as usize;
    }
    v
}

fn find<'a>(b: &[Bx<'a>], t: &[u8; 4]) -> Option<&'a [u8]> {
    b.iter().find(|x| &x.typ == t).map(|x| x.p)
}

fn find4(d: &[u8], t: &[u8; 4]) -> Option<usize> {
    d.windows(4).position(|w| w == t)
}

fn name(t: &[u8; 4]) -> String {
    t.iter().map(|&c| if (32..127).contains(&c) { c as char } else { '.' }).collect()
}

/// In cây box; `base` = offset trong file của d[0].
fn tree(d: &[u8], base: u64, depth: usize) {
    for b in boxes(d) {
        let at = base + b.pos as u64;
        println!("  {:>11} {:>11}  {}{}", at, b.size, "  ".repeat(depth), name(&b.typ));
        if depth < 12 && CONT.contains(&&b.typ) {
            tree(b.p, at + b.size - b.p.len() as u64, depth + 1);
        }
    }
}

struct Tr {
    kind: [u8; 4],
    codec: [u8; 4],
    stsd: Vec<u8>,
    ts: u32,
    dur: u64,
    count: usize,
    sizes: Vec<u32>,
    offs: Vec<u64>,
    stts: Vec<(u32, u32)>,
    sync: Vec<u32>,
    bad: Vec<String>, // lỗi gặp khi đọc bảng
}

/// Đọc bảng (n mục khai báo, các mục đọc được); `w` = độ rộng mỗi mục.
fn table<T>(p: &[u8], w: usize, f: impl Fn(usize) -> Option<T>) -> Vec<T> {
    let n = u32_at(p, 4).unwrap_or(0) as usize;
    (0..n).map_while(|i| f(8 + w * i)).collect()
}

fn track(trak: &[u8]) -> Option<Tr> {
    let tb = boxes(trak);
    let mdia = boxes(find(&tb, b"mdia")?);
    let mdhd = find(&mdia, b"mdhd")?;
    let kind: [u8; 4] = find(&mdia, b"hdlr")?.get(8..12)?.try_into().ok()?;
    let stbl = boxes(find(&boxes(find(&mdia, b"minf")?), b"stbl")?);
    let stsd = find(&stbl, b"stsd")?;
    let codec: [u8; 4] = stsd.get(12..16)?.try_into().ok()?;
    let g = |t: &[u8; 4]| find(&stbl, t);
    let mut bad = Vec::new();

    let (mut sizes, mut count) = (Vec::new(), 0usize);
    match g(b"stsz") {
        Some(p) => {
            let (fix, n) = (u32_at(p, 4).unwrap_or(0), u32_at(p, 8).unwrap_or(0) as usize);
            count = n;
            sizes = if fix != 0 {
                vec![fix; n.min(CAP)]
            } else {
                (0..n).map_while(|i| u32_at(p, 12 + 4 * i)).collect()
            };
            if sizes.len() != n {
                bad.push(format!("stsz: {} of {} entries readable", sizes.len(), n));
            }
        }
        None => bad.push("no stsz box".into()),
    }
    let stts: Vec<(u32, u32)> = g(b"stts").map_or(Vec::new(), |p| table(p, 8, |o| Some((u32_at(p, o)?, u32_at(p, o + 4)?))));
    let stsc: Vec<(u32, u32)> = g(b"stsc").map_or(Vec::new(), |p| table(p, 12, |o| Some((u32_at(p, o)?, u32_at(p, o + 4)?))));
    let co: Vec<u64> = match g(b"co64") {
        Some(p) => table(p, 8, |o| u64_at(p, o)),
        None => g(b"stco").map_or(Vec::new(), |p| table(p, 4, |o| u32_at(p, o).map(u64::from))),
    };
    let sync = g(b"stss").map_or(Vec::new(), |p| table(p, 4, |o| u32_at(p, o)));

    let tot: u64 = stts.iter().map(|e| e.0 as u64).sum();
    if tot != count as u64 {
        bad.push(format!("stts covers {} samples, stsz has {}", tot, count));
    }
    // offset từng mẫu = offset chunk + tổng cỡ các mẫu đứng trước trong chunk
    let mut offs = Vec::with_capacity(sizes.len());
    let (mut j, mut k) = (0usize, 0usize);
    for (c, &start) in co.iter().enumerate() {
        while j + 1 < stsc.len() && stsc[j + 1].0 as usize <= c + 1 {
            j += 1;
        }
        let mut o = start;
        for _ in 0..stsc.get(j).map_or(0, |e| e.1) {
            let Some(&s) = sizes.get(k) else { break };
            offs.push(o);
            o += s as u64;
            k += 1;
        }
    }
    if offs.len() != sizes.len() {
        bad.push(format!("stsc/stco place {} of {} samples", offs.len(), sizes.len()));
    }
    Some(Tr {
        kind,
        codec,
        stsd: stsd.to_vec(),
        ts: timescale(mdhd)?,
        dur: duration(b"mdhd", mdhd)?,
        count,
        sizes,
        offs,
        stts,
        sync,
        bad,
    })
}

impl Tr {
    fn is_video(&self) -> bool {
        &self.kind == b"vide"
    }

    fn hevc(&self) -> bool {
        matches!(&self.codec, b"hvc1" | b"hev1")
    }

    fn secs(&self) -> f64 {
        self.dur as f64 / self.ts.max(1) as f64
    }

    fn label(&self) -> String {
        match &self.kind {
            b"vide" => "Video".into(),
            b"soun" => "Audio".into(),
            k => name(k).trim().to_string(),
        }
    }

    /// Codec + thông số chính: "H.264 High@5.1 3840x2160 29.97fps" / "AAC 48.0kHz 2ch".
    fn fmt(&self) -> String {
        let mut s = match &self.codec {
            b"avc1" | b"avc3" => match find4(&self.stsd, b"avcC").and_then(|i| self.stsd.get(i + 5..i + 8)) {
                Some(&[p, _, l]) => {
                    let n = match p {
                        66 => "Baseline".to_string(),
                        77 => "Main".to_string(),
                        88 => "Extended".to_string(),
                        100 => "High".to_string(),
                        110 => "High10".to_string(),
                        122 => "High422".to_string(),
                        244 => "High444".to_string(),
                        x => format!("P{}", x),
                    };
                    format!("H.264 {}@{}.{}", n, l / 10, l % 10)
                }
                _ => "H.264".into(),
            },
            b"hvc1" | b"hev1" => "H.265".into(),
            b"mp4v" => "MPEG-4".into(),
            b"mp4a" => "AAC".into(),
            b"sowt" | b"twos" | b"raw " | b"in24" | b"in32" | b"fl32" | b"fl64" | b"ipcm" => "PCM".into(),
            c => name(c).trim().to_string(),
        };
        if self.is_video() {
            if let (Some(w), Some(h)) = (u16_at(&self.stsd, 40), u16_at(&self.stsd, 42)) {
                s += &format!(" {}x{}", w, h);
            }
            if self.dur > 0 {
                s += &format!(" {:.2}fps", self.count as f64 * self.ts as f64 / self.dur as f64);
            }
        } else if &self.kind == b"soun" {
            s += &format!(" {:.1}kHz", self.ts as f64 / 1000.0);
            if let Some(c) = u16_at(&self.stsd, 32) {
                s += &format!(" {}ch", c);
            }
        }
        s
    }

    /// Độ rộng trường độ dài NAL (avcC/hvcC); 0 nếu không phải H.264/H.265.
    fn nal_len(&self) -> usize {
        let (tag, o) = if self.hevc() { (b"hvcC", 25) } else if matches!(&self.codec, b"avc1" | b"avc3") { (b"avcC", 8) } else { return 0 };
        find4(&self.stsd, tag).and_then(|i| self.stsd.get(i + o)).map_or(0, |b| (b & 3) as usize + 1)
    }

    fn dts(&self) -> Vec<u64> {
        let (mut v, mut d) = (Vec::new(), 0u64);
        'o: for &(n, delta) in &self.stts {
            for _ in 0..n {
                if v.len() >= self.sizes.len() {
                    break 'o;
                }
                v.push(d);
                d += delta as u64;
            }
        }
        v
    }
}

/// Kiểm tra mẫu nằm trong file và (video) chuỗi NAL khớp cỡ mẫu.
/// Trả về loại NAL của từng mẫu khi `want_nals`.
fn check(f: &mut File, t: &Tr, len: u64, want_nals: bool, issues: &mut Vec<String>) -> Res<Vec<String>> {
    let lb = t.label();
    issues.extend(t.bad.iter().map(|b| format!("{}: {}", lb, b)));
    let (ls, hevc) = (t.nal_len(), t.hevc());
    let (mut nals, mut bad_nal) = (Vec::new(), 0usize);
    for (i, (&o, &s)) in t.offs.iter().zip(&t.sizes).enumerate() {
        let end = o + s as u64;
        if end > len {
            issues.push(format!("{} #{}: sample @ 0x{:X} (+{}) is past EOF; {} samples from here on", lb, i + 1, o, s, t.offs.len() - i));
            break;
        }
        if ls == 0 {
            continue;
        }
        if t.is_video() {
            qdlog::progress(o, len);
        }
        let (mut p, mut ty, mut ok) = (o, Vec::new(), true);
        while p < end {
            let mut h = [0u8; 5];
            let n = read_full(f, p, &mut h[..ls + 1]).map_err(|e| e.to_string())?;
            let l = h[..ls].iter().fold(0u64, |a, &b| a << 8 | b as u64);
            if n < ls + 1 || l == 0 || p + ls as u64 + l > end {
                ok = false;
                break;
            }
            ty.push(h[ls]);
            p += ls as u64 + l;
        }
        if !ok {
            bad_nal += 1;
            if bad_nal <= 5 {
                issues.push(format!("{} #{}: NAL length does not fit sample @ 0x{:X} (+{}), bad at 0x{:X}", lb, i + 1, o, s, p));
            }
        }
        if want_nals {
            let t: Vec<String> = ty.iter().map(|&b| (if hevc { (b >> 1) & 63 } else { b & 31 }).to_string()).collect();
            nals.push(t.join(" "));
        }
    }
    if bad_nal > 5 {
        issues.push(format!("{}: {} more samples with bad NAL structure", lb, bad_nal - 5));
    }
    Ok(nals)
}

fn run(path: &str, list: bool, hex: Option<&str>) -> Res<()> {
    let mut f = File::open(path).map_err(|e| format!("cannot open '{}': {}", path, e))?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len == 0 {
        return Err("file is empty".into());
    }
    let io = |e: std::io::Error| e.to_string();
    let of = 3 + list as u8 + hex.is_some() as u8;
    head(None, path, len);
    let mut issues: Vec<String> = Vec::new();

    step(1, of, "BOX TREE");
    let tops = file_boxes(&mut f, len).map_err(io)?;
    let mut moov: Option<Vec<u8>> = None;
    for &(pos, h) in &tops {
        println!("  {:>11} {:>11}  {}", pos, h.size, name(&h.typ));
        if &h.typ == b"moov" && moov.is_none() {
            if h.size > MAX_MOOV {
                issues.push(format!("moov @ 0x{:X} is too large to read ({})", pos, size(h.size)));
                continue;
            }
            let d = read_vec(&mut f, pos + h.hdr, (h.size - h.hdr) as usize).map_err(io)?;
            tree(&d, pos + h.hdr, 1);
            moov = Some(d);
        }
    }
    let has = |t: &[u8; 4]| tops.iter().any(|x| &x.1.typ == t);
    let end = tops.last().map_or(0, |&(p, h)| p + h.size);
    if end < len {
        let mut h = [0u8; 16];
        let n = read_full(&mut f, end, &mut h).map_err(io)?;
        let m = match header(&h[..n], len - end) {
            Some(b) => format!("'{}' declares {} B, {} B left", name(&b.typ), b.size, len - end),
            None => format!("{} B unreadable", len - end),
        };
        issues.push(format!("broken box @ 0x{:X}: {}", end, m));
    }
    if !has(b"ftyp") {
        issues.push("no ftyp box".into());
    }
    if !has(b"moov") {
        issues.push("no moov box (missing or truncated): the file can't be played".into());
    }
    if end >= len && !has(b"mdat") {
        issues.push("no mdat box".into());
    }

    step(2, of, "TRACKS");
    let trs: Vec<Tr> = moov.as_deref().map_or(Vec::new(), |m| boxes(m).iter().filter(|b| &b.typ == b"trak").filter_map(|b| track(b.p)).collect());
    if trs.is_empty() {
        row("Tracks", "none");
    }
    for t in &trs {
        let mut s = format!("{}{}{} fr", t.fmt(), SEP, t.count);
        if t.dur > 0 {
            s += &format!("{}{:.3}s", SEP, t.secs());
        }
        row(&t.label(), &s);
    }

    step(3, of, "CHECKS");
    let mut nals = Vec::new();
    for t in &trs {
        nals.push(check(&mut f, t, len, list, &mut issues)?);
    }
    qdlog::progress(len, len);
    if issues.is_empty() {
        row("Result", "No structural problems found");
    }
    issues.iter().take(MAX_ISSUES).for_each(|i| warn(i));
    if issues.len() > MAX_ISSUES {
        note(&format!("{} more not shown", issues.len() - MAX_ISSUES));
    }

    let mut parts: Vec<String> = trs.iter().filter(|t| matches!(&t.kind, b"vide" | b"soun")).map(Tr::fmt).collect();
    if let Some(t) = trs.iter().find(|t| t.is_video()).or(trs.first()).filter(|t| t.dur > 0) {
        parts.push(format!("{:.2}s", t.secs()));
        parts.push(format!("{:.1} Mbps", len as f64 * 8.0 / t.secs() / 1e6));
    }
    parts.push(match issues.len() {
        0 => "No issues".into(),
        1 => "1 issue".into(),
        n => format!("{} issues", n),
    });
    summary(issues.is_empty(), &parts.join(SEP));

    let mut n = 3;
    if list {
        n += 1;
        step(n, of, "SAMPLES");
        for (t, nl) in trs.iter().zip(&nals) {
            row("Track", &format!("{}{}{} samples", t.label(), SEP, t.sizes.len()));
            let dts = t.dts();
            for (i, (o, s)) in t.offs.iter().zip(&t.sizes).enumerate() {
                let key = t.sync.is_empty() || t.sync.binary_search(&(i as u32 + 1)).is_ok();
                let d = dts.get(i).map_or("-".to_string(), |d| d.to_string());
                println!("  #{:<10}{:<11}@{:<11}{:<9}{}{}", i + 1, d, o, s, if key { "K " } else { "" }, nl.get(i).map_or("", |s| s.as_str()));
            }
        }
    }
    if let Some(spec) = hex {
        n += 1;
        step(n, of, "HEX");
        let (o, l) = spec.split_once(':').unwrap_or((spec, "64"));
        let num = |s: &str| {
            s.strip_prefix("0x").map_or_else(|| s.parse::<u64>(), |h| u64::from_str_radix(h, 16)).map_err(|_| format!("bad number '{}'", s))
        };
        let (o, l) = (num(o)?, num(l)?.min(4096));
        let mut buf = vec![0u8; l as usize];
        let got = read_full(&mut f, o, &mut buf).map_err(io)?;
        if got == 0 {
            return Err(format!("offset 0x{:X} is past EOF ({} bytes)", o, len));
        }
        for (i, c) in buf[..got].chunks(16).enumerate() {
            let hx: String = c.iter().map(|b| format!("{:02X} ", b)).collect();
            let asc: String = c.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
            println!("  {:>11} {:<48} {}", o + 16 * i as u64, hx, asc);
        }
    }
    Ok(())
}

fn usage() {
    eprintln!("analyze - <QDai.Dev08@gmail.com>\n");
    eprintln!("Usage: analyze <file.mp4> [-s] [-x OFFSET[:LEN]]\n");
    eprintln!("  -s  list every sample (dts, offset, size, NAL types)");
    eprintln!("  -x  hexdump at offset (0x... allowed, LEN default 64)");
}

fn main() {
    let (mut file, mut list, mut hex) = (None, false, None);
    let mut it = env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "-s" => list = true,
            "-x" => match it.next() {
                Some(v) => hex = Some(v),
                None => {
                    usage();
                    process::exit(2)
                }
            },
            "-h" | "--help" => {
                usage();
                return;
            }
            _ if file.is_none() && !a.starts_with('-') => file = Some(a),
            _ => {
                usage();
                process::exit(2)
            }
        }
    }
    let Some(file) = file else {
        usage();
        process::exit(2)
    };
    qdlog::run(|| run(&file, list, hex.as_deref()));
}
