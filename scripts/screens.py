#!/usr/bin/env python3
"""Draws both apps' screens, and compares the pictures of two versions.

    scripts/screens.py take <directory>              every screen of both apps, as the code is now
    scripts/screens.py compare <before> <after>      what differs, with both and where, as pictures

Take the pictures before a change and after it: what isn't meant to look different has to come out
the same, and what is can be shown.

- **What the scenarios show** (protocol/scenarios): the session, or the list, after every step. The apps'
  unit tests draw it (ScreensTests.swift, ScreensTest.kt), Android's without an emulator, and in a
  minute or two.
- **What is opened by tapping:** sheets, menus, settings. Android's are drawn with the others. The
  iPhone's are walked through in simulators made for it (ios/DenreiScreens), which takes a quarter of
  an hour: only with `--taps`. About one in four of those differs each time, by the clock, the
  cursor or where a scroll stopped: look at them.

`--look` is the language and the look: `en` or `ja`, then `light`, `dark` or `large` (a large text
size). But for those, times are fixed, or long ago, so that they read the same each time. What someone
couldn't see doesn't count: an edge a little lighter, a text shifted by half a point. The background
in a slightly other color does.

Needs what scripts/scenarios.py does.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SIMULATORS = 3


def run(name, command, cwd, env=None):
    done = subprocess.run(command, cwd=cwd, env={**os.environ, **(env or {})}, stdin=subprocess.DEVNULL, capture_output=True, text=True)
    if done.returncode != 0:
        lines = [l for l in (done.stdout + done.stderr).splitlines() if any(w in l for w in ("error:", "e: ", "✘", "Error:", "FAILED"))]
        sys.exit("\n".join([f"{name} didn't draw them:"] + (lines or (done.stdout + done.stderr).splitlines())[-20:]))


def language(look):
    return ["-testLanguage", "ja", "-testRegion", "JP"] if look.startswith("ja") else []


def take_ios(out, look, simulator):
    run("The iPhone's app", [
        "xcodebuild", "-project", "Denrei.xcodeproj", "-scheme", "Denrei", "-destination", f"platform=iOS Simulator,name={simulator}",
        "-derivedDataPath", "build/dd-test", "-only-testing:DenreiTests/ScreensTests", *language(look), "test",
    ], ROOT / "ios", {"TEST_RUNNER_DENREI_PICTURES": str(out), "TEST_RUNNER_DENREI_LOOK": look})


def take_android(out, look):
    run("Android's app", ["./gradlew", ":app:testDebugUnitTest", "--tests", "*ScreensTest*"], ROOT / "android",
        {"DENREI_PICTURES": str(out), "DENREI_LOOK": look})


def take_taps(out, look, simulator):
    """The iPhone's UI tests, shared among simulators of their own."""
    xcodebuild = ["xcodebuild", "-project", "Denrei.xcodeproj", "-scheme", "DenreiScreens", "-derivedDataPath", "build/dd-screens"]
    run("The iPhone's app", [*xcodebuild, "-destination", f"platform=iOS Simulator,name={simulator}", "build-for-testing"], ROOT / "ios")
    tests = re.findall(r"func (test\w+)\(", (ROOT / "ios" / "DenreiScreens" / "Screens.swift").read_text())
    devices = []
    try:
        for n in range(SIMULATORS):
            made = subprocess.run(["xcrun", "simctl", "create", f"denrei-screens-{n + 1}", simulator], capture_output=True, text=True, check=True)
            devices.append(made.stdout.strip())
        for device in devices:
            subprocess.run(["xcrun", "simctl", "bootstatus", device, "-b"], stdout=subprocess.DEVNULL, check=True)
            subprocess.run(["xcrun", "simctl", "ui", device, "appearance", "dark" if "dark" in look else "light"], check=True)
            # The same clock and battery on every picture.
            subprocess.run(["xcrun", "simctl", "status_bar", device, "override", "--time", "9:41", "--batteryState", "charged",
                            "--batteryLevel", "100", "--wifiBars", "3"], check=True)

        def walk(n):
            run("The iPhone's app", [*xcodebuild, "-destination", f"platform=iOS Simulator,id={devices[n]}", "test-without-building",
                                     *(f"-only-testing:DenreiScreens/Screens/{test}" for test in tests[n::SIMULATORS])],
                ROOT / "ios", {"TEST_RUNNER_DENREI_SHOTS": str(out), "TEST_RUNNER_DENREI_LOOK": look})

        with ThreadPoolExecutor() as pool:
            list(pool.map(walk, range(SIMULATORS)))
    finally:
        for device in devices:
            if subprocess.run(["xcrun", "simctl", "delete", device]).returncode != 0:
                print(f"The simulator {device} is still there.", file=sys.stderr)


