//! High-level emulator API: the entry point for frontends, scripts and AI agents.
//!
//! Emulation is fully deterministic: the same ROM, options, starting state and
//! button sequence always produce the same frames and memory contents. Nothing in
//! the core reads the wall clock (cartridge clocks run on emulated time).
//!
//! ```no_run
//! use ramiel::{Button, Emulator, Options};
//!
//! let mut gb = Emulator::from_file("roms/Tetris.gb", Options::default()).unwrap();
//! gb.run_frames(120);
//! let start = gb.snapshot();               // cheap in-memory save state
//! gb.set_button(Button::Start, true);
//! gb.run_frames(5);
//! let score = gb.read(0xC0A0);              // read game RAM for a fitness function
//! let pixels = gb.frame_gray();             // 160x144 luminance for a network
//! gb.restore(&start);                      // reset for the next attempt
//! # let _ = (score, pixels);
//! ```
use crate::cartridge::{CartHeader, Cartridge, MapperKind};
use crate::cpu::CPU;
use crate::gpu::{DmgPalette, SCREEN_HEIGHT, SCREEN_WIDTH};
use std::fmt;
use std::path::{Path, PathBuf};

/// System T-cycles in one frame (154 lines * 456 cycles).
pub const CYCLES_PER_FRAME: u32 = 70224;
/// Native refresh rate (~59.73 Hz).
pub const FRAMES_PER_SECOND: f64 = 4_194_304.0 / CYCLES_PER_FRAME as f64;

const STATE_MAGIC: &[u8; 8] = b"RAMIELSS";
const STATE_VERSION: u32 = 1;

/// Which hardware to emulate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    /// Game Boy Color for cartridges that support it, otherwise original Game Boy.
    Auto,
    /// Original Game Boy (DMG).
    Dmg,
    /// Game Boy Color. DMG-only cartridges still run in DMG mode (CGB
    /// compatibility colourisation is not emulated).
    Cgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Right,
    Left,
    Up,
    Down,
    A,
    B,
    Select,
    Start,
}

impl Button {
    pub const ALL: [Button; 8] = [
        Button::Right,
        Button::Left,
        Button::Up,
        Button::Down,
        Button::A,
        Button::B,
        Button::Select,
        Button::Start,
    ];

    /// Bit of this button in the mask used by [`Emulator::set_buttons`].
    pub fn mask(self) -> u8 {
        1 << self as u8
    }

