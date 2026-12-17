//! Xuất luồng thô: video (.h264/.h265/.m4v) và audio (.aac/.mp3/.amr/.awb/.pcm).
//! Không dựng moov, không chuyển mã: chỉ đóng gói lại mẫu đã quét được.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use crate::build::moov::durs_rle;
use crate::log;
use crate::mp4::reference::{RefInfo, RefTrack};
use crate::scan::{aac_parse, audio_runs, Cfg, Scan};
use crate::util::{Res, Src};
use qdcore::io::{check_output, tagged_out, u16_at, u32_at};

const START_CODE: [u8; 4] = [0, 0, 0, 1];

type Frames = Vec<(u64, u32)>;

fn we(e: std::io::Error) -> String {
    format!("write error: {}", e)
}

/// <tên file hỏng bỏ đuôi>_<tag>.<ext> (cùng thư mục); không cho trùng file đầu vào.
fn target(good: &str, bad: &str, tag: &str, ext: &str) -> Res<String> {
    let out = tagged_out(bad, tag, ext).to_string_lossy().into_owned();
    check_output(&out, &[Path::new(good), Path::new(bad)])?;
    Ok(out)
}

fn create(path: &str) -> Res<BufWriter<File>> {
    let f = File::create(path).map_err(|e| format!("cannot create '{}': {}", path, e))?;
    Ok(BufWriter::with_capacity(1 << 20, f))
}

// ───────────────────────── --2track ─────────────────────────

/// Số khung mỗi khối (của một track) trong một nhịp ghi: nửa độ dài phổ biến nhất của các đoạn audio.
/// ShadowPlay: mỗi giây ghi [47 khung track 1][47 khung track 2] rồi mới tới video.
fn block_len(runs: &[Frames]) -> usize {
    let mut cnt: BTreeMap<usize, usize> = BTreeMap::new();
    for r in runs {
        if r.len() >= 2 && r.len() % 2 == 0 {
            *cnt.entry(r.len() / 2).or_insert(0) += 1;
        }
    }
    cnt.into_iter().max_by_key(|&(k, n)| (n, k)).map_or(0, |(k, _)| k)
}

/// Hai track ghi thành các khối k khung LUÂN PHIÊN A, B, A, B... trên toàn file. Video có thể chen vào
/// sau bất kỳ khối nào (đoạn liên tiếp dài 3 x k = [A][B][A], đoạn kế tiếp bắt đầu bằng B), nên phải đếm
/// lượt xuyên suốt các đoạn; chia đôi riêng từng đoạn sẽ tráo lẫn hai track.
pub fn split_halves(runs: &[Frames]) -> (Frames, Frames) {
    let k = block_len(runs);
    let mut out = [Frames::new(), Frames::new()];
    if k == 0 {
        for r in runs {
            let h = r.len() / 2;
            out[0].extend_from_slice(&r[..h]);
            out[1].extend_from_slice(&r[h..]);
        }
    } else {
        let (mut turn, mut odd) = (0usize, 0usize);
        for (i, r) in runs.iter().enumerate() {
            // Đoạn đầu ngắn hơn một khối: phần đuôi của khối bị mất hoặc nhận nhầm, bỏ đi.
            if i == 0 && runs.len() > 1 && r.len() < k {
                log::note(&format!("2 tracks: dropped {} frames of an incomplete block at the start", r.len()));
                continue;
            }
            let last = i + 1 == runs.len();
            let m = ((r.len() + k / 2) / k).max(1);
            // đoạn cuối có thể bị cắt cụt: cắt đúng k khung; giữa file: chia đều (lệch vài khung do hỏng)
            let size = if last { k } else { (r.len() + m - 1) / m };
            if !last && r.len() != m * k {
                odd += 1;
            }
            for block in r.chunks(size.max(1)) {
                out[turn].extend_from_slice(block);
                turn ^= 1;
            }
        }
        if odd > 0 {
            log::note(&format!("2 tracks: {} irregular audio run(s) (not a multiple of {}): check track order", odd, k));
        }
    }
    let [a, b] = out;
    (a, b)
}

