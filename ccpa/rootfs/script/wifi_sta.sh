#!/bin/sh
########################
# wifi_sta.sh - the Wi-Fi link's station keeper: keeps the station joined to the phone's hotspot, from power-up and for
# the life of the adapter, so a host can reach ocbmd over it (ccpa/ocbmd/src/wifi.rs). Started by ocbm_boot.sh, and
# again by ocbmd when MGMT_WIFI_LINK changes the hotspot or none runs, only while /etc/ocbm/wifi_link has an ssid_hex=
# line. One instance (its lock holds its pid; SIGTERM stops it, its supplicant and its DHCP client, and so does that
# line gone or changed, at its next pass: hotspot_kept; one stopping is waited for: below). A keeper of its own: the
# hotspot may come on before power-up, at the Bluetooth connect, late or by hand, whatever the session does.
#
# ONE RADIO (docs/wireless/01_BT_AND_RADIO.md, "The Wi-Fi link's station beside the AP", has the detail). The station
# and the session's AP share the unit's one radio and its channel: radio_hal.sh's STA mode puts the AP on the other
# wireless interface of the same driver load (the IW416's sta0, its STA BSS, and wlan0, its uAP BSS); this keeper
# takes the station's (RADIO_STA_IF, else the one named sta*, only beside another) and never touches the AP's.
# WHAT IT SCANS. Joined: nothing. Not joined: at a supplicant's start with no AP up (no host but the adapter's own
# session) the FIRST LOOK, the hotspot's last channel, then the channels an AP may use (the AP of the adapter's own
# session waits for it, radio_ap_up.sh); a session starting and not established: NO scan for up to START_QUIET s,
# but the adapter's own session with no AP yet and the hotspot heard scans and joins there alone; the AP up: its
# channel only, a look each FIND_EVERY s (PARKED_FIND with no host); no AP: every channel, a look each IDLE_FIND s.
# A look is `ocbmd wpa ... find` (ccpa/ocbmd/src/wpa.rs: a probe by name, the kept address for a hidden hotspot; never
# over a join); its result is the state's seen= line, twice elsewhere its elsewhere= line. What the supplicant scans
# changes in place (SET_NETWORK; never RECONFIGURE, which cuts a join). A look that hears the hotspot held back after
# failed joins (TEMP-DISABLED) has it try again. Beside each supplicant a monitor, `ocbmd wpa ... events 0`, writes
# its joins into the box log and counts unanswered authentications (MISSES, for the guard below). ADDENDUM 13: hostapd
# starting (radio_ap_up.sh's AP_START), no scan and no join; after MISS_GUARD unanswered authentications in a row, none
# while the AP runs (ADDENDUM 15: they reset no radio on this firmware, so the guard only spares the AP's phone the
# station's tries). The AP takes the station's channel at its start (or the one a look heard); one no phone has been
# handed moves to the hotspot heard elsewhere twice (30 Nov 2026); nothing moves an AP under a phone's session.
# THE 2.4 GHZ FIX (ADDENDUM 29, 28 Nov 2026): the IW416's firmware kept its energy detect on at 2.4 GHz and read every
# 2.4 GHz channel busy, so no 2.4 GHz join worked; before each supplicant start `ocbmd edmac` turns it off through the
# station's interface, once per driver load (edmac_off; radio_ap_up.sh does the same before a 2.4 GHz AP starts).
#
# /etc/ocbm/wifi_link (ocbmd's, 0600): key=, ssid_hex= (the name in hex), psk= (64 hex digits, the PBKDF2 hash; or the
# passphrase; or empty: open). Beside it, written when they change (0600, never logged): the hotspot's last channel
# (wifi_link_channel), its address (wifi_link_bssid; a new set-up clears it), the station's own at its last start
# (wifi_link_sta). The state for ocbmd and the AP layer: /tmp/wifi_link_state.
# The supplicant: OCBM's /usr/sbin/ocbm-wpa_supplicant (never /usr/sbin/wpa_supplicant: the vendor's dispatcher takes
# THAT path as "STA mode" and loads another driver mode), else a unit's own, else a bench copy in /tmp/bin; spoken to
# with `ocbmd wpa` by its bare name (the daemon's watchdogs look for /usr/sbin/ocbmd; `pidof ocbmd` sees the monitor).
#
# Test hooks (tools/wifi_sta_test.sh): WIFI_STA_ROOT (a scratch root for every path below), WIFI_STA_TICK,
# WIFI_STA_ONCE (one pass, then exit), RADIO_STA_IF.
########################
set -u
export PATH=${OCBM_TEST_PATH:+$OCBM_TEST_PATH:}/usr/sbin:/usr/bin:/sbin:/bin:/tmp/bin:$PATH
L="[wifi_sta]"
R=${WIFI_STA_ROOT:-}
CONF=$R/etc/ocbm/wifi_link
CHANNEL_MEMO=$R/etc/ocbm/wifi_link_channel
BSSID_MEMO=$R/etc/ocbm/wifi_link_bssid
STA_MEMO=$R/etc/ocbm/wifi_link_sta
STATE=$R/tmp/wifi_link_state
WPACONF=$R/tmp/wpa_sta.conf
CTRL=$R/var/run/wpa_supplicant
WPA_PID=$R/var/run/wpa_sta.pid
EV_PID=$R/var/run/wpa_events.pid
DHCP_PID=$R/var/run/udhcpc_sta.pid
WPALOG=$R/tmp/wifi_sta.log
BOXLOG=$R/tmp/box.log
HOSTAPD_CONF=$R/etc/hostapd.conf
HEALTHY=$R/tmp/session_healthy
PRESENT=$R/tmp/host_present
PARKED=$R/tmp/wifi_self_parked          # ocbmd's: the adapter's own session runs with no host
WLAN_LOCK=$R/tmp/.radio_lock_wlan       # the seam's: a driver load or an AP's start under way
AP_START=$R/tmp/.radio_ap_start         # radio_ap_up.sh's: hostapd starting, the station held still (its pid)
MISSES=$R/tmp/wifi_sta_misses           # the monitor's: authentications in a row with no answer
ONE_IF=$R/tmp/.radio_one_iface
FALLBACK=$R/tmp/wifi_link_fallback      # btd's: the hotspot link given up for this boot (the hotspot mode's fallback)
SYS=$R/sys
LOCK=$R/tmp/.wifi_sta_lock
DHCP_HOOK=${WIFI_STA_DHCP_HOOK:-$R/script/wifi_sta_dhcp.sh}
HAL=${WIFI_STA_HAL:-$R/script/radio_hal.sh}
TICK=${WIFI_STA_TICK:-2}
START_QUIET=40          # s: the longest a CarPlay start keeps the keeper from scanning
FIND_EVERY=60           # s: a look while a session runs on the AP and the station is not joined
PARKED_FIND=20          # s: the same while the adapter's own session has no host (its video parked)
IDLE_FIND=30            # s: a look while no AP is up and the station is not joined
RESTART_AFTER=300       # s not joined, free to join (from its start or a pause's end): the supplicant starts afresh
MISS_GUARD=3            # unanswered authentications in a row after which no join is tried while the AP runs
AP_FREQS=2412-2462,5180-5240,5745-5825   # the channels an AP may use (ap_may_use), as SCAN's freq= ranges

