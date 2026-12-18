//! «Правка кода»: find a place in the firmware, open it in your editor (Zed,
//! VS Code, Cursor, TextEdit/Notepad or your own command), save there, then
//! build, flash and check the board from here. Quick numbers are the
//! `// studio:` lines of the tunables file (`core::tunables`).

use crate::app::{Act, Shared, View};
use crate::core::tunables::{self, Tunable};
use crate::core::FwKind;
use crate::widgets::*;
use crate::worker::Job;
use eframe::egui::{self, RichText};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct St {
    key: Option<(PathBuf, FwKind)>,
    loaded: Option<Instant>,
    items: Vec<Tunable>,
    committed: HashMap<String, i64>,
    edit: HashMap<String, i64>,
    error: Option<String>,
    note: Option<String>,
    /// «Сохранить, собрать и прошить» was pressed: measure once the flash is done.
    after_flash: Option<u8>,
    /// Waiting for a measurement newer than this `Blink::seq`.
    waiting: Option<u64>,
    /// Replaces `note` when that measurement arrives.
    note_after: Option<String>,
    source: super::sources::St,
    /// Files changed against git (`git status --porcelain`), refreshed with the tunables.
    changed: Vec<String>,
    /// Build and flash by itself when a source file is saved.
    auto_flash: bool,
    /// Sources stamp already built automatically, and when the stamp last moved.
    auto_done: Option<u64>,
    seen_src: Option<(u64, Instant)>,
}

const MEASURE_MS: u64 = 4000;

fn reload(st: &mut St, dir: &Path, kind: FwKind) {
    st.key = Some((dir.to_path_buf(), kind));
    st.loaded = Some(Instant::now());
    match tunables::load(dir, kind) {
        Ok(items) => {
            for t in &items {
                // keep a value being edited; take the file's value otherwise
                let file_changed = st.items.iter().find(|o| o.name == t.name).is_none_or(|o| o.value != t.value);
                if file_changed || !st.edit.contains_key(&t.name) {
                    st.edit.insert(t.name.clone(), t.value);
                }
            }
            st.items = items;
            st.error = None;
        }
        Err(e) => {
            st.items.clear();
            st.error = Some(e);
        }
    }
    st.committed = tunables::committed(dir, kind);
    st.changed = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.contains("build/")).map(|l| l.get(3..).unwrap_or(l).to_string()).collect())
        .unwrap_or_default();
}

fn build_flash(sh: &Shared, st: &mut St) {
    sh.job(Job::BuildFlash(sh.cfg.clone()));
    st.after_flash = Some(0);
    st.note = None;
}

fn measure(sh: &Shared, st: &mut St) {
    st.waiting = Some(sh.st.blink.as_ref().map_or(0, |b| b.seq));
    sh.job(Job::MeasureBlink(MEASURE_MS));
}

