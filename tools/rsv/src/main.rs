use memmap2::Mmap;
use qdlog::SEP;
use std::{collections::HashMap, env, fs::File, io::{BufWriter, Write}, path::Path};

type R<T> = Result<T, String>;
fn r32(b: &[u8]) -> u32 { u32::from_be_bytes(b[..4].try_into().unwrap()) }
fn r64(b: &[u8]) -> u64 { u64::from_be_bytes(b[..8].try_into().unwrap()) }
fn w(o: &mut Vec<u8>, v: u32) { o.extend_from_slice(&v.to_be_bytes()) }

#[derive(Clone, Copy)]
struct B { t: [u8; 4], s: usize, p: usize, e: usize }

fn boxes(d: &[u8], mut p: usize, end: usize) -> Vec<B> {
    let mut v = vec![];
    while p + 8 <= end {
        let (mut z, mut h) = (r32(&d[p..]) as usize, 8);
        if z == 1 && p + 16 <= end { z = r64(&d[p + 8..]) as usize; h = 16 } else if z == 0 { z = end - p }
        if z < h { break }
        v.push(B { t: d[p + 4..p + 8].try_into().unwrap(), s: p, p: p + h, e: p.saturating_add(z).min(end) });
        p = p.saturating_add(z);
    }
    v
}
fn sub(d: &[u8], b: B, t: &[u8; 4]) -> Option<B> { boxes(d, b.p, b.e).into_iter().find(|c| &c.t == t) }

fn bx(o: &mut Vec<u8>, t: &[u8; 4], f: impl FnOnce(&mut Vec<u8>)) {
    let s = o.len();
    o.extend_from_slice(&[0; 4]);
    o.extend_from_slice(t);
    f(o);
    let n = (o.len() - s) as u32;
    o[s..s + 4].copy_from_slice(&n.to_be_bytes());
}
fn fb(o: &mut Vec<u8>, t: &[u8; 4], f: impl FnOnce(&mut Vec<u8>)) { bx(o, t, |o| { w(o, 0); f(o) }) }
fn cp(g: &[u8], o: &mut Vec<u8>, b: B) { o.extend_from_slice(&g[b.s..b.e]) }
// sao chép box và ghi đè duration (v0: off0, v1: off1 tính từ payload)
fn cpd(g: &[u8], o: &mut Vec<u8>, b: B, off0: usize, off1: usize, v: u64) {
    let v1 = g[b.p] == 1;
    let s = o.len();
    cp(g, o, b);
    let at = s + b.p - b.s + if v1 { off1 } else { off0 };
    if v1 { o[at..at + 8].copy_from_slice(&v.to_be_bytes()) } else { o[at..at + 4].copy_from_slice(&(v as u32).to_be_bytes()) }
}

struct Bits<'a>(&'a [u8], usize);
impl Bits<'_> {
    fn u(&mut self, n: u32) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | (self.0.get(self.1 >> 3).map_or(0, |b| b >> (7 - (self.1 & 7))) & 1) as u32;
            self.1 += 1
        }
        v
    }
    fn ue(&mut self) -> u32 {
        let mut z = 0;
        while z < 31 && self.u(1) == 0 { z += 1 }
        (1u32 << z) - 1 + self.u(z)
    }
    fn se(&mut self) -> i32 { let k = self.ue(); if k & 1 == 1 { k.div_ceil(2) as i32 } else { -((k / 2) as i32) } }
}
fn unesc(b: &[u8]) -> Vec<u8> {
    let (mut o, mut z) = (Vec::with_capacity(b.len()), 0);
    for &x in b {
        if z >= 2 && x == 3 { z = 0; continue }
        z = if x == 0 { z + 1 } else { 0 };
        o.push(x)
    }
    o
}
// (bit frame_num, bit poc_lsb, frame_mbs_only); None nếu POC type != 0
fn sps(n: &[u8]) -> Option<(u32, u32, bool)> {
    let r = unesc(&n[1..]);
    let mut b = Bits(&r, 0);
    let pf = b.u(8);
    b.u(16);
    b.ue();
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&pf) {
        let c = b.ue();
        if c == 3 { b.u(1); }
        b.ue(); b.ue(); b.u(1);
        if b.u(1) == 1 {
            for i in 0..if c != 3 { 8 } else { 12 } {
                if b.u(1) == 1 {
                    let (mut l, mut x) = (8, 8);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if x != 0 { x = (l + b.se() + 256) % 256 }
                        if x != 0 { l = x }
                    }
                }
            }
        }
    }
    let f = b.ue() + 4;
    if b.ue() != 0 { return None }
    let p = b.ue() + 4;
    b.ue(); b.u(1); b.ue(); b.ue();
    Some((f, p, b.u(1) == 1))
}
fn poclsb(d: &[u8], p: usize, e: usize, s: (u32, u32, bool)) -> i64 {
    let r = unesc(&d[p + 5..(p + 37).min(e)]);
    let mut b = Bits(&r, 0);
    b.ue(); b.ue(); b.ue(); b.u(s.0);
    if !s.2 && b.u(1) == 1 { b.u(1); }
    if d[p + 4] & 31 == 5 { b.ue(); }
    b.u(s.1) as i64
}