def take(args):
    out = args.directory.resolve()
    parts = {name: out / name for name in ("iPhone", "iPhone-taps", "Android")}
    if args.app == "Android" or not args.taps:
        del parts["iPhone-taps"]
    if args.app != "both":
        parts = {name: part for name, part in parts.items() if name.startswith(args.app)}
    for part in parts.values():
        part.mkdir(parents=True, exist_ok=True)
        if any(part.glob("*.png")):
            sys.exit(f"{part} has pictures already.")
    if any(name.startswith("iPhone") for name in parts):
        subprocess.run(["xcodegen", "generate", "-q"], cwd=ROOT / "ios", check=True)
    with ThreadPoolExecutor() as pool:
        doing = []
        if "iPhone" in parts:
            doing.append(pool.submit(take_ios, parts["iPhone"], args.look, args.simulator))
        if "Android" in parts:
            doing.append(pool.submit(take_android, parts["Android"], args.look))
        if "iPhone-taps" in parts:
            doing.append(pool.submit(take_taps, parts["iPhone-taps"], args.look, args.simulator))
        for one in doing:
            one.result()
    for name, part in parts.items():
        print(f"{name}: {len(list(part.glob('*.png')))} pictures")


def compare(args):
    before, after = ({d.name for d in directory.iterdir() if d.is_dir()} for directory in (args.before, args.after))
    if before != after or not before:
        sys.exit(f"Not the same ones: {', '.join(sorted(before)) or 'none'} before, {', '.join(sorted(after)) or 'none'} after.")
    out = args.out or Path(tempfile.mkdtemp(prefix="denrei-screens-"))
    if args.out and args.out.exists() and any(args.out.iterdir()):
        sys.exit(f"{args.out} isn't empty.")
    differ = False
    with tempfile.TemporaryDirectory() as temp:
        tool = Path(temp) / "compare-pictures"
        subprocess.run(["swiftc", "-O", "-swift-version", "6", "-o", tool, ROOT / "scripts" / "compare-pictures.swift"], check=True)
        for name in sorted(before):
            (out / name).mkdir(parents=True, exist_ok=True)
            print(f"{name}:", flush=True)
            differ |= subprocess.run([tool, args.before / name, args.after / name, out / name]).returncode != 0
    if differ:
        sys.exit(f"Before, after and where they differ: {out}")
    shutil.rmtree(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    t = commands.add_parser("take")
    t.add_argument("directory", type=Path)
    t.add_argument("--app", choices=["both", "iPhone", "Android"], default="both")
    t.add_argument("--look", default="en-light", help="en or ja, and light, dark or large: ja-dark")
    t.add_argument("--taps", action="store_true", help="also what the iPhone's app opens by tapping")
    t.add_argument("--simulator", default="iPhone 17 Pro")
    c = commands.add_parser("compare")
    c.add_argument("before", type=Path)
    c.add_argument("after", type=Path)
    c.add_argument("--out", type=Path, help="where the pictures of what differs go")
    args = parser.parse_args()
    {"take": take, "compare": compare}[args.command](args)


if __name__ == "__main__":
    main()
