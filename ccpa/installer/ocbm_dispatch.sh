#!/bin/sh
# OCBM_DISPATCH 1
# ocbm_dispatch.sh — /script/start_main_service.sh on an adapter converted by the one-file install
# (once.sh renames it into place). rcS starts it in the background on every boot, and
# /script/ocbm_mode picks what boots:
#
#   (none)            stock: hand the boot to start_main_service.stock.sh, Carlinkit's own script as
#                     it was before the install. A revert leaves the adapter here, and the revert's
#                     report goes to the next USB stick plugged in.
#   trial, confirmed  OCBM, with stock kept as the fallback. Before anything starts, count the start:
#                     two in a row that never passed the self-test go back to stock (hangs, reboot
#                     loops). Then start OCBM, keep ocbmd and the session supervisor running, run
#                     ocbm_selftest.sh (a failure goes back to stock), watch that ocbmd answers a host
#                     that talks to it (answer_watch: one it never answers goes back to stock), and
#                     watch the stick for a file named OCBM_RESTORE (goes back to stock). In
#                     `confirmed` a passing self-test runs ocbm_finish.sh: the confirming session was
#                     ended by the power going off.
#   final             OCBM only: ocbm_finish.sh removed the Carlinkit stack, so there is nothing to
#                     go back to. A finish a power cut interrupted (finish_pending) is resumed, and a
#                     stick with OCBM_RESTORE gets OCBM_RESTORE.txt saying where the way back is now.
#
# An update (ocbm_update.sh, in trial or final) leaves /etc/ocbm/update_pending, its journal, and
# restarts. Before OCBM starts, the dispatcher settles it: a commit a power cut interrupted is
# finished, a swap or an undo it interrupted is undone, and otherwise the start is counted (two that
# never passed the self-test put the old version back). Then the self-test decides: a pass keeps the
# update (the .prev copies go, installed_version moves on), a failure puts the version it replaced
# back and restarts. During an update's trial its own counter and self-test replace the install's: a
# failed update falls back to the OCBM it replaced, never to stock. The outcome is one line in
# /etc/ocbm/update_result.
#
# In every OCBM mode it creates /tmp/not_change_mass_storage before OCBM starts. Without it the stock
# stick handler (update_box.sh, still run by mdev) switches the USB port to stick sharing when a
# stick without an image goes in, and Carlink loses the adapter.
#
# In every OCBM mode it also writes /etc/ocbm/wifi_setup_off before OCBM starts (setup_lock, below):
# OCBM 3.0.0 ships with the set-up network off.
#
# The install leaves /etc/inittab alone, and the stock one has no respawn lines, so this script runs
# run_ocbmd.sh and run_supervisor.sh in loops of its own: the same restart-when-dead that
# ocbm_install.sh gets from ::respawn.
#
# Test hooks (tools/ocbm_stageb_test.sh, tools/ocbm_update_test.sh): ROOT RUN STICK PROC POLL
# STICK_WAIT STICK_PKG_WAIT REBOOT ANSWER_SECS UMOUNT INSTALL_START INSTALL_WAIT BTD_SECS BTD_UP BTD_RUNNING.
ROOT="${ROOT:-}"
RUN="${RUN:-/tmp}"
STICK="${STICK:-/mnt/UPAN}"
PROC="${PROC:-/proc}"
POLL="${POLL:-2}"
STICK_WAIT="${STICK_WAIT:-60}"
ANSWER_SECS="${ANSWER_SECS:-120}"
STICK_PKG_WAIT="${STICK_PKG_WAIT:-20}"   # how long a start waits for a stick that may carry an update
S="$ROOT/script"
EO="$ROOT/etc/ocbm"
SMS_STOCK="$S/start_main_service.stock.sh"
U="$EO/update_pending"
REBOOT="${REBOOT:-/sbin/reboot}"
UMOUNT="${UMOUNT:-umount}"
INSTALL_START="${INSTALL_START:-60}"   # deliver(): how long an install image may take to start its once.sh
INSTALL_WAIT="${INSTALL_WAIT:-900}"    # ...and to finish
BTD_SECS="${BTD_SECS:-90}"             # an update's trial: how long the commit waits for btd (btd_settles)
BTD_UP="${BTD_UP:-btd_session_up}"     # ...how it asks whether a btd serves a host's session (below)
BTD_RUNNING="${BTD_RUNNING:-pgrep -f /usr/sbin/btd}"   # ...and whether a btd process runs at all
update_trial=0
export PATH=${OCBM_TEST_PATH:+$OCBM_TEST_PATH:}/usr/sbin:/usr/bin:/sbin:/bin:/tmp/bin:$PATH

log() { echo "[dispatch] $*" >> "$RUN/ocbm_dispatch.log"; echo "[dispatch] $*" >> "$RUN/box.log"; }
stick_in() { [ -d "$STICK" ] && grep -q " $STICK " "$PROC/mounts" 2>/dev/null; }

