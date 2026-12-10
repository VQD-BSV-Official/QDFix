#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{self, Color32, RichText};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xc9);
const BG: Color32 = Color32::from_rgb(0xf6, 0xf8, 0xfb);
const RED: Color32 = Color32::from_rgb(0xc0, 0x39, 0x2b);

#[derive(PartialEq)]
enum Ref { None, Required, Optional }

struct Tool {
    label: &'static str,
    exe: &'static str,
    reference: Ref,
    ref_ext: &'static [&'static str],
    bad_ext: &'static [&'static str],
    raw_opts: bool, // có các tuỳ chọn -vid / -aud / --2track (chỉ miss-moov)
}

const TOOLS: [Tool; 6] = [
    Tool { label: "MP4, MOV, 3GP – missing moov", exe: "miss-moov.exe", reference: Ref::Required, ref_ext: &["mp4", "mov", "3gp"], bad_ext: &["mp4", "mov", "3gp"], raw_opts: true },
    Tool { label: "DAT – Rebuild moov", exe: "dat-repair.exe", reference: Ref::Required, ref_ext: &["mp4"], bad_ext: &["dat"], raw_opts: false },
    Tool { label: "RSV – Rebuild moov", exe: "rsv-repair.exe", reference: Ref::Required, ref_ext: &["mp4"], bad_ext: &["rsv"], raw_opts: false },
    Tool { label: "MXF – Repair structure", exe: "mxf-repair.exe", reference: Ref::Required, ref_ext: &["mxf"], bad_ext: &["mxf"], raw_opts: false },
    Tool { label: "WAV – Repair structure", exe: "wav-repair.exe", reference: Ref::Optional, ref_ext: &["wav"], bad_ext: &["wav"], raw_opts: false },
    Tool { label: "MP4 – Ransomware damage", exe: "ransom-repair.exe", reference: Ref::None, ref_ext: &[], bad_ext: &["mp4"], raw_opts: false },
];

enum Msg { Line(String), Done(bool) }

#[derive(Default)]
struct App {
    tool: usize,
    good: Option<PathBuf>,
    bad: Option<PathBuf>,
    video: bool,
    audio: bool,
    two_track: bool,
    log: Vec<String>,
    job: Option<Job>,
    result: Option<bool>,
    stopped: bool,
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
        let line = String::from_utf8_lossy(&chunk).trim_end().to_string();
        let _ = tx.send(Msg::Line(line));
        ctx.request_repaint();
    }
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.allocate_ui_with_layout(egui::vec2(130.0, 36.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(130.0);
        ui.label(text);
    });
}

fn file_row(ui: &mut egui::Ui, title: &str, ext: &[&str], path: &mut Option<PathBuf>) {
    ui.horizontal(|ui| {
        label(ui, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_sized([100.0, 36.0], egui::Button::new("Browse…")).clicked() {
                let picked = rfd::FileDialog::new().add_filter("Supported", ext).add_filter("All files", &["*"]).pick_file();
                if picked.is_some() { *path = picked; }
            }
            let text = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            let mut shown = text.as_str();
            let edit = egui::TextEdit::singleline(&mut shown)
                .hint_text("No file selected")
                .margin(egui::Margin::symmetric(10.0, 4.0))
                .vertical_align(egui::Align::Center);
            ui.add_sized([ui.available_width(), 36.0], edit);
        });
    });
}

/// Thanh tiến trình mảnh 8px, canh giữa theo chiều cao nút.
fn progress(ui: &mut egui::Ui, running: bool, result: Option<bool>) {
    let (area, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::hover());
    let track = egui::Rect::from_center_size(area.center(), egui::vec2(area.width(), 8.0));
    ui.painter().rect_filled(track, 4.0, Color32::from_rgb(0xdd, 0xe2, 0xea));
    if running {
        // đoạn màu chạy qua lại trong lúc đang xử lý
        let width = track.width() * 0.3;
        let phase = (ui.input(|i| i.time) * 2.0).sin() as f32 * 0.5 + 0.5;
        let min = track.min + egui::vec2((track.width() - width) * phase, 0.0);
        ui.painter().rect_filled(egui::Rect::from_min_size(min, egui::vec2(width, 8.0)), 4.0, BLUE);
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    } else if let Some(ok) = result {
        let color = if ok { BLUE } else { RED };
        ui.painter().rect_filled(track, 4.0, color);
    }
}

impl App {
    fn ready(&self) -> bool {
        self.job.is_none() && self.bad.is_some() && (TOOLS[self.tool].reference != Ref::Required || self.good.is_some())
    }

