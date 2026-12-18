//! «Правка кода»: find a place in the firmware, edit it right here or open it in your
//! editor (Zed, VS Code, Cursor, TextEdit/Notepad or your own command), save, then build
//! and flash from here — by a button or by itself on every save.

use crate::app::{Act, Shared, View};
use crate::core::editor::{self, EditorKind};
use crate::widgets::*;
use crate::worker::Job;
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct St {
    source: super::sources::St,
    /// Files changed against git, refreshed every 2 s.
    changed: Vec<String>,
    changed_at: Option<(PathBuf, Instant)>,
    /// Build and flash by itself when a source file is saved.
    auto_flash: bool,
    /// Sources stamp already built automatically, and when the stamp last moved.
    auto_done: Option<u64>,
    seen_src: Option<(u64, Instant)>,
}

fn git_changed(dir: &Path) -> Vec<String> {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| !l.contains("build/"))
                .map(|l| l.get(3..).unwrap_or(l).to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn show(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let dir = PathBuf::from(&sh.cfg.project_dir);
    if st.changed_at.as_ref().is_none_or(|(d, t)| *d != dir || t.elapsed() > Duration::from_secs(2)) {
        st.changed = git_changed(&dir);
        st.changed_at = Some((dir.clone(), Instant::now()));
    }
    let idle = !sh.busy && sh.st.job.is_none();

    // «Автосборка и прошивка при сохранении»: wait until saving settles (1.5 s)
    if let Some(src) = sh.st.src_mtime {
        if st.seen_src.is_none_or(|(s, _)| s != src) {
            st.seen_src = Some((src, Instant::now()));
        }
        let settled = st.seen_src.is_some_and(|(_, t)| t.elapsed() > Duration::from_millis(1500));
        if st.auto_flash && sh.st.source_newer && settled && idle && st.auto_done != Some(src) {
            st.auto_done = Some(src);
            sh.job(Job::BuildFlash(sh.cfg.clone()));
        }
        if st.auto_flash && sh.st.source_newer && !settled {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }
    st.source.editable = true;
    st.source.update(ui.ctx(), sh, None);

    egui::ScrollArea::vertical().show(ui, |ui| {
        h1(
            ui,
            &p,
            "Правка кода",
            "правьте здесь или в своём редакторе → сохраните → соберите и прошейте отсюда · прошивка остаётся во Flash после сброса и выключения питания",
        );
        steps(ui, sh, st);
        ui.add_space(8.0);

        card(ui, &p, "1 · Код", |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label("Открывать в:");
                editor_combo(ui, sh);
            });
            hint(
                ui,
                &p,
                "Двойной щелчок по строке — открыть её в редакторе · правая кнопка на строке, файле или функции — меню · «✎ Править здесь» — правка прямо в студии, ⌘S сохраняет",
            );
            ui.add_space(4.0);
            super::sources::show(ui, sh, &mut st.source);
        });
        ui.add_space(10.0);

        card(ui, &p, "2 · Сборка и прошивка", |ui| {
            ui.set_min_width(ui.available_width());
            if sh.st.source_newer {
                ui.label(RichText::new("Есть сохранённые изменения: исходники новее прошивки.").strong().color(p.warn));
            } else {
                hint(ui, &p, "Исходники не менялись после последней сборки.");
            }
            if !st.changed.is_empty() {
                let more = st.changed.len().saturating_sub(6);
                let list = st.changed.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
                let more = if more > 0 { format!(" и ещё {more}") } else { String::new() };
                hint(ui, &p, &format!("Изменено относительно git: {list}{more}"));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.add_enabled_ui(idle, |ui| primary(ui, &p, "Собрать и прошить")).inner.clicked() {
                    sh.job(Job::BuildFlash(sh.cfg.clone()));
                }
                let r = ui
                    .checkbox(&mut st.auto_flash, "Автосборка и прошивка при сохранении")
                    .on_hover_text("После каждого сохранения файла — ⌘S здесь или в редакторе — студия сама соберёт и прошьёт плату.");
                if r.changed() && st.auto_flash {
                    // only saves from now on, not edits made before the box was ticked
                    st.auto_done = sh.st.src_mtime;
                }
            });
            hint(ui, &p, &format!("Вариант «{}»: {}", sh.cfg.build_kind().short(), sh.cfg.build_cmd));
            if let Some(job) = &sh.st.job {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(job);
                });
            } else if let Some(ok) = sh.st.job_ok {
                ui.horizontal_wrapped(|ui| {
                    let (text, color) =
                        if ok { ("Последняя операция прошла успешно", p.ok) } else { ("Ошибка последней операции", p.err) };
                    ui.label(RichText::new(text).color(color));
                    if ui.small_button("Вывод сборки").clicked() {
                        sh.act(Act::Go(View::Overview));
                    }
                });
            }
            super::fresh::flash_status(ui, sh);
            if !super::fresh::real_swd(sh) && ui.small_button("Подключить ST-Link").clicked() {
                sh.job(Job::SwdOpen(sh.cfg.ocd.clone()));
            }
        });
    });
}

/// «Открывать в: [Zed ▾]» — the editor for double clicks and «Открыть в …».
fn editor_combo(ui: &mut egui::Ui, sh: &Shared) {
    let current = sh.cfg.editor_kind;
    let auto = editor::resolve(EditorKind::Auto, "").map(|e| e.kind.label()).unwrap_or("нет");
    let label = |k: EditorKind| match k {
        EditorKind::Auto => format!("Автоматически ({auto})"),
        k if matches!(k, EditorKind::Custom | EditorKind::System) || editor::find(k).is_some() => k.label().to_string(),
        k => format!("{} — не установлен", k.label()),
    };
    let mut chosen = current;
    egui::ComboBox::from_id_salt("tune_editor").selected_text(label(current)).show_ui(ui, |ui| {
        for k in EditorKind::ALL {
            ui.selectable_value(&mut chosen, k, label(k));
        }
    });
    if chosen != current {
        let mut c = sh.cfg.clone();
        c.editor_kind = chosen;
        if chosen == EditorKind::Auto {
            c.editor_cmd.clear();
        }
        sh.act(Act::SaveCfg(Box::new(c)));
    }
    if current == EditorKind::Custom {
        let mut cmd = sh.cfg.editor_cmd.clone();
        let r = ui.add(egui::TextEdit::singleline(&mut cmd).hint_text("subl {file}:{line}").desired_width(260.0));
        if r.changed() {
            let mut c = sh.cfg.clone();
            c.editor_cmd = cmd;
            sh.act(Act::SaveCfg(Box::new(c)));
        }
    }
}

fn steps(ui: &mut egui::Ui, sh: &Shared, st: &St) {
    let p = sh.pal;
    let edited = sh.st.source_newer || !st.changed.is_empty();
    let flashed_fresh = sh.st.flash_check.as_ref().is_some_and(|c| c.same) && !super::fresh::sources_newer(sh);
    let item = |ui: &mut egui::Ui, n: &str, text: &str, done: bool| {
        let c = if done { p.ok } else { p.muted };
        ui.label(RichText::new(format!("{} {n} {text}", if done { "✓" } else { "○" })).color(c));
    };
    ui.horizontal_wrapped(|ui| {
        item(ui, "1", "Поправить и сохранить", edited);
        ui.label(RichText::new("→").color(p.muted));
        item(ui, "2", "Собрать и прошить", flashed_fresh);
        ui.label(RichText::new("→").color(p.muted));
        item(ui, "3", "Закоммитить в git", edited && st.changed.is_empty());
    });
}
