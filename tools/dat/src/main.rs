// dat-repair <good.mp4> <bad.dat> [out]
// Dựng lại moov cho DAT (mdat thô của Canon có các khối "repi") từ moov của file tham chiếu.
use std::{env, fs::File, io::{self, BufWriter, Read, Seek, SeekFrom, Write}, path::Path, process::exit};

use qdlog::SEP;

type R<T> = io::Result<T>;
const MAXG: u64 = 256; // khoảng đệm tối đa giữa 2 frame

fn bad<T>(m: &str) -> R<T> { Err(io::Error::new(io::ErrorKind::InvalidData, m)) }
fn be(b: &[u8]) -> u32 { u32::from_be_bytes(b[..4].try_into().unwrap()) }
fn le(b: &[u8]) -> u32 { u32::from_le_bytes(b[..4].try_into().unwrap()) }
fn get(d: &[u8], o: usize, w: usize) -> u64 { d[o..o + w].iter().fold(0, |a, &x| a << 8 | x as u64) }
fn put(d: &mut [u8], o: usize, w: usize, v: u64) { for i in 0..w { d[o + i] = (v >> (8 * (w - 1 - i))) as u8 } }
fn u32s(v: &[u32]) -> Vec<u8> { v.iter().flat_map(|x| x.to_be_bytes()).collect() }

/// Đọc tới khi đầy buf hoặc hết file.
fn rd(f: &mut File, p: u64, b: &mut [u8]) -> R<usize> {
    f.seek(SeekFrom::Start(p))?;
    let mut n = 0;
    while n < b.len() {
        let k = f.read(&mut b[n..])?;
        if k == 0 { break }
        n += k;
    }
    Ok(n)
}

// ---- cây box ----
#[derive(Clone)]
struct B { t: [u8; 4], d: Vec<u8>, c: Vec<B> }

fn cont(t: &[u8; 4]) -> bool { matches!(t, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts") }

fn parse(b: &[u8]) -> Vec<B> {
    let (mut o, mut v) = (0, vec![]);
    while o + 8 <= b.len() {
        let (mut s, mut h) = (be(&b[o..]) as usize, 8);
        if s == 1 && o + 16 <= b.len() { s = u64::from_be_bytes(b[o + 8..o + 16].try_into().unwrap()) as usize; h = 16 }
        else if s == 0 { s = b.len() - o }
        if s < h || o + s > b.len() { break }
        let t: [u8; 4] = b[o + 4..o + 8].try_into().unwrap();
        let p = &b[o + h..o + s];
        v.push(if cont(&t) { B { t, d: vec![], c: parse(p) } } else { B { t, d: p.to_vec(), c: vec![] } });
        o += s;
    }
    v
}

fn ser(b: &B, o: &mut Vec<u8>) {
    let s = o.len();
    o.extend_from_slice(&[0; 4]);
    o.extend_from_slice(&b.t);
    o.extend_from_slice(&b.d);
    for c in &b.c { ser(c, o) }
    let n = (o.len() - s) as u32;
    o[s..s + 4].copy_from_slice(&n.to_be_bytes());
}

fn kid<'a>(b: &'a B, t: &[u8; 4]) -> Option<&'a B> { b.c.iter().find(|x| &x.t == t) }
fn kidm<'a>(b: &'a mut B, t: &[u8; 4]) -> Option<&'a mut B> { b.c.iter_mut().find(|x| &x.t == t) }

fn read_ref(p: &str) -> R<(Vec<u8>, B)> {
    let mut f = File::open(p)?;
    let len = f.metadata()?.len();
    let (mut o, mut ftyp, mut moov) = (0u64, None, None);
    while o + 8 <= len {
        let mut h = [0u8; 16];
        let n = rd(&mut f, o, &mut h)?;
        let (mut s, mut hl) = (be(&h) as u64, 8);
        if s == 1 && n == 16 { s = u64::from_be_bytes(h[8..16].try_into().unwrap()); hl = 16 }
        else if s == 0 { s = len - o }
        if s < hl || o + s > len { break }
        if matches!(&h[4..8], b"ftyp" | b"moov") {
            let mut v = vec![0; (s - hl) as usize];
            rd(&mut f, o + hl, &mut v)?;
            if &h[4..8] == b"ftyp" {
                ftyp = Some([&(s as u32).to_be_bytes()[..], b"ftyp", &v].concat());
            } else {
                moov = Some(B { t: *b"moov", d: vec![], c: parse(&v) });
            }
        }
        o += s;
    }
    match (ftyp, moov) { (Some(a), Some(b)) => Ok((a, b)), _ => bad("reference has no ftyp/moov") }
}