log() { _lu=""; read -r _lu _li 2>/dev/null <"$R/proc/uptime"; printf '%s [up %s] %s\n' "$L" "${_lu:-?}" "$*" >> "$BOXLOG"; }
up_s() { _us=""; read -r _us _ui 2>/dev/null <"$R/proc/uptime"; echo "${_us%.*}"; }

supplicant() {  # the path to use
  for _tc in /usr/sbin/ocbm-wpa_supplicant /usr/sbin/wpa_supplicant /tmp/bin/wpa_supplicant; do
    [ -x "$R$_tc" ] && { echo "$R$_tc"; return 0; }
  done
  return 1
}

# The station's interface: RADIO_STA_IF, else the wireless interface named sta*, only when another wireless interface
# exists beside it (the AP's). With one interface there is no station beside the AP.
sta_if() {
  [ -n "${RADIO_STA_IF:-}" ] && { [ -e "$SYS/class/net/$RADIO_STA_IF" ] && echo "$RADIO_STA_IF"; return; }
  _sti_s=""; _sti_o=""
  for _sti_d in "$SYS"/class/net/*/; do
    [ -e "$_sti_d/wireless" ] || [ -e "$_sti_d/phy80211" ] || continue
    _sti_n=$(basename "$_sti_d")
    case "$_sti_n" in sta*) [ -z "$_sti_s" ] && _sti_s=$_sti_n ;; *) _sti_o=$_sti_n ;; esac
  done
  [ -n "$_sti_s" ] && [ -n "$_sti_o" ] && echo "$_sti_s"
}

ap_up() { pidof hostapd >/dev/null 2>&1; }
ap_iface_conf() { sed -n 's/^interface=//p' "$HOSTAPD_CONF" 2>/dev/null | head -1; }

# MGMT_WIFI_SCAN (ocbmd scan.rs): "scan fresh|force [call]|last": the list or a word. Fresh: busy in a CarPlay start (not
# established; a phone's BT phase, AP handoff, or presence raised under START_QUIET ago); force is not held by it (1 Dec
# 2026, the owner's: Carlink's Refresh sends force on any busy, CarPlay interrupted rather than a busy adapter). Hotspot:
# last lists this keeper's supplicant; the CarPlay AP on the station's interface (raised before the hotspot was set up:
# the keeper waits for it to go) is busy_ap to fresh, and force has the seam restart CarPlay around a scan of its own
# (radio_hal.sh); else fresh and force take the wlan lock and ask host_scan; no supplicant for a station: none. Else
# radio_hal.sh. Each refusal is one line in the box log (a LAST's, polled each second, none).
SCAN_ASK=$R/tmp/wifi_scan_ask; SCAN_DONE=$R/tmp/wifi_scan_done
if [ "${1:-}" = scan ]; then
  _sh= _sb= _st= _sp= _sa= _sd= _sw= _si= _ss= _sk= _so=0 _sf= _sx=
  [ "${2:-}" = force ] && _sf=force
  if [ "${2:-}" != last ]; then
    read -r _sh 2>/dev/null <"$HEALTHY"; read -r _sb 2>/dev/null <"$R/tmp/bt_phase"; read -r _sp 2>/dev/null <"$PRESENT"
    read -r _st 2>/dev/null <"$R/tmp/carplay_transport"; read -r _so 2>/dev/null <"$R/tmp/host_present_uptime"
    case "$_sh:$_sb:$_st" in 1:*) ;; *:[1-6]:*|*:wireless) _sw=1 ;; esac
    [ "$_sh" != 1 ] && [ "$_sp" = 1 ] && [ $(($(up_s) - _so / 1000)) -lt "$START_QUIET" ] && _sw=1
    if [ -n "$_sw" ]; then
      [ -n "$_sf" ] || { log "host scan: busy, CarPlay starting"; echo busy; exit 4; }
      log "host scan: forced in a CarPlay start: not held (that start may stall for the scan, or restart with it)"
    fi
  fi
  grep -q '^ssid_hex=' "$CONF" 2>/dev/null || { [ "${2:-}" = last ] && { echo none; exit 3; }; shift; exec sh "$HAL" wifi_scan "$@"; }
  supplicant >/dev/null || { [ "${2:-}" = last ] || log "host scan: none, no supplicant on this adapter for a station"; echo none; exit 3; }
  { read -r _si; read -r _ss; } 2>/dev/null <"$STATE"; _si=${_si#iface=}
  [ "$_ss" = state=unsupported ] && { echo none; exit 3; }
  if [ "${2:-}" != last ] && ap_up && _sx=$(sta_if) && [ -n "$_sx" ] && [ "$(ap_iface_conf)" = "$_sx" ]; then
    [ -n "$_sf" ] && { shift; exec sh "$HAL" wifi_scan "$@"; }
    log "host scan: busy, the CarPlay AP holds the station's interface $_sx (raised before the hotspot was set up): a forced scan restarts CarPlay"
    echo busy_ap; exit 5
  fi
  [ -n "$_si" ] && [ -e "$CTRL/$_si" ] || {
    [ "${2:-}" = last ] || log "host scan: busy, the station keeper's supplicant not up (the keeper starting, or stopping)"; echo busy; exit 4; }
  if [ "${2:-}" != last ]; then
    read -r _sk 2>/dev/null <"$LOCK/pid"
    [ -n "$_sk" ] && kill -0 "$_sk" 2>/dev/null || { log "host scan: busy, no station keeper running (ocbmd starts one)"; echo busy; exit 4; }
    mkdir "$WLAN_LOCK" 2>/dev/null || { log "host scan: busy, the wlan lock held"; echo busy; exit 4; }
    echo $$ > "$WLAN_LOCK/pid"; trap 'rm -rf "$WLAN_LOCK" "$SCAN_ASK"' EXIT
    rm -f "$SCAN_DONE"; echo "$$${_sf:+ $_sf}" > "$SCAN_ASK"; _sn=0
    while [ "$_sn" -lt 150 ] && [ ! -e "$SCAN_DONE" ]; do _sn=$((_sn + 1)); sleep 0.2; done
    read -r _sd _sw 2>/dev/null <"$SCAN_DONE"; rm -f "$SCAN_DONE"
    [ "$_sd $_sw" = "$$ ok" ] || { [ "$_sd $_sw" = "$$ busy" ] && { echo busy; exit 4; }; echo failed; exit 1; }
    _sa=$((_sn / 5 + 2))
  fi
  ocbmd wpa -p "$CTRL" "$_si" list $_sa || { echo failed; exit 1; }
  exit 0
fi

# ---- one instance ----------------------------------------------------------------------------------------------
# The lock holds the keeper's pid, and `stopping` that pid once a SIGTERM is on its way (the trap's below, or ocbmd's
# as it sends one). A keeper running: this one leaves. One stopping: waited for, 30 s at most, then this one takes the
# lock (30 Nov 2026: a new hotspot's keeper found the one before still stopping, left, and none ran after). A stale lock
# (its pid gone, a zombie's, or another process's now: its /proc command line, where there is one) is taken over. That
# command line's NULs made spaces first (1 Dec 2026): BusyBox's grep -F stops at the first NUL, so it read argv[0] alone,
# `sh`, and took every running keeper's lock for a stale one.
is_keeper() {
  kill -0 "$1" 2>/dev/null && { [ ! -e "$R/proc/$1/cmdline" ] || tr '\0' ' ' <"$R/proc/$1/cmdline" | grep -qF "${0##*/}"; }
}
_tw=0
until mkdir "$LOCK" 2>/dev/null; do
  _holder=""; read -r _holder 2>/dev/null <"$LOCK/pid"
  if [ -n "$_holder" ] && is_keeper "$_holder"; then
    _stp=""; read -r _stp 2>/dev/null <"$LOCK/stopping"
    [ "$_stp" = "$_holder" ] || { echo "$L already running (pid $_holder)"; exit 0; }
    [ "$_tw" = 0 ] && log "the keeper before this one (pid $_holder) is stopping: this one starts once it has ended"
    [ "$_tw" -lt 150 ] || { log "the keeper before this one (pid $_holder) has not ended in 30 s: this one leaves"; exit 0; }
  elif [ -n "$_holder" ] || [ "$_tw" -ge 5 ]; then
    rm -rf "$LOCK"; continue   # stale, or no pid in it 1 s on
  fi
  _tw=$((_tw + 1)); sleep 0.2