pub fn show(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let dir = PathBuf::from(&sh.cfg.project_dir);
    let kind = sh.cfg.build_kind();
    if st.key.as_ref() != Some(&(dir.clone(), kind)) || st.loaded.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
        reload(st, &dir, kind);
    }
    let real_swd = super::fresh::real_swd(sh);
    let idle = !sh.busy && sh.st.job.is_none();

    // a flash started here has finished: check the board right away
    if let Some(stage) = st.after_flash {
        if stage == 0 && sh.st.job.is_some() {
            st.after_flash = Some(1);
        } else if stage == 1 && sh.st.job.is_none() && !sh.busy {
            st.after_flash = None;
            if sh.st.job_ok == Some(true) && real_swd {
                st.note = Some("Прошито. Замеряю мигание PC13 на плате…".into());
                st.note_after = Some("Замер сделан сразу после прошивки.".into());
                measure(sh, st);
            } else {
                st.note = Some("Сборка или прошивка не удалась — смотрите «Вывод операции» на «Обзоре».".into());
            }
        }
    }
    if st.waiting.is_some_and(|w| sh.st.blink.as_ref().is_some_and(|b| b.seq > w)) {
        st.waiting = None;
        st.note = st.note_after.take();
    }
    // «собирать и прошивать при сохранении»: wait until saving settles (1.5 s)
    if let Some(src) = sh.st.src_mtime {
        if st.seen_src.is_none_or(|(s, _)| s != src) {
            st.seen_src = Some((src, Instant::now()));
        }
        let settled = st.seen_src.is_some_and(|(_, t)| t.elapsed() > Duration::from_millis(1500));
        if st.auto_flash && sh.st.source_newer && settled && idle && st.after_flash.is_none() && st.auto_done != Some(src) {
            st.auto_done = Some(src);
            build_flash(sh, st);
        }
        if st.auto_flash && sh.st.source_newer && !settled {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }
    st.source.update(ui.ctx(), sh, None);

    egui::ScrollArea::vertical().show(ui, |ui| {
        h1(
            ui,
            &p,
            "Правка кода",
            "найти место → открыть в своём редакторе → поправить и сохранить → собрать и прошить отсюда → проверить на плате · прошивка остаётся во Flash после сброса и выключения питания",
        );
        steps(ui, sh, st);
        ui.add_space(8.0);

        card(ui, &p, "Редактор", |ui| {
            ui.set_min_width(ui.available_width());
            let mut c = sh.cfg.clone();
            if super::settings::editor_picker(ui, &p, &mut c.editor_kind, &mut c.editor_cmd) {
                sh.act(Act::SaveCfg(Box::new(c.clone())));
            }
            super::settings::editor_status(ui, &p, &c);
        });
        ui.add_space(10.0);

        let editor = sh.cfg.editor_launcher().map_or("редакторе".to_string(), |e| e.kind.label().to_string());
        card(ui, &p, "1 · Найти место и открыть в редакторе", |ui| {
            ui.set_min_width(ui.available_width());
            hint(
                ui,
                &p,
                &format!("Слева — файлы проекта и функции (⌘P — файл, ⌘⇧O — функция). Щёлкните строку и нажмите «Править в {editor}» или дважды щёлкните строку: файл откроется в редакторе на этой строке. Правьте и сохраняйте там."),
            );
            ui.add_space(4.0);
            super::sources::show(ui, sh, &mut st.source);
        });
        ui.add_space(10.0);

        card(ui, &p, "2 · Собрать и прошить", |ui| {
            ui.set_min_width(ui.available_width());
            if sh.st.source_newer {
                ui.label(RichText::new("Вы сохранили изменения: исходники новее прошивки на плате.").strong().color(p.warn));
            } else {
                hint(ui, &p, "Исходники не менялись после последней сборки.");
            }
            if !st.changed.is_empty() {
                let more = st.changed.len().saturating_sub(6);
                let list = st.changed.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
                hint(ui, &p, &format!("Изменено относительно git: {list}{}", if more > 0 { format!(" и ещё {more}") } else { String::new() }));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled_ui(idle, |ui| primary(ui, &p, "Собрать и прошить")).inner.clicked() {
                    build_flash(sh, st);
                }
                if ui.checkbox(&mut st.auto_flash, "собирать и прошивать сам, когда я сохраняю файл").changed() && st.auto_flash {
                    // only saves from now on, not edits made before the box was ticked
                    st.auto_done = sh.st.src_mtime;
                }
            });
            hint(ui, &p, &format!("Вариант «{}»: {}", kind.short(), sh.cfg.build_cmd));
            if let Some(job) = &sh.st.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(job);
                });
            } else if let Some(ok) = sh.st.job_ok {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(if ok { "Последняя операция прошла успешно" } else { "Ошибка последней операции" }).color(if ok { p.ok } else { p.err }));
                    if ui.small_button("Вывод сборки").clicked() {
                        sh.act(Act::Go(View::Overview));
                    }
                });
            }
            super::fresh::flash_status(ui, sh);
        });
        ui.add_space(10.0);

        card(ui, &p, &format!("Быстрые параметры · {}", tunables::file(kind)), |ui| {
            ui.set_min_width(ui.available_width());
            hint(ui, &p, &format!("Проект {} · вариант «{}». Студия меняет только число в строке с пометкой `// studio:`.", sh.cfg.project_dir, kind.short()));
            if let Some(e) = &st.error {
                ui.label(RichText::new(e).color(p.warn));
                para(ui, &p, "Нужна прошивка с файлом параметров (F411CE и primGPT с 0.7.1). Строка вида:\n#define LED_TOGGLE_MS 1000u  // studio: Светодиод PC13: переключать каждые | 50..5000 | мс");
                return;
            }
            if st.items.is_empty() {
                hint(ui, &p, "В файле нет строк с `// studio:`.");
            }
            let items = st.items.clone();
            for t in &items {
                ui.add_space(6.0);
                param(ui, sh, st, t, &dir, kind, idle);
            }
        });

        ui.add_space(10.0);
        card(ui, &p, "3 · Проверка на плате: мигание PC13 по SWD", |ui| {
            ui.set_min_width(ui.available_width());
            hint(ui, &p, "Студия читает регистр GPIOC→ODR несколько секунд, не останавливая программу, и считает время между переключениями светодиода.");
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled(idle && real_swd, egui::Button::new("Замерить мигание")).clicked() {
                    st.note = None;
                    st.note_after = None;
                    measure(sh, st);
                }
                if ui
                    .add_enabled(idle && real_swd, egui::Button::new("Сброс платы и замер"))
                    .on_hover_text("Перезапуск по SWD (reset run): программа стартует из Flash заново — значит, изменение сохранено в плате.")
                    .clicked()
                {
                    sh.job(Job::SwdCtl("reset run"));
                    st.note = Some("Плата перезапущена из Flash, замер…".into());
                    st.note_after = Some("Замер после перезапуска из Flash: программа с этим значением сохранена в плате и стартует так же после выключения питания.".into());
                    measure(sh, st);
                }
                if !real_swd && ui.button("Подключить ST-Link").clicked() {
                    sh.job(Job::SwdOpen(sh.cfg.ocd.clone()));
                }
            });
            if st.waiting.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("замер {} с…", MEASURE_MS / 1000));
                });
            } else if let Some(b) = &sh.st.blink {
                blink_result(ui, sh, st, b);
            }
            if let Some(n) = &st.note {
                hint(ui, &p, n);
            }
        });
    });
}

