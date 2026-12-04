#!/usr/bin/env python3
"""rust_notice.py — write, or check, ccpa/rust/rust.NOTICE: the third-party licences in OCBM's Rust programs.

    python3 -I tools/rust_notice.py            write ccpa/rust/rust.NOTICE (the toolchain, the registry and zig, offline)
    python3 -I tools/rust_notice.py --check    the notice still names Cargo.lock's crates (Cargo.lock alone)
    options: --lock FILE, --notice FILE (tools/rust_notice_test.py), --out FILE (write elsewhere)

ocbmd, btd and carplayd, as build.sh builds them (armv7-unknown-linux-musleabihf, release, the standard library compiled
from source with -Z build-std=std,panic_abort, linked by zig through cargo-zigbuild), are static programs. Besides OCBM's
own crates each holds crates from crates.io, the Rust standard library with the crates it uses, LLVM's libunwind (zig
builds it for the standard library's unwinder) and zig's own runtime. Their licences ask for each copyright notice and
licence text to go with the binaries. musl, libfdk-aac and wpa_supplicant have notices of their own (NOTICE.md).

What is in the programs is cargo's own account of build.sh's build: `cargo build --unit-graph` with build.sh's toolchain,
target, -Z build-std and packages (it compiles nothing), cross-checked against `cargo tree -e normal,no-proc-macro`:
  - linked: every library unit for the target reachable from the program, the standard library's included, except
    proc_macro, which cargo builds wherever it builds std (for procedural macros) and which none of these crates names;
  - procedural macros (serde_derive, zeroize_derive) run in the compiler and are not linked, but the code they generate
    is compiled into the programs: listed, in a section of their own; their own dependencies (proc-macro2, quote, syn,
    unicode-ident) only run inside them: not listed;
  - a build script runs on the build machine and is part of its crate, listed when the crate is linked; build
    dependencies (autocfg, rustc_version, semver, version_check) only probe the compiler for build scripts: not listed;
  - dev-dependencies, and the dependencies of other platforms or of features build.sh leaves off, are not built.
Every crate in Cargo.lock's graph from the three programs is in the notice, listed or named as one of these, so --check
needs Cargo.lock alone (no cargo, no registry sources, no toolchain): it fails when Cargo.lock gives the programs another
crate or version than the notice names, and the notice is then to be written again.

A crate's licence files: LICENSE*, LICENCE*, COPYING*, COPYRIGHT*, UNLICENSE*, NOTICE* at the top of its package (any
case), the files of a LICENSES directory there, and the file its manifest names as license-file. Each is printed as a byte
copy, identical texts once. A crate with none would fall back to the toolchain's own standard texts for its declared
licence (share/doc/rust/licenses/), and without those is listed as it is and reported. The standard library's own
notices come from the toolchain (share/doc/rust/COPYRIGHT-library.html, licenses/, the rust-src component), zig's from
the zig on PATH. No path from this machine is written into the notice.
"""
import html
import json
import os
import re
import subprocess
import sys
import textwrap
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
NOTICE = REPO / "ccpa" / "rust" / "rust.NOTICE"
LOCK = REPO / "Cargo.lock"
TARGET = "armv7-unknown-linux-musleabihf"
PROGRAMS = ("btd", "carplayd", "ocbmd")      # build.sh's Rust programs from this tree (iap2d ships as 2.0.0's build)
BUILD_STD = "std,panic_abort"                # build.sh's BOX_STD
CARGO = ["rustup", "run", "nightly", "cargo"]  # build.sh's BOX_CARGO
NOT_LINKED_STD = {"proc_macro"}              # built with std for procedural macros; none of the programs' crates names it
WIDTH = 120

LICENCE_NAME = re.compile(r"^(licen[cs]e|copying|copyright|unlicense|notice)", re.I)
# A copyright notice's line ("Copyright (c) 2016 ...", "Copyright 2014 ...", "© ..."), not licence prose that starts with
# the word ("copyright owner or ...", "COPYRIGHT HOLDERS AND ...") nor a template's placeholder.
COPYRIGHT_LINE = re.compile(r"^\s*(Copyright\b(?!\s+(owner|holder|notice|license|licence|and|law|statement)s?\b)"
                            r"|COPYRIGHT\s+(\([cC]\)|©|\d)|©|\([cC]\)\s*\d)")
PLACEHOLDER = re.compile(r"\[yyyy\]|\{yyyy\}|<year>|\[name of copyright owner\]|\{name of copyright owner\}"
                         r"|<copyright holders>", re.I)
CRATE = r"([A-Za-z0-9_.-]+) (\d+\.\d+\.\d+(?:[-+]\S*)?)"   # a crate's name and version, as the notice writes them

