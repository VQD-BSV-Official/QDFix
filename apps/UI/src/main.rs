#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{self, Color32, RichText};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xc9);
const BG: Color32 = Color32::from_rgb(0xf6, 0xf8, 0xfb);
const RED: Color32 = Color32::from_rgb(0xc0, 0x39, 0x2b);
const GREEN: Color32 = Color32::from_rgb(0x2e, 0x9e, 0x5e);
const MUTED: Color32 = Color32::from_rgb(0x5b, 0x67, 0x78);
const TRACK: Color32 = Color32::from_rgb(0xdd, 0xe2, 0xea);
const ANALYZE: &str = "analyze.exe";
const REPAIR: &str = "miss-moov.exe";
const LABEL_W: f32 = 72.0;
const H: f32 = 32.0; // chiều cao điều khiển

#[derive(PartialEq)]
enum Ref { None, Required, Optional }

struct Tool {
    label: &'static str,
    flag: Option<&'static str>, // tham số chọn kiểu sửa của miss-moov.exe
    reference: Ref,
    ref_ext: &'static [&'static str],
    bad_ext: &'static [&'static str],
    raw_opts: bool, // có các tuỳ chọn -vid / -aud / --2track / --sync (chỉ kiểu missing moov)
}

const TOOLS: [Tool; 6] = [
    Tool { label: "MP4, MOV, 3GP – missing moov", flag: None, reference: Ref::Required, ref_ext: &["qdp", "mp4", "mov","3gp"], bad_ext: &["mp4", "mov","3gp"], raw_opts: true },
    Tool { label: "DAT – Rebuild moov", flag: Some("--dat"), reference: Ref::Required, ref_ext: &["mp4", "mov"], bad_ext: &["dat", "mp4", "mov"], raw_opts: false },
    Tool { label: "RSV – Rebuild moov", flag: Some("--rsv"), reference: Ref::Required, ref_ext: &["mp4", "mov"], bad_ext: &["rsv", "mp4", "mov"], raw_opts: false },
    Tool { label: "MXF – Repair structure", flag: Some("--mxf"), reference: Ref::Required, ref_ext: &["mxf"], bad_ext: &["mxf"], raw_opts: false },
    Tool { label: "WAV – Repair structure", flag: Some("--wav"), reference: Ref::Optional, ref_ext: &["wav"], bad_ext: &["wav"], raw_opts: false },
    Tool { label: "MP4 – Ransomware damage", flag: Some("--ransom"), reference: Ref::None, ref_ext: &[], bad_ext: &["mp4"], raw_opts: false },
];

/// `Progress`/`Summary` đến từ các dòng `@P done total` / `@S ok|bad text` của tool; không vào log.
enum Msg { Line(String), Progress(u64, u64), Summary(bool, String), Done(bool) }