done
echo $$ > "$LOCK/pid"

pid_of() { _p=""; read -r _p 2>/dev/null <"$1"; [ -n "$_p" ] && kill -0 "$_p" 2>/dev/null && echo "$_p"; }
stop_pidfile() {  # $1 pid file: SIGTERM, up to 2 s, then SIGKILL
  _sp=$(pid_of "$1") || { rm -f "$1"; return 0; }
  kill "$_sp" 2>/dev/null
  _n=0; while [ "$_n" -lt 20 ] && kill -0 "$_sp" 2>/dev/null; do _n=$((_n + 1)); sleep 0.1; done
  kill -0 "$_sp" 2>/dev/null && kill -9 "$_sp" 2>/dev/null
  rm -f "$1"
}
IF=""
# The supplicant and its monitor (a new supplicant gets a new one at once); the next start at once (the 30 s between
# starts, and their line, are for one that does not start or does not stay).
stop_wpa() { stop_pidfile "$EV_PID"; stop_pidfile "$WPA_PID"; ev_next=0; wpa_next=0; }
# The interface's address is its DHCP client's: cleared with that client, never where the client had gone already (an
# AP's start or a scan with no hotspot stored stopped the station first, radio_hal.sh sta_left_stop, and an AP may serve
# this interface by now: 1 Dec 2026), nor under an AP serving it, nor while a live pid holds the seam's wlan lock (3 Dec
# 2026): an AP's start under way, the fallback's on this interface among them, may have given it the AP's address
# already, before its hostapd runs. The client's own release (-R, its hook's deconfig) clears the station's address then.
cleanup() {
  _cdh=""; pid_of "$DHCP_PID" >/dev/null && _cdh=1
  stop_pidfile "$DHCP_PID"
  stop_wpa
  [ -n "$IF" ] && [ -n "$_cdh" ] && ! { ap_up && [ "$(ap_iface_conf)" = "$IF" ]; } && \
    ! pid_of "$WLAN_LOCK/pid" >/dev/null && ifconfig "$IF" 0.0.0.0 2>/dev/null
  rm -f "$STATE" "$WPACONF" "$WPACONF.new"
  rm -rf "$LOCK"
}
trap 'cleanup' EXIT
# A keeper started meanwhile waits for this one (the lock's mark); the last line says when the station's side is gone.
trap 'echo $$ 2>/dev/null >"$LOCK/stopping"; log "stopping"; cleanup
  log "stopped: its supplicant, its monitor and its DHCP client gone (the station interface only, the AP untouched)"
  trap - EXIT; exit 143' INT TERM HUP

