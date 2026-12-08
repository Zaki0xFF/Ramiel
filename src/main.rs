use clap::{Parser, ValueEnum};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use minifb::{Key, KeyRepeat, Scale, Window, WindowOptions};
use ramiel::{Button, DmgPalette, Emulator, Model, Options, SCREEN_HEIGHT, SCREEN_WIDTH};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FRAME_DURATION: Duration = Duration::from_nanos(16_742_706); // ~59.73 Hz

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ModelArg {
    Auto,
    Dmg,
    Cgb,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PaletteArg {
    Green,
    Gray,
}

#[derive(Debug, Parser)]
#[command(about = "Ramiel - Game Boy / Game Boy Color emulator")]
struct Args {
    /// Path to the ROM file
    #[arg(default_value = "roms/Ded by glamourr.gb")]
    path: PathBuf,
    /// Hardware to emulate
    #[arg(long, value_enum, default_value_t = ModelArg::Auto)]
    model: ModelArg,
    /// Colours for original Game Boy games
    #[arg(long, value_enum, default_value_t = PaletteArg::Green)]
    palette: PaletteArg,
    /// Log CPU state for every instruction to ramiel.log
    #[arg(short, long)]
    debug: bool,
    /// Execute one instruction at a time (press Enter in the terminal to advance)
    #[arg(short, long)]
    step: bool,
    /// Run a boot ROM before the cartridge (DMG: 256 bytes, CGB: 2304 bytes)
    #[arg(short, long)]
    boot: Option<PathBuf>,
    /// Window scale factor (1, 2, 4 or 8)
    #[arg(long, default_value_t = 4)]
    scale: u8,
    /// Disable audio output
    #[arg(short, long)]
    mute: bool,
    /// Load a save state before starting
    #[arg(long, value_name = "FILE")]
    load_state: Option<PathBuf>,
    /// Run without a window for the given number of frames, then print serial output
    /// (useful for test ROMs such as Blargg's cpu_instrs)
    #[arg(long, value_name = "FRAMES")]
    headless: Option<u32>,
    /// Headless only: save the final frame as a PNG
    #[arg(long, value_name = "PNG")]
    screenshot: Option<PathBuf>,
    /// Headless only: scripted button taps, e.g. "120:start,200:a" (frame:button)
    #[arg(long, value_name = "SCRIPT")]
    input: Option<String>,
    /// Headless only: don't draw frames (faster; screenshots will be blank)
    #[arg(long)]
    no_render: bool,
    /// Headless only: print emulation speed
    #[arg(long)]
    bench: bool,
}

fn options(args: &Args, audio: bool, sample_rate: u32) -> Result<Options, String> {
    let boot_rom = match &args.boot {
        Some(p) => Some(std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    Ok(Options {
        model: match args.model {
            ModelArg::Auto => Model::Auto,
            ModelArg::Dmg => Model::Dmg,
            ModelArg::Cgb => Model::Cgb,
        },
        boot_rom,
        audio,
        sample_rate,
        render: true,
        dmg_palette: match args.palette {
            PaletteArg::Green => DmgPalette::Green,
            PaletteArg::Gray => DmgPalette::Gray,
        },
    })
}

fn create_emulator(args: &Args, audio: bool, sample_rate: u32) -> Result<Emulator, String> {
    let opts = options(args, audio, sample_rate)?;
    let mut emu = Emulator::from_file(&args.path, opts).map_err(|e| format!("{}: {e}", args.path.display()))?;
    emu.cpu_mut().debug_mode = args.debug;
    if let Some(state) = &args.load_state {
        emu.load_state_from_file(state).map_err(|e| format!("{}: {e}", state.display()))?;
    }
    Ok(emu)
}

fn main() {
    let args = Args::parse();
    let log_level = if args.debug { log::LevelFilter::Debug } else { log::LevelFilter::Info };
    let _ = simple_logging::log_to_file("ramiel.log", log_level);
    log::info!("Emulator Started");

    if let Some(frames) = args.headless {
        std::process::exit(match run_headless(&args, frames) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("{e}");
                2
            }
        });
    }
    if let Err(e) = run_window(&args) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn run_window(args: &Args) -> Result<(), String> {
    let audio = if args.mute { None } else { Audio::start() };
    let sample_rate = audio.as_ref().map_or(44100, |a| a.sample_rate);
    let mut emu = create_emulator(args, audio.is_some(), sample_rate)?;
    emu.set_serial_echo(true);
    emu.attach_save_file(args.path.with_extension("sav"), true).map_err(|e| e.to_string())?;
    let state_path = args.path.with_extension("state");

    let title = match emu.title() {
        "" => "Ramiel".to_string(),
        t => format!("Ramiel - {t}{}", if emu.is_cgb() { " (CGB)" } else { "" }),
    };
    let scale = match args.scale {
        1 => Scale::X1,
        2 => Scale::X2,
        8 => Scale::X8,
        _ => Scale::X4,
    };
    let mut window = Window::new(&title, SCREEN_WIDTH, SCREEN_HEIGHT, WindowOptions { scale, ..WindowOptions::default() })
        .map_err(|e| format!("Failed to open window: {e}"))?;
    window.set_target_fps(0); // we pace frames ourselves

    println!("Controls: arrows = D-pad, Z = A, X = B, Enter = Start, Backspace = Select");
    println!("          Tab (hold) = fast forward, P = pause, F5 = save state, F8 = load state");
    println!("          Q = toggle debug log, Esc = quit");

    let mut next_frame = Instant::now();
    let mut paused = false;

    while window.is_open() && !window.is_key_down(Key::Escape) {
        if window.is_key_pressed(Key::Q, KeyRepeat::No) {
            let cpu = emu.cpu_mut();
            cpu.debug_mode = !cpu.debug_mode;
            println!("Debug mode: {}", cpu.debug_mode);
        }
        if window.is_key_pressed(Key::P, KeyRepeat::No) {
            paused = !paused;
        }
        if window.is_key_pressed(Key::F5, KeyRepeat::No) {
            match emu.save_state_to_file(&state_path) {
                Ok(()) => println!("State saved to {}", state_path.display()),
                Err(e) => eprintln!("Save state failed: {e}"),
            }
        }
        if window.is_key_pressed(Key::F8, KeyRepeat::No) {
            match emu.load_state_from_file(&state_path) {
                Ok(()) => println!("State loaded from {}", state_path.display()),
                Err(e) => eprintln!("Load state failed: {e}"),
            }
        }
        emu.set_buttons(read_joypad(&window));

        if args.step {
            emu.step_instruction();
            window.update_with_buffer(emu.frame_buffer(), SCREEN_WIDTH, SCREEN_HEIGHT).unwrap();
            print!("PC={:04X} Press Enter to continue...", emu.cpu().pc);
            io::stdout().flush().unwrap();
            let mut input = String::new();
            io::stdin().read_line(&mut input).unwrap();
            continue;
        }

        let turbo = window.is_key_down(Key::Tab);
        if !paused {
            emu.run_frame();
        }

        let samples = emu.take_audio_samples();
        if let Some(audio) = &audio {
            if !turbo && !paused {
                audio.push(&samples);
            }
        }

        window.update_with_buffer(emu.frame_buffer(), SCREEN_WIDTH, SCREEN_HEIGHT).unwrap();

        // Flush battery saves every ~10 seconds
        if emu.frame_count() % 600 == 0 {
            if let Err(e) = emu.flush_save() {
                eprintln!("Saving failed: {e}");
            }
        }

        if !turbo {
            next_frame += FRAME_DURATION;
            let now = Instant::now();
            if next_frame > now {
                std::thread::sleep(next_frame - now);
            } else if now - next_frame > Duration::from_millis(100) {
                next_frame = now; // fell far behind; don't try to catch up
            }
        } else {
            next_frame = Instant::now();
        }
    }

    emu.flush_save().map_err(|e| e.to_string())
}

fn run_headless(args: &Args, frames: u32) -> Result<i32, String> {
    let mut emu = create_emulator(args, false, 44100)?;
    emu.set_render(!args.no_render);
    let taps = parse_input_script(args.input.as_deref().unwrap_or(""))?;

    let start = Instant::now();
    let mut finish_at = frames;
    let mut frame = 0;
    while frame < finish_at {
        // Each tap holds the button for 5 frames
        let state = taps
            .iter()
            .filter(|(at, _)| (*at..*at + 5).contains(&frame))
            .fold(0, |acc, (_, b)| acc | b.mask());
        emu.set_buttons(state);
        emu.run_frame();
        frame += 1;
        let out = emu.serial_output();
        // Test ROMs report via serial; give them a moment to finish printing
        if finish_at == frames && (out.contains("Passed") || out.contains("Failed")) {
            finish_at = (frame + 30).min(frames);
        }
    }
    let elapsed = start.elapsed();

    let out = emu.serial_output().to_string();
    if !out.is_empty() {
        println!("{out}");
    }
    if args.bench {
        let fps = frame as f64 / elapsed.as_secs_f64();
        eprintln!(
            "{frame} frames in {:.3} s: {:.0} fps ({:.1}x real time)",
            elapsed.as_secs_f64(),
            fps,
            fps / ramiel::FRAMES_PER_SECOND
        );
    }
    if let Some(path) = &args.screenshot {
        save_screenshot(&emu, path)?;
    }
    Ok(if out.contains("Failed") { 1 } else { 0 })
}

fn save_screenshot(emu: &Emulator, path: &Path) -> Result<(), String> {
    ramiel::screenshot::save_png(path, emu.frame_buffer(), SCREEN_WIDTH, SCREEN_HEIGHT)
        .map_err(|e| format!("Failed to write screenshot: {e}"))
}

fn parse_input_script(script: &str) -> Result<Vec<(u32, Button)>, String> {
    script
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|entry| {
            let (frame, button) = entry.split_once(':').ok_or(format!("expected frame:button, got '{entry}'"))?;
            let frame = frame.trim().parse::<u32>().map_err(|e| format!("'{frame}': {e}"))?;
            let button = Button::from_name(button).ok_or(format!("unknown button '{button}'"))?;
            Ok((frame, button))
        })
        .collect()
}

fn read_joypad(window: &Window) -> u8 {
    const KEYS: [(Key, Button); 8] = [
        (Key::Right, Button::Right),
        (Key::Left, Button::Left),
        (Key::Up, Button::Up),
        (Key::Down, Button::Down),
        (Key::Z, Button::A),
        (Key::X, Button::B),
        (Key::Backspace, Button::Select),
        (Key::Enter, Button::Start),
    ];
    let mut state = KEYS
        .iter()
        .filter(|(k, _)| window.is_key_down(*k))
        .fold(0, |acc, (_, b)| acc | b.mask());
    // Opposite directions can't be pressed together on real hardware
    if state & 0x03 == 0x03 {
        state &= !0x03;
    }
    if state & 0x0C == 0x0C {
        state &= !0x0C;
    }
    state
}

/// Audio output: the emulator pushes interleaved stereo samples into a queue
/// that the cpal callback drains.
struct Audio {
    _stream: cpal::Stream,
    queue: Arc<Mutex<VecDeque<f32>>>,
    sample_rate: u32,
}

impl Audio {
    fn start() -> Option<Audio> {
        let device = cpal::default_host().default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let queue = Arc::new(Mutex::new(VecDeque::new()));

        let stream = match format {
            cpal::SampleFormat::F32 => Self::build::<f32>(&device, &config, queue.clone()),
            cpal::SampleFormat::I16 => Self::build::<i16>(&device, &config, queue.clone()),
            cpal::SampleFormat::U16 => Self::build::<u16>(&device, &config, queue.clone()),
            other => {
                eprintln!("Unsupported audio sample format {:?}, audio disabled", other);
                return None;
            }
        };
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                eprintln!("Failed to open audio stream: {}, audio disabled", e);
                return None;
            }
        };
        if let Err(e) = stream.play() {
            eprintln!("Failed to start audio: {}, audio disabled", e);
            return None;
        }
        Some(Audio { _stream: stream, queue, sample_rate: config.sample_rate.0 })
    }

    fn build<T>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        queue: Arc<Mutex<VecDeque<f32>>>,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: cpal::SizedSample + cpal::FromSample<f32>,
    {
        let channels = config.channels as usize;
        let mut last = (0.0f32, 0.0f32);
        device.build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut queue = queue.lock().unwrap();
                for frame in data.chunks_mut(channels) {
                    if queue.len() >= 2 {
                        last = (queue.pop_front().unwrap(), queue.pop_front().unwrap());
                    }
                    let (l, r) = last;
                    match frame.len() {
                        1 => frame[0] = T::from_sample((l + r) * 0.5),
                        _ => {
                            frame[0] = T::from_sample(l);
                            frame[1] = T::from_sample(r);
                            for out in frame.iter_mut().skip(2) {
                                *out = T::from_sample(0.0);
                            }
                        }
                    }
                }
            },
            |err| eprintln!("Audio error: {}", err),
            None,
        )
    }

    fn push(&self, samples: &[f32]) {
        let mut queue = self.queue.lock().unwrap();
        queue.extend(samples.iter().copied());
        // Keep latency bounded (~120 ms max, trimmed back to ~60 ms)
        let max = self.sample_rate as usize / 4; // stereo samples => ~125 ms
        if queue.len() > max {
            let excess = queue.len() - max / 2;
            queue.drain(..excess & !1);
        }
    }
}