deliver() {  # $1 a report in /etc/ocbm, onto the next stick plugged in; $2 share: then hand sticks back to stock
  while ! stick_in; do sleep "$POLL"; done
  sleep "$POLL"   # let update_box.sh look at the stick first
  # An install image on the stick: stock's update_box.sh runs its once.sh at this start, and once.sh takes this
  # report and puts it under its own (the truck, 4 Nov: written and unmounted beside a running install, which
  # never finished). Leave the stick to it: wait for the install to start, then to end, and write only a report
  # it did not take.
  i=0
  while [ -f "$1" ] && [ ! -e "$RUN/ocbm_install.running" ] && [ "$i" -lt "$INSTALL_START" ] \
    && ls "$STICK"/*_Update.img >/dev/null 2>&1; do sleep "$POLL"; i=$((i + POLL)); done
  i=0
  while [ -f "$1" ] && [ -e "$RUN/ocbm_install.running" ] && [ "$i" -lt "$INSTALL_WAIT" ]; do sleep "$POLL"; i=$((i + POLL)); done
  if [ ! -f "$1" ]; then
    log "the install on this stick took the report"
    [ "${2:-}" = share ] && rm -f "$RUN/not_change_mass_storage"
    return 0
  fi
  r="$STICK/OCBM_RESULT.txt"
  # Every step chained: on a full stick the write fails, and moving on regardless left an empty
  # OCBM_RESULT.txt (an older report on it lost too) and the report counted delivered (the Mac, 3 Nov).
  # A failed write keeps the report pending for the next start.
  if [ -f "$r" ]; then
    { cat "$1" && echo && echo "--- before that" && cat "$r"; } > "$r.new"
  else
    cp "$1" "$r.new"
  fi && mv -f "$r.new" "$r" && sync && mv -f "$1" "$EO/delivered_result.txt" && log "the report is on the stick" || {
    rm -f "$r.new"
    log "could not write the report to the stick (full?): it is tried again at the next start"
  }
  sync
  # Done with this stick: let it go before stock gets it. The truck, 3 Nov: the report was delivered and
  # synced, but the stick stayed mounted read-write under a stock that cycled for 40 s until the adapter
  # was unplugged, and its FAT came back inconsistent (OCBM_RESULT.txt starting on a free cluster).
  # Unmounted, or read-only if something holds it, nothing on the adapter can write to it again.
  if $UMOUNT "$STICK" 2>/dev/null || mount -o remount,ro "$STICK" 2>/dev/null; then
    log "the stick is unmounted or read-only now"
  fi
  [ "${2:-}" = share ] && rm -f "$RUN/not_change_mass_storage"   # later sticks are shared with the car again, as stock does
}

stock() {
  if [ -s "$SMS_STOCK" ]; then
    if [ -f "$EO/pending_result.txt" ]; then
      touch "$RUN/not_change_mass_storage"   # keep the next stick mounted until the report is on it
      deliver "$EO/pending_result.txt" share </dev/null >/dev/null 2>&1 &
    fi
    exec sh "$SMS_STOCK"
  fi
  log "the stock start script is missing: starting OCBM instead"
}

back_to_stock() {  # at boot, before OCBM has started: no restart needed
  if [ "$update_trial" = 1 ]; then   # an update's trial falls back to the OCBM it replaced, not to stock
    update_rollback "$1"
    sync; $REBOOT
    exit 0
  fi
  log "going back to stock: $1"
  if [ -x "$S/ocbm_revert.sh" ]; then
    "$S/ocbm_revert.sh" --no-reboot "$1" && stock
  else   # the revert script itself is gone: the least it would have done
    { echo "$1"; echo "reverted version=$(cat "$EO/installed_version" 2>/dev/null)"; } >> "$EO/last_result.txt"
    rm -f "$S/ocbm_mode" "$EO/boot_attempts"; sync
    stock
  fi
  log "could not go back to stock; starting OCBM anyway"
}

first_start() {  # $1 PASSED: the first trial start adds its verdict to the install's result file
  [ -e "$EO/first_start.txt" ] && return 0
  up=$(cut -d. -f1 "$PROC/uptime" 2>/dev/null)
  { echo; echo "--- first start"
    echo "self-test: $1, ${up:-?} s after power-on. Connect the adapter with Carlink."
    cat "$RUN/ocbm_selftest.txt"; } > "$EO/first_start.txt"
  sync
  i=0
  while ! stick_in && [ "$i" -lt "$STICK_WAIT" ]; do sleep "$POLL"; i=$((i + POLL)); done
  if stick_in && [ -f "$STICK/OCBM_RESULT.txt" ]; then
    cat "$EO/first_start.txt" >> "$STICK/OCBM_RESULT.txt" && sync
  fi
}

# ---- an update's trial (ocbm_update.sh writes the journal; these settle it) ----------------------
journal() { sed -n "s/^$1=//p" "$U" | head -1; }
ver_of() { set -- $1; echo "${1:-?}"; }
put() {  # $1 file, $2 its one line: written .new + rename, so a power cut leaves the old line or the new
  { echo "$2" > "$1.new" && mv -f "$1.new" "$1"; } 2>/dev/null
}

retire() {  # $1 a retired.list: delete the files it names that this adapter still has (usr/sbin, usr/bin, script only)
  [ -f "$1" ] || return 0
  sed 's/#.*//' "$1" | while read -r t; do
    case "$t" in *..*) continue ;; usr/sbin/?*|usr/bin/?*|script/?*) ;; *) continue ;; esac
    [ -e "$ROOT/$t" ] || [ -e "$ROOT/$t.prev" ] || continue
    rm -f "$ROOT/$t" "$ROOT/$t.prev" && log "retired /$t"
  done
}

