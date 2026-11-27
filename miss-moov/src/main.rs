//! miss-moov: khôi phục file MP4 bị hỏng (mất ftyp/moov hoặc bị cắt cụt)
//! bằng một file MP4 tham chiếu quay cùng thiết bị / cùng cấu hình.
//!
//! Cách dùng:  miss-moov <good.mp4> <bad.mp4> [out]
//! Mặc định out = <tên file hỏng bỏ đuôi>_R.mp4 (cùng thư mục với file hỏng).
//!
//! Nguyên lý (giống untrunc, rút gọn):
//!  1. Lấy từ file tham chiếu: ftyp, moov mẫu (stsd/avcC/esds, timescale, độ dài
//!     khung audio CBR, kiểu chunk...).
//!  2. Tìm hộp `mdat` của file hỏng (theo header, hoặc quét chữ ký `mdat`, hoặc
//!     quét cấu trúc mẫu nếu cả header mdat cũng mất).
//!  3. Duyệt dữ liệu mdat: video H.264 nhận biết bằng NAL có tiền tố độ dài,
//!     video MPEG-4 Part 2 (mp4v) bằng start code VOP (00 00 01 B6) + chữ ký khung audio CBR (vd. AMR),
//!     audio AAC: khung cố định (CBR) lấy từ file tham chiếu, hoặc VBR: tách biên khung
//!     bằng DP (mặt nạ bit đầu khung học từ tham chiếu + kiểm tra END của AAC).
//!  4. Dựng lại stts/stss/stsc/stsz/stco(co64) + cập nhật thời lượng, ghép moov mới.

use std::cell::RefCell;
use std::env;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process;

type Res<T> = Result<T, String>;

// ───────────────────────── tiện ích byte ─────────────────────────

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn be64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_be_bytes(a)
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(be32)
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(be64)
}
fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}
fn p64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_be_bytes());
}
fn mk(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(payload.len() + 8);
    p32(&mut v, (payload.len() + 8) as u32);
    v.extend_from_slice(typ);
    v.extend_from_slice(payload);
    v
}

// ───────────────────────── đọc file theo vị trí ─────────────────────────

struct Src {
    f: RefCell<File>,
    len: u64,
}

impl Src {
    fn open(path: &str) -> Res<Src> {
        let f = File::open(path).map_err(|e| format!("Không mở được '{}': {}", path, e))?;
        let len = f.metadata().map_err(|e| e.to_string())?.len();
        Ok(Src { f: RefCell::new(f), len })
    }
    fn read_at(&self, pos: u64, buf: &mut [u8]) -> bool {
        match pos.checked_add(buf.len() as u64) {
            Some(e) if e <= self.len => {}
            _ => return false,
        }
        let mut f = self.f.borrow_mut();
        f.seek(SeekFrom::Start(pos)).is_ok() && f.read_exact(buf).is_ok()
    }
    fn vec_at(&self, pos: u64, n: usize) -> Option<Vec<u8>> {
        let mut v = vec![0u8; n];
        if self.read_at(pos, &mut v) {
            Some(v)
        } else {
            None
        }
    }
    fn byte(&self, pos: u64) -> Option<u8> {
        let mut b = [0u8; 1];
        if self.read_at(pos, &mut b) {
            Some(b[0])
        } else {
            None
        }
    }
}

// ───────────────────────── phân tích box ─────────────────────────

struct BoxRef<'a> {
    typ: [u8; 4],
    payload: &'a [u8],
}

fn parse_boxes(d: &[u8]) -> Vec<BoxRef<'_>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p + 8 <= d.len() {
        let mut size = be32(&d[p..]) as u64;
        let typ = [d[p + 4], d[p + 5], d[p + 6], d[p + 7]];
        let mut hdr = 8usize;
        if size == 1 {
            if p + 16 > d.len() {
                break;
            }
            size = be64(&d[p + 8..]);
            hdr = 16;
        } else if size == 0 {
            size = (d.len() - p) as u64;
        }
        if size < hdr as u64 || p as u64 + size > d.len() as u64 {
            break;
        }
        out.push(BoxRef { typ, payload: &d[p + hdr..p + size as usize] });
        p += size as usize;
    }
    out
}

fn find<'a>(bs: &[BoxRef<'a>], t: &[u8; 4]) -> Option<&'a [u8]> {
    bs.iter().find(|b| &b.typ == t).map(|b| b.payload)
}

struct TopBox {
    typ: [u8; 4],
    start: u64,
    size: u64,
    hdr: u64,
}

fn top_boxes(src: &Src) -> Vec<TopBox> {
    let mut v = Vec::new();
    let mut pos = 0u64;
    while pos + 8 <= src.len {
        let mut h = [0u8; 16];
        let n = if pos + 16 <= src.len { 16 } else { 8 };
        if !src.read_at(pos, &mut h[..n]) {
            break;
        }
        let mut size = be32(&h) as u64;
        let typ = [h[4], h[5], h[6], h[7]];
        let mut hdr = 8u64;
        if size == 1 {
            if n < 16 {
                break;
            }
            size = be64(&h[8..]);
            hdr = 16;
        } else if size == 0 {
            size = src.len - pos;
        }
        if size < hdr || pos + size > src.len {
            break;
        }
        v.push(TopBox { typ, start: pos, size, hdr });
        pos += size;
    }
    v
}

// ───────────────────────── phân tích file tham chiếu ─────────────────────────

/// Audio VBR: khoảng/giá trị phổ biến của kích thước khung và mặt nạ bit hằng số của 2 byte đầu khung.
#[derive(Clone, Copy)]
struct Vb {
    lo: usize,
    hi: usize,
    mode: usize,
    m: [u8; 2],
    v: [u8; 2],
    aac: bool,
}