    fn stop(&mut self) {
        if let Some(j) = &mut self.job {
            j.stopped = true;
            j.kill();
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        let t = &TOOLS[self.tool];
        let Some(bad) = self.bad.clone() else { return };
        let mut cmd = Command::new(tool_dir().join(t.exe));
        if t.reference != Ref::None {
            if let Some(g) = &self.good { cmd.arg(g); }
        }
        cmd.arg(&bad);
        if t.raw_opts {
            for (on, flag) in [(self.video, "-vid"), (self.audio, "-aud"), (self.two_track, "--2track")] {
                if on { cmd.arg(flag); }
            }
        }
        if let Some(dir) = bad.parent() { cmd.current_dir(dir); }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // không bật cửa sổ console
        }

        self.log = vec![format!("> {} {}", t.exe, cmd.get_args().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "))];
        self.result = None;
        self.stopped = false;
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
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let mut done = None;
        if let Some(job) = &self.job {
            for m in job.rx.try_iter() {
                match m {
                    Msg::Line(l) => self.log.push(l),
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
        let running = self.job.is_some();
        let stopping = self.job.as_ref().is_some_and(|j| j.stopped);
        let frame = egui::Frame::none().fill(BG);
        let bottom = frame.inner_margin(egui::Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 16.0 });
        let center = frame.inner_margin(egui::Margin { left: 16.0, right: 16.0, top: 16.0, bottom: 0.0 });

        egui::TopBottomPanel::bottom("actions").frame(bottom).show_separator_line(false).show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if running {
                    let stop = egui::Button::new(RichText::new("Stop").color(RED).strong()).stroke(egui::Stroke::new(1.0, RED));
                    let clicked = ui.add_enabled_ui(!stopping, |ui| ui.add_sized([100.0, 36.0], stop).clicked()).inner;
                    if clicked { self.stop(); }
                } else {
                    let button = egui::Button::new(RichText::new("Repair").color(Color32::WHITE).strong()).fill(BLUE);
                    let clicked = ui.add_enabled_ui(self.ready(), |ui| ui.add_sized([100.0, 36.0], button).clicked()).inner;
                    if clicked { self.start(ctx); }
                }
                let text = match self.result {
                    _ if stopping => "Stopping…",
                    _ if running => "Working…",
                    _ if self.stopped => "Stopped",
                    Some(true) => "Done",
                    Some(false) => "Failed",
                    None => "",
                };
                if !text.is_empty() { ui.label(text); }
                progress(ui, running, self.result);
            });
        });

        egui::CentralPanel::default().frame(center).show(ctx, |ui| {
            ui.add_enabled_ui(!running, |ui| {
                ui.horizontal(|ui| {
                    label(ui, "Repair type");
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
                        *self = App { tool: self.tool, ..Default::default() };
                    }
                });
                let t = &TOOLS[self.tool];
                if t.reference != Ref::None {
                    let title = if t.reference == Ref::Optional { "Reference (opt)" } else { "Reference file" };
                    file_row(ui, title, t.ref_ext, &mut self.good);
                }
                file_row(ui, "Damaged file", t.bad_ext, &mut self.bad);
                if t.raw_opts {
                    ui.horizontal(|ui| {
                        label(ui, "");
                        ui.checkbox(&mut self.video, "Video only (raw)");
                        ui.checkbox(&mut self.audio, "Audio only (raw)");
                        ui.checkbox(&mut self.two_track, "2 audio tracks");
                    });
                }
            });
            egui::Frame::none().fill(Color32::from_rgb(0x1e, 0x25, 0x30)).rounding(8.0).inner_margin(egui::Margin::same(8.0)).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for line in &self.log {
                        ui.label(log_job(line));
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
        job.append(s, 0.0, egui::text::TextFormat::simple(egui::FontId::monospace(14.0), c));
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
            "Saved" | "Recovered" => GOOD,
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
        s.text_styles.insert(TextStyle::Body, FontId::new(16.0, Proportional));
        s.text_styles.insert(TextStyle::Button, FontId::new(16.0, Proportional));
        s.text_styles.insert(TextStyle::Monospace, FontId::new(14.0, Monospace));
        s.spacing.interact_size.y = 36.0;
        s.spacing.item_spacing = egui::vec2(8.0, 10.0);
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
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([720.0, 660.0]).with_min_inner_size([680.0, 440.0]);
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("QDFix", options, Box::new(|cc| {
        setup_style(&cc.egui_ctx);
        Ok(Box::new(App::default()))
    }))
}
