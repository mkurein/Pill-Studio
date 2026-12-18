//! primGPT firmware, third build: Rust + Embassy (make VARIANT=embassy).
//!
//! The same board behaviour as the FreeRTOS and superloop builds in C:
//! UART1 38400 binary protocol with CRC16-MODBUS (docs/PROTOCOL.md), W25Q64 (Black Pill), the text log on USART3 / USART6, g_diag
//! in RAM that survives a reset, watchdog by task check-in, PVD, fault injection.
//!
//! Three async tasks on one executor:
//!   uart  frames from USART1 (interrupt-buffered), a 20 ms gap ends a frame
//!   led   blink PC13 once a second
//!   sys   (main) heartbeat, watchdog supervisor, Tick / DIAG / EXEC log
//!   log   drains the log pipe to USART3 / USART6 by DMA, so no task blocks on it
//!
//! PING answers "<version> embassy"; g_diag.fw_kind = 2. See docs/EMBASSY.md.

#![no_std]
#![no_main]

mod board;
mod diag;
mod exec;
#[cfg(feature = "f411")]
mod nor;
mod tunables;
#[cfg(feature = "f411")]
type Storage = nor::Nor;
// The shared UART task takes no peripheral or storage space on Blue Pill.
#[cfg(feature = "f103")]
type Storage = ();

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_stm32::gpio::{Level, Output, Speed};
#[cfg(feature = "f411")]
use embassy_stm32::{spi, time::Hertz};
use embassy_stm32::usart::{self, BufferedUart, BufferedUartRx, BufferedUartTx, UartTx};
use embassy_stm32::mode::Async;
use embassy_stm32::{bind_interrupts, dma, peripherals};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::pipe::Pipe;
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embedded_io_async::{Read, Write};
use static_cell::StaticCell;

use diag::{dget, dinc, dset};

#[cfg(feature = "f103")]
bind_interrupts!(struct Irqs {
    USART1 => diag::Usart1Count, usart::BufferedInterruptHandler<peripherals::USART1>;
    PVD => diag::PvdIrq;
    DMA1_CHANNEL2 => dma::InterruptHandler<peripherals::DMA1_CH2>;
});
#[cfg(feature = "f411")]
bind_interrupts!(struct Irqs {
    USART1 => diag::Usart1Count, usart::BufferedInterruptHandler<peripherals::USART1>;
    PVD => diag::PvdIrq;
    DMA2_STREAM6 => dma::InterruptHandler<peripherals::DMA2_CH6>;
});

// ---- protocol (Core/Inc/DataFile.h) ------------------------------------------
const ID_BU: u8 = 0x01;
const ST_OK: u8 = 0x00;
#[cfg(feature = "f411")]
const ST_FAIL: u8 = 0x01;
const ST_BAD_ARG: u8 = 0x02;
const ST_BAD_CRC: u8 = 0xE1;
const ST_UNKNOWN_CMD: u8 = 0xE2;
const ST_OVERFLOW: u8 = 0xE3;
const CMD_PING: u8 = 0x01;
#[cfg(feature = "f411")]
const CMD_NOR: u8 = 0x02;
const CMD_STATUS: u8 = 0x03;
const CMD_TASKS: u8 = 0x04;
const CMD_STATS: u8 = 0x05;
const CMD_RESET: u8 = 0x0F;
const CMD_LED: u8 = 0x70;
const CMD_LED_GET: u8 = 0x71;
const CMD_FAULT: u8 = 0x7F;
const UART_BUF_SIZE: usize = 100;
const UART_TIMEOUT_MS: u64 = 20;

pub const FW_VERSION: &str = match option_env!("FW_VERSION") {
    Some(v) => v,
    None => "dev",
};
const FW_TAG: &str = " embassy";

/// CRC-16/MODBUS, poly 0xA001, init 0xFFFF (Core/Src/crc16.c)
fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xA001 } else { crc >> 1 };
        }
    }
    crc
}

// ---- log (USART3 PB10 / USART6 PA11, 115200, TX only) --------------------------
// Lines go into a pipe without waiting; the log task sends them by DMA. A full
// pipe drops the rest of the line (the log is for people, not for the protocol).
static LOG_PIPE: Pipe<CriticalSectionRawMutex, 1024> = Pipe::new();

pub fn log_str(s: &str) {
    let _ = LOG_PIPE.try_write(s.as_bytes());
}

#[embassy_executor::task]
async fn log_task(mut tx: UartTx<'static, Async>) {
    let mut buf = [0u8; 64];
    loop {
        let n = LOG_PIPE.read(&mut buf).await;
        let _ = tx.write(&buf[..n]).await;
    }
}

macro_rules! log {
    ($($arg:tt)*) => {{
        let mut s: heapless::String<200> = heapless::String::new();
        let _ = write!(s, $($arg)*);
        log_str(&s);
    }};
}

