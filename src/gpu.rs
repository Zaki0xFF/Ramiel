//! Pixel processing unit (scanline renderer) for DMG and CGB.
use serde::{Deserialize, Serialize};

pub const VRAM_BEGIN: usize = 0x8000;
pub const VRAM_END: usize = 0x9FFF;
pub const VRAM_BANK_SIZE: usize = VRAM_END - VRAM_BEGIN + 1;

pub const SCREEN_WIDTH: usize = 160;
pub const SCREEN_HEIGHT: usize = 144;

const OAM_SEARCH_CYCLES: u32 = 80;
const PIXEL_TRANSFER_CYCLES: u32 = 172;
const HBLANK_CYCLES: u32 = 204;
const LINE_CYCLES: u32 = 456;
const TILES_PER_BANK: usize = 384;

/// Colours used for the four DMG shades, lightest to darkest (0x00RRGGBB).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DmgPalette {
    /// Classic green-tinted LCD look.
    Green,
    /// Neutral grayscale (handy for AI input).
    Gray,
}

impl DmgPalette {
    pub fn colors(self) -> [u32; 4] {
        match self {
            DmgPalette::Green => [0x00E0F8D0, 0x0088C070, 0x00346856, 0x00081820],
            DmgPalette::Gray => [0x00FFFFFF, 0x00AAAAAA, 0x00555555, 0x00000000],
        }
    }
}

/// Events produced while advancing the PPU.
#[derive(Debug, Default, Clone, Copy)]
pub struct PpuEvents {
    pub vblank: bool,
    pub stat: bool,
    /// Entered HBlank on a visible line (drives CGB HBlank DMA).
    pub hblank: bool,
}

type Tile = [[u8; 8]; 8];

