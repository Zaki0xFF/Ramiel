"""Evolve a Super Mario Land player with NEAT (neat-python >= 2.0).

    python examples/neat/neat_mario.py train --rom "roms/Super Mario Land (World).gb" --generations 50
    python examples/neat/neat_mario.py replay --rom "roms/Super Mario Land (World).gb" --genome best_genome.pkl

How it works
  * Every genome starts from the same in-memory snapshot taken at the start of
    level 1-1, so evaluations are deterministic and comparable.
  * Input: the screen averaged down to 20x18 gray pixels (360 values in 0..1).
  * Output: 4 neurons -> Right, Left, A (jump), B (run); pressed when > 0.5.
  * Fitness: how far the level scrolled + Mario's x position on screen.
  * An episode ends on losing a life, getting stuck, or after MAX_STEPS.
  * Genomes are evaluated in parallel processes, each with its own emulator.

RAM addresses used (found experimentally with this emulator):
  0xFFA4  horizontal scroll position (low byte, only moves forward)
  0xC202  Mario's x position on screen
  0xDA15  lives
To adapt this to another game, change `make_start_state`, `progress` and `is_dead`.
"""
import argparse
import os
import pickle
import sys

import neat
import ramiel

FRAME_SKIP = 4        # hold each decision for 4 frames (~15 decisions per second)
DOWNSCALE = 8         # 160x144 -> 20x18
MAX_STEPS = 1500      # ~100 seconds of game time
STUCK_STEPS = 60      # stop if no progress for ~4 seconds
BUTTONS = ["right", "left", "a", "b"]

ADDR_SCROLL = 0xFFA4
ADDR_MARIO_X = 0xC202
ADDR_LIVES = 0xDA15


def make_start_state(rom_path):
    """Boots the game, presses Start and returns a snapshot at the start of 1-1."""
    gb = ramiel.GameBoy(rom_path, palette="gray")
    gb.run_frames(300)
    gb.step(["start"], 5)
    gb.step([], 200)
    return gb


class Episode:
    """Tracks progress of one run (the scroll register wraps every 256 pixels)."""

    def __init__(self, gb):
        self.gb = gb
        self.scroll_total = 0
        self.last_scroll = gb.read(ADDR_SCROLL)
        self.start_lives = gb.read(ADDR_LIVES)

    def update(self):
        scroll = self.gb.read(ADDR_SCROLL)
        delta = (scroll - self.last_scroll) & 0xFF
        if delta < 128:  # ignore resets on death/level change
            self.scroll_total += delta
        self.last_scroll = scroll

    def progress(self):
        return self.scroll_total + self.gb.read(ADDR_MARIO_X)

    def is_dead(self):
        return self.gb.read(ADDR_LIVES) < self.start_lives


def observation(gb):
    return [p / 255.0 for p in gb.screen_gray(DOWNSCALE)]


def play(gb, net, record_dir=None):
    episode = Episode(gb)
    best, best_step = 0, 0
    for step in range(MAX_STEPS):
        out = net.activate(observation(gb))
        gb.step([b for b, v in zip(BUTTONS, out) if v > 0.5], FRAME_SKIP)
        episode.update()
        if record_dir and step % 5 == 0:
            gb.save_screenshot(os.path.join(record_dir, f"step_{step:05d}.png"))
        progress = episode.progress()
        if progress > best:
            best, best_step = progress, step
        if episode.is_dead() or step - best_step > STUCK_STEPS:
            break
    return best


# ---- worker process state ----------------------------------------------------

_gb = None
_start = None


def init_worker(rom_path):
    global _gb, _start
    _gb = make_start_state(rom_path)
    _start = _gb.snapshot()


def eval_genome(genome, config):
    _gb.restore(_start)
    net = neat.nn.FeedForwardNetwork.create(genome, config)
    return float(play(_gb, net))


def train(args):
    config = neat.Config(
        neat.DefaultGenome,
        neat.DefaultReproduction,
        neat.DefaultSpeciesSet,
        neat.DefaultStagnation,
        args.config,
    )
    population = neat.Population(config, seed=args.seed)
    population.add_reporter(neat.StdOutReporter(True))
    stats = neat.StatisticsReporter()
    population.add_reporter(stats)
    population.add_reporter(neat.Checkpointer(10, filename_prefix=os.path.join(args.out, "neat-checkpoint-")))

    workers = args.workers or os.cpu_count()
    with neat.ParallelEvaluator(workers, eval_genome, initializer=init_worker, initargs=(args.rom,)) as evaluator:
        winner = population.run(evaluator.evaluate, args.generations)

    path = os.path.join(args.out, "best_genome.pkl")
    with open(path, "wb") as f:
        pickle.dump(winner, f)
    with open(os.path.join(args.out, "fitness_history.csv"), "w") as f:
        f.write("generation,best,mean\n")
        for i, (best, mean) in enumerate(zip(stats.get_fitness_stat(max), stats.get_fitness_mean())):
            f.write(f"{i},{best},{mean}\n")
    print(f"best fitness {winner.fitness}, saved to {path}")


def replay(args):
    config = neat.Config(
        neat.DefaultGenome,
        neat.DefaultReproduction,
        neat.DefaultSpeciesSet,
        neat.DefaultStagnation,
        args.config,
    )
    with open(args.genome, "rb") as f:
        genome = pickle.load(f)
    gb = make_start_state(args.rom)
    os.makedirs(args.frames, exist_ok=True)
    net = neat.nn.FeedForwardNetwork.create(genome, config)
    fitness = play(gb, net, record_dir=args.frames)
    print(f"fitness {fitness}; frames written to {args.frames}")


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("mode", choices=["train", "replay"])
    parser.add_argument("--rom", required=True)
    parser.add_argument("--config", default=os.path.join(here, "neat_config.ini"))
    parser.add_argument("--generations", type=int, default=50)
    parser.add_argument("--workers", type=int, default=0, help="worker processes (default: all cores)")
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--out", default=".")
    parser.add_argument("--genome", default="best_genome.pkl")
    parser.add_argument("--frames", default="replay_frames")
    args = parser.parse_args()
    if args.mode == "train":
        os.makedirs(args.out, exist_ok=True)
        train(args)
    else:
        replay(args)


if __name__ == "__main__":
    sys.exit(main())
