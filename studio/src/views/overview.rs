//! Active firmware project, local build, and the physical board.

use crate::app::{Act, Shared, View};
use crate::core::boards::BoardId;
use crate::core::config::{self, FirmwareProfile};
use crate::core::FwKind;
use crate::widgets::*;
use crate::worker::Job;
use eframe::egui::{self, RichText};

/// (project dir, mtime of wiring.json, parsed file).
type WiringCache = (String, Option<std::time::SystemTime>, Option<Result<crate::core::wiring::Wiring, String>>);

#[derive(Default)]
pub struct St {
    project_path: String,
    elf_path: String,
    /// «Определять автоматически» unticked, path not loaded yet; with the project it belongs to.
    elf_manual: Option<String>,
    /// The saved path the text field was last filled from.
    elf_seen: String,
    hist_all: bool,
    /// wiring.json of the project: (project dir, mtime, parsed).
    wiring: Option<WiringCache>,
    wiring_hot: Option<usize>,
    wiring_steps: bool,
}

pub fn show(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    egui::ScrollArea::vertical().show(ui, |ui| {
        h1(ui, &p, "Обзор", "");
        card(ui, &p, "Проект прошивки", |ui| {
            ui.set_min_width(ui.available_width());
            project(ui, sh, st);
        });
        ui.add_space(10.0);
        if ui.available_width() >= 680.0 {
            ui.columns(2, |cols| {
                build(&mut cols[0], sh, st);
                board(&mut cols[1], sh);
            });
        } else {
            build(ui, sh, st);
            ui.add_space(10.0);
            board(ui, sh);
        }
        wiring_card(ui, sh, st);
        if !sh.st.job_out.is_empty() {
            ui.add_space(10.0);
            card(ui, &p, "Вывод операции", |ui| {
                egui::ScrollArea::vertical().id_salt("jobout").max_height(160.0).stick_to_bottom(true).show(ui, |ui| {
                    for line in &sh.st.job_out {
                        ui.label(RichText::new(line).monospace().small().color(p.fg2));
                    }
                });
            });
        }
        if !sh.cfg.history.is_empty() {
            ui.add_space(8.0);
            ui.collapsing("История операций", |ui| history(ui, sh, st));
        }
    });
}