struct Fr { s: usize, e: usize, sync: bool, sl: usize, rf: bool, idr: bool }
// một frame = AUD + SEI/SPS/PPS + slice; None nếu thiếu/cụt
fn frame(d: &[u8], p: usize) -> Option<Fr> {
    if p + 6 > d.len() || r32(&d[p..]) != 2 || d[p + 4] & 31 != 9 { return None }
    let (mut q, mut f) = (p + 6, Fr { s: p, e: 0, sync: false, sl: 0, rf: false, idr: false });
    while q + 5 <= d.len() {
        let (n, t) = (r32(&d[q..]) as usize, d[q + 4]);
        let ty = t & 31;
        // sau slice đầu chỉ chấp nhận slice cùng loại (tránh nuốt nhầm audio)
        if n == 0 || n > 8 << 20 || t & 0x80 != 0 || !matches!(ty, 1 | 5 | 6 | 7 | 8) || (f.sl != 0 && t != d[f.sl + 4]) { break }
        if q + 4 + n > d.len() { return None }
        if ty == 1 || ty == 5 {
            if f.sl == 0 { f.sl = q; f.rf = t >> 5 != 0; f.idr = ty == 5 }
            f.sync |= ty == 5
        }
        q += 4 + n;
    }
    if f.sl == 0 { return None }
    f.e = q;
    Some(f)
}
fn next(d: &[u8], from: usize, sig: Option<&[u8]>) -> Option<usize> {
    match sig {
        Some(s) => d[from..].windows(s.len()).position(|x| x == s),
        None => d[from..].windows(6).position(|x| x[..5] == [0, 0, 0, 2, 9] && x[5] & 31 == 16),
    }.map(|i| from + i)
}

struct Tk { b: B, k: u8, ts: u32, dl: u32, ss: u32, co: usize }
fn mm(p: &str) -> R<Mmap> { unsafe { Mmap::map(&File::open(p).map_err(|e| format!("{p}: {e}"))?) }.map_err(|e| e.to_string()) }

fn tabs(n: usize, dl: u32, sz: &[u32], fx: u32, ch: &[(u64, usize)], ss: &[usize], ct: &[u32]) -> Vec<u8> {
    let mut o = vec![];
    fb(&mut o, b"stts", |o| { w(o, 1); w(o, n as u32); w(o, dl) });
    if !ct.is_empty() {
        let mut r: Vec<(u32, u32)> = vec![];
        for &c in ct { match r.last_mut() { Some(l) if l.1 == c => l.0 += 1, _ => r.push((1, c)) } }
        fb(&mut o, b"ctts", |o| { w(o, r.len() as u32); for (a, b) in &r { w(o, *a); w(o, *b) } });
    }
    if !ss.is_empty() { fb(&mut o, b"stss", |o| { w(o, ss.len() as u32); for &i in ss { w(o, i as u32 + 1) } }) }
    let mut r: Vec<(usize, usize)> = vec![];
    for (i, c) in ch.iter().enumerate() { if r.last().map_or(true, |l| l.1 != c.1) { r.push((i + 1, c.1)) } }
    fb(&mut o, b"stsc", |o| { w(o, r.len() as u32); for (a, b) in &r { w(o, *a as u32); w(o, *b as u32); w(o, 1) } });
    fb(&mut o, b"stsz", |o| { w(o, fx); w(o, n as u32); for &s in sz { w(o, s) } });
    fb(&mut o, b"co64", |o| { w(o, ch.len() as u32); for c in ch { o.extend_from_slice(&c.0.to_be_bytes()) } });
    o
}

