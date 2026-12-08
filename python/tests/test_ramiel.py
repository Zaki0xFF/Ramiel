"""Tests for the Python bindings. Run: python -m unittest discover python/tests"""
import threading
import unittest

import ramiel


def synthetic_rom(cgb=False):
    rom = bytearray(0x8000)
    rom[0x100:0x104] = bytes([0x00, 0xC3, 0x50, 0x01])  # JP 0x0150
    rom[0x134:0x138] = b"TEST"
    rom[0x143] = 0x80 if cgb else 0x00
    # Mixes D-pad state into WRAM forever (see tests/emulator.rs)
    program = [0x3E, 0x20, 0xE0, 0x00, 0xF0, 0x00, 0x21, 0x00, 0xC0, 0x86, 0x77, 0x23, 0x34, 0x18, 0xF5]
    rom[0x150:0x150 + len(program)] = bytes(program)
    return bytes(rom)


def play(gb, frames):
    for f in range(frames):
        gb.step(["right"] if f % 3 else ["down", "left"], 1)


class GameBoyTests(unittest.TestCase):
    def test_basic_api(self):
        gb = ramiel.GameBoy(synthetic_rom())
        self.assertEqual(gb.title, "TEST")
        self.assertFalse(gb.is_cgb)
        gb.run_frames(10)
        self.assertEqual(gb.frame_count, 10)
        self.assertEqual(len(gb.screen()), 160 * 144 * 3)
        self.assertEqual(len(gb.screen_gray()), 160 * 144)
        self.assertEqual(len(gb.screen_gray(4)), 40 * 36)
        self.assertEqual(len(gb.wram()), 0x2000)
        gb.write(0xC100, 0x42)
        self.assertEqual(gb.read(0xC100), 0x42)
        self.assertEqual(gb.read_range(0xC100, 2)[0], 0x42)

    def test_cgb_model(self):
        self.assertTrue(ramiel.GameBoy(synthetic_rom(cgb=True)).is_cgb)
        self.assertFalse(ramiel.GameBoy(synthetic_rom(cgb=True), model="dmg").is_cgb)

    def test_buttons(self):
        gb = ramiel.GameBoy(synthetic_rom())
        gb.set_buttons(["right", "a"])
        self.assertEqual(gb.buttons, ramiel.BUTTON_RIGHT | ramiel.BUTTON_A)
        gb.set_buttons(ramiel.BUTTON_START)
        self.assertEqual(gb.buttons, ramiel.BUTTON_START)
        with self.assertRaises(ValueError):
            gb.set_buttons(["jump"])

    def test_determinism_and_snapshots(self):
        a, b = ramiel.GameBoy(synthetic_rom()), ramiel.GameBoy(synthetic_rom())
        play(a, 50)
        play(b, 50)
        self.assertEqual(a.wram(), b.wram())

        snap = a.snapshot()
        play(a, 30)
        expected = a.wram()
        a.restore(snap)
        play(a, 30)
        self.assertEqual(a.wram(), expected)

    def test_save_state_bytes(self):
        gb = ramiel.GameBoy(synthetic_rom())
        play(gb, 20)
        state = gb.save_state()
        play(gb, 20)
        expected = gb.wram()
        other = ramiel.GameBoy(synthetic_rom())
        other.load_state(state)
        play(other, 20)
        self.assertEqual(other.wram(), expected)
        with self.assertRaises(ValueError):
            other.load_state(b"nope")

    def test_copy_is_independent(self):
        gb = ramiel.GameBoy(synthetic_rom())
        play(gb, 10)
        clone = gb.copy()
        play(gb, 10)
        self.assertNotEqual(clone.frame_count, gb.frame_count)

    def test_threads_run_in_parallel_and_agree(self):
        results = [None] * 4

        def worker(i):
            gb = ramiel.GameBoy(synthetic_rom(), render=False)
            play(gb, 60)
            results[i] = gb.wram()

        threads = [threading.Thread(target=worker, args=(i,)) for i in range(4)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertTrue(all(r == results[0] for r in results))

    def test_env_wrapper(self):
        env = ramiel.GameBoyEnv(
            synthetic_rom(),
            actions=[[], ["right"], ["left"]],
            frame_skip=2,
            score_fn=lambda gb: gb.read(0xC001),
            done_fn=lambda gb: False,
            max_steps=5,
            warmup=[([], 3)],
        )
        obs = env.reset()
        self.assertEqual(len(obs), 40 * 36)
        done, steps = False, 0
        while not done:
            obs, reward, done, info = env.step(1)
            steps += 1
        self.assertEqual(steps, 5)
        first = env.reset()
        self.assertEqual(first, env.observation())
        self.assertEqual(env.gb.frame_count, 3)


if __name__ == "__main__":
    unittest.main()
