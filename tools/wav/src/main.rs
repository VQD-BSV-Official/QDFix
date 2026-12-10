// src/main.rs
use std::{env, error::Error, fs, io::Write, path::{Path, PathBuf}, process::exit};

#[derive(Clone)]
struct Fmt { body: Vec<u8>, ch: u16, bits: u16, ba: u16, sr: u32 }
struct Info { fmt: Option<Fmt>, data: Option<(usize, usize)> } // data = (offset, declared size)

use qdlog::{head, note, row, size, step, warn, SEP};

fn rd16(b: &[u8], o: usize) -> Option<u16> { Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?)) }
fn rd32(b: &[u8], o: usize) -> Option<u32> { Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?)) }

fn find(b: &[u8], tag: &[u8; 4], from: usize, lim: usize) -> Option<usize> {
    b.get(from..b.len().min(lim))?.windows(4).position(|w| w == tag).map(|p| p + from)
}

fn pcm(ch: u16, sr: u32, bits: u16) -> Fmt {
    let ba = ch * bits / 8;
    let mut b = Vec::with_capacity(16);
    b.extend(1u16.to_le_bytes()); b.extend(ch.to_le_bytes()); b.extend(sr.to_le_bytes());
    b.extend((sr * ba as u32).to_le_bytes()); b.extend(ba.to_le_bytes()); b.extend(bits.to_le_bytes());
    Fmt { body: b, ch, bits, ba, sr }
}

// Accept a fmt chunk only if all fields are mutually consistent
fn fmt_at(b: &[u8], i: usize) -> Option<(Fmt, usize)> {
    let sz = rd32(b, i + 4)? as usize;
    if !(16..=40).contains(&sz) { return None; }
    let d = b.get(i + 8..i + 8 + sz)?;
    let (tag, ch, sr, br, ba, bits) = (rd16(d, 0)?, rd16(d, 2)?, rd32(d, 4)?, rd32(d, 8)?, rd16(d, 12)?, rd16(d, 14)?);
    let ok = matches!(tag, 1 | 3 | 0xFFFE) && (1..=32).contains(&ch) && (1000..=768_000).contains(&sr)
        && matches!(bits, 8 | 16 | 24 | 32 | 64) && ba as u32 == ch as u32 * (bits as u32 / 8) && br == sr * ba as u32;
    ok.then(|| (Fmt { body: d.to_vec(), ch, bits, ba, sr }, i + 8 + sz))
}

// Scan for tags instead of walking the chunk chain -> survives bad RIFF/chunk sizes
fn parse(b: &[u8]) -> Info {
    let (mut fmt, mut from, mut i) = (None, 0, 0);
    while let Some(p) = find(b, b"fmt ", i, 1 << 16) {
        if let Some((f, e)) = fmt_at(b, p) { fmt = Some(f); from = e; break; }
        i = p + 1;
    }
    let lim = if fmt.is_some() { 1 << 20 } else { 4096 };
    let data = find(b, b"data", from, lim).and_then(|p| Some((p + 8, rd32(b, p + 4)? as usize)));
    Info { fmt, data }
}

fn sz(n: usize) -> String { size(n as u64) }

fn desc(f: &Fmt) -> String {
    let t = match f.body[0] { 3 => "float", 0xFE => "ext", _ => "PCM" };
    format!("{} Hz{SEP}{}ch{SEP}{}-bit{SEP}{t}", f.sr, f.ch, f.bits)
}