static LED_MANUAL: AtomicBool = AtomicBool::new(false);
static UART_STALLED: AtomicBool = AtomicBool::new(false);

#[embassy_executor::main(entry = "cortex_m_rt::entry")]
async fn main(spawner: Spawner) {
    diag::msp_fill();
    let reset_cause = diag::take_reset_cause();
    diag::boot(reset_cause);
    exec::start();

    let p = embassy_stm32::init(board::clocks());

    // PC13 LED (off = high), PC15 frame activity, as MX_GPIO_Init
    core::mem::forget(Output::new(p.PC13, Level::High, Speed::Low));
    core::mem::forget(Output::new(p.PC15, Level::Low, Speed::Low));

    let mut lcfg = usart::Config::default();
    lcfg.baudrate = 115_200;
    #[cfg(feature = "f103")]
    let log_tx = UartTx::new(p.USART3, p.PB10, p.DMA1_CH2, Irqs, lcfg).unwrap();
    #[cfg(feature = "f411")]
    let log_tx = UartTx::new(p.USART6, p.PA11, p.DMA2_CH6, Irqs, lcfg).unwrap();

    log!("\r\nBOOT fw={}{} rst=0x{:08X} boot={}\r\n", FW_VERSION, FW_TAG, reset_cause, dget!(boot_count));
    if dget!(fault_magic) == diag::DIAG_FAULT_MAGIC {
        let t = dget!(fault_task);
        let n = t.iter().position(|&b| b == 0).unwrap_or(16);
        log!(
            "PREV_FAULT code={} pc=0x{:08X} lr=0x{:08X} cfsr=0x{:08X} task={}\r\n",
            dget!(error_code),
            dget!(fault_pc),
            dget!(fault_lr),
            dget!(fault_cfsr),
            core::str::from_utf8(&t[..n]).unwrap_or("?")
        );
    }

    #[cfg(feature = "f103")]
    let mem = ();
    #[cfg(feature = "f411")]
    let mem = {
        let mut scfg = spi::Config::default();
        scfg.frequency = Hertz(1_000_000);
        let spi = spi::Spi::new_blocking(p.SPI1, p.PA5, p.PA7, p.PA6, scfg);
        let cs = Output::new(p.PA4, Level::High, Speed::Low);
        let mut mem = nor::Nor::new(spi, cs);
        // Keep the legacy log prefix consumed by tools/hil.py.
        let (ok, sr) = mem.probe();
        log!(
            "FRAM probe={} sr={:02X}/{:02X} mem={} jedec={:06X}\r\n",
            if ok { "OK" } else { "FAIL" },
            sr[0],
            sr[1],
            mem.kind(),
            mem.jedec
        );
        mem
    };
    static TX_BUF: StaticCell<[u8; 128]> = StaticCell::new();
    static RX_BUF: StaticCell<[u8; 256]> = StaticCell::new();
    let mut ucfg = usart::Config::default();
    ucfg.baudrate = 38_400;
    let uart = BufferedUart::new(
        p.USART1,
        p.PA10,
        p.PA9,
        TX_BUF.init([0; 128]),
        RX_BUF.init([0; 256]),
        Irqs,
        ucfg,
    )
    .unwrap();
    let (tx, rx) = uart.split();

    diag::pvd_start();
    diag::wdg_start(); // from here every task must keep checking in
    log!("Embassy executor running...\r\n");

    spawner.spawn(uart_task(rx, tx, mem).unwrap());
    spawner.spawn(led_task().unwrap());
    spawner.spawn(log_task(log_tx).unwrap());

    // main is the sys task: once a second, like defaultTask / the sys job
    let mut next = Instant::now();
    let mut div = 0u32;
    loop {
        next += Duration::from_secs(1);
        Timer::at(next).await;
        dinc!(heartbeat);
        diag::wdg_supervise();
        log!("Tick:{}\r\n", Instant::now().as_millis() as u32);
        div += 1;
        if div >= 5 {
            div = 0;
            log!(
                "DIAG heap_free=0 heap_min=0 heap_total=0 stk_free D={} L=0 U=0 rx={} crc_err={} uart_err={}\r\n",
                diag::msp_free(),
                dget!(rx_frames),
                dget!(rx_crc_err),
                dget!(uart_err)
            );
            let j = dget!(job_max_us);
            log!(
                "EXEC polls={} rounds={} last_us={} max_us={} uart_us={} led_us={} sys_us={}\r\n",
                dget!(ctx_switches),
                dget!(loop_count),
                dget!(loop_last_us),
                dget!(loop_max_us),
                j[0],
                j[1],
                j[2]
            );
        }
    }
}

