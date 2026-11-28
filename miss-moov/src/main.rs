//! miss-moov: khôi phục MP4 (H.264 / H.265 / MPEG-4) bị mất moov/ftyp hoặc bị cắt cụt bằng file tham chiếu cùng thiết bị.
//!
//! Cách dùng: miss-moov <good.mp4> <bad.mp4> [out] [--2track]
//!
//! Các bước:
//!  1. mp4::reference  - học cấu hình từ file tham chiếu
//!  2. scan::locate    - tìm mdat trong file hỏng
//!  3. scan            - quét mẫu video/audio
//!  4. build           - dựng moov mới, chọn bố cục
//!  5. build::output   - ghi file

mod build;
mod log;
mod mp4;
mod scan;
mod util;

use std::env;
use std::path::Path;
use std::process;

use build::moov::{durs_rle, NewTrack};
use build::output;
use mp4::reference::{analyze_ref, RefTrack};
use util::{Res, Src};

/// --2track: mỗi đoạn audio liên tiếp chia đôi, nửa đầu cho track 1, nửa sau cho track 2.
fn split_halves(runs: &[Vec<(u64, u32)>]) -> (Vec<(u64, u32)>, Vec<(u64, u32)>) {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for r in runs {
        let h = r.len() / 2;
        a.extend_from_slice(&r[..h]);
        b.extend_from_slice(&r[h..]);
    }
    (a, b)
}

fn std_of(v: &[(u64, u32)]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let n = v.len() as f64;
    let mean = v.iter().map(|x| x.1 as f64).sum::<f64>() / n;
    (v.iter().map(|x| (x.1 as f64 - mean).powi(2)).sum::<f64>() / n).sqrt()
}

fn mk_audio(frames: &[(u64, u32)], rt: &RefTrack) -> NewTrack {
    let (d, md) = durs_rle(frames.len() as u64, rt);
    NewTrack {
        n: frames.len() as u64,
        sizes: frames.iter().map(|f| f.1).collect(),
        const_size: rt.const_size,
        chunks: frames.iter().map(|f| (f.0, 1u32)).collect(),
        sync: Vec::new(),
        durs: d,
        media_dur: md,
    }
}

fn run(good: &str, bad: &str, out_arg: Option<&str>, two: bool) -> Res<()> {
    let out = match out_arg {
        Some(o) => o.to_string(),
        None => output::default_out(bad),
    };
    if Path::new(&out) == Path::new(bad) || Path::new(&out) == Path::new(good) {
        return Err("output path equals an input path".into());
    }

    let rsrc = Src::open(good)?;
    let bsrc = Src::open(bad)?;

    log::step(1, &format!("Reference: {}", good));
    let ri = analyze_ref(&rsrc)?;
    let cfg = scan::Cfg::from_ref(&ri);
    log::info(&format!(
        "video {} | audio {}",
        if cfg.mp4v {
            "MPEG-4 Part 2".to_string()
        } else if cfg.hevc {
            format!("H.265/HEVC (NAL {}B)", cfg.len_size)
        } else {
            format!("H.264 (NAL {}B)", cfg.len_size)
        },
        match (&cfg.vb, cfg.asz) {
            (Some(v), _) => format!("VBR {}-{}B (mode {}B)", v.lo, v.hi, v.mode),
            (None, a) if a > 0 => format!("CBR {}B", a),
            _ => "none".to_string(),
        }
    ));

    log::step(2, &format!("Locate mdat: {} ({} B)", bad, bsrc.len));
    let loc = scan::locate::locate(&bsrc, &cfg)
        .ok_or("no valid mdat found (other device/config, or encrypted?)")?;
    log::info(&format!("data @{} | mdat hdr {}B", loc.data_start, loc.hdr));

    log::step(3, "Scan samples");
    let mut sc = scan::scan(&bsrc, &cfg, loc.data_start, loc.end, 0);
    if sc.vs.is_empty() {
        return Err("no video frames recovered".into());
    }
    let nv = sc.vs.len() as u64;
    let na = sc.audio_n;
    let data_len = sc.last_good - loc.data_start;
    log::info(&format!("video {} | audio {} | valid {} B", nv, na, data_len));
    if loc.hdr == 8 && data_len + 8 > u32::MAX as u64 {
        return Err("mdat > 4GB but original header is 8B".into());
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
    let runs = if two { scan::audio_runs(&sc, &cfg) } else { Vec::new() };
    let mut ats: Vec<NewTrack> = Vec::new();
    if let (Some(rt), true) = (&ri.soun, na > 0) {
        if two {
            let rt2 = ri.soun2.as_ref().ok_or("--2track: reference has no second audio track")?;
            let (mut fa, mut fb) = split_halves(&runs);
            // track nào là track nào: so độ lệch chuẩn kích thước khung với tham chiếu
            let (r1, r2) = (rt.std, rt2.std);
            if !fa.is_empty()
                && !fb.is_empty()
                && r1.max(r2) > 1.2 * r1.min(r2)
                && (r1 > r2) != (std_of(&fa) > std_of(&fb))
            {
                std::mem::swap(&mut fa, &mut fb);
                log::info("2 tracks: halves swapped to match reference");
            }
            log::info(&format!("2 audio tracks: {} + {} frames", fa.len(), fb.len()));
            ats.push(mk_audio(&fa, rt));
            ats.push(mk_audio(&fb, rt2));
        } else {
            let (d, md) = durs_rle(na, rt);
            ats.push(NewTrack {
                n: na,
                sizes: std::mem::take(&mut sc.asz),
                const_size: rt.const_size,
                chunks: sc.chunks.iter().filter(|c| !c.video).map(|c| (c.off, c.count)).collect(),
                sync: Vec::new(),
                durs: d,
                media_dur: md,
            });
            if ri.soun2.is_some() {
                log::info("note: reference has 2 audio tracks; add --2track if the audio comes out 2x too long");
            }
        }
    } else if two {
        return Err("--2track: no audio recovered".into());
    }

    log::step(4, "Build moov");
    let atr: Vec<&NewTrack> = ats.iter().collect();
    let plan = output::plan(&ri, &vt, &atr, &loc, data_len)?;

    log::step(5, &format!("Write: {}", out));
    log::info(&format!("layout: {}", plan.layout.label(plan.shift)));
    output::write(&bsrc, &out, &loc, &plan, data_len)?;

    let mut summary = format!("Done. video {}", log::fmt_time(vt.media_dur, ri.vide.media_ts));
    for (i, a) in ats.iter().enumerate() {
        let rt = if i == 0 { ri.soun.as_ref() } else { ri.soun2.as_ref() };
        if let Some(rt) = rt {
            summary.push_str(&format!(" | audio{} {}", i + 1, log::fmt_time(a.media_dur, rt.media_ts)));
        }
    }
    log::done(&summary, &out);
    Ok(())
}

fn main() {
    let raw: Vec<String> = env::args().skip(1).collect();
    let two = raw.iter().any(|s| s == "--2track");
    let a: Vec<&String> = raw.iter().filter(|s| !s.starts_with("--")).collect();
    if a.len() < 2 || a.len() > 3 || raw.iter().any(|s| s.starts_with("--") && s != "--2track") {
        log::usage();
        process::exit(2);
    }
    let out = a.get(2).map(|s| s.as_str());
    if let Err(e) = run(a[0], a[1], out, two) {
        log::error(&e);
        process::exit(1);
    }
}