fn steps(ui: &mut egui::Ui, sh: &Shared, st: &St) {
    let p = sh.pal;
    let edited = sh.st.source_newer || !st.changed.is_empty();
    let flashed_fresh = sh.st.flash_check.as_ref().is_some_and(|c| c.same) && !super::fresh::sources_newer(sh);
    let measured = sh.st.blink.as_ref().is_some_and(|b| b.toggle_ms.is_some());
    let item = |ui: &mut egui::Ui, n: &str, text: &str, done: bool| {
        let c = if done { p.ok } else { p.muted };
        ui.label(RichText::new(format!("{} {n} {text}", if done { "✓" } else { "○" })).color(c));
    };
    ui.horizontal_wrapped(|ui| {
        item(ui, "1", "Поправить в редакторе и сохранить", edited);
        ui.label(RichText::new("→").color(p.muted));
        item(ui, "2", "Собрать и прошить", flashed_fresh);
        ui.label(RichText::new("→").color(p.muted));
        item(ui, "3", "Проверить на плате", measured);
        ui.label(RichText::new("→").color(p.muted));
        item(ui, "4", "Закоммитить в git", edited && st.changed.is_empty());
    });
}

#[allow(clippy::too_many_arguments)]
fn param(ui: &mut egui::Ui, sh: &Shared, st: &mut St, t: &Tunable, dir: &Path, kind: FwKind, idle: bool) {
    let p = sh.pal;
    let mut v = *st.edit.get(&t.name).unwrap_or(&t.value);
    ui.label(RichText::new(&t.caption).strong());
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::Slider::new(&mut v, t.min..=t.max).logarithmic(t.max / t.min.max(1) >= 20).suffix(format!(" {}", t.unit)));
        for preset in [t.min, 250, 500, 1000, 2000].into_iter().filter(|x| *x >= t.min && *x <= t.max) {
            if ui.small_button(format!("{preset}")).clicked() {
                v = preset;
            }
        }
    });
    st.edit.insert(t.name.clone(), v);
    let in_git = st.committed.get(&t.name).copied();
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{} = {} в файле", t.name, t.value)).monospace().color(p.fg2));
        if let Some(g) = in_git {
            let txt = if g == t.value { "как в git".to_string() } else { format!("в git было {g}") };
            ui.label(RichText::new(txt).small().color(if g == t.value { p.muted } else { p.warn }));
        }
        if t.name.ends_with("TOGGLE_MS") {
            hint(ui, &p, &format!("полный период мигания {} мс", 2 * v));
        }
    });
    let dirty = v != t.value;
    ui.horizontal_wrapped(|ui| {
        let save = |st: &mut St| match tunables::write(dir, kind, &t.name, v) {
            Ok(()) => {
                st.loaded = None;
                st.note = Some(format!("{}: {} → {} записано в {}", t.name, t.value, v, tunables::file(kind)));
                true
            }
            Err(e) => {
                st.note = Some(e);
                false
            }
        };
        if ui.add_enabled_ui(idle, |ui| primary(ui, &p, "Сохранить, собрать и прошить")).inner.clicked() && (!dirty || save(st)) {
            build_flash(sh, st);
        }
        if ui.add_enabled(idle && dirty, egui::Button::new("Только сохранить в код")).clicked() {
            save(st);
        }
        if let Some(g) = in_git.filter(|g| *g != v) {
            if ui.add_enabled(idle, egui::Button::new(format!("Вернуть {g} из git"))).clicked() {
                st.edit.insert(t.name.clone(), g);
            }
        }
        if ui.button("Открыть в редакторе").clicked() {
            if let Some(e) = sh.cfg.editor_launcher() {
                let path = dir.join(tunables::file(kind));
                let path = crate::core::config::display_path(&path.to_string_lossy()).into_owned();
                sh.job(Job::Edit(e, path, t.line as u32));
            }
        }
    });
    if dirty {
        ui.label(RichText::new(format!("Не сохранено: {} → {}", t.value, v)).small().color(p.warn));
    }
}