/// Mẫu kích thước cố định của track phụ (vd. text) xen kẽ trong mdat.
#[derive(Clone, Copy)]
struct Fx {
    size: u32,
    m: [u8; 2],
    v: [u8; 2],
}

struct RefTrack {
    kind: [u8; 4],
    media_ts: u32,
    count: u64,
    dur: u64,
    stsd: Vec<u8>,
    const_size: u32,
    len_size: usize,
    top3: [bool; 8],
    co64: bool,
    codec: [u8; 4],
    vb: Option<Vb>,
    fx: Option<Fx>,
    sig: Vec<(u16, u8)>,
}

struct RefInfo {
    ftyp: Vec<u8>,
    moov: Vec<u8>,
    movie_ts: u32,
    vide: RefTrack,
    soun: Option<RefTrack>,
    fx: Vec<Fx>,
}

/// Offset từng mẫu, suy ra từ stsc/stco(co64) và danh sách kích thước.
fn sample_offs(stbl: &[BoxRef<'_>], sizes: &[u32]) -> Option<Vec<u64>> {
    let stsc = find(stbl, b"stsc")?;
    let (c64, co) = match find(stbl, b"co64") {
        Some(c) => (true, c),
        None => (false, find(stbl, b"stco")?),
    };
    let (nc, ns) = (u32_at(co, 4)? as usize, u32_at(stsc, 4)? as usize);
    let (mut out, mut j) = (Vec::with_capacity(sizes.len()), 0usize);
    for c in 0..nc {
        while j + 1 < ns && (u32_at(stsc, 8 + 12 * (j + 1))? as usize) <= c + 1 {
            j += 1;
        }
        let mut off = if c64 { u64_at(co, 8 + 8 * c)? } else { u32_at(co, 8 + 4 * c)? as u64 };
        for _ in 0..u32_at(stsc, 12 + 12 * j)? {
            if out.len() >= sizes.len() {
                return Some(out);
            }
            out.push(off);
            off += sizes[out.len() - 1] as u64;
        }
    }
    Some(out)
}

/// Mặt nạ bit hằng số (m) và giá trị (v) của 2 byte đầu qua các mẫu.
fn learn_heads(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32], only: Option<u32>) -> Option<([u8; 2], [u8; 2])> {
    let (mut m, mut v, mut first) = ([0xFFu8; 2], [0u8; 2], true);
    for (&off, &sz) in sample_offs(stbl, sizes)?.iter().zip(sizes) {
        let mut h = [0u8; 2];
        if only.map_or(true, |o| sz == o) && src.read_at(off, &mut h) {
            if first {
                v = h;
                first = false;
            }
            for t in 0..2 {
                m[t] &= !(h[t] ^ v[t]);
            }
        }
    }
    if first || m[0].count_ones() + m[1].count_ones() < 10 {
        None
    } else {
        Some((m, v))
    }
}

/// Audio CBR: các vị trí byte (trong mẫu) có giá trị không đổi ở mọi mẫu tham chiếu (vd. AMR: 0x3C mỗi 32 byte).
fn learn_sig(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32]) -> Option<Vec<(u16, u8)>> {
    let n = *sizes.first()? as usize;
    if n == 0 || n > 4096 {
        return None;
    }
    let mut it = sample_offs(stbl, sizes)?.into_iter().take(512).filter_map(|o| src.vec_at(o, n));
    let first = it.next()?;
    let mut keep = vec![true; n];
    for b in it {
        for j in 0..n {
            keep[j] &= b[j] == first[j];
        }
    }
    Some((0..n).filter(|&j| keep[j]).take(32).map(|j| (j as u16, first[j])).collect())
}

fn learn_vbr(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32], codec: &[u8; 4]) -> Option<Vb> {
    let (m, v) = learn_heads(src, stbl, sizes, None)?;
    let mut s = sizes.to_vec();
    s.sort_unstable();
    let (mut mode, mut best, mut run) = (s[0], 0, 0);
    for (t, &x) in s.iter().enumerate() {
        run = if t > 0 && x == s[t - 1] { run + 1 } else { 1 };
        if run > best {
            best = run;
            mode = x;
        }
    }
    Some(Vb { lo: (s[0] as usize * 3 / 4).max(8), hi: s[s.len() - 1] as usize * 3 / 2, mode: mode as usize, m, v, aac: codec == b"mp4a" })
}