update_commit() {  # the update passed its self-test and ocbmd answered a host (or a power cut stopped its commit): keep it
  grep -qx committing "$U" || { echo committing >> "$U"; sync; }
  awk '$1 == "replace" { print $2 }' "$U" | while read -r t; do rm -f "$ROOT/$t.prev"; done
  # Files this version no longer ships go only now, once it is kept: a rollback before this still has them.
  # The commit runs again after a power cut, and deleting what is already gone is nothing.
  retire "$EO/retired.list"; sync
  to=$(journal to); from=$(journal from)
  put "$EO/installed_version" "$to"
  put "$EO/update_result" "committed $to (from $from)"
  rm -f "$EO/update_attempts" "$U"; sync
  log "update committed: $to (from $from)"
  stick_outcome UPDATED
}

update_rollback() {  # $1 why: put back the version the update replaced
  [ -f "$U" ] || return 0   # no journal: committed, or settled already; nothing to put back
  grep -q '^rolling_back=' "$U" || { echo "rolling_back=$1" >> "$U"; sync; }
  why=$(journal rolling_back)
  awk '$1 == "replace" || $1 == "add" { print $1, $2 }' "$U" | while read -r kind t; do
    f="$ROOT/$t"
    if [ "$kind" = replace ]; then
      [ -e "$f.prev" ] && mv -f "$f.prev" "$f"
    else
      rm -f "$f"
    fi
    rm -f "$f.new"
  done
  to=$(journal to); from=$(journal from)
  put "$EO/update_result" "rolled_back $to: $why (kept $from)"
  # The failed starts were the update's, not the install's. acc_direct_io too may be the update's: ocbmd
  # sets it for the gadget the boot script loads, and 1.0.3 changed which (the Auto Box one serializes,
  # the generic one does not, and single-threaded on it brings back the 2 Nov stalls). Cleared, the next
  # start finds a serializing driver again with one ~8 s restart (the Mac, 4 Nov).
  rm -f "$EO/update_attempts" "$EO/boot_attempts" "$EO/acc_direct_io" "$U"; sync
  log "update rolled back to $from: $why"
  stick_outcome "ROLLED BACK"
}

update_boot() {  # before OCBM starts
  if grep -qx committing "$U"; then update_commit; return; fi
  if grep -q '^rolling_back=' "$U"; then update_rollback "power was lost while the update was being undone"; return; fi
  if ! grep -qx placed "$U"; then update_rollback "power was lost while the update was being placed"; return; fi
  n=$(cat "$EO/update_attempts" 2>/dev/null)
  case "$n" in ''|*[!0-9]*) n=0 ;; esac
  if [ "$n" -ge 2 ]; then
    update_rollback "OCBM $(ver_of "$(journal to)") started $n times in a row without passing its start-up self-test"
    return
  fi
  { echo $((n + 1)) > "$EO/update_attempts.new" && mv -f "$EO/update_attempts.new" "$EO/update_attempts" && sync; } \
    || log "could not count this start (flash full?)"
  update_trial=1
  log "update trial: $(journal to), start $((n + 1))"
  # THE RADIO GUARDS, LIFTED ONCE PER UPDATE. A new version starts with the boot radio preload on and the radio order
  # together again: the preload guard's off flag, mark and count (an updater from before that guard counted,
  # 85bff31..9b228f8, cleared nothing, and its one-event flag would read as the owner's: the Mac's 13 Nov review), the
  # order guard's mark, count and an off file it wrote, never the owner's own (2.6.5's updater knows nothing of them:
  # the 21 Nov review E), and the handover's retired off file. ONCE, at this update's first trial start, recorded in
  # its journal ("guards_lifted", on a line of its own): every start whose self-test passes deletes update_attempts
  # (selftest), so "n = 0", the test this lift had until 21 Nov, held at every start of a trial not yet kept, and the
  # lift there wiped what a preload or a together attach that hung the start before had left: neither guard could
  # trip, and a trial whose radios hung the adapter stayed open for ever (no commit without a host's session, no
  # rollback before n = 2). The record follows the lift: a power cut between them lifts again at the next start, never
  # not at all. The journal is this update's alone (each updater writes it new, the commit and the rollback remove it),
  # so a later update, or this one tried again after a rollback, lifts once of its own; one an older updater placed
  # (2.6.5's) gets its lift here as well.
  if ! grep -qx guards_lifted "$U"; then
    rm -f "$S/radio_preload_off" "$S/.radio_preload_inflight" "$S/.radio_preload_unfinished" "$S/radio_handover_off" \
          "$S/.radio_together_inflight" "$S/.radio_together_failed"
    grep -q '^guard' "$S/radio_together_off" 2>/dev/null && rm -f "$S/radio_together_off"
    sync
    if { printf '\nguards_lifted\n' >> "$U"; } 2>/dev/null; then sync
      log "update trial: the radio guards lifted for this update (once; recorded in its journal)"
    else log "update trial: the radio guards lifted, but the journal could not record it (flash full?): the next start lifts them again"; fi
  fi
}

