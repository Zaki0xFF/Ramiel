"""Gym-style environment wrapper around :class:`ramiel.GameBoy`.

No third-party dependencies. Observations are ``bytes`` unless numpy is
installed and ``numpy=True`` is passed, in which case they are uint8 arrays.

Example::

    from ramiel import GameBoyEnv

    env = GameBoyEnv(
        "roms/game.gb",
        actions=[[], ["right"], ["right", "a"], ["left"]],
        score_fn=lambda gb: gb.read(0xC0AB),       # reward = change in score
        done_fn=lambda gb: gb.read(0xDA15) == 0,
        warmup=[(["start"], 10), ([], 120)],   # get past the title screen
    )
    obs = env.reset()
    obs, reward, done, info = env.step(1)
"""
from __future__ import annotations

from typing import Callable, Optional, Sequence, Tuple, Union

from ._native import GameBoy, Snapshot

Action = Union[int, Sequence[str]]


class GameBoyEnv:
    """Reset/step wrapper with frame skip and snapshot-based resets.

    Args:
        rom: path or bytes of the ROM.
        actions: discrete action set; each entry is a list of button names (or an
            int mask). ``step(i)`` holds ``actions[i]``. Defaults to every single
            button plus "no-op".
        frame_skip: frames to hold each action for.
        observation: "gray" (luminance), "rgb" or "ram" (all work RAM).
        downscale: block-average factor for "gray" observations (1, 2, 4, 8 ...).
        score_fn: ``f(gb) -> float``, e.g. level progress read from RAM. The
            reward of a step is the change in score during that step.
        done_fn: ``f(gb) -> bool``.
        max_steps: episode length limit.
        warmup: list of ``(buttons, frames)`` executed once to reach the starting
            point; the resulting state is what every ``reset()`` returns to.
        start_state: bytes from ``GameBoy.save_state()`` to start from instead.
        numpy: return numpy arrays instead of bytes.
        **gameboy_kwargs: forwarded to :class:`GameBoy` (model, render, ...).
    """

    def __init__(
        self,
        rom,
        actions: Optional[Sequence[Action]] = None,
        frame_skip: int = 4,
        observation: str = "gray",
        downscale: int = 4,
        score_fn: Optional[Callable[[GameBoy], float]] = None,
        done_fn: Optional[Callable[[GameBoy], bool]] = None,
        max_steps: Optional[int] = None,
        warmup: Sequence[Tuple[Action, int]] = (),
        start_state: Optional[bytes] = None,
        numpy: bool = False,
        **gameboy_kwargs,
    ):
        if observation not in ("gray", "rgb", "ram"):
            raise ValueError("observation must be 'gray', 'rgb' or 'ram'")
        if observation == "ram":
            gameboy_kwargs.setdefault("render", False)
        self.gb = GameBoy(rom, **gameboy_kwargs)
        self.actions = list(actions) if actions is not None else [
            [], ["right"], ["left"], ["up"], ["down"], ["a"], ["b"], ["start"], ["select"]
        ]
        self.frame_skip = frame_skip
        self.observation_kind = observation
        self.downscale = downscale
        self.score_fn = score_fn
        self.done_fn = done_fn
        self.max_steps = max_steps
        self.numpy = numpy
        if numpy:
            import numpy as np  # noqa: F401  (fail early if missing)

        if start_state is not None:
            self.gb.load_state(start_state)
        for buttons, frames in warmup:
            self.gb.step(buttons, frames)
        self.gb.set_buttons(0)
        self._start: Snapshot = self.gb.snapshot()
        self.steps = 0
        self.score = self._score()

    @property
    def action_count(self) -> int:
        return len(self.actions)

    @property
    def observation_shape(self) -> Tuple[int, ...]:
        if self.observation_kind == "gray":
            return (144 // self.downscale, 160 // self.downscale)
        if self.observation_kind == "rgb":
            return (144, 160, 3)
        return (len(self.gb.wram()),)

    def observation(self):
        if self.observation_kind == "gray":
            data = self.gb.screen_gray(self.downscale)
        elif self.observation_kind == "rgb":
            data = self.gb.screen()
        else:
            data = self.gb.wram()
        if self.numpy:
            import numpy as np

            return np.frombuffer(data, dtype=np.uint8).reshape(self.observation_shape)
        return data

    def _score(self) -> float:
        return float(self.score_fn(self.gb)) if self.score_fn else 0.0

    def reset(self):
        self.gb.restore(self._start)
        self.steps = 0
        self.score = self._score()
        return self.observation()

    def set_start_here(self):
        """Makes the current state the new reset point."""
        self._start = self.gb.snapshot()

    def step(self, action: Action):
        buttons = self.actions[action] if isinstance(action, int) else action
        self.gb.step(buttons, self.frame_skip)
        self.steps += 1
        score = self._score()
        reward, self.score = score - self.score, score
        done = bool(self.done_fn(self.gb)) if self.done_fn else False
        if self.max_steps is not None and self.steps >= self.max_steps:
            done = True
        info = {"frame": self.gb.frame_count, "steps": self.steps, "score": self.score}
        return self.observation(), reward, done, info