fn parse_ref_track(src: &Src, trak: &[u8]) -> Option<RefTrack> {
    let tb = parse_boxes(trak);
    let mdia = parse_boxes(find(&tb, b"mdia")?);
    let hdlr = find(&mdia, b"hdlr")?;
    if hdlr.len() < 12 {
        return None;
    }
    let kind = [hdlr[8], hdlr[9], hdlr[10], hdlr[11]];
    let mdhd = find(&mdia, b"mdhd")?;
    let media_ts = if *mdhd.first()? == 0 { u32_at(mdhd, 12)? } else { u32_at(mdhd, 20)? };
    let minf = parse_boxes(find(&mdia, b"minf")?);
    let stbl = parse_boxes(find(&minf, b"stbl")?);

    // stts: tổng số mẫu & tổng thời lượng
    let stts = find(&stbl, b"stts")?;
    let n = u32_at(stts, 4)? as usize;
    let (mut count, mut dur) = (0u64, 0u64);
    for i in 0..n {
        let c = u32_at(stts, 8 + 8 * i)? as u64;
        let d = u32_at(stts, 12 + 8 * i)? as u64;
        count += c;
        dur += c * d;
    }

    // stsz: kích thước cố định?
    let stsz = find(&stbl, b"stsz")?;
    let mut const_size = u32_at(stsz, 4)?;
    let sn = u32_at(stsz, 8)? as usize;
    if const_size == 0 && sn > 0 {
        let first = u32_at(stsz, 12)?;
        let mut same = true;
        for i in 1..sn {
            if u32_at(stsz, 12 + 4 * i)? != first {
                same = false;
                break;
            }
        }
        if same {
            const_size = first;
        }
    }

    let stsd = find(&stbl, b"stsd")?.to_vec();
    let codec = if stsd.len() >= 16 { [stsd[12], stsd[13], stsd[14], stsd[15]] } else { [0; 4] };
    let mut len_size = 4usize;
    if let Some(i) = stsd.windows(4).position(|w| w == b"avcC") {
        if let Some(b) = stsd.get(i + 8) {
            len_size = ((*b & 3) + 1) as usize;
        }
    }

    // audio: học "3 bit đầu" của byte đầu mỗi khung từ chunk đầu tiên
    let co64 = find(&stbl, b"co64").is_some();
    let mut top3 = [false; 8];
    if &kind == b"soun" && const_size != 0 {
        let off0 = if co64 {
            u64_at(find(&stbl, b"co64")?, 8)?
        } else {
            u32_at(find(&stbl, b"stco")?, 8)? as u64
        };
        let spc = u32_at(find(&stbl, b"stsc")?, 12)? as u64;
        for i in 0..spc.min(64) {
            if let Some(b) = src.byte(off0 + i * const_size as u64) {
                top3[(b >> 5) as usize] = true;
            }
        }
    }
    // audio VBR / track phụ cỡ cố định (text...): học mặt nạ bit 2 byte đầu mẫu
    let k = sn.min(8192);
    let sizes: Option<Vec<u32>> = if const_size != 0 {
        Some(vec![const_size; k])
    } else {
        (0..k).map(|i| u32_at(stsz, 12 + 4 * i)).collect()
    };
    let sig = match (&sizes, &kind == b"soun" && const_size != 0) {
        (Some(sz), true) => learn_sig(src, &stbl, sz).unwrap_or_default(),
        _ => Vec::new(),
    };
    let (mut vb, mut fx) = (None, None);
    if let (Some(sz), true) = (&sizes, k > 1) {
        if &kind == b"soun" && const_size == 0 {
            vb = learn_vbr(src, &stbl, sz, &codec);
        } else if &kind != b"vide" && &kind != b"soun" {
            // cỡ mẫu phổ biến nhất (phải lặp lại ít nhất 2 lần)
            let mut srt = sz.clone();
            srt.sort_unstable();
            let (mut mode, mut best, mut run) = (0u32, 0usize, 0usize);
            for (t, &x) in srt.iter().enumerate() {
                run = if t > 0 && x == srt[t - 1] { run + 1 } else { 1 };
                if run > best {
                    best = run;
                    mode = x;
                }
            }
            if best >= 2 && mode > 0 {
                fx = learn_heads(src, &stbl, sz, Some(mode))
                    .filter(|(m, _)| m[0].count_ones() + m[1].count_ones() >= 12)
                    .map(|(m, v)| Fx { size: mode, m, v });
            }
        }
    }
    Some(RefTrack { kind, media_ts, count, dur, stsd, const_size, len_size, top3, co64, codec, vb, fx, sig })
}

fn analyze_ref(src: &Src) -> Res<RefInfo> {
    let tops = top_boxes(src);
    let ftyp_b = tops.iter().find(|t| &t.typ == b"ftyp").ok_or("File tham chiếu không có ftyp")?;
    let moov_b = tops.iter().find(|t| &t.typ == b"moov").ok_or("File tham chiếu không có moov")?;
    let ftyp = src.vec_at(ftyp_b.start, ftyp_b.size as usize).ok_or("Không đọc được ftyp của file tham chiếu")?;
    let moov = src
        .vec_at(moov_b.start + moov_b.hdr, (moov_b.size - moov_b.hdr) as usize)
        .ok_or("Không đọc được moov của file tham chiếu")?;

    let mb = parse_boxes(&moov);
    let mvhd = find(&mb, b"mvhd").ok_or("File tham chiếu thiếu mvhd")?;
    let ts = if mvhd.first() == Some(&0) { u32_at(mvhd, 12) } else { u32_at(mvhd, 20) };
    let movie_ts = ts.ok_or("mvhd tham chiếu lỗi")?;

    let mut vide: Option<RefTrack> = None;
    let mut soun: Option<RefTrack> = None;
    let mut fx: Vec<Fx> = Vec::new();
    for b in &mb {
        if &b.typ == b"trak" {
            if let Some(t) = parse_ref_track(src, b.payload) {
                if &t.kind == b"vide" && vide.is_none() {
                    vide = Some(t);
                } else if &t.kind == b"soun" && soun.is_none() {
                    soun = Some(t);
                } else if let Some(f) = t.fx {
                    fx.push(f);
                }
            }
        }
    }
    let mut vide = vide.ok_or("File tham chiếu không có track video")?;
    if !matches!(&vide.codec, b"avc1" | b"avc3" | b"mp4v") {
        return Err(format!(
            "Chỉ hỗ trợ video H.264 (avc1/avc3) và MPEG-4 Part 2 (mp4v), file tham chiếu dùng '{}'",
            String::from_utf8_lossy(&vide.codec)
        ));
    }
    if vide.count == 0 {
        return Err("Track video tham chiếu không có mẫu nào".into());
    }
    vide.len_size = vide.len_size.clamp(1, 4);
    if let Some(a) = &soun {
        if a.count == 0 {
            soun = None;
        } else if a.const_size == 0 && a.vb.is_none() {
            return Err("Audio VBR của file tham chiếu: không học được cấu trúc đầu khung".into());
        } else if &vide.codec == b"mp4v" && (a.const_size == 0 || a.sig.len() < 3) {
            return Err("mp4v: chỉ hỗ trợ audio CBR có đầu khung nhận biết được (vd. AMR), hoặc không có audio".into());
        }
    }
    Ok(RefInfo { ftyp, moov, movie_ts, vide, soun, fx })
}

