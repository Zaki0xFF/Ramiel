use crate::apu::APU;
use crate::cartridge::Cartridge;
use crate::gpu::*;
use crate::instructions::*;
use crate::registers::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct CPU {
    pub registers: Registers,
    pub pc: u16,
    pub sp: u16,
    pub bus: MemoryBus,
    is_halted: bool,
    /// Set after executing an illegal opcode; the real CPU locks up.
    locked: bool,
    /// System (single-speed) T-cycles taken by the last `step()`.
    pub cycle_count: u16,
    /// Total system T-cycles since power on.
    pub total_cycles: u64,
    #[serde(skip)]
    pub debug_mode: bool,
    ime_enable_delay: u8,
}

/// CGB VRAM DMA (general purpose or HBlank).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Hdma {
    pub source: u16,
    pub dest: u16,
    pub remaining: u8, // 16-byte blocks left for an HBlank transfer
    pub active: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MemoryBus {
    /// I/O registers, HRAM and IE (0xFF00-0xFFFF); lower addresses are unused.
    pub memory: Vec<u8>,
    /// Work RAM: 8 banks of 4 KiB (banks 2-7 only reachable in CGB mode).
    pub wram: Vec<u8>,
    pub wram_bank: u8,
    pub cart: Cartridge,
    pub boot_rom: Option<Vec<u8>>,
    pub gpu: GPU,
    pub apu: APU,
    /// Internal 16-bit system counter; DIV is its upper byte.
    pub div_counter: u16,
    /// Internal state: 1=Pressed. Bits: 0=Right, 1=Left, 2=Up, 3=Down, 4=A, 5=B, 6=Select, 7=Start
    pub joypad_state: u8,
    #[serde(skip)]
    pub serial_out: String,
    #[serde(skip)]
    pub echo_serial: bool,

    /// Running in Game Boy Color mode.
    pub cgb: bool,
    pub double_speed: bool,
    pub speed_switch_armed: bool,
    pub hdma: Hdma,
    /// CPU cycles to add to the current instruction (general purpose DMA stall).
    stall_cycles: u32,
}

impl MemoryBus {
    pub fn new(cgb: bool) -> Self {
        MemoryBus {
            memory: vec![0u8; 0x10000],
            wram: vec![0u8; 0x8000],
            wram_bank: 1,
            cart: Cartridge::default(),
            boot_rom: None,
            gpu: GPU::new(cgb),
            apu: APU::new(44100),
            div_counter: 0,
            joypad_state: 0,
            serial_out: String::new(),
            echo_serial: false,
            cgb,
            double_speed: false,
            speed_switch_armed: false,
            hdma: Hdma::default(),
            stall_cycles: 0,
        }
    }

    pub fn request_interrupt(&mut self, bit: u8) {
        self.memory[0xFF0F] |= 1 << bit;
    }

    /// Updates pressed buttons and raises the joypad interrupt on a new press.
    pub fn set_joypad(&mut self, state: u8) {
        if state & !self.joypad_state != 0 {
            self.request_interrupt(4);
        }
        self.joypad_state = state;
    }

    fn read_joypad(&self) -> u8 {
        let select = self.memory[0xFF00] & 0x30;
        let mut low = 0x0F;
        if select & 0x10 == 0 {
            low &= !(self.joypad_state & 0x0F); // Right, Left, Up, Down
        }
        if select & 0x20 == 0 {
            low &= !(self.joypad_state >> 4); // A, B, Select, Start
        }
        0xC0 | select | low
    }

    #[inline(always)]
    fn wram_index(&self, addr: usize) -> usize {
        if addr < 0xD000 {
            addr - 0xC000
        } else {
            let bank = if self.cgb { self.wram_bank.max(1) as usize } else { 1 };
            bank * 0x1000 + (addr - 0xD000)
        }
    }

    #[inline(always)]
    fn boot_rom_byte(&self, addr: usize) -> Option<u8> {
        let boot = self.boot_rom.as_ref()?;
        // CGB boot ROMs are 2304 bytes; 0x100-0x1FF is the cartridge header
        if addr < 0x100 || (boot.len() > 0x100 && (0x200..boot.len()).contains(&addr)) {
            Some(boot[addr])
        } else {
            None
        }
    }

    #[inline(always)]
    pub fn read_byte(&self, address: u16) -> u8 {
        let addr = address as usize;
        match addr {
            0x0000..=0x08FF if self.boot_rom.is_some() => {
                self.boot_rom_byte(addr).unwrap_or_else(|| self.cart.read(address))
            }
            0x0000..=0x7FFF | 0xA000..=0xBFFF => self.cart.read(address),
            VRAM_BEGIN..=VRAM_END => self.gpu.read_vram(addr - VRAM_BEGIN),
            0xC000..=0xDFFF => self.wram[self.wram_index(addr)],
            0xE000..=0xFDFF => self.wram[self.wram_index(addr - 0x2000)],
            0xFE00..=0xFE9F => self.gpu.read_oam(addr - 0xFE00),
            0xFEA0..=0xFEFF => 0xFF,
            0xFF00 => self.read_joypad(),
            0xFF02 => self.memory[addr] | 0x7E,
            0xFF04 => (self.div_counter >> 8) as u8,
            0xFF07 => self.memory[addr] | 0xF8,
            0xFF0F => self.memory[addr] | 0xE0,
            0xFF10..=0xFF3F => self.apu.read_byte(address),
            0xFF40 => self.gpu.lcdc,
            0xFF41 => self.gpu.read_stat(),
            0xFF42 => self.gpu.scy,
            0xFF43 => self.gpu.scx,
            0xFF44 => self.gpu.ly,
            0xFF45 => self.gpu.lyc,
            0xFF46 => self.memory[addr],
            0xFF47 => self.gpu.bgp,
            0xFF48 => self.gpu.obp0,
            0xFF49 => self.gpu.obp1,
            0xFF4A => self.gpu.wy,
            0xFF4B => self.gpu.wx,
            0xFF4D if self.cgb => {
                0x7E | (self.double_speed as u8) << 7 | self.speed_switch_armed as u8
            }
            0xFF4F if self.cgb => 0xFE | self.gpu.vram_bank,
            0xFF55 if self.cgb => {
                if self.hdma.active {
                    self.hdma.remaining.wrapping_sub(1) & 0x7F
                } else {
                    0xFF
                }
            }
            0xFF68 if self.cgb => self.gpu.bcps | 0x40,
            0xFF69 if self.cgb => self.gpu.read_bcpd(),
            0xFF6A if self.cgb => self.gpu.ocps | 0x40,
            0xFF6B if self.cgb => self.gpu.read_ocpd(),
            0xFF70 if self.cgb => 0xF8 | self.wram_bank,
            // Unmapped I/O
            0xFF03 | 0xFF08..=0xFF0E | 0xFF4C..=0xFF7F => 0xFF,
            _ => self.memory[addr],
        }
    }

