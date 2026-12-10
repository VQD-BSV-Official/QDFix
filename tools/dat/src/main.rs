// dat-repair <good.mp4> <bad.dat> [out]
// Dựng lại moov cho DAT (mdat thô của Canon có các khối "repi") từ moov của file tham chiếu.
use std::{env, fs::File, io::{self, BufWriter, Write}, path::Path, process::exit};

use qdcore::io::{be32, be64, check_output, copy_range, default_out, le32, read_full, set32, set64};
use qdcore::mp4;
use qdlog::SEP;

type R<T> = io::Result<T>;
const MAXG: u64 = 256; // khoảng đệm tối đa giữa 2 frame

fn bad<T>(m: &str) -> R<T> { Err(io::Error::new(io::ErrorKind::InvalidData, m)) }
// ---- cây box ----
#[derive(Clone)]
struct B { t: [u8; 4], d: Vec<u8>, c: Vec<B> }

fn cont(t: &[u8; 4]) -> bool { matches!(t, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts") }

fn parse(b: &[u8]) -> Vec<B> {
    let (mut o, mut v) = (0, vec![]);
    while let Some(h) = mp4::header(&b[o..], (b.len() - o) as u64) {
        if h.size > (b.len() - o) as u64 { break }
        let (t, p) = (h.typ, &b[o + h.hdr as usize..o + h.size as usize]);
        v.push(if cont(&t) { B { t, d: vec![], c: parse(p) } } else { B { t, d: p.to_vec(), c: vec![] } });
        o += h.size as usize;
    }
    v
}

fn ser(b: &B, o: &mut Vec<u8>) {
    mp4::write_box(o, &b.t, |o| {
        o.extend_from_slice(&b.d);
        for c in &b.c { ser(c, o) }
    })
}

fn kid<'a>(b: &'a B, t: &[u8; 4]) -> Option<&'a B> { b.c.iter().find(|x| &x.t == t) }
fn kidm<'a>(b: &'a mut B, t: &[u8; 4]) -> Option<&'a mut B> { b.c.iter_mut().find(|x| &x.t == t) }

fn read_ref(p: &str) -> R<(Vec<u8>, B)> {
    let mut f = File::open(p)?;
    let len = f.metadata()?.len();
    let (mut ftyp, mut moov) = (None, None);
    for (o, h) in mp4::file_boxes(&mut f, len)? {
        if !matches!(&h.typ, b"ftyp" | b"moov") { continue }
        let mut v = vec![0; (h.size - h.hdr) as usize];
        read_full(&mut f, o + h.hdr, &mut v)?;
        if &h.typ == b"ftyp" {
            ftyp = Some(mp4::make_box(b"ftyp", &v));
        } else {
            moov = Some(B { t: *b"moov", d: vec![], c: parse(&v) });
        }
    }
    match (ftyp, moov) { (Some(a), Some(b)) => Ok((a, b)), _ => bad("reference has no ftyp/moov") }
}

// ---- quét DAT ----
#[derive(Default)]
struct Tk { off: Vec<u64>, sz: Vec<u32>, cn: Vec<u32>, key: Vec<bool> } // video: 1 chunk/frame

fn find_repi(f: &mut File, mut p: u64, len: u64) -> R<Option<u64>> {
    let mut b = vec![0u8; 1 << 14];
    while p + 20 <= len {
        let n = read_full(f, p, &mut b)?;
        if n < 20 { break }
        for i in 0..=n - 20 {
            if &b[i..i + 4] == b"repi" && b[i + 7] == 0x83 && matches!(&b[i + 8..i + 12], b"tmcd" | b"aac " | b"vide") {
                return Ok(Some(p + i as u64));
            }
        }
        p += (n - 19) as u64;
    }
    Ok(None)
}

/// Các NAL (độ dài 4B BE) từ p phải cộng đúng bằng t. Trả về Some(có IDR).
fn nal(f: &mut File, p: u64, t: u64, len: u64) -> R<Option<bool>> {
    let (mut s, mut idr, mut h) = (0u64, false, [0u8; 5]);
    while s < t {
        if p + s + 5 > len || read_full(f, p + s, &mut h)? < 5 { return Ok(None) }
        let l = be32(&h) as u64;
        if l == 0 || h[4] & 0x80 != 0 { return Ok(None) }
        idr |= h[4] & 31 == 5;
        s += 4 + l;
    }
    Ok(if s == t { Some(idr) } else { None })
}