// ───────────────────────── quét mdat ─────────────────────────

struct Cfg {
    len_size: usize,
    asz: u64,
    top3: [bool; 8],
    vb: Option<Vb>,
    fx: Vec<Fx>,
    mp4v: bool,
    sig: Vec<(u16, u8)>,
}

#[derive(Clone, Copy)]
enum Nal {
    Ok { len: u64, typ: u8, fm0: bool },
    Trunc { typ: u8, fm0: bool },
    Bad,
}

fn nal_at(src: &Src, p: u64, end: u64, cfg: &Cfg) -> Nal {
    if cfg.mp4v {
        return Nal::Bad;
    }
    let l = cfg.len_size;
    if p + l as u64 + 1 > end {
        return Nal::Bad;
    }
    let rem = end - p;
    let want = if rem < (l + 2) as u64 { rem as usize } else { l + 2 };
    let mut buf = [0u8; 8];
    if !src.read_at(p, &mut buf[..want]) {
        return Nal::Bad;
    }
    let mut len = 0u64;
    for b in buf.iter().take(l) {
        len = (len << 8) | *b as u64;
    }
    let h = buf[l];
    if h & 0x80 != 0 {
        return Nal::Bad;
    }
    let typ = h & 31;
    let ri = (h >> 5) & 3;
    let ok = match typ {
        1 => true,
        5 | 7 | 8 => ri != 0,
        6 | 9 => ri == 0,
        _ => false,
    };
    if !ok || len == 0 || len > 256 * 1024 * 1024 {
        return Nal::Bad;
    }
    let fm0 = (typ == 1 || typ == 5) && want > l + 1 && buf[l + 1] & 0x80 != 0;
    if p + l as u64 + len > end {
        Nal::Trunc { typ, fm0 }
    } else {
        Nal::Ok { len, typ, fm0 }
    }
}

fn plaus0(src: &Src, cfg: &Cfg, q: u64, end: u64) -> bool {
    if q + cfg.len_size as u64 + 2 > end {
        return true;
    }
    if !matches!(nal_at(src, q, end, cfg), Nal::Bad) || (cfg.mp4v && vhead(src, q, end).is_some()) {
        return true;
    }
    if let Some(v) = &cfg.vb {
        let mut h = [0u8; 2];
        if src.read_at(q, &mut h) && head_ok(v, &h) {
            return true;
        }
    }
    match src.byte(q) {
        Some(b) => cfg.top3[(b >> 5) as usize],
        None => false,
    }
}

// ── video MPEG-4 Part 2 ──

/// Start code đầu khung mp4v tại p (B0 = VOS, B3 = GOP, B6 = VOP): trả về byte mã.
fn vhead(src: &Src, p: u64, end: u64) -> Option<u8> {
    let mut h = [0u8; 4];
    (p + 4 <= end && src.read_at(p, &mut h) && h[..3] == [0, 0, 1] && matches!(h[3], 0xB0 | 0xB3 | 0xB6)).then(|| h[3])
}

fn sg(sig: &[(u16, u8)], b: &[u8]) -> bool {
    sig.iter().all(|&(j, v)| b.get(j as usize) == Some(&v))
}

/// Khung mp4v bắt đầu tại p: (độ dài, keyframe). Khung kết thúc ở start code VOP kế tiếp, trừ đoạn audio CBR
/// (khớp chữ ký, căn theo biên mẫu) đứng ngay trước nó. Hết dữ liệu mà không có start code kế: chỉ chấp nhận khi
/// tìm thấy đoạn audio ở cuối, nếu không khung bị cắt dở -> None.
fn vop(src: &Src, cfg: &Cfg, p: u64, end: u64) -> Option<(u64, bool)> {
    vhead(src, p, end)?;
    let ik = |q: u64| src.byte(q + 4).map_or(false, |b| b >> 6 == 0); // vop_coding_type == I
    let (mut seen, mut key) = (src.byte(p + 3) == Some(0xB6), false);
    if seen {
        key = ik(p);
    }
    let (mut o, mut q) = (p + 4, end);
    let mut buf = vec![0u8; 1 << 16];
    'w: while o + 4 <= end {
        let n = (end - o).min(buf.len() as u64) as usize;
        if !src.read_at(o, &mut buf[..n]) {
            return None;
        }
        for i in 0..n.saturating_sub(3) {
            if buf[i + 2] == 1 && buf[i] == 0 && buf[i + 1] == 0 && matches!(buf[i + 3], 0xB0 | 0xB3 | 0xB6) {
                if !seen && buf[i + 3] == 0xB6 {
                    (seen, key) = (true, ik(o + i as u64));
                } else if seen {
                    q = o + i as u64;
                    break 'w;
                }
            }
        }
        if n < buf.len() {
            break;
        }
        o += n as u64 - 3;
    }
    if !seen || q - p > 1 << 26 {
        return None;
    }
    let d = src.vec_at(p, (q - p) as usize)?;
    let (cs, l) = (cfg.asz as usize, d.len());
    let e = if cs == 0 || cfg.sig.is_empty() {
        if q == end { return None } else { l }
    } else if q == end {
        (8..=l.checked_sub(cs)?).find(|&s| d[s..].chunks_exact(cs).all(|c| sg(&cfg.sig, c)))?
    } else {
        let mut e = l;
        while e >= 8 + cs && sg(&cfg.sig, &d[e - cs..e]) {
            e -= cs;
        }
        e
    };
    Some((e as u64, key))
}

/// Tại q có thể là NAL / khung audio, hoặc mẫu track phụ rồi tới NAL / khung audio.
fn plausible(src: &Src, cfg: &Cfg, q: u64, end: u64) -> bool {
    plaus0(src, cfg, q, end) || skip_fx(src, cfg, q, end).map_or(false, |r| plaus0(src, cfg, r, end))
}

