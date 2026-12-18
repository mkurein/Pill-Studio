//! I/O thread. The UI never touches a port, OpenOCD or a process: it sends
//! `Job`s, the worker runs them and publishes `State` + streamed events into an
//! inbox that the UI drains once per frame (pattern from DigiPot Studio).

use crate::core::config::{self, Config, FirmwareProfile, Run};
use crate::core::debug::{self, AsmLine, StepKind};
use crate::core::elf::{self, Elf};
use crate::core::faults::{self, Step};
use crate::core::link::{LogPort, ProtoPort};
use crate::core::boards;
use crate::core::openocd::{OcdConfig, OpenOcd};
use crate::core::proto::{self, *};
use crate::core::sim::SimBoard;
use crate::core::svd::Peripheral;
use crate::core::{Diag, DIAG_WORDS, DIAG_WORDS_MAX};
use eframe::egui;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Ok,
    Info,
    Warn,
    Err,
}

pub enum Job {
    ProtoOpen(String),
    ProtoSim,
    ProtoClose,
    LogOpen(String),
    LogSim,
    LogClose,
    /// Request body (CRC is appended unless `raw`).
    Send { body: Vec<u8>, raw: bool },
    Poll(bool),
    PollMs(u64),
    Stress(u32),
    /// Bytes with pauses, line format changes and BREAK (fault injection).
    Plan { label: String, steps: Vec<Step> },
    /// Run these cases of `faults::cases()`, each followed by STATUS.
    Robust(Vec<usize>),
    RobustStop,
    /// Reset the board halted and run it from one of these addresses to the
    /// next with breakpoints, recording the order and the cycle counter.
    BootTrace(Vec<u32>),
    /// Compare the board's Flash with the loaded ELF.
    VerifyFlash,
    /// Sample PC13 (GPIOC ODR bit 13) over SWD for this many ms and measure the blink.
    MeasureBlink(u64),
    /// Write the bytes of a verified signed package (no ELF, no path), then read
    /// the Flash back and compare it with those bytes.
    FlashSigned(SignedImage),
    /// Read the Flash back and compare it with a verified signed package.
    VerifySigned(SignedImage),
    SwdOpen(OcdConfig),
    SwdSim,
    SwdClose,
    /// halt / resume / "reset run" / step …
    SwdCtl(&'static str),
    /// Into a call, over a call, or out to the caller. Only while halted.
    SwdStep(StepKind),
    SwdRegs,
    /// Hardware breakpoint at a Thumb address (bit 0 already cleared).
    SwdBpSet(u32),
    SwdBpClr(u32),
    /// Editor for "open the stop line" (`None` = off).
    Editor(Option<crate::core::editor::Editor>),
    ReadDiag,
    ReadWords(Vec<u32>),
    WriteWord(u32, u32),
    OcdExec(String),
    LoadElf(Option<PathBuf>),
    Profile(FirmwareProfile),
    /// Change project and close the previous debug session.
    Project(Box<Config>),
    /// Build, and flash right after a successful build.
    BuildFlash(Config),
    BuildDebug(Config),
    /// Open file:line in the editor.
    Edit(crate::core::editor::Editor, String, u32),
    Build(Config),
    Flash(Config),
    HilTest(Config),
    SimNor(bool),
    /// The virtual board answers like this build (FreeRTOS, superloop, Embassy).
    SimKind(crate::core::FwKind),
    /// Drop every virtual-board link. Real UART and OpenOCD stay open.
    SimStop,
    /// Another board was selected (`boards::cur()` is already switched): close
    /// every link, take its SVD and project, reload the ELF.
    Board(Arc<Vec<Peripheral>>, Box<Config>),
}

/// PC13 sampled over SWD for a few seconds while the core runs.
#[derive(Clone, Debug, Default)]
pub struct Blink {
    /// Bumped by every measurement, so a view can wait for a fresh one.
    pub seq: u64,
    /// Median time between two toggles, ms.
    pub toggle_ms: Option<f64>,
    pub toggles: usize,
    pub samples: usize,
    pub secs: f64,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Txn {
    pub id: u64,
    pub t: f64,
    pub tx: Vec<u8>,
    pub rx: Vec<u8>,
    pub label: String,
    pub verdict: String,
    pub ok: bool,
    pub ms: f64,
    pub poll: bool,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub t: f64,
    pub text: String,
    pub kind: LogKind,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub t: f64,
    pub st: Status,
}

#[derive(Clone, Default)]
pub struct State {
    pub proto: Option<String>,
    pub log: Option<String>,
    pub fw: Option<String>,
    pub status: Option<Status>,
    pub status_t: f64,
    pub telemetry_epoch: u64,
    pub polling: bool,
    pub poll_ms: u64,
    pub swd: Option<String>,
    pub swd_state: String,
    pub swd_voltage: Option<String>,
    pub idcode: Option<u32>,
    pub regs: Vec<(String, u32)>,
    /// Instructions around PC, filled only while the core is halted.
    pub disasm: Vec<AsmLine>,
    /// PC and callers (exception frame or LR).
    pub frames: Vec<u32>,
    pub breaks: Vec<u32>,
    pub diag: Option<Diag>,
    pub mem: HashMap<u32, u32>,
    pub mem_t: f64,
    pub elf: Option<Arc<Elf>>,
    pub elf_error: Option<String>,
    pub job: Option<String>,
    pub job_out: Vec<String>,
    pub job_ok: Option<bool>,
    /// Git state of the project: "main a1b2c3d +изм.", empty outside git.
    pub git: String,
    /// Newest change of the project sources (Core/, Makefile, *.ld), unix s.
    pub source_stamp: Option<std::time::SystemTime>,
    pub source_newer: bool,
    pub src_mtime: Option<u64>,
    /// When the loaded ELF was written, unix s.
    pub elf_mtime: Option<u64>,
    pub ocd_console: Vec<String>,
    pub sim_nor: bool,
    /// The build the virtual board plays.
    pub sim_kind: crate::core::FwKind,
    /// Results of the reliability test, in the order run.
    pub robust: Vec<RobustRow>,
    /// Cases still queued (progress while the test runs).
    pub robust_left: usize,
    /// Counter changes over the whole run.
    pub robust_total: Option<String>,
    /// Steps reached by the last live boot trace.
    pub boot_trace: Vec<crate::core::boot::Hit>,
    /// How that trace ended ("" = not run yet).
    pub boot_note: String,
    /// Flash of the connected board compared with the loaded ELF.
    pub flash_check: Option<FlashCheck>,
    /// Flash of the connected board compared with a verified signed package.
    pub signed_check: Option<SignedCheck>,
    /// PC13 blink measured over SWD («Правка кода»).
    pub blink: Option<Blink>,
    /// Last TASKS reply and the one before it (CPU share = their difference).
    pub tasks: Option<Tasks>,
    pub tasks_prev: Option<Tasks>,
    /// The firmware answered UNKNOWN_CMD to TASKS: it is older than the command.
    pub tasks_missing: bool,
    /// Last STATS reply with its time, and the one before (rates = difference).
    pub stats: Option<(f64, Stats)>,
    pub stats_prev: Option<(f64, Stats)>,
    pub stats_missing: bool,
}

/// The immutable bytes of a package that passed `fwtrust::verify_package`.
#[derive(Clone)]
pub struct SignedImage {
    pub board: boards::BoardId,
    pub base: u32,
    pub image: Arc<[u8]>,
    /// Which verified package (key, signature, manifest).
    pub evidence: [u8; 32],
    pub version: String,
}

/// Flash of the board compared with a verified signed package.
#[derive(Clone, Debug, PartialEq)]
pub struct SignedCheck {
    pub evidence: [u8; 32],
    pub on_board: crate::fwtrust::OnBoard,
    /// The check followed «Прошить проверенный пакет».
    pub wrote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlashCheck {
    pub same: bool,
    /// First address that differs.
    pub at: Option<u32>,
    pub bytes: u32,
    /// Build time of the ELF that was compared.
    pub elf_mtime: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct RobustRow {
    pub case: usize,
    pub got: String,
    /// What changed in STATUS: "crc +1, uart +2".
    pub delta: String,
    pub alive: bool,
    pub ok: bool,
}

/// Counter changes between two STATUS replies, only the ones that moved.
/// `b` must be the STATUS read right after the case.
pub fn status_delta(a: &Status, b: &Status) -> String {
    let d = |x: u32, y: u32| y.wrapping_sub(x) as i64;
    let mut v = vec![];
    for (name, x, y) in [
        // `b` itself is a STATUS reply, so its own frame is not counted
        ("кадров", a.rx_frames.wrapping_add(1), b.rx_frames),
        ("crc", a.rx_crc_err, b.rx_crc_err),
        ("uart", a.uart_err, b.uart_err),
        ("очередь", a.queue_full, b.queue_full),
    ] {
        let n = d(x, y);
        if n != 0 {
            v.push(format!("{name} +{n}"));
        }
    }
    if b.boot_count != a.boot_count {
        v.push("ПЕРЕЗАГРУЗКА".into());
    }
    if v.is_empty() {
        "—".into()
    } else {
        v.join(", ")
    }
}

impl State {
    /// True when UART1, UART3 or SWD is the virtual board.
    pub fn sim_running(&self) -> bool {
        self.proto.as_deref() == Some("виртуальная плата")
            || self.log.as_deref() == Some("виртуальная плата")
            || self.swd.as_deref() == Some("виртуальная плата")
    }

    fn clear_uart_telemetry(&mut self) {
        self.fw = None;
        self.status = None;
        self.status_t = 0.0;
        self.tasks = None;
        self.tasks_prev = None;
        self.tasks_missing = false;
        self.stats = None;
        self.stats_prev = None;
        self.stats_missing = false;
        self.telemetry_epoch = self.telemetry_epoch.wrapping_add(1);
    }

    /// For the current firmware view, UART1 takes precedence. Without it,
    /// SWD supplies the source, even when the log channel has a different source.
    pub fn firmware_is_simulated(&self) -> bool {
        self.proto.as_ref().or(self.swd.as_ref()).is_some_and(|x| x == "виртуальная плата")
    }

    pub fn fw_kind(&self) -> Option<crate::core::FwKind> {
        use crate::core::FwKind;
        if self.proto.is_some() {
            if let Some(v) = self.fw.as_deref().filter(|v| !v.trim().is_empty()) {
                return Some(FwKind::from_ping(v));
            }
            if let Some(t) = self.tasks.as_ref().filter(|t| !t.tasks.is_empty()) {
                return Some(FwKind::from_task_names(t.tasks.iter().map(|x| x.name.as_str())));
            }
        }
        // A real UART cannot borrow firmware identity from simulated SWD or vice versa.
        self.swd.as_deref()
            .filter(|x| (*x == "виртуальная плата") == self.firmware_is_simulated())?;
        self.diag.as_ref().filter(|d| d.valid()).map(|d| d.fw_kind)
    }
}

#[derive(Default)]
struct Inbox {
    state: Option<State>,
    txns: Vec<Txn>,
    lines: Vec<LogLine>,
    samples: Vec<Sample>,
    toasts: Vec<(Tone, String)>,
    runs: Vec<Run>,
}

pub struct Update {
    pub state: Option<State>,
    pub txns: Vec<Txn>,
    pub lines: Vec<LogLine>,
    pub samples: Vec<Sample>,
    pub toasts: Vec<(Tone, String)>,
    /// Finished build / flash / autotest runs, for the saved history.
    pub runs: Vec<Run>,
}

pub struct Worker {
    tx: Sender<Job>,
    inbox: Arc<Mutex<Inbox>>,
    pending: Arc<AtomicUsize>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Proto {
    Serial(ProtoPort),
    Sim,
}
enum Swd {
    Real(Box<OpenOcd>),
    Sim,
}
enum LogSrc {
    Serial(LogPort, Arc<Mutex<Vec<String>>>),
    Sim,
}

struct BgJob {
    name: String,
    out: Arc<Mutex<Vec<String>>>,
    done: Arc<Mutex<Option<bool>>>,
    reload_elf: bool,
    started: Instant,
    git: String,
    /// "Собрать и прошить": flash with this config after a good build.
    then_flash: Option<Deployment>,
    /// "Автотест hil.py": the connections it borrowed, reopened when it ends.
    restore: Option<Restore>,
}

/// Real connections the autotest closed so that hil.py could use them.
#[derive(Default)]
struct Restore {
    proto: Option<String>,
    log: Option<String>,
    swd: Option<OcdConfig>,
}

/// Python for hil.py: the project's .venv, else the first python3 that can
/// import pyserial (Homebrew and python.org installs differ on a Mac).
fn hil_python(cfg: &Config) -> Option<String> {
    let venv = cfg.python();
    let mut tries = vec![venv.to_string_lossy().into_owned()];
    if cfg!(target_os = "macos") {
        tries.extend(["/opt/homebrew/bin/python3", "/usr/local/bin/python3", "/usr/bin/python3"].map(String::from));
    }
    tries.push(if cfg!(windows) { "python".into() } else { "python3".into() });
    tries.into_iter().find(|py| {
        let mut c = Command::new(py);
        c.args(["-c", "import serial"]).stdout(Stdio::null()).stderr(Stdio::null()).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        c.status().is_ok_and(|s| s.success())
    })
}

/// A serial port name that the OS does not list now (an unplugged adapter or a
/// port saved on another machine) is not passed to hil.py.
fn port_listed(name: &str) -> bool {
    !name.is_empty() && crate::core::link::list_ports().iter().any(|p| p.name == name)
}

struct Deployment {
    cfg: Box<Config>,
    debug: bool,
    source: Option<std::time::SystemTime>,
}

struct Eng {
    t0: Instant,
    st: State,
    svd: Arc<Vec<Peripheral>>,
    sim: SimBoard,
    proto: Option<Proto>,
    log: Option<LogSrc>,
    swd: Option<Swd>,
    last_poll: Instant,
    next_id: u64,
    bg: Option<BgJob>,
    project: PathBuf,
    profile: FirmwareProfile,
    elf_override: Option<PathBuf>,
    elf_stamp: Option<std::time::SystemTime>,
    toolchain: String,
    out: Inbox,
    /// Cursor / VS Code CLI; on every stop it gets `-g file:line`.
    editor: Option<crate::core::editor::Editor>,
    /// Last line sent to the editor, so a repeated stop does not steal focus again.
    last_jump: Option<(String, u32)>,
    /// PC of the last stop the studio has shown. A new PC while halted = someone
    /// else (Cursor over GDB) stepped the core.
    last_halt_pc: Option<u32>,
    last_state_poll: Instant,
    /// Reliability cases still to run and STATUS before the next one.
    robust_q: VecDeque<usize>,
    robust_prev: Option<Status>,
    robust_first: Option<Status>,
    last_watch: Instant,
    /// State changed without new txns/lines/toasts: the UI still has to repaint.
    repaint: bool,
}

impl Worker {
    pub fn spawn(ctx: egui::Context, svd: Arc<Vec<Peripheral>>, cfg: &Config) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let pending = Arc::new(AtomicUsize::new(0));
        let (inbox2, pending2) = (inbox.clone(), pending.clone());
        let project = PathBuf::from(&cfg.project_dir);
        let profile = cfg.firmware_profile();
        let elf_override = cfg.elf_override();
        let toolchain = cfg.toolchain_dir.clone();
        let poll_ms = cfg.poll_ms.max(200);
        let editor = cfg.editor();
        std::thread::Builder::new()
            .name("io-worker".into())
            .spawn(move || {
                let mut e = Eng {
                    t0: Instant::now(),
                    st: State { poll_ms, sim_nor: true, ..Default::default() },
                    svd,
                    sim: SimBoard::new(),
                    proto: None,
                    log: None,
                    swd: None,
                    last_poll: Instant::now(),
                    next_id: 1,
                    bg: None,
                    project,
                    profile,
                    elf_override,
                    elf_stamp: None,
                    toolchain,
                    out: Inbox::default(),
                    editor,
                    last_jump: None,
                    last_halt_pc: None,
                    last_state_poll: Instant::now(),
                    robust_q: VecDeque::new(),
                    robust_prev: None,
                    robust_first: None,
                    last_watch: Instant::now() - Duration::from_secs(10),
                    repaint: false,
                };
                e.watch_project();
                loop {
                    let first = match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(j) => Some(j),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    let mut jobs: Vec<Job> = first.into_iter().collect();
                    jobs.extend(rx.try_iter());
                    let taken = jobs.len();
                    for j in jobs {
                        e.run(j);
                    }
                    e.tick();
                    let changed = e.publish(&inbox2);
                    pending2.fetch_sub(taken, Ordering::SeqCst);
                    if changed || taken > 0 {
                        ctx.request_repaint();
                    }
                }
            })
            .expect("failed to start the I/O thread");
        Worker { tx, inbox, pending }
    }

    pub fn send(&self, job: Job) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(job).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// On quit: stop OpenOCD so it does not outlive the studio and keep the
    /// ST-Link busy. Waits a little for the I/O thread, never forever.
    pub fn shutdown(&self) {
        self.send(Job::SwdClose);
        let t = Instant::now();
        while self.busy() && t.elapsed() < Duration::from_millis(1500) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn busy(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    pub fn take(&self) -> Update {
        let mut ib = lock(&self.inbox);
        Update {
            state: ib.state.take(),
            txns: std::mem::take(&mut ib.txns),
            lines: std::mem::take(&mut ib.lines),
            samples: std::mem::take(&mut ib.samples),
            toasts: std::mem::take(&mut ib.toasts),
            runs: std::mem::take(&mut ib.runs),
        }
    }
}

impl Eng {
    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }
    fn toast(&mut self, t: Tone, s: impl Into<String>) {
        self.out.toasts.push((t, s.into()));
    }

    fn publish(&mut self, inbox: &Mutex<Inbox>) -> bool {
        let changed = !self.out.txns.is_empty()
            || !self.out.lines.is_empty()
            || !self.out.toasts.is_empty()
            || !self.out.samples.is_empty();
        let mut ib = lock(inbox);
        // The UI might not have collected the last publication yet. Don't
        // deliver samples from the old UART session with a new State.
        let new_epoch = ib.state.as_ref().is_some_and(|old| old.telemetry_epoch != self.st.telemetry_epoch);
        if new_epoch {
            ib.samples.clear();
        }
        ib.state = Some(self.st.clone());
        ib.txns.append(&mut self.out.txns);
        ib.lines.append(&mut self.out.lines);
        ib.samples.append(&mut self.out.samples);
        ib.toasts.append(&mut self.out.toasts);
        ib.runs.append(&mut self.out.runs);
        changed || new_epoch || self.bg.is_some() || std::mem::take(&mut self.repaint)
    }

    fn push_line(&mut self, text: String) {
        let kind = classify_log(&text);
        if kind == LogKind::Fault || kind == LogKind::PrevFault {
            self.toast(Tone::Err, format!("UART3: {}", text));
        }
        let t = self.now();
        self.out.lines.push(LogLine { t, text, kind });
    }

    fn tick(&mut self) {
        // simulated log
        if matches!(self.log, Some(LogSrc::Sim)) {
            for l in self.sim.poll_log() {
                self.push_line(l);
            }
        } else {
            self.sim.poll_log();
        }
        // serial log
        let mut lines = vec![];
        let mut err = None;
        if let Some(LogSrc::Serial(port, sink)) = &self.log {
            lines = std::mem::take(&mut *lock(sink));
            err = lock(&port.error).take();
        }
        for l in lines {
            self.push_line(l);
        }
        if let Some(e) = err {
            self.toast(Tone::Err, format!("Лог UART3 остановлен: {}", e));
            self.log = None;
            self.st.log = None;
        }
        // STATUS polling
        if !self.robust_q.is_empty() {
            self.robust_step();
        } else if self.st.polling && self.proto.is_some() && !self.core_halted_by_debugger()
            && self.last_poll.elapsed() >= Duration::from_millis(self.st.poll_ms)
        {
            self.last_poll = Instant::now();
            let reply = self.transact(vec![CMD_STATUS], false, true);
            // A silent/unresponsive board can leave the OS COM handle open.
            // Hide old telemetry but keep polling so a recovering board is detected.
            if self.proto.is_some() && !reply.is_some_and(|r| r.status == ST_OK && Status::decode(&r.payload).is_some()) {
                if self.st.fw.is_some() || self.st.status.is_some() || self.st.tasks.is_some() || self.st.stats.is_some() {
                    self.clear_uart_telemetry();
                }
            }
            if self.proto.is_some() && self.st.fw.is_none() && self.st.status.is_some() {
                self.transact(vec![CMD_PING], false, true);
            }
            if !self.st.tasks_missing && self.proto.is_some() {
                let r = self.transact(vec![CMD_TASKS], false, true);
                self.st.tasks_missing = r.is_some_and(|r| r.status == ST_UNKNOWN_CMD);
            }
            if !self.st.stats_missing && self.proto.is_some() {
                let r = self.transact(vec![CMD_STATS], false, true);
                self.st.stats_missing = r.is_some_and(|r| r.status == ST_UNKNOWN_CMD);
            }
        }
        // SWD liveness
        let mut dead = false;
        if let Some(Swd::Real(o)) = &mut self.swd {
            if !o.alive() {
                dead = true;
            }
        }
        if dead {
            self.swd = None;
            self.st.signed_check = None;
            self.st.swd = None;
            self.st.diag = None;
            self.toast(Tone::Err, "OpenOCD завершился — SWD отключён");
        }
        self.watch_stops();
        if self.last_watch.elapsed() >= Duration::from_secs(2) {
            self.last_watch = Instant::now();
            self.watch_project();
        }
        // background process
        if let Some(bg) = &self.bg {
            self.st.job_out = lock(&bg.out).clone();
            let done = *lock(&bg.done);
            if let Some(ok) = done {
                let name = bg.name.clone();
                let reload = bg.reload_elf;
                let run = Run {
                    t: config::now_secs(),
                    dir: self.project.to_string_lossy().into_owned(),
                    board: boards::cur().id,
                    what: name.clone(),
                    ok,
                    secs: bg.started.elapsed().as_secs_f32(),
                    git: bg.git.clone(),
                };
                let (then, restore) = self.bg.take().map(|b| (b.then_flash, b.restore)).unwrap_or_default();
                self.out.runs.push(run);
                self.st.job = None;
                self.st.job_ok = Some(ok);
                self.toast(if ok { Tone::Ok } else { Tone::Err }, format!("{}: {}", name, if ok { "успешно" } else { "ошибка" }));
                let loaded = reload && ok && self.reload_elf(true);
                self.last_watch = Instant::now() - Duration::from_secs(10);
                if let Some(r) = restore {
                    self.reopen(r);
                }
                if let (true, Some(Deployment { cfg, debug, source })) = (ok, then) {
                    let latest = newest_source(&self.project);
                    if !loaded || latest != source || self.elf_stamp < latest {
                        let message = "Прошивка пропущена: исходники изменились во время сборки или нет актуального ELF. Повторите сборку.";
                        self.st.job_out.push(message.into());
                        self.st.job_ok = Some(false);
                        self.toast(Tone::Err, message);
                        return;
                    }
                    let log = std::mem::take(&mut self.st.job_out);
                    self.flash(*cfg, debug);
                    let flash = std::mem::take(&mut self.st.job_out);
                    self.st.job_out = log.into_iter().chain(std::iter::once(String::new())).chain(flash).collect();
                }
            }
        }
    }

    /// The core can also be stopped from Cursor (GDB on the same OpenOCD) or by a
    /// breakpoint. Every 300 ms: a new stop or a new PC while halted → read registers,
    /// refresh the studio and open the line in the editor.
    fn watch_stops(&mut self) {
        if !matches!(self.swd, Some(Swd::Real(_))) || self.last_state_poll.elapsed() < Duration::from_millis(300) {
            return;
        }
        self.last_state_poll = Instant::now();
        self.swd_refresh_state();
        if self.st.swd_state != "halted" {
            self.last_halt_pc = None;
            self.last_jump = None;
            return;
        }
        let Ok(pc) = self.read_pc() else { return };
        if self.last_halt_pc != Some(pc) {
            self.last_halt_pc = Some(pc);
            self.run(Job::SwdRegs);
        }
    }

    /// `cursor -g file:line` for the current PC. Quiet when following is off,
    /// there is no ELF / DWARF line, or the file is not on this machine.
    fn follow_editor(&mut self) {
        let pc = self.reg("pc") & !1;
        self.last_halt_pc = Some(pc);
        let Some(exe) = self.editor.clone() else { return };
        let Some(elf) = self.st.elf.clone() else { return };
        let Some(p) = elf::place(&elf, &self.toolchain, pc) else { return };
        let mut file = PathBuf::from(&p.file);
        if file.is_relative() {
            file = self.project.join(file);
        }
        if !file.is_file() {
            return;
        }
        let key = (file.to_string_lossy().into_owned(), p.line);
        if self.last_jump.as_ref() == Some(&key) {
            return;
        }
        if self.open_line(exe, &key.0, key.1) {
            self.last_jump = Some(key);
        } else {
            self.editor = None;
        }
    }

    fn open_line(&mut self, editor: crate::core::editor::Editor, file: &str, line: u32) -> bool {
        let (exe, args) = editor.command(file, line);
        let mut c = Command::new(config::find_tool(&exe));
        c.args(&args);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        match c.spawn() {
            Ok(mut child) => {
                // the launcher exits at once; wait so it does not stay a zombie
                std::thread::spawn(move || child.wait());
                true
            }
            Err(e) => {
                self.toast(Tone::Warn, format!("Не удалось открыть строку в редакторе ({exe}): {e}. Путь — в Настройках."));
                false
            }
        }
    }

    /// Sources newer than the ELF = edited (in Cursor) after the last build.
    /// Git is asked again only when the sources change.
    fn watch_project(&mut self) {
        if self.st.elf.is_none()
            || self.st.elf.as_ref().and_then(|e| file_stamp(&e.path)) != self.elf_stamp
        {
            self.reload_elf(false);
        }
        let src = newest_source(&self.project);
        if src != self.st.source_stamp || self.st.git.is_empty() {
            self.st.git = git_state(&self.project);
        }
        self.repaint |= src != self.st.source_stamp;
        self.st.source_stamp = src;
        self.st.source_newer = src > self.elf_stamp;
        self.st.src_mtime = src.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    }

    fn reload_elf(&mut self, notify: bool) -> bool {
        let preferred = (self.profile == FirmwareProfile::PrimGpt).then(|| boards::cur().elf);
        let target = match &self.elf_override {
            Some(path) => Ok(Some(path.clone())),
            None => elf::discover(&self.project, preferred),
        };
        if let (Ok(Some(path)), Some(current)) = (&target, &self.st.elf) {
            if &current.path == path && file_stamp(path) == self.elf_stamp {
                return true;
            }
        }
        let loaded = target.and_then(|path| {
            let Some(path) = path else { return Ok(None) };
            let stamp = file_stamp(&path);
            let elf = Elf::load(&path)?;
            Ok(Some((elf, stamp)))
        });
        match loaded {
            Ok(Some((elf, stamp))) => {
                self.invalidate_elf_state();
                self.elf_stamp = stamp;
                self.st.elf_mtime = mtime(&elf.path);
                if notify {
                    self.toast(Tone::Ok, format!("ELF загружен: {} символов", elf.syms.len()));
                }
                self.st.elf = Some(Arc::new(elf));
                self.st.elf_error = None;
                self.verify_flash();
                self.repaint = true;
            }
            Ok(None) => {
                self.invalidate_elf_state();
                self.repaint |= self.st.elf_error.take().is_some();
            }
            Err(error) => {
                self.invalidate_elf_state();
                self.repaint |= self.st.elf_error.as_ref() != Some(&error);
                if notify {
                    self.toast(Tone::Err, &error);
                }
                self.st.elf_error = Some(error);
            }
        }
        self.st.elf.is_some()
    }

    fn invalidate_elf_state(&mut self) {
        self.repaint |= self.st.elf.take().is_some();
        self.elf_stamp = None;
        self.st.elf_mtime = None;
        self.st.flash_check = None;
        self.st.boot_trace.clear();
        self.st.boot_note.clear();
        self.st.diag = None;
        self.last_halt_pc = None;
        self.last_jump = None;
    }

    fn clear_uart_telemetry(&mut self) {
        self.st.clear_uart_telemetry();
        self.out.samples.clear();
        self.repaint = true;
    }

    fn close_proto(&mut self) {
        self.proto = None;
        self.st.proto = None;
        self.st.polling = false;
        self.clear_uart_telemetry();
    }

    fn use_project(&mut self, cfg: &Config) {
        self.proto = None;
        self.log = None;
        self.swd = None;
        self.st.signed_check = None;
        self.profile = cfg.firmware_profile();
        self.project = PathBuf::from(&cfg.project_dir);
        self.elf_override = cfg.elf_override();
        self.toolchain = cfg.toolchain_dir.clone();
        self.sim = SimBoard::new();
        self.robust_q.clear();
        self.robust_prev = None;
        self.robust_first = None;
        self.out.txns.clear();
        self.out.lines.clear();
        self.out.samples.clear();
        self.st = State { poll_ms: self.st.poll_ms, sim_nor: true, telemetry_epoch: self.st.telemetry_epoch.wrapping_add(1), ..Default::default() };
        self.invalidate_elf_state();
        self.last_watch = Instant::now();
        self.watch_project();
        self.repaint = true;
    }

    /// One request/response on USART1, logged as a transaction.
    fn transact(&mut self, body: Vec<u8>, raw: bool, poll: bool) -> Option<Reply> {
        let tx = if raw { body.clone() } else { frame(&body) };
        let t = self.now();
        let t1 = Instant::now();
        let rx = match self.proto.as_mut()? {
            Proto::Sim => {
                std::thread::sleep(Duration::from_millis(3 + tx.len() as u64 / 4));
                self.sim.xfer(&tx)
            }
            Proto::Serial(p) => match p.xfer(&tx, Duration::from_millis(700)) {
                Ok(v) => v,
                Err(e) => {
                    self.toast(Tone::Err, format!("UART1: {}", e));
                    self.close_proto();
                    return None;
                }
            },
        };
        let ms = t1.elapsed().as_secs_f64() * 1000.0;
        let label = if raw { format!("сырые байты ({} B)", tx.len()) } else { describe_request(&body) };
        let decoded = decode_reply(&rx);
        let (ok, verdict, reply) = match &decoded {
            Decoded::Ok(r) => {
                (r.status == ST_OK, format!("{} — {}", status_name(r.status), status_ru(r.status)), Some(r.clone()))
            }
            Decoded::Silent => (false, "нет ответа (проверьте TX/RX, скорость 38400, питание)".into(), None),
            Decoded::Garbage(e) => (false, e.clone(), None),
        };
        if let Some(r) = &reply {
            self.apply_reply(&body, r, raw);
        }
        if !poll && !ok {
            self.toast(Tone::Err, format!("{label}: {verdict}"));
        } else if !poll && body.first().copied() == Some(CMD_STATUS) {
            if let Some(r) = &reply {
                if Status::decode(&r.payload).is_none() {
                    self.toast(Tone::Err, format!("STATUS: в ответе {} байт, нужно 56", r.payload.len()));
                }
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.out.txns.push(Txn { id, t, tx, rx, label, verdict, ok, ms, poll });
        reply
    }

    /// A fault-injection plan on USART1; every reply that came back goes into
    /// one journal row.
    fn transact_plan(&mut self, label: String, steps: &[Step], toast: bool) -> Option<Vec<u8>> {
        let tx = faults::tx_bytes(steps);
        let t = self.now();
        let t1 = Instant::now();
        let rx = match self.proto.as_mut()? {
            Proto::Sim => {
                std::thread::sleep(Duration::from_millis(3 + tx.len() as u64 / 4 + faults::wait_ms(steps)));
                self.sim.xfer_plan(steps)
            }
            Proto::Serial(p) => match p.xfer_plan(steps, Duration::from_millis(700 + faults::wait_ms(steps))) {
                Ok(v) => v,
                Err(e) => {
                    self.toast(Tone::Err, format!("UART1: {}", e));
                    return None;
                }
            },
        };
        let ms = t1.elapsed().as_secs_f64() * 1000.0;
        let (replies, junk) = faults::split_replies(&rx);
        let ok = !replies.is_empty() && junk == 0 && replies.iter().all(|r| r.status == ST_OK);
        let verdict = faults::summary(&rx);
        if toast && !ok {
            self.toast(Tone::Warn, format!("{label}: {verdict}"));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.out.txns.push(Txn { id, t, tx, rx: rx.clone(), label, verdict, ok, ms, poll: false });
        Some(rx)
    }

    /// STATUS without a journal row; None when the board does not answer.
    fn status_now(&mut self) -> Option<Status> {
        let r = self.transact(vec![CMD_STATUS], false, true)?;
        if r.status != ST_OK {
            return None;
        }
        Status::decode(&r.payload)
    }

    /// One reliability case: send it, then STATUS proves the board is alive
    /// and shows which counters moved.
    fn robust_step(&mut self) {
        let Some(i) = self.robust_q.pop_front() else { return };
        self.st.robust_left = self.robust_q.len();
        if self.proto.is_none() {
            self.robust_q.clear();
            self.st.robust_left = 0;
            return;
        }
        if self.robust_prev.is_none() {
            self.robust_prev = self.status_now();
            self.robust_first = self.robust_prev;
        }
        let cases = faults::cases();
        let Some(c) = cases.get(i) else { return };
        let rx = self.transact_plan(format!("тест: {}", c.title), &c.steps, false).unwrap_or_default();
        let expected = c.expect.met(&rx);
        // let the board finish the frame (20 ms gap) and any reply
        std::thread::sleep(Duration::from_millis(40));
        let after = self.status_now().or_else(|| {
            std::thread::sleep(Duration::from_millis(300));
            self.status_now()
        });
        let rebooted = matches!((&self.robust_prev, &after), (Some(a), Some(b)) if a.boot_count != b.boot_count);
        let delta = match (&self.robust_prev, &after) {
            (Some(a), Some(b)) => status_delta(a, b),
            _ => "—".into(),
        };
        let alive = after.is_some() && !rebooted;
        let row = RobustRow {
            case: i,
            got: faults::summary(&rx),
            delta,
            alive,
            ok: expected && alive,
        };
        self.st.robust.retain(|r| r.case != i);
        self.st.robust.push(row);
        if after.is_some() {
            self.robust_prev = after;
        }
        if self.robust_q.is_empty() {
            let rows = &self.st.robust;
            let bad = rows.iter().filter(|r| !r.ok).count();
            let dead = rows.iter().filter(|r| !r.alive).count();
            self.st.robust_total = match (&self.robust_first, &self.robust_prev) {
                (Some(a), Some(b)) => Some(status_delta(a, b)),
                _ => None,
            };
            self.robust_prev = None;
            self.robust_first = None;
            let msg = if dead > 0 {
                format!("Тест надёжности: плата перестала отвечать или перезагрузилась в {dead} случаях")
            } else if bad > 0 {
                format!("Тест надёжности: {} из {} случаев ответили не так, как ожидалось; плата жива", bad, rows.len())
            } else {
                format!("Тест надёжности: все {} случаев пройдены, плата жива", rows.len())
            };
            self.toast(if dead > 0 { Tone::Err } else if bad > 0 { Tone::Warn } else { Tone::Ok }, msg);
        }
    }

    /// Read the board's Flash (the core keeps running) and compare it with
    /// the code and constants of the loaded ELF.
    fn verify_flash(&mut self) {
        self.st.flash_check = None;
        let Some(elf) = self.st.elf.clone() else { return };
        if elf.flash_image.is_empty() {
            return;
        }
        let Some(Swd::Real(o)) = self.swd.as_mut() else { return };
        let mut bytes = 0u32;
        let mut at = None;
        'all: for (base, data) in &elf.flash_image {
            for (i, block) in data.chunks(1024).enumerate() {
                let addr = base + (i * 1024) as u32;
                let Ok(words) = o.read_words(addr, block.len().div_ceil(4) as u32) else { return };
                let got: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                if let Some(k) = block.iter().zip(&got).position(|(a, b)| a != b) {
                    at = Some(addr + k as u32);
                    break 'all;
                }
                bytes += block.len() as u32;
            }
        }
        self.st.flash_check = Some(FlashCheck { same: at.is_none(), at, bytes, elf_mtime: self.st.elf_mtime });
        self.repaint = true;
    }

    /// Read back the signed range of Flash and compare it with the verified bytes.
    fn signed_readback(&mut self, img: &SignedImage) -> crate::fwtrust::OnBoard {
        let Some(Swd::Real(o)) = self.swd.as_mut() else {
            return crate::fwtrust::OnBoard::Unread("ST-Link не подключён".into());
        };
        crate::fwtrust::compare_flash(&img.image, img.base, |addr, len| {
            let words = o.read_words(addr, len.div_ceil(4) as u32)?;
            Ok(words.iter().flat_map(|w| w.to_le_bytes()).take(len).collect())
        })
    }

    /// «Прошить проверенный пакет» (`write`) or «Сверить плату с пакетом».
    /// Only the in-memory verified bytes are written: the temporary file is
    /// created here, and the readback is compared with the same memory, so a
    /// swapped file would show up as «на плате другое ПО».
    fn flash_signed(&mut self, img: SignedImage, write: bool) {
        use crate::fwtrust::OnBoard;
        self.st.job_ok = Some(false);
        self.st.signed_check = None;
        if img.board != boards::cur().id {
            self.toast(Tone::Err, "Плата изменилась после проверки пакета. Проверьте пакет заново.");
            return;
        }
        if !matches!(self.swd, Some(Swd::Real(_))) {
            self.toast(Tone::Err, "Нужен ST-Link: подключите его в «Обзоре».");
            return;
        }
        if self.st.idcode.and_then(boards::by_idcode) != Some(img.board) {
            self.toast(Tone::Err, "По SWD отвечает другая плата или чип не опознан: пакет не для неё.");
            return;
        }
        if write {
            let path = std::env::temp_dir().join(format!(
                "pill-signed-{}-{}.bin",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos())
            ));
            let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, &img.image));
            if let Err(e) = created {
                let _ = std::fs::remove_file(&path);
                self.toast(Tone::Err, format!("Не удалось подготовить образ: {e}"));
                return;
            }
            let file = path.to_string_lossy().replace('\\', "/");
            let command = if img.board == boards::BoardId::BluePill {
                format!("program {{{file}}} 0x{:08x} verify; reset halt; resume", img.base)
            } else {
                format!("program {{{file}}} 0x{:08x} verify reset", img.base)
            };
            self.st.flash_check = None;
            let r = match self.swd.as_mut() {
                Some(Swd::Real(o)) => o.eval(&command),
                _ => Err("SWD не подключён".into()),
            };
            let _ = std::fs::remove_file(&path);
            self.st.job_out = vec![command];
            match r {
                Ok(s) => self.st.job_out.extend(s.lines().map(String::from)),
                Err(e) => {
                    self.st.job_out.push(e.clone());
                    self.toast(Tone::Err, format!("Запись подписанного пакета не удалась: {e}"));
                    self.repaint = true;
                    return;
                }
            }
        }
        let on_board = self.signed_readback(&img);
        let ok = matches!(on_board, OnBoard::Genuine { .. });
        let (tone, msg) = match &on_board {
            OnBoard::Genuine { bytes } => (Tone::Ok, format!("На плате подлинное ПО {}: {bytes} Б совпадают с подписанным образом", img.version)),
            OnBoard::Other { at } => (if write { Tone::Err } else { Tone::Warn }, format!("На плате другое ПО: отличие от подписанного образа с 0x{at:08X}")),
            OnBoard::Unread(e) => (Tone::Err, format!("Flash не прочитана: {e}")),
        };
        self.toast(tone, msg);
        self.st.job_ok = Some(ok);
        self.st.signed_check = Some(SignedCheck { evidence: img.evidence, on_board, wrote: write });
        self.repaint = true;
    }

    /// Live boot trace over SWD. Only a few hardware breakpoints exist, so
    /// they are set on the next few steps not reached yet; whichever halts
    /// the core is recorded, and so the real order shows up by itself.
    fn boot_trace(&mut self, addrs: Vec<u32>) -> Result<String, String> {
        use crate::core::boot::Hit;
        const DEMCR: u32 = 0xE000_EDFC;
        const DWT_CTRL: u32 = 0xE000_1000;
        const DWT_CYCCNT: u32 = 0xE000_1004;
        const WINDOW: usize = 4;
        let Some(Swd::Real(o)) = self.swd.as_mut() else { return Err("нужен ST-Link: на виртуальной плате старт не трассируется".into()) };
        o.eval("reset halt")?;
        // cycle counter: trace on, counter zeroed and running
        let demcr = o.read_words(DEMCR, 1)?[0];
        o.write_word(DEMCR, demcr | 1 << 24)?;
        o.write_word(DWT_CYCCNT, 0)?;
        let ctrl = o.read_words(DWT_CTRL, 1)?[0];
        o.write_word(DWT_CTRL, ctrl | 1)?;
        let mut left: Vec<u32> = addrs.iter().map(|a| a & !1).collect();
        let mut hits: Vec<Hit> = vec![];
        let mut note = String::new();
        let pc = |o: &mut OpenOcd| -> Result<u32, String> {
            let s = o.eval("reg pc")?;
            let hex = s.rsplit("0x").next().unwrap_or("").split_whitespace().next().unwrap_or("").to_string();
            u32::from_str_radix(hex.trim(), 16).map(|a| a & !1).map_err(|_| format!("не разобрать PC: {s}"))
        };
        // `reset halt` stops on the first instruction, which is a step itself
        let at = pc(o)?;
        if let Some(i) = left.iter().position(|a| *a == at) {
            hits.push(Hit { addr: left.remove(i), order: 0, cycles: 0 });
        }
        while !left.is_empty() {
            let set: Vec<u32> = left.iter().take(WINDOW).copied().collect();
            let mut placed = vec![];
            let mut fail = None;
            for a in &set {
                match o.eval(&format!("bp 0x{a:08x} 2 hw")) {
                    Ok(_) => placed.push(*a),
                    Err(e) => {
                        fail = Some(e);
                        break;
                    }
                }
            }
            let mut halted = false;
            if fail.is_none() {
                o.eval("resume")?;
                let t0 = Instant::now();
                while t0.elapsed() < Duration::from_millis(2500) {
                    if o.state() == "halted" {
                        halted = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            let stop = if halted { pc(o).ok() } else { None };
            for a in &placed {
                let _ = o.eval(&format!("rbp 0x{a:08x}"));
            }
            if let Some(e) = fail {
                let _ = o.eval("resume");
                return Err(format!("точка останова не поставилась ({e}). Снимите свои точки останова и повторите."));
            }
            match stop.and_then(|at| left.iter().position(|a| *a == at)) {
                Some(i) => {
                    let cycles = o.read_words(DWT_CYCCNT, 1)?[0];
                    hits.push(Hit { addr: left.remove(i), order: hits.len(), cycles });
                }
                None => {
                    note = match stop {
                        Some(at) => format!("ядро остановилось в другом месте (0x{at:08X}) — возможно, сбой или своя точка останова"),
                        None => "за 2.5 с следующий шаг не достигнут: программа не дошла до него или шаг выполняется в другом порядке".to_string(),
                    };
                    break;
                }
            }
        }
        let _ = o.eval("resume");
        self.st.boot_trace = hits;
        let n = self.st.boot_trace.len();
        Ok(if note.is_empty() { format!("пройдено шагов: {n}, плата запущена") } else { format!("пройдено шагов: {n}; {note}. Плата запущена.") })
    }

    fn apply_reply(&mut self, body: &[u8], r: &Reply, raw: bool) {
        if raw || r.status != ST_OK {
            return;
        }
        match body.first().copied() {
            Some(CMD_PING) => self.st.fw = Some(String::from_utf8_lossy(&r.payload).to_string()),
            Some(CMD_STATUS) => {
                if let Some(s) = Status::decode(&r.payload) {
                    let t = self.now();
                    if let Some(prev) = self.st.status {
                        if s.boot_count != prev.boot_count {
                            self.toast(
                                Tone::Warn,
                                format!("Плата перезагрузилась: {}", proto::reset_cause_ru(s.reset_cause)),
                            );
                        }
                    }
                    self.st.status = Some(s);
                    self.st.status_t = t;
                    self.out.samples.push(Sample { t, st: s });
                }
            }
            Some(CMD_STATS) => {
                if let Some(s) = Stats::decode(&r.payload) {
                    let rebooted = self.st.stats.is_some_and(|(_, o)| s.irq_systick < o.irq_systick);
                    self.st.stats_prev = if rebooted { None } else { self.st.stats.take() };
                    self.st.stats = Some((self.now(), s));
                }
            }
            Some(CMD_TASKS) => {
                if let Some(t) = Tasks::decode(&r.payload) {
                    // a reboot restarts the counters: the old sample is no base for a share
                    let rebooted = self.st.tasks.as_ref().is_some_and(|o| t.run_us < o.run_us && o.run_us < 0xF000_0000);
                    self.st.tasks_prev = if rebooted { None } else { self.st.tasks.take() };
                    self.st.tasks = Some(t);
                }
            }
            Some(CMD_RESET) => {
                self.clear_uart_telemetry();
                self.st.diag = None;
            }
            _ => {}
        }
    }

    fn swd_read(&mut self, addr: u32, count: u32) -> Result<Vec<u32>, String> {
        match self.swd.as_mut() {
            None => Err("SWD не подключён".into()),
            Some(Swd::Sim) => Ok((0..count).map(|i| self.sim.read_word(&self.svd, addr + 4 * i)).collect()),
            Some(Swd::Real(o)) => o.read_words(addr, count),
        }
    }

    /// Reads GPIOC ODR in a loop while the program runs (the AHB/APB read does not
    /// stop the core) and takes the median gap between PC13 edges.
    fn measure_blink(&mut self, ms: u64) {
        let seq = self.st.blink.as_ref().map_or(0, |b| b.seq) + 1;
        let mut b = Blink { seq, ..Default::default() };
        let odr = match boards::cur().family {
            boards::Family::F1 => 0x4001_100C,
            boards::Family::F4 => 0x4002_0814,
        };
        if !matches!(self.swd, Some(Swd::Real(_))) {
            b.error = Some("Подключите ST-Link: замер идёт по SWD".into());
        } else if self.st.swd_state == "halted" {
            b.error = Some("Ядро остановлено отладчиком — продолжите выполнение (F5)".into());
        } else {
            let t0 = Instant::now();
            let mut last = None;
            let mut edges = vec![];
            while t0.elapsed() < Duration::from_millis(ms) {
                match self.swd_read(odr, 1) {
                    Ok(v) => {
                        b.samples += 1;
                        let bit = v[0] >> 13 & 1;
                        if last.is_some_and(|l| l != bit) {
                            edges.push(t0.elapsed().as_secs_f64() * 1000.0);
                        }
                        last = Some(bit);
                    }
                    Err(e) => {
                        b.error = Some(e);
                        break;
                    }
                }
            }
            b.secs = t0.elapsed().as_secs_f64();
            b.toggles = edges.len();
            b.toggle_ms = crate::core::tunables::median_gap(&edges);
            if b.error.is_none() && b.toggles == 0 {
                b.error = Some("PC13 не переключался: светодиод в ручном режиме или программа стоит".into());
            }
        }
        self.st.blink = Some(b);
        self.repaint = true;
    }

    fn swd_refresh_state(&mut self) {
        self.st.swd_state = match self.swd.as_mut() {
            Some(Swd::Real(o)) => o.state(),
            Some(Swd::Sim) => "running".into(),
            None => String::new(),
        };
    }

    fn reg(&self, name: &str) -> u32 {
        self.st.regs.iter().find(|r| r.0 == name).map(|r| r.1).unwrap_or(0)
    }

    /// Disassembly and call stack. Only while halted: reading them on a running
    /// core would stop the firmware.
    fn swd_listing(&mut self) {
        if self.st.swd_state != "halted" {
            return;
        }
        let pc = self.reg("pc");
        let lr = self.reg("lr");
        let sp = self.reg("sp") & !3;
        if let Err(e) = self.fill_disasm(pc) {
            self.st.disasm.clear();
            self.toast(Tone::Warn, e);
        }
        let stack = match self.swd.as_mut() {
            Some(Swd::Real(o)) => o.read_words(sp, 8).unwrap_or_default(),
            _ => return,
        };
        self.st.frames = debug::cortex_frames(pc, lr, &stack);
    }

    fn ocd_eval(&mut self, c: &str) -> Result<(), String> {
        match self.swd.as_mut() {
            Some(Swd::Real(o)) => o.eval(c).map(|_| ()),
            _ => Err("SWD не подключён".into()),
        }
    }

    /// Temporary breakpoint, run, wait, remove it. The core is halted again afterwards.
    fn run_to(&mut self, addr: u32) -> Result<(), String> {
        let addr = addr & !1;
        self.ocd_eval(&format!("bp 0x{addr:08x} 2 hw"))?;
        let resume = self.ocd_eval("resume");
        let wait = self.ocd_eval("wait_halt 1500");
        let _ = self.ocd_eval(&format!("rbp 0x{addr:08x}"));
        if resume.is_err() || wait.is_err() {
            let _ = self.ocd_eval("halt");
        }
        resume.map_err(|e| format!("не удалось дойти до 0x{addr:08X}: {e}"))?;
        wait.map_err(|_| format!("вызов не вернулся за 1,5 с (0x{addr:08X}). Ядро остановлено."))
    }

    /// One instruction. A step into WFI must not block the worker for half a minute.
    fn step_insn(&mut self) -> Result<(), String> {
        if let Some(Swd::Real(o)) = self.swd.as_mut() {
            o.set_read_timeout(Duration::from_millis(1200));
        }
        let r = self.ocd_eval("step");
        if let Some(Swd::Real(o)) = self.swd.as_mut() {
            o.set_read_timeout(Duration::from_secs(30));
        }
        match r {
            Err(e) if cmd_timed_out(&e) => {
                let _ = self.ocd_eval("halt");
                Err("шаг завис: ядро ждёт событие (WFI). Оно остановлено. Поставьте точку и нажмите Продолжить.".into())
            }
            other => other,
        }
    }

    fn read_pc(&mut self) -> Result<u32, String> {
        let s = match self.swd.as_mut() {
            Some(Swd::Real(o)) => o.eval("reg pc")?,
            _ => return Err("SWD не подключён".into()),
        };
        let hex = s.rsplit("0x").next().unwrap_or("");
        let hex = hex.split_whitespace().next().unwrap_or("");
        u32::from_str_radix(hex.trim(), 16).map(|a| a & !1).map_err(|_| format!("не разобрать PC: {s}"))
    }

    /// Instruction at `pc` from the ELF (`objdump`). OpenOCD's disassembler is not used:
    /// this ST build has no Capstone and answers with an error.
    fn insn_text(&mut self, pc: u32) -> Result<String, String> {
        let pc = pc & !1;
        if let Some(text) = self.st.disasm.iter().find(|l| l.addr == pc).map(|l| l.text.clone()) {
            return Ok(text);
        }
        self.fill_disasm(pc).ok();
        Ok(self.st.disasm.iter().find(|l| l.addr == pc).map(|l| l.text.clone()).unwrap_or_default())
    }

    fn fill_disasm(&mut self, pc: u32) -> Result<(), String> {
        let Some(path) = self.st.elf.as_ref().map(|e| e.path.clone()) else {
            return Err("ELF не загружен — список инструкций не из чего собрать. Сначала «Собрать».".into());
        };
        let start = pc.saturating_sub(16) & !1;
        let text = elf::objdump_range(&path, &self.toolchain, start, pc.saturating_add(80))?;
        let lines = debug::parse_disasm(&text);
        if lines.is_empty() {
            return Err("В ELF нет инструкций вокруг PC.".into());
        }
        self.st.disasm = lines;
        Ok(())
    }

    /// File and 1-based line at PC. `None` without an ELF or without DWARF for this address.
    fn line_at(&mut self) -> Option<(String, u32)> {
        let pc = self.read_pc().ok()?;
        let elf = self.st.elf.as_ref()?;
        let p = elf::place(elf, &self.toolchain, pc)?;
        Some((p.file, p.line))
    }

    /// Walk instructions until the source line changes. A call is entered or skipped.
    /// Stops on a repeated PC so a one-line loop cannot flood ST-Link.
    fn step_line(&mut self, into: bool) -> Result<(), String> {
        let Some(start) = self.line_at() else {
            if self.st.elf.is_none() {
                self.toast(Tone::Warn, "ELF не загружен — шаг на одну инструкцию. Сначала «Собрать».");
            } else {
                self.toast(Tone::Warn, "Для этого адреса нет строки исходника — шаг на одну инструкцию.");
            }
            return self.step_insn();
        };
        let mut seen = Vec::new();
        for _ in 0..12 {
            let pc = self.read_pc()?;
            if seen.contains(&pc) {
                self.toast(Tone::Info, "Эта строка зациклена — останов здесь. Точка останова или Продолжить (F5).");
                return Ok(());
            }
            seen.push(pc);
            let text = self.insn_text(pc)?;
            if debug::is_call(&text) {
                if into {
                    return self.step_insn();
                }
                return self.run_to(pc.wrapping_add(4));
            }
            self.step_insn()?;
            if self.line_at().as_ref() != Some(&start) {
                return Ok(());
            }
        }
        self.toast(Tone::Info, "Длинная строка — останов после нескольких инструкций. Ещё раз F10 продолжит её.");
        Ok(())
    }

    /// `Ok(true)` means the core was running and this call only halted it.
    fn ensure_halted(&mut self) -> Result<bool, String> {
        self.swd_refresh_state();
        if self.st.swd_state == "halted" {
            return Ok(false);
        }
        self.ocd_eval("halt")?;
        self.swd_refresh_state();
        if self.st.swd_state != "halted" {
            return Err(format!("не удалось остановить ядро ({})", self.st.swd_state));
        }
        Ok(true)
    }

    fn swd_step(&mut self, kind: StepKind) -> Result<bool, String> {
        if self.ensure_halted()? {
            self.toast(Tone::Info, "Ядро остановлено на текущей строке. Ещё раз F10 или F11 — следующий шаг.");
            return Ok(true);
        }
        match kind {
            StepKind::Into => self.step_line(true)?,
            StepKind::Over => self.step_line(false)?,
            StepKind::Out => {
                let lr = self.reg("lr");
                let Some(ret) = debug::step_out_target(lr, &self.st.frames) else {
                    return Err("некуда выходить: адрес возврата не в программе".into());
                };
                self.run_to(ret)?;
            }
        }
        Ok(false)
    }

    fn swd_bp(&mut self, addr: u32, set: bool) {
        let addr = addr & !1;
        if matches!(self.swd, Some(Swd::Real(_))) {
            let cmd = if set { format!("bp 0x{addr:08x} 2 hw") } else { format!("rbp 0x{addr:08x}") };
            let set_res = match self.swd.as_mut() {
                Some(Swd::Real(o)) => o.eval(&cmd),
                _ => return,
            };
            if let Err(e) = set_res {
                self.toast(Tone::Err, format!("Точка останова: {e}"));
                return;
            }
            let listed = match self.swd.as_mut() {
                Some(Swd::Real(o)) => o.capture("bp"),
                _ => return,
            };
            match listed {
                Ok(s) => self.st.breaks = debug::parse_breakpoints(&s),
                Err(e) => self.toast(Tone::Warn, e),
            }
            self.toast(Tone::Ok, if set { format!("Точка 0x{addr:08X}") } else { format!("Снята 0x{addr:08X}") });
            return;
        }
        match self.swd.as_mut() {
            Some(Swd::Sim) => {
                if set {
                    if !self.st.breaks.contains(&addr) {
                        self.st.breaks.push(addr);
                    }
                    self.toast(Tone::Info, "На симуляторе точка только в списке, ядро не останавливается");
                } else {
                    self.st.breaks.retain(|a| *a != addr);
                }
            }
            None => self.toast(Tone::Warn, "SWD не подключён"),
            Some(Swd::Real(_)) => {}
        }
    }

    fn spawn_bg(&mut self, name: &str, mut cmd: Command, reload_elf: bool) {
        if self.bg.is_some() {
            self.toast(Tone::Warn, "Дождитесь окончания текущей операции");
            return;
        }
        let out = Arc::new(Mutex::new(vec![format!("$ {:?}", cmd)]));
        let done = Arc::new(Mutex::new(None));
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        match cmd.spawn() {
            Err(e) => {
                lock(&out).push(format!("не удалось запустить: {}", e));
                self.st.job_out = lock(&out).clone();
                self.st.job_ok = Some(false);
                self.toast(Tone::Err, format!("{}: {}", name, e));
            }
            Ok(mut child) => {
                let (o2, d2) = (out.clone(), done.clone());
                let so = child.stdout.take();
                let se = child.stderr.take();
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let o3 = o2.clone();
                    let h = se.map(|se| {
                        std::thread::spawn(move || {
                            for l in std::io::BufReader::new(se).lines().map_while(Result::ok) {
                                lock(&o3).push(l);
                            }
                        })
                    });
                    if let Some(so) = so {
                        for l in std::io::BufReader::new(so).lines().map_while(Result::ok) {
                            lock(&o2).push(l);
                        }
                    }
                    if let Some(h) = h {
                        let _ = h.join();
                    }
                    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
                    *lock(&d2) = Some(ok);
                });
                self.st.job = Some(name.to_string());
                self.st.job_ok = None;
                let git = git_state(&self.project);
                self.bg = Some(BgJob { name: name.to_string(), out, done, reload_elf, started: Instant::now(), git, then_flash: None, restore: None });
            }
        }
    }

    /// A core stopped over SWD cannot answer STATUS. Polling then would only
    /// time out and wipe the oscilloscope history, so it waits for the resume.
    fn core_halted_by_debugger(&self) -> bool {
        matches!(self.swd, Some(Swd::Real(_))) && self.st.swd_state == "halted"
    }

    /// Reopen what the autotest borrowed: ST-Link first, then the UARTs.
    fn reopen(&mut self, r: Restore) {
        if let Some(ocd) = r.swd {
            if self.swd.is_none() {
                self.run(Job::SwdOpen(ocd));
            }
        }
        if let Some(port) = r.proto {
            if self.proto.is_none() {
                self.run(Job::ProtoOpen(port));
            }
        }
        if let Some(port) = r.log {
            if self.log.is_none() {
                self.run(Job::LogOpen(port));
            }
        }
    }

    fn shell(cmdline: &str, dir: &str, toolchain: &str) -> Command {
        let mut c = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", cmdline]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", cmdline]);
            c
        };
        c.current_dir(dir);
        let mut words = cmdline.split_whitespace();
        if cfg!(target_os = "macos") && words.next() == Some("make") && words.any(|w| w == "VARIANT=embassy") {
            // Finder/Dock do not load shell profiles. Only this build child needs rustup.
            let mut paths: Vec<PathBuf> = std::env::split_paths(toolchain).filter(|p| !p.as_os_str().is_empty()).collect();
            let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from)
                .filter(|p| p.is_absolute()).or_else(|| dirs::home_dir().map(|p| p.join(".cargo")));
            paths.extend(cargo_home.map(|h| h.join("bin")));
            paths.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
            if let Some(old) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&old));
            }
            if let Ok(value) = std::env::join_paths(paths) {
                c.env("PATH", value);
            }
        } else if !toolchain.is_empty() {
            let sep = if cfg!(windows) { ";" } else { ":" };
            let path = std::env::var("PATH").unwrap_or_default();
            c.env("PATH", format!("{}{}{}", toolchain, sep, path));
        } else if let Some(extra) = crate::core::config::cube_toolchain_path() {
            let path = std::env::var("PATH").unwrap_or_default();
            c.env("PATH", format!("{};{}", extra, path));
        } else if cfg!(target_os = "macos") {
            // GUI apps start without the shell PATH: add Homebrew
            let path = std::env::var("PATH").unwrap_or_default();
            c.env("PATH", format!("/opt/homebrew/bin:/usr/local/bin:{}", path));
        }
        c
    }

    fn build_flash(&mut self, cfg: Config, debug: bool) {
        if self.bg.is_some() {
            self.toast(Tone::Warn, "Дождитесь окончания текущей операции");
            return;
        }
        let c = Self::shell(&cfg.build_cmd, &cfg.project_dir, &cfg.toolchain_dir);
        self.toolchain = cfg.toolchain_dir.clone();
        let source = newest_source(&self.project);
        self.spawn_bg("Сборка", c, true);
        if let Some(bg) = self.bg.as_mut() {
            bg.then_flash = Some(Deployment { cfg: Box::new(cfg), debug, source });
        }
    }

    fn flash(&mut self, cfg: Config, debug: bool) {
        self.st.job_ok = Some(false);
        let t1 = Instant::now();
        if self.project != std::path::Path::new(&cfg.project_dir) || cfg.board != boards::cur().id {
            self.toast(Tone::Err, "Проект или плата изменились. Повторите прошивку из «Обзора».");
            return;
        }
        self.reload_elf(false);
        let elf = self.st.elf.as_ref().map(|e| e.path.clone());
        let Some(elf) = elf else {
            self.toast(Tone::Err, "Нет ELF: сначала соберите прошивку");
            return;
        };
        if debug && (self.elf_stamp < newest_source(&self.project) || !matches!(self.swd, Some(Swd::Real(_)))
            || self.st.idcode.and_then(boards::by_idcode) != Some(cfg.board)) {
            self.toast(Tone::Err, "Отладка отменена. Проверьте актуальность ELF и подключение выбранной платы.");
            return;
        }
        if self.swd.is_none() || matches!(self.swd, Some(Swd::Sim)) {
            self.run(Job::SwdOpen(cfg.ocd.clone()));
        }
        if self.st.idcode.and_then(boards::by_idcode).is_some_and(|board| board != cfg.board) {
            self.st.job_ok = Some(false);
            self.toast(Tone::Err, "По SWD отвечает другая плата. Выберите её перед прошивкой.");
            return;
        }
        let path = config::display_path(&elf.to_string_lossy()).replace('\\', "/");
        let command = if debug {
            format!("program {{{path}}} verify; reset halt")
        } else if cfg.board == boards::BoardId::BluePill {
            format!("program {{{path}}} verify; reset halt; resume")
        } else {
            format!("program {{{path}}} verify reset")
        };
        self.st.flash_check = None;
        self.st.signed_check = None;
        let r = match self.swd.as_mut() {
            Some(Swd::Real(o)) => o.eval(&command),
            _ => Err("SWD не подключён".into()),
        };
        self.st.job_out = vec![command];
        match r {
            Ok(s) => {
                self.st.job_out.extend(s.lines().map(String::from));
                self.verify_flash();
                if debug {
                    self.last_halt_pc = None;
                    self.swd_refresh_state();
                    self.run(Job::SwdRegs);
                }
                let ok = !debug || (self.st.swd_state == "halted" && self.st.flash_check.is_some_and(|c| c.same));
                self.st.job_ok = Some(ok);
                if !ok {
                    self.toast(Tone::Err, "Не подтверждены остановка и совпадение Flash с ELF");
                } else if debug {
                    self.toast(Tone::Ok, "Flash проверена, ядро остановлено после сброса");
                } else {
                    self.toast(Tone::Ok, "Прошито и проверено, плата перезапущена");
                }
            }
            Err(e) => {
                self.st.job_out.push(e.clone());
                self.st.job_ok = Some(false);
                self.toast(Tone::Err, format!("Прошивка: {}", e));
            }
        }
        self.out.runs.push(Run {
            t: config::now_secs(),
            dir: self.project.to_string_lossy().into_owned(),
            board: boards::cur().id,
            what: "Прошивка".into(),
            ok: self.st.job_ok == Some(true),
            secs: t1.elapsed().as_secs_f32(),
            git: self.st.git.clone(),
        });
        self.swd_refresh_state();
    }

    fn run(&mut self, job: Job) {
        if self.profile != FirmwareProfile::PrimGpt
            && matches!(job, Job::ProtoOpen(_) | Job::ProtoSim | Job::LogOpen(_) | Job::LogSim
                | Job::SwdSim | Job::Send { .. } | Job::Poll(true) | Job::Stress(_)
                | Job::Plan { .. } | Job::Robust(_) | Job::ReadDiag | Job::HilTest(_) | Job::SimNor(_)
                | Job::SimKind(_))
        {
            self.toast(Tone::Warn, "Действие доступно в профиле primGPT");
            return;
        }
        match job {
            Job::ProtoOpen(name) => {
                self.close_proto();
                self.st.diag = None;
                match ProtoPort::open(&name) {
                    Ok(p) => {
                        self.proto = Some(Proto::Serial(p));
                        self.st.proto = Some(name.clone());
                        self.st.polling = true;
                        self.last_poll = Instant::now();
                        let r = self.transact(vec![CMD_PING], false, false);
                        match r {
                            Some(r) if r.status == ST_OK && self.st.fw.as_ref().is_some_and(|v| !v.trim().is_empty()) => {
                                self.toast(Tone::Ok, format!("UART1 {}: плата ответила", name));
                                self.transact(vec![CMD_STATUS], false, false);
                            }
                            _ if self.proto.is_some() => self.toast(
                                Tone::Warn,
                                format!("UART1 {} открыт, но PING без ответа — проверьте провода TX↔RX и что это USART1", name),
                            ),
                            _ => {}
                        }
                    }
                    Err(e) => self.toast(Tone::Err, e),
                }
            }
            Job::ProtoSim => {
                self.close_proto();
                self.st.diag = None;
                self.proto = Some(Proto::Sim);
                self.st.proto = Some("виртуальная плата".into());
                self.st.tasks_missing = false;
                self.st.stats_missing = false;
                self.transact(vec![CMD_PING], false, false);
                self.st.polling = true;
                self.transact(vec![CMD_STATUS], false, false);
                self.toast(Tone::Info, "UART1 → виртуальная плата");
            }
            Job::ProtoClose => self.close_proto(),
            Job::LogOpen(name) => {
                let sink = Arc::new(Mutex::new(vec![]));
                match LogPort::open(&name, sink.clone()) {
                    Ok(p) => {
                        self.log = Some(LogSrc::Serial(p, sink));
                        self.st.log = Some(name.clone());
                        self.toast(Tone::Ok, format!("Лог {}: {}", boards::cur().log_uart, name));
                    }
                    Err(e) => self.toast(Tone::Err, e),
                }
            }
            Job::LogSim => {
                self.log = Some(LogSrc::Sim);
                self.st.log = Some("виртуальная плата".into());
            }
            Job::LogClose => {
                self.log = None;
                self.st.log = None;
            }
            Job::Send { body, raw } => {
                if self.proto.is_none() {
                    self.toast(Tone::Warn, "UART1 не подключён");
                } else {
                    self.transact(body, raw, false);
                }
            }
            Job::Poll(on) => {
                self.st.polling = on && self.proto.is_some();
                if on && self.proto.is_none() {
                    self.toast(Tone::Warn, "Сначала подключите UART1");
                }
            }
            Job::Plan { label, steps } => {
                if self.proto.is_none() {
                    self.toast(Tone::Warn, "UART1 не подключён");
                } else {
                    self.transact_plan(label, &steps, true);
                }
            }
            Job::Robust(which) => {
                if self.proto.is_none() {
                    self.toast(Tone::Warn, "UART1 не подключён");
                    return;
                }
                if which.len() > 1 {
                    self.st.robust.clear();
                    self.st.robust_total = None;
                }
                self.robust_prev = None;
                self.robust_q = which.into();
                self.st.robust_left = self.robust_q.len();
            }
            Job::VerifyFlash => {
                if !matches!(self.swd, Some(Swd::Real(_))) {
                    self.toast(Tone::Warn, "Сверка с платой: нужен ST-Link");
                } else {
                    self.verify_flash();
                    match self.st.flash_check {
                        Some(c) if c.same => self.toast(Tone::Ok, format!("На плате эта сборка: {} Б совпадают", c.bytes)),
                        Some(c) => self.toast(Tone::Warn, format!("На плате другая программа: отличие с 0x{:08X}", c.at.unwrap_or(0))),
                        None => self.toast(Tone::Err, "Сверка с платой не удалась: Flash не читается"),
                    }
                }
            }
            Job::BootTrace(addrs) => {
                self.st.boot_trace.clear();
                let full = addrs.len();
                match self.boot_trace(addrs) {
                    Ok(note) => {
                        let all = self.st.boot_trace.len() == full;
                        self.toast(if all { Tone::Ok } else { Tone::Warn }, format!("Трасса старта: {note}"));
                        self.st.boot_note = note;
                    }
                    Err(e) => {
                        self.st.boot_note = format!("не выполнена: {e}");
                        self.toast(Tone::Err, format!("Трасса старта: {e}"));
                    }
                }
                self.last_halt_pc = None;
                self.swd_refresh_state();
            }
            Job::RobustStop => {
                self.robust_q.clear();
                self.st.robust_left = 0;
                self.robust_prev = None;
                self.robust_first = None;
            }
            Job::PollMs(ms) => self.st.poll_ms = ms.max(200),
            Job::Stress(n) => {
                if self.proto.is_none() {
                    self.toast(Tone::Warn, "UART1 не подключён");
                    return;
                }
                let t1 = Instant::now();
                let mut bad = 0;
                for i in 0..n {
                    let ok = self.transact(vec![CMD_PING], false, true).is_some_and(|r| r.status == ST_OK);
                    if !ok {
                        bad += 1;
                    }
                    if self.proto.is_none() {
                        bad += n - i - 1;
                        break;
                    }
                }
                let avg = t1.elapsed().as_secs_f64() * 1000.0 / n.max(1) as f64;
                self.toast(
                    if bad == 0 { Tone::Ok } else { Tone::Err },
                    format!("Стресс-тест: {} PING, ошибок {}, в среднем {:.1} мс на обмен", n, bad, avg),
                );
            }
            Job::SwdOpen(cfg) => {
                self.st.diag = None;
                self.swd = None;
                self.st.signed_check = None;
                let cfg = cfg.with_target(boards::cur().ocd_target);
                match OpenOcd::start(&cfg) {
                    Ok(mut o) => {
                        self.st.swd_voltage = o.target_voltage();
                        self.st.idcode = o.read_words(0xE004_2000, 1).ok().map(|v| v[0]);
                        if let Some(other) = self.st.idcode.and_then(boards::by_idcode).filter(|b| *b != boards::cur().id) {
                            self.toast(
                                Tone::Warn,
                                format!("По SWD отвечает {} ({}), а выбрана {}. Переключите плату вверху слева.", other.profile().board, other.profile().chip, boards::cur().board),
                            );
                        }
                        self.st.ocd_console = o.log_tail(30);
                        self.swd = Some(Swd::Real(Box::new(o)));
                        self.st.swd = Some("ST-Link (OpenOCD)".into());
                        self.swd_refresh_state();
                        self.toast(Tone::Ok, "SWD подключён");
                        self.verify_flash();
                    }
                    Err(e) => {
                        self.st.swd = None;
                        self.toast(Tone::Err, e);
                    }
                }
            }
            Job::SwdSim => {
                self.st.diag = None;
                self.swd = Some(Swd::Sim);
                self.st.swd = Some("виртуальная плата".into());
                self.st.swd_voltage = Some("3.30 В".into());
                self.st.idcode = Some(boards::cur().idcode_sim);
                self.st.swd_state = "running".into();
            }
            Job::SwdClose => {
                self.st.diag = None;
                self.swd = None;
                self.st.flash_check = None;
                self.st.signed_check = None;
                self.st.swd = None;
                self.st.regs.clear();
                self.st.disasm.clear();
                self.st.frames.clear();
                self.st.breaks.clear();
            }
            Job::SwdCtl(c) => {
                match self.swd.as_mut() {
                    Some(Swd::Real(_)) => {}
                    Some(Swd::Sim) => {
                        if c.starts_with("reset") {
                            self.sim.xfer(&frame(&[CMD_RESET]));
                        }
                        self.toast(Tone::Info, format!("Симулятор: «{}» имитирован", c));
                        self.swd_refresh_state();
                    }
                    None => self.toast(Tone::Warn, "SWD не подключён"),
                }
                if !matches!(self.swd, Some(Swd::Real(_))) {
                    // simulator and disconnected are handled above
                } else {
                    self.swd_refresh_state();
                    let already = (c == "resume" && self.st.swd_state == "running") || (c == "halt" && self.st.swd_state == "halted");
                    if c == "resume" && self.st.swd_state == "running" {
                        self.toast(Tone::Info, "Ядро уже выполняется. Пауза — F6, шаг по строке — F10.");
                    } else if !already {
                        let err = match self.swd.as_mut() {
                            Some(Swd::Real(o)) => o.eval(c).err(),
                            _ => None,
                        };
                        if let Some(e) = err {
                            self.toast(Tone::Err, ctl_fail(c, &e));
                            if c == "resume" || c.starts_with("reset") {
                                let _ = self.ocd_eval("halt");
                            }
                        }
                    }
                    self.swd_refresh_state();
                    if self.st.swd_state == "halted" {
                        self.run(Job::SwdRegs);
                    }
                }
            }
            Job::SwdStep(kind) => {
                if !matches!(self.swd, Some(Swd::Real(_))) {
                    self.toast(Tone::Info, "Шаг по функциям работает на живом ST-Link");
                } else {
                    match self.swd_step(kind) {
                        Err(e) => {
                            self.toast(Tone::Err, e);
                            self.swd_refresh_state();
                        }
                        Ok(_) => self.swd_refresh_state(),
                    }
                    if self.st.swd_state == "halted" {
                        self.run(Job::SwdRegs);
                    }
                }
            }
            Job::SwdRegs => {
                let regs = match self.swd.as_mut() {
                    Some(Swd::Real(o)) => o.core_regs(),
                    Some(Swd::Sim) => Ok(vec![
                        ("pc".into(), self.st.elf.as_ref().and_then(|e| e.sym("prvIdleTask")).map(|s| s.addr + 0x10).unwrap_or(0x0800_1234)),
                        ("lr".into(), 0xFFFF_FFFD),
                        ("sp".into(), 0x2000_2F80),
                        ("xPSR".into(), 0x6100_0000),
                        ("msp".into(), 0x2000_4FD0),
                        ("psp".into(), 0x2000_2F80),
                        ("control".into(), 2),
                    ]),
                    None => Err("SWD не подключён".into()),
                };
                match regs {
                    Ok(r) => self.st.regs = r,
                    Err(e) => self.toast(Tone::Err, e),
                }
                self.swd_refresh_state();
                self.swd_listing();
                if self.st.swd_state == "halted" && matches!(self.swd, Some(Swd::Real(_))) {
                    self.follow_editor();
                }
            }
            Job::Editor(e) => {
                self.editor = e;
                self.last_jump = None;
            }
            Job::SwdBpSet(addr) => self.swd_bp(addr, true),
            Job::SwdBpClr(addr) => self.swd_bp(addr, false),
            Job::ReadDiag => {
                if matches!(self.swd, Some(Swd::Sim)) {
                    let s = self.sim.status();
                    let (loop_count, loop_last_us, loop_max_us, job_max_us) = self.sim.loop_stats();
                    let kind = self.sim.kind();
                    let sl = kind.bare();
                    self.st.diag = Some(Diag {
                        magic: crate::core::DIAG_MAGIC,
                        fw_kind: kind,
                        loop_count: if sl { loop_count } else { 0 },
                        loop_last_us: if sl { loop_last_us } else { 0 },
                        loop_max_us: if sl { loop_max_us } else { 0 },
                        job_max_us: if sl { job_max_us } else { [0; 3] },
                        msp_size: if kind == crate::core::FwKind::Embassy { 2048 } else { 1024 },
                        msp_free: if kind == crate::core::FwKind::Embassy { 980 } else if sl { 560 } else { 416 },
                        boot_count: s.boot_count,
                        reset_cause: s.reset_cause,
                        heartbeat: s.heartbeat,
                        rx_frames: s.rx_frames,
                        rx_crc_err: s.rx_crc_err,
                        spi_ok: s.spi_ok,
                        spi_fail: s.spi_fail,
                        ..Default::default()
                    });
                    return;
                }
                let Some(sym) = self.st.elf.as_ref().and_then(|e| e.sym("g_diag")).cloned() else {
                    self.toast(Tone::Warn, "В ELF нет символа g_diag — соберите прошивку этой ветки");
                    return;
                };
                let words = if sym.size >= 4 { (sym.size / 4).clamp(24, DIAG_WORDS_MAX) } else { DIAG_WORDS };
                match self.swd_read(sym.addr, words) {
                    Ok(w) => self.st.diag = Diag::from_words(&w),
                    Err(e) => self.toast(Tone::Err, e),
                }
            }
            Job::ReadWords(addrs) => {
                // group consecutive addresses into block reads
                let mut sorted = addrs;
                sorted.sort_unstable();
                sorted.dedup();
                let mut i = 0;
                while i < sorted.len() {
                    let start = sorted[i];
                    let mut n = 1;
                    while i + n < sorted.len() && sorted[i + n] == start + 4 * n as u32 && n < 64 {
                        n += 1;
                    }
                    match self.swd_read(start, n as u32) {
                        Ok(v) => {
                            for (k, w) in v.into_iter().enumerate() {
                                self.st.mem.insert(start + 4 * k as u32, w);
                            }
                        }
                        Err(e) => {
                            self.toast(Tone::Err, e);
                            break;
                        }
                    }
                    i += n;
                }
                self.st.mem_t = self.now();
            }
            Job::WriteWord(addr, val) => {
                let r = match self.swd.as_mut() {
                    Some(Swd::Real(o)) => o.write_word(addr, val),
                    Some(Swd::Sim) => Err("в симуляторе запись регистров не моделируется".into()),
                    None => Err("SWD не подключён".into()),
                };
                match r {
                    Ok(()) => {
                        self.toast(Tone::Ok, format!("0x{:08X} ← 0x{:08X}", addr, val));
                        self.run(Job::ReadWords(vec![addr]));
                    }
                    Err(e) => self.toast(Tone::Err, e),
                }
            }
            Job::MeasureBlink(ms) => self.measure_blink(ms),
            Job::OcdExec(c) => {
                let r = match self.swd.as_mut() {
                    Some(Swd::Real(o)) => o.eval(&c),
                    _ => Err("нужен реальный SWD (OpenOCD)".into()),
                };
                self.st.ocd_console.push(format!("> {}", c));
                match r {
                    Ok(s) => self.st.ocd_console.extend(s.lines().map(String::from)),
                    Err(e) => self.st.ocd_console.push(format!("ошибка: {}", e)),
                }
                let n = self.st.ocd_console.len();
                if n > 400 {
                    self.st.ocd_console.drain(..n - 400);
                }
            }
            Job::LoadElf(path) => {
                self.elf_override = path;
                self.reload_elf(true);
            }
            Job::Board(svd, cfg) => {
                // The board is a thread-local in tests: the I/O thread needs its own copy.
                #[cfg(test)]
                boards::set(cfg.board);
                self.svd = svd;
                self.use_project(&cfg);
            }
            Job::Project(cfg) => self.use_project(&cfg),
            Job::Profile(profile) => {
                self.profile = profile;
                if profile == FirmwareProfile::Swd {
                    self.run(Job::SimStop);
                    self.close_proto();
                    self.log = None;
                    self.st.log = None;
                    self.st.diag = None;
                    self.robust_q.clear();
                    self.robust_prev = None;
                    self.robust_first = None;
                    self.st.robust.clear();
                    self.st.robust_left = 0;
                    self.st.robust_total = None;
                }
                self.reload_elf(false);
            }
            Job::Build(cfg) => {
                let c = Self::shell(&cfg.build_cmd, &cfg.project_dir, &cfg.toolchain_dir);
                self.toolchain = cfg.toolchain_dir.clone();
                self.spawn_bg("Сборка", c, true);
            }
            Job::Edit(editor, file, line) => {
                self.open_line(editor, &file, line);
            }
            Job::BuildDebug(cfg) => self.build_flash(cfg, true),
            Job::BuildFlash(cfg) => self.build_flash(cfg, false),
            Job::Flash(cfg) => self.flash(cfg, false),
            Job::FlashSigned(img) => self.flash_signed(img, true),
            Job::VerifySigned(img) => self.flash_signed(img, false),
            Job::HilTest(cfg) => {
                if self.bg.is_some() {
                    self.toast(Tone::Warn, "Дождитесь окончания текущей операции");
                    return;
                }
                // hil.py needs the ports and the ST-Link for itself; give them back afterwards
                let restore = Restore {
                    proto: matches!(self.proto, Some(Proto::Serial(_))).then(|| self.st.proto.clone()).flatten(),
                    log: matches!(self.log, Some(LogSrc::Serial(..))).then(|| self.st.log.clone()).flatten(),
                    swd: matches!(self.swd, Some(Swd::Real(_))).then(|| cfg.ocd.clone()),
                };
                self.close_proto();
                self.st.diag = None;
                self.log = None;
                self.swd = None;
                self.st.signed_check = None;
                self.st.log = None;
                self.st.swd = None;
                let Some(py) = hil_python(&cfg) else {
                    self.st.job_ok = Some(false);
                    self.toast(Tone::Err, "Автотест: нет Python с pyserial. Создайте .venv в проекте или выполните: python3 -m pip install pyserial");
                    self.reopen(restore);
                    return;
                };
                let mut c = Command::new(py);
                c.arg("tools/hil.py").arg("test").current_dir(&cfg.project_dir);
                // test the variant selected on «Обзор», not hil.py's default FreeRTOS
                c.env("HIL_VARIANT", match cfg.build_kind() {
                    crate::core::FwKind::Rtos => "rtos",
                    crate::core::FwKind::Superloop => "superloop",
                    crate::core::FwKind::Embassy => "embassy",
                });
                if !cfg.proto_port.is_empty() {
                    c.env("HIL_PROTO_PORT", &cfg.proto_port);
                }
                if port_listed(&cfg.log_port) {
                    c.env("HIL_LOG_PORT", &cfg.log_port);
                }
                let path = std::env::var("PATH").unwrap_or_default();
                let extra = if cfg.toolchain_dir.is_empty() { "/opt/homebrew/bin:/usr/local/bin".to_string() } else { cfg.toolchain_dir.clone() };
                c.env("PATH", format!("{}{}{}", extra, if cfg!(windows) { ";" } else { ":" }, path));
                self.toast(Tone::Info, "Порты и ST-Link освобождены для автотеста hil.py");
                self.spawn_bg("Автотест hil.py", c, true);
                match self.bg.as_mut() {
                    Some(bg) => bg.restore = Some(restore),
                    None => self.reopen(restore),
                }
            }
            Job::SimStop => {
                let mut stopped = false;
                if matches!(self.proto, Some(Proto::Sim)) {
                    self.close_proto();
                    stopped = true;
                }
                if matches!(self.log, Some(LogSrc::Sim)) {
                    self.log = None;
                    self.st.log = None;
                    stopped = true;
                }
                if matches!(self.swd, Some(Swd::Sim)) {
                    self.swd = None;
                    self.st.signed_check = None;
                    self.st.swd = None;
                    self.st.diag = None;
                    self.st.regs.clear();
                    stopped = true;
                }
                if stopped {
                    self.toast(Tone::Info, "Симуляция остановлена");
                }
            }
            Job::SimNor(on) => {
                self.sim.nor_present = on;
                self.st.sim_nor = on;
            }
            Job::SimKind(kind) => {
                self.sim.set_kind(kind);
                self.st.sim_kind = kind;
                if matches!(self.swd, Some(Swd::Sim)) {
                    self.st.diag = None;
                }
                if self.st.proto.as_deref() == Some("виртуальная плата") {
                    self.clear_uart_telemetry();
                    self.transact(vec![CMD_PING], false, false);
                    self.transact(vec![CMD_STATUS], false, false);
                }
            }
        }
    }
}

