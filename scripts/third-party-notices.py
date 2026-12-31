#!/usr/bin/env python3
"""Writes the third-party notices the apps ship: the license of every Rust crate their code is
built from, with the crate's own license files.

  scripts/third-party-notices.py          writes them
  scripts/third-party-notices.py --check  changes nothing, and fails if a checked-in file isn't
                                          what it would write
  --app mac|ios|android                   only that app's file

Three files, each for what one app ships:
  mac/DenreiMac/Resources/ThirdPartyNotices.txt  the `denrei` binary the Mac app bundles
                                                 (aarch64-apple-darwin and x86_64-apple-darwin)
  ios/Denrei/Resources/ThirdPartyNotices.txt     the denrei-ios library the iOS app links
                                                 (aarch64-apple-ios)
  android/app/src/main/assets/ThirdPartyNotices.txt
                                                 the denrei-device library in the Android app
                                                 (aarch64-linux-android and x86_64-linux-android)

The crates are those `cargo tree -e normal` lists for the package on those targets, as a release
build of that package resolves them: dependencies only for tests or for build scripts are left
out, and procedural macros, whose output is compiled in, are kept. `cargo metadata` gives each
crate's declared license and its source directory, where the license files are every file named
LICENSE*, LICENCE*, COPYING*, COPYRIGHT*, NOTICE*, UNLICENSE* or <license>-LICENSE (MIT-LICENSE),
in any folder but tests, benches and examples, and the package's `license-file`. Both run with
--locked and --offline; when the registry lacks a crate's sources, they run again with network
access, and the script says so.

A crate with no license file (a NOTICE or COPYRIGHT file alone isn't one, nor an empty file)
fails the run, unless ALLOWLIST below names it: then its notice is the standard text of a
license it declares (scripts/licenses/<SPDX id>.txt) with the copyright line the entry gives and
its source.

Every Rust program also contains the Rust standard library. Its entry comes from the Rust
toolchain: the in-tree licenses and copyrights in its share/doc/rust/COPYRIGHT-library.html, and
the license texts in share/doc/rust/licenses. The crates from outside the Rust project that the
standard library is built from are in STD_CRATES below, with their licenses: the script fails if
the toolchain's standard library for a target has a crate it doesn't know, or the toolchain's
notices declare another license for one.

In the file, each crate lists its license files. The copyright lines at the head of a file (or
in an Apache License's appendix) are given with the crate; the file's text is given once, under
a number, for every crate whose file has the same text (whitespace aside). Any other file, such
as one with a section for each source, keeps its copyright lines in its text. The first entry is
denrei itself, with the repository's license files; the second, the Rust standard library.

--inputs-digest prints a digest of the Rust toolchain's version, daemon/Cargo.lock and the
workspace's Cargo.toml files.
scripts/build-rtc-xcframework.sh and mac/scripts/build-universal-daemon.sh write it next to what
they build, and the release scripts check it, so an app never ships a library or daemon built
from other dependencies than the notices list.

The Swift packages from outside the repository that an app ships are in SWIFT_PACKAGES below:
the Mac app's Sparkle, for its in-app updates; the iOS app ships none. Each has its version and
the license file of the package at that version, kept in scripts/licenses/swift/. The script
fails when a project.yml or Package.swift under ios/ or mac/ names a package from elsewhere that
SWIFT_PACKAGES doesn't list for that app, pins it other than to that exact version, or when a
listed one is no longer named, so the notices follow the packages. mac/scripts/release.sh checks
that the package it built with has the same license file and the framework that version.

The libraries the Android app ships are those of android/app/gradle.lockfile, which Gradle keeps a
release build to. JAVA_LIBRARIES below has their licenses, by group: the script fails for a
library of a group it doesn't list, so a new one is looked at first.
"""

import argparse
import glob
import hashlib
import html
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MANIFEST = os.path.join(ROOT, "daemon", "Cargo.toml")
LICENSES = os.path.join(ROOT, "scripts", "licenses")

OUTPUTS = [
    {
        "app": "mac",
        "path": "mac/DenreiMac/Resources/ThirdPartyNotices.txt",
        "package": "denrei",
        "targets": ["aarch64-apple-darwin", "x86_64-apple-darwin"],
        "title": "Denrei for Mac",
        "swift_intro": "The app is built from Denrei's own code and, for its in-app updates, the "
                       "Swift package below.",
        "intro": "The denrei command in this app, which runs its daemon, is built from Denrei's "
                 "own code and the Rust crates below.",
    },
    {
        "app": "ios",
        "path": "ios/Denrei/Resources/ThirdPartyNotices.txt",
        "package": "denrei-ios",
        "targets": ["aarch64-apple-ios"],
        "title": "Denrei",
        "swift_intro": "The app is built from Denrei's own code and, for the colors of code in "
                       "replies, the Swift package below.",
        "intro": "The core of this app, which also connects to the Macs over the internet, is built "
                 "from Denrei's own code and the Rust crates below.",
    },
    {
        "app": "android",
        "path": "android/app/src/main/assets/ThirdPartyNotices.txt",
        "package": "denrei-device",
        "targets": ["aarch64-linux-android", "x86_64-linux-android"],
        "title": "Denrei",
        "java_intro": "This app is built from Denrei's own code and the libraries below.",
        "intro": "Its core, which connects to the Macs, is built from Denrei's own code and the "
                 "Rust crates below.",
    },
]

