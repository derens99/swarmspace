"""Resume a local comparison without overwriting or re-running existing trials."""
import argparse
import fcntl
from pathlib import Path
import time

from provider_backlog import CELLS, grade, trial
from provider_dashboard import render, snapshot, save


def pending(root, cells, rounds):
    for rep in rounds:
        for cell in cells if rep == 1 else reversed(cells):
            folder = root / f"{rep}-{cell}"
            if (folder / "results.json").exists():
                continue
            if not folder.exists():
                yield "new", folder, cell
            elif (folder / "frozen.json").is_file() and not (folder / "submission").exists():
                yield "grade", folder, cell
            else:
                yield "busy", folder, cell


def export(root, target):
    data = snapshot(root)
    target.mkdir(parents=True, exist_ok=True)
    save(target / "results.json", data)
    tmp = target / ".dashboard.html.tmp"
    tmp.write_text(render(data))
    tmp.replace(target / "dashboard.html")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--cells", nargs="+", choices=CELLS, default=CELLS)
    parser.add_argument("--round", type=int, choices=(1, 2))
    parser.add_argument("--controls", type=Path)
    parser.add_argument("--export", type=Path)
    parser.add_argument("--source", type=Path)
    parser.add_argument("--swarm", type=Path)
    actions = parser.add_mutually_exclusive_group()
    actions.add_argument("--run-missing", action="store_true", help="launch workers for new trials")
    actions.add_argument("--watch", action="store_true", help="grade newly frozen trials, never start models")
    args = parser.parse_args()
    if args.run_missing and not (args.source and args.swarm):
        parser.error("--run-missing requires --source and --swarm")
    if args.watch and not args.controls:
        parser.error("--watch requires --controls")
    root = args.root.resolve()
    rounds = [args.round] if args.round else (1, 2)
    cells = list(dict.fromkeys(args.cells))
    if not (args.run_missing or args.watch):
        for state, folder, _ in pending(root, cells, rounds):
            print(state, folder.name)
        return
    root.mkdir(mode=0o700, exist_ok=True)
    with (root / ".comparison.lock").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            parser.error(f"another comparison is active in {root}")
        while True:
            outstanding = list(pending(root, cells, rounds))
            if not outstanding:
                break
            for state, folder, cell in outstanding:
                if state == "new" and args.run_missing:
                    print("Starting", folder.name, flush=True)
                    trial(folder, args.source.resolve(), args.swarm.resolve(), cell)
                    state = "grade"
                if state == "grade" and args.controls:
                    print("Grading", folder.name, flush=True)
                    grade(folder, args.controls.resolve())
                    if args.export:
                        export(root, args.export)
                elif state == "busy" and not args.watch:
                    print("Kept existing directory", folder.name, flush=True)
            if not args.watch:
                break
            if all(state != "grade" for state, _, _ in outstanding):
                time.sleep(5)
        if args.export:
            export(root, args.export)


if __name__ == "__main__":
    main()
