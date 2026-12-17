//! Phân tích file tham chiếu: ftyp, moov mẫu, thông số từng track.

use super::boxes::{find, parse_boxes, BoxRef};
use crate::util::{Res, Src};
use qdcore::io::{u32_at, u64_at};
use qdcore::mp4::{file_boxes, timescale};

/// Audio VBR: khoảng/giá trị phổ biến của kích thước khung và mặt nạ bit hằng số của 2 byte đầu khung.
#[derive(Clone, Copy)]
pub struct Vb {
    pub lo: usize,
    pub hi: usize,
    pub mode: usize,
    pub m: [u8; 2],
    pub v: [u8; 2],
    pub aac: bool,
    // Chế độ "mạnh" (chỉ AAC, khi mặt nạ 2 byte quá yếu): byte thứ 3 của header + khung dẫn đầu riêng.
    pub m3: u8,
    pub v3: u8,
    pub lead: Option<[u8; 3]>, // khung đầu tiên khác thường (vd. libfaac: FIL chứa tên bộ mã hoá)
    pub strong: bool,
    // Chế độ "tập tiền tố" (AAC, khi cả hai mặt nạ đều yếu): vài giá trị 2 byte đầu thực tế gặp.
    pub set: [u16; 8],
    pub ns: u8, // 0: mặt nạ bit; 1..=8: tập tiền tố; 255: chỉ dựa vào parser AAC
    pub sf: u8, // sampling_frequency_index từ ASC (0xFF: không rõ) -> bật parser AAC trong vbr_run
}

/// Mẫu kích thước cố định của track phụ (vd. text) xen kẽ trong mdat.
#[derive(Clone, Copy)]
pub struct Fx {
    pub size: u32,
    pub m: [u8; 2],
    pub v: [u8; 2],
}

#[derive(Clone)]
pub struct RefTrack {
    pub kind: [u8; 4],
    pub media_ts: u32,
    pub count: u64,
    pub dur: u64,
    pub stsd: Vec<u8>,
    pub const_size: u32,
    pub len_size: usize,
    pub top3: [bool; 8],
    pub co64: bool,
    pub codec: [u8; 4],
    pub vb: Option<Vb>,
    pub fx: Option<Fx>,
    pub sig: Vec<(u16, u8)>,
    pub max_size: u32, // kích thước mẫu lớn nhất trong tham chiếu
    pub std: f64, // độ lệch chuẩn kích thước mẫu (dùng để nhận ra track nào là track nào)
}

pub struct RefInfo {
    pub ftyp: Vec<u8>,
    pub moov: Vec<u8>,
    pub movie_ts: u32,
    pub vide: RefTrack,
    pub soun: Option<RefTrack>,
    pub soun2: Option<RefTrack>, // track audio thứ hai (nếu có)
    pub fx: Vec<Fx>,
}