# The libraries of the Android app, by who publishes them: the groups in Gradle's lock file ("x"
# also stands for "x.y"), the license their packages declare, and its files. The packages under the
# Apache License state no copyright and have no NOTICE file, but for the one listed here.
GRADLE_LOCK = os.path.join(ROOT, "android", "app", "gradle.lockfile")
APACHE = {"LICENSE": "LICENSE-APACHE"}
JAVA_LIBRARIES = [
    {
        "name": "AndroidX", "groups": ["androidx"], "license": "Apache-2.0 AND BSD-3-Clause",
        "note": "camera-core includes libyuv, and datastore Protocol Buffers, under the BSD 3-Clause license.",
        "files": {**APACHE, "LICENSE of libyuv": "scripts/licenses/android/libyuv-LICENSE.txt",
                  "LICENSE of Protocol Buffers": "scripts/licenses/android/protobuf-LICENSE.txt"},
    },
    {
        "name": "Kotlin", "groups": ["org.jetbrains"], "license": "Apache-2.0", "files": APACHE,
    },
    {
        "name": "Google's libraries for Java", "license": "Apache-2.0", "files": APACHE,
        "groups": ["com.google.auto.value", "com.google.code.findbugs", "com.google.dagger",
                   "com.google.errorprone", "com.google.guava", "com.google.j2objc"],
    },
    {
        # Two of the group are only interfaces to other parts of Google's, under its SDK license.
        "name": "Firebase", "groups": ["com.google.firebase", "com.google.android.datatransport"],
        "license": "Apache-2.0", "files": APACHE,
        "note": "firebase-iid-interop and firebase-measurement-connector are under the Android Software "
                "Development Kit License (https://developer.android.com/studio/terms.html).",
    },
    {
        "name": "Google Play services", "groups": ["com.google.android.gms"],
        "license": "Android Software Development Kit License",
        "note": "Not open source; its terms are at https://developer.android.com/studio/terms.html. The "
                "file has the notices that these packages carry for the code they include.",
        "files": {"third_party_licenses": "scripts/licenses/android/play-services-third-party.txt"},
    },
    {"name": "Okio", "groups": ["com.squareup.okio"], "license": "Apache-2.0", "files": APACHE},
    {"name": "ZXing", "groups": ["com.google.zxing"], "license": "Apache-2.0", "files": APACHE},
    {"name": "Highlights", "groups": ["dev.snipme"], "license": "Apache-2.0", "files": APACHE},
    {"name": "JSpecify", "groups": ["org.jspecify"], "license": "Apache-2.0", "files": APACHE},
    {"name": "javax.inject", "groups": ["javax.inject"], "license": "Apache-2.0", "files": APACHE},
    {
        "name": "Jakarta Dependency Injection", "groups": ["jakarta.inject"], "license": "Apache-2.0",
        "files": {**APACHE, "NOTICE": "scripts/licenses/android/jakarta.inject-NOTICE.md"},
    },
    {
        "name": "commonmark-java", "groups": ["org.commonmark"], "license": "BSD-2-Clause",
        "files": {"LICENSE": "scripts/licenses/android/commonmark-LICENSE.txt"},
    },
    {
        "name": "Checker Framework qualifiers", "groups": ["org.checkerframework"], "license": "MIT",
        "files": {"LICENSE": "scripts/licenses/android/checker-qual-LICENSE.txt"},
    },
]

# Swift packages from outside the repository, by the app that ships them: the URL its project.yml
# names, the exact version it pins, the license the package declares, and the package's license
# file at that version, copied into the repository (scripts/licenses/swift/<name>-<version>/).
SWIFT_PACKAGES = {
    "mac": [
        {
            "name": "Sparkle",
            "url": "https://github.com/sparkle-project/Sparkle",
            "version": "2.11.0",
            "license": "MIT",
            "note": "In-app updates. Its LICENSE also covers the code it includes: bsdiff, "
                    "sais-lite, the portable Ed25519 implementation and SUSignatureVerifier.",
            "file": "scripts/licenses/swift/Sparkle-2.11.0/LICENSE",
        },
    ],
    "ios": [
        {
            "name": "HighlightSwift",
            "url": "https://github.com/appstefan/HighlightSwift",
            "version": "1.2.0",
            "license": "MIT AND BSD-3-Clause",
            "note": "The colors of code in replies. It includes highlight.js 11.12.0, under the "
                    "BSD 3-Clause license.",
            "file": "scripts/licenses/swift/HighlightSwift-1.2.0/LICENSE",
            "includes": {
                "LICENSE of highlight.js": "scripts/licenses/swift/HighlightSwift-1.2.0/LICENSE-highlight.js",
                "NOTICE of highlight.js": "scripts/licenses/swift/HighlightSwift-1.2.0/NOTICE-highlight.js",
            },
        },
    ],
}

