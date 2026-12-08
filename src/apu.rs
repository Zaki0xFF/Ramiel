use serde::{Deserialize, Serialize};

const CPU_CLOCK: f64 = 4_194_304.0;
const FRAME_SEQUENCER_PERIOD: u32 = 8192; // 512 Hz

const DUTY_PATTERNS: [u8; 4] = [
    0b0000_0001, // 12.5%
    0b1000_0001, // 25%
    0b1000_0111, // 50%
    0b0111_1110, // 75%
];

/// Bits that always read back as 1 for each register in 0xFF10..=0xFF2F.
const READ_MASKS: [u8; 0x20] = [
    0x80, 0x3F, 0x00, 0xFF, 0xBF, // NR10-NR14
    0xFF, 0x3F, 0x00, 0xFF, 0xBF, // NR20-NR24
    0x7F, 0xFF, 0x9F, 0xFF, 0xBF, // NR30-NR34
    0xFF, 0xFF, 0x00, 0x00, 0xBF, // NR40-NR44
    0x00, 0x00, 0x70, // NR50-NR52
    0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
];

#[derive(Default, Clone, Serialize, Deserialize)]
struct Envelope {
    initial: u8,
    increase: bool,
    period: u8,
    volume: u8,
    timer: u8,
}

impl Envelope {
    fn write(&mut self, value: u8) {
        self.initial = value >> 4;
        self.increase = value & 0x08 != 0;
        self.period = value & 0x07;
    }

    fn trigger(&mut self) {
        self.volume = self.initial;
        self.timer = self.period;
    }