#[derive(Default, PartialEq, Clone, Copy)]
enum Tab { #[default] Repair, Analyze }

#[derive(Default)]
struct App {
    tab: Tab,
    // Repair
    tool: usize,
    good: Option<PathBuf>,
    bad: Option<PathBuf>,
    video: bool,
    audio: bool,
    two_track: bool,
    sync: bool,
    // Analyze
    afile: Option<PathBuf>,
    list: bool,
    hexdump: bool,
    hex: String,
    // lần chạy hiện tại
    log: Vec<String>,
    job: Option<Job>,
    result: Option<bool>,
    stopped: bool,
    prog: Option<(u64, u64)>,
    summary: Option<(bool, String)>,
}

/// Tiến trình tool đang chạy. Bị huỷ (kill) khi bấm Stop hoặc khi đóng cửa sổ.
struct Job {
    child: Arc<Mutex<Child>>,
    rx: Receiver<Msg>,
    stopped: bool,
}

impl Job {
    fn kill(&self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Thư mục "tool" nằm cạnh app; khi `cargo run` thì lấy ở thư mục hiện tại.
fn tool_dir() -> PathBuf {
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("tool")));
    match beside {
        Some(d) if d.is_dir() => d,
        _ => std::env::current_dir().unwrap_or_default().join("tool"),
    }
}

fn pump(r: impl Read, tx: &Sender<Msg>, ctx: &egui::Context) {
    for chunk in BufReader::new(r).split(b'\n').map_while(Result::ok) {
        let _ = tx.send(parse(String::from_utf8_lossy(&chunk).trim_end()));
        ctx.request_repaint();
    }
}

fn parse(line: &str) -> Msg {
    if let Some(r) = line.strip_prefix("@P ") {
        let mut n = r.split(' ').filter_map(|x| x.parse::<u64>().ok());
        if let (Some(d), Some(t)) = (n.next(), n.next()) {
            return Msg::Progress(d, t);
        }
    } else if let Some(r) = line.strip_prefix("@S ") {
        let (flag, text) = r.split_once(' ').unwrap_or((r, ""));
        return Msg::Summary(flag == "ok", text.to_string());
    }
    Msg::Line(line.to_string())
}

fn cmd_line(exe: &str, args: &[OsString]) -> String {
    format!("> {} {}", exe, args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "))
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.allocate_ui_with_layout(egui::vec2(LABEL_W, H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(LABEL_W);
        ui.label(RichText::new(text).color(MUTED));
    });
}

fn file_row(ui: &mut egui::Ui, title: &str, ext: &[&str], path: &mut Option<PathBuf>, folder: bool) {
    ui.horizontal(|ui| {
        label(ui, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_sized([84.0, H], egui::Button::new("Browse")).clicked() {
                let picked = rfd::FileDialog::new().add_filter("Supported", ext).add_filter("All files", &["*"]).pick_file();
                if picked.is_some() { *path = picked; }
            }
            // Chỉ dòng Good của kiểu missing moov: chọn cả thư mục profile .qdp, tool tự chọn profile khớp nhất.
            if folder && ui.add_sized([84.0, H], egui::Button::new("Folder")).on_hover_text("Pick a folder of .qdp profiles").clicked() {
                let picked = rfd::FileDialog::new().pick_folder();
                if picked.is_some() { *path = picked; }
            }
            let text = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            let mut shown = text.as_str();
            let edit = egui::TextEdit::singleline(&mut shown)
                .hint_text(if folder { "Profile (.qdp), reference file or folder" } else { "No file selected" })
                .margin(egui::Margin::symmetric(10.0, 4.0))
                .vertical_align(egui::Align::Center);
            ui.add_sized([ui.available_width(), H], edit);
        });
    });
}

/// Công tắc gạt có nhãn bên phải.
fn toggle(ui: &mut egui::Ui, on: &mut bool, text: &str) {
    let enabled = ui.is_enabled();
    let vis = ui.visuals().clone();
    let tint = |c: Color32| if enabled { c } else { vis.gray_out(c) };
    let galley = ui.painter().layout_no_wrap(text.into(), egui::TextStyle::Body.resolve(ui.style()), tint(Color32::from_rgb(0x3b, 0x46, 0x56)));
    let (w, h) = (28.0, 16.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w + 8.0 + galley.size().x, H), egui::Sense::click());
    if resp.clicked() { *on = !*on; }
    let track = egui::Rect::from_min_size(rect.left_center() - egui::vec2(0.0, h / 2.0), egui::vec2(w, h));
    let p = ui.painter();
    p.rect_filled(track, h / 2.0, tint(if *on { BLUE } else { Color32::from_rgb(0xcf, 0xd6, 0xe0) }));
    let x = if *on { track.right() - h / 2.0 } else { track.left() + h / 2.0 };
    p.circle_filled(egui::pos2(x, track.center().y), 6.0, Color32::WHITE);
    p.galley(egui::pos2(track.right() + 8.0, rect.center().y - galley.size().y / 2.0), galley, Color32::BLACK);
}