# ---- what it keeps ---------------------------------------------------------------------------------------------
ssid_hex=$(sed -n 's/^ssid_hex=//p' "$CONF" 2>/dev/null | head -1)
psk=$(sed -n 's/^psk=//p' "$CONF" 2>/dev/null | head -1)
case "$ssid_hex" in ''|*[!0-9a-fA-F]*) log "no hotspot in $CONF - nothing to keep"; exit 0 ;; esac
# The hotspot mode's fallback (2 Dec 2026; btd's link_fallback.rs): the link given up for this boot (a phone handed the
# AP on the link's channel did not join it in time; the AP runs as with no link, on this interface). Nothing to keep
# until ocbmd removes the flag (a host's CT_STOP, a new link set-up) and starts a keeper again; checked again at the top
# of each pass and just before a supplicant's start.
[ -e "$FALLBACK" ] && { log "the hotspot link is given up for this boot (btd's fallback) - nothing to keep until a host's CT_STOP or a new link set-up"; exit 0; }

# The hotspot this keeper keeps is still the one stored (1 Dec 2026): the link file's ssid_hex= line, by the shell's own
# read (no fork), at the top of each pass. Gone (the link removed, mode ap set up) or another (ocbmd restarts the keeper
# for that): this one stops at once, as on a SIGTERM, before any step of the pass, so it never starts its supplicant or
# DHCP client again for a hotspot no longer stored. ocbmd's SIGTERM comes half a second after the change (its apply) and
# acts only once the step under way ends (a look's scan: 10 s); an AP's start or a scan meanwhile stops the station's
# processes themselves (radio_hal.sh sta_left_stop).
hotspot_kept() {
  _hk_s=""
  [ -f "$CONF" ] || return 1
  while read -r _hk_l; do case $_hk_l in ssid_hex=*) _hk_s=${_hk_l#ssid_hex=}; break ;; esac; done 2>/dev/null <"$CONF"
  [ "$_hk_s" = "$ssid_hex" ]
}

# The AP's channel: the configuration it runs from, the session's where it followed the station (radio_ap_up.sh).
AP_SESSION=$R/tmp/hostapd_session.conf
ap_channel() {
  _apf=$HOSTAPD_CONF; [ -f "$AP_SESSION" ] && _apf=$AP_SESSION
  _apc=$(sed -n 's/^channel=//p' "$_apf" 2>/dev/null | head -1)
  case "$_apc" in ''|*[!0-9]*) echo 0 ;; *) echo "$_apc" ;; esac
}
# The channels an AP may start on: radio_ap_up.sh's ap_may_use (the suite holds the two equal).
ap_may_use() { case "$1" in [1-9]|1[01]|36|40|44|48|149|153|157|161|165) return 0 ;; esac; return 1; }
freq_of() {  # $1 channel -> MHz
  case "$1" in ''|*[!0-9]*) echo 0; return ;; esac
  if [ "$1" -ge 1 ] && [ "$1" -le 13 ]; then echo $((2407 + 5 * $1)); elif [ "$1" = 14 ]; then echo 2484
  elif [ "$1" -ge 32 ]; then echo $((5000 + 5 * $1)); else echo 0; fi
}
chan_of() {  # $1 MHz -> channel
  case "$1" in
    2484) echo 14 ;;
    24[0-9][0-9]) echo $(( ($1 - 2407) / 5 )) ;;
    5[0-9][0-9][0-9]) echo $(( ($1 - 5000) / 5 )) ;;
    *) echo 0 ;;
  esac
}

write_conf() {  # $1 "" (every channel) or the one frequency to scan and join on; $2 the first scan's frequency, if any
  _old_umask=$(umask); umask 077
  {
    printf 'ctrl_interface=%s\nupdate_config=0\nap_scan=1\n' "$CTRL"
    # Its own scans, never the driver's scheduled scan, whose reports nothing on this radio has shown (ADDENDUM 9).
    printf 'disable_scan_offload=1\n'
    [ -n "${2:-}" ] && printf 'initial_freq_list=%s\n' "$2"
    printf 'network={\n'
    printf '\tssid=%s\n' "$ssid_hex"
    if [ -z "$psk" ]; then printf '\tkey_mgmt=NONE\n'
    elif [ "${#psk}" = 64 ] && [ -z "$(printf '%s' "$psk" | tr -d '0-9a-fA-F')" ]; then printf '\tpsk=%s\n' "$psk"
    else printf '\tpsk="%s"\n' "$psk"; fi
    printf '\tscan_ssid=1\n'
    [ -n "$1" ] && printf '\tscan_freq=%s\n\tfreq_list=%s\n' "$1" "$1"
    printf '}\n'
  } > "$WPACONF.new" && mv -f "$WPACONF.new" "$WPACONF"
  umask "$_old_umask"
  conf_freq=$1
}

# The state, in the order radio_hal.sh (iface=, state=, channel=) and radio_ap_up.sh (seen=, 4th) read it: $1
# joined|joining|unsupported, $2 the channel joined; the last look's seen=<channel, 0 none> <uptime s>; elsewhere=.
publish() {
  { echo "iface=$IF"; echo "state=$1"; echo "channel=$2"; [ -z "$seen_ch" ] || echo "seen=$seen_ch $seen_at"
    [ "$else_n" -lt 2 ] || echo "elsewhere=$else_ch $seen_at"; } > "$STATE.new" 2>/dev/null \
    && mv -f "$STATE.new" "$STATE"
}
# No look will come (no supplicant, no station): said in the state, so no AP start waits for one.
no_look() { [ -n "$seen_ch" ] || { seen_ch=0; seen_at=$(up_s); publish joining 0; }; }
keep() {  # $1 file, $2 its one line: on flash (0600) when it changes. Addresses in them are never logged.
  _kv=""; read -r _kv 2>/dev/null <"$1"
  [ "$_kv" = "$2" ] || { ( umask 077; echo "$2" > "$1.new" ) 2>/dev/null && mv -f "$1.new" "$1"; }
}
plan() { [ "$*" = "$last_plan" ] || { last_plan="$*"; log "$*"; }; }   # what it scans, said when that changes

