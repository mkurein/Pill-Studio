//! What the Embassy executor does, from its trace hooks (feature "trace"):
//! CPU time and the longest poll of each task, polls (ctx_switches), poll rounds
//! (loop_count, loop_last_us, loop_max_us). The TASKS reply is built from it,
//! in the same format as the FreeRTOS and superloop builds.
//!
//! Tasks are told apart by the order they are created: main (the "sys" task,
//! it never ends), then uart, led and log, as spawned in main.rs.

use core::sync::atomic::{AtomicU32, Ordering};

use cortex_m::peripheral::DWT;

use crate::board;
use crate::diag::{dget, dinc, dset};

pub const N: usize = 4;
/// Index by creation order; the TASKS reply lists uart, led, sys, log, then idle.
pub const SYS: usize = 0;
pub const UART: usize = 1;
pub const LED: usize = 2;
pub const LOG: usize = 3;
const NAMES: [&str; N] = ["sys", "uart", "led", "log"];
/// job_max_us[] in g_diag: 0 uart, 1 led, 2 sys (as in the superloop); log has none
const JOB: [usize; N] = [2, 0, 1, usize::MAX];

const ST_RUNNING: u32 = 0;
const ST_READY: u32 = 1;
const ST_BLOCKED: u32 = 2;

static CREATED: AtomicU32 = AtomicU32::new(0);
static IDS: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
static STATE: [AtomicU32; N] = [const { AtomicU32::new(ST_BLOCKED) }; N];
static AGAIN: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
static STARTED: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
/// CPU time per task in microseconds plus the remainder in cycles
static RUN_US: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
static RUN_REM: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
static ROUND_START: AtomicU32 = AtomicU32::new(0);

/// DWT cycle counter: the executor and the hooks run in thread mode.
pub fn start() {
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
}

fn now() -> u32 {
    DWT::cycle_count()
}

fn us(cycles: u32) -> u32 {
    cycles / board::SYSCLK_MHZ
}

fn slot(task_id: u32) -> Option<usize> {
    IDS.iter().position(|id| id.load(Ordering::Relaxed) == task_id)
}

#[no_mangle]
fn _embassy_trace_task_new(_executor_id: u32, task_id: u32) {
    let n = CREATED.fetch_add(1, Ordering::Relaxed) as usize;
    if let Some(id) = IDS.get(n) {
        id.store(task_id, Ordering::Relaxed);
    }
}

#[no_mangle]
fn _embassy_trace_task_end(_executor_id: u32, task_id: u32) {
    if let Some(i) = slot(task_id) {
        STATE[i].store(ST_BLOCKED, Ordering::Relaxed);
    }
}

#[no_mangle]
fn _embassy_trace_task_exec_begin(_executor_id: u32, task_id: u32) {
    dinc!(ctx_switches);
    if let Some(i) = slot(task_id) {
        STATE[i].store(ST_RUNNING, Ordering::Relaxed);
        STARTED[i].store(now(), Ordering::Relaxed);
    }
}

#[no_mangle]
fn _embassy_trace_task_exec_end(_executor_id: u32, task_id: u32) {
    if let Some(i) = slot(task_id) {
        let spent = now().wrapping_sub(STARTED[i].load(Ordering::Relaxed));
        let rem = RUN_REM[i].load(Ordering::Relaxed) + spent % board::SYSCLK_MHZ;
        RUN_REM[i].store(rem % board::SYSCLK_MHZ, Ordering::Relaxed);
        RUN_US[i].fetch_add(us(spent) + rem / board::SYSCLK_MHZ, Ordering::Relaxed);
        let mut max = dget!(job_max_us);
        if let Some(m) = max.get_mut(JOB[i]) {
            if us(spent) > *m {
                *m = us(spent);
                dset!(job_max_us, max);
            }
        }
        let again = AGAIN[i].swap(0, Ordering::Relaxed) != 0;
        STATE[i].store(if again { ST_READY } else { ST_BLOCKED }, Ordering::Relaxed);
    }
}

#[no_mangle]
fn _embassy_trace_task_ready_begin(_executor_id: u32, task_id: u32) {
    // may run in an interrupt; a race of a few cycles is fine for diagnostics
    if let Some(i) = slot(task_id) {
        if STATE[i].load(Ordering::Relaxed) == ST_RUNNING {
            AGAIN[i].store(1, Ordering::Relaxed);
        } else {
            STATE[i].store(ST_READY, Ordering::Relaxed);
        }
    }
}

#[no_mangle]
fn _embassy_trace_poll_start(_executor_id: u32) {
    ROUND_START.store(now(), Ordering::Relaxed);
}

#[no_mangle]
fn _embassy_trace_executor_idle(_executor_id: u32) {
    let dt = us(now().wrapping_sub(ROUND_START.load(Ordering::Relaxed)));
    dinc!(loop_count);
    dset!(loop_last_us, dt);
    if dt > dget!(loop_max_us) {
        dset!(loop_max_us, dt);
    }
}

/// TASKS reply: run_us u32, count u8, records of 16 B (name[8], state, prio,
/// stack_free u16, run_us u32). Tasks have no stacks of their own: 0; "idle"
/// (time outside task polls, including active idle on F103) carries the free main stack.
pub fn tasks(out: &mut [u8], msp_free: u32) -> usize {
    let total = embassy_time::Instant::now().as_micros() as u32;
    let order = [UART, LED, SYS, LOG];
    let mut busy = 0u32;
    let mut n = 5;
    out[..4].copy_from_slice(&total.to_le_bytes());
    out[4] = 5;
    for &i in &order {
        let run = RUN_US[i].load(Ordering::Relaxed);
        busy = busy.wrapping_add(run);
        record(&mut out[n..n + 16], NAMES[i], STATE[i].load(Ordering::Relaxed) as u8, 0, run);
        n += 16;
    }
    record(&mut out[n..n + 16], "idle", ST_READY as u8, msp_free as u16, total.wrapping_sub(busy));
    n + 16
}

fn record(r: &mut [u8], name: &str, state: u8, free: u16, run: u32) {
    r.fill(0);
    let nb = name.as_bytes();
    r[..nb.len().min(8)].copy_from_slice(&nb[..nb.len().min(8)]);
    r[8] = state;
    r[9] = 0;
    r[10..12].copy_from_slice(&free.to_le_bytes());
    r[12..16].copy_from_slice(&run.to_le_bytes());
}