selftest() {
  if "$S/ocbm_selftest.sh" > "$RUN/ocbm_selftest.txt" 2>&1; then
    rm -f "$EO/boot_attempts"; sync
    log "self-test: $(tail -1 "$RUN/ocbm_selftest.txt")"
    if [ "$update_trial" = 1 ]; then
      # Not committed yet: the self-test needs no host, and an update that breaks the accessory link
      # passes it (the Mac, 4 Nov: committed before the first HELLO, so answer_watch had nothing left to
      # put back). answer_watch commits once ocbmd has answered a host. This start counts as a good
      # one: starts with no host at all keep the trial open, and its .prev copies, until one comes.
      rm -f "$EO/update_attempts"; touch "$RUN/ocbm_update_selftest_passed"; sync
      log "update trial: self-test passed; the update is kept once ocbmd answers a host"
    fi
    first_start PASSED
    [ "$mode" = confirmed ] && [ -x "$S/ocbm_finish.sh" ] && "$S/ocbm_finish.sh" >> "$RUN/box.log" 2>&1
    { true >"$RUN/ocbm_selftest_passed"; } 2>/dev/null   # the boot radio preload waits for this (ocbm_boot.sh); not `:`, whose failed redirection ends a script
  else
    log "self-test: $(tail -1 "$RUN/ocbm_selftest.txt")"
    if [ "$update_trial" = 1 ]; then   # back to the OCBM the update replaced, not to stock
      update_rollback "its start-up self-test failed ($(tail -1 "$RUN/ocbm_selftest.txt"))"
      sync; $REBOOT
      return
    fi
    "$S/ocbm_revert.sh" "the start-up self-test failed ($(tail -1 "$RUN/ocbm_selftest.txt"))"
  fi
}

# A host that talks to ocbmd and never hears back. The truck adapter, 2 Nov: its accessory driver let
# OCBM read and never write, the self-test passed with no host to ask, and the adapter sat on a dead
# trial. ocbmd writes the uptime of a host's first HELLO to ocbmd_heard, and of its first other frame,
# which a host sends only once it has our HELLO_ACK, to ocbmd_answered. Both hold for the boot: the
# answer can reach an ocbmd restarted since the HELLO (the truck, 2 Nov 21:06). Heard for ANSWER_SECS
# with no answer goes back as a failed self-test does: to stock, or in an update's trial to the OCBM it
# replaced.
# btd, before an update's trial is kept. ocbm_selftest.sh checks the gadget, the node, ocbmd and the radio
# descriptor, not btd, and btd only starts once a host subscribes (the supervisor's wireless_up). An update
# whose btd never comes up would pass, be kept once Carlink is answered, and leave the adapter with no
# Bluetooth: no pairing, no wireless CarPlay, and no way back but another update (the Mac, 5 Nov). So the
# commit waits for btd running at two looks in a row, BTD_SECS at most, unless the radios are meant to be
# off: the app's CT_RADIO off, wireless: false in its config, or a wired session owning the box.
btd_expected() {
  [ ! -f "$RUN/radio_off" ] || return 1
  grep -qiE '^[[:space:]]*wireless:[[:space:]]*false' "$RUN/carplay_cfg.yaml" 2>/dev/null && return 1
  case "$(cat "$RUN/projection_owner" 2>/dev/null)" in wired-*) return 1 ;; esac
  return 0
}
# A btd serving a host's session, not one only armed between sessions (16 Nov 2026: the supervisor starts the next
# host's btd early, Bluetooth up and invisible, and that btd counts as "running" long before it serves anything; the
# release review of resident-bt, A1-3). A btd process, its phase published (/tmp/bt_phase: written as a btd's host
# session begins, so never by an armed btd before its go; the complete teardown removes it, and every arm removes
# one before its btd starts, as the teardown that leaves a wired carplayd running does not), and no armed btd waiting
# (/tmp/.btd_armed names none that lives).
btd_session_up() {
  $BTD_RUNNING >/dev/null 2>&1 || return 1
  [ -e "$RUN/bt_phase" ] || return 1
  _ba=$(cat "$RUN/.btd_armed" 2>/dev/null)
  case "$_ba" in ''|*[!0-9]*) return 0 ;; esac
  [ ! -d "$PROC/$_ba" ]
}
btd_settles() {
  waited=0; seen=0
  while [ "$waited" -lt "$BTD_SECS" ]; do
    btd_expected || { log "update trial: btd not expected (radios off or wired); not waited for"; return 0; }
    if $BTD_UP >/dev/null 2>&1; then
      seen=$((seen + 1))
      [ "$seen" -ge 2 ] && { log "update trial: btd is up, serving the host's session"; return 0; }
    else
      seen=0
    fi
    sleep "$POLL"; waited=$((waited + POLL))
  done
  log "update trial: btd never came up in $BTD_SECS s (no btd serving a host's session at two looks in a row)"
  return 1
}