# One request to the supplicant's control socket, its reply on stdout (nothing when none came).
cli() { ocbmd wpa -p "$CTRL" "$IF" "$@" 2>/dev/null; }
in_join() {
  case $wstate in AUTHENTICATING|ASSOCIATING|ASSOCIATED|4WAY_HANDSHAKE|GROUP_HANDSHAKE) return 0 ;; esac; return 1
}
# Asked again just before a pause's DISCONNECT (one fork): joined, or a join under way, since the pass read the state.
# The truck's 29 Nov boot: joined at 8.31, cut at 8.45 by a CarPlay start's pause read before the join.
joined_since() {
  case $(cli status) in *wpa_state=COMPLETED*|*wpa_state=AUTH*|*wpa_state=ASSOC*|*wpa_state=*HANDSHAKE*) return 0 ;; esac
  return 1
}
# The supplicant scans and joins on $1 MHz alone, "" every channel: its network's scan_freq and freq_list set in place
# (SET_NETWORK leaves a join under way alone, wpa_supplicant 2.11), the file kept the same for its next start.
plan_freq() {
  [ "$conf_freq" = "$1" ] && return 0
  write_conf "$1"; cli set_network 0 scan_freq "${1:-0}" >/dev/null; cli set_network 0 freq_list "${1:-0}" >/dev/null
}
# Scans and joins on one channel ($1) alone, the supplicant on again if paused.
on_channel() {
  _of=$(freq_of "$1"); [ "$_of" = 0 ] || plan_freq "$_of"
  [ "$paused" = 1 ] && { cli reconnect >/dev/null; paused=0; }
}
# A look over $1's frequencies: seen_ch (0 none) and seen_at, said when that changes. Heard while the supplicant holds
# the hotspot back after failed joins (TEMP-DISABLED, 10 s to 5 min), not paused: SELECT_NETWORK, which has it try
# again at once (ENABLE_NETWORK leaves an enabled network's back-off as it is, wpa_supplicant 2.11).
find_now() {
  _fo=$(ocbmd wpa -p "$CTRL" "$IF" find "$1" "$BSSID_MEMO" 2>/dev/null) || {
    [ "$find_down" = 1 ] || log "a look got no answer from the supplicant"; find_down=1; return 1; }
  find_down=0; _fc=0; _fl=""; _fh=""
  while read -r _f1 _f2 _f3 _f4; do
    [ "$_f1" = seen ] && [ "$_fc" = 0 ] && { _fc=${_f2:-0}; _fl=${_f3:-?}; _fh=${_f4:-}; }
  done <<EOF
$_fo
EOF
  seen_at=$(up_s)
  if [ "$_fc" != "$seen_ch" ]; then
    if [ "$_fc" = 0 ]; then log "the hotspot not heard (channels $1)"
    else log "the hotspot heard on channel $_fc ($_fl dBm${_fh:+, its name hidden: known by its address})"
      keep "$CHANNEL_MEMO" "$_fc"; fi
  fi
  seen_ch=$_fc
  if [ "$_fc" != 0 ] && [ "$paused" = 0 ]; then
    case $(cli list_networks) in *TEMP-DISABLED*)
      cli select_network 0 >/dev/null
      [ $((seen_at - held_said)) -lt 300 ] || { held_said=$seen_at
        log "the hotspot heard while the supplicant held it back after failed joins: it tries again now"; } ;;
    esac
  fi
}
# The first look at a supplicant's start: the hotspot's last channel alone (a fraction of a second where it was last
# time), then the channels an AP may use; published at once: the AP of the adapter's own session waits for it. The
# supplicant's state read again after it (the pause below leaves a join of the adapter's own session alone).
first_look() {
  looked=1; last_find=$now; seen_ch=""
  _lc=""; read -r _lc 2>/dev/null <"$CHANNEL_MEMO"
  ap_may_use "$_lc" && find_now "$(freq_of "$_lc")"
  [ "${seen_ch:-0}" = 0 ] && find_now "$AP_FREQS"
  no_look; publish joining 0
  wstate=$(cli status | sed -n 's/^wpa_state=//p')
}
# The supplicant's join events into the box log as they come (`ocbmd wpa ... events 0`: it ends with its supplicant),
# started again no sooner than 10 s after it last was. A child of a subshell, so nothing waits on it.
watch_events() {
  pid_of "$EV_PID" >/dev/null && return 0
  [ "$now" -ge "$ev_next" ] || return 0
  ev_next=$((now + 10))
  ( ocbmd wpa -p "$CTRL" "$IF" events 0 "$MISSES" >> "$BOXLOG" 2>/dev/null </dev/null & echo $! > "$EV_PID" )
}
ap_starting() { _as=""; read -r _as 2>/dev/null <"$AP_START" && [ -n "$_as" ] && kill -0 "$_as" 2>/dev/null; }
# The Wi-Fi link's 2.4 GHz fix (ADDENDUM 29, 28 Nov 2026; ocbmd src/edmac.rs): before each supplicant start, the radio
# firmware's energy detect off through the station's interface (up by then): `ocbmd edmac`, NXP's moal driver only
# (/proc/mwlan), once per driver load (it says nothing when it went already), its one line in the box log; a failure is
# said and is not fatal (the station then joins as the firmware lets it). The keeper runs only with a hotspot set up.
# (Round 1's bench switches here, sta_drvdbg and sta_miss_guard, are gone since 28 Nov 2026.)
edmac_off() {
  [ -d "$R/proc/mwlan" ] || return 0
  _edo=$(ocbmd edmac "$IF" 2>&1)
  [ -n "$_edo" ] && log "$_edo"
  return 0
}
# The entry's scan of every channel, between this keeper's steps (no look, pause or join of its own meets it): busy as
# hostapd starts or a CarPlay start holds the station (a forced one, "<number> force", is not held by the start: 1 Dec
# 2026), a join first (2 passes); "<number> ok|busy|failed"; a busy said in one line.
host_scan() {
  _hn=""; _hk=""; read -r _hn _hk 2>/dev/null <"$SCAN_ASK"; _ho=busy
  if ap_starting; then log "host scan: busy, hostapd starting (the AP layer holds the station still)"
  elif [ -z "$joined_at" ] && [ "$starting" = 1 ] && [ "$_hk" != force ]; then log "host scan: busy, CarPlay starting (the station paused)"
  elif in_join && [ "$scan_wait" -lt 2 ]; then scan_wait=$((scan_wait + 1)); return 0
  else _hs=$(up_s); _ho=failed; ocbmd wpa -p "$CTRL" "$IF" fullscan && _ho=ok
    log "host scan of every channel${_hk:+ (forced)}: $_ho in $(($(up_s) - _hs)) s"; fi
  scan_wait=0; rm -f "$SCAN_ASK"; echo "$_hn $_ho" > "$SCAN_DONE.new" && mv -f "$SCAN_DONE.new" "$SCAN_DONE"
}

