//! Shell: navigation, top bar with link status, toasts, frame loop.
//! Views get `&Shared` and queue `Act`s, which run after the frame.

use crate::core::boards::{self, BoardId};
use crate::core::config::{Config, FirmwareProfile};
use crate::core::link::{self, PortInfo};
use crate::core::svd::{self, Peripheral};
use crate::theme::{self, Pal};
use crate::views;
use crate::widgets::chip;
use crate::worker::{Job, LogLine, Sample, State, Tone, Txn, Worker};
use eframe::egui::{self, RichText};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Overview,
    Tune,
    FirmwarePilot,
    PrimGpt,
    Board,
    Mcu,
    Memory,
    Boot,
    Regs,
    Proto,
    Rtos,
    Scope,
    Log,
    Debug,
    Learn,
    Settings,
}

impl View {
    pub fn requires_primgpt(self) -> bool {
        matches!(self, Self::PrimGpt | Self::Proto | Self::Rtos | Self::Scope | Self::Log)
    }
}

/// (view, icon, title, hint). Everyday screens, always visible (as in H7 Studio).
pub const NAV: &[(View, &str, &str, &str)] = &[
    (View::Overview, "◉", "Обзор", "проект, вариант прошивки, сборка, сверка и подключение ST-Link"),
    (View::Tune, "✎", "Правка кода", "поменять число в исходнике, собрать, прошить и замерить на плате"),
    (View::FirmwarePilot, "✓", "Подлинность ПО", "подписанный пакет: подлинное / ошибочное / подделка, прошивка и сверка платы"),
    (View::PrimGpt, "◇", "primGPT", "UART, STATUS, симулятор и автотест"),
    (View::Rtos, "⟳", "Исполнение", "FreeRTOS: задачи, стеки, куча · суперцикл: задания и время прохода"),
    (View::Scope, "∿", "Осциллограф", "счётчики и запасы во времени, событие-триггер, запись и CSV"),
    (View::Proto, "⇄", "Команды", "UART1: команды и ответы платы, кадры, CRC, тест надёжности"),
    (View::Log, "☰", "Лог", "текстовый лог прошивки, только чтение"),
    (View::Debug, "⚙", "SWD-отладка", "ядро, исходники, переменные и точки останова"),
];

/// Screens for the firmware developer and hardware bring-up, in the folded
/// "Инженерам" section.
pub const NAV_ENG: &[(View, &str, &str, &str)] = &[
    (View::Board, "▦", "Плата", "выводы, функции, что подключено"),
    (View::Mcu, "◫", "Контроллер", "структура, память, тактирование"),
    (View::Memory, "▤", "Память и векторы", "где лежит код и данные, таблица прерываний"),
    (View::Boot, "▶", "Старт и сброс", "путь от сброса до задач, причины сброса, питание"),
    (View::Regs, "≣", "Регистры", "все регистры из SVD, живое чтение по SWD"),
    (View::Learn, "✎", "Справочник", "как устроен контроллер и этот проект"),
    (View::Settings, "⚒", "Настройки", "порты, OpenOCD, пути"),
];

pub enum Act {
    Job(Box<Job>),
    Go(View),
    Toast(Tone, String),
    SaveCfg(Box<Config>),
    EditorFollow(bool),
    /// Switch the studio to another board (profile, SVD, project, ports).
    Board(BoardId),
    /// Make this firmware folder the active project; switches the board when
    /// the folder belongs to the other one.
    Project(String),
    FirmwareProfile(FirmwareProfile),
    ProjectElf(String),
    RefreshPorts,
    Theme(bool),
    OpenPeriph(String),
    ClearTxns,
    ClearLog,
    /// Open the AI assistant window with a fresh snapshot (if there is no draft).
    Assistant,
}

pub struct Shared {
    pub st: State,
    pub svd: Arc<Vec<Peripheral>>,
    pub txns: VecDeque<Txn>,
    pub lines: VecDeque<LogLine>,
    pub samples: VecDeque<Sample>,
    pub cfg: Config,
    pub profile: FirmwareProfile,
    pub ports: Vec<PortInfo>,
    pub pal: Pal,
    pub view: View,
    pub busy: bool,
    acts: RefCell<Vec<Act>>,
}

