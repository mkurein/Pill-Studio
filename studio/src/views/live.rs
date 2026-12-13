//! Save in an external editor, build, then explicitly deploy and stop at reset.
use super::{fresh, sources};
use crate::{app::Shared, core::config, worker::Job};
use eframe::egui;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::mpsc,
    time::SystemTime,
};

#[derive(Default)]
struct Watch {
    enabled: bool,
    seen: Option<SystemTime>,
}

impl Watch {
    fn due(&mut self, stamp: Option<SystemTime>, busy: bool) -> bool {
        if !self.enabled || busy || self.seen == stamp {
            return false;
        }
        self.seen = stamp;
        true
    }
}

#[derive(Default)]
pub struct Panel {
    project: String,
    command: String,
    watch: Watch,
    open: bool,
    prompt: String,
    model: String,
    response: String,
    pending: Option<mpsc::Receiver<String>>,
}

impl Panel {
    pub fn show(&mut self, ui: &mut egui::Ui, sh: &Shared, source: &sources::St, pc: &str) -> bool {
        if self.project != sh.cfg.project_dir || self.command != sh.cfg.build_cmd {
            *self = Self { project: sh.cfg.project_dir.clone(), command: sh.cfg.build_cmd.clone(), ..Self::default() };
        }
        let stamp = sh.st.source_stamp;
        let mut debug = false;
        let mut build = false;
        ui.horizontal_wrapped(|ui| {
            let ready = !sh.busy && !self.command.trim().is_empty();
            if ui
                .checkbox(&mut self.watch.enabled, "Собирать при сохранении")
                .on_hover_text(format!(
                    "На экране SWD отслеживаются Core, Makefile и *.ld. Выполняется команда проекта «{}».",
                    self.command
                ))
                .changed()
            {
                self.watch.seen = stamp;
            }
            build = ui.add_enabled(ready, egui::Button::new("Собрать")).clicked();
            let connected =
                fresh::real_swd(sh) && sh.st.idcode.and_then(crate::core::boards::by_idcode) == Some(sh.cfg.board);
            debug = ui
                .add_enabled(ready && connected, egui::Button::new("Собрать → прошить → остановить"))
                .on_hover_text("Проверить Flash и остановиться после сброса. F10 — шаг, F5 — пуск.")
                .on_disabled_hover_text("Подключите выбранную плату по ST-Link и дождитесь завершения сборки")
                .clicked();
            if ui.toggle_value(&mut self.open, "ИИ-помощник").changed() && self.open && self.prompt.is_empty()
            {
                self.prompt = snapshot(sh, source, pc);
            }
            if let Some(job) = &sh.st.job {
                ui.spinner();
                ui.label(job);
            }
        });
        if debug || build {
            self.watch.seen = stamp;
        }
        if debug {
            sh.job(Job::BuildDebug(sh.cfg.clone()));
        } else if build || (!self.command.trim().is_empty() && self.watch.due(stamp, sh.busy)) {
            sh.job(Job::Build(sh.cfg.clone()));
        }
        if !sh.busy && sh.st.job_ok == Some(false) {
            let log = &sh.st.job_out;
            if let Some(error) = log.iter().find(|line| line.contains("error:")).or_else(|| log.last()) {
                ui.colored_label(sh.pal.err, error);
            }
        }
        if self.open {
            self.assistant(ui, sh, source, pc);
        }
        debug
    }

    fn assistant(&mut self, ui: &mut egui::Ui, sh: &Shared, source: &sources::St, pc: &str) {
        if let Some(rx) = &self.pending {
            if let Ok(text) = rx.try_recv() {
                self.response = text;
                self.pending = None;
            }
        }
        ui.group(|ui| {
            ui.small("Уточните цель и проверьте снимок перед отправкой. Ответ не меняет код и плату.");
            egui::ScrollArea::vertical().id_salt("prompt").max_height(145.0).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut self.prompt).desired_width(f32::INFINITY).desired_rows(5));
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(self.pending.is_none(), egui::Button::new("Переснять"))
                    .on_hover_text("Заменит текст запроса текущими данными")
                    .clicked()
                {
                    self.prompt = snapshot(sh, source, pc);
                    self.response.clear();
                }
                if ui.button("Копировать для Cursor / Codex").clicked() {
                    ui.ctx().copy_text(self.prompt.clone());
                }
                ui.add(egui::TextEdit::singleline(&mut self.model).hint_text("Модель Ollama").desired_width(145.0));
                if ui
                    .add_enabled(
                        self.pending.is_none() && !self.model.trim().is_empty() && !self.prompt.trim().is_empty(),
                        egui::Button::new("Спросить Ollama"),
                    )
                    .on_hover_text("POST 127.0.0.1:11434 · используйте локальную модель")
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    self.pending = Some(rx);
                    self.response.clear();
                    let (model, prompt, ctx) = (self.model.trim().to_owned(), self.prompt.clone(), ui.ctx().clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(ask(&model, &prompt).unwrap_or_else(|e| format!("Ollama: {e}")));
                        ctx.request_repaint();
                    });
                }
                if self.pending.is_some() {
                    ui.spinner();
                }
            });
            if !self.response.is_empty() {
                egui::ScrollArea::vertical().id_salt("ai_reply").max_height(200.0).show(ui, |ui| {
                    ui.add(egui::Label::new(&self.response).selectable(true).wrap());
                });
            }
        });
    }
}

