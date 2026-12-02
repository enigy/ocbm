#!/usr/bin/env python3
"""rust_notice_test.py — tools/rust_notice.py --check against this tree, and against altered copies of its inputs.

    python3 -I tools/rust_notice_test.py

The check reads Cargo.lock and ccpa/rust/rust.NOTICE only (no cargo, no registry sources, no toolchain), so this runs
on a bare checkout as CI has it: the tree's own pair passes; a linked crate's new version, a build dependency's new
version, a crate added to a program's graph, and a notice short of a linked crate or of one that puts no code in the
programs each fail; a new version of a crate only the host tool links passes. The crates it alters are picked from the
tree's own Cargo.lock and notice, so the cases hold after the lock changes and the notice is written again.
"""
import importlib.util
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

sys.dont_write_bytecode = True                 # no tools/__pycache__ left in the tree
spec = importlib.util.spec_from_file_location("rust_notice", TOOL)
rn = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rn)

failures = 0


def result(ok, name, detail=""):
    global failures
    print(f"  {'ok  ' if ok else 'FAIL'} {name}")
    if not ok:
        failures += 1
        if detail:
            print("       " + detail.strip().replace("\n", "\n       "))


def check(name, lock, notice, want_ok, want_text=()):
    r = subprocess.run([sys.executable, "-I", TOOL, "--check", "--lock", lock, "--notice", notice],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    result((r.returncode == 0) == want_ok and all(t in r.stdout for t in want_text), name, r.stdout)


def write(tmp, name, text):
    path = os.path.join(tmp, name)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    return path


def bumped(version):
    """The next patch version: 1.0.228 -> 1.0.229, 0.9.34+deprecated -> 0.9.35+deprecated."""
    m = re.fullmatch(r"(\d+\.\d+\.)(\d+)(.*)", version)
    return f"{m.group(1)}{int(m.group(2)) + 1}{m.group(3)}"


def bump(lock, name, old):
    """Cargo.lock with one package's version moved on, as `cargo update -p` would write it."""
    new = bumped(old)
    text = lock.replace(f'name = "{name}"\nversion = "{old}"\n', f'name = "{name}"\nversion = "{new}"\n')
    return text.replace(f'"{name} {old}"', f'"{name} {new}"'), new


def pick(candidates, prefer):
    """One of the candidates, (name, version) pairs: the preferred name when there, else the first by name."""
    for key in sorted(candidates):
        if key[0] == prefer:
            return key
    return sorted(candidates)[0] if candidates else None


def main():
    lock = open(LOCK, encoding="utf-8").read()
    notice = open(NOTICE, encoding="utf-8").read()
    named = rn.notice_crates(NOTICE)
    parsed = rn.read_lock(LOCK)
    graph = rn.lock_crates(LOCK)
    linked = pick({k for k, s in named.items() if s == rn.S_CRATES and k in graph}, "serde")
    builddep = pick({k for k, s in named.items() if s == rn.S_NOTIN and k in graph
                     and re.search(rf"(?m)^  {re.escape(k[0])} {re.escape(k[1])}: build dependency$", notice)}, "autocfg")
    names_in_graph = {n for n, _ in graph}
    host_only = pick({k for k, p in parsed.items() if (p["source"] or "").startswith("registry+")
                      and k not in graph and k[0] not in names_in_graph}, "rusb")

    print("rust_notice --check")
    result(linked is not None and builddep is not None, "the notice names a linked crate and a build dependency")
    if linked is None or builddep is None:
        return 1
    with tempfile.TemporaryDirectory() as tmp:
        check("this tree's Cargo.lock and notice match", LOCK, NOTICE, True, ["matches"])

        text, new = bump(lock, *linked)
        check(f"a linked crate's new version ({linked[0]} {linked[1]} -> {new}) fails", write(tmp, "l1", text), NOTICE,
              False, [f"not in the notice: {linked[0]} {new}", f"not in Cargo.lock's graph: {linked[0]} {linked[1]}"])

        text, new = bump(lock, *builddep)
        check(f"a build dependency's new version ({builddep[0]} {builddep[1]} -> {new}) fails",
              write(tmp, "l2", text), NOTICE, False, [f"not in the notice: {builddep[0]} {new}"])

        added = re.sub(r'(name = "ocbmd"\nversion = "[^"]+"\ndependencies = \[\n)', r'\1 "newcrate",\n', lock, count=1)
        added += ('\n[[package]]\nname = "newcrate"\nversion = "1.0.0"\n'
                  'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
        result(added.count('"newcrate"') == 2, "  (newcrate added to ocbmd's dependencies in the altered lock)")
        check("a crate added to ocbmd's graph fails", write(tmp, "l3", added), NOTICE, False,
              ["not in the notice: newcrate 1.0.0"])

        if host_only:
            text, new = bump(lock, *host_only)
            check(f"a crate only the host tool links ({host_only[0]} {host_only[1]} -> {new}) passes",
                  write(tmp, "l4", text), NOTICE, True)

        short = re.sub(rf"(?m)^{re.escape(linked[0])} {re.escape(linked[1])}\n", "", notice, count=1)
        result(short != notice, f"  ({linked[0]}'s entry taken out of the altered notice)")
        check(f"a notice without a linked crate ({linked[0]}) fails", LOCK, write(tmp, "n1", short), False,
              [f"not in the notice: {linked[0]} {linked[1]}"])

        short = re.sub(rf"(?m)^  {re.escape(builddep[0])} {re.escape(builddep[1])}: .*\n", "", notice, count=1)
        result(short != notice, f"  ({builddep[0]}'s line taken out of the altered notice)")
        check(f"a notice without a crate that puts no code in the programs ({builddep[0]}) fails",
              LOCK, write(tmp, "n2", short), False, [f"not in the notice: {builddep[0]} {builddep[1]}"])

        check("no notice fails", LOCK, os.path.join(tmp, "missing"), False, ["no "])

    print("rust_notice_test: " + ("all passed" if not failures else f"{failures} FAILED"))
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