impl Shared {
    pub fn act(&self, a: Act) {
        self.acts.borrow_mut().push(a);
    }
    pub fn job(&self, j: Job) {
        self.act(Act::Job(Box::new(j)));
    }
    pub fn send(&self, body: Vec<u8>) {
        self.job(Job::Send { body, raw: false });
    }
    pub fn periph(&self, name: &str) -> Option<&Peripheral> {
        self.svd.iter().find(|p| p.name == name)
    }
    /// Value read over SWD for this address, if any.
    pub fn mem(&self, addr: u32) -> Option<u32> {
        self.st.mem.get(&addr).copied()
    }
    pub fn uart_ok(&self) -> bool {
        self.st.proto.is_some()
    }
    pub fn swd_ok(&self) -> bool {
        self.st.swd.is_some()
    }
    pub fn primgpt(&self) -> bool {
        self.profile == FirmwareProfile::PrimGpt
    }
}

#[derive(Default)]
pub struct ViewState {
    pub overview: views::overview::St,
    pub tune: views::tune::St,
    pub firmware_pilot: views::firmware_pilot::St,
    pub primgpt: views::primgpt::St,
    pub board: views::board::St,
    pub mcu: views::mcu::St,
    pub memory: views::memory::St,
    pub boot: views::boot::St,
    pub regs: views::regs::St,
    pub proto: views::proto_view::St,
    pub rtos: views::rtos::St,
    pub scope: views::scope::St,
    pub log: views::log::St,
    pub debug: views::debug::St,
    pub learn: views::learn::St,
    pub settings: views::settings::St,
}

struct ToastMsg {
    tone: Tone,
    text: String,
    until: Instant,
}

pub struct App {
    sh: Shared,
    vs: ViewState,
    worker: Worker,
    toasts: Vec<ToastMsg>,
    shots: Option<crate::shots::Shots>,
    assistant: views::assistant::Panel,
    /// The "Инженерам" section of the sidebar is unfolded.
    eng_open: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> App {
        let mut cfg = if std::env::var_os("APP_SHOTS").is_some() {
            Config::default()
        } else {
            Config::load()
        };
        // screenshot tour of another board: APP_BOARD=blackpill (not saved)
        if let Some(id) = std::env::var("APP_BOARD").ok().and_then(|s| BoardId::ALL.into_iter().find(|b| b.key() == s)) {
            cfg.switch_board(id);
        }
        theme::install_fonts(&cc.egui_ctx);
        let pal = Pal::get(cfg.dark);
        theme::apply(&cc.egui_ctx, &pal);
        let svd = Arc::new(svd::parse_board(boards::cur()));
        let worker = Worker::spawn(cc.egui_ctx.clone(), svd.clone(), &cfg);
        let profile = cfg.firmware_profile();
        let primgpt = profile == FirmwareProfile::PrimGpt;
        let shots = crate::shots::Shots::from_env(primgpt);
        if shots.is_some() && primgpt {
            // demo data for screenshots: the virtual board on every link
            worker.send(Job::ProtoSim);
            worker.send(Job::LogSim);
            worker.send(Job::SwdSim);
            worker.send(Job::Poll(true));
            // APP_SUPERLOOP=1 / APP_EMBASSY=1: the virtual board plays that build
            if std::env::var_os("APP_SUPERLOOP").is_some() {
                worker.send(Job::SimKind(crate::core::FwKind::Superloop));
            }
            if std::env::var_os("APP_EMBASSY").is_some() {
                worker.send(Job::SimKind(crate::core::FwKind::Embassy));
            }
        }
        App {
            sh: Shared {
                st: State::default(),
                svd,
                txns: VecDeque::new(),
                lines: VecDeque::new(),
                samples: VecDeque::new(),
                ports: link::list_ports(),
                cfg,
                profile,
                pal,
                view: View::Overview,
                busy: false,
                acts: RefCell::new(vec![]),
            },
            vs: ViewState::default(),
            worker,
            toasts: vec![],
            shots,
            assistant: Default::default(),
            eng_open: false,
        }
    }