    #[inline(always)]
    pub fn write_byte(&mut self, address: u16, value: u8) {
        let addr = address as usize;
        match addr {
            0x0000..=0x7FFF | 0xA000..=0xBFFF => self.cart.write(address, value),
            VRAM_BEGIN..=VRAM_END => self.gpu.write_vram(addr - VRAM_BEGIN, value),
            0xC000..=0xDFFF => {
                let i = self.wram_index(addr);
                self.wram[i] = value;
            }
            0xE000..=0xFDFF => {
                let i = self.wram_index(addr - 0x2000);
                self.wram[i] = value;
            }
            0xFE00..=0xFE9F => self.gpu.write_oam(addr - 0xFE00, value),
            0xFEA0..=0xFEFF => {}
            0xFF00 => self.memory[addr] = value & 0x30,
            0xFF02 => {
                self.memory[addr] = value;
                // Transfer with internal clock. No link partner, so 0xFF is shifted in.
                if value & 0x81 == 0x81 {
                    let byte = self.memory[0xFF01];
                    self.serial_out.push(byte as char);
                    if self.echo_serial {
                        use std::io::Write;
                        print!("{}", byte as char);
                        let _ = std::io::stdout().flush();
                    }
                    self.memory[0xFF01] = 0xFF;
                    self.memory[0xFF02] &= !0x80;
                    self.request_interrupt(3);
                }
            }
            0xFF04 => self.div_counter = 0,
            0xFF10..=0xFF3F => self.apu.write_byte(address, value),
            0xFF40 => self.gpu.write_lcdc(value),
            0xFF41 => self.gpu.write_stat(value),
            0xFF42 => self.gpu.scy = value,
            0xFF43 => self.gpu.scx = value,
            0xFF44 => {} // LY is read-only
            0xFF45 => self.gpu.lyc = value,
            0xFF46 => {
                // OAM DMA: copies 160 bytes from (value * 0x100) to OAM
                let source_base = (value as u16) << 8;
                for i in 0..160 {
                    let byte = self.read_byte(source_base + i);
                    self.gpu.write_oam(i as usize, byte);
                }
                self.memory[addr] = value;
            }
            0xFF47 => self.gpu.bgp = value,
            0xFF48 => self.gpu.obp0 = value,
            0xFF49 => self.gpu.obp1 = value,
            0xFF4A => self.gpu.wy = value,
            0xFF4B => self.gpu.wx = value,
            0xFF4D if self.cgb => self.speed_switch_armed = value & 0x01 != 0,
            0xFF4F if self.cgb => self.gpu.vram_bank = value & 0x01,
            0xFF50 => {
                if value != 0 {
                    self.boot_rom = None;
                }
                self.memory[addr] = value;
            }
            0xFF51 if self.cgb => self.hdma.source = (self.hdma.source & 0x00FF) | (value as u16) << 8,
            0xFF52 if self.cgb => self.hdma.source = (self.hdma.source & 0xFF00) | (value & 0xF0) as u16,
            0xFF53 if self.cgb => {
                self.hdma.dest = (self.hdma.dest & 0x00FF) | ((value & 0x1F) as u16) << 8
            }
            0xFF54 if self.cgb => self.hdma.dest = (self.hdma.dest & 0xFF00) | (value & 0xF0) as u16,
            0xFF55 if self.cgb => self.start_hdma(value),
            0xFF68 if self.cgb => self.gpu.bcps = value & 0xBF,
            0xFF69 if self.cgb => self.gpu.write_bcpd(value),
            0xFF6A if self.cgb => self.gpu.ocps = value & 0xBF,
            0xFF6B if self.cgb => self.gpu.write_ocpd(value),
            0xFF70 if self.cgb => self.wram_bank = value & 0x07,
            _ => self.memory[addr] = value,
        }
    }

    fn start_hdma(&mut self, value: u8) {
        let blocks = (value & 0x7F) + 1;
        if self.hdma.active && value & 0x80 == 0 {
            self.hdma.active = false; // cancel running HBlank DMA
            return;
        }
        if value & 0x80 == 0 {
            // General purpose DMA: copy everything now, CPU is stalled meanwhile
            for _ in 0..blocks {
                self.hdma_block();
            }
            let per_block = if self.double_speed { 64 } else { 32 };
            self.stall_cycles += blocks as u32 * per_block;
        } else {
            self.hdma.active = true;
            self.hdma.remaining = blocks;
        }
    }

    fn hdma_block(&mut self) {
        for i in 0..16 {
            let byte = self.read_byte(self.hdma.source.wrapping_add(i));
            let dest = (self.hdma.dest.wrapping_add(i) & 0x1FFF) as usize;
            self.gpu.write_vram(dest, byte);
        }
        self.hdma.source = self.hdma.source.wrapping_add(16);
        self.hdma.dest = (self.hdma.dest + 16) & 0x1FF0;
    }

    /// Called when the PPU enters HBlank.
    fn on_hblank(&mut self) {
        if self.hdma.active {
            self.hdma_block();
            self.stall_cycles += if self.double_speed { 64 } else { 32 };
            self.hdma.remaining -= 1;
            if self.hdma.remaining == 0 {
                self.hdma.active = false;
            }
        }
    }
}

impl Default for CPU {
    fn default() -> Self {
        CPU {
            registers: Registers {
                a: 0,
                b: 0,
                c: 0,
                d: 0,
                e: 0,
                f: FlagsRegister {
                    zero: false,
                    subtract: false,
                    half_carry: false,
                    carry: false,
                },
                h: 0,
                l: 0,
                ime: false,
            },
            pc: 0,
            sp: 0,
            bus: MemoryBus::new(false),
            is_halted: false,
            locked: false,
            cycle_count: 0,
            total_cycles: 0,
            debug_mode: false,
            ime_enable_delay: 0,
        }
    }
}