fn project(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let cfg = &sh.cfg;
    let idle = !sh.busy;
    ui.horizontal_wrapped(|ui| {
        let title = if cfg.project_dir.is_empty() { "Проект не выбран".into() } else { short_name(&cfg.project_dir) };
        ui.label(RichText::new(title).size(20.0).strong().color(p.fg));
        ui.label(RichText::new(cfg.board.profile().chip).color(p.muted));
    });
    if !cfg.project_dir.is_empty() {
        let dir = config::display_path(&cfg.project_dir);
        ui.label(RichText::new(dir.as_ref()).monospace().small().color(p.fg2)).on_hover_text(dir.as_ref());
        if !sh.st.git.is_empty() {
            hint(ui, &p, &format!("Git · {}", sh.st.git));
        }
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(idle, |ui| {
            egui::ComboBox::from_id_salt("project_pick").selected_text("Недавние и соседние").show_ui(ui, |ui| {
                for r in &cfg.recent {
                    let label = format!("{} · {}", short_name(&r.dir), board_name(r.board));
                    if ui.selectable_label(r.dir == cfg.project_dir, label).on_hover_text(&r.dir).clicked() && r.dir != cfg.project_dir {
                        sh.act(Act::Project(r.dir.clone()));
                    }
                }
                for (dir, id) in config::find_projects(&cfg.project_dir) {
                    if !cfg.recent.iter().any(|r| r.dir == dir)
                        && ui.selectable_label(false, format!("{} · {}", short_name(&dir), board_name(id))).on_hover_text(&dir).clicked()
                    {
                        sh.act(Act::Project(dir));
                    }
                }
            });
            let width = (ui.available_width() - 78.0).clamp(180.0, 340.0);
            let input = ui.add(egui::TextEdit::singleline(&mut st.project_path).hint_text("Путь к папке проекта").desired_width(width));
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Открыть").clicked() || enter) && !st.project_path.trim().is_empty() {
                sh.act(Act::Project(st.project_path.trim().trim_matches('"').to_string()));
            }
        });
    });
    ui.add_space(4.0);
    if !cfg.project_dir.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Профиль прошивки").color(p.fg2));
            ui.add_enabled_ui(idle, |ui| {
                egui::ComboBox::from_id_salt("firmware_profile").selected_text(sh.profile.label()).show_ui(ui, |ui| {
                    for profile in [FirmwareProfile::Swd, FirmwareProfile::PrimGpt] {
                        if ui.selectable_label(sh.profile == profile, profile.label()).clicked() && sh.profile != profile {
                            sh.act(Act::FirmwareProfile(profile));
                        }
                    }
                });
            });
            if sh.primgpt() && ui.button("Инструменты primGPT").clicked() {
                sh.act(Act::Go(View::PrimGpt));
            }
        });
        if cfg.has_variants() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Вариант прошивки").color(p.fg2));
                let cur = cfg.build_kind();
                let emb = cfg.has_embassy();
                ui.add_enabled_ui(idle, |ui| {
                    for (want, label, hint) in [
                        (FwKind::Rtos, "FreeRTOS", "make → build/: задачи defaultTask, LedTask, Uart1Task"),
                        (FwKind::Superloop, "Суперцикл", "make VARIANT=superloop → build/superloop/: один цикл без FreeRTOS"),
                        (FwKind::Embassy, "Rust · Embassy", "make VARIANT=embassy → build/embassy/: async-задачи uart, led, sys на Embassy (embassy/, нужен cargo)"),
                    ] {
                        if want == FwKind::Embassy && !emb {
                            continue;
                        }
                        if ui.selectable_label(cur == want, label).on_hover_text(hint).clicked() && cur != want {
                            let (cmd, _) = cfg.kind_build(want);
                            let mut c = cfg.clone();
                            c.build_cmd = cmd;
                            sh.act(Act::SaveCfg(Box::new(c)));
                            // a variant's own ELF (or none chosen) → automatic: follows the variant;
                            // a path of your own stays
                            let saved = cfg.projects.get(&cfg.project_dir).map(|o| o.elf.clone()).unwrap_or_default();
                            let variant_paths = [FwKind::Rtos, FwKind::Superloop, FwKind::Embassy].map(|k| cfg.kind_build(k).1);
                            if saved.is_empty() || variant_paths.contains(&saved) {
                                sh.act(Act::ProjectElf(String::new()));
                            }
                        }
                    }
                });
                ui.label(RichText::new("ⓘ").color(p.muted)).on_hover_text(
                    "Меняет команду сборки; ELF при «Определять автоматически» берётся из папки варианта. Протокол, лог и g_diag у вариантов одинаковые; \
                     какой вариант стоит на плате, видно на экране «Исполнение».",
                );
            });
        }
    }
}

fn build(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let selected = !sh.cfg.project_dir.is_empty();
    let idle = !sh.busy;
    let ready = selected && idle && !sh.cfg.build_cmd.trim().is_empty();
    card(ui, &p, "Локальная сборка", |ui| {
        if let Some(e) = &sh.st.elf {
            let path = e.path.to_string_lossy();
            ui.label(RichText::new(short_name(&path)).monospace().strong()).on_hover_text(path.as_ref());
            if let Some(t) = sh.st.elf_mtime {
                hint(ui, &p, &format!("Собрано {}", ago(t)));
            }
            if super::fresh::sources_newer(sh) {
                ui.label(RichText::new("Исходники новее ELF. Соберите проект.").color(p.warn));
            }
        } else if let Some(error) = &sh.st.elf_error {
            ui.label(RichText::new(error).color(p.warn));
        } else if selected {
            hint(ui, &p, "ELF ещё не найден. Соберите проект или укажите файл.");
        } else {
            hint(ui, &p, "Откройте папку проекта.");
        }
        if selected {
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled_ui(ready, |ui| primary(ui, &p, "Собрать")).inner.clicked() {
                    sh.job(Job::Build(sh.cfg.clone()));
                }
                if ui.add_enabled(ready, egui::Button::new("Собрать и прошить")).clicked() {
                    sh.job(Job::BuildFlash(sh.cfg.clone()));
                }
                if ui.small_button("Команда сборки").clicked() {
                    sh.act(Act::Go(View::Settings));
                }
            });
            hint(ui, &p, &sh.cfg.build_cmd);
            if let Some(job) = &sh.st.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(job);
                });
            } else if let Some(ok) = sh.st.job_ok {
                ui.label(RichText::new(if ok { "Операция завершена" } else { "Ошибка операции" }).color(if ok { p.ok } else { p.err }));
            }
            ui.add_space(4.0);
            ui.collapsing("Путь к ELF", |ui| elf_choice(ui, sh, st, idle));
        }
    });
}