    fn refresh(&mut self) {
        let u = self.worker.take();
        if let Some(s) = u.state {
            if self.sh.st.telemetry_epoch != s.telemetry_epoch {
                self.sh.samples.clear();
            }
            self.sh.st = s;
        }
        self.sh.txns.extend(u.txns);
        while self.sh.txns.len() > 3000 {
            self.sh.txns.pop_front();
        }
        self.sh.lines.extend(u.lines);
        while self.sh.lines.len() > 8000 {
            self.sh.lines.pop_front();
        }
        self.sh.samples.extend(u.samples);
        while self.sh.samples.len() > 3600 {
            self.sh.samples.pop_front();
        }
        for (tone, text) in u.toasts {
            self.toast(tone, text);
        }
        if !u.runs.is_empty() {
            for r in u.runs {
                self.sh.cfg.add_run(r);
            }
            self.sh.cfg.save();
        }
        self.sh.busy = self.worker.busy() || self.sh.st.job.is_some();
    }

    fn toast(&mut self, tone: Tone, text: String) {
        let secs = if tone == Tone::Err { 8 } else { 4 };
        self.toasts.push(ToastMsg { tone, text, until: Instant::now() + Duration::from_secs(secs) });
        if self.toasts.len() > 5 {
            self.toasts.remove(0);
        }
    }

    fn project_changed(&mut self, board_changed: bool) {
        self.sh.profile = self.sh.cfg.firmware_profile();
        let cfg = Box::new(self.sh.cfg.clone());
        if board_changed {
            let svd = Arc::new(svd::parse_board(boards::cur()));
            self.sh.svd = svd.clone();
            self.worker.send(Job::Board(svd, cfg));
        } else {
            self.worker.send(Job::Project(cfg));
        }
        self.sh.view = View::Overview;
        self.vs = ViewState::default();
        self.sh.txns.clear();
        self.sh.lines.clear();
        self.sh.samples.clear();
        self.sh.st = State::default();
    }

    fn run(&mut self, ctx: &egui::Context, a: Act) {
        match a {
            Act::Job(j) => {
                if matches!(&*j, Job::BuildFlash(_) | Job::BuildDebug(_) | Job::Flash(_)
                    | Job::HilTest(_) | Job::OcdExec(_) | Job::WriteWord(..)
                    | Job::SwdOpen(_) | Job::SwdClose | Job::SwdSim | Job::SwdCtl(_)
                    | Job::ProtoOpen(_) | Job::ProtoClose | Job::ProtoSim | Job::SimStop
                    | Job::Project(_) | Job::Board(..) | Job::Profile(_) | Job::LoadElf(_))
                {
                    self.vs.firmware_pilot.invalidate();
                }
                self.worker.send(*j)
            }
            Act::Go(View::FirmwarePilot) if !self.sh.cfg.trust_enabled => {}
            Act::Go(v) if !v.requires_primgpt() || self.sh.primgpt() => self.sh.view = v,
            Act::Go(_) => {},
            Act::Toast(t, s) => self.toast(t, s),
            Act::EditorFollow(enabled) => {
                self.sh.cfg.editor_follow = enabled;
                self.worker.send(Job::Editor(self.sh.cfg.editor()));
                self.vs.settings.set_editor_follow(enabled);
                self.sh.cfg.save();
            }
            Act::SaveCfg(c) => {
                if c.board != self.sh.cfg.board || c.project_dir != self.sh.cfg.project_dir
                    || c.build_kind() != self.sh.cfg.build_kind()
                    || c.firmware_profile() != self.sh.cfg.firmware_profile()
                {
                    self.vs.firmware_pilot.invalidate();
                }
                if c.poll_ms != self.sh.cfg.poll_ms {
                    self.worker.send(Job::PollMs(c.poll_ms));
                }
                if c.editor() != self.sh.cfg.editor() {
                    self.worker.send(Job::Editor(c.editor()));
                }
                self.sh.cfg = *c;
                self.sh.cfg.touch_project();
                self.sh.cfg.save();
            }
            Act::Project(dir) => {
                if self.worker.busy() || self.sh.st.job.is_some() {
                    return;
                }
                match self.sh.cfg.use_project(&dir) {
                    Err(e) => self.toast(Tone::Err, e),
                    Ok(board_changed) => {
                        self.sh.cfg.save();
                        self.project_changed(board_changed);
                    }
                }
            }
            Act::FirmwareProfile(profile) => {
                if self.worker.busy() || self.sh.st.job.is_some() {
                    return;
                }
                self.sh.cfg.projects.entry(self.sh.cfg.project_dir.clone()).or_default().profile = Some(profile);
                self.sh.cfg.save();
                self.vs.firmware_pilot.invalidate();
                self.sh.profile = profile;
                self.sh.txns.clear();
                self.sh.lines.clear();
                self.sh.samples.clear();
                self.vs.settings = Default::default();
                self.vs.boot = Default::default();
                self.vs.primgpt = Default::default();
                self.worker.send(Job::Profile(profile));
            }
            Act::ProjectElf(path) => {
                if self.worker.busy() || self.sh.st.job.is_some() {
                    return;
                }
                self.sh.cfg.projects.entry(self.sh.cfg.project_dir.clone()).or_default().elf = path;
                self.sh.cfg.save();
                self.vs.settings = Default::default();
                self.vs.debug = Default::default();
                self.vs.firmware_pilot.invalidate();
                self.worker.send(Job::LoadElf(self.sh.cfg.elf_override()));
            }
            Act::Board(id) => {
                if id == self.sh.cfg.board || self.worker.busy() || self.sh.st.job.is_some() {
                    return;
                }
                self.sh.cfg.touch_project();
                self.sh.cfg.switch_board(id);
                self.sh.cfg.touch_project();
                self.sh.cfg.save();
                self.project_changed(true);
            }
            Act::RefreshPorts => self.sh.ports = link::list_ports(),
            Act::Theme(dark) => {
                self.sh.cfg.dark = dark;
                self.sh.cfg.save();
                self.sh.pal = Pal::get(dark);
                theme::apply(ctx, &self.sh.pal);
            }
            Act::OpenPeriph(name) => {
                self.vs.regs.select(&name);
                self.sh.view = View::Regs;
            }
            Act::ClearTxns => self.sh.txns.clear(),
            Act::ClearLog => self.sh.lines.clear(),
            Act::Assistant => self.assistant.open_with(&self.sh, self.vs.debug.code_snippet()),
        }
    }