# Crates whose package has no license file, by name and version: the license the package
# declares, the one of it whose standard text stands in for the file, the copyright lines, and
# where they come from. An entry fails the run once the crate's version or declared license
# changes, or the package gains a license file, so it is looked at again.
ALLOWLIST = {
    ("is", "0.12.1"): {
        # Part of the str0m repository (its Cargo.toml's `repository`); the package has no
        # license file, and its README states no copyright.
        "declared": "MIT OR Apache-2.0",
        "license": "MIT",
        "copyright": ["Copyright (c) Martin Algesten and Thomas Eizinger"],
        "source": "the authors in the crate's Cargo.toml",
    },
    # Their repositories have the license files, which the packages leave out.
    ("jni", "0.22.5"): {
        "declared": "MIT OR Apache-2.0",
        "license": "MIT",
        "copyright": ["Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors"],
        "source": "the LICENSE-MIT of its repository (jni-rs/jni-rs, v0.22.5)",
    },
    ("jni-macros", "0.22.5"): {
        "declared": "MIT OR Apache-2.0",
        "license": "MIT",
        "copyright": ["Copyright (c) 2016 Prevoty, Inc. and jni-rs contributors"],
        "source": "the LICENSE-MIT of its repository (jni-rs/jni-rs, v0.22.5)",
    },
    ("jni-sys-macros", "0.4.1"): {
        "declared": "MIT OR Apache-2.0",
        "license": "MIT",
        "copyright": ["Copyright (c) 2015 The rust-jni-sys Developers"],
        "source": "the LICENSE-MIT of its repository (jni-rs/jni-sys)",
    },
    ("objc2-core-foundation", "0.3.2"): {
        "declared": "Zlib OR Apache-2.0 OR MIT",
        "license": "MIT",
        "copyright": ["Copyright 2026 Mads Marquart"],
        "source": "the LICENSE-MIT.txt of its repository (madsmtm/objc2)",
    },
    ("objc2-io-kit", "0.3.2"): {
        "declared": "Zlib OR Apache-2.0 OR MIT",
        "license": "MIT",
        "copyright": ["Copyright 2026 Mads Marquart"],
        "source": "the LICENSE-MIT.txt of its repository (madsmtm/objc2)",
    },
}

# The crates of the Rust toolchain's standard library (its rlibs for a target). The Rust project's
# own, under its license (the toolchain's COPYRIGHT-library.html, in-tree):
STD_OWN = {"alloc", "core", "std", "std_detect", "unwind", "panic_unwind", "panic_abort",
           "compiler_builtins", "rustc_std_workspace_alloc", "rustc_std_workspace_core",
           "rustc_std_workspace_std", "sysroot", "proc_macro", "test", "profiler_builtins"}
# Crates only the test harness or procedural macros use: not in a release build.
STD_UNUSED = {"getopts", "rustc_literal_escaper"}
# Crates from outside the Rust project, with the license each declares. denrei uses each under
# the Apache License 2.0, and memchr, which doesn't offer it, under the Unlicense.
STD_CRATES = {
    "addr2line": "Apache-2.0 OR MIT",
    "adler2": "0BSD OR MIT OR Apache-2.0",
    "cfg-if": "MIT OR Apache-2.0",
    "gimli": "MIT OR Apache-2.0",
    "hashbrown": "MIT OR Apache-2.0",
    "libc": "MIT OR Apache-2.0",
    "memchr": "Unlicense OR MIT",
    "miniz_oxide": "MIT OR Zlib OR Apache-2.0",
    "object": "Apache-2.0 OR MIT",
    "rustc-demangle": "MIT/Apache-2.0",
}
# A crate's name as its library file has it (rustc-demangle: librustc_demangle).
STD_LIBRARY = {name.replace("-", "_"): name for name in STD_CRATES}

# A file whose name starts like this (LICENSE-MIT, LICENSE.md, COPYING, COPYRIGHT, NOTICE.txt,
# LICENSES/...), or that names its license first (MIT-LICENSE, Apache-LICENSE).
LICENSE_NAME = re.compile(
    r"(?i)^((licen[cs]es?|copying|copyright|notice|notices|unlicense)([-_.]|$)"
    r"|[a-z0-9.]+-licen[cs]e(\.(md|txt))?$)")
# A notice or copyright file, or one in such a folder: it goes with a license, and doesn't stand
# for one.
NOTICE_NAME = re.compile(r"(?i)^(notices?|copyright)([-_.]|$)")
# Source files that happen to be named like that (license.rs) are not license texts.
CODE_SUFFIXES = {".rs", ".c", ".h", ".cc", ".cpp", ".py", ".toml", ".json", ".yml", ".yaml",
                 ".sh", ".js", ".ts", ".s", ".pl", ".go", ".swift", ".lock"}
