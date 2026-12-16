//! Read-only pilot view. It can describe a plan but cannot start a hardware job.
use crate::core::boards::BoardId;
use crate::firmware_pilot::{verify_package, Target, VerifiedPackage};
use eframe::egui::{self, RichText};
use std::{path::Path, time::{Duration, Instant}};

#[derive(Default)]
pub struct St {
    package: String,
    key: String,
    verified: Option<VerifiedPackage>,
    reason: Option<String>,
    plan: Option<(u32, usize)>,
    watch: Option<Instant>,
    target: Option<Target>,
}

impl St {
    pub fn invalidate(&mut self) {
        self.verified = None;
        self.plan = None;
        self.reason = None;
        self.watch = None;
    }

    fn read_selection(&self) -> Result<VerifiedPackage, String> {
        if self.package.trim().is_empty() || self.key.trim().is_empty() {
            return Err("Укажите каталог пакета и отдельный доверенный открытый ключ.".into());
        }
        let board = self.target.and_then(|t| t.board).ok_or("Плата не соответствует выбранному проекту.")?;
        verify_package(Path::new(self.package.trim()), Path::new(self.key.trim()), board)
    }

    fn fail(&mut self, reason: String) {
        self.invalidate();
        self.reason = Some(reason);
    }

    fn verify(&mut self) {
        self.invalidate();
        match self.read_selection() {
            Ok(verified) => {
                self.verified = Some(verified);
                self.watch = Some(Instant::now());
            }
            Err(e) => self.fail(e),
        }
    }

    fn check_paths(&mut self) {
        let Some(verified) = &self.verified else { return };
        match self.read_selection() {
            Ok(fresh) if verified.same_artifact(&fresh) => {}
            Ok(_) => self.fail("Пакет или ключ изменились. Проверьте их заново.".into()),
            Err(e) => self.fail(format!("Выбранные файлы больше не подтверждены: {e}")),
        }
    }

    fn preflight(&mut self, target: Target, busy: bool) {
        self.plan = None;
        if !target.compatible() || busy {
            return;
        }
        let result = (|| {
            let verified = self.verified.as_ref().ok_or("Сначала проверьте пакет.")?;
            // Recheck *this instant*, even when periodic GUI validation is not due.
            let fresh = self.read_selection()?;
            Ok::<_, String>(verified.prepare(&fresh, target)?.extent())
        })();
        match result {
            Ok(extent) => self.plan = Some(extent),
            Err(e) => self.fail(e),
        }
    }
}

pub fn show(ui: &mut egui::Ui, state: &mut St, target: Target, device_version: Option<&str>, busy: bool, offline: bool) {
    if state.target.is_some_and(|old| old != target) {
        state.invalidate();
    }
    state.target = Some(target);
    if let Some(last) = state.watch {
        let interval = Duration::from_secs(1);
        if last.elapsed() >= interval {
            state.watch = Some(Instant::now());
            state.check_paths();
        }
        ui.ctx().request_repaint_after(interval);
    }

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.heading("Подписанный пакет");
        if let Some(board) = target.board {
            let p = board.profile();
            ui.label(format!("Тест / разработка · {} ({}) · Superloop", p.board, p.chip));
        } else {
            ui.label("Выберите проект, соответствующий плате, в «Обзоре».");
        }
        ui.label("Пилот: только файлы и сухой прогон. Подключение и запись Flash здесь отключены.");
        if offline {
            ui.label("Автономное окно: настройки устройства и порты не открываются.");
        }
        ui.separator();
        ui.label("Каталог пакета (manifest.json, manifest.sig, firmware.bin)");
        let changed_package = ui.add(egui::TextEdit::singleline(&mut state.package).desired_width(f32::INFINITY)
            .hint_text("Вставьте полный путь к каталогу")).changed();
        ui.label("Отдельный доверенный открытый ключ (.sec1, 65 байт)");
        let changed_key = ui.add(egui::TextEdit::singleline(&mut state.key).desired_width(f32::INFINITY)
            .hint_text("Вставьте путь к ключу из доверенного источника")).changed();
        if changed_package || changed_key {
            state.invalidate();
        }
        ui.small("Не берите ключ из полученного пакета. Происхождение ключа определяет, кому вы доверяете.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Проверить подпись и образ").clicked() {
                state.verify();
            }
            if ui.add_enabled(state.verified.as_ref().is_some_and(|v| v.matches(target)) && !busy,
                              egui::Button::new("Сухой прогон")).clicked() {
                state.preflight(target, busy);
            }
        });

        ui.separator();
        if let Some(v) = &state.verified {
            ui.label(RichText::new("Подпись и образ: подтверждены для выбранного ключа").strong());
            ui.label(format!("Подписанная цель: {} · Версия: {}", v.target(), v.version()));
            ui.monospace(format!("SHA-256: {}", v.image_sha256()));
        } else if let Some(e) = &state.reason {
            ui.label(RichText::new("Подпись и образ: не подтверждены").strong());
            ui.label(e);
        } else {
            ui.label("Подпись и образ: не проверены");
        }
        ui.label("Flash по SWD: не проверена для этого пакета");
        ui.label(format!("Версия со слов платы: {}", device_version.unwrap_or("нет свежего ответа")));
        if !target.compatible() {
            ui.label("Сухой прогон недоступен: в «Обзоре» выберите проект своей платы, primGPT и «Суперцикл».");
        } else if busy {
            ui.label("Дождитесь завершения текущего задания.");
        }
        if let Some((base, len)) = state.plan.filter(|_| !busy) {
            ui.label(format!("Сухой прогон: готов образ 0x{base:08x} + {len} байт. На устройство ничего не записано."));
        }
        ui.separator();
        ui.small("Обычные «Собрать и прошить»/«Прошить ELF» в «Обзоре» — старый путь разработки. Проверка пилота их не разрешает и не блокирует.");
    });
}

