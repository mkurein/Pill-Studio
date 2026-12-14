//! g_diag, watchdog, PVD, main stack and fault record: Core/Src/diag.c in Rust.
//!
//! The layout of `g_diag` is the C `diag_t` word for word (46 words, DIAG_MAGIC
//! 0xD1A60005), so tools/hil.py and Pill Studio read it over SWD unchanged.
//! It lives in `.uninit` (cortex-m-rt): not cleared by a reset, like `.noinit` in C.

use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::board::{self, rd, wr, modify};

pub const DIAG_MAGIC: u32 = 0xD1A6_0005;
pub const DIAG_FAULT_MAGIC: u32 = 0x0FA0_17ED;

pub const ERR_HARDFAULT: u32 = 2;
pub const ERR_ASSERT: u32 = 8; // panic!: file in fault_task, line in fault_line

pub const FW_KIND_EMBASSY: u32 = 2;

pub const WDG_DEFAULT: u32 = 1; // the sys task
pub const WDG_LED: u32 = 2;
pub const WDG_UART: u32 = 4;
pub const WDG_ALL: u32 = 7;

#[repr(C)]
pub struct Diag {
    pub magic: u32,
    pub boot_count: u32,
    pub reset_cause: u32,
    pub heartbeat: u32,
    pub fault_magic: u32,
    pub error_code: u32,
    pub fault_pc: u32,
    pub fault_lr: u32,
    pub fault_cfsr: u32,
    pub fault_hfsr: u32,
    pub fault_bfar: u32,
    pub fault_mmfar: u32,
    pub fault_task: [u8; 16],
    pub rx_frames: u32,
    pub rx_crc_err: u32,
    pub rx_overflow: u32,
    pub uart_err: u32,
    pub queue_full: u32,
    pub last_cmd: u32,
    // Shared g_diag words 22/23; reserved (zero) on F103.
    pub spi_ok: u32,
    pub spi_fail: u32,
    pub fault_line: u32,
    pub rst_soft: u32,
    pub rst_pin: u32,
    pub rst_power: u32,
    pub rst_wdg: u32,
    pub queue_peak: u32,
    pub wdg_missing: u32,
    pub pvd_count: u32,
    pub pvd_ms: u32,
    pub msp_free: u32,
    pub msp_size: u32,
    /// Embassy: task polls (the closest thing to a context switch)
    pub ctx_switches: u32,
    /// no SysTick: 0
    pub irq_systick: u32,
    /// no HAL tick timer: 0 (embassy-time runs on TIM2 alarms, not a 1 kHz tick)
    pub irq_tick: u32,
    pub irq_usart1: u32,
    /// 2 = Embassy (0 FreeRTOS, 1 superloop)
    pub fw_kind: u32,
    /// Embassy: executor wake-ups (poll rounds) since boot
    pub loop_count: u32,
    /// Embassy: length of the last / the longest poll round
    pub loop_last_us: u32,
    pub loop_max_us: u32,
    /// longest single poll of the uart, led and sys task
    pub job_max_us: [u32; 3],
}

const _: () = assert!(core::mem::size_of::<Diag>() == 46 * 4);

#[no_mangle]
#[link_section = ".uninit.g_diag"]
#[used]
pub static mut g_diag: core::mem::MaybeUninit<Diag> = core::mem::MaybeUninit::uninit();

#[inline(always)]
pub fn p() -> *mut Diag {
    addr_of_mut!(g_diag) as *mut Diag
}

/// Read a field: `dget!(rx_frames)`
macro_rules! dget {
    ($f:ident) => {
        unsafe { core::ptr::addr_of!((*$crate::diag::p()).$f).read_volatile() }
    };
}
/// Write a field: `dset!(rx_frames, 0)`
macro_rules! dset {
    ($f:ident, $v:expr) => {
        unsafe { core::ptr::addr_of_mut!((*$crate::diag::p()).$f).write_volatile($v) }
    };
}
/// Add one: `dinc!(rx_frames)`
macro_rules! dinc {
    ($f:ident) => {
        {
            let v = dget!($f).wrapping_add(1);
            dset!($f, v)
        }
    };
}
pub(crate) use {dget, dinc, dset};

// ---- main stack ----------------------------------------------------------
// Embassy runs every task and interrupt on the one main stack (MSP). The top
// MSP_WATCH bytes below _stack_start are painted at boot; what is still paint
// was never used.
pub const MSP_WATCH: u32 = 2048;
const MSP_PATTERN: u32 = 0xA5A5_A5A5;

extern "C" {
    static _stack_start: u32;
}

fn msp_lo() -> *mut u32 {
    (core::ptr::addr_of!(_stack_start) as usize - MSP_WATCH as usize) as *mut u32
}

pub fn msp_fill() {
    let lo = msp_lo();
    let sp = (cortex_m::register::msp::read() as usize - 64) as *mut u32;
    let mut q = lo;
    while q < sp {
        unsafe { q.write_volatile(MSP_PATTERN) };
        q = q.wrapping_add(1);
    }
}

