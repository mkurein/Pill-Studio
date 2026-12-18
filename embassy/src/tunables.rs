//! Tunables: values meant to be changed by hand. Pill Studio shows every line
//! marked "studio:" on its «Правка кода» screen, edits the number in place,
//! then builds and flashes. Format (keep it on one line):
//!
//!   pub const NAME: type = value; // studio: caption | min..max | unit
//!
//! The C builds keep the same values in Core/Inc/tunables.h.

pub const LED_TOGGLE_MS: u64 = 1000; // studio: Светодиод PC13: переключать каждые | 50..5000 | мс
