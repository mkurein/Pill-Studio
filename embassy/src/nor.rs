//! Black Pill SPI NOR (W25Q64), SPI1 PA5/PA6/PA7, CS PA4.

use embassy_stm32::gpio::Output;
use embassy_stm32::mode::Blocking;
use embassy_stm32::spi::{mode::Master, Spi};
use embassy_time::{Duration, Instant, Timer};

const WREN: u8 = 0x06;
const WRDI: u8 = 0x04;
const RDSR: u8 = 0x05;
const READ: u8 = 0x03;
const WRITE: u8 = 0x02;
const RDID: u8 = 0x9F;
const NOR_SECTOR_ERASE: u8 = 0x20;
const NOR_SECTOR: usize = 4096;
const NOR_PAGE: usize = 256;

pub struct Nor {
    spi: Spi<'static, Blocking, Master>,
    cs: Output<'static>,
    pub jedec: u32,
    pub is_nor: bool,
}

impl Nor {
    pub fn new(spi: Spi<'static, Blocking, Master>, cs: Output<'static>) -> Self {
        let mut f = Nor { spi, cs, jedec: 0, is_nor: false };
        f.cs.set_high();
        let mut id = [0u8; 3];
        f.cs.set_low();
        let _ = f.spi.blocking_write(&[RDID]);
        let _ = f.spi.blocking_read(&mut id);
        f.cs.set_high();
        f.jedec = (id[0] as u32) << 16 | (id[1] as u32) << 8 | id[2] as u32;
        // Reject floating buses and unsupported manufacturers before any writes.
        f.is_nor = !matches!(id[0], 0x00 | 0xFF | 0x7F | 0x04)
            && (0x11..=0x19).contains(&id[2]);
        f
    }

    pub fn kind(&self) -> &'static str {
        if !self.is_nor {
            return "unknown";
        }
        if self.jedec >> 8 == 0xEF40 {
            match self.jedec & 0xFF {
                0x15 => return "W25Q16",
                0x16 => return "W25Q32",
                0x17 => return "W25Q64",
                0x18 => return "W25Q128",
                _ => {}
            }
        }
        "NOR"
    }

    fn op(&mut self, op: u8) {
        self.cs.set_low();
        let _ = self.spi.blocking_write(&[op]);
        self.cs.set_high();
    }

    /// command + 24-bit NOR address; CS stays low
    fn cmd_addr(&mut self, op: u8, addr: u32) {
        let a = addr.to_be_bytes();
        self.cs.set_low();
        let _ = self.spi.blocking_write(&[op, a[1], a[2], a[3]]);
    }

    pub fn read_status(&mut self) -> u8 {
        let mut sr = [0u8];
        self.cs.set_low();
        let _ = self.spi.blocking_write(&[RDSR]);
        let _ = self.spi.blocking_read(&mut sr);
        self.cs.set_high();
        sr[0]
    }

    pub fn read(&mut self, addr: u16, buf: &mut [u8]) {
        self.cmd_addr(READ, addr as u32);
        let _ = self.spi.blocking_read(buf);
        self.cs.set_high();
    }

    pub async fn write(&mut self, addr: u16, data: &[u8]) {
                if self.is_nor {
            self.nor_write(addr as u32, data).await;
        }
    }

    /// SR bit 0 (BUSY) after erase/program; other tasks run meanwhile.
    async fn nor_wait(&mut self, timeout_ms: u64) {
        let t0 = Instant::now();
        while self.read_status() & 0x01 != 0 && t0.elapsed() < Duration::from_millis(timeout_ms) {
            Timer::after_micros(500).await;
        }
    }

        /// Read-modify-write of every 4 KB sector the range touches.
    async fn nor_write(&mut self, mut addr: u32, mut data: &[u8]) {
        static mut SEC: [u8; NOR_SECTOR] = [0; NOR_SECTOR];
        // only the uart task writes to memory, never two at a time
        let sec = unsafe { &mut *core::ptr::addr_of_mut!(SEC) };
        while !data.is_empty() {
            let base = addr & !(NOR_SECTOR as u32 - 1);
            let off = (addr - base) as usize;
            let n = (NOR_SECTOR - off).min(data.len());
            self.cmd_addr(READ, base);
            let _ = self.spi.blocking_read(&mut sec[..]);
            self.cs.set_high();
            sec[off..off + n].copy_from_slice(&data[..n]);

            self.op(WREN);
            self.cmd_addr(NOR_SECTOR_ERASE, base);
            self.cs.set_high();
            self.nor_wait(500).await;
            for p in (0..NOR_SECTOR).step_by(NOR_PAGE) {
                self.op(WREN);
                self.cmd_addr(WRITE, base + p as u32);
                let _ = self.spi.blocking_write(&sec[p..p + NOR_PAGE]);
                self.cs.set_high();
                self.nor_wait(10).await;
            }
            addr += n as u32;
            data = &data[n..];
        }
    }

    /// WREN must set WEL (SR bit 1), WRDI must clear it. Returns ok and both SR values.
    pub fn probe(&mut self) -> (bool, [u8; 2]) {
        if !self.is_nor { return (false, [0; 2]); }
        self.op(WREN);
        let sr1 = self.read_status();
        self.op(WRDI);
        let sr2 = self.read_status();
        (sr1 & 0x02 != 0 && sr2 & 0x02 == 0, [sr1, sr2])
    }
}
