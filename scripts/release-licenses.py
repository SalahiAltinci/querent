"""Writes the licenses of everything that is in a finished program, and refuses one that doesn't
allow to hand it out together with code under MIT. Next to that file it puts the notices of the
standard library of Rust.

    python3 -I scripts/release-licenses.py <target triple> <file to write>

It reads what `cargo metadata` says about the dependencies, and the license files in their folders.
"""

import json
import os
import re
import shutil
import subprocess
import sys

# Permissive licenses, which ask at most to be named. Anything else stops the build until somebody
# has read it: MPL-2.0, for example, also asks to offer the source of its files.
ALLOWED = {
    "0BSD",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "UPL-1.0",
    "Zlib",
}

# The notice of a crate that is only under MIT and ships no license file, taken from its repository:
# MIT asks for its copyright line. By crate, a file in release-licenses.
NOTICES = {"cookie-factory": "cookie-factory.txt"}

LICENSE_FILE = re.compile(r"^(licen[sc]e|copying|copyright|notice|unlicense)", re.IGNORECASE)


def allowed(expression):
    """Whether an SPDX expression leaves a way to use the code under the licenses above."""
    # Cargo once allowed `MIT/Apache-2.0` for `MIT OR Apache-2.0`.
    words = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))

    def either():
        result = both()
        while words and words[0] == "OR":
            words.pop(0)
            other = both()
            result = result or other
        return result

    def both():
        result = one()
        while words and words[0] == "AND":
            words.pop(0)
            other = one()
            result = result and other
        return result

    def one():
        if not words:
            # An expression that ends too early, such as `MIT OR`, allows nothing.
            raise ValueError
        word = words.pop(0)
        if word == "(":
            result = either()
            if not words or words.pop(0) != ")":
                return False
            return result
        if words and words[0] == "WITH":
            words.pop(0)
            word += " WITH " + (words.pop(0) if words else "")
        return word in ALLOWED

    try:
        return either() and not words
    except ValueError:
        return False


def packages(target):
    """The crates from outside that are linked into the program for this target."""
    metadata = json.loads(
        subprocess.check_output(
            ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]
        )
    )
    by_id = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    waiting = [p["id"] for p in metadata["packages"] if p["name"] == "querent" and not p["source"]]
    seen = set(waiting)
    while waiting:
        for dependency in nodes[waiting.pop()]["deps"]:
            # Those for building and testing aren't in the program.
            if not any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                continue
            if dependency["pkg"] not in seen:
                seen.add(dependency["pkg"])
                waiting.append(dependency["pkg"])
    found = [by_id[i] for i in seen if by_id[i]["source"]]
    return sorted(found, key=lambda package: (package["name"], package["version"]))


def license_files(package):
    folder = os.path.dirname(package["manifest_path"])
    found = set()
    if package["license_file"]:
        found.add(os.path.normpath(os.path.join(folder, package["license_file"])))
    for path, folders, files in os.walk(folder):
        folders[:] = sorted(f for f in folders if f not in ("target", "tests", "benches"))
        for name in files:
            # Where a crate offers the GPL as one of several ways, we take another one.
            if LICENSE_FILE.match(name) and not name.endswith(".rs") and "GPL" not in name:
                found.add(os.path.join(path, name))
    return [(os.path.relpath(path, folder), path) for path in sorted(found)]


def read(path):
    with open(path, encoding="utf-8", errors="replace") as file:
        return file.read().replace("\r\n", "\n").rstrip() + "\n"


def main(target, output):
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.dirname(here)
    crates = packages(target)
    refused = [
        "%s %s: %s" % (p["name"], p["version"], p["license"] or "no license named")
        for p in crates
        if not (p["license"] and allowed(p["license"]))
    ]
    if refused:
        sys.exit(
            "These crates have a license that this script doesn't know to go with MIT. Read it, "
            "and then add it to ALLOWED or drop the crate:\n  " + "\n  ".join(refused)
        )

    parts = [
        "Licenses of the program `querent` for %s\n\n" % target,
        "Querent itself is under the MIT license, see the file LICENSE. The program also has the\n",
        "work of others inside, which this file names.\n\n",
    ]

    def section(title):
        parts.append("\n" + "=" * 78 + "\n" + title + "\n" + "=" * 78 + "\n\n")

    section("Code that was adapted into Querent")
    parts.append(read(os.path.join(root, "THIRD_PARTY.md")))

    section("SQLite, inside the crate libsqlite3-sys")
    parts.append("SQLite is in the public domain: https://sqlite.org/copyright.html\n")

    section("The standard library of Rust")
    parts.append(
        "MIT OR Apache-2.0, Copyright (c) The Rust Project Developers. The file\n"
        "RUST-LIBRARY-LICENSES.html has all of it.\n"
    )

    if target.endswith("-musl"):
        section("musl, the C library")
        parts.append(read(os.path.join(here, "release-licenses", "musl.txt")))

    for package in crates:
        section("%s %s: %s" % (package["name"], package["version"], package["license"]))
        if package["authors"]:
            parts.append("Authors: %s\n" % ", ".join(package["authors"]))
        if package["repository"]:
            parts.append("Source: %s\n" % package["repository"])
        files = license_files(package)
        if not files and package["name"] in NOTICES:
            name = NOTICES[package["name"]]
            files = [(name, os.path.join(here, "release-licenses", name))]
        if not files:
            parts.append(
                "\nThe crate comes without a license file. The text of its license is at\n"
                "https://spdx.org/licenses/, and in the sections of other crates here.\n"
            )
        for name, path in files:
            parts.append("\n--- %s ---\n\n%s" % (name, read(path)))

    # A license without its text would not be named. These two are what such crates use.
    section("The texts of the MIT and the Apache-2.0 license")
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    documents = os.path.join(sysroot, "share", "doc", "rust")
    for name in ("MIT.txt", "Apache-2.0.txt"):
        path = os.path.join(documents, "licenses", name)
        parts.append("--- %s ---\n\n%s\n" % (name, read(path)))

    # The notices of the standard library come with the compiler that has built the program.
    library = os.path.join(documents, "COPYRIGHT-library.html")
    shutil.copyfile(library, os.path.join(os.path.dirname(output), "RUST-LIBRARY-LICENSES.html"))

    with open(output, "w", encoding="utf-8") as file:
        file.write("".join(parts))
    print("%d crates named in %s" % (len(crates), output))


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(sys.argv[1], sys.argv[2])
