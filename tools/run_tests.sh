#!/bin/sh
# run_tests.sh — the ACTUAL test suite.
#
# `cargo test` and `cargo test --workspace` at the repo root do NOT run most of this project's tests:
# `crates/vendor/{iap2-core,receiver,rtsp,pairing,mfi,mfi-i2c-local,metadata,eld-codec}` are all in
# the root Cargo.toml `exclude` list, so they build as path dependencies only. The root workspace also
# fails to compile on macOS (`carplayd` uses `libc::TCP_KEEPIDLE`, Linux-only). Both facts together
# meant ~130 tests could be added, or silently broken, without anything noticing.
#
# `receiver` is run with --no-default-features: the default set pulls `eld-codec`, whose build script
# needs a cross-built libfdk-aac that is not present on a plain host checkout.
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

fail=0
run() {
  echo "=== $1"
  shift
  "$@" || fail=1
}

run "iap2-core"  cargo test -p carplay-iap2-core --quiet
run "receiver"   cargo test --manifest-path crates/vendor/receiver/Cargo.toml --no-default-features --quiet
run "ocbm-proto" cargo test -p ocbm-proto --quiet
# The Wi-Fi link's wire formats, OCBW v1 and the set-up exchange OCBS v1, against fixed vectors (24 Nov 2026).
run "ocbm-link"  cargo test -p ocbm-link --quiet
run "ocbmd"      cargo test -p ocbmd --quiet
run "iap2d"      cargo test -p iap2d --quiet
# These are excluded from the workspace too, and were missing from this script until 2026-07-29 —
# 103 further passing tests, including `btd`, which is one of the four SHIPPED box
# binaries, and `carplay-metadata`, a direct dependency of iap2-core.
run "metadata"   cargo test --manifest-path crates/vendor/metadata/Cargo.toml --quiet
run "wireless"   cargo test -p btd --quiet
# carplayd's own tests (its phone gate and discovery) ran nowhere until 15 Nov. Linux only: carplayd uses
# libc::TCP_KEEPIDLE (above). Without the AAC-ELD feature, whose libfdk-aac a host checkout lacks.
if [ "$(uname -s)" = Linux ]; then
  run "carplayd"   cargo test -p carplayd --no-default-features --quiet
else
  echo "=== carplayd: skipped, Linux only (TCP_KEEPIDLE)"
fi
# bt-common holds the Bluetooth primitives extracted from btd on 2026-09-01. Its
# 29 tests used to run under the "wireless" line above; without this one they would silently
# stop running, which is the failure mode an extraction is most likely to cause.
run "bt-common"  cargo test -p bt-common --quiet
# box-common carries the shared flags and AP-address definitions all of the above depend on.
run "box-common" cargo test -p box-common --quiet
run "pairing"    cargo test --manifest-path crates/vendor/pairing/Cargo.toml --quiet
run "rtsp"       cargo test --manifest-path crates/vendor/rtsp/Cargo.toml --quiet
run "mfi"        cargo test --manifest-path crates/vendor/mfi/Cargo.toml --quiet
# The tunnel's chip access: its certificate cache's DER check (the Mac's 2.6.0 review, CS-3), its first tests.
run "mfi-i2c-local" cargo test --manifest-path crates/vendor/mfi-i2c-local/Cargo.toml --quiet
run "ocbm-host"  cargo test -p ocbm-host --quiet
# The back-to-stock restore payload (busybox sh), against synthetic trees: no adapter, no backup.
run "stock-restore" sh tools/stock_restore_test.sh
# ...and its on-adapter route again with the real decoder, `ocbmd jffs2-extract`, in place of
# tools/jffs2_extract.py (ccpa/installer/ocbm_restore.sh; Scott, 3 Nov).
run "ocbmd (host build)" cargo build -p ocbmd --quiet
run "stock-restore (ocbmd's decoder)" env OCBMD_BIN="${CARGO_TARGET_DIR:-$PWD/target}/debug/ocbmd" STOCK_RESTORE_DECODER_ONLY=1 sh tools/stock_restore_test.sh
# The flash-dump decoder the restore's --dump uses, against JFFS2 images built node by node.
run "jffs2-extract" python3 -I tools/jffs2_extract_test.py
# The Rust programs' licence notice (ccpa/rust/rust.NOTICE) still names Cargo.lock's crates: Cargo.lock alone, no cargo,
# no registry (2 Dec 2026). When it fails, write the notice again: python3 -I tools/rust_notice.py.
run "rust-notice" python3 -I tools/rust_notice_test.py
# The stick/OTA update-image packer and the stock survey image built with it.
run "update-img" bash tools/make_update_img_test.sh
# The one-file installer: build, unwrap, and run its once.sh/finish.sh against synthetic stock trees.
run "ocbm-installer" bash tools/ocbm_installer_test.sh
# Its Stage B: the boot dispatcher, the self-test and the revert to stock, against synthetic converted adapters.
run "ocbm-stageb" bash tools/ocbm_stageb_test.sh
# Updating a converted adapter: the update script, the dispatcher's update trial with a power cut at every
# step, and the package builder's room budget.
run "ocbm-update" bash tools/ocbm_update_test.sh
# The radio seam's detection against synthetic units (Carlinkit's and lvalen's dispatcher texts).
run "radio-detect" bash tools/radio_detect_test.sh
# radio_ap_up.sh's passphrase, read and written against scratch adapters (the Mac's round 2, R1-1), and its
# configuration written ahead with the stamp a later AP start trusts (16 Nov 2026).
run "radio-ap-up" bash tools/radio_ap_up_test.sh
# The supervisor's armed Bluetooth (16 Nov 2026): the arm's gate, the go, its answer and the fallback to today's path,
# against scratch /proc, /sys and /tmp with every side effect stubbed.
run "supervisor" bash tools/session_supervisor_test.sh
# The radio seam's cold path (20 Nov 2026): the descriptor kept across boots, the order Bluetooth and the Wi-Fi driver
# come up in, its switches, fallback and guard, a host before, during and after the boot preload, the GPIO set-up's
# mark, the boot line: radio_hal.sh's verbs as processes against stubbed hardware in a scratch root.
run "radio-hal" bash tools/radio_hal_test.sh
# The Wi-Fi link's station keeper and DHCP hook (the hotspot mode, 24 Nov 2026, back on 28 Nov), against stubbed tools in
# a scratch root.
run "wifi-sta" bash tools/wifi_sta_test.sh
# radio_hal.sh's part of the Wi-Fi link (both modes: the hotspot's station beside the AP, mode ap's AP on its band) and
# of M3's set-up network, its functions against a scratch root.
run "wifi-link" bash tools/wifi_link_test.sh
# The box scripts' suites again under BusyBox's sh and awk, the adapter's (v1.32.1); skipped without it.
run "busybox (the adapter's sh and awk)" sh tools/busybox_suites.sh

[ "$fail" -eq 0 ] || { echo "FAILURES"; exit 1; }
echo "all suites passed"