# Section headings: --check reads the crates of 1, 2 and 7, and nothing from 8 (the texts) on.
S_CRATES = "1. Crates from crates.io in the programs"
S_MACROS = "2. Procedural macros: the code they generate is in the programs"
S_STD = "3. The Rust standard library"
S_UNWIND = "4. LLVM's libunwind"
S_ZIG = "5. zig's runtime"
S_NOFILE = "6. No licence file in the package"
S_NOTIN = "7. Crates in Cargo.lock's graph that put no code in the programs"
S_TEXTS = "8. Licence texts"
CHECKED = (S_CRATES, S_MACROS, S_NOTIN)


def die(msg):
    sys.exit(f"rust_notice: {msg}")


# ---------------------------------------------------------------------------------------------------------------------
# Cargo.lock: all --check needs

def _unquote(s):
    s = s.strip()
    if len(s) >= 2 and s[0] == s[-1] == '"':
        return s[1:-1].replace('\\"', '"').replace("\\\\", "\\")
    return s


def read_lock(path):
    """Cargo.lock's packages: {(name, version): {"source": str or None, "deps": [spec, ...]}}."""
    pkgs, cur, deps = [], None, None
    for raw in Path(path).read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if deps is not None:                       # inside a dependencies array written one per line
            if line.startswith("]"):
                deps = None
            else:
                deps.append(_unquote(line.rstrip(",")))
            continue
        if line == "[[package]]":
            cur = {"deps": []}
            pkgs.append(cur)
            continue
        if line.startswith("["):                   # [metadata], [[patch.unused]]: not packages
            cur = None
            continue
        if cur is None or " = " not in line:
            continue
        key, val = (s.strip() for s in line.split(" = ", 1))
        if key == "dependencies":
            if val == "[":
                deps = cur["deps"]
            else:
                cur["deps"] = [_unquote(s) for s in re.findall(r'"(?:[^"\\]|\\.)*"', val)]
        else:
            cur[key] = _unquote(val)
    out = {}
    for p in pkgs:
        if "name" not in p or "version" not in p:
            die(f"{path}: a [[package]] without a name and a version")
        out[(p["name"], p["version"])] = {"source": p.get("source"), "deps": p["deps"]}
    return out


def lock_closure(lock, roots):
    """Every package Cargo.lock's dependency lists reach from the roots (all kinds, all platforms, all features)."""
    by_name = {}
    for name, version in lock:
        by_name.setdefault(name, []).append(version)

    def resolve(spec):
        parts = spec.split(" ")
        name = parts[0]
        if name not in by_name:
            die(f"Cargo.lock names {spec!r}, which it does not hold")
        if len(parts) == 1:
            if len(by_name[name]) != 1:
                die(f"Cargo.lock names {name!r} without a version, and holds {len(by_name[name])}")
            return (name, by_name[name][0])
        if (name, parts[1]) not in lock:
            die(f"Cargo.lock names {spec!r}, which it does not hold")
        return (name, parts[1])

    seen, stack = set(), [resolve(r) for r in roots]
    while stack:
        key = stack.pop()
        if key in seen:
            continue
        seen.add(key)
        stack.extend(resolve(d) for d in lock[key]["deps"])
    return seen


def lock_crates(lock_path):
    """The crates.io packages of Cargo.lock's graph from the programs: what the notice must account for."""
    lock = read_lock(lock_path)
    return {k for k in lock_closure(lock, PROGRAMS) if (lock[k]["source"] or "").startswith("registry+")}


def notice_crates(notice_path):
    """The crates the notice names in sections 1, 2 and 7: {(name, version): section}."""
    lines = Path(notice_path).read_bytes().decode("utf-8", "replace").splitlines()
    found, section = {}, None
    for i, line in enumerate(lines):
        under = lines[i + 1] if i + 1 < len(lines) else ""
        if re.fullmatch(r"\d\. .+", line) and under == "-" * len(line):
            if line == S_TEXTS:
                break
            section = line if line in CHECKED else None
            continue
        if section is None:
            continue
        m = re.fullmatch(f"  {CRATE}: .+" if section == S_NOTIN else CRATE, line)
        if m:
            key = (m.group(1), m.group(2))
            if key in found:
                die(f"{notice_path} names {key[0]} {key[1]} twice")
            found[key] = section
    return found


def check(lock_path, notice_path):
    if not Path(notice_path).is_file():
        die(f"no {notice_path}: write it with tools/rust_notice.py")
    want = lock_crates(lock_path)
    named = notice_crates(notice_path)
    missing = sorted(want - set(named))
    stale = sorted(set(named) - want)
    if missing or stale:
        for n, v in missing:
            print(f"  in Cargo.lock's graph, not in the notice: {n} {v}", file=sys.stderr)
        for n, v in stale:
            print(f"  in the notice, not in Cargo.lock's graph: {n} {v}", file=sys.stderr)
        die(f"{notice_path} does not match {lock_path}: write it again with tools/rust_notice.py "
            "(on the Mac that builds the release)")
    counts = {s: sum(1 for v in named.values() if v == s) for s in CHECKED}
    print(f"rust_notice: {Path(notice_path).name} matches {Path(lock_path).name}: {counts[S_CRATES]} linked crates, "
          f"{counts[S_MACROS]} procedural macros and {counts[S_NOTIN]} crates that put no code in the programs, "
          f"of {len(want)} in its graph")


