#!/usr/bin/env bash
# ocbm_installer_test.sh — the one-file OCBM installer end to end, on the host. Builds an image with
# make_ocbm_installer.sh from stand-in box binaries and Stage B scripts, unwraps it, and runs its
# tmp/once.sh and tmp/finish.sh against synthetic stock 2025.10.15.1127 adapters (ROOT, SYS, PROC,
# DEVDIR, STICK and UPDATE point into a scratch tree), under every POSIX shell found (sh, dash),
# because the box runs busybox ash. Needs no adapter and no box build.
#
#   tools/ocbm_installer_test.sh
set -u
export LC_ALL=C
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
T="$(mktemp -d "${TMPDIR:-/tmp}/ocbm_installer_test.XXXXXX")"
# Hermetic: a supplicant this host built (tools/build_wpa_supplicant.sh) stays out of the payloads built here, which are
# bench builds without one, asked for by name (the release review's R3: any other build refuses without it). The
# supplicant's own checks below set the variable empty, and their own WPA_INSTALL_DIR.
export WPA_INSTALL_DIR="$T/no_such_wpa_install" OCBM_BENCH_WITHOUT_SUPPLICANT=1
trap 'rm -rf "$T"' EXIT
fails=0
ok()   { echo "  ok   $*"; }
bad()  { echo "  FAIL $*"; fails=$((fails + 1)); }
check() { if eval "$1"; then ok "$2"; else bad "$2"; fi; }
blob() { mkdir -p "$(dirname "$1")"; head -c "$2" /dev/urandom > "$1"; }
snap() { ( cd "$1" && find . | LC_ALL=C sort | while IFS= read -r p; do
           if [ -f "$p" ] && [ ! -L "$p" ]; then echo "$p $(cksum < "$p")"; else echo "$p"; fi; done ); }

PRUNED="usr/sbin/ARMHiCar usr/lib/libdmsdp.so usr/lib/libdmsdpplatform.so usr/lib/libHisightSink.so
  usr/lib/libHwKeystoreSDK.so usr/lib/libsecurec.so usr/lib/libnearby.so etc/udhcpd_hicar_ap.conf
  etc/hichain/hks_keystore etc/BoxHelper.apk usr/sbin/AutomaticTest script/test_mic.sh lib/crt1.o
  lib/libgomp.spec lib/libasan.la lib/libstdc++.so.6.0.20-gdb.py lib/libSegFault.so
  etc/boa/www/index.html etc/boa/www/js/app.js.gz etc/boa/cgi-bin/server.cgi etc/boa/images/carlogo.png"
KEPT="usr/sbin/boa etc/boa/boa.conf etc/mime.types usr/sbin/i2cset usr/sbin/i2cdetect usr/sbin/tinymix
  usr/sbin/AppleCarPlay usr/sbin/ARMadb-driver lib/libc-2.20.so etc/box_brand.png
  lib/firmware/nxp/uartiw416_bt_v0.bin lib/sdio_wlan.o usr/lib/libbluetooth.so.2.11.2 usr/lib/libxml2.so.2.9.2"

# --- build an image from stand-ins ---------------------------------------------------------
mkdir -p "$T/bin"
for b in ocbmd iap2d carplayd btd; do blob "$T/bin/$b" 70000; done
blob "$T/irs" 20000
cp -R "$REPO/ccpa/installer" "$T/inst"
echo "== build"
BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" bash "$HERE/make_ocbm_installer.sh" "$T/out" > "$T/build.log" 2>&1
check '[ -s "$T/out/A15W_Update.img" ]' "the builder writes A15W_Update.img"
bash "$HERE/make_update_img.sh" unpack "$T/out/A15W_Update.img" "$T/u.tgz"
mkdir -p "$T/img"; tar -xzf "$T/u.tgz" -C "$T/img"
check '( cd "$T/img/tmp/ocbm" && sha256sum -c SHA256SUMS >/dev/null 2>&1 )' "the payload manifest verifies"
check 'grep -q "^need_kb=[0-9]" "$T/img/tmp/ocbm/BUDGET"' "BUDGET carries need_kb"
check 'cmp -s "$REPO/ccpa/carplayd/fdk-aac.NOTICE" "$T/img/tmp/ocbm/NOTICE.fdk-aac"' "the image carries libfdk-aac's NOTICE verbatim"
# musl, which zig links into every program (2 Dec 2026): its notice in every image, beside the payload as the others are.
check 'cmp -s "$REPO/ccpa/musl/musl.NOTICE" "$T/img/tmp/ocbm/NOTICE.musl"' "the image carries musl's notice verbatim"
check '! find "$T/img/tmp/ocbm/usr" "$T/img/tmp/ocbm/script" "$T/img/tmp/ocbm/etc" -name "NOTICE*" | grep -q .' \
  "  beside the payload and never in it (not placed: nothing on flash, nothing in BUDGET)"
mn="$REPO/ccpa/musl/musl.NOTICE"
check 'grep -qF "musl as a whole is licensed under the following standard MIT license:" "$mn" && grep -qF "Copyright © 2005-2020 Rich Felker, et al." "$mn" && grep -qF "Permission is hereby granted, free of charge, to any person obtaining" "$mn" && grep -qF "The above copyright notice and this permission notice shall be" "$mn" && grep -qF "contibutors listed above" "$mn" && grep -qx "=== end of musl COPYRIGHT ===" "$mn"' \
  "  which holds musl's COPYRIGHT whole: its copyright line, the MIT licence and its other notices"
check '! BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" MUSL_NOTICE="$T/no_such_notice" bash "$HERE/make_ocbm_installer.sh" "$T/out4" >/dev/null 2>&1' \
  "  the builder refuses an image without musl's notice"
# The Rust programs' notice (2 Dec 2026): the crates, the standard library and zig's runtime in ocbmd, btd and carplayd.
check 'cmp -s "$REPO/ccpa/rust/rust.NOTICE" "$T/img/tmp/ocbm/NOTICE.rust"' "the image carries the Rust programs' notice verbatim"
rn="$REPO/ccpa/rust/rust.NOTICE"
check 'grep -qx "1. Crates from crates.io in the programs" "$rn" && grep -qx "3. The Rust standard library" "$rn" && grep -qx "5. zig'"'"'s runtime" "$rn" && grep -qx "8. Licence texts" "$rn" && grep -qF "Redistributions in binary form must reproduce the above copyright" "$rn" && grep -qx "=== end of \[T1\] ===" "$rn"' \
  "  which names the crates, the standard library and zig's runtime, and holds their texts (BSD-3-Clause's among them)"
check '! BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" RUST_NOTICE="$T/no_such_notice" bash "$HERE/make_ocbm_installer.sh" "$T/out5" >/dev/null 2>&1' \
  "  the builder refuses an image without the Rust programs' notice"
check '[ ! -e "$T/img/tmp/ocbm/NOTICE.wpa_supplicant" ] && [ ! -e "$T/img/tmp/ocbm/NOTICE.libnl" ]' \
  "  with no supplicant in it, no supplicant notice"
if grep -q '^# OCBM_STAGE_C_PLACEHOLDER' "$REPO/ccpa/installer/ocbm_finish.sh"; then
  check 'head -1 "$T/img/tmp/ocbm/VERSION" | grep -q "^1.0.0-bench ocbm "' "with the Stage C placeholder, VERSION says bench"
