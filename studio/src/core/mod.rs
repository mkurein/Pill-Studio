//! Domain logic without any UI: protocol, SVD, chip knowledge, SWD, ELF,
//! serial links and the virtual board. Unit-tested with `cargo test`.

pub mod boards;
pub mod boot;
pub mod config;
pub mod debug;
pub mod editor;
pub mod elf;
pub mod faults;
pub mod layout;
pub mod link;
pub mod mcu;
pub mod mcu_f411;
pub mod openocd;
pub mod proto;
pub mod sim;
pub mod sources;
pub mod svd;
pub mod tunables;

/// `g_diag` from Core/Inc/diag.h (24 words, .noinit RAM). Keep in sync.
#[derive(Clone, Debug, Default)]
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
    pub fault_task: String,
    pub rx_frames: u32,
    pub rx_crc_err: u32,
    pub rx_overflow: u32,
    pub uart_err: u32,
    pub queue_full: u32,
    pub last_cmd: u32,
    pub spi_ok: u32,
    pub spi_fail: u32,
    /// Source line of a failed configASSERT (file name is in `fault_task`).
    pub fault_line: u32,
    pub rst_soft: u32,
    pub rst_pin: u32,
    pub rst_power: u32,
    pub rst_wdg: u32,
    pub queue_peak: u32,
    /// Tasks that stopped checking in before a watchdog reset: 1 default, 2 LED, 4 UART.
    pub wdg_missing: u32,
    /// Supply dips below 2.9 V since power-on, and the HAL tick of the last one.
    pub pvd_count: u32,
    pub pvd_ms: u32,
    /// Main stack: bytes never used of `msp_size` watched below `_estack`.
    pub msp_free: u32,
    pub msp_size: u32,
    /// How the firmware runs (0.6.0+; absent = FreeRTOS): words 39..45.
    pub fw_kind: FwKind,
    /// Superloop passes since boot, the last and the longest pass (µs).
    pub loop_count: u32,
    pub loop_last_us: u32,
    pub loop_max_us: u32,
    /// Longest run of the jobs UART, LED, system (µs).
    pub job_max_us: [u32; 3],
}

/// FreeRTOS tasks, a bare-metal superloop (make VARIANT=superloop) or Rust
/// async tasks on Embassy (make VARIANT=embassy).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FwKind {
    #[default]
    Rtos,
    Superloop,
    Embassy,
}

impl FwKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rtos => "FreeRTOS",
            Self::Superloop => "суперцикл",
            Self::Embassy => "Rust · Embassy",
        }
    }
    /// The superloop build ends its PING reply with " superloop", the Embassy build with " embassy".
    pub fn from_ping(version: &str) -> FwKind {
        let v = version.trim_end();
        if v.ends_with(" superloop") {
            Self::Superloop
        } else if v.ends_with(" embassy") {
            Self::Embassy
        } else {
            Self::Rtos
        }
    }
    /// g_diag.fw_kind
    pub fn from_word(w: u32) -> FwKind {
        match w {
            1 => Self::Superloop,
            2 => Self::Embassy,
            _ => Self::Rtos,
        }
    }
    /// No RTOS heap, one stack (MSP) for everything, no SysTick.
    pub fn bare(self) -> bool {
        self != Self::Rtos
    }
    /// Short name for the sidebar.
    pub fn short(self) -> &'static str {
        match self {
            Self::Embassy => "Embassy",
            k => k.label(),
        }
    }
    /// Name of the "rest of the time" row in TASKS.
    pub fn idle_name(self) -> &'static str {
        match self {
            Self::Rtos => "IDLE",
            Self::Superloop => "loop",
            Self::Embassy => "idle",
        }
    }
    /// From the names in a TASKS reply.
    pub fn from_task_names<'a>(mut names: impl Iterator<Item = &'a str>) -> FwKind {
        let mut kind = Self::Rtos;
        for n in names.by_ref() {
            match n {
                "loop" => return Self::Superloop,
                "idle" => kind = Self::Embassy,
                _ => {}
            }
        }
        kind
    }
}

pub const DIAG_MAGIC: u32 = 0xD1A6_0005;
/// Firmware before the reset counters: the first 24 words are the same.
pub const DIAG_MAGIC_V2: u32 = 0xD1A6_0002;
pub const DIAG_FAULT_MAGIC: u32 = 0x0FA0_17ED;
/// Words of the record before the 0.6.0 fields; the symbol size tells the rest.
pub const DIAG_WORDS: u32 = 39;
pub const DIAG_WORDS_MAX: u32 = 46;