/// Tab trên header: chữ + gạch chân xanh khi chọn.
fn tab(ui: &mut egui::Ui, text: &str, on: bool) -> bool {
    let c = if on { Color32::from_rgb(0x1b, 0x23, 0x30) } else { MUTED };
    let galley = ui.painter().layout_no_wrap(text.into(), egui::FontId::proportional(15.0), c);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(galley.size().x, ui.available_height()), egui::Sense::click());
    let p = ui.painter();
    p.galley(egui::pos2(rect.left(), rect.center().y - galley.size().y / 2.0), galley, c);
    if on {
        p.rect_filled(egui::Rect::from_min_size(egui::pos2(rect.left(), rect.bottom() - 2.0), egui::vec2(rect.width(), 2.0)), 0.0, BLUE);
    }
    resp.clicked()
}

fn summary_row(ui: &mut egui::Ui, ok: bool, text: &str) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, if ok { GREEN } else { RED });
        ui.add(egui::Label::new(text).truncate());
    });
}

fn mb(b: u64) -> String {
    format!("{:.1}", b as f64 / 1e6)
}

/// Thanh tiến trình 8px. Có `prog` (byte đã xử lý / tổng) thì điền theo đó;
/// tool chưa báo tiến trình thì chạy đoạn màu qua lại.
fn progress(ui: &mut egui::Ui, running: bool, result: Option<bool>, prog: Option<(u64, u64)>) {
    let (area, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), H), egui::Sense::hover());
    let track = egui::Rect::from_center_size(area.center(), egui::vec2(area.width(), 8.0));
    let p = ui.painter();
    p.rect_filled(track, 4.0, TRACK);
    if running {
        match prog.filter(|p| p.1 > 0) {
            Some((d, t)) => {
                let w = track.width() * (d as f32 / t as f32).clamp(0.0, 1.0);
                p.rect_filled(egui::Rect::from_min_size(track.min, egui::vec2(w, 8.0)), 4.0, BLUE);
            }
            None => {
                let width = track.width() * 0.3;
                let phase = (ui.input(|i| i.time) * 2.0).sin() as f32 * 0.5 + 0.5;
                let min = track.min + egui::vec2((track.width() - width) * phase, 0.0);
                p.rect_filled(egui::Rect::from_min_size(min, egui::vec2(width, 8.0)), 4.0, BLUE);
                ui.ctx().request_repaint_after(Duration::from_millis(33));
            }
        }
    } else if let Some(ok) = result {
        p.rect_filled(track, 4.0, if ok { BLUE } else { RED });
    }
}

impl App {
    fn ready(&self) -> bool {
        self.job.is_none()
            && match self.tab {
                Tab::Repair => self.bad.is_some() && (TOOLS[self.tool].reference != Ref::Required || self.good.is_some()),
                Tab::Analyze => self.afile.is_some(),
            }
    }

    fn reset_run(&mut self) {
        self.log.clear();
        self.result = None;
        self.stopped = false;
        self.prog = None;
        self.summary = None;
    }

    fn stop(&mut self) {
        if let Some(j) = &mut self.job {
            j.stopped = true;
            j.kill();
        }
    }

    fn save_log(&self) {
        if let Some(p) = rfd::FileDialog::new().set_file_name("Log_Analyze.txt").add_filter("Text", &["txt"]).save_file() {
            let _ = std::fs::write(p, self.log.join("\r\n"));
        }
    }

    /// Lệnh sẽ chạy theo trạng thái form hiện tại; `None` nếu chưa đủ file.
    fn command(&self) -> Option<(&'static str, Vec<OsString>, Option<PathBuf>)> {
        Some(match self.tab {
            Tab::Repair => {
                let t = &TOOLS[self.tool];
                let bad = self.bad.clone()?;
                let mut a: Vec<OsString> = t.flag.into_iter().map(OsString::from).collect();
                if t.reference != Ref::None {
                    if let Some(g) = &self.good { a.push(g.as_os_str().to_owned()); }
                }
                a.push(bad.as_os_str().to_owned());
                if t.raw_opts {
                    for (on, flag) in [(self.video, "-vid"), (self.audio, "-aud"), (self.two_track, "--2track")] {
                        if on { a.push(flag.into()); }
                    }
                    // xuất luồng thô thì không có MP4 để đồng bộ
                    if self.sync && !self.video && !self.audio { a.push("--sync".into()); }
                }
                (REPAIR, a, bad.parent().map(PathBuf::from))
            }
            Tab::Analyze => {
                let f = self.afile.clone()?;
                let mut a: Vec<OsString> = vec![f.as_os_str().to_owned()];
                if self.list { a.push("-s".into()); }
                if self.hexdump {
                    let spec = self.hex.trim();
                    a.push("-x".into());
                    a.push(if spec.is_empty() { "0x0:64" } else { spec }.into());
                }
                (ANALYZE, a, None)
            }
        })
    }

