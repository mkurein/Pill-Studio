//! "Осциллограф": STATUS fields over time (polling), each channel on its own
//! plot with a shared time axis; freeze on an event, record to CSV, export the
//! visible window. These are program counters sampled at the poll period, not
//! electrical signals.

use crate::app::Shared;
use crate::core::proto::Status;
use crate::core::FwKind;
use crate::widgets::*;
use crate::worker::Job;
use eframe::egui::{self, RichText};
use egui_plot::{Line, Plot, PlotPoints};
use std::io::Write;
use std::path::PathBuf;

type Get = fn(&Status) -> f64;

/// (key, name, unit, getter, only for FreeRTOS)
const CHANNELS: &[(&str, &str, &str, Get, bool)] = &[
    ("rx_frames", "кадров принято", "шт", |s| s.rx_frames as f64, false),
    ("rx_crc_err", "ошибок CRC", "шт", |s| s.rx_crc_err as f64, false),
    ("uart_err", "ошибок линии UART", "шт", |s| s.uart_err as f64, false),
    ("queue_full", "потерь байт (очередь/кольцо)", "шт", |s| s.queue_full as f64, false),
    ("stack_default", "стек defaultTask / MSP свободно", "Б", |s| s.stack_free_default as f64, false),
    ("stack_led", "стек LedTask свободно", "Б", |s| s.stack_free_led as f64, true),
    ("stack_uart", "стек Uart1Task свободно", "Б", |s| s.stack_free_uart as f64, true),
    ("heap_free", "куча свободно", "Б", |s| s.heap_free as f64, true),
    ("heap_min", "куча минимум", "Б", |s| s.heap_min as f64, true),
    ("heartbeat", "heartbeat", "с", |s| s.heartbeat as f64, false),
    ("led", "PC13 (1 = погашен)", "", |s| s.led_odr as f64, false),
    // Keep the existing CSV column name for exported recordings.
    ("fram_fail", "SPI NOR: неудачных тестов", "шт", |s| s.spi_fail as f64, false),
];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Trigger {
    #[default]
    Off,
    /// Any error counter (CRC, line, lost bytes) grew.
    Errors,
    /// The first selected channel fell below the level.
    Below,
    /// The board rebooted (uptime went back).
    Reboot,
}

pub struct St {
    on: Vec<bool>,
    window_s: f64,
    /// Right edge frozen at this sample time (pause or a trigger fired).
    frozen: Option<f64>,
    trigger: Trigger,
    level: f64,
    armed: bool,
    armed_after: f64,
    fired: String,
    recording: Option<(PathBuf, f64)>,
    message: String,
}

impl Default for St {
    fn default() -> Self {
        let mut on = vec![false; CHANNELS.len()];
        on[0] = true;
        on[1] = true;
        on[4] = true;
        St {
            on,
            window_s: 60.0,
            frozen: None,
            trigger: Trigger::Off,
            level: 128.0,
            armed: false,
            armed_after: 0.0,
            fired: String::new(),
            recording: None,
            message: String::new(),
        }
    }
}

fn out_dir() -> PathBuf {
    dirs::document_dir().unwrap_or_else(std::env::temp_dir).join("Pill Studio").join("scope")
}

fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

fn csv_head() -> String {
    let mut h = String::from("t_s,uptime_ms");
    for c in CHANNELS {
        h.push(',');
        h.push_str(c.0);
    }
    h.push('\n');
    h
}

fn csv_row(t: f64, s: &Status) -> String {
    let mut r = format!("{t:.3},{}", s.uptime_ms);
    for c in CHANNELS {
        r.push_str(&format!(",{}", (c.3)(s)));
    }
    r.push('\n');
    r
}

/// Did this sample (after `prev`) fire the trigger?
fn fires(trigger: Trigger, prev: &Status, s: &Status, first: Option<Get>, level: f64) -> Option<String> {
    match trigger {
        Trigger::Off => None,
        Trigger::Errors => {
            let a = prev.rx_crc_err + prev.uart_err + prev.queue_full;
            let b = s.rx_crc_err + s.uart_err + s.queue_full;
            (b > a).then(|| format!("ошибки выросли: CRC {}, линия {}, потерь {}", s.rx_crc_err, s.uart_err, s.queue_full))
        }
        Trigger::Below => first.filter(|g| g(s) < level).map(|g| format!("значение {} ниже {level}", g(s))),
        Trigger::Reboot => (s.uptime_ms < prev.uptime_ms).then(|| format!("перезагрузка, загрузок {}", s.boot_count)),
    }
}

