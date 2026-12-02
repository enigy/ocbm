#!/usr/bin/env bash
# make_ocbm_installer.sh — build the one-file OCBM installer (A15W_Update.img) that converts a STOCK
# CPC200-CCPA on Carlinkit 2025.10.15.1127 from a USB stick or over USB from Carlink3.
#
#   tools/make_ocbm_installer.sh [OUT_DIR]   # default ~/.cache/carlink-artifacts/ocbm_installer
#   tools/make_ocbm_installer.sh --list      # print the payload's on-box paths
#   tools/make_ocbm_installer.sh --sources   # print SOURCE|PATH-ON-BOX for each payload file
#
# Stages tmp/once.sh + tmp/finish.sh (Stage A, ccpa/installer/) and tmp/ocbm/: the box binaries and
# scripts (tools/ocbm_installer_test.sh pins the set), the Stage B/C scripts, prune.list, identity.list,
# NOTICE.fdk-aac (Fraunhofer's licence for the libfdk-aac carplayd links, verbatim; not placed), NOTICE.musl
# (ccpa/musl/musl.NOTICE: musl's COPYRIGHT verbatim, the MIT licence of the C library zig links into every program;
# not placed) and NOTICE.rust (ccpa/rust/rust.NOTICE, written by tools/rust_notice.py: the licences of the crates, the
# Rust standard library and zig's runtime in ocbmd, btd and carplayd; not placed), and with the supplicant
# NOTICE.wpa_supplicant (ccpa/wpa_supplicant/wpa_supplicant.NOTICE: wpa_supplicant's BSD licence and libnl's LGPL-2.1,
# their texts verbatim, with where the source is and how to rebuild with a modified libnl; not placed). Writes
# tmp/ocbm/VERSION, BUDGET (flash the payload needs on JFFS2) and SHA256SUMS, then wraps the tree with
# make_update_img.sh. Build the box binaries first (build.sh).
#
# Overrides for tools/ocbm_installer_test.sh: BIN_DIR, IRS_BIN, INSTALLER_DIR, WPA_INSTALL_DIR, WPA_NOTICE, MUSL_NOTICE,
# RUST_NOTICE.
#
# The supplicant is in every payload (--list and --sources name it whether built or not), and the build refuses when
# tools/build_wpa_supplicant.sh has not built it, but for a bench build that asks for none by name:
#
#   OCBM_BENCH_WITHOUT_SUPPLICANT=1 tools/make_ocbm_installer.sh ...   # NEVER a release: the hotspot mode cannot join
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${BIN_DIR:-$REPO/target/armv7-unknown-linux-musleabihf/release}"
IRS_BIN="${IRS_BIN:-$REPO/accessory_init/iap_role_switch.armv7}"
INSTALLER_DIR="${INSTALLER_DIR:-$REPO/ccpa/installer}"
# The Wi-Fi link's supplicant, built by tools/build_wpa_supplicant.sh (its sources are not in the repository), and its
# notice, which travels with it as libfdk-aac's does with carplayd.
WPA_INSTALL_DIR="${WPA_INSTALL_DIR:-$REPO/scratchpad/wpa/install}"
WPA_NOTICE="${WPA_NOTICE:-$REPO/ccpa/wpa_supplicant/wpa_supplicant.NOTICE}"
# A payload without the supplicant is a bench build's alone, asked for by name (the release review's R3, 2 Dec 2026):
# the image and the update package took it only where the gitignored $WPA_INSTALL_DIR held it, so a release built from a
# checkout where tools/build_wpa_supplicant.sh had not run shipped without the station program, with one line on stderr
# (the hotspot mode then never joins), and its published sums could not be put right without another release.
no_supplicant() { [ "${OCBM_BENCH_WITHOUT_SUPPLICANT:-}" = 1 ]; }
# musl's notice: zig links its copy of musl, the C library, into every program in the payload (2 Dec 2026).
MUSL_NOTICE="${MUSL_NOTICE:-$REPO/ccpa/musl/musl.NOTICE}"
# The Rust programs' notice: the crates, the standard library and zig's runtime ocbmd, btd and carplayd link (2 Dec 2026).
RUST_NOTICE="${RUST_NOTICE:-$REPO/ccpa/rust/rust.NOTICE}"

