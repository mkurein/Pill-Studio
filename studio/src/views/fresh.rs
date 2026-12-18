//! One line that says whether the screen shows the program as it is now:
//! sources against the ELF, and the ELF against the Flash of the board.
//! Quiet when all is well; a button next to whatever is out of date.

use super::overview::ago;
use crate::app::Shared;
use crate::worker::Job;
use eframe::egui::{self, RichText};

pub fn sources_newer(sh: &Shared) -> bool {
    sh.st.source_newer
}

pub fn real_swd(sh: &Shared) -> bool {
    sh.swd_ok() && sh.st.swd.as_deref() != Some("виртуальная плата")
}

pub fn flash_status(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    let (label, color) = match sh.st.flash_check {
        Some(c) if c.same => ("Flash = локальный ELF (сборка разработчика, подпись не проверялась)".into(), p.ok),
        Some(c) => (format!("Flash отличается от ELF с адреса 0x{:08X}", c.at.unwrap_or(0)), p.warn),
        None if sh.st.elf.is_none() => ("Для сверки нужен ELF".into(), p.muted),
        None => ("Совпадение Flash с ELF не подтверждено".into(), p.muted),
    };
    ui.label(RichText::new(label).color(color))
        .on_hover_text("Сверка с ELF показывает, какая сборка на плате. Подлинность подписанного ПО — раздел «Подлинность ПО».");
    signed_status(ui, sh);
}

/// Итог последней сверки с подписанным пакетом, если она была в этом сеансе SWD.
pub fn signed_status(ui: &mut egui::Ui, sh: &Shared) {
    use crate::fwtrust::OnBoard;
    let p = sh.pal;
    if !sh.cfg.trust_enabled {
        return;
    }
    let Some(c) = &sh.st.signed_check else { return };
    let (text, color) = match &c.on_board {
        OnBoard::Genuine { .. } => ("✔ На плате подлинное подписанное ПО".to_string(), p.ok),
        OnBoard::Other { at } => (format!("✖ На плате не то ПО, что в подписанном пакете (отличие с 0x{at:08X})"), p.err),
        OnBoard::Unread(e) => (format!("? Сверка с подписанным пакетом не состоялась: {e}"), p.muted),
    };
    if ui.add(egui::Label::new(RichText::new(text).strong().color(color)).sense(egui::Sense::click()))
        .on_hover_text("Открыть «Подлинность ПО»").clicked()
    {
        sh.act(crate::app::Act::Go(crate::app::View::FirmwarePilot));
    }
}

pub fn bar(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    if sh.st.elf.is_none() {
        return;
    }
    let idle = !sh.busy;
    let real = real_swd(sh);
    let stale = sources_newer(sh);
    let check = sh.st.flash_check.filter(|c| c.elf_mtime == sh.st.elf_mtime);
    ui.horizontal_wrapped(|ui| {
        if stale {
            ui.label(RichText::new("⚠ Исходники изменены после сборки: на экране прошлая сборка.").color(p.warn));
            if ui.add_enabled(idle, egui::Button::new("Собрать и прошить")).clicked() {
                sh.job(Job::BuildFlash(sh.cfg.clone()));
            }
        }
        match (real, check) {
            (true, Some(c)) if !c.same => {
                ui.label(RichText::new("⚠ На плате другая программа, чем на экране.").color(p.warn))
                    .on_hover_text(format!("Flash платы отличается от ELF с адреса 0x{:08X}", c.at.unwrap_or(0)));
                if ui.add_enabled(idle, egui::Button::new("Прошить")).clicked() {
                    sh.job(Job::Flash(sh.cfg.clone()));
                }
            }
            (true, None) if ui.add_enabled(idle, egui::Button::new("Сверить с платой").small()).clicked() => {
                sh.job(Job::VerifyFlash);
            }
            _ => {}
        }
        if !stale {
            let built = sh.st.elf_mtime.map(ago).unwrap_or_default();
            let text = match (real, check) {
                (true, Some(c)) if c.same => format!("✓ Соответствует текущей программе: собрано {built}, на плате эта же сборка"),
                (true, _) => String::new(),
                (false, _) => format!("✓ Собрано {built}, исходники не менялись. Плата не сверена: нет ST-Link"),
            };
            if !text.is_empty() {
                let ok = real;
                ui.label(RichText::new(text).small().color(if ok { p.ok } else { p.muted }))
                    .on_hover_text("сравниваются время правки исходников со временем сборки ELF и содержимое Flash платы с кодом из ELF");
            }
        }
    });
    ui.add_space(4.0);
}
