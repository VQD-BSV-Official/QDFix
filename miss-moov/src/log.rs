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

pub fn error(msg: &str) {
    eprintln!("Error: {}", msg);
}

pub fn usage() {
    eprintln!("miss-moov - recover MP4 with missing moov using a reference file\n");
    eprintln!("Usage: miss-moov <good.mp4> <bad.mp4> [out] [--2track]");
    eprintln!("  good.mp4  intact file, same device/settings");
    eprintln!("  bad.mp4   broken file (no moov / truncated)");
    eprintln!("  out       optional, default <bad>_R.mp4");
    eprintln!("  --2track  reference has 2 audio tracks stored back to back: split them");
    eprintln!("            (without it the repaired audio comes out 2x too long)");
}

pub fn fmt_time(ticks: u64, ts: u32) -> String {
    format!("{:.3}s", ticks as f64 / ts.max(1) as f64)
}