#[cfg(test)]
mod firmware_session_tests {
    use super::*;
    use crate::core::FwKind;

    fn uart_state() -> State {
        State {
            proto: Some("COM4".into()),
            fw: Some("v0.6.2".into()),
            status: Status::decode(&[0; 56]),
            polling: true,
            ..Default::default()
        }
    }

    #[test]
    fn disconnected_uart_never_contributes_firmware_identity() {
        let mut st = uart_state();
        assert_eq!(st.fw_kind(), Some(FwKind::Rtos));
        st.proto = None; // transport can disappear before the next sample
        assert_eq!(st.fw_kind(), None);
        st.clear_uart_telemetry();
        assert!(st.status.is_none());
        assert_eq!(st.status_t, 0.0);
        assert_eq!(st.telemetry_epoch, 1);
    }

    #[test]
    fn reopening_uart_waits_for_the_current_firmware() {
        let mut st = uart_state();
        st.clear_uart_telemetry();
        assert_eq!(st.fw_kind(), None);
        assert!(st.status.is_none());
        st.fw = Some(String::new());
        assert_eq!(st.fw_kind(), None);
        st.fw = Some("v0.6.2 superloop".into());
        assert_eq!(st.fw_kind(), Some(FwKind::Superloop));
    }

    #[test]
    fn worker_stops_simulation_without_leaving_live_samples() {
        let cfg = Config::default();
        let worker = Worker::spawn(egui::Context::default(), Arc::new(Vec::new()), &cfg);
        let finish = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while worker.busy() {
                assert!(Instant::now() < deadline, "worker did not finish the job");
                std::thread::sleep(Duration::from_millis(5));
            }
            worker.take()
        };
        worker.send(Job::ProtoSim);
        let connected = finish().state.unwrap();
        assert!(connected.firmware_is_simulated());
        assert!(connected.status.is_some());
        worker.send(Job::SimKind(FwKind::Superloop));
        assert_eq!(finish().state.unwrap().fw_kind(), Some(FwKind::Superloop));
        worker.send(Job::SimStop);
        let update = finish();
        let closed = update.state.unwrap();
        assert!(closed.proto.is_none());
        assert!(closed.fw_kind().is_none());
        assert!(closed.status.is_none());
        assert!(update.samples.is_empty());
        assert!(closed.telemetry_epoch > connected.telemetry_epoch);
    }

    #[test]
    fn swd_only_uses_live_diagnostics() {
        let mut st = uart_state();
        st.proto = None;
        st.swd = Some("ST-Link (OpenOCD)".into());
        st.diag = Some(Diag { magic: crate::core::DIAG_MAGIC, fw_kind: FwKind::Embassy, ..Default::default() });
        assert_eq!(st.fw_kind(), Some(FwKind::Embassy));
        st.swd = None;
        assert_eq!(st.fw_kind(), None);
    }

    #[test]
    fn sim_badge_uses_the_active_diagnostic_source_not_the_log_port() {
        let mut st = uart_state();
        st.log = Some("виртуальная плата".into());
        assert!(!st.firmware_is_simulated());
        st.proto = Some("виртуальная плата".into());
        assert!(st.firmware_is_simulated());
        st.proto = None;
        st.clear_uart_telemetry();
        assert_eq!(st.fw_kind(), None);
        assert!(!st.firmware_is_simulated());
    }
}

