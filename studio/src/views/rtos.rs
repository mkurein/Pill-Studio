//! "Исполнение": how the firmware runs. FreeRTOS build — tasks with stack
//! watermarks, heap, counters; superloop build — jobs, pass time, loop rate;
//! Embassy build — async tasks, poll rounds, one main stack.
//! History plots (from STATUS polling) and the data-flow diagram of each build.

use crate::app::Shared;
use crate::canvas::Canvas;
use crate::core::proto::{self, CMD_STATUS};
use crate::core::FwKind;
use crate::fmt;
use crate::theme::mix;
use crate::widgets::*;
use crate::worker::Job;
use eframe::egui::{self, Align2, RichText, Stroke};
use egui_plot::{Legend, Line, Plot, PlotPoints};

#[derive(Default)]
pub struct St {
    window_s: u32,
}

pub fn show(ui: &mut egui::Ui, sh: &Shared, st: &mut St) {
    let p = sh.pal;
    if st.window_s == 0 {
        st.window_s = 120;
    }
    let kind = sh.st.fw_kind();
    let emb = kind == Some(FwKind::Embassy);
    let sl = kind.is_some_and(|k| k.bare());
    egui::ScrollArea::vertical().show(ui, |ui| {
        if emb {
            h1(ui, &p, "Исполнение · Rust · Embassy", "без FreeRTOS · async-задачи uart / led / sys на одном исполнителе · один стек MSP · данные — STATUS, TASKS, STATS и g_diag по SWD");
        } else if sl {
            h1(ui, &p, "Исполнение · суперцикл", "без FreeRTOS · один цикл в main() · задания uart / led / sys · данные — STATUS, TASKS, STATS и g_diag по SWD");
        } else if kind == Some(FwKind::Rtos) {
            h1(ui, &p, "Исполнение · FreeRTOS 10.0.1", "heap_4 · тик 1 кГц · вытесняющая многозадачность · данные — команда STATUS и g_diag по SWD");
        } else {
            h1(ui, &p, "Исполнение", "Тип прошивки ещё не подтверждён");
        }
        ui.horizontal(|ui| {
            match kind {
                Some(k) => {
                    ui.label(if sh.st.firmware_is_simulated() { "Симуляция:" } else { "Прошивка на плате:" });
                    badge(ui, &p, k.label(), if emb { p.warn } else if sl { p.sig } else { p.accent });
                }
                None => {
                    let message = if sh.st.proto.is_some() {
                        "UART1 подключён. Ожидание ответа PING или TASKS."
                    } else if sh.st.swd.is_some() {
                        "SWD подключён. Прочитайте g_diag, чтобы определить прошивку."
                    } else {
                        "Нет подключения: подключите UART1 или SWD."
                    };
                    ui.label(RichText::new(message).color(p.muted));
                }
            }
            ui.label(RichText::new("ⓘ").color(p.muted)).on_hover_text(
                "Вид определяется по ответу PING (сборка суперцикла добавляет «superloop», Rust-сборка — «embassy»), по g_diag.fw_kind через SWD \
                 или по именам в ответе TASKS. Собрать другой вариант: «Обзор» → «Вариант прошивки».",
            );
        });
        ui.horizontal(|ui| {
            let mut on = sh.st.polling;
            if ui.checkbox(&mut on, "опрашивать STATUS").changed() {
                sh.job(Job::Poll(on));
            }
            ui.label(format!("период {} мс", sh.st.poll_ms));
            if ui.button("Запросить").clicked() {
                sh.send(vec![CMD_STATUS]);
                if !sh.st.tasks_missing {
                    sh.send(vec![proto::CMD_TASKS]);
                }
                if !sh.st.stats_missing {
                    sh.send(vec![proto::CMD_STATS]);
                }
            }
            if sh.swd_ok() && ui.button("Прочитать g_diag по SWD").clicked() {
                sh.job(Job::ReadDiag);
            }
            ui.label("окно графиков:");
            for s in [60, 120, 600] {
                ui.selectable_value(&mut st.window_s, s, format!("{} с", s));
            }
        });
        // STATUS has common fields, but this page also renders firmware-specific
        // task names, diagrams and heap semantics. Never guess them from STATUS.
        if kind.is_none() {
            return;
        }
        let Some(s) = sh.st.status.filter(|_| sh.st.proto.is_some()) else {
            ui.add_space(20.0);
            card(ui, &p, "", |ui| {
                ui.label(RichText::new("Нет данных STATUS").strong());
                para(ui, &p, "Подключите UART1 (или виртуальную плату) на экране «Обзор» и включите опрос.");
            });
            match kind {
                Some(FwKind::Embassy) => flow_embassy(ui, sh),
                Some(FwKind::Superloop) => flow_superloop(ui, sh),
                Some(FwKind::Rtos) => flow(ui, sh),
                None => {},
            }
            return;
        };
        ui.add_space(6.0);
        let has_nor = crate::core::boards::cur().spi_mem.is_some();
        ui.columns(if has_nor { 4 } else { 3 }, |c| {
            metric(&mut c[0], sh, "Аптайм", &fmt::uptime(s.uptime_ms), &format!("heartbeat {}", s.heartbeat));
            metric(&mut c[1], sh, "Загрузок", &s.boot_count.to_string(), &proto::reset_cause_ru(s.reset_cause));
            metric(&mut c[2], sh, "Кадров UART1", &s.rx_frames.to_string(), &format!("CRC-ошибок {} · UART-ошибок {} · потерь {}", s.rx_crc_err, s.uart_err, s.queue_full));
            if has_nor {
                metric(&mut c[3], sh, "Тесты SPI", &format!("{} / {}", s.spi_ok, s.spi_fail), "успешно / неуспешно");
            }
        });
        ui.add_space(8.0);
        ui.columns(2, |cols| {
            if emb {
                match &sh.st.tasks {
                    Some(t) => card(&mut cols[0], &p, "Задачи Embassy (команда TASKS)", |ui| live_tasks(ui, sh, t)),
                    None => card(&mut cols[0], &p, "Задачи Embassy", |ui| {
                        para(ui, &p, "Включите опрос или нажмите «Запросить»: TASKS покажет время процессора по задачам uart, led, sys и простой исполнителя (idle).");
                    }),
                }
            } else if sl {
                match &sh.st.tasks {
                    Some(t) => card(&mut cols[0], &p, "Задания цикла (команда TASKS)", |ui| live_tasks(ui, sh, t)),
                    None => card(&mut cols[0], &p, "Задания цикла", |ui| {
                        para(ui, &p, "Включите опрос или нажмите «Запросить»: TASKS покажет время процессора по заданиям uart, led, sys и остаток цикла.");
                    }),
                }
            } else if let Some(t) = &sh.st.tasks {
                card(&mut cols[0], &p, "Задачи (команда TASKS)", |ui| live_tasks(ui, sh, t));
            } else {
            card(&mut cols[0], &p, "Задачи и стеки", |ui| {
                egui::Grid::new("tasks").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
                    for h in ["Задача", "Приоритет", "Стек", "Использовано (пик)"] {
                        ui.label(RichText::new(h).strong().color(p.fg2));
                    }
                    ui.end_row();
                    let free = [s.stack_free_default, s.stack_free_led, s.stack_free_uart];
                    for (i, (name, prio, size, what)) in proto::tasks().iter().enumerate() {
                        let used = size.saturating_sub(free[i] as u32);
                        let frac = used as f32 / *size as f32;
                        ui.label(RichText::new(*name).monospace().strong()).on_hover_text(*what);
                        ui.label(*prio);
                        ui.label(fmt::bytes(*size));
                        gauge(ui, &p, frac, &format!("{} Б, свободно {} Б", used, free[i]), level(&p, frac), 190.0);
                        ui.end_row();
                    }
                    for (name, prio, size, what) in [("IDLE", "0 (ядро)", 512, "простой, чистит удалённые задачи"), ("Tmr Svc", "2 (ядро)", 320, "программные таймеры (не используются, стек урезан)")] {
                        ui.label(RichText::new(name).monospace().color(p.muted)).on_hover_text(what);
                        ui.label(RichText::new(prio).color(p.muted));
                        ui.label(RichText::new(fmt::bytes(size)).color(p.muted));
                        ui.label(RichText::new("не измеряется").small().color(p.muted));
                        ui.end_row();
                    }
                });
                hint(ui, &p, "Пик = размер − «высокая вода» (uxTaskGetStackHighWaterMark). < 128 Б свободно — пора увеличивать стек. Наведите на имя задачи — её назначение.");
                if sh.st.tasks_missing {
                    hint(ui, &p, "Прошивка на плате старше команды TASKS: состояние задач и загрузка процессора появятся после прошивки свежей сборки.");
                }
            });
            }
            if sl {
                card(&mut cols[1], &p, if emb { "Опрос задач исполнителем" } else { "Проход цикла" }, |ui| superloop_card(ui, sh, emb));
                return;
            }
            card(&mut cols[1], &p, &format!("Куча FreeRTOS (heap_4, {})", fmt::bytes(proto::heap_total())), |ui| {
                let heap_total = proto::heap_total();
                let used = heap_total - s.heap_free;
                let peak = heap_total - s.heap_min;
                ui.label("Занято сейчас");
                gauge(ui, &p, used as f32 / heap_total as f32, &format!("{} из {}", fmt::bytes(used), fmt::bytes(heap_total)), level(&p, used as f32 / heap_total as f32), ui.available_width());
                ui.label("Максимум за всё время (xPortGetMinimumEverFreeHeapSize)");
                gauge(ui, &p, peak as f32 / heap_total as f32, &format!("{} — свободно минимум {}", fmt::bytes(peak), fmt::bytes(s.heap_min)), level(&p, peak as f32 / heap_total as f32), ui.available_width());
                para(ui, &p, "С версии 0.6.0 из кучи берётся только defaultTask (её создаёт код CubeMX): стек 1 КБ и TCB. Стеки LedTask и Uart1Task, очередь uartQueue и мьютекс лога — статические, их видно в .map. Во время работы память не выделяется — график должен быть ровным. Рост «занято» = утечка.");
            });
        });
        if let Some((t, s)) = sh.st.stats {
            ui.add_space(8.0);
            card(ui, &p, "Прерывания и главный стек (команда STATS)", |ui| activity(ui, sh, t, &s, kind.unwrap_or_default()));
        }
        ui.add_space(8.0);
        plots(ui, sh, st, sl);
        if let Some(d) = &sh.st.diag {
            ui.add_space(8.0);
            card(ui, &p, "g_diag (по SWD, .noinit)", |ui| {
                egui::Grid::new("gdiag").num_columns(4).spacing([14.0, 3.0]).show(ui, |ui| {
                    kv(ui, &p, "magic", format!("0x{:08X} {}", d.magic, if d.valid() { "✓" } else { "— не инициализирован" }));
                    kv(ui, &p, "последний сбой", if d.has_fault() { d.error_name().to_string() } else { "нет".into() });
                    kv(ui, &p, "rx_overflow", d.rx_overflow.to_string());
                    kv(ui, &p, "last_cmd", format!("0x{:02X}", d.last_cmd));
                    if d.fw_kind == FwKind::Superloop {
                        ui.end_row();
                        kv(ui, &p, "проходов цикла", d.loop_count.to_string());
                        kv(ui, &p, "проход: последний / самый долгий", format!("{} / {} мкс", d.loop_last_us, d.loop_max_us));
                    }
                    if d.fw_kind == FwKind::Embassy {
                        ui.end_row();
                        kv(ui, &p, "раундов опроса", d.loop_count.to_string());
                        kv(ui, &p, "раунд: последний / самый долгий", format!("{} / {} мкс", d.loop_last_us, d.loop_max_us));
                    }
                    if d.has_counters() {
                        ui.end_row();
                        kv(ui, &p, "сбросов с подачи питания", format!("программных {} · NRST {} · просадок питания {} · сторожевых {}", d.rst_soft, d.rst_pin, d.rst_power, d.rst_wdg));
                        if d.fw_kind == FwKind::Embassy {
                            kv(ui, &p, "наибольшая порция RX за одно чтение", format!("{} байт (буфер 256)", d.queue_peak));
                        } else if d.fw_kind == FwKind::Superloop {
                            kv(ui, &p, "пик кольцевого буфера RX", format!("{} из 128 байт", d.queue_peak));
                        } else {
                            kv(ui, &p, "пик очереди uartQueue", format!("{} из 100 байт", d.queue_peak));
                        }
                        if d.msp_size > 0 {
                            ui.end_row();
                            kv(ui, &p, "главный стек (MSP), пик", format!("{} из {} Б", d.msp_size.saturating_sub(d.msp_free), d.msp_size));
                        }
                    }
                });
            });
        }
        ui.add_space(8.0);
        if emb {
            flow_embassy(ui, sh);
        } else if sl {
            flow_superloop(ui, sh);
        } else {
            flow(ui, sh);
        }
    });
}

