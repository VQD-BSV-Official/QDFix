//! Quét dữ liệu mdat của file hỏng và gom thành mẫu/chunk.

pub mod aac_parse;
mod aac_tab;
pub mod audio;
pub mod fps;
pub mod locate;
pub mod video;

use crate::mp4::reference::{Fx, RefInfo, Vb};
use crate::util::Src;
use audio::{aac_parse_run, audio_ok, skip_fx, vbr_run};
use video::{nal_at, nal_head_ok, vhead, vop, Nal};

pub struct Cfg {
    pub len_size: usize,
    pub asz: u64,
    pub top3: [bool; 8],
    pub vb: Option<Vb>,
    pub fx: Vec<Fx>,
    pub mp4v: bool,
    pub hevc: bool,
    pub max_nal: u64, // NAL video dài hơn mức này coi là sai (suy từ khung lớn nhất của tham chiếu)
    pub sig: Vec<(u16, u8)>,
}

impl Cfg {
    /// Cấu hình quét học được từ file tham chiếu.
    pub fn from_ref(ri: &RefInfo) -> Cfg {
        Cfg {
            len_size: ri.vide.len_size,
            asz: ri.soun.as_ref().map_or(0, |a| a.const_size as u64),
            top3: ri.soun.as_ref().map_or([false; 8], |a| a.top3),
            vb: ri.soun.as_ref().and_then(|a| a.vb),
            fx: ri.fx.clone(),
            mp4v: &ri.vide.codec == b"mp4v",
            hevc: matches!(&ri.vide.codec, b"hvc1" | b"hev1"),
            max_nal: (ri.vide.max_size as u64 * 8).max(4 << 20).min(256 << 20),
            sig: ri.soun.as_ref().map_or(Vec::new(), |a| a.sig.clone()),
        }
    }
}

pub struct Au {
    pub off: u64,
    pub size: u64,
    pub sync: bool,
    pub vcl: bool,
}

pub struct Chunk {
    pub video: bool,
    pub off: u64,
    pub count: u32,
}

pub struct Scan {
    pub vs: Vec<(u64, u32, bool)>, // (offset, size, keyframe)
    pub chunks: Vec<Chunk>,
    pub items: usize,
    pub last_good: u64,
    pub audio_n: u64,
    pub asz: Vec<u32>, // kích thước từng khung audio VBR
    pub gaps: u32,     // số lần bỏ qua vùng dữ liệu hỏng để quét tiếp
    pub skipped: u64,  // tổng byte đã bỏ qua trong các vùng đó
    pub gap_at: Vec<usize>, // chỉ số chunk đầu tiên sau mỗi vùng bỏ qua
}

pub fn flush(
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
pub fn scan(src: &Src, cfg: &Cfg, start: u64, end: u64, max_items: usize) -> Scan {
    let mut p = start;
    let mut vs: Vec<(u64, u32, bool)> = Vec::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut mode = 0u8; // 0 chưa có, 1 đang ở chunk video, 2 đang ở chunk audio
    let mut cur: Option<Au> = None;
    let mut items = 0usize;
    let mut last_good = start;
    let mut audio_n = 0u64;
    let mut asz: Vec<u32> = Vec::new();
    let (mut gaps, mut skipped) = (0u32, 0u64);

    let mut gap_at = Vec::new();

    loop {
        if max_items == 0 {
            qdlog::progress(p - start, end - start);
        }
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
        // vùng bị ghi đè toàn số 0: không phải khung audio
        let zero = src.vec_at(p, 64.min((end - p) as usize)).is_some_and(|b| b.len() == 64 && b.iter().all(|&x| x == 0));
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
        } else if !zero && audio_ok(src, cfg, p, end) {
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
        } else if let Some(sz) = cfg.vb.as_ref().filter(|_| !zero).and_then(|v| vbr_run(src, cfg, v, p, end).or_else(|| aac_parse_run(src, cfg, v, p, end))) {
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
            // Gặp vùng không đọc được giữa file: tìm điểm đồng bộ kế tiếp và quét tiếp thay vì dừng hẳn.
            if let Some(q) = Some(max_items == 0).filter(|&b| b).and_then(|_| resync(src, cfg, p, end)) {
                gaps += 1;
                gap_at.push(chunks.len());
                skipped += q - p;
                p = q;
                mode = 0;
                continue;
            }
            break;
        }
    }
    Scan { vs, chunks, items, last_good, audio_n, asz, gaps, skipped, gap_at }
}

/// Tối đa vùng được phép bỏ qua trong một lần đồng bộ lại.
const RESYNC_MAX: u64 = 64 << 20;

/// Ba NAL video hợp lệ liên tiếp từ q (hoặc NAL cuối cùng chạm đúng `end`); NAL đầu phải mở đầu một khung.
fn nals_chain(src: &Src, cfg: &Cfg, mut q: u64, end: u64) -> bool {
    for i in 0..3 {
        if q == end {
            return i > 0;
        }
        match nal_at(src, q, end, cfg) {
            Nal::Ok { len, typ, fm0 } => {
                if i == 0 && (typ == 1 || typ == 5) && !fm0 {
                    return false;
                }
                q += cfg.len_size as u64 + len;
            }
            // file xen kẽ dày (1-2 khung video mỗi chunk): sau NAL là audio
            _ => return i > 0 && audio::plausible(src, cfg, q, end),
        }
    }
    true
}

/// Tìm vị trí video hợp lệ đầu tiên sau `p` (cách tối đa RESYNC_MAX byte).
fn resync(src: &Src, cfg: &Cfg, p: u64, end: u64) -> Option<u64> {
    if cfg.mp4v {
        return None;
    }
    const BS: u64 = 1 << 20;
    let l = cfg.len_size;
    let lim = end.min(p.saturating_add(RESYNC_MAX));
    let mut off = p + 1;
    while off + l as u64 + 2 <= lim {
        let n = (lim - off).min(BS + 64) as usize;
        let buf = src.vec_at(off, n)?;
        let top = (BS as usize).min(n.saturating_sub(l + 2));
        for i in 0..top {
            if buf[i] == 0 && nal_head_ok(cfg, &buf[i + l..]) {
                let q = off + i as u64;
                if nals_chain(src, cfg, q, end) {
                    return Some(q);
                }
            }
        }
        off += BS;
    }
    None
}

/// Khung audio (offset, kích thước) của từng đoạn audio liên tiếp, theo thứ tự trong file.
pub fn audio_runs(sc: &Scan, cfg: &Cfg) -> Vec<Vec<(u64, u32)>> {
    let mut runs: Vec<Vec<(u64, u32)>> = Vec::new();
    let mut k = 0usize;
    for c in sc.chunks.iter().filter(|c| !c.video) {
        let mut off = c.off;
        let mut run: Vec<(u64, u32)> = Vec::with_capacity(c.count as usize);
        for _ in 0..c.count {
            let sz: u32 = if cfg.vb.is_some() {
                let s = sc.asz.get(k).copied().unwrap_or(0);
                k += 1;
                s
            } else {
                cfg.asz as u32
            };
            run.push((off, sz));
            off += sz as u64;
        }
        runs.push(run);
    }
    runs
}

pub fn probe(src: &Src, cfg: &Cfg, p: u64, end: u64, need: usize) -> bool {
    let r = scan(src, cfg, p, end, need);
    r.items >= need || (r.items >= 1 && r.last_good + 2000 >= end)
}
