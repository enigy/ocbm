#!/usr/bin/env bash
# ocbm_update_test.sh — updating an adapter that already runs OCBM, on the host: ocbm_update.sh
# places a package, the dispatcher (ocbm_dispatch.sh as /script/start_main_service.sh) runs its trial
# and keeps it or puts the old version back, and tools/make_ocbm_update.sh builds packages that fit.
# Synthetic converted adapters in a scratch tree (ROOT, RUN, SYS, PROC); the self-test, ocbm_boot.sh
# and the respawn wrappers are stand-ins, the update, the dispatcher and the revert are the real
# scripts. Under every POSIX shell found (sh, dash), because the box runs busybox ash. Needs no
# adapter and no box build.
#
#   tools/ocbm_update_test.sh
set -u
export LC_ALL=C
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
INST="$REPO/ccpa/installer"
T="$(mktemp -d "${TMPDIR:-/tmp}/ocbm_update_test.XXXXXX")"
# Hermetic: a supplicant this host built (tools/build_wpa_supplicant.sh) stays out of the payloads built here, which are
# bench builds without one, asked for by name (the release review's R3: any other build refuses without it). The
# supplicant's own checks at the end set the variable empty, and their own WPA_INSTALL_DIR.
export WPA_INSTALL_DIR="$T/no_such_wpa_install" OCBM_BENCH_WITHOUT_SUPPLICANT=1
reap() { pkill -f "$T/" 2>/dev/null; sleep 0.2; }
trap 'reap; if [ -n "${KEEP:-}" ]; then echo "scratch kept: $T"; else rm -rf "$T"; fi' EXIT
fails=0
ok()   { echo "  ok   $*"; }
bad()  { echo "  FAIL $*"; fails=$((fails + 1)); }
check() { if eval "$1"; then ok "$2"; else bad "$2"; fi; }
waitfor() {  # $1 condition, $2 seconds
  local i=0
  until eval "$1"; do i=$((i + 1)); [ "$i" -ge $(($2 * 10)) ] && return 1; sleep 0.1; done
}
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
OLD="1.0.0 ocbm old"
NEW="1.1.0 ocbm new"