/// Superloop timing: passes per second from STATS, the longest pass and the
/// longest job from g_diag (SWD), with the 20 ms frame gap as the budget.
/// Embassy: task polls per second, the longest poll round and the longest poll per task.
fn superloop_card(ui: &mut egui::Ui, sh: &Shared, emb: bool) {
    let p = sh.pal;
    let kind = if emb { FwKind::Embassy } else { FwKind::Superloop };
    if let (Some((t, s)), Some((t0, s0))) = (sh.st.stats, sh.st.stats_prev) {
        if t - t0 > 0.2 {
            let rate = s.ctx_switches.wrapping_sub(s0.ctx_switches) as f64 / (t - t0);
            if emb {
                kv(ui, &p, "опросов задач в секунду", format!("{rate:.0}"));
            } else {
                kv(ui, &p, "проходов в секунду", format!("{rate:.0}"));
                if rate > 0.0 {
                    kv(ui, &p, "средний проход", format!("{:.1} мкс", 1e6 / rate));
                }
            }
        }
    }
    match sh.st.diag.as_ref().filter(|d| d.fw_kind == kind) {
        Some(d) => {
            let budget = 20_000.0;
            let frac = d.loop_max_us as f32 / budget;
            ui.label(if emb {
                "Самый долгий раунд опроса против паузы конца кадра (20 мс)"
            } else {
                "Самый долгий проход против паузы конца кадра (20 мс)"
            });
            gauge(ui, &p, frac, &format!("{} мкс из 20 000", d.loop_max_us), level(&p, frac), ui.available_width().min(360.0));
            let sys_what = if emb { "лог Tick / DIAG / EXEC, сторож" } else { "лог Tick / DIAG / LOOP, сторож" };
            egui::Grid::new("jobs_max").num_columns(2).spacing([14.0, 3.0]).show(ui, |ui| {
                for (i, (name, what)) in [("uart", "кадр и ответ"), ("led", "мигание"), ("sys", sys_what)].iter().enumerate() {
                    ui.label(RichText::new(*name).monospace().strong()).on_hover_text(*what);
                    ui.label(format!("до {} мкс", d.job_max_us[i]));
                    ui.end_row();
                }
            });
        }
        None => hint(
            ui,
            &p,
            if emb {
                "Самый долгий раунд опроса и опросы задач хранит g_diag: подключите SWD и нажмите «Прочитать g_diag по SWD»."
            } else {
                "Самый долгий проход и задания хранит g_diag: подключите SWD и нажмите «Прочитать g_diag по SWD»."
            },
        ),
    }
    if emb {
        hint(
            ui,
            &p,
            "Задача уступает процессор только на .await: опрос без .await длиннее 20 мс задержит ответ, длиннее ~4 с — сброс сторожем. \
             Лог не тормозит задачи: строка уходит в канал, задача log отправляет её по DMA. Приём UART1 не теряется: байты копит прерывание.",
        );
        return;
    }
    hint(
        ui,
        &p,
        "Ни одно задание не должно ждать: проход длиннее 20 мс склеит кадры, длиннее ~4 с — сброс сторожем. Дольше всех — sys: строка лога 115200 бод занимает около 10 мс.",
    );
}