fn scan(f: &mut File, len: u64) -> R<([Tk; 3], u32)> {
    let mut tk: [Tk; 3] = Default::default();
    let mut warn = 0;
    let mut p = find_repi(f, 0, len)?;
    while let Some(o) = p {
        let mut h = [0u8; 20];
        if read_full(f, o, &mut h)? < 20 { break }
        let (l, sz, n) = ((le32(&h[4..]) & 0xff_ffff) as u64, le32(&h[12..]), le32(&h[16..]) as usize);
        if n > 1 << 20 || (sz == 0 && l != 20 + 4 * n as u64) { p = find_repi(f, o + 4, len)?; continue }
        let tab: Vec<u32> = if sz == 0 {
            let mut b = vec![0u8; 4 * n];
            read_full(f, o + 20, &mut b)?;
            b.chunks_exact(4).map(le32).collect()
        } else { vec![sz; n] };
        let k = match &h[8..12] { b"vide" => 0, b"aac " => 1, _ => 2 };
        let mut q = o + l;
        let t = &mut tk[k];
        if k == 0 {
            let g0 = t.sz.len();
            for &s in &tab {
                let s = s as u64;
                if q + s > len { break }
                // frame cách nhau 0..n byte đệm, bảng repi không chứa phần đệm
                let (g, key) = (0..=MAXG).find_map(|g| nal(f, q + g, s, len).ok().flatten().map(|k| (g, k)))
                    .unwrap_or_else(|| { warn += 1; (0, false) });
                t.off.push(q + g); t.sz.push(s as u32); t.cn.push(1); t.key.push(key);
                q += g + s;
            }
            if t.key.len() > g0 && !t.key[g0..].iter().any(|&x| x) { t.key[g0] = true }
        } else {
            let (mut c, mut cum) = (0u32, 0u64);
            for &s in &tab {
                if q + cum + s as u64 > len { break }
                cum += s as u64; t.sz.push(s); c += 1;
            }
            if c > 0 { t.off.push(q); t.cn.push(c) }
            q += cum;
        }
        p = find_repi(f, q, len)?;
    }
    Ok((tk, warn))
}

// ---- dựng moov ----
/// elst 1 entry: segment_duration nằm ở offset 8.
fn shift_elst(d: &mut [u8], dd: i128) {
    let add = |v: u64| (v as i128 + dd).max(0) as u64;
    if d[0] == 1 { let v = add(be64(&d[8..])); set64(d, 8, v) } else { let v = add(be32(&d[8..]) as u64); set32(d, 8, v as u32) }
}

fn fix(s: &mut B, x: &Tk, k: usize, base: u64, delta: u32) {
    let n = x.sz.len() as u32;
    // ctts/sdtp: lặp mẫu GOP đầu tiên của REF
    let ks: Vec<u32> = kid(s, b"stss").map_or(vec![], |c| c.d[8..].chunks_exact(4).map(be32).collect());
    let per = if ks.len() > 1 { (ks[1] - ks[0]) as usize } else { usize::MAX };
    let pc: Option<Vec<u32>> = kid(s, b"ctts").map(|c| {
        let mut v = vec![];
        for e in c.d[8..].chunks_exact(8) { v.extend(std::iter::repeat(be32(&e[4..])).take(be32(e) as usize)) }
        v.truncate(per);
        v
    }).filter(|p| !p.is_empty());
    let pd: Option<Vec<u8>> = kid(s, b"sdtp").map(|c| c.d[4..].iter().take(per).copied().collect()).filter(|p: &Vec<u8>| !p.is_empty());
    let gi: Vec<usize> = { let mut g = 0; x.key.iter().map(|&k| { if k { g = 0 } g += 1; g - 1 }).collect() };
    for c in &mut s.c {
        let t = c.t;
        let nd = match &t {
            b"stts" => Some(mp4::stts(&[(n, delta)])),
            b"stss" if k == 0 => {
                let kv: Vec<u32> = x.key.iter().enumerate().filter(|e| *e.1).map(|e| e.0 as u32 + 1).collect();
                Some(mp4::stss(&kv))
            }
            b"ctts" if k == 0 && pc.is_some() => {
                let p = pc.as_ref().unwrap();
                Some(mp4::ctts(&c.d, &mp4::rle(gi.iter().map(|&g| p[g % p.len()]))))
            }
            b"sdtp" if k == 0 && pd.is_some() => {
                let p = pd.as_ref().unwrap();
                Some([c.d[..4].to_vec(), gi.iter().map(|&g| p[g % p.len()]).collect()].concat())
            }
            b"stsc" => Some(mp4::stsc(x.cn.iter().map(|&v| (v, 1)))),
            b"stsz" => Some(if x.sz.iter().all(|&v| v == x.sz[0]) { mp4::stsz(x.sz[0], n, &[]) } else { mp4::stsz(0, n, &x.sz) }),
            b"stco" | b"co64" => {
                let offs: Vec<u64> = x.off.iter().map(|&o| o + base).collect();
                let (t, d) = mp4::chunk_offsets(&offs, true);
                c.t = t;
                Some(d)
            }
            _ => None,
        };
        if let Some(d) = nd { c.d = d }
    }
}