fi
# The programs and boot scripts the image places, beside the one-file install's own scripts. Pinned here since the
# hand-install manifest (tools/ocbm_install.sh) left main (decision 4, 8 Nov): a change to the set is deliberate.
want="etc/ocbm/retired.list
script/ocbm_boot.sh
script/phone_reset.sh
script/projection_up.sh
script/radio_ap_up.sh
script/radio_detect.sh
script/radio_hal.sh
script/run_ocbmd.sh
script/run_supervisor.sh
script/session_supervisor.sh
script/wifi_sta.sh
script/wifi_sta_dhcp.sh
usr/bin/iap_role_switch
usr/sbin/btd
usr/sbin/carplayd
usr/sbin/iap2d
usr/sbin/ocbmd"
# The supplicant is in every payload but a bench build's that asks for none by name (OCBM_BENCH_WITHOUT_SUPPLICANT=1,
# as this test's images): both cases pinned, not this host's.
mkdir -p "$T/nowpa" "$T/wpa"
have="$(WPA_INSTALL_DIR="$T/nowpa" bash "$HERE/make_ocbm_installer.sh" --list | grep -vE '^script/(ocbm_(dispatch|selftest|revert|finish|update|restore)|stock_restore_box)\.sh$' | LC_ALL=C sort -u)"
check '[ "$want" = "$have" ]' "the payload is the pinned file set (a bench build without the supplicant)"
have="$(OCBM_BENCH_WITHOUT_SUPPLICANT= WPA_INSTALL_DIR="$T/nowpa" bash "$HERE/make_ocbm_installer.sh" --list | grep -vE '^script/(ocbm_(dispatch|selftest|revert|finish|update|restore)|stock_restore_box)\.sh$' | LC_ALL=C sort -u)"
check '[ "$(printf "%s\nusr/sbin/ocbm-wpa_supplicant\n" "$want" | LC_ALL=C sort -u)" = "$have" ]' \
  "  and any other build's: the same set and the supplicant, named whether it is built or not"
# A wpa_cli beside it (an older build of the script made one): not shipped, `ocbmd wpa` speaks to the supplicant.
printf 'x' > "$T/wpa/ocbm-wpa_supplicant"; printf 'x' > "$T/wpa/ocbm-wpa_cli"; chmod +x "$T/wpa/ocbm-wpa_supplicant" "$T/wpa/ocbm-wpa_cli"
have_wpa="$(OCBM_BENCH_WITHOUT_SUPPLICANT= WPA_INSTALL_DIR="$T/wpa" bash "$HERE/make_ocbm_installer.sh" --list | grep -E 'wpa' | LC_ALL=C sort -u | tr '\n' ' ')"
check '[ "$have_wpa" = "usr/sbin/ocbm-wpa_supplicant " ]' "a built supplicant joins the payload under OCBM's own name, and no wpa_cli does"
check 'grep -qx "usr/sbin/ocbm-wpa_cli" "$REPO/ccpa/installer/retired.list"' "  one a bench package placed is retired"
# Its notice travels with it, as libfdk-aac's does: the repository's, verbatim, and the image refused without one.
OCBM_BENCH_WITHOUT_SUPPLICANT= BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" WPA_INSTALL_DIR="$T/wpa" \
  bash "$HERE/make_ocbm_installer.sh" "$T/outw" > "$T/buildw.log" 2>&1
bash "$HERE/make_update_img.sh" unpack "$T/outw/A15W_Update.img" "$T/uw.tgz"
mkdir -p "$T/imgw"; tar -xzf "$T/uw.tgz" -C "$T/imgw"
check 'cmp -s "$REPO/ccpa/wpa_supplicant/wpa_supplicant.NOTICE" "$T/imgw/tmp/ocbm/NOTICE.wpa_supplicant" && [ -x "$T/imgw/tmp/ocbm/usr/sbin/ocbm-wpa_supplicant" ]' \
  "with the supplicant, the image carries its notice verbatim"
check '[ ! -e "$T/imgw/tmp/ocbm/NOTICE.libnl" ] && ! find "$T/imgw/tmp/ocbm/usr" "$T/imgw/tmp/ocbm/script" "$T/imgw/tmp/ocbm/etc" -name "NOTICE*" | grep -q .' \
  "  one file, beside the payload and never in it (not placed: nothing on flash, nothing in BUDGET)"
wn="$REPO/ccpa/wpa_supplicant/wpa_supplicant.NOTICE"
check 'grep -qF "Redistribution and use in source and binary forms" "$wn" && grep -qF "2. Redistributions in binary form must reproduce" "$wn" && grep -qF "GNU LESSER GENERAL PUBLIC LICENSE" "$wn" && grep -qF "Version 2.1, February 1999" "$wn" && grep -qF "END OF TERMS AND CONDITIONS" "$wn" && grep -qF "libnl-3.12.0.tar.gz" "$wn" && grep -qF "NL_SHA256" "$wn"' \
  "  which holds the BSD terms, the LGPL-2.1 whole, libnl's source and how to rebuild with a modified one"
# The rebuild names the zig the build pins (2 Dec 2026): the script refuses another, so the two must agree.
zig_pin="$(sed -n 's/^ZIG_VERSION=\([0-9][0-9.]*\)$/\1/p' "$HERE/build_wpa_supplicant.sh")"
check '[ -n "$zig_pin" ] && grep -qF "zig $zig_pin as the cross compiler" "$wn" && ! grep -E "zig [0-9]+\.[0-9]+\.[0-9]+" "$wn" | grep -vqF "zig $zig_pin"' \
  "  and names the zig tools/build_wpa_supplicant.sh pins ($zig_pin) for that rebuild"
check '! OCBM_BENCH_WITHOUT_SUPPLICANT= BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" WPA_INSTALL_DIR="$T/wpa" WPA_NOTICE="$T/no_such_notice" bash "$HERE/make_ocbm_installer.sh" "$T/out3" >/dev/null 2>&1' \
  "  the builder refuses a supplicant without its notice"
# No release without the station program (the release review's R3, 2 Dec 2026): a build where
# tools/build_wpa_supplicant.sh had not run left it out with one stderr line, and a release built so would have shipped
# a hotspot mode that never joins, its published sums past fixing.
check '! OCBM_BENCH_WITHOUT_SUPPLICANT= BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" WPA_INSTALL_DIR="$T/nowpa" bash "$HERE/make_ocbm_installer.sh" "$T/out6" > "$T/build6.log" 2>&1 && grep -q "tools/build_wpa_supplicant.sh" "$T/build6.log" && grep -q "OCBM_BENCH_WITHOUT_SUPPLICANT=1" "$T/build6.log" && [ ! -e "$T/out6/A15W_Update.img" ]' \
  "no supplicant built: the builder refuses, naming the script that builds it and the bench build's switch; no image"
check '! OCBM_BENCH_WITHOUT_SUPPLICANT=yes BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/inst" WPA_INSTALL_DIR="$T/nowpa" bash "$HERE/make_ocbm_installer.sh" "$T/out7" >/dev/null 2>&1 && [ ! -e "$T/out7/A15W_Update.img" ]' \
  "  the switch is 1 or nothing (yes: refused all the same)"
check 'grep -q "OCBM_BENCH_WITHOUT_SUPPLICANT=1: NO ocbm-wpa_supplicant in this image. A bench build only, NEVER a release" "$T/build.log" && [ ! -e "$T/img/tmp/ocbm/usr/sbin/ocbm-wpa_supplicant" ] && ! grep -q "ocbm-wpa_supplicant" "$T/img/tmp/ocbm/SHA256SUMS"' \
  "a bench build without it, asked for by name (this test's images): built, nothing of it in the payload, said loudly"
check '! bash "$HERE/make_ocbm_installer.sh" --list | grep -qx "usr/sbin/wpa_supplicant"' \
  "never usr/sbin/wpa_supplicant: the vendor's dispatcher reads it as STA mode on every unit"
mkdir -p "$T/noinst"; cp "$REPO/ccpa/installer/"* "$T/noinst/"; rm -f "$T/noinst/ocbm_dispatch.sh"
check '! BIN_DIR="$T/bin" IRS_BIN="$T/irs" INSTALLER_DIR="$T/noinst" bash "$HERE/make_ocbm_installer.sh" "$T/out2" >/dev/null 2>&1' \
  "the builder refuses without the Stage B scripts"
