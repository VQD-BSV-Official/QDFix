<p align="center">
  <img src="./assets/source/qdfix-mark.png" width="79">
</p>
<h1 align="center">QDFix - Fix Media</h1>
<p align="center">
  <em>Repair broken video and audio files: MP4/MOV with a missing moov, DAT, RSV, MXF, WAV and ransomware-damaged MP4.</em>
</p>

<p align="center">
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-1.100-orange?style=for-the-badge&logo=rust&logoColor=white" alt="Rust 1.100"></a>
  <a href="https://www.python.org/"><img src="https://img.shields.io/badge/Python-3.x-3776AB?style=for-the-badge&logo=python&logoColor=white" alt="Python 3.x"></a>
  <a href="https://github.com/emilk/egui"><img src="https://img.shields.io/badge/egui-GUI-blue?style=for-the-badge&logo=egui&logoColor=white" alt="egui"></a>
  <a href="#license"><img src="https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-green?style=for-the-badge" alt="License: MIT OR Apache-2.0"></a>
</p>

<p align="center">
  <img src="./docs/images/mockup.png" alt="mockup" width="500">
</p>

---
## Usage
[![Fix your Corrupt MP4 Video file For Free 100% Working | with QDFix](https://ytcards.demolab.com/?id=42VjsjMsdWI&title=Fix+your+Corrupt+MP4+Video+file+For+Free+100%25+Working+%7C+with+QDFix&lang=en&background_color=%230d1117&title_color=%23ffffff&stats_color=%23dedede&max_title_lines=1&width=250&border_radius=5 "Fix your Corrupt MP4 Video file For Free 100% Working | with QDFix")](https://youtu.be/42VjsjMsdWI)


<details>
<summary>🧮 CMD</summary>

```text
miss-moov - repair broken video/audio files
Usage: miss-moov [TYPE] <files...> [options]

  TYPE        files                               repairs
  (none)      <good | .qdp> <bad>                 MP4/MOV/3GP, missing moov
  --dat       <good.mp4> <bad.dat> [out]          DAT, rebuild moov
  --rsv       <good.mp4> <bad.rsv> [out]          RSV, rebuild moov
  --mxf       <good.mxf> <bad.mxf> [out]          MXF structure
  --wav       [good.wav] <bad.wav> [out]          WAV structure
  --ransom    <bad.mp4> [out]                     MP4 ransomware damage

  -h, --help  show this help

Default output: <bad>_R.<ext> (same folder as the input)

Options (missing moov only):
  -vid        extract raw video  -> <bad>_vid.<ext>
  -aud        extract raw audio  -> <bad>_aud.<ext>
  --2track    split 2 audio tracks stored back to back

Examples:
  miss-moov good.mp4 bad.mp4
  miss-moov good.mp4 bad.mp4 -vid -aud
  miss-moov --dat good.mp4 bad.dat
  miss-moov --rsv good.mp4 bad.rsv
  miss-moov --mxf good.mxf bad.mxf
  miss-moov --wav bad.wav
  miss-moov --ransom bad.mp4.jjww
```

</details>


## 🚀 Build
With a recent [Rust toolchain](https://rustup.rs/) installed, run this in the project folder:

```bash
cargo run --release
```


## Project Structure
Click a section to expand it.

<details>
<summary>📁 File tree</summary>

```text
QDFix/
│
├── Cargo.toml, Cargo.lock, build.rs   # Workspace + shared build script (icon, exe metadata)
├── README.md, SHA256.md               # Docs, release hashes
├── LICENSE-MIT.txt, LICENSE-APACHE.txt, NOTICE.txt
├── .gitignore
│
├── assets/                 # Icons, README images
│
├── apps/                   # Executables
│   ├── UI/                 # GUI >> QDFix.exe
│   ├── cli/                # CLI >> miss-moov.exe (--dat/--rsv/--mxf/--wav/--ransom)
│   └── analyze/            # MP4/MOV analyzer >> analyze.exe
│
├── crates/                 # Shared libraries
│   ├── qdcore/             # Byte/file I/O, MP4 box helpers
│   └── qdlog/              # Console log format (read by the UI)
│
├── tools/                  # One library per format, called by apps/cli
│   ├── moov/               # MP4 missing moov (default, no flag)
│   │   └── src/
│   │       ├── lib.rs      # Entry point, options (-vid, -aud, --2track)
│   │       ├── log.rs      # miss-moov log lines
│   │       ├── util.rs     # Byte helpers, file reading
│   │       ├── extract.rs  # Raw stream output (.h264/.h265/.aac/...)
│   │       ├── mp4/        # Box parser, .qdp profile, reference file
│   │       ├── scan/       # Locate mdat, scan video/audio samples, AAC, fps
│   │       └── build/      # Build moov, choose layout, write file
│   └── repair/             # One module per format
│       └── src/
│           ├── dat.rs      # --dat     DAT: rebuild moov
│           ├── rsv.rs      # --rsv     RSV: rebuild moov
│           ├── mxf.rs      # --mxf     MXF: rebuild structure
│           ├── wav.rs      # --wav     WAV: rebuild structure
│           └── ransom.rs   # --ransom  MP4 with damaged head, intact moov
│
└── analyze-py/             # Python analyzer (also lists unindexed mdat regions)
```

</details>


## 🤝 Contributing & Support
> [!IMPORTANT]
**```Your device isn't listed, or your file can't be recovered? Help improve the tool:```**
> - Open an **Issue** / **Pull Request** with the device model, codec, and the command you ran.
> - Or **send the files by email** to **QDai.Dev08@gmail.com** with:
> - `good.mp4`: an intact file from the same device and settings
> - `bad.mp4`: the broken file (if it is large, the first part including the `mdat` start is enough)
> - Device model, firmware, and the error output of `miss-moov`
>
> ***If this project helps you, consider donating***
>
> <a href="https://www.paypal.com/paypalme/QDaiDev08">
>   <img src="https://img.shields.io/badge/Donate-PayPal-00457C?style=for-the-badge&logo=paypal&logoColor=white" alt="Donate with PayPal">
> </a>