fn run() -> R<()> {
    let a: Vec<String> = env::args().collect();
    if a.len() < 3 { eprintln!("rsv-repair <good.mp4> <bad.rsv> [out]"); std::process::exit(2) }
    let out = a.get(3).cloned().unwrap_or_else(|| format!("{}_R.mp4", Path::new(&a[2]).with_extension("").display()));
    let (gm, bm) = (mm(&a[1])?, mm(&a[2])?);
    let (g, bd) = (&gm[..], &bm[..]);
    qdlog::head(Some(&a[1]), &a[2], bd.len() as u64);
    qdlog::step(1, 2, "ANALYZE REFERENCE");
    let gb = boxes(g, 0, g.len());
    let moov = *gb.iter().find(|b| &b.t == b"moov").ok_or("good: no moov")?;

    // phân tích file tham chiếu
    let mut tk: Vec<Tk> = vec![];
    for tr in boxes(g, moov.p, moov.e).into_iter().filter(|b| &b.t == b"trak") {
        let f = || -> Option<Tk> {
            let md = sub(g, tr, b"mdia")?;
            let h = sub(g, md, b"hdlr")?;
            let ts = sub(g, md, b"mdhd")?;
            let st = sub(g, sub(g, md, b"minf")?, b"stbl")?;
            let sd = sub(g, st, b"stsd")?;
            let k = match (&g[h.p + 8..h.p + 12], &g[sd.p + 12..sd.p + 16]) { (b"vide", _) => 0, (b"soun", _) => 1, (_, b"rtmd") => 2, _ => return None };
            let sz = sub(g, st, b"stsz")?;
            let ss = match r32(&g[sz.p + 4..]) {
                0 if k == 1 => (u16::from_be_bytes([g[sd.p + 32], g[sd.p + 33]]) * u16::from_be_bytes([g[sd.p + 34], g[sd.p + 35]]) / 8) as u32,
                0 => r32(&g[sz.p + 12..]),
                x => x,
            };
            let co = sub(g, st, b"stco").map(|c| r32(&g[c.p + 8..]) as usize).or_else(|| sub(g, st, b"co64").map(|c| r64(&g[c.p + 8..]) as usize)).unwrap_or(0);
            Some(Tk { b: tr, k, ts: r32(&g[ts.p + if g[ts.p] == 1 { 20 } else { 12 }..]), dl: r32(&g[sub(g, st, b"stts")?.p + 12..]), ss, co })
        };
        if let Some(t) = f() { if !tk.iter().any(|x| x.k == t.k) { tk.push(t) } }
    }
    let get = |k| tk.iter().find(|t| t.k == k);
    let (v, au, rt) = (get(0).ok_or("good: no video track")?, get(1), get(2));
    let sp = (|| {
        let sd = sub(g, sub(g, sub(g, sub(g, v.b, b"mdia")?, b"minf")?, b"stbl")?, b"stsd")?;
        let s = &g[sd.p..sd.e];
        let c = &s[s.windows(4).position(|x| x == b"avcC")? + 4..];
        sps(&c[8..8 + u16::from_be_bytes([c[6], c[7]]) as usize])
    })();
    qdlog::row("Format", &format!("tracks: video{}{}", au.map_or("", |_| " | audio"), rt.map_or("", |_| " | rtmd")));
    let sig = rt.map(|r| &g[r.co..r.co + 8]);
    let rs = rt.map_or(0, |r| r.ss as usize);
    let asz = au.map_or(4, |t| t.ss as usize).max(1);

    // quét file hỏng
    qdlog::step(2, 2, "REPAIR");
    let n = bd.len();
    let top = boxes(bd, 0, n);
    let p0 = if n > 8 && &bd[4..8] == b"ftyp" { top.iter().find(|b| &b.t == b"mdat").map_or(0, |b| b.p) } else { 0 };
    let ps = next(bd, p0, sig).ok_or("bad: no frame data found (rtmd/AUD)")?;
    let (mut p, mut end) = (ps, ps);
    let (mut fr, mut vc, mut ac, mut rc) = (vec![], vec![], vec![], vec![]);
    loop {
        let (r0, mut nb) = (p, 0);
        if let Some(s) = sig {
            while p + rs <= n && &bd[p..p + 8] == s { p += rs; nb += 1 }
            if nb == 0 { break }
        }
        let (v0, mut nf) = (p, 0);
        while sig.is_none() || nf < nb {
            match frame(bd, p) { Some(f) => { p = f.e; fr.push(f); nf += 1 } None => break }
        }
        if nf == 0 { break }
        if sig.is_some() { rc.push((r0, nf)) }
        vc.push((v0, nf));
        end = p;
        if nf < nb { break }
        let nx = next(bd, p, sig).unwrap_or(n);
        let ab = (nx - p) / asz;
        if ab > 0 { ac.push((p, ab)); end = p + ab * asz }
        if nx >= n { break }
        p = nx;
    }
    let nfr = fr.len();
    if nfr == 0 { return Err("bad: no frames found".into()) }
    qdlog::row("Found", &format!("video {nfr} fr{SEP}audio {} fr", ac.iter().map(|c| c.1).sum::<usize>()));
    if end < n { qdlog::row("Skipped", &format!("{} @ 0x{:X} (unparsed tail)", qdlog::size((n - end) as u64), end)) }

    // ctts từ POC (B-frame)
    let (mut ct, mut k) = (vec![], 0usize);
    if let Some(s) = sp {
        let mx = 1i64 << s.1;
        let (mut pm, mut pl, mut poc) = (0, 0, vec![0i64; nfr]);
        for (i, f) in fr.iter().enumerate() {
            let l = poclsb(bd, f.sl, f.e, s);
            if f.idr { pm = 0; pl = 0 }
            let m = if l < pl && pl - l >= mx / 2 { pm + mx } else if l > pl && l - pl > mx / 2 { pm - mx } else { pm };
            poc[i] = m + l;
            if f.rf { pm = m; pl = l }
        }
        let (mut pts, mut st) = (vec![0usize; nfr], 0);
        for i in 1..=nfr {
            if i == nfr || fr[i].idr {
                let mut o: Vec<usize> = (st..i).collect();
                o.sort_by_key(|&j| poc[j]);
                for (r, &j) in o.iter().enumerate() { pts[j] = st + r }
                st = i
            }
        }
        k = (0..nfr).map(|i| i.saturating_sub(pts[i])).max().unwrap();
        if pts.iter().enumerate().any(|(i, &x)| x != i) { ct = (0..nfr).map(|i| (pts[i] + k - i) as u32 * v.dl).collect() }
    }

    // bảng mẫu từng track: (stbl bổ sung, duration media, timescale, edts)
    let base = |x: usize| (x - ps) as u64;
    let hl: usize = gb.iter().take_while(|b| &b.t != b"mdat").filter(|b| &b.t != b"moov").map(|b| b.e - b.s).sum();
    let off = |x: usize| hl as u64 + 16 + base(x);
    let mts = r32(&g[sub(g, moov, b"mvhd").ok_or("good: no mvhd")?.p + if g[sub(g, moov, b"mvhd").unwrap().p] == 1 { 20 } else { 12 }..]) as u64;
    let mut t: HashMap<usize, (Vec<u8>, u64, u64, Option<Vec<u8>>)> = HashMap::new();
    let ch = |c: &[(usize, usize)]| c.iter().map(|&(o, n)| (off(o), n)).collect::<Vec<_>>();
    let ss: Vec<usize> = (0..nfr).filter(|&i| fr[i].sync).collect();
    let sz: Vec<u32> = fr.iter().map(|f| (f.e - f.s) as u32).collect();
    let ed = (k > 0).then(|| {
        let mut o = vec![];
        bx(&mut o, b"edts", |o| fb(o, b"elst", |o| { w(o, 1); w(o, (nfr as u64 * v.dl as u64 * mts / v.ts as u64) as u32); w(o, k as u32 * v.dl); w(o, 0x10000) }));
        o
    });
    let vd = nfr as u64 * v.dl as u64;
    t.insert(v.b.s, (tabs(nfr, v.dl, &sz, 0, &ch(&vc), if ss.len() == nfr { &[] } else { &ss }, &ct), vd, v.ts as u64, ed));
    let mut dur = vd * mts / v.ts as u64;
    if let Some(x) = au {
        let c: usize = ac.iter().map(|c| c.1).sum();
        let d = c as u64 * x.dl as u64;
        t.insert(x.b.s, (tabs(c, x.dl, &[], asz as u32, &ch(&ac), &[], &[]), d, x.ts as u64, None));
        dur = dur.max(d * mts / x.ts as u64);
    }
    if let Some(x) = rt {
        let c: usize = rc.iter().map(|c| c.1).sum();
        let d = c as u64 * x.dl as u64;
        t.insert(x.b.s, (tabs(c, x.dl, &[], rs as u32, &ch(&rc), &[], &[]), d, x.ts as u64, None));
    }

    // moov mới
    const DROP: [&[u8; 4]; 12] = [b"stts", b"ctts", b"stss", b"stsc", b"stsz", b"stz2", b"stco", b"co64", b"sdtp", b"sbgp", b"sgpd", b"cslg"];
    let mut mo = vec![];
    bx(&mut mo, b"moov", |o| {
        for c in boxes(g, moov.p, moov.e) {
            match &c.t {
                b"mvhd" => cpd(g, o, c, 16, 24, dur),
                b"trak" => if let Some((ex, dm, ts, ed)) = t.get(&c.s) {
                    bx(o, b"trak", |o| for c in boxes(g, c.p, c.e) {
                        match &c.t {
                            b"tkhd" => { cpd(g, o, c, 20, 28, dm * mts / ts); if let Some(e) = ed { o.extend_from_slice(e) } }
                            b"edts" => {}
                            b"mdia" => bx(o, b"mdia", |o| for c in boxes(g, c.p, c.e) {
                                match &c.t {
                                    b"mdhd" => cpd(g, o, c, 16, 24, *dm),
                                    b"minf" => bx(o, b"minf", |o| for c in boxes(g, c.p, c.e) {
                                        if &c.t == b"stbl" {
                                            bx(o, b"stbl", |o| {
                                                for c in boxes(g, c.p, c.e) { if !DROP.contains(&&c.t) { cp(g, o, c) } }
                                                o.extend_from_slice(ex)
                                            })
                                        } else { cp(g, o, c) }
                                    }),
                                    _ => cp(g, o, c),
                                }
                            }),
                            _ => cp(g, o, c),
                        }
                    })
                },
                _ => cp(g, o, c),
            }
        }
    });

    let mut f = BufWriter::new(File::create(&out).map_err(|e| format!("{out}: {e}"))?);
    let mut wr = |b: &[u8]| f.write_all(b).map_err(|e| e.to_string());
    for b in gb.iter().take_while(|b| &b.t != b"mdat").filter(|b| &b.t != b"moov") { wr(&g[b.s..b.e])? }
    wr(&[0, 0, 0, 1])?;
    wr(b"mdat")?;
    wr(&(16 + (end - ps) as u64).to_be_bytes())?;
    wr(&bd[ps..end])?;
    wr(&mo)?;
    qdlog::row("Build", &format!("moov rebuilt from reference{}", if k > 0 { format!("{SEP}B-frame shift {k}") } else { String::new() }));
    qdlog::saved(&out, 0.0);
    Ok(())
}

fn main() { qdlog::run(run) }
