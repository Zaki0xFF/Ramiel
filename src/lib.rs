//! Ramiel - a Game Boy / Game Boy Color emulator.
//!
//! The [`Emulator`] type is the public entry point. It runs headless (no window,
//! no audio device), is deterministic, `Send` and cheap to snapshot, so many
//! instances can be driven in parallel, e.g. for evolving agents with NEAT.
pub mod apu;
pub mod cartridge;
pub mod cpu;
mod emulator;
pub mod gpu;
pub mod instructions;
pub mod registers;
pub mod screenshot;
mod unit_tests;

pub use cartridge::{CartHeader, MapperKind};
pub use emulator::*;
pub use gpu::{DmgPalette, SCREEN_HEIGHT, SCREEN_WIDTH};