    fn start(&mut self, ctx: &egui::Context) {
        let Some((exe, args, cwd)) = self.command() else { return };
        let mut cmd = Command::new(tool_dir().join(exe));
        cmd.args(&args);
        if let Some(dir) = cwd { cmd.current_dir(dir); }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // không bật cửa sổ console
        }

        self.reset_run();
        self.log = vec![cmd_line(exe, &args)];
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.log.push(format!("Cannot start tool: {e}"));
                self.result = Some(false);
                return;
            }
        };
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let child = Arc::new(Mutex::new(child));
        let (tx, rx) = channel();
        self.job = Some(Job { child: child.clone(), rx, stopped: false });
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let err = err.map(|e| {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                std::thread::spawn(move || pump(e, &tx, &ctx))
            });
            if let Some(o) = out { pump(o, &tx, &ctx); }
            if let Some(h) = err { let _ = h.join(); }
            // pipe chỉ đóng khi tiến trình thoát (hoặc bị kill) nên lúc này mới giữ khoá để wait
            let ok = child.lock().ok().and_then(|mut c| c.wait().ok()).is_some_and(|s| s.success());
            let _ = tx.send(Msg::Done(ok));
            ctx.request_repaint();
        });
    }

    fn repair_form(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            label(ui, "Type");
            let before = self.tool;
            egui::ComboBox::from_id_salt("tool")
                .width(ui.available_width())
                .selected_text(TOOLS[self.tool].label)
                .show_ui(ui, |ui| {
                    for (i, t) in TOOLS.iter().enumerate() {
                        ui.selectable_value(&mut self.tool, i, t.label);
                    }
                });
            if before != self.tool {
                (self.good, self.bad) = (None, None);
                (self.video, self.audio, self.two_track, self.sync) = (false, false, false, false);
                self.reset_run();
            }
        });
        let t = &TOOLS[self.tool];
        if t.reference != Ref::None {
            let title = if t.reference == Ref::Optional { "Good (opt)" } else { "Good" };
            file_row(ui, title, t.ref_ext, &mut self.good, t.flag.is_none());
        }
        file_row(ui, "Bad", t.bad_ext, &mut self.bad, false);
        if t.raw_opts {
            ui.horizontal(|ui| {
                label(ui, "");
                toggle(ui, &mut self.video, "Video only");
                toggle(ui, &mut self.audio, "Audio only");
                toggle(ui, &mut self.two_track, "2 audio tracks");
                let raw = self.video || self.audio;
                ui.add_enabled_ui(!raw, |ui| toggle(ui, &mut self.sync, "Sync A/V"));
            });
        }
    }

    fn analyze_form(&mut self, ui: &mut egui::Ui) {
        file_row(ui, "File", &["mp4", "mov", "3gp", "m4v"], &mut self.afile, false);
        ui.horizontal(|ui| {
            label(ui, "");
            toggle(ui, &mut self.list, "List samples");
            toggle(ui, &mut self.hexdump, "Hexdump");
            if self.hexdump {
                ui.add_sized([130.0, 28.0], egui::TextEdit::singleline(&mut self.hex).hint_text("0x0:64"));
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let mut done = None;
        if let Some(job) = &self.job {
            for m in job.rx.try_iter() {
                match m {
                    Msg::Line(l) => self.log.push(l),
                    // chỉ tiến, không lùi (tool quét nhiều lượt)
                    Msg::Progress(d, t) => if self.prog.map_or(true, |p| d >= p.0) { self.prog = Some((d, t)) },
                    Msg::Summary(ok, s) => self.summary = Some((ok, s)),
                    Msg::Done(ok) => done = Some(ok),
                }
            }
        }
        if let Some(ok) = done {
            let stopped = self.job.take().is_some_and(|j| j.stopped);
            self.stopped = stopped;
            self.result = Some(ok && !stopped);
            if stopped { self.log.push("  Stopped by user".to_string()); }
        }
        // chưa chạy: log luôn hiện lệnh sẽ chạy theo form hiện tại
        if self.job.is_none() && self.result.is_none() {
            self.log = self.command().map(|(e, a, _)| vec![cmd_line(e, &a)]).unwrap_or_default();
        }
        let running = self.job.is_some();
        let stopping = self.job.as_ref().is_some_and(|j| j.stopped);
        let frame = egui::Frame::none().fill(BG);
        let header = egui::Frame::none().fill(Color32::WHITE).inner_margin(egui::Margin::symmetric(14.0, 0.0));
        let bottom = frame.inner_margin(egui::Margin { left: 14.0, right: 14.0, top: 8.0, bottom: 12.0 });
        let center = frame.inner_margin(egui::Margin { left: 14.0, right: 14.0, top: 12.0, bottom: 0.0 });

        egui::TopBottomPanel::top("header").frame(header).exact_height(38.0).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                ui.add_enabled_ui(!running, |ui| {
                    for (t, name) in [(Tab::Repair, "Repair"), (Tab::Analyze, "Analyze")] {
                        if tab(ui, name, self.tab == t) && self.tab != t {
                            self.tab = t;
                            self.reset_run();
                        }
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("actions").frame(bottom).show_separator_line(false).show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (name, w) = if self.tab == Tab::Repair { ("Repair", 96.0) } else { ("Analyze", 96.0) };
                if running {
                    let stop = egui::Button::new(RichText::new("Stop").color(RED).strong()).stroke(egui::Stroke::new(1.0_f32, RED));
                    let clicked = ui.add_enabled_ui(!stopping, |ui| ui.add_sized([w, H], stop).clicked()).inner;
                    if clicked { self.stop(); }
                } else {
                    let button = egui::Button::new(RichText::new(name).color(Color32::WHITE).strong()).fill(BLUE);
                    let clicked = ui.add_enabled_ui(self.ready(), |ui| ui.add_sized([w, H], button).clicked()).inner;
                    if clicked { self.start(ctx); }
                    if self.tab == Tab::Analyze {
                        let can = self.result.is_some();
                        if ui.add_enabled_ui(can, |ui| ui.add_sized([84.0, H], egui::Button::new("Save log")).clicked()).inner {
                            self.save_log();
                        }
                    }
                }
                let text = match (self.result, self.prog) {
                    _ if stopping => "Stopping…".to_string(),
                    (_, Some((d, t))) if running && t > 0 => format!("{}%", d * 100 / t),
                    _ if running => "Working…".to_string(),
                    _ if self.stopped => "Stopped".to_string(),
                    (Some(true), _) => "Done".to_string(),
                    (Some(false), _) => "Failed".to_string(),
                    _ => String::new(),
                };
                ui.allocate_ui_with_layout(egui::vec2(60.0, H), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(text);
                });
                if let (true, Some((d, t))) = (running, self.prog) {
                    ui.label(RichText::new(format!("{} / {} MB", mb(d), mb(t))).small().color(MUTED));
                }
                progress(ui, running, self.result, self.prog);
            });
        });

        egui::CentralPanel::default().frame(center).show(ctx, |ui| {
            ui.add_enabled_ui(!running, |ui| match self.tab {
                Tab::Repair => self.repair_form(ui),
                Tab::Analyze => self.analyze_form(ui),
            });
            if let (Tab::Analyze, Some((ok, text))) = (self.tab, &self.summary) {
                summary_row(ui, *ok, text);
            }
            egui::Frame::none().fill(Color32::from_rgb(0x1e, 0x25, 0x30)).rounding(8.0).inner_margin(egui::Margin::same(8.0)).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing.y = 2.0;
                let row_h = ui.fonts(|f| f.row_height(&egui::FontId::monospace(13.0)));
                // chỉ dựng các dòng đang thấy: log -s có thể dài hàng chục nghìn dòng
                // dòng lệnh (`> exe args`) có thể rất dài: xuống dòng, ghim phía trên; phần còn lại cuộn
                let (head, rest) = match self.log.split_first() {
                    Some((h, r)) if h.starts_with('>') => (Some(h), r),
                    _ => (None, &self.log[..]),
                };
                if let Some(h) = head {
                    ui.add(egui::Label::new(log_job(h)).wrap_mode(egui::TextWrapMode::Wrap));
                }
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, row_h, rest.len(), |ui, range| {
                    for line in &rest[range] {
                        ui.add(egui::Label::new(log_job(line)).wrap_mode(egui::TextWrapMode::Truncate));
                    }
                });
            });
        });
    }
}