/// The Embassy build: async tasks on one executor, the RX interrupt fills a buffer.
fn flow_embassy(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    card(ui, &p, "Как устроена прошивка (Rust · Embassy)", |ui| {
        let (cv, _) = Canvas::new(ui, [0.0, 0.0, 1000.0, 250.0], 290.0);
        let bx = |x: f32, y: f32, w: f32, t: &str, sub: &str, c| {
            cv.rect(x, y, w, 56.0, 7.0, mix(c, 12.0, p.panel), Stroke::new(1.4, c));
            cv.text_bold(x + w / 2.0, y + 20.0, Align2::CENTER_CENTER, t, 13.0, p.fg);
            cv.text(x + w / 2.0, y + 40.0, Align2::CENTER_CENTER, sub, 10.5, p.fg2);
        };
        let ar = |pts: &[(f32, f32)], c| {
            cv.line(pts, c, 2.0);
            let (x, y) = pts[pts.len() - 1];
            cv.line(&[(x - 8.0, y - 4.0), (x, y), (x - 8.0, y + 4.0)], c, 2.0);
        };
        bx(10.0, 20.0, 150.0, "ПК: UART1", "38400, кадры с CRC", p.clk);
        bx(220.0, 20.0, 170.0, "USART1 IRQ", "BufferedUart, будит задачу", p.pwr);
        bx(450.0, 20.0, 150.0, "буфер RX", "256 байт", p.sig);
        bx(660.0, 20.0, 170.0, "задача uart", "rx.read().await", p.accent);
        ar(&[(160.0, 48.0), (220.0, 48.0)], p.clk);
        ar(&[(390.0, 48.0), (450.0, 48.0)], p.pwr);
        ar(&[(600.0, 48.0), (660.0, 48.0)], p.sig);
        if crate::core::boards::cur().spi_mem.is_some() {
            bx(860.0, 20.0, 130.0, "SPI NOR (SPI1)", "команда 0x02", p.dig);
            ar(&[(830.0, 48.0), (860.0, 48.0)], p.accent);
        }
        cv.rect(200.0, 135.0, 650.0, 100.0, 10.0, mix(p.warn, 5.0, p.panel), Stroke::new(1.2, p.warn));
        cv.text_bold(215.0, 148.0, Align2::LEFT_TOP, "исполнитель Embassy — embassy/src/main.rs, сон в WFE", 12.0, p.warn);
        bx(215.0, 168.0, 190.0, "uart", "with_timeout(20 мс) = конец", p.accent);
        bx(425.0, 168.0, 190.0, "led · Timer 1 с", "PC13", p.warn);
        bx(635.0, 168.0, 200.0, "sys (main) · 1 с", "heartbeat, сторож; log → DMA", p.refc);
        cv.line(&[(745.0, 76.0), (745.0, 110.0), (85.0, 110.0), (85.0, 76.0)], p.accent, 2.0);
        cv.line(&[(77.0, 84.0), (85.0, 76.0), (93.0, 84.0)], p.accent, 2.0);
        cv.text(415.0, 104.0, Align2::CENTER_BOTTOM, "ответ 01 · статус · данные · CRC", 11.0, p.accent);
        cv.text(10.0, 175.0, Align2::LEFT_TOP, "хуки trace", 11.0, p.fg2);
        cv.text(10.0, 192.0, Align2::LEFT_TOP, "→ g_diag.loop_*", 11.0, p.fg2);
        cv.text(870.0, 175.0, Align2::LEFT_TOP, "panic → FAULT", 11.0, p.err);
        cv.text(870.0, 192.0, Align2::LEFT_TOP, "+ g_diag (.uninit)", 11.0, p.err);
    });
}