#[embassy_executor::task]
async fn led_task() {
    loop {
        diag::wdg_alive(diag::WDG_LED);
        if !LED_MANUAL.load(Ordering::Relaxed) {
            board::led_toggle();
        }
        Timer::after_millis(tunables::LED_TOGGLE_MS).await;
    }
}

#[embassy_executor::task]
async fn uart_task(mut rx: BufferedUartRx<'static>, mut tx: BufferedUartTx<'static>, mut mem: Storage) {
    log!("Uart1Task started\r\n");
    let mut cmd = [0u8; UART_BUF_SIZE];
    let mut len = 0usize;
    let mut overflow = false;
    let mut chunk = [0u8; 64];
    loop {
        if UART_STALLED.load(Ordering::Relaxed) {
            core::future::pending::<()>().await; // FAULT 1: stops checking in
        }
        diag::wdg_alive(diag::WDG_UART); // at least twice a second, also with a quiet line
        // Idle: wait for bytes. Inside a frame: a gap of UART_TIMEOUT_MS ends it.
        let wait = if len > 0 { UART_TIMEOUT_MS } else { 500 };
        match with_timeout(Duration::from_millis(wait), rx.read(&mut chunk)).await {
            Ok(Ok(n)) => {
                if n as u32 > dget!(queue_peak) {
                    dset!(queue_peak, n as u32);
                }
                for &b in &chunk[..n] {
                    if len < UART_BUF_SIZE {
                        cmd[len] = b;
                        len += 1;
                    } else {
                        overflow = true;
                    }
                }
            }
            Ok(Err(_)) => {} // line errors are counted in the interrupt
            Err(_) if len > 0 => {
                board::activity_toggle();
                if overflow {
                    dinc!(rx_overflow);
                    send_reply(&mut tx, ST_OVERFLOW, &[]).await;
                } else if len < 3 || crc16(&cmd[..len]) != 0 {
                    dinc!(rx_crc_err);
                    send_reply(&mut tx, ST_BAD_CRC, &[]).await;
                } else {
                    dinc!(rx_frames);
                    handle_frame(&cmd[..len], &mut tx, &mut mem).await;
                }
                len = 0;
                overflow = false;
            }
            Err(_) => {}
        }
    }
}

/// ID_BU | status | payload | CRC16 (LSB first)
async fn send_reply(tx: &mut BufferedUartTx<'static>, status: u8, payload: &[u8]) {
    let mut out = [0u8; UART_BUF_SIZE];
    let len = payload.len().min(UART_BUF_SIZE - 4);
    out[0] = ID_BU;
    out[1] = status;
    out[2..2 + len].copy_from_slice(&payload[..len]);
    let crc = crc16(&out[..len + 2]);
    out[len + 2..len + 4].copy_from_slice(&crc.to_le_bytes());
    let _ = tx.write_all(&out[..len + 4]).await;
    // write_all copies into the TX ring. Keep receiving while the ISR
    // transmits a long PING response (up to 26 ms at 38400 baud).
}

struct Buf {
    b: [u8; UART_BUF_SIZE - 4],
    n: usize,
}

impl Buf {
    fn u8(&mut self, v: u8) {
        self.b[self.n] = v;
        self.n += 1;
    }
    fn u16(&mut self, v: u16) {
        self.b[self.n..self.n + 2].copy_from_slice(&v.to_le_bytes());
        self.n += 2;
    }
    fn u32(&mut self, v: u32) {
        self.b[self.n..self.n + 4].copy_from_slice(&v.to_le_bytes());
        self.n += 4;
    }
    fn bytes(&mut self, v: &[u8]) {
        self.b[self.n..self.n + v.len()].copy_from_slice(v);
        self.n += v.len();
    }
}