/// Tô màu một dòng log theo nhãn đầu dòng; nội dung dòng giữ nguyên.
fn log_job(line: &str) -> egui::text::LayoutJob {
    const TEXT: Color32 = Color32::from_rgb(0xd5, 0xdd, 0xe8);
    const DIM: Color32 = Color32::from_rgb(0x7f, 0x8e, 0xa3);
    const STEP: Color32 = Color32::from_rgb(0x6c, 0xb2, 0xff);
    const GOOD: Color32 = Color32::from_rgb(0x5e, 0xcf, 0x8b);
    const WARN: Color32 = Color32::from_rgb(0xf0, 0xb4, 0x5a);
    const BAD: Color32 = Color32::from_rgb(0xf0, 0x71, 0x78);

    fn push(job: &mut egui::text::LayoutJob, s: &str, c: Color32) {
        job.append(s, 0.0, egui::text::TextFormat::simple(egui::FontId::monospace(13.0), c));
    }

    let mut job = egui::text::LayoutJob::default();
    let t = line.trim_start();
    if t.starts_with('>') {
        push(&mut job, line, DIM);
    } else if t.starts_with('[') {
        push(&mut job, line, STEP);
    } else if line.starts_with("  ") && line.len() > 13 && line.is_char_boundary(13) {
        let (key, val) = line.split_at(13); // "  " + nhãn rộng 11
        let c = match key.trim() {
            "Saved" | "Recovered" | "Result" => GOOD,
            "Skipped" | "Warning" | "Note" => WARN,
            "Failed" => BAD,
            _ => TEXT,
        };
        push(&mut job, key, DIM);
        push(&mut job, val, c);
    } else {
        push(&mut job, line, TEXT);
    }
    job
}