/// The superloop build: one loop, the RX interrupt fills a ring buffer.
fn flow_superloop(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    card(ui, &p, "Как устроена прошивка (суперцикл)", |ui| {
        let (cv, _) = Canvas::new(ui, [0.0, 0.0, 1000.0, 250.0], 290.0);
        let bx = |x: f32, y: f32, w: f32, t: &str, sub: &str, c| {
            cv.rect(x, y, w, 56.0, 7.0, mix(c, 12.0, p.panel), Stroke::new(1.4, c));
            cv.text_bold(x + w / 2.0, y + 20.0, Align2::CENTER_CENTER, t, 13.0, p.fg);
            cv.text(x + w / 2.0, y + 40.0, Align2::CENTER_CENTER, sub, 10.5, p.fg2);
        };
        let ar = |pts: &[(f32, f32)], c| {
            cv.line(pts, c, 2.0);
            let (x, y) = pts[pts.len() - 1];
            cv.line(&[(x - 8.0, y - 4.0), (x, y), (x - 8.0, y + 4.0)], c, 2.0);
        };
        bx(10.0, 20.0, 150.0, "ПК: UART1", "38400, кадры с CRC", p.clk);
        bx(220.0, 20.0, 170.0, "USART1 IRQ", "байт + метка времени", p.pwr);
        bx(450.0, 20.0, 150.0, "кольцо RX", "128 байт, без блокировок", p.sig);
        bx(660.0, 20.0, 170.0, "задание uart", "каждый проход", p.accent);
        ar(&[(160.0, 48.0), (220.0, 48.0)], p.clk);
        ar(&[(390.0, 48.0), (450.0, 48.0)], p.pwr);
        ar(&[(600.0, 48.0), (660.0, 48.0)], p.sig);
        if crate::core::boards::cur().spi_mem.is_some() {
            bx(860.0, 20.0, 130.0, "SPI NOR (SPI1)", "команда 0x02", p.dig);
            ar(&[(830.0, 48.0), (860.0, 48.0)], p.accent);
        }
        cv.rect(200.0, 135.0, 650.0, 100.0, 10.0, mix(p.accent, 5.0, p.panel), Stroke::new(1.2, p.accent));
        cv.text_bold(215.0, 148.0, Align2::LEFT_TOP, "for (;;) в main() — fw_superloop.c", 12.0, p.accent);
        bx(215.0, 168.0, 190.0, "uart", "дренаж кольца, 20 мс = конец", p.accent);
        bx(425.0, 168.0, 190.0, "led · раз в 1 с", "PC13", p.warn);
        bx(635.0, 168.0, 200.0, "sys · раз в 1 с", "лог, heartbeat, сторож", p.refc);
        cv.line(&[(745.0, 76.0), (745.0, 110.0), (85.0, 110.0), (85.0, 76.0)], p.accent, 2.0);
        cv.line(&[(77.0, 84.0), (85.0, 76.0), (93.0, 84.0)], p.accent, 2.0);
        cv.text(415.0, 104.0, Align2::CENTER_BOTTOM, "ответ 01 · статус · данные · CRC", 11.0, p.accent);
        cv.text(10.0, 175.0, Align2::LEFT_TOP, "время прохода", 11.0, p.fg2);
        cv.text(10.0, 192.0, Align2::LEFT_TOP, "→ g_diag.loop_*", 11.0, p.fg2);
        cv.text(870.0, 175.0, Align2::LEFT_TOP, "сбой → FAULT", 11.0, p.err);
        cv.text(870.0, 192.0, Align2::LEFT_TOP, "+ g_diag (.noinit)", 11.0, p.err);
    });
}