impl CPU {
    /// Powers on a Game Boy (`cgb = false`) or Game Boy Color (`cgb = true`) with the
    /// given cartridge. With a boot ROM execution starts at 0x0000; otherwise registers
    /// and I/O are set to the state the official boot ROM leaves behind.
    pub fn new(cart: Cartridge, cgb: bool, boot_rom: Option<Vec<u8>>) -> Self {
        let mut bus = MemoryBus::new(cgb);
        bus.cart = cart;
        let mut cpu = CPU { bus, ..CPU::default() };

        if let Some(boot) = boot_rom {
            cpu.bus.boot_rom = Some(boot);
            return cpu;
        }

        cpu.pc = 0x100;
        cpu.sp = 0xFFFE;
        if cgb {
            cpu.registers.a = 0x11;
            cpu.registers.f = 0x80.into();
            cpu.registers.set_bc(0x0000);
            cpu.registers.set_de(0xFF56);
            cpu.registers.set_hl(0x000D);
            cpu.bus.div_counter = 0x1EA0;
        } else {
            cpu.registers.a = 0x01;
            cpu.registers.f = 0xB0.into();
            cpu.registers.set_bc(0x0013);
            cpu.registers.set_de(0x00D8);
            cpu.registers.set_hl(0x014D);
            cpu.bus.div_counter = 0xABCC;
        }

        let io: [(u16, u8); 24] = [
            (0xFF00, 0xCF), (0xFF05, 0x00), (0xFF06, 0x00), (0xFF07, 0xF8),
            (0xFF0F, 0xE1), (0xFF26, 0xF1), (0xFF10, 0x80), (0xFF11, 0xBF),
            (0xFF12, 0xF3), (0xFF14, 0xBF), (0xFF16, 0x3F), (0xFF19, 0xBF),
            (0xFF1A, 0x7F), (0xFF1B, 0xFF), (0xFF1C, 0x9F), (0xFF1E, 0xBF),
            (0xFF20, 0xFF), (0xFF23, 0xBF), (0xFF24, 0x77), (0xFF25, 0xF3),
            (0xFF40, 0x91), (0xFF47, 0xFC), (0xFF48, 0xFF), (0xFF49, 0xFF),
        ];
        for (addr, value) in io {
            cpu.bus.write_byte(addr, value);
        }
        // Triggering channel 1 above starts the boot "ding"; silence it.
        cpu.bus.apu.silence_channels();
        cpu.bus.memory[0xFF0F] = 0xE1;
        cpu.bus.memory[0xFF50] = 0x01;
        cpu
    }

    fn get_instruction_cycles(&self, instruction: &Instruction) -> u16 {
        match instruction {
            Instruction::ADC(target) => match target {
                Target::Const8() => 2,
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 2,
                _ => 1,
            },
            Instruction::ADD(target, source) => {
                match (target, source) {
                    (Target::Register(_), Target::Register(_)) => 1,
                    (Target::Register(_), Target::MemoryR16(_)) => 2,
                    (Target::Register(_), Target::Const16()) => 2,
                    (Target::MemoryR16(_), Target::Register16(_)) => 2,
                    (Target::Register16(_), Target::Register16(_)) => 2,
                    (Target::Register16(_), Target::Const8()) => 4,
                    (Target::Register(_), Target::Const8()) => 2,
                    _ => panic!("Invalid ADD instruction instruction cycle count target: {:?}, source: {:?}", target, source),
                }
            }
            Instruction::AND(target, source) => match (target, source) {
                (Target::Register(_), Target::Register(_)) => 1,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                (Target::Register(_), Target::Const8()) => 2,
                _ => 1,
            },
            Instruction::BIT(_, target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 3,
                _ => 1,
            },
            Instruction::CALL(condition, _) => match condition {
                JumpCondition::Always => 6,
                _ => {
                    if self.get_jcondition_value(*condition) {
                        6
                    } else {
                        3
                    }
                }
            },
            Instruction::RST(_) => 4,
            Instruction::CCF() => 1,
            Instruction::CP(target) => match target {
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 2,
                Target::Const8() => 2,
                _ => 1,
            },
            Instruction::CPL() => 1,
            Instruction::DEC(target) => match target {
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 3,
                Target::Register16(_) => 2,
                _ => 1,
            },
            Instruction::DI() => 1,
            Instruction::EI() => 1,
            Instruction::INC(target) => match target {
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 3,
                Target::Register16(_) => 2,
                _ => 1,
            },
            Instruction::JP(condition, _) => match condition {
                JumpCondition::Always => 4,
                _ => {
                    if self.get_jcondition_value(*condition) {
                        4
                    } else {
                        3
                    }
                }
            },
            Instruction::JPHL(_) => 1,
            Instruction::JR(condition) => match condition {
                JumpCondition::Always => 3,
                _ => {
                    if self.get_jcondition_value(*condition) {
                        3
                    } else {
                        2
                    }
                }
            },
            Instruction::LD(target, source) => match (target, source) {
                (Target::Register(_), Target::Register(_)) => 1,
                (Target::Register(_), Target::Const8()) => 2,
                (Target::Register16(_), Target::Const16()) => 3,
                (Target::MemoryR16(_), Target::Register(_)) => 2,
                (Target::MemoryR16(_), Target::Const8()) => 3,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                (Target::Register16(_), Target::Register(_)) => 2,
                (Target::MemoryConst16(), Target::Register(_)) => 4,
                (Target::MemoryConst16(), Target::Register16(_)) => 5,
                (Target::Register16(_), Target::Register16(_)) => 2,
                (Target::Register(_), Target::MemoryConst16()) => 4,
                _ => panic!(
                    "Invalid LD instruction cycle count target: {:?}, source: {:?}",
                    target, source
                ),
            },
            Instruction::LDHLSP() => 3,
            Instruction::LDH(target, source) => match (target, source) {
                (LDHRegister::ArithmeticTarget, LDHRegister::C) => 2,
                (LDHRegister::C, LDHRegister::ArithmeticTarget) => 2,
                (LDHRegister::MemA8, LDHRegister::ArithmeticTarget) => 3,
                (LDHRegister::ArithmeticTarget, LDHRegister::MemA8) => 3,
                _ => panic!(
                    "Invalid LDH instruction cycle count target: {:?}, source: {:?}",
                    target, source
                ),
            },
            Instruction::LDI(target, source) => match (target, source) {
                (Target::MemoryR16(_), Target::Register(_)) => 2,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                (Target::Register(_), Target::Register16(_)) => 2,

                _ => panic!(
                    "Invalid LDI instruction cycle count target: {:?}, source: {:?}",
                    target, source
                ),
            },
            Instruction::LDD(target, source) => match (target, source) {
                (Target::MemoryR16(_), Target::Register(_)) => 2,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                _ => panic!(
                    "Invalid LDD instruction cycle count target: {:?}, source: {:?}",
                    target, source
                ),
            },
            Instruction::NOP() => 1,
            Instruction::OR(target, source) => match (target, source) {
                (Target::Register(_), Target::Register(_)) => 1,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                (Target::Register(_), Target::Const8()) => 2,
                _ => 1,
            },
            Instruction::POPAF() => 3,
            Instruction::POP(target) => match target {
                Target::Register16(_) => 3,
                _ => panic!("Invalid POP instruction cycle count target: {:?}", target),
            },
            Instruction::PUSHAF() => 4,
            Instruction::PUSH(target) => match target {
                Target::Register16(_) => 4,
                _ => panic!("Invalid PUSH instruction cycle count target: {:?}", target),
            },
            Instruction::RET(condition) => match condition {
                JumpCondition::Always => 4,
                _ => {
                    if self.get_jcondition_value(*condition) {
                        5
                    } else {
                        2
                    }
                }
            },
            Instruction::RETI(_) => 4,
            Instruction::RL(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid RL instruction cycle count target: {:?}", target),
            },
            Instruction::RLA() => 1,
            Instruction::RLC(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid RLC instruction cycle count target: {:?}", target),
            },
            Instruction::RLCA() => 1,
            Instruction::RR(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid RR instruction cycle count target: {:?}", target),
            },
            Instruction::RRA() => 1,
            Instruction::RRC(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid RRC instruction cycle count target: {:?}", target),
            },
            Instruction::RRCA() => 1,
            Instruction::SBC(target) => match target {
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 2,
                Target::Const8() => 2,
                _ => panic!(
                    "Invalid SBC instruction cycle count target: {:?}",
                    target
                ),
            },
            Instruction::SCF() => 1,
            Instruction::SET(_, target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid SET instruction cycle count target: {:?}", target),
            },
            Instruction::RES(_, target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid RES instruction cycle count target: {:?}", target),
            },
            Instruction::SLA(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid SLA instruction cycle count target: {:?}", target),
            },
            Instruction::SRA(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid SRA instruction cycle count target: {:?}", target),
            },
            Instruction::SRL(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid SRL instruction cycle count target: {:?}", target),
            },
            Instruction::SUB(target) => match target {
                Target::Register(_) => 1,
                Target::MemoryR16(_) => 2,
                Target::Const8() => 2,
                _ => panic!("Invalid SUB instruction cycle count target: {:?}", target),
            },
            Instruction::SWAP(target) => match target {
                Target::Register(_) => 2,
                Target::MemoryR16(_) => 4,
                _ => panic!("Invalid SWAP instruction cycle count target: {:?}", target),
            },
            Instruction::XOR(target, source) => match (target, source) {
                (Target::Register(_), Target::Register(_)) => 1,
                (Target::Register(_), Target::MemoryR16(_)) => 2,
                (Target::Register(_), Target::Const8()) => 2,
                _ => 1,
            },
            Instruction::DAA() => 1,
            Instruction::HALT() => 1,
            Instruction::STOP() => 1,
        }
    }

