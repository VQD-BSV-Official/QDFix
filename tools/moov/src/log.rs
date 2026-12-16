//! Log riêng của miss-moov; phần dùng chung nằm ở crate `qdlog`.

use crate::extract::{esds_info, param_sets};
use qdcore::io::u16_at;
use std::sync::atomic::{AtomicU8, Ordering};
use crate::mp4::reference::RefInfo;

pub use qdlog::{note, row, saved, secs};
use qdlog::{pair, pct, size, SEP};

/// Số liệu sau khi quét, dùng cho Found / Recovered / Skipped / Warning.
pub struct Rec {
    pub len: u64,  // kích thước file đầu vào
    pub good: u64, // offset cuối của dữ liệu quét hợp lệ
    pub nv: u64,
    pub keys: u64,
    pub vid: f64,
    pub aud: Vec<(u64, f64)>, // (số khung, giây) mỗi track; giây = 0: không có thời lượng
    pub has_aud: bool,
    pub unit: &'static str, // NAL | VOP
}

impl Rec {
    pub fn dur(&self) -> f64 {
        self.aud.iter().map(|a| a.1).fold(self.vid, f64::max)
    }
}

pub fn head(good: &str, bad: &str, len: u64) {
    qdlog::head(Some(good), bad, len);
}

/// Tổng số bước hiển thị trong `[n/of]`: 2, hoặc 3 khi chạy ở chế độ thư mục profile.
static TOTAL: AtomicU8 = AtomicU8::new(2);

pub fn set_total(n: u8) {
    TOTAL.store(n, Ordering::Relaxed);
}

pub fn step(n: u8, title: &str) {
    qdlog::step(n, TOTAL.load(Ordering::Relaxed), title);
}

/// Dòng Format: codec/profile/độ phân giải/fps của video và codec/tần số/kênh của audio.
pub fn reference(ri: &RefInfo) {
    let v = &ri.vide;
    let mut s = match &v.codec {
        b"avc1" | b"avc3" => match param_sets(&v.stsd, false).first().filter(|p| p.len() >= 4) {
            Some(p) => {
                let n = match p[1] {
                    66 => "Baseline".to_string(),
                    77 => "Main".to_string(),
                    88 => "Extended".to_string(),
                    100 => "High".to_string(),
                    110 => "High10".to_string(),
                    122 => "High422".to_string(),
                    244 => "High444".to_string(),
                    x => format!("P{}", x),
                };
                format!("H.264 {}@{}.{}", n, p[3] / 10, p[3] % 10)
            }
            None => "H.264".to_string(),
        },
        b"hvc1" | b"hev1" => "H.265".to_string(),
        b"mp4v" => "MPEG-4".to_string(),
        c => String::from_utf8_lossy(c).trim().to_string(),
    };
    if let (Some(w), Some(h)) = (u16_at(&v.stsd, 40), u16_at(&v.stsd, 42)) {
        s += &format!(" {}x{}", w, h);
    }
    if v.dur > 0 {
        s += &format!(" {:.2}fps", v.count as f64 * v.media_ts as f64 / v.dur as f64);
    }
    if let Some(a) = &ri.soun {
        let c = match &a.codec {
            b"mp4a" => match esds_info(&a.stsd) {
                Some((0x69 | 0x6B, _)) => "MP3",
                Some((_, d)) => match d.first().map(|b| b >> 3) {
                    Some(2) => "AAC-LC",
                    Some(5) => "HE-AAC",
                    Some(29) => "HE-AACv2",
                    _ => "AAC",
                },
                None => "AAC",
            }
            .to_string(),
            b".mp3" | b"mp3 " => "MP3".to_string(),
            b"samr" => "AMR".to_string(),
            b"sawb" => "AMR-WB".to_string(),
            b"sowt" | b"twos" | b"raw " | b"in24" | b"in32" | b"fl32" | b"fl64" | b"ipcm" => "PCM".to_string(),
            c => String::from_utf8_lossy(c).trim().to_string(),
        };
        s += &format!("{}{} {}kHz", SEP, c, a.media_ts as f64 / 1000.0);
        if let Some(ch) = u16_at(&a.stsd, 32) {
            s += &format!(" {}ch", ch);
        }
    }
    row("Format", &s);
}