answer_watch() {
  while :; do
    if [ -e "$RUN/ocbmd_answered" ]; then
      [ "$update_trial" = 1 ] || return
      # An update's trial: answered, so kept once its self-test has passed too. A failed self-test puts
      # the old version back itself, and the journal goes with it.
      while [ ! -e "$RUN/ocbm_update_selftest_passed" ]; do [ -f "$U" ] || return; sleep "$POLL"; done
      if ! btd_settles; then
        [ -f "$U" ] && { update_rollback "btd never came up (${BTD_SECS} s after the host was answered)"; sync; $REBOOT; }
        return
      fi
      [ -f "$U" ] && update_commit
      return
    fi
    heard=$(cat "$RUN/ocbmd_heard" 2>/dev/null)
    up=$(cut -d. -f1 "$PROC/uptime" 2>/dev/null)
    case "$heard" in ''|*[!0-9]*) heard="" ;; esac
    case "$up" in ''|*[!0-9]*) up="" ;; esac
    # Asked again last: an answer written since the first look keeps the trial.
    if [ -n "$heard" ] && [ -n "$up" ] && [ $((up - heard)) -ge "$ANSWER_SECS" ] && [ ! -e "$RUN/ocbmd_answered" ]; then
      why="ocbmd heard the host for $((up - heard)) s and never answered it"
      log "$why"
      if [ "$update_trial" = 1 ]; then
        [ -f "$U" ] && { update_rollback "$why"; sync; $REBOOT; }   # never after a commit: nothing is left to put back
        return
      fi
      "$S/ocbm_revert.sh" "$why"
      return
    fi
    sleep "$POLL"
  done
}

final_note() {  # OCBM_RESTORE.txt on the stick: what OCBM_RESTORE does on a final adapter, put in after its start
  if [ -x "$S/ocbm_restore.sh" ]; then
    { echo "OCBM_RESTORE was not used yet: on this adapter it is used when the adapter starts."
      echo
      echo "Stock CarPlay was removed, so the way back to stock is the flash backup the first install wrote"
      echo "to its stick (OCBM_BACKUP/<adapter>). With that stick in, unplug the adapter and plug it back in"
      echo "(or turn the car off and on): OCBM restores stock from the backup, then restarts on stock."
    } > "$STICK/OCBM_RESTORE.txt" && sync
  else
    { echo "OCBM_RESTORE was not used: OCBM on this adapter is final."
      echo
      echo "Stock CarPlay was removed, and the Carlinkit files with it, so there is no stock start to go"
      echo "back to. The way back to stock is the flash backup the first install wrote to its stick"
      echo "(OCBM_BACKUP/<adapter>), put back with tools/stock_restore.sh: see docs/ops/01_RECOVERY.md."
    } > "$STICK/OCBM_RESTORE.txt" && sync
  fi
  log "OCBM_RESTORE on the stick after the start, and the mode is final: left OCBM_RESTORE.txt saying what to do"
}