    #[inline(always)]
    fn set_register_value(&mut self, value: u16, target: Target) {
        match target {
            Target::Register(arithmetic_target) => match arithmetic_target {
                ArithmeticTarget::A => self.registers.a = value as u8,
                ArithmeticTarget::B => self.registers.b = value as u8,
                ArithmeticTarget::C => self.registers.c = value as u8,
                ArithmeticTarget::D => self.registers.d = value as u8,
                ArithmeticTarget::E => self.registers.e = value as u8,
                ArithmeticTarget::H => self.registers.h = value as u8,
                ArithmeticTarget::L => self.registers.l = value as u8,
            },
            Target::Register16(double_target) => match double_target {
                DoubleTarget::BC => self.registers.set_bc(value),
                DoubleTarget::DE => self.registers.set_de(value),
                DoubleTarget::HL => self.registers.set_hl(value),
                DoubleTarget::SP => self.sp = value,
            },
            Target::MemoryR16(double_target) => {
                let address = match double_target {
                    DoubleTarget::BC => self.registers.get_bc(),
                    DoubleTarget::DE => self.registers.get_de(),
                    DoubleTarget::HL => self.registers.get_hl(),
                    DoubleTarget::SP => self.sp,
                };
                self.bus.write_byte(address, value as u8);
            }
            Target::MemoryConst16() => {
                let address_low = self.bus.read_byte(self.pc.wrapping_add(1)) as u16;
                let address_high = self.bus.read_byte(self.pc.wrapping_add(2)) as u16;
                let final_address = (address_high << 8) | address_low;
                self.bus.write_byte(final_address, value as u8);
            }
            _ => {
                panic!("Invalid target for set_register_value: {:?}", target)
            }
        }
    }

    #[inline(always)]
    fn get_register_value(&mut self, source: Target) -> u16 {
        let value: u16 = match source {
            Target::Register(arithmetic_target) => match arithmetic_target {
                ArithmeticTarget::A => self.registers.a as u16,
                ArithmeticTarget::B => self.registers.b as u16,
                ArithmeticTarget::C => self.registers.c as u16,
                ArithmeticTarget::D => self.registers.d as u16,
                ArithmeticTarget::E => self.registers.e as u16,
                ArithmeticTarget::H => self.registers.h as u16,
                ArithmeticTarget::L => self.registers.l as u16,
            },
            Target::Register16(double_target) => match double_target {
                DoubleTarget::BC => self.registers.get_bc(),
                DoubleTarget::DE => self.registers.get_de(),
                DoubleTarget::HL => self.registers.get_hl(),
                DoubleTarget::SP => self.sp,
            },
            Target::MemoryR16(double_target) => {
                let address = match double_target {
                    DoubleTarget::BC => self.registers.get_bc(),
                    DoubleTarget::DE => self.registers.get_de(),
                    DoubleTarget::HL => self.registers.get_hl(),
                    DoubleTarget::SP => self.sp,
                };
                self.bus.read_byte(address) as u16
            }
            Target::Const8() => self.bus.read_byte(self.pc.wrapping_add(1)) as u16,
            Target::Const16() => {
                let low_byte = self.bus.read_byte(self.pc.wrapping_add(1)) as u16;
                let high_byte = self.bus.read_byte(self.pc.wrapping_add(2)) as u16;
                (high_byte << 8) | low_byte
            }
            Target::MemoryConst16() => {
                let address_low = self.bus.read_byte(self.pc.wrapping_add(1)) as u16;
                let address_high = self.bus.read_byte(self.pc.wrapping_add(2)) as u16;
                let final_address = (address_high << 8) | address_low;
                self.bus.read_byte(final_address) as u16
            }
        };
        value
    }