impl Diag {
    pub fn from_words(w: &[u32]) -> Option<Diag> {
        if w.len() < 24 {
            return None;
        }
        // words 24.. exist only in the v3 record
        let x = |i: usize| if w[0] == DIAG_MAGIC { w.get(i).copied().unwrap_or(0) } else { 0 };
        let task: Vec<u8> = w[12..16].iter().flat_map(|x| x.to_le_bytes()).collect();
        let task = String::from_utf8_lossy(task.split(|&b| b == 0).next().unwrap_or(&[])).to_string();
        Some(Diag {
            magic: w[0],
            boot_count: w[1],
            reset_cause: w[2],
            heartbeat: w[3],
            fault_magic: w[4],
            error_code: w[5],
            fault_pc: w[6],
            fault_lr: w[7],
            fault_cfsr: w[8],
            fault_hfsr: w[9],
            fault_bfar: w[10],
            fault_mmfar: w[11],
            fault_task: task,
            rx_frames: w[16],
            rx_crc_err: w[17],
            rx_overflow: w[18],
            uart_err: w[19],
            queue_full: w[20],
            last_cmd: w[21],
            spi_ok: w[22],
            spi_fail: w[23],
            fault_line: x(24),
            rst_soft: x(25),
            rst_pin: x(26),
            rst_power: x(27),
            rst_wdg: x(28),
            queue_peak: x(29),
            wdg_missing: x(30),
            pvd_count: x(31),
            pvd_ms: x(32),
            msp_free: x(33),
            msp_size: x(34),
            fw_kind: FwKind::from_word(x(39)),
            loop_count: x(40),
            loop_last_us: x(41),
            loop_max_us: x(42),
            job_max_us: [x(43), x(44), x(45)],
        })
    }
    pub fn valid(&self) -> bool {
        self.magic == DIAG_MAGIC || self.magic == DIAG_MAGIC_V2
    }
    /// The record has reset counters and the assert line (firmware with TASKS).
    pub fn has_counters(&self) -> bool {
        self.magic == DIAG_MAGIC
    }
    /// Names of the tasks in `wdg_missing`.
    pub fn wdg_missing_ru(&self) -> String {
        let names = if self.fw_kind == FwKind::Superloop {
            [(1, "задание sys"), (2, "задание led"), (4, "задание uart")]
        } else if self.fw_kind == FwKind::Embassy {
            [(1, "задача sys (main)"), (2, "задача led"), (4, "задача uart")]
        } else {
            [(1, "defaultTask"), (2, "LedTask"), (4, "Uart1Task")]
        };
        let v: Vec<&str> = names.iter().filter(|(b, _)| self.wdg_missing & b != 0).map(|(_, n)| *n).collect();
        if v.is_empty() {
            "не определена (завис сам контроль, сбой с выключенными прерываниями или проверка assert)".into()
        } else {
            v.join(", ")
        }
    }
    pub fn has_fault(&self) -> bool {
        self.fault_magic == DIAG_FAULT_MAGIC
    }
    pub fn error_name(&self) -> &'static str {
        match self.error_code {
            0 => "нет",
            1 => "Error_Handler (ошибка инициализации HAL)",
            2 => "HardFault",
            3 => "MemManage",
            4 => "BusFault",
            5 => "UsageFault",
            6 => "переполнение стека задачи",
            7 => "нехватка кучи FreeRTOS",
            8 => "configASSERT — проверка в коде FreeRTOS не прошла",
            _ => "неизвестно",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diag_decoding() {
        let mut w = vec![0u32; 24];
        w[0] = DIAG_MAGIC;
        w[4] = DIAG_FAULT_MAGIC;
        w[5] = 6;
        w[12] = u32::from_le_bytes(*b"Uart");
        w[13] = u32::from_le_bytes(*b"1Tas");
        w[14] = u32::from_le_bytes([b'k', 0, 0, 0]);
        let d = Diag::from_words(&w).unwrap();
        assert!(d.valid() && d.has_fault());
        assert_eq!(d.fault_task, "Uart1Task");
        assert!(d.error_name().contains("стека"));
        assert!(d.has_counters());
        // an older record: counters read as zero
        w.resize(39, 7);
        w[0] = DIAG_MAGIC;
        let new = Diag::from_words(&w).unwrap();
        assert_eq!((new.wdg_missing, new.pvd_count), (7, 7));
        assert_eq!(new.wdg_missing_ru(), "defaultTask, LedTask, Uart1Task");
        w[0] = DIAG_MAGIC_V2;
        let old = Diag::from_words(&w).unwrap();
        assert!(old.valid() && !old.has_counters());
        assert_eq!((old.rst_soft, old.queue_peak), (0, 0));
        assert_eq!(old.fw_kind, FwKind::Rtos);
    }

    #[test]
    fn superloop_record_and_ping() {
        let mut w = vec![0u32; 46];
        w[0] = DIAG_MAGIC;
        w[30] = 4;
        w[39] = 1;
        w[42] = 1234;
        w[43] = 900;
        let d = Diag::from_words(&w).unwrap();
        assert_eq!(d.fw_kind, FwKind::Superloop);
        assert_eq!((d.loop_max_us, d.job_max_us[0]), (1234, 900));
        assert_eq!(d.wdg_missing_ru(), "задание uart");
        assert_eq!(FwKind::from_ping("ec55db1 Dec 14 2026 10:00:00 superloop"), FwKind::Superloop);
        assert_eq!(FwKind::from_ping("ec55db1 Dec 14 2026 10:00:00"), FwKind::Rtos);
        assert_eq!(FwKind::from_ping("v1.2.1 Dec 14 2026 10:05:27 embassy"), FwKind::Embassy);
        assert_eq!(FwKind::from_word(2), FwKind::Embassy);
        assert_eq!(FwKind::from_task_names(["uart", "led", "sys", "idle"].into_iter()), FwKind::Embassy);
        assert_eq!(FwKind::from_task_names(["uart", "led", "sys", "loop"].into_iter()), FwKind::Superloop);
        assert_eq!(FwKind::from_task_names(["Uart1Tas", "IDLE"].into_iter()), FwKind::Rtos);
        assert!(FwKind::Embassy.bare() && !FwKind::Rtos.bare());
    }
}