/// Nếu tại p là mẫu track phụ đã học từ tham chiếu thì trả về vị trí ngay sau nó.
fn skip_fx(src: &Src, cfg: &Cfg, p: u64, end: u64) -> Option<u64> {
    if cfg.fx.is_empty() {
        return None;
    }
    let mut h = [0u8; 2];
    if !src.read_at(p, &mut h) {
        return None;
    }
    cfg.fx
        .iter()
        .find(|f| (h[0] ^ f.v[0]) & f.m[0] == 0 && (h[1] ^ f.v[1]) & f.m[1] == 0 && p + f.size as u64 <= end)
        .map(|f| p + f.size as u64)
}

// ── audio VBR ──

fn head_ok(v: &Vb, h: &[u8]) -> bool {
    h.len() >= 2 && (h[0] ^ v.v[0]) & v.m[0] == 0 && (h[1] ^ v.v[1]) & v.m[1] == 0
}

/// Khung AAC kết thúc bằng phần tử END (3 bit 111) rồi đệm 0 tới biên byte: kiểm tra tại biên q.
fn aac_end(d: &[u8], q: usize) -> bool {
    let b = d[q - 1];
    b != 0 && ((((d[q - 2] as u16) << 8 | b as u16) >> b.trailing_zeros()) & 7) == 7
}

/// Tối đa 3 NAL liên tiếp từ q; NAL đầu phải hợp lệ trọn vẹn (loại điểm kết thúc giả).
fn chain_ok(src: &Src, cfg: &Cfg, mut q: u64, end: u64) -> bool {
    for c in 0..3 {
        if q + cfg.len_size as u64 + 2 > end {
            return true;
        }
        match nal_at(src, q, end, cfg) {
            Nal::Ok { len, .. } => q += cfg.len_size as u64 + len,
            Nal::Trunc { .. } => return c > 0,
            Nal::Bad => return c > 0 && plausible(src, cfg, q, end),
        }
    }
    true
}

/// Đoạn khung audio VBR liên tiếp bắt đầu tại p. Điểm cuối đoạn = chỗ bắt đầu NAL video / mẫu track phụ
/// hợp lệ (hoặc hết dữ liệu); biên khung bên trong chọn bằng DP: ứng viên = đầu khung khớp mặt nạ học được
/// (+ END của AAC), chi phí thấp nhất khi cỡ khung bằng giá trị phổ biến của tham chiếu.
fn vbr_run(src: &Src, cfg: &Cfg, v: &Vb, p: u64, end: u64) -> Option<Vec<u32>> {
    let mut h = [0u8; 2];
    if !src.read_at(p, &mut h) || !head_ok(v, &h) {
        return None;
    }
    let cap = (end - p).min(v.hi as u64 * 48) as usize;
    let d = src.vec_at(p, cap)?;
    let l = cfg.len_size;
    let mut found = None;
    for q in v.lo..d.len() {
        let fxh = cfg.fx.iter().any(|f| (d[q] ^ f.v[0]) & f.m[0] == 0);
        let hn = d.get(q + l).map_or(true, |h| h & 0x80 == 0 && matches!(h & 31, 1 | 5 | 6 | 7 | 8 | 9));
        if (hn || fxh) && (!v.aac || aac_end(&d, q)) {
            let a = p + q as u64;
            if chain_ok(src, cfg, a, end) || skip_fx(src, cfg, a, end).map_or(false, |r| plaus0(src, cfg, r, end)) {
                found = Some(q);
                break;
            }
        }
    }
    let (n, tail) = match found {
        Some(q) => (q, false),
        None if cap as u64 == end - p => (cap, true), // hết dữ liệu
        None => return None,
    };
    let d = &d[..n];
    let cand = |q: usize| q + 1 < n && head_ok(v, &d[q..]) && (!v.aac || aac_end(d, q));
    const INF: u32 = u32::MAX;
    let dp = |strict: bool| {
        let mut best = vec![INF; n + 1];
        let mut prev = vec![0u32; n + 1];
        best[0] = 0;
        for s in 0..n {
            if best[s] == INF {
                continue;
            }
            for q in s + v.lo..=(s + v.hi).min(n) {
                if q < n && strict && !cand(q) {
                    continue;
                }
                let sz = q - s;
                let c = best[s].saturating_add(if sz == v.mode { 0 } else { 64 + sz.abs_diff(v.mode) as u32 });
                if c < best[q] {
                    best[q] = c;
                    prev[q] = s as u32;
                }
            }
        }
        (best, prev)
    };
    let (mut best, mut prev) = dp(true);
    if best[n] == INF && !tail {
        (best, prev) = dp(false); // không có phân hoạch chặt: nới ứng viên biên
    }
    let mut q = if best[n] != INF {
        n
    } else if tail {
        // cuối file bị cắt giữa khung: bỏ khung dở
        (n.saturating_sub(v.hi) + 1..n).rev().find(|&q| best[q] != INF)?
    } else {
        return None;
    };
    let mut out = Vec::new();
    while q > 0 {
        let s = prev[q] as usize;
        out.push((q - s) as u32);
        q = s;
    }
    out.reverse();
    Some(out).filter(|o| !o.is_empty())
}

fn audio_ok(src: &Src, cfg: &Cfg, p: u64, end: u64) -> bool {
    if cfg.asz == 0 || p + cfg.asz > end {
        return false;
    }
    match src.byte(p) {
        Some(b) if cfg.top3[(b >> 5) as usize] => plausible(src, cfg, p + cfg.asz, end),
        _ => false,
    }
}

struct Au {
    off: u64,
    size: u64,
    sync: bool,
    vcl: bool,
}

struct Chunk {
    video: bool,
    off: u64,
    count: u32,
}

struct Scan {
    vs: Vec<(u64, u32, bool)>, // (offset, size, keyframe)
    chunks: Vec<Chunk>,
    items: usize,
    last_good: u64,
    audio_n: u64,
    asz: Vec<u32>, // kích thước từng khung audio VBR
}

