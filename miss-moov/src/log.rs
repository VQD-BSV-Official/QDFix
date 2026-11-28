//! Mọi dòng in ra màn hình đều đi qua đây (tiếng Anh, ngắn gọn).

pub fn step(n: u8, msg: &str) {
    println!("[{}/5] {}", n, msg);
}

pub fn info(msg: &str) {
    println!("      {}", msg);
}

pub fn done(summary: &str, out: &str) {
    println!("\n{}\nCheck: ffprobe \"{}\"", summary, out);
}

/// Kết thúc chế độ xuất luồng thô (không có ffprobe vì file không có container).
pub fn finish(summary: &str) {
    println!("\n{}", summary);
}

pub fn error(msg: &str) {
    eprintln!("Error: {}", msg);
}

pub fn usage() {
    eprintln!("miss-moov - recover MP4 with missing moov using a reference file\n");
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

pub fn fmt_time(ticks: u64, ts: u32) -> String {
    format!("{:.3}s", ticks as f64 / ts.max(1) as f64)
}