/// global_gain trung bình của các khung AAC (lấy mẫu thưa): thấp hẳn = track im lặng.
fn mean_gain(src: &Src, cfg: &Cfg, v: &[(u64, u32)]) -> Option<f64> {
    let sf = cfg.vb.as_ref()?.sf as usize;
    let g: Vec<u32> = v
        .iter()
        .step_by(7)
        .filter_map(|&(off, size)| aac_parse::global_gain(&src.vec_at(off, size as usize)?, sf))
        .collect();
    (!g.is_empty()).then(|| g.iter().sum::<u32>() as f64 / g.len() as f64)
}

/// Tách theo nội dung khi một track (micro) im lặng suốt. Khối ghi không cố định k khung (có 48, 49, 64...)
/// nên đếm khối không đủ: mọi khung CÓ TIẾNG thuộc track 1, rồi bù khung im lặng cho đủ nửa thời lượng.
/// Khung im lặng của hai track gần như giống hệt nhau nên lấy của bên nào cũng được.
/// None: không chắc có track im lặng -> dùng cách luân phiên khối.
fn split_by_level(src: &Src, cfg: &Cfg, runs: &[Frames]) -> Option<(Frames, Frames)> {
    let sf = cfg.vb.as_ref()?.sf as usize;
    let k = block_len(runs);
    if k == 0 {
        return None;
    }
    let skip = usize::from(runs.len() > 1 && runs[0].len() < k);
    let runs = &runs[skip..];
    let gain: Vec<Vec<u32>> = runs
        .iter()
        .map(|r| r.iter().map(|&(o, n)| src.vec_at(o, n as usize).and_then(|d| aac_parse::global_gain(&d, sf)).unwrap_or(0)).collect())
        .collect();
    let mut all: Vec<u32> = gain.iter().flatten().copied().collect();
    all.sort_unstable();
    let thr = *all.get(all.len() / 20)? + 15; // 15 bậc global_gain trên mức nền ~ 22 dB
    let loud: Vec<Vec<bool>> = gain.iter().map(|g| g.iter().map(|&x| x > thr).collect()).collect();
    let n_loud = loud.iter().flatten().filter(|&&x| x).count();
    // Hai track đều có tiếng: quá nửa số khung to, hoặc có nhiều đoạn to liền nhau dài hơn một khối.
    let long = loud.iter().filter(|l| l.split(|&x| !x).any(|s| s.len() > k + k / 2)).count();
    if n_loud == 0 || n_loud * 100 > all.len() * 52 || long * 50 > runs.len() {
        return None;
    }

    let (mut a, mut b) = (Frames::new(), Frames::new());
    let (mut seen, mut got) = (0usize, 0usize);
    for (j, (r, l)) in runs.iter().zip(&loud).enumerate() {
        let n = r.len();
        seen += n;
        // giữa file chỉ bù theo khối trọn (đoạn lẻ [A][B][A] chưa chắc track nào dư); cuối file bù cho đủ nửa
        let mut half = seen / 2;
        if j + 1 < runs.len() && (k / 4..=k - k / 4).contains(&(half % k)) {
            half -= half % k;
        }
        let want = half.saturating_sub(got);
        let mut take = l.clone();
        // khoảng lặng ngắn giữa hai khung có tiếng vẫn là của track 1
        let mut prev: Option<usize> = None;
        for i in (0..n).filter(|&i| l[i]) {
            if let Some(p) = prev.filter(|&p| i - p <= k / 2) {
                take[p..i].fill(true);
            }
            prev = Some(i);
        }
        let mut count = take.iter().filter(|&&x| x).count();
        if count < want {
            let first = take.iter().position(|&x| x).unwrap_or(0);
            // lùi về đầu khối, rồi lấy tiếp về sau, cuối cùng mới lấy phía trước
            let order = (first - first % k..first).rev().chain(first..n).chain((0..first - first % k).rev());
            for i in order {
                if count == want {
                    break;
                }
                if !take[i] {
                    take[i] = true;
                    count += 1;
                }
            }
        }
        got += count;
        for (f, t) in r.iter().zip(&take) {
            if *t { a.push(*f) } else { b.push(*f) }
        }
    }
    log::note("2 tracks: one track is silent: split by audio level");
    Some((a, b))
}