fn rgb555_to_rgb888(lo: u8, hi: u8) -> u32 {
    let c = lo as u32 | (hi as u32) << 8;
    let expand = |v: u32| (v << 3) | (v >> 2);
    let r = expand(c & 0x1F);
    let g = expand((c >> 5) & 0x1F);
    let b = expand((c >> 10) & 0x1F);
    (r << 16) | (g << 8) | b
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GPU {
    vram: Vec<u8>, // 2 banks (bank 1 only used in CGB mode)
    pub vram_bank: u8,
    /// Decoded tiles for both banks; rebuilt from VRAM after loading a state.
    #[serde(skip)]
    tile_set: Vec<Tile>,
    pub cgb: bool,
    pub scx: u8,
    pub scy: u8,
    pub ly: u8,
    pub lyc: u8,
    pub lcdc: u8,
    /// Only bits 3-6 (interrupt sources) are stored; mode and LYC flag are computed.
    pub stat: u8,
    mode_clock: u32,
    pub bgp: u8,
    pub obp0: u8,
    pub obp1: u8,
    pub oam: Vec<u8>,
    pub wx: u8,
    pub wy: u8,
    pub mode: u8,
    window_line: u8,

    // CGB palette RAM (8 palettes x 4 colours x 2 bytes)
    bg_palette_ram: Vec<u8>,
    obj_palette_ram: Vec<u8>,
    pub bcps: u8,
    pub ocps: u8,
    #[serde(skip)]
    bg_colors: Vec<u32>,
    #[serde(skip)]
    obj_colors: Vec<u32>,

    pub dmg_palette: DmgPalette,
    #[serde(skip, default = "default_dmg_colors")]
    dmg_colors: [u32; 4],
    /// When false, scanlines are not drawn (timing and interrupts are unaffected).
    /// Saves a lot of time when the screen isn't needed every frame.
    pub render_enabled: bool,

    #[serde(skip, default = "blank_frame")]
    pub buffer: Vec<u32>,
    /// Set when a full frame has been drawn (entering VBlank). Cleared by the frontend.
    pub frame_ready: bool,
    stat_line: bool,
}

fn default_dmg_colors() -> [u32; 4] {
    DmgPalette::Green.colors()
}

fn blank_frame() -> Vec<u32> {
    vec![0x00FFFFFF; SCREEN_WIDTH * SCREEN_HEIGHT]
}

impl Default for GPU {
    fn default() -> Self {
        GPU::new(false)
    }
}

impl GPU {
    pub fn new(cgb: bool) -> Self {
        let mut gpu = GPU {
            vram: vec![0; VRAM_BANK_SIZE * 2],
            vram_bank: 0,
            tile_set: vec![[[0; 8]; 8]; TILES_PER_BANK * 2],
            cgb,
            scx: 0,
            scy: 0,
            ly: 0,
            lyc: 0,
            lcdc: 0,
            stat: 0,
            mode_clock: 0,
            bgp: 0xFC,
            obp0: 0xFF,
            obp1: 0xFF,
            oam: vec![0; 160],
            wx: 0,
            wy: 0,
            mode: 0,
            window_line: 0,
            // The CGB boot ROM initialises background palettes to white
            bg_palette_ram: vec![0xFF; 64],
            obj_palette_ram: vec![0xFF; 64],
            bcps: 0,
            ocps: 0,
            bg_colors: vec![0x00FFFFFF; 32],
            obj_colors: vec![0x00FFFFFF; 32],
            dmg_palette: DmgPalette::Green,
            dmg_colors: DmgPalette::Green.colors(),
            render_enabled: true,
            buffer: blank_frame(),
            frame_ready: false,
            stat_line: false,
        };
        gpu.rebuild_caches();
        gpu
    }

    /// Recomputes data that isn't stored in save states.
    pub fn rebuild_caches(&mut self) {
        self.tile_set = vec![[[0; 8]; 8]; TILES_PER_BANK * 2];
        for bank in 0..2 {
            for i in (0..0x1800).step_by(2) {
                self.decode_tile_row(bank, i);
            }
        }
        self.bg_colors = (0..32)
            .map(|i| rgb555_to_rgb888(self.bg_palette_ram[i * 2], self.bg_palette_ram[i * 2 + 1]))
            .collect();
        self.obj_colors = (0..32)
            .map(|i| rgb555_to_rgb888(self.obj_palette_ram[i * 2], self.obj_palette_ram[i * 2 + 1]))
            .collect();
        self.dmg_colors = self.dmg_palette.colors();
        if self.buffer.len() != SCREEN_WIDTH * SCREEN_HEIGHT {
            self.buffer = blank_frame();
        }
    }

    pub fn set_dmg_palette(&mut self, palette: DmgPalette) {
        self.dmg_palette = palette;
        self.dmg_colors = palette.colors();
    }

    fn lcd_on(&self) -> bool {
        self.lcdc & 0x80 != 0
    }

    pub fn read_stat(&self) -> u8 {
        let mut value = 0x80 | (self.stat & 0x78);
        if self.lcd_on() {
            value |= self.mode;
            if self.ly == self.lyc {
                value |= 0x04;
            }
        }
        value
    }

    pub fn write_stat(&mut self, value: u8) {
        self.stat = value & 0x78;
    }

    pub fn write_lcdc(&mut self, value: u8) {
        let was_on = self.lcd_on();
        self.lcdc = value;
        if was_on && !self.lcd_on() {
            // LCD switched off: LY resets and the screen goes blank
            self.ly = 0;
            self.mode = 0;
            self.mode_clock = 0;
            self.window_line = 0;
            self.stat_line = false;
            let blank = if self.cgb { 0x00FFFFFF } else { self.dmg_colors[0] };
            self.buffer.iter_mut().for_each(|p| *p = blank);
            self.frame_ready = true;
        } else if !was_on && self.lcd_on() {
            self.ly = 0;
            self.mode = 2;
            self.mode_clock = 0;
            self.window_line = 0;
        }
    }

    /// Advances the PPU by `cycles` (single-speed T-cycles).
    pub fn step(&mut self, cycles: u32) -> PpuEvents {
        let mut events = PpuEvents::default();
        if !self.lcd_on() {
            return events;
        }
        self.mode_clock += cycles;

        loop {
            match self.mode {
                2 if self.mode_clock >= OAM_SEARCH_CYCLES => {
                    self.mode_clock -= OAM_SEARCH_CYCLES;
                    self.mode = 3;
                }
                3 if self.mode_clock >= PIXEL_TRANSFER_CYCLES => {
                    self.mode_clock -= PIXEL_TRANSFER_CYCLES;
                    if self.render_enabled {
                        self.render_scanline();
                    }
                    self.advance_window_line();
                    self.mode = 0;
                    events.hblank = true;
                }
                0 if self.mode_clock >= HBLANK_CYCLES => {
                    self.mode_clock -= HBLANK_CYCLES;
                    self.ly += 1;
                    if self.ly == 144 {
                        self.mode = 1;
                        events.vblank = true;
                        self.frame_ready = true;
                    } else {
                        self.mode = 2;
                    }
                }
                1 if self.mode_clock >= LINE_CYCLES => {
                    self.mode_clock -= LINE_CYCLES;
                    self.ly += 1;
                    if self.ly > 153 {
                        self.ly = 0;
                        self.window_line = 0;
                        self.mode = 2;
                    }
                }
                _ => break,
            }
        }

        // STAT interrupt fires on the rising edge of the combined interrupt line
        let line = (self.stat & 0x08 != 0 && self.mode == 0)
            || (self.stat & 0x10 != 0 && self.mode == 1)
            || (self.stat & 0x20 != 0 && self.mode == 2)
            || (self.stat & 0x40 != 0 && self.ly == self.lyc);
        events.stat = line && !self.stat_line;
        self.stat_line = line;
        events
    }

    fn window_visible(&self) -> bool {
        let enabled = if self.cgb { true } else { self.lcdc & 0x01 != 0 };
        enabled && self.lcdc & 0x20 != 0 && self.ly >= self.wy && self.wx <= 166
    }

    fn advance_window_line(&mut self) {
        if self.window_visible() {
            self.window_line += 1;
        }
    }

    // ----- memory ----------------------------------------------------------

    pub fn read_vram(&self, address: usize) -> u8 {
        self.vram[self.vram_bank as usize * VRAM_BANK_SIZE + address]
    }

    pub fn write_vram(&mut self, address: usize, value: u8) {
        let bank = self.vram_bank as usize;
        self.vram[bank * VRAM_BANK_SIZE + address] = value;
        if address < 0x1800 {
            self.decode_tile_row(bank, address);
        }
    }

    /// Reads VRAM from a specific bank (for debugging / AI feature extraction).
    pub fn vram_bank_slice(&self, bank: usize) -> &[u8] {
        &self.vram[bank * VRAM_BANK_SIZE..(bank + 1) * VRAM_BANK_SIZE]
    }

    fn decode_tile_row(&mut self, bank: usize, address: usize) {
        let base = bank * VRAM_BANK_SIZE + (address & 0xFFFE);
        let lo = self.vram[base];
        let hi = self.vram[base + 1];
        let tile = bank * TILES_PER_BANK + address / 16;
        let row = (address % 16) / 2;
        for x in 0..8 {
            let bit = 7 - x;
            self.tile_set[tile][row][x] = ((lo >> bit) & 1) | (((hi >> bit) & 1) << 1);
        }
    }

    pub fn read_oam(&self, address: usize) -> u8 {
        self.oam[address]
    }

    pub fn write_oam(&mut self, address: usize, value: u8) {
        self.oam[address] = value;
    }

    pub fn read_bcpd(&self) -> u8 {
        self.bg_palette_ram[(self.bcps & 0x3F) as usize]
    }

    pub fn read_ocpd(&self) -> u8 {
        self.obj_palette_ram[(self.ocps & 0x3F) as usize]
    }

    pub fn write_bcpd(&mut self, value: u8) {
        let i = (self.bcps & 0x3F) as usize;
        self.bg_palette_ram[i] = value;
        let c = i / 2;
        self.bg_colors[c] = rgb555_to_rgb888(self.bg_palette_ram[c * 2], self.bg_palette_ram[c * 2 + 1]);
        if self.bcps & 0x80 != 0 {
            self.bcps = 0x80 | ((self.bcps + 1) & 0x3F);
        }
    }

    pub fn write_ocpd(&mut self, value: u8) {
        let i = (self.ocps & 0x3F) as usize;
        self.obj_palette_ram[i] = value;
        let c = i / 2;
        self.obj_colors[c] = rgb555_to_rgb888(self.obj_palette_ram[c * 2], self.obj_palette_ram[c * 2 + 1]);
        if self.ocps & 0x80 != 0 {
            self.ocps = 0x80 | ((self.ocps + 1) & 0x3F);
        }
    }

    pub fn frame(&self) -> &[u32] {
        &self.buffer
    }

    // ----- rendering -------------------------------------------------------

    fn dmg_color(&self, palette: u8, index: u8) -> u32 {
        self.dmg_colors[((palette >> (index * 2)) & 0x03) as usize]
    }

    /// Fetches one background/window pixel. Returns (colour index, CGB attributes).
    #[inline]
    fn fetch_bg_pixel(&self, map_base: usize, px: usize, py: usize) -> (u8, u8) {
        let map_offset = map_base - VRAM_BEGIN + (py / 8) * 32 + px / 8;
        let raw = self.vram[map_offset];
        let attr = if self.cgb { self.vram[VRAM_BANK_SIZE + map_offset] } else { 0 };
        let mut tile = if self.lcdc & 0x10 != 0 {
            raw as usize
        } else {
            (256 + (raw as i8) as i16) as usize
        };
        if attr & 0x08 != 0 {
            tile += TILES_PER_BANK;
        }
        let row = if attr & 0x40 != 0 { 7 - py % 8 } else { py % 8 };
        let col = if attr & 0x20 != 0 { 7 - px % 8 } else { px % 8 };
        (self.tile_set[tile][row][col], attr)
    }

    fn render_scanline(&mut self) {
        let y = self.ly as usize;
        if y >= SCREEN_HEIGHT {
            return;
        }
        let row = y * SCREEN_WIDTH;
        // BG/window colour index and CGB attributes per pixel, needed for sprite priority
        let mut bg_index = [0u8; SCREEN_WIDTH];
        let mut bg_attr = [0u8; SCREEN_WIDTH];

        // On DMG, LCDC bit 0 disables background and window. On CGB it only
        // removes their priority over sprites.
        let draw_bg = self.cgb || self.lcdc & 0x01 != 0;
        if draw_bg {
            let map = if self.lcdc & 0x08 != 0 { 0x9C00 } else { 0x9800 };
            let sy = (y as u8).wrapping_add(self.scy) as usize;
            for x in 0..SCREEN_WIDTH {
                let sx = (x as u8).wrapping_add(self.scx) as usize;
                let (idx, attr) = self.fetch_bg_pixel(map, sx, sy);
                bg_index[x] = idx;
                bg_attr[x] = attr;
            }

            if self.window_visible() {
                let map = if self.lcdc & 0x40 != 0 { 0x9C00 } else { 0x9800 };
                let wy = self.window_line as usize;
                let start_x = self.wx as i16 - 7;
                for x in start_x.max(0) as usize..SCREEN_WIDTH {
                    let wx = (x as i16 - start_x) as usize;
                    let (idx, attr) = self.fetch_bg_pixel(map, wx, wy);
                    bg_index[x] = idx;
                    bg_attr[x] = attr;
                }
            }

            for x in 0..SCREEN_WIDTH {
                self.buffer[row + x] = if self.cgb {
                    self.bg_colors[(bg_attr[x] & 0x07) as usize * 4 + bg_index[x] as usize]
                } else {
                    self.dmg_color(self.bgp, bg_index[x])
                };
            }
        } else {
            let blank = self.dmg_colors[0];
            self.buffer[row..row + SCREEN_WIDTH].iter_mut().for_each(|p| *p = blank);
        }

        if self.lcdc & 0x02 != 0 {
            self.render_sprites(y, &bg_index, &bg_attr);
        }
    }

    fn render_sprites(&mut self, y: usize, bg_index: &[u8; SCREEN_WIDTH], bg_attr: &[u8; SCREEN_WIDTH]) {
        let height: i16 = if self.lcdc & 0x04 != 0 { 16 } else { 8 };
        let line = y as i16;

        // Hardware picks the first 10 sprites in OAM order that overlap this line
        let mut sprites = [0usize; 10];
        let mut count = 0;
        for i in 0..40 {
            let top = self.oam[i * 4] as i16 - 16;
            if line >= top && line < top + height {
                sprites[count] = i;
                count += 1;
                if count == 10 {
                    break;
                }
            }
        }
        let sprites = &mut sprites[..count];
        // DMG: smaller X wins, ties broken by OAM index. CGB: OAM index only.
        if !self.cgb {
            sprites.sort_by_key(|&i| self.oam[i * 4 + 1]);
        }

        let bg_master_priority = !self.cgb || self.lcdc & 0x01 != 0;
        let mut claimed = [false; SCREEN_WIDTH];
        let row = y * SCREEN_WIDTH;
        for &i in sprites.iter() {
            let top = self.oam[i * 4] as i16 - 16;
            let left = self.oam[i * 4 + 1] as i16 - 8;
            let mut tile = self.oam[i * 4 + 2] as usize;
            let attr = self.oam[i * 4 + 3];
            let x_flip = attr & 0x20 != 0;
            let y_flip = attr & 0x40 != 0;
            let behind_bg = attr & 0x80 != 0;

            let mut tile_row = line - top;
            if y_flip {
                tile_row = height - 1 - tile_row;
            }
            if height == 16 {
                tile = (tile & 0xFE) + (tile_row as usize / 8);
            }
            if self.cgb && attr & 0x08 != 0 {
                tile += TILES_PER_BANK;
            }
            let tile_row = (tile_row % 8) as usize;

            for col in 0..8i16 {
                let sx = left + col;
                if !(0..SCREEN_WIDTH as i16).contains(&sx) {
                    continue;
                }
                let sx = sx as usize;
                if claimed[sx] {
                    continue;
                }
                let tile_col = if x_flip { 7 - col } else { col } as usize;
                let idx = self.tile_set[tile][tile_row][tile_col];
                if idx == 0 {
                    continue; // transparent
                }
                claimed[sx] = true;
                if bg_master_priority
                    && bg_index[sx] != 0
                    && (behind_bg || (self.cgb && bg_attr[sx] & 0x80 != 0))
                {
                    continue;
                }
                self.buffer[row + sx] = if self.cgb {
                    self.obj_colors[(attr & 0x07) as usize * 4 + idx as usize]
                } else {
                    let palette = if attr & 0x10 != 0 { self.obp1 } else { self.obp0 };
                    self.dmg_color(palette, idx)
                };
            }
        }
    }
}