/// «Определять автоматически» as a checkbox: ticked — the studio picks the ELF of the
/// selected variant and shows it; unticked — a path of your own.
fn elf_choice(ui: &mut egui::Ui, sh: &Shared, st: &mut St, idle: bool) {
    let p = sh.pal;
    let dir = &sh.cfg.project_dir;
    let saved = sh.cfg.projects.get(dir).map(|o| o.elf.clone()).unwrap_or_default();
    if st.elf_manual.as_ref().is_some_and(|d| d != dir) {
        st.elf_manual = None;
    }
    let mut auto = saved.is_empty() && st.elf_manual.is_none();
    let current = sh.st.elf.as_ref().map(|e| {
        let path = e.path.to_string_lossy().into_owned();
        path.strip_prefix(&format!("{dir}/")).map(str::to_string).unwrap_or(path)
    });
    if ui
        .add_enabled(idle, egui::Checkbox::new(&mut auto, "Определять автоматически"))
        .on_hover_text("ELF выбранного варианта: FreeRTOS — build/…, суперцикл — build/superloop/…, Embassy — build/embassy/…")
        .changed()
    {
        if auto {
            st.elf_manual = None;
            st.elf_path.clear();
            sh.act(Act::ProjectElf(String::new()));
        } else {
            st.elf_manual = Some(dir.clone());
            st.elf_path = current.clone().unwrap_or_default();
        }
    }
    if auto {
        match &current {
            Some(path) => hint(ui, &p, &format!("Сейчас: {path} — меняется вместе с вариантом сборки")),
            None => hint(ui, &p, "ELF пока не найден: соберите проект"),
        }
        return;
    }
    if st.elf_manual.is_none() && (st.elf_path.is_empty() || st.elf_seen != saved) {
        st.elf_path.clone_from(&saved);
    }
    st.elf_seen.clone_from(&saved);
    ui.horizontal_wrapped(|ui| {
        let width = (ui.available_width() - 92.0).clamp(110.0, 420.0);
        let r = ui.add_enabled(idle, egui::TextEdit::singleline(&mut st.elf_path).hint_text("Например Release/firmware.elf").desired_width(width));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let path = st.elf_path.trim().trim_matches('"').to_string();
        let changed = path != saved;
        if (ui.add_enabled(idle && !path.is_empty() && changed, egui::Button::new("Загрузить")).clicked() || (enter && !path.is_empty()))
            && idle
        {
            st.elf_manual = None;
            sh.act(Act::ProjectElf(path));
        }
    });
    if saved.is_empty() {
        hint(ui, &p, "Свой путь относительно папки проекта или полный. Нажмите «Загрузить» или Enter.");
    } else {
        hint(ui, &p, &format!("Используется свой путь: {saved}. Чтобы вернуть выбор по варианту — включите флажок."));
    }
}

fn board(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    let idle = !sh.busy;
    let real = super::fresh::real_swd(sh);
    card(ui, &p, "Плата по SWD", |ui| {
        if real {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("ST-Link подключён").color(p.ok));
                if let Some(voltage) = &sh.st.swd_voltage {
                    hint(ui, &p, voltage);
                }
                if let Some(id) = sh.st.idcode {
                    hint(ui, &p, &format!("IDCODE 0x{id:08X}"));
                }
            });
            super::fresh::flash_status(ui, sh);
        } else {
            hint(ui, &p, "Подключите ST-Link для сверки с Flash.");
        }
        ui.add_space(5.0);
        ui.horizontal_wrapped(|ui| {
            if real {
                if ui.add_enabled(idle && sh.st.elf.is_some(), egui::Button::new("Сверить с платой")).clicked() {
                    sh.job(Job::VerifyFlash);
                }
                if ui.add_enabled(idle, egui::Button::new("Отключить")).clicked() {
                    sh.job(Job::SwdClose);
                }
            } else if ui.add_enabled(idle, egui::Button::new("Подключить ST-Link")).clicked() {
                sh.job(Job::SwdOpen(sh.cfg.ocd.clone()));
            }
            if ui.add_enabled(idle && sh.st.elf.is_some(), egui::Button::new("Прошить")).clicked() {
                sh.job(Job::Flash(sh.cfg.clone()));
            }
            if ui.button("SWD-отладка").clicked() {
                sh.act(Act::Go(View::Debug));
            }
        });
    });
}