fn run(good: Option<&String>, bad: &str, out: &Path) -> Result<(), Box<dyn Error>> {
    let b = fs::read(bad).map_err(|e| format!("cannot read {bad}: {e}"))?;
    let g = match good {
        Some(p) => Some(fs::read(p).map_err(|e| format!("cannot read {p}: {e}"))?),
        None => None,
    };
    head(good.map(String::as_str), bad, b.len() as u64);

    step(1, 3, "ANALYZE REFERENCE");
    let gi = g.as_deref().map(parse);
    match gi.as_ref().map(|i| i.fmt.as_ref()) {
        None => note("no reference file"),
        Some(Some(f)) => row("Format", &desc(f)),
        Some(None) => warn("no valid header in reference file"),
    }

    step(2, 3, "SCAN");
    let bi = parse(&b);
    let bd = bi.data;
    row("Found", &format!("fmt {}{SEP}data {}",
        if bi.fmt.is_some() { "OK" } else { "bad/missing" },
        bd.map_or("not found".into(), |(o, s)| format!("@ 0x{o:X}, declared {}", sz(s)))));

    let (fmt, src) = if let Some(f) = bi.fmt { (f, "from input") }
        else if let Some(f) = gi.as_ref().and_then(|i| i.fmt.clone()) { (f, "from reference") }
        else { warn("no valid fmt in either file, guessing 44100 Hz 2ch 16-bit"); (pcm(2, 44100, 16), "guessed") };
    // No 'data' tag: use the good file's data offset (same encoder), fall back to 44
    let off = bd.map_or_else(|| gi.as_ref().and_then(|i| i.data).map_or(44, |d| d.0).min(b.len()), |d| d.0);
    let rest = b.len() - off;
    // declared size is plausible if it equals the remainder, or is followed by an ASCII chunk id
    let plausible = |s: usize| s > 0 && (s == rest || (s < rest
        && b[off + s..].get(..4).is_some_and(|t| t.iter().all(|c| c.is_ascii_alphanumeric() || *c == b' '))));
    let declared = bd.map(|d| d.1);
    let ba = fmt.ba as usize;
    let len = match declared { Some(s) if plausible(s) => s, _ => rest };
    let len = len / ba * ba;
    if len == 0 { return Err("no audio data to recover".into()); }
    if len > u32::MAX as usize - 1024 { return Err("data > 4 GB, exceeds WAV limit".into()); }
    let secs = (len / ba) as f64 / fmt.sr as f64;
    row("Recovered", &format!("{} ({}%){SEP}{:.3}s", qdlog::pair(len as u64, b.len() as u64), qdlog::pct(len as u64, b.len() as u64), secs));
    if rest != len && declared.is_none_or(|s| !plausible(s)) {
        row("Skipped", &format!("{} B @ 0x{:X} (trailing, not a whole sample)", rest - len, off + len));
    }

    step(3, 3, "WRITE");
    row("Build", &format!("{} [{src}]", desc(&fmt)));

    let (fl, fp, dp) = (fmt.body.len(), fmt.body.len() & 1, len & 1);
    let mut h = Vec::with_capacity(48 + fl);
    h.extend_from_slice(b"RIFF");
    h.extend(((4 + 8 + fl + fp + 8 + len + dp) as u32).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend((fl as u32).to_le_bytes());
    h.extend_from_slice(&fmt.body);
    if fp == 1 { h.push(0); }
    h.extend_from_slice(b"data");
    h.extend((len as u32).to_le_bytes());

    let mut f = fs::File::create(out)?;
    f.write_all(&h)?;
    f.write_all(&b[off..off + len])?;
    if dp == 1 { f.write_all(&[0])?; }
    qdlog::saved(&out.display().to_string(), 0.0);
    Ok(())
}

fn main() {
    let a: Vec<String> = env::args().skip(1).collect();
    let (good, bad, out) = match a.len() {
        1 => (None, &a[0], None),
        2 | 3 => (Some(&a[0]).filter(|g| g.as_str() != "-"), &a[1], a.get(2)),
        _ => {
            eprintln!("Usage: wav-repair <good.wav|-> <bad.wav> [out]\n       wav-repair <bad.wav>");
            exit(2)
        }
    };
    let out = out.map(PathBuf::from).unwrap_or_else(|| {
        let p = Path::new(bad);
        p.with_file_name(format!("{}_R.wav", p.file_stem().unwrap_or_default().to_string_lossy()))
    });
    qdlog::run(|| run(good, bad, &out).map_err(|e| e.to_string()));
}