SKIP_DIRS = {"tests", "test", "benches", "examples", "fuzz", "target", ".git", ".github"}
# A copyright line: "Copyright", then (c), ©, a year or "by"; or one that starts with (c) or ©.
# A license template's placeholder line ("Copyright [yyyy] [name of copyright owner]") is text.
COPYRIGHT_LINE = re.compile(r"(?i)^\s*(copyright\s*(\(c\)|©|\d{4}|by\b)|\(c\)\s*\d{4}|©)")
TEMPLATE = re.compile(r"\[yyyy\]|\{yyyy\}|\[name of copyright owner\]|<year>|<copyright holders>", re.I)


class Failure(Exception):
    pass


def cargo(args):
    """Runs a cargo command on the workspace, locked and offline; online if offline can't work."""
    base = ["cargo", *args, "--manifest-path", MANIFEST, "--locked"]
    run = subprocess.run(base + ["--offline"], capture_output=True, text=True)
    if run.returncode != 0 and "offline" in run.stderr:
        print(f"`cargo {args[0]}` can't run offline (the registry lacks sources), "
              "so it runs again with network access:\n" + run.stderr.strip(), file=sys.stderr)
        run = subprocess.run(base, capture_output=True, text=True)
    if run.returncode != 0:
        raise Failure(f"`{' '.join(base)}` failed:\n{run.stderr.strip()}")
    return run.stdout


def crates_in(package, targets):
    """(name, version) of every crate a release build of `package` for `targets` compiles."""
    args = ["tree", "-p", package, "-e", "normal", "--prefix", "none", "--format", "{p}"]
    for t in targets:
        args += ["--target", t]
    found = set()
    for line in cargo(args).splitlines():
        parts = line.split()
        if not parts:
            continue
        if len(parts) < 2 or not parts[1].startswith("v"):
            raise Failure(f"unexpected line from cargo tree: {line!r}")
        found.add((parts[0], parts[1][1:]))
    return found


def license_files(directory, declared):
    """The license files in a crate's directory, as paths relative to it, sorted."""
    found = set()
    for dirpath, dirnames, filenames in os.walk(directory):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and not d.startswith(".")]
        rel = os.path.relpath(dirpath, directory)
        parts = [] if rel == "." else rel.split(os.sep)
        # Every file in a folder named like a license file (LICENSES/MIT.txt).
        in_license_dir = any(LICENSE_NAME.match(p) for p in parts)
        for name in filenames:
            if os.path.splitext(name)[1].lower() in CODE_SUFFIXES:
                continue
            if in_license_dir or LICENSE_NAME.match(name):
                found.add(os.path.normpath(os.path.join(rel, name)))
    if declared:
        path = os.path.normpath(declared if not os.path.isabs(declared)
                                else os.path.relpath(declared, directory))
        if not os.path.isfile(os.path.join(directory, path)):
            raise Failure(f"{directory}: its license-file {declared} is missing")
        found.add(path)
    return sorted(found, key=lambda p: (p.count(os.sep), p.lower(), p))


def read_text(path):
    try:
        text = open(path, "rb").read().decode("utf-8")
    except UnicodeDecodeError:
        raise Failure(f"{path} isn't UTF-8 text")
    text = text.lstrip("﻿").replace("\r\n", "\n").replace("\r", "\n").expandtabs(4)
    return [line.rstrip() for line in text.split("\n")]


def is_copyright(line):
    return bool(COPYRIGHT_LINE.match(line)) and not TEMPLATE.search(line)


def split_copyright(lines):
    """A license file's copyright lines, and the rest of its text with blank runs collapsed.

    The copyright lines are taken out only when they come together, either at the head of the
    file after one title line at most ("MIT License"), as in an MIT or BSD license file, or in
    the appendix of an Apache License, after its terms, where it shows how to apply them. In any
    other file, such as one with a section for each source, each stays where it is, and the
    file is one text."""
    marks = [i for i, line in enumerate(lines) if is_copyright(line)]
    if marks:
        before = [line for line in lines[:marks[0]] if line]
        between = lines[marks[0]:marks[-1] + 1]
        # After the terms, in "APPENDIX: How to apply the Apache License to your work".
        ends = [i for i, line in enumerate(lines[:marks[0]]) if line.strip() == "END OF TERMS AND CONDITIONS"]
        appendix = bool(ends) and any(line.strip().startswith("APPENDIX: How to apply the Apache License")
                                      for line in lines[ends[-1]:marks[0]])
        if (len(before) > 1 and not appendix) or any(line and not is_copyright(line) for line in between):
            marks = []
    taken = set(marks)
    copyright, body = [lines[i].strip() for i in marks], []
    for i, line in enumerate(lines):
        if i in taken:
            continue
        if line or (body and body[-1]):
            body.append(line)
    while body and not body[-1]:
        body.pop()
    return copyright, "\n".join(body)


class Texts:
    """License texts, numbered in the order first used; texts that differ only in whitespace
    share a number."""

    def __init__(self):
        self.numbers = {}
        self.texts = []

    def number(self, text):
        key = " ".join(text.split())
        if key not in self.numbers:
            self.texts.append(text)
            self.numbers[key] = len(self.texts)
        return self.numbers[key]