fn cmd_timed_out(e: &str) -> bool {
    let l = e.to_lowercase();
    l.contains("timed out") || l.contains("timeout") || l.contains("semaphore") || l.contains("таймаут") || l.contains("истекл")
}

fn ctl_fail(cmd: &str, err: &str) -> String {
    let what = match cmd {
        "resume" => "Не удалось продолжить",
        "halt" => "Не удалось остановить ядро",
        _ => "Команда отладки не прошла",
    };
    format!("{what}: {err}")
}

fn file_stamp(p: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).ok()?.modified().ok()
}

fn mtime(p: &std::path::Path) -> Option<u64> {
    let t = file_stamp(p)?;
    t.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Newest modification time of the firmware sources: Core/ (.c .h .s),
/// the Makefile and linker scripts in the project root.
fn newest_source(project: &std::path::Path) -> Option<std::time::SystemTime> {
    fn walk(d: &std::path::Path, depth: u32, best: &mut Option<std::time::SystemTime>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if depth < 4 {
                    walk(&p, depth + 1, best);
                }
            } else if matches!(p.extension().and_then(|x| x.to_str()), Some("c" | "h" | "s" | "S")) {
                *best = (*best).max(file_stamp(&p));
            }
        }
    }
    let mut best = None;
    walk(&project.join("Core"), 0, &mut best);
    if let Ok(rd) = std::fs::read_dir(project) {
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "Makefile" || name.ends_with(".ld") {
                best = best.max(file_stamp(&p));
            }
        }
    }
    best
}