fn metric(ui: &mut egui::Ui, sh: &Shared, title: &str, value: &str, sub: &str) {
    let p = sh.pal;
    card(ui, &p, "", |ui| {
        ui.label(RichText::new(title).color(p.muted));
        ui.label(RichText::new(value).size(22.0).strong());
        ui.add(egui::Label::new(RichText::new(sub).small().color(p.fg2)).wrap());
    });
}

fn plots(ui: &mut egui::Ui, sh: &Shared, st: &St, sl: bool) {
    let p = sh.pal;
    let Some(last) = sh.samples.back() else { return };
    let t_end = last.t;
    let t0 = t_end - st.window_s as f64;
    let pts = |f: &dyn Fn(&proto::Status) -> f64| -> PlotPoints {
        sh.samples.iter().filter(|x| x.t >= t0).map(|x| [x.t - t_end, f(&x.st)]).collect::<Vec<_>>().into()
    };
    ui.columns(2, |cols| {
        card(&mut cols[0], &p, if sl { "Свободно в главном стеке (MSP), байт" } else { "Свободно в стеках задач, байт" }, |ui| {
            Plot::new("stk").height(190.0).legend(Legend::default()).allow_scroll(false).x_axis_label("с").show(ui, |pu| {
                if sl {
                    pu.line(Line::new("MSP", pts(&|s| s.stack_free_default as f64)).color(p.accent));
                    return;
                }
                pu.line(Line::new("defaultTask", pts(&|s| s.stack_free_default as f64)).color(p.accent));
                pu.line(Line::new("LedTask", pts(&|s| s.stack_free_led as f64)).color(p.sig));
                pu.line(Line::new("Uart1Task", pts(&|s| s.stack_free_uart as f64)).color(p.clk));
            });
        });
        card(&mut cols[1], &p, if sl { "Обмен" } else { "Куча и обмен" }, |ui| {
            Plot::new("heap").height(190.0).legend(Legend::default()).allow_scroll(false).x_axis_label("с").show(ui, |pu| {
                if !sl {
                    pu.line(Line::new("куча свободно, Б", pts(&|s| s.heap_free as f64)).color(p.ok));
                    pu.line(Line::new("куча минимум, Б", pts(&|s| s.heap_min as f64)).color(p.warn));
                }
                pu.line(Line::new("кадров принято ×10", pts(&|s| s.rx_frames as f64 * 10.0)).color(p.refc));
                pu.line(Line::new("ошибок CRC ×100", pts(&|s| s.rx_crc_err as f64 * 100.0)).color(p.err));
            });
        });
    });
}