def describe(entry, texts):
    """The lines of one crate's entry: its name, version and license, then each file."""
    head = f"{entry['name']}{' ' + entry['version'] if entry['version'] else ''} ({entry['license']})"
    lines = [head]
    if entry.get("note"):
        lines.append(f"  {entry['note']}")
    lines += [f"  {line}" for line in entry.get("parts", [])]
    for label, copyright, body in entry["files"]:
        bodies = [b for b in (body if isinstance(body, list) else [body]) if b]
        numbers = ", ".join(f"[{texts.number(b)}]" for b in bodies)
        number = (f"license text{'s' if len(bodies) > 1 else ''} {numbers}" if bodies
                  else "no text besides its copyright")
        lines.append(f"  {label}: {number}")
        lines += [f"    {c}" for c in copyright]
    return lines


def file_entries(directory, files):
    entries = []
    for rel in files:
        copyright, body = split_copyright(read_text(os.path.join(directory, rel)))
        entries.append((rel.replace(os.sep, "/"), copyright, body))
    return entries


def render(output, crates, own, std, swift, java):
    texts = Texts()
    lines = [f"{output['title']}: licenses", ""]
    lines += describe(own, texts)
    if swift:
        lines += ["", output["swift_intro"], "", "Swift packages", "--------------", ""]
        for entry in swift:
            lines += describe(entry, texts) + [""]
        lines.pop()
    if java:
        lines += ["", output["java_intro"], "", "Libraries", "---------", ""]
        for entry in java:
            lines += describe(entry, texts) + [""]
        lines.pop()
    lines += ["", output["intro"], "", "Rust crates", "-----------", ""]
    lines += describe(std, texts) + [""]
    for entry in crates:
        lines += describe(entry, texts) + [""]
    lines += ["License texts", "-------------", ""]
    for i, text in enumerate(texts.texts, 1):
        lines += [f"[{i}]", "", text, "", ""]
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines) + "\n"


def rust_sysroot():
    run = subprocess.run(["rustc", "--print", "sysroot"], cwd=os.path.join(ROOT, "daemon"),
                         capture_output=True, text=True)
    if run.returncode != 0:
        raise Failure(f"`rustc --print sysroot` failed:\n{run.stderr.strip()}")
    return run.stdout.strip()


def std_crates(sysroot, targets):
    """The crates of the standard library for the targets whose standard library is installed."""
    found, installed = set(), []
    for target in targets:
        directory = os.path.join(sysroot, "lib", "rustlib", target, "lib")
        if not os.path.isdir(directory):
            continue
        installed.append(target)
        for name in os.listdir(directory):
            m = re.match(r"^lib(\w+)-[0-9a-f]+\.rlib$", name)
            if m:
                found.add(m.group(1))
    if not installed:
        raise Failure(f"the Rust standard library for none of {', '.join(targets)} is installed "
                      f"(rustup target add {targets[0]})")
    unknown = sorted(found - STD_OWN - STD_UNUSED - set(STD_LIBRARY))
    if unknown:
        raise Failure("the Rust standard library has crates STD_CRATES doesn't list: "
                      + ", ".join(unknown))
    return found


def chosen(expression):
    """The licenses an expression is used under: of each choice, Apache-2.0 if it is one."""
    chosen = []
    for term in re.split(r"\s+AND\s+", expression.replace("(", "").replace(")", "")):
        options = [o.strip() for o in re.split(r"\s+OR\s+|/", term)]
        chosen.append("Apache-2.0" if "Apache-2.0" in options else options[0])
    return chosen