stand_in() {  # $1 path, $2 mark file, $3 extra shell line
  printf '#!/bin/sh\necho ran >> "%s"\n%s\n' "$2" "${3:-exit 0}" > "$1"; chmod 755 "$1"
}
# The old version's own files: what the adapter runs before the update. The dispatcher and the update
# script are the real ones, so a package that replaces them replaces the real thing.
old_tree() {  # $1 dir
  mkdir -p "$1/usr/sbin" "$1/script"
  printf 'old-ocbmd\n' > "$1/usr/sbin/ocbmd"
  printf 'old-carplayd\n' > "$1/usr/sbin/carplayd"
  printf 'btd-same\n' > "$1/usr/sbin/btd"
  printf 'old-oldprog\n' > "$1/usr/sbin/oldprog"   # a program the new version no longer ships
  cp "$INST/ocbm_dispatch.sh" "$1/script/ocbm_dispatch.sh"
  cp "$INST/ocbm_update.sh" "$1/script/ocbm_update.sh"
  chmod 755 "$1"/usr/sbin/* "$1"/script/*
}
sums_of() {  # $1 tree: its SHA256SUMS, as the installer image and the package carry them
  ( cd "$1" && find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r f; do sha "$f"; done ) | awk '{print $1 "  " $2}'
}
make_box() {  # $1 dir, $2 mode: a one-file install of $OLD
  local d="$1" R="$1/root" k
  mkdir -p "$R/script" "$R/etc/ocbm" "$R/usr/sbin" "$d/run" "$d/stick" "$d/proc" "$d/sys/bus/sdio/devices/mmc0" \
           "$d/sys/module/libcomposite/parameters"
  old_tree "$d/old"
  cp -p "$d/old/usr/sbin/"* "$R/usr/sbin/"
  cp -p "$d/old/script/ocbm_update.sh" "$R/script/ocbm_update.sh"
  cp -p "$d/old/script/ocbm_dispatch.sh" "$R/script/start_main_service.sh"
  cp "$INST/ocbm_revert.sh" "$R/script/ocbm_revert.sh"; chmod 755 "$R/script/ocbm_revert.sh"
  stand_in "$R/script/start_main_service.stock.sh" "$d/m.stock"
  stand_in "$R/script/ocbm_boot.sh" "$d/m.boot"
  stand_in "$R/script/init_gpio.sh" "$d/m.gpio"
  for k in run_ocbmd run_supervisor; do stand_in "$R/script/$k.sh" "$d/m.$k" 'exec sleep 30'; done
  # the self-test stand-in: fails when $d/st.fail exists
  stand_in "$R/script/ocbm_selftest.sh" "$d/m.selftest" \
    "[ -e '$d/st.fail' ] && { echo 'FAILED after 30 s: ocbmd is not running'; exit 1; }
echo 'PASSED in 3 s'"
  echo "$2" > "$R/script/ocbm_mode"
  [ "$2" = final ] && rm -f "$R/script/start_main_service.stock.sh"
  echo "$OLD" > "$R/etc/ocbm/installed_version"
  echo "--- first start" > "$R/etc/ocbm/first_start.txt"
  echo A15W > "$R/etc/box_product_type"
  echo 0x9159 > "$d/sys/bus/sdio/devices/mmc0/device"
  echo 0 > "$d/sys/module/libcomposite/parameters/mfgmode"
  : > "$d/proc/mounts"
  echo "42.17 80.00" > "$d/proc/uptime"
}
# A package that takes $OLD to $NEW: new ocbmd, a new program (newprog), the same btd, oldprog retired
# (etc/ocbm/retired.list), and with $2 = dispatch a changed start script too. $3 = from_min. $4 = what to
# leave out of files/.
make_pkg() {  # $1 out file, $2 extra ('' | dispatch), $3 from_min, $4 omit
  local w="$T/pkg.$$" k
  rm -rf "$w"; mkdir -p "$w/new"
  old_tree "$w/new"
  printf 'new-ocbmd\n' > "$w/new/usr/sbin/ocbmd"
  printf 'new-newprog\n' > "$w/new/usr/sbin/newprog"
  chmod 755 "$w/new/usr/sbin/newprog"
  rm -f "$w/new/usr/sbin/oldprog"
  mkdir -p "$w/new/etc/ocbm"; printf '# retired\nusr/sbin/oldprog\n' > "$w/new/etc/ocbm/retired.list"
  [ "$2" = dispatch ] && printf '\n# changed in %s\n' "$NEW" >> "$w/new/script/ocbm_dispatch.sh"
  mkdir -p "$w/pkg"
  sums_of "$w/new" > "$w/pkg/SHA256SUMS"
  old_tree "$w/oldref"; sums_of "$w/oldref" > "$w/oldsums"
  while read -r s rel; do
    [ "$(awk -v r="$rel" '$2 == r {print $1}' "$w/oldsums")" = "$s" ] && continue
    [ -n "${4:-}" ] && [ "$rel" = "$4" ] && continue
    mkdir -p "$w/pkg/files/$(dirname "$rel")"; cp -p "$w/new/$rel" "$w/pkg/files/$rel"
  done < "$w/pkg/SHA256SUMS"
  echo "$NEW" > "$w/pkg/VERSION"
  echo "${3:-1.0.0}" > "$w/pkg/FROM_MIN"
  ( cd "$w/pkg" && tar -cf - . ) | gzip -c > "$1"
  rm -rf "$w"
}
update() {  # $1 shell, $2 dir, then KEY=VALUE overrides: run ocbm_update.sh as ocbmd does
  local sh="$1" d="$2"; shift 2
  env ROOT="$d/root" SYS="$d/sys" PROC="$d/proc" RUN="$d/run" REBOOT="touch $d/rebooted" "$@" \
    "$sh" "$d/root/script/ocbm_update.sh" "$d/run/ocbm-update.tgz" > "$d/update.out" 2>&1
}
boot() {  # $1 shell, $2 dir, then KEY=VALUE overrides: one start of the adapter
  local sh="$1" d="$2"; shift 2
  env ROOT="$d/root" RUN="$d/run" STICK="$d/stick" PROC="$d/proc" SYS="$d/sys" POLL=1 STICK_WAIT=1 STICK_PKG_WAIT=2 \
      UMOUNT=true REBOOT="touch $d/rebooted" BTD_UP=true BTD_SECS=4 "$@" "$sh" "$d/root/script/start_main_service.sh" > "$d/boot.out" 2>&1
}
# An update package and its .sha256 on the adapter's stick, mounted ($2 $3 as make_pkg's).
stick_pkg() {  # $1 dir, $2 extra, $3 from_min
  make_pkg "$1/stick/ocbm-update-1.1.0.tgz" "${2:-}" "${3:-}"
  ( cd "$1/stick" && sha ocbm-update-1.1.0.tgz > ocbm-update-1.1.0.tgz.sha256 )
  echo "/dev/sda1 $1/stick vfat rw 0 0" > "$1/proc/mounts"
}
stick_says() { grep -q "^OCBM update: $2" "$1/stick/OCBM_RESULT.txt" 2>/dev/null; }
restart() { reap; rm -rf "${1:?}/run"; mkdir -p "$1/run"; rm -f "$1"/m.* "$1/rebooted"; }  # power cycle: /tmp is gone
content() { cat "$1/root/$2" 2>/dev/null; }
is_old() {  # $1 dir: the old version in place, nothing of the update left
  [ "$(content "$1" usr/sbin/ocbmd)" = old-ocbmd ] && [ ! -e "$1/root/usr/sbin/newprog" ] \
    && [ "$(content "$1" usr/sbin/oldprog)" = old-oldprog ] && [ ! -e "$1/root/etc/ocbm/retired.list" ] \
    && cmp -s "$1/root/script/start_main_service.sh" "$1/old/script/ocbm_dispatch.sh" \
    && [ "$(content "$1" etc/ocbm/installed_version)" = "$OLD" ] && [ ! -e "$1/root/etc/ocbm/update_pending" ] \
    && [ -z "$(find "$1/root" -name '*.prev' -o -name '*.new' | head -1)" ]
}
is_new() {  # $1 dir: the update kept, its .prev copies gone, the program it retired deleted
  [ "$(content "$1" usr/sbin/ocbmd)" = new-ocbmd ] && [ "$(content "$1" usr/sbin/newprog)" = new-newprog ] \
    && [ ! -e "$1/root/usr/sbin/oldprog" ] \
    && [ "$(content "$1" usr/sbin/btd)" = btd-same ] \
    && [ "$(content "$1" etc/ocbm/installed_version)" = "$NEW" ] && [ ! -e "$1/root/etc/ocbm/update_pending" ] \
    && [ -z "$(find "$1/root" -name '*.prev' -o -name '*.new' | head -1)" ]
}
result_is() { grep -q "^$2" "$1/root/etc/ocbm/update_result" 2>/dev/null; }
# The boot preload's two guards as the real radio_hal.sh keeps them, on starts that hang inside both (the preload and
# its together attach never finish): ocbm_boot.sh becomes a stand-in that waits for the self-test's pass, as the real
# one starts the preload in a trial (OCBM_PRELOAD_AFTER), then sources a path-moved radio_hal.sh for its functions and
# runs the preload's guard and mark (do_preload, which "hangs" at its next step) and the order's guard and the attach's
# mark (bt_order, write_empty). What each guard decided goes to $1/guards, one "start done" line a start.
guard_boot() {  # $1 dir
  local d="$1" R="$1/root"
  sed -e "s#/script/#$R/script/#g; s#/etc/ocbm#$R/etc/ocbm#g; s#/tmp/#$d/run/#g; s#/proc/#$d/proc/#g; s#/sys/#$d/sys/#g" \
    "$REPO/ccpa/rootfs/script/radio_hal.sh" > "$d/radio_hal.moved.sh"
  cat > "$R/script/ocbm_boot.sh" <<EOF
#!/bin/sh
echo ran >> "$d/m.boot"
(
  i=0; while [ ! -e "$d/run/ocbm_selftest_passed" ] && [ \$i -lt 100 ]; do i=\$((i + 1)); sleep 0.1; done
  RADIO_HAL_FUNCS=1 . "$d/radio_hal.moved.sh"
  ( sdio_wait() { exit 0; }; do_preload; echo "preload rc=\$?" >> "$d/guards" )
  ( RADIO_BT_AFTER_WLAN=1; RADIO_BT_TOGETHER=1; bt_order; echo "order=\$_bto off=\$_bto_off" >> "$d/guards"
    if [ "\$_bto" = together ]; then write_empty "\$TOGETHER_MARK"; fi )
  echo "start done" >> "$d/guards"
) </dev/null >/dev/null 2>&1 &
exit 0
EOF
  chmod 755 "$R/script/ocbm_boot.sh"
}
starts_done() { [ "$(grep -c '^start done' "$1/guards" 2>/dev/null)" -ge "$2" ]; }
# The set-up network (M3), off in 3.0.0 (the release review's R1): radio_hal.sh's setup_ap_on, the real script with its
# paths moved into the box (through a placeholder, so a scratch path under /tmp is never moved twice), asked as ocbmd
# would; no_setup_network: refused at its gate, before any lock, nothing of a set-up network there (the second lock).
setup_asked() {  # $1 shell, $2 dir
  sed -e "s#/etc/ocbm#@B@/root/etc/ocbm#g; s#/tmp/#@B@/run/#g; s#/proc/#@B@/proc/#g; s#/sys/#@B@/sys/#g" \
      -e "s#/script/#@B@/root/script/#g; s#@B@#$2#g" "$REPO/ccpa/rootfs/script/radio_hal.sh" > "$2/radio_hal.setup.sh"
  "$1" "$2/radio_hal.setup.sh" setup_ap_on > "$2/setup.out" 2>&1; echo $? > "$2/setup.rc"
}
no_setup_network() {  # $1 dir
  [ "$(cat "$1/setup.rc")" = 1 ] && grep -qF "setup_ap_on: refused: the set-up network is off ($1/root/etc/ocbm/wifi_setup_off)" "$1/setup.out" \
    && [ ! -e "$1/run/.radio_lock_wlan" ] && [ ! -e "$1/run/.radio_setup_ap" ] && [ ! -e "$1/run/hostapd_setup.conf" ]
}

. "$HERE/test_shells.sh"
for sh in ${SHELLS:-$(distinct_shells sh dash)}; do
  command -v "$sh" >/dev/null 2>&1 || { echo "== $sh: not installed, skipped"; continue; }

  echo "== $sh: an update on a final adapter that passes its self-test"
  d="$T/$sh-pass"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  echo "guard: 2 unfinished in a row" > "$d/root/script/radio_preload_off"; echo 1 > "$d/root/script/.radio_preload_unfinished"
  echo "guard: 2 together attaches in a row failed" > "$d/root/script/radio_together_off"; echo 1 > "$d/root/script/.radio_together_failed"
  : > "$d/root/script/.radio_together_inflight"; : > "$d/root/script/radio_preload_late"
  : > "$d/root/script/radio_handover_off"; : > "$d/root/script/radio_handover_on"   # the handover's retired off file, an owner's opt-in
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && [ -e "$d/rebooted" ] && grep -qx placed "$d/root/etc/ocbm/update_pending"' "placed, journalled, restarting"
  check '[ ! -e "$d/root/script/radio_handover_off" ] && [ -e "$d/root/script/radio_handover_on" ]' \
    "the handover's retired off file goes with the update; an owner's opt-in stays"
  check '[ ! -e "$d/root/script/radio_preload_off" ] && [ ! -e "$d/root/script/.radio_preload_unfinished" ]' "the new version starts with the boot radio preload on"
  check '[ ! -e "$d/root/script/radio_together_off" ] && [ ! -e "$d/root/script/.radio_together_failed" ] && [ ! -e "$d/root/script/.radio_together_inflight" ] && [ -e "$d/root/script/radio_preload_late" ]' \
    "and tries the radio order again: the guard's off file, its count and mark lifted; the owner's radio_preload_late kept"
  check '[ "$(content "$d" usr/sbin/ocbmd)" = new-ocbmd ] && [ "$(content "$d" usr/sbin/ocbmd.prev)" = old-ocbmd ]' \
    "the new ocbmd in place, the old one kept as .prev"
  check '! grep -q "usr/sbin/btd" "$d/root/etc/ocbm/update_pending"' "a file that did not change is left alone"
  check 'grep -qx "replace script/start_main_service.sh" "$d/root/etc/ocbm/update_pending" && [ "$(grep -E "^(replace|add) " "$d/root/etc/ocbm/update_pending" | tail -1)" = "replace script/start_main_service.sh" ]' \
    "the start script is swapped last"
  check '[ ! -e "$d/run/ocbm-update.tgz" ] && [ ! -d "$d/run/ocbm-update" ]' "the package and its unpacked copy go"
  : > "$d/root/script/radio_preload_off"   # an older updater's one-event flag, which it left behind
  : > "$d/root/script/radio_handover_off"   # and the handover's retired off file, which an older updater keeps
  echo "guard: 2 together attaches in a row failed" > "$d/root/script/radio_together_off"   # and the radio order's guard
  : > "$d/root/script/.radio_together_inflight"; echo 1 > "$d/root/script/.radio_together_failed"
  restart "$d"; touch "$d/run/ocbmd_answered"; boot "$sh" "$d"   # a host answered: Carlink connected
  check 'waitfor "[ ! -e $d/root/script/radio_preload_off ]" 5' "the update's first start clears a flag an older updater left"
  check 'waitfor "[ ! -e $d/root/script/radio_handover_off ]" 5 && [ -e "$d/root/script/radio_handover_on" ]' \
    "  and the handover's retired off file, the owner's opt-in kept"
  check '[ ! -e "$d/root/script/radio_together_off" ] && [ ! -e "$d/root/script/.radio_together_inflight" ] && [ ! -e "$d/root/script/.radio_together_failed" ]' \
    "  and the radio order's guard (its off file, mark and count), which an older updater left"
  check 'waitfor "is_new \"$d\"" 5' "the trial passes and a host is answered: the update is kept, installed_version moves on"
  check 'result_is "$d" "committed $NEW (from $OLD)"' "update_result: committed"
  check '[ ! -e "$d/rebooted" ] && [ -e "$d/m.boot" ] && [ "$(cat "$d/root/script/ocbm_mode")" = final ]' "no restart; still final"

  # The radio guards through an open trial (the 21 Nov review E, corrected). No host comes, so the trial stays open, and
  # every start's self-test passes, which deletes update_attempts: until 21 Nov every start read as the first, and the
  # lift there wiped what the start before had left, so neither guard could trip. Now the lift is once per update.
  echo "== $sh: an open trial's radio guards count across its starts; the lift is once per update"
  d="$T/$sh-guards"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch; update "$sh" "$d"; guard_boot "$d"
  for k in 1 2 3; do
    restart "$d"; boot "$sh" "$d"; waitfor "starts_done '$d' $k" 15
    cp "$d/run/box.log" "$d/box.$k" 2>/dev/null
    cp "$d/root/script/.radio_preload_unfinished" "$d/pre.$k" 2>/dev/null; cp "$d/root/script/.radio_together_failed" "$d/tog.$k" 2>/dev/null
  done
  check 'grep -q "the radio guards lifted for this update" "$d/box.1" && ! grep -q "radio guards lifted" "$d/box.2" "$d/box.3" && [ "$(grep -cx guards_lifted "$d/root/etc/ocbm/update_pending")" = 1 ]' \
    "the trial's first start lifts both guards and records it in the journal; its later starts do not lift"
  check '[ "$(cat "$d/pre.2" 2>/dev/null)" = 1 ] && [ "$(cat "$d/tog.2" 2>/dev/null)" = 1 ]' \
    "start 2: the marks a hang at start 1 left are still there and counted (the preload's 1, the order's 1)"
  check 'grep -q "^guard: 2 unfinished in a row" "$d/root/script/radio_preload_off" && grep -qx "preload rc=1" "$d/guards"' \
    "start 3: the preload's guard trips (radio_preload_off: guard), the preload does not run"
  check 'grep -q "^guard: 2 together attaches in a row" "$d/root/script/radio_together_off" && grep -qx "order=wlan_first off=guard" "$d/guards"' \
    "  and the order's guard trips (radio_together_off: guard), Wi-Fi first"
  check 'grep -qx placed "$d/root/etc/ocbm/update_pending" && [ -e "$d/root/usr/sbin/ocbmd.prev" ]' "  the trial still open (no host answered), nothing committed"
  # A journal with no record (one an older updater placed, or a power cut between the lift and its record): lifted at
  # its next start, and recorded then.
  grep -vx guards_lifted "$d/root/etc/ocbm/update_pending" > "$d/j" && cp "$d/j" "$d/root/etc/ocbm/update_pending"
  restart "$d"; boot "$sh" "$d"; waitfor "starts_done '$d' 4" 15
  check 'grep -q "the radio guards lifted for this update" "$d/run/box.log" && [ ! -e "$d/root/script/radio_preload_off" ] && [ "$(grep -cx guards_lifted "$d/root/etc/ocbm/update_pending")" = 1 ]' \
    "a journal with no record (an older updater's, or a power cut before the record): lifted at its next start, recorded"
  check '[ "$(tail -2 "$d/guards" | head -1)" = "order=together off=-" ]' "  and the order is together again"

  # The changed-file list on a full /tmp (the 21 Nov review, 2): an append that keeps nothing read as "no files changed",
  # and the version moved on with nothing placed. A package whose work-file path is a link to /dev/null stands in for
  # it (the list then keeps nothing of what is appended); /dev/full, where there is one, for an append that fails.
  for sink in /dev/null /dev/full; do
    [ -e "$sink" ] || continue
    d="$T/$sh-list$(basename "$sink")"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
    w="$T/listpkg"; rm -rf "$w"; mkdir -p "$w"; ( cd "$w" && gzip -dc "$d/run/ocbm-update.tgz" | tar -xf - )
    ln -s "$sink" "$w/changed"; ( cd "$w" && tar -cf - . ) | gzip -c > "$d/run/ocbm-update.tgz"; rm -rf "$w"
    update "$sh" "$d"; rc=$?
    check '[ $rc = 1 ] && is_old "$d" && result_is "$d" "refused $NEW: Could not write the update.s work files"' \
      "the changed-file list cannot hold what is appended ($sink): refused, nothing changed"
  done

  # The retire list (8 Nov): a commit a power cut stopped part way finishes at the next start, retired files and all.
  echo "== $sh: a power cut mid-commit: the next start finishes it, the retired program deleted"
  d="$T/$sh-cutcommit"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"
  check '[ "$(content "$d" usr/sbin/oldprog)" = old-oldprog ]' "placed: the retired program is still there during the trial"
  echo committing >> "$d/root/etc/ocbm/update_pending"; rm -f "$d/root/usr/sbin/ocbmd.prev"   # cut after the first .prev went
  restart "$d"; boot "$sh" "$d"
  check 'waitfor "is_new \"$d\"" 5 && result_is "$d" "committed $NEW (from $OLD)"' "committed at the next start, oldprog deleted"
  check 'grep -q "retired /usr/sbin/oldprog" "$d/run/box.log"' "the log says what was retired"

  # Kept only once ocbmd has answered a host: the self-test needs none, and an update that breaks the
  # accessory link passes it (the Mac, 4 Nov: 1.0.2's dispatcher committed before the first HELLO, and an
  # answer_watch timeout after that "rolled back" nothing, with blank versions, and restarted).
  echo "== $sh: an update's trial is kept once a host is answered, and only then"
  d="$T/$sh-deaf"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; : > "$d/root/script/radio_together_off"   # the owner's own radio order switch (empty: no guard)
  restart "$d"; boot "$sh" "$d" ANSWER_SECS=3
  check 'waitfor "grep -q \"self-test passed; the update is kept once\" $d/run/box.log" 5 && [ -e "$d/root/usr/sbin/ocbmd.prev" ] && grep -qx placed "$d/root/etc/ocbm/update_pending"' \
    "the self-test passes with no host: not committed, the .prev copies kept"
  check '[ -e "$d/root/script/radio_together_off" ]' "  the update's first start keeps an owner's own radio order switch (only a guard's goes)"
  echo 40 > "$d/run/ocbmd_heard"; echo "500.00 80.00" > "$d/proc/uptime"
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 8' "heard and never answered: the old version back, and a restart"
  check 'result_is "$d" "rolled_back $NEW: ocbmd heard the host for 460 s and never answered it (kept $OLD)"' \
    "update_result names both versions and why"
  # OCBM_WIFI_RESET in a final adapter's update trial, which runs no stick update: the reset is done all the same. Since
  # 3.0.0 it removes the link alone (the release review's R1): the record that a host used the adapter stays, no leave.
  d="$T/$sh-wreset"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; restart "$d"; echo x > "$d/root/etc/ocbm/wifi_link"; echo x > "$d/root/etc/ocbm/host_seen"
  touch "$d/stick/OCBM_WIFI_RESET"; echo "/dev/sda1 $d/stick vfat rw 0 0" > "$d/proc/mounts"; boot "$sh" "$d"
  check 'waitfor "[ -e $d/stick/OCBM_WIFI_RESET.txt ]" 5 && [ ! -e "$d/root/etc/ocbm/wifi_link" ] && [ -e "$d/root/etc/ocbm/host_seen" ] && [ ! -e "$d/root/etc/ocbm/wifi_setup_once" ] && [ -e "$d/root/etc/ocbm/wifi_setup_off" ]' \
    "OCBM_WIFI_RESET during a final adapter's update trial: the link goes; the record stays, no leave, the lock stays"
  check 'grep -qx placed "$d/root/etc/ocbm/update_pending" && [ ! -e "$d/rebooted" ]' "  and the trial stays open for its host"
  d="$T/$sh-heard"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; boot "$sh" "$d" ANSWER_SECS=3
  sleep 2; touch "$d/run/ocbmd_answered"
  check 'waitfor "is_new \"$d\"" 8 && result_is "$d" "committed $NEW (from $OLD)" && [ ! -e "$d/rebooted" ]' "answered: committed, the .prev copies gone"
  echo 40 > "$d/run/ocbmd_heard"; echo "500.00 80.00" > "$d/proc/uptime"; rm -f "$d/run/ocbmd_answered"; sleep 4
  check 'is_new "$d" && result_is "$d" "committed $NEW (from $OLD)" && [ ! -e "$d/rebooted" ]' \
    "after the commit, a host heard and not answered rolls nothing back and restarts nothing"
  d="$T/$sh-respawn"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; echo "41.00 80.00" > "$d/proc/uptime"; echo 40 > "$d/run/ocbmd_heard"; boot "$sh" "$d" ANSWER_SECS=30
  sleep 2; touch "$d/run/ocbmd_answered"   # ocbmd restarted single-threaded, and the answer came from the new one
  check 'waitfor "is_new \"$d\"" 8 && result_is "$d" "committed $NEW"' "answered across an ocbmd restart: committed"
  d="$T/$sh-nohost"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; boot "$sh" "$d"
  check 'waitfor "grep -q \"self-test passed; the update is kept once\" $d/run/box.log" 5' "a start with no host leaves the trial open"
  restart "$d"; boot "$sh" "$d"; restart "$d"; boot "$sh" "$d"
  check 'waitfor "grep -q \"self-test passed; the update is kept once\" $d/run/box.log" 5 && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ ! -e "$d/root/etc/ocbm/update_attempts" ]' \
    "and so do more of them: a start that passes its self-test is not counted against the update"
  touch "$d/run/ocbmd_answered"
  check 'waitfor "is_new \"$d\"" 8' "until a host is answered: committed then"

  # btd starts only once a host subscribes, and the self-test does not check it: the commit waits for it
  # (the Mac, 5 Nov: an update whose btd never came up would be kept, with no Bluetooth and no way back).
  d="$T/$sh-nobtd"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered"; boot "$sh" "$d" BTD_UP=false
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 12 && result_is "$d" "rolled_back $NEW: btd never came up"' \
    "answered, but btd never came up: the old version back, and a restart"
  d="$T/$sh-radiooff"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered" "$d/run/radio_off"; boot "$sh" "$d" BTD_UP=false
  check 'waitfor "is_new \"$d\"" 8' "with the radios off on purpose, btd is not waited for: committed"

  # The commit's own check (BTD_UP left to its default, btd_session_up), a btd process always there (BTD_RUNNING): a
  # btd only ARMED between host sessions (16 Nov 2026: up and invisible, waiting for a host) is no btd serving one (the
  # release review of resident-bt, A1-3). It names itself in /tmp/.btd_armed and has published no phase.
  d="$T/$sh-armedonly"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered"
  echo 4242 > "$d/run/.btd_armed"; mkdir -p "$d/proc/4242"
  boot "$sh" "$d" BTD_UP= BTD_RUNNING=true
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 12 && result_is "$d" "rolled_back $NEW: btd never came up"' \
    "a btd only armed, never serving the host: not up, the old version back"
  # The same with a phase file beside it (one an earlier btd left, which every arm now removes): the armed pid alone
  # decides this one (the second review of resident-bt, item 4; without a phase the check before it already says no).
  d="$T/$sh-armedphase"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered" "$d/run/bt_phase"
  echo 4244 > "$d/run/.btd_armed"; mkdir -p "$d/proc/4244"
  boot "$sh" "$d" BTD_UP= BTD_RUNNING=true
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 12 && result_is "$d" "rolled_back $NEW: btd never came up"' \
    "a phase file beside a live armed btd: still not up, the old version back"
  d="$T/$sh-session"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered" "$d/run/bt_phase"
  boot "$sh" "$d" BTD_UP= BTD_RUNNING=true
  check 'waitfor "is_new \"$d\"" 8 && grep -q "btd is up, serving the host" "$d/run/box.log"' \
    "a btd serving the host (its phase published, none armed): committed"
  d="$T/$sh-stalearmed"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered" "$d/run/bt_phase"; echo 4243 > "$d/run/.btd_armed"
  boot "$sh" "$d" BTD_UP= BTD_RUNNING=true
  check 'waitfor "is_new \"$d\"" 8' "an armed file naming no live process (a crashed armed btd's): the session btd counts"
  d="$T/$sh-noproc"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/run/ocbmd_answered" "$d/run/bt_phase"
  boot "$sh" "$d" BTD_UP= BTD_RUNNING=false
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 12' "a phase file a dead btd left, no btd running: not up"

  echo "== $sh: an update whose self-test fails goes back to the version it replaced"
  d="$T/$sh-fail"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
  update "$sh" "$d"; restart "$d"; touch "$d/st.fail"; boot "$sh" "$d"
  check 'waitfor "is_old \"$d\" && [ -e \"$d/rebooted\" ]" 5' "the old version back, newprog gone, oldprog kept, and a restart"
  check 'result_is "$d" "rolled_back $NEW: its start-up self-test failed"' "update_result: rolled_back, with the reason"
  check '[ "$(cat "$d/root/script/ocbm_mode")" = final ]' "still final"

  echo "== $sh: a trial adapter's failed update falls back to the old OCBM, not to stock"
  d="$T/$sh-trial"; make_box "$d" trial; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; restart "$d"; touch "$d/st.fail"; boot "$sh" "$d"
  check 'waitfor "[ -e \"$d/rebooted\" ]" 5 && is_old "$d"' "the old OCBM back"
  check '[ "$(cat "$d/root/script/ocbm_mode")" = trial ] && [ ! -e "$d/m.stock" ] && [ ! -e "$d/root/etc/ocbm/pending_result.txt" ]' \
    "still in its trial, stock not started, no revert"
  check '[ ! -e "$d/root/etc/ocbm/boot_attempts" ]' "the update's failed start does not count against the install's trial"
  restart "$d"; rm -f "$d/st.fail"; boot "$sh" "$d"
  check 'waitfor "[ -e \"$d/m.selftest\" ]" 5 && [ ! -e "$d/m.stock" ] && [ "$(cat "$d/root/script/ocbm_mode")" = trial ]' \
    "the next start is the old OCBM's ordinary trial start"
  d="$T/$sh-trial-missing"; make_box "$d" trial; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; restart "$d"; chmod -x "$d/root/usr/sbin/ocbmd"; boot "$sh" "$d"
  check '[ -e "$d/rebooted" ] && is_old "$d" && result_is "$d" "rolled_back $NEW: /usr/sbin/ocbmd is missing" && [ ! -e "$d/m.stock" ] && [ "$(cat "$d/root/script/ocbm_mode")" = trial ]' \
    "a file missing in the update's trial puts the old OCBM back and restarts, not stock"

  echo "== $sh: two starts that never pass put the old version back before OCBM starts"
  d="$T/$sh-hang"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; restart "$d"; echo 2 > "$d/root/etc/ocbm/update_attempts"; echo flagged > "$d/root/etc/ocbm/acc_direct_io"; boot "$sh" "$d"
  check 'is_old "$d" && result_is "$d" "rolled_back $NEW: OCBM 1.1.0 started 2 times in a row"' "rolled back at boot"
  check '[ ! -e "$d/root/etc/ocbm/acc_direct_io" ]' "the rollback clears acc_direct_io: it may be the update gadget's, not the old one's (the Mac, 4 Nov)"
  check '[ -e "$d/m.boot" ] && [ ! -e "$d/rebooted" ]' "and the old OCBM starts, with no restart"

  echo "== $sh: a power cut at every step ends on a working version"
  for at in unpack checks place journal swap swap-mid restart; do
    d="$T/$sh-cut-$at"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" dispatch
    update "$sh" "$d" STOP_AT="$at"; rc=$?
    restart "$d"; touch "$d/run/ocbmd_answered"; boot "$sh" "$d"
    case "$at" in
      restart) check 'waitfor "is_new \"$d\"" 5' "cut before $at: the trial runs and keeps the update" ;;
      journal)   # .new files written, no journal: the old version runs; the next update run removes them
        check '[ $rc = 99 ] && [ "$(content "$d" usr/sbin/ocbmd)" = old-ocbmd ] && [ ! -e "$d/root/etc/ocbm/update_pending" ] && waitfor "[ -e \"$d/m.boot\" ]" 5' \
          "cut before $at: the old version, with .new files for the next run to remove" ;;
      swap|swap-mid)
        check '[ $rc = 99 ] && waitfor "is_old \"$d\"" 5 && result_is "$d" "rolled_back $NEW: power was lost while the update was being placed"' \
          "cut before $at: the next start undoes it" ;;
      *) check '[ $rc = 99 ] && [ "$(content "$d" usr/sbin/ocbmd)" = old-ocbmd ] && [ ! -e "$d/root/etc/ocbm/update_pending" ]' \
           "cut before $at: the old version, untouched" ;;
    esac
  done
  d="$T/$sh-cut-place2"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d" STOP_AT=journal; restart "$d"; make_pkg "$d/run/ocbm-update.tgz" ""   # .new files left; power cycled; the update again
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ -z "$(find "$d/root" -name "*.new" | head -1)" ]' \
    "a run after a cut before the journal starts over, and leaves no .new behind"
  d="$T/$sh-cut-strays"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d" STOP_AT=journal; restart "$d"; echo garbage > "$d/run/ocbm-update.tgz"; update "$sh" "$d"
  check '[ -z "$(find "$d/root" -name "*.new" | head -1)" ] && [ "$(content "$d" usr/sbin/ocbmd)" = old-ocbmd ]' \
    "a refused run removes the .new files a cut left"
  d="$T/$sh-cut-commit"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; echo committing >> "$d/root/etc/ocbm/update_pending"; rm -f "$d/root/usr/sbin/ocbmd.prev"
  restart "$d"; boot "$sh" "$d"
  check 'is_new "$d" && result_is "$d" "committed $NEW"' "cut in the commit: the next start finishes it"
  d="$T/$sh-cut-undo"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; echo "rolling_back=its start-up self-test failed" >> "$d/root/etc/ocbm/update_pending"
  mv -f "$d/root/usr/sbin/ocbmd.prev" "$d/root/usr/sbin/ocbmd"   # the undo had got one file back
  restart "$d"; boot "$sh" "$d"
  check 'is_old "$d" && result_is "$d" "rolled_back $NEW: its start-up self-test failed"' "cut in the undo: the next start finishes it"

  echo "== $sh: refusals change nothing"
  refusal() {  # $1 label, $2 expected words, then KEY=VALUE overrides; the box and package as set up
    what="$1"; words="$2"; shift 2
    update "$sh" "$d" "$@"; rc=$?
    check '[ $rc = 1 ] && is_old "$d" && result_is "$d" "refused" && grep -q "$words" "$d/root/etc/ocbm/update_result" && [ ! -e "$d/rebooted" ] && [ ! -d "$d/run/ocbm_mode.lock" ]' "$what"
  }
  d="$T/$sh-r-room"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "too little flash for the new files and the spare" "Not enough flash" FAKE_FREE_KB=300
  d="$T/$sh-r-damaged"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  mkdir -p "$T/x" && (cd "$T/x" && gzip -dc "$d/run/ocbm-update.tgz" | tar -xf - && echo tampered >> files/usr/sbin/ocbmd \
    && tar -cf - . | gzip -c > "$d/run/ocbm-update.tgz") && rm -rf "$T/x"
  refusal "a file that does not match its sum" "do not match their checksums"
  d="$T/$sh-r-garbage"; make_box "$d" final; echo garbage > "$d/run/ocbm-update.tgz"
  refusal "a package that is not one" "could not be unpacked"
  d="$T/$sh-r-same"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="1.0.0 ocbm again"; make_pkg "$d/run/ocbm-update.tgz" ""; NEW="$NEW_SAVE"
  refusal "a version that is not newer" "already runs OCBM 1.0.0"
  echo off > "$d/run/bench_update_any_version"   # how Carlink clears a bench flag it cannot delete
  refusal "a bench flag that reads off is no flag" "already runs OCBM 1.0.0"
  : > "$d/run/bench_update_any_version"   # the bench flag (empty or on): the same VERSION with new code is placed
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && grep -q "\[bench\] placing 1.0.0 over 1.0.0" "$d/run/box.log"' \
    "with /tmp/bench_update_any_version the same version is placed, and says so"
  # The Mac's 2.6.0 review, BH-3: the flag passes the version check only; a later refusal leaves no "placing" line.
  d="$T/$sh-r-bench-room"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="1.0.0 ocbm again"; make_pkg "$d/run/ocbm-update.tgz" ""; NEW="$NEW_SAVE"
  : > "$d/run/bench_update_any_version"
  refusal "the bench flag, then too little flash: refused" "Not enough flash" FAKE_FREE_KB=300
  check '! grep -q "\[bench\] placing" "$d/run/box.log"' "and no [bench] placing line for it"
  d="$T/$sh-r-bench-from"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="1.0.0 ocbm again"; make_pkg "$d/run/ocbm-update.tgz" "" 1.0.5; NEW="$NEW_SAVE"
  : > "$d/run/bench_update_any_version"
  refusal "the bench flag, then an adapter older than FROM_MIN: refused" "updates OCBM 1.0.5 or newer"
  check '! grep -q "\[bench\] placing" "$d/run/box.log"' "and no [bench] placing line for it"
  d="$T/$sh-bench-older"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="0.9.0 ocbm older"; make_pkg "$d/run/ocbm-update.tgz" "" 0.9.0; NEW="$NEW_SAVE"
  refusal "an older VERSION, no flag: refused" "already runs OCBM 1.0.0; this package is 0.9.0"
  : > "$d/run/bench_update_any_version"
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && grep -q "\[bench\] placing 0.9.0 over 1.0.0" "$d/run/box.log"' \
    "with the flag an older VERSION is placed, and says so"
  d="$T/$sh-r-older"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" "" 1.0.5
  refusal "an adapter older than FROM_MIN" "updates OCBM 1.0.5 or newer"
  d="$T/$sh-r-lacks"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" "" 1.0.0 usr/sbin/ocbmd
  refusal "a package that lacks a file this adapter needs" "lacks /usr/sbin/ocbmd"
  d="$T/$sh-r-confirmed"; make_box "$d" trial; echo confirmed > "$d/root/script/ocbm_mode"; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "a confirmed trial waits for its finish" "finishes its install when this drive ends"
  d="$T/$sh-r-nomode"; make_box "$d" final; rm -f "$d/root/script/ocbm_mode"; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "an adapter on stock" "does not run a one-file OCBM install"
  d="$T/$sh-r-product"; make_box "$d" final; echo A15H > "$d/root/etc/box_product_type"; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "another product" "not an A15W"
  d="$T/$sh-r-chip"; make_box "$d" final; echo 0x4354 > "$d/sys/bus/sdio/devices/mmc0/device"; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "another chip" "is not one OCBM supports"
  d="$T/$sh-r-mfg"; make_box "$d" final; echo 1 > "$d/sys/module/libcomposite/parameters/mfgmode"; make_pkg "$d/run/ocbm-update.tgz" ""
  refusal "factory mode" "factory mode 1"
  d="$T/$sh-r-parse"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  mkdir -p "$T/x" && (cd "$T/x" && gzip -dc "$d/run/ocbm-update.tgz" | tar -xf - && mkdir -p files/script \
    && printf 'if then fi (\n' > files/script/ocbm_dispatch.sh \
    && awk -v s="$(sha files/script/ocbm_dispatch.sh | cut -c1-64)" '$2 == "script/ocbm_dispatch.sh" {$1 = s; print $1 "  " $2; next} {print}' SHA256SUMS > S2 \
    && mv S2 SHA256SUMS && tar -cf - . | gzip -c > "$d/run/ocbm-update.tgz") && rm -rf "$T/x"
  refusal "a start script that does not parse" "does not parse"
  d="$T/$sh-r-pending"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; rm -f "$d/rebooted"; make_pkg "$d/run/ocbm-update.tgz" ""; update "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "already in its trial" "$d/root/etc/ocbm/update_result"' "an update already in its trial"
  d="$T/$sh-r-lock"; make_box "$d" final; make_pkg "$d/run/ocbm-update.tgz" ""; mkdir -p "$d/run/ocbm_mode.lock"
  update "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && is_old "$d"' "while a go-back or the finish holds the lock"

  echo "== $sh: the rest"
  d="$T/$sh-bump"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="1.0.1 ocbm bump"
  w="$T/bump"; rm -rf "$w"; mkdir -p "$w"; old_tree "$T/bumptree"; sums_of "$T/bumptree" > "$w/SHA256SUMS"; rm -rf "$T/bumptree"
  echo "$NEW" > "$w/VERSION"; echo 1.0.0 > "$w/FROM_MIN"; (cd "$w" && tar -cf - .) | gzip -c > "$d/run/ocbm-update.tgz"
  : > "$d/root/script/radio_together_off"; echo 1 > "$d/root/script/.radio_together_failed"   # the owner's switch, a count
  : > "$d/root/script/radio_handover_off"   # the handover's retired off file
  : > "$d/root/script/radio_preload_late"   # an owner's switch for the preload's old start
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && [ ! -e "$d/rebooted" ] && [ "$(content "$d" etc/ocbm/installed_version)" = "$NEW" ] && result_is "$d" "committed $NEW"' \
    "a new version with no new files: committed at once, no restart"
  check '[ -e "$d/root/script/radio_together_off" ] && [ ! -e "$d/root/script/.radio_together_failed" ]' \
    "an owner's own radio order switch stays through an update; the guard's count goes"
  check '[ ! -e "$d/root/script/radio_handover_off" ]' "  and with no new files to place, the handover's retired off file goes all the same"
  check '[ -e "$d/root/script/radio_preload_late" ]' "  and the owner's radio_preload_late stays (the 21 Nov review G)"
  NEW="$NEW_SAVE"
  d="$T/$sh-revert"; make_box "$d" trial; make_pkg "$d/run/ocbm-update.tgz" ""; update "$sh" "$d"
  env ROOT="$d/root" RUN="$d/run" REBOOT="touch $d/rebooted.revert" "$sh" "$d/root/script/ocbm_revert.sh" "Go back" > /dev/null 2>&1; rc=$?
  check '[ $rc = 1 ] && [ "$(cat "$d/root/script/ocbm_mode")" = trial ] && [ ! -e "$d/rebooted.revert" ]' \
    "a go-back waits while an update is in its trial"
  d="$T/$sh-beta"; make_box "$d" final; NEW_SAVE="$NEW"; NEW="1.1.0-beta.1 ocbm beta"; make_pkg "$d/run/ocbm-update.tgz" ""
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ]' "a pre-release (1.1.0-beta.1) is newer than 1.0.0"
  NEW="$NEW_SAVE"
  d="$T/$sh-beta2"; make_box "$d" final; echo "1.1.0 ocbm rel" > "$d/root/etc/ocbm/installed_version"
  NEW_SAVE="$NEW"; NEW="1.1.0-beta.2 ocbm beta"; make_pkg "$d/run/ocbm-update.tgz" "" 1.0.0
  update "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && grep -q "already runs OCBM 1.1.0" "$d/root/etc/ocbm/update_result"' "but older than 1.1.0 itself"
  NEW="$NEW_SAVE"

  # Two steps (the owner's decision, 1 Dec 2026): a release package names 2.7.1's sums alone, so it carries only what
  # changed since 2.7.1 and says FROM_MIN 2.7.1. Each published version's own updater, where git has it (its tag; 1.0.1
  # has none and was built at bd4a13c), refuses it at FROM_MIN before it counts a file: one line in update_result, nothing
  # else written, no restart. Without that history (a shallow clone) this tree's updater, 2.7.1's, stands in.
  echo "== $sh: a release package from 2.7.1 alone: every older published version refuses it, 2.7.1 takes it"
  OLD_SAVE="$OLD"; NEW_SAVE="$NEW"; NEW="3.0.0 ocbm next"
  for v in 1.0.1 1.0.2 1.0.3 1.0.4 1.0.5 1.0.6 2.0.0 2.5.0 2.6.0 2.6.1 2.6.5 2.7.0 2.7.1; do
    OLD="$v ocbm published"; d="$T/$sh-two-$v"; make_box "$d" final
    ref="v$v"; [ "$v" = 1.0.1 ] && ref=bd4a13c
    who="this tree's updater"
    if git -C "$REPO" show "${ref}:ccpa/installer/ocbm_update.sh" > "$d/published_update.sh" 2>/dev/null && [ -s "$d/published_update.sh" ]; then
      cp "$d/published_update.sh" "$d/root/script/ocbm_update.sh"; who="its own updater"
    fi
    make_pkg "$d/run/ocbm-update.tgz" "" 2.7.1
    update "$sh" "$d"; rc=$?
    if [ "$v" = 2.7.1 ]; then
      check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ -e "$d/rebooted" ]' \
        "OCBM 2.7.1 ($who) takes it: placed, restarting into its trial"
    else
      check '[ $rc = 1 ] && is_old "$d" && [ "$(cat "$d/root/etc/ocbm/update_result")" = "refused $NEW: This package updates OCBM 2.7.1 or newer; the adapter runs $v." ] && [ ! -e "$d/rebooted" ] && [ ! -d "$d/run/ocbm_mode.lock" ] && [ ! -d "$d/run/ocbm-update" ]' \
        "OCBM $v ($who) refuses it, nothing changed"
    fi
  done
  # A bench unit runs a bench build that keeps the last published number, 2.7.1. The package leaves out every file the
  # release has as 2.7.1 had it, so a unit whose own copy of one of those differs is refused ("lacks"), nothing changed;
  # one whose bench files are all files the release changes too takes it.
  OLD="2.7.1 ocbm bench"; d="$T/$sh-two-bench"; make_box "$d" final
  printf 'bench-btd\n' > "$d/root/usr/sbin/btd"; make_pkg "$d/run/ocbm-update.tgz" "" 2.7.1
  update "$sh" "$d"; rc=$?
  check '[ $rc = 1 ] && is_old "$d" && [ "$(content "$d" usr/sbin/btd)" = bench-btd ] && [ "$(cat "$d/root/etc/ocbm/update_result")" = "refused $NEW: The package lacks /usr/sbin/btd, which this adapter needs: it updates from OCBM 2.7.1, and the adapter runs 2.7.1." ]' \
    "a bench unit labelled 2.7.1 whose btd differs, which the release left as 2.7.1 had it: refused (lacks), nothing changed"
  d="$T/$sh-two-bench2"; make_box "$d" final
  printf 'bench-ocbmd\n' > "$d/root/usr/sbin/ocbmd"; make_pkg "$d/run/ocbm-update.tgz" "" 2.7.1
  update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ "$(content "$d" usr/sbin/ocbmd)" = new-ocbmd ]' \
    "a bench unit labelled 2.7.1 whose ocbmd differs, which the release changes too: takes it"
  OLD="$OLD_SAVE"; NEW="$NEW_SAVE"

  # The set-up network's lock across the update from 2.7.1 (the release review's R1): 2.7.1's dispatcher writes none,
  # and the update's first trial start, under the dispatcher the update placed, writes it before ocbm_boot.sh starts ocbmd.
  # 2.7.1's own dispatcher where git has it (its tag); without that history this tree's, its lock taken out, stands in.
  echo "== $sh: an update from 2.7.1: its first trial start writes the set-up network's lock"
  OLD_SAVE="$OLD"; NEW_SAVE="$NEW"; OLD="2.7.1 ocbm published"; NEW="3.0.0 ocbm next"
  d="$T/$sh-lock271"; make_box "$d" final; who="this tree's, its lock taken out"
  if git -C "$REPO" show "v2.7.1:ccpa/installer/ocbm_dispatch.sh" > "$d/dispatch271.sh" 2>/dev/null && [ -s "$d/dispatch271.sh" ]; then
    who="2.7.1's own"
  else
    sed '/^setup_lock()/,/^}/d; /^setup_lock/d' "$INST/ocbm_dispatch.sh" > "$d/dispatch271.sh"
  fi
  cp "$d/dispatch271.sh" "$d/root/script/start_main_service.sh"; chmod 755 "$d/root/script/start_main_service.sh"
  stand_in "$d/root/script/ocbm_boot.sh" "$d/m.boot" "[ -e '$d/root/etc/ocbm/wifi_setup_off' ] && echo setup_off=there >> '$d/m.boot'; exit 0"
  boot "$sh" "$d"
  check 'waitfor "[ -e $d/m.boot ]" 5 && [ ! -e "$d/root/etc/ocbm/wifi_setup_off" ] && ! grep -q "^setup_lock" "$d/dispatch271.sh"' \
    "a start under 2.7.1 ($who dispatcher): no lock"
  restart "$d"; make_pkg "$d/run/ocbm-update.tgz" dispatch 2.7.1; update "$sh" "$d"; rc=$?
  check '[ $rc = 0 ] && grep -qx placed "$d/root/etc/ocbm/update_pending" && [ ! -e "$d/root/etc/ocbm/wifi_setup_off" ]' \
    "  the update placed, the new start script last: still no lock"
  restart "$d"; boot "$sh" "$d"
  check 'waitfor "grep -q \"self-test passed; the update is kept once\" $d/run/box.log" 5 && [ -e "$d/root/etc/ocbm/wifi_setup_off" ] && grep -qx setup_off=there "$d/m.boot"' \
    "  the update's first trial start writes the lock before ocbm_boot.sh starts ocbmd"
  setup_asked "$sh" "$d"
  check 'no_setup_network "$d"' "  and setup_ap_on, asked as ocbmd would, refuses at its gate: no set-up network"
  touch "$d/run/ocbmd_answered"
  check 'waitfor "is_new \"$d\"" 8 && [ -e "$d/root/etc/ocbm/wifi_setup_off" ]' "  answered: the update kept, and the lock with it"
  OLD="$OLD_SAVE"; NEW="$NEW_SAVE"

  # Offline, from a USB stick (Scott, 3 Nov): no internet on the head unit and no computer.
  echo "== $sh: an update from a USB stick"
  d="$T/$sh-stick"; make_box "$d" final; stick_pkg "$d" dispatch; boot "$sh" "$d"
  check 'waitfor "[ -e $d/rebooted ]" 15 && grep -qx placed "$d/root/etc/ocbm/update_pending"' "a final start takes the package and restarts into its trial"
  check '[ -e "$d/stick/ocbm-update-1.1.0.tgz.used" ] && [ ! -e "$d/stick/ocbm-update-1.1.0.tgz" ]' "used once: renamed .used"
  restart "$d"; touch "$d/run/ocbmd_answered"; boot "$sh" "$d"
  check 'waitfor "is_new \"$d\" && stick_says \"$d\" UPDATED" 15 && grep -q "committed $NEW (from $OLD)" "$d/stick/OCBM_RESULT.txt" && grep -q "No update is guaranteed" "$d/stick/OCBM_RESULT.txt"' \
    "the trial passes, and OCBM_RESULT.txt on the stick says UPDATED, with the disclaimer"
  restart "$d"; boot "$sh" "$d"; sleep 3
  check '[ ! -e "$d/rebooted" ] && is_new "$d"' "the stick left in does nothing more"

  d="$T/$sh-stickfail"; make_box "$d" trial; stick_pkg "$d" ""; boot "$sh" "$d"
  check 'waitfor "[ -e $d/rebooted ]" 15' "a trial start takes the package too"
  touch "$d/st.fail"; restart "$d"; boot "$sh" "$d"
  check 'waitfor "[ -e $d/rebooted ]" 15 && is_old "$d"' "its self-test fails: the old version back, and a restart"
  restart "$d"; boot "$sh" "$d"
  # All of it inside waitfor: deliver() moves stick_result.txt aside only after the report's mv and sync
  # (a race on the Mac, 3 Nov), and a busy host needs the time.
  check 'waitfor "stick_says \"$d\" \"ROLLED BACK\" && grep -q \"rolled_back $NEW\" \"$d/stick/OCBM_RESULT.txt\" && [ ! -e \"$d/root/etc/ocbm/stick_result.txt\" ]" 15' \
    "the report waits through that restart, then says ROLLED BACK"

  d="$T/$sh-sticksum"; make_box "$d" final; stick_pkg "$d" ""; echo "0000  ocbm-update-1.1.0.tgz" > "$d/stick/ocbm-update-1.1.0.tgz.sha256"
  boot "$sh" "$d"
  check 'waitfor "stick_says \"$d\" REFUSED" 15 && grep -q "does not match" "$d/stick/OCBM_RESULT.txt" && [ -e "$d/stick/ocbm-update-1.1.0.tgz.refused" ] && [ ! -e "$d/rebooted" ] && is_old "$d"' \
    "a package that does not match its .sha256: refused, renamed .refused, nothing changed"
  d="$T/$sh-stickold"; make_box "$d" final; echo "$NEW" > "$d/root/etc/ocbm/installed_version"; stick_pkg "$d" ""; boot "$sh" "$d"
  check 'waitfor "stick_says \"$d\" REFUSED" 15 && grep -q "already runs OCBM" "$d/stick/OCBM_RESULT.txt" && [ -e "$d/stick/ocbm-update-1.1.0.tgz.refused" ] && [ ! -e "$d/rebooted" ]' \
    "not newer: refused with ocbm_update.sh's reason"
  d="$T/$sh-stickmin"; make_box "$d" final; stick_pkg "$d" "" 1.0.5; boot "$sh" "$d"
  check 'waitfor "stick_says \"$d\" REFUSED" 15 && grep -q "updates OCBM 1.0.5 or newer" "$d/stick/OCBM_RESULT.txt" && is_old "$d"' "FROM_MIN too new: refused"
  d="$T/$sh-stickroom"; make_box "$d" trial; stick_pkg "$d" ""; boot "$sh" "$d" FAKE_FREE_KB=1
  check 'waitfor "stick_says \"$d\" REFUSED" 15 && grep -q "Not enough flash" "$d/stick/OCBM_RESULT.txt" && grep -q "remove stock CarPlay" "$d/stick/OCBM_RESULT.txt" && is_old "$d"' \
    "a trial without room: refused, saying how to make it"
  d="$T/$sh-stickconf"; make_box "$d" confirmed; stick_pkg "$d" ""; boot "$sh" "$d"; sleep 4
  check '[ -e "$d/stick/ocbm-update-1.1.0.tgz" ] && [ ! -e "$d/stick/OCBM_RESULT.txt" ]' "confirmed: the package waits for the finish, untouched"
  d="$T/$sh-sticklate"; make_box "$d" final; stick_pkg "$d" ""; : > "$d/proc/mounts"; boot "$sh" "$d"; sleep 3
  echo "/dev/sda1 $d/stick vfat rw 0 0" > "$d/proc/mounts"; sleep 3
  check '[ -e "$d/stick/ocbm-update-1.1.0.tgz" ] && [ ! -e "$d/rebooted" ]' "a stick put in after the start waits for the next start"
  d="$T/$sh-sticktwo"; make_box "$d" final; stick_pkg "$d" ""; cp "$d/stick/ocbm-update-1.1.0.tgz" "$d/stick/ocbm-update-1.0.9.tgz"; boot "$sh" "$d"
  check 'waitfor "stick_says \"$d\" REFUSED" 15 && grep -q "more than one" "$d/stick/OCBM_RESULT.txt" && is_old "$d"' "two packages: refused, neither used"
done

echo "== newer() under BusyBox awk, the adapter's"
# 3 Nov: under BusyBox 1.32.1's awk newer() was false for every pair, and every update was refused.
# The same BusyBox tools/busybox_suites.sh finds: $BUSYBOX, then PATH, then /opt/busybox-1.32.1.
BB="${BUSYBOX:-$(command -v busybox 2>/dev/null || true)}"
[ -n "$BB" ] || { [ -x /opt/busybox-1.32.1/busybox ] && BB=/opt/busybox-1.32.1/busybox; }
if [ -n "$BB" ] && "$BB" awk 'BEGIN{}' 2>/dev/null; then
  mkdir -p "$T/bb"; ln -sf "$BB" "$T/bb/awk"
  sed -n '/^newer() {/,/^}/p' "$INST/ocbm_update.sh" > "$T/newer.sh"
  got=$(PATH="$T/bb:$PATH" sh -c '. "$1"; for p in "1.0.1 1.0.0" "1.10.0 1.9.0" "1.0.0 1.0.0" "1.1.0-beta.1 1.1.0" "1.1.0 1.1.0-beta.1" "1.1.0-beta.2 1.1.0-beta.1" "1.0.0 1.0.1"; do set -- $p; newer $1 $2 && printf y || printf n; done' _ "$T/newer.sh")
  check '[ "$got" = yynnyyn ]' "1.0.1>1.0.0, 1.10.0>1.9.0, not 1.0.0>1.0.0, betas below their release, and reverses ($got)"
else
  echo "  (skipped: no busybox on this host; tools/awk_lint.py in ocbm_installer_test.sh covers the form)"
fi

echo "== make_ocbm_update.sh"
b="$T/build"; mkdir -p "$b/bin" "$b/inst" "$b/from" "$b/out"
for f in ocbmd iap2d carplayd btd; do printf '%s v1\n' "$f" > "$b/bin/$f"; done
printf 'irs\n' > "$b/irs"
for f in ocbm_dispatch ocbm_selftest ocbm_revert ocbm_finish ocbm_update ocbm_restore; do cp "$INST/$f.sh" "$b/inst/$f.sh"; done
cp "$INST/retired.list" "$b/inst/retired.list"
echo 1.0.0 > "$b/inst/VERSION"
printf 'final_kb=3900\ntrial_kb=1252\n' > "$b/inst/update_budget"
export BIN_DIR="$b/bin" IRS_BIN="$b/irs" INSTALLER_DIR="$b/inst" PUBLISHED=""   # no published versions but those named below
stage_payload() {  # $1 dir: the payload's files as the installer image would carry them
  rm -rf "$1"; mkdir -p "$1"
  "$REPO/tools/make_ocbm_installer.sh" --sources | while IFS='|' read -r src dst; do mkdir -p "$1/$(dirname "$dst")"; cp "$src" "$1/$dst"; done
}
src_sums() {  # the payload's SHA256SUMS as the installer image would carry it
  stage_payload "$b/stage"; sums_of "$b/stage"; rm -rf "$b/stage"
}
src_sums > "$b/from/SHA256SUMS"; echo "1.0.0 ocbm base" > "$b/from/VERSION"
check '! "$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" "$b/out" >/dev/null 2>&1' "refuses to build a package of the version it updates from"
echo 1.1.0 > "$b/inst/VERSION"; printf 'ocbmd v2\n' > "$b/bin/ocbmd"
out=$("$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" "$b/out" 2>&1); rc=$?
pk="$b/out/ocbm-update-1.1.0.tgz"
mkdir -p "$b/x" && (cd "$b/x" && gzip -dc "$pk" | tar -xf -)
check '[ $rc = 0 ] && [ -s "$pk" ] && [ -s "$pk.sha256" ]' "builds ocbm-update-1.1.0.tgz and its .sha256"
check '[ "$(cd "$b/x/files" && find . -type f | sed "s|^\./||")" = usr/sbin/ocbmd ]' "files/ holds only what changed since FROM_MIN"
check '[ "$(wc -l < "$b/x/SHA256SUMS")" = "$(wc -l < "$b/from/SHA256SUMS")" ] && grep -q " script/ocbm_update.sh$" "$b/x/SHA256SUMS"' \
  "SHA256SUMS covers every payload file, the update script included"
check '[ "$(cat "$b/x/FROM_MIN")" = 1.0.0 ] && grep -q "^1.1.0 ocbm " "$b/x/VERSION" && grep -qx "trial=yes" "$b/x/ROOM"' \
  "VERSION, FROM_MIN and ROOM (fits a trial adapter)"
# GNU tar lists the owner as "root/root", macOS tar as "root  root" after the link count.
check 'gzip -dc "$pk" | tar -tvf - | awk "\$2 == \"root/root\" || (\$3 == \"root\" && \$4 == \"root\") {next} {bad = 1} END {exit bad}" && ! gzip -dc "$pk" | tar -tf - | grep -q "\._"' \
  "every entry root-owned, and no AppleDouble ._ entries"
printf 'final_kb=3900\ntrial_kb=300\n' > "$b/inst/update_budget"
out=$("$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" "$b/out" 2>&1); rc=$?
rm -rf "$b/x"; mkdir -p "$b/x" && (cd "$b/x" && gzip -dc "$pk" | tar -xf -)
check '[ $rc = 0 ] && grep -qx "trial=no" "$b/x/ROOM" && echo "$out" | grep -q "finishing their install first"' \
  "over the trial budget: built, marked trial=no"
printf 'final_kb=200\ntrial_kb=100\n' > "$b/inst/update_budget"
check '! "$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" "$b/out" >/dev/null 2>&1' "over the final budget: no package (no adapter could take it)"
# Two published versions whose builds differ (the Mac, 14 Nov): 1.0.5 and 2.0.0 shipped another toolchain's
# iap_role_switch than 1.0.1, so a package built from 1.0.1's sums alone left it out, and their updaters refused it.
printf 'final_kb=3900\ntrial_kb=1252\n' > "$b/inst/update_budget"
mkdir -p "$b/from2"; echo "1.0.5 ocbm other" > "$b/from2/VERSION"
awk -v z="$(printf "%064d" 0)" '$2 ~ /iap_role_switch$/ {$1 = z} {print $1 "  " $2}' "$b/from/SHA256SUMS" > "$b/from2/SHA256SUMS"
check 'PUBLISHED="1.0.0 1.0.5" "$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" "$b/out" 2>&1 >/dev/null | grep -q "no --from for published OCBM 1.0.5"' \
  "refuses without the sums of every published version from FROM_MIN up"
out=$(PUBLISHED="1.0.0 1.0.5" "$REPO/tools/make_ocbm_update.sh" --from "$b/from2/SHA256SUMS" --from "$b/from/SHA256SUMS" "$b/out" 2>&1); rc=$?
rm -rf "$b/x"; mkdir -p "$b/x" && (cd "$b/x" && gzip -dc "$pk" | tar -xf -)
check '[ $rc = 0 ] && [ "$(cd "$b/x/files" && find . -type f | sed "s|^\./||" | LC_ALL=C sort | tr "\n" " ")" = "usr/bin/iap_role_switch usr/sbin/ocbmd " ]' \
  "files/ holds a file that differs from any one published version (iap_role_switch, 1.0.5 only)"
check '[ "$(cat "$b/x/FROM_MIN")" = 1.0.0 ] && echo "$out" | grep -q "iap_role_switch (differs from 1.0.5)" && echo "$out" | grep -q "checked against 1.0.5 1.0.0"' \
  "FROM_MIN is the oldest given, and the build names the versions it checked"

echo "== make_ocbm_update.sh: a release package from the last published version alone (two steps, 1 Dec 2026)"
# Published here: 1.0.0 (from/), 1.0.5 (from2/) and 1.1.0, the payload as it stands now (ocbmd v2; from3/, its files
# kept in pub110/ for an adapter on it). The next version, 1.2.0, changes btd.
mkdir -p "$b/from3"; stage_payload "$b/pub110"; sums_of "$b/pub110" > "$b/from3/SHA256SUMS"; echo "1.1.0 ocbm pub110" > "$b/from3/VERSION"
echo 1.2.0 > "$b/inst/VERSION"; printf 'btd v2\n' > "$b/bin/btd"
pk2="$b/out/ocbm-update-1.2.0.tgz"
unpack2() { rm -rf "$b/x"; mkdir -p "$b/x" && (cd "$b/x" && gzip -dc "$pk2" | tar -xf -); }
files2() { (cd "$b/x/files" && find . -type f | sed "s|^\./||" | LC_ALL=C sort | tr "\n" " "); }
kb() { local s; s=$(du -k "$1" | cut -f1); echo $(( (s * 7 + 9) / 10 )); }   # as both scripts count
out=$(PUBLISHED="1.0.0 1.0.5 1.1.0" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out" 2>&1); rc=$?; unpack2
check '[ $rc = 0 ] && [ "$(cat "$b/x/FROM_MIN")" = 1.1.0 ] && [ "$(files2)" = "usr/sbin/btd " ]' \
  "--from 1.1.0 alone: FROM_MIN 1.1.0, and files/ holds only what changed since 1.1.0"
need_one=$(sed -n 's/^need_kb=//p' "$b/x/ROOM")
check '[ "$need_one" = $((384 + $(kb "$b/bin/btd"))) ] && echo "$out" | grep -q "about $need_one KB on flash"' \
  "ROOM's need_kb is a 1.1.0 adapter's figure: btd at 0.7 of its size, plus the 384 KB spare ($need_one KB)"
check 'echo "$out" | grep -q "checked against 1.1.0; adapters on older OCBM update to 1.1.0 first)"' \
  "the build says adapters on older versions update to 1.1.0 first"
# The same figure on the adapter: a final adapter on 1.1.0 (its files the payload above) counts it as the build did, and
# takes the package with exactly that much free, not one KB less.
box110() {  # $1 dir: a final adapter on 1.1.0, the package in its /tmp
  local R="$1/root"; rm -rf "$1"
  mkdir -p "$R/etc/ocbm" "$1/run" "$1/sys/bus/sdio/devices/mmc0" "$1/sys/module/libcomposite/parameters" "$1/proc"
  cp -pR "$b/pub110/." "$R/"; mv "$R/script/ocbm_dispatch.sh" "$R/script/start_main_service.sh"
  echo final > "$R/script/ocbm_mode"; echo "1.1.0 ocbm pub110" > "$R/etc/ocbm/installed_version"; echo A15W > "$R/etc/box_product_type"
  echo 0x9159 > "$1/sys/bus/sdio/devices/mmc0/device"; echo 0 > "$1/sys/module/libcomposite/parameters/mfgmode"
  cp "$pk2" "$1/run/ocbm-update.tgz"
}
upd110() {  # $1 dir, $2 the free flash the adapter reports
  env ROOT="$1/root" SYS="$1/sys" PROC="$1/proc" RUN="$1/run" REBOOT="touch $1/rebooted" FAKE_FREE_KB="$2" \
    sh "$1/root/script/ocbm_update.sh" "$1/run/ocbm-update.tgz" > "$1/out" 2>&1
}
box110 "$b/a1"; upd110 "$b/a1" "$need_one"; rc=$?
check '[ $rc = 0 ] && grep -q " 1 files, ~$((need_one - 384)) KB on flash; $need_one KB free" "$b/a1/out" && grep -qx placed "$b/a1/root/etc/ocbm/update_pending"' \
  "a 1.1.0 adapter counts the same ~$((need_one - 384)) KB plus the spare, and with $need_one KB free takes it"
box110 "$b/a2"; upd110 "$b/a2" $((need_one - 1)); rc=$?
check '[ $rc = 1 ] && grep -q "^refused 1.2.0 ocbm .*: Not enough flash: $((need_one - 1)) KB free" "$b/a2/root/etc/ocbm/update_result" && [ ! -e "$b/a2/root/etc/ocbm/update_pending" ]' \
  "  with one KB less it refuses, nothing changed"
box110 "$b/a3"; echo "1.0.5 ocbm other" > "$b/a3/root/etc/ocbm/installed_version"; upd110 "$b/a3" 99999; rc=$?
check '[ $rc = 1 ] && grep -q "updates OCBM 1.1.0 or newer; the adapter runs 1.0.5" "$b/a3/root/etc/ocbm/update_result" && [ ! -e "$b/a3/root/etc/ocbm/update_pending" ]' \
  "an adapter on 1.0.5 refuses it at FROM_MIN, whatever its room: it takes 1.1.0 first"
# The one-step package of before 1 Dec, from every published version, for comparison: FROM_MIN 1.0.0, the oldest's figure.
out=$(PUBLISHED="1.0.0 1.0.5 1.1.0" "$REPO/tools/make_ocbm_update.sh" --from "$b/from/SHA256SUMS" --from "$b/from2/SHA256SUMS" --from "$b/from3/SHA256SUMS" "$b/out" 2>&1); rc=$?; unpack2
check '[ $rc = 0 ] && [ "$(cat "$b/x/FROM_MIN")" = 1.0.0 ] && [ "$(files2)" = "usr/bin/iap_role_switch usr/sbin/btd usr/sbin/ocbmd " ] && [ "$(sed -n "s/^need_kb=//p" "$b/x/ROOM")" -gt "$need_one" ] && ! echo "$out" | grep -q "first)"' \
  "from every published version instead (one step): FROM_MIN 1.0.0, three files, a larger need_kb, no step note"
# Guards for the two-step case.
mkdir -p "$b/from4"; cp "$b/from3/SHA256SUMS" "$b/from4/"; echo "1.1.5 ocbm unpublished" > "$b/from4/VERSION"
check 'PUBLISHED="1.0.0 1.0.5 1.1.0" "$REPO/tools/make_ocbm_update.sh" --from "$b/from4/SHA256SUMS" "$b/out" 2>&1 >/dev/null | grep -q "FROM_MIN 1.1.5 is not a published version"' \
  "refuses a FROM_MIN that is not published when published versions are older: they would have no first step"
if head_rev=$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null) && [ -n "$head_rev" ]; then
  echo "1.1.0 ocbm $head_rev" > "$b/from3/VERSION"   # 1.1.0 "released" at HEAD: these are its own sums
  check 'PUBLISHED="1.0.0 1.0.5 1.1.0@HEAD" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out" >/dev/null 2>&1' \
    "builds from sums whose VERSION names the commit the release was made at"
  echo "1.1.0 ocbm 0000000" > "$b/from3/VERSION"   # another build with the same version number (a bench build's)
  check 'PUBLISHED="1.0.0 1.0.5 1.1.0@HEAD" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out" 2>&1 >/dev/null | grep -q "are of build .0000000., not of its release"' \
    "refuses the sums of another build of the release's version number: an adapter on the release could lack a file"
  echo "1.1.0 ocbm pub110" > "$b/from3/VERSION"
else
  echo "  (skipped: no git history here to name a release's commit by)"
fi

# The release review's R3 (2 Dec 2026): a release built where tools/build_wpa_supplicant.sh had not run shipped without
# ocbm-wpa_supplicant, silently, its published sums then past fixing. Without OCBM_BENCH_WITHOUT_SUPPLICANT=1 the build
# refuses with no supplicant built, and refuses a payload list that does not name it, whatever said so.
echo "== make_ocbm_update.sh: the station program in every package but a bench build's that asks for none by name"
echo 1.3.0 > "$b/inst/VERSION"; printf 'final_kb=3900\ntrial_kb=1252\n' > "$b/inst/update_budget"
mkdir -p "$b/wpa" "$b/nowpa" "$b/out5" "$b/out6" "$b/out7"
printf 'supplicant v1\n' > "$b/wpa/ocbm-wpa_supplicant"; chmod 755 "$b/wpa/ocbm-wpa_supplicant"
pk3="$b/out7/ocbm-update-1.3.0.tgz"
unpack3() { rm -rf "$b/x"; mkdir -p "$b/x" && (cd "$b/x" && gzip -dc "$1" | tar -xf -); }
R3PUB="1.0.0 1.0.5 1.1.0"
out=$(OCBM_BENCH_WITHOUT_SUPPLICANT= WPA_INSTALL_DIR="$b/nowpa" PUBLISHED="$R3PUB" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out5" 2>&1); rc=$?
check '[ $rc != 0 ] && echo "$out" | grep -q "tools/build_wpa_supplicant.sh" && echo "$out" | grep -q "OCBM_BENCH_WITHOUT_SUPPLICANT=1" && [ -z "$(ls -A "$b/out5")" ]' \
  "no supplicant built and no bench switch: refused, naming the script that builds it and the switch; no package"
out=$(OCBM_BENCH_WITHOUT_SUPPLICANT=yes WPA_INSTALL_DIR="$b/nowpa" PUBLISHED="$R3PUB" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out5" 2>&1); rc=$?
check '[ $rc != 0 ] && [ -z "$(ls -A "$b/out5")" ]' "  the switch is 1 or nothing (yes: refused all the same)"
out=$(OCBM_BENCH_WITHOUT_SUPPLICANT= WPA_INSTALL_DIR="$b/wpa" PUBLISHED="$R3PUB" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out7" 2>&1); rc=$?
unpack3 "$pk3"
check '[ $rc = 0 ] && grep -q "  usr/sbin/ocbm-wpa_supplicant$" "$b/x/SHA256SUMS" && cmp -s "$b/x/files/usr/sbin/ocbm-wpa_supplicant" "$b/wpa/ocbm-wpa_supplicant" && ! echo "$out" | grep -q NEVER' \
  "with it built: in the package's payload list and in files/ (new since 1.1.0), nothing said"
# A payload list that drops it (a change to make_ocbm_installer.sh's list), the program built: refused by the update
# packer's own check of the list it publishes.
printf '#!/bin/sh\n"%s" "$@" | grep -v "|usr/sbin/ocbm-wpa_supplicant$"\n' "$REPO/tools/make_ocbm_installer.sh" > "$b/sources_nowpa.sh"
chmod 755 "$b/sources_nowpa.sh"
out=$(MAKE_INSTALLER="$b/sources_nowpa.sh" OCBM_BENCH_WITHOUT_SUPPLICANT= WPA_INSTALL_DIR="$b/wpa" PUBLISHED="$R3PUB" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out6" 2>&1); rc=$?
check '[ $rc != 0 ] && echo "$out" | grep -q "the payload list has no usr/sbin/ocbm-wpa_supplicant" && [ -z "$(ls -A "$b/out6")" ]' \
  "a payload list without it, the program built: refused by its own check; no package"
rm -f "$pk3" "$pk3.sha256"
out=$(OCBM_BENCH_WITHOUT_SUPPLICANT=1 WPA_INSTALL_DIR="$b/nowpa" PUBLISHED="$R3PUB" "$REPO/tools/make_ocbm_update.sh" --from "$b/from3/SHA256SUMS" "$b/out7" 2>&1); rc=$?
unpack3 "$pk3"
check '[ $rc = 0 ] && ! grep -q "ocbm-wpa_supplicant" "$b/x/SHA256SUMS" && echo "$out" | grep -q "OCBM_BENCH_WITHOUT_SUPPLICANT=1: NO ocbm-wpa_supplicant in this package. A bench build only, NEVER a release"' \
  "a bench build asking for none by name: built without it, and says so loudly"

echo
[ "$fails" = 0 ] && { echo "ocbm_update_test: all passed"; exit 0; }
echo "ocbm_update_test: $fails failed"; exit 1
