//! miss-moov: khôi phục MP4 (H.264 / H.265 / MPEG-4) bị mất moov/ftyp hoặc bị cắt cụt bằng file tham chiếu cùng thiết bị.
//!
//! Cách dùng: miss-moov <good.mp4> <bad.mp4> [out]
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
use mp4::reference::analyze_ref;
use util::{Res, Src};

fn run(good: &str, bad: &str, out_arg: Option<&str>) -> Res<()> {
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

    log::step(4, "Build moov");
    let plan = output::plan(&ri, &vt, at.as_ref(), &loc, data_len)?;

    log::step(5, &format!("Write: {}", out));
    log::info(&format!("layout: {}", plan.layout.label(plan.shift)));
    output::write(&bsrc, &out, &loc, &plan, data_len)?;

    let mut summary = format!("Done. video {}", log::fmt_time(vt.media_dur, ri.vide.media_ts));
    if let (Some(a), Some(rt)) = (&at, &ri.soun) {
        summary.push_str(&format!(" | audio {}", log::fmt_time(a.media_dur, rt.media_ts)));
    }
    log::done(&summary, &out);
    Ok(())
}

fn main() {
    let a: Vec<String> = env::args().collect();
    if a.len() < 3 || a.len() > 4 {
        log::usage();
        process::exit(2);
    }
    let out = a.get(3).map(|s| s.as_str());
    if let Err(e) = run(&a[1], &a[2], out) {
        log::error(&e);
        process::exit(1);
    }
}
