"""Deep MP4 analyzer (H.264 / H.265 / AAC) for reading and hand-repairing damaged files.
No ffmpeg, no temp files (read-only mmap).

Report: box tree -> codec config -> sample-table cross-checks -> per-sample NAL
structure -> unindexed mdat regions -> warnings (offset + hex).

Usage: python _analyze.py FILE.mp4 [-s] [-x OFFSET[:LEN]]
  -s  list every sample (dts, offset, size, NALs)
  -x  hexdump at offset (0x... allowed)
Needs the codec/ package (h264.py, h265.py, aac.py).
"""
import argparse
import mmap
import os
import struct
import sys
from collections import Counter
from contextlib import redirect_stdout

from codec.aac import classify as classify_aac
from codec.h264 import classify as classify_h264
from codec.h265 import NAL_NAMES as NAL265, classify as classify_h265

CONTAINERS = {"moov", "trak", "mdia", "minf", "stbl", "edts", "dinf", "mvex", "moof", "traf"}
IDR264 = lambda b: b & 31 == 5
IRAP265 = lambda b: 16 <= (b >> 1) & 63 <= 21
VIDEO = {**dict.fromkeys(("avc1", "avc3"), (classify_h264, IDR264)),
         **dict.fromkeys(("hvc1", "hev1"), (classify_h265, IRAP265))}
AAC = {"mp4a"}
AAC_FREQ = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050,
            16000, 12000, 11025, 8000, 7350]
LOG_FILE = "Log_Analyze.txt"
MAX_ISSUES, SHOW_ISSUES, W = 5000, 200, 78

issues, tracks, top, mdat, ranges = [], [], [], [], []


class Tee:
    def __init__(self, *streams):
        self.streams = streams

    def write(self, s):
        for x in self.streams:
            x.write(s)

    def flush(self):
        for x in self.streams:
            x.flush()


def hx(b):
    return b.hex(" ").upper()


def head(s):
    print(f"\n== {s} " + "=" * max(3, W - len(s) - 4))


def kv(k, v):
    print(f"  {k:<9} {v}")


def hexdump(m, off, n=64):
    for p in range(off, off + n, 16):
        b = m[p:p + 16]
        if not b:
            break
        print(f"{p:>12}  {hx(b):<47}  {''.join(chr(c) if 32 <= c < 127 else '.' for c in b)}")


def warn(off, msg):
    if len(issues) < MAX_ISSUES:
        issues.append((off, msg))


# ---------------------------------------------------------------- parse box
def boxes(m, start, end):
    pos = start
    while pos + 8 <= end:
        size, typ = struct.unpack_from(">I4s", m, pos)
        hs = 8
        if size == 1 and pos + 16 <= end:   # 64-bit size
            size, hs = struct.unpack_from(">Q", m, pos + 8)[0], 16
        elif size == 0:                     # extends to end of parent
            size = end - pos
        yield pos, hs, size, typ
        if size < hs:
            return
        pos += size


