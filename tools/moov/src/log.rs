//! Mọi dòng in ra màn hình đều đi qua đây (tiếng Anh, text thuần, không màu).

use crate::extract::{esds_info, param_sets, u16_at};
use crate::mp4::reference::RefInfo;

const SEP: &str = " │ ";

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

pub fn row(k: &str, v: &str) {
    println!("  {:<11}{}", k, v);
}

pub fn note(v: &str) {
    row("Note", v);
}

pub fn secs(t: u64, ts: u32) -> f64 {
    t as f64 / ts.max(1) as f64
}

fn size(b: u64) -> String {
    if b >= 1_000_000 { format!("{:.1} MB", b as f64 / 1e6) } else { format!("{:.1} KB", b as f64 / 1e3) }
}

/// "3.1 / 25.9 MB": đơn vị theo mẫu số.
fn pair(a: u64, t: u64) -> String {
    let (d, u) = if t >= 1_000_000 { (1e6, "MB") } else { (1e3, "KB") };
    let a = if a == 0 { "0".to_string() } else { format!("{:.1}", a as f64 / d) };
    format!("{} / {:.1} {}", a, t as f64 / d, u)
}

/// Cắt xuống; còn byte chưa cứu thì tối đa 99%.
fn pct(a: u64, t: u64) -> u64 {
    if t == 0 {
        return 0;
    }
    let p = a * 100 / t;
    if a < t { p.min(99) } else { p }
}

pub fn head(good: &str, bad: &str, len: u64) {
    row("Reference", good);
    row("Input", &format!("{}  {}", bad, size(len)));
}

pub fn step(n: u8, title: &str) {
    println!("\n  [{}/2] {}", n, title);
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
        row("Warning", &format!("Only {}% recovered, data after offset 0x{:07X} is unreadable", p, r.good));
    }
    if let Some(a) = r.aud.iter().filter(|a| a.1 > 0.0).map(|a| (a.1 - r.vid).abs() * 1000.0).find(|&d| d > 100.0) {
        row("Warning", &format!("A/V drift {:.0} ms", a));
    }
}

/// `secs` > 0 thì in thêm bitrate.
pub fn saved(path: &str, secs: f64) {
    let n = std::fs::metadata(path).map_or(0, |m| m.len());
    let mut d = size(n);
    if secs > 0.0 {
        d += &format!(", {:.1} Mbps", n as f64 * 8.0 / secs / 1e6);
    }
    row("Saved", &format!("{}  ({})", path, d));
}

pub fn error(msg: &str) {
    println!();
    row("Failed", msg);
}

pub fn usage() {
    eprintln!("miss-moov - <QDai.Dev08@gmail.com>\n");
    eprintln!("Usage: miss-moov <good.mp4> <bad.mp4> [-vid] [-aud] [--2track]\n");
    eprintln!("  good.mp4  intact file, same device/settings");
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
    eprintln!("  miss-moov good.mp4 bad.mp4 -vid -aud");
    eprintln!("  miss-moov good.mp4 bad.mp4 -aud --2track");
}
