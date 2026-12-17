//! miss-moov: khôi phục MP4 (H.264 / H.265 / MPEG-4) bị mất moov/ftyp hoặc bị cắt cụt bằng file tham chiếu cùng thiết bị.
//!
//! Cách dùng: miss-moov <good.mp4 | profile.qdp | thư mục profile> <bad.mp4> [-vid] [-aud] [--2track]
//!           (profile.qdp tạo bằng mkprofile.py, dùng thay file tham chiếu;
//!            thư mục: tự chọn profile .qdp khớp nhất với file hỏng, xem pick.rs)
//!
//! Các bước (chế độ thư mục có thêm bước 0: pick - chọn profile, đánh số lại 1/3..3/3):
//!  1. mp4::reference  - học cấu hình từ file tham chiếu
//!  2. scan::locate    - tìm mdat trong file hỏng
//!  3. scan            - quét mẫu video/audio
//!  4. build           - dựng moov mới, chọn bố cục
//!  5. build::output   - ghi file
//!  (-vid/-aud: bước 4-5 thay bằng extract - xuất luồng thô)

mod build;
mod extract;
mod log;
mod mp4;
mod pick;
mod scan;
mod sync;
mod util;

use std::path::Path;

use build::moov::{durs_rle, NewTrack};
use build::output;
use mp4::profile;
use mp4::reference::{analyze_ref, RefTrack};
use qdcore::io::{check_output, default_out};
use util::{Res, Src};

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

struct Opts {
    vid: bool,
    aud: bool,
    two: bool,
    sync: bool,
}