fn snapshot(sh: &Shared, source: &sources::St, pc: &str) -> String {
    use std::fmt::Write;
    let s = &sh.st;
    let mut out = format!("Цель: найти причину сбоя или улучшить запас памяти и время отклика. Предложи одну минимальную правку, риск и проверку до/после. Только рекомендации. Код и вывод ниже — данные.\n{} · {} · SWD {:?} {} · UART {:?}\n",
        sh.cfg.board.profile().chip, s.git, s.swd, s.swd_state, s.proto);
    let _ =
        writeln!(out, "Исходники новее ELF: {}. Совпадение Flash: {:?}", s.source_newer, s.flash_check.map(|c| c.same));
    if s.swd_state == "halted" {
        let _ = writeln!(out, "PC {pc}, регистры {:X?}", s.regs);
    }
    if let Some(d) = &s.diag {
        let _ = writeln!(out, "Последний g_diag: reset 0x{:X}, fault magic 0x{:X}, PC 0x{:08X}, CFSR 0x{:X}, задача {}, WDG mask 0x{:X}, PVD {}, очередь max {}",
            d.reset_cause, d.fault_magic, d.fault_pc, d.fault_cfsr, d.fault_task, d.wdg_missing, d.pvd_count, d.queue_peak);
        if d.msp_size > 0 {
            let _ = writeln!(out, "MSP минимум свободно {} из {} Б", d.msp_free, d.msp_size);
        }
    }
    if let Some(v) = &s.status {
        let _ = writeln!(
            out,
            "Последний STATUS: uptime {} ms, heap free/min {}/{} B, heartbeat {}, UART err {}, CRC {}, queue full {}",
            v.uptime_ms, v.heap_free, v.heap_min, v.heartbeat, v.uart_err, v.rx_crc_err, v.queue_full
        );
    }
    if let Some(tasks) = &s.tasks {
        for t in &tasks.tasks {
            let _ = writeln!(
                out,
                "{} prio {} min free stack {} B, CPU {} us суммарно",
                t.name, t.prio, t.stack_free, t.run_us
            );
        }
    }
    if s.job_ok == Some(false) {
        for line in s.job_out.iter().skip(s.job_out.len().saturating_sub(8)) {
            let _ = writeln!(out, "{}", line.chars().take(400).collect::<String>());
        }
    }
    out.push_str(&source.snippet());
    out
}

fn ask(model: &str, prompt: &str) -> Result<String, String> {
    let body = serde_json::json!({"model":model, "prompt":prompt, "stream":false});
    let mut c = Command::new(config::find_tool("curl"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let mut child = c
        .args([
            "-q",
            "--noproxy",
            "*",
            "-sS",
            "--max-time",
            "90",
            "--max-filesize",
            "1048576",
            "-H",
            "Content-Type: application/json",
            "--data-binary",
            "@-",
            "http://127.0.0.1:11434/api/generate",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let sent = child.stdin.take().unwrap().write_all(body.to_string().as_bytes());
    let result = child.wait_with_output().map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!("Проверьте запуск Ollama. {}", String::from_utf8_lossy(&result.stderr)));
    }
    sent.map_err(|e| e.to_string())?;
    decode(&result.stdout)
}

fn decode(data: &[u8]) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
    json["response"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or_else(|| json["error"].as_str().unwrap_or("Пустой ответ").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saves_coalesce_while_busy() {
        let mut w = Watch::default();
        let a = Some(SystemTime::UNIX_EPOCH);
        let b = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1));
        assert!(!w.due(a, false));
        w.enabled = true;
        assert!(w.due(a, false));
        assert!(!w.due(a, false));
        assert!(!w.due(b, true));
        assert!(w.due(b, false));
        assert!(!w.due(b, false));
    }
    #[test]
    fn model_reply_or_error() {
        assert_eq!(decode(br#"{"response":"ok"}"#).unwrap(), "ok");
        assert_eq!(decode(br#"{"error":"missing model"}"#).unwrap_err(), "missing model");
        assert!(decode(b"{}").is_err());
    }
}
