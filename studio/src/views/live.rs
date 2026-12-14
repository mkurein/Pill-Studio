//! Save in an external editor, build, then explicitly deploy and stop at reset.
use super::{fresh, sources};
use crate::{
    app::{Act, Shared},
    worker::Job,
};
use eframe::egui;
use std::time::SystemTime;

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
}

impl Panel {
    /// The AI assistant is one window for the whole studio (top bar); here it
    /// opens with the selected source lines in the snapshot.
    pub fn show(&mut self, ui: &mut egui::Ui, sh: &Shared, _source: &sources::St, _pc: &str) -> bool {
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
            if ui.button("✦ ИИ-помощник").on_hover_text("Снимок с выбранными строками исходника").clicked() {
                sh.act(Act::Assistant);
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
        debug
    }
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
}