# OCBM_RESTORE on a stick: back to stock. The mode is read on every look, and once it is final the file
# is left as it is, with a note beside it: dev adapter, 3 Nov, the watcher of the boot the finish ran in
# outlived the finish, used the driver's OCBM_RESTORE up, and the revert refused ("OCBM is final") with
# nothing on the stick to say why. A final boot runs it for the note alone.
restore_watch() {
  while :; do
    # OCBM_WIFI_RESET on a stick removes the Wi-Fi link: its key and hotspot, the kept session config, channel and
    # addresses. It offers no set-up network (setup_lock, above; the release review's R1, 2 Dec 2026): before 3.0.0 it
    # also removed the record that a host had used the adapter and left wifi_setup_once, which together re-armed the
    # set-up network at the next start whatever the adapter's history. Now that record stays, and a leave an earlier
    # build wrote goes; the link is set up again over USB. One use: renamed .done, with a note. The shell's own test of
    # each file comes first, so a look with neither on a stick forks nothing (stick_in's grep).
    # THE RENAME FIRST (the release review's R2, 2 Dec 2026). On a stick that cannot be written (mounted read-only, or
    # full) the rename failed unchecked, the file stayed, and the reset ran again at every look (POLL, 2 s): the link's
    # files removed and the flash written and synced each time, and a link set up again gone within seconds. Now the
    # reset follows only a rename that took. A refused rename skips it with one line, and that stick's file is not
    # looked at again ($RUN/ocbm_wifi_reset.skipped) until a look no longer finds it: the stick taken out.
    if [ -e "$RUN/ocbm_wifi_reset.skipped" ]; then
      [ -e "$STICK/OCBM_WIFI_RESET" ] || rm -f "$RUN/ocbm_wifi_reset.skipped"
    elif [ -e "$STICK/OCBM_WIFI_RESET" ] && stick_in; then
      if mv -f "$STICK/OCBM_WIFI_RESET" "$STICK/OCBM_WIFI_RESET.done" 2>/dev/null; then
        rm -f "$EO/wifi_link" "$EO/wifi_link.tmp" "$EO/wifi_session.yaml" "$EO/wifi_link_channel" "$EO/wifi_link_bssid" \
          "$EO/wifi_link_sta" "$EO/wifi_setup_once"
        echo "The adapter's Wi-Fi link was removed. Power the adapter off and on: from then on it takes Carlink over USB only. To use Wi-Fi again, connect the adapter to Carlink over USB and set Wi-Fi up there (Settings > Adapter Config > Adapter connection). The adapter offers no set-up network of its own." > "$STICK/OCBM_WIFI_RESET.txt"
        sync
        log "OCBM_WIFI_RESET found on the stick: the Wi-Fi link removed (no set-up network: Wi-Fi is set up again over USB)"
      else
        { true > "$RUN/ocbm_wifi_reset.skipped"; } 2>/dev/null
        log "OCBM_WIFI_RESET found on the stick, but it could not be renamed (the stick read-only, or full?): the reset skipped, nothing changed; it runs from a stick that takes the rename"
      fi
    fi
    if [ -e "$STICK/OCBM_RESTORE" ] && stick_in; then
      if [ "$(cat "$S/ocbm_mode" 2>/dev/null)" = final ]; then
        [ -e "$STICK/OCBM_RESTORE.txt" ] || final_note
      else
        mv -f "$STICK/OCBM_RESTORE" "$STICK/OCBM_RESTORE.done"; sync   # one use: a later install is not undone
        log "OCBM_RESTORE found on the stick"
        [ -f "$U" ] && update_rollback "a file named OCBM_RESTORE was found on a USB stick"   # stock gets the OCBM it had
        "$S/ocbm_revert.sh" "a file named OCBM_RESTORE was found on a USB stick"
        return
      fi
    fi
    sleep "$POLL"
  done
}

# ---- an update from a USB stick (offline: no internet on the head unit and no computer; Scott, 3 Nov) ----
# At a trial or final start only, never mid-session, since an update restarts the adapter: a stick with
# one ocbm-update-X.Y.Z.tgz and its .sha256 (tools/make_ocbm_update.sh) goes to ocbm_update.sh as ocbmd
# hands it a package on MGMT_UPDATE, with the same checks and the same trial. The package is used once
# (renamed .used, or .refused), and the outcome goes onto the stick as OCBM_RESULT.txt: at once for a
# refusal, after the update's trial for a commit or a rollback. stick_result.txt holds the report until
# a stick takes it, across the restart a rollback makes.
stick_report() {  # $1 headline, $2 the line under it
  { echo "OCBM update: $1"; echo "adapter: OCBM $(cat "$EO/installed_version" 2>/dev/null)"; echo; echo "$2"; echo
    echo "No update is guaranteed to succeed, least of all one the OCBM project did not build. Its .sha256"
    echo "only catches a damaged copy; what you put on your adapter is your choice (MIGRATING.md)."; } \
    > "$EO/stick_result.txt.new" && mv -f "$EO/stick_result.txt.new" "$EO/stick_result.txt"
  sync
  delivering=1
  deliver "$EO/stick_result.txt" </dev/null >/dev/null 2>&1 &
}

stick_outcome() {  # $1 headline: an update from the stick ended its trial
  [ -f "$EO/stick_update" ] || return 0
  rm -f "$EO/stick_update"; sync
  stick_report "$1" "$(cat "$EO/update_result" 2>/dev/null)"
}