/// "main a1b2c3d +изм." (uncommitted changes to tracked files), empty outside git.
fn git_state(dir: &std::path::Path) -> String {
    let git = |args: &[&str]| -> Option<String> {
        let mut c = Command::new(config::find_tool(if cfg!(windows) { "git.exe" } else { "git" }));
        c.arg("-C").arg(dir).args(args).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        let o = c.output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let Some(head) = git(&["log", "-1", "--format=%h"]) else { return String::new() };
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    format!("{branch} {head}{}", if dirty { " +изм." } else { "" })
}

#[cfg(all(test, target_os = "macos"))]
mod black_build_tests {
    use super::*;
    use crate::core::{boards::BoardId, FwKind};

    #[test]
    fn mac_finder_embassy_includes_rustup_preserves_custom_toolchain() {
        let custom = "/tmp/Arm Tools/bin";
        let cmd = Eng::shell("make -j8 VARIANT=embassy", "/tmp/Black Pill", custom);
        let path = cmd.get_envs().find(|(k, _)| *k == "PATH").unwrap().1.unwrap();
        let dirs: Vec<_> = std::env::split_paths(path).collect();
        assert_eq!(dirs[0], PathBuf::from(custom));
        assert!(dirs.iter().any(|d| d == &PathBuf::from("/opt/homebrew/bin")));
        assert_eq!(cmd.get_current_dir(), Some(std::path::Path::new("/tmp/Black Pill")));
    }

    #[test]
    #[ignore = "set F411_TEST_ROOT to a trusted, isolated F411CE checkout; builds only, no hardware"]
    fn black_real_variants_from_finder_path() {
        let dir = std::env::var("F411_TEST_ROOT").unwrap();
        let mut cfg = Config { board: BoardId::BlackPill, project_dir: dir.clone(), build_cmd: "make -j6".into(), ..Config::default() };
        assert_eq!(crate::core::config::board_of(std::path::Path::new(&dir)), Some(cfg.board));
        assert_eq!(cfg.firmware_profile(), FirmwareProfile::PrimGpt);
        assert!(cfg.has_variants() && cfg.has_embassy());
        for (kind, subdir) in [(FwKind::Superloop, "superloop"), (FwKind::Embassy, "embassy"), (FwKind::Rtos, "")] {
            let (cmd, rel) = cfg.kind_build(kind);
            cfg.build_cmd = cmd.clone();
            cfg.projects.entry(dir.clone()).or_default().elf = rel;
            assert_eq!(cfg.build_kind(), kind);
            let mut build = Eng::shell(&cmd, &dir, "");
            let out = build.env("CARGO_NET_OFFLINE", "true").output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let path = cfg.elf_override().unwrap_or_else(|| {
                elf::discover(std::path::Path::new(&dir), Some(cfg.board.profile().elf)).unwrap().unwrap()
            });
            assert_eq!(path, PathBuf::from(&dir).join("build").join(subdir).join("primGPT_F411.elf"));
            let parsed = elf::Elf::load(&path).unwrap();
            assert!(!parsed.flash_image.is_empty());
            println!("{cmd} -> {}", path.display());
        }
    }
}

#[cfg(test)]
mod signed_hardware_tests {
    use super::*;
    use crate::fwtrust::OnBoard;

    /// Writes a verified F411 package into the Black Pill on the ST-Link and checks it back.
    /// `F411_SIGNED_PACKAGE=<dir> F411_SIGNED_PUBLIC=<key.sec1> cargo test -- --ignored signed_package_on_black_pill`
    #[test]
    #[ignore = "writes Flash of the Black Pill on the ST-Link"]
    fn signed_package_on_black_pill() {
        let board = boards::BoardId::BlackPill;
        boards::set(board);
        let pkg = std::env::var("F411_SIGNED_PACKAGE").expect("F411_SIGNED_PACKAGE");
        let key = std::env::var("F411_SIGNED_PUBLIC").expect("F411_SIGNED_PUBLIC");
        let v = crate::firmware_pilot::verify(std::path::Path::new(&pkg), std::path::Path::new(&key), board).unwrap();
        let cfg = Config { board, ..Config::default() };
        let worker = Worker::spawn(egui::Context::default(), Arc::new(Vec::new()), &cfg);
        let run = |job: Job| {
            worker.send(job);
            let deadline = Instant::now() + Duration::from_secs(60);
            while worker.busy() {
                assert!(Instant::now() < deadline, "worker did not finish the job");
                std::thread::sleep(Duration::from_millis(20));
            }
            let u = worker.take();
            for (_, t) in &u.toasts {
                eprintln!("toast: {t}");
            }
            u.state
        };
        run(Job::Board(Arc::new(Vec::new()), Box::new(cfg.clone())));
        let st = run(Job::SwdOpen(cfg.ocd.clone())).expect("state after SWD open");
        assert_eq!(st.idcode.and_then(boards::by_idcode), Some(board), "Black Pill not on the ST-Link");
        let img = |image: Arc<[u8]>| SignedImage { board, base: v.base(), image, evidence: v.evidence(), version: v.version().into() };
        let check = |st: Option<State>| st.and_then(|s| s.signed_check).map(|c| c.on_board).expect("no signed check");

        let before = check(run(Job::VerifySigned(img(v.image()))));
        eprintln!("before: {before:?}");
        assert!(!matches!(before, OnBoard::Unread(_)));

        let after = check(run(Job::FlashSigned(img(v.image()))));
        assert_eq!(after, OnBoard::Genuine { bytes: v.image().len() });

        assert_eq!(check(run(Job::VerifySigned(img(v.image())))), OnBoard::Genuine { bytes: v.image().len() });

        let mut other = v.image().to_vec();
        let at = other.len() - 3;
        other[at] ^= 0x5a;
        assert_eq!(check(run(Job::VerifySigned(img(other.into())))), OnBoard::Other { at: v.base() + at as u32 });
        run(Job::SwdClose);
    }
}