/// Display name of a channel. Without FreeRTOS (superloop, Embassy) there is
/// no defaultTask: the field carries the free main stack (MSP).
fn name(c: &(&str, &'static str, &str, Get, bool), bare: Option<bool>) -> &'static str {
    match (c.0, bare) {
        ("stack_default", Some(true)) => "стек MSP свободно",
        ("stack_default", Some(false)) => "стек defaultTask свободно",
        _ => c.1,
    }
}

pub fn show(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    let kind = sh.st.fw_kind().map(FwKind::bare);
    let sl = kind == Some(true);
    let has_nor = crate::core::boards::cur().spi_mem.is_some();
    let visible = |c: &(&str, &str, &str, Get, bool)| !(sl && c.4) && (has_nor || c.0 != "fram_fail");
    h1(ui, &p, "Осциллограф", "поля STATUS во времени · общая ось времени, свой масштаб у каждого канала · частота = период опроса");

    // recording: append the samples that arrived since the last frame
    if let Some((path, last)) = &mut st.recording {
        let rows: String = sh.samples.iter().filter(|x| x.t > *last).map(|x| csv_row(x.t, &x.st)).collect();
        if let Some(x) = sh.samples.back() {
            *last = last.max(x.t);
        }
        if !rows.is_empty() {
            if let Err(e) = std::fs::OpenOptions::new().append(true).open(&*path).and_then(|mut f| f.write_all(rows.as_bytes())) {
                st.message = format!("Запись остановлена: {e}");
                st.recording = None;
            }
        }
    }
    // trigger: the first new sample that matches freezes the window
    if st.armed {
        let new: Vec<_> = sh.samples.iter().filter(|x| x.t > st.armed_after).collect();
        let first = CHANNELS.iter().zip(&st.on).find(|(c, on)| **on && visible(c)).map(|(c, _)| c.3);
        let mut prev = sh.samples.iter().rev().find(|x| x.t <= st.armed_after).map(|x| x.st);
        for x in new {
            if let Some(pv) = prev {
                if let Some(why) = fires(st.trigger, &pv, &x.st, first, st.level) {
                    st.frozen = Some(x.t + st.window_s * 0.25);
                    st.fired = format!("{} · t = {:.1} с", why, x.t);
                    st.armed = false;
                    break;
                }
            }
            prev = Some(x.st);
            st.armed_after = x.t;
        }
    }

    ui.horizontal_wrapped(|ui| {
        let mut on = sh.st.polling;
        if ui.checkbox(&mut on, "опрашивать STATUS").changed() {
            sh.job(Job::Poll(on));
        }
        ui.label(RichText::new(format!("период {} мс", sh.st.poll_ms)).color(p.fg2));
        ui.separator();
        ui.label("окно:");
        for w in [10.0, 30.0, 60.0, 300.0] {
            ui.selectable_value(&mut st.window_s, w, format!("{w:.0} с"));
        }
        ui.separator();
        let paused = st.frozen.is_some();
        if ui.button(if paused { "▶ Продолжить" } else { "⏸ Пауза" }).clicked() {
            st.frozen = if paused { None } else { sh.samples.back().map(|x| x.t) };
            st.fired.clear();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Событие:");
        egui::ComboBox::from_id_salt("trig")
            .selected_text(match st.trigger {
                Trigger::Off => "нет",
                Trigger::Errors => "рост ошибок UART",
                Trigger::Below => "первый канал ниже уровня",
                Trigger::Reboot => "перезагрузка платы",
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut st.trigger, Trigger::Off, "нет");
                ui.selectable_value(&mut st.trigger, Trigger::Errors, "рост ошибок UART");
                ui.selectable_value(&mut st.trigger, Trigger::Below, "первый канал ниже уровня");
                ui.selectable_value(&mut st.trigger, Trigger::Reboot, "перезагрузка платы");
            });
        if st.trigger == Trigger::Below {
            ui.add(egui::DragValue::new(&mut st.level).speed(4.0).prefix("уровень "));
        }
        if ui
            .add_enabled(st.trigger != Trigger::Off && !st.armed, egui::Button::new("Ждать событие"))
            .on_hover_text("Первый новый замер, где событие сработало, остановит окно. Опрос и запись продолжаются.")
            .clicked()
        {
            st.armed = true;
            st.armed_after = sh.samples.back().map(|x| x.t).unwrap_or(0.0);
            st.frozen = None;
            st.fired.clear();
        }
        if st.armed {
            ui.spinner();
            ui.label(RichText::new("ждём…").color(p.warn));
            if ui.small_button("отмена").clicked() {
                st.armed = false;
            }
        }
        if !st.fired.is_empty() {
            badge(ui, &p, &st.fired, p.warn);
        }
    });
    ui.horizontal_wrapped(|ui| {
        match &st.recording {
            None => {
                if ui.button("⏺ Записать сеанс").on_hover_text("Каждый новый замер STATUS дописывается в CSV").clicked() {
                    let dir = out_dir();
                    let path = dir.join(format!("session_{}.csv", stamp()));
                    match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, csv_head())) {
                        Ok(_) => {
                            st.message = format!("Запись: {}", path.display());
                            st.recording = Some((path, sh.samples.back().map(|x| x.t).unwrap_or(0.0)));
                        }
                        Err(e) => st.message = e.to_string(),
                    }
                }
            }
            Some(_) => {
                if ui.button(RichText::new("⏹ Остановить запись").color(p.err)).clicked() {
                    st.recording = None;
                }
            }
        }
        if ui.button("CSV · видимое окно").clicked() {
            let (t0, t1) = range(sh, st);
            let body: String = std::iter::once(csv_head())
                .chain(sh.samples.iter().filter(|x| x.t >= t0 && x.t <= t1).map(|x| csv_row(x.t, &x.st)))
                .collect();
            let dir = out_dir();
            let path = dir.join(format!("window_{}.csv", stamp()));
            st.message = match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, body)) {
                Ok(_) => format!("Сохранено: {}", path.display()),
                Err(e) => e.to_string(),
            };
        }
        if !st.message.is_empty() {
            ui.label(RichText::new(&st.message).small().color(p.fg2));
        }
    });

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Каналы:").color(p.fg2));
        for (i, c) in CHANNELS.iter().enumerate() {
            if !visible(c) {
                continue;
            }
            ui.checkbox(&mut st.on[i], name(c, kind));
        }
    });

    if sh.st.swd_state == "halted" && sh.st.polling {
        ui.label(
            RichText::new("Ядро остановлено отладчиком: опрос STATUS на паузе, история сохранена. Продолжите выполнение на «SWD-отладке».")
                .small()
                .color(p.warn),
        );
    }

    if sh.samples.is_empty() {
        ui.add_space(16.0);
        card(ui, &p, "", |ui| {
            ui.label(RichText::new("Нет замеров").strong());
            para(ui, &p, "Подключите UART1 или виртуальную плату на экране «primGPT» и включите опрос STATUS. В памяти хранятся последние 3600 замеров.");
        });
        return;
    }
    let (t0, t1) = range(sh, st);
    let link = egui::Id::new("scope_x");
    egui::ScrollArea::vertical().show(ui, |ui| {
        for (i, c) in CHANNELS.iter().enumerate() {
            if !st.on[i] || !visible(c) {
                continue;
            }
            let pts: PlotPoints = sh.samples.iter().filter(|x| x.t >= t0 && x.t <= t1).map(|x| [x.t - t1, (c.3)(&x.st)]).collect::<Vec<_>>().into();
            let last = sh.samples.iter().rev().find(|x| x.t <= t1).map(|x| (c.3)(&x.st)).unwrap_or(0.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(name(c, kind)).strong());
                ui.label(RichText::new(format!("{last} {}", c.2)).monospace().color(p.accent));
            });
            Plot::new(c.0)
                .height(120.0)
                .allow_scroll(false)
                .link_axis(link, [true, false])
                .link_cursor(link, [true, false])
                .include_x(-st.window_s)
                .include_x(0.0)
                .x_axis_label("с")
                .show(ui, |pu| pu.line(Line::new(name(c, kind), pts).color(p.accent)));
            ui.add_space(4.0);
        }
    });
}