/// Data flow inside the firmware (who talks to whom).
fn flow(ui: &mut egui::Ui, sh: &Shared) {
    let p = sh.pal;
    card(ui, &p, "Как устроена прошивка", |ui| {
        let (cv, _) = Canvas::new(ui, [0.0, 0.0, 1000.0, 250.0], 290.0);
        let bx = |x: f32, y: f32, w: f32, t: &str, sub: &str, c| {
            cv.rect(x, y, w, 56.0, 7.0, mix(c, 12.0, p.panel), Stroke::new(1.4, c));
            cv.text_bold(x + w / 2.0, y + 20.0, Align2::CENTER_CENTER, t, 13.0, p.fg);
            cv.text(x + w / 2.0, y + 40.0, Align2::CENTER_CENTER, sub, 10.5, p.fg2);
        };
        let ar = |pts: &[(f32, f32)], c| {
            cv.line(pts, c, 2.0);
            let (x, y) = pts[pts.len() - 1];
            cv.line(&[(x - 8.0, y - 4.0), (x, y), (x - 8.0, y + 4.0)], c, 2.0);
        };
        bx(10.0, 20.0, 150.0, "ПК: UART1", "38400, кадры с CRC", p.clk);
        bx(220.0, 20.0, 170.0, "USART1 IRQ", "prio 5, по 1 байту", p.pwr);
        bx(450.0, 20.0, 150.0, "uartQueue", "очередь 100 байт", p.sig);
        bx(660.0, 20.0, 170.0, "Uart1Task", "пауза 20 мс = конец кадра", p.accent);
        ar(&[(160.0, 48.0), (220.0, 48.0)], p.clk);
        ar(&[(390.0, 48.0), (450.0, 48.0)], p.pwr);
        ar(&[(600.0, 48.0), (660.0, 48.0)], p.sig);
        if crate::core::boards::cur().spi_mem.is_some() {
            bx(860.0, 20.0, 130.0, "SPI NOR (SPI1)", "команда 0x02", p.dig);
            ar(&[(830.0, 48.0), (860.0, 48.0)], p.accent);
        }
        cv.line(&[(745.0, 76.0), (745.0, 110.0), (85.0, 110.0), (85.0, 76.0)], p.accent, 2.0);
        cv.line(&[(77.0, 84.0), (85.0, 76.0), (93.0, 84.0)], p.accent, 2.0);
        cv.text(415.0, 104.0, Align2::CENTER_BOTTOM, "ответ 01 · статус · данные · CRC", 11.0, p.accent);
        bx(220.0, 160.0, 170.0, "defaultTask", "Tick 1 с, DIAG 5 с", p.accent);
        bx(450.0, 160.0, 150.0, "log_mutex", "один писатель", p.sig);
        bx(660.0, 160.0, 170.0, &format!("{} → ПК", crate::core::boards::cur().log_uart), "115200, лог", p.refc);
        ar(&[(390.0, 188.0), (450.0, 188.0)], p.accent);
        ar(&[(600.0, 188.0), (660.0, 188.0)], p.sig);
        bx(10.0, 160.0, 150.0, "LedTask", "PC13 раз в 1 с", p.warn);
        cv.text(870.0, 175.0, Align2::LEFT_TOP, "сбой → FAULT", 11.0, p.err);
        cv.text(870.0, 192.0, Align2::LEFT_TOP, "+ g_diag (.noinit)", 11.0, p.err);
    });
}