fn std_of(v: &[(u64, u32)]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let n = v.len() as f64;
    let mean = v.iter().map(|x| x.1 as f64).sum::<f64>() / n;
    (v.iter().map(|x| (x.1 as f64 - mean).powi(2)).sum::<f64>() / n).sqrt()
}

/// Chia đôi rồi so độ lệch chuẩn kích thước khung với tham chiếu để biết nửa nào là track nào.
pub fn split_two(src: &Src, cfg: &Cfg, runs: &[Frames], rt: &RefTrack, rt2: &RefTrack) -> (Frames, Frames) {
    if let Some(t) = split_by_level(src, cfg, runs) {
        return t;
    }
    let (mut fa, mut fb) = split_halves(runs);
    let (r1, r2) = (rt.std, rt2.std);
    if !fa.is_empty()
        && !fb.is_empty()
        && r1.max(r2) > 1.2 * r1.min(r2)
        && (r1 > r2) != (std_of(&fa) > std_of(&fb))
    {
        std::mem::swap(&mut fa, &mut fb);
        log::note("2 tracks: halves swapped to match reference");
    }
    // Một track im lặng (micro tắt): đưa track có tiếng lên đầu để trình phát mở đúng.
    if let (Some(ga), Some(gb)) = (mean_gain(src, cfg, &fa), mean_gain(src, cfg, &fb)) {
        if gb - ga > 30.0 {
            std::mem::swap(&mut fa, &mut fb);
            log::note("2 tracks: silent track moved to track 2");
        }
    }
    (fa, fb)
}

// ───────────────────────── đọc cấu hình codec từ stsd ─────────────────────────

fn desc_len(d: &[u8], p: &mut usize) -> Option<usize> {
    let mut n = 0usize;
    for _ in 0..4 {
        let b = *d.get(*p)?;
        *p += 1;
        n = (n << 7) | (b & 0x7F) as usize;
        if b & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

/// esds: (objectTypeIndication, DecoderSpecificInfo).
pub fn esds_info(stsd: &[u8]) -> Option<(u8, Vec<u8>)> {
    let i = stsd.windows(4).position(|w| w == b"esds")?;
    let d = stsd.get(i + 8..)?; // bỏ tên box + version/flags
    let mut p = 0usize;
    if *d.get(p)? != 0x03 {
        return None;
    }
    p += 1;
    desc_len(d, &mut p)?;
    p += 2; // ES_ID
    let fl = *d.get(p)?;
    p += 1;
    if fl & 0x80 != 0 {
        p += 2;
    }
    if fl & 0x40 != 0 {
        let l = *d.get(p)? as usize;
        p += 1 + l;
    }
    if fl & 0x20 != 0 {
        p += 2;
    }
    if *d.get(p)? != 0x04 {
        return None;
    }
    p += 1;
    desc_len(d, &mut p)?;
    let ot = *d.get(p)?;
    p += 13; // objType 1 + streamType 1 + bufferSize 3 + maxBitrate 4 + avgBitrate 4
    match d.get(p) {
        Some(&0x05) => {}
        _ => return Some((ot, Vec::new())),
    }
    p += 1;
    let l = desc_len(d, &mut p)?;
    Some((ot, d.get(p..p + l)?.to_vec()))
}

fn take_lp(c: &[u8], p: &mut usize) -> Option<Vec<u8>> {
    let l = ((*c.get(*p)? as usize) << 8) | *c.get(*p + 1)? as usize;
    *p += 2;
    let v = c.get(*p..*p + l)?.to_vec();
    *p += l;
    Some(v)
}

/// SPS/PPS (H.264) hoặc VPS/SPS/PPS (H.265) từ avcC/hvcC.
pub fn param_sets(stsd: &[u8], hevc: bool) -> Vec<Vec<u8>> {
    let tag: &[u8] = if hevc { b"hvcC" } else { b"avcC" };
    let mut out = Vec::new();
    let Some(i) = stsd.windows(4).position(|w| w == tag) else { return out };
    let c = &stsd[i + 4..];
    if hevc {
        let Some(&n) = c.get(22) else { return out };
        let mut p = 23usize;
        for _ in 0..n {
            let (Some(&_t), Some(&h), Some(&l)) = (c.get(p), c.get(p + 1), c.get(p + 2)) else { return out };
            let k = ((h as usize) << 8) | l as usize;
            p += 3;
            for _ in 0..k {
                match take_lp(c, &mut p) {
                    Some(v) => out.push(v),
                    None => return out,
                }
            }
        }
    } else {
        let Some(&ns) = c.get(5) else { return out };
        let mut p = 6usize;
        for _ in 0..(ns & 0x1F) {
            match take_lp(c, &mut p) {
                Some(v) => out.push(v),
                None => return out,
            }
        }
        let Some(&np) = c.get(p) else { return out };
        p += 1;
        for _ in 0..np {
            match take_lp(c, &mut p) {
                Some(v) => out.push(v),
                None => return out,
            }
        }
    }
    out
}

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: usize) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            let byte = *self.d.get(self.p >> 3)?;
            v = (v << 1) | ((byte >> (7 - (self.p & 7))) & 1) as u32;
            self.p += 1;
        }
        Some(v)
    }
}