    fn get_jcondition_value(&self, flag: JumpCondition) -> bool {
        match flag {
            JumpCondition::Always => true,
            JumpCondition::Zero => self.registers.f.zero,
            JumpCondition::NotZero => !self.registers.f.zero,
            JumpCondition::Carry => self.registers.f.carry,
            JumpCondition::NotCarry => !self.registers.f.carry,
        }
    }

    pub fn push(&mut self, value: u16) {
        // Stack overflow check removed to allow wrapping

        self.sp = self.sp.wrapping_sub(2);
        self.bus.write_byte(self.sp, value as u8);
        self.bus.write_byte(self.sp.wrapping_add(1), (value >> 8) as u8);
    }

    pub fn pop(&mut self) -> u16 {
        // Stack underflow check removed to allow wrapping


        let ret = self.bus.read_byte(self.sp) as u16
            | (self.bus.read_byte(self.sp.wrapping_add(1)) as u16) << 8;
        self.sp = self.sp.wrapping_add(2);
        ret
    }

    /// Executes one instruction (or services an interrupt / idles while halted)
    /// and advances the rest of the system. Returns elapsed system T-cycles.
    pub fn step(&mut self) -> u32 {
        if self.ime_enable_delay > 0 {
            self.ime_enable_delay -= 1;
            if self.ime_enable_delay == 0 {
                self.registers.ime = true;
            }
        }

        let cycles: u32 = if self.handle_interrupts() {
            20
        } else if self.is_halted || self.locked {
            4
        } else {
            let mut instruction_byte = self.bus.read_byte(self.pc);
            let prefixed = instruction_byte == 0xCB;
            if prefixed {
                instruction_byte = self.bus.read_byte(self.pc.wrapping_add(1));
            }
            match Instruction::from_byte(instruction_byte, prefixed) {
                Some(instruction) => {
                    // Conditional timings depend on flags *before* execution
                    let cycles = self.get_instruction_cycles(&instruction) as u32 * 4;
                    self.pc = self.execute(instruction);
                    cycles
                }
                None => {
                    log::error!(
                        "Illegal opcode {:#04X} at {:#06X}, CPU locked",
                        instruction_byte,
                        self.pc
                    );
                    self.locked = true;
                    4
                }
            }
        };

        let cycles = cycles + std::mem::take(&mut self.bus.stall_cycles);
        let system_cycles = self.tick(cycles);
        self.cycle_count = system_cycles as u16;
        self.total_cycles += system_cycles as u64;
        system_cycles
    }

    /// Advances timers (CPU clock) and APU/PPU/cartridge (system clock).
    /// Returns elapsed system cycles, which are half the CPU cycles in double speed.
    fn tick(&mut self, cpu_cycles: u32) -> u32 {
        self.update_timers(cpu_cycles);
        let cycles = if self.bus.double_speed { cpu_cycles / 2 } else { cpu_cycles };
        self.bus.apu.step(cycles);
        self.bus.cart.tick(cycles);
        let events = self.bus.gpu.step(cycles);
        if events.vblank {
            self.bus.request_interrupt(0);
        }
        if events.stat {
            self.bus.request_interrupt(1);
        }
        if events.hblank {
            self.bus.on_hblank();
        }
        cycles
    }

    fn handle_interrupts(&mut self) -> bool {
        let pending = self.bus.memory[0xFFFF] & self.bus.memory[0xFF0F] & 0x1F;
        if pending == 0 {
            return false;
        }
        // Any pending interrupt wakes the CPU, even with IME off
        self.is_halted = false;
        if !self.registers.ime {
            return false;
        }
        let bit = pending.trailing_zeros() as u8; // lowest bit = highest priority
        self.registers.ime = false;
        self.ime_enable_delay = 0;
        self.bus.memory[0xFF0F] &= !(1 << bit);
        self.push(self.pc);
        self.pc = 0x0040 + bit as u16 * 8;
        true
    }

    fn update_timers(&mut self, cycles: u32) {
        let tac = self.bus.memory[0xFF07];
        // TIMA increments on the falling edge of one bit of the system counter
        let bit = match tac & 0x03 {
            0 => 9,
            1 => 3,
            2 => 5,
            _ => 7,
        };
        for _ in 0..cycles / 4 {
            let old = self.bus.div_counter;
            let new = old.wrapping_add(4);
            self.bus.div_counter = new;
            if tac & 0x04 != 0 && (old >> bit) & 1 == 1 && (new >> bit) & 1 == 0 {
                let tima = self.bus.memory[0xFF05];
                if tima == 0xFF {
                    self.bus.memory[0xFF05] = self.bus.memory[0xFF06];
                    self.bus.request_interrupt(2);
                } else {
                    self.bus.memory[0xFF05] = tima + 1;
                }
            }
        }
    }