/// Visible time range: the last `window_s` seconds, or up to the frozen edge.
fn range(sh: &Shared, st: &St) -> (f64, f64) {
    let t1 = st.frozen.or_else(|| sh.samples.back().map(|x| x.t)).unwrap_or(0.0);
    (t1 - st.window_s, t1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(up: u32, crc: u32) -> Status {
        Status { uptime_ms: up, rx_crc_err: crc, ..Default::default() }
    }

    #[test]
    fn stack_channel_is_named_by_firmware_kind() {
        let c = CHANNELS.iter().find(|c| c.0 == "stack_default").unwrap();
        assert_eq!(name(c, Some(true)), "стек MSP свободно");
        assert_eq!(name(c, Some(false)), "стек defaultTask свободно");
        assert_eq!(name(c, None), c.1);
        assert_eq!(name(&CHANNELS[0], Some(true)), CHANNELS[0].1);
    }

    #[test]
    fn triggers() {
        assert!(fires(Trigger::Errors, &s(10, 0), &s(20, 1), None, 0.0).is_some());
        assert!(fires(Trigger::Errors, &s(10, 1), &s(20, 1), None, 0.0).is_none());
        assert!(fires(Trigger::Reboot, &s(5000, 0), &s(40, 0), None, 0.0).is_some());
        let g: Get = |x| x.rx_crc_err as f64;
        assert!(fires(Trigger::Below, &s(0, 9), &s(0, 3), Some(g), 5.0).is_some());
        assert!(fires(Trigger::Off, &s(0, 0), &s(0, 9), Some(g), 5.0).is_none());
    }

    #[test]
    fn csv_has_every_channel() {
        let row = csv_row(1.5, &s(1000, 2));
        assert_eq!(row.trim_end().split(',').count(), csv_head().trim_end().split(',').count());
    }
}