stick_update() {
  i=0
  while ! stick_in && [ "$i" -lt "$STICK_PKG_WAIT" ]; do sleep "$POLL"; i=$((i + POLL)); done
  stick_in || return 0
  if [ -e "$STICK/OCBM_RESTORE" ]; then   # the way back goes first: in final from the stick's own backup,
    [ "$mode" = final ] && [ -x "$S/ocbm_restore.sh" ] && "$S/ocbm_restore.sh" </dev/null >/dev/null 2>>"$RUN/box.log"   # it logs there itself; errors still reach it
    return 0                              # in a trial by restore_watch's revert
  fi
  set -- "$STICK"/ocbm-update-*.tgz
  [ -f "$1" ] || return 0
  if [ $# -gt 1 ]; then
    stick_report REFUSED "There is more than one OCBM update package on the stick. Leave only the newest, with its .sha256, and restart the adapter."
    return 0
  fi
  pkg=$1; n=${pkg##*/}
  want=$(cut -c1-64 "$pkg.sha256" 2>/dev/null)
  if [ -z "$want" ] || [ "$(sha256sum "$pkg" 2>/dev/null | cut -c1-64)" != "$want" ]; then
    mv -f "$pkg" "$pkg.refused"; sync
    stick_report REFUSED "$n does not match $n.sha256, or has none, so it was not used. Copy both files to the stick again."
    return 0
  fi
  { cp "$pkg" "$RUN/ocbm-update.tgz" && mv -f "$pkg" "$pkg.used" && sync; } || { log "could not take $n off the stick"; return 0; }
  log "update package on the stick: $n"
  echo "$n" > "$EO/stick_update"; sync
  "$S/ocbm_update.sh" "$RUN/ocbm-update.tgz" >/dev/null 2>>"$RUN/box.log"   # it logs there itself; errors still reach it
  [ -f "$U" ] && return 0   # placed: the adapter restarts into the update's trial, and its outcome is reported then
  rm -f "$EO/stick_update"
  r=$(cat "$EO/update_result" 2>/dev/null)
  case "$r" in
    committed*) stick_report UPDATED "$r" ;;
    *)
      mv -f "$STICK/$n.used" "$STICK/$n.refused"; sync
      case "$mode:$r" in
        trial:*"Not enough flash"*)
          r="$r In a trial the flash holds stock CarPlay too: remove stock CarPlay in Carlink first (Settings > Adapter), or go back to stock and install the full image." ;;
      esac
      stick_report REFUSED "$r" ;;
  esac
}

respawn() { while :; do "$@"; sleep 1; done; }

# THE SET-UP NETWORK, OFF (2 Dec 2026, the release review's R1). M3's set-up network (ocbmd setup.rs) gave the Wi-Fi
# link to whoever reached a never-used adapter first, over an exchange nothing authenticates, and that link then had the
# console, file pushes and updates. OCBM 3.0.0 ships it off, and Carlink 4.00 sets the Wi-Fi link up over USB only (the
# owner's decision of 2 Dec 2026). So every OCBM start writes /etc/ocbm/wifi_setup_off before OCBM starts, where it is
# not: the first start after an install, an update's first trial start (2.7.1's updater, which placed it, knows nothing
# of it), every start after. ocbmd reads it first and offers nothing (setup.rs wanted()); radio_hal.sh's setup_ap_on
# refuses while it is there, and without the bench switch below even where it is not (the second lock). A go-back to
# stock and the stock restore remove it with the Wi-Fi link's other files (stock reads none of them), and OCBM's first
# start after an install writes it again; an update's rollback leaves it (the version before reads nothing of it).
# THE BENCH'S WAY BACK ON (docs/ops/02_TESTING.md, "The set-up network (M3)"): /etc/ocbm/bench_wifi_setup_off reading
# "off", written by hand over the console, as round 4's switches that are on by default are turned off. Each start
# then removes the lock instead, and says so; with the switch gone the next start writes it again. Nothing in a release
# writes the switch, and no owner is offered it.
setup_lock() {
  _sb=""; [ -e "$EO/bench_wifi_setup_off" ] && read -r _sb 2>/dev/null < "$EO/bench_wifi_setup_off"
  if [ "$_sb" = off ]; then
    [ -e "$EO/wifi_setup_off" ] && rm -f "$EO/wifi_setup_off" && sync
    log "[bench] the set-up network may be offered: $EO/bench_wifi_setup_off reads off, so there is no $EO/wifi_setup_off (docs/ops/02_TESTING.md)"
    return 0
  fi
  [ -e "$EO/wifi_setup_off" ] && return 0
  if { echo "no set-up network (OCBM 3.0.0; ocbm_dispatch.sh writes this at every start)" > "$EO/wifi_setup_off.new" \
       && mv -f "$EO/wifi_setup_off.new" "$EO/wifi_setup_off"; } 2>/dev/null; then
    sync
    log "the set-up network is off: $EO/wifi_setup_off written"
  else
    rm -f "$EO/wifi_setup_off.new"
    log "could not write $EO/wifi_setup_off (flash full?): radio_hal.sh refuses the set-up network all the same"
  fi
}

# ---------------------------------------------------------------------------------------------
mode=$(cat "$S/ocbm_mode" 2>/dev/null)
case "$mode" in
  trial|confirmed|final) ;;
  '') stock ;;
  *) log "unknown mode '$mode': starting stock"; stock ;;