    fn tick(&mut self) {
        if self.period == 0 {
            return;
        }
        if self.timer > 0 {
            self.timer -= 1;
        }
        if self.timer == 0 {
            self.timer = self.period;
            if self.increase && self.volume < 15 {
                self.volume += 1;
            } else if !self.increase && self.volume > 0 {
                self.volume -= 1;
            }
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
struct Length {
    counter: u16,
    enabled: bool,
}

impl Length {
    /// Returns true when the counter expires and the channel must be disabled.
    fn tick(&mut self) -> bool {
        if self.enabled && self.counter > 0 {
            self.counter -= 1;
            return self.counter == 0;
        }
        false
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct SquareChannel {
    pub enabled: bool,
    dac: bool,
    duty: u8,
    duty_step: u8,
    freq: u16,
    timer: i32,
    length: Length,
    envelope: Envelope,
    // Sweep (channel 1 only)
    sweep_period: u8,
    sweep_negate: bool,
    sweep_shift: u8,
    sweep_timer: u8,
    sweep_enabled: bool,
    shadow_freq: u16,
}

impl SquareChannel {
    fn advance(&mut self, cycles: u32) {
        self.timer -= cycles as i32;
        while self.timer <= 0 {
            self.timer += (2048 - self.freq as i32) * 4;
            self.duty_step = (self.duty_step + 1) & 7;
        }
    }

    fn output(&self) -> Option<u8> {
        if !self.dac {
            return None;
        }
        if !self.enabled {
            return Some(0);
        }
        let high = (DUTY_PATTERNS[self.duty as usize] >> self.duty_step) & 1 == 1;
        Some(if high { self.envelope.volume } else { 0 })
    }

    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length.counter == 0 {
            self.length.counter = 64;
        }
        self.timer = (2048 - self.freq as i32) * 4;
        self.envelope.trigger();

        self.shadow_freq = self.freq;
        self.sweep_timer = if self.sweep_period == 0 { 8 } else { self.sweep_period };
        self.sweep_enabled = self.sweep_period != 0 || self.sweep_shift != 0;
        if self.sweep_shift != 0 {
            self.sweep_calculate();
        }
    }

    fn sweep_calculate(&mut self) -> u16 {
        let delta = self.shadow_freq >> self.sweep_shift;
        let new = if self.sweep_negate {
            self.shadow_freq.wrapping_sub(delta)
        } else {
            self.shadow_freq + delta
        };
        if new > 2047 {
            self.enabled = false;
        }
        new
    }

    fn tick_sweep(&mut self) {
        if self.sweep_timer > 0 {
            self.sweep_timer -= 1;
        }
        if self.sweep_timer != 0 {
            return;
        }
        self.sweep_timer = if self.sweep_period == 0 { 8 } else { self.sweep_period };
        if self.sweep_enabled && self.sweep_period != 0 {
            let new = self.sweep_calculate();
            if new <= 2047 && self.sweep_shift != 0 {
                self.shadow_freq = new;
                self.freq = new;
                self.sweep_calculate();
            }
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct WaveChannel {
    pub enabled: bool,
    dac: bool,
    wave_ram: [u8; 16],
    freq: u16,
    volume_code: u8,
    timer: i32,
    position: u8,
    length: Length,
}

impl WaveChannel {
    fn advance(&mut self, cycles: u32) {
        self.timer -= cycles as i32;
        while self.timer <= 0 {
            self.timer += (2048 - self.freq as i32) * 2;
            self.position = (self.position + 1) & 31;
        }
    }

    fn output(&self) -> Option<u8> {
        if !self.dac {
            return None;
        }
        if !self.enabled {
            return Some(0);
        }
        let byte = self.wave_ram[(self.position / 2) as usize];
        let sample = if self.position.is_multiple_of(2) { byte >> 4 } else { byte & 0x0F };
        Some(match self.volume_code {
            0 => 0,
            1 => sample,
            2 => sample >> 1,
            _ => sample >> 2,
        })
    }

    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length.counter == 0 {
            self.length.counter = 256;
        }
        self.timer = (2048 - self.freq as i32) * 2;
        self.position = 0;
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NoiseChannel {
    pub enabled: bool,
    dac: bool,
    lfsr: u16,
    timer: i32,
    shift: u8,
    width_mode: bool,
    divisor_code: u8,
    length: Length,
    envelope: Envelope,
}

impl NoiseChannel {
    fn new() -> Self {
        NoiseChannel {
            enabled: false,
            dac: false,
            lfsr: 0x7FFF,
            timer: 8,
            shift: 0,
            width_mode: false,
            divisor_code: 0,
            length: Length::default(),
            envelope: Envelope::default(),
        }
    }

    fn period(&self) -> i32 {
        let divisor = if self.divisor_code == 0 { 8 } else { self.divisor_code as i32 * 16 };
        divisor << self.shift
    }

    fn advance(&mut self, cycles: u32) {
        self.timer -= cycles as i32;
        while self.timer <= 0 {
            self.timer += self.period();
            let xor = (self.lfsr & 1) ^ ((self.lfsr >> 1) & 1);
            self.lfsr = (self.lfsr >> 1) | (xor << 14);
            if self.width_mode {
                self.lfsr = (self.lfsr & !0x40) | (xor << 6);
            }
        }
    }

    fn output(&self) -> Option<u8> {
        if !self.dac {
            return None;
        }
        if !self.enabled {
            return Some(0);
        }
        Some(if self.lfsr & 1 == 0 { self.envelope.volume } else { 0 })
    }

    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length.counter == 0 {
            self.length.counter = 64;
        }
        self.timer = self.period();
        self.lfsr = 0x7FFF;
        self.envelope.trigger();
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct APU {
    /// Interleaved stereo samples (L, R, L, R, ...) in the range -1.0..=1.0.
    #[serde(skip)]
    pub buffer: Vec<f32>,
    /// When false no samples are generated (sound registers still behave normally).
    pub sample_output: bool,
    sample_rate: u32,
    io_regs: Vec<u8>, // 0xFF10 - 0xFF3F

    pub ch1: SquareChannel,
    pub ch2: SquareChannel,
    pub ch3: WaveChannel,
    pub ch4: NoiseChannel,

    powered: bool,
    frame_sequencer: u8,
    frame_timer: u32,
    sample_timer: f64,
    cycles_per_sample: f64,
    hpf_left: f32,
    hpf_right: f32,
    hpf_factor: f32,
}

impl APU {
    pub fn new(sample_rate: u32) -> Self {
        let sample_rate = sample_rate.max(1);
        APU {
            buffer: Vec::new(),
            sample_output: true,
            sample_rate,
            io_regs: vec![0; 0x30],
            ch1: SquareChannel::default(),
            ch2: SquareChannel::default(),
            ch3: WaveChannel::default(),
            ch4: NoiseChannel::new(),
            powered: false,
            frame_sequencer: 0,
            frame_timer: 0,
            sample_timer: 0.0,
            cycles_per_sample: CPU_CLOCK / sample_rate as f64,
            hpf_left: 0.0,
            hpf_right: 0.0,
            // Matches the DMG output capacitor (charge factor 0.999958 per T-cycle)
            hpf_factor: 0.999958f64.powf(CPU_CLOCK / sample_rate as f64) as f32,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sample_rate = sample_rate.max(1);
        self.sample_rate = sample_rate;
        self.cycles_per_sample = CPU_CLOCK / sample_rate as f64;
        self.hpf_factor = 0.999958f64.powf(self.cycles_per_sample) as f32;
    }

    pub fn silence_channels(&mut self) {
        self.ch1.enabled = false;
        self.ch2.enabled = false;
        self.ch3.enabled = false;
        self.ch4.enabled = false;
    }

    pub fn step(&mut self, cycles: u32) {
        if self.powered {
            self.frame_timer += cycles;
            while self.frame_timer >= FRAME_SEQUENCER_PERIOD {
                self.frame_timer -= FRAME_SEQUENCER_PERIOD;
                self.tick_frame_sequencer();
            }
            self.ch1.advance(cycles);
            self.ch2.advance(cycles);
            self.ch3.advance(cycles);
            self.ch4.advance(cycles);
        }

        if !self.sample_output {
            return;
        }
        self.sample_timer += cycles as f64;
        while self.sample_timer >= self.cycles_per_sample {
            self.sample_timer -= self.cycles_per_sample;
            let (left, right) = self.mix();
            self.buffer.push(left);
            self.buffer.push(right);
        }
    }

    fn tick_frame_sequencer(&mut self) {
        let step = self.frame_sequencer;
        if step.is_multiple_of(2) {
            if self.ch1.length.tick() {
                self.ch1.enabled = false;
            }
            if self.ch2.length.tick() {
                self.ch2.enabled = false;
            }
            if self.ch3.length.tick() {
                self.ch3.enabled = false;
            }
            if self.ch4.length.tick() {
                self.ch4.enabled = false;
            }
        }
        if step == 2 || step == 6 {
            self.ch1.tick_sweep();
        }
        if step == 7 {
            self.ch1.envelope.tick();
            self.ch2.envelope.tick();
            self.ch4.envelope.tick();
        }
        self.frame_sequencer = (step + 1) & 7;
    }

    fn mix(&mut self) -> (f32, f32) {
        if !self.powered {
            return (0.0, 0.0);
        }
        let outputs = [
            self.ch1.output(),
            self.ch2.output(),
            self.ch3.output(),
            self.ch4.output(),
        ];
        let nr50 = self.io_regs[0x14];
        let nr51 = self.io_regs[0x15];
        let mut left = 0.0;
        let mut right = 0.0;
        let mut any_dac = false;
        for (i, out) in outputs.iter().enumerate() {
            if let Some(digital) = out {
                any_dac = true;
                let analog = *digital as f32 / 7.5 - 1.0;
                if nr51 & (0x10 << i) != 0 {
                    left += analog;
                }
                if nr51 & (0x01 << i) != 0 {
                    right += analog;
                }
            }
        }
        let left_vol = (((nr50 >> 4) & 0x07) + 1) as f32 / 8.0;
        let right_vol = ((nr50 & 0x07) + 1) as f32 / 8.0;
        let left = left / 4.0 * left_vol;
        let right = right / 4.0 * right_vol;

        // High-pass filter removes the DC offset like the real hardware capacitor
        let (left, right) = if any_dac {
            let l = left - self.hpf_left;
            self.hpf_left = left - l * self.hpf_factor;
            let r = right - self.hpf_right;
            self.hpf_right = right - r * self.hpf_factor;
            (l, r)
        } else {
            (0.0, 0.0)
        };
        (left * 0.5, right * 0.5)
    }

    pub fn read_byte(&self, address: u16) -> u8 {
        match address {
            0xFF26 => {
                let mut value = 0x70;
                if self.powered {
                    value |= 0x80;
                }
                for (i, on) in [self.ch1.enabled, self.ch2.enabled, self.ch3.enabled, self.ch4.enabled]
                    .iter()
                    .enumerate()
                {
                    if *on {
                        value |= 1 << i;
                    }
                }
                value
            }
            0xFF10..=0xFF2F => {
                let i = (address - 0xFF10) as usize;
                self.io_regs[i] | READ_MASKS[i]
            }
            0xFF30..=0xFF3F => self.ch3.wave_ram[(address - 0xFF30) as usize],
            _ => 0xFF,
        }
    }

    pub fn write_byte(&mut self, address: u16, value: u8) {
        if !(0xFF10..=0xFF3F).contains(&address) {
            return;
        }
        if let 0xFF30..=0xFF3F = address {
            self.ch3.wave_ram[(address - 0xFF30) as usize] = value;
            return;
        }
        if address == 0xFF26 {
            let on = value & 0x80 != 0;
            if self.powered && !on {
                // Power off clears every register
                for r in self.io_regs[..0x16].iter_mut() {
                    *r = 0;
                }
                let wave = self.ch3.wave_ram;
                self.ch1 = SquareChannel::default();
                self.ch2 = SquareChannel::default();
                self.ch3 = WaveChannel::default();
                self.ch3.wave_ram = wave;
                self.ch4 = NoiseChannel::new();
            } else if !self.powered && on {
                self.frame_sequencer = 0;
                self.frame_timer = 0;
            }
            self.powered = on;
            return;
        }
        if !self.powered {
            return;
        }
        self.io_regs[(address - 0xFF10) as usize] = value;

        match address {
            0xFF10 => {
                self.ch1.sweep_period = (value >> 4) & 0x07;
                self.ch1.sweep_negate = value & 0x08 != 0;
                self.ch1.sweep_shift = value & 0x07;
            }
            0xFF11 => {
                self.ch1.duty = value >> 6;
                self.ch1.length.counter = 64 - (value & 0x3F) as u16;
            }
            0xFF12 => {
                self.ch1.envelope.write(value);
                self.ch1.dac = value & 0xF8 != 0;
                if !self.ch1.dac {
                    self.ch1.enabled = false;
                }
            }
            0xFF13 => self.ch1.freq = (self.ch1.freq & 0x700) | value as u16,
            0xFF14 => {
                self.ch1.freq = (self.ch1.freq & 0xFF) | (((value & 0x07) as u16) << 8);
                self.ch1.length.enabled = value & 0x40 != 0;
                if value & 0x80 != 0 {
                    self.ch1.trigger();
                }
            }
            0xFF16 => {
                self.ch2.duty = value >> 6;
                self.ch2.length.counter = 64 - (value & 0x3F) as u16;
            }
            0xFF17 => {
                self.ch2.envelope.write(value);
                self.ch2.dac = value & 0xF8 != 0;
                if !self.ch2.dac {
                    self.ch2.enabled = false;
                }
            }
            0xFF18 => self.ch2.freq = (self.ch2.freq & 0x700) | value as u16,
            0xFF19 => {
                self.ch2.freq = (self.ch2.freq & 0xFF) | (((value & 0x07) as u16) << 8);
                self.ch2.length.enabled = value & 0x40 != 0;
                if value & 0x80 != 0 {
                    self.ch2.trigger();
                }
            }
            0xFF1A => {
                self.ch3.dac = value & 0x80 != 0;
                if !self.ch3.dac {
                    self.ch3.enabled = false;
                }
            }
            0xFF1B => self.ch3.length.counter = 256 - value as u16,
            0xFF1C => self.ch3.volume_code = (value >> 5) & 0x03,
            0xFF1D => self.ch3.freq = (self.ch3.freq & 0x700) | value as u16,
            0xFF1E => {
                self.ch3.freq = (self.ch3.freq & 0xFF) | (((value & 0x07) as u16) << 8);
                self.ch3.length.enabled = value & 0x40 != 0;
                if value & 0x80 != 0 {
                    self.ch3.trigger();
                }
            }
            0xFF20 => self.ch4.length.counter = 64 - (value & 0x3F) as u16,
            0xFF21 => {
                self.ch4.envelope.write(value);
                self.ch4.dac = value & 0xF8 != 0;
                if !self.ch4.dac {
                    self.ch4.enabled = false;
                }
            }
            0xFF22 => {
                self.ch4.shift = value >> 4;
                self.ch4.width_mode = value & 0x08 != 0;
                self.ch4.divisor_code = value & 0x07;
            }
            0xFF23 => {
                self.ch4.length.enabled = value & 0x40 != 0;
                if value & 0x80 != 0 {
                    self.ch4.trigger();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nr52_reports_channel_status() {
        let mut apu = APU::new(44100);
        apu.write_byte(0xFF26, 0x80);
        apu.write_byte(0xFF12, 0xF0); // DAC on
        apu.write_byte(0xFF14, 0x80); // trigger
        assert_eq!(apu.read_byte(0xFF26), 0xF1);
        apu.write_byte(0xFF12, 0x00); // DAC off disables channel
        assert_eq!(apu.read_byte(0xFF26), 0xF0);
    }

    #[test]
    fn length_counter_disables_channel() {
        let mut apu = APU::new(44100);
        apu.write_byte(0xFF26, 0x80);
        apu.write_byte(0xFF17, 0xF0);
        apu.write_byte(0xFF16, 0x3F); // length = 1
        apu.write_byte(0xFF19, 0xC0); // trigger + length enable
        assert!(apu.ch2.enabled);
        apu.step(FRAME_SEQUENCER_PERIOD * 2);
        assert!(!apu.ch2.enabled);
    }

    #[test]
    fn produces_stereo_samples_at_sample_rate() {
        let mut apu = APU::new(44100);
        apu.step(4_194_304 / 10);
        let frames = apu.buffer.len() / 2;
        assert!((4400..=4420).contains(&frames), "got {frames}");
    }
}
