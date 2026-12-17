//! Nhận biết audio (CBR / VBR), mẫu track phụ, và kiểm tra điểm biên giữa các loại dữ liệu.

use super::video::{nal_at, nal_head_ok, vhead, Nal};
use super::Cfg;
use crate::mp4::reference::Vb;
use crate::util::Src;

pub fn plaus0(src: &Src, cfg: &Cfg, q: u64, end: u64) -> bool {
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

pub fn sg(sig: &[(u16, u8)], b: &[u8]) -> bool {
    sig.iter().all(|&(j, v)| b.get(j as usize) == Some(&v))
}

/// Tại q có thể là NAL / khung audio, hoặc mẫu track phụ rồi tới NAL / khung audio.
pub fn plausible(src: &Src, cfg: &Cfg, q: u64, end: u64) -> bool {
    plaus0(src, cfg, q, end) || skip_fx(src, cfg, q, end).map_or(false, |r| plaus0(src, cfg, r, end))
}

/// Nếu tại p là mẫu track phụ đã học từ tham chiếu thì trả về vị trí ngay sau nó.
pub fn skip_fx(src: &Src, cfg: &Cfg, p: u64, end: u64) -> Option<u64> {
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

pub fn head_ok(v: &Vb, h: &[u8]) -> bool {
    if v.ns == 255 {
        // chỉ có parser AAC: kiểm tra yếu id phần tử đầu (SCE/CPE/LFE/DSE/FIL)
        return h.first().map_or(false, |b| matches!(b >> 5, 0 | 1 | 3 | 4 | 6));
    }
    if v.ns > 0 {
        let k = h.len() >= 2 && v.set[..v.ns as usize].contains(&((h[0] as u16) << 8 | h[1] as u16));
        return k || matches!(v.lead, Some(l) if h.len() >= 3 && h[..3] == l[..]);
    }
    // m3 = 0 (cách học cũ): byte thứ 3 không bị kiểm tra, lead = None -> hành vi y như trước.
    if h.len() >= 2
        && (h[0] ^ v.v[0]) & v.m[0] == 0
        && (h[1] ^ v.v[1]) & v.m[1] == 0
        && (h.len() < 3 || (h[2] ^ v.v3) & v.m3 == 0)
    {
        return true;
    }
    match v.lead {
        Some(l) => h.len() >= 3 && h[..3] == l[..],
        None => false,
    }
}

/// Khung AAC kết thúc bằng phần tử END (3 bit 111) rồi đệm 0 tới biên byte: kiểm tra tại biên q.
pub fn aac_end(d: &[u8], q: usize) -> bool {
    let b = d[q - 1];
    b != 0 && ((((d[q - 2] as u16) << 8 | b as u16) >> b.trailing_zeros()) & 7) == 7
}

/// Tối đa 3 NAL liên tiếp từ q; NAL đầu phải hợp lệ trọn vẹn (loại điểm kết thúc giả).
pub fn chain_ok(src: &Src, cfg: &Cfg, mut q: u64, end: u64) -> bool {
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

/// Đoạn khung AAC liên tiếp tại p, cắt bằng parser cú pháp. None: cú pháp sai -> dùng cách học đầu khung.
pub fn parse_run(src: &Src, cfg: &Cfg, v: &Vb, p: u64, end: u64) -> Option<Vec<u32>> {
    let (sf, l) = (v.sf as usize, cfg.len_size);
    let avail = end.checked_sub(p)?;
    let mut cap = avail.min(v.hi as u64 * 48);
    loop {
        let d = src.vec_at(p, cap as usize)?;
        let (mut out, mut st) = (Vec::new(), 0usize);
        let stop = loop {
            if st == d.len() {
                break cap == avail; // hết dữ liệu đúng ranh giới khung
            }
            if st > 0 {
                let fxh = cfg.fx.iter().any(|f| (d[st] ^ f.v[0]) & f.m[0] == 0);
                if nal_head_ok(cfg, d.get(st + l..).unwrap_or(&[])) || fxh {
                    let a = p + st as u64;
                    if chain_ok(src, cfg, a, end) || skip_fx(src, cfg, a, end).map_or(false, |r| plaus0(src, cfg, r, end)) {
                        break true;
                    }
                }
            }
            match super::aac_parse::frame_len(&d[st..], sf) {
                Some(n) => {
                    out.push(n as u32);
                    st += n;
                }
                None => break false,
            }
        };
        if stop {
            return Some(out).filter(|o| !o.is_empty());
        }
        let rest = d.len() - st;
        if cap < avail {
            if rest > v.hi * 2 {
                return None; // lỗi cú pháp thật, không phải do cửa sổ ngắn
            }
            if cap < 16 << 20 {
                cap = (cap * 4).min(avail).min(16 << 20);
                continue;
            }
            return None;
        }
        // cuối dữ liệu bị cắt giữa khung: bỏ khung dở
        return (!out.is_empty() && rest <= v.hi).then_some(out);
    }
}

/// Đoạn khung audio VBR liên tiếp bắt đầu tại p. Điểm cuối đoạn = chỗ bắt đầu NAL video / mẫu track phụ
/// hợp lệ (hoặc hết dữ liệu); biên khung bên trong chọn bằng DP: ứng viên = đầu khung khớp mặt nạ học được
/// (+ END của AAC), chi phí thấp nhất khi cỡ khung bằng giá trị phổ biến của tham chiếu.
pub fn vbr_run(src: &Src, cfg: &Cfg, v: &Vb, p: u64, end: u64) -> Option<Vec<u32>> {
    let mut h = [0u8; 3];
    let hn = (end.saturating_sub(p) as usize).min(3);
    if hn < 2 || !src.read_at(p, &mut h[..hn]) || !head_ok(v, &h[..hn]) {
        return None;
    }
    // AAC có parser: cắt khung theo cú pháp, điểm kết thúc đoạn chỉ xét tại ranh giới khung thật.
    if v.sf < 13 {
        if let Some(o) = parse_run(src, cfg, v, p, end) {
            return Some(o);
        }
    }
    let avail = end - p;
    let l = cfg.len_size;
    // Đoạn audio có thể dài hơn nhiều so với thường lệ (vd. video xen giữa bị mất): chưa thấy điểm kết thúc thì nhìn xa hơn.
    let mut cap = avail.min(v.hi as u64 * 48);
    let (d, found) = loop {
        let d = src.vec_at(p, cap as usize)?;
        let mut found: Option<usize> = None;
        for q in v.lo..d.len() {
            let fxh = cfg.fx.iter().any(|f| (d[q] ^ f.v[0]) & f.m[0] == 0);
            let hn = nal_head_ok(cfg, d.get(q + l..).unwrap_or(&[]));
            if (hn || fxh) && (!v.aac || aac_end(&d, q)) {
                let a = p + q as u64;
                if chain_ok(src, cfg, a, end) || skip_fx(src, cfg, a, end).map_or(false, |r| plaus0(src, cfg, r, end)) {
                    found = Some(q);
                    break;
                }
            }
        }
        if found.is_some() || cap >= avail || cap >= (16 << 20) {
            break (d, found);
        }
        cap = (cap * 4).min(avail).min(16 << 20);
    };
    let cap = cap as usize;
    let (n, tail) = match found {
        Some(q) => (q, false),
        None if cap as u64 == avail => (cap, true), // hết dữ liệu
        None => return None,
    };
    let d = &d[..n];
    // đoạn chứa vùng bị ghi đè toàn 0: đừng chia bừa thành khung, để resync bỏ qua
    let mut zeros = 0usize;
    if d.iter().any(|&b| {
        zeros = if b == 0 { zeros + 1 } else { 0 };
        zeros >= 64
    }) {
        return None;
    }
    let cand = |q: usize| q + 1 < n && head_ok(v, &d[q..]) && (!v.aac || aac_end(d, q));
    // Chế độ mạnh: đầu khung (3 byte) + END của AAC đủ tin cậy -> cắt tại ứng viên đầu tiên cách >= lo.
    // (DP theo "cỡ phổ biến" sẽ gộp các khung khi cỡ khung dao động rộng.) Không cắt trọn được thì dùng DP cũ.
    if v.strong {
        let mut out: Vec<u32> = Vec::new();
        let mut st = 0usize;
        while st < n {
            let mut nx: Option<usize> = None;
            for q in st + v.lo..=(st + v.hi).min(n) {
                let ok = if q == n { !tail || !v.aac || aac_end(d, n) } else { cand(q) };
                if ok {
                    nx = Some(q);
                    break;
                }
            }
            match nx {
                Some(q) => {
                    out.push((q - st) as u32);
                    st = q;
                }
                None => break,
            }
        }
        // cuối file bị cắt giữa khung: bỏ khung dở
        if st == n || (tail && !out.is_empty() && n - st <= v.hi) {
            return Some(out).filter(|o| !o.is_empty());
        }
    }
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

/// Dự phòng cho AAC: mặt nạ đầu khung học từ tham chiếu có thể quá chặt (max_sfb / window_shape đổi theo
/// nội dung âm thanh) nên khung audio hợp lệ vẫn bị từ chối. Ở đây chỉ kiểm tra loại phần tử đầu rồi để
/// parser cú pháp AAC quyết định (parser sai cú pháp thì trả None, không đoán).
pub fn aac_parse_run(src: &Src, cfg: &Cfg, v: &Vb, p: u64, end: u64) -> Option<Vec<u32>> {
    if !v.aac || v.sf >= 13 {
        return None;
    }
    let mut w = *v;
    w.ns = 255;
    let mut h = [0u8; 1];
    if !src.read_at(p, &mut h) || !head_ok(&w, &h) {
        return None;
    }
    parse_run(src, cfg, &w, p, end)
}

pub fn audio_ok(src: &Src, cfg: &Cfg, p: u64, end: u64) -> bool {
    if cfg.asz == 0 || p + cfg.asz > end {
        return false;
    }
    match src.byte(p) {
        Some(b) if cfg.top3[(b >> 5) as usize] => plausible(src, cfg, p + cfg.asz, end),
        _ => false,
    }
}