    pub fn name(self) -> &'static str {
        match self {
            Button::Right => "right",
            Button::Left => "left",
            Button::Up => "up",
            Button::Down => "down",
            Button::A => "a",
            Button::B => "b",
            Button::Select => "select",
            Button::Start => "start",
        }
    }

    pub fn from_name(name: &str) -> Option<Button> {
        Button::ALL.into_iter().find(|b| b.name().eq_ignore_ascii_case(name.trim()))
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub model: Model,
    /// DMG (256 B) or CGB (2304 B) boot ROM. Without one, the post-boot state is set up directly.
    pub boot_rom: Option<Vec<u8>>,
    /// Generate audio samples (retrieve them with [`Emulator::take_audio_samples`]).
    pub audio: bool,
    pub sample_rate: u32,
    /// Draw the screen. Turning it off speeds up emulation; game logic is unaffected.
    pub render: bool,
    pub dmg_palette: DmgPalette,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            model: Model::Auto,
            boot_rom: None,
            audio: false,
            sample_rate: 44100,
            render: true,
            dmg_palette: DmgPalette::Green,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    InvalidRom(String),
    InvalidBootRom(String),
    InvalidState(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::InvalidRom(m) => write!(f, "invalid ROM: {m}"),
            Error::InvalidBootRom(m) => write!(f, "invalid boot ROM: {m}"),
            Error::InvalidState(m) => write!(f, "invalid save state: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// An in-memory copy of the complete machine state. Cloning and restoring is cheap
/// (the ROM is shared), which makes it ideal for resetting training episodes.
#[derive(Clone)]
pub struct Snapshot {
    cpu: Box<CPU>,
    frame_count: u64,
}

#[derive(Clone)]
pub struct Emulator {
    cpu: Box<CPU>,
    frame_count: u64,
    save_path: Option<PathBuf>,
}

impl Emulator {
    pub fn new(rom: Vec<u8>, options: Options) -> Result<Self, Error> {
        if rom.len() < 0x150 {
            return Err(Error::InvalidRom(format!("file is too small ({} bytes)", rom.len())));
        }
        let cart = Cartridge::from_bytes(rom);
        if let MapperKind::Unsupported(t) = cart.kind {
            log::warn!("cartridge type {t:#04X} is not supported; the game may not work");
        }
        let cgb = match options.model {
            Model::Dmg => false,
            Model::Auto | Model::Cgb => cart.header.supports_cgb(),
        };
        if options.model == Model::Cgb && !cgb {
            log::warn!("DMG-only cartridge: running in DMG mode");
        }
        if !cgb && cart.header.cgb_only() {
            log::warn!("this cartridge requires a Game Boy Color");
        }
        if let Some(boot) = &options.boot_rom {
            let expected = if cgb { 0x900 } else { 0x100 };
            if boot.len() != expected {
                return Err(Error::InvalidBootRom(format!(
                    "{} boot ROM must be {} bytes, got {}",
                    if cgb { "CGB" } else { "DMG" },
                    expected,
                    boot.len()
                )));
            }
        }

        let mut cpu = Box::new(CPU::new(cart, cgb, options.boot_rom.clone()));
        cpu.bus.apu.set_sample_rate(options.sample_rate);
        cpu.bus.apu.sample_output = options.audio;
        cpu.bus.gpu.render_enabled = options.render;
        cpu.bus.gpu.set_dmg_palette(options.dmg_palette);
        Ok(Emulator { cpu, frame_count: 0, save_path: None })
    }

    pub fn from_file(path: impl AsRef<Path>, options: Options) -> Result<Self, Error> {
        Self::new(std::fs::read(path)?, options)
    }

    // ----- running -----------------------------------------------------------

    /// Runs until the PPU finishes a frame (or one frame's worth of cycles passes,
    /// e.g. while the LCD is off).
    pub fn run_frame(&mut self) {
        let mut cycles = 0;
        self.cpu.bus.gpu.frame_ready = false;
        while !self.cpu.bus.gpu.frame_ready && cycles < CYCLES_PER_FRAME {
            cycles += self.cpu.step();
        }
        self.frame_count += 1;
    }

    pub fn run_frames(&mut self, frames: u32) {
        for _ in 0..frames {
            self.run_frame();
        }
    }

    /// Runs at least `cycles` system T-cycles.
    pub fn run_cycles(&mut self, cycles: u64) {
        let target = self.cpu.total_cycles + cycles;
        while self.cpu.total_cycles < target {
            self.cpu.step();
        }
    }

    /// Executes one CPU instruction. Returns elapsed system T-cycles.
    pub fn step_instruction(&mut self) -> u32 {
        self.cpu.step()
    }

    // ----- input -------------------------------------------------------------

    /// Sets all buttons at once; see [`Button::mask`] for the bit layout.
    pub fn set_buttons(&mut self, mask: u8) {
        self.cpu.bus.set_joypad(mask);
    }

    pub fn buttons(&self) -> u8 {
        self.cpu.bus.joypad_state
    }

    pub fn set_button(&mut self, button: Button, pressed: bool) {
        let mask = self.buttons();
        let mask = if pressed { mask | button.mask() } else { mask & !button.mask() };
        self.set_buttons(mask);
    }

    /// MBC7 accelerometer (Kirby Tilt 'n' Tumble), in g.
    pub fn set_tilt(&mut self, x: f32, y: f32) {
        self.cpu.bus.cart.set_tilt(x, y);
    }

    /// Game Boy Camera sensor image (128x112 luminance bytes).
    pub fn set_camera_image(&mut self, image: &[u8]) {
        self.cpu.bus.cart.set_camera_image(image);
    }

    /// Rumble motor state for rumble cartridges.
    pub fn rumble(&self) -> bool {
        self.cpu.bus.cart.rumble
    }

    // ----- output ------------------------------------------------------------

    /// Current frame as 0x00RRGGBB pixels, 160x144, row-major.
    pub fn frame_buffer(&self) -> &[u32] {
        self.cpu.bus.gpu.frame()
    }

    /// Current frame as packed RGB bytes (160 * 144 * 3).
    pub fn frame_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SCREEN_WIDTH * SCREEN_HEIGHT * 3);
        for &p in self.frame_buffer() {
            out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        out
    }

    /// Current frame as 8-bit luminance (160 * 144 bytes).
    pub fn frame_gray(&self) -> Vec<u8> {
        self.frame_buffer().iter().map(|&p| luminance(p)).collect()
    }

    /// Luminance frame downscaled by averaging `factor` x `factor` blocks.
    /// Returns (pixels, width, height). Useful for small network inputs.
    pub fn frame_gray_scaled(&self, factor: usize) -> (Vec<u8>, usize, usize) {
        let factor = factor.max(1);
        let (w, h) = (SCREEN_WIDTH / factor, SCREEN_HEIGHT / factor);
        let frame = self.frame_buffer();
        let mut out = Vec::with_capacity(w * h);
        for by in 0..h {
            for bx in 0..w {
                let mut sum = 0u32;
                for y in by * factor..(by + 1) * factor {
                    for x in bx * factor..(bx + 1) * factor {
                        sum += luminance(frame[y * SCREEN_WIDTH + x]) as u32;
                    }
                }
                out.push((sum / (factor * factor) as u32) as u8);
            }
        }
        (out, w, h)
    }

    /// Interleaved stereo samples generated since the last call (requires `audio`).
    pub fn take_audio_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.cpu.bus.apu.buffer)
    }

    pub fn sample_rate(&self) -> u32 {
        self.cpu.bus.apu.sample_rate()
    }

    /// Bytes sent over the serial port (test ROMs print their results here).
    pub fn serial_output(&self) -> &str {
        &self.cpu.bus.serial_out
    }

    pub fn set_serial_echo(&mut self, echo: bool) {
        self.cpu.bus.echo_serial = echo;
    }

    pub fn set_render(&mut self, render: bool) {
        self.cpu.bus.gpu.render_enabled = render;
    }

    pub fn set_audio(&mut self, audio: bool) {
        self.cpu.bus.apu.sample_output = audio;
        if !audio {
            self.cpu.bus.apu.buffer.clear();
        }
    }

    pub fn set_dmg_palette(&mut self, palette: DmgPalette) {
        self.cpu.bus.gpu.set_dmg_palette(palette);
    }

    // ----- memory ------------------------------------------------------------

    /// Reads a byte as the CPU would see it (respecting current banks).
    pub fn read(&self, address: u16) -> u8 {
        self.cpu.bus.read_byte(address)
    }

    pub fn read_u16(&self, address: u16) -> u16 {
        self.read(address) as u16 | (self.read(address.wrapping_add(1)) as u16) << 8
    }

    pub fn read_range(&self, address: u16, len: usize) -> Vec<u8> {
        (0..len).map(|i| self.read(address.wrapping_add(i as u16))).collect()
    }

    /// Writes a byte as the CPU would (writes to ROM go to the mapper).
    pub fn write(&mut self, address: u16, value: u8) {
        self.cpu.bus.write_byte(address, value);
    }

    /// All work RAM (8 KiB on DMG, 32 KiB on CGB; bank 0 first).
    pub fn wram(&self) -> &[u8] {
        let len = if self.is_cgb() { 0x8000 } else { 0x2000 };
        &self.cpu.bus.wram[..len]
    }

    /// High RAM (0xFF80-0xFFFE).
    pub fn hram(&self) -> &[u8] {
        &self.cpu.bus.memory[0xFF80..0xFFFF]
    }

    pub fn vram(&self, bank: usize) -> &[u8] {
        self.cpu.bus.gpu.vram_bank_slice(bank.min(1))
    }

    pub fn oam(&self) -> &[u8] {
        &self.cpu.bus.gpu.oam
    }

    /// Cartridge RAM (or MBC7 EEPROM).
    pub fn cart_ram(&self) -> &[u8] {
        &self.cpu.bus.cart.ram
    }

    // ----- state -------------------------------------------------------------

    pub fn snapshot(&self) -> Snapshot {
        Snapshot { cpu: self.cpu.clone(), frame_count: self.frame_count }
    }

    pub fn restore(&mut self, snapshot: &Snapshot) {
        let new = snapshot.cpu.clone();
        self.replace_cpu(new);
        self.frame_count = snapshot.frame_count;
    }

    /// Serialises the full machine state (without the ROM).
    pub fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(STATE_MAGIC);
        out.extend_from_slice(&STATE_VERSION.to_le_bytes());
        out.extend_from_slice(&self.cpu.bus.cart.header.global_checksum.to_le_bytes());
        bincode::serialize_into(&mut out, &(self.frame_count, &*self.cpu))
            .expect("serialising emulator state cannot fail");
        out
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.len() < 14 || &data[..8] != STATE_MAGIC {
            return Err(Error::InvalidState("not a Ramiel save state".into()));
        }
        let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if version != STATE_VERSION {
            return Err(Error::InvalidState(format!("unsupported version {version}")));
        }
        let checksum = u16::from_le_bytes([data[12], data[13]]);
        if checksum != self.cpu.bus.cart.header.global_checksum {
            return Err(Error::InvalidState("state belongs to a different ROM".into()));
        }
        let (frame_count, mut cpu): (u64, CPU) = bincode::deserialize(&data[14..])
            .map_err(|e| Error::InvalidState(e.to_string()))?;
        cpu.bus.cart.rom = self.cpu.bus.cart.rom.clone();
        cpu.bus.gpu.rebuild_caches();
        self.replace_cpu(Box::new(cpu));
        self.frame_count = frame_count;
        Ok(())
    }

    pub fn save_state_to_file(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        std::fs::write(path, self.save_state())?;
        Ok(())
    }

    pub fn load_state_from_file(&mut self, path: impl AsRef<Path>) -> Result<(), Error> {
        let data = std::fs::read(path)?;
        self.load_state(&data)
    }

    /// Swaps in another machine state while keeping frontend settings.
    fn replace_cpu(&mut self, mut new: Box<CPU>) {
        let old = &self.cpu;
        new.bus.gpu.render_enabled = old.bus.gpu.render_enabled;
        new.bus.gpu.set_dmg_palette(old.bus.gpu.dmg_palette);
        new.bus.apu.sample_output = old.bus.apu.sample_output;
        new.bus.apu.set_sample_rate(old.bus.apu.sample_rate());
        new.bus.apu.buffer.clear();
        new.bus.echo_serial = old.bus.echo_serial;
        new.debug_mode = old.debug_mode;
        self.cpu = new;
    }

    // ----- battery saves -----------------------------------------------------

    /// Uses `path` as the battery save file: loads it if it exists and makes
    /// [`flush_save`](Self::flush_save) write there. With `real_time_clock`,
    /// cartridge clocks catch up with the wall-clock time spent while not playing
    /// (breaks determinism, so leave it off for experiments).
    pub fn attach_save_file(&mut self, path: impl Into<PathBuf>, real_time_clock: bool) -> Result<(), Error> {
        let path = path.into();
        if !self.cpu.bus.cart.has_battery {
            return Ok(());
        }
        if let Ok(data) = std::fs::read(&path) {
            let now = real_time_clock.then(unix_time);
            self.cpu.bus.cart.load_battery_data(&data, now);
            log::info!("Loaded save file {}", path.display());
        }
        self.save_path = Some(path);
        Ok(())
    }

    /// Writes battery RAM to the attached save file if it changed.
    pub fn flush_save(&mut self) -> Result<(), Error> {
        let cart = &mut self.cpu.bus.cart;
        if !cart.ram_dirty {
            return Ok(());
        }
        if let (Some(path), Some(data)) = (&self.save_path, cart.battery_data(unix_time())) {
            std::fs::write(path, data)?;
            cart.ram_dirty = false;
        }
        Ok(())
    }

    // ----- info --------------------------------------------------------------

    pub fn title(&self) -> &str {
        self.cpu.bus.cart.title()
    }

    pub fn header(&self) -> &CartHeader {
        &self.cpu.bus.cart.header
    }

    pub fn mapper(&self) -> MapperKind {
        self.cpu.bus.cart.kind
    }

    pub fn is_cgb(&self) -> bool {
        self.cpu.bus.cgb
    }

    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    pub fn total_cycles(&self) -> u64 {
        self.cpu.total_cycles
    }

    /// Direct access to the machine for debugging tools.
    pub fn cpu(&self) -> &CPU {
        &self.cpu
    }

    pub fn cpu_mut(&mut self) -> &mut CPU {
        &mut self.cpu
    }
}

fn luminance(p: u32) -> u8 {
    let (r, g, b) = ((p >> 16) & 0xFF, (p >> 8) & 0xFF, p & 0xFF);
    ((r * 299 + g * 587 + b * 114) / 1000) as u8
}

fn unix_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
