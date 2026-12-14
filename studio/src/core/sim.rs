//! Virtual board: answers the same USART1 frames as the firmware (main.c
//! `handle_frame`), produces the text log and plausible register values for
//! the SWD views. Lets the studio be explored and tested without hardware.

use super::faults::{Line, Step};
use super::proto::*;
use super::boards::{self, Family};
use super::svd::Peripheral;
use std::time::Instant;

pub struct SimBoard {
    t0: Instant,
    boot_at: Instant,
    pub led_manual: bool,
    /// PC13 output register bit (0 = LED on).
    pub led_odr: bool,
    pub boot_count: u32,
    reset_cause: u32,
    pub nor_present: bool,
    rx_frames: u32,
    rx_crc_err: u32,
    rx_overflow: u32,
    uart_err: u32,
    spi_ok: u32,
    spi_fail: u32,
    heap_used_peak: u32,
    last_cmd: u32,
    last_tick_s: u64,
    last_blink_s: u64,
    pending_log: Vec<String>,
    act_pin: bool,
    /// Answer like the superloop build (make VARIANT=superloop) instead of FreeRTOS.
    pub superloop: bool,
    /// Answer like the Rust/Embassy build (make VARIANT=embassy).
    pub embassy: bool,
}

pub const SIM_VERSION: &str = "sim-1.0 (виртуальная плата)";
pub const SIM_VERSION_SL: &str = "sim-1.0 (виртуальная плата) superloop";
pub const SIM_VERSION_EMB: &str = "sim-1.0 (виртуальная плата) embassy";

impl Default for SimBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl SimBoard {
    pub fn new() -> SimBoard {
        let now = Instant::now();
        let mut s = SimBoard {
            t0: now,
            boot_at: now,
            led_manual: false,
            led_odr: true,
            boot_count: 0,
            reset_cause: (1 << 27) | (1 << 26),
            nor_present: true,
            rx_frames: 0,
            rx_crc_err: 0,
            rx_overflow: 0,
            uart_err: 0,
            spi_ok: 0,
            spi_fail: 0,
            heap_used_peak: 0,
            last_cmd: 0,
            last_tick_s: 0,
            last_blink_s: 0,
            pending_log: vec![],
            act_pin: false,
            superloop: false,
            embassy: false,
        };
        s.boot();
        s
    }

    fn uptime_ms(&self) -> u32 {
        self.boot_at.elapsed().as_millis() as u32
    }

