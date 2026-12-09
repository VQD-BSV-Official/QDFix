#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{self, Color32, RichText};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};

const BLUE: Color32 = Color32::from_rgb(0x25, 0x63, 0xc9);
const BG: Color32 = Color32::from_rgb(0xf6, 0xf8, 0xfb);

#[derive(PartialEq)]
enum Ref { None, Required, Optional }

struct Tool { label: &'static str, exe: &'static str, reference: Ref, ref_ext: &'static str, bad_ext: &'static [&'static str] }

const TOOLS: [Tool; 6] = [
    Tool { label: "MP4, MOV, 3GP - miss-moov", exe: "miss-moov.exe", reference: Ref::Required, ref_ext: "mp4", bad_ext: &["mp4", "mov", "3gp"] },
    Tool { label: "dat-repair", exe: "dat-repair.exe", reference: Ref::Required, ref_ext: "mp4", bad_ext: &["dat"] },
    Tool { label: "rsv-repair", exe: "rsv-repair.exe", reference: Ref::Required, ref_ext: "mp4", bad_ext: &["rsv"] },
    Tool { label: "mxf-repair", exe: "mxf-repair.exe", reference: Ref::Required, ref_ext: "mxf", bad_ext: &["mxf"] },
    Tool { label: "wav-repair", exe: "wav-repair.exe", reference: Ref::Optional, ref_ext: "wav", bad_ext: &["wav"] },
    Tool { label: "ransom-repair", exe: "ransom-repair.exe", reference: Ref::None, ref_ext: "", bad_ext: &["mp4"] },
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
    rx: Option<Receiver<Msg>>,
    result: Option<bool>,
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
        ui.ctx().request_repaint();
    } else if let Some(ok) = result {
        let color = if ok { BLUE } else { Color32::from_rgb(0xc0, 0x39, 0x2b) };
        ui.painter().rect_filled(track, 4.0, color);
    }
}

impl App {
    fn ready(&self) -> bool {
        self.rx.is_none() && self.bad.is_some() && (TOOLS[self.tool].reference != Ref::Required || self.good.is_some())
    }

    fn start(&mut self, ctx: &egui::Context) {
        let t = &TOOLS[self.tool];
        let Some(bad) = self.bad.clone() else { return };
        let mut cmd = Command::new(tool_dir().join(t.exe));
        if t.reference != Ref::None {
            if let Some(g) = &self.good { cmd.arg(g); }
        }
        cmd.arg(&bad);
        if self.tool == 0 {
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
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let ok = match cmd.spawn() {
                Ok(mut child) => {
                    let err = child.stderr.take().map(|e| {
                        let (tx, ctx) = (tx.clone(), ctx.clone());
                        std::thread::spawn(move || pump(e, &tx, &ctx))
                    });
                    if let Some(out) = child.stdout.take() { pump(out, &tx, &ctx); }
                    if let Some(h) = err { let _ = h.join(); }
                    child.wait().map(|s| s.success()).unwrap_or(false)
                }
                Err(e) => {
                    let _ = tx.send(Msg::Line(format!("Cannot start tool: {e}")));
                    false
                }
            };
            let _ = tx.send(Msg::Done(ok));
            ctx.request_repaint();
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let msgs: Vec<Msg> = self.rx.as_ref().map(|r| r.try_iter().collect()).unwrap_or_default();
        for m in msgs {
            match m {
                Msg::Line(l) => self.log.push(l),
                Msg::Done(ok) => { self.result = Some(ok); self.rx = None; }
            }
        }
        let running = self.rx.is_some();
        let frame = egui::Frame::none().fill(BG);
        let bottom = frame.inner_margin(egui::Margin { left: 16.0, right: 16.0, top: 10.0, bottom: 16.0 });
        let center = frame.inner_margin(egui::Margin { left: 16.0, right: 16.0, top: 16.0, bottom: 0.0 });

        egui::TopBottomPanel::bottom("actions").frame(bottom).show_separator_line(false).show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = egui::Button::new(RichText::new("Repair").color(Color32::WHITE).strong()).fill(BLUE);
                let clicked = ui.add_enabled_ui(self.ready(), |ui| ui.add_sized([100.0, 36.0], button).clicked()).inner;
                if clicked { self.start(ctx); }
                let text = match self.result {
                    _ if running => "Working…",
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
                    file_row(ui, title, &[t.ref_ext], &mut self.good);
                }
                file_row(ui, "Damaged file", t.bad_ext, &mut self.bad);
                if self.tool == 0 {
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

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([720.0, 660.0]).with_min_inner_size([680.0, 440.0]),
        ..Default::default()
    };
    eframe::run_native("QDFix", options, Box::new(|cc| {
        setup_style(&cc.egui_ctx);
        Ok(Box::new(App::default()))
    }))
}