    fn top_bar(&self, ctx: &egui::Context) {
        let sh = &self.sh;
        let p = sh.pal;
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::new().fill(p.bg2).inner_margin(egui::Margin::symmetric(14, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Pill Studio").size(17.0).strong().color(p.fg));
                    let b = boards::cur();
                    egui::ComboBox::from_id_salt("board")
                        .selected_text(format!("{} · {}", b.board, b.chip))
                        .show_ui(ui, |ui| {
                            for id in BoardId::ALL {
                                let q = id.profile();
                                if ui.selectable_label(id == b.id, format!("{} · {} · {}", q.board, q.chip, q.core)).clicked() {
                                    sh.act(Act::Board(id));
                                }
                            }
                        })
                        .response
                        .on_hover_text("Плата: выводы, SVD, тактирование, цель OpenOCD, ELF и порты — свои для каждой");
                    // the chip on the SWD link is not the selected board
                    if let Some(other) = sh.st.idcode.and_then(boards::by_idcode).filter(|o| *o != b.id) {
                        let t = format!("⚠ по SWD {} — переключить", other.profile().board);
                        if ui.button(RichText::new(t).color(p.warn)).clicked() {
                            sh.act(Act::Board(other));
                        }
                    }
                    ui.add_space(12.0);
                    if sh.primgpt() {
                        let uart = sh.st.proto.as_deref();
                        if chip(ui, &p, "UART1", uart.unwrap_or("нет"), uart.is_some()).clicked() {
                            sh.act(Act::Go(if uart.is_some() { View::Proto } else { View::PrimGpt }));
                        }
                        let log = sh.st.log.as_deref();
                        let log_name = boards::cur().log_uart.replace("USART", "UART");
                        if chip(ui, &p, &log_name, log.unwrap_or("нет"), log.is_some()).clicked() {
                            sh.act(Act::Go(if log.is_some() { View::Log } else { View::PrimGpt }));
                        }
                    }
                    let swd = sh.st.swd.as_ref().map(|s| format!("{} · {}", s, sh.st.swd_state));
                    if chip(ui, &p, "SWD", swd.as_deref().unwrap_or("нет"), swd.is_some()).clicked() {
                        sh.act(Act::Go(View::Debug));
                    }
                    if sh.primgpt() && sh.st.sim_running()
                        && ui.button(RichText::new("Остановить симуляцию").color(p.err)).clicked()
                    {
                        sh.job(Job::SimStop);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let dark = sh.cfg.dark;
                        if ui.button(if dark { "☀ Светлая" } else { "☾ Тёмная" }).clicked() {
                            sh.act(Act::Theme(!dark));
                        }
                        if ui
                            .button(RichText::new("✦ ИИ-помощник").color(p.accent))
                            .on_hover_text("Снимок связи, сборки, g_diag, STATUS/TASKS/STATS, лога и выбранных строк кода — для Cursor, Codex, Ollama или OpenAI. Замеры до и после правки.")
                            .clicked()
                        {
                            sh.act(Act::Assistant);
                        }
                        if sh.busy {
                            ui.spinner();
                            if let Some(j) = &sh.st.job {
                                ui.label(RichText::new(j).color(p.warn));
                            }
                        }
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        // a screen of the folded section was opened from elsewhere: show where it is
        if NAV_ENG.iter().any(|(v, ..)| *v == self.sh.view) {
            self.eng_open = true;
        }
        let eng_open = &mut self.eng_open;
        let sh = &self.sh;
        let p = sh.pal;
        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(212.0)
            .frame(egui::Frame::new().fill(p.bg2).inner_margin(egui::Margin::symmetric(8, 10)))
            .show(ctx, |ui| {
                let b = boards::cur();
                let item = |ui: &mut egui::Ui, (v, icon, title, hint): &(View, &str, &str, &str)| {
                    if v.requires_primgpt() && !sh.primgpt() {
                        return;
                    }
                    let sel = sh.view == *v;
                    let title = match v {
                        View::Board => format!("{} {}", title, b.board),
                        View::Log => format!("{} {}", title, b.log_uart.replace("USART", "UART")),
                        View::Proto => format!("{} UART1", title),
                        View::Rtos => match sh.st.fw_kind() {
                            Some(k) if sh.primgpt() => format!("{} · {}", title, k.short()),
                            _ => title.to_string(),
                        },
                        _ => title.to_string(),
                    };
                    let text = RichText::new(format!("{}  {}", icon, title)).size(14.0).color(if sel { p.accent } else { p.fg });
                    let r = ui
                        .add_sized([196.0, 30.0], egui::Button::selectable(sel, text))
                        .on_hover_text(*hint);
                    if r.clicked() {
                        sh.act(Act::Go(*v));
                    }
                };
                for e in NAV {
                    if e.0 == View::FirmwarePilot && !sh.cfg.trust_enabled {
                        continue;
                    }
                    item(ui, e);
                }
                ui.add_space(8.0);
                let head = RichText::new(format!("{}  Инженерам", if *eng_open { "▾" } else { "▸" })).size(13.0).color(p.fg2);
                if ui
                    .add_sized([196.0, 24.0], egui::Button::new(head).frame(false))
                    .on_hover_text("Плата, контроллер, память, старт, регистры, протокол, справочник и настройки")
                    .clicked()
                {
                    *eng_open = !*eng_open;
                }
                if *eng_open {
                    for e in NAV_ENG {
                        item(ui, e);
                    }
                }
                if sh.st.proto.is_none() && sh.st.swd.is_none() && sh.view == View::Overview {
                    ui.add_space(10.0);
                    egui::Frame::new().fill(p.panel).corner_radius(8).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                        ui.label(RichText::new("С чего начать").strong().color(p.fg));
                        for line in [
                            "1. Выберите проект и вариант прошивки на «Обзоре».",
                            "2. Подключите ST-Link и USB-UART или виртуальную плату на «primGPT».",
                            "3. «Исполнение» и «Осциллограф» покажут, как работает прошивка.",
                            "4. ✦ ИИ-помощник соберёт всё в один запрос.",
                        ] {
                            ui.label(RichText::new(line).small().color(p.fg2));
                        }
                    });
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.hyperlink_to(RichText::new(b.repo).small(), format!("https://{}", b.repo));
                    ui.label(RichText::new("Developer Kurein MN").small().color(p.muted));
                    ui.label(RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).small().color(p.muted));
                    if let Some(s) = sh.st.status.filter(|_| sh.primgpt()) {
                        ui.label(
                            RichText::new(format!("аптайм {}", crate::fmt::uptime(s.uptime_ms)))
                                .small()
                                .color(p.muted),
                        );
                    }
                });
            });
    }

    fn show_toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        let p = self.sh.pal;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                for t in &self.toasts {
                    let c = match t.tone {
                        Tone::Ok => p.ok,
                        Tone::Info => p.accent,
                        Tone::Warn => p.warn,
                        Tone::Err => p.err,
                    };
                    egui::Frame::new()
                        .fill(p.panel)
                        .stroke(egui::Stroke::new(1.0, c))
                        .corner_radius(8)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&t.text).color(p.fg));
                        });
                    ui.add_space(6.0);
                }
            });
        ctx.request_repaint_after(Duration::from_millis(250));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some((view, dark)) = self.shots.as_ref().and_then(|s| s.current()) {
            self.sh.view = view;
            if self.sh.pal.dark != dark {
                self.sh.pal = Pal::get(dark);
                theme::apply(ctx, &self.sh.pal);
            }
        }
        self.refresh();
        self.top_bar(ctx);
        self.sidebar(ctx);
        let p = self.sh.pal;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(18, 14)))
            .show(ctx, |ui| {
                let sh = &self.sh;
                let vs = &mut self.vs;
                match sh.view {
                    View::Overview => views::overview::show(ui, sh, &mut vs.overview),
                    View::Tune => views::tune::show(ui, sh, &mut vs.tune),
                    View::FirmwarePilot if !sh.cfg.trust_enabled => views::overview::show(ui, sh, &mut vs.overview),
                    View::FirmwarePilot => {
                        let target = crate::firmware_pilot::Target {
                            board: (sh.cfg.board == boards::cur().id
                                && crate::core::config::board_of(std::path::Path::new(&sh.cfg.project_dir)) == Some(sh.cfg.board))
                                .then_some(sh.cfg.board),
                            primgpt: sh.primgpt(),
                            superloop: sh.cfg.build_cmd.split_whitespace().filter(|v| v.starts_with("VARIANT="))
                                .eq(["VARIANT=superloop"]),
                        };
                        let version = match sh.st.proto.as_deref() {
                            Some("виртуальная плата") => Some("нет (UART симулируется)"),
                            Some(_) => sh.st.fw.as_deref().filter(|v| !v.trim().is_empty()),
                            None => None,
                        };
                        let send = |j| sh.job(j);
                        let link = views::firmware_pilot::Link {
                            swd_real: views::fresh::real_swd(sh),
                            check: sh.st.signed_check.as_ref(),
                            send: &send,
                        };
                        views::firmware_pilot::show(ui, &mut vs.firmware_pilot, views::firmware_pilot::Ctx {
                            pal: p,
                            target,
                            device_version: version,
                            busy: sh.busy,
                            link: Some(link),
                        });
                    }
                    View::PrimGpt => views::primgpt::show(ui, sh, &mut vs.primgpt),
                    View::Board => views::board::show(ui, sh, &mut vs.board),
                    View::Mcu => views::mcu::show(ui, sh, &mut vs.mcu),
                    View::Memory => views::memory::show(ui, sh, &mut vs.memory),
                    View::Boot => views::boot::show(ui, sh, &mut vs.boot),
                    View::Regs => views::regs::show(ui, sh, &mut vs.regs),
                    View::Proto => views::proto_view::show(ui, sh, &mut vs.proto),
                    View::Rtos => views::rtos::show(ui, sh, &mut vs.rtos),
                    View::Scope => views::scope::show(ui, sh, &mut vs.scope),
                    View::Log => views::log::show(ui, sh, &mut vs.log),
                    View::Debug => views::debug::show(ui, sh, &mut vs.debug),
                    View::Learn => views::learn::show(ui, sh, &mut vs.learn),
                    View::Settings => views::settings::show(ui, sh, &mut vs.settings),
                }
            });
        {
            let debug = &self.vs.debug;
            self.assistant.window(ctx, &self.sh, || debug.code_snippet());
        }
        self.show_toasts(ctx);
        let acts: Vec<Act> = self.sh.acts.borrow_mut().drain(..).collect();
        for a in acts {
            self.run(ctx, a);
        }
        // live views refresh without input
        if self.sh.st.polling || self.sh.st.log.is_some() || self.sh.st.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if let Some(s) = &mut self.shots {
            s.tick(ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.shots.is_none() {
            self.sh.cfg.save();
        }
        self.worker.shutdown();
    }
}
