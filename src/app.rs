//! The egui bench: one [`HalfView`] per keyboard half, each with its own
//! emulator session, screen, held keys and console column.

use eframe::egui;

use tk_pie_sim::config::{Config, HalfConfig};
use tk_pie_sim::cosim::EmuSession;

use crate::ui;
use crate::virtual_display::VirtualDisplay;

/// One keyboard half: its emulator session plus the per-half UI state (screen,
/// held keys, screen sequencing). Both halves run as fully independent
/// emulators, so everything that was once "the session" lives here, once per
/// half.
struct HalfView {
    /// The validated config (from pre-flight); kept so "restart" can relaunch
    /// from the same settings.
    config: HalfConfig,
    /// Half label (`"left"` / `"right"`), for the column heading and console.
    label: String,
    session: Option<EmuSession>,
    /// A spawn failure from a (re)start; the pre-flight catches everything else.
    startup_error: Option<String>,
    display: VirtualDisplay,
    /// Per-switch "currently held" state, to emit press/release edges.
    held: Vec<bool>,
    /// `screen_seq` of the last frame pushed into `display`, so we only re-blit
    /// when the session has decoded a newer one.
    last_screen_seq: u64,
    /// True once a real firmware frame has been shown (the panel then drops its
    /// "waiting…" hint). Reset on restart.
    screen_live: bool,
}

impl HalfView {
    fn new(config: HalfConfig) -> Self {
        let label = config.label.clone();
        let mut view = HalfView {
            config,
            label,
            session: None,
            startup_error: None,
            display: VirtualDisplay::new(),
            held: Vec::new(),
            last_screen_seq: 0,
            screen_live: false,
        };
        view.start_emulator();
        view
    }

    /// (Re)launch esp-emu from the validated config. The firmware/esp-emu
    /// existence checks already happened in pre-flight; only a spawn failure is
    /// reportable here.
    fn start_emulator(&mut self) {
        self.session = None;
        // Blank the screen until the fresh session decodes the firmware's first
        // frame, so a restart doesn't keep showing the previous session's frame.
        self.last_screen_seq = 0;
        self.screen_live = false;
        self.display = VirtualDisplay::new();
        match EmuSession::start(self.config.clone()) {
            Ok(s) => {
                self.session = Some(s);
                self.startup_error = None;
            }
            Err(e) => {
                self.session = None;
                self.startup_error = Some(format!("failed to launch esp-emu: {e}"));
            }
        }
    }

    /// Pull the latest decoded niceview frame (if newer) and blit it into the
    /// display. Cloning out under the lock keeps the lock short.
    fn pull_frame(&mut self) {
        let new_frame = self.session.as_ref().and_then(|session| {
            let s = session.shared.lock().unwrap();
            (s.screen_seq != self.last_screen_seq)
                .then(|| s.screen.as_ref().map(|f| (s.screen_seq, f.clone())))
                .flatten()
        });
        if let Some((seq, frame)) = new_frame {
            self.display.set_frame(&frame);
            self.last_screen_seq = seq;
            self.screen_live = true;
        }
    }
}

pub struct BenchApp {
    halves: Vec<HalfView>,
}

impl BenchApp {
    pub fn new(_cc: &eframe::CreationContext<'_>, config: Config) -> Self {
        let configs = match config {
            Config::Left(left) => vec![left],
            Config::Right(right) => vec![right],
            Config::Both { left, right } => vec![left, right],
        };
        BenchApp {
            halves: configs.into_iter().map(HalfView::new).collect(),
        }
    }
}

impl eframe::App for BenchApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Top status panel: one running/stopped indicator + restart per half.
        egui::TopBottomPanel::top("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("tk-pie-sim");
                for half in &mut self.halves {
                    ui.separator();
                    let running = half
                        .session
                        .as_ref()
                        .map(|s| s.shared.lock().unwrap().connected)
                        .unwrap_or(false);
                    if running {
                        ui.colored_label(
                            egui::Color32::from_rgb(90, 200, 120),
                            format!("● {} running", half.label),
                        );
                    } else {
                        ui.colored_label(
                            egui::Color32::from_rgb(220, 120, 90),
                            format!("● {} stopped", half.label),
                        );
                        if ui.button(format!("restart {}", half.label)).clicked() {
                            half.start_emulator();
                        }
                    }
                    let err = half.startup_error.clone().or_else(|| {
                        half.session
                            .as_ref()
                            .and_then(|s| s.shared.lock().unwrap().error.clone())
                    });
                    if let Some(e) = err {
                        ui.weak(format!("({e})"));
                    }
                }
            });
        });

        // Per-half frame pull.
        for half in &mut self.halves {
            half.pull_frame();
        }

        // One self-contained column per half: heading, screen, keys, console.
        egui::CentralPanel::default().show(ctx, |ui| {
            let n = self.halves.len();
            ui.columns(n, |cols| {
                for (col, half) in cols.iter_mut().zip(self.halves.iter_mut()) {
                    col.heading(&half.label);
                    col.separator();
                    let session = half.session.as_ref();
                    ui::screen::show(col, &half.display, half.screen_live);
                    col.separator();

                    // Resizable log at the bottom; the keys fill the rest and
                    // scroll when the log is dragged large, so they never overflow
                    // into the log area.
                    egui::TopBottomPanel::bottom(egui::Id::new(("log_panel", half.label.as_str())))
                        .resizable(true)
                        .default_height(180.0)
                        .min_height(80.0)
                        .show_inside(col, |ui| {
                            ui::log::show(ui, session, &half.label);
                        });
                    egui::CentralPanel::default().show_inside(col, |ui| {
                        egui::ScrollArea::both()
                            .id_salt(("keys_scroll", half.label.as_str()))
                            .show(ui, |ui| {
                                ui::keys::show(ui, session, &mut half.held, &half.label);
                            });
                    });
                }
            });
        });

        // keep serial + button-hold responsive
        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}