# ---------------------------------------------------------------------------------------------------------------------
# Writing the notice: cargo, the registry, the toolchain, zig

def env():
    e = dict(os.environ)
    e["PATH"] = str(Path.home() / ".cargo" / "bin") + os.pathsep + e.get("PATH", "")   # as build.sh: rustup's cargo
    e["CARGO_NET_OFFLINE"] = "true"
    return e


def run(cmd, cwd=REPO):
    r = subprocess.run(cmd, cwd=cwd, env=env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if r.returncode != 0:
        die(f"{' '.join(cmd)} failed:\n{r.stderr.strip()}")
    return r.stdout


def check_build_sh():
    """The flags this file assumes are build.sh's: refuse to describe another build."""
    text = (REPO / "build.sh").read_text(encoding="utf-8")
    if f'BOX_STD="-Z build-std={BUILD_STD}"' not in text or 'BOX_CARGO="rustup run nightly cargo"' not in text:
        die("build.sh's BOX_CARGO or BOX_STD is not what this generator assumes: bring the two into step")
    for p in PROGRAMS:
        pat = rf"\$BOX_CARGO zigbuild \$BOX_STD --target {re.escape(TARGET)} --release -p {p}\s*$"
        if not re.search(pat, text, re.M):
            die(f"build.sh does not build {p} as `$BOX_CARGO zigbuild $BOX_STD --target {TARGET} --release -p {p}` "
                "(no other flags or features): bring this generator into step")


def unit_graph(program):
    out = run(CARGO + ["build", "--release", "--target", TARGET, f"-Zbuild-std={BUILD_STD}", "-Zunstable-options",
                       "--unit-graph", "--locked", "--offline", "-p", program])
    return json.loads(out)


def parse_pkg_id(pkg_id):
    """(kind, name or None, version, url path) of a cargo package id."""
    url, _, frag = pkg_id.partition("#")
    kind = "registry" if url.startswith("registry+") else "path" if url.startswith("path+file://") else "other"
    name, _, version = frag.rpartition("@")
    return kind, (name or None), version, url[len("path+file://"):] if kind == "path" else url


def package_root(src_path):
    d = Path(src_path).parent
    while not (d / "Cargo.toml").is_file():
        if d.parent == d:
            die(f"no Cargo.toml above {src_path}")
        d = d.parent
    return d


def linked_units(graph, sysroot):
    """The program's linked library units: {(kind, name, version): {"root", "crate", "direct", "std"}}, where kind is
    registry, std (the toolchain's in-tree crates) or ocbm (this tree's), and a crates.io crate is direct when OCBM's
    crates use it and std when the standard library does (cfg-if, libc and others are both, one package each)."""
    units = graph["units"]
    seen, stack = set(), list(graph["roots"])
    while stack:
        i = stack.pop()
        if i in seen:
            continue
        seen.add(i)
        for dep in units[i]["dependencies"]:
            u = units[dep["index"]]
            if u["mode"] == "build" and u["platform"] == TARGET and u["target"]["name"] not in NOT_LINKED_STD:
                stack.append(dep["index"])
    out = {}
    for i in seen:
        u = units[i]
        kind, name, version, where = parse_pkg_id(u["pkg_id"])
        root = package_root(u["target"]["src_path"])
        if name is None:
            name = Path(where).name
        if kind == "path":
            kind = "std" if Path(where).resolve().is_relative_to(sysroot) else "ocbm"
        elif kind != "registry":
            die(f"{u['pkg_id']}: neither crates.io nor a path; this generator knows no other source")
        entry = out.setdefault((kind, name, version),
                               {"root": root, "crate": u["target"]["name"], "direct": False, "std": False})
        entry["std" if u.get("is_std") else "direct"] = True
    return out


def tree(program, edges):
    """`cargo tree` for the target: {(name, version): is_proc_macro} of its crates.io packages."""
    out = run(CARGO + ["tree", "--locked", "--offline", "-p", program, "--target", TARGET, "-e", edges,
                       "--prefix", "none", "--no-dedupe", "-f", "{p}"])
    found = {}
    for line in out.splitlines():
        line = line.strip()
        if not line or " (/" in line:              # OCBM's own path crates
            continue
        m = re.fullmatch(r"(\S+) v(\S+)( \(proc-macro\))?( \(\*\))?", line)
        if not m:
            die(f"cargo tree printed {line!r}")
        found[(m.group(1), m.group(2))] = bool(m.group(3))
    return found


def manifest_fields(path):
    """name, version, license, repository and authors from a manifest's [package] table (enough TOML for these)."""
    fields, table, key, buf = {}, None, None, None
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if buf is not None:                        # a multi-line array
            buf.append(line)
            if line.startswith("]"):
                fields[key] = re.findall(r'"((?:[^"\\]|\\.)*)"', " ".join(buf))
                buf = None
            continue
        if line.startswith("["):
            table = line.strip("[]").strip()
            continue
        if table != "package" or "=" not in line:
            continue
        key, val = (s.strip() for s in line.split("=", 1))
        if val == "[":
            buf = []
        elif val.startswith("["):
            fields[key] = re.findall(r'"((?:[^"\\]|\\.)*)"', val)
        elif val.startswith('"') and not val.startswith('"""'):
            fields[key] = _unquote(val)
    return fields


def licence_files(root, licence_file=None):
    """A package's licence files, as (relative name, bytes), sorted."""
    names = set()
    for p in root.iterdir():
        if p.is_file() and LICENCE_NAME.match(p.name):
            names.add(p.name)
        elif p.is_dir() and p.name.lower() == "licenses":
            names.update(f"{p.name}/{q.name}" for q in p.iterdir() if q.is_file())
    if licence_file:
        names.add(str(Path(licence_file)))
    out = []
    for n in sorted(names):
        f = root / n
        if not f.is_file():
            die(f"{root.name}: its manifest names {n} as its licence file, and the package has none")
        out.append((n, f.read_bytes()))
    return out


def copyright_lines(texts):
    """The copyright notices' lines in licence texts ((label, bytes, ...) tuples), each once, in order."""
    out = []
    for text in texts:
        for line in text[1].decode("utf-8", "replace").splitlines():
            if COPYRIGHT_LINE.match(line) and not PLACEHOLDER.search(line):
                s = " ".join(line.split())
                if s not in out:
                    out.append(s)
    return out


def no_email(people):
    """Manifest authors without their e-mail addresses (the notice carries only those the licence texts hold)."""
    out = []
    for a in people:
        a = re.sub(r"<[^>]*>|\(?\b[^\s()<>@]+@[^\s()<>@]+\.[^\s()<>@]+\)?", "", a)
        a = " ".join(a.split())
        if a and a not in out:
            out.append(a)
    return out


def spdx_ids(expr):
    return sorted({t for t in re.findall(r"[A-Za-z0-9.+-]+", expr) if t not in ("AND", "OR", "WITH")})


def std_in_tree(page):
    """The in-tree entries of the toolchain's COPYRIGHT-library.html: (depth, names, licence, [copyright])."""
    a = page.find('<h2 id="in-tree-files">')
    b = page.find('<h2 id="out-of-tree-dependencies">')
    if a < 0 or b < a:
        die("the toolchain's COPYRIGHT-library.html has no in-tree section where this generator looks for it")
    sec = page[a:b]
    starts = [m.start() for m in re.finditer(r"<b>File/Directory:</b>", sec)] + [len(sec)]
    out = []
    for s, e in zip(starts, starts[1:]):
        head, _, body = sec[s:e].partition("</p>")
        names = [html.unescape(n) for n in re.findall(r"<code>(.*?)</code>", head, re.S)]
        lic = re.search(r"<b>License:</b>\s*(.*?)\s*</p>", body, re.S)
        cps = [html.unescape(" ".join(c.split())) for c in re.findall(r"<b>Copyright:</b>\s*(.*?)\s*</p>", body, re.S)]
        depth = sec[:s].count("<div") - sec[:s].count("</div")
        if not lic:
            die("an in-tree entry of the toolchain's COPYRIGHT-library.html has no licence")
        out.append((depth, names, html.unescape(" ".join(lic.group(1).split())), cps))
    if not out:
        die("the toolchain's COPYRIGHT-library.html lists no in-tree files")
    return out


def zig_info():
    version = run(["zig", "version"]).strip()
    m = re.search(r'\.lib_dir = "([^"]+)"', run(["zig", "env"]))
    if not m:
        die("`zig env` gives no lib_dir")
    lib = Path(m.group(1))
    licence = next((d / "LICENSE" for d in (lib.parent, lib.parent.parent) if (d / "LICENSE").is_file()), None)
    if licence is None or not (lib / "libunwind" / "LICENSE.TXT").is_file() or not (lib / "compiler_rt").is_dir():
        die(f"zig {version}: no LICENSE beside its lib, or no lib/libunwind/LICENSE.TXT or lib/compiler_rt")
    return version, lib, licence


class Comp:
    def __init__(self, name, version, licence, programs, **kw):
        self.name, self.version, self.licence, self.programs = name, version, licence, programs
        self.source = kw.get("source", "")
        self.repository = kw.get("repository", "")
        self.std = kw.get("std", False)            # the standard library uses it too
        self.texts = kw.get("texts", [])           # [(label, bytes, origin)]
        self.copyright = kw.get("copyright", [])
        self.authors = kw.get("authors", [])
        self.extra = kw.get("extra", [])           # further lines, already formatted
        self.in_line = kw.get("in_line", "")
        self.nofile = kw.get("nofile", False)


def wrap(text, indent="", sub=None):
    return textwrap.fill(text, WIDTH, initial_indent=indent, subsequent_indent=indent if sub is None else sub,
                         break_long_words=False, break_on_hyphens=False)


def generate(out_path):
    check_build_sh()
    rustc = run(["rustup", "run", "nightly", "rustc", "-vV"])
    info = dict(l.split(": ", 1) for l in rustc.splitlines() if ": " in l)
    rust_version = f"{info['release']} ({info['commit-hash'][:9]} {info['commit-date']})"
    sysroot = Path(run(["rustup", "run", "nightly", "rustc", "--print", "sysroot"]).strip()).resolve()
    rust_doc = sysroot / "share" / "doc" / "rust"
    rust_src = sysroot / "lib" / "rustlib" / "src" / "rust" / "library"
    for need in (rust_doc / "COPYRIGHT-library.html", rust_doc / "licenses", rust_src / "std" / "Cargo.toml"):
        if not need.exists():
            die(f"the nightly toolchain has no {need.relative_to(sysroot)} (rust-src, and its docs)")
    zig_version, zig_lib, zig_licence = zig_info()
    std_licences = {p.stem: p for p in sorted((rust_doc / "licenses").glob("*.txt"))}

    # What each program links, by cargo's unit graph, cross-checked with cargo tree; and what it does not.
    linked, macros, pm_side, build_side = {}, {}, set(), set()
    for prog in PROGRAMS:
        units = linked_units(unit_graph(prog), sysroot)
        for key, val in units.items():
            entry = linked.setdefault(key, {"root": val["root"], "crate": val["crate"], "programs": set(),
                                            "direct": False, "via_std": False})
            entry["programs"].add(prog)
            entry["direct"] |= val["direct"]
            entry["via_std"] |= val["std"]
        direct = {(n, v) for (k, n, v), val in units.items() if k == "registry" and val["direct"]}
        t_linked = tree(prog, "normal,no-proc-macro")
        if direct != set(t_linked):
            die(f"{prog}: the unit graph and cargo tree disagree on its crates: "
                f"{sorted(direct ^ set(t_linked))}")
        t_normal = tree(prog, "normal")
        t_build = tree(prog, "normal,build")
        for key, is_pm in t_normal.items():
            if key in direct:
                continue
            if is_pm:
                macros.setdefault(key, set()).add(prog)
            else:
                pm_side.add(key)
        build_side.update(k for k in t_build if k not in t_normal)

    meta = json.loads(run(CARGO + ["metadata", "--format-version", "1", "--offline", "--locked",
                                   "--filter-platform", TARGET]))
    by_id = {(p["name"], p["version"]): p for p in meta["packages"] if p["source"]}

    def registry_meta(name, version, root):
        p = by_id.get((name, version))
        if p is None:                              # a crate only the standard library uses: not in this workspace
            p = json.loads(run(CARGO + ["metadata", "--format-version", "1", "--offline", "--no-deps",
                                        "--manifest-path", str(root / "Cargo.toml")]))["packages"][0]
        return p

    nofile = []

    def crate_comp(name, version, root, programs, in_line, std=False):
        p = registry_meta(name, version, root)
        named = Path(p["license_file"]) if p.get("license_file") else None
        files = licence_files(root, named and (named.relative_to(root) if named.is_absolute() else named))
        texts = [(f, data, f"{name}-{version}/{f}") for f, data in files]
        comp = Comp(name, version, p.get("license") or "(none declared)", programs, std=std, in_line=in_line,
                    source=f"https://crates.io/crates/{name}/{version}",
                    repository=p.get("repository") or p.get("homepage") or "",
                    copyright=copyright_lines(texts), authors=no_email(p.get("authors") or []))
        if not files:
            ids = spdx_ids(p.get("license") or "")
            comp.nofile = True
            if ids and all(i in std_licences for i in ids):
                comp.texts = [(f"{i} (the toolchain's standard text)", std_licences[i].read_bytes(),
                               f"Rust {rust_version}: share/doc/rust/licenses/{i}.txt") for i in ids]
            nofile.append(comp)
        else:
            comp.texts = texts
        return comp

    lock = read_lock(LOCK)
    closure = {k for k in lock_closure(lock, PROGRAMS) if (lock[k]["source"] or "").startswith("registry+")}
    direct_keys = {(n, v) for (k, n, v), e in linked.items() if k == "registry" and e["direct"]}
    std_only = {(n, v) for (k, n, v), e in linked.items() if k == "registry" and not e["direct"]}
    for key in sorted((direct_keys | set(macros) | pm_side | build_side) - closure):
        die(f"cargo puts {key[0]} {key[1]} in the build, and Cargo.lock's graph from {PROGRAMS} does not reach it")
    for key in sorted(std_only & closure):
        die(f"{key[0]} {key[1]} is in Cargo.lock's graph but linked only through the standard library: decide by hand")

    def programs_of(key):
        return sorted(linked[key]["programs"])

    crates = []
    for (kind, name, version), e in sorted(linked.items(), key=lambda kv: (kv[0][1].lower(), kv[0][2])):
        if kind != "registry" or not e["direct"]:
            continue
        progs = programs_of((kind, name, version))
        in_line = ", ".join(progs) + (" (and the standard library uses it)" if e["via_std"] else "")
        crates.append(crate_comp(name, version, e["root"], progs, in_line, std=e["via_std"]))

    macro_comps = []
    for (name, version), progs in sorted(macros.items(), key=lambda kv: (kv[0][0].lower(), kv[0][1])):
        root = Path(by_id[(name, version)]["manifest_path"]).parent
        macro_comps.append(crate_comp(name, version, root, sorted(progs),
                                      ", ".join(sorted(progs)) + " (the code it generates)"))

    # The standard library: its in-tree crates, compiler_builtins, and the crates.io crates only it uses.
    std_units = {k: e for k, e in linked.items() if k[0] == "std"}
    every = sorted({p for e in linked.values() for p in e["programs"]})
    std_crates = sorted(e["crate"] for (k, n, v), e in std_units.items() if n != "compiler_builtins")
    std_manifest = manifest_fields(rust_src / "std" / "Cargo.toml")
    page = (rust_doc / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    entries = std_in_tree(page)
    extra = ["copyright and licences of its in-tree files, as the toolchain's share/doc/rust/COPYRIGHT-library.html "
             "gives them (an indented entry is an exception within the one above it):"]
    std_ids = set()
    for depth, names, lic, cps in entries:
        std_ids.update(spdx_ids(lic))
        where = ", ".join(names) if names else "(files it does not name)"
        extra.append(wrap(f"{where}: {lic}; " + "; ".join(cps), "    " + "  " * (depth - 1),
                          "    " + "  " * (depth - 1) + "    "))
    for i in sorted(std_ids):
        if i not in std_licences:
            die(f"the standard library names {i}, and the toolchain's share/doc/rust/licenses/ has no {i}.txt")
    std_comp = Comp("The Rust standard library", rust_version, std_manifest.get("license", ""), every,
                    in_line=", ".join(every), source="the toolchain's rust-src component (library/)",
                    repository=std_manifest.get("repository", ""), extra=extra,
                    texts=[(i, std_licences[i].read_bytes(), f"Rust {rust_version}: share/doc/rust/licenses/{i}.txt")
                           for i in sorted(std_ids)])
    std_comp.crates = std_crates

    cb = [(k, e) for k, e in std_units.items() if k[1] == "compiler_builtins"]
    if len(cb) != 1:
        die("the standard library links no compiler_builtins, or more than one")
    (_, _, cb_version), cb_e = cb[0]
    cb_manifest = manifest_fields(cb_e["root"] / "Cargo.toml")
    cb_dir = cb_e["root"].parent                       # library/compiler-builtins: LICENSE.txt, libm/LICENSE.txt
    cb_texts = [(str(f.relative_to(cb_dir)), f.read_bytes(), f"Rust {rust_version}: lib/rustlib/src/rust/library/"
                 f"compiler-builtins/{f.relative_to(cb_dir)}")
                for f in (cb_dir / "LICENSE.txt", cb_dir / "libm" / "LICENSE.txt") if f.is_file()]
    if not cb_texts:
        die("the toolchain's library/compiler-builtins has no LICENSE.txt")
    cb_comp = Comp("compiler_builtins", cb_version, cb_manifest.get("license", ""), every, in_line=", ".join(every),
                   source="the toolchain's rust-src component (library/compiler-builtins)",
                   repository=cb_manifest.get("repository", ""), texts=cb_texts,
                   copyright=copyright_lines(cb_texts), authors=no_email(cb_manifest.get("authors", [])),
                   extra=["the bundled math module is the libm crate's (libm/LICENSE.txt)"])

    std_deps = []
    for (kind, name, version), e in sorted(linked.items(), key=lambda kv: (kv[0][1].lower(), kv[0][2])):
        if kind == "registry" and not e["direct"]:
            progs = programs_of((kind, name, version))
            std_deps.append(crate_comp(name, version, e["root"], progs,
                                       ", ".join(progs) + ", through the standard library"))
    shared = [c for c in crates if c.std]

    unwind_txt = zig_lib / "libunwind" / "LICENSE.TXT"
    unwind_texts = [("LICENSE.TXT", unwind_txt.read_bytes(), f"zig {zig_version}: lib/libunwind/LICENSE.TXT")]
    unwind = Comp("LLVM libunwind", f"as zig {zig_version} carries it", "Apache-2.0 WITH LLVM-exception", every,
                  in_line=", ".join(every) + ": the unwinder the standard library's unwind crate links (-lunwind), "
                          f"which zig builds from its own copy (lib/libunwind)",
                  source=f"zig {zig_version}: lib/libunwind", repository="https://github.com/llvm/llvm-project",
                  texts=unwind_texts, copyright=copyright_lines(unwind_texts))
    zig_texts = [("LICENSE", zig_licence.read_bytes(), f"zig {zig_version}: LICENSE")]
    zig = Comp("zig's runtime", zig_version, "MIT", every,
               in_line=", ".join(every) + ": compiler_rt (lib/compiler_rt) and the parts of the C library zig "
                       "writes itself (lib/c.zig, lib/c), which zig links into every program it links",
               source=f"zig {zig_version}", repository="https://ziglang.org", texts=zig_texts,
               copyright=copyright_lines(zig_texts))

    # Section 7: the rest of Cargo.lock's graph, by why it puts no code in the programs.
    placed = direct_keys | set(macros)
    notin = []
    for key in sorted(closure - placed, key=lambda k: (k[0].lower(), k[1])):
        why = "macro dependency" if key in pm_side else "build dependency" if key in build_side else "not built"
        notin.append((key, why))

    # Licence texts: each distinct text once, numbered in order of first use.
    order = crates + macro_comps + [std_comp, cb_comp] + std_deps + [unwind, zig]
    ids, origins, bodies = {}, {}, []
    for c in order:
        refs = []
        for label, data, origin in c.texts:
            if data not in ids:
                ids[data] = f"T{len(ids) + 1}"
                bodies.append(data)
                origins[data] = []
            origins[data].append(origin)
            refs.append(f"{label} [{ids[data]}]")
        c.refs = refs

    ocbm = sorted({n for (k, n, v) in linked if k == "ocbm"})
    n_comp = len(order)
    n_mac = len(macro_comps)
    macros_say = (f"the code {'no one two three four five six seven eight nine'.split()[n_mac] if n_mac < 10 else n_mac}"
                  f" procedural macro{'' if n_mac == 1 else 's'} generate{'s' if n_mac == 1 else ''}")
    out = []
    w = out.append
    title = "ocbmd, btd and carplayd: the crates, the Rust standard library and zig's runtime in them"
    w(title)
    w("=" * len(title))
    w("")
    w(wrap(f"/usr/sbin/ocbmd, /usr/sbin/btd and /usr/sbin/carplayd, OCBM's Rust programs on the adapter, are built by "
           f"build.sh in enigy/ocbm (https://github.com/enigy/ocbm) for {TARGET}: Rust {rust_version}, with the "
           f"standard library compiled from source (-Z build-std={BUILD_STD}), linked by zig {zig_version} through "
           "cargo-zigbuild. Each is one static program. Besides OCBM's own crates, which are in the public domain (the "
           f"repository's LICENSE, the Unlicense: {', '.join(ocbm)}), they hold the third-party code listed here: "
           f"crates from crates.io ({S_CRATES[0]}), {macros_say} ({S_MACROS[0]}), the Rust "
           f"standard library with the crates it uses ({S_STD[0]}), LLVM's libunwind ({S_UNWIND[0]}) and zig's "
           f"runtime ({S_ZIG[0]}). Their licences ask that each copyright notice and licence text go with the "
           f"programs: every entry names its own texts, which follow in {S_TEXTS[0]}, each distinct text once. musl, "
           "libfdk-aac and wpa_supplicant have notices of their own (NOTICE.musl, NOTICE.fdk-aac, "
           "NOTICE.wpa_supplicant)."))
    w("")
    w(wrap("This file covers the three programs as this tree builds them. It does not cover /usr/sbin/iap2d and "
           "/usr/bin/iap_role_switch, which OCBM carries as 2.0.0's builds, made with another toolchain: the crates and "
           "runtime in those builds cannot be established from this tree."))
    w("")
    w(wrap(f"{n_comp} components, {len(bodies)} distinct licence texts. Written by tools/rust_notice.py from Cargo.lock "
           "and cargo's own account of build.sh's build (cargo build --unit-graph and cargo tree with build.sh's target, "
           "flags and features; nothing compiled), offline. Every licence text is a byte copy of a file in the crate's "
           "package as the cargo registry holds it, in the Rust toolchain or in zig, named above it. Do not edit by "
           "hand: tools/rust_notice.py --check (in tools/run_tests.sh and CI) fails when Cargo.lock gives the programs "
           "another crate or version than this file names."))

    def section(head):
        w("")
        w("")
        w(head)
        w("-" * len(head))
        w("")

    def entry(c):
        w(f"{c.name} {c.version}")
        w(wrap(f"licence: {c.licence}", "  ", "      "))
        if getattr(c, "crates", None):
            w(wrap("crates: " + ", ".join(c.crates), "  ", "      "))
        w(wrap(f"source: {c.source}", "  ", "      "))
        if c.repository:
            w(wrap(f"repository: {c.repository}", "  ", "      "))
        w(wrap(f"in: {c.in_line}", "  ", "      "))
        if c.copyright:
            for i, line in enumerate(c.copyright):
                w(wrap(("copyright: " if i == 0 else "           ") + line, "  ", "             "))
        elif not c.extra:
            w("  copyright: none in its licence files")
        if c.authors:
            w(wrap("authors: " + ", ".join(c.authors), "  ", "      "))
        for line in c.extra:
            w(line if line.startswith("    ") else wrap(line, "  ", "      "))
        if c.nofile:
            w(wrap("texts: no licence file in the package (" + S_NOFILE[0] + ")" +
                   (": " + ", ".join(c.refs) if c.refs else ""), "  ", "      "))
        else:
            w(wrap("texts: " + ", ".join(c.refs), "  ", "      "))
        w("")

    section(S_CRATES)
    w(wrap(f"{len(crates)} crates, each linked into the programs named on its in line."))
    w("")
    for c in crates:
        entry(c)
    section(S_MACROS)
    w(wrap("A procedural macro runs in the compiler, on the build machine, and is not linked; the code it generates "
           "from the crates that use it is compiled into the programs, so it is listed. Its own dependencies only run "
           f"inside it ({S_NOTIN[0]})."))
    w("")
    for c in macro_comps:
        entry(c)
    section(S_STD)
    w(wrap(f"Compiled from the toolchain's own source (rust-src) for each program, with build.sh's -Z "
           f"build-std={BUILD_STD}. Besides its in-tree crates and compiler_builtins it uses crates from crates.io: "
           + ", ".join(f"{c.name} {c.version}" for c in std_deps) + ", listed here, and "
           + ", ".join(f"{c.name} {c.version}" for c in shared) + f", which the programs link too ({S_CRATES[0]})."))
    w("")
    for c in [std_comp, cb_comp] + std_deps:
        entry(c)
    section(S_UNWIND)
    entry(unwind)
    section(S_ZIG)
    entry(zig)
    section(S_NOFILE)
    if nofile:
        for c in nofile:
            w(wrap(f"{c.name} {c.version}: {c.licence}; {c.repository or 'no repository given'}; " +
                   ("the toolchain's standard texts: " + ", ".join(c.refs) if c.texts else "no text found"), "  ",
                   "      "))
    else:
        w(wrap("None: every component ships at least one licence file in its package."))
    section(S_NOTIN)
    w(wrap("Cargo.lock's graph from the three programs holds these crates too. None of their code is in the programs. "
           "A build dependency runs only in a build script, on the build machine, to probe the compiler (the build "
           "script is part of its own crate, listed above when that crate is linked); a macro dependency runs only "
           f"inside a procedural macro, in the compiler; one not built is not compiled for {TARGET} with build.sh's "
           "features at all (another platform's dependency, an optional one left off, or a dev-dependency)."))
    w("")
    for (name, version), why in notin:
        w(wrap(f"{name} {version}: {why}", "  ", "      "))
    section(S_TEXTS)
    w(wrap("Each text is a byte copy of the files named above it, which hold the same bytes: a crate's as "
           "<crate>-<version>/<file> in its package, the toolchain's and zig's as their own paths."))
    for data in bodies:
        tid = ids[data]
        w("")
        w(f"=== [{tid}] ===")
        w(wrap("files: " + ", ".join(origins[data]), "", "       "))
        w("---")
        out_bytes = data if data.endswith(b"\n") else data + b"\n"
        w(out_bytes)                               # bytes, joined below
        w(f"=== end of [{tid}] ===")

    blob = b"".join(p if isinstance(p, bytes) else (p + "\n").encode("utf-8") for p in out)
    for private in {str(Path.home()), str(sysroot), str(REPO)}:
        if private.encode() in blob:
            die(f"the notice would hold a path from this machine ({private}): refusing")
    Path(out_path).parent.mkdir(parents=True, exist_ok=True)
    Path(out_path).write_bytes(blob)
    print(f"rust_notice: wrote {out_path}: {n_comp} components ({len(crates)} crates, {len(macro_comps)} procedural "
          f"macros, the standard library with compiler_builtins and {len(std_deps)} crates of its own, libunwind, zig's "
          f"runtime), {len(bodies)} distinct texts, {len(blob)} bytes; {len(notin)} crates of Cargo.lock's graph put no "
          f"code in the programs; {len(nofile)} without a licence file")
    for c in nofile:
        print(f"rust_notice: no licence file in {c.name} {c.version} ({c.licence})"
              + ("" if c.texts else ": no standard text found, listed as it is"), file=sys.stderr)


def main(argv):
    args = argv[1:]
    opts = {"--lock": LOCK, "--notice": NOTICE, "--out": None}
    mode = "write"
    while args:
        a = args.pop(0)
        if a == "--check":
            mode = "check"
        elif a in opts and args:
            opts[a] = Path(args.pop(0))
        else:
            sys.exit(__doc__.split("\n\n")[0])
    if mode == "check":
        check(opts["--lock"], opts["--notice"])
    else:
        generate(opts["--out"] or opts["--notice"])


if __name__ == "__main__":
    main(sys.argv)