log "keeping the station on the hotspot set up in $CONF"
mkdir -p "$CTRL" "$R/var/run" 2>/dev/null
WPA=""; said_tools=0; said_ap_on_sta=0; none=0; wpa_down=0; wpa_next=0; lk_n=0
last_ch=""; last_mismatch=""; joined_at=""; down_since=$(up_s)
paused=0; ap_since=""; last_find=0; conf_freq="x"; wstate=""; last_ws=""; ws_said=0; ev_next=0; held_said=-300
looked=0; seen_ch=""; seen_at=0; else_ch=""; else_n=0; last_plan=""; find_down=0; sta_said=0; moved=0; mv_ap=0
starting=0; scan_wait=0; seam_n=0
while :; do
  # The hotspot no longer stored (hotspot_kept): stopped at once, as on a SIGTERM (a keeper started meanwhile waits).
  if ! hotspot_kept; then
    echo $$ 2>/dev/null >"$LOCK/stopping"; log "the hotspot set up is no longer the one in $CONF (the link removed or changed): stopping"
    cleanup; log "stopped: its supplicant, its monitor and its DHCP client gone (the station interface only, the AP untouched)"
    trap - EXIT; exit 0
  fi
  # The link given up for this boot (btd's fallback, FALLBACK): stopped at once in the same way; btd's verb stops the
  # station's processes itself too (radio_hal.sh wifi_link_fallback), whichever comes first.
  if [ -e "$FALLBACK" ]; then
    echo $$ 2>/dev/null >"$LOCK/stopping"; log "the hotspot link is given up for this boot (btd's fallback: a phone did not join the AP on the link's channel): stopping"
    cleanup; log "stopped: its supplicant, its monitor and its DHCP client gone (the station interface only, the AP untouched)"
    trap - EXIT; exit 0
  fi
  # No station on this unit (below): nothing changes before the next boot.
  [ "$none" = 1 ] && { [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue; }
  now=$(up_s)
  # The supplicant: a drop-in or a bench copy can come at any time.
  if [ -z "$WPA" ]; then
    WPA=$(supplicant) || WPA=""
    if [ -z "$WPA" ]; then
      [ $((said_tools % 30)) = 0 ] && log "no wpa_supplicant (OCBM's drop-in /usr/sbin/ocbm-wpa_supplicant, the unit's own, or a bench copy in /tmp/bin): no station link yet"
      said_tools=$((said_tools + 1)); no_look; [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue
    fi
    log "supplicant: $WPA"
  fi
  # The interface: the driver loads with the boot preload or a session; with no station's interface, the seam loads it
  # and says whether this unit has one (radio_hal.sh wifi_sta_up). Its 3, no station here (one wireless interface, its
  # mark ONE_IF, or no mapped backend), holds for the boot: said once, published for ocbmd, not asked again. While a
  # driver load or an AP's start holds the seam's wlan lock (the boot preload), the interface is looked for every 0.2 s
  # instead, 15 s at most: the verb would wait behind it, and the station's first look with it.
  if [ -z "$IF" ]; then
    IF=$(sta_if)
    if [ -z "$IF" ]; then
      _lp=""; read -r _lp 2>/dev/null <"$WLAN_LOCK/pid"
      if [ -d "$WLAN_LOCK" ] && { [ -z "$_lp" ] || kill -0 "$_lp" 2>/dev/null; } && [ "$lk_n" -lt 75 ]; then
        lk_n=$((lk_n + 1)); [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep 0.2; continue
      fi
      if [ -e "$ONE_IF" ]; then rc=3; else sh "$HAL" wifi_sta_up >> "$BOXLOG" 2>&1; rc=$?; fi
      if [ "$rc" = 3 ]; then
        none=1; seen_ch=0; seen_at=$now; publish unsupported 0
        log "no station interface on this unit (one wireless interface, or no mapped backend): no Wi-Fi link here"
      fi
      [ -n "${WIFI_STA_ONCE:-}" ] && exit 0
      if [ "$rc" = 0 ] || [ "$rc" = 2 ]; then sleep 0.2; else sleep "$TICK"; fi   # its interface there now: on at once
      continue
    fi
    log "station interface: $IF"; lk_n=0
  fi
  # The interface gone (the driver unloaded): its supplicant and DHCP client with it; looked for again.
  if [ ! -e "$SYS/class/net/$IF" ]; then
    log "$IF is gone: the station starts again when an interface is back"
    stop_pidfile "$DHCP_PID"; stop_wpa; IF=""; joined_at=""; publish joining 0 2>/dev/null
    [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue
  fi
  # An AP raised before the link was set up may still run on the station's interface: it goes at the session's end.
  if ap_up && [ "$(ap_iface_conf)" = "$IF" ]; then
    [ "$said_ap_on_sta" = 0 ] && log "the AP runs on $IF (raised before the link was set up): the station waits for it to go"
    said_ap_on_sta=1; [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue
  fi
  said_ap_on_sta=0
  # The seam's own scan (radio_hal.sh wifi_scan, begun before a hotspot was set up, or forced while an AP raised before
  # it held this interface) runs a supplicant of its own on this interface until its control directory goes (the
  # interface as it found it by then): none of ours beside it, 30 s at most each time.
  if [ -d "$R/var/run/wpa_scan" ] && [ "$seam_n" -lt 150 ] && ! pid_of "$WPA_PID" >/dev/null; then
    [ "$seam_n" = 0 ] && log "the seam's own scan runs on $IF: the supplicant starts once it is over"
    seam_n=$((seam_n + 1)); [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep 0.2; continue
  fi
  [ -d "$R/var/run/wpa_scan" ] || seam_n=0
  # The supplicant: started, and again no sooner than 30 s after its last start; one that does not start or does not
  # stay is said once, until it runs. A fresh configuration each start: the AP's channel while one runs; else every
  # channel, its first scan on the hotspot's last channel alone (initial_freq_list). Its socket waited for, 1 s at most.
  if ! pid_of "$WPA_PID" >/dev/null && [ "$now" -ge "$wpa_next" ] && [ ! -e "$FALLBACK" ]; then
    wpa_next=$((now + 30))
    if ap_up; then _af=$(freq_of "$(ap_channel)"); [ "$_af" = 0 ] && _af=""; write_conf "$_af"
    else
      _lc=""; read -r _lc 2>/dev/null <"$CHANNEL_MEMO"; _lf=""; ap_may_use "$_lc" && _lf=$(freq_of "$_lc")
      write_conf "" "$_lf"
    fi
    ifconfig "$IF" 0.0.0.0 up 2>/dev/null
    edmac_off
    stop_pidfile "$EV_PID"; ev_next=0   # a monitor of the one before, if it is still there
    [ "$wpa_down" = 1 ] || log "starting the supplicant on $IF"
    if "$WPA" -B -P "$WPA_PID" -D nl80211,wext -i "$IF" -c "$WPACONF" >> "$WPALOG" 2>&1; then
      # Its pid file too: the daemon writes it after the socket is there (25 Nov bench: a start taken for a failure).
      # 2 s at most (it is there a few ms after the socket; a loaded Mac's test stand-in took over 1 s).
      _w=0
      while [ "$_w" -lt 20 ] && { [ ! -e "$CTRL/$IF" ] || ! pid_of "$WPA_PID" >/dev/null; }; do
        _w=$((_w + 1)); sleep 0.1
      done
    fi
    # The restart's clock (RESTART_AFTER, below) starts here (empty while joined: the leave sets it); no wait before it
    # counts (28 Nov bench: 22 min waiting for the AP on sta0 taken for 300 s not joined at this start's first pass).
    paused=0; looked=0; [ -n "$down_since" ] && down_since=$now
  fi
  if ! pid_of "$WPA_PID" >/dev/null; then
    [ "$wpa_down" = 1 ] || log "the supplicant did not start, or did not stay (/tmp/wifi_sta.log): again every 30 s"
    wpa_down=1; no_look; [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue
  fi
  wpa_down=0
  watch_events
  st=$(cli status)
  wstate=$(echo "$st" | sed -n 's/^wpa_state=//p')
  freq=$(echo "$st" | sed -n 's/^freq=//p')
  [ -e "$SCAN_ASK" ] && host_scan
  # The station's own address against its last start's, once (never logged): a new one, the phone sees a new device.
  if [ "$sta_said" = 0 ]; then
    _a=$(echo "$st" | sed -n 's/^address=//p'); _k=""; read -r _k 2>/dev/null <"$STA_MEMO"
    if [ -n "$_a" ]; then
      sta_said=1
      if [ "$_k" = "$_a" ]; then log "the station's own address: the one it had at its last start"
      elif [ -n "$_k" ]; then log "the station's own address: new since its last start (a new device to the phone)"; fi
      keep "$STA_MEMO" "$_a"
    fi
  fi
  # The supplicant's own state, when it changes, at most one line each 10 s (a flapping one folds).
  if [ "$wstate" != "$last_ws" ] && [ $((now - ws_said)) -ge 10 ]; then
    last_ws=$wstate; ws_said=$now; log "supplicant: ${wstate:-no answer}"
  fi
  if [ "$wstate" = COMPLETED ]; then
    ch=$(chan_of "${freq:-0}")
    if [ -z "$joined_at" ]; then
      joined_at=$now; log "$IF joined the hotspot on channel $ch"
      # Its address, for the looks while its name is hidden.
      _b=$(echo "$st" | sed -n 's/^bssid=//p'); [ -n "$_b" ] && keep "$BSSID_MEMO" "$_b"
    fi
    pid_of "$DHCP_PID" >/dev/null || udhcpc -i "$IF" -b -R -p "$DHCP_PID" -s "$DHCP_HOOK" >> "$WPALOG" 2>&1
    else_n=0; publish joined "$ch"
    if [ "$ch" != "$last_ch" ] && [ "$ch" != 0 ]; then last_ch=$ch; keep "$CHANNEL_MEMO" "$ch"; fi
    # An AP running on another channel (it came up before the station joined, or the hotspot's is no AP's): said once a
    # change. It stays for its session; its next start follows where an AP may (ADDENDUM 6).
    mm=""; ap_up && mm="$ch/$(ap_channel)"
    if [ "$mm" != "$last_mismatch" ]; then
      last_mismatch=$mm; apc=${mm#*/}
      [ -n "$mm" ] && [ "$apc" != 0 ] && [ "$ch" != "$apc" ] && \
        log "the hotspot is on channel $ch and the adapter's AP on $apc: one radio serves both; the AP stays for this" \
            "session, its next start follows the hotspot where an AP may (no radar channel)"
    fi
    down_since=""
  else
    if [ -n "$joined_at" ]; then
      log "$IF left the hotspot (${wstate:-no answer})"; joined_at=""
      stop_pidfile "$DHCP_PID"; ifconfig "$IF" 0.0.0.0 2>/dev/null
    fi
    [ -n "$down_since" ] || { down_since=$now; log "$IF looking for the hotspot"; }
    up=0; ap_up && up=1
    hp=""; read -r hp 2>/dev/null <"$PRESENT"
    healthy=""; read -r healthy 2>/dev/null <"$HEALTHY"
    parked=0; [ -e "$PARKED" ] && parked=1
    # The AP layer's hold (ADDENDUM 13): while its start runs; that over, taken as the keeper's own pause.
    hold=0; if ap_starting; then hold=1; elif [ -e "$AP_START" ]; then rm -f "$AP_START"; paused=1; fi
    misses=0; read -r misses 2>/dev/null <"$MISSES"; case $misses in ''|*[!0-9]*) misses=0 ;; esac
    guard=$MISS_GUARD
    # The first look at this supplicant's start: no AP up, and no host but the adapter's own session (a USB host's
    # start is never held up by a scan). Joined by the time its state is read again (the supplicant joins on what it
    # hears meanwhile; 28 Nov bench: a join begun in the look, done 0.1 s after it): the next pass takes the join, and
    # nothing below may pause or restart it.
    if [ "$looked" = 0 ] && [ "$up" = 0 ] && [ "$hold" = 0 ] && { [ "$hp" != 1 ] || [ "$parked" = 1 ]; }; then
      first_look
      [ "$wstate" = COMPLETED ] && { [ -n "${WIFI_STA_ONCE:-}" ] && exit 0; sleep "$TICK"; continue; }
    fi
    publish joining 0
    if [ "$up" = 1 ] || [ "$hp" = 1 ]; then [ -n "$ap_since" ] || ap_since=$now; else ap_since=""; fi
    starting=0; [ -n "$ap_since" ] && [ "$healthy" != 1 ] && [ $((now - ap_since)) -lt "$START_QUIET" ] && starting=1
    if [ "$hold" = 1 ]; then
      # ADDENDUM 13: hostapd starting, the station held still by the AP layer (radio_ap_up.sh's DISCONNECT, after a join
      # under way had ended): a pause, so the rules below put it back once the AP is up (or did not come).
      paused=1; plan "the AP is starting: no scans and no joins until it is up"
    elif [ "$up" = 1 ] && [ "$guard" != 0 ] && [ "$misses" -ge "$guard" ]; then
      # ADDENDUM 13's guard: none tried while the AP runs, once the monitor counted $guard in a row. Its premise, a
      # radio reset at the fifth, does not hold here (ADDENDUM 15: moal counts them on its data path only).
      [ "$paused" = 1 ] || in_join || joined_since || { cli disconnect >/dev/null; paused=1; }
      plan "$misses authentications in a row unanswered: no joins while the AP runs"
    elif [ "$starting" = 1 ] && [ "$up" = 0 ] && [ "$parked" = 1 ] && [ "${seen_ch:-0}" != 0 ]; then
      on_channel "$seen_ch"
      plan "the adapter's own session starting, no AP yet: scans and joins on the hotspot's channel $seen_ch only"
    elif [ "$starting" = 1 ]; then
      # A join under way, or made since the state was read, finishes first, whoever's session (30 Nov 2026; before, the
      # adapter's own only): its next pass takes it, or pauses if it failed. No scan is a join; the AP follows a join.
      [ "$paused" = 1 ] || in_join || joined_since || { cli disconnect >/dev/null; paused=1; }
      plan "CarPlay is starting: no scans until it runs (${START_QUIET} s at most)"
    elif [ "$up" = 1 ]; then
      apc=$(ap_channel); every=$FIND_EVERY; [ "$parked" = 1 ] && every=$PARKED_FIND
      # Back from the start's pause: the first look a full period on; at once in the adapter's own session when the
      # AP is not where the hotspot was last heard (where it is, the station joins there by itself).
      if [ "$paused" = 1 ]; then
        last_find=$now; [ "$parked" = 1 ] && [ "${seen_ch:-0}" != "$apc" ] && last_find=$((now - every))
      fi
      on_channel "$apc"
      plan "scans and joins on the AP's channel $apc only; a look over the channels an AP may use every $every s"
      if [ $((now - last_find)) -ge "$every" ]; then
        last_find=$now; find_now "$AP_FREQS"; mv_ap=0
        # Heard on another channel an AP may use: no join while the AP runs (one radio); twice in a row, elsewhere=.
        # Then (30 Nov 2026) no phone handed the AP's configuration (btd's claim) and no session of the adapter's own
        # (ocbmd restarts that one): the AP moves to it (the seam's wifi_ap_restart, once an AP start), as no one is on
        # it; the station joins there. A phone's session on it is never moved: no join while they differ.
        if [ "${seen_ch:-0}" != 0 ] && [ "$seen_ch" != "$apc" ] && ap_may_use "$seen_ch"; then
          if [ "$seen_ch" = "$else_ch" ]; then else_n=$((else_n + 1)); else else_ch=$seen_ch; else_n=1; fi
          if [ "$else_n" = 2 ]; then
            _tr=""; read -r _tr 2>/dev/null <"$R/tmp/carplay_transport"
            if [ "$_tr" != wireless ] && [ "$parked" = 0 ] && [ "$moved" = 0 ]; then
              mv_ap=1; log "the hotspot heard on channel $seen_ch twice and the AP runs on $apc, no phone handed its" \
                "configuration: the AP moves to $seen_ch (one radio)"
            else
              log "the hotspot heard on channel $seen_ch twice and the AP runs on $apc: no join while they differ (one radio)"
            fi
          fi
        else
          else_ch=""; else_n=0
        fi
        publish joining 0
        [ "$mv_ap" = 1 ] && { moved=1; ( sh "$HAL" wifi_ap_restart >>"$BOXLOG" 2>&1 </dev/null & ); }
      fi
    else
      else_ch=""; else_n=0; moved=0
      plan_freq ""
      [ "$paused" = 1 ] && { cli reconnect >/dev/null; paused=0; }
      plan "scans every channel (no AP up); a look over the channels an AP may use every ${IDLE_FIND} s"
      if [ "$looked" = 1 ] && [ $((now - last_find)) -ge "$IDLE_FIND" ]; then
        last_find=$now; find_now "$AP_FREQS"; publish joining 0
      fi
    fi
    # Stuck where it does not leave by itself (a hotspot back on another channel, say): start afresh, the clock running
    # only while it may join (from its start, above, and each pause's end), never over a join under way.
    if [ "$paused" = 1 ]; then down_since=$now
    elif ! in_join && [ $((now - down_since)) -ge "$RESTART_AFTER" ]; then
      log "$IF not joined for ${RESTART_AFTER} s: the supplicant starts afresh"
      stop_wpa; down_since=$now
    fi
  fi
  [ -n "${WIFI_STA_ONCE:-}" ] && exit 0
  sleep "$TICK"
done
