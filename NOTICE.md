# Third-party material and reference points

The code in this repository is original work. Nothing here is copied from another
project but the licence notices named below. Several external sources were used as
*reference* — to learn a wire format, a constant, or a behaviour — and are recorded here so
the distinction is on the record.

## Referenced, not incorporated

**Apple CarPlay Communication Plug-in SDK** — licensed first-party material accessed under
an active Apple Developer Program membership, used to check protocol conformance. It is not
redistributed here: the reference tree is outside this repository and excluded from it. See
`docs/ops/07_AUTHORIZATION.md` for the scope and authorization statement.

## Linked at build time, not vendored

**libfdk-aac 2.0.3** (Fraunhofer FDK AAC Codec Library) — the AAC-ELD encoder for the CarPlay
mic uplink links against it (`crates/vendor/eld-codec`, behind the `mic-uplink-eld` feature), so
the adapter's `carplayd` contains it. Its source is not included here and is built separately,
from tag `v2.0.3` of https://github.com/mstorsjo/fdk-aac. It is Fraunhofer's software under
Fraunhofer's own licence, which this dedication does not and cannot waive:

- the licence is [`ccpa/carplayd/fdk-aac.NOTICE`](ccpa/carplayd/fdk-aac.NOTICE), the library's
  `NOTICE` file verbatim;
- every installer image carries the same file as `tmp/ocbm/NOTICE.fdk-aac`, and each release's
  notes repeat it;
- each OCBM release from 1.0.5 on carries the library's source as it was built (a `git archive`
  of tag `v2.0.3`) as a release asset.

**musl** (the C standard library) — zig, the cross compiler and linker the adapter's programs
are built with (`zig cc`; `cargo-zigbuild` links the Rust programs with it), links its own copy
of musl statically into each of them: `ocbmd`, `btd`, `carplayd`, `iap2d`, `iap_role_switch` and
`ocbm-wpa_supplicant`. zig 0.17.0, which built `ocbmd`, `btd`, `carplayd` and
`ocbm-wpa_supplicant` as 3.0.0 ships them, carries musl 1.2.5 (Rust's own
`armv7-unknown-linux-musleabihf` target carries a musl 1.2.5 too; the build links zig's). musl's
source is in zig (`lib/libc/musl`), not here. It is its authors' software under the standard MIT
licence, which this dedication does not and cannot waive:

- the licence is musl's `COPYRIGHT` (its copyright notice, the MIT licence and the notices of
  the works musl includes), held verbatim, as zig 0.17.0 carries it, by
  [`ccpa/musl/musl.NOTICE`](ccpa/musl/musl.NOTICE); `tools/build_wpa_supplicant.sh` refuses to
  build while the notice does not hold its zig's `COPYRIGHT` word for word;
- every installer image from 3.0.0 on carries the same file as `tmp/ocbm/NOTICE.musl` (not
  placed on the adapter's flash), and each release's notes from 3.0.0 on repeat it.

**Crates from crates.io, the Rust standard library and zig's runtime** — `ocbmd`, `btd` and
`carplayd`, as `build.sh` builds them for `armv7-unknown-linux-musleabihf`, are static programs. Besides
this repository's own crates they hold about 80 crates from crates.io (most under MIT OR Apache-2.0,
some MIT only, the dalek crates and `subtle` BSD-3-Clause), the code two procedural macros generate
(`serde_derive`, `zeroize_derive`), the Rust standard library (compiled from the toolchain's source with
`-Z build-std`, with `compiler_builtins` and the crates.io crates it uses), LLVM's libunwind (which zig
builds for the standard library's unwinder) and zig's own runtime (compiler_rt and the parts of the C
library zig writes itself, MIT). Their sources are not here; `Cargo.lock` pins the crates. Each is its
authors' software under its own licence, which this dedication does not and cannot waive:

- the notice is [`ccpa/rust/rust.NOTICE`](ccpa/rust/rust.NOTICE): each component with its version,
  declared licence, source and copyright lines, then the licence texts it ships, each a byte copy of the
  file in its package, the toolchain or zig (identical texts once). `tools/rust_notice.py` writes it,
  offline, from cargo's own account of `build.sh`'s build (`cargo build --unit-graph`, `cargo tree`;
  nothing compiled) and says there how it decided what the programs hold (procedural macros listed, build
  and dev dependencies not). `tools/rust_notice.py --check`, in `tools/run_tests.sh` and CI, needs
  `Cargo.lock` alone and fails when it gives the programs a crate or version the notice does not name:
  write the notice again then;
- every installer image from 3.0.0 on carries the same file as `tmp/ocbm/NOTICE.rust` (not placed on
  the adapter's flash), and each release from 3.0.0 on attaches it as `NOTICE.rust`;
- it does not cover `iap2d` and `iap_role_switch`, which OCBM carries as 2.0.0's builds, made with
  another toolchain (`iap2d`'s `.comment` names rustc 1.101.0-nightly (1c3a65069 2026-11-02) and clang
  21.1.0, `iap_role_switch`'s clang 21.1.0; zig 0.17.0's is 22.1.8): the crates and runtime in those
  builds cannot be established from this tree.

## Built from unmodified source, not vendored

**wpa_supplicant 2.11 with libnl 3.12.0** — the Wi-Fi link's station, `ocbm-wpa_supplicant`
(`/usr/sbin/ocbm-wpa_supplicant` on the adapter), is wpa_supplicant 2.11 statically linked with
libnl 3.12.0 (its `libnl-3` and `libnl-genl-3`), both unmodified. Neither source is included here:
`tools/build_wpa_supplicant.sh` builds the program from the two release archives,
https://w1.fi/releases/wpa_supplicant-2.11.tar.gz and
https://github.com/thom311/libnl/releases/download/libnl3_12_0/libnl-3.12.0.tar.gz, each checked
against the SHA-256 pinned in the script, with zig 0.17.0, the compiler the shipped program was
built with, pinned there as well (the script refuses another zig). Each is its authors' software
under its own licence, which this dedication does not and cannot waive:

- wpa_supplicant: the BSD license (the one with the advertisement clause removed), in its
  `README`; libnl: the GNU Lesser General Public License, version 2.1, its `COPYING`;
- the notice is [`ccpa/wpa_supplicant/wpa_supplicant.NOTICE`](ccpa/wpa_supplicant/wpa_supplicant.NOTICE):
  that `README` and that `COPYING` verbatim (the build refuses archives whose texts it does not
  hold), libnl's copyright notices, where both sources are, and how to rebuild the program with
  a modified libnl (with zig 0.17.0);
- every installer image that carries the program carries the same file as
  `tmp/ocbm/NOTICE.wpa_supplicant` (not placed on the adapter's flash), and each release's notes
  repeat both licences;
- each OCBM release from 3.0.0 on that ships the program carries both archives as they were
  built, `wpa_supplicant-2.11.tar.gz` and `libnl-3.12.0.tar.gz`, as release assets.

## Patents

This dedication waives copyright. It grants no patent rights, and none are implied. Media
codecs (AAC, H.264, HEVC) and accessory authentication in this domain are patent-encumbered
independently of copyright; that is the user's responsibility to assess.