pub fn msp_free() -> u32 {
    let lo = msp_lo();
    let top = core::ptr::addr_of!(_stack_start) as *mut u32;
    let mut q = lo;
    while q < top && unsafe { q.read_volatile() } == MSP_PATTERN {
        q = q.wrapping_add(1);
    }
    (q as usize - lo as usize) as u32
}

// ---- boot ----------------------------------------------------------------
/// RCC_CSR at boot, flags cleared (RMVF), as in main.c USER CODE 1.
pub fn take_reset_cause() -> u32 {
    let csr = rd(board::RCC_CSR);
    modify(board::RCC_CSR, |v| v | (1 << 24));
    csr
}

pub fn boot(reset_cause: u32) {
    if dget!(magic) != DIAG_MAGIC {
        // first boot after power-on: RAM content is random
        unsafe { core::ptr::write_bytes(p() as *mut u8, 0, core::mem::size_of::<Diag>()) };
        dset!(magic, DIAG_MAGIC);
    }
    dinc!(boot_count);
    dset!(reset_cause, reset_cause);
    // RCC_CSR: 31 LPWR, 30 WWDG, 29 IWDG, 28 SFT, 27 POR, 26 PIN, 25 BOR (F4)
    if reset_cause & ((1 << 29) | (1 << 30)) != 0 {
        dinc!(rst_wdg);
    } else if reset_cause & (1 << 28) != 0 {
        dinc!(rst_soft);
    } else if reset_cause & ((1 << 27) | (1 << 25)) != 0 {
        if dget!(boot_count) > 1 {
            dinc!(rst_power);
        }
    } else if reset_cause & (1 << 26) != 0 {
        dinc!(rst_pin);
    }
    dset!(heartbeat, 0);
    dset!(rx_frames, 0);
    dset!(rx_crc_err, 0);
    dset!(rx_overflow, 0);
    dset!(uart_err, 0);
    dset!(queue_full, 0);
    dset!(last_cmd, 0);
    dset!(spi_ok, 0);
    dset!(spi_fail, 0);
    dset!(queue_peak, 0);
    dset!(ctx_switches, 0);
    dset!(irq_systick, 0);
    dset!(irq_tick, 0);
    dset!(irq_usart1, 0);
    dset!(fw_kind, FW_KIND_EMBASSY);
    dset!(loop_count, 0);
    dset!(loop_last_us, 0);
    dset!(loop_max_us, 0);
    dset!(job_max_us, [0; 3]);
    dset!(msp_size, MSP_WATCH);
    dset!(msp_free, msp_free());
}

pub fn fault_clear() {
    dset!(fault_magic, 0);
    dset!(error_code, 0);
    dset!(fault_line, 0);
    dset!(wdg_missing, 0);
}

// ---- watchdog --------------------------------------------------------------
static WDG_ALIVE: AtomicU32 = AtomicU32::new(0);
static WDG_MISSES: AtomicU32 = AtomicU32::new(0);

/// IWDG about 4 s (F1, LSI 40 kHz) / 5 s (F4, 32 kHz), frozen while a debugger halts the core.
pub fn wdg_start() {
    modify(board::DBG_IWDG.0, |v| v | board::DBG_IWDG.1);
    wr(board::IWDG, 0xCCCC);
    wr(board::IWDG, 0x5555);
    wr(board::IWDG + 0x04, 4); // PR: LSI / 64
    wr(board::IWDG + 0x08, 2500); // RLR
    let mut guard = 200_000u32;
    while rd(board::IWDG + 0x0C) != 0 && guard > 0 {
        guard -= 1;
    }
    wr(board::IWDG, 0xAAAA);
}

pub fn wdg_alive(task: u32) {
    WDG_ALIVE.fetch_or(task, Ordering::Relaxed);
}

/// Once a second from the sys task: feed IWDG only if every task checked in.
pub fn wdg_supervise() {
    dset!(msp_free, msp_free());
    wdg_alive(WDG_DEFAULT);
    let seen = cortex_m::interrupt::free(|_| {
        let seen = WDG_ALIVE.load(Ordering::Relaxed) & WDG_ALL;
        if seen == WDG_ALL {
            WDG_ALIVE.store(0, Ordering::Relaxed);
        }
        seen
    });
    if seen == WDG_ALL {
        WDG_MISSES.store(0, Ordering::Relaxed);
        wr(board::IWDG, 0xAAAA);
    } else if WDG_MISSES.fetch_add(1, Ordering::Relaxed) + 1 >= 2 {
        dset!(wdg_missing, WDG_ALL & !seen); // who to blame after the reset
    }
}

