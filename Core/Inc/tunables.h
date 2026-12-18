/*
 * Tunables: values meant to be changed by hand. Pill Studio shows every line
 * marked "studio:" on its «Правка кода» screen, edits the number in place,
 * then builds and flashes. Format (keep it on one line):
 *
 *   #define NAME value  // studio: caption | min..max | unit
 *
 * The Rust/Embassy build keeps the same values in embassy/src/tunables.rs.
 */
#ifndef TUNABLES_H
#define TUNABLES_H

#define LED_TOGGLE_MS 1000u  // studio: Светодиод PC13: переключать каждые | 50..5000 | мс

#endif /* TUNABLES_H */