die() { printf 'make_ocbm_installer: %s\n' "$*" >&2; exit 1; }

payload() {  # SOURCE|PATH-ON-BOX: the programs and boot scripts, then Stage B/C
  local b s
  for b in ocbmd iap2d carplayd btd; do echo "$BIN_DIR/$b|usr/sbin/$b"; done
  echo "$IRS_BIN|usr/bin/iap_role_switch"
  echo "$REPO/ccpa/rootfs/script/ocbm_boot.sh|script/ocbm_boot.sh"
  echo "$REPO/tools/run_ocbmd.sh|script/run_ocbmd.sh"
  for s in radio_detect radio_hal radio_ap_up; do echo "$REPO/ccpa/rootfs/script/$s.sh|script/$s.sh"; done
  # The Wi-Fi link's station keeper and its DHCP hook: inert until /etc/ocbm/wifi_link names a hotspot. Its supplicant,
  # which tools/build_wpa_supplicant.sh builds, as usr/sbin/ocbm-wpa_supplicant (but for a bench build without it, by
  # name: above): never usr/sbin/wpa_supplicant, which the vendor's dispatcher reads as "STA mode" and then loads the
  # IW416's driver in another mode on every unit. No wpa_cli: the keeper speaks to the supplicant with `ocbmd wpa`
  # (24 Nov 2026; one an older build left in $WPA_INSTALL_DIR is not shipped, and retired.list takes one a bench package
  # placed).
  for s in wifi_sta wifi_sta_dhcp; do echo "$REPO/ccpa/rootfs/script/$s.sh|script/$s.sh"; done
  no_supplicant || echo "$WPA_INSTALL_DIR/ocbm-wpa_supplicant|usr/sbin/ocbm-wpa_supplicant"
  for s in session_supervisor projection_up phone_reset run_supervisor; do echo "$REPO/tools/$s.sh|script/$s.sh"; done
  for s in ocbm_dispatch ocbm_selftest ocbm_revert ocbm_finish ocbm_update ocbm_restore; do echo "$INSTALLER_DIR/$s.sh|script/$s.sh"; done
  echo "$REPO/tools/stock_restore_box.sh|script/stock_restore_box.sh"   # ocbm_restore.sh's engine: back to stock from a stick
  echo "$INSTALLER_DIR/retired.list|etc/ocbm/retired.list"   # what later versions dropped: a commit and once.sh delete it
}

if [ "${1:-}" = --list ]; then payload | cut -d'|' -f2; exit 0; fi
if [ "${1:-}" = --sources ]; then payload; exit 0; fi
OUT="${1:-$HOME/.cache/carlink-artifacts/ocbm_installer}"

if no_supplicant; then
  echo "make_ocbm_installer: OCBM_BENCH_WITHOUT_SUPPLICANT=1: NO ocbm-wpa_supplicant in this image. A bench build only, NEVER a release: the hotspot mode cannot join a hotspot from it" >&2
elif [ ! -s "$WPA_INSTALL_DIR/ocbm-wpa_supplicant" ]; then
  die "no supplicant at $WPA_INSTALL_DIR/ocbm-wpa_supplicant: build it with tools/build_wpa_supplicant.sh (every release carries it; a bench build without it only by name, OCBM_BENCH_WITHOUT_SUPPLICANT=1)"
fi
missing=""
while IFS='|' read -r src dst; do [ -s "$src" ] || missing="$missing\n  $src"; done < <(payload)
for f in once.sh finish.sh prune.list identity.list; do [ -s "$INSTALLER_DIR/$f" ] || missing="$missing\n  $INSTALLER_DIR/$f"; done
[ -s "$REPO/ccpa/carplayd/fdk-aac.NOTICE" ] || missing="$missing\n  $REPO/ccpa/carplayd/fdk-aac.NOTICE"
[ -s "$MUSL_NOTICE" ] || missing="$missing\n  $MUSL_NOTICE"
[ -s "$RUST_NOTICE" ] || missing="$missing\n  $RUST_NOTICE"
no_supplicant || [ -s "$WPA_NOTICE" ] || missing="$missing\n  $WPA_NOTICE"
[ -z "$missing" ] || die "missing inputs:$(printf "$missing")
  (box binaries: run build.sh; ocbm_dispatch/selftest/revert/finish.sh are Stage B/C, milestones M3-M4)"