// ---- PVD -------------------------------------------------------------------
pub fn pvd_start() {
    use embassy_stm32::interrupt::{self, InterruptExt, Priority};
    modify(board::RCC_APB1ENR, |v| v | (1 << 28)); // PWREN
    let _ = rd(board::RCC_APB1ENR);
    modify(board::PWR_CR, |v| (v & !(7 << 5)) | (7 << 5)); // PLS = 2.9 V
    modify(board::PWR_CR, |v| v | (1 << 4)); // PVDE
    wr(board::EXTI + 0x14, 1 << 16); // PR
    modify(board::EXTI + 0x08, |v| v | (1 << 16)); // RTSR: VDD falls below the level
    modify(board::EXTI + 0x00, |v| v | (1 << 16)); // IMR
    interrupt::PVD.set_priority(Priority::P4);
    interrupt::PVD.unpend();
    unsafe { interrupt::PVD.enable() };
}

/// FAULT 4: a software PVD event, as if VDD dipped.
pub fn pvd_fake() {
    modify(board::EXTI + 0x10, |v| v | (1 << 16)); // SWIER
}

pub struct PvdIrq;
impl embassy_stm32::interrupt::typelevel::Handler<embassy_stm32::interrupt::typelevel::PVD> for PvdIrq {
    unsafe fn on_interrupt() {
        wr(board::EXTI + 0x14, 1 << 16);
        dinc!(pvd_count);
        dset!(pvd_ms, embassy_time::Instant::now().as_millis() as u32);
    }
}

/// Runs before embassy's own USART1 handler: counts the interrupt and line errors
/// (SR bits PE, FE, NE, ORE), which the buffered driver would only drop.
pub struct Usart1Count;
impl embassy_stm32::interrupt::typelevel::Handler<embassy_stm32::interrupt::typelevel::USART1> for Usart1Count {
    unsafe fn on_interrupt() {
        dinc!(irq_usart1);
        if rd(board::USART1) & 0x0F != 0 {
            dinc!(uart_err);
        }
    }
}

// ---- faults ----------------------------------------------------------------
/// Polling output on the log UART through registers: safe with IRQs off.
pub fn puts_raw(s: &str) {
    let base = board::LOG_USART;
    if rd(base + 0x0C) & (1 << 13) == 0 {
        return; // UE: not initialised yet
    }
    for &b in s.as_bytes() {
        let mut guard = 100_000u32;
        while rd(base) & (1 << 7) == 0 && guard > 0 {
            guard -= 1;
        }
        wr(base + 0x04, b as u32);
    }
    let mut guard = 100_000u32;
    while rd(base) & (1 << 6) == 0 && guard > 0 {
        guard -= 1;
    }
}

fn put_hex(name: &str, v: u32) {
    let mut s: heapless::String<24> = heapless::String::new();
    let _ = core::fmt::write(&mut s, format_args!("{}=0x{:08X} ", name, v));
    puts_raw(&s);
}

const SCB_CFSR: usize = 0xE000_ED28;
const SCB_HFSR: usize = 0xE000_ED2C;
const SCB_MMFAR: usize = 0xE000_ED34;
const SCB_BFAR: usize = 0xE000_ED38;

/// Record the fault and stay here with IRQs off: the watchdog restarts the
/// board in a few seconds and PREV_FAULT is printed at the next boot.
pub fn fault(code: u32, pc: u32, lr: u32, task: &str) -> ! {
    cortex_m::interrupt::disable();
    dset!(fault_magic, DIAG_FAULT_MAGIC);
    dset!(error_code, code);
    if code != ERR_ASSERT {
        dset!(fault_line, 0);
    }
    dset!(fault_pc, pc);
    dset!(fault_lr, lr);
    dset!(fault_cfsr, rd(SCB_CFSR));
    dset!(fault_hfsr, rd(SCB_HFSR));
    dset!(fault_bfar, rd(SCB_BFAR));
    dset!(fault_mmfar, rd(SCB_MMFAR));
    let mut name = [0u8; 16];
    for (d, s) in name.iter_mut().zip(task.bytes().take(15)) {
        *d = s;
    }
    dset!(fault_task, name);

    puts_raw("\r\nFAULT ");
    put_hex("code", code);
    put_hex("pc", pc);
    put_hex("lr", lr);
    put_hex("cfsr", rd(SCB_CFSR));
    put_hex("hfsr", rd(SCB_HFSR));
    put_hex("bfar", rd(SCB_BFAR));
    if !task.is_empty() {
        puts_raw("task=");
        puts_raw(task);
    }
    puts_raw("\r\n");
    loop {
        cortex_m::asm::nop();
    }
}

#[cortex_m_rt::exception]
unsafe fn HardFault(ef: &cortex_m_rt::ExceptionFrame) -> ! {
    fault(ERR_HARDFAULT, ef.pc(), ef.lr(), "")
}

/// panic! is the Rust configASSERT: file name (no path) and line go to g_diag.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    let (file, line) = info.location().map(|l| (l.file(), l.line())).unwrap_or(("?", 0));
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    dset!(fault_line, line);
    fault(ERR_ASSERT, 0, 0, base)
}