def table(m, s, e, off, fmt, name):
    """Read [count][entries] table (count at s+off-4), clamped to the real box size."""
    k = struct.calcsize(">" + fmt)
    n = struct.unpack_from(">I", m, s + off - 4)[0]
    fit = max(0, (e - s - off) // k)
    if n > fit:
        warn(s, f"{name}: declares {n} entries but box only fits {fit}")
        n = fit
    r = struct.iter_unpack(">" + fmt, m[s + off:s + off + n * k])
    return [x[0] if len(x) == 1 else x for x in r]


def desc(b, i):
    """MPEG-4 descriptor -> (tag, length, data position)."""
    tag, i, n = b[i], i + 1, 0
    while True:
        c = b[i]
        i, n = i + 1, n << 7 | c & 127
        if not c & 128:
            return tag, n, i


def esds_asc(b):
    try:
        _, _, i = desc(b, 4)                # ES_Descriptor (skip ES_ID + flags)
        _, _, i = desc(b, i + 3)            # DecoderConfigDescriptor
        oti = b[i]
        _, n, i = desc(b, i + 13)           # DecSpecificInfo = AudioSpecificConfig
        return oti, b[i:i + n]
    except IndexError:
        return None


def walk(m, start, end, depth, t):
    for pos, hs, size, typ in boxes(m, start, end):
        valid = all(32 <= c < 127 or c == 0xA9 for c in typ)
        label = typ.decode("latin1") if valid else "?" + typ.hex()
        e, bad = pos + size, []
        if size < hs:
            bad.append("size < header")
        elif e > end:
            bad.append(f"overruns parent/file by {e - end} bytes")
        if not valid:
            bad.append("invalid type")
        print(f"{pos:>12} {size:>12}  {'  ' * depth}{label}"
              + (f"   <-- {'; '.join(bad)}" if bad else ""))
        for b in bad:
            warn(pos, f"box '{label}': {b}")
        if size < hs or not valid:
            return                          # nothing after this can be trusted
        e = min(e, end)
        if depth == 0:
            top.append((label, pos + hs, e))
            if label == "mdat":
                mdat.append((pos + hs, e))
        try:
            if label == "trak":
                tracks.append({})
                walk(m, pos + hs, e, depth + 1, tracks[-1])
            elif label in CONTAINERS:
                walk(m, pos + hs, e, depth + 1, t)
            elif t is not None:
                leaf(m, label, pos + hs, e, t)
        except (struct.error, IndexError):
            warn(pos, f"box '{label}' truncated/corrupt, cannot parse")


def leaf(m, typ, s, e, t):
    t.setdefault("at", {})["stco" if typ == "co64" else typ] = s
    if typ == "hdlr":
        t["handler"] = m[s + 8:s + 12].decode("latin1")
    elif typ == "tkhd":                     # 16.16 width/height in the last 8 bytes
        t["tk_wh"] = tuple(struct.unpack_from(">I", m, e - k)[0] >> 16 for k in (8, 4))
    elif typ == "mdhd":
        v = m[s]
        t["ts"], t["dur"] = struct.unpack_from(">IQ" if v else ">II", m, s + (20 if v else 12))
    elif typ == "stsd":
        esz, codec = struct.unpack_from(">I4s", m, s + 8)
        t["codec"] = codec.decode("latin1")
        body = m[s + 8:s + 8 + esz]
        if t.get("handler") == "vide" and len(body) >= 36:
            t["se_wh"] = struct.unpack_from(">HH", body, 32)
        elif t.get("handler") == "soun" and len(body) >= 36:
            ch, bits = struct.unpack_from(">HH", body, 24)
            t["audio"] = (ch, bits, struct.unpack_from(">I", body, 32)[0] >> 16)
        for tag in (b"avcC", b"hvcC"):
            i = body.find(tag)
            if i >= 0:
                t["cfg"] = (tag.decode(), body[i + 4:])
        i = body.find(b"esds")
        if i >= 0:
            t["esds"] = body[i + 4:]
    elif typ == "stsz":
        fixed, n = struct.unpack_from(">II", m, s + 4)
        if fixed and n > 1 << 24:
            warn(s, f"stsz: implausible sample_count={n}")
            n = 0
        t["stsz"] = [fixed] * n if fixed else table(m, s, e, 12, "I", "stsz")
    elif typ == "stsc":
        t["stsc"] = table(m, s, e, 8, "III", "stsc")
    elif typ in ("stco", "co64"):
        t["stco"] = table(m, s, e, 8, "I" if typ == "stco" else "Q", typ)
    elif typ == "stts":
        t["stts"] = table(m, s, e, 8, "II", "stts")
    elif typ == "stss":
        t["stss"] = table(m, s, e, 8, "I", "stss")
    elif typ == "ctts":
        t["ctts"] = struct.unpack_from(">I", m, s + 4)[0]


def parse_cfg(tag, c, off):
    """avcC/hvcC -> (description, NAL length size, [(label, bytes)])."""
    nals = []
    if tag == "avcC":
        info, nl, p = f"profile={c[1]} compat={c[2]:02X} level={c[3]}", (c[4] & 3) + 1, 5
        for label, mask in (("SPS", 31), ("PPS", 255)):
            k, p = c[p] & mask, p + 1
            for _ in range(k):
                L = int.from_bytes(c[p:p + 2], "big")
                nals.append((label, c[p + 2:p + 2 + L]))
                p += 2 + L
    else:
        info, nl, p = f"profile_idc={c[1] & 31} level_idc={c[12]}", (c[21] & 3) + 1, 23
        for _ in range(c[22]):
            typ, k = c[p] & 63, int.from_bytes(c[p + 1:p + 3], "big")
            p += 3
            for _ in range(k):
                L = int.from_bytes(c[p:p + 2], "big")
                nals.append((NAL265.get(typ, f"type {typ}"), c[p + 2:p + 2 + L]))
                p += 2 + L
    if any(len(b) == 0 for _, b in nals):
        warn(off, f"{tag}: empty/truncated NAL")
    return info, nl, nals


# ------------------------------------------------------------------ samples
def samples(t):
    """Yield (index, chunk, offset, size) for every sample."""
    sizes, stco, stsc = t["stsz"], t["stco"], t["stsc"]
    idx = j = 0
    for ci, base in enumerate(stco, 1):
        while j + 1 < len(stsc) and stsc[j + 1][0] <= ci:
            j += 1
        off = base
        for _ in range(stsc[j][1]):
            if idx >= len(sizes):
                return
            yield idx, ci, off, sizes[idx]
            off += sizes[idx]
            idx += 1


def dts_iter(stts):
    d = 0
    for c, dl in stts:
        for _ in range(c):
            yield d
            d += dl


def report(cnt, frames):
    by, hd = Counter(), {}
    for (h, label), n in cnt.items():
        by[label] += n
        hd.setdefault(label, Counter())[h] += n
    print(f"\n  {'Type':<34}{'Count':>7}{'Frames':>8}  Top 4-byte headers")
    print("  " + "-" * (W - 2))
    for label, n in by.most_common():
        t3 = hd[label].most_common(3)
        more = len(hd[label]) - len(t3)
        s = ", ".join(f"{h} x{c}" for h, c in t3) + (f", +{more} more" if more > 0 else "")
        print(f"  {label:<34}{n:>7}{frames.get(label, 0):>8}  {s}")


def report_track(m, t, i, show):
    at = t.get("at", {})
    off0 = at.get("stsd", 0)
    sizes, stts, codec = t.get("stsz", []), t.get("stts", []), t.get("codec", "?")
    ts, dur = t.get("ts"), t.get("dur")

    def chk(bad, key, msg):
        if bad:
            warn(at.get(key, off0), f"track {i}: {msg}")

    head(f"Track {i}: {t.get('handler', '?')}/{codec}")
    total = sum(c * d for c, d in stts)
    kv("Samples", f"{len(sizes)}" + (f" ({len(t['stss'])} sync)" if "stss" in t else "")
       + (f"   size min/avg/max {min(sizes)} / {sum(sizes) // len(sizes)} / {max(sizes)}" if sizes else ""))
    dim = []
    if "tk_wh" in t: dim.append("tkhd %dx%d" % t["tk_wh"])
    if "se_wh" in t: dim.append("stsd %dx%d" % t["se_wh"])
    if "audio" in t: dim.append("%dch %dbit %dHz" % t["audio"])
    if dim:
        kv("Format", ", ".join(dim))
    tim = []
    if ts: tim.append(f"timescale {ts}")
    if ts and total: tim.append(f"{len(sizes) * ts / total:.3f} samples/s")
    if "ctts" in t: tim.append(f"ctts {t['ctts']} entries")
    if tim:
        kv("Timing", ", ".join(tim))

    if "cfg" in t:
        tag, c = t["cfg"]
        try:
            cinfo, t["nl"], nals = parse_cfg(tag, c, off0)
            kv(tag, f"{cinfo}, NAL length={t['nl']}")
            for label, b in nals:
                print(f"    {label:<4} {len(b):>4}B  {hx(b[:32])}{' ...' if len(b) > 32 else ''}")
        except IndexError:
            warn(off0, f"track {i}: {tag} truncated/corrupt")
    if "esds" in t:
        r = esds_asc(t["esds"])
        if r:
            oti, asc = r
            v = int.from_bytes(asc[:2], "big")
            sf = v >> 7 & 15
            kv("esds", f"objectType=0x{oti:02X} ASC=[{hx(asc)}] AOT={v >> 11} "
                       f"{AAC_FREQ[sf] if sf < len(AAC_FREQ) else '?'}Hz ch={v >> 3 & 15}")
        else:
            warn(off0, f"track {i}: esds corrupt, cannot read AudioSpecificConfig")

    miss = [k for k in ("stsz", "stsc", "stco") if not t.get(k)]
    if miss:
        kv("Tables", f"missing/empty: {', '.join(miss)} (fragmented MP4 needs moof/trun)")
        warn(off0, f"track {i}: missing/empty {', '.join(miss)}")
        return

    # --- table cross-checks
    nst = sum(c for c, _ in stts)
    chk(nst != len(sizes), "stts", f"stts covers {nst} samples != stsz {len(sizes)}")
    chk(dur is not None and total != dur, "mdhd", f"mdhd.duration={dur} != stts total={total}")
    ks = t.get("stss", [])
    chk(ks and (ks[0] < 1 or ks[-1] > len(sizes) or ks != sorted(ks)), "stss",
        "stss out of range or not ascending")
    fc = [x[0] for x in t["stsc"]]
    chk(fc[0] != 1 or fc != sorted(fc) or fc[-1] > len(t["stco"]), "stsc",
        "stsc: first_chunk must start at 1, ascend and stay within chunk count")
    ks = set(ks)

    # --- walk samples
    cls, key = VIDEO.get(codec, (None, None))
    nl = t.get("nl", 4)
    cnt, frames, dts = Counter(), Counter(), dts_iter(stts)
    flen, prev_end, last_ci, n = len(m), -1, -1, 0
    if show:
        print(f"\n  {'#':<8}{'dts':<10}{'offset':<13}{'size':<9}{'first 8 bytes':<24}NALs")
    for idx, ci, off, size in samples(t):
        n += 1
        end = off + size
        stop = min(end, flen)
        ranges.append((off, end))
        who = f"track {i} sample {idx}"
        if not size:
            warn(off, f"{who}: size = 0")
        if end > flen:
            warn(off, f"{who}: past EOF (ends @{end}, file is {flen} bytes)")
        elif mdat and not any(a <= off and end <= b for a, b in mdat):
            warn(off, f"{who}: outside mdat")
        if prev_end >= 0 and off != prev_end and (ci == last_ci or off < prev_end):
            warn(off, f"{who}: offset off by {off - prev_end:+d} vs previous sample (ended @{prev_end})")
        prev_end, last_ci = end, ci

        d, isk = "", False
        if cls:
            tags, pos = [], off
            while pos + nl <= stop:
                L = int.from_bytes(m[pos:pos + nl], "big")
                if not L or pos + nl + L > stop:
                    warn(pos, f"{who}: invalid NAL length={L} ({stop - pos - nl} bytes left in sample)")
                    break
                chunk = m[pos + nl:pos + nl + min(4, L)]
                label, first = cls(chunk)
                cnt[(hx(chunk), label)] += 1
                if first:
                    frames[label] += 1
                isk |= key(chunk[0])
                tags.append(f"{label}({L})")
                pos += nl + L
            else:
                if pos < stop:
                    warn(pos, f"{who}: {stop - pos} trailing bytes after last NAL")
            d = ", ".join(tags)
            if "stss" in t and (idx + 1 in ks) != isk:
                warn(off, f"{who}: stss says {'sync' if idx + 1 in ks else 'non-sync'} "
                          f"but NALs {'contain' if isk else 'have no'} IDR/IRAP")
        elif codec in AAC:
            chunk = m[off:off + 4]
            if len(chunk) == 4:
                d = classify_aac(chunk)
                cnt[(hx(chunk), d)] += 1
                frames[d] += 1
        if show:
            print(f"  #{idx:<7}{next(dts, '-'):<10}@{off:<12}{size:<9}{hx(m[off:off + 8]):<24}{d}")

    chk(n != len(sizes), "stsc", f"stsc/stco map only {n}/{len(sizes)} samples")
    if cnt:
        report(cnt, frames)
    elif codec not in VIDEO and codec not in AAC:
        print("  Content analysis not supported for this codec (table structure checked).")


def gap_report(m):
    """mdat regions no sample points to: orphan data / unindexed frames."""
    rs, out = sorted(ranges), []
    for s, e in mdat:
        pos = s
        for a, b in rs:
            if a >= e:
                break
            if b <= s:
                continue
            if a > pos:
                out.append((pos, a))
            pos = max(pos, b)
        if pos < e:
            out.append((pos, e))
    head(f"Unindexed mdat regions: {len(out)}")
    for a, b in out[:30]:
        print(f"  @{a:<11} 0x{a:<10X} len {b - a:<11} {hx(m[a:a + 16])}")
    if len(out) > 30:
        print(f"  ... {len(out) - 30} more")


def summary(m):
    n = len(issues)
    head(f"Warnings: {n}{'+' if n >= MAX_ISSUES else ''}")
    for off, msg in sorted(issues)[:SHOW_ISSUES]:
        print(f"  @{off:<11} 0x{off:<9X} {msg}\n      \\_ {hx(m[off:off + 16])}")
    if n > SHOW_ISSUES:
        print(f"  ... {n - SHOW_ISSUES} more")
    if not n:
        print("  No structural problems found.")


# -------------------------------------------------------------------- main
def main():
    ap = argparse.ArgumentParser(description="Deep MP4 analyzer (H.264/H.265/AAC)")
    ap.add_argument("src", nargs="?")
    ap.add_argument("-s", "--samples", action="store_true", help="list every sample")
    ap.add_argument("-x", metavar="OFFSET[:LEN]", help="hexdump at offset")
    a = ap.parse_args()
    src = a.src or input("MP4 file name (e.g. REF.mp4): ").strip().strip('"')
    if not os.path.isfile(src) or not os.path.getsize(src):
        print(f"File not found or empty: {src}")
        return

    with open(src, "rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        if a.x:
            off, _, ln = a.x.partition(":")
            hexdump(m, int(off, 0), int(ln, 0) if ln else 256)
            return
        print(f"File: {src}  ({len(m)} bytes)")
        head("Box tree")
        print(f"{'offset':>12} {'size':>12}  box")
        walk(m, 0, len(m), 0, None)

        covered = max((e for _, _, e in top), default=0)
        if covered < len(m):
            warn(covered, f"{len(m) - covered} trailing bytes could not be parsed as boxes")
        if not any(n == "moov" for n, _, _ in top):
            warn(0, "no moov (unfinalized/truncated): only raw mdat remains")
        if any(n == "moof" for n, _, _ in top):
            print("\nFragmented MP4: moof/trun not analyzed, sample tables may be empty.")
        for n, s, e in top:
            if n == "ftyp":
                print(f"\nftyp: major={m[s:s + 4].decode('latin1')} "
                      f"compat={[m[j:j + 4].decode('latin1') for j in range(s + 8, e, 4)]}")
        for i, t in enumerate(tracks):
            report_track(m, t, i, a.samples)
        gap_report(m)
        summary(m)


if __name__ == "__main__":
    with open(LOG_FILE, "w", encoding="utf-8") as log, \
            redirect_stdout(Tee(sys.stdout, log)):
        main()