# The adapter's BusyBox 1.32.1 awk reads `name (` as a call (ocbm_update.sh's newer(), 3 Nov): no box
# script may use the form, and the lint must catch the line that broke every update.
box_scripts="$REPO/ccpa/installer/once.sh $REPO/ccpa/installer/finish.sh $(bash "$HERE/make_ocbm_installer.sh" --sources | cut -d'|' -f1 | grep '\.sh$')"
check 'python3 -I "$HERE/awk_lint.py" $box_scripts > "$T/awk_lint.out"' "the box scripts' awk programs read the same under BusyBox awk"
printf "%s\n" "awk -v a=1 '" "  function key(v,  k, p) { return k (p == \"\" ? \"~\" : \"-\" p) }" "  BEGIN { print key(a) }'" > "$T/awk_bad.sh"
check '! python3 -I "$HERE/awk_lint.py" "$T/awk_bad.sh" >/dev/null' "and the lint catches the line that broke every update on the adapter"
VER="$(head -1 "$T/img/tmp/ocbm/VERSION")"
STOCK_SMS='#!/bin/sh
# stock start_main_service.sh (test stand-in)
echo stock'

make_box() {  # $1 dir: root/ sys/ proc/ dev/ stick/ update/ of a stock adapter with the image
  local d="$1" R="$1/root" f
  mkdir -p "$R/etc" "$R/script" "$R/usr/bin" "$R/var/lib/lockdown" "$R/etc/bluetooth"
  printf A15W > "$R/etc/box_product_type"
  printf 2025.10.15.1127 > "$R/etc/software_version"
  printf '%s\n' "$STOCK_SMS" > "$R/script/start_main_service.sh"; chmod 755 "$R/script/start_main_service.sh"
  for f in $PRUNED; do blob "$R/$f" 3000; done
  for f in $KEPT; do blob "$R/$f" 2000; done
  ln -s libbluetooth.so.2.11.2 "$R/usr/lib/libbluetooth.so.2"
  echo 'WiFiPassword=secret' > "$R/etc/riddle.conf"
  echo 'wpa_passphrase=secret' > "$R/etc/hostapd.conf"; touch -t 202001010000 "$R/etc/hostapd.conf"
  printf 'carlink ' > "$R/etc/bluetooth_name"
  blob "$R/etc/bluetooth/mybluetooth.tar.gz" 500
  printf 'ABCDEF0123456789' > "$R/etc/device_serial"
  printf 20250101 > "$R/etc/manufacture_date"
  blob "$R/var/lib/lockdown/root_key.pem" 300
  mkdir -p "$d/sys/bus/sdio/devices/mmc0:0001:1" "$d/sys/module/libcomposite/parameters" \
           "$d/sys/class/net/wlan0" "$d/sys/class/bluetooth/hci0" "$d/proc" "$d/dev" "$d/stick" "$d/update"
  echo 0x9159 > "$d/sys/bus/sdio/devices/mmc0:0001:1/device"
  echo 0 > "$d/sys/module/libcomposite/parameters/mfgmode"
  echo aa:bb:cc:dd:ee:ff > "$d/sys/class/net/wlan0/address"
  echo 11:22:33:44:55:66 > "$d/sys/class/bluetooth/hci0/address"
  blob "$d/dev/mtd0" 8192; blob "$d/dev/mtd1" 16384; blob "$d/dev/mtd2" 32768
  printf 'dev:    size   erasesize  name\nmtd0: 00002000 00010000 "uboot"\nmtd1: 00004000 00010000 "kernel"\nmtd2: 00008000 00010000 "rootfs"\n' > "$d/proc/mtd"
  echo "4242.17 8000.00" > "$d/proc/uptime"   # a fixed clock: the log times steps from power-on
  refresh "$d"
}
refresh() {  # $1 dir[, $2 unpacked image]: a fresh image on the stick and a fresh /tmp/update, as on a re-insert
  rm -rf "$1/update"; mkdir -p "$1/update"; cp -R "${2:-$T/img}/." "$1/update/"
  cp "$T/out/A15W_Update.img" "$1/stick/A15W_Update.img"
}
run_once() {  # $1 shell, $2 dir, then VAR=value overrides; returns once.sh's status
  local sh="$1" d="$2"; shift 2
  env ROOT="$d/root" SYS="$d/sys" PROC="$d/proc" DEVDIR="$d/dev" STICK="$d/stick" UPDATE="$d/update" \
      ROUTE=stick LOG="$d/install.log" STATE="$d/state" RESULT="$d/result.txt" \
      RUN="$d/run" REBOOT="touch $d/rebooted" FAKE_FREE_KB=6000 FAKE_STICK_FREE_KB=100000 "$@" "$sh" "$d/update/tmp/once.sh" > "$d/once.out" 2>&1
}
run_finish() {  # $1 shell, $2 dir
  env STATE="$2/state" REBOOT="touch $2/rebooted" REBOOT_DELAY=0 "$1" "$2/update/tmp/finish.sh" 0 > "$2/finish.out" 2>&1
  sleep 1
}
installed() {  # $1 dir: the armed state, complete
  local R="$1/root" rel
  grep -q '^# OCBM_DISPATCH' "$R/script/start_main_service.sh" || return 1
  [ "$(cat "$R/script/start_main_service.stock.sh" 2>/dev/null)" = "$STOCK_SMS" ] || return 1
  [ "$(cat "$R/script/ocbm_mode" 2>/dev/null)" = trial ] || return 1
  for rel in $(bash "$HERE/make_ocbm_installer.sh" --list); do
    [ "$rel" = script/ocbm_dispatch.sh ] && continue
    cmp -s "$T/img/tmp/ocbm/$rel" "$R/$rel" || return 1
    case "$rel" in etc/*) ;; *) [ -x "$R/$rel" ] || return 1 ;; esac
  done
}
stock_boot() { [ "$(cat "$1/root/script/start_main_service.sh")" = "$STOCK_SMS" ]; }
backup_whole() {  # $1 dir: the stick's flash backup holds mtd0-2 as they were, and verifies
  ( B="$1/stick/OCBM_BACKUP/ABCDEF0123456789"
    for n in 0 1 2; do cmp -s "$1/dev/mtd$n" "$B/mtd$n.bin" || exit 1; done; cd "$B" && sha256sum -c SHA256SUMS >/dev/null 2>&1 )
}

# The one stock adapter measured (the factory adapter, 28 Oct 2026): 1,680 KB free on stock, a prune of 2,560 KB by du
# (once.sh's own log then: "~1792 KB more" at 0.7), 3,760 KB free after it. Here as this image with 3.0.0's BUDGET
# (3,257 KB, so 3,641 KB with the spare) and a stock tree whose one prune target is 2,560 KB.
cp -R "$T/img" "$T/img3257"; echo need_kb=3257 > "$T/img3257/tmp/ocbm/BUDGET"
( cd "$T/img3257/tmp/ocbm" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort | xargs shasum -a 256 > "$T/sums3257" \
  && mv "$T/sums3257" SHA256SUMS )
measured_box() {  # $1 dir
  make_box "$1"
  for f in $PRUNED; do rm -f "$1/root/$f"; done; rmdir "$1/root/etc/boa/www/js"
  blob "$1/root/etc/BoxHelper.apk" 2621440
  refresh "$1" "$T/img3257"
}
# cp, with the flash running out half-way through the place step's copy of carplayd (once.sh: cp SOURCE DEST.new): half
# of it written, then "No space left on device". On PATH before the real one; BusyBox's sh runs its own cp instead.
mkdir -p "$T/fullcp"
cat > "$T/fullcp/cp" <<EOF
#!/bin/sh
if [ \$# = 2 ] && case "\$2" in */usr/sbin/carplayd.new) true ;; *) false ;; esac; then
  echo "\$2" >> "$T/fullcp.log"
  n=\$(wc -c < "\$1" | tr -d ' '); head -c \$((n / 2)) "\$1" > "\$2"
  echo "cp: error writing '\$2': No space left on device" >&2; exit 1
fi
exec "$(command -v cp)" "\$@"
EOF
chmod 755 "$T/fullcp/cp"