/// Live task table from TASKS: state, priority, least free stack and the
/// share of CPU time since the previous reply.
fn live_tasks(ui: &mut egui::Ui, sh: &Shared, t: &proto::Tasks) {
    let p = sh.pal;
    let cpu = sh.st.tasks_prev.as_ref().map(|o| t.cpu_since(o)).unwrap_or_default();
    let share = |name: &str| cpu.iter().find(|c| c.0 == name).map(|c| c.1);
    let kind = FwKind::from_task_names(t.tasks.iter().map(|x| x.name.as_str()));
    let sl = kind == FwKind::Superloop;
    let emb = kind == FwKind::Embassy;
    if let Some(idle) = share(kind.idle_name()) {
        let load = 1.0 - idle;
        ui.horizontal(|ui| {
            ui.label("Загрузка процессора");
            gauge(ui, &p, load, &format!("{:.1} % (простой {:.1} %)", load * 100.0, idle * 100.0), level(&p, load), 260.0);
        });
    }
    let mut rows: Vec<&proto::TaskInfo> = t.tasks.iter().collect();
    rows.sort_by(|a, b| b.prio.cmp(&a.prio).then(a.name.cmp(&b.name)));
    egui::Grid::new("live_tasks").num_columns(5).striped(true).spacing([12.0, 5.0]).show(ui, |ui| {
        let heads = if sl {
            ["Задание", "В последнем проходе", "Приоритет", "Стек свободно (мин.)", "Время процессора"]
        } else {
            ["Задача", "Состояние", "Приоритет", "Стек свободно (мин.)", "Время процессора"]
        };
        for h in heads {
            ui.label(RichText::new(h).strong().color(p.fg2));
        }
        ui.end_row();
        for r in rows {
            let kernel = r.name == "IDLE" || r.name.starts_with("Tmr") || r.name == "loop" || (emb && r.name == "idle");
            ui.label(RichText::new(&r.name).monospace().strong().color(if kernel { p.muted } else { p.fg }));
            let state = if sl { if r.state == 0 { "выполнялось" } else { "ждёт своего времени" } } else { proto::task_state_ru(r.state) };
            ui.label(RichText::new(state).color(match r.state {
                0 => p.ok,
                1 => p.accent,
                _ => p.fg2,
            }));
            ui.label(if sl || emb { "—".to_string() } else { r.prio.to_string() });
            if (sl || emb) && r.stack_free == 0 {
                ui.label(RichText::new("общий MSP").small().color(p.muted));
            } else {
                ui.label(RichText::new(format!("{} Б", r.stack_free)).monospace().color(if r.stack_free < 128 { p.err } else { p.fg }));
            }
            match share(&r.name) {
                Some(s) => gauge(ui, &p, s, &format!("{:.1} %", s * 100.0), if kernel { p.muted } else { p.accent }, 150.0),
                None => {
                    ui.label(RichText::new("ждём второй ответ").small().color(p.muted));
                }
            }
            ui.end_row();
        }
    });
    if emb {
        hint(ui, &p, "idle — исполнитель спит (WFE), пока прерывание или таймер не разбудит задачу. Приоритетов нет: задачи кооперативные, уступают на .await. Своих стеков у задач нет — их состояние лежит в статической памяти, стек один (MSP).");
        return;
    }
    if sl {
        hint(ui, &p, "loop — время цикла между заданиями (опрос, «простой» суперцикла). Приоритетов нет: задания идут по очереди, каждое не должно ждать. Стек у всех один — MSP.");
        return;
    }
    hint(
        ui,
        &p,
        "Состояние — на момент ответа: «выполняется» всегда у задачи UART, она и отвечает. Время — доля между двумя последними опросами. Стек: меньше 128 Б свободно — пора увеличивать. Имена обрезаны до 8 символов.",
    );
}