fn flush(
    cur: &mut Option<Au>,
    vs: &mut Vec<(u64, u32, bool)>,
    chunks: &mut Vec<Chunk>,
    items: &mut usize,
    last_good: &mut u64,
) {
    if let Some(a) = cur.take() {
        vs.push((a.off, a.size as u32, a.sync));
        if let Some(c) = chunks.last_mut() {
            c.count += 1;
        }
        *items += 1;
        *last_good = a.off + a.size;
    }
}

/// Duyệt mdat từ `start` đến `end`. `max_items` = 0: không giới hạn.
fn scan(src: &Src, cfg: &Cfg, start: u64, end: u64, max_items: usize) -> Scan {
    let mut p = start;
    let mut vs: Vec<(u64, u32, bool)> = Vec::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut mode = 0u8; // 0 chưa có, 1 đang ở chunk video, 2 đang ở chunk audio
    let mut cur: Option<Au> = None;
    let mut items = 0usize;
    let mut last_good = start;
    let mut audio_n = 0u64;
    let mut asz: Vec<u32> = Vec::new();

    loop {
        if p >= end {
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            break;
        }
        if max_items > 0 && items >= max_items {
            break;
        }
        if cfg.mp4v && vhead(src, p, end).is_some() {
            let Some((len, key)) = vop(src, cfg, p, end) else { break };
            if mode != 1 {
                chunks.push(Chunk { video: true, off: p, count: 0 });
                mode = 1;
            }
            cur = Some(Au { off: p, size: len, sync: key, vcl: true });
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            p += len;
            continue;
        }
        let n = nal_at(src, p, end, cfg);
        if let Nal::Ok { len, typ, fm0 } = n {
            let vcl = typ == 1 || typ == 5;
            let new_au = match &cur {
                None => true,
                Some(a) => a.vcl && (matches!(typ, 6 | 7 | 8 | 9) || (vcl && fm0)),
            };
            if new_au {
                flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
                if mode != 1 {
                    chunks.push(Chunk { video: true, off: p, count: 0 });
                    mode = 1;
                }
                cur = Some(Au { off: p, size: 0, sync: false, vcl: false });
            }
            let total = cfg.len_size as u64 + len;
            if let Some(a) = cur.as_mut() {
                a.size += total;
                if vcl {
                    a.vcl = true;
                }
                if typ == 5 {
                    a.sync = true;
                }
            }
            p += total;
        } else if let Some(q) = skip_fx(src, cfg, p, end).filter(|_| !matches!(n, Nal::Ok { .. })) {
            // mẫu track phụ (text...) xen giữa: bỏ qua, chunk kế tiếp bắt đầu mới
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            p = q;
            mode = 0;
        } else if audio_ok(src, cfg, p, end) {
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            if mode != 2 {
                chunks.push(Chunk { video: false, off: p, count: 0 });
                mode = 2;
            }
            if let Some(c) = chunks.last_mut() {
                c.count += 1;
            }
            p += cfg.asz;
            items += 1;
            last_good = p;
            audio_n += 1;
        } else if let Some(sz) = cfg.vb.as_ref().and_then(|v| vbr_run(src, cfg, v, p, end)) {
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            if mode != 2 {
                chunks.push(Chunk { video: false, off: p, count: 0 });
                mode = 2;
            }
            let k = sz.len();
            if let Some(c) = chunks.last_mut() {
                c.count += k as u32;
            }
            p += sz.iter().map(|&x| x as u64).sum::<u64>();
            items += k;
            last_good = p;
            audio_n += k as u64;
            asz.extend(sz);
        } else {
            // Gặp NAL cuối bị cắt giữa chừng: nếu nó thuộc cùng khung đang dựng thì bỏ khung đó.
            if let Nal::Trunc { typ, fm0 } = n {
                if let Some(a) = &cur {
                    let starts_new = a.vcl && (matches!(typ, 6 | 7 | 8 | 9) || ((typ == 1 || typ == 5) && fm0));
                    if !starts_new {
                        cur = None;
                    }
                }
            }
            flush(&mut cur, &mut vs, &mut chunks, &mut items, &mut last_good);
            break;
        }
    }
    Scan { vs, chunks, items, last_good, audio_n, asz }
}

fn probe(src: &Src, cfg: &Cfg, p: u64, end: u64, need: usize) -> bool {
    let r = scan(src, cfg, p, end, need);
    r.items >= need || (r.items >= 1 && r.last_good + 2000 >= end)
}

// ───────────────────────── tìm vị trí mdat trong file hỏng ─────────────────────────

struct Loc {
    data_start: u64, // byte đầu tiên của dữ liệu mẫu
    hdr: u64,        // độ dài header mdat gốc (8 hoặc 16)
    end: u64,        // giới hạn cuối của dữ liệu
    ftyp: Option<Vec<u8>>, // ftyp nguyên vẹn ở đầu file hỏng (nếu có)
    clean: bool,     // phần trước mdat chỉ gồm ftyp/free/... (không có moov)
}

fn is_known(t: &[u8; 4]) -> bool {
    matches!(t, b"ftyp" | b"free" | b"skip" | b"wide" | b"mdat" | b"moov" | b"junk" | b"uuid" | b"pnot")
}