. "$HERE/test_shells.sh"
for sh in ${SHELLS:-$(distinct_shells sh dash)}; do
  command -v "$sh" >/dev/null 2>&1 || { echo "== $sh: not installed, skipped"; continue; }
  echo "== $sh: install from a stick"
  d="$T/$sh-ok"; make_box "$d"; snap "$d/root" > "$d/before"
  run_once "$sh" "$d"; rc=$?
  check '[ $rc = 0 ]' "once.sh succeeds (rc=$rc)"
  check 'installed "$d"' "armed: dispatcher in place, stock script kept, mode trial, payload placed"
  check 'n=0; for f in $PRUNED; do [ -e "$d/root/$f" ] && n=$((n+1)); done; [ $n = 0 ]' "every prune target is gone"
  snap "$d/root" > "$d/after"
  check '( for f in $KEPT; do grep -q "^\./$f " "$d/before" || exit 1; [ "$(grep "^\./$f " "$d/before")" = "$(grep "^\./$f " "$d/after")" ] || exit 1; done )' \
    "kept files are untouched (boa, i2c/tinymix, CarPlay, libs, logos, radio files)"
  check '[ -e "$d/root/lib/sdio_wlan.o" ]' "the radio guard keeps lib/sdio_wlan.o although lib/*.o is pruned"
  comm -13 <(sed 's/ .*//' "$d/before") <(sed 's/ .*//' "$d/after") > "$d/added"
  comm -23 <(sed 's/ .*//' "$d/before") <(sed 's/ .*//' "$d/after") > "$d/removed"
  exp_add="$( { for rel in $(bash "$HERE/make_ocbm_installer.sh" --list); do [ "$rel" = script/ocbm_dispatch.sh ] || echo "./$rel"; done
               printf '%s\n' ./etc/ocbm ./etc/ocbm/addresses.txt ./etc/ocbm/identity.tgz ./etc/ocbm/install_id ./etc/ocbm/installed_version ./etc/ocbm/pruned.txt \
                 ./script/ocbm_mode ./script/start_main_service.stock.sh; } | LC_ALL=C sort)"
  check '[ "$(cat "$d/added")" = "$exp_add" ]' "nothing is added beyond the payload, /etc/ocbm and the arm files"
  check '! grep -vE "^\./(usr/sbin/ARMHiCar|usr/lib/lib(dmsdp|Hisight|HwKeystore|securec|nearby)|etc/(udhcpd_hicar_ap.conf|hichain|BoxHelper.apk|boa/(www|cgi-bin|images))|usr/sbin/AutomaticTest|script/test_mic.sh|lib/(crt1.o|libgomp.spec|libasan.la|libstdc\+\+.so.6.0.20-gdb.py|libSegFault.so))" "$d/removed"' \
    "nothing is removed beyond prune.list"
  changed="$(comm -23 <(sort "$d/before") <(sort "$d/after") | sed 's/ .*//' | grep -vxF -f "$d/removed")"
  check '[ "$changed" = "./script/start_main_service.sh" ]' "the only rewritten stock file is start_main_service.sh"
  check 'grep -qxE "[0-9a-f]{16}" "$d/root/etc/ocbm/install_id"' "the install writes its own id (install_id), for Carlink's once-per-install records"
  check '[ "$(wc -l < "$d/root/etc/ocbm/pruned.txt" | tr -d " ")" = 21 ] && grep -qx /etc/boa/www/index.html "$d/root/etc/ocbm/pruned.txt"' "pruned.txt records the deletions"
  check '( for x in etc/boa/www etc/boa/cgi-bin etc/boa/images etc/hichain; do [ -d "$d/root/$x" ] && [ -z "$(ls -A "$d/root/$x")" ] || exit 1; done )' \
    "the prune empties etc/boa/www, cgi-bin, images and etc/hichain but keeps them: Carlinkit's own image unpacks into etc/boa/www"
  check 'gzip -dc "$d/root/etc/ocbm/identity.tgz" | tar -tf - | grep -qx etc/riddle.conf && gzip -dc "$d/root/etc/ocbm/identity.tgz" | tar -tf - | grep -q "^var/lib/lockdown/root_key.pem" && grep -q "^hci0=11:22" "$d/root/etc/ocbm/addresses.txt"' \
    "identity.tgz holds riddle.conf, pairing records and the addresses"
  check 'gzip -dc "$d/root/etc/ocbm/identity.tgz" | tar -tf - | grep -qx etc/hichain/hks_keystore' "identity.tgz holds the unit's HiCar identity (etc/hichain)"
  B="$d/stick/OCBM_BACKUP/ABCDEF0123456789"
  check '( for n in 0 1 2; do cmp -s "$d/dev/mtd$n" "$B/mtd$n.bin" || exit 1; done; cd "$B" && sha256sum -c SHA256SUMS >/dev/null 2>&1 )' \
    "mtd0-2 are on the stick and verify"
  check '[ "$(cd "$d/update" && find . -type f)" = "./tmp/finish.sh" ]' "/tmp/update holds only tmp/finish.sh"
  run_finish "$sh" "$d"
  check 'grep -q "INSTALLED (trial)" "$d/stick/OCBM_RESULT.txt" && grep -q "keep the stick private" "$d/stick/OCBM_RESULT.txt"' "finish.sh writes the result to the stick"
  check 'grep -q "is the factory flash, and the only copy of it: keep this stick, or copy OCBM_BACKUP" "$d/stick/OCBM_RESULT.txt" && grep -q "backs up the adapter as it is then, not as it came" "$d/stick/OCBM_RESULT.txt"' \
    "the result says the first install's backup is the factory flash, and a later one on another stick is not (the truck, 29 Oct)"
  check 'grep -q "started 4242 s after power-on" "$d/stick/OCBM_RESULT.txt" && grep -q "^\[ocbm\] == backup (+0 s)" "$d/stick/OCBM_RESULT.txt" && grep -q "^\[ocbm\] installer took 0 s" "$d/stick/OCBM_RESULT.txt"' \
    "the result's log times each step from power-on"
  check '[ ! -e "$d/stick/A15W_Update.img" ] && [ -e "$d/stick/A15W_Update.img.installed" ]' "finish.sh parks the image as .installed"
  check '[ -e "$d/rebooted" ]' "finish.sh restarts the adapter"

  echo "== $sh: refusals change nothing"
  refresh "$d"; snap "$d/root" > "$d/b2"; run_once "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: ALREADY INSTALLED" "$d/stick/OCBM_RESULT.txt" && [ "$(snap "$d/root")" = "$(cat "$d/b2")" ] && [ ! -e "$d/stick/A15W_Update.img" ]' \
    "the same version again: ALREADY INSTALLED, nothing changed, image parked"
  # An OCBM image on an adapter running another OCBM updates it (Scott, 3 Nov): ocbm_update.sh's own
  # checks and trial, from a package once.sh makes of the image's payload.
  e="$T/$sh-imgup"; cp -pR "$d" "$e"; rm -f "$e/rebooted"
  echo "9.9.9 ocbm newer" > "$e/root/etc/ocbm/installed_version"; refresh "$e"; snap "$e/root" > "$e/b4"; run_once "$sh" "$e"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: REFUSED" "$e/stick/OCBM_RESULT.txt" && grep -q "already runs OCBM 9.9.9" "$e/stick/OCBM_RESULT.txt" && [ -e "$e/stick/A15W_Update.img.refused" ] && [ ! -e "$e/rebooted" ] && [ ! -e "$e/root/etc/ocbm/update_pending" ] && [ "$(cat "$e/root/etc/ocbm/installed_version")" = "9.9.9 ocbm newer" ]' \
    "a newer OCBM installed: ocbm_update.sh refuses the image, nothing changed, image parked as .refused"
  echo "0.9.0 ocbm older" > "$d/root/etc/ocbm/installed_version"; echo "old-ocbmd" > "$d/root/usr/sbin/ocbmd"
  rm -f "$d/rebooted"; mkdir -p "$d/run"; echo 1 > "$d/run/host_present"; refresh "$d"; snap "$d/root" > "$d/b6"; run_once "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: WAITING FOR THE NEXT START" "$d/stick/OCBM_RESULT.txt" && [ "$(snap "$d/root")" = "$(cat "$d/b6")" ] && [ -e "$d/stick/A15W_Update.img" ] && [ ! -e "$d/rebooted" ] && [ ! -e "$d/update" ]' \
    "an app connected (a stick put in mid-drive): the image waits for the next start, nothing changed, the unpacked image gone from RAM"
  # The image stays one step (1 Dec 2026, when release packages went to two steps from 2.7.1): the package once.sh makes
  # of its payload updates from any OCBM (FROM_MIN 0.0.0), so an adapter older than a release package's FROM_MIN takes
  # the image at once. Its updater, stopped just before it places anything, shows the package it was handed.
  e="$T/$sh-imgmin"; cp -pR "$d" "$e"; rm -f "$e/run/host_present" "$e/run/box.log" "$e/rebooted"; refresh "$e"; run_once "$sh" "$e" STOP_AT=place
  check '[ "$(cat "$e/run/ocbm-update/FROM_MIN" 2>/dev/null)" = 0.0.0 ] && grep -q "updating 0.9.0 ocbm older to $VER" "$e/run/box.log" && [ ! -e "$e/root/etc/ocbm/update_pending" ] && [ "$(cat "$e/root/usr/sbin/ocbmd")" = old-ocbmd ]' \
    "the image's own package updates from any OCBM (FROM_MIN 0.0.0): one step from 0.9.0, every check of its updater passed"
  rm -f "$d/run/host_present" "$d/rebooted"; refresh "$d"; run_once "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: UPDATING" "$d/stick/OCBM_RESULT.txt" && grep -q "No update is guaranteed" "$d/stick/OCBM_RESULT.txt" && [ -e "$d/rebooted" ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ -e "$d/stick/A15W_Update.img.used" ] && [ -e "$d/root/etc/ocbm/stick_update" ]' \
    "an older OCBM installed: the image updates it through ocbm_update.sh, used once, and restarts into the trial"
  check 'cmp -s "$d/root/usr/sbin/ocbmd" "$T/img/tmp/ocbm/usr/sbin/ocbmd" && [ "$(cat "$d/root/usr/sbin/ocbmd.prev")" = old-ocbmd ] && [ ! -e "$d/root/usr/sbin/btd.prev" ]' \
    "only the files that differ are swapped, the old ones kept for a rollback"
  touch "$d/stick/OCBM_RESTORE"; refresh "$d"; snap "$d/root" > "$d/b4"; run_once "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: WAITING FOR THE RESTORE" "$d/stick/OCBM_RESULT.txt" && [ "$(snap "$d/root")" = "$(cat "$d/b4")" ] && [ -e "$d/stick/A15W_Update.img" ] && [ -e "$d/stick/OCBM_RESTORE" ]' \
    "OCBM_RESTORE on the stick goes first: nothing changed, the image stays for the install after it (the truck, 2 Nov)"
  rm -f "$d/stick/OCBM_RESTORE"
  : > "$d/stick/ocbm-update-1.1.0.tgz"; refresh "$d"; snap "$d/root" > "$d/b5"; run_once "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: WAITING FOR THE UPDATE" "$d/stick/OCBM_RESULT.txt" && [ "$(snap "$d/root")" = "$(cat "$d/b5")" ] && [ -e "$d/stick/A15W_Update.img" ]' \
    "an update package on the stick: OCBM takes it at its start; nothing changed, the image stays (3 Nov)"
  rm -f "$d/stick/ocbm-update-1.1.0.tgz"
  for c in product firmware chip factory handmade stray damaged flash stick backup; do
    r="$T/$sh-$c"; make_box "$r"; extra=""
    case $c in
      product)  printf A15 > "$r/root/etc/box_product_type"; cp "$r/stick/A15W_Update.img" "$r/stick/A15_Update.img" ;;
      firmware) printf 2025.02.25.1521 > "$r/root/etc/software_version" ;;
      chip)     echo 0xb822 > "$r/sys/bus/sdio/devices/mmc0:0001:1/device" ;;
      factory)  echo 2 > "$r/sys/module/libcomposite/parameters/mfgmode" ;;
      handmade) blob "$r/root/usr/sbin/ocbmd" 100 ;;
      stray)    blob "$r/root/usr/sbin/iap2d" 100 ;;
      damaged)  echo x >> "$r/update/tmp/ocbm/script/radio_hal.sh" ;;
      flash)    extra="FAKE_FREE_KB=100" ;;
      stick)    extra="FAKE_STICK_FREE_KB=1000" ;;
      backup)   head -c 100 "$r/dev/mtd1" > "$r/dev/mtd1.x"; mv "$r/dev/mtd1.x" "$r/dev/mtd1" ;;
    esac
    snap "$r/root" > "$r/before"
    run_once "$sh" "$r" $extra; rc=$?
    check '[ $rc = 1 ] && grep -q "^OCBM install: REFUSED" "$r/stick/OCBM_RESULT.txt" && [ "$(snap "$r/root")" = "$(cat "$r/before")" ]' \
      "refuses on $c, adapter unchanged ($(sed -n 's/.*REFUSED: //p' "$r/once.out" | cut -c1-60)...)"
  done

  echo "== $sh: same-version guard after ocbm_revert.sh, and a retry keeps the real stock script"
  r="$T/$sh-again"; make_box "$r"; hk="$(cksum < "$r/root/etc/hichain/hks_keystore")"; run_once "$sh" "$r" >/dev/null; mkdir -p "$r/run"
  echo 'wpa_passphrase=ocbm' > "$r/root/etc/hostapd.conf"
  echo ccpa-eeff > "$r/root/etc/bluetooth_name"; echo ccpa-eeff > "$r/root/etc/.custom_bluetooth_name"   # the seam's, in the trial
  rm -rf "$r/root/etc/boa/www"    # as an install before 31 Oct left it
  env ROOT="$r/root" RUN="$r/run" "$sh" "$r/root/script/ocbm_revert.sh" --no-reboot "test" > "$r/revert.out" 2>&1; rc=$?
  check '[ $rc = 0 ] && [ ! -e "$r/root/script/ocbm_mode" ] && grep -qxF "reverted version=$VER" "$r/root/etc/ocbm/last_result.txt" && grep -qx "wpa_passphrase=secret" "$r/root/etc/hostapd.conf"' \
    "the installed ocbm_revert.sh records the version and puts hostapd.conf back from identity.tgz"
  check '[ "$(cksum < "$r/root/etc/hichain/hks_keystore")" = "$hk" ] && grep -q "put back the HiCar identity" "$r/revert.out"' \
    "it puts the unit's HiCar identity back from identity.tgz"
  check '[ -d "$r/root/etc/boa/www" ] && grep -q "made /etc/boa/www again" "$r/revert.out"' "it makes etc/boa/www again where an older install deleted it"
  check '[ "$(cat "$r/root/etc/bluetooth_name")" = "carlink " ] && [ ! -e "$r/root/etc/.custom_bluetooth_name" ] && grep -q "removed /etc/.custom_bluetooth_name" "$r/revert.out"' \
    "it puts the Bluetooth name back and removes the seam's name flag, which the install did not find"
  # Modes are masked by a non-root tar here, so the 2020 mtime shows the copy kept what it found (cp -p).
  touch -t 202101010000 "$T/ref2021"
  check '[ -z "$(find "$r/root/etc/hostapd.conf" -newer "$T/ref2021")" ]' \
    "it copies hostapd.conf back with cp -p (a plain cp left the dev adapter's 0777 file 0755, 31 Oct)"
  id1=$(cat "$r/root/etc/ocbm/install_id" 2>/dev/null)
  echo flagged > "$r/root/etc/ocbm/acc_direct_io"   # the earlier install's driver finding
  echo 2 > "$r/root/etc/ocbm/boot_attempts"
  echo "guard: 2 unfinished in a row" > "$r/root/script/radio_preload_off"; : > "$r/root/script/.radio_preload_inflight"
  echo "guard: 2 together attaches in a row failed" > "$r/root/script/radio_together_off"; echo 1 > "$r/root/script/.radio_together_failed"
  : > "$r/root/script/radio_preload_late"   # the owner's switch for the preload's old start
  refresh "$r"; run_once "$sh" "$r"; rc=$?
  check '[ $rc = 1 ] && grep -q "OCBM_RETRY" "$r/stick/OCBM_RESULT.txt"' "an undone version is refused without OCBM_RETRY"
  touch "$r/stick/OCBM_RETRY"; refresh "$r"; run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && installed "$r"' "with OCBM_RETRY it installs again, and start_main_service.stock.sh is still stock"
  check '[ ! -e "$r/stick/OCBM_RETRY" ] && [ -e "$r/stick/OCBM_RETRY.used" ]' "the install uses OCBM_RETRY up: it is renamed OCBM_RETRY.used"
  check '[ -n "$id1" ] && grep -qxE "[0-9a-f]{16}" "$r/root/etc/ocbm/install_id" && [ "$(cat "$r/root/etc/ocbm/install_id")" != "$id1" ]' \
    "the new install has a new install_id"
  check '[ ! -e "$r/root/etc/ocbm/acc_direct_io" ]' "and starts without the earlier install's acc_direct_io"
  check 'grep -q "^OCBM install: REFUSED" "$r/stick/OCBM_RESULT.prev.txt" && [ ! -e "$r/stick/OCBM_RESULT.txt" ]' \
    "the refusal's report is kept as OCBM_RESULT.prev.txt until finish.sh writes the new one"
  check '[ ! -e "$r/root/etc/ocbm/boot_attempts" ] && [ ! -e "$r/root/etc/ocbm/pending_result.txt" ]' "arming clears the earlier try's start counter and report"
  check '[ ! -e "$r/root/script/radio_preload_off" ] && [ ! -e "$r/root/script/.radio_preload_inflight" ]' "and the boot radio preload starts on again"
  check '[ ! -e "$r/root/script/radio_together_off" ] && [ ! -e "$r/root/script/.radio_together_failed" ]' "and the radio order's guard is lifted"
  check '[ -e "$r/root/script/radio_preload_late" ]' "an owner's /script/radio_preload_late stays, as the other owners' switches do"
  echo "== $sh: a Bluetooth name flag the install found comes back with the go-back"
  r="$T/$sh-btflag"; make_box "$r"; echo "My Car" > "$r/root/etc/.custom_bluetooth_name"; run_once "$sh" "$r" >/dev/null; mkdir -p "$r/run"
  check 'gzip -dc "$r/root/etc/ocbm/identity.tgz" | tar -tf - | grep -qx etc/.custom_bluetooth_name' "identity.tgz holds the Bluetooth name flag the install found"
  echo ccpa-eeff > "$r/root/etc/.custom_bluetooth_name"
  env ROOT="$r/root" RUN="$r/run" "$sh" "$r/root/script/ocbm_revert.sh" --no-reboot "test" > "$r/revert.out" 2>&1; rc=$?
  check '[ $rc = 0 ] && [ "$(cat "$r/root/etc/.custom_bluetooth_name")" = "My Car" ] && grep -q "put back /etc/.custom_bluetooth_name" "$r/revert.out"' \
    "the go-back puts it back over the seam's"
  echo "== $sh: re-install after a revert, on a flash with no extras left to delete"
  r="$T/$sh-reinst"; make_box "$r"; run_once "$sh" "$r" >/dev/null; mkdir -p "$r/run"
  env ROOT="$r/root" RUN="$r/run" "$sh" "$r/root/script/ocbm_revert.sh" --no-reboot "test" > "$r/revert.out" 2>&1
  old_kb=0; for rel in $(bash "$HERE/make_ocbm_installer.sh" --list); do
    case "$rel" in script/ocbm_dispatch.sh|script/radio_*) continue ;; esac   # the radio seam is kept
    old_kb=$((old_kb + $(du -sk "$r/root/$rel" | cut -f1))); done
  need=$(( $(sed -n 's/^need_kb=//p' "$T/img/tmp/ocbm/BUDGET") + 384 ))
  touch "$r/stick/OCBM_RETRY"; refresh "$r"
  B="$r/stick/OCBM_BACKUP/ABCDEF0123456789"; bk="$(cksum "$B"/*)"; echo changed >> "$r/dev/mtd2"
  run_once "$sh" "$r" FAKE_FREE_KB=$((need - old_kb + 8)); rc=$?
  check '[ $rc = 0 ] && installed "$r" && grep -q "removed the earlier try.s OCBM files ($old_kb KB)" "$r/install.log"' \
    "the earlier try's OCBM files are removed before the room is measured, then placed again"
  check '[ "$(cksum "$B"/*)" = "$bk" ] && grep -q "kept the earlier one" "$r/install.log"' \
    "the earlier try's flash backup is kept, not dumped over with the changed flash"
  head -c 100 "$B/mtd2.bin" > "$B/x"; mv "$B/x" "$B/mtd2.bin"
  r2="$T/$sh-badbk"; make_box "$r2"; mkdir -p "$r2/stick/OCBM_BACKUP"; cp -R "$B" "$r2/stick/OCBM_BACKUP/"
  bad="$(cksum "$r2/stick/OCBM_BACKUP/ABCDEF0123456789"/*)"; snap "$r2/root" > "$r2/b4"
  run_once "$sh" "$r2"; rc=$?
  # Never written over (8 Nov): it may be the only copy of the factory flash. Refused, with nothing changed.
  check '[ $rc = 1 ] && [ "$(cksum "$r2/stick/OCBM_BACKUP/ABCDEF0123456789"/*)" = "$bad" ] && [ "$(snap "$r2/root")" = "$(cat "$r2/b4")" ] && grep -q "never writes over one" "$r2/install.log"' \
    "a backup on the stick that doesn't check out is never written over: refused, nothing changed"

  echo "== $sh: install on an adapter restored to stock, with the radio seam left behind"
  r="$T/$sh-restored"; make_box "$r"
  for f in radio_ap_up.sh radio_detect.sh radio_hal.sh; do cp "$T/img/tmp/ocbm/script/$f" "$r/root/script/$f"; done
  echo "# an older OCBM's copy" >> "$r/root/script/radio_hal.sh"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && installed "$r"' "stock_restore.sh keeps radio_*.sh: the install goes ahead and replaces them"
  check 'grep -q "would overwrite" "$T/$sh-stray/once.out"' "any other OCBM file already there, with no /etc/ocbm, is still refused"

  echo "== $sh: a unit converted by hand before: its leftovers go (the truck adapter, 3 Nov)"
  leftovers() {  # $1 root: what the truck's factory dump holds and the dev adapter's has not
    mkdir -p "$1/usr/libexec" "$1/root/.ssh" "$1/lib"
    { head -c 2000 /dev/urandom; printf 'libz.so.1\n'; } > "$1/usr/sbin/dropbear"   # dropbear itself links libz
    blob "$1/usr/libexec/sftp-server" 2000; echo "ssh-ed25519 AAAA key" > "$1/root/.ssh/authorized_keys"
    echo ls > "$1/.ash_history"; echo ls > "$1/root/.ash_history"
    blob "$1/lib/libz.so.1.2.11" 3000; ln -s libz.so.1.2.11 "$1/lib/libz.so.1"; ln -s libz.so.1 "$1/lib/libz.so"
    printf '#!/bin/sh\necho ncm\n' > "$1/script/custom_init.sh"
  }
  r="$T/$sh-hand"; make_box "$r"; leftovers "$r/root"
  # A link to a file that names libz is not followed: the scan reads regular files only (the truck, 4 Nov: grep -r
  # read through 421 links, 358 of them to busybox, for every guarded entry).
  mkdir -p "$r/root/opt" "$r/root/usr/bin"; printf 'libz.so\n' > "$r/root/opt/zdoc"; ln -s ../../opt/zdoc "$r/root/usr/bin/zlink"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && installed "$r" && n=0 && for f in usr/sbin/dropbear usr/libexec/sftp-server root/.ssh/authorized_keys .ash_history root/.ash_history lib/libz.so.1.2.11 lib/libz.so.1 lib/libz.so script/custom_init.sh; do [ -e "$r/root/$f" ] || [ -L "$r/root/$f" ] && n=$((n+1)); done; [ $n = 0 ]' \
    "dropbear, sftp-server, authorized_keys, the shell histories, libz and custom_init.sh go"
  check 'grep -qx /usr/sbin/dropbear "$r/root/etc/ocbm/pruned.txt" && grep -qx /lib/libz.so.1.2.11 "$r/root/etc/ocbm/pruned.txt"' "and pruned.txt records them, as the rest of the prune"
  r="$T/$sh-hand2"; make_box "$r"; leftovers "$r/root"
  printf 'libz.so.1\n' >> "$r/root/usr/sbin/i2cset"                                  # a kept program links libz
  printf '#!/bin/sh\n[ -x /script/custom_init.sh ] && /script/custom_init.sh\necho stock\n' > "$r/root/script/start_main_service.sh"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && [ -e "$r/root/lib/libz.so.1.2.11" ] && [ -L "$r/root/lib/libz.so" ] && [ -e "$r/root/script/custom_init.sh" ] && [ ! -e "$r/root/usr/sbin/dropbear" ]' \
    "but libz stays while a kept program names it, and custom_init.sh while the stock start script calls it"
  check '[ "$(grep -c "keep /lib/libz.so.1.2.11" "$r/install.log")" = 1 ]' "the guard's scan runs once an install, not again at make_room"

  echo "== $sh: installed over an earlier OCBM, the programs this version retired go (retired.list, 8 Nov)"
  r="$T/$sh-retire"; make_box "$r"; blob "$r/root/usr/sbin/aa-bridge" 3000; chmod 755 "$r/root/usr/sbin/aa-bridge"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && installed "$r" && [ ! -e "$r/root/usr/sbin/aa-bridge" ] && grep -q "retired /usr/sbin/aa-bridge" "$r/install.log"' \
    "aa-bridge goes, and the log says so"

  echo "== $sh: a report Stage B still owes the stick, at the start the image installs at (the truck, 4 Nov)"
  # The revert ran with no stick in; at the next stock start the dispatcher's deliver() and this install meet.
  r="$T/$sh-owed"; make_box "$r"; mkdir -p "$r/root/etc/ocbm" "$r/run"
  printf 'OCBM install: BACK TO STOCK\nthe revert report\n' > "$r/root/etc/ocbm/pending_result.txt"
  echo "an older report" > "$r/stick/OCBM_RESULT.txt"
  run_once "$sh" "$r"; rc=$?
  run_finish "$sh" "$r"
  check '[ $rc = 0 ] && installed "$r" && awk "/^--- before that/{b=NR} /the revert report/{v=NR} END{exit !(b && v > b)}" "$r/stick/OCBM_RESULT.txt"' \
    "the install takes the owed report and puts it under its own"
  check '[ ! -e "$r/root/etc/ocbm/pending_result.txt" ] && grep -q "the revert" "$r/root/etc/ocbm/delivered_result.txt" && [ ! -e "$r/run/ocbm_install.running" ] && grep -q "an older report" "$r/stick/OCBM_RESULT.prev.txt"' \
    "counted delivered, so the dispatcher writes nothing beside it; the marker deliver() waits on is gone"

  echo "== $sh: not enough room after the prune"
  r="$T/$sh-tight"; make_box "$r"; run_once "$sh" "$r" FAKE_FREE_AFTER_KB=10; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: STOPPED" "$r/stick/OCBM_RESULT.txt" && stock_boot "$r" && [ ! -e "$r/root/script/ocbm_mode" ] && [ -e "$r/stick/A15W_Update.img.stopped" ]' \
    "stops before placing anything; the adapter still boots stock"

  # The owner's decision of 2 Dec 2026: the prune counted at 0.8 of its size by du. At 0.7 the 3.0.0 image refused the
  # one stock adapter measured (1,680 + 1,792 = 3,472 KB against 3,641), whose prune really left 3,760 KB.
  echo "== $sh: the room check at the one measured stock adapter's figures (28 Oct): the prune counted at 0.8"
  r="$T/$sh-measured"; measured_box "$r"; pk=$(du -sk "$r/root/etc/BoxHelper.apk" | cut -f1); g=$((pk * 8 / 10))
  run_once "$sh" "$r" FAKE_FREE_KB=1680 FAKE_FREE_AFTER_KB=3760; rc=$?
  check '[ "$pk" = 2560 ] && [ $rc = 0 ] && installed "$r" && grep -qxF "[ocbm] flash: 1680 KB free, ~2048 KB more after making room, OCBM needs 3257 KB + 384 KB spare" "$r/install.log" && grep -qxF "[ocbm] flash after making room: 3760 KB free" "$r/install.log"' \
    "1,680 KB free and a 2,560 KB prune, counted ~2,048 KB: 3,728 KB against the 3,641 the 3.0.0 image needs, and it installs"
  r="$T/$sh-online"; measured_box "$r"; run_once "$sh" "$r" FAKE_FREE_KB=$((3641 - g)) FAKE_FREE_AFTER_KB=3641; rc=$?
  check '[ $rc = 0 ] && installed "$r"' "on the line (free and the count make 3,641 KB exactly, and the prune leaves 3,641): it installs"
  r="$T/$sh-below"; measured_box "$r"; snap "$r/root" > "$r/before"
  run_once "$sh" "$r" FAKE_FREE_KB=$((3640 - g)) FAKE_FREE_AFTER_KB=3760; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: REFUSED" "$r/stick/OCBM_RESULT.txt" && grep -qF "Not enough flash: $((3640 - g)) KB free and about $g KB more after making room, but OCBM needs 3257 KB plus 384 KB spare." "$r/stick/OCBM_RESULT.txt" && grep -q "Nothing on the adapter was changed." "$r/stick/OCBM_RESULT.txt" && [ "$(snap "$r/root")" = "$(cat "$r/before")" ] && [ ! -e "$r/stick/OCBM_BACKUP" ] && [ -e "$r/stick/A15W_Update.img.refused" ]' \
    "1 KB below the line: REFUSED, not enough flash, nothing on the adapter changed and no backup taken"
  r="$T/$sh-short"; measured_box "$r"; run_once "$sh" "$r" FAKE_FREE_KB=1680 FAKE_FREE_AFTER_KB=3640; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: STOPPED" "$r/stick/OCBM_RESULT.txt" && grep -qF "After making room there are 3640 KB free, but OCBM needs 3257 KB plus 384 KB spare." "$r/stick/OCBM_RESULT.txt" && stock_boot "$r" && [ ! -e "$r/root/script/ocbm_mode" ] && [ ! -e "$r/root/usr/sbin/ocbmd" ] && [ ! -e "$r/root/etc/BoxHelper.apk" ]' \
    "counted through, but the prune frees less (1 KB short after it): STOPPED before anything is placed, stock still starts, the extras gone"
  check 'backup_whole "$r" && gzip -dc "$r/root/etc/ocbm/identity.tgz" | tar -tf - | grep -qx etc/riddle.conf && grep -qx /etc/BoxHelper.apk "$r/root/etc/ocbm/pruned.txt"' \
    "  the stick's flash backup whole, the identity archive on the adapter, and pruned.txt says what went"

  echo "== $sh: the flash runs out while a file is being placed, after the prune"
  r="$T/$sh-placefull"; make_box "$r"
  case "$sh" in
    *busybox*) mkdir -p "$r/root/usr/sbin/carplayd.new/carplayd"; how="a directory in the way: BusyBox's own cp" ;;   # no write can land
    *) how="half of it written, then no space" ;;
  esac
  run_once "$sh" "$r" PATH="$T/fullcp:$PATH"; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: STOPPED" "$r/stick/OCBM_RESULT.txt" && grep -qF "Could not write /usr/sbin/carplayd (the flash may be full or failing)." "$r/stick/OCBM_RESULT.txt" && stock_boot "$r" && [ ! -e "$r/root/script/ocbm_mode" ] && [ ! -e "$r/root/script/start_main_service.stock.sh" ] && [ -e "$r/stick/A15W_Update.img.stopped" ]' \
    "carplayd cannot be written ($how): STOPPED, the start script still stock's and no mode: the adapter starts stock"
  case "$sh" in *busybox*) ;; *)
    check 'grep -qxF "$r/root/usr/sbin/carplayd.new" "$T/fullcp.log"' "  (the copy really stopped half-way through carplayd)" ;;
  esac
  check '[ -z "$(find "$r/root" -type f -name "*.new")" ] && [ ! -e "$r/root/usr/sbin/carplayd" ] && cmp -s "$T/img/tmp/ocbm/usr/sbin/btd" "$r/root/usr/sbin/btd" && [ ! -e "$r/root/usr/sbin/iap2d" ] && [ ! -e "$r/root/usr/sbin/ocbmd" ]' \
    "  the file being written is gone; those placed before it stay, unused with no mode set; the rest never written"
  check 'n=0; for f in $PRUNED; do [ -e "$r/root/$f" ] && n=$((n+1)); done; [ $n = 0 ] && grep -q "own 2025.10.15.1127 image puts back what it ships" "$r/stick/OCBM_RESULT.txt" && backup_whole "$r"' \
    "  the extras are gone, the report says what puts them back, and the stick's flash backup is whole"
  rm -rf "$r/root/usr/sbin/carplayd.new"; refresh "$r"; run_once "$sh" "$r"; rc=$?
  check '[ $rc = 0 ] && installed "$r" && grep -q "removed the earlier try.s OCBM files" "$r/install.log" && grep -q "kept the earlier one" "$r/install.log"' \
    "the image again with room: the stopped try's files go first, its backup is kept, and it installs"

  echo "== $sh: no room for the arm step's two copies, after the place"
  # A directory holding one of the file's name stands in for a write the flash refuses: no cp replaces it.
  r="$T/$sh-armstock"; make_box "$r"; mkdir -p "$r/root/script/start_main_service.stock.sh.new/start_main_service.sh"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 1 ] && grep -qF "Could not keep a copy of the stock start script." "$r/stick/OCBM_RESULT.txt" && stock_boot "$r" && [ ! -e "$r/root/script/ocbm_mode" ]' \
    "the stock start script's copy: STOPPED, no mode written, the adapter starts stock"
  r="$T/$sh-armdisp"; make_box "$r"; mkdir -p "$r/root/script/start_main_service.sh.new/ocbm_dispatch.sh"
  run_once "$sh" "$r"; rc=$?
  check '[ $rc = 1 ] && grep -qF "Could not write the OCBM start script." "$r/stick/OCBM_RESULT.txt" && stock_boot "$r" && [ ! -e "$r/root/script/ocbm_mode" ] && cmp -s "$r/root/script/start_main_service.sh" "$r/root/script/start_main_service.stock.sh"' \
    "the OCBM start script: STOPPED, the mode it had written taken back, the adapter starts stock (its copy kept)"

  echo "== $sh: power lost while a file was being placed, then a retry on a tight flash (dev adapter, 3 Nov)"
  bins="$(bash "$HERE/make_ocbm_installer.sh" --list | grep '^usr/sbin/')"
  b1=$(echo "$bins" | sed -n 1p); b2=$(echo "$bins" | sed -n 2p); b3=$(echo "$bins" | sed -n 3p)
  need=$(( $(sed -n 's/^need_kb=//p' "$T/img/tmp/ocbm/BUDGET") + 384 ))
  r="$T/$sh-midplace"; make_box "$r"; run_once "$sh" "$r" STOP_AT=place >/dev/null
  cp "$T/img/tmp/ocbm/$b1" "$r/root/$b1"; cp "$T/img/tmp/ocbm/$b2" "$r/root/$b2"   # two files placed,
  head -c 50000 "$T/img/tmp/ocbm/$b3" > "$r/root/$b3.new"                        # the third cut short
  left=0; for f in "$r/root/$b1" "$r/root/$b2" "$r/root/$b3.new"; do left=$((left + $(du -sk "$f" | cut -f1))); done
  refresh "$r"; run_once "$sh" "$r" FAKE_FREE_KB=$((need - left + 8)); rc=$?
  check '[ $rc = 0 ] && installed "$r" && grep -q "removed the earlier try.s OCBM files ($left KB)" "$r/install.log"' \
    "the cut try's files, the half-written one too, are removed and the room measured: it installs"
  check '[ -z "$(find "$r/root" -name "*.new")" ]' "no .new is left on the flash"
  r="$T/$sh-midfirst"; make_box "$r"; run_once "$sh" "$r" STOP_AT=place >/dev/null
  head -c 50000 "$T/img/tmp/ocbm/$b1" > "$r/root/$b1.new"   # cut while writing the first file
  left=$(du -sk "$r/root/$b1.new" | cut -f1)
  refresh "$r"; run_once "$sh" "$r" FAKE_FREE_KB=$((need - left + 8)); rc=$?
  check '[ $rc = 0 ] && installed "$r" && [ -z "$(find "$r/root" -name "*.new")" ]' \
    "a cut during the first file: its .new is removed and counted as well"
  r="$T/$sh-midtight"; make_box "$r"; run_once "$sh" "$r" STOP_AT=place >/dev/null
  head -c 50000 "$T/img/tmp/ocbm/$b1" > "$r/root/$b1.new"
  refresh "$r"; run_once "$sh" "$r" FAKE_FREE_KB=10; rc=$?
  check '[ $rc = 1 ] && grep -q "^OCBM install: REFUSED" "$r/stick/OCBM_RESULT.txt" && grep -q "Only the earlier try.s unused OCBM files were removed" "$r/stick/OCBM_RESULT.txt" && stock_boot "$r"' \
    "too little room even so: refused, and the report says what was removed"

  echo "== $sh: power lost at each step, then the stick goes in again"
  for s in backup make_room place arm rename hand_off; do
    r="$T/$sh-pl-$s"; make_box "$r"; run_once "$sh" "$r" STOP_AT=$s; rc=$?
    check '[ $rc = 99 ] && { stock_boot "$r" || installed "$r"; }' "power lost before $s: boots stock or fully armed"
    run_once "$sh" "$r"; rc=$?
    if [ "$s" = hand_off ]; then
      check '[ $rc = 1 ] && installed "$r" && grep -q "ALREADY INSTALLED" "$r/stick/OCBM_RESULT.txt"' "re-run after power loss before $s: already installed"
    else
      check '[ $rc = 0 ] && installed "$r"' "re-run after power loss before $s completes"
    fi
  done

  echo "== $sh: over USB (Carlink3 route)"
  r="$T/$sh-ota"; make_box "$r"; rm -rf "$r/stick"; run_once "$sh" "$r" ROUTE=ota; rc=$?
  check '[ $rc = 0 ] && installed "$r" && [ -s "$r/root/etc/ocbm/identity.tgz" ] && [ ! -d "$r/stick" ]' "installs with no stick: identity archive only"
  run_finish "$sh" "$r"
  check 'grep -q "INSTALLED (trial)" "$r/result.txt" && [ ! -e "$r/rebooted" ]' "finish.sh leaves the restart to update_box_ota.sh"

  echo "== $sh: over USB, a version undone before installs again (the same-version guard is the stick's)"
  r="$T/$sh-ota-again"; make_box "$r"; run_once "$sh" "$r" >/dev/null; mkdir -p "$r/run"
  env ROOT="$r/root" RUN="$r/run" "$sh" "$r/root/script/ocbm_revert.sh" --no-reboot "test" > "$r/revert.out" 2>&1
  check 'grep -qxF "reverted version=$VER" "$r/root/etc/ocbm/last_result.txt"' "the revert recorded the version"
  refresh "$r"; rm -rf "$r/stick"; run_once "$sh" "$r" ROUTE=ota; rc=$?
  check '[ $rc = 0 ] && installed "$r"' "installs again with no stick and no OCBM_RETRY: each install over USB is a press of Convert"
done

[ "$fails" -eq 0 ] && echo "ocbm_installer_test: all passed" || { echo "ocbm_installer_test: $fails failed"; exit 1; }