def std_entry(sysroot, crates):
    """The standard library's entry, from the toolchain's notices and STD_CRATES."""
    docs = os.path.join(sysroot, "share", "doc", "rust")
    path = os.path.join(docs, "COPYRIGHT-library.html")
    if not os.path.isfile(path):
        raise Failure(f"the Rust toolchain has no {path}")
    page = open(path, encoding="utf-8").read()
    in_tree = page.split('id="in-tree-files"', 1)[-1].split('id="out-of-tree-dependencies"', 1)
    if len(in_tree) != 2:
        raise Failure(f"{path}: no in-tree and out-of-tree sections")
    own, others = in_tree

    def text(spdx):
        # The Apache License as the repository has it, so it is given once.
        source = (os.path.join(ROOT, "LICENSE-APACHE") if spdx == "Apache-2.0"
                  else os.path.join(docs, "licenses", spdx + ".txt"))
        if not os.path.isfile(source):
            raise Failure(f"no text of {spdx} in the Rust toolchain ({source})")
        return split_copyright(read_text(source))[1]

    files = []
    for block in own.split("<b>File/Directory:</b>")[1:]:
        where = re.search(r"<code>([^<]*)</code>", block)
        licensed = re.search(r"<b>License:</b>\s*([^<]*)</p>", block)
        if not where or not licensed:
            raise Failure(f"{path}: an in-tree entry without a path or a license")
        expression = html.unescape(licensed.group(1)).strip()
        copyright = []
        for c in re.findall(r"<b>Copyright:</b>\s*([^<]*)</p>", block):
            c = html.unescape(c).strip()
            copyright.append(c if c.lower().startswith("copyright") else f"Copyright {c}")
        label = f"{html.unescape(where.group(1))} ({expression}), used under {' and '.join(chosen(expression))}"
        files.append((label, copyright, [text(spdx) for spdx in chosen(expression)]))

    # The toolchain's notices name some of the outside crates: their license must be the one
    # STD_CRATES gives.
    for name, expression in re.findall(r"<h3>📦 (\S+?)-\d[^<]*</h3>.*?<b>License:</b>\s*([^<]*)</p>",
                                       others, re.S):
        key = STD_LIBRARY.get(name.replace("-", "_"))
        if key and key.replace("-", "_") in crates and html.unescape(expression).strip() != STD_CRATES[key]:
            raise Failure(f"the Rust toolchain's notices give {name} the license {expression}, "
                          f"not the {STD_CRATES[key]} of STD_CRATES")
    outside = sorted(STD_LIBRARY[c] for c in crates if c in STD_LIBRARY)
    apache = [c for c in outside if "Apache-2.0" in re.split(r"\s+OR\s+|/", STD_CRATES[c])]
    unlicense = [c for c in outside if c not in apache]
    if any(STD_CRATES[c] != "Unlicense OR MIT" for c in unlicense):
        raise Failure("a crate of STD_CRATES offers neither Apache-2.0 nor the Unlicense: "
                      + ", ".join(unlicense))
    listed = lambda names: ", ".join(f"{n} ({STD_CRATES[n]})" for n in names)
    if apache:
        files.append((f"its crates from outside the Rust project, {listed(apache)}, used under "
                      "Apache-2.0", [], text("Apache-2.0")))
    if unlicense:
        files.append((f"{listed(unlicense)}, used under the Unlicense", [],
                      split_copyright(read_text(os.path.join(LICENSES, "Unlicense.txt")))[1]))
    if "compiler_builtins" in crates:
        # compiler_builtins compiles parts of LLVM's compiler-rt into it on Apple targets.
        files.append(("compiler_builtins, with parts of LLVM's compiler-rt (Apache-2.0 WITH "
                      "LLVM-exception)", [], [text("Apache-2.0"), text("LLVM-exception")]))
    return {
        "name": "Rust standard library", "version": "", "license": "Apache-2.0 OR MIT",
        "note": "Part of every Rust program; its licenses as the Rust toolchain gives them.",
        "files": files,
    }


def remote_packages(path):
    """The packages from elsewhere that a project.yml names, as {name: {key: value}}: the entries
    under its top-level `packages:` with a `url:` or `github:`. It reads the block style the
    projects use, at any indentation and with quoted keys, and fails a spec it can't read whole:
    one that includes other specs, or writes `packages` or a package in another style."""
    found, current, inside, package_indent = {}, None, False, None
    unquote = lambda text: text.strip().strip("\"'")
    for line in open(path).read().splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        indent = len(line) - len(line.lstrip())
        if indent == 0:
            key = line.split("#")[0].strip()
            name = unquote(key.partition(":")[0])
            if name == "include":
                raise Failure(f"{path} includes other specs, which this script doesn't read")
            if name == "packages" and key.partition(":")[2].strip():
                raise Failure(f"{path}: write its packages as a block, one package a key")
            inside, current, package_indent = name == "packages", None, None
            continue
        if not inside:
            continue
        key, _, value = line.strip().partition(":")
        key, value = unquote(key), unquote(value.split(" #")[0])
        if package_indent is None:
            package_indent = indent
        if indent < package_indent:
            raise Failure(f"{path}: the packages block isn't indented evenly")
        if indent == package_indent:
            if value:
                raise Failure(f"{path}: the package {key} isn't written as a block")
            current = found.setdefault(key, {})
        elif current is not None:
            current[key] = value
    return {name: keys for name, keys in found.items() if "url" in keys or "github" in keys}


