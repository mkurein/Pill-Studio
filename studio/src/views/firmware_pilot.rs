//! «Подлинность ПО»: проверка подписанного пакета, прошивка только проверенных байт и сверка Flash
//! платы с подписанным образом. Итог показан крупно и схемой: подлинное / ошибочное / не подтверждено.
use crate::core::boards::BoardId;
use crate::firmware_pilot::{self as pilot, Target};
use crate::fwtrust::{Class, Failure, VerifiedPackage};
use crate::theme::Pal;
use crate::trust_view;
use crate::worker::{Job, SignedCheck, SignedImage};
use eframe::egui::{self, RichText};
use std::{
    path::Path,
    time::{Duration, Instant},
};

type Checked = Result<VerifiedPackage, Failure>;

#[derive(Default)]
pub struct St {
    package: String,
    key: String,
    result: Option<Checked>,
    plan: Option<(u32, usize)>,
    note: Option<String>,
    watch: Option<Instant>,
    target: Option<Target>,
}

/// Связь с платой. В автономном окне её нет.
pub struct Link<'a> {
    pub swd_real: bool,
    pub check: Option<&'a SignedCheck>,
    pub send: &'a dyn Fn(Job),
}

pub struct Ctx<'a> {
    pub pal: Pal,
    pub target: Target,
    /// Строка версии из текущего UART-сеанса (со слов прошивки).
    pub device_version: Option<&'a str>,
    pub busy: bool,
    pub link: Option<Link<'a>>,
}

impl St {
    pub fn invalidate(&mut self) {
        self.result = None;
        self.plan = None;
        self.note = None;
        self.watch = None;
    }

    fn verified(&self) -> Option<&VerifiedPackage> {
        self.result.as_ref().and_then(|r| r.as_ref().ok())
    }

    fn read_selection(&self) -> Option<Checked> {
        if self.package.trim().is_empty() || self.key.trim().is_empty() {
            return None;
        }
        let board = self.target.and_then(|t| t.board)?;
        Some(pilot::verify(Path::new(self.package.trim()), Path::new(self.key.trim()), board))
    }

    fn verify(&mut self) {
        self.invalidate();
        self.result = self.read_selection();
        if self.result.is_none() {
            self.note = Some(if self.target.and_then(|t| t.board).is_none() {
                "Выберите в «Обзоре» проект своей платы.".into()
            } else {
                "Укажите каталог пакета и отдельный доверенный открытый ключ.".into()
            });
        }
        self.watch = Some(Instant::now());
    }

    /// Раз в секунду: если файлы на диске изменились, итог пересчитывается сам.
    fn recheck(&mut self) {
        let Some(old) = &self.result else { return };
        let fresh = self.read_selection();
        let same = match (old, &fresh) {
            (Ok(a), Some(Ok(b))) => a.same_artifact(b),
            (Err(a), Some(Err(b))) => a == b,
            _ => false,
        };
        if !same {
            self.plan = None;
            self.note = Some("Файлы пакета или ключа изменились на диске — итог пересчитан.".into());
            self.result = fresh;
        }
    }

    /// Заново прочитать и проверить файлы прямо сейчас и вернуть байты для записи или сверки.
    fn fresh_image(&mut self, target: Target) -> Result<SignedImage, String> {
        let v = self.verified().ok_or("Сначала проверьте пакет.")?.clone();
        let fresh = match self.read_selection() {
            Some(Ok(f)) => f,
            Some(Err(f)) => {
                self.result = Some(Err(f.clone()));
                return Err(f.ru);
            }
            None => return Err("Пути к пакету и ключу пусты.".into()),
        };
        let (base, image) = pilot::prepare(&v, &fresh, target)?;
        Ok(SignedImage {
            board: target.board.ok_or("Плата не выбрана.")?,
            base,
            image,
            evidence: v.evidence(),
            version: v.version().to_string(),
        })
    }
}