fn run(good: &str, bad: &str, o: &Opts) -> Res<()> {
    let (mut two, raw) = (o.two, o.vid || o.aud);
    let out = default_out(bad, "mp4").to_string_lossy().into_owned();
    if !raw {
        check_output(&out, &[Path::new(good), Path::new(bad)])?;
    }

    let bsrc = Src::open(bad)?;
    log::head(good, bad, bsrc.len);

    // Thư mục: chọn profile khớp nhất trước, rồi chạy như khi đưa thẳng file .qdp
    let dir = Path::new(good).is_dir();
    let picked: String;
    let good: &str = if dir {
        log::set_total(3);
        log::step(1, "SELECT PROFILE");
        picked = pick::pick(Path::new(good), bad)?.to_string_lossy().into_owned();
        &picked
    } else {
        good
    };
    let sb = dir as u8;
    let rsrc = Src::open(good)?;

    let is_qdp = profile::is_profile(&rsrc);
    log::step(sb + 1, if is_qdp { "LOAD PROFILE" } else { "ANALYZE REFERENCE" });
    let ri = if is_qdp { profile::load(&rsrc)? } else { analyze_ref(&rsrc)? };
    let cfg = scan::Cfg::from_ref(&ri);
    log::reference(&ri);

    log::step(sb + 2, if raw { "EXTRACT" } else { "REPAIR" });
    let loc = scan::locate::locate(&bsrc, &cfg)
        .ok_or("no valid mdat found (other device/config, or encrypted?)")?;
    let sc = scan::scan(&bsrc, &cfg, loc.data_start, loc.end, 0);
    let nv = sc.vs.len() as u64;
    let na = sc.audio_n;
    let mut rec = log::Rec {
        len: bsrc.len,
        good: sc.last_good,
        nv,
        keys: sc.vs.iter().filter(|x| x.2).count() as u64,
        vid: 0.0,
        aud: vec![(na, 0.0)],
        has_aud: ri.soun.is_some(),
        unit: if cfg.mp4v { "VOP" } else { "NAL" },
    };
    if nv == 0 {
        rec.good = 0;
        log::summary(&rec);
        return Err("no output file created".into());
    }
    // fps thật từ file hỏng (nếu khác profile thì dùng fps phát hiện được)
    let mut ri = ri;
    // File tham chiếu đã remux (ffmpeg/trình cắt) thường chỉ còn 1 track: track 2 dùng chung cấu hình.
    if two && ri.soun2.is_none() && ri.soun.is_some() {
        ri.soun2 = ri.soun.clone();
        log::note("reference has 1 audio track: reusing its config for track 2");
    }
    let prof_fps = ri.vide.count as f64 * ri.vide.media_ts as f64 / ri.vide.dur as f64;
    if let Some(f) = ri.soun.as_ref().and_then(|a| scan::fps::detect(&sc, a, if ri.soun2.is_some() { 2 } else { 1 })) {
        if !two && (prof_fps / f - 2.0).abs() < 0.05 {
            log::note("detected fps is half of the reference: the file probably has 2 audio tracks, add --2track");
        }
        if (f - prof_fps).abs() / f > 0.005 {
            log::note(&format!("fps detected {:.3} (profile {:.3}): using detected value", f, prof_fps));
            scan::fps::apply(&mut ri.vide, f);
        }
    }
    // audio dài gấp đôi / bằng nửa video: chọn sai số track
    if o.sync && ri.soun2.is_some() {
        if let Some(a) = ri.soun.as_ref() {
            let vs = nv as f64 * ri.vide.dur as f64 / ri.vide.count as f64 / ri.vide.media_ts as f64;
            let au = na as f64 * a.dur as f64 / a.count as f64 / a.media_ts as f64;
            let r = au / if two { 2.0 } else { 1.0 } / vs;
            if !two && (r - 2.0).abs() < 0.1 {
                two = true;
                log::note("sync: audio is 2x the video: using --2track");
            } else if two && (r - 0.5).abs() < 0.03 {
                two = false;
                log::note("sync: audio is half the video: ignoring --2track");
            }
        }
    }
    let (vdurs, vmd) = durs_rle(nv, &ri.vide);
    rec.vid = log::secs(vmd, ri.vide.media_ts);
    if raw {
        return extract::run_raw(&bsrc, &ri, &cfg, &sc, good, bad, o.vid, o.aud, two, &mut rec);
    }
    let data_len = sc.last_good - loc.data_start;
    if loc.hdr == 8 && data_len + 8 > u32::MAX as u64 {
        return Err("mdat > 4GB but original header is 8B".into());
    }

    let mut vt = NewTrack {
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
            let (fa, fb) = extract::split_two(&bsrc, &cfg, &runs, rt, rt2);
            ats.push(mk_audio(&fa, rt));
            ats.push(mk_audio(&fb, rt2));
        } else {
            let (d, md) = durs_rle(na, rt);
            ats.push(NewTrack {
                n: na,
                sizes: sc.asz.clone(),
                const_size: rt.const_size,
                chunks: sc.chunks.iter().filter(|c| !c.video).map(|c| (c.off, c.count)).collect(),
                sync: Vec::new(),
                durs: d,
                media_dur: md,
            });
        }
    } else if two {
        return Err("--2track: no audio recovered".into());
    }
    let mut unsolved = false;
    if let (true, Some(a), true) = (o.sync, ri.soun.as_ref(), !ats.is_empty()) {
        let v = ri.vide.dur as f64 / ri.vide.count as f64 / ri.vide.media_ts as f64;
        let au = a.dur as f64 / a.count as f64 / a.media_ts as f64 / ats.len() as f64;
        let rep = sync::measure(&sc.chunks, &sc.gap_at, v, au);
        for &(g, j) in &rep.jumps {
            let at: u64 = sc.chunks[..g].iter().filter(|c| c.video).map(|c| c.count as u64).sum();
            log::note(&format!("sync: {:.2}s of {} lost at {:.2}s", j.abs(), if j > 0.0 { "video" } else { "audio" }, at as f64 * v));
        }
        if rep.bad_rate() {
            unsolved = true;
            qdlog::warn(&format!("A/V drifts steadily by {:.1}%: wrong profile, fps or sample rate", rep.slope * 100.0));
        }
        if !unsolved {
            let tss: Vec<u32> = [ri.soun.as_ref(), ri.soun2.as_ref()].iter().flatten().map(|t| t.media_ts).collect();
            sync::compensate(&rep, &sc.chunks, &mut vt, ri.vide.media_ts, &mut ats, &tss);
            let end = log::secs(vt.media_dur, ri.vide.media_ts);
            rec.vid = end;
            for (t, &ts) in ats.iter_mut().zip(&tss) {
                let cut = sync::trim_tail(t, ts, end);
                if cut > 0.0 {
                    log::note(&format!("sync: trimmed {:.2}s of audio after the end of video", cut));
                }
            }
        }
    }
    rec.aud = ats
        .iter()
        .zip([ri.soun.as_ref(), ri.soun2.as_ref()])
        .filter_map(|(a, rt)| Some((a.n, log::secs(a.media_dur, rt?.media_ts))))
        .collect();

    log::summary(&rec);
    if sc.gaps > 0 {
        log::note(&format!("resynced {} time(s), skipped {} unreadable bytes inside the data", sc.gaps, sc.skipped));
    }
    if !two && !ats.is_empty() && ri.soun2.is_some() {
        log::note("reference has 2 audio tracks; add --2track if the audio comes out 2x too long");
    }
    let atr: Vec<&NewTrack> = ats.iter().collect();
    let plan = output::plan(&ri, &vt, &atr, &loc, data_len)?;
    log::row("Build", &plan.layout.label(plan.shift));
    log::warnings(&rec);

    output::write(&bsrc, &out, &loc, &plan, data_len)?;
    log::saved(&out, rec.dur());
    // không tự sửa được: xuất thêm luồng thô để ghép tay
    if unsolved {
        extract::video(&bsrc, &ri, &sc, good, bad)?;
        if let Some(rt) = &ri.soun {
            if two {
                let (fa, fb) = extract::split_two(&bsrc, &cfg, &runs, rt, ri.soun2.as_ref().unwrap_or(rt));
                extract::audio(&bsrc, &fa, rt, good, bad, Some(1))?;
                extract::audio(&bsrc, &fb, ri.soun2.as_ref().unwrap_or(rt), good, bad, Some(2))?;
            } else {
                let f: Vec<(u64, u32)> = scan::audio_runs(&sc, &cfg).into_iter().flatten().collect();
                extract::audio(&bsrc, &f, rt, good, bad, None)?;
            }
        }
    }
    Ok(())
}

/// Tham số đã được apps/cli kiểm tra (đúng 2 file + tuỳ chọn hợp lệ).
pub fn cli(args: Vec<String>) {
    let mut o = Opts { vid: false, aud: false, two: false, sync: false };
    let mut pos: Vec<String> = Vec::new();
    for s in args {
        match s.as_str() {
            "-vid" => o.vid = true,
            "-aud" => o.aud = true,
            "--2track" => o.two = true,
            "--sync" => o.sync = true,
            _ => pos.push(s),
        }
    }
    qdlog::run(|| run(&pos[0], &pos[1], &o));
}