    pub fn execute(&mut self, instruction: Instruction) -> u16 {
        let pc = self.pc;
        match instruction {
            Instruction::ADD(target, source) => {
                let value: u16 = self.get_register_value(source);
                let instr_len = match source {
                    Target::Const8() => 2,
                    Target::Register16(_) => 1,
                    Target::Register(_) => 1,
                    Target::MemoryR16(_) => 1,
                    _ => panic!("Unsupported ADD source for length: {:?}", source),
                };
                match target {
                    Target::Register(_) => {
                        let value = value as u8;
                        let temp = self.get_register_value(target) as u8;
                        let (new_value, did_overflow) = temp.overflowing_add(value);
                        self.registers.f.zero = new_value == 0;
                        self.registers.f.subtract = false;
                        self.registers.f.carry = did_overflow;
                        self.registers.f.half_carry =
                            ((self.registers.a & 0xF) + (value & 0xF)) & 0x10 == 0x10;
                        self.set_register_value(new_value as u16, target);
                    }                    
                    Target::Register16(DoubleTarget::SP) => {
                        let val = self.get_register_value(target);
                        match source {
                            Target::Const8() => {
                                // For ADD SP,r8, the 8-bit value is treated as signed
                                let offset_byte = value as u8;
                                let signed_offset = offset_byte as i8;
                                let result = val.wrapping_add(signed_offset as u16);
                                
                                // Flag calculations for ADD SP,r8
                                self.registers.f.zero = false;
                                self.registers.f.subtract = false;
                                
                                let sp_low = (val & 0xFF) as u8;
                                self.registers.f.carry = (sp_low as u32) + (offset_byte as u32) > 0xFF;
                                self.registers.f.half_carry = (sp_low & 0xF) + (offset_byte & 0xF) > 0xF;
                                
                                self.set_register_value(result, target);
                            }
                            _ => {
                                // For other ADD operations with SP (like ADD HL,SP)
                                let (new_value, did_overflow) = val.overflowing_add(value);
                                self.registers.f.subtract = false;
                                self.registers.f.carry = did_overflow;
                                self.registers.f.half_carry =
                                    ((val & 0xFFF) + (value & 0xFFF)) & 0x1000 == 0x1000;
                                self.set_register_value(new_value, target);
                            }
                        }
                    }
                    Target::Register16(_) => {
                        let val = self.get_register_value(target);
                        let (new_value, did_overflow) = val.overflowing_add(value);
                        self.registers.f.subtract = false;
                        self.registers.f.carry = did_overflow;
                        self.registers.f.half_carry =
                            ((val & 0xFFF) + (value & 0xFFF)) & 0x1000 == 0x1000;
                        self.set_register_value(new_value, target);
                    }
                    _ => {
                        panic!("Invalid source for ADD instruction: {:?}", source);
                    }
                }
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::ADC(target) => {
                let value = self.get_register_value(target) as u8;
                let instr_len = match target {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported ADC source for length: {:?}", target),
                };
                
                let carry = if self.registers.f.carry { 1 } else { 0 };
                
                let (temp_result, carry1) = self.registers.a.overflowing_add(value);
                let (final_result, carry2) = temp_result.overflowing_add(carry);
                
                self.registers.f.zero = final_result == 0;
                self.registers.f.subtract = false;
                self.registers.f.carry = carry1 || carry2;
                self.registers.f.half_carry = (self.registers.a & 0xF) + (value & 0xF) + carry > 0xF;
                self.registers.a = final_result;
                
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::SUB(target) => {
                let value = self.get_register_value(target);
                let instr_len = match target {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported SUB source for length: {:?}", target),
                };
                let (new_value, did_overflow) = self.registers.a.overflowing_sub(value as u8);
                self.registers.f.zero = new_value == 0;
                self.registers.f.carry = did_overflow;
                self.registers.f.subtract = true;
                self.registers.f.half_carry = (self.registers.a & 0xF) < (value as u8 & 0xF);
                self.registers.a = new_value;
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::SBC(target) => {
                let value = self.get_register_value(target) as u8;
                let instr_len = match target {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported SBC source for length: {:?}", target),
                };
                
                let carry = if self.registers.f.carry { 1 } else { 0 };
                
                let (temp_result, borrow1) = self.registers.a.overflowing_sub(value);
                let (final_result, borrow2) = temp_result.overflowing_sub(carry);
                
                self.registers.f.zero = final_result == 0;
                self.registers.f.subtract = true;
                self.registers.f.carry = borrow1 || borrow2;
                self.registers.f.half_carry = (self.registers.a & 0xF) < (value & 0xF) + carry;
                self.registers.a = final_result;
                
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::AND(target, source) => {
                let value = self.get_register_value(source) as u8;
                let val = self.get_register_value(target) as u8;
                let new_value = val & value;
                let instr_len = match source {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported AND source for length: {:?}", source),
                };
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = true;
                self.registers.f.carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::OR(target, source) => {
                let value = self.get_register_value(source) as u8;
                let val = self.get_register_value(target) as u8;
                let new_value = val | value;
                let instr_len = match source {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported OR source for length: {:?}", source),
                };
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.registers.f.carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::XOR(target, source) => {
                let value = self.get_register_value(source) as u8;
                let val = self.get_register_value(target) as u8;
                let new_value = val ^ value;
                let instr_len = match source {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported XOR source for length: {:?}", source),
                };
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.registers.f.carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::CP(target) => {
                let value = self.get_register_value(target) as u8;
                let (new_value, did_overflow) = self.registers.a.overflowing_sub(value);
                let instr_len = match target {
                    Target::MemoryR16(_) => 1,
                    Target::Register(_) => 1,
                    Target::Const8() => 2,
                    _ => panic!("Unsupported CP source for length: {:?}", target),
                };
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = true;
                self.registers.f.half_carry = (self.registers.a & 0xF) < (value & 0xF);
                self.registers.f.carry = did_overflow;
                self.pc = self.pc.wrapping_add(instr_len);
            }
            Instruction::INC(target) => {
                match target {
                    Target::Register16(_) => {
                        let value = self.get_register_value(target);
                        let new_value = value.wrapping_add(1);
                        self.set_register_value(new_value, target);
                    }
                    Target::Register(_) | Target::MemoryR16(_) => {
                        let value = self.get_register_value(target) as u8;
                        let new_value = value.wrapping_add(1);
                        self.registers.f.zero = new_value == 0;
                        self.registers.f.subtract = false;
                        self.registers.f.half_carry = (value & 0x0F) == 0x0F;
                        self.set_register_value(new_value as u16, target);
                    }
                    _ => {
                        panic!("Invalid target for INC instruction: {:?}", target);
                    }
                }
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::DEC(target) => {
                match target {
                    Target::Register16(_) => {
                        let value = self.get_register_value(target);
                        let new_value = value.wrapping_sub(1);
                        self.set_register_value(new_value, target);
                    }
                    Target::Register(_) | Target::MemoryR16(_) => {
                        let value = self.get_register_value(target) as u8;
                        let new_value = value.wrapping_sub(1);
                        self.registers.f.zero = new_value == 0;
                        self.registers.f.subtract = true;
                        self.registers.f.half_carry = (value & 0xF) == 0x0;
                        self.set_register_value(new_value as u16, target);
                    }
                    _ => {
                        panic!("Invalid target for DEC instruction: {:?}", target);
                    }
                }
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::CCF() => {
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.registers.f.carry = !self.registers.f.carry;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::SCF() => {
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.registers.f.carry = true;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::RRA() => {
                let carry_in = if self.registers.f.carry { 0x80 } else { 0x00 };
                let carry_out = self.registers.a & 0x01 == 0x01;
                self.registers.a = (self.registers.a >> 1) | carry_in;
                self.registers.f.carry = carry_out;
                self.registers.f.zero = false;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::RLA() => {
                let carry_in = if self.registers.f.carry { 1 } else { 0 };
                let carry_out = self.registers.a & 0x80 == 0x80;
                self.registers.a = (self.registers.a << 1) | carry_in;
                self.registers.f.carry = carry_out;
                self.registers.f.zero = false;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::RLCA() => {
                let carry_out = self.registers.a & 0x80 == 0x80;
                self.registers.a = self.registers.a.rotate_left(1);
                self.registers.f.carry = carry_out;
                self.registers.f.zero = false;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::RRCA() => {
                self.registers.f.carry = self.registers.a & 0x1 == 0x1;
                self.registers.a = self.registers.a.rotate_right(1);
                self.registers.f.zero = false;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::CPL() => {
                self.registers.a = !self.registers.a;
                self.registers.f.subtract = true;
                self.registers.f.half_carry = true;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::BIT(bit, target) => {
                let value = self.get_register_value(target) as u8;
                self.registers.f.zero = (value & (1 << bit)) == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = true;
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::SET(offset, target) => {
                let value: u16 = self.get_register_value(target) | (1 << offset);
                self.set_register_value(value, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::RES(offset, target) => {
                let value: u16 = self.get_register_value(target) & !(1 << offset);
                self.set_register_value(value, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::SRL(target) => {
                let value = self.get_register_value(target);
                self.registers.f.carry = value & 0x1 == 0x1;
                let new_value = value >> 1;
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::RR(target) => {
                let value = self.get_register_value(target);
                let carry = self.registers.f.carry;
                self.registers.f.carry = value & 0x1 == 0x1;
                let new_value = (value >> 1) | (if carry { 0x80 } else { 0x00 });
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::RL(target) => {
                let value = self.get_register_value(target) as u8;
                let carry = self.registers.f.carry;
                self.registers.f.carry = value & 0x80 == 0x80;
                let new_value = (value << 1) | (if carry { 0x1 } else { 0x0 });
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::RRC(target) => {
                let value = self.get_register_value(target) as u8;
                self.registers.f.carry = value & 0x1 == 0x1;
                let new_value = value.rotate_right(1);
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::RLC(target) => {
                let value = self.get_register_value(target) as u8;
                self.registers.f.carry = value & 0x80 == 0x80;
                let new_value = value.rotate_left(1);
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::SRA(target) => {
                let value = self.get_register_value(target) as u8;
                self.registers.f.carry = value & 0x1 == 0x1;
                let new_value = (value >> 1) | (value & 0x80);
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::SLA(target) => {
                let value = self.get_register_value(target) as u8;
                self.registers.f.carry = value & 0x80 == 0x80;
                let new_value = value << 1;
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::SWAP(target) => {
                let value = self.get_register_value(target) as u8;
                let new_value = ((value & 0x0F) << 4) | ((value & 0xF0) >> 4);
                self.registers.f.zero = new_value == 0;
                self.registers.f.subtract = false;
                self.registers.f.half_carry = false;
                self.registers.f.carry = false;
                self.set_register_value(new_value as u16, target);
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::LD(target, source) => {
                // Special case: LD (nn),SP stores 16-bit SP to memory
                if let (Target::MemoryConst16(), Target::Register16(DoubleTarget::SP)) = (target, source) {
                    let address_low = self.bus.read_byte(self.pc.wrapping_add(1)) as u16;
                    let address_high = self.bus.read_byte(self.pc.wrapping_add(2)) as u16;
                    let final_address = (address_high << 8) | address_low;
                    let sp_value = self.sp;
                    self.bus.write_byte(final_address, sp_value as u8);  // Low byte
                    self.bus.write_byte(final_address.wrapping_add(1), (sp_value >> 8) as u8);  // High byte
                    self.pc = self.pc.wrapping_add(3);
                } else {
                    let value: u16 = self.get_register_value(source);
                    self.set_register_value(value, target);
                    match (target, source) {
                        // 3-byte instructions:
                        (Target::Register16(_), Target::Const16())
                        | (Target::MemoryConst16(), Target::Register(_))
                        | (_, Target::MemoryConst16()) => {
                            self.pc = self.pc.wrapping_add(3);
                        }
                        // 2-byte instructions:
                        (Target::Register(_), Target::Const8())
                        | (Target::MemoryR16(_), Target::Const8()) => {
                            self.pc = self.pc.wrapping_add(2);
                        }
                        // 1-byte default:
                        _ => {
                            self.pc = self.pc.wrapping_add(1);
                        }
                    }
                }
            }
            Instruction::NOP() => {
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::STOP() => {
                self.pc = self.pc.wrapping_add(2);
                self.bus.div_counter = 0;
                if self.bus.cgb && self.bus.speed_switch_armed {
                    // CGB speed switch
                    self.bus.double_speed = !self.bus.double_speed;
                    self.bus.speed_switch_armed = false;
                } else {
                    // Low-power mode until a button press; approximated as HALT
                    self.is_halted = true;
                }
            }
            Instruction::DAA() => {
                let mut adjust = 0;
                let mut carry = self.registers.f.carry;

                if !self.registers.f.subtract {
                    if self.registers.f.half_carry || (self.registers.a & 0x0F) > 9 {
                        adjust |= 0x06;
                    }
                    if self.registers.f.carry || self.registers.a > 0x99 {
                        adjust |= 0x60;
                        carry = true;
                    }
                    self.registers.a = self.registers.a.wrapping_add(adjust);
                } else {
                    if self.registers.f.half_carry {
                        adjust |= 0x06;
                    }
                    if self.registers.f.carry {
                        adjust |= 0x60;
                    }
                    self.registers.a = self.registers.a.wrapping_sub(adjust);
                }
                self.registers.f.half_carry = false;
                self.registers.f.zero = self.registers.a == 0;
                self.registers.f.carry = carry;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::DI() => {
                self.registers.ime = false;
                self.ime_enable_delay = 0;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::EI() => {

                self.ime_enable_delay = 2;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::JP(condition, address) => {
                //address = 0 outside tests
                let target_address = self.bus.read_byte(self.pc.wrapping_add(1)) as u16
                    | ((self.bus.read_byte(self.pc.wrapping_add(2)) as u16) << 8);

                let jump = self.get_jcondition_value(condition);

                if jump {
                    if address != 0 {
                        self.pc = address;
                    } else {
                        self.pc = target_address;
                    }
                } else {
                    return self.pc.wrapping_add(3); // Skip over the instruction (1 byte) and operand (2 bytes)
                }
            }
            Instruction::JPHL(target) => {
                let target_address = self.get_register_value(target);
                self.pc = target_address;
            }
            Instruction::JR(condition) => {
                let jump = self.get_jcondition_value(condition);
                if jump {
                    let offset = self.bus.read_byte(self.pc.wrapping_add(1)) as i8;
                    self.pc = self.pc.wrapping_add(2).wrapping_add(offset as u16);
                } else {
                    self.pc = self.pc.wrapping_add(2);
                }
            }            Instruction::PUSH(target) => {
                let value = self.get_register_value(target);
                self.push(value);
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::POP(target) => {
                let value = self.pop();
                self.set_register_value(value, target);
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::CALL(condition, address) => {
                let jump = self.get_jcondition_value(condition);
                let target_address = self.bus.read_byte(self.pc.wrapping_add(1)) as u16
                    | ((self.bus.read_byte(self.pc.wrapping_add(2)) as u16) << 8);
                if jump {
                    self.push(self.pc.wrapping_add(3));
                    self.pc = if address != 0 {
                        address
                    } else {
                        target_address
                    };
                } else {
                    return self.pc.wrapping_add(3);
                }
            }
            Instruction::RST(target) => {
                self.push(self.pc.wrapping_add(1));
                self.pc = target;
            }
            Instruction::RET(condition) => {
                let jump = self.get_jcondition_value(condition);
                if jump {
                    self.pc = self.pop();
                } else {
                    return self.pc.wrapping_add(1);
                }
            }
            Instruction::RETI(condition) => {
                let jump = self.get_jcondition_value(condition);
                if jump {
                    self.pc = self.pop();
                } else {
                    return self.pc.wrapping_add(1);
                }
                self.registers.ime = true;
            }
            Instruction::HALT() => {
                self.is_halted = true;
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::LDI(target, source) => {
                let value = self.get_register_value(source);
                self.set_register_value(value, target);
                self.registers
                    .set_hl(self.registers.get_hl().wrapping_add(1));
                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::LDD(target, source) => {
                let value = self.get_register_value(source);
                self.set_register_value(value, target);
                self.registers
                    .set_hl(self.registers.get_hl().wrapping_sub(1));
                self.pc = self.pc.wrapping_add(1);
            }            
            Instruction::LDH(target, source) => {
                // Read operand once if this is a MemA8 instruction 
                let operand_address = match (target, source) {
                    (LDHRegister::MemA8, _) | (_, LDHRegister::MemA8) => {
                        Some(self.bus.read_byte(self.pc.wrapping_add(1)) as u16)
                    }
                    _ => None,
                };
                
                let value: u8 = match source {
                    LDHRegister::C => self.bus.read_byte(0xFF00 + self.registers.c as u16),
                    LDHRegister::ArithmeticTarget => {
                        self.get_register_value(Target::Register(ArithmeticTarget::A)) as u8
                    }
                    LDHRegister::MemA8 => {
                        let address = operand_address.unwrap();
                        self.bus.read_byte(0xFF00 + address)
                    }
                };
                match target {
                    LDHRegister::ArithmeticTarget => {
                        self.registers.a = value;
                    }
                    LDHRegister::C => {
                        self.bus.write_byte(0xFF00 + self.registers.c as u16, value);
                    }
                    LDHRegister::MemA8 => {
                        let address = operand_address.unwrap();
                        self.bus.write_byte(0xFF00 + address, value);
                    }
                }
                let instr_len = match (target, source) {
                    (LDHRegister::C, LDHRegister::ArithmeticTarget) => 1,
                    (LDHRegister::ArithmeticTarget, LDHRegister::C) => 1,
                    (LDHRegister::ArithmeticTarget, LDHRegister::MemA8) => 2,
                    (LDHRegister::MemA8, LDHRegister::ArithmeticTarget) => 2,
                    _ => panic!(
                        "Unsupported LDH len calc for target: {:?}, source: {:?}",
                        target, source
                    ),
                };
                self.pc = self.pc.wrapping_add(instr_len);
            }            
            Instruction::LDHLSP() => {
                // LD HL,SP+e8
                let sp = self.sp;
                let offset_byte = self.bus.read_byte(self.pc.wrapping_add(1));
                let offset = offset_byte as i8;
                let result = sp.wrapping_add(offset as u16);
                self.registers.set_hl(result);
                self.registers.f.zero = false;
                self.registers.f.subtract = false;
                
                // Flag calculations for LDHLSP - special behavior from Game Boy hardware
                let sp_low = (sp & 0xFF) as u8;
                let carry = (sp_low as u32) + (offset_byte as u32) > 0xFF;
                self.registers.f.carry = carry;
                
                // Half-carry calculation
                self.registers.f.half_carry = (sp_low & 0xF) + (offset_byte & 0xF) > 0xF;
                
                self.pc = self.pc.wrapping_add(2);
            }
            Instruction::PUSHAF() => {
                self.sp = self.sp.wrapping_sub(1);
                self.bus.write_byte(self.sp, self.registers.a);

                self.sp = self.sp.wrapping_sub(1);
                let f_value: u8 = self.registers.f.into();
                self.bus.write_byte(self.sp, f_value);

                self.pc = self.pc.wrapping_add(1);
            }
            Instruction::POPAF() => {
                let f_value = self.bus.read_byte(self.sp);
                self.registers.f = f_value.into();
                self.sp = self.sp.wrapping_add(1);

                self.registers.a = self.bus.read_byte(self.sp);
                self.sp = self.sp.wrapping_add(1);

                self.pc = self.pc.wrapping_add(1);
            }
        }

        if self.debug_mode {
            log::debug!(
                "Registers A: {:02x} | B: {:#02x} | C: {:02x} | D: {:02x} | E: {:02x} | H: {:02x} | L: {:02x} | SP: {:02x} PC: {:02x}\n\
                FlagsZero: {:?} | Subtract: {:?} | Half Carry: {:?} | Carry: {:?}\n\
                Instruction: {:?}\n
                SCX: {:?}\n",
                self.registers.a, self.registers.b, self.registers.c, self.registers.d, self.registers.e, self.registers.h, self.registers.l, self.sp, pc,
                self.registers.f.zero,
                self.registers.f.subtract,
                self.registers.f.half_carry,
                self.registers.f.carry,
                &instruction,
                self.bus.gpu.scx,
            );
        }

        self.pc
    }

}