fn blink_result(ui: &mut egui::Ui, sh: &Shared, st: &St, b: &crate::worker::Blink) {
    let p = sh.pal;
    if let Some(e) = &b.error {
        ui.label(RichText::new(e).color(p.warn));
        return;
    }
    let Some(ms) = b.toggle_ms else { return };
    let want = st.items.iter().find(|t| t.name == "LED_TOGGLE_MS").map(|t| t.value as f64);
    let ok = want.is_some_and(|w| (ms - w).abs() <= (w * 0.1).max(30.0));
    let color = match want {
        Some(_) if ok => p.ok,
        Some(_) => p.warn,
        None => p.fg,
    };
    ui.label(RichText::new(format!("PC13 переключается каждые ≈ {ms:.0} мс (период ≈ {:.0} мс)", 2.0 * ms)).strong().color(color));
    let detail = format!("{} переключений за {:.1} с, {} чтений по SWD", b.toggles, b.secs, b.samples);
    match want {
        Some(w) if ok => hint(ui, &p, &format!("Совпадает с кодом ({w:.0} мс). {detail}")),
        Some(w) => {
            ui.label(RichText::new(format!("В коде {w:.0} мс — на плате другая сборка. Нажмите «Сохранить, собрать и прошить».")).color(p.warn));
            hint(ui, &p, &detail);
        }
        None => hint(ui, &p, &detail),
    }
}
