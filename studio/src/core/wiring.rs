//! `wiring.json` in a firmware project: how this board is wired to other boards.
//! Written by the project that owns the firmware (PLL Studio's Black Pill SPI bridge
//! ships one); Pill Studio only reads it and draws it on «Обзор».

use serde::Deserialize;
use std::path::Path;

pub const FILE: &str = "wiring.json";

#[derive(Deserialize, Clone, Debug, Default)]
pub struct Mcu {
    pub name: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub left: Vec<String>,
    #[serde(default)]
    pub right: Vec<String>,
    #[serde(default)]
    pub swd: Vec<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Board {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Wire {
    pub pin: String,
    pub board: String,
    pub to: String,
    #[serde(default)]
    pub signal: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Wiring {
    pub title: String,
    pub mcu: Mcu,
    pub boards: Vec<Board>,
    pub wires: Vec<Wire>,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl Wiring {
    pub fn board(&self, id: &str) -> Option<&Board> {
        self.boards.iter().find(|b| b.id == id)
    }
}

/// `None` when the project has no wiring.json; `Some(Err)` when it does not parse.
pub fn load(project_dir: &str) -> Option<Result<Wiring, String>> {
    let path = Path::new(project_dir).join(FILE);
    let text = std::fs::read_to_string(&path).ok()?;
    Some(serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display())))
}

/// `#rrggbb` → RGB.
pub fn rgb(hex: &str) -> Option<[u8; 3]> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(h, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// A5 → PA5, as printed on the board; GND, 3V3, DIO stay as they are.
pub fn pin_name(p: &str) -> String {
    let b = p.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'A' | b'B' | b'C') && p[1..].chars().all(|c| c.is_ascii_digit()) {
        format!("P{p}")
    } else {
        p.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pll_bridge_wiring_parses() {
        let dir = concat!(env!("HOME"), "/Project/PLL-Studio/firmware/blackpill_bridge");
        let Some(w) = load(dir) else { return }; // no PLL Studio checkout on this machine
        let w = w.unwrap();
        assert_eq!(w.mcu.left.len(), 20);
        assert_eq!(w.mcu.right.len(), 20);
        assert!(w.wires.iter().any(|x| x.pin == "A5" && x.board == "evb"));
        for x in &w.wires {
            assert!(w.board(&x.board).is_some(), "{x:?}");
            assert!(rgb(&x.color).is_some(), "{x:?}");
        }
        assert_eq!(pin_name("A10"), "PA10");
        assert_eq!(pin_name("GND"), "GND");
    }
}