async fn handle_frame(cmd: &[u8], tx: &mut BufferedUartTx<'static>, mem: &mut Storage) {
    let nargs = cmd.len() - 3; // without CMD and CRC16
    let arg = if nargs > 0 { Some(cmd[1]) } else { None };
    let mut out = Buf { b: [0; UART_BUF_SIZE - 4], n: 0 };
    #[cfg(feature = "f103")]
    let _ = mem;
    let mut status = ST_OK;
    dset!(last_cmd, cmd[0] as u32);

    match cmd[0] {
        CMD_PING => {
            out.bytes(FW_VERSION.as_bytes());
            out.bytes(FW_TAG.as_bytes());
        }
        CMD_LED => match arg {
            Some(2) => LED_MANUAL.store(false, Ordering::Relaxed),
            Some(a @ 0..=1) => {
                LED_MANUAL.store(true, Ordering::Relaxed);
                board::led_set(a == 0); // active-low: 1 = on = ODR low
            }
            _ => status = ST_BAD_ARG,
        },
        CMD_LED_GET => {
            out.u8(board::led_odr());
            out.u8(LED_MANUAL.load(Ordering::Relaxed) as u8);
        }
        #[cfg(feature = "f411")]
        CMD_NOR => {
            let sub = arg.unwrap_or(0);
            if !mem.is_nor {
                status = ST_FAIL;
            } else {
                match sub {
                    0 => {
                        let wr = *b"KUREIN\0";
                        let mut rd = [0u8; 7];
                        mem.write(0x0150, &wr).await;
                        mem.read(0x0150, &mut rd);
                        status = if rd == wr { ST_OK } else { ST_FAIL };
                        out.bytes(&rd);
                    }
                    1 => {
                        let (ok, sr) = mem.probe();
                        status = if ok { ST_OK } else { ST_FAIL };
                        out.bytes(&sr);
                    }
                    2 => {
                        let r = nor_pattern_test(mem).await;
                        status = if r[0] == 0 { ST_OK } else { ST_FAIL };
                        out.bytes(&r);
                    }
                    _ => status = ST_BAD_ARG,
                }
            }
            if status != ST_BAD_ARG {
                if status == ST_OK {
                    dinc!(spi_ok);
                } else {
                    dinc!(spi_fail);
                }
                log!("TEST nor sub={} result={}\r\n", sub, if status == ST_OK { "OK" } else { "FAIL" });
            }
        }
        CMD_STATUS => {
            // status_reply_t, 56 B; no heap, one stack (MSP) for everything
            out.u32(Instant::now().as_millis() as u32);
            out.u32(dget!(reset_cause));
            out.u32(dget!(boot_count));
            out.u32(dget!(heartbeat));
            out.u32(0);
            out.u32(0);
            out.u16(diag::msp_free() as u16);
            out.u16(0);
            out.u16(0);
            out.u32(dget!(rx_frames));
            out.u32(dget!(rx_crc_err));
            out.u32(dget!(uart_err));
            out.u32(dget!(queue_full));
            out.u32(dget!(spi_ok));
            out.u32(dget!(spi_fail));
            out.u8(board::led_odr());
            out.u8(LED_MANUAL.load(Ordering::Relaxed) as u8);
        }
        CMD_STATS => {
            out.u16(diag::msp_free() as u16);
            out.u16(dget!(msp_size) as u16);
            out.u32(dget!(ctx_switches));
            out.u32(dget!(irq_systick));
            out.u32(dget!(irq_tick));
            out.u32(dget!(irq_usart1));
            out.u32(dget!(pvd_count));
        }
        CMD_TASKS => {
            out.n = exec::tasks(&mut out.b, diag::msp_free());
        }
        CMD_RESET => {
            send_reply(tx, ST_OK, &[]).await;
            let _ = tx.flush().await;
            log!("RESET by command\r\n");
            Timer::after_millis(20).await;
            cortex_m::peripheral::SCB::sys_reset();
        }
        CMD_FAULT => match arg {
            Some(0) => diag::fault_clear(),
            Some(4) => diag::pvd_fake(),
            Some(what @ 1..=3) => {
                send_reply(tx, ST_OK, &[]).await;
                let _ = tx.flush().await;
                log!("TEST fault={}\r\n", what);
                Timer::after_millis(20).await;
                match what {
                    1 => UART_STALLED.store(true, Ordering::Relaxed),
                    2 => panic!("FAULT 2"),
                    _ => unsafe { core::ptr::write_volatile(0xFFFF_FFF0 as *mut u32, 0) },
                }
                return;
            }
            _ => status = ST_BAD_ARG,
        },
        _ => status = ST_UNKNOWN_CMD,
    }
    send_reply(tx, status, &out.b[..out.n]).await;
}

/// 64 B pseudo-random pattern at 0x7F00, verify, restore: [mismatches, first, expected, got]
#[cfg(feature = "f411")]
async fn nor_pattern_test(mem: &mut Storage) -> [u8; 4] {
    const ADDR: u16 = 0x7F00;
    let mut saved = [0u8; 64];
    let mut pat = [0u8; 64];
    let mut rd = [0u8; 64];
    let seed = Instant::now().as_millis() as u8;
    mem.read(ADDR, &mut saved);
    for (i, b) in pat.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37).wrapping_add(seed);
    }
    mem.write(ADDR, &pat).await;
    mem.read(ADDR, &mut rd);
    let (mut bad, mut first, mut exp, mut got) = (0u8, 0xFFu8, 0u8, 0u8);
    for i in 0..64 {
        if rd[i] != pat[i] {
            if bad == 0 {
                first = i as u8;
                exp = pat[i];
                got = rd[i];
            }
            bad = bad.saturating_add(1);
        }
    }
    mem.write(ADDR, &saved).await;
    [bad, first, exp, got]
}