def check_swift_packages(apps):
    """The SWIFT_PACKAGES entries of `apps`, after checking that they are exactly the packages
    from outside the repository that the apps' projects name, each pinned to its version."""
    problems, used = [], {}
    for app in ("ios", "mac"):
        named = []
        for dirpath, dirnames, filenames in os.walk(os.path.join(ROOT, app)):
            dirnames[:] = [d for d in dirnames if d not in {"build", ".build", ".swiftpm"}
                           and not d.endswith((".xcodeproj", ".xcassets"))]
            for name in filenames:
                path = os.path.join(dirpath, name)
                rel = os.path.relpath(path, ROOT)
                if name == "Package.swift" and re.search(r"\.package\s*\(", open(path).read()):
                    problems.append(f"{rel} depends on a package: only project.yml may name one")
                if name == "project.yml":
                    named += [(n, rel, keys) for n, keys in remote_packages(path).items()]
        listed = {p["name"]: p for p in SWIFT_PACKAGES[app]}
        for name, rel, keys in sorted(named, key=lambda n: (n[0], n[1])):
            entry = listed.get(name)
            if entry is None:
                problems.append(f"{rel} names the package {name}, which SWIFT_PACKAGES doesn't "
                                f"list for the {app} app: add its notices")
                continue
            if keys.get("url") != entry["url"]:
                problems.append(f"{rel}: {name} comes from {keys.get('url') or keys.get('github')}, "
                                f"not {entry['url']}")
            pins = {k: v for k, v in keys.items() if k not in {"url", "github"}}
            if pins != {"exactVersion": entry["version"]}:
                problems.append(f"{rel}: {name} must be pinned with exactVersion: "
                                f"{entry['version']} alone (it has {pins or 'no pin'})")
        for name in sorted(set(listed) - {n for n, _, _ in named}):
            problems.append(f"SWIFT_PACKAGES lists {name} for the {app} app, which no project.yml "
                            "names: remove it")
        for entry in listed.values():
            for file in [entry["file"], *entry.get("includes", {}).values()]:
                if not os.path.isfile(os.path.join(ROOT, file)):
                    problems.append(f"{entry['name']}'s license file {file} is missing")
        used[app] = [listed[n] for n in sorted(listed)]
    if problems:
        raise Failure("the Swift packages and SWIFT_PACKAGES differ:\n  " + "\n  ".join(problems))
    return {app: used[app] for app in apps}


def swift_entries(packages):
    entries = []
    for p in packages:
        files = [(name, *split_copyright(read_text(os.path.join(ROOT, file))))
                 for name, file in [("LICENSE", p["file"]), *p.get("includes", {}).items()]]
        entries.append({"name": p["name"], "version": p["version"], "license": p["license"],
                        "note": p["note"], "files": files})
    return entries


def java_entries():
    """The Android app's libraries, those of one publisher together, each with its version."""
    if not os.path.isfile(GRADLE_LOCK):
        raise Failure(f"{os.path.relpath(GRADLE_LOCK, ROOT)} is missing (android/app/build.gradle.kts "
                      "says how to write it)")
    shipped, unknown = {}, []
    for line in open(GRADLE_LOCK).read().splitlines():
        coordinates, _, configurations = line.partition("=")
        if line.startswith("#") or "releaseRuntimeClasspath" not in configurations.split(","):
            continue
        group, name, version = coordinates.split(":")
        publisher = next((i for i, p in enumerate(JAVA_LIBRARIES)
                          if any(group == g or group.startswith(g + ".") for g in p["groups"])), None)
        if publisher is None:
            unknown.append(coordinates)
        else:
            shipped.setdefault(publisher, []).append(f"{group}:{name} {version}")
    if unknown:
        raise Failure("JAVA_LIBRARIES has no license for: " + ", ".join(unknown))
    unused = [p["name"] for i, p in enumerate(JAVA_LIBRARIES) if i not in shipped]
    if unused:
        raise Failure("the Android app ships nothing of these JAVA_LIBRARIES: " + ", ".join(unused))
    return [{
        "name": p["name"], "version": "", "license": p["license"], "note": p.get("note"),
        "parts": sorted(shipped[i]),
        "files": [(label, *split_copyright(read_text(os.path.join(ROOT, file))))
                  for label, file in p["files"].items()],
    } for i, p in enumerate(JAVA_LIBRARIES)]