/// Interrupt counters with their rate, task switches and the main-stack
/// high-water mark.
fn activity(ui: &mut egui::Ui, sh: &Shared, t: f64, s: &proto::Stats, kind: FwKind) {
    let sl = kind == FwKind::Superloop;
    let emb = kind == FwKind::Embassy;
    let p = sh.pal;
    let prev = sh.st.stats_prev.filter(|(t0, _)| t - t0 > 0.2);
    ui.columns(2, |cols| {
        let ui = &mut cols[0];
        egui::Grid::new("irq_stats").num_columns(3).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
            for h in ["Источник", "Всего с загрузки", "В секунду"] {
                ui.label(RichText::new(h).strong().color(p.fg2));
            }
            ui.end_row();
            let old = prev.map(|(_, o)| o.rows());
            for (i, (name, what, total)) in s.rows().iter().enumerate() {
                // the superloop build has no SysTick and counts loop passes in place of task switches
                let (name, what) = match (sl, emb, i) {
                    (true, _, 0) => ("SysTick", "не используется: FreeRTOS в этой сборке нет, тик HAL идёт от TIM1"),
                    (true, _, 4) => ("проходы цикла", "сколько раз выполнен for(;;) суперцикла"),
                    (_, true, 0) => ("SysTick", "не используется: FreeRTOS в этой сборке нет"),
                    (_, true, 1) => ("TIM1", "не используется: время Embassy идёт от будильников TIM2, тика 1 кГц нет"),
                    (_, true, 4) => ("опросы задач", "сколько раз исполнитель Embassy опросил задачу"),
                    _ => (*name, *what),
                };
                ui.label(RichText::new(name).monospace().strong()).on_hover_text(what);
                ui.label(RichText::new(total.to_string()).monospace());
                match (prev, &old) {
                    (Some((t0, _)), Some(o)) => {
                        let rate = total.wrapping_sub(o[i].2) as f64 / (t - t0);
                        // both ticks must run at 1 kHz; anything else is a fault of the clock setup
                        let must_tick = i < 2 && !emb && !(sl && i == 0);
                        let off = must_tick && !(900.0..1100.0).contains(&rate);
                        ui.label(RichText::new(format!("{rate:.0}")).monospace().color(if off { p.err } else { p.fg }));
                    }
                    _ => {
                        ui.label(RichText::new("ждём второй ответ").small().color(p.muted));
                    }
                }
                ui.end_row();
            }
        });
        let ui = &mut cols[1];
        let (size, free) = (s.msp_size.max(1) as f32, s.msp_free as f32);
        let used = size - free;
        ui.label("Главный стек (MSP): пик использования");
        gauge(ui, &p, used / size, &format!("{used:.0} из {size:.0} Б, не тронуто {free:.0} Б"), level(&p, used / size), ui.available_width().min(360.0));
        hint(
            ui,
            &p,
            "На этом стеке работают все прерывания и main() до запуска задач. Прошивка при старте заполняет область меткой и считает, сколько осталось нетронутым. 0 Б — стек вышел за отведённую область.",
        );
    });
}