/// AudioSpecificConfig -> (profile ADTS, chỉ số tần số, cấu hình kênh).
fn adts_cfg(dsi: &[u8]) -> Option<(u8, u8, u8)> {
    let mut b = Bits { d: dsi, p: 0 };
    let mut aot = b.get(5)?;
    if aot == 31 {
        aot = 32 + b.get(6)?;
    }
    let fi = b.get(4)?;
    if fi >= 13 {
        return None; // ADTS chỉ có bảng tần số chuẩn
    }
    let ch = b.get(4)?;
    if aot == 5 || aot == 29 {
        // SBR/PS khai báo tường minh: AOT lõi nằm sau chỉ số tần số mở rộng
        let efi = b.get(4)?;
        if efi == 15 {
            b.get(24)?;
        }
        aot = b.get(5)?;
        if aot == 31 {
            aot = 32 + b.get(6)?;
        }
    }
    let prof = if (1..=4).contains(&aot) { aot - 1 } else { 1 };
    Some((prof as u8, fi as u8, ch as u8))
}

fn adts_header(prof: u8, fi: u8, ch: u8, payload: usize) -> Option<[u8; 7]> {
    let fl = payload + 7;
    if fl > 0x1FFF {
        return None;
    }
    Some([
        0xFF,
        0xF1,
        (prof << 6) | (fi << 2) | ((ch >> 2) & 1),
        ((ch & 3) << 6) | ((fl >> 11) & 3) as u8,
        ((fl >> 3) & 0xFF) as u8,
        (((fl & 7) as u8) << 5) | 0x1F,
        0xFC,
    ])
}

// ───────────────────────── video ─────────────────────────