esac
[ -s "$SMS_STOCK" ] || mode=final   # nothing to go back to
log "mode $mode, uptime $(cut -d' ' -f1 "$PROC/uptime" 2>/dev/null)s"
[ -f "$U" ] && update_boot

if [ "$mode" != final ]; then
  for f in usr/sbin/ocbmd script/ocbm_boot.sh script/ocbm_selftest.sh script/ocbm_revert.sh \
           script/run_ocbmd.sh script/run_supervisor.sh; do
    [ -x "$ROOT/$f" ] || back_to_stock "/$f is missing"
  done
  if [ "$update_trial" = 0 ]; then   # an update's trial counts its own starts
    n=$(cat "$EO/boot_attempts" 2>/dev/null)
    case "$n" in ''|*[!0-9]*) n=0 ;; esac
    [ "$n" -ge 2 ] && back_to_stock "OCBM started $n times in a row without passing its start-up self-test"
    { echo $((n + 1)) > "$EO/boot_attempts.new" && mv -f "$EO/boot_attempts.new" "$EO/boot_attempts" && sync; } \
      || log "could not count this start (flash full?)"
  fi
fi

touch "$RUN/not_change_mass_storage"
setup_lock   # before ocbm_boot.sh starts ocbmd, whose set-up network reads it once, at its start
if [ -z "$ROOT" ]; then   # the first lines of stock's start script (and ccpa/rootfs's owned one)
  date -s "2020-01-02 $(date +%T)" >/dev/null 2>&1 &
  rm -f /dev/random && ln -s /dev/urandom /dev/random &                 # non-blocking openssl RNG
  echo y > /sys/module/printk/parameters/time && echo 7 > /proc/sys/kernel/printk &
fi
# A start with a self-test (a trial, an update's, a finish) runs nothing new beside it: ocbm_boot.sh's radio preload
# waits until the self-test has passed (and a confirmed start's finish is done). A failure never gets that far.
rm -f "$RUN/ocbm_selftest_passed"
if [ "$mode" != final ] || [ "$update_trial" = 1 ]; then OCBM_PRELOAD_AFTER="$RUN/ocbm_selftest_passed"; export OCBM_PRELOAD_AFTER; fi
# The stock GPIO set-up pulses the Bluetooth reset line. Its end is marked: ocbm_boot.sh then starts the boot radio
# preload at once, which touches the chip only after the mark (radio_hal.sh gpio_wait; a pulse under a loading Wi-Fi
# driver wedged the kernel, 19 Oct 2026). The mark comes whether or not the stock script is there.
OCBM_GPIO_DONE="$RUN/ocbm_gpio_done"; rm -f "$OCBM_GPIO_DONE"; export OCBM_GPIO_DONE
"$S/ocbm_boot.sh"   # gadget as the OCBM accessory, ocbmd, session supervisor; returns at once
{ [ -x "$S/init_gpio.sh" ] && "$S/init_gpio.sh"; true >"$OCBM_GPIO_DONE"; } </dev/null >/dev/null 2>&1 &   # stock: Bluetooth reset line, quick-charge pins
respawn "$S/run_ocbmd.sh" </dev/null >/dev/null 2>&1 &
respawn "$S/run_supervisor.sh" </dev/null >/dev/null 2>&1 &
# A stick report a restart interrupted; then what a stick in at this start asks for (an update, or in
# final the way back to stock); then, in final, a note on a stick that asks for stock later.
stick_job=0
if [ -f "$EO/stick_result.txt" ]; then   # one report at a time: a new package waits for the next start
  [ -n "${delivering:-}" ] || deliver "$EO/stick_result.txt" </dev/null >/dev/null 2>&1 &
elif [ "$update_trial" = 0 ] && [ "$mode" != confirmed ] && [ ! -f "$U" ]; then
  stick_job=1
fi
if [ "$mode" = final ]; then
  [ -e "$EO/finish_pending" ] && [ -x "$S/ocbm_finish.sh" ] && "$S/ocbm_finish.sh" </dev/null >> "$RUN/box.log" 2>&1 &
  if [ "$update_trial" = 1 ]; then
    selftest </dev/null >/dev/null 2>&1 &
    answer_watch </dev/null >/dev/null 2>&1 &
    restore_watch </dev/null >/dev/null 2>&1 &   # OCBM_WIFI_RESET, and OCBM_RESTORE's note (no update from the stick)
  else
    { [ "$stick_job" = 1 ] && stick_update; restore_watch; } </dev/null >/dev/null 2>&1 &
  fi
  exit 0
fi
[ "$stick_job" = 1 ] && { stick_update </dev/null >/dev/null 2>&1 & }
selftest </dev/null >/dev/null 2>&1 &
answer_watch </dev/null >/dev/null 2>&1 &
restore_watch </dev/null >/dev/null 2>&1 &
exit 0
