//! Chọn profile .qdp phù hợp nhất với file hỏng từ cả một thư mục.
//!
//! Chỉ đọc một mẫu nhỏ ở đầu file hỏng (16 MB, nới lên 64 / 100 MB nếu chưa phân thắng bại), nên thời gian
//! không phụ thuộc kích thước file. Các bước:
//!  1. Quét thư mục (đệ quy), nạp từng .qdp; file không phải QDP1 bị bỏ qua.
//!  2. Gom profile theo cấu hình quét (`scan_key`): cùng codec / audio / chữ ký thì chỉ quét mẫu một lần.
//!  3. Quét mẫu bằng chính bộ quét của tool (locate + scan), song song nhiều luồng.
//!  4. Chấm điểm 0..100: độ dài dữ liệu hợp lệ liên tục (60) + số khung đọc được (10) + (audio khớp 10 + fps khớp
//!     fps đo được 20) x độ dài hợp lệ.
//!  5. Xếp hạng, ghi top 3 vào log, trả về profile điểm cao nhất.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::thread;

use crate::mp4::profile;
use crate::mp4::reference::{RefInfo, RefTrack, Vb};
use crate::scan::{self, fps, locate, Cfg, Scan};
use crate::util::{Res, Src};

/// Kích thước mẫu lần lượt thử (byte đầu của file hỏng).
const CAPS: [u64; 3] = [16 << 20, 64 << 20, 100 << 20];
const MAX_FILES: usize = 5000;
const MAX_DEPTH: usize = 8;
const TOP: usize = 3;
/// Dừng nới mẫu khi hạng 1 hơn hạng 2 từ ngần này điểm.
const DECISIVE: u32 = 5;
/// Phần cuối mẫu bị cắt giữa chừng không tính là lỗi.
const TAIL_OK: u64 = 2 << 20;

struct Cand {
    path: PathBuf,
    ri: RefInfo,
    key: u64,
}

struct Eval {
    start: u64,
    win: u64,
    sc: Scan,
}

struct Score {
    total: u32,
    cover: f64,
    fps: Option<f64>,
    why: String,
}

fn collect(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut es: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    es.sort();
    for p in es {
        if out.len() >= MAX_FILES {
            return;
        }
        if p.is_dir() {
            if depth < MAX_DEPTH {
                collect(&p, depth + 1, out);
            }
        } else if p.extension().map_or(false, |e| e.eq_ignore_ascii_case("qdp")) {
            out.push(p);
        }
    }
}

fn vb_key(h: &mut DefaultHasher, v: &Vb) {
    (v.lo, v.hi, v.mode, v.m, v.v, v.aac, v.m3).hash(h);
    (v.v3, v.lead, v.strong, v.set, v.ns, v.sf).hash(h);
}

fn track_key(h: &mut DefaultHasher, t: &RefTrack) {
    (t.codec, t.len_size, t.const_size, t.top3, t.max_size).hash(h);
    t.sig.hash(h);
    match &t.vb {
        Some(v) => {
            1u8.hash(h);
            vb_key(h, v);
        }
        None => 0u8.hash(h),
    }
}

/// Hai profile cùng `scan_key` cho kết quả quét mẫu y hệt nhau (khác nhau chỉ ở fps, độ phân giải...).
fn scan_key(ri: &RefInfo) -> u64 {
    let mut h = DefaultHasher::new();
    track_key(&mut h, &ri.vide);
    match &ri.soun {
        Some(a) => track_key(&mut h, a),
        None => 0u8.hash(&mut h),
    }
    ri.soun2.is_some().hash(&mut h);
    for f in &ri.fx {
        (f.size, f.m, f.v).hash(&mut h);
    }
    h.finish()
}

fn prof_fps(ri: &RefInfo) -> f64 {
    if ri.vide.dur == 0 {
        return 0.0;
    }
    ri.vide.count as f64 * ri.vide.media_ts as f64 / ri.vide.dur as f64
}

