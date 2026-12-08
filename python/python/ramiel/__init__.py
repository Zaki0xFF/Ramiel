"""Ramiel: headless Game Boy / Game Boy Color emulator for AI experiments.

Quick start::

    import ramiel
    gb = ramiel.GameBoy("roms/Tetris.gb", render=True)
    gb.run_frames(120)
    gb.step(["start"], frames=5)
    pixels = gb.screen_gray(downscale=4)   # 40x36 bytes
    lives = gb.read(0xDA15)

See ``GameBoyEnv`` for a reset/step style wrapper.
"""
from ._native import (  # noqa: F401
    BUTTON_A,
    BUTTON_B,
    BUTTON_DOWN,
    BUTTON_LEFT,
    BUTTON_RIGHT,
    BUTTON_SELECT,
    BUTTON_START,
    BUTTON_UP,
    FRAMES_PER_SECOND,
    SCREEN_HEIGHT,
    SCREEN_WIDTH,
    GameBoy,
    Snapshot,
)
from .env import GameBoyEnv  # noqa: F401

__all__ = [
    "GameBoy",
    "GameBoyEnv",
    "Snapshot",
    "SCREEN_WIDTH",
    "SCREEN_HEIGHT",
    "FRAMES_PER_SECOND",
    "BUTTON_RIGHT",
    "BUTTON_LEFT",
    "BUTTON_UP",
    "BUTTON_DOWN",
    "BUTTON_A",
    "BUTTON_B",
    "BUTTON_SELECT",
    "BUTTON_START",
]