/// «Соединение плат» when the project ships wiring.json (PLL Studio's SPI bridge does).
fn wiring_card(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    use crate::core::wiring;
    let dir = &sh.cfg.project_dir;
    let mtime = std::fs::metadata(std::path::Path::new(dir).join(wiring::FILE)).and_then(|m| m.modified()).ok();
    if st.wiring.as_ref().is_none_or(|(d, t, _)| d != dir || *t != mtime) {
        st.wiring = Some((dir.clone(), mtime, wiring::load(dir)));
        st.wiring_hot = None;
    }
    let Some((_, _, Some(w))) = &st.wiring else { return };
    let p = sh.pal;
    ui.add_space(10.0);
    match w {
        Ok(w) => {
            let w = w.clone();
            card(ui, &p, &format!("Соединение плат · {}", w.title), |ui| {
                ui.set_min_width(ui.available_width());
                super::wiring::show(ui, &p, &w, &mut st.wiring_hot, &mut st.wiring_steps);
            });
        }
        Err(e) => {
            card(ui, &p, "Соединение плат", |ui| {
                ui.label(RichText::new(format!("{} не читается: {e}", wiring::FILE)).color(p.err));
            });
        }
    }
}

fn short_name(dir: &str) -> String {
    std::path::Path::new(dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.to_string())
}

fn board_name(b: BoardId) -> &'static str {
    b.profile().board
}

/// "только что", "12 мин", "3 ч", "2 дн".
pub(super) fn ago(t: u64) -> String {
    if t == 0 {
        return String::new();
    }
    let d = config::now_secs().saturating_sub(t);
    match d {
        0..=59 => "только что".into(),
        60..=3599 => format!("{} мин назад", d / 60),
        3600..=86_399 => format!("{} ч назад", d / 3600),
        _ => format!("{} дн назад", d / 86_400),
    }
}

/// Saved runs: when, which project, what, result, how long, git state.
fn history(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let cfg = &sh.cfg;
    ui.horizontal(|ui| {
        ui.checkbox(&mut st.hist_all, "все проекты");
        if !cfg.history.is_empty() && ui.small_button("Очистить").clicked() {
            let mut c = cfg.clone();
            c.history.clear();
            sh.act(Act::SaveCfg(Box::new(c)));
        }
    });
    let rows: Vec<&config::Run> = cfg.history.iter().rev().filter(|r| st.hist_all || r.dir == cfg.project_dir).take(20).collect();
    if rows.is_empty() {
        hint(ui, &p, "Здесь появятся сборки, прошивки и автотесты: когда, какой проект, результат и коммит.");
        return;
    }
    egui::ScrollArea::vertical().id_salt("hist").max_height(240.0).show(ui, |ui| {
        egui::Grid::new("hist_grid").num_columns(5).striped(true).spacing([10.0, 3.0]).show(ui, |ui| {
            for r in rows {
                ui.label(RichText::new(ago(r.t)).small().color(p.muted));
                if st.hist_all {
                    let name = format!("{} · {}", short_name(&r.dir), board_name(r.board));
                    if r.dir != cfg.project_dir {
                        if ui.small_button(name).on_hover_text(format!("{}\nсделать активным", r.dir)).clicked() {
                            sh.act(Act::Project(r.dir.clone()));
                        }
                    } else {
                        ui.label(RichText::new(name).small());
                    }
                } else {
                    ui.label("");
                }
                ui.label(RichText::new(&r.what).small());
                ui.label(RichText::new(if r.ok { "✓" } else { "✗" }).color(if r.ok { p.ok } else { p.err }).strong());
                ui.label(RichText::new(format!("{:.1} с  {}", r.secs, r.git)).small().monospace().color(p.fg2));
                ui.end_row();
            }
        });
    });
}