fn setup_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.rounding = egui::Rounding::same(6.0);
    }
    v.selection.bg_fill = Color32::from_rgb(0xcf, 0xe0, 0xfb);
    ctx.set_visuals(v);

    ctx.style_mut(|s| {
        use egui::{FontFamily::{Monospace, Proportional}, FontId, TextStyle};
        s.text_styles.insert(TextStyle::Body, FontId::new(15.0, Proportional));
        s.text_styles.insert(TextStyle::Button, FontId::new(15.0, Proportional));
        s.text_styles.insert(TextStyle::Monospace, FontId::new(14.0, Monospace));
        s.spacing.interact_size.y = H;
        s.spacing.item_spacing = egui::vec2(8.0, 8.0);
        s.spacing.icon_width = 18.0;
    });

    // Segoe UI để hiển thị đúng tên file tiếng Việt
    if let Ok(bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("segoe".into(), egui::FontData::from_owned(bytes));
        fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "segoe".into());
        fonts.families.entry(egui::FontFamily::Monospace).or_default().push("segoe".into());
        ctx.set_fonts(fonts);
    }
}

/// Icon cửa sổ/taskbar (PNG 256x256 nhúng sẵn trong exe); lỗi giải mã thì chạy không icon.
fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory_with_format(include_bytes!("../../../assets/QDFix.png"), image::ImageFormat::Png).ok()?;
    let img = img.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData { rgba: img.into_raw(), width, height })
}

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([720.0, 650.0]).with_min_inner_size([720.0, 650.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("QDFix", options, Box::new(|cc| {
        setup_style(&cc.egui_ctx);
        Ok(Box::new(App::default()))
    }))
}