/// Quét mẫu: chỉ nhìn `cap` byte đầu file hỏng, nên `locate` cũng bị chặn trong khoảng đó.
fn eval(bad: &str, cap: u64, ri: &RefInfo) -> Option<Eval> {
    let mut src = Src::open(bad).ok()?;
    src.len = src.len.min(cap);
    let cfg = Cfg::from_ref(ri);
    let loc = locate::locate(&src, &cfg)?;
    // max_items > 0: không in tiến trình, không đồng bộ lại; dừng ở chỗ đầu tiên không đọc được
    let sc = scan::scan(&src, &cfg, loc.data_start, loc.end, 1 << 20);
    Some(Eval { start: loc.data_start, win: loc.end.saturating_sub(loc.data_start), sc })
}

fn eval_all(bad: &str, cap: u64, cands: &[Cand], uniq: &[usize]) -> HashMap<u64, Option<Eval>> {
    let n = thread::available_parallelism().map_or(2, |x| x.get()).min(8).min(uniq.len().max(1));
    let mut out = HashMap::new();
    thread::scope(|s| {
        let hs: Vec<_> = (0..n)
            .map(|t| {
                s.spawn(move || {
                    uniq.iter().skip(t).step_by(n).map(|&i| (cands[i].key, eval(bad, cap, &cands[i].ri))).collect::<Vec<_>>()
                })
            })
            .collect();
        for h in hs {
            if let Ok(v) = h.join() {
                out.extend(v);
            }
        }
    });
    out
}

fn score(ri: &RefInfo, ev: Option<&Eval>) -> Score {
    let Some(ev) = ev else {
        return Score { total: 0, cover: 0.0, fps: None, why: "no mdat found in the sample".into() };
    };
    let sc = &ev.sc;
    let clean = sc.last_good.saturating_sub(ev.start);
    let cover = if ev.win == 0 {
        0.0
    } else if ev.win.saturating_sub(clean) <= TAIL_OK {
        1.0
    } else {
        (clean as f64 / ev.win as f64).min(1.0)
    };
    let nv = sc.vs.len();
    // Điểm chính: độ dài dữ liệu hợp lệ liên tục (60) + số khung đọc được (10, tối đa 30 khung).
    // Audio / fps chỉ có giá trị khi dữ liệu đã đọc được tương đối dài nên nhân với `cover`.
    let mut total = (cover * 60.0).round() as u32 + (nv.min(30) as u32 * 10 + 15) / 30;
    let mut bonus = 0.0;
    if ri.soun.is_some() == (sc.audio_n > 0) {
        bonus += 10.0;
    }
    let pf = prof_fps(ri);
    let tracks = if ri.soun2.is_some() { 2 } else { 1 };
    let det = ri.soun.as_ref().and_then(|a| fps::detect(sc, a, tracks));
    let mut why = format!("{} fr, {}% clean", nv, (cover * 100.0) as u32);
    match det {
        Some(f) if pf > 0.0 && (f - pf).abs() / f < 0.005 => {
            bonus += 20.0;
            why += ", fps ok";
        }
        Some(f) if pf > 0.0 && (f - pf).abs() / f < 0.02 => {
            bonus += 8.0;
            why += &format!(", fps {:.2} vs {:.2}", pf, f);
        }
        Some(f) => why += &format!(", fps {:.2} vs {:.2}", pf, f),
        None => bonus += 10.0, // chưa đủ audio để đo fps: trung lập
    }
    total += (bonus * cover).round() as u32;
    if nv == 0 {
        total = 0;
        why = "no video frames parsed".into();
    }
    Score { total, cover, fps: det, why }
}

/// Đã phân thắng bại, hoặc nới mẫu cũng không giúp gì thêm.
fn decisive(r: &[(Score, usize)], cands: &[Cand]) -> bool {
    if r.len() < 2 || r[0].0.cover < 0.5 {
        return true;
    }
    if r[0].0.total >= r[1].0.total + DECISIVE {
        return true;
    }
    let (a, b) = (&cands[r[0].1], &cands[r[1].1]);
    a.key == b.key && (prof_fps(&a.ri) - prof_fps(&b.ri)).abs() < 0.005 * prof_fps(&a.ri).max(1.0)
}