// ---- quét DAT ----
#[derive(Default)]
struct Tk { off: Vec<u64>, sz: Vec<u32>, cn: Vec<u32>, key: Vec<bool> } // video: 1 chunk/frame

fn find_repi(f: &mut File, mut p: u64, len: u64) -> R<Option<u64>> {
    let mut b = vec![0u8; 1 << 14];
    while p + 20 <= len {
        let n = rd(f, p, &mut b)?;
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
        if p + s + 5 > len || rd(f, p + s, &mut h)? < 5 { return Ok(None) }
        let l = be(&h) as u64;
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
        if rd(f, o, &mut h)? < 20 { break }
        let (l, sz, n) = ((le(&h[4..]) & 0xff_ffff) as u64, le(&h[12..]), le(&h[16..]) as usize);
        if n > 1 << 20 || (sz == 0 && l != 20 + 4 * n as u64) { p = find_repi(f, o + 4, len)?; continue }
        let tab: Vec<u32> = if sz == 0 {
            let mut b = vec![0u8; 4 * n];
            rd(f, o + 20, &mut b)?;
            b.chunks_exact(4).map(le).collect()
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
fn dpos(t: &[u8; 4], v: u8) -> (usize, usize) {
    let l = v == 1;
    match t { b"tkhd" => if l { (28, 8) } else { (20, 4) }, b"elst" => if l { (8, 8) } else { (8, 4) }, _ => if l { (24, 8) } else { (16, 4) } }
}
fn dget(b: &B) -> u64 { let (o, w) = dpos(&b.t, b.d[0]); get(&b.d, o, w) }
fn shift(b: &mut B, d: i128) -> u64 {
    let (o, w) = dpos(&b.t, b.d[0]);
    let v = (get(&b.d, o, w) as i128 + d).max(0) as u64;
    put(&mut b.d, o, w, v);
    v
}

fn fix(s: &mut B, x: &Tk, k: usize, base: u64, delta: u32) {
    let n = x.sz.len() as u32;
    // ctts/sdtp: lặp mẫu GOP đầu tiên của REF
    let ks: Vec<u32> = kid(s, b"stss").map_or(vec![], |c| c.d[8..].chunks_exact(4).map(be).collect());
    let per = if ks.len() > 1 { (ks[1] - ks[0]) as usize } else { usize::MAX };
    let pc: Option<Vec<u32>> = kid(s, b"ctts").map(|c| {
        let mut v = vec![];
        for e in c.d[8..].chunks_exact(8) { v.extend(std::iter::repeat(be(&e[4..])).take(be(e) as usize)) }
        v.truncate(per);
        v
    }).filter(|p| !p.is_empty());
    let pd: Option<Vec<u8>> = kid(s, b"sdtp").map(|c| c.d[4..].iter().take(per).copied().collect()).filter(|p: &Vec<u8>| !p.is_empty());
    let gi: Vec<usize> = { let mut g = 0; x.key.iter().map(|&k| { if k { g = 0 } g += 1; g - 1 }).collect() };
    for c in &mut s.c {
        let t = c.t;
        let nd = match &t {
            b"stts" => Some([vec![0; 4], u32s(&[1, n, delta])].concat()),
            b"stss" if k == 0 => {
                let kv: Vec<u32> = x.key.iter().enumerate().filter(|e| *e.1).map(|e| e.0 as u32 + 1).collect();
                Some([vec![0; 4], u32s(&[kv.len() as u32]), u32s(&kv)].concat())
            }
            b"ctts" if k == 0 && pc.is_some() => {
                let p = pc.as_ref().unwrap();
                let mut e: Vec<(u32, u32)> = vec![];
                for &g in &gi {
                    let v = p[g % p.len()];
                    match e.last_mut() { Some(l) if l.1 == v => l.0 += 1, _ => e.push((1, v)) }
                }
                let f: Vec<u32> = e.iter().flat_map(|a| [a.0, a.1]).collect();
                Some([c.d[..4].to_vec(), u32s(&[e.len() as u32]), u32s(&f)].concat())
            }
            b"sdtp" if k == 0 && pd.is_some() => {
                let p = pd.as_ref().unwrap();
                Some([c.d[..4].to_vec(), gi.iter().map(|&g| p[g % p.len()]).collect()].concat())
            }
            b"stsc" => {
                let mut e: Vec<[u32; 3]> = vec![];
                for (i, &v) in x.cn.iter().enumerate() { if e.last().map_or(true, |l| l[1] != v) { e.push([i as u32 + 1, v, 1]) } }
                Some([vec![0; 4], u32s(&[e.len() as u32]), u32s(&e.concat())].concat())
            }
            b"stsz" => Some(if x.sz.iter().all(|&v| v == x.sz[0]) { [vec![0; 4], u32s(&[x.sz[0], n])].concat() }
                else { [vec![0; 4], u32s(&[0, n]), u32s(&x.sz)].concat() }),
            b"stco" | b"co64" => {
                c.t = *b"co64";
                let mut v = [vec![0; 4], u32s(&[x.off.len() as u32])].concat();
                for &o in &x.off { v.extend((o + base).to_be_bytes()) }
                Some(v)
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
        let delta = kid(m, b"minf").and_then(|a| kid(a, b"stbl")).and_then(|a| kid(a, b"stts")).map_or(0, |s| be(&s.d[12..]));
        let Some(mh) = kid(m, b"mdhd") else { return false };
        let ts = get(&mh.d, if mh.d[0] == 1 { 20 } else { 12 }, 4) as i128;
        let (od, nd) = (dget(mh) as i128, x.sz.len() as u64 * delta as u64);
        if delta == 0 { return false }
        if let Some(mh) = kidm(m, b"mdhd") { let (o, w) = dpos(b"mdhd", mh.d[0]); put(&mut mh.d, o, w, nd) }
        if let Some(st) = kidm(m, b"minf").and_then(|a| kidm(a, b"stbl")) { fix(st, x, k, base, delta) }
        (ts, nd as i128 - od)
    };
    let dd = dm * mts / ts;
    let mut nt = 0;
    if let Some(h) = kidm(t, b"tkhd") { nt = shift(h, dd) }
    if let Some(e) = kidm(t, b"edts").and_then(|e| kidm(e, b"elst")) { if be(&e.d[4..]) == 1 { shift(e, dd); } }
    *md = (*md).max(nt);
    true
}

fn build(tpl: &B, tk: &[Tk; 3], base: u64) -> Vec<u8> {
    let mut m = tpl.clone();
    let mts = kid(&m, b"mvhd").map_or(1000, |b| get(&b.d, if b.d[0] == 1 { 20 } else { 12 }, 4)) as i128;
    let mut md = 0;
    for b in std::mem::take(&mut m.c) {
        let mut b = b;
        if &b.t == b"free" || (&b.t == b"trak" && !trak(&mut b, tk, base, mts, &mut md)) { continue }
        m.c.push(b);
    }
    if let Some(v) = kidm(&mut m, b"mvhd") { let (o, w) = dpos(b"mvhd", v.d[0]); put(&mut v.d, o, w, md) }
    let mut o = vec![];
    ser(&m, &mut o);
    o
}

fn run(a: &[String]) -> R<()> {
    let out = a.get(2).cloned().unwrap_or_else(|| {
        let p = Path::new(&a[1]);
        p.with_file_name(format!("{}_R.mp4", p.file_stem().unwrap().to_string_lossy())).to_string_lossy().into_owned()
    });
    let mut f = File::open(&a[1])?;
    let len = f.metadata()?.len();
    qdlog::head(Some(&a[0]), &a[1], len);
    qdlog::step(1, 2, "SCAN");
    let (ftyp, tpl) = read_ref(&a[0])?;
    let mut h = [0u8; 16];
    if rd(&mut f, 0, &mut h)? < 16 { return bad("DAT too small") }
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
        if be(&h) == 1 { h[8..16].copy_from_slice(&total.to_be_bytes()) } else { h[..4].copy_from_slice(&(total as u32).to_be_bytes()) }
    } else {
        o.write_all(&[&1u32.to_be_bytes()[..], &b"mdat"[..], &total.to_be_bytes()[..]].concat())?;
    }
    o.write_all(&h)?;
    f.seek(SeekFrom::Start(16))?;
    io::copy(&mut f, &mut o)?;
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
