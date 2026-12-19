//! «Соединение плат» on «Обзор»: draws the project's wiring.json — the MCU board with its
//! headers, the boards it is wired to, coloured wires, a table and the steps.
//! The same file and the same layout as PLL Studio's BridgeWiring.tsx.

use crate::core::wiring::{self, Wire, Wiring};
use crate::theme::Pal;
use crate::widgets::*;
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Shape, Stroke, StrokeKind, Vec2};

const PIN0: f32 = 100.0;
const STEP: f32 = 20.0;
const LX: f32 = 410.0;
const RX: f32 = 590.0;
const SWD_Y: f32 = 520.0;

fn swd_x(i: usize) -> f32 {
    455.0 + i as f32 * 30.0
}

/// (x0, x1, y0, row pitch) of a board box, same as the web version. Any board
/// other than the USB-UART and the ST-Link is the target (EVB, click, …) on the right.
fn boxdef(id: &str) -> Option<(f32, f32, f32, f32)> {
    match id {
        "uart" => Some((20.0, 250.0, 140.0, 40.0)),
        "stlink" => Some((20.0, 250.0, 360.0, 36.0)),
        _ => Some((760.0, 985.0, 60.0, 40.0)),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
    Swd,
}

fn mcu_pin(w: &Wiring, x: &Wire) -> Option<(Pos2, Side)> {
    if x.board == "stlink" {
        let i = w.mcu.swd.iter().position(|p| p == &x.pin)?;
        return Some((Pos2::new(swd_x(i), SWD_Y), Side::Swd));
    }
    let side = w.board(&x.board).map(|b| b.side.as_str()).unwrap_or("right");
    let order = if side == "left" { [Side::Left, Side::Right] } else { [Side::Right, Side::Left] };
    for s in order {
        let list = if s == Side::Left { &w.mcu.left } else { &w.mcu.right };
        if let Some(i) = list.iter().position(|p| p == &x.pin) {
            return Some((Pos2::new(if s == Side::Left { LX } else { RX }, PIN0 + i as f32 * STEP), s));
        }
    }
    None
}

fn color(x: &Wire, p: &Pal) -> Color32 {
    wiring::rgb(&x.color).map(|[r, g, b]| Color32::from_rgb(r, g, b)).unwrap_or(p.fg2)
}

/// Row on its board box and channel of each wire, chosen so that wires do not cross:
/// rows follow the order of the pins on the header; wires going up take the channels
/// nearest the MCU first (top pin first), wires going down the outer ones (bottom pin
/// first). The same rule as PLL Studio's BridgeWiring.tsx.
fn layout(w: &Wiring) -> (Vec<usize>, Vec<usize>) {
    let n = w.wires.len();
    let (mut row, mut chan) = (vec![0; n], vec![0; n]);
    for b in &w.boards {
        let Some((_, _, y0, pitch)) = boxdef(&b.id) else { continue };
        let mut ws: Vec<(usize, Pos2, Side)> =
            w.wires.iter().enumerate().filter(|(_, x)| x.board == b.id).filter_map(|(i, x)| mcu_pin(w, x).map(|(p, s)| (i, p, s))).collect();
        if ws.is_empty() {
            continue;
        }
        let swd = ws[0].2 == Side::Swd;
        if swd {
            for (k, x) in ws.iter().enumerate() {
                row[x.0] = k;
                chan[x.0] = k;
            }
            continue;
        }
        ws.sort_by(|a, c| a.1.y.total_cmp(&c.1.y));
        for (r, x) in ws.iter().enumerate() {
            row[x.0] = r;
        }
        let ry = |i: usize| y0 + 42.0 + row[i] as f32 * pitch;
        let mut up: Vec<_> = ws.iter().filter(|x| x.1.y >= ry(x.0)).collect();
        let mut down: Vec<_> = ws.iter().filter(|x| x.1.y < ry(x.0)).collect();
        up.sort_by(|a, c| a.1.y.total_cmp(&c.1.y));
        down.sort_by(|a, c| c.1.y.total_cmp(&a.1.y));
        for (k, x) in up.into_iter().chain(down).enumerate() {
            chan[x.0] = k;
        }
    }
    (row, chan)
}

/// Polyline of each wire in layout units.
fn routes(w: &Wiring, row: &[usize], chan: &[usize]) -> Vec<Option<(Vec<Pos2>, Pos2, Side)>> {
    w.wires
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let b = w.board(&x.board)?;
            let (x0, x1, y0, pitch) = boxdef(&b.id)?;
            let (from, side) = mcu_pin(w, x)?;
            let k = chan[i] as f32;
            let ry = y0 + 42.0 + row[i] as f32 * pitch;
            let pts = if b.side == "right" {
                let c = 640.0 + k * 14.0;
                vec![from, Pos2::new(c, from.y), Pos2::new(c, ry), Pos2::new(x0, ry)]
            } else if side == Side::Swd {
                let cy = 556.0 + k * 9.0;
                let c = 300.0 - k * 13.0;
                vec![from, Pos2::new(from.x, cy), Pos2::new(c, cy), Pos2::new(c, ry), Pos2::new(x1, ry)]
            } else {
                let c = 362.0 - k * 14.0;
                vec![from, Pos2::new(c, from.y), Pos2::new(c, ry), Pos2::new(x1, ry)]
            };
            Some((pts, from, side))
        })
        .collect()
}

fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    (a + ab * t - p).length()
}

pub fn show(ui: &mut egui::Ui, p: &Pal, w: &Wiring, hot: &mut Option<usize>, steps: &mut bool) {
    let width = ui.available_width().min(1100.0);
    let s = width / 1000.0;
    let (resp, painter) = ui.allocate_painter(Vec2::new(width, 600.0 * s), Sense::hover());
    let o = resp.rect.min;
    let at = |q: Pos2| Pos2::new(o.x + q.x * s, o.y + q.y * s);
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(at(Pos2::new(x0, y0)), at(Pos2::new(x1, y1)));
    let font = |px: f32| FontId::proportional(px * s);
    let mono = |px: f32| FontId::monospace(px * s);
    let (row, chan) = layout(w);
    let routes = routes(w, &row, &chan);

    // Hover: nearest wire under the pointer.
    let mut new_hot = None;
    if let Some(ptr) = resp.hover_pos() {
        let mut best = 6.0 * s.max(0.6);
        for (i, r) in routes.iter().enumerate() {
            if let Some((pts, _, _)) = r {
                for seg in pts.windows(2) {
                    let d = seg_dist(ptr, at(seg[0]), at(seg[1]));
                    if d < best {
                        best = d;
                        new_hot = Some(i);
                    }
                }
            }
        }
    }
    if resp.hovered() {
        *hot = new_hot;
    }
    let dim = |i: usize| hot.is_some() && *hot != Some(i);

    // MCU board.
    let blue = wiring::rgb(&w.mcu.color).map(|[r, g, b]| Color32::from_rgb(r, g, b)).unwrap_or(Color32::from_rgb(0x1d, 0x3a, 0x7a));
    let short = if w.mcu.short.is_empty() { "MCU" } else { w.mcu.short.as_str() };
    let (chip1, chip2) = w.mcu.chip.split_at(w.mcu.chip.len().min(5));
    let silk = Color32::from_rgb(0xc9, 0xd6, 0xf5);
    painter.rect(rect(380.0, 40.0, 620.0, 545.0), CornerRadius::same((10.0 * s) as u8), blue, Stroke::new(1.0, Color32::from_rgb(0x4c, 0x6f, 0xc0)), StrokeKind::Inside);
    painter.rect_filled(rect(478.0, 28.0, 522.0, 48.0), CornerRadius::same(3), Color32::from_rgb(0x9a, 0xa3, 0xae));
    painter.text(at(Pos2::new(500.0, 66.0)), Align2::CENTER_CENTER, &w.mcu.usb, font(11.0), silk);
    painter.rect_filled(rect(465.0, 250.0, 535.0, 320.0), CornerRadius::same(3), Color32::from_rgb(0x11, 0x11, 0x11));
    painter.text(at(Pos2::new(500.0, 278.0)), Align2::CENTER_CENTER, chip1, font(10.0), Color32::LIGHT_GRAY);
    painter.text(at(Pos2::new(500.0, 292.0)), Align2::CENTER_CENTER, chip2, font(10.0), Color32::LIGHT_GRAY);
    painter.text(at(Pos2::new(500.0, 221.0)), Align2::CENTER_CENTER, short, font(13.0), Color32::WHITE);
    painter.text(at(Pos2::new(500.0, 496.0)), Align2::CENTER_CENTER, "SWD", font(10.0), silk);

    let used = |pos: Pos2| routes.iter().position(|r| r.as_ref().is_some_and(|(_, f, _)| (*f - pos).length() < 0.5));
    for (side, list, x) in [(Side::Left, &w.mcu.left, LX), (Side::Right, &w.mcu.right, RX)] {
        for (j, name) in list.iter().enumerate() {
            let pos = Pos2::new(x, PIN0 + j as f32 * STEP);
            let wi = used(pos);
            let (fill, txt) = match wi {
                Some(i) => (color(&w.wires[i], p).gamma_multiply(if dim(i) { 0.35 } else { 1.0 }), Color32::WHITE),
                None => (Color32::from_rgb(0x30, 0x3a, 0x55), silk.gamma_multiply(0.6)),
            };
            painter.circle(at(pos), 5.5 * s, fill, Stroke::new(0.8, Color32::from_gray(0x90)));
            let (tp, al) = if side == Side::Left { (Pos2::new(x + 11.0, pos.y), Align2::LEFT_CENTER) } else { (Pos2::new(x - 11.0, pos.y), Align2::RIGHT_CENTER) };
            painter.text(at(tp), al, name, mono(11.0), txt);
        }
    }
    for (j, name) in w.mcu.swd.iter().enumerate() {
        let pos = Pos2::new(swd_x(j), SWD_Y);
        let fill = used(pos).map(|i| color(&w.wires[i], p)).unwrap_or(Color32::from_rgb(0x30, 0x3a, 0x55));
        painter.rect_filled(Rect::from_center_size(at(pos), Vec2::splat(12.0 * s)), CornerRadius::ZERO, fill);
        painter.text(at(Pos2::new(pos.x, pos.y + 18.0)), Align2::CENTER_CENTER, name, mono(9.5), silk);
    }

    // Wires.
    for (i, r) in routes.iter().enumerate() {
        let Some((pts, _, _)) = r else { continue };
        let c = color(&w.wires[i], p).gamma_multiply(if dim(i) { 0.18 } else { 1.0 });
        let width = if *hot == Some(i) { 4.0 } else { 2.4 } * s.max(0.6);
        let pts: Vec<Pos2> = pts.iter().map(|q| at(*q)).collect();
        if w.wires[i].dir == "in" {
            painter.extend(Shape::dashed_line(&pts, Stroke::new(width, c), 7.0 * s, 4.0 * s));
        } else {
            painter.add(Shape::line(pts, Stroke::new(width, c)));
        }
    }

    // Other boards.
    for b in &w.boards {
        let Some((x0, x1, y0, pitch)) = boxdef(&b.id) else { continue };
        let rows: Vec<usize> = w.wires.iter().enumerate().filter(|(_, x)| x.board == b.id).map(|(i, _)| i).collect();
        // drawn at their routed row, not in file order
        let h = 30.0 + rows.len() as f32 * pitch + 10.0;
        let stroke = if boxdef(&b.id) == boxdef("target") { p.accent } else { p.line2 };
        painter.rect(rect(x0, y0, x1, y0 + h), CornerRadius::same((10.0 * s) as u8), p.panel2, Stroke::new(1.0, stroke), StrokeKind::Inside);
        painter.text(at(Pos2::new((x0 + x1) / 2.0, y0 + 20.0)), Align2::CENTER_CENTER, &b.name, font(12.5), p.fg);
        let right = b.side == "right";
        for &i in &rows {
            let y = y0 + 42.0 + row[i] as f32 * pitch;
            let x = if right { x0 } else { x1 };
            let a = if dim(i) { 0.35 } else { 1.0 };
            painter.circle_filled(at(Pos2::new(x, y)), 5.0 * s, color(&w.wires[i], p).gamma_multiply(a));
            let (tp, al) = if right { (Pos2::new(x + 12.0, y), Align2::LEFT_CENTER) } else { (Pos2::new(x - 12.0, y), Align2::RIGHT_CENTER) };
            painter.text(at(tp), al, &w.wires[i].to, font(11.5), p.fg.gamma_multiply(a));
        }
    }
    painter.text(at(Pos2::new(20.0, 590.0)), Align2::LEFT_CENTER, format!("Сплошная — от {short}, пунктир — к {short}. Наведите на провод."), font(10.5), p.muted);

    // What the hovered wire is.
    ui.add_space(4.0);
    match hot.and_then(|i| w.wires.get(i)) {
        Some(x) => {
            let arrow = match x.dir.as_str() {
                "in" => "←",
                "gnd" => "—",
                _ => "→",
            };
            let to = w.board(&x.board).map(|b| b.name.as_str()).unwrap_or("");
            let mut t = format!("{} ({}) {arrow} {to}: {}", wiring::pin_name(&x.pin), x.signal, x.to);
            if let Some(n) = &x.note {
                t.push_str(" · ");
                t.push_str(n);
            }
            ui.label(RichText::new(t).color(color(x, p)).strong());
        }
        None => hint(ui, p, &format!("{}. {}", w.mcu.name, w.mcu.note)),
    }

    ui.add_space(6.0);
    egui::Grid::new("wiring_grid").num_columns(5).striped(true).spacing([12.0, 3.0]).show(ui, |ui| {
        for h in [short, "Сигнал", "Куда", "Контакт", "Примечание"] {
            ui.label(RichText::new(h).small().color(p.muted));
        }
        ui.end_row();
        for (i, x) in w.wires.iter().enumerate() {
            let r = ui.label(RichText::new(format!("● {}", wiring::pin_name(&x.pin))).monospace().strong().color(color(x, p)));
            if r.hovered() {
                *hot = Some(i);
            }
            ui.label(RichText::new(&x.signal).monospace().color(p.fg2));
            ui.label(w.board(&x.board).map(|b| b.name.as_str()).unwrap_or(""));
            let arrow = match x.dir.as_str() {
                "in" => "← ",
                "gnd" => "",
                _ => "→ ",
            };
            ui.label(RichText::new(format!("{arrow}{}", x.to)).monospace());
            ui.label(RichText::new(x.note.as_deref().unwrap_or("")).small().color(p.muted));
            ui.end_row();
        }
    });
    for t in &w.warnings {
        ui.add_space(3.0);
        ui.label(RichText::new(format!("⚠ {t}")).color(p.warn));
    }
    ui.add_space(4.0);
    ui.checkbox(steps, "Порядок подключения по шагам");
    if *steps {
        for (n, t) in w.steps.iter().enumerate() {
            ui.label(format!("{}. {t}", n + 1));
        }
    }
    let notes: Vec<String> = w.boards.iter().map(|b| format!("{}: {}", b.name, b.note)).collect();
    hint(ui, p, &notes.join(" "));
}