grep -q '^# OCBM_DISPATCH' "$INSTALLER_DIR/ocbm_dispatch.sh" || die "ocbm_dispatch.sh lacks its '# OCBM_DISPATCH' line"
if grep -vE '^[[:space:]]*(#|$)' "$INSTALLER_DIR/prune.list" | grep -qE '^/|\.\.'; then
  die "prune.list entries must be relative to / and must not contain '..'"
fi

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
P="$stage/tmp/ocbm"
mkdir -p "$P"
install -m 755 "$INSTALLER_DIR/once.sh" "$stage/tmp/once.sh"
install -m 755 "$INSTALLER_DIR/finish.sh" "$stage/tmp/finish.sh"
install -m 644 "$INSTALLER_DIR/prune.list" "$INSTALLER_DIR/identity.list" "$P/"
install -m 644 "$REPO/ccpa/carplayd/fdk-aac.NOTICE" "$P/NOTICE.fdk-aac"   # carplayd links libfdk-aac: its licence travels with it
install -m 644 "$MUSL_NOTICE" "$P/NOTICE.musl"   # and every program links musl (zig's copy): its MIT licence travels with them
install -m 644 "$RUST_NOTICE" "$P/NOTICE.rust"   # and the Rust programs their crates, std and zig's runtime: their licences too
if ! no_supplicant; then   # likewise wpa_supplicant (BSD) and the libnl it links (LGPL-2.1)
  install -m 644 "$WPA_NOTICE" "$P/NOTICE.wpa_supplicant"
fi
while IFS='|' read -r src dst; do
  mkdir -p "$P/$(dirname "$dst")"
  install -m 755 "$src" "$P/$dst"
done < <(payload)

rev="$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)"
git -C "$REPO" diff --quiet HEAD 2>/dev/null || rev="$rev-dirty"
ver=$(head -1 "$INSTALLER_DIR/VERSION" 2>/dev/null)   # the OCBM version this tree builds; the update package reads it too
ver=${ver:-1.0.0}
if grep -q '^# OCBM_STAGE_C_PLACEHOLDER' "$INSTALLER_DIR/ocbm_finish.sh"; then
  ver="$ver-bench"   # Stage C (M4) is not written: the adapter would stay in its trial
  echo "make_ocbm_installer: ocbm_finish.sh is the Stage C placeholder, so this is a bench image" >&2
fi
echo "$ver ocbm $rev" > "$P/VERSION"

# BUDGET: what the payload occupies once written to JFFS2 (4 KiB pages, zlib, 68-byte node headers,
# a dirent each), plus 5%. This model came within 3% of df on the factory survey of 2026-10-27.
need_kb="$(python3 -I - "$P" <<'EOF'
import os, sys, zlib
total = 0
for top in ("usr", "script"):
    for d, _, fs in os.walk(os.path.join(sys.argv[1], top)):
        for f in fs:
            data = open(os.path.join(d, f), "rb").read()
            for i in range(0, max(len(data), 1), 4096):
                page = data[i:i + 4096]
                total += 68 + ((min(len(zlib.compress(page, 3)), len(page)) + 3) & ~3)
            total += 40 + ((len(f) + 3) & ~3)
print(int(total * 1.05 / 1024) + 1)
EOF
)"
echo "need_kb=$need_kb" > "$P/BUDGET"

( cd "$P" && find . -type f | sed 's|^\./||' | LC_ALL=C sort | xargs shasum -a 256 ) > "$stage/SHA256SUMS"
mv "$stage/SHA256SUMS" "$P/SHA256SUMS"
printf 'make_ocbm_installer: %s, payload needs %s KB on flash\n' "$(cat "$P/VERSION")" "$need_kb"
"$REPO/tools/make_update_img.sh" pack "$stage" "$OUT/A15W_Update.img"