pub fn video(src: &Src, ri: &RefInfo, sc: &Scan, good: &str, bad: &str) -> Res<String> {
    let rt = &ri.vide;
    let (ext, hevc, mp4v) = match &rt.codec {
        b"avc1" | b"avc3" => ("h264", false, false),
        b"hvc1" | b"hev1" => ("h265", true, false),
        b"mp4v" => ("m4v", false, true),
        c => return Err(format!("unsupported video codec '{}'", String::from_utf8_lossy(c))),
    };
    let path = target(good, bad, "vid", ext)?;
    let mut w = create(&path)?;

    if mp4v {
        if let Some((_, dsi)) = esds_info(&rt.stsd) {
            w.write_all(&dsi).map_err(we)?;
        }
    } else {
        for ps in param_sets(&rt.stsd, hevc) {
            w.write_all(&START_CODE).map_err(we)?;
            w.write_all(&ps).map_err(we)?;
        }
    }

    let l = rt.len_size;
    for &(off, size, _) in &sc.vs {
        let d = src.vec_at(off, size as usize).ok_or("read error while extracting video")?;
        if mp4v {
            w.write_all(&d).map_err(we)?;
            continue;
        }
        // NAL có tiền tố độ dài -> start code 00 00 00 01
        let mut p = 0usize;
        while p + l <= d.len() {
            let mut n = 0usize;
            for &b in &d[p..p + l] {
                n = (n << 8) | b as usize;
            }
            p += l;
            if n == 0 || p + n > d.len() {
                break;
            }
            w.write_all(&START_CODE).map_err(we)?;
            w.write_all(&d[p..p + n]).map_err(we)?;
            p += n;
        }
    }
    w.flush().map_err(we)?;

    log::saved(&path, 0.0);
    if rt.dur > 0 {
        let fps = rt.count as f64 * rt.media_ts as f64 / rt.dur as f64;
        log::note(&format!("fps {:.3} | ffmpeg -framerate {:.3} -i \"{}\" -c copy out.mp4", fps, fps, path));
    }
    Ok(path)
}

// ───────────────────────── audio ─────────────────────────

