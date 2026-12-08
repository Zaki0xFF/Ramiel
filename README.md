<h1 align="center">
Ramiel - Game Boy / Game Boy Color emulator written in Rust🦀
</h1>
<p align="center">
  	<img alt="GitHub Actions Workflow Status" src="https://img.shields.io/github/actions/workflow/status/Zaki0xFF/Ramiel/rust.yml?style=flat-square&label=Rust%20CI&labelColor=%234c9ed9&color=5e4b8a" height="30">
</p>
<hr>
<h3>This emulator was developed solely for educational purposes, as a way to better understand how emulation and retro console architecture work. It is intended as a learning tool and not for commercial use. All copyrighted content must be obtained legally and used in accordance with applicable laws.
</h3>

## Features

- **CPU**: full SM83 instruction set, interrupts, HALT/STOP, timer. Passes Blargg's `cpu_instrs` in DMG and CGB mode
- **Game Boy Color**: double speed, VRAM/WRAM banks, colour palettes, BG attributes, HDMA/GDMA
- **PPU**: scanline renderer with window, 8x8/8x16 sprites, DMG/CGB sprite priority, STAT/LYC interrupts.
  Pixel-identical output on `dmg-acid2` and `cgb-acid2`
- **APU**: 2 square channels (with sweep), wave and noise channels, stereo panning
- **Cartridges**: ROM only, MBC1 (+ MBC1M multicarts), MBC2, MBC3 + RTC, MBC5 + rumble, MBC6 (no flash),
  MBC7 (accelerometer + EEPROM), MMM01, HuC1, HuC3 + RTC, Game Boy Camera. Battery saves in `.sav` files
  (with the common 48-byte RTC footer)
- **Save states**: F5/F8 in the GUI, plus a fast in-memory `snapshot()`/`restore()` in the API
- **Headless API** for scripts and AI research (Rust and Python), deterministic and multi-threaded

## Usage

```
cargo run --release -- "roms/Tetris.gb"
cargo run --release -- game.gbc --model dmg                         # force original Game Boy
cargo run --release -- "roms/Tetris.gb" --boot roms/dmg_boot.bin    # run the boot ROM first
cargo run --release -- roms/cpu_instrs.gb --headless 4000           # test ROM, prints serial output
cargo run --release -- game.gb --headless 600 --input "300:start" --screenshot shot.png --bench
```

| Key | Action |
| --- | --- |
| Arrows | D-pad |
| Z / X | A / B |
| Enter / Backspace | Start / Select |
| Tab (hold) | Fast forward |
| P | Pause |
| F5 / F8 | Save / load state (`<rom>.state`) |
| Q | Toggle per-instruction debug log (`ramiel.log`) |
| Esc | Quit |

Other options: `--model auto|dmg|cgb`, `--palette green|gray`, `--scale 1|2|4|8`, `--mute`, `--load-state`,
`--no-render`, `--step`, `--debug`. Run with `--help` for details.

## Headless API for AI (NEAT, RL, ...)

The core is a library (`ramiel`) with no window or audio dependencies. Every
`Emulator` is independent, `Send + Sync` and **deterministic**: the same ROM, starting
state and inputs always give the same result, because nothing reads the wall clock
(cartridge clocks run on emulated time). That makes fitness values reproducible.

Throughput on an i5-9400F (Super Mario Land, `examples/benchmark.py`):

| Setup | fps | x real time |
| --- | ---: | ---: |
| 1 thread, rendering on | ~1,900 | 32 |
| 1 thread, rendering off | ~2,400 | 41 |
| 6 threads, rendering on | ~9,000 | 152 |
| 6 threads, rendering off | ~10,300 | 173 |

### Python

```
python -m venv .venv && .venv\Scripts\activate     # Linux/macOS: source .venv/bin/activate
pip install maturin neat-python numpy
cd python && maturin develop --release && cd ..
python -m unittest discover python/tests
```

```python
import ramiel

gb = ramiel.GameBoy("roms/Super Mario Land (World).gb", palette="gray")  # model="auto"|"dmg"|"cgb"
gb.run_frames(300)
gb.step(["start"], frames=5)            # hold buttons for N frames (GIL released)
start = gb.snapshot()                   # in-memory save state, cheap to restore

for attempt in range(10):
    gb.restore(start)
    for _ in range(500):
        pixels = gb.screen_gray(downscale=8)   # 20x18 bytes; also screen() for RGB
        gb.step(["right", "b"], frames=4)      # or an int mask: ramiel.BUTTON_RIGHT | ...
        if gb.read(0xDA15) < 2:                # read game RAM for rewards / episode end
            break
```

Other useful calls: `read_range`, `write`, `wram()`, `hram()`, `vram(bank)`, `oam()`, `save_state()` /
`load_state(bytes)`, `copy()`, `set_render(False)` (faster when only RAM is needed), `save_screenshot(path)`,
`audio_samples()`, `set_tilt(x, y)` (MBC7). `ramiel.GameBoyEnv` wraps a game in a gym-style `reset()` /
`step(action)` interface with frame skip, a score-based reward and snapshot resets.

`examples/neat/neat_mario.py` evolves a Super Mario Land player with neat-python, evaluating genomes in
parallel processes:

```
python examples/neat/neat_mario.py train --rom "roms/Super Mario Land (World).gb" --generations 50 --out runs/mario
python examples/neat/neat_mario.py replay --rom "roms/Super Mario Land (World).gb" --genome runs/mario/best_genome.pkl
```

### Rust

```rust
use ramiel::{Button, Emulator, Options};

let mut gb = Emulator::from_file("roms/Tetris.gb", Options::default())?;
gb.run_frames(120);
let start = gb.snapshot();
gb.set_button(Button::Start, true);
gb.run_frames(5);
let value = gb.read(0xC0A0);
let (pixels, w, h) = gb.frame_gray_scaled(4);
gb.restore(&start);
```

## Tests

`cargo test` runs unit tests (CPU, all mappers, APU) and integration tests (determinism, snapshots,
save states, CGB banking/DMA/double speed, threads). Tests that need ROMs skip themselves if the files
are missing: `roms/cpu_instrs.gb`, plus `testroms/acid/dmg-acid2.gb` and `testroms/acid/cgb-acid2.gbc`
from [dmg-acid2](https://github.com/mattcurrie/dmg-acid2) / [cgb-acid2](https://github.com/mattcurrie/cgb-acid2)
(MIT). `tools/compare_png.py` compares screenshots pixel by pixel.

## Limitations

- Timing is accurate per instruction, not per memory access, so cycle-exact test ROMs may fail
- DMG-only games on CGB hardware run in DMG mode (no boot-ROM colourisation)
- Not emulated: MBC6 flash memory, TAMA5 (Tamagotchi 3), link cable partner, IR communication

## Demo

<div align="center">
  <video src="https://github.com/user-attachments/assets/2a58b37d-789c-4532-bac0-26421aef22ab" width="600" />
</div>

<br>