def generate(outputs):
    swift = check_swift_packages([o["app"] for o in outputs if o["app"] in SWIFT_PACKAGES])
    metadata = json.loads(cargo(["metadata", "--format-version", "1"]))
    members = set(metadata["workspace_members"])
    packages = {}
    for p in metadata["packages"]:
        key = (p["name"], p["version"])
        if key in packages:
            raise Failure(f"two packages are {p['name']} {p['version']}: can't tell them apart")
        packages[key] = p

    own = {
        "name": "Denrei", "version": "", "license": "MIT OR Apache-2.0",
        "files": file_entries(ROOT, ["LICENSE-APACHE", "LICENSE-MIT"]),
    }
    results, missing, used = {}, [], set()
    sysroot = rust_sysroot()
    for output in outputs:
        std = std_entry(sysroot, std_crates(sysroot, output["targets"]))
        crates = []
        for key in sorted(crates_in(output["package"], output["targets"])):
            p = packages.get(key)
            if p is None:
                raise Failure(f"cargo tree lists {key[0]} {key[1]}, which cargo metadata doesn't have")
            directory = os.path.dirname(p["manifest_path"])
            if p["id"] in members:
                # denrei's own crates, under the repository's license (the first entry).
                if p["license"] != own["license"]:
                    raise Failure(f"{p['name']} declares {p['license']}, not {own['license']}")
                continue
            entry = {"name": p["name"], "version": p["version"], "license": p["license"] or ""}
            if not entry["license"]:
                raise Failure(f"{p['name']} {p['version']} declares no license")
            if p["source"] is None:
                rel = os.path.relpath(directory, ROOT).replace(os.sep, "/")
                entry["note"] = f"With changes made for Denrei (the copy in {rel})."
            files = license_files(directory, p.get("license_file"))
            # A notice or copyright file alone isn't a license, nor is a file with no text but
            # copyright lines.
            licensed = any(
                not any(NOTICE_NAME.match(part) for part in f.split(os.sep))
                and split_copyright(read_text(os.path.join(directory, f)))[1]
                for f in files)
            allowed = ALLOWLIST.get(key)
            if allowed and allowed["declared"] != p["license"]:
                raise Failure(f"{p['name']} {p['version']} declares {p['license']}, not the "
                              f"{allowed['declared']} of its ALLOWLIST entry")
            # One license of a choice ("MIT OR Apache-2.0", or the older "MIT/Apache-2.0").
            if allowed and (re.search(r"\bAND\b|\bWITH\b|[()]", p["license"])
                            or allowed["license"] not in re.split(r"\s+OR\s+|/", p["license"])):
                raise Failure(f"{p['name']}'s ALLOWLIST license {allowed['license']} isn't one "
                              f"of a choice it may be used under ({p['license']})")
            if licensed:
                if allowed:
                    raise Failure(f"{p['name']} {p['version']} has license files now: "
                                  "remove its ALLOWLIST entry")
                entry["files"] = file_entries(directory, files)
            elif allowed:
                used.add(key)
                standard = os.path.join(LICENSES, allowed["license"] + ".txt")
                if not os.path.isfile(standard):
                    raise Failure(f"no standard text {os.path.relpath(standard, ROOT)} "
                                  f"for {p['name']}'s ALLOWLIST entry")
                _, body = split_copyright(read_text(standard))
                label = (f"no license file in the package; the standard {allowed['license']} "
                         f"text, copyright from {allowed['source']}")
                entry["files"] = [(label, allowed["copyright"], body)]
                entry["files"] += file_entries(directory, files)
            else:
                missing.append(f"  {p['name']} {p['version']} ({p['license']}): {directory}")
                continue
            crates.append(entry)
        results[output["path"]] = render(
            output, crates, own, std, swift_entries(swift.get(output["app"], [])),
            java_entries() if output["app"] == "android" else [])
    if missing:
        raise Failure("no license file in these crates; add the file's text, or an ALLOWLIST "
                      "entry with the license's standard text and the copyright:\n"
                      + "\n".join(sorted(set(missing))))
    # An entry may be for another app's crates when only one app's notices are made.
    unused = sorted(set(ALLOWLIST) - used) if len(outputs) == len(OUTPUTS) else []
    if unused:
        raise Failure("ALLOWLIST entries for crates no app ships (a new version?): "
                      + ", ".join(f"{n} {v}" for n, v in unused))
    return results


def inputs_digest():
    """A digest of what decides the crates: the Rust toolchain, the workspace's Cargo.lock and
    its manifests."""
    daemon = os.path.join(ROOT, "daemon")
    paths = [os.path.join(daemon, "Cargo.lock"), os.path.join(daemon, "Cargo.toml")]
    paths += sorted(glob.glob(os.path.join(daemon, "crates", "*", "Cargo.toml")))
    paths += sorted(glob.glob(os.path.join(daemon, "vendor", "*", "Cargo.toml")))
    digest = hashlib.sha256()
    # The toolchain too: its standard library is in what it builds, and in the notices.
    run = subprocess.run(["rustc", "-vV"], cwd=daemon, capture_output=True, text=True)
    if run.returncode != 0:
        raise Failure(f"`rustc -vV` failed:\n{run.stderr.strip()}")
    digest.update(run.stdout.encode())
    for path in paths:
        data = open(path, "rb").read()
        name = os.path.relpath(path, ROOT).encode()
        digest.update(b"%d:%s\n%d:" % (len(name), name, len(data)) + data)
    return digest.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--check", action="store_true",
                       help="change nothing; fail if a checked-in file is out of date")
    modes.add_argument("--inputs-digest", action="store_true",
                       help="print a digest of the toolchain, daemon/Cargo.lock and the manifests, "
                            "which scripts/build-rtc-xcframework.sh keeps with what it builds")
    parser.add_argument("--app", choices=[o["app"] for o in OUTPUTS],
                        help="only the notices of this app (a release of the other app's needs "
                             "its own Rust targets)")
    args = parser.parse_args()
    if args.inputs_digest:
        try:
            print(inputs_digest())
        except Failure as e:
            print(f"error: {e}", file=sys.stderr)
            return 1
        return 0
    try:
        results = generate([o for o in OUTPUTS if args.app in (None, o["app"])])
    except Failure as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    stale = []
    for rel, text in results.items():
        path = os.path.join(ROOT, rel)
        data = text.encode("utf-8")
        current = open(path, "rb").read() if os.path.isfile(path) else None
        if current == data:
            continue
        if args.check:
            stale.append(rel)
        else:
            with open(path, "wb") as f:
                f.write(data)
            print(f"wrote {rel}")
    if stale:
        print("out of date (run scripts/third-party-notices.py; the Rust toolchain's standard "
              "library counts too): " + ", ".join(stale), file=sys.stderr)
        return 1
    if args.check:
        print("the third-party notices are up to date")
    return 0


if __name__ == "__main__":
    sys.exit(main())