fn locate(src: &Src, cfg: &Cfg) -> Option<Loc> {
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

// ───────────────────────── dựng moov ─────────────────────────

struct NewTrack {
    n: u64,
    sizes: Vec<u32>,
    const_size: u32,
    chunks: Vec<(u64, u32)>,
    sync: Vec<u32>,
    durs: Vec<(u32, u32)>,
    media_dur: u64,
}

/// Chia đều thời lượng theo tỉ lệ trung bình của file tham chiếu, gom nhóm (RLE).
fn durs_rle(n: u64, rt: &RefTrack) -> (Vec<(u32, u32)>, u64) {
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

fn patch_dur(p: &[u8], o0: usize, o1: usize, val: u64) -> Vec<u8> {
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

fn build_stbl(nt: &NewTrack, rt: &RefTrack, shift: i64, use64: bool) -> Vec<u8> {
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

fn patch_edts(edts: &[u8], mdur: u64) -> (Vec<u8>, u64) {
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

fn build_mdia(payload: &[u8], stbl_new: &[u8], media_dur: u64) -> Vec<u8> {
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

fn build_trak(payload: &[u8], nt: &NewTrack, rt: &RefTrack, movie_ts: u32, shift: i64, use64: bool) -> (Vec<u8>, u64) {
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

fn build_moov(ri: &RefInfo, vt: &NewTrack, at: Option<&NewTrack>, shift: i64, use64: bool) -> Vec<u8> {
    let boxes = parse_boxes(&ri.moov);
    let mut traks: Vec<u8> = Vec::new();
    let mut maxdur = 0u64;
    let mut seen_v = false;
    let mut seen_a = false;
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
        } else if &kind == b"soun" && !seen_a && at.is_some() && ri.soun.is_some() {
            seen_a = true;
            (at.unwrap(), ri.soun.as_ref().unwrap())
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

// ───────────────────────── ghi file ─────────────────────────

fn free_box(total: u64) -> Vec<u8> {
    let mut v = Vec::new();
    p32(&mut v, total as u32);
    v.extend_from_slice(b"free");
    v.resize(total as usize, 0);
    v
}

fn mdat_hdr(hdr: u64, data_len: u64) -> Vec<u8> {
    let mut v = Vec::new();
    if hdr == 16 {
        p32(&mut v, 1);
        v.extend_from_slice(b"mdat");
        p64(&mut v, 16 + data_len);
    } else {
        p32(&mut v, (8 + data_len) as u32);
        v.extend_from_slice(b"mdat");
    }
    v
}

fn copy_range<W: Write>(src: &Src, pos: u64, len: u64, w: &mut W) -> Res<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        if !src.read_at(pos + done, &mut buf[..n]) {
            return Err("Lỗi đọc file hỏng khi sao chép dữ liệu".into());
        }
        w.write_all(&buf[..n]).map_err(|e| format!("Lỗi ghi file: {}", e))?;
        done += n as u64;
    }
    Ok(())
}

enum Layout {
    First { pad: u64 },   // ftyp + moov + free + mdat (offset giữ nguyên)
    LastKeep,             // giữ nguyên phần đầu gốc + mdat + moov
    LastFtyp { pad: u64 }, // ftyp + free + mdat + moov (offset giữ nguyên)
    Shifted,              // ftyp + mdat + moov (offset dịch chuyển)
}

fn default_out(bad: &str) -> String {
    let p = Path::new(bad);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "out".to_string());
    p.with_file_name(format!("{}_R.mp4", stem)).to_string_lossy().into_owned()
}

fn fmt_time(ticks: u64, ts: u32) -> String {
    format!("{:.3}s", ticks as f64 / ts.max(1) as f64)
}

fn run(good: &str, bad: &str, out_arg: Option<&str>) -> Res<()> {
    let out = match out_arg {
        Some(o) => o.to_string(),
        None => default_out(bad),
    };
    if Path::new(&out) == Path::new(bad) || Path::new(&out) == Path::new(good) {
        return Err("File đầu ra trùng với file đầu vào".into());
    }

    let rsrc = Src::open(good)?;
    let bsrc = Src::open(bad)?;
    println!("[1/5] Phân tích file tham chiếu: {}", good);
    let ri = analyze_ref(&rsrc)?;

    let cfg = Cfg {
        len_size: ri.vide.len_size,
        asz: ri.soun.as_ref().map_or(0, |a| a.const_size as u64),
        top3: ri.soun.as_ref().map_or([false; 8], |a| a.top3),
        vb: ri.soun.as_ref().and_then(|a| a.vb),
        fx: ri.fx.clone(),
        mp4v: &ri.vide.codec == b"mp4v",
        sig: ri.soun.as_ref().map_or(Vec::new(), |a| a.sig.clone()),
    };
    println!(
        "      video {}, audio: {}",
        if cfg.mp4v { "MPEG-4 Part 2 (mp4v)".to_string() } else { format!("H.264 (độ dài NAL {} byte)", cfg.len_size) },
        match (&cfg.vb, cfg.asz) {
            (Some(v), _) => format!("VBR, khung {}–{} byte (phổ biến {})", v.lo, v.hi, v.mode),
            (None, a) if a > 0 => format!("khung cố định {} byte", a),
            _ => "không có".to_string(),
        }
    );

    println!("[2/5] Tìm dữ liệu mdat trong file hỏng: {} ({} byte)", bad, bsrc.len);
    let loc = locate(&bsrc, &cfg).ok_or("Không tìm thấy dữ liệu mdat hợp lệ trong file hỏng (có thể khác thiết bị/cấu hình hoặc bị mã hóa)")?;
    println!("      dữ liệu bắt đầu tại byte {}, header mdat gốc {} byte", loc.data_start, loc.hdr);

    println!("[3/5] Quét các mẫu video/audio");
    let mut sc = scan(&bsrc, &cfg, loc.data_start, loc.end, 0);
    if sc.vs.is_empty() {
        return Err("Không khôi phục được khung video nào".into());
    }
    let nv = sc.vs.len() as u64;
    let na = sc.audio_n;
    let data_len = sc.last_good - loc.data_start;
    println!("      video: {} khung, audio: {} khung, dữ liệu hợp lệ {} byte", nv, na, data_len);
    if loc.hdr == 8 && data_len + 8 > u32::MAX as u64 {
        return Err("mdat > 4GB nhưng header gốc 8 byte".into());
    }

    let (vdurs, vmd) = durs_rle(nv, &ri.vide);
    let vt = NewTrack {
        n: nv,
        sizes: sc.vs.iter().map(|x| x.1).collect(),
        const_size: 0,
        chunks: sc.chunks.iter().filter(|c| c.video).map(|c| (c.off, c.count)).collect(),
        sync: sc.vs.iter().enumerate().filter(|(_, x)| x.2).map(|(i, _)| i as u32 + 1).collect(),
        durs: vdurs,
        media_dur: vmd,
    };
    let at: Option<NewTrack> = match (&ri.soun, na) {
        (Some(rt), n) if n > 0 => {
            let (d, md) = durs_rle(n, rt);
            Some(NewTrack {
                n,
                sizes: std::mem::take(&mut sc.asz),
                const_size: rt.const_size,
                chunks: sc.chunks.iter().filter(|c| !c.video).map(|c| (c.off, c.count)).collect(),
                sync: Vec::new(),
                durs: d,
                media_dur: md,
            })
        }
        _ => None,
    };

    println!("[4/5] Dựng moov mới");
    let use64 = ri.vide.co64 || loc.data_start + data_len + (4 << 20) > 0xFFFF_FFF0;
    let moov0 = build_moov(&ri, &vt, at.as_ref(), 0, use64);
    let ftyp: Vec<u8> = loc.ftyp.clone().unwrap_or_else(|| ri.ftyp.clone());
    let fl = ftyp.len() as u64;
    let ml = moov0.len() as u64;
    let d_old = loc.data_start;
    let hdr = loc.hdr;
    let s: i64 = d_old as i64 - hdr as i64;

    let layout = if s >= 0 {
        let s = s as u64;
        if s == fl + ml || s >= fl + ml + 8 {
            Layout::First { pad: s - fl - ml }
        } else if loc.clean && s >= 8 {
            Layout::LastKeep
        } else if s == fl || s >= fl + 8 {
            Layout::LastFtyp { pad: s - fl }
        } else {
            Layout::Shifted
        }
    } else {
        Layout::Shifted
    };
    let shift: i64 = match layout {
        Layout::Shifted => (fl + hdr) as i64 - d_old as i64,
        _ => 0,
    };
    let moov = build_moov(&ri, &vt, at.as_ref(), shift, use64);
    if moov.len() as u64 != ml {
        return Err("Lỗi nội bộ: kích thước moov thay đổi".into());
    }

    println!("[5/5] Ghi file: {}", out);
    let f = File::create(&out).map_err(|e| format!("Không tạo được '{}': {}", out, e))?;
    let mut w = BufWriter::with_capacity(1 << 20, f);
    let werr = |e: std::io::Error| format!("Lỗi ghi file: {}", e);
    let mh = mdat_hdr(hdr, data_len);
    match layout {
        Layout::First { pad } => {
            w.write_all(&ftyp).map_err(werr)?;
            w.write_all(&moov).map_err(werr)?;
            if pad > 0 {
                w.write_all(&free_box(pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy_range(&bsrc, d_old, data_len, &mut w)?;
            println!("      bố cục: ftyp + moov + free + mdat (moov đặt trước)");
        }
        Layout::LastKeep => {
            copy_range(&bsrc, 0, s as u64, &mut w)?;
            w.write_all(&mh).map_err(werr)?;
            copy_range(&bsrc, d_old, data_len, &mut w)?;
            w.write_all(&moov).map_err(werr)?;
            println!("      bố cục: giữ phần đầu gốc + mdat + moov (moov ở cuối)");
        }
        Layout::LastFtyp { pad } => {
            w.write_all(&ftyp).map_err(werr)?;
            if pad > 0 {
                w.write_all(&free_box(pad)).map_err(werr)?;
            }
            w.write_all(&mh).map_err(werr)?;
            copy_range(&bsrc, d_old, data_len, &mut w)?;
            w.write_all(&moov).map_err(werr)?;
            println!("      bố cục: ftyp + free + mdat + moov (moov ở cuối)");
        }
        Layout::Shifted => {
            w.write_all(&ftyp).map_err(werr)?;
            w.write_all(&mh).map_err(werr)?;
            copy_range(&bsrc, d_old, data_len, &mut w)?;
            w.write_all(&moov).map_err(werr)?;
            println!("      bố cục: ftyp + mdat + moov (offset đã dịch {} byte)", shift);
        }
    }
    w.flush().map_err(werr)?;

    println!("\nXong. Video: {} khung ({})", nv, fmt_time(vt.media_dur, ri.vide.media_ts));
    if let (Some(a), Some(rt)) = (&at, &ri.soun) {
        println!("      Audio: {} khung ({})", a.n, fmt_time(a.media_dur, rt.media_ts));
    }
    println!("Kiểm tra thử:  ffprobe \"{}\"", out);
    Ok(())
}

fn main() {
    let a: Vec<String> = env::args().collect();
    if a.len() < 3 || a.len() > 4 {
        eprintln!("miss-moov – khôi phục MP4 thiếu header/moov bằng file tham chiếu\n");
        eprintln!("Cách dùng:  miss-moov.exe <good.mp4> <bad.mp4> [out]");
        eprintln!("  good.mp4  file chuẩn, quay cùng thiết bị/cấu hình với file hỏng");
        eprintln!("  bad.mp4   file hỏng (thiếu ftyp/moov hoặc bị cắt cụt)");
        eprintln!("  out       tùy chọn; mặc định = <tên file hỏng bỏ đuôi>_R.mp4");
        process::exit(2);
    }
    let out = a.get(3).map(|s| s.as_str());
    if let Err(e) = run(&a[1], &a[2], out) {
        eprintln!("Lỗi: {}", e);
        process::exit(1);
    }
}
