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
    Tool { label: "mxf-repair", exe: "mxf-repair.exe", reference: Ref::None, ref_ext: "", bad_ext: &["mxf"] },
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
    ui.allocate_ui_with_layout(egui::vec2(100.0, 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(100.0);
        ui.label(text);
    });
}

fn file_row(ui: &mut egui::Ui, title: &str, ext: &[&str], path: &mut Option<PathBuf>) {
    ui.horizontal(|ui| {
        label(ui, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add_sized([76.0, 28.0], egui::Button::new("Browse…")).clicked() {
                let picked = rfd::FileDialog::new().add_filter("Supported", ext).add_filter("All files", &["*"]).pick_file();
                if picked.is_some() { *path = picked; }
            }
            let text = path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
            ui.add_sized([ui.available_width(), 28.0], egui::TextEdit::singleline(&mut text.as_str()).hint_text("No file selected"));
        });
    });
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
        let frame = egui::Frame::none().fill(BG).inner_margin(egui::Margin::same(12.0));

        egui::TopBottomPanel::bottom("actions").frame(frame).show_separator_line(false).show(ctx, |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let button = egui::Button::new(RichText::new("Repair").color(Color32::WHITE).strong()).fill(BLUE);
                let clicked = ui.add_enabled_ui(self.ready(), |ui| ui.add_sized([76.0, 28.0], button).clicked()).inner;
                if clicked { self.start(ctx); }
                let (value, text) = match self.result {
                    _ if running => (1.0, "Working…"),
                    Some(true) => (1.0, "Done"),
                    Some(false) => (1.0, "Failed"),
                    None => (0.0, ""),
                };
                let color = if self.result == Some(false) { Color32::from_rgb(0xc0, 0x39, 0x2b) } else { BLUE };
                ui.add(egui::ProgressBar::new(value).fill(color).text(text).animate(running).desired_width(ui.available_width()));
            });
        });

        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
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
                    for line in &self.log {
                        ui.label(RichText::new(line).monospace().color(Color32::from_rgb(0xd5, 0xdd, 0xe8)));
                    }
                });
            });
        });
    }
}

fn setup_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.rounding = egui::Rounding::same(6.0);
    }
    v.selection.bg_fill = Color32::from_rgb(0xcf, 0xe0, 0xfb);
    ctx.set_visuals(v);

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
        viewport: egui::ViewportBuilder::default().with_inner_size([540.0, 340.0]).with_min_inner_size([520.0, 300.0]),
        ..Default::default()
    };
    eframe::run_native("Repair Toolbox", options, Box::new(|cc| {
        setup_style(&cc.egui_ctx);
        Ok(Box::new(App::default()))
    }))
}