/// Offset từng mẫu, suy ra từ stsc/stco(co64) và danh sách kích thước.
pub fn sample_offs(stbl: &[BoxRef<'_>], sizes: &[u32]) -> Option<Vec<u64>> {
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
pub fn learn_heads(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32], only: Option<u32>) -> Option<([u8; 2], [u8; 2])> {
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
pub fn learn_sig(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32]) -> Option<Vec<(u16, u8)>> {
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

/// AAC: byte đầu cố định nhưng byte 2 (global_gain...) chỉ nhận vài giá trị rời rạc -> mặt nạ bit yếu.
/// Học tập các tiền tố 2 byte (bỏ khung đầu); chọn lọc hơn mặt nạ vì chỉ chấp nhận đúng các giá trị đã thấy.
pub fn learn_set(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32]) -> Option<([u16; 8], u8, Option<[u8; 3]>)> {
    let offs = sample_offs(stbl, sizes)?;
    let mut set = [0u16; 8];
    let (mut ns, mut lead, mut n) = (0usize, None, 0);
    for (i, (&off, &sz)) in offs.iter().zip(sizes).enumerate() {
        let mut h = [0u8; 3];
        if sz < 3 || !src.read_at(off, &mut h) {
            continue;
        }
        if i == 0 {
            lead = Some(h);
            continue;
        }
        n += 1;
        let k = (h[0] as u16) << 8 | h[1] as u16;
        if !set[..ns].contains(&k) {
            if ns == 8 {
                return None;
            }
            set[ns] = k;
            ns += 1;
        }
    }
    (n >= 8).then_some((set, ns as u8, lead))
}

/// AAC: khung đầu tiên thường khác hẳn các khung sau (vd. libfaac chèn phần tử FIL chứa chuỗi tên bộ mã hoá)
/// nên mặt nạ 2 byte tính trên mọi khung chỉ còn vài bit. Ở đây học mặt nạ 3 byte trên các khung còn lại
/// (bỏ khung đầu); nếu khung đầu không khớp thì giữ nguyên 3 byte của nó làm "lead".
/// Trả về (m, v) 2 byte đầu, (m3, v3) byte thứ 3, lead.
pub fn learn_heads3(
    src: &Src,
    stbl: &[BoxRef<'_>],
    sizes: &[u32],
) -> Option<([u8; 2], [u8; 2], u8, u8, Option<[u8; 3]>)> {
    let offs = sample_offs(stbl, sizes)?;
    let mut hs: Vec<[u8; 3]> = Vec::new();
    for (&off, &sz) in offs.iter().zip(sizes) {
        let mut h = [0u8; 3];
        if sz >= 3 && src.read_at(off, &mut h) {
            hs.push(h);
        }
    }
    if hs.len() < 8 {
        return None;
    }
    let v = hs[1];
    let mut m = [0xFFu8; 3];
    for h in &hs[1..] {
        for t in 0..3 {
            m[t] &= !(h[t] ^ v[t]);
        }
    }
    if m.iter().map(|b| b.count_ones()).sum::<u32>() < 12 {
        return None;
    }
    let first = hs[0];
    let lead = if (0..3).all(|t| (first[t] ^ v[t]) & m[t] == 0) { None } else { Some(first) };
    Some(([m[0], m[1]], [v[0], v[1]], m[2], v[2], lead))
}

/// sampling_frequency_index của AAC-LC/Main từ AudioSpecificConfig trong esds (0xFF: không có/không hỗ trợ).
fn asc_sf(stsd: &[u8]) -> u8 {
    let Some(i) = stsd.windows(4).position(|w| w == b"esds") else { return 0xFF };
    let mut p = i + 8;
    while let Some(&tag) = stsd.get(p) {
        p += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let Some(&b) = stsd.get(p) else { return 0xFF };
            p += 1;
            len = len << 7 | (b & 0x7F) as usize;
            if b & 0x80 == 0 {
                break;
            }
        }
        match tag {
            3 => p += 3,
            4 => {
                if stsd.get(p) != Some(&0x40) {
                    return 0xFF; // không phải MPEG-4 AAC
                }
                p += 13
            }
            5 => {
                return match stsd.get(p..p + 2) {
                    Some(&[a, b]) if matches!(a >> 3, 1 | 2) && ((a & 7) << 1 | b >> 7) < 13 => (a & 7) << 1 | b >> 7,
                    _ => 0xFF,
                }
            }
            _ => p += len,
        }
    }
    0xFF
}

pub fn learn_vbr(src: &Src, stbl: &[BoxRef<'_>], sizes: &[u32], codec: &[u8; 4], sf: u8) -> Option<Vb> {
    // Cách cũ trước; chỉ khi nó thất bại (mặt nạ quá yếu) và codec là AAC mới dùng cách mới.
    let (mut set, mut ns) = ([0u16; 8], 0u8);
    let (m, v, m3, v3, lead, strong) = match learn_heads(src, stbl, sizes, None) {
        Some((m, v)) => (m, v, 0u8, 0u8, None, false),
        None if codec == b"mp4a" => match learn_heads3(src, stbl, sizes) {
            Some((m, v, m3, v3, lead)) => (m, v, m3, v3, lead, true),
            None => {
                match learn_set(src, stbl, sizes) {
                    Some((st, n, lead)) => {
                        (set, ns) = (st, n);
                        ([0; 2], [0; 2], 0, 0, lead, false)
                    }
                    // không học được đầu khung: để parser AAC tự cắt khung
                    None if sf < 13 => {
                        ns = 255;
                        ([0; 2], [0; 2], 0, 0, None, false)
                    }
                    None => return None,
                }
            }
        },
        None => return None,
    };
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
    Some(Vb { lo: (s[0] as usize * 3 / 4).max(8), hi: s[s.len() - 1] as usize * 3 / 2, mode: mode as usize, m, v, aac: codec == b"mp4a", m3, v3, lead, strong, set, ns, sf })
}

pub fn parse_ref_track(src: &Src, trak: &[u8]) -> Option<RefTrack> {
    let tb = parse_boxes(trak);
    let mdia = parse_boxes(find(&tb, b"mdia")?);
    let hdlr = find(&mdia, b"hdlr")?;
    if hdlr.len() < 12 {
        return None;
    }
    let kind = [hdlr[8], hdlr[9], hdlr[10], hdlr[11]];
    let mdhd = find(&mdia, b"mdhd")?;
    let media_ts = timescale(mdhd)?;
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
    } else if let Some(i) = stsd.windows(4).position(|w| w == b"hvcC") {
        // hvcC: lengthSizeMinusOne nằm ở byte 21 của payload
        if let Some(b) = stsd.get(i + 4 + 21) {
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
            vb = learn_vbr(src, &stbl, sz, &codec, asc_sf(&stsd));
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
    let std = match &sizes {
        Some(sz) if !sz.is_empty() => {
            let n = sz.len() as f64;
            let mean = sz.iter().map(|&x| x as f64).sum::<f64>() / n;
            (sz.iter().map(|&x| (x as f64 - mean).powi(2)).sum::<f64>() / n).sqrt()
        }
        _ => 0.0,
    };
    let max_size = sizes.as_ref().and_then(|s| s.iter().copied().max()).unwrap_or(0);
    Some(RefTrack { kind, media_ts, count, dur, stsd, const_size, len_size, top3, co64, codec, vb, fx, sig, std, max_size })
}

pub fn analyze_ref(src: &Src) -> Res<RefInfo> {
    let tops = file_boxes(&mut src.f.borrow_mut(), src.len).map_err(|e| format!("cannot read reference: {e}"))?;
    let (ftyp_pos, ftyp_h) = *tops.iter().find(|t| &t.1.typ == b"ftyp").ok_or("reference has no ftyp")?;
    let (moov_pos, moov_h) = *tops.iter().find(|t| &t.1.typ == b"moov").ok_or("reference has no moov")?;
    let ftyp = src.vec_at(ftyp_pos, ftyp_h.size as usize).ok_or("cannot read reference ftyp")?;
    let moov = src
        .vec_at(moov_pos + moov_h.hdr, (moov_h.size - moov_h.hdr) as usize)
        .ok_or("cannot read reference moov")?;

    let mb = parse_boxes(&moov);
    let mvhd = find(&mb, b"mvhd").ok_or("reference has no mvhd")?;
    let movie_ts = timescale(mvhd).ok_or("reference mvhd invalid")?;

    let mut vide: Option<RefTrack> = None;
    let mut soun: Option<RefTrack> = None;
    let mut soun2: Option<RefTrack> = None;
    let mut fx: Vec<Fx> = Vec::new();
    for b in &mb {
        if &b.typ == b"trak" {
            if let Some(t) = parse_ref_track(src, b.payload) {
                if &t.kind == b"vide" && vide.is_none() {
                    vide = Some(t);
                } else if &t.kind == b"soun" && soun.is_none() {
                    soun = Some(t);
                } else if &t.kind == b"soun" && soun2.is_none() {
                    soun2 = Some(t);
                } else if let Some(f) = t.fx {
                    fx.push(f);
                }
            }
        }
    }
    let mut vide = vide.ok_or("reference has no video track")?;
    if !matches!(&vide.codec, b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"mp4v") {
        return Err(format!(
            "unsupported video codec '{}' (need avc1/avc3/hvc1/hev1/mp4v)",
            String::from_utf8_lossy(&vide.codec)
        ));
    }
    if vide.count == 0 {
        return Err("reference video track has no samples".into());
    }
    vide.len_size = vide.len_size.clamp(1, 4);
    if let Some(a) = &soun {
        if a.count == 0 {
            soun = None;
        } else if a.const_size == 0 && a.vb.is_none() {
            return Err("reference VBR audio: cannot learn frame header".into());
        } else if &vide.codec == b"mp4v" && (a.const_size == 0 || a.sig.len() < 3) {
            return Err("mp4v: only CBR audio with a recognizable header (e.g. AMR) or no audio is supported".into());
        }
    }
    if matches!(&soun2, Some(a) if a.count == 0) {
        soun2 = None;
    }
    Ok(RefInfo { ftyp, moov, movie_ts, vide, soun, soun2, fx })
}