    pub fn version(&self) -> &'static str {
        if self.embassy {
            SIM_VERSION_EMB
        } else if self.superloop {
            SIM_VERSION_SL
        } else {
            SIM_VERSION
        }
    }

    pub fn kind(&self) -> super::FwKind {
        if self.embassy {
            super::FwKind::Embassy
        } else if self.superloop {
            super::FwKind::Superloop
        } else {
            super::FwKind::Rtos
        }
    }

    /// No heap, one stack: the superloop and the Embassy build.
    fn bare(&self) -> bool {
        self.superloop || self.embassy
    }

    /// Play another build: a "reflash", so the board reboots.
    pub fn set_kind(&mut self, kind: super::FwKind) {
        if self.kind() != kind {
            self.superloop = kind == super::FwKind::Superloop;
            self.embassy = kind == super::FwKind::Embassy;
            self.reset_cause = 1 << 28;
            self.boot();
        }
    }

    /// Superloop timing as the firmware puts it in g_diag: passes, last, longest pass,
    /// longest job (µs). A pass is ~6 µs; a reply to a frame makes the UART job long.
    pub fn loop_stats(&self) -> (u32, u32, u32, [u32; 3]) {
        let up = self.uptime_ms();
        if self.embassy {
            // poll rounds: a few per second; the reply to a frame is the longest poll
            let uart = if self.rx_frames > 0 { 160 + self.rx_frames.min(60) } else { 12 };
            return (up / 4 + self.rx_frames * 3, 20, uart.max(645) + 4, [uart, 8, 645]);
        }
        let uart = if self.rx_frames > 0 { 2_600 + self.rx_frames.min(60) * 40 } else { 9 };
        let sys = if up >= 5_000 { 19_800 } else { 1_150 };
        (up.wrapping_mul(160), 6, uart.max(sys) + 30, [uart, 14, sys])
    }

    fn boot(&mut self) {
        self.boot_at = Instant::now();
        self.boot_count += 1;
        self.rx_frames = 0;
        self.rx_crc_err = 0;
        self.rx_overflow = 0;
        self.uart_err = 0;
        self.spi_ok = 0;
        self.spi_fail = 0;
        self.led_manual = false;
        self.last_tick_s = 0;
        self.last_blink_s = 0;
        self.pending_log.push(format!(
            "BOOT fw={} rst=0x{:08X} boot={}",
            self.version(), self.reset_cause, self.boot_count
        ));
        if boards::cur().spi_mem.is_some() {
            self.pending_log.push(format!(
                "NOR probe={} sr={} mem={} jedec={}",
                if self.nor_present { "OK" } else { "FAIL" },
                if self.nor_present { "02/00" } else { "FF/FF" },
                if self.nor_present { "W25Q64" } else { "unknown" },
                if self.nor_present { "EF4017" } else { "000000" }
            ));
        }
        if self.embassy {
            self.pending_log.push("Embassy executor running...".into());
            self.pending_log.push("Uart1Task started".into());
        } else if self.superloop {
            self.pending_log.push("Superloop running...".into());
        } else {
            self.pending_log.push("Default Task running...".into());
            self.pending_log.push("Uart1Task started".into());
        }
    }

    /// Advance time: LED blinking, Tick/DIAG lines. Returns new log lines.
    pub fn poll_log(&mut self) -> Vec<String> {
        let secs = (self.uptime_ms() / 1000) as u64;
        while self.last_blink_s < secs {
            self.last_blink_s += 1;
            if !self.led_manual {
                self.led_odr = !self.led_odr;
            }
        }
        while self.last_tick_s < secs {
            self.last_tick_s += 1;
            let ms = self.last_tick_s as u32 * 1000 + 3;
            self.pending_log.push(format!("Tick:{}", ms));
            if self.last_tick_s.is_multiple_of(5) {
                let st = self.status();
                self.pending_log.push(format!(
                    "DIAG heap_free={} heap_min={} heap_total={} stk_free D={} L={} U={} rx={} crc_err={} uart_err={}",
                    st.heap_free,
                    st.heap_min,
                    heap_total(),
                    st.stack_free_default,
                    st.stack_free_led,
                    st.stack_free_uart,
                    st.rx_frames,
                    st.rx_crc_err,
                    st.uart_err
                ));
                if self.embassy {
                    let (n, last, max, j) = self.loop_stats();
                    self.pending_log.push(format!(
                        "EXEC polls={} rounds={} last_us={last} max_us={max} uart_us={} led_us={} sys_us={}",
                        n / 40, n / 60, j[0], j[1], j[2]
                    ));
                } else if self.superloop {
                    let (n, last, max, j) = self.loop_stats();
                    self.pending_log.push(format!(
                        "LOOP n={n} last_us={last} max_us={max} uart_us={} led_us={} sys_us={}",
                        j[0], j[1], j[2]
                    ));
                }
            }
        }
        std::mem::take(&mut self.pending_log)
    }

    pub fn status(&self) -> Status {
        let t = self.t0.elapsed().as_secs_f64();
        let wobble = ((t * 0.7).sin() * 24.0) as i32;
        let heap_free = (heap_total() as i32 - 1_240 - wobble.abs()) as u32;
        if self.bare() {
            // no RTOS heap; one main stack for the loop and the interrupts
            return Status {
                uptime_ms: self.uptime_ms(),
                reset_cause: self.reset_cause,
                boot_count: self.boot_count,
                heartbeat: self.uptime_ms() / 1000,
                heap_free: 0,
                heap_min: 0,
                stack_free_default: if self.embassy { 980 } else { 560 },
                stack_free_led: 0,
                stack_free_uart: 0,
                rx_frames: self.rx_frames,
                rx_crc_err: self.rx_crc_err,
                uart_err: self.uart_err,
                queue_full: 0,
                spi_ok: self.spi_ok,
                spi_fail: self.spi_fail,
                led_odr: self.led_odr as u8,
                led_manual: self.led_manual as u8,
            };
        }
        Status {
            uptime_ms: self.uptime_ms(),
            reset_cause: self.reset_cause,
            boot_count: self.boot_count,
            heartbeat: self.uptime_ms() / 1000,
            heap_free,
            heap_min: heap_free.min(heap_total() - 1_290 - self.heap_used_peak),
            stack_free_default: 612,
            stack_free_led: 260,
            stack_free_uart: (380 - (self.rx_frames.min(40) * 2)) as u16,
            rx_frames: self.rx_frames,
            rx_crc_err: self.rx_crc_err,
            uart_err: self.uart_err,
            queue_full: 0,
            spi_ok: self.spi_ok,
            spi_fail: self.spi_fail,
            led_odr: self.led_odr as u8,
            led_manual: self.led_manual as u8,
        }
    }

    fn reply(status: u8, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![ID_BU, status];
        b.extend_from_slice(payload);
        frame(&b)
    }

    /// One request frame in, reply bytes out (same rules as Uart1Task).
    /// A transmission plan with pauses and line faults, received the way
    /// USART1 + Uart1Task do it: 8N1 at 38400, a gap of 20 ms or more ends
    /// the frame, framing/parity errors count in `uart_err`.
    pub fn xfer_plan(&mut self, steps: &[Step]) -> Vec<u8> {
        let mut buf: Vec<u8> = vec![];
        let mut out = vec![];
        let mut line = Line::Normal;
        for st in steps {
            match st {
                Step::Line(l) => line = *l,
                Step::Bytes(b) => match line {
                    Line::Normal | Line::TwoStop => buf.extend(b),
                    // the parity bit lands on the stop bit: 0 there = framing
                    // error, the byte itself still arrives
                    Line::ParityEven | Line::ParityOdd => {
                        let odd = line == Line::ParityOdd;
                        for &x in b {
                            if (x.count_ones() % 2 == 1) == odd {
                                self.uart_err += 1;
                            }
                            buf.push(x);
                        }
                    }
                    Line::SevenBits => buf.extend(b.iter().map(|x| x | 0x80)),
                    Line::Baud(baud) => {
                        // wrong speed: other bytes and framing errors
                        let n = (b.len() as u64 * baud as u64 / PROTO_BAUD as u64).max(1) as usize;
                        self.uart_err += (b.len() / 2).max(1) as u32;
                        buf.extend(b.iter().cycle().take(n).map(|x| x.rotate_left(3) ^ 0xA5));
                    }
                },
                Step::Pause(ms) => {
                    if *ms >= 20 && !buf.is_empty() {
                        out.extend(self.xfer(&buf));
                        buf.clear();
                    }
                }
                Step::Break(_) => {
                    self.uart_err += 1;
                    buf.push(0);
                }
            }
        }
        if !buf.is_empty() {
            out.extend(self.xfer(&buf));
        }
        out
    }

    pub fn xfer(&mut self, req: &[u8]) -> Vec<u8> {
        self.act_pin = !self.act_pin;
        if req.len() > UART_BUF_SIZE {
            self.rx_overflow += 1;
            return Self::reply(ST_OVERFLOW, &[]);
        }
        if req.len() < 3 || crc16(req) != 0 {
            self.rx_crc_err += 1;
            return Self::reply(ST_BAD_CRC, &[]);
        }
        self.rx_frames += 1;
        let body = &req[..req.len() - 2];
        let nargs = body.len() - 1;
        self.last_cmd = body[0] as u32;
        match body[0] {
            CMD_PING => Self::reply(ST_OK, self.version().as_bytes()),
            CMD_LED => {
                if nargs < 1 || body[1] > 2 {
                    return Self::reply(ST_BAD_ARG, &[]);
                }
                if body[1] == 2 {
                    self.led_manual = false;
                } else {
                    self.led_manual = true;
                    self.led_odr = body[1] == 0;
                }
                Self::reply(ST_OK, &[])
            }
            CMD_LED_GET => Self::reply(ST_OK, &[self.led_odr as u8, self.led_manual as u8]),
            CMD_STATUS => {
                self.heap_used_peak = self.heap_used_peak.max(16);
                Self::reply(ST_OK, &self.status().encode())
            }
            CMD_STATS => {
                let up = self.uptime_ms();
                let s = Stats {
                    msp_free: if self.embassy { 980 } else if self.bare() { 560 } else { 416 },
                    msp_size: if self.embassy { 2048 } else { 1024 },
                    // superloop: loop passes, Embassy: task polls; no SysTick without FreeRTOS
                    ctx_switches: if self.embassy {
                        up / 250 + self.rx_frames * 3
                    } else if self.superloop {
                        self.loop_stats().0
                    } else {
                        up / 70 + self.rx_frames * 2
                    },
                    irq_systick: if self.bare() { 0 } else { up },
                    // Embassy keeps time with TIM2 alarms, there is no 1 kHz HAL tick
                    irq_tick: if self.embassy { 0 } else { up + 3 },
                    irq_usart1: self.rx_frames * 3 + self.rx_crc_err * 3 + self.uart_err,
                    pvd_count: 0,
                };
                Self::reply(ST_OK, &s.encode())
            }
            CMD_TASKS => {
                // mostly idle; the UART task's share grows with the frames it handled
                let up = self.uptime_ms().wrapping_mul(1000);
                let uart = self.rx_frames.wrapping_mul(180);
                let t = |name: &str, state, prio, free, run| TaskInfo { name: name.into(), state, prio, stack_free: free, run_us: run };
                if self.embassy {
                    // async tasks, as embassy/src/exec.rs reports them
                    let secs = up / 1_000_000;
                    let sys = secs.wrapping_mul(160) + secs / 5 * 480;
                    let log = secs.wrapping_mul(30);
                    let tasks = Tasks {
                        run_us: up,
                        tasks: vec![
                            t("uart", 0, 0, 0, uart),
                            t("led", 2, 0, 0, secs * 7),
                            t("sys", 2, 0, 0, sys),
                            t("log", 2, 0, 0, log),
                            t("idle", 1, 0, 980, up.wrapping_sub(uart).wrapping_sub(sys).wrapping_sub(log).wrapping_sub(secs * 7)),
                        ],
                    };
                    return Self::reply(ST_OK, &tasks.encode());
                }
                if self.superloop {
                    // jobs of the loop, as fw_superloop.c reports them
                    let secs = up / 1_000_000;
                    let sys = secs.wrapping_mul(1_150) + secs / 5 * 18_000;
                    let tasks = Tasks {
                        run_us: up,
                        tasks: vec![
                            t("uart", 0, 0, 0, uart.wrapping_add(secs * 40)),
                            t("led", 1, 0, 0, secs * 14),
                            t("sys", 1, 0, 0, sys),
                            t("loop", 0, 0, 560, up.wrapping_sub(uart).wrapping_sub(sys)),
                        ],
                    };
                    return Self::reply(ST_OK, &tasks.encode());
                }
                let tasks = Tasks {
                    run_us: up,
                    tasks: vec![
                        t("Uart1Tas", 0, 25, (380 - self.rx_frames.min(40) * 2) as u16, uart),
                        t("IDLE", 1, 0, 300, up.wrapping_sub(uart).wrapping_sub(up / 200)),
                        t("defaultT", 2, 24, 612, up / 400),
                        t("LedTask", 2, 24, 260, up / 400),
                        t("Tmr Svc", 2, 2, 200, 0),
                    ],
                };
                Self::reply(ST_OK, &tasks.encode())
            }
            CMD_FAULT => match body.get(1).copied() {
                Some(0 | 4) => Self::reply(ST_OK, &[]),
                Some(what @ 1..=3) => {
                    // the watchdog brings the board back; here at once
                    self.reset_cause = 1 << 29 | 1 << 26;
                    self.pending_log.push(format!("TEST fault={what}"));
                    self.boot();
                    Self::reply(ST_OK, &[])
                }
                _ => Self::reply(ST_BAD_ARG, &[]),
            },
            CMD_RESET => {
                self.reset_cause = 1 << 28;
                self.pending_log.push("RESET by command".into());
                self.boot();
                Self::reply(ST_OK, &[])
            }
            CMD_NOR if boards::cur().spi_mem.is_some() => {
                let sub = if nargs > 0 { body[1] } else { 0 };
                let (st, payload) = match sub {
                    0 => {
                        let w = b"KUREIN\0";
                        if self.nor_present {
                            (ST_OK, w.to_vec())
                        } else {
                            (ST_FAIL, vec![0xFF; 7])
                        }
                    }
                    1 => {
                        if self.nor_present {
                            (ST_OK, vec![0x02, 0x00])
                        } else {
                            (ST_FAIL, vec![0xFF, 0xFF])
                        }
                    }
                    2 => {
                        if self.nor_present {
                            (ST_OK, vec![0, 0xFF, 0, 0])
                        } else {
                            (ST_FAIL, vec![64, 0, 0x2A, 0xFF])
                        }
                    }
                    _ => return Self::reply(ST_BAD_ARG, &[]),
                };
                if st == ST_OK {
                    self.spi_ok += 1;
                } else {
                    self.spi_fail += 1;
                }
                self.pending_log.push(format!(
                    "TEST nor sub={} result={}",
                    sub,
                    if st == ST_OK { "OK" } else { "FAIL" }
                ));
                Self::reply(st, &payload)
            }
            _ => Self::reply(ST_UNKNOWN_CMD, &[]),
        }
    }

    /// Simulated memory read for the SWD views: GPIO reflects the LED, a few
    /// registers carry the project's configuration, the rest = reset values.
    pub fn read_word(&self, periphs: &[Peripheral], addr: u32) -> u32 {
        let pc13 = (self.led_odr as u32) << 13;
        let pc15 = (self.act_pin as u32) << 15;
        let reset = || {
            periphs
                .iter()
                .find_map(|p| p.registers.iter().find(|r| p.base + r.offset == addr).map(|r| r.reset))
                .unwrap_or(0)
        };
        if boards::cur().family == Family::F4 {
            return match addr {
                0x4002_3800 => 0x0303_7583, // RCC_CR: HSE, PLL on and ready, HSI on
                0x4002_3804 => 0x2440_3019, // RCC_PLLCFGR: M 25, N 192, P /2, Q 4, src HSE
                0x4002_3808 => 0x0000_100A, // RCC_CFGR: SYSCLK = PLL, APB1 /2
                0x4002_3830 => 0x0000_0087, // RCC_AHB1ENR: GPIOA/B/C/H
                0x4002_3844 => 0x0000_5031, // RCC_APB2ENR: TIM1, USART1, USART6, SPI1
                0x4002_3874 => self.reset_cause,
                // GPIOA: PA4 out; PA5-7, PA9-12 AF; PA13-15 debug AF (reset)
                0x4002_0000 => 0xAAA8_A900,
                0x4002_0020 => 0x5550_0000, // AFRL: SPI1 AF5 on PA5..7
                0x4002_0024 => 0x0008_8770, // AFRH: PA9/10 AF7, PA11/12 AF8
                0x4002_0400 => 0x0000_0280, // GPIOB: PB3/PB4 debug AF after reset
                0x4002_0800 => 0x4400_0000, // GPIOC_MODER: PC13, PC15 out
                0x4002_0810 => 0x0000_8000 | pc13 | pc15,
                0x4002_0814 => pc13 | pc15,
                0x4001_1000 => 0x0000_00C0, // USART1_SR: TXE, TC
                0x4001_1008 => 0x0000_09C4, // USART1_BRR 38400 @ 96 MHz
                0x4001_100C => 0x0000_202C, // USART1_CR1: UE, RXNEIE, TE, RE
                0x4001_1408 => 0x0000_0341, // USART6_BRR 115200 @ 96 MHz
                0x4001_140C => 0x0000_200C,
                0x4001_3000 => 0x0000_0374, // SPI1_CR1: master, /128, SSM, SPE
                0xE004_2000 => 0x1000_6431, // DBGMCU_IDCODE: F411, rev A
                _ => reset(),
            };
        }
        match addr {
            0x4002_1000 => 0x0303_0083, // RCC_CR: HSE, PLL on and ready
            0x4002_1004 => 0x001D_040A, // RCC_CFGR: PLL×9 from HSE, APB1 /2, SYSCLK = PLL
            0x4002_1018 => 0x0000_583D, // RCC_APB2ENR
            0x4002_101C => 0x1004_0000, // RCC_APB1ENR
            0x4002_1024 => self.reset_cause,
            0x4001_0800 => 0xB4B2_4444, // GPIOA_CRL: PA4 out, PA5/PA7 AF, PA6 in
            0x4001_0804 => 0x4444_44B4, // GPIOA_CRH: PA9 AF, PA10 in
            0x4001_0C04 => 0x4444_4B44, // GPIOB_CRH: PB10 AF, PB11 in
            0x4001_1004 => 0x2424_4444, // GPIOC_CRH: PC13, PC15 out 2 MHz
            0x4001_1008 => 0x0000_8000 | pc13 | pc15,
            0x4001_100C => pc13 | pc15,
            0x4001_3800 => 0x0000_00C0, // USART1_SR: TXE, TC
            0x4001_3808 => 0x0000_0753, // USART1_BRR 38400 @ 72 MHz
            0x4001_380C => 0x0000_202C, // USART1_CR1: UE, RXNEIE, TE, RE
            0x4000_4808 => 0x0000_0138, // USART3_BRR 115200 @ 36 MHz
            0x4000_480C => 0x0000_200C,
            0x4001_3000 => 0x0000_035C, // SPI1_CR1: master, /16, SSM, SPE
            0xE004_2000 => 0x2000_0410, // DBGMCU_IDCODE: medium density, rev X
            _ => reset(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_reply_decodes() {
        let mut b = SimBoard::new();
        let r = b.xfer(&frame(&[CMD_TASKS]));
        let t = Tasks::decode(&r[2..r.len() - 2]).unwrap();
        assert_eq!(t.tasks.len(), 5);
        assert!(t.tasks.iter().any(|x| x.name == "IDLE"));
        assert!(r.len() <= UART_BUF_SIZE);
    }

    #[test]
    fn reliability_cases_on_the_virtual_board() {
        let mut b = SimBoard::new();
        for c in crate::core::faults::cases() {
            let before = b.status();
            let rx = b.xfer_plan(&c.steps);
            assert!(c.expect.met(&rx), "{}: {}", c.title, crate::core::faults::summary(&rx));
            // still alive, same boot
            let r = b.xfer(&frame(&[CMD_STATUS]));
            assert_eq!(r[1], ST_OK, "{}", c.title);
            assert_eq!(b.status().boot_count, before.boot_count);
        }
        assert!(b.status().uart_err > 0);
    }

    fn cmd(s: &mut SimBoard, body: &[u8]) -> Reply {
        match decode_reply(&s.xfer(&frame(body))) {
            Decoded::Ok(r) => r,
            other => panic!("{:?}", other),
        }
    }

    #[test]
    fn blue_pill_has_no_external_memory() {
        boards::set(boards::BoardId::BluePill);
        let mut s = SimBoard::new();
        assert!(!s.poll_log().iter().any(|l| l.contains("probe=")));
        for sub in 0..=2 {
            assert_eq!(cmd(&mut s, &[CMD_NOR, sub]).status, ST_UNKNOWN_CMD);
        }
        let payload = cmd(&mut s, &[CMD_STATUS]).payload;
        assert_eq!(payload.len(), 56);
        assert_eq!(&payload[46..54], &[0; 8]);
    }

    #[test]
    fn black_pill_keeps_nor_commands() {
        boards::set(boards::BoardId::BlackPill);
        let mut s = SimBoard::new();
        assert!(s.poll_log().iter().any(|l| l.contains("W25Q64")));
        assert_eq!(cmd(&mut s, &[CMD_NOR, 0]).payload, b"KUREIN\0");
        assert_eq!(cmd(&mut s, &[CMD_NOR, 1]).payload, [2, 0]);
        assert_eq!(cmd(&mut s, &[CMD_NOR, 2]).payload, [0, 0xFF, 0, 0]);
        s.nor_present = false;
        assert_eq!(cmd(&mut s, &[CMD_NOR, 1]).status, ST_FAIL);
        let st = Status::decode(&cmd(&mut s, &[CMD_STATUS]).payload).unwrap();
        assert_eq!((st.spi_ok, st.spi_fail), (3, 1));
    }

    #[test]
    fn behaves_like_firmware() {
        let mut s = SimBoard::new();
        assert_eq!(cmd(&mut s, &[CMD_PING]).status, ST_OK);
        assert_eq!(cmd(&mut s, &[CMD_LED, 1]).payload, Vec::<u8>::new());
        assert_eq!(cmd(&mut s, &[CMD_LED_GET]).payload, vec![0, 1]);
        assert_eq!(cmd(&mut s, &[CMD_LED, 9]).status, ST_BAD_ARG);
        assert_eq!(cmd(&mut s, &[0x55]).status, ST_UNKNOWN_CMD);
        let mut bad = frame(&[CMD_PING]);
        bad[1] ^= 0x55;
        assert_eq!(decode_reply(&s.xfer(&bad)), Decoded::Ok(Reply { id: 1, status: ST_BAD_CRC, payload: vec![] }));
        let st = Status::decode(&cmd(&mut s, &[CMD_STATUS]).payload).unwrap();
        assert_eq!(st.rx_crc_err, 1);
        assert_eq!(st.led_manual, 1);
        let boot = st.boot_count;
        cmd(&mut s, &[CMD_RESET]);
        let st2 = Status::decode(&cmd(&mut s, &[CMD_STATUS]).payload).unwrap();
        assert_eq!(st2.boot_count, boot + 1);
        assert!(s.poll_log().iter().any(|l| l.starts_with("BOOT")));
    }
}