/// Independent window for the pilot: never creates the usual App, Worker,
/// port inventory or persistent settings. Same view as the Studio section.
pub fn preview(seed_package: Option<String>, seed_key: Option<String>) -> eframe::Result {
    struct Preview(St, BoardId);
    impl eframe::App for Preview {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Ожидаемая плата:");
                    for board in BoardId::ALL {
                        ui.selectable_value(&mut self.1, board, board.profile().board);
                    }
                });
                show(ui, &mut self.0, Target { board: Some(self.1), primgpt: true, superloop: true }, None, false, true);
            });
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([820.0, 580.0]),
        ..Default::default()
    };
    eframe::run_native("Pill Studio · автономная проверка пакета", options, Box::new(move |cc| {
        crate::theme::install_fonts(&cc.egui_ctx);
        Ok(Box::new(Preview(St {
            package: seed_package.unwrap_or_default(),
            key: seed_key.unwrap_or_default(),
            ..St::default()
        }, BoardId::BluePill)))
    }))
}


#[cfg(test)]
mod tests {
    use super::*;
    const TARGET: Target = Target { board: Some(BoardId::BluePill), primgpt: true, superloop: true };

    #[test]
    fn render_empty_panel_offscreen_without_any_device() {
        let ctx = egui::Context::default();
        let mut s = St::default();
        let out = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut s, TARGET, None, false, true));
        });
        assert!(!out.shapes.is_empty());
        assert!(s.plan.is_none() && s.verified.is_none());
    }

    #[test]
    #[ignore = "requires a separate Black Pill package and trusted public key"]
    fn black_fixture_rejects_blue_selection_offscreen() {
        let ctx = egui::Context::default();
        let black = Target { board: Some(BoardId::BlackPill), ..TARGET };
        let mut s = St {
            package: std::env::var("F411_PILOT_PACKAGE").unwrap(),
            key: std::env::var("F411_PILOT_PUBLIC").unwrap(),
            target: Some(black),
            ..St::default()
        };
        s.verify();
        assert!(s.verified.is_some(), "{:?}", s.reason);
        s.preflight(black, false);
        assert!(s.plan.is_some());
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut s, TARGET, None, false, true));
        });
        assert!(s.plan.is_none() && s.verified.is_none());
        s.verify();
        assert!(s.verified.is_none());
    }

    #[test]
    #[ignore = "requires the separately provisioned local pilot package and public key"]
    fn real_fixture_preflight_and_target_invalidation_offscreen() {
        let ctx = egui::Context::default();
        let mut s = St {
            target: Some(TARGET),
            package: std::env::var("F103_PILOT_PACKAGE").expect("set local fixture path"),
            key: std::env::var("F103_PILOT_PUBLIC").expect("set trusted public key path"),
            ..St::default()
        };
        s.verify();
        assert!(s.verified.is_some(), "{:?}", s.reason);
        s.preflight(TARGET, true);
        assert!(s.plan.is_none());
        s.preflight(TARGET, false);
        let expected_size = std::fs::metadata(Path::new(&s.package).join("firmware.bin")).unwrap().len() as usize;
        assert_eq!(s.plan, Some((0x0800_0000, expected_size)));
        let draw = |s: &mut St, target| ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, s, target, None, false, true));
        });
        assert!(!draw(&mut s, TARGET).shapes.is_empty());
        let wrong = Target { superloop: false, ..TARGET };
        assert!(!draw(&mut s, wrong).shapes.is_empty());
        assert!(s.plan.is_none() && s.verified.is_none());
        s.target = Some(TARGET);
        s.verify();
        s.key.push_str(".missing");
        s.preflight(TARGET, false);
        assert!(s.plan.is_none() && s.verified.is_none());
    }
}
