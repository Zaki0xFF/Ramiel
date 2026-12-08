//! Python bindings: `import ramiel`.
//!
//! Long-running calls (`run_frames`, `step`) release the GIL, so several
//! emulators can run in parallel from Python threads.
use pyo3::exceptions::{PyIOError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use ramiel_core::{Button, DmgPalette, Emulator, Model, Options};
use std::path::PathBuf;

fn to_py_err(e: ramiel_core::Error) -> PyErr {
    match e {
        ramiel_core::Error::Io(e) => PyIOError::new_err(e.to_string()),
        other => PyValueError::new_err(other.to_string()),
    }
}

fn buttons_from_names(names: &[String]) -> PyResult<u8> {
    names.iter().try_fold(0u8, |mask, name| {
        Button::from_name(name)
            .map(|b| mask | b.mask())
            .ok_or_else(|| PyValueError::new_err(format!("unknown button '{name}'")))
    })
}

/// Accepts either a bitmask (int) or a list of button names.
fn parse_buttons(value: &Bound<'_, PyAny>) -> PyResult<u8> {
    if let Ok(mask) = value.extract::<u8>() {
        return Ok(mask);
    }
    let names: Vec<String> = value
        .extract()
        .map_err(|_| PyValueError::new_err("buttons must be an int mask or a list of names"))?;
    buttons_from_names(&names)
}

/// Opaque in-memory save state (see `GameBoy.snapshot()`).
#[pyclass(module = "ramiel", frozen)]
struct Snapshot {
    inner: ramiel_core::Snapshot,
}

/// A Game Boy / Game Boy Color.
///
/// Args:
///     rom: path to a ROM file, or the ROM contents as bytes
///     model: "auto" (CGB for CGB-capable carts), "dmg" or "cgb"
///     render: draw frames (disable for speed when you only read RAM)
///     audio: generate audio samples
///     sample_rate: audio sample rate in Hz
///     boot_rom: optional boot ROM (path or bytes)
///     palette: "green" or "gray" (DMG games)
#[pyclass(module = "ramiel")]
struct GameBoy {
    emu: Emulator,
}

fn read_bytes_or_path(value: &Bound<'_, PyAny>) -> PyResult<Vec<u8>> {
    if let Ok(bytes) = value.cast::<PyBytes>() {
        return Ok(bytes.as_bytes().to_vec());
    }
    let path: PathBuf = value.extract()?;
    std::fs::read(&path).map_err(|e| PyIOError::new_err(format!("{}: {e}", path.display())))
}

#[pymethods]
impl GameBoy {
    #[new]
    #[pyo3(signature = (rom, model = "auto", render = true, audio = false, sample_rate = 44100, boot_rom = None, palette = "green"))]
    fn new(
        rom: &Bound<'_, PyAny>,
        model: &str,
        render: bool,
        audio: bool,
        sample_rate: u32,
        boot_rom: Option<&Bound<'_, PyAny>>,
        palette: &str,
    ) -> PyResult<Self> {
        let model = match model.to_ascii_lowercase().as_str() {
            "auto" => Model::Auto,
            "dmg" | "gb" => Model::Dmg,
            "cgb" | "gbc" => Model::Cgb,
            other => return Err(PyValueError::new_err(format!("unknown model '{other}'"))),
        };
        let dmg_palette = match palette.to_ascii_lowercase().as_str() {
            "green" => DmgPalette::Green,
            "gray" | "grey" => DmgPalette::Gray,
            other => return Err(PyValueError::new_err(format!("unknown palette '{other}'"))),
        };
        let boot_rom = boot_rom.map(read_bytes_or_path).transpose()?;
        let options = Options { model, boot_rom, audio, sample_rate, render, dmg_palette };
        let emu = Emulator::new(read_bytes_or_path(rom)?, options).map_err(to_py_err)?;
        Ok(GameBoy { emu })
    }

    /// Runs `frames` frames (releases the GIL).
    #[pyo3(signature = (frames = 1))]
    fn run_frames(&mut self, py: Python<'_>, frames: u32) {
        let emu = &mut self.emu;
        py.detach(|| emu.run_frames(frames));
    }

    /// Holds `buttons` (int mask or list of names) for `frames` frames.
    /// Typical agent loop: `gb.step(action, frames=4)` (frame skip).
    #[pyo3(signature = (buttons, frames = 1))]
    fn step(&mut self, py: Python<'_>, buttons: &Bound<'_, PyAny>, frames: u32) -> PyResult<()> {
        let mask = parse_buttons(buttons)?;
        let emu = &mut self.emu;
        emu.set_buttons(mask);
        py.detach(|| emu.run_frames(frames));
        Ok(())
    }

    /// Runs at least `cycles` T-cycles (4194304 per second).
    fn run_cycles(&mut self, py: Python<'_>, cycles: u64) {
        let emu = &mut self.emu;
        py.detach(|| emu.run_cycles(cycles));
    }

    /// Sets pressed buttons (int mask or list of names such as ["right", "a"]).
    fn set_buttons(&mut self, buttons: &Bound<'_, PyAny>) -> PyResult<()> {
        self.emu.set_buttons(parse_buttons(buttons)?);
        Ok(())
    }

    #[getter]
    fn buttons(&self) -> u8 {
        self.emu.buttons()
    }

    /// Current frame as RGB bytes (144 rows x 160 columns x 3).
    fn screen<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.emu.frame_rgb())
    }

    /// Current frame as 8-bit luminance, optionally downscaled by averaging
    /// `downscale` x `downscale` blocks (e.g. 4 -> 40x36).
    #[pyo3(signature = (downscale = 1))]
    fn screen_gray<'py>(&self, py: Python<'py>, downscale: usize) -> Bound<'py, PyBytes> {
        let (pixels, _, _) = self.emu.frame_gray_scaled(downscale);
        PyBytes::new(py, &pixels)
    }

    /// Saves the current frame as a PNG file.
    fn save_screenshot(&self, path: PathBuf) -> PyResult<()> {
        ramiel_core::screenshot::save_png(
            &path,
            self.emu.frame_buffer(),
            ramiel_core::SCREEN_WIDTH,
            ramiel_core::SCREEN_HEIGHT,
        )
        .map_err(|e| PyIOError::new_err(e.to_string()))
    }

    /// Reads a byte as the CPU sees it.
    fn read(&self, address: u16) -> u8 {
        self.emu.read(address)
    }

    /// Reads a little-endian 16-bit value.
    fn read_u16(&self, address: u16) -> u16 {
        self.emu.read_u16(address)
    }

    fn read_range<'py>(&self, py: Python<'py>, address: u16, length: usize) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.emu.read_range(address, length))
    }

    fn write(&mut self, address: u16, value: u8) {
        self.emu.write(address, value);
    }

    /// All work RAM (bank 0 first).
    fn wram<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.emu.wram())
    }

    fn hram<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.emu.hram())
    }

    #[pyo3(signature = (bank = 0))]
    fn vram<'py>(&self, py: Python<'py>, bank: usize) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.emu.vram(bank))
    }

    fn oam<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.emu.oam())
    }

    fn cart_ram<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, self.emu.cart_ram())
    }

    /// Full machine state as bytes (can be written to disk).
    fn save_state<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        PyBytes::new(py, &self.emu.save_state())
    }

    fn load_state(&mut self, data: &[u8]) -> PyResult<()> {
        self.emu.load_state(data).map_err(to_py_err)
    }

    /// Fast in-memory save state.
    fn snapshot(&self) -> Snapshot {
        Snapshot { inner: self.emu.snapshot() }
    }

    fn restore(&mut self, snapshot: &Snapshot) {
        self.emu.restore(&snapshot.inner);
    }

    /// Independent copy of this emulator (same state).
    fn copy(&self) -> GameBoy {
        GameBoy { emu: self.emu.clone() }
    }

    fn __copy__(&self) -> GameBoy {
        self.copy()
    }

    fn __deepcopy__(&self, _memo: &Bound<'_, PyAny>) -> GameBoy {
        self.copy()
    }

    /// Interleaved stereo float samples since the last call (needs audio=True).
    fn audio_samples(&mut self) -> Vec<f32> {
        self.emu.take_audio_samples()
    }

    fn set_render(&mut self, render: bool) {
        self.emu.set_render(render);
    }

    fn set_audio(&mut self, audio: bool) {
        self.emu.set_audio(audio);
    }

    /// MBC7 accelerometer, in g.
    fn set_tilt(&mut self, x: f32, y: f32) {
        self.emu.set_tilt(x, y);
    }

    /// Game Boy Camera image: 128*112 luminance bytes.
    fn set_camera_image(&mut self, image: &[u8]) {
        self.emu.set_camera_image(image);
    }

    #[getter]
    fn title(&self) -> String {
        self.emu.title().to_string()
    }

    #[getter]
    fn is_cgb(&self) -> bool {
        self.emu.is_cgb()
    }

    #[getter]
    fn mapper(&self) -> String {
        format!("{:?}", self.emu.mapper())
    }

    #[getter]
    fn frame_count(&self) -> u64 {
        self.emu.frame_count()
    }

    #[getter]
    fn total_cycles(&self) -> u64 {
        self.emu.total_cycles()
    }

    #[getter]
    fn serial_output(&self) -> String {
        self.emu.serial_output().to_string()
    }

    #[getter]
    fn rumble(&self) -> bool {
        self.emu.rumble()
    }

    #[getter]
    fn sample_rate(&self) -> u32 {
        self.emu.sample_rate()
    }

    fn __repr__(&self) -> String {
        format!(
            "GameBoy(title={:?}, cgb={}, mapper={:?}, frame={})",
            self.emu.title(),
            self.emu.is_cgb(),
            self.emu.mapper(),
            self.emu.frame_count()
        )
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<GameBoy>()?;
    m.add_class::<Snapshot>()?;
    m.add("SCREEN_WIDTH", ramiel_core::SCREEN_WIDTH)?;
    m.add("SCREEN_HEIGHT", ramiel_core::SCREEN_HEIGHT)?;
    m.add("FRAMES_PER_SECOND", ramiel_core::FRAMES_PER_SECOND)?;
    for b in Button::ALL {
        m.add(format!("BUTTON_{}", b.name().to_ascii_uppercase()), b.mask())?;
    }
    Ok(())
}
