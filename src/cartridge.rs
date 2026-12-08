//! Cartridge header parsing and memory bank controllers (MBCs).
//!
//! Supported: ROM only (+RAM), MBC1 (incl. MBC1M multicarts), MBC2, MBC3 (+RTC),
//! MBC5 (+rumble), MBC6 (ROM/RAM banking, flash not emulated), MBC7 (accelerometer +
//! 93LC56 EEPROM), MMM01, HuC1, HuC3 (+RTC) and the Game Boy Camera.
//!
//! Real-time clocks advance with *emulated* time, so emulation stays deterministic.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const CYCLES_PER_SECOND: u64 = 4_194_304;
const CAMERA_WIDTH: usize = 128;
const CAMERA_HEIGHT: usize = 112;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MapperKind {
    None,
    Mbc1,
    Mbc1Multicart,
    Mbc2,
    Mbc3,
    Mbc5,
    Mbc6,
    Mbc7,
    Mmm01,
    HuC1,
    HuC3,
    PocketCamera,
    Unsupported(u8),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CartHeader {
    pub title: String,
    pub cgb_flag: u8,
    pub cart_type: u8,
    pub rom_size_code: u8,
    pub ram_size_code: u8,
    pub header_checksum: u8,
    pub global_checksum: u16,
}

impl CartHeader {
    pub fn parse(rom: &[u8]) -> Self {
        let byte = |i: usize| rom.get(i).copied().unwrap_or(0);
        let cgb_flag = byte(0x143);
        // CGB titles are 11-15 bytes; the rest of the field holds manufacturer code / flag
        let title_end = if cgb_flag & 0x80 != 0 { 0x143 } else { 0x144 };
        let title: String = rom
            .get(0x134..title_end)
            .unwrap_or(&[])
            .iter()
            .take_while(|&&b| b != 0)
            .filter(|b| b.is_ascii_graphic() || **b == b' ')
            .map(|&b| b as char)
            .collect();
        CartHeader {
            title: title.trim().to_string(),
            cgb_flag,
            cart_type: byte(0x147),
            rom_size_code: byte(0x148),
            ram_size_code: byte(0x149),
            header_checksum: byte(0x14D),
            global_checksum: ((byte(0x14E) as u16) << 8) | byte(0x14F) as u16,
        }
    }

    pub fn supports_cgb(&self) -> bool {
        self.cgb_flag & 0x80 != 0
    }

    pub fn cgb_only(&self) -> bool {
        self.cgb_flag == 0xC0
    }
}

// ---------------------------------------------------------------------------
// Real-time clocks
// ---------------------------------------------------------------------------

/// MBC3 real-time clock. Registers: seconds, minutes, hours, day low, day high.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Rtc {
    regs: [u8; 5],
    latched: [u8; 5],
    latch_prev: u8,
    sub_cycles: u64,
}

impl Rtc {
    const MASKS: [u8; 5] = [0x3F, 0x3F, 0x1F, 0xFF, 0xC1];

    fn halted(&self) -> bool {
        self.regs[4] & 0x40 != 0
    }

    fn tick(&mut self, cycles: u32) {
        if self.halted() {
            return;
        }
        self.sub_cycles += cycles as u64;
        if self.sub_cycles >= CYCLES_PER_SECOND {
            let secs = self.sub_cycles / CYCLES_PER_SECOND;
            self.sub_cycles %= CYCLES_PER_SECOND;
            self.advance_seconds(secs);
        }
    }

    pub fn advance_seconds(&mut self, secs: u64) {
        if self.halted() || secs == 0 {
            return;
        }
        let days = (((self.regs[4] & 1) as u64) << 8) | self.regs[3] as u64;
        let mut total = days * 86400
            + (self.regs[2] % 24) as u64 * 3600
            + (self.regs[1] % 60) as u64 * 60
            + (self.regs[0] % 60) as u64
            + secs;
        self.regs[0] = (total % 60) as u8;
        total /= 60;
        self.regs[1] = (total % 60) as u8;
        total /= 60;
        self.regs[2] = (total % 24) as u8;
        let mut days = total / 24;
        let mut carry = self.regs[4] & 0x80;
        if days > 511 {
            carry = 0x80;
            days %= 512;
        }
        self.regs[3] = days as u8;
        self.regs[4] = (self.regs[4] & 0x40) | carry | ((days >> 8) as u8 & 1);
    }

    fn latch(&mut self, value: u8) {
        if self.latch_prev == 0 && value == 1 {
            self.latched = self.regs;
        }
        self.latch_prev = value;
    }

    fn read(&self, reg: usize) -> u8 {
        self.latched[reg] & Self::MASKS[reg]
    }

    fn write(&mut self, reg: usize, value: u8) {
        self.regs[reg] = value & Self::MASKS[reg];
        if reg == 0 {
            self.sub_cycles = 0;
        }
    }

    /// Standard 48-byte RTC footer used by BGB/VBA/mGBA save files.
    fn to_footer(&self, unix_time: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(48);
        for r in self.regs.iter().chain(self.latched.iter()) {
            out.extend_from_slice(&(*r as u32).to_le_bytes());
        }
        out.extend_from_slice(&unix_time.to_le_bytes());
        out
    }

    fn load_footer(&mut self, data: &[u8]) -> Option<u64> {
        if data.len() < 48 {
            return None;
        }
        let word = |i: usize| u32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()) as u8;
        for i in 0..5 {
            self.regs[i] = word(i);
            self.latched[i] = word(i + 5);
        }
        Some(u64::from_le_bytes(data[40..48].try_into().unwrap()))
    }
}

/// HuC3 clock and its nibble-addressed command memory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Huc3 {
    rom_bank: u8,
    ram_bank: u8,
    mode: u8,
    command: u8,
    argument: u8,
    response: u8,
    address: u8,
    memory: Vec<u8>, // 256 nibbles
    minutes: u16,
    days: u16,
    sub_cycles: u64,
}

impl Huc3 {
    fn new() -> Self {
        Huc3 {
            rom_bank: 1,
            ram_bank: 0,
            mode: 0,
            command: 0,
            argument: 0,
            response: 0,
            address: 0,
            memory: vec![0; 256],
            minutes: 0,
            days: 0,
            sub_cycles: 0,
        }
    }