pub fn show(ui: &mut egui::Ui, state: &mut St, cx: Ctx) {
    let p = cx.pal;
    let target = cx.target;
    if state.target.is_some_and(|old| old != target) {
        state.invalidate();
    }
    state.target = Some(target);
    if let Some(last) = state.watch {
        let interval = Duration::from_secs(1);
        if last.elapsed() >= interval {
            state.watch = Some(Instant::now());
            state.recheck();
        }
        ui.ctx().request_repaint_after(interval);
    }
    let on_board = cx.link.as_ref().and_then(|l| l.check).filter(|c| state.verified().is_some_and(|v| v.evidence() == c.evidence));

    egui::ScrollArea::vertical().show(ui, |ui| {
        crate::widgets::h1(
            ui,
            &p,
            "Подлинность ПО",
            &match target.board {
                Some(b) => format!("{} ({}) · primGPT · Суперцикл · подписанный пакет v1", b.profile().board, b.profile().chip),
                None => "Выберите в «Обзоре» проект своей платы, primGPT и «Суперцикл».".into(),
            },
        );

        trust_view::help_button(ui, &p);
        ui.add_space(6.0);
        // 1. Крупный итог
        trust_view::package_banner(ui, &p, state.result.as_ref());
        if let Some(c) = on_board {
            ui.add_space(6.0);
            trust_view::board_banner(ui, &p, &c.on_board);
        }
        ui.add_space(8.0);

        // 2. Схема цепочки
        let hint = match &cx.link {
            None => "без платы",
            Some(l) if !l.swd_real => "нет ST-Link",
            Some(_) => "«Сверить»",
        };
        trust_view::chain(ui, &p, state.result.as_ref(), on_board.map(|c| &c.on_board), hint);
        ui.add_space(6.0);
        let class = match (&state.result, on_board) {
            (_, Some(c)) if c.on_board.class() != Class::Unknown => Some(c.on_board.class()),
            (Some(Ok(_)), _) => Some(Class::Genuine),
            (Some(Err(f)), _) => Some(f.verdict.class()),
            (None, _) => None,
        };
        trust_view::legend(ui, &p, class);
        if let Some(n) = &state.note {
            ui.label(RichText::new(n).color(p.warn));
        }
        ui.add_space(8.0);

        // 3. Пакет
        crate::widgets::card(ui, &p, "Пакет и ключ", |ui| {
            ui.label("Каталог пакета (manifest.json, manifest.sig, firmware.bin)");
            let changed_package = ui
                .add(egui::TextEdit::singleline(&mut state.package).desired_width(f32::INFINITY).hint_text("Вставьте полный путь к каталогу"))
                .changed();
            ui.label("Доверенный открытый ключ издателя (.sec1, 65 байт) — из отдельного источника");
            let changed_key = ui
                .add(egui::TextEdit::singleline(&mut state.key).desired_width(f32::INFINITY).hint_text("Путь к ключу, полученному не вместе с пакетом"))
                .changed();
            if changed_package || changed_key {
                state.invalidate();
            }
            crate::widgets::hint(ui, &p, "Ключ из самого пакета ничего не доказывает: подделку можно подписать её собственным ключом.");
            ui.horizontal_wrapped(|ui| {
                if crate::widgets::primary(ui, &p, "Проверить пакет").clicked() {
                    state.verify();
                }
                let ready = state.verified().is_some_and(|v| pilot::matches(v, target)) && !cx.busy;
                if ui.add_enabled(ready, egui::Button::new("Сухой прогон (без записи)")).clicked() {
                    match state.fresh_image(target) {
                        Ok(img) => state.plan = Some((img.base, img.image.len())),
                        Err(e) => state.note = Some(e),
                    }
                }
            });
            if let Some((base, len)) = state.plan.filter(|_| !cx.busy) {
                ui.label(format!("Сухой прогон: будет записан образ 0x{base:08X} + {len} Б. На устройство ничего не записано."));
            }
        });

        // 4. Плата
        crate::widgets::card(ui, &p, "Плата: прошивка и сверка", |ui| {
            let Some(link) = &cx.link else {
                crate::widgets::hint(ui, &p, "Автономное окно: порты не открываются, прошивка и сверка платы недоступны.");
                return;
            };
            let genuine = state.verified().is_some_and(|v| pilot::matches(v, target));
            let idle = !cx.busy;
            if !link.swd_real {
                ui.label(RichText::new("Подключите ST-Link в «Обзоре», чтобы прошить пакет или сверить плату.").color(p.muted));
            } else if !genuine {
                ui.label(RichText::new("Прошить можно только пакет с итогом «ПОДЛИННОЕ ПО».").color(p.muted));
            }
            ui.horizontal_wrapped(|ui| {
                let can = genuine && idle && link.swd_real;
                if ui
                    .add_enabled(can, egui::Button::new(RichText::new("⚡ Прошить проверенный пакет").strong()))
                    .on_hover_text("Пишет только байты, прошедшие проверку (файлы перечитываются перед записью), затем читает Flash по SWD и сверяет с подписанным образом.")
                    .clicked()
                {
                    match state.fresh_image(target) {
                        Ok(img) => (link.send)(Job::FlashSigned(img)),
                        Err(e) => state.note = Some(e),
                    }
                }
                if ui
                    .add_enabled(can, egui::Button::new("Сверить плату с пакетом"))
                    .on_hover_text("Только чтение: Flash платы по SWD сравнивается с подписанным образом байт в байт.")
                    .clicked()
                {
                    match state.fresh_image(target) {
                        Ok(img) => (link.send)(Job::VerifySigned(img)),
                        Err(e) => state.note = Some(e),
                    }
                }
            });
            if cx.busy {
                ui.label("Дождитесь завершения текущего задания.");
            }
            match on_board {
                Some(c) if c.wrote => crate::widgets::hint(ui, &p, "Последняя операция: прошивка пакета и сверка по SWD."),
                Some(_) => crate::widgets::hint(ui, &p, "Последняя операция: сверка по SWD без записи."),
                None => crate::widgets::hint(ui, &p, "Flash платы с этим пакетом ещё не сверялась."),
            }
            ui.label(
                RichText::new(format!(
                    "Версия со слов платы (UART): {} — это слова прошивки, не доказательство подлинности.",
                    cx.device_version.unwrap_or("нет свежего ответа")
                ))
                .small()
                .color(p.muted),
            );
        });
        ui.add_space(4.0);
        trust_view::dev_note(ui, &p);
    });
}

