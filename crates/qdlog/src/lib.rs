//! Log chung cho mọi tool: stdout, tiếng Anh, text thuần, không màu, không `\r`.
//! Dòng nhãn: 2 space + nhãn rộng 11 cột. Lỗi cũng ra stdout (UI chỉ đọc 1 luồng đúng thứ tự).

pub const SEP: &str = " | ";

pub fn row(k: &str, v: &str) {
    println!("  {:<11}{}", k, v);
}
pub fn note(v: &str) {
    row("Note", v);
}
pub fn warn(v: &str) {
    row("Warning", v);
}

/// `[n/of] TITLE`, có dòng trống phía trước.
pub fn step(n: u8, of: u8, title: &str) {
    println!("\n  [{}/{}] {}", n, of, title);
}

/// Reference (nếu có) + Input.
pub fn head(good: Option<&str>, bad: &str, len: u64) {
    if let Some(g) = good {
        row("Reference", g);
    }
    row("Input", &format!("{}  {}", bad, size(len)));
}

pub fn size(b: u64) -> String {
    match b {
        1_000_000_000.. => format!("{:.1} GB", b as f64 / 1e9),
        1_000_000.. => format!("{:.1} MB", b as f64 / 1e6),
        _ => format!("{:.1} KB", b as f64 / 1e3),
    }
}

/// "3.1 / 25.9 MB": đơn vị theo mẫu số.
pub fn pair(a: u64, t: u64) -> String {
    let (d, u) = if t >= 1_000_000 { (1e6, "MB") } else { (1e3, "KB") };
    let a = if a == 0 { "0".to_string() } else { format!("{:.1}", a as f64 / d) };
    format!("{} / {:.1} {}", a, t as f64 / d, u)
}

/// Cắt xuống; còn byte chưa cứu thì tối đa 99%.
pub fn pct(a: u64, t: u64) -> u64 {
    if t == 0 {
        return 0;
    }
    let p = a * 100 / t;
    if a < t { p.min(99) } else { p }
}

pub fn secs(t: u64, ts: u32) -> f64 {
    t as f64 / ts.max(1) as f64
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

/// Tiến trình theo byte: in `@P <done> <total>` mỗi khi số nguyên % đổi (tối đa ~100 dòng).
/// Dòng bắt đầu bằng `@` là dữ liệu cho UI, không hiện trong log.
pub fn progress(done: u64, total: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    let done = done.min(total);
    let pct = if total == 0 { 0 } else { done * 100 / total };
    if LAST.swap(pct, Relaxed) != pct {
        println!("@P {} {}", done, total);
    }
}

/// Dòng tóm tắt một dòng cho UI: `@S ok|bad <text>`.
pub fn summary(ok: bool, text: &str) {
    println!("@S {} {}", if ok { "ok" } else { "bad" }, text);
}

pub fn error(msg: &str) {
    println!();
    row("Failed", msg);
}

/// Bọc main: lỗi -> `Failed`, exit 1; panic (release dùng abort) cũng in `Failed`.
pub fn run(f: impl FnOnce() -> Result<(), String>) {
    std::panic::set_hook(Box::new(|i| {
        error(&format!("internal error: {}", i));
    }));
    if let Err(e) = f() {
        error(&e);
        std::process::exit(1);
    }
}