    fn tick(&mut self, cycles: u32) {
        self.sub_cycles += cycles as u64;
        while self.sub_cycles >= CYCLES_PER_SECOND * 60 {
            self.sub_cycles -= CYCLES_PER_SECOND * 60;
            self.minutes += 1;
            if self.minutes >= 1440 {
                self.minutes = 0;
                self.days = (self.days + 1) & 0x0FFF;
            }
        }
    }

    fn execute(&mut self) {
        let addr = self.address as usize;
        match self.command {
            0x1 => {
                self.response = self.memory[addr] & 0x0F;
                self.address = self.address.wrapping_add(1);
            }
            0x3 => {
                self.memory[addr] = self.argument & 0x0F;
                self.address = self.address.wrapping_add(1);
            }
            0x4 => self.address = (self.address & 0xF0) | self.argument,
            0x5 => self.address = (self.address & 0x0F) | (self.argument << 4),
            0x6 => match self.argument {
                0x0 => {
                    // Copy the clock into memory 0x00-0x05 (minutes, then days; 3 nibbles each)
                    for i in 0..3 {
                        self.memory[i] = ((self.minutes >> (i * 4)) & 0x0F) as u8;
                        self.memory[3 + i] = ((self.days >> (i * 4)) & 0x0F) as u8;
                    }
                }
                0x1 => {
                    let nib = |i: usize| self.memory[i] as u16 & 0x0F;
                    self.minutes = (nib(0) | nib(1) << 4 | nib(2) << 8) % 1440;
                    self.days = nib(3) | nib(4) << 4 | nib(5) << 8;
                    self.sub_cycles = 0;
                }
                0x2 => self.response = 0x1, // status: clock OK
                _ => {}
            },
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// MBC7 (accelerometer + EEPROM)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
enum EepromState {
    Idle,
    Command,
    Read,
    Write,
    WriteAll,
}

/// 93LC56 serial EEPROM (128 x 16-bit words), Microwire protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Eeprom {
    cs: bool,
    clk: bool,
    di: bool,
    do_: bool,
    write_enabled: bool,
    state: EepromState,
    shift: u16,
    bits: u8,
    address: u8,
    value: u16,
}

impl Eeprom {
    fn new() -> Self {
        Eeprom {
            cs: false,
            clk: false,
            di: false,
            do_: true,
            write_enabled: false,
            state: EepromState::Idle,
            shift: 0,
            bits: 0,
            address: 0,
            value: 0,
        }
    }

    fn word(ram: &[u8], addr: u8) -> u16 {
        let i = (addr as usize * 2) % ram.len().max(2);
        u16::from_le_bytes([ram[i], ram[i + 1]])
    }

    fn set_word(ram: &mut [u8], addr: u8, value: u16) {
        let i = (addr as usize * 2) % ram.len().max(2);
        ram[i..i + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn read(&self) -> u8 {
        (self.do_ as u8) | (self.di as u8) << 1 | (self.clk as u8) << 6 | (self.cs as u8) << 7
    }

    /// Returns true if EEPROM contents changed.
    fn write(&mut self, value: u8, ram: &mut [u8]) -> bool {
        let cs = value & 0x80 != 0;
        let clk = value & 0x40 != 0;
        let di = value & 0x02 != 0;
        let rising = cs && clk && !self.clk;
        self.cs = cs;
        self.clk = clk;
        self.di = di;
        if !cs {
            self.state = EepromState::Idle;
            return false;
        }
        if !rising || ram.len() < 2 {
            return false;
        }
        let words = (ram.len() / 2) as u8;
        let mut changed = false;
        match self.state {
            EepromState::Idle => {
                if di {
                    self.state = EepromState::Command;
                    self.shift = 0;
                    self.bits = 0;
                }
            }
            EepromState::Command => {
                self.shift = (self.shift << 1) | di as u16;
                self.bits += 1;
                if self.bits == 10 {
                    let opcode = (self.shift >> 8) & 0x03;
                    let addr = (self.shift & 0xFF) as u8 % words;
                    self.bits = 0;
                    self.value = 0;
                    self.address = addr;
                    self.state = EepromState::Idle;
                    match opcode {
                        0b10 => {
                            self.value = Self::word(ram, addr);
                            self.do_ = false; // dummy zero bit
                            self.state = EepromState::Read;
                        }
                        0b01 => self.state = EepromState::Write,
                        0b11 => {
                            if self.write_enabled {
                                Self::set_word(ram, addr, 0xFFFF);
                                changed = true;
                            }
                            self.do_ = true;
                        }
                        _ => match (self.shift >> 6) & 0x03 {
                            0b11 => self.write_enabled = true,
                            0b00 => self.write_enabled = false,
                            0b10 => {
                                if self.write_enabled {
                                    ram.iter_mut().for_each(|b| *b = 0xFF);
                                    changed = true;
                                }
                                self.do_ = true;
                            }
                            _ => self.state = EepromState::WriteAll,
                        },
                    }
                }
            }
            EepromState::Read => {
                self.do_ = self.value & 0x8000 != 0;
                self.value <<= 1;
                self.bits += 1;
                if self.bits == 16 {
                    // Sequential read continues with the next word
                    self.bits = 0;
                    self.address = (self.address + 1) % words;
                    self.value = Self::word(ram, self.address);
                }
            }
            EepromState::Write | EepromState::WriteAll => {
                self.value = (self.value << 1) | di as u16;
                self.bits += 1;
                if self.bits == 16 {
                    if self.write_enabled {
                        if self.state == EepromState::Write {
                            Self::set_word(ram, self.address, self.value);
                        } else {
                            for a in 0..words {
                                Self::set_word(ram, a, self.value);
                            }
                        }
                        changed = true;
                    }
                    self.do_ = true;
                    self.state = EepromState::Idle;
                }
            }
        }
        changed
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mbc7 {
    rom_bank: u8,
    ram_enable2: bool,
    accel_x: u16,
    accel_y: u16,
    latch_ready: bool,
    tilt: (f32, f32),
    eeprom: Eeprom,
}

impl Mbc7 {
    const CENTER: f32 = 0x81D0 as f32;
    const ONE_G: f32 = 0x70 as f32;

    fn read(&self, addr: usize) -> u8 {
        if addr >= 0xB000 {
            return 0xFF;
        }
        match (addr >> 4) & 0x0F {
            2 => self.accel_x as u8,
            3 => (self.accel_x >> 8) as u8,
            4 => self.accel_y as u8,
            5 => (self.accel_y >> 8) as u8,
            6 => 0x00,
            8 => self.eeprom.read(),
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: usize, value: u8, ram: &mut [u8]) -> bool {
        if addr >= 0xB000 {
            return false;
        }
        match (addr >> 4) & 0x0F {
            0 if value == 0x55 => {
                self.accel_x = 0x8000;
                self.accel_y = 0x8000;
                self.latch_ready = true;
            }
            1 if value == 0xAA && self.latch_ready => {
                self.accel_x = (Self::CENTER - self.tilt.0 * Self::ONE_G) as u16;
                self.accel_y = (Self::CENTER - self.tilt.1 * Self::ONE_G) as u16;
                self.latch_ready = false;
            }
            8 => return self.eeprom.write(value, ram),
            _ => {}
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Other mapper state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Mmm01 {
    mapped: bool,
    rom_low: u8,
    rom_mid: u8,
    rom_high: u8,
    rom_mask: u8, // fixed bits of rom_low after mapping
    ram_low: u8,
    ram_high: u8,
    ram_mask: u8,
    mode: bool,
    mode_locked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Camera {
    rom_bank: u8,
    ram_bank: u8,
    regs: Vec<u8>, // 0x36 registers
    /// Sensor image, 128x112 8-bit luminance (0 = black, 255 = white).
    image: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Mapper {
    None,
    Mbc1 { rom_low: u8, bank2: u8, mode: bool, multicart: bool },
    Mbc2 { rom_bank: u8 },
    Mbc3 { rom_bank: u8, select: u8, rtc: Option<Rtc> },
    Mbc5 { rom_bank: u16, ram_bank: u8, rumble_cart: bool },
    Mbc6 { rom_a: u8, rom_b: u8, ram_a: u8, ram_b: u8 },
    Mbc7(Box<Mbc7>),
    Mmm01(Mmm01),
    HuC1 { rom_bank: u8, ram_bank: u8, ir_mode: bool },
    HuC3(Box<Huc3>),
    Camera(Box<Camera>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cartridge {
    /// ROM contents are not part of save states; they are re-attached on load.
    #[serde(skip)]
    pub rom: Arc<Vec<u8>>,
    pub ram: Vec<u8>,
    pub header: CartHeader,
    pub kind: MapperKind,
    pub has_battery: bool,
    pub has_rtc: bool,
    /// Rumble motor state (MBC5 rumble carts, MBC7).
    pub rumble: bool,
    /// Set whenever battery-backed memory changes; cleared by the owner after saving.
    pub ram_dirty: bool,
    ram_enabled: bool,
    mapper: Mapper,
}

impl Default for Cartridge {
    fn default() -> Self {
        Cartridge::from_bytes(Vec::new())
    }
}

fn ram_size_from_code(code: u8) -> usize {
    match code {
        1 => 0x800,
        2 => 0x2000,
        3 => 0x8000,
        4 => 0x20000,
        5 => 0x10000,
        _ => 0,
    }
}

impl Cartridge {
    pub fn from_bytes(rom: Vec<u8>) -> Self {
        let mut header = CartHeader::parse(&rom);

        // MMM01 multicarts keep the menu (and its header) in the last 32 KiB
        if rom.len() >= 0x10000 {
            let menu = &rom[rom.len() - 0x8000..];
            if (0x0B..=0x0D).contains(&menu[0x147]) {
                header = CartHeader::parse(menu);
            }
        }

        let t = header.cart_type;
        let has_battery = matches!(
            t,
            0x03 | 0x06 | 0x09 | 0x0D | 0x0F | 0x10 | 0x13 | 0x1B | 0x1E | 0x20 | 0x22 | 0xFC
                | 0xFE | 0xFF
        );
        let has_rtc = matches!(t, 0x0F | 0x10 | 0xFE);
        let header_ram = ram_size_from_code(header.ram_size_code);

        let (kind, mapper, ram_size) = match t {
            0x00 | 0x08 | 0x09 => (MapperKind::None, Mapper::None, header_ram),
            0x01..=0x03 => {
                let multicart = is_mbc1_multicart(&rom);
                let kind = if multicart { MapperKind::Mbc1Multicart } else { MapperKind::Mbc1 };
                (kind, Mapper::Mbc1 { rom_low: 1, bank2: 0, mode: false, multicart }, header_ram)
            }
            0x05 | 0x06 => (MapperKind::Mbc2, Mapper::Mbc2 { rom_bank: 1 }, 512),
            0x0B..=0x0D => (MapperKind::Mmm01, Mapper::Mmm01(Mmm01::default()), header_ram),
            0x0F..=0x13 => {
                let rtc = has_rtc.then(Rtc::default);
                (MapperKind::Mbc3, Mapper::Mbc3 { rom_bank: 1, select: 0, rtc }, header_ram)
            }
            0x19..=0x1E => (
                MapperKind::Mbc5,
                Mapper::Mbc5 { rom_bank: 1, ram_bank: 0, rumble_cart: t >= 0x1C },
                header_ram,
            ),
            0x20 => (
                MapperKind::Mbc6,
                Mapper::Mbc6 { rom_a: 2, rom_b: 3, ram_a: 0, ram_b: 1 },
                header_ram.max(0x8000),
            ),
            0x22 => (
                MapperKind::Mbc7,
                Mapper::Mbc7(Box::new(Mbc7 {
                    rom_bank: 1,
                    ram_enable2: false,
                    accel_x: 0x8000,
                    accel_y: 0x8000,
                    latch_ready: false,
                    tilt: (0.0, 0.0),
                    eeprom: Eeprom::new(),
                })),
                256,
            ),
            0xFC => (
                MapperKind::PocketCamera,
                Mapper::Camera(Box::new(Camera {
                    rom_bank: 1,
                    ram_bank: 0,
                    regs: vec![0; 0x36],
                    image: default_camera_image(),
                })),
                0x20000,
            ),
            0xFE => (MapperKind::HuC3, Mapper::HuC3(Box::new(Huc3::new())), header_ram.max(0x2000)),
            0xFF => (
                MapperKind::HuC1,
                Mapper::HuC1 { rom_bank: 1, ram_bank: 0, ir_mode: false },
                header_ram.max(0x2000),
            ),
            other => {
                log::warn!("Unsupported cartridge type {:#04X}; running as ROM only", other);
                (MapperKind::Unsupported(other), Mapper::None, header_ram)
            }
        };

        // EEPROM and flash erase to 0xFF; SRAM is zeroed
        let fill = if kind == MapperKind::Mbc7 { 0xFF } else { 0x00 };
        Cartridge {
            rom: Arc::new(rom),
            ram: vec![fill; ram_size],
            header,
            kind,
            has_battery,
            has_rtc,
            rumble: false,
            ram_dirty: false,
            ram_enabled: false,
            mapper,
        }
    }

    pub fn title(&self) -> &str {
        &self.header.title
    }

    // ----- persistence -----------------------------------------------------

    /// Battery-backed data in the common `.sav` layout (RAM, then a 48-byte RTC footer
    /// for MBC3 carts with a clock). `None` if the cartridge has no battery.
    pub fn battery_data(&self, unix_time: u64) -> Option<Vec<u8>> {
        if !self.has_battery {
            return None;
        }
        let mut data = self.ram.clone();
        match &self.mapper {
            Mapper::Mbc3 { rtc: Some(rtc), .. } => data.extend(rtc.to_footer(unix_time)),
            Mapper::HuC3(h) => {
                data.extend_from_slice(&h.minutes.to_le_bytes());
                data.extend_from_slice(&h.days.to_le_bytes());
                data.extend_from_slice(&unix_time.to_le_bytes());
            }
            _ => {}
        }
        Some(data)
    }

    /// Restores a `.sav` file. With `now_unix`, clocks advance by the real time that
    /// passed since the save was written (what players expect); pass `None` for
    /// deterministic behaviour.
    pub fn load_battery_data(&mut self, data: &[u8], now_unix: Option<u64>) {
        let n = data.len().min(self.ram.len());
        self.ram[..n].copy_from_slice(&data[..n]);
        let footer = &data[n..];
        match &mut self.mapper {
            Mapper::Mbc3 { rtc: Some(rtc), .. } => {
                if let (Some(saved), Some(now)) = (rtc.load_footer(footer), now_unix) {
                    rtc.advance_seconds(now.saturating_sub(saved));
                }
            }
            Mapper::HuC3(h) if footer.len() >= 12 => {
                h.minutes = u16::from_le_bytes([footer[0], footer[1]]) % 1440;
                h.days = u16::from_le_bytes([footer[2], footer[3]]) & 0x0FFF;
                if let Some(now) = now_unix {
                    let saved = u64::from_le_bytes(footer[4..12].try_into().unwrap());
                    h.tick_minutes(now.saturating_sub(saved) / 60);
                }
            }
            _ => {}
        }
    }

    // ----- runtime ---------------------------------------------------------

    /// Advances cartridge clocks by `cycles` at 4.194304 MHz.
    pub fn tick(&mut self, cycles: u32) {
        match &mut self.mapper {
            Mapper::Mbc3 { rtc: Some(rtc), .. } => rtc.tick(cycles),
            Mapper::HuC3(h) => h.tick(cycles),
            _ => {}
        }
    }

    /// MBC7 accelerometer input, in g (-1.0..=1.0 is a comfortable range).
    pub fn set_tilt(&mut self, x: f32, y: f32) {
        if let Mapper::Mbc7(m) = &mut self.mapper {
            m.tilt = (x, y);
        }
    }

    /// Game Boy Camera sensor image: 128x112 8-bit luminance.
    pub fn set_camera_image(&mut self, image: &[u8]) {
        if let Mapper::Camera(c) = &mut self.mapper {
            let n = image.len().min(c.image.len());
            c.image[..n].copy_from_slice(&image[..n]);
        }
    }

    fn rom_bank_count(&self) -> usize {
        (self.rom.len() / 0x4000).max(1)
    }

    #[inline]
    fn rom_byte(&self, bank: usize, offset: usize) -> u8 {
        let bank = bank % self.rom_bank_count();
        self.rom.get(bank * 0x4000 + offset).copied().unwrap_or(0xFF)
    }

    #[inline]
    fn ram_index(&self, bank: usize, offset: usize, bank_size: usize) -> Option<usize> {
        if self.ram.is_empty() {
            None
        } else {
            Some((bank * bank_size + offset) % self.ram.len())
        }
    }

    fn rom0_bank(&self) -> usize {
        match &self.mapper {
            Mapper::Mbc1 { bank2, mode: true, multicart, .. } => {
                (*bank2 as usize) << if *multicart { 4 } else { 5 }
            }
            Mapper::Mmm01(m) => {
                if !m.mapped {
                    self.rom_bank_count().saturating_sub(2)
                } else {
                    let low = m.rom_low & m.rom_mask;
                    ((m.rom_high as usize) << 7) | ((m.rom_mid as usize) << 5) | low as usize
                }
            }
            _ => 0,
        }
    }

    fn rom1_bank(&self) -> usize {
        match &self.mapper {
            Mapper::None => 1,
            Mapper::Mbc1 { rom_low, bank2, multicart, .. } => {
                let low = if rom_low & 0x1F == 0 { 1 } else { *rom_low as usize };
                if *multicart {
                    (low & 0x0F) | ((*bank2 as usize) << 4)
                } else {
                    (low & 0x1F) | ((*bank2 as usize) << 5)
                }
            }
            Mapper::Mbc2 { rom_bank } => (*rom_bank & 0x0F).max(1) as usize,
            Mapper::Mbc3 { rom_bank, .. } => (*rom_bank).max(1) as usize,
            Mapper::Mbc5 { rom_bank, .. } => *rom_bank as usize,
            Mapper::Mbc6 { .. } => 1, // handled separately (8 KiB banks)
            Mapper::Mbc7(m) => m.rom_bank.max(1) as usize,
            Mapper::Mmm01(m) => {
                if !m.mapped {
                    return self.rom_bank_count().saturating_sub(1);
                }
                let mut low = m.rom_low;
                if low & !m.rom_mask & 0x1F == 0 {
                    low |= 1;
                }
                ((m.rom_high as usize) << 7) | ((m.rom_mid as usize) << 5) | low as usize
            }
            Mapper::HuC1 { rom_bank, .. } => (*rom_bank).max(1) as usize,
            Mapper::HuC3(h) => (h.rom_bank).max(1) as usize,
            Mapper::Camera(c) => c.rom_bank as usize,
        }
    }

    #[inline]
    pub fn read(&self, address: u16) -> u8 {
        let addr = address as usize;
        match addr {
            0x0000..=0x3FFF => self.rom_byte(self.rom0_bank(), addr),
            0x4000..=0x7FFF => {
                if let Mapper::Mbc6 { rom_a, rom_b, .. } = &self.mapper {
                    let (bank, off) = if addr < 0x6000 { (*rom_a, addr - 0x4000) } else { (*rom_b, addr - 0x6000) };
                    let i = (bank as usize * 0x2000 + off) % self.rom.len().max(1);
                    return self.rom.get(i).copied().unwrap_or(0xFF);
                }
                self.rom_byte(self.rom1_bank(), addr - 0x4000)
            }
            0xA000..=0xBFFF => self.read_ram(addr),
            _ => 0xFF,
        }
    }

    fn read_ram(&self, addr: usize) -> u8 {
        let off = addr - 0xA000;
        match &self.mapper {
            Mapper::HuC3(h) => {
                return match h.mode {
                    0x0 | 0xA => self.ram_index(h.ram_bank as usize, off, 0x2000).map_or(0xFF, |i| self.ram[i]),
                    0xC => 0x80 | (h.command << 4) | h.response,
                    0xD => 0xFF, // semaphore: ready
                    0xE => 0xC0, // IR: no light
                    _ => 0xFF,
                };
            }
            Mapper::HuC1 { ir_mode: true, .. } => return 0xC0,
            Mapper::HuC1 { ram_bank, .. } => {
                return self.ram_index(*ram_bank as usize, off, 0x2000).map_or(0xFF, |i| self.ram[i]);
            }
            _ => {}
        }
        if !self.ram_enabled {
            return 0xFF;
        }
        match &self.mapper {
            Mapper::None => self.ram_index(0, off, 0x2000).map_or(0xFF, |i| self.ram[i]),
            Mapper::Mbc1 { bank2, mode, .. } => {
                let bank = if *mode { *bank2 as usize } else { 0 };
                self.ram_index(bank, off, 0x2000).map_or(0xFF, |i| self.ram[i])
            }
            Mapper::Mbc2 { .. } => 0xF0 | self.ram[off & 0x1FF],
            Mapper::Mbc3 { select, rtc, .. } => match (select, rtc) {
                (0x08..=0x0C, Some(rtc)) => rtc.read((*select - 0x08) as usize),
                (0x00..=0x07, _) => self.ram_index(*select as usize, off, 0x2000).map_or(0xFF, |i| self.ram[i]),
                _ => 0xFF,
            },
            Mapper::Mbc5 { ram_bank, .. } => {
                self.ram_index(*ram_bank as usize, off, 0x2000).map_or(0xFF, |i| self.ram[i])
            }
            Mapper::Mbc6 { ram_a, ram_b, .. } => {
                let (bank, o) = if off < 0x1000 { (*ram_a, off) } else { (*ram_b, off - 0x1000) };
                self.ram_index(bank as usize, o, 0x1000).map_or(0xFF, |i| self.ram[i])
            }
            Mapper::Mbc7(m) => {
                if m.ram_enable2 {
                    m.read(addr)
                } else {
                    0xFF
                }
            }
            Mapper::Mmm01(m) => {
                let bank = ((m.ram_high << 2) | m.ram_low) as usize;
                self.ram_index(bank, off, 0x2000).map_or(0xFF, |i| self.ram[i])
            }
            Mapper::Camera(c) => {
                if c.ram_bank & 0x10 != 0 {
                    // Only register 0 (busy/start) is readable
                    if off & 0x7F == 0 {
                        c.regs[0] & 0x07
                    } else {
                        0x00
                    }
                } else {
                    self.ram_index(c.ram_bank as usize & 0x0F, off, 0x2000).map_or(0xFF, |i| self.ram[i])
                }
            }
            Mapper::HuC1 { .. } | Mapper::HuC3(_) => unreachable!(),
        }
    }

    pub fn write(&mut self, address: u16, value: u8) {
        let addr = address as usize;
        match addr {
            0x0000..=0x7FFF => self.write_register(addr, value),
            0xA000..=0xBFFF => self.write_ram(addr, value),
            _ => {}
        }
    }

    fn write_ram(&mut self, addr: usize, value: u8) {
        let off = addr - 0xA000;
        let index = match &mut self.mapper {
            Mapper::HuC3(h) => {
                match h.mode {
                    0xA => {}
                    0xB => {
                        h.command = (value >> 4) & 0x07;
                        h.argument = value & 0x0F;
                        return;
                    }
                    0xD => {
                        if value & 1 == 0 {
                            h.execute();
                        }
                        return;
                    }
                    _ => return,
                }
                let bank = h.ram_bank as usize;
                self.ram_index(bank, off, 0x2000)
            }
            Mapper::HuC1 { ir_mode: true, .. } => return,
            Mapper::HuC1 { ram_bank, .. } => {
                let bank = *ram_bank as usize;
                self.ram_index(bank, off, 0x2000)
            }
            _ if !self.ram_enabled => return,
            Mapper::None => self.ram_index(0, off, 0x2000),
            Mapper::Mbc1 { bank2, mode, .. } => {
                let bank = if *mode { *bank2 as usize } else { 0 };
                self.ram_index(bank, off, 0x2000)
            }
            Mapper::Mbc2 { .. } => {
                self.ram[off & 0x1FF] = value & 0x0F;
                self.ram_dirty = true;
                return;
            }
            Mapper::Mbc3 { select, rtc, .. } => match (*select, rtc) {
                (0x08..=0x0C, Some(rtc)) => {
                    rtc.write((*select - 0x08) as usize, value);
                    self.ram_dirty = true;
                    return;
                }
                (s @ 0x00..=0x07, _) => self.ram_index(s as usize, off, 0x2000),
                _ => return,
            },
            Mapper::Mbc5 { ram_bank, .. } => {
                let bank = *ram_bank as usize;
                self.ram_index(bank, off, 0x2000)
            }
            Mapper::Mbc6 { ram_a, ram_b, .. } => {
                let (bank, o) = if off < 0x1000 { (*ram_a, off) } else { (*ram_b, off - 0x1000) };
                self.ram_index(bank as usize, o, 0x1000)
            }
            Mapper::Mbc7(m) => {
                if m.ram_enable2 && m.write(addr, value, &mut self.ram) {
                    self.ram_dirty = true;
                }
                return;
            }
            Mapper::Mmm01(m) => {
                let bank = ((m.ram_high << 2) | m.ram_low) as usize;
                self.ram_index(bank, off, 0x2000)
            }
            Mapper::Camera(c) => {
                if c.ram_bank & 0x10 != 0 {
                    let reg = off & 0x7F;
                    if reg < c.regs.len() {
                        c.regs[reg] = value;
                        if reg == 0 && value & 0x01 != 0 {
                            let image = camera_capture(c);
                            // Captured photo lands in RAM bank 0 at 0x0100
                            let end = (0x100 + image.len()).min(self.ram.len());
                            self.ram[0x100..end].copy_from_slice(&image[..end - 0x100]);
                            c.regs[0] &= !0x01; // capture completes instantly
                            self.ram_dirty = true;
                        }
                    }
                    return;
                }
                let bank = c.ram_bank as usize & 0x0F;
                self.ram_index(bank, off, 0x2000)
            }
        };
        if let Some(i) = index {
            self.ram[i] = value;
            self.ram_dirty = true;
        }
    }

    fn write_register(&mut self, addr: usize, value: u8) {
        let ram_enable = value & 0x0F == 0x0A;
        match &mut self.mapper {
            Mapper::None => {}
            Mapper::Mbc1 { rom_low, bank2, mode, .. } => match addr {
                0x0000..=0x1FFF => self.ram_enabled = ram_enable,
                0x2000..=0x3FFF => *rom_low = value & 0x1F,
                0x4000..=0x5FFF => *bank2 = value & 0x03,
                _ => *mode = value & 0x01 != 0,
            },
            Mapper::Mbc2 { rom_bank } => {
                if addr <= 0x3FFF {
                    // Address bit 8 selects between RAM enable and ROM bank
                    if addr & 0x0100 == 0 {
                        self.ram_enabled = ram_enable;
                    } else {
                        *rom_bank = value & 0x0F;
                    }
                }
            }
            Mapper::Mbc3 { rom_bank, select, rtc } => match addr {
                0x0000..=0x1FFF => self.ram_enabled = ram_enable,
                0x2000..=0x3FFF => *rom_bank = value & 0x7F,
                0x4000..=0x5FFF => *select = value & 0x0F,
                _ => {
                    if let Some(rtc) = rtc {
                        rtc.latch(value);
                    }
                }
            },
            Mapper::Mbc5 { rom_bank, ram_bank, rumble_cart } => match addr {
                0x0000..=0x1FFF => self.ram_enabled = ram_enable,
                0x2000..=0x2FFF => *rom_bank = (*rom_bank & 0x100) | value as u16,
                0x3000..=0x3FFF => *rom_bank = (*rom_bank & 0xFF) | (((value & 0x01) as u16) << 8),
                0x4000..=0x5FFF => {
                    if *rumble_cart {
                        self.rumble = value & 0x08 != 0;
                        *ram_bank = value & 0x07;
                    } else {
                        *ram_bank = value & 0x0F;
                    }
                }
                _ => {}
            },
            Mapper::Mbc6 { rom_a, rom_b, ram_a, ram_b } => match addr {
                0x0000..=0x03FF => self.ram_enabled = ram_enable,
                0x0400..=0x07FF => *ram_a = value & 0x07,
                0x0800..=0x0BFF => *ram_b = value & 0x07,
                0x2000..=0x27FF => *rom_a = value & 0x7F,
                0x3000..=0x37FF => *rom_b = value & 0x7F,
                _ => {} // flash control: not emulated
            },
            Mapper::Mbc7(m) => match addr {
                0x0000..=0x1FFF => self.ram_enabled = ram_enable,
                0x2000..=0x3FFF => m.rom_bank = value & 0x7F,
                0x4000..=0x5FFF => m.ram_enable2 = value == 0x40,
                _ => {}
            },
            Mapper::Mmm01(m) => match addr {
                0x0000..=0x1FFF => {
                    self.ram_enabled = ram_enable;
                    if !m.mapped {
                        m.ram_mask = (value >> 4) & 0x03;
                        if value & 0x40 != 0 {
                            m.mapped = true;
                        }
                    }
                }
                0x2000..=0x3FFF => {
                    if m.mapped {
                        m.rom_low = (m.rom_low & m.rom_mask) | (value & 0x1F & !m.rom_mask);
                    } else {
                        m.rom_low = value & 0x1F;
                        m.rom_mid = (value >> 5) & 0x03;
                    }
                }
                0x4000..=0x5FFF => {
                    m.ram_low = (m.ram_low & m.ram_mask) | (value & 0x03 & !m.ram_mask);
                    if !m.mapped {
                        m.ram_high = (value >> 2) & 0x03;
                        m.rom_high = (value >> 4) & 0x03;
                        m.mode_locked = value & 0x40 != 0;
                    }
                }
                _ => {
                    if !m.mode_locked {
                        m.mode = value & 0x01 != 0;
                    }
                    if !m.mapped {
                        // Mask bits 2-5 fix ROM bank bits 1-4
                        m.rom_mask = ((value >> 2) & 0x0F) << 1;
                    }
                }
            },
            Mapper::HuC1 { rom_bank, ram_bank, ir_mode } => match addr {
                0x0000..=0x1FFF => *ir_mode = value & 0x0F == 0x0E,
                0x2000..=0x3FFF => *rom_bank = value & 0x3F,
                0x4000..=0x5FFF => *ram_bank = value & 0x03,
                _ => {}
            },
            Mapper::HuC3(h) => match addr {
                0x0000..=0x1FFF => h.mode = value & 0x0F,
                0x2000..=0x3FFF => h.rom_bank = value & 0x7F,
                0x4000..=0x5FFF => h.ram_bank = value & 0x03,
                _ => {}
            },
            Mapper::Camera(c) => match addr {
                0x0000..=0x1FFF => self.ram_enabled = ram_enable,
                0x2000..=0x3FFF => c.rom_bank = value & 0x3F,
                0x4000..=0x5FFF => c.ram_bank = value & 0x1F,
                _ => {}
            },
        }
    }
}

impl Huc3 {
    fn tick_minutes(&mut self, minutes: u64) {
        let total = self.minutes as u64 + minutes;
        self.minutes = (total % 1440) as u16;
        self.days = ((self.days as u64 + total / 1440) & 0x0FFF) as u16;
    }
}

/// MBC1M multicarts are 1 MiB MBC1 carts with a second Nintendo logo at bank 0x10.
fn is_mbc1_multicart(rom: &[u8]) -> bool {
    if rom.len() != 0x10_0000 {
        return false;
    }
    const LOGO_START: [u8; 8] = [0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B];
    rom.get(0x40104..0x4010C) == Some(&LOGO_START[..])
}

fn default_camera_image() -> Vec<u8> {
    // Diagonal gradient so captures are visibly "something"
    (0..CAMERA_HEIGHT)
        .flat_map(|y| (0..CAMERA_WIDTH).map(move |x| ((x + y) * 255 / (CAMERA_WIDTH + CAMERA_HEIGHT)) as u8))
        .collect()
}

/// Converts the sensor image to 2bpp tiles using the camera's dither matrix.
fn camera_capture(c: &Camera) -> Vec<u8> {
    let mut tiles = vec![0u8; CAMERA_WIDTH * CAMERA_HEIGHT / 4];
    for y in 0..CAMERA_HEIGHT {
        for x in 0..CAMERA_WIDTH {
            let v = c.image[y * CAMERA_WIDTH + x];
            let m = 0x06 + ((y & 3) * 4 + (x & 3)) * 3;
            let (t0, t1, t2) = (c.regs[m], c.regs[m + 1], c.regs[m + 2]);
            let color = if v < t0 {
                3
            } else if v < t1 {
                2
            } else if v < t2 {
                1
            } else {
                0
            };
            let tile = (y / 8) * (CAMERA_WIDTH / 8) + x / 8;
            let i = tile * 16 + (y % 8) * 2;
            let bit = 7 - (x % 8);
            tiles[i] |= (color & 1) << bit;
            tiles[i + 1] |= (color >> 1) << bit;
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom_with(cart_type: u8, banks: usize, ram_code: u8) -> Cartridge {
        let mut rom = vec![0u8; banks * 0x4000];
        for b in 0..banks {
            rom[b * 0x4000] = b as u8;
        }
        rom[0x147] = cart_type;
        rom[0x149] = ram_code;
        Cartridge::from_bytes(rom)
    }

    #[test]
    fn mbc1_bank_switching() {
        let mut c = rom_with(0x01, 64, 0);
        assert_eq!(c.read(0x4000), 1);
        c.write(0x2000, 0x05);
        assert_eq!(c.read(0x4000), 5);
        c.write(0x2000, 0x00); // bank 0 maps to 1
        assert_eq!(c.read(0x4000), 1);
        c.write(0x2000, 0x01);
        c.write(0x4000, 0x01); // upper bits -> bank 0x21
        assert_eq!(c.read(0x4000), 0x21);
        c.write(0x6000, 0x01); // mode 1 also maps bank 0x20 at 0x0000
        assert_eq!(c.read(0x0000), 0x20);
    }

    #[test]
    fn mbc1_multicart_uses_4_bit_low_register() {
        let mut rom = vec![0u8; 0x10_0000];
        for b in 0..64 {
            rom[b * 0x4000] = b as u8;
        }
        rom[0x147] = 0x01;
        let logo = [0xCE, 0xED, 0x66, 0x66, 0xCC, 0x0D, 0x00, 0x0B];
        rom[0x40104..0x4010C].copy_from_slice(&logo);
        let mut c = Cartridge::from_bytes(rom);
        assert_eq!(c.kind, MapperKind::Mbc1Multicart);
        c.write(0x4000, 0x01);
        c.write(0x2000, 0x02);
        assert_eq!(c.read(0x4000), 0x12);
    }

    #[test]
    fn mbc2_uses_address_bit_8() {
        let mut c = rom_with(0x05, 16, 0);
        c.write(0x2100, 0x07);
        assert_eq!(c.read(0x4000), 7);
        c.write(0x0000, 0x0A);
        c.write(0xA001, 0xFF);
        assert_eq!(c.read(0xA201), 0xFF); // 512 half-bytes, mirrored, upper nibble reads 1s
    }

    #[test]
    fn mbc5_bank_zero_and_high_bit() {
        let mut c = rom_with(0x19, 4, 0);
        c.write(0x2000, 0x00);
        assert_eq!(c.read(0x4000), 0);
        c.write(0x2000, 0x03);
        assert_eq!(c.read(0x4000), 3);
    }

    #[test]
    fn mbc5_rumble_bit() {
        let mut c = rom_with(0x1C, 4, 3);
        c.write(0x4000, 0x09);
        assert!(c.rumble);
    }

    #[test]
    fn bank_number_wraps_to_rom_size() {
        let mut c = rom_with(0x13, 4, 0);
        c.write(0x2000, 0x06); // 6 % 4 = 2
        assert_eq!(c.read(0x4000), 2);
    }

    #[test]
    fn external_ram_requires_enable() {
        let mut c = rom_with(0x03, 4, 3);
        c.write(0xA000, 0x42);
        assert_eq!(c.read(0xA000), 0xFF);
        c.write(0x0000, 0x0A);
        c.write(0xA000, 0x42);
        assert_eq!(c.read(0xA000), 0x42);
        assert!(c.ram_dirty);
    }

    #[test]
    fn mbc3_rtc_counts_emulated_time_and_latches() {
        let mut c = rom_with(0x10, 4, 3);
        c.write(0x0000, 0x0A);
        c.tick((CYCLES_PER_SECOND * 61) as u32);
        c.write(0x6000, 0x00);
        c.write(0x6000, 0x01);
        c.write(0x4000, 0x08);
        assert_eq!(c.read(0xA000), 1); // seconds
        c.write(0x4000, 0x09);
        assert_eq!(c.read(0xA000), 1); // minutes
    }

    #[test]
    fn rtc_day_overflow_sets_carry() {
        let mut rtc = Rtc::default();
        rtc.advance_seconds(512 * 86400 + 5);
        assert_eq!(rtc.regs[0], 5);
        assert_eq!(rtc.regs[4] & 0x80, 0x80);
    }

    #[test]
    fn battery_roundtrip_with_rtc_footer() {
        let mut c = rom_with(0x10, 4, 3);
        c.write(0x0000, 0x0A);
        c.write(0xA000, 0x77);
        c.tick((CYCLES_PER_SECOND * 10) as u32);
        let data = c.battery_data(1000).unwrap();
        assert_eq!(data.len(), 0x8000 + 48);

        let mut d = rom_with(0x10, 4, 3);
        d.load_battery_data(&data, Some(1030)); // 30 s of real time passed
        d.write(0x0000, 0x0A);
        assert_eq!(d.read(0xA000), 0x77);
        d.write(0x6000, 0x00);
        d.write(0x6000, 0x01);
        d.write(0x4000, 0x08);
        assert_eq!(d.read(0xA000), 40);
    }

    fn mbc7_send(c: &mut Cartridge, bits: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &b in bits {
            let di = (b & 1) << 1;
            c.write(0xA080, 0x80 | di);
            c.write(0xA080, 0xC0 | di);
            out.push(c.read(0xA080) & 1);
        }
        out
    }

    fn bits_of(value: u32, count: usize) -> Vec<u8> {
        (0..count).rev().map(|i| ((value >> i) & 1) as u8).collect()
    }

    #[test]
    fn mbc7_eeprom_write_then_read() {
        let mut c = rom_with(0x22, 8, 0);
        c.write(0x0000, 0x0A);
        c.write(0x4000, 0x40);
        // EWEN: 1 00 11xxxxxx
        mbc7_send(&mut c, &[1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0]);
        c.write(0xA080, 0x00);
        // WRITE addr 5: 1 01 00000101 + data
        let mut cmd = vec![1, 0, 1];
        cmd.extend(bits_of(5, 8));
        cmd.extend(bits_of(0xBEEF, 16));
        mbc7_send(&mut c, &cmd);
        c.write(0xA080, 0x00);
        // READ addr 5: 1 10 00000101, then clock out dummy + 16 bits
        let mut cmd = vec![1, 1, 0];
        cmd.extend(bits_of(5, 8));
        mbc7_send(&mut c, &cmd);
        let out = mbc7_send(&mut c, &[0; 16]);
        let value = out.iter().fold(0u16, |acc, b| (acc << 1) | *b as u16);
        assert_eq!(value, 0xBEEF);
        assert!(c.ram_dirty);
    }

    #[test]
    fn mbc7_accelerometer_latch() {
        let mut c = rom_with(0x22, 8, 0);
        c.write(0x0000, 0x0A);
        c.write(0x4000, 0x40);
        c.set_tilt(0.0, 0.0);
        c.write(0xA000, 0x55);
        c.write(0xA010, 0xAA);
        let x = c.read(0xA020) as u16 | (c.read(0xA030) as u16) << 8;
        assert_eq!(x, 0x81D0);
    }

    #[test]
    fn huc1_ir_mode_and_ram() {
        let mut c = rom_with(0xFF, 8, 3);
        c.write(0x0000, 0x0E);
        assert_eq!(c.read(0xA000), 0xC0);
        c.write(0x0000, 0x0A);
        c.write(0xA000, 0x12);
        assert_eq!(c.read(0xA000), 0x12);
        c.write(0x2000, 0x05);
        assert_eq!(c.read(0x4000), 5);
    }

    #[test]
    fn huc3_rtc_command_protocol() {
        let mut c = rom_with(0xFE, 8, 3);
        c.tick((CYCLES_PER_SECOND * 60 * 3) as u32); // 3 minutes
        c.write(0x0000, 0x0B);
        c.write(0xA000, 0x60); // extended 0: latch clock into memory
        c.write(0x0000, 0x0D);
        c.write(0xA000, 0xFE);
        c.write(0x0000, 0x0B);
        c.write(0xA000, 0x40); // address low = 0
        c.write(0x0000, 0x0D);
        c.write(0xA000, 0xFE);
        c.write(0x0000, 0x0B);
        c.write(0xA000, 0x10); // read & increment
        c.write(0x0000, 0x0D);
        c.write(0xA000, 0xFE);
        c.write(0x0000, 0x0C);
        assert_eq!(c.read(0xA000) & 0x0F, 3);
    }

    #[test]
    fn mmm01_starts_in_menu_and_maps_game() {
        let mut rom = vec![0u8; 16 * 0x4000];
        for b in 0..16 {
            rom[b * 0x4000] = b as u8;
        }
        let menu = rom.len() - 0x8000;
        rom[menu + 0x147] = 0x0B;
        let mut c = Cartridge::from_bytes(rom);
        assert_eq!(c.kind, MapperKind::Mmm01);
        assert_eq!(c.read(0x0000), 14); // last 32 KiB
        assert_eq!(c.read(0x4000), 15);
        c.write(0x2000, 0x04); // game base bank 4
        c.write(0x6000, 0x3C); // mask all low bits -> fixed
        c.write(0x0000, 0x40); // map
        assert_eq!(c.read(0x0000), 4);
    }

    #[test]
    fn camera_capture_writes_tiles() {
        let mut c = rom_with(0xFC, 8, 0);
        c.write(0x0000, 0x0A);
        c.write(0x4000, 0x10); // registers
        for i in 0..48 {
            c.write(0xA006 + i, 0x80); // all thresholds at mid-gray
        }
        c.set_camera_image(&vec![0u8; CAMERA_WIDTH * CAMERA_HEIGHT]); // black
        c.write(0xA000, 0x01);
        assert_eq!(c.read(0xA000) & 1, 0); // not busy
        c.write(0x4000, 0x00);
        assert_eq!(c.read(0xA100), 0xFF); // black pixels = colour 3
        assert_eq!(c.read(0xA101), 0xFF);
    }
}