/// Отдельное окно без рабочего потока, портов и настроек Studio. Тот же экран, без платы.
pub fn preview(seed_package: Option<String>, seed_key: Option<String>) -> eframe::Result {
    struct Preview(St, BoardId, Pal, Option<(std::path::PathBuf, u32)>);
    impl eframe::App for Preview {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            // APP_SHOTS=<dir>: check the seeded package, save one screenshot and close (visual check).
            if let Some((dir, frames)) = &mut self.3 {
                *frames += 1;
                if *frames == 2 {
                    self.0.verify();
                    if std::env::var_os("APP_SHOTS_HELP").is_some() {
                        ctx.data_mut(|d| d.insert_temp(egui::Id::new("fwtrust_help_open"), true));
                    }
                }
                let shot = ctx.input(|i| i.raw.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                }));
                if let Some(img) = shot {
                    let _ = crate::shots::write_bmp(&dir.join(format!("trust_{:?}.bmp", self.1)), &img);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else if *frames == 30 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
                }
                ctx.request_repaint();
            }
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Ожидаемая плата:");
                    for board in BoardId::ALL {
                        ui.selectable_value(&mut self.1, board, board.profile().board);
                    }
                });
                let target = Target { board: Some(self.1), primgpt: true, superloop: true };
                show(ui, &mut self.0, Ctx { pal: self.2, target, device_version: None, busy: false, link: None });
            });
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([900.0, 760.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Pill Studio · подлинность ПО",
        options,
        Box::new(move |cc| {
            crate::theme::install_fonts(&cc.egui_ctx);
            let pal = Pal::get(true);
            crate::theme::apply(&cc.egui_ctx, &pal);
            let board = if std::env::var("APP_SHOTS_BOARD").is_ok_and(|b| b == "black") { BoardId::BlackPill } else { BoardId::BluePill };
            let shots = std::env::var_os("APP_SHOTS").map(|d| (std::path::PathBuf::from(d), 0));
            Ok(Box::new(Preview(
                St { package: seed_package.unwrap_or_default(), key: seed_key.unwrap_or_default(), ..St::default() },
                board,
                pal,
                shots,
            )))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const TARGET: Target = Target { board: Some(BoardId::BluePill), primgpt: true, superloop: true };

    fn draw(s: &mut St, target: Target, link: Option<Link>) {
        let ctx = egui::Context::default();
        let mut link = Some(link);
        let out = ctx.run(Default::default(), |ctx| {
            let link = link.take().flatten();
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, s, Ctx { pal: Pal::get(false), target, device_version: None, busy: false, link })
            });
        });
        assert!(!out.shapes.is_empty());
    }

    #[test]
    fn empty_panel_renders_with_and_without_board() {
        let mut s = St::default();
        draw(&mut s, TARGET, None);
        let send = |_: Job| panic!("no job without a verified package");
        draw(&mut s, TARGET, Some(Link { swd_real: true, check: None, send: &send }));
        assert!(s.plan.is_none() && s.result.is_none());
    }

    #[test]
    fn missing_paths_explain_instead_of_verdict() {
        let mut s = St { target: Some(TARGET), ..St::default() };
        s.verify();
        assert!(s.result.is_none() && s.note.is_some());
        s.package = "/nonexistent/pkg".into();
        s.key = "/nonexistent/key.sec1".into();
        s.verify();
        assert!(matches!(&s.result, Some(Err(f)) if f.verdict == crate::fwtrust::Verdict::Input));
        assert!(s.fresh_image(TARGET).is_err());
    }

    #[test]
    fn target_change_drops_the_verdict() {
        let mut s = St { target: Some(TARGET), package: "/x".into(), key: "/y".into(), ..St::default() };
        s.verify();
        assert!(s.result.is_some());
        draw(&mut s, Target { superloop: false, ..TARGET }, None);
        assert!(s.result.is_none());
    }

    #[test]
    #[ignore = "requires a separately provisioned package: F103_PILOT_PACKAGE / F103_PILOT_PUBLIC"]
    fn real_fixture_is_genuine_and_plans_its_extent() {
        let mut s = St {
            target: Some(TARGET),
            package: std::env::var("F103_PILOT_PACKAGE").expect("set local fixture path"),
            key: std::env::var("F103_PILOT_PUBLIC").expect("set trusted public key path"),
            ..St::default()
        };
        s.verify();
        assert!(s.verified().is_some(), "{:?}", s.result.as_ref().and_then(|r| r.as_ref().err()));
        let img = s.fresh_image(TARGET).unwrap();
        let size = std::fs::metadata(Path::new(&s.package).join("firmware.bin")).unwrap().len() as usize;
        assert_eq!((img.base, img.image.len()), (0x0800_0000, size));
        draw(&mut s, Target { board: Some(BoardId::BlackPill), ..TARGET }, None);
        assert!(s.result.is_none());
    }
}
