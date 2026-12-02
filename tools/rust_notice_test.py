#!/usr/bin/env python3
"""rust_notice_test.py — tools/rust_notice.py --check against this tree, and against altered copies of its inputs.

    python3 -I tools/rust_notice_test.py

The check reads Cargo.lock and ccpa/rust/rust.NOTICE only (no cargo, no registry sources, no toolchain), so this runs
on a bare checkout as CI has it: the tree's own pair passes; a shipped crate's new version, a crate added to a
program's graph, and a notice short of a linked crate or of one that puts no code in the programs each fail; a change
to a crate only the host tool links (rusb, ocbm-host's) passes.
"""
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(HERE, "rust_notice.py")
LOCK = os.path.join(REPO, "Cargo.lock")
NOTICE = os.path.join(REPO, "ccpa", "rust", "rust.NOTICE")

failures = 0


def check(name, lock, notice, want_ok, want_text=()):
    global failures
    r = subprocess.run([sys.executable, "-I", TOOL, "--check", "--lock", lock, "--notice", notice],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    ok = (r.returncode == 0) == want_ok and all(t in r.stdout for t in want_text)
    print(f"  {'ok  ' if ok else 'FAIL'} {name}")
    if not ok:
        failures += 1
        print("       " + r.stdout.strip().replace("\n", "\n       "))


def write(tmp, name, text):
    path = os.path.join(tmp, name)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    return path


def bump(lock, crate, old, new):
    """Cargo.lock with one package's version changed, as `cargo update -p` would write it."""
    pat = f'name = "{crate}"\nversion = "{old}"\n'
    assert lock.count(pat) == 1, f"{crate} {old} is not in Cargo.lock once"
    return lock.replace(pat, f'name = "{crate}"\nversion = "{new}"\n').replace(f'"{crate} {old}"', f'"{crate} {new}"')


def main():
    lock = open(LOCK, encoding="utf-8").read()
    notice = open(NOTICE, encoding="utf-8").read()
    with tempfile.TemporaryDirectory() as tmp:
        print("rust_notice --check")
        check("this tree's Cargo.lock and notice match", LOCK, NOTICE, True, ["matches"])

        check("a linked crate's new version (serde 1.0.228 -> 1.0.229) fails",
              write(tmp, "l1", bump(lock, "serde", "1.0.228", "1.0.229")), NOTICE, False,
              ["not in the notice: serde 1.0.229", "not in Cargo.lock's graph: serde 1.0.228"])

        added = re.sub(r'(name = "ocbmd"\nversion = "[^"]+"\ndependencies = \[\n)', r'\1 "newcrate",\n', lock, count=1)
        added += ('\n[[package]]\nname = "newcrate"\nversion = "1.0.0"\n'
                  'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
        assert added.count('"newcrate"') == 2
        check("a crate added to ocbmd's graph fails", write(tmp, "l2", added), NOTICE, False,
              ["not in the notice: newcrate 1.0.0"])

        check("a build dependency's new version (autocfg 1.5.1 -> 1.5.2) fails",
              write(tmp, "l3", bump(lock, "autocfg", "1.5.1", "1.5.2")), NOTICE, False,
              ["not in the notice: autocfg 1.5.2"])

        check("a crate only the host tool links (rusb 0.9.4 -> 0.9.5) passes",
              write(tmp, "l4", bump(lock, "rusb", "0.9.4", "0.9.5")), NOTICE, True)

        short = re.sub(r"(?m)^aead 0\.5\.2\n", "", notice, count=1)
        assert short != notice
        check("a notice without a linked crate (aead) fails", LOCK, write(tmp, "n1", short), False,
              ["not in the notice: aead 0.5.2"])

        short = re.sub(r"(?m)^  version_check 0\.9\.5: .*\n", "", notice, count=1)
        assert short != notice
        check("a notice without a crate that puts no code in the programs (version_check) fails",
              LOCK, write(tmp, "n2", short), False, ["not in the notice: version_check 0.9.5"])

        check("no notice fails", LOCK, os.path.join(tmp, "missing"), False, ["no "])

    print("rust_notice_test: " + ("all passed" if not failures else f"{failures} FAILED"))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
