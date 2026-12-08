"""Measures emulation throughput (frames per second) for a ROM.

    python examples/benchmark.py "roms/Super Mario Land (World).gb" --frames 3000

Reports single-instance speed with and without rendering, and total throughput
with several emulators running in parallel threads (the GIL is released while
frames run).
"""
import argparse
import os
import threading
import time

import ramiel


def run(rom, frames, render, results, index):
    gb = ramiel.GameBoy(rom, render=render)
    start = time.perf_counter()
    gb.run_frames(frames)
    results[index] = frames / (time.perf_counter() - start)


def measure(rom, frames, render, threads):
    results = [0.0] * threads
    workers = [threading.Thread(target=run, args=(rom, frames, render, results, i)) for i in range(threads)]
    for w in workers:
        w.start()
    for w in workers:
        w.join()
    return sum(results)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("rom")
    parser.add_argument("--frames", type=int, default=3000)
    parser.add_argument("--threads", type=int, default=os.cpu_count())
    args = parser.parse_args()
    rom = open(args.rom, "rb").read()
    realtime = ramiel.FRAMES_PER_SECOND

    print(f"{'setup':<32}{'fps':>10}{'x realtime':>12}")
    for render in (True, False):
        for threads in sorted({1, args.threads}):
            fps = measure(rom, args.frames, render, threads)
            label = f"{threads} thread(s), render={'on' if render else 'off'}"
            print(f"{label:<32}{fps:>10.0f}{fps / realtime:>12.1f}")


if __name__ == "__main__":
    main()