enum Kind {
    Adts(u8, u8, u8),
    Raw,
    Amr(&'static [u8]),
}

fn pcm_info(rt: &RefTrack) -> String {
    let s = &rt.stsd;
    let (Some(ch), Some(bits), Some(rate)) = (u16_at(s, 32), u16_at(s, 34), u32_at(s, 40)) else {
        return "pcm: parameters unknown (see reference stsd)".to_string();
    };
    let rate = rate >> 16;
    let fmt = match (&rt.codec, bits) {
        (b"sowt", 16) => "s16le",
        (b"twos", 16) => "s16be",
        (b"twos", 8) => "s8",
        (b"raw ", 8) => "u8",
        (b"in24", 24) => "s24be",
        (b"in32", 32) => "s32be",
        (b"fl32", 32) => "f32be",
        (b"fl64", 64) => "f64be",
        _ => "?",
    };
    format!("pcm: {} Hz, {} ch, {} bit | ffplay -f {} -ar {} -ac {} <file>", rate, ch, bits, fmt, rate, ch)
}

pub fn audio(src: &Src, frames: &[(u64, u32)], rt: &RefTrack, good: &str, bad: &str, idx: Option<usize>) -> Res<String> {
    let mut pcm = false;
    let (ext, kind): (&str, Kind) = match &rt.codec {
        b"mp4a" => {
            let (ot, dsi) = esds_info(&rt.stsd).ok_or("audio: cannot read esds from reference")?;
            match ot {
                0x40 | 0x66 | 0x67 | 0x68 => {
                    let (p, f, c) = adts_cfg(&dsi).ok_or("audio: AAC config not usable for ADTS")?;
                    ("aac", Kind::Adts(p, f, c))
                }
                0x69 | 0x6B => ("mp3", Kind::Raw),
                _ => return Err(format!("unsupported mp4a object type 0x{:02X}", ot)),
            }
        }
        b".mp3" | b"mp3 " => ("mp3", Kind::Raw),
        b"samr" => ("amr", Kind::Amr(b"#!AMR\n")),
        b"sawb" => ("awb", Kind::Amr(b"#!AMR-WB\n")),
        b"sowt" | b"twos" | b"raw " | b"in24" | b"in32" | b"fl32" | b"fl64" | b"ipcm" => {
            pcm = true;
            ("pcm", Kind::Raw)
        }
        c => return Err(format!("unsupported audio codec '{}'", String::from_utf8_lossy(c))),
    };
    let tag = match idx {
        Some(i) => format!("aud{}", i),
        None => "aud".to_string(),
    };
    let path = target(good, bad, &tag, ext)?;
    let mut w = create(&path)?;
    if let Kind::Amr(h) = &kind {
        w.write_all(h).map_err(we)?;
    }
    for &(off, sz) in frames {
        let d = src.vec_at(off, sz as usize).ok_or("read error while extracting audio")?;
        if let Kind::Adts(p, f, c) = &kind {
            let h = adts_header(*p, *f, *c, d.len()).ok_or("audio: AAC frame too large for ADTS")?;
            w.write_all(&h).map_err(we)?;
        }
        w.write_all(&d).map_err(we)?;
    }
    w.flush().map_err(we)?;

    log::saved(&path, 0.0);
    if pcm {
        log::note(&pcm_info(rt));
    }
    Ok(path)
}

// ───────────────────────── điều phối ─────────────────────────

pub fn run_raw(
    bsrc: &Src,
    ri: &RefInfo,
    cfg: &Cfg,
    sc: &Scan,
    good: &str,
    bad: &str,
    vid: bool,
    aud: bool,
    two: bool,
    rec: &mut log::Rec,
) -> Res<()> {
    // Kiểm tra audio trước để lỗi thì chưa ghi gì.
    let mut jobs: Vec<(Frames, &RefTrack, Option<usize>)> = Vec::new();
    let mut hint = false;
    if aud {
        let rt = ri.soun.as_ref().ok_or("reference has no audio track")?;
        if sc.audio_n == 0 {
            return Err("no audio recovered".into());
        }
        let runs = audio_runs(sc, cfg);
        if two {
            let rt2 = ri.soun2.as_ref().ok_or("--2track: reference has no second audio track")?;
            let (fa, fb) = split_two(bsrc, cfg, &runs, rt, rt2);
            jobs.push((fa, rt, Some(1)));
            jobs.push((fb, rt2, Some(2)));
        } else {
            jobs.push((runs.into_iter().flatten().collect(), rt, None));
            hint = ri.soun2.is_some();
        }
    }

    rec.aud = if jobs.is_empty() {
        vec![(sc.audio_n, 0.0)]
    } else {
        jobs.iter()
            .map(|(f, rt, _)| (f.len() as u64, log::secs(durs_rle(f.len() as u64, rt).1, rt.media_ts)))
            .collect()
    };
    log::summary(rec);
    if hint {
        log::note("reference has 2 audio tracks; add --2track if the audio comes out 2x too long");
    }
    log::warnings(rec);

    if vid {
        video(bsrc, ri, sc, good, bad)?;
    }
    for (frames, rt, idx) in &jobs {
        audio(bsrc, frames, rt, good, bad, *idx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(n: usize, base: u64) -> Frames {
        (0..n).map(|i| (base + i as u64, 1u32)).collect()
    }
    fn offs(f: &Frames) -> Vec<u64> {
        f.iter().map(|x| x.0).collect()
    }

    #[test]
    fn halves_regular() {
        let runs = vec![run(98, 0), run(94, 1000), run(94, 2000), run(94, 3000)];
        let (a, b) = split_halves(&runs);
        assert_eq!((a.len(), b.len()), (49 + 47 * 3, 49 + 47 * 3));
        assert_eq!(a[0].0, 0);
        assert_eq!(b[0].0, 49);
    }

    #[test]
    fn merged_run_is_split_in_blocks() {
        // 188 khung = [A47][B47][A47][B47]: không được chia đôi thành 94 + 94
        let runs = vec![run(94, 0), run(94, 1000), run(188, 5000), run(94, 9000), run(94, 10000)];
        let (a, b) = split_halves(&runs);
        let (ao, bo) = (offs(&a), offs(&b));
        assert!(ao.contains(&5000) && ao.contains(&5046) && ao.contains(&5094) && ao.contains(&5140));
        assert!(bo.contains(&5047) && bo.contains(&5093) && bo.contains(&5141) && bo.contains(&5187));
        assert_eq!((a.len(), b.len()), (47 * 6, 47 * 6));
    }
}