fn show(dir: &Path, p: &Path) -> String {
    p.strip_prefix(dir).unwrap_or(p).display().to_string()
}

pub fn pick(dir: &Path, bad: &str) -> Res<PathBuf> {
    let mut files = Vec::new();
    collect(dir, 0, &mut files);
    if files.is_empty() {
        return Err(format!("no .qdp profile found in '{}'", dir.display()));
    }
    let mut cands: Vec<Cand> = Vec::new();
    for p in &files {
        let ri = p
            .to_str()
            .and_then(|s| Src::open(s).ok())
            .filter(profile::is_profile)
            .and_then(|s| profile::load(&s).ok());
        if let Some(ri) = ri {
            cands.push(Cand { path: p.clone(), key: scan_key(&ri), ri });
        }
    }
    if cands.is_empty() {
        return Err(format!("no valid QDP1 profile in '{}' ({} file(s) skipped)", dir.display(), files.len()));
    }
    let mut seen: HashMap<u64, usize> = HashMap::new();
    let mut uniq: Vec<usize> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        if seen.insert(c.key, i).is_none() {
            uniq.push(i);
        }
    }
    let skipped = files.len() - cands.len();
    let mut s = format!("{} files, {} unique configs", cands.len(), uniq.len());
    if skipped > 0 {
        s += &format!(", {} skipped", skipped);
    }
    qdlog::row("Profiles", &s);

    let file_len = std::fs::metadata(bad).map_err(|e| format!("cannot open '{}': {}", bad, e))?.len();
    let mut ranked: Vec<(Score, usize)> = Vec::new();
    let mut used = CAPS[0];
    for &cap in &CAPS {
        used = cap.min(file_len);
        let evs = eval_all(bad, cap, &cands, &uniq);
        ranked = cands.iter().enumerate().map(|(i, c)| (score(&c.ri, evs.get(&c.key).and_then(|e| e.as_ref())), i)).collect();
        ranked.sort_by(|a, b| b.0.total.cmp(&a.0.total).then_with(|| cands[a.1].path.cmp(&cands[b.1].path)));
        if cap >= file_len || decisive(&ranked, &cands) {
            break;
        }
    }
    qdlog::row("Sample", &format!("{} from the start of the file", qdlog::size(used)));

    let best = &ranked[0];
    if best.0.total == 0 {
        return Err("no profile in the folder matches this file (other device/config, or encrypted?)".into());
    }
    if let Some(f) = ranked.iter().find_map(|r| r.0.fps) {
        qdlog::row("Detected", &format!("{:.3} fps (from audio/video interleave)", f));
    }
    for (k, (sc, i)) in ranked.iter().take(TOP).enumerate() {
        qdlog::row(&format!("#{}", k + 1), &format!("{:>3}  {}  {}", sc.total, show(dir, &cands[*i].path), sc.why));
    }
    let ties = ranked.iter().take_while(|r| r.0.total == best.0.total).count();
    if ties > 1 {
        qdlog::note(&format!("{} profiles tie at {}; using the first", ties, best.0.total));
    }
    if ties > 1 {
        let mut f: Vec<String> = ranked.iter().take(ties).map(|r| format!("{:.2}", prof_fps(&cands[r.1].ri))).collect();
        f.dedup();
        f.sort();
        f.dedup();
        if f.len() > 1 && ranked[0].0.fps.is_none() {
            qdlog::warn(&format!("fps could not be measured; tied profiles differ in fps ({})", f.join(" / ")));
        }
    }
    if best.0.cover < 0.5 {
        qdlog::warn(&format!("low confidence: only {}% of the sample parses with this profile", (best.0.cover * 100.0) as u32));
    }
    let path = cands[best.1].path.clone();
    qdlog::row("Result", &show(dir, &path));
    Ok(path)
}