/// Found + Recovered (+ Skipped nếu còn byte chưa cứu).
pub fn summary(r: &Rec) {
    let mut f = if r.keys > 0 {
        format!("video {} fr ({} key, GOP {})", r.nv, r.keys, (r.nv + r.keys / 2) / r.keys)
    } else {
        format!("video {} fr", r.nv)
    };
    if r.has_aud {
        let n: Vec<String> = r.aud.iter().map(|a| a.0.to_string()).collect();
        let n = if n.is_empty() { "0".to_string() } else { n.join(" + ") };
        f += &format!("{}audio {} fr", SEP, n);
    }
    row("Found", &f);

    let mut t = format!("{} ({}%)", pair(r.good, r.len), pct(r.good, r.len));
    if r.nv > 0 {
        t += &format!("{}video {:.3}s", SEP, r.vid);
    }
    for (i, a) in r.aud.iter().enumerate().filter(|(_, a)| a.1 > 0.0) {
        let l = if r.aud.len() > 1 { format!("audio{}", i + 1) } else { "audio".to_string() };
        t += &format!("{}{} {:.3}s", SEP, l, a.1);
    }
    row("Recovered", &t);

    if r.good < r.len {
        let why = if r.good == 0 { "no valid" } else { "invalid" };
        row("Skipped", &format!("{} @ 0x{:07X} ({} {})", size(r.len - r.good), r.good, why, r.unit));
    }
}

/// Chỉ in khi cứu dưới 50% hoặc audio/video lệch quá 100 ms.
pub fn warnings(r: &Rec) {
    let p = pct(r.good, r.len);
    if p < 50 {
        qdlog::warn(&format!("Only {}% recovered, data after offset 0x{:07X} is unreadable", p, r.good));
    }
    if let Some(a) = r.aud.iter().filter(|a| a.1 > 0.0).map(|a| (a.1 - r.vid).abs() * 1000.0).find(|&d| d > 100.0) {
        qdlog::warn(&format!("A/V drift {:.0} ms", a));
    }
}

pub fn usage() {
    eprintln!("miss-moov - <QDai.Dev08@gmail.com>\n");
    eprintln!("Usage: miss-moov <good.mp4 | profile.qdp | folder> <bad.mp4> [-vid] [-aud] [--2track]\n");
    eprintln!("  good.mp4  intact file, same device/settings");
    eprintln!("  .qdp      profile made by mkprofile.py, used instead of good.mp4");
    eprintln!("  folder    folder of .qdp profiles: the best match for bad.mp4 is picked automatically");
    eprintln!("            (only a small sample of bad.mp4 is read, so file size does not matter)");
    eprintln!("  bad.mp4   broken file (no moov / truncated)\n");
    eprintln!("Output (default: <bad>_R.mp4, a repaired MP4):");
    eprintln!("  -vid      extract raw video  -> <bad>_vid.<ext>");
    eprintln!("  -aud      extract raw audio  -> <bad>_aud.<ext>");
    eprintln!("            (-vid and -aud can be combined; one scan)");
    eprintln!("  --2track  reference has 2 audio tracks stored back to back: split them");
    eprintln!("            (with -aud: <bad>_aud1.<ext> + <bad>_aud2.<ext>)\n");
    eprintln!("Extensions follow the reference codec:");
    eprintln!("  video  H.264 .h264 | H.265 .h265 | MPEG-4 .m4v");
    eprintln!("  audio  AAC .aac | MP3 .mp3 | AMR .amr (WB: .awb) | PCM .pcm\n");
    eprintln!("Examples:");
    eprintln!("  miss-moov good.mp4 bad.mp4");
    eprintln!("  miss-moov camera.qdp bad.mp4");
    eprintln!("  miss-moov D:\\profiles bad.mp4");
    eprintln!("  miss-moov good.mp4 bad.mp4 -vid -aud");
    eprintln!("  miss-moov good.mp4 bad.mp4 -aud --2track");
}