fn trak(t: &mut B, tk: &[Tk; 3], base: u64, mts: i128, md: &mut u64) -> bool {
    let h = kid(t, b"mdia").and_then(|m| kid(m, b"hdlr")).map(|h| h.d[8..12].to_vec());
    let k = match h.as_deref() { Some(b"vide") => 0, Some(b"soun") => 1, Some(b"tmcd") => 2, _ => return false };
    let x = &tk[k];
    if x.sz.is_empty() { return false }
    let (ts, dm) = {
        let Some(m) = kidm(t, b"mdia") else { return false };
        let delta = kid(m, b"minf").and_then(|a| kid(a, b"stbl")).and_then(|a| kid(a, b"stts")).map_or(0, |s| be32(&s.d[12..]));
        let Some(mh) = kid(m, b"mdhd") else { return false };
        let Some(ts) = mp4::timescale(&mh.d) else { return false };
        let ts = ts as i128;
        let (od, nd) = (mp4::duration(b"mdhd", &mh.d).unwrap_or(0) as i128, x.sz.len() as u64 * delta as u64);
        if delta == 0 { return false }
        if let Some(mh) = kidm(m, b"mdhd") { mp4::set_duration(b"mdhd", &mut mh.d, nd); }
        if let Some(st) = kidm(m, b"minf").and_then(|a| kidm(a, b"stbl")) { fix(st, x, k, base, delta) }
        (ts, nd as i128 - od)
    };
    let dd = dm * mts / ts;
    let mut nt = 0;
    if let Some(h) = kidm(t, b"tkhd") {
        nt = (mp4::duration(b"tkhd", &h.d).unwrap_or(0) as i128 + dd).max(0) as u64;
        mp4::set_duration(b"tkhd", &mut h.d, nt);
    }
    if let Some(e) = kidm(t, b"edts").and_then(|e| kidm(e, b"elst")) { if be32(&e.d[4..]) == 1 { shift_elst(&mut e.d, dd) } }
    *md = (*md).max(nt);
    true
}

fn build(tpl: &B, tk: &[Tk; 3], base: u64) -> Vec<u8> {
    let mut m = tpl.clone();
    let mts = kid(&m, b"mvhd").and_then(|b| mp4::timescale(&b.d)).unwrap_or(1000) as i128;
    let mut md = 0;
    for b in std::mem::take(&mut m.c) {
        let mut b = b;
        if &b.t == b"free" || (&b.t == b"trak" && !trak(&mut b, tk, base, mts, &mut md)) { continue }
        m.c.push(b);
    }
    if let Some(v) = kidm(&mut m, b"mvhd") { mp4::set_duration(b"mvhd", &mut v.d, md); }
    let mut o = vec![];
    ser(&m, &mut o);
    o
}

fn run(a: &[String]) -> R<()> {
    let out = a.get(2).cloned().unwrap_or_else(|| default_out(&a[1], "mp4").to_string_lossy().into_owned());
    if let Err(e) = check_output(&out, &[Path::new(&a[0]), Path::new(&a[1])]) { return bad(&e) }
    let mut f = File::open(&a[1])?;
    let len = f.metadata()?.len();
    qdlog::head(Some(&a[0]), &a[1], len);
    qdlog::step(1, 2, "SCAN");
    let (ftyp, tpl) = read_ref(&a[0])?;
    let mut h = [0u8; 16];
    if read_full(&mut f, 0, &mut h)? < 16 { return bad("DAT too small") }
    let hdr = &h[4..8] == b"mdat";
    let pre = if hdr { 0 } else { 16 }; // DAT không có header mdat -> tự thêm
    let (tk, w) = scan(&mut f, len)?;
    if tk[0].sz.is_empty() { return bad("no video frames found") }
    qdlog::row("Found", &format!("video {} fr{SEP}audio {} fr{SEP}tmcd {}", tk[0].sz.len(), tk[1].sz.len(), tk[2].sz.len()));
    if w > 0 { qdlog::warn(&format!("{w} frames not aligned to NAL, assuming no counter")) }
    qdlog::step(2, 2, "REPAIR");
    let base = ftyp.len() as u64 + build(&tpl, &tk, 0).len() as u64 + pre;
    let moov = build(&tpl, &tk, base);
    let mut o = BufWriter::with_capacity(1 << 20, File::create(&out)?);
    o.write_all(&ftyp)?;
    o.write_all(&moov)?;
    let total = len + pre;
    if hdr {
        if be32(&h) == 1 { set64(&mut h, 8, total) } else { set32(&mut h, 0, total as u32) }
    } else {
        o.write_all(&mp4::mdat_header(len, true))?;
    }
    o.write_all(&h)?;
    copy_range(&mut f, &mut o, 16, len - 16)?;
    o.flush()?;
    qdlog::row("Build", if hdr { "moov rebuilt from reference, mdat header kept" } else { "moov rebuilt from reference, mdat header added" });
    qdlog::saved(&out, 0.0);
    Ok(())
}

fn main() {
    let a: Vec<String> = env::args().skip(1).collect();
    if a.len() < 2 || a.len() > 3 { eprintln!("dat-repair <good.mp4> <bad.dat> [out]"); exit(2) }
    qdlog::run(|| run(&a).map_err(|e| e.to_string()));
}
