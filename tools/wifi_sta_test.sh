#!/usr/bin/env bash
# wifi_sta_test.sh — the Wi-Fi link's station keeper (ccpa/rootfs/script/wifi_sta.sh) and its DHCP hook, on the host,
# against a scratch root (WIFI_STA_ROOT) with the supplicant, `ocbmd wpa` (its control socket's client, in place of
# wpa_cli since 24 Nov 2026), udhcpc, ifconfig and pidof stood in for: what it
# starts and on which interface, the configuration it writes (0600, the name in hex, the key as given), the state it
# publishes, the channel it keeps, the mismatch line, the scans around a CarPlay start (none while the phone joins the
# AP, the AP's channel and a look a minute once the session runs), the first look and the adapter's own session's
# (ADDENDUM 9), the hotspot's kept address, the supplicant's monitor, the channel plan in place (SET_NETWORK), the
# retry of a held-back network, no pause or restart over a join, the restart's clock (from the supplicant's start and
# each pause's end; a join made in a look kept; the next start at once after a stop of its own: round 3b), the
# station's own address, a start whose pid file comes after its socket (ADDENDUM 11), its waits (no supplicant, one
# interface, an AP on the station's interface, the seam's wlan lock), the 2.4 GHz fix before each supplicant start
# (`ocbmd edmac`, ADDENDUM 29), its clean stop, and one keeper across a restart (one stopping waited for, a stale lock
# taken over, the seam's own scan waited for: 30 Nov 2026);
# and radio_hal.sh's STA mode (mode ap and M3's set-up network are tools/wifi_link_test.sh's). Under every POSIX shell
# found (sh, dash), and BusyBox's by tools/busybox_suites.sh.
#
#   tools/wifi_sta_test.sh
set -u
export LC_ALL=C
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
KEEPER="$REPO/ccpa/rootfs/script/wifi_sta.sh"
HOOK="$REPO/ccpa/rootfs/script/wifi_sta_dhcp.sh"
T="$(mktemp -d "${TMPDIR:-/tmp}/wifi_sta_test.XXXXXX")"
BG=""
trap '[ -n "$BG" ] && kill "$BG" 2>/dev/null; for f in "$T"/*/var/run/*.pid; do [ -e "$f" ] && kill -9 "$(cat "$f")" 2>/dev/null; done; rm -rf "$T"' EXIT
fails=0
ok()   { echo "  ok   $*"; }
bad()  { echo "  FAIL $*"; fails=$((fails + 1)); }
check() { if eval "$1"; then ok "$2"; else bad "$2"; fi; }

S="$T/stub"; mkdir -p "$S"
# The supplicant: daemonizes (-B) as the real one does, its control socket (-i) and pid file (-P) there when it
# returns (so a start never waits out the keeper's bound), its argv in the calls file.
cat > "$S/wpa_supplicant" <<'EOF'
#!/bin/sh
echo "wpa_supplicant $*" >> "$STUB_R/calls"
pf=""; i=""; while [ $# -gt 0 ]; do [ "$1" = -P ] && pf=$2; [ "$1" = -i ] && i=$2; shift; done
: > "$STUB_R/var/run/wpa_supplicant/$i"
( trap 'exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &
echo $! > "$pf"
EOF
# ocbmd's wpa subcommand (ccpa/ocbmd/src/wpa.rs), `ocbmd wpa -p DIR IFACE COMMAND...`: only with the keeper's own control
# directory (else no answer, and said); `status` prints the scratch state file; every other request is noted.
cat > "$S/ocbmd" <<'EOF'
#!/bin/sh
# ocbmd edmac IFACE (src/edmac.rs, ADDENDUM 29): noted; its line as the real one says it.
if [ "$1" = edmac ]; then
  echo "edmac $2" >> "$STUB_R/calls"
  echo "2.4 GHz fix: $2: energy detect off (EDMAC_CFG 0x0130, all fields 0): firmware result 0 (ok), until the driver loads again"
  exit 0
fi
[ "$1" = wpa ] || exit 2
shift; dir=""; [ "$1" = -p ] && { dir=$2; shift 2; }
iface=$1; shift
[ "$dir" = "$STUB_R/var/run/wpa_supplicant" ] || { echo "wpa: another control directory: $dir" >> "$STUB_R/calls"; exit 1; }
case "$1" in
  # STATUS, then (wpa_status_then, once) the state after a step the supplicant made meanwhile (30 Nov 2026).
  status) cat "$STUB_R/wpa_status" 2>/dev/null; [ -e "$STUB_R/wpa_status_then" ] && mv -f "$STUB_R/wpa_status_then" "$STUB_R/wpa_status" ;;
  # A look (ADDENDUM 9, 11): what the scratch wpa_find file says it heard, else nothing. It and list_networks note the
  # request only once their file is read, so a case that changes the file after seeing the note never races the read
  # (ADDENDUM 12: a check that flaked once in 8 runs). A join the supplicant makes while a look runs (round 3b, the 28
  # Nov bench): the scratch wpa_find_joins file, once, is the status after it.
  find) o=$(cat "$STUB_R/wpa_find" 2>/dev/null || echo "seen 0"); echo "wpa $iface $*" >> "$STUB_R/calls"
        [ -e "$STUB_R/wpa_find_joins" ] && mv -f "$STUB_R/wpa_find_joins" "$STUB_R/wpa_status"; echo "$o" ;;
  list_networks) o=$(cat "$STUB_R/wpa_networks" 2>/dev/null); echo "wpa $iface $*" >> "$STUB_R/calls"; echo "$o" ;;
  # The supplicant's monitor (ADDENDUM 11): the scratch wpa_events file's lines, as the real one prints them.
  events) echo "wpa $iface $*" >> "$STUB_R/calls"; cat "$STUB_R/wpa_events" 2>/dev/null ;;
  *) echo "wpa $iface $*" >> "$STUB_R/calls"; echo OK ;;
esac
EOF
# A wpa_cli an adapter may still hold from a bench package (ocbm-wpa_cli): the keeper must never call it.
printf '#!/bin/sh\necho "wpa_cli $*" >> "$STUB_R/calls"\necho OK\n' > "$S/wpa_cli"
cat > "$S/udhcpc" <<'EOF'
#!/bin/sh
echo "udhcpc $*" >> "$STUB_R/calls"
pf=""; while [ $# -gt 0 ]; do [ "$1" = -p ] && pf=$2; shift; done
( trap 'exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &
echo $! > "$pf"
EOF
cat > "$S/ifconfig" <<'EOF'
#!/bin/sh
echo "ifconfig $*" >> "$STUB_R/calls"
EOF
cat > "$S/pidof" <<'EOF'
#!/bin/sh
[ "$1" = hostapd ] && [ -e "$STUB_R/hostapd.running" ]
EOF
chmod 755 "$S"/*
# The seam's verb, stood in for; hal3.sh as on a unit with no station (one wireless interface, or no mapped backend).
cat > "$S/hal.sh" <<'EOF'
echo "radio_hal $*" >> "$STUB_R/calls"
EOF
printf 'echo "radio_hal $*" >> "$STUB_R/calls"\nexit 3\n' > "$S/hal3.sh"
# A supplicant that does not start.
printf '#!/bin/sh\necho "wpa_supplicant $*" >> "$STUB_R/calls"\nexit 1\n' > "$S/wpa_fail"; chmod 755 "$S/wpa_fail"
# One whose control socket is there at once and its pid file 0.4 s later, as the real daemon's (-B) can be.
cat > "$S/wpa_late" <<'EOF'
#!/bin/sh
echo "wpa_supplicant $*" >> "$STUB_R/calls"
pf=""; i=""; while [ $# -gt 0 ]; do [ "$1" = -P ] && pf=$2; [ "$1" = -i ] && i=$2; shift; done
: > "$STUB_R/var/run/wpa_supplicant/$i"
( trap 'exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &
p=$!; ( sleep 0.4; echo "$p" > "$pf" ) </dev/null >/dev/null 2>&1 &
EOF
chmod 755 "$S/wpa_late"
# One that takes 1.5 s to go after its SIGTERM (its own deinit), as the adapter's can (30 Nov 2026).
cat > "$S/wpa_slow" <<'EOF'
#!/bin/sh
echo "wpa_supplicant $*" >> "$STUB_R/calls"
pf=""; i=""; while [ $# -gt 0 ]; do [ "$1" = -P ] && pf=$2; [ "$1" = -i ] && i=$2; shift; done
: > "$STUB_R/var/run/wpa_supplicant/$i"
( trap 'sleep 1.5; exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &
echo $! > "$pf"
EOF
chmod 755 "$S/wpa_slow"

unit() {  # $1 dir, $2 interfaces ("sta0 wlan0"), $3 psk: a scratch adapter with the link set up
  local R="$1" i
  rm -rf "$R"; mkdir -p "$R/etc/ocbm" "$R/tmp" "$R/proc" "$R/var/run" "$R/usr/sbin" "$R/script"
  for i in $2; do mkdir -p "$R/sys/class/net/$i/wireless"; done
  mkdir -p "$R/sys/class/net/ncm0"
  printf 'key=%s\nssid_hex=%s\npsk=%s\n' "$(printf '11%.0s' $(seq 32))" 4578616d706c6520486f7473706f74 "$3" > "$R/etc/ocbm/wifi_link"
  printf 'interface=wlan0\nchannel=36\nhw_mode=a\n' > "$R/etc/hostapd.conf"
  echo "100.00 50.00" > "$R/proc/uptime"
  ln -s "$S/wpa_supplicant" "$R/usr/sbin/ocbm-wpa_supplicant"
  ln -s "$S/wpa_cli" "$R/usr/sbin/ocbm-wpa_cli"   # left by a bench package: never called (checked below)
}
keep() {  # $1 dir, $2 shell, then env: one pass of the keeper
  local R="$1" sh="$2"; shift 2
  env "$@" STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_ONCE=1 WIFI_STA_TICK=0 WIFI_STA_HAL="$S/hal.sh" \
    OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" "$sh" "$KEEPER" >/dev/null 2>&1
}
uptime_at() { echo "$2.00 1.00" > "$1/proc/uptime"; }

. "$HERE/test_shells.sh"
HASH=$(printf 'ab%.0s' $(seq 32))
for sh in ${SHELLS:-$(distinct_shells sh dash)}; do
  echo "== wifi_sta.sh under $sh"
  R="$T/a"; unit "$R" "sta0 wlan0" "$HASH"
  keep "$R" "$sh"
  check 'grep -q "^wpa_supplicant -B -P $R/var/run/wpa_sta.pid -D nl80211,wext -i sta0 -c $R/tmp/wpa_sta.conf" "$R/calls"' \
    "the supplicant on the station's interface (sta0), never the AP's (wlan0)"
  check '! grep -q "wlan0" "$R/calls"' "  and nothing done to wlan0"
  check 'grep -q "station interface: sta0" "$R/tmp/box.log" && ! grep -qi "example\|hotspot\"" "$R/tmp/box.log"' \
    "the box log names the interface, never the hotspot's name"
  # The configuration, as written before the pass's exit removed it: run again with the keeper kept alive.
  R="$T/b"; unit "$R" "sta0 wlan0" "$HASH"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && [ ! -s "$R/tmp/wifi_link_state" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(ls -l "$R/tmp/wpa_sta.conf" | cut -c1-10)" = "-rw-------" ]' "the supplicant's configuration is 0600"
  check 'grep -qx "	ssid=4578616d706c6520486f7473706f74" "$R/tmp/wpa_sta.conf" && grep -qx "	psk=$HASH" "$R/tmp/wpa_sta.conf"' \
    "  the name in hex, the hashed key as it came"
  check '! grep -q -e "scan_freq" -e "freq_list" -e "initial_freq_list" "$R/tmp/wpa_sta.conf"' "  no AP up: every channel"
  check 'grep -qx "disable_scan_offload=1" "$R/tmp/wpa_sta.conf"' "  the supplicant's own scans, never the driver's scheduled one"
  check 'grep -qx "state=joining" "$R/tmp/wifi_link_state" && grep -qx "iface=sta0" "$R/tmp/wifi_link_state"' "joining, published for ocbmd"
  n=0; while [ "$n" -lt 100 ] && ! grep -qx "seen=0 100" "$R/tmp/wifi_link_state"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 find 2412-2462,5180-5240,5745-5825 $R/etc/ocbm/wifi_link_bssid$" "$R/calls" && [ "$(sed -n 4p "$R/tmp/wifi_link_state")" = "seen=0 100" ]' \
    "the first look (no last channel kept): the channels an AP may use, the kept address's file named; seen=0 as the 4th line"
  check 'grep -q "the hotspot not heard (channels 2412-2462,5180-5240,5745-5825)" "$R/tmp/box.log"' "  said"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 events 0 " "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 events 0 $R/tmp/wifi_sta_misses$" "$R/calls" && [ -s "$R/var/run/wpa_events.pid" ]' \
    "the supplicant's monitor started beside it (its joins into the box log, the unanswered ones counted in /tmp)"
  # Joined on the AP's channel.
  printf 'wpa_state=COMPLETED\nfreq=5180\nbssid=02:11:22:33:44:55\nssid=Example Hotspot\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! { grep -qx "state=joined" "$R/tmp/wifi_link_state" && [ "$(cat "$R/etc/ocbm/wifi_link_channel" 2>/dev/null)" = 36 ]; }; do n=$((n + 1)); sleep 0.1; done
  check 'grep -qx "channel=36" "$R/tmp/wifi_link_state" && [ "$(cat "$R/etc/ocbm/wifi_link_channel")" = 36 ]' \
    "joined on channel 36: published, and the channel kept on flash"
  check '[ "$(cat "$R/etc/ocbm/wifi_link_bssid")" = 02:11:22:33:44:55 ] && [ "$(ls -l "$R/etc/ocbm/wifi_link_bssid" | cut -c1-10)" = "-rw-------" ]' \
    "  and the hotspot's address (STATUS's bssid=), 0600, for the looks while its name is hidden"
  check '! grep -q -e "02:11" -e "Example" "$R/tmp/box.log"' "  neither its address nor its name in the box log"
  check 'grep -q "^udhcpc -i sta0 -b -R -p" "$R/calls"' "  the DHCP client on sta0"
  check '! grep -q "one radio serves both" "$R/tmp/box.log"' "  the same channel as the AP: no mismatch line"
  # The hotspot moves to 149 while no AP runs: published, nothing said (the next AP starts there, ADDENDUM 6).
  printf 'wpa_state=COMPLETED\nfreq=5745\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -qx "channel=149" "$R/tmp/wifi_link_state"; do n=$((n + 1)); sleep 0.1; done
  sleep 0.5
  check 'grep -qx "state=joined" "$R/tmp/wifi_link_state" && ! grep -q "one radio serves both" "$R/tmp/box.log"' \
    "the hotspot on 149 and no AP up: published, nothing said (the next AP starts on 149)"
  # An AP up on its own 36 meanwhile (it came up before the station joined): said plainly, once; the AP not moved.
  : > "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "one radio serves both" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done; sleep 0.4
  check '[ "$(grep -c "on channel 149 and the adapter.s AP on 36: one radio serves both; the AP stays for this session" "$R/tmp/box.log")" = 1 ]' \
    "an AP running on its own 36 beside it: one plain line, the AP left for its session"
  check '! grep -q "M1 does not move" "$R/tmp/box.log"' "  (not the old line: the AP does move, at its next start)"
  # The AP on the station's channel, from its configuration where it followed (radio_ap_up.sh): nothing more said.
  printf 'interface=wlan0\nchannel=149\nhw_mode=a\n' > "$R/tmp/hostapd_session.conf"; sleep 0.8
  check '[ "$(grep -c "one radio serves both" "$R/tmp/box.log")" = 1 ]' "  the AP on 149, where it followed: nothing more said"
  # It leaves the hotspot; the AP up, the session not running yet: no scan at all.
  printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls"' "a CarPlay start on the AP: the supplicant told to stop scanning"
  # The session runs: the AP's channel only, and the supplicant back on. The AP followed to 149: 5745, where the
  # hotspot comes back (it follows the phone's own link to the AP); an AP on hostapd.conf's 36: 5180. In place
  # (SET_NETWORK), never a RECONFIGURE, which would cut a join under way (ADDENDUM 11).
  echo 1 > "$R/tmp/session_healthy"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 reconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 set_network 0 scan_freq 5745" "$R/calls" && grep -q "wpa sta0 set_network 0 freq_list 5745" "$R/calls" && grep -q "wpa sta0 reconnect" "$R/calls"' \
    "the session running: scans and joins on the AP's channel only, 149 where it followed (5745), the supplicant on again"
  check 'grep -qx "	scan_freq=5745" "$R/tmp/wpa_sta.conf" && grep -qx "	freq_list=5745" "$R/tmp/wpa_sta.conf"' \
    "  the configuration file the same, for its next start"
  rm -f "$R/tmp/hostapd_session.conf"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 set_network 0 freq_list 5180" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 set_network 0 freq_list 5180" "$R/calls" && grep -qx "	scan_freq=5180" "$R/tmp/wpa_sta.conf"' \
    "  an AP on hostapd.conf's own channel, 36: its 5180"
  # A minute later: one look over the channels an AP may use.
  looks=$(grep -c "^wpa sta0 find" "$R/calls")
  check '[ "$looks" = 1 ]' "  no look before FIND_EVERY has passed (a session a host holds: its video on the AP's channel)"
  uptime_at "$R" 170
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 find" "$R/calls")" = "$looks" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "^wpa sta0 find" "$R/calls")" = $((looks + 1)) ] && grep "^wpa sta0 find" "$R/calls" | tail -1 | grep -q "find 2412-2462,5180-5240,5745-5825 " && ! grep -q "^wpa sta0 scan" "$R/calls"' \
    "  and a look over the channels an AP may use once FIND_EVERY has passed"
  # The AP gone: every channel again.
  rm -f "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 set_network 0 freq_list 0" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check '! grep -q "scan_freq" "$R/tmp/wpa_sta.conf" && grep -q "wpa sta0 set_network 0 scan_freq 0" "$R/calls" && grep -q "wpa sta0 set_network 0 freq_list 0" "$R/calls"' \
    "no AP: every channel again (scan_freq and freq_list cleared in place)"
  check '! grep -q "reconfigure" "$R/calls"' "  never a RECONFIGURE"
  # A clean stop: its supplicant and DHCP client go, the state and the lock too.
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  check '[ ! -e "$R/var/run/wpa_sta.pid" ] && [ ! -e "$R/var/run/udhcpc_sta.pid" ] && [ ! -e "$R/var/run/wpa_events.pid" ] && [ ! -e "$R/tmp/wifi_link_state" ] && [ ! -d "$R/tmp/.wifi_sta_lock" ]' \
    "SIGTERM: the supplicant, its monitor, the DHCP client, the state and the lock gone"
  check '[ "$(grep -o "\] stopp[a-z]*" "$R/tmp/box.log" | tr "\n" " ")" = "] stopping ] stopped " ]' \
    "  said as it began and once it was done (stopping, then stopped: the station's side gone)"
  check '! grep -q "another control directory" "$R/calls" && ! grep -q "^wpa_cli" "$R/calls"' \
    "  every request through ocbmd wpa to the keeper's control directory; the wpa_cli left beside it never called"

  # A session starting with no AP yet (a host present: M2's Bluetooth paging comes first): no scans until it runs, then
  # every channel (no AP to stay on).
  R="$T/p"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && [ ! -s "$R/tmp/wifi_link_state" ]; do n=$((n + 1)); sleep 0.1; done
  echo 1 > "$R/tmp/host_present"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls"' "a host present and no AP yet (M2's paging): the supplicant told to stop scanning"
  echo 1 > "$R/tmp/session_healthy"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 reconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 reconnect" "$R/calls" && ! grep -q "scan_freq" "$R/tmp/wpa_sta.conf"' "  the session running with no AP: every channel again"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # The hotspot on a radar channel (100, 5500 MHz): no AP may start there, so the AP runs on its own 36 (radio_ap_up.sh).
  # The station stays joined; the state says so with both channels for MGMT_INFO, and the line says so once.
  R="$T/q"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=5500\n' > "$R/wpa_status"; : > "$R/hostapd.running"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "on channel 100 and the adapter.s AP on 36" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check 'grep -qx "state=joined" "$R/tmp/wifi_link_state" && grep -qx "channel=100" "$R/tmp/wifi_link_state" && [ "$(grep -c "on channel 100 and the adapter.s AP on 36" "$R/tmp/box.log")" = 1 ]' \
    "the hotspot on radar channel 100, the AP on its own 36: joined on 100 (beside the AP's 36 for MGMT_INFO), said once"
  check '! grep -q "wpa sta0 disconnect" "$R/calls"' "  joined: no scan held or made"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # ADDENDUM 9, the adapter's own session at power-up (ocbmd's parked mark, a host present, no AP yet), the hotspot's
  # last channel 6 kept: the supplicant's first scan on 6 alone, the first look on 6 heard it, so no second look and no
  # pause: scans and joins on 6 alone before the AP comes. ADDENDUM 11: heard with its name hidden, by its kept address;
  # the join's events come from the supplicant's monitor, not from the look.
  R="$T/m2"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  echo 1 > "$R/tmp/host_present"; : > "$R/tmp/wifi_self_parked"
  printf 'seen 6 -40 hidden\n' > "$R/wpa_find"
  printf '[wifi_sta] [up 100.20] supplicant: authenticating freq=2437\n' > "$R/wpa_events"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -qx "	freq_list=2437" "$R/tmp/wpa_sta.conf" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  # The monitor's lines come from a process of its own: waited for too.
  n=0; while [ "$n" -lt 100 ] && ! grep -q "supplicant: authenticating freq=2437" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "^wpa sta0 find" "$R/calls")" = 1 ] && grep -q "^wpa sta0 find 2437 $R/etc/ocbm/wifi_link_bssid$" "$R/calls" && [ "$(sed -n 4p "$R/tmp/wifi_link_state")" = "seen=6 100" ]' \
    "the first look on the hotspot's last channel (2437) alone heard it: seen=6, no second look"
  check 'grep -q "the hotspot heard on channel 6 (-40 dBm, its name hidden: known by its address)" "$R/tmp/box.log"' \
    "  said: its name hidden, known by its kept address"
  check 'grep -q "supplicant: authenticating freq=2437" "$R/tmp/box.log" && grep -q "^wpa sta0 events 0 " "$R/calls"' \
    "  the join's events in the box log from the supplicant's monitor"
  check 'grep -qx "	scan_freq=2437" "$R/tmp/wpa_sta.conf" && grep -qx "	freq_list=2437" "$R/tmp/wpa_sta.conf" && ! grep -q "wpa sta0 disconnect" "$R/calls"' \
    "  no pause: scans and joins on 6 alone, so the station may join before the AP comes"
  # The AP up on 6 (it followed the look), the phone joining: no scans; the session running: a look at once (no host,
  # the video parked), then every PARKED_FIND (20 s). Heard on 11 twice in a row: elsewhere=11 for ocbmd.
  printf 'interface=wlan0\nchannel=6\nhw_mode=g\n' > "$R/tmp/hostapd_session.conf"; : > "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "CarPlay is starting: no scans until it runs" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls" && grep -q "CarPlay is starting: no scans until it runs" "$R/tmp/box.log"' \
    "the AP up, the phone joining: no scans until the session runs"
  looks=$(grep -c "^wpa sta0 find" "$R/calls"); echo 1 > "$R/tmp/session_healthy"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "a look over the channels an AP may use every 20 s" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check '[ "$(grep -c "^wpa sta0 find" "$R/calls")" = "$looks" ] && grep -q "a look over the channels an AP may use every 20 s" "$R/tmp/box.log"' \
    "  the session running with no host, the AP where the hotspot was heard (6): no look at once (it joins there)"
  printf 'seen 11 -50\n' > "$R/wpa_find"; uptime_at "$R" 121
  n=0; while [ "$n" -lt 100 ] && ! { grep -q "heard on channel 11" "$R/tmp/box.log" && [ "$(cat "$R/etc/ocbm/wifi_link_channel")" = 11 ]; }; do n=$((n + 1)); sleep 0.1; done
  sleep 0.5
  check '! grep -q "^elsewhere=" "$R/tmp/wifi_link_state" && grep -q "the hotspot heard on channel 11 (-50 dBm)" "$R/tmp/box.log"' \
    "  heard on 11 once: said, nothing for ocbmd yet"
  check '[ "$(cat "$R/etc/ocbm/wifi_link_channel")" = 11 ]' "  and kept as the hotspot's last channel"
  uptime_at "$R" 142
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^elsewhere=" "$R/tmp/wifi_link_state"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -qx "elsewhere=11 142" "$R/tmp/wifi_link_state" && grep -q "heard on channel 11 twice and the AP runs on 6: no join while" "$R/tmp/box.log"' \
    "  heard on 11 twice in a row, the AP on 6: elsewhere=11 for ocbmd, and why"
  printf 'seen 6 -40\n' > "$R/wpa_find"; uptime_at "$R" 163
  n=0; while [ "$n" -lt 100 ] && grep -q "^elsewhere=" "$R/tmp/wifi_link_state"; do n=$((n + 1)); sleep 0.1; done
  check '! grep -q "^elsewhere=" "$R/tmp/wifi_link_state"' "  heard on the AP's channel again: elsewhere= gone"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # No session, the hotspot's last channel 6 kept, nothing heard: the supplicant's first scan on 2437 alone
  # (initial_freq_list), the first look on 2437, then over the channels an AP may use; every channel after that.
  R="$T/ini"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -qx "seen=0 100" "$R/tmp/wifi_link_state" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -qx "initial_freq_list=2437" "$R/tmp/wpa_sta.conf" && ! grep -q -e "scan_freq" -e "	freq_list" "$R/tmp/wpa_sta.conf"' \
    "the supplicant's first scan on the hotspot's last channel alone (initial_freq_list=2437), every channel after"
  check '[ "$(grep "^wpa sta0 find" "$R/calls" | cut -d" " -f4 | tr "\n" "|")" = "2437|2412-2462,5180-5240,5745-5825|" ]' \
    "  the first look: its last channel, then the channels an AP may use"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # The adapter's own session, the first look heard nothing (the hotspot off): paused while the phone joins the AP on
  # the last channel; the session running: a look at once (the hotspot may have come on elsewhere meanwhile).
  R="$T/off"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  echo 1 > "$R/tmp/host_present"; : > "$R/tmp/wifi_self_parked"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls" && grep -qx "seen=0 100" "$R/tmp/wifi_link_state"' \
    "the adapter's own session, the hotspot not heard at the first look: no scans while it starts"
  printf 'interface=wlan0\nchannel=6\nhw_mode=g\n' > "$R/tmp/hostapd_session.conf"; : > "$R/hostapd.running"
  looks=$(grep -c "^wpa sta0 find" "$R/calls"); echo 1 > "$R/tmp/session_healthy"
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 find" "$R/calls")" = "$looks" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "^wpa sta0 find" "$R/calls")" = $((looks + 1)) ] && grep "^wpa sta0 find" "$R/calls" | tail -1 | grep -q "find 2412-2462,5180-5240,5745-5825 "' \
    "  the session running on the last channel, nothing heard there: a look at once"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # A USB host's start (a host present, no parked mark), the last channel kept: no look before or during its start.
  R="$T/usb"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  echo 1 > "$R/tmp/host_present"; printf 'seen 6 -40\n' > "$R/wpa_find"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check 'grep -q "wpa sta0 disconnect" "$R/calls" && ! grep -q "^wpa sta0 find" "$R/calls"' \
    "a USB host's start: no look, no scan until it runs, as before"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # The truck's 29 Nov boot (30 Nov 2026): a USB host's start, the station joined between the pass's read of the
  # supplicant (scanning) and its pause; the pause's DISCONNECT would cut that join (8.31 joined, 8.45 cut there).
  R="$T/usbj"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  printf 'wpa_state=COMPLETED\nfreq=2437\n' > "$R/wpa_status_then"; echo 1 > "$R/tmp/host_present"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "sta0 joined the hotspot on channel 6" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "sta0 joined the hotspot on channel 6" "$R/tmp/box.log" && ! grep -q "wpa sta0 disconnect" "$R/calls"' \
    "a USB host's start, joined between the pass's read and its pause: no DISCONNECT over it, the join kept (f8cb584: cut)"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  R="$T/usba"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=AUTHENTICATING\n' > "$R/wpa_status"; echo 1 > "$R/tmp/host_present"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "CarPlay is starting" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check '! grep -q "wpa sta0 disconnect" "$R/calls"' "  a join under way at the pass's read: no DISCONNECT over it either (before, the adapter's own session's only)"
  printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls"' "  the join over (not joined): the pause, as before"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # 30 Nov 2026: the AP up on its own 36 for a host's session, no phone handed its configuration (no btd claim), the
  # hotspot heard on 6 at two looks in a row: the AP moves to 6 (the seam's wifi_ap_restart, once an AP start), said.
  # A phone handed it: never moved under its session, no join while they differ. The adapter's own session: ocbmd's.
  for mv in none phone parked; do
    R="$T/mv$mv"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; printf 'seen 6 -40\n' > "$R/wpa_find"
    : > "$R/hostapd.running"; echo 1 > "$R/tmp/host_present"; echo 1 > "$R/tmp/session_healthy"
    case $mv in phone) echo wireless > "$R/tmp/carplay_transport" ;; parked) : > "$R/tmp/wifi_self_parked" ;; esac
    env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
      "$sh" "$KEEPER" >/dev/null 2>&1 &
    BG=$!
    n=0; while [ "$n" -lt 100 ] && ! grep -q "the hotspot heard on channel 6" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
    uptime_at "$R" 161
    n=0; while [ "$n" -lt 100 ] && ! grep -q "heard on channel 6 twice" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
    sleep 0.6
    case $mv in
      none)
        check 'grep -q "the hotspot heard on channel 6 twice and the AP runs on 36, no phone handed its configuration: the AP moves to 6 (one radio)" "$R/tmp/box.log" && [ "$(grep -c "^radio_hal wifi_ap_restart" "$R/calls")" = 1 ]' \
          "the AP on its own 36, no phone handed its configuration, the hotspot heard on 6 twice: the AP moves to 6 (f8cb584: never)"
        uptime_at "$R" 222
        n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 find" "$R/calls")" -lt 3 ]; do n=$((n + 1)); sleep 0.1; done
        sleep 0.6
        check '[ "$(grep -c "^radio_hal wifi_ap_restart" "$R/calls")" = 1 ]' "  once an AP start (a third look asks nothing more)" ;;
      phone)
        check 'grep -q "the hotspot heard on channel 6 twice and the AP runs on 36: no join while they differ (one radio)" "$R/tmp/box.log" && ! grep -q "wifi_ap_restart" "$R/calls"' \
          "  a phone handed its configuration (a CarPlay session on it): never moved under it, no join while they differ" ;;
      parked)
        check 'grep -q "no join while they differ" "$R/tmp/box.log" && grep -qx "elsewhere=6 161" "$R/tmp/wifi_link_state" && ! grep -q "wifi_ap_restart" "$R/calls"' \
          "  the adapter's own session: elsewhere= for ocbmd, which restarts that session; the keeper moves nothing" ;;
    esac
    kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  done

  # ADDENDUM 11: heard while the supplicant holds the hotspot back after failed joins (TEMP-DISABLED): SELECT_NETWORK,
  # so it tries again at once; said once in 5 minutes. Not heard, or not held back: nothing.
  R="$T/td"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; printf 'seen 6 -40\n' > "$R/wpa_find"
  printf 'network id / ssid / bssid / flags\n0\tExample Hotspot\tany\t[TEMP-DISABLED]\n' > "$R/wpa_networks"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 select_network 0" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 select_network 0" "$R/calls" && grep -q "held it back after failed joins: it tries again now" "$R/tmp/box.log"' \
    "heard while held back after failed joins (TEMP-DISABLED): SELECT_NETWORK, said"
  uptime_at "$R" 131
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "wpa sta0 select_network 0" "$R/calls")" -lt 2 ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "wpa sta0 select_network 0" "$R/calls")" = 2 ] && [ "$(grep -c "held it back" "$R/tmp/box.log")" = 1 ]' \
    "  again at the next look, said once in 5 minutes"
  printf 'network id / ssid / bssid / flags\n0\tExample Hotspot\tany\t\n' > "$R/wpa_networks"; uptime_at "$R" 162
  # The third look's own read of the networks (not merely its find) before the files change for the fourth: the flake
  # of ADDENDUM 12 was this look reading the fourth's TEMP-DISABLED.
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 list_networks" "$R/calls")" -lt 3 ]; do n=$((n + 1)); sleep 0.1; done
  sleep 0.3
  printf 'seen 0\n' > "$R/wpa_find"; printf 'network id / ssid / bssid / flags\n0\tx\tany\t[TEMP-DISABLED]\n' > "$R/wpa_networks"
  uptime_at "$R" 193
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 find" "$R/calls")" -lt 4 ]; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check '[ "$(grep -c "wpa sta0 select_network 0" "$R/calls")" = 2 ]' "  not held back, or not heard: no SELECT_NETWORK"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # A join of the adapter's own session under way when its CarPlay start pauses the station: it finishes first (a
  # DISCONNECT would cut it); once it has ended, the pause.
  R="$T/pj"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=AUTHENTICATING\n' > "$R/wpa_status"
  echo 1 > "$R/tmp/host_present"; : > "$R/tmp/wifi_self_parked"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "CarPlay is starting" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check '! grep -q "wpa sta0 disconnect" "$R/calls"' "the adapter's own session starting, a join under way: no DISCONNECT over it"
  printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "wpa sta0 disconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "wpa sta0 disconnect" "$R/calls"' "  the join over (not joined): the pause"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # The supplicant's restart after 300 s not joined waits for a join under way; then it restarts. (Its first look is
  # waited for: the first search says no "looking for the hotspot", a wait for which ran out its 10 s until round 3b.)
  R="$T/rs"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 find" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  printf 'wpa_state=AUTHENTICATING\n' > "$R/wpa_status"; sleep 0.5; uptime_at "$R" 401; sleep 0.8
  check '! grep -q "not joined for 300 s" "$R/tmp/box.log"' "300 s not joined, a join under way: no restart over it"
  printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "not joined for 300 s" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "not joined for 300 s: the supplicant starts afresh" "$R/tmp/box.log"' "  the join over: the restart"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # Round 3b, the 28 Nov bench: a keeper started at a set-up while the AP raised before it still ran on sta0 waited 22
  # min for it to go. The first pass after its supplicant's start took that wait for 300 s not joined and restarted
  # the supplicant over the join its first look had just seen made, and the 30 s between starts held the next one
  # ("did not start, or did not stay"). The restart's clock starts with the supplicant; a join made in the look stays.
  R="$T/b3"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  printf 'interface=sta0\nchannel=6\nhw_mode=g\n' > "$R/etc/hostapd.conf"; : > "$R/hostapd.running"
  printf 'seen 6 -31\n' > "$R/wpa_find"; printf 'wpa_state=COMPLETED\nfreq=2437\n' > "$R/wpa_find_joins"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "the AP runs on sta0" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  uptime_at "$R" 1448; sleep 0.6; rm -f "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "sta0 joined the hotspot" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check 'grep -q "the AP runs on sta0" "$R/tmp/box.log" && grep -q "sta0 joined the hotspot on channel 6" "$R/tmp/box.log" && [ "$(grep -c "^wpa_supplicant" "$R/calls")" = 1 ]' \
    "the AP on sta0 gone 22 min after the keeper's start, joined during the first look: kept (one supplicant start)"
  check 'grep -q "the hotspot heard on channel 6 (-31 dBm)" "$R/tmp/box.log" && ! grep -q -e "not joined for 300 s" -e "did not start" "$R/tmp/box.log" && ! grep -q "^wpa sta0 disconnect" "$R/calls"' \
    "  no restart, no pause, no failed start said over it"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # The same wait, the join seconds after the start's first passes (not in the look): no restart at those either.
  R="$T/b3s"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  printf 'interface=sta0\nchannel=6\nhw_mode=g\n' > "$R/etc/hostapd.conf"; : > "$R/hostapd.running"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "the AP runs on sta0" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  uptime_at "$R" 1448; sleep 0.6; rm -f "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 find" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.8
  check '! grep -q "not joined for 300 s" "$R/tmp/box.log" && [ "$(grep -c "^wpa_supplicant" "$R/calls")" = 1 ]' \
    "  the join not made yet at the start's first passes: no restart there"
  printf 'wpa_state=COMPLETED\nfreq=2437\n' > "$R/wpa_status"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "sta0 joined the hotspot on channel 6" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "sta0 joined the hotspot on channel 6" "$R/tmp/box.log" && [ "$(grep -c "^wpa_supplicant" "$R/calls")" = 1 ]' \
    "  and the join seconds later kept"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # The clock counts only time the supplicant is free to join: a pause (here the guard's, 3 unanswered authentications
  # while the AP runs) starts it again at its end.
  R="$T/rp"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 find" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  uptime_at "$R" 300; sleep 0.6
  echo 1 > "$R/tmp/session_healthy"; echo 3 > "$R/tmp/wifi_sta_misses"; : > "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 disconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  uptime_at "$R" 600; sleep 0.6; rm -f "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 reconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check 'grep -q "^wpa sta0 reconnect" "$R/calls" && ! grep -q "not joined for 300 s" "$R/tmp/box.log"' \
    "500 s not joined, the last 300 held still (the guard while the AP ran): no restart at the pause's end"
  uptime_at "$R" 899; sleep 0.8
  check '! grep -q "not joined for 300 s" "$R/tmp/box.log"' "  299 s free to join since: none yet"
  uptime_at "$R" 901
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa_supplicant" "$R/calls")" -lt 2 ]; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "not joined for 300 s: the supplicant starts afresh" "$R/tmp/box.log" && [ "$(grep -c "starting the supplicant on sta0" "$R/tmp/box.log")" = 2 ] && ! grep -q "did not start" "$R/tmp/box.log"' \
    "  300 s: the restart, the new supplicant at once, said as a start"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # A stop of the keeper's own never waits out the 30 s between starts: the station's interface gone and back (a
  # driver load) 10 s after the start: the supplicant again at once, said as a start (before: "did not start").
  R="$T/ig"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 find" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  uptime_at "$R" 110; rm -rf "$R/sys/class/net/sta0"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "sta0 is gone" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  mkdir -p "$R/sys/class/net/sta0/wireless"
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa_supplicant" "$R/calls")" -lt 2 ]; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check '[ "$(grep -c "^wpa_supplicant" "$R/calls")" = 2 ] && [ "$(grep -c "starting the supplicant on sta0" "$R/tmp/box.log")" = 2 ] && ! grep -q "did not start" "$R/tmp/box.log"' \
    "the station's interface gone and back 10 s after the start: the supplicant again at once, said as a start"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # ADDENDUM 13: hostapd starting, the station held still by the AP layer (radio_ap_up.sh's mark, its live pid): no look,
  # no scan, no join, and nothing of the keeper's own; once the start is over, the start's rules put it back.
  R="$T/hold"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=DISCONNECTED\n' > "$R/wpa_status"; echo 6 > "$R/etc/ocbm/wifi_link_channel"
  echo 1 > "$R/tmp/host_present"; : > "$R/tmp/wifi_self_parked"; printf 'seen 6 -40\n' > "$R/wpa_find"
  sh -c 'while :; do sleep 0.2; done' </dev/null >/dev/null 2>&1 & HOLDER=$!; echo "$HOLDER" > "$R/tmp/.radio_ap_start"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "the AP is starting: no scans and no joins until it is up" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.6
  check 'grep -q "the AP is starting: no scans and no joins until it is up" "$R/tmp/box.log" && ! grep -q -e "^wpa sta0 find" -e "^wpa sta0 reconnect" -e "^wpa sta0 disconnect" "$R/calls"' \
    "hostapd starting (the AP layer's mark, its pid alive): no look, no scan, no join, and no request of the keeper's own"
  : > "$R/hostapd.running"; kill "$HOLDER" 2>/dev/null; wait "$HOLDER" 2>/dev/null
  n=0; while [ "$n" -lt 100 ] && ! grep -q "CarPlay is starting" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check 'grep -q "CarPlay is starting" "$R/tmp/box.log" && ! grep -q -e "^wpa sta0 reconnect" -e "^wpa sta0 disconnect" "$R/calls" && [ ! -e "$R/tmp/.radio_ap_start" ]' \
    "  the start over (its pid gone), the AP up: its pause taken over as the keeper's own (and its mark), held on"
  echo 1 > "$R/tmp/session_healthy"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 reconnect" "$R/calls"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 reconnect" "$R/calls"' "  the session running: the station on again"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # A start that ended between two passes, with no AP up (hostapd refused, say): taken over all the same, and the
  # station on again at once (the AP layer's DISCONNECT is never left standing).
  R="$T/hold2"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=DISCONNECTED\n' > "$R/wpa_status"; printf 'seen 6 -40\n' > "$R/wpa_find"
  echo "$(sh -c 'echo $$')" > "$R/tmp/.radio_ap_start"; keep "$R" "$sh"
  check '! grep -q "the AP is starting" "$R/tmp/box.log" && grep -q "^wpa sta0 find" "$R/calls" && grep -q "^wpa sta0 reconnect" "$R/calls" && [ ! -e "$R/tmp/.radio_ap_start" ]' \
    "  a mark whose start has ended, no AP: taken over (the mark gone), the first look, the station on again"

  # ADDENDUM 13's guard (its radio reset disproven by ADDENDUM 15; the guard stays the owner's). The monitor counts
  # them (/tmp/wifi_sta_misses); at 3 no join is tried while the AP runs; the AP gone, the station is on again. Round
  # 1's bench switch for the count (sta_miss_guard) is gone (28 Nov 2026): its file changes nothing.
  R="$T/mg"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  : > "$R/hostapd.running"; echo 1 > "$R/tmp/session_healthy"; echo 3 > "$R/tmp/wifi_sta_misses"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "3 authentications in a row unanswered" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 disconnect" "$R/calls" && grep -q "3 authentications in a row unanswered: no joins while the AP runs$" "$R/tmp/box.log"' \
    "3 unanswered authentications in a row, the AP up: no joins while it runs, and why"
  echo 0 > "$R/tmp/wifi_sta_misses"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "scans and joins on the AP.s channel 36 only" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 reconnect" "$R/calls" && grep -q "scans and joins on the AP.s channel 36 only" "$R/tmp/box.log"' \
    "  one answered since (the count 0): on again, on the AP's channel"
  echo off > "$R/tmp/bench_sta_miss_guard"; echo 4 > "$R/tmp/wifi_sta_misses"
  n=0; while [ "$n" -lt 100 ] && [ "$(grep -c "^wpa sta0 disconnect" "$R/calls")" -lt 2 ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "^wpa sta0 disconnect" "$R/calls")" = 2 ]' "  4 in a row: the hold again (round 1's sta_miss_guard off is read by nothing)"
  rm -f "$R/hostapd.running"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "scans every channel (no AP up)" "$R/tmp/box.log"; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(grep -c "^wpa sta0 reconnect" "$R/calls")" = 2 ] && grep -q "scans every channel (no AP up)" "$R/tmp/box.log"' \
    "  the AP gone: on again, every channel (a reset then drops no phone of the AP's)"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # ADDENDUM 29 (28 Nov 2026): before each supplicant start, `ocbmd edmac` turns the radio firmware's 2.4 GHz energy
  # detect off through the station's interface (up by then), NXP's moal driver only (/proc/mwlan), its line in the box
  # log; with another driver nothing is run. Round 1's bench switch sta_drvdbg is gone: its file changes nothing.
  R="$T/ed"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"
  mkdir -p "$R/proc/mwlan/adapter0/sta0"; : > "$R/proc/mwlan/adapter0/sta0/debug"; : > "$R/tmp/bench_sta_drvdbg"
  keep "$R" "$sh"
  seq_of() { grep -e "^ifconfig sta0 0.0.0.0 up$" -e "^edmac " -e "^wpa_supplicant " "$R/calls" | sed 's/ .*//' | tr '\n' ' '; }
  check '[ "$(seq_of)" = "ifconfig edmac wpa_supplicant " ] && grep -qx "edmac sta0" "$R/calls"' \
    "the station's interface up, ocbmd edmac through it, then the supplicant: in that order"
  check 'grep -q "^\[wifi_sta\] \[up [0-9.]*\] 2.4 GHz fix: sta0: energy detect off (EDMAC_CFG 0x0130, all fields 0): firmware result 0 (ok)" "$R/tmp/box.log"' \
    "  its line in the box log"
  check '[ ! -s "$R/proc/mwlan/adapter0/sta0/debug" ] && ! grep -q "sta_drvdbg" "$R/tmp/box.log"' "  round 1's sta_drvdbg file: read by nothing"
  R="$T/ed2"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; keep "$R" "$sh"
  check '! grep -q "^edmac" "$R/calls" && grep -q "^wpa_supplicant " "$R/calls"' "no /proc/mwlan (not NXP's moal driver): no ocbmd edmac, the supplicant as before"

  # The station's own address against its last start's (whether the phone sees the same device), never logged.
  R="$T/sa"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\naddress=02:aa:bb:cc:dd:01\n' > "$R/wpa_status"
  keep "$R" "$sh"
  check '[ "$(cat "$R/etc/ocbm/wifi_link_sta")" = 02:aa:bb:cc:dd:01 ] && ! grep -q "own address" "$R/tmp/box.log"' \
    "the station's own address kept at its first start, nothing said"
  : > "$R/tmp/box.log"; keep "$R" "$sh"
  check 'grep -q "the station.s own address: the one it had at its last start" "$R/tmp/box.log"' "  the same at the next start: said"
  printf 'wpa_state=SCANNING\naddress=02:aa:bb:cc:dd:02\n' > "$R/wpa_status"; : > "$R/tmp/box.log"; keep "$R" "$sh"
  check 'grep -q "the station.s own address: new since its last start" "$R/tmp/box.log" && [ "$(cat "$R/etc/ocbm/wifi_link_sta")" = 02:aa:bb:cc:dd:02 ]' \
    "  another one: said (a new device to the phone), the new one kept"
  check '! grep -q "02:aa" "$R/tmp/box.log"' "  never the address itself"

  # 451eecb's start (25 Nov bench): the daemon's socket is there before its pid file. A start is not taken for a failure
  # while the pid file is still to come, and the first look follows (before 451eecb: "did not start", no look).
  R="$T/pf"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; ln -sf "$S/wpa_late" "$R/usr/sbin/ocbm-wpa_supplicant"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^wpa sta0 find" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa sta0 find" "$R/calls" && ! grep -q "did not start" "$R/tmp/box.log"' \
    "the supplicant's socket before its pid file: its start waited for, the first look taken"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # The seam's wlan lock held (the boot preload loading the driver), no interface yet: looked for every 0.2 s, the verb
  # not called behind the lock; called once the lock is gone.
  R="$T/lk"; unit "$R" "" "$HASH"; mkdir -p "$R/tmp/.radio_lock_wlan"; echo $$ > "$R/tmp/.radio_lock_wlan/pid"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!; sleep 1
  check '! grep -q "^radio_hal wifi_sta_up" "$R/calls" 2>/dev/null' "the wlan lock held (a driver load under way): the seam's verb not called behind it"
  rm -rf "$R/tmp/.radio_lock_wlan"
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^radio_hal wifi_sta_up" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^radio_hal wifi_sta_up" "$R/calls"' "  the lock gone: called"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""

  # Back-offs: what cannot change before the next boot, or for a while, is asked for and said once.
  R="$T/c"; unit "$R" "sta0" "$HASH"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.1 WIFI_STA_HAL="$S/hal3.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!; n=0; while [ "$n" -lt 100 ] && ! grep -q "no station interface on this unit" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 1.2; kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  check '[ "$(grep -c "^radio_hal wifi_sta_up" "$R/calls")" = 1 ] && [ "$(grep -c "no station interface on this unit" "$R/tmp/box.log")" = 1 ] && ! grep -q "^wpa_supplicant" "$R/calls"' \
    "no station on this unit (the seam's 3): asked once, said once, no supplicant"
  R="$T/c1"; unit "$R" "sta0" "$HASH"; echo 1 > "$R/tmp/.radio_one_iface"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.1 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!; n=0; while [ "$n" -lt 100 ] && ! grep -qx "state=unsupported" "$R/tmp/wifi_link_state" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -qx "state=unsupported" "$R/tmp/wifi_link_state" && [ ! -e "$R/calls" ]' \
    "  the seam's one-interface mark: not even asked, and state=unsupported for ocbmd"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  R="$T/c2"; unit "$R" "sta0 wlan0" "$HASH"; ln -sf "$S/wpa_fail" "$R/usr/sbin/ocbm-wpa_supplicant"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.1 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!; n=0; while [ "$n" -lt 100 ] && ! grep -q "did not start" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 1.2; kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  check '[ "$(grep -c "^wpa_supplicant" "$R/calls")" = 1 ] && [ "$(grep -c "did not start" "$R/tmp/box.log")" = 1 ]' \
    "a supplicant that does not start: tried again only 30 s later, said once"

  # Waits.
  R="$T/d"; unit "$R" "sta0 wlan0" "$HASH"; rm -f "$R/usr/sbin/ocbm-wpa_supplicant"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!; n=0; while [ "$n" -lt 100 ] && [ ! -s "$R/tmp/wifi_link_state" ]; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "no wpa_supplicant" "$R/tmp/box.log" && [ ! -e "$R/calls" ]' "no supplicant anywhere: it waits, starting nothing"
  check '[ "$(sed -n 4p "$R/tmp/wifi_link_state" 2>/dev/null)" = "seen=0 100" ]' "  and says no look will come (seen=0): no AP start waits for one"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  R="$T/e"; unit "$R" "sta0 wlan0" "$HASH"; rm -f "$R/usr/sbin/ocbm-wpa_supplicant" "$R/usr/sbin/ocbm-wpa_cli"
  mkdir -p "$R/tmp/bin"; ln -s "$S/wpa_supplicant" "$R/tmp/bin/wpa_supplicant"; keep "$R" "$sh"
  check 'grep -q "supplicant: $R/tmp/bin/wpa_supplicant" "$R/tmp/box.log"' "a bench copy in /tmp/bin is taken, no wpa_cli beside it"
  R="$T/f"; unit "$R" "sta0 wlan0" "$HASH"; printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"; : > "$R/hostapd.running"
  keep "$R" "$sh"
  check 'grep -q "the AP runs on sta0" "$R/tmp/box.log" && ! grep -q "^wpa_supplicant" "$R/calls" 2>/dev/null' \
    "an AP still on the station's interface: the station waits"
  R="$T/g"; unit "$R" "" "$HASH"; keep "$R" "$sh"
  check 'grep -q "^radio_hal wifi_sta_up" "$R/calls"' "no wireless interface: the seam's wifi_sta_up loads the driver"
  R="$T/h"; unit "$R" "sta0 wlan0" ""; sed -i.x '/^ssid_hex=/d' "$R/etc/ocbm/wifi_link"; keep "$R" "$sh"
  check 'grep -q "no hotspot in" "$R/tmp/box.log" && [ ! -e "$R/calls" ]' "no hotspot set up: nothing to keep"
  # The other key forms, written before the pass ended.
  for form in passphrase open; do
    R="$T/k$form"; case $form in passphrase) unit "$R" "sta0 wlan0" "a good passphrase" ;; open) unit "$R" "sta0 wlan0" "" ;; esac
    env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
      "$sh" "$KEEPER" >/dev/null 2>&1 &
    BG=$!
    n=0; while [ "$n" -lt 100 ] && [ ! -s "$R/tmp/wifi_link_state" ]; do n=$((n + 1)); sleep 0.1; done
    case $form in
      passphrase) check 'grep -qx "	psk=\"a good passphrase\"" "$R/tmp/wpa_sta.conf"' "a passphrase goes in quoted" ;;
      open) check 'grep -qx "	key_mgmt=NONE" "$R/tmp/wpa_sta.conf"' "no key: an open network" ;;
    esac
    kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  done
  # A second keeper while one runs: it leaves at once.
  R="$T/l"; unit "$R" "sta0 wlan0" "$HASH"; mkdir -p "$R/tmp/.wifi_sta_lock"; echo $$ > "$R/tmp/.wifi_sta_lock/pid"
  check '[ "$(env WIFI_STA_ROOT="$R" WIFI_STA_ONCE=1 "$sh" "$KEEPER" 2>&1)" = "[wifi_sta] already running (pid $$)" ]' "one keeper at a time"
  # 30 Nov 2026 (ad0be08): a new hotspot set up while the keeper ran; ocbmd's restart SIGTERMed it, waited 3 s and
  # started the next one, which found it still stopping, said "already running" and left: no keeper after that. One
  # stopping (its lock's mark: its trap's, or ocbmd's) is waited for, starting nothing, then this one takes the lock.
  R="$T/sw"; unit "$R" "sta0 wlan0" "$HASH"
  sh -c 'trap "exit 0" TERM; while :; do sleep 0.1; done' </dev/null >/dev/null 2>&1 & OLD=$!
  mkdir -p "$R/tmp/.wifi_sta_lock"; echo "$OLD" > "$R/tmp/.wifi_sta_lock/pid"; echo "$OLD" > "$R/tmp/.wifi_sta_lock/stopping"
  keep "$R" "$sh" & NK=$!
  n=0; while [ "$n" -lt 50 ] && ! grep -q "is stopping: this one starts" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check 'grep -q "(pid $OLD) is stopping: this one starts once it has ended" "$R/tmp/box.log" && ! grep -q "^wpa_supplicant" "$R/calls" 2>/dev/null' \
    "a keeper stopping (its lock's mark): the next one waits for it and starts nothing (ad0be08: left as already running)"
  kill "$OLD"; wait "$OLD" 2>/dev/null; rm -rf "$R/tmp/.wifi_sta_lock"
  wait "$NK"
  check 'grep -q "^wpa_supplicant " "$R/calls"' "  once it has gone: this one takes the lock and starts its supplicant"
  # A stale lock: its pid now another process's, or a zombie's (/proc's command line: something else, or empty): taken
  # over, and that process left alone (ad0be08: "already running", for a pid that was no keeper's).
  for kind in other zombie; do
    R="$T/st$kind"; unit "$R" "sta0 wlan0" "$HASH"
    sh -c 'while :; do sleep 0.1; done' </dev/null >/dev/null 2>&1 & OP=$!
    mkdir -p "$R/tmp/.wifi_sta_lock" "$R/proc/$OP"; echo "$OP" > "$R/tmp/.wifi_sta_lock/pid"
    case $kind in other) echo "sleep 0.1" ;; zombie) : ;; esac > "$R/proc/$OP/cmdline"
    keep "$R" "$sh"
    check 'grep -q "^wpa_supplicant " "$R/calls" && kill -0 "$OP" 2>/dev/null' \
      "a lock whose pid is $( [ $kind = other ] && echo "another process's now" || echo "a zombie's" ): taken over, that process left alone"
    kill "$OP"; wait "$OP" 2>/dev/null
  done
  # A lock whose pid is a running keeper's by its /proc command line as the kernel writes it (NUL-separated, argv[0]
  # sh, as ocbm_boot.sh and ocbmd start it): left to it (1 Dec 2026: BusyBox's grep -F read argv[0] alone, and took it).
  R="$T/stk"; unit "$R" "sta0 wlan0" "$HASH"
  sh -c 'while :; do sleep 0.1; done' </dev/null >/dev/null 2>&1 & OP=$!
  mkdir -p "$R/tmp/.wifi_sta_lock" "$R/proc/$OP"; echo "$OP" > "$R/tmp/.wifi_sta_lock/pid"
  printf 'sh\000/script/wifi_sta.sh\000' > "$R/proc/$OP/cmdline"
  check '[ "$(env WIFI_STA_ROOT="$R" WIFI_STA_ONCE=1 OCBM_TEST_PATH="${OCBM_TEST_PATH:-}" "$sh" "$KEEPER" 2>&1)" = "[wifi_sta] already running (pid $OP)" ] && [ ! -e "$R/calls" ]' \
    "a lock whose pid is a keeper's by its NUL-separated command line (argv[0] sh): already running, left to it"
  kill "$OP"; wait "$OP" 2>/dev/null
  # The bench's whole sequence: a keeper on one hotspot, its supplicant 1.5 s to go; the link replaced, then ocbmd's
  # restart as it runs now (the lock marked, SIGTERM), the next keeper started at once, before the first is gone. One
  # keeper at the end, the next one, on the new hotspot; none left as running.
  R="$T/rl"; unit "$R" "sta0 wlan0" "$HASH"; ln -sf "$S/wpa_slow" "$R/usr/sbin/ocbm-wpa_supplicant"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  K1=$!
  n=0; while [ "$n" -lt 100 ] && [ ! -s "$R/tmp/wifi_link_state" ]; do n=$((n + 1)); sleep 0.1; done
  printf 'key=%s\nssid_hex=4e657720486f7473706f74\npsk=%s\n' "$(printf '22%.0s' $(seq 32))" "$HASH" > "$R/etc/ocbm/wifi_link"
  echo "$K1" > "$R/tmp/.wifi_sta_lock/stopping"; kill "$K1"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >"$R/out" 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -qx "	ssid=4e657720486f7473706f74" "$R/tmp/wpa_sta.conf" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  wait "$K1" 2>/dev/null
  check '! kill -0 "$K1" 2>/dev/null && [ "$(cat "$R/tmp/.wifi_sta_lock/pid" 2>/dev/null)" = "$BG" ] && kill -0 "$BG" 2>/dev/null && grep -qx "	ssid=4e657720486f7473706f74" "$R/tmp/wpa_sta.conf"' \
    "a hotspot replaced while the keeper ran (its supplicant slow to go): the first gone, the next keeping the new one"
  check '! grep -q "already running" "$R/out" && [ "$(grep -c "^wpa_supplicant -B" "$R/calls")" = 2 ]' \
    "  none left as running; one supplicant start each"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # The seam's own scan on sta0 (radio_hal.sh wifi_scan, begun before the hotspot was set up: its supplicant's control
  # directory there): no supplicant of the keeper's beside it; the scan over, the keeper's starts.
  R="$T/ss"; unit "$R" "sta0 wlan0" "$HASH"; mkdir -p "$R/var/run/wpa_scan"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 50 ] && ! grep -q "the seam's own scan runs on sta0" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  sleep 0.4
  check 'grep -q "the seam.s own scan runs on sta0: the supplicant starts once it is over" "$R/tmp/box.log" && ! grep -q "^wpa_supplicant" "$R/calls" 2>/dev/null' \
    "the seam's own scan on sta0 (its control directory): no supplicant of the keeper's beside it"
  rm -rf "$R/var/run/wpa_scan"
  n=0; while [ "$n" -lt 50 ] && ! grep -q "^wpa_supplicant" "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check 'grep -q "^wpa_supplicant " "$R/calls"' "  the scan over (its directory gone): the keeper's starts"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  # 1 Dec 2026, the bench's link removal: ocbmd's SIGTERM came half a second after it and acted only once the keeper's
  # step under way ended, and the station still held the radio when the next AP started. The keeper stops by itself at
  # its next pass once its hotspot is no longer the one stored, as on a SIGTERM, and starts nothing again for it.
  R="$T/gone"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=2412\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^udhcpc " "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  rm -f "$R/etc/ocbm/wifi_link"
  n=0; while [ "$n" -lt 50 ] && kill -0 "$BG" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check '! kill -0 "$BG" 2>/dev/null && grep -q "the hotspot set up is no longer the one in $R/etc/ocbm/wifi_link (the link removed or changed): stopping" "$R/tmp/box.log" && grep -q "\] stopped: its supplicant" "$R/tmp/box.log"' \
    "the link removed while the keeper runs: it stops by itself at its next pass, said as a stop"
  check '[ ! -e "$R/var/run/wpa_sta.pid" ] && [ ! -e "$R/var/run/udhcpc_sta.pid" ] && [ ! -d "$R/tmp/.wifi_sta_lock" ] && [ ! -e "$R/tmp/wifi_link_state" ] && [ "$(grep -c "^wpa_supplicant -B" "$R/calls")" = 1 ] && [ "$(grep -c "^udhcpc " "$R/calls")" = 1 ]' \
    "  its supplicant, DHCP client, lock and state gone; neither started again"
  check 'grep -qx "ifconfig sta0 0.0.0.0" "$R/calls"' "  its DHCP client alive at its stop: the interface's address cleared with it"
  kill "$BG" 2>/dev/null; wait "$BG" 2>/dev/null; BG=""   # gone by itself above; never a hang if not
  R="$T/gone2"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=2412\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^udhcpc " "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  printf 'key=%s\nssid_hex=4e657720486f7473706f74\npsk=%s\n' "$(printf '22%.0s' $(seq 32))" "$HASH" > "$R/etc/ocbm/wifi_link"
  n=0; while [ "$n" -lt 50 ] && kill -0 "$BG" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check '! kill -0 "$BG" 2>/dev/null && grep -q "(the link removed or changed): stopping" "$R/tmp/box.log" && [ "$(grep -c "^wpa_supplicant -B" "$R/calls")" = 1 ]' \
    "  another hotspot stored: the same (ocbmd's restart starts the next keeper for it)"
  kill "$BG" 2>/dev/null; wait "$BG" 2>/dev/null; BG=""
  # The station stopped from outside first (an AP's start or a scan with no hotspot stored: radio_hal.sh sta_left_stop,
  # its DHCP client's own release clearing the address): the keeper's stop after it leaves the interface's address
  # alone, which an AP may serve by now. Both gone before that stop, as sta_left_stop leaves them: each pid file waited
  # for, then the supplicant stopped, and the keeper's pass that finds it gone waited for (it starts nothing then: its
  # next start is 30 s on), then the DHCP client. Both at once, then half a second, as this case had it, failed on the CI
  # runner under both shells (2 Dec 2026): a DHCP pid file not written yet leaves that client running, and a pass that
  # finds the supplicant still going and its DHCP client gone rightly starts that client again (its hotspot is still
  # stored here); either way the keeper's stop then clears that client's address, as it should.
  R="$T/gone3"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=2412\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  live() { _lv=$(cat "$1" 2>/dev/null) && [ -n "$_lv" ] && kill -0 "$_lv" 2>/dev/null; }
  n=0; while [ "$n" -lt 100 ] && ! { live "$R/var/run/udhcpc_sta.pid" && live "$R/var/run/wpa_sta.pid"; }; do n=$((n + 1)); sleep 0.1; done
  wp=$(cat "$R/var/run/wpa_sta.pid" 2>/dev/null); dp=$(cat "$R/var/run/udhcpc_sta.pid" 2>/dev/null)
  kill "$wp" 2>/dev/null
  n=0; while [ "$n" -lt 100 ] && { kill -0 "$wp" 2>/dev/null || ! grep -q "the supplicant did not start, or did not stay" "$R/tmp/box.log"; }; do
    n=$((n + 1)); sleep 0.1
  done
  kill "$dp" 2>/dev/null
  n=0; while [ "$n" -lt 100 ] && kill -0 "$dp" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  n0=$(wc -l < "$R/calls")
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
  check '! tail -n +$((n0 + 1)) "$R/calls" | grep -q "^ifconfig sta0 0.0.0.0$" && grep -q "\] stopped: its supplicant" "$R/tmp/box.log" && [ "$(grep -c "^udhcpc " "$R/calls")" = 1 ]' \
    "the station stopped from outside first (the seam): the keeper's stop leaves the interface's address alone"

  # 2 Dec 2026, the hotspot mode's fallback (btd's link_fallback.rs): with its flag there the keeper keeps nothing. One
  # started under it leaves at once (no supplicant, no lock left); one running stops by itself at its next pass, as at a
  # link's removal. The link file is never touched.
  R="$T/fb"; unit "$R" "sta0 wlan0" "$HASH"; echo "channel=6 after=35" > "$R/tmp/wifi_link_fallback"
  keep "$R" "$sh"
  check 'grep -q "the hotspot link is given up for this boot (btd.s fallback) - nothing to keep until a host.s CT_STOP or a new link set-up" "$R/tmp/box.log" && ! grep -q "^wpa_supplicant" "$R/calls" 2>/dev/null && [ ! -d "$R/tmp/.wifi_sta_lock" ]' \
    "the link given up for this boot (btd's fallback): a keeper started then keeps nothing (no supplicant, no lock left)"
  R="$T/fb2"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=2437\n' > "$R/wpa_status"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "^udhcpc " "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  echo "channel=6 after=35" > "$R/tmp/wifi_link_fallback"
  n=0; while [ "$n" -lt 50 ] && kill -0 "$BG" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  check '! kill -0 "$BG" 2>/dev/null && grep -q "the hotspot link is given up for this boot (btd.s fallback: a phone did not join the AP on the link.s channel): stopping" "$R/tmp/box.log" && grep -q "\] stopped: its supplicant" "$R/tmp/box.log"' \
    "  given up while a keeper runs: it stops by itself at its next pass, said as a stop"
  check '[ ! -e "$R/var/run/wpa_sta.pid" ] && [ ! -e "$R/var/run/udhcpc_sta.pid" ] && [ ! -d "$R/tmp/.wifi_sta_lock" ] && [ "$(grep -c "^wpa_supplicant -B" "$R/calls")" = 1 ] && [ "$(grep -c "^udhcpc " "$R/calls")" = 1 ] && grep -q "^ssid_hex=" "$R/etc/ocbm/wifi_link"' \
    "  its supplicant, DHCP client and lock gone, neither started again; the link file kept"
  check 'grep -qx "ifconfig sta0 0.0.0.0" "$R/calls"' "  no AP start under way (no wlan lock): the interface's address cleared with its DHCP client"
  kill "$BG" 2>/dev/null; wait "$BG" 2>/dev/null; BG=""
  # 3 Dec 2026 (the 3.0.0 review): the fallback's verb stops the station and starts the AP under the seam's wlan lock
  # (radio_hal.sh wifi_link_fallback), on this interface where it is the first (sta0 on the IW416). A keeper stopping
  # meanwhile leaves the interface's address alone while a live pid holds that lock: it may be the AP's by then. A lock
  # whose holder is gone holds nothing: the address cleared as before.
  for lk in live dead; do
    R="$T/fb3$lk"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=COMPLETED\nfreq=2437\n' > "$R/wpa_status"
    env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
      "$sh" "$KEEPER" >/dev/null 2>&1 &
    BG=$!
    n=0; while [ "$n" -lt 100 ] && ! grep -q "^udhcpc " "$R/calls" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
    lp=$$; [ "$lk" = dead ] && { ( exit 0 ) & lp=$!; wait "$lp"; }
    mkdir "$R/tmp/.radio_lock_wlan"; echo "$lp" > "$R/tmp/.radio_lock_wlan/pid"
    echo "channel=6 after=35" > "$R/tmp/wifi_link_fallback"
    n=0; while [ "$n" -lt 50 ] && kill -0 "$BG" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
    check '! kill -0 "$BG" 2>/dev/null && grep -q "\] stopped: its supplicant" "$R/tmp/box.log" && [ ! -e "$R/var/run/udhcpc_sta.pid" ] && [ "$(cat "$R/tmp/.radio_lock_wlan/pid" 2>/dev/null)" = "$lp" ]' \
      "  given up with the wlan lock held by a $lk pid: the keeper stops, the lock left as it was"
    if [ "$lk" = live ]; then
      check '! grep -qx "ifconfig sta0 0.0.0.0" "$R/calls"' "  an AP's start under way (a live pid holds the lock): the interface's address left alone"
    else
      check 'grep -qx "ifconfig sta0 0.0.0.0" "$R/calls"' "  a lock whose holder is gone: the interface's address cleared with its DHCP client"
    fi
    kill "$BG" 2>/dev/null; wait "$BG" 2>/dev/null; BG=""
  done

  echo "== wifi_sta_dhcp.sh under $sh"
  B="$T/hook"; mkdir -p "$B/tmp"; : > "$B/calls"
  hook() { env STUB_R="$B" WIFI_STA_ROOT="$B" PATH="$S:$PATH" interface=sta0 ip="$2" subnet=255.255.255.240 router=172.20.10.1 "$sh" "$HOOK" "$1" 2>/dev/null; }
  hook bound 172.20.10.5
  check 'grep -qx "ifconfig sta0 172.20.10.5 netmask 255.255.255.240 up" "$B/calls" && ! grep -q route "$B/calls"' \
    "bound: the address and netmask only, no default route"
  : > "$B/calls"; hook bound 192.168.43.7
  check 'grep -qx "ifconfig sta0 0.0.0.0" "$B/calls" && ! grep -q "192.168.43.7" "$B/calls"' "an address on the AP's own subnet is not taken"

  # MGMT_WIFI_SCAN (30 Nov 2026; ocbmd src/scan.rs): the entry ocbmd runs (`wifi_sta.sh scan fresh|force|last`, its
  # stdout ocbmd's pipe) and the keeper's own part of it (host_scan, between its steps).
  echo "== wifi_sta.sh scan (MGMT_WIFI_SCAN) under $sh"
  entry() {  # $1 root, then the entry's words: its stdout, and rc= its status
    local R="$1"; shift
    env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
      "$sh" "$KEEPER" scan "$@" 2>/dev/null; echo "rc=$?"
  }
  R="$T/scan"; unit "$R" "sta0 wlan0" "$HASH"; mkdir -p "$R/var/run/wpa_supplicant"
  printf 'iface=sta0\nstate=joining\nchannel=0\n' > "$R/tmp/wifi_link_state"
  : > "$R/var/run/wpa_supplicant/sta0"
  check '[ "$(entry "$R" last | tr "\n" " ")" = "OK rc=0 " ] && grep -qx "wpa sta0 list" "$R/calls"' \
    "scan last, the hotspot mode: the keeper's supplicant's table, listed (no scan, no lock)"
  check '! grep -q fullscan "$R/calls" && [ ! -e "$R/tmp/.radio_lock_wlan" ] && [ ! -e "$R/tmp/wifi_scan_ask" ]' "  nothing asked"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy rc=4 " ] && [ ! -e "$R/tmp/wifi_scan_ask" ]' \
    "scan fresh with no keeper running (its lock's pid): busy, nothing asked"
  # A keeper alive (this shell, its lock's pid): the entry takes the wlan lock, asks, and lists what the scan heard.
  mkdir -p "$R/tmp/.wifi_sta_lock"; echo $$ > "$R/tmp/.wifi_sta_lock/pid"; : > "$R/calls"
  entry "$R" fresh > "$R/out" & ep=$!
  n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_ask" ]; do n=$((n + 1)); sleep 0.1; done
  ask=$(cat "$R/tmp/wifi_scan_ask" 2>/dev/null)
  check '[ -n "$ask" ] && [ "$(cat "$R/tmp/.radio_lock_wlan/pid" 2>/dev/null)" = "$ask" ]' \
    "scan fresh: the keeper asked (its number the entry's pid), the seam's wlan lock held by the entry meanwhile"
  echo "$ask ok" > "$R/tmp/wifi_scan_done"; wait "$ep"
  check '[ "$(tr "\n" " " < "$R/out")" = "OK rc=0 " ] && grep -q "^wpa sta0 list [0-9]" "$R/calls"' \
    "  the keeper's ok: what that scan heard listed, no older than the wait (list <age>)"
  check '[ ! -e "$R/tmp/.radio_lock_wlan" ] && [ ! -e "$R/tmp/wifi_scan_ask" ] && [ ! -e "$R/tmp/wifi_scan_done" ]' \
    "  the lock, the question and the answer gone after"
  entry "$R" fresh > "$R/out" & ep=$!
  n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_ask" ]; do n=$((n + 1)); sleep 0.1; done
  echo "$(cat "$R/tmp/wifi_scan_ask") busy" > "$R/tmp/wifi_scan_done"; wait "$ep"
  check '[ "$(tr "\n" " " < "$R/out")" = "busy rc=4 " ] && [ ! -e "$R/tmp/.radio_lock_wlan" ]' "  the keeper's busy: busy"
  mkdir "$R/tmp/.radio_lock_wlan"; echo $$ > "$R/tmp/.radio_lock_wlan/pid"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy rc=4 " ] && [ ! -e "$R/tmp/wifi_scan_ask" ]' \
    "  the wlan lock held (a bring-up): busy, nothing asked"
  rm -rf "$R/tmp/.radio_lock_wlan"
  # FORCE in the hotspot mode (the owner's "Option B", 30 Nov 2026) is FRESH with its word (1 Dec: a forced one is not
  # held by the keeper's CarPlay-start pause): the same question to the keeper, the call word changing nothing; no
  # restart of anything.
  for k in "force" "force call"; do
    : > "$R/calls"; entry "$R" $k > "$R/out" & ep=$!
    n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_ask" ]; do n=$((n + 1)); sleep 0.1; done
    ask=$(cat "$R/tmp/wifi_scan_ask" 2>/dev/null)
    check '[ -n "$ask" ] && [ "$(cat "$R/tmp/.radio_lock_wlan/pid" 2>/dev/null)" = "${ask%% *}" ] && [ "${ask#* }" = force ]' \
      "scan $k, the hotspot mode: the keeper asked as for fresh, with its word (force), the wlan lock held by the entry"
    echo "${ask%% *} ok" > "$R/tmp/wifi_scan_done"; wait "$ep"
    check '[ "$(tr "\n" " " < "$R/out")" = "OK rc=0 " ] && ! grep -q "^radio_hal" "$R/calls" && [ ! -e "$R/tmp/wireless_restart" ]' \
      "  its list, the seam's verb never asked, no restart"
  done
  # The keeper's CarPlay-start quiet: not established, and a phone in its Bluetooth phase or handed the AP, or presence
  # raised under 40 s ago (the keeper's own START_QUIET, by uptime). FRESH busy; FORCE not held (1 Dec 2026, the owner's:
  # Carlink's Refresh sends it on any busy, CarPlay interrupted rather than a busy adapter).
  for st in "bt_phase:3" "carplay_transport:wireless" "host_present:1"; do
    echo "${st#*:}" > "$R/tmp/${st%%:*}"; echo 80000 > "$R/tmp/host_present_uptime"   # 20 s before the uptime's 100
    check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy rc=4 " ] && grep -q "host scan: busy, CarPlay starting" "$R/tmp/box.log"' \
      "  a CarPlay start ($st): busy"
    : > "$R/tmp/box.log"; entry "$R" force > "$R/out" & ep=$!
    n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_ask" ]; do n=$((n + 1)); sleep 0.1; done
    ask=$(cat "$R/tmp/wifi_scan_ask" 2>/dev/null)
    check '[ "${ask#* }" = force ] && grep -q "host scan: forced in a CarPlay start: not held" "$R/tmp/box.log" && ! grep -q "host scan: busy" "$R/tmp/box.log"' \
      "  and a FORCE then: not held (30 Nov: busy), the keeper asked with its word"
    echo "${ask%% *} ok" > "$R/tmp/wifi_scan_done"; wait "$ep"
    check '[ "$(tr "\n" " " < "$R/out")" = "OK rc=0 " ]' "    its list"
    rm -f "$R/tmp/wifi_scan_ask"
    # The session established: past the quiet, on to the keeper (none running here: busy at once, nothing about CarPlay).
    echo 1 > "$R/tmp/session_healthy"; rm -rf "$R/tmp/.wifi_sta_lock"; : > "$R/tmp/box.log"
    check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy rc=4 " ] && ! grep -q "CarPlay starting" "$R/tmp/box.log"' \
      "  the same with the session established: not the quiet's busy"
    mkdir -p "$R/tmp/.wifi_sta_lock"; echo $$ > "$R/tmp/.wifi_sta_lock/pid"
    rm -f "$R/tmp/${st%%:*}" "$R/tmp/session_healthy" "$R/tmp/wifi_scan_ask"
  done
  echo 1 > "$R/tmp/host_present"; echo 50000 > "$R/tmp/host_present_uptime"; : > "$R/tmp/box.log"
  entry "$R" fresh > /dev/null & ep=$!
  n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_ask" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ -e "$R/tmp/wifi_scan_ask" ] && ! grep -q "CarPlay starting" "$R/tmp/box.log"' "  presence raised 50 s ago: past the quiet, asked"
  echo "$(cat "$R/tmp/wifi_scan_ask") failed" > "$R/tmp/wifi_scan_done"; wait "$ep"; rm -f "$R/tmp/host_present"
  printf 'iface=\nstate=unsupported\nchannel=0\n' > "$R/tmp/wifi_link_state"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "none rc=3 " ]' "no station on this unit (the keeper's unsupported): none"
  printf 'iface=sta0\nstate=joining\nchannel=0\n' > "$R/tmp/wifi_link_state"; rm -f "$R/var/run/wpa_supplicant/sta0"
  check '[ "$(entry "$R" last | tr "\n" " ")" = "busy rc=4 " ]' "the keeper's supplicant not up (no socket): busy"
  : > "$R/tmp/box.log"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy rc=4 " ] && grep -q "host scan: busy, the station keeper.s supplicant not up" "$R/tmp/box.log"' \
    "  a FRESH then: busy, said (the keeper starting or stopping: transient)"
  # 1 Dec 2026: the CarPlay AP on the station's interface (raised before the hotspot was set up: the keeper waits for it
  # to go, no supplicant, no state). FRESH said busy, for as long as that AP's session ran; now busy_ap (5), nothing
  # asked; FORCE (and force call) go to the seam, which restarts CarPlay around a scan of its own.
  printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"; : > "$R/hostapd.running"; : > "$R/calls"; : > "$R/tmp/box.log"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "busy_ap rc=5 " ] && [ ! -e "$R/tmp/wifi_scan_ask" ] && [ ! -s "$R/calls" ]' \
    "the hotspot mode, the CarPlay AP on the station's sta0 (raised before the set-up): fresh busy_ap (5), nothing asked"
  check 'grep -q "host scan: busy, the CarPlay AP holds the station.s interface sta0 (raised before the hotspot was set up): a forced scan restarts CarPlay" "$R/tmp/box.log"' \
    "  said in one line"
  check '[ "$(entry "$R" force)" = "rc=0" ] && [ "$(entry "$R" force call)" = "rc=0" ] && [ "$(tr "\n" "|" < "$R/calls")" = "radio_hal wifi_scan force|radio_hal wifi_scan force call|" ]' \
    "  force, and force call, to the seam (its restart around a scan of its own: radio_hal.sh), never the keeper"
  rm -f "$R/hostapd.running"; printf 'interface=wlan0\nchannel=36\nhw_mode=a\n' > "$R/etc/hostapd.conf"
  # No supplicant anywhere for a station: none (3), as the seam says with none (before 1 Dec: busy, for good).
  mv "$R/usr/sbin/ocbm-wpa_supplicant" "$R/wpa.x"; : > "$R/tmp/box.log"
  check '[ "$(entry "$R" fresh | tr "\n" " ")" = "none rc=3 " ] && grep -q "host scan: none, no supplicant on this adapter for a station" "$R/tmp/box.log"' \
    "the hotspot mode with no supplicant on the adapter: none (3), said (before 1 Dec: busy, for good)"
  mv "$R/wpa.x" "$R/usr/sbin/ocbm-wpa_supplicant"
  # No hotspot set up (mode ap here): last says none; fresh is the seam's own scan.
  printf 'key=%s\nmode=ap\nband=5\n' "$(printf '11%.0s' $(seq 32))" > "$R/etc/ocbm/wifi_link"; : > "$R/calls"
  check '[ "$(entry "$R" last | tr "\n" " ")" = "none rc=3 " ] && [ "$(entry "$R" fresh)" = "rc=0" ] && grep -qx "radio_hal wifi_scan fresh" "$R/calls"' \
    "no hotspot: last says none (ocbmd answers its own list), fresh goes to the seam (radio_hal.sh wifi_scan fresh)"
  : > "$R/calls"
  check '[ "$(entry "$R" force)" = "rc=0" ] && [ "$(entry "$R" force call)" = "rc=0" ] && [ "$(tr "\n" "|" < "$R/calls")" = "radio_hal wifi_scan force|radio_hal wifi_scan force call|" ]' \
    "  force, and force call, go to the seam as asked (radio_hal.sh decides; it alone sees the AP on sta0)"
  # host_scan: the keeper's pass with a question: every channel through its own supplicant, between its own steps.
  R="$T/hs"; unit "$R" "sta0 wlan0" "$HASH"
  echo 77 > "$R/tmp/wifi_scan_ask"
  keep "$R" "$sh"
  check 'grep -q "^wpa sta0 fullscan" "$R/calls" && [ "$(cat "$R/tmp/wifi_scan_done")" = "77 ok" ] && [ ! -e "$R/tmp/wifi_scan_ask" ]' \
    "host_scan: the keeper scans every channel for the host (fullscan) and answers its number, ok"
  check 'grep -q "host scan of every channel: ok in" "$R/tmp/box.log" && ! grep -qi "example" "$R/tmp/box.log"' "  said with its time, no name"
  R="$T/hs2"; unit "$R" "sta0 wlan0" "$HASH"; echo 78 > "$R/tmp/wifi_scan_ask"
  echo "wpa_state=AUTHENTICATING" > "$R/wpa_status"
  keep "$R" "$sh"
  check '! grep -q fullscan "$R/calls" && [ ! -e "$R/tmp/wifi_scan_done" ] && [ -e "$R/tmp/wifi_scan_ask" ]' \
    "  a join under way: not now (the next pass), nothing scanned"
  R="$T/hs3"; unit "$R" "sta0 wlan0" "$HASH"; echo 79 > "$R/tmp/wifi_scan_ask"
  sleep 30 & sp=$!; echo "$sp" > "$R/tmp/.radio_ap_start"
  keep "$R" "$sh"; kill "$sp" 2>/dev/null
  check '! grep -q fullscan "$R/calls" && [ "$(cat "$R/tmp/wifi_scan_done")" = "79 busy" ] && grep -q "host scan: busy, hostapd starting" "$R/tmp/box.log"' \
    "  hostapd starting (the AP layer's hold): busy, said"
  # The keeper's own CarPlay-start pause (its AP up, the session not established, the station not joined): busy, said;
  # a forced one (the entry's "<number> force", 1 Dec 2026) scans all the same.
  R="$T/hs4"; unit "$R" "sta0 wlan0" "$HASH"; printf 'wpa_state=SCANNING\n' > "$R/wpa_status"; : > "$R/hostapd.running"
  env STUB_R="$R" WIFI_STA_ROOT="$R" WIFI_STA_TICK=0.2 WIFI_STA_HAL="$S/hal.sh" OCBM_TEST_PATH="$S${OCBM_TEST_PATH:+:$OCBM_TEST_PATH}" \
    "$sh" "$KEEPER" >/dev/null 2>&1 &
  BG=$!
  n=0; while [ "$n" -lt 100 ] && ! grep -q "CarPlay is starting: no scans until it runs" "$R/tmp/box.log" 2>/dev/null; do n=$((n + 1)); sleep 0.1; done
  echo 81 > "$R/tmp/wifi_scan_ask"
  n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_done" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(cat "$R/tmp/wifi_scan_done" 2>/dev/null)" = "81 busy" ] && ! grep -q fullscan "$R/calls" && grep -q "host scan: busy, CarPlay starting (the station paused)" "$R/tmp/box.log"' \
    "host_scan in the keeper's CarPlay-start pause: busy, said, nothing scanned"
  rm -f "$R/tmp/wifi_scan_done"; echo "82 force" > "$R/tmp/wifi_scan_ask"
  n=0; while [ "$n" -lt 50 ] && [ ! -e "$R/tmp/wifi_scan_done" ]; do n=$((n + 1)); sleep 0.1; done
  check '[ "$(cat "$R/tmp/wifi_scan_done" 2>/dev/null)" = "82 ok" ] && grep -q "^wpa sta0 fullscan" "$R/calls" && grep -q "host scan of every channel (forced): ok in" "$R/tmp/box.log"' \
    "  a forced one in that pause: scanned all the same (the owner's Refresh, 1 Dec 2026)"
  kill "$BG"; wait "$BG" 2>/dev/null; BG=""
done
# radio_hal.sh's STA mode: which interface the AP takes, and what its teardown touches. A copy with /sys, the link file
# and hostapd.conf moved into a scratch root, sourced for its functions (as tools/radio_ap_up_test.sh does).
hal_copy() {  # $1 root
  sed -e "s#/sys/#$1/sys/#g; s#/etc/ocbm/wifi_link#$1/etc/ocbm/wifi_link#g; s#/etc/hostapd.conf#$1/etc/hostapd.conf#g" \
      -e "s#/etc/udhcpd.conf#$1/etc/udhcpd.conf#g; s#=/tmp/#=$1/tmp/#g; s# /tmp/udhcpd_setup# $1/tmp/udhcpd_setup#g" \
      -e "s#/script/radio_ap_up.sh#$1/script/radio_ap_up.sh#g" \
    "$REPO/ccpa/rootfs/script/radio_hal.sh" > "$1/radio_hal.sh"
}
hal() {  # $1 root, $2 shell, $3 commands (the functions sourced)
  env RADIO_HAL_FUNCS=1 OCBM_TEST_PATH="${OCBM_TEST_PATH:-}" "$2" -c ". \"\$1\"; $3" sh "$1/radio_hal.sh" 2>/dev/null
}
for sh in ${SHELLS:-$(distinct_shells sh dash)}; do
  echo "== radio_hal.sh STA mode under $sh"
  R="$T/hal"; rm -rf "$R"; mkdir -p "$R/etc/ocbm" "$R/sys/class/net/sta0/wireless" "$R/sys/class/net/wlan0/wireless" "$R/sys/class/net/ncm0"
  hal_copy "$R"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && ! hal "$R" "$sh" "sta_mode"' \
    "no link set up: the AP takes the first interface (sta0), as in 2.7.1"
  gr='grep() { echo grep >> "'"$R"'/calls"; command grep "$@"; }; '
  : > "$R/calls"; hal "$R" "$sh" "${gr}sta_mode; ap_iface >/dev/null; sta_mode"
  check '! grep -q grep "$R/calls"' "  and forks no grep doing it (the shell's own test of the link file first)"
  printf 'key=%s\n' "$(printf '11%.0s' $(seq 32))" > "$R/etc/ocbm/wifi_link"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ]' "a link key with no hotspot: still the first interface"
  printf 'ssid_hex=6e6574\npsk=\n' >> "$R/etc/ocbm/wifi_link"
  : > "$R/calls"; hal "$R" "$sh" "${gr}sta_mode"
  check 'grep -q grep "$R/calls"' "  (with a link, the file is read)"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = wlan0 ] && [ "$(hal "$R" "$sh" "sta_iface")" = sta0 ]' \
    "a hotspot set up: the station keeps sta0, the AP takes wlan0"
  check '[ "$(RADIO_STA_IF=wlan0 hal "$R" "$sh" "ap_iface")" = sta0 ]' "RADIO_STA_IF names the station's interface outright"
  rm -rf "$R/sys/class/net/wlan0"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && ! hal "$R" "$sh" "sta_iface"' \
    "one wireless interface: the AP keeps it, and there is no station"
  st='caps() { RADIO_BACKEND=mapped; return 0; }; wlan_driver_up() { return 0; }; log() { echo "log $*" >> "'"$R"'/calls"; }
      do_wifi_sta_up; echo "rc=$?"'
  mkdir -p "$R/tmp"; rm -f "$R/tmp/.radio_one_iface"; : > "$R/calls"; t0=$(date +%s)
  check '[ "$(hal "$R" "$sh" "$st")" = rc=3 ] && [ -e "$R/tmp/.radio_one_iface" ] && grep -q "one wireless interface on this driver" "$R/calls"' \
    "  wifi_sta_up says so (3) once the driver's probe has settled, and marks it for the boot"
  check '[ $(( $(date +%s) - t0 )) -le 3 ]' "  in about a second, not the 10 s it waited before"
  : > "$R/calls"
  check '[ "$(hal "$R" "$sh" "$st")" = rc=3 ] && [ ! -s "$R/calls" ]' "  and at once after that, asking the driver nothing"
  rm -f "$R/tmp/.radio_one_iface"
  mkdir -p "$R/sys/class/net/wlan0/wireless"
  : > "$R/calls"
  off='killall() { :; }; ap_dhcp_stop() { :; }; ap_running() { return 1; }; caps() { return 0; }
       ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; do_wifi_ap_off >/dev/null'
  printf 'interface=wlan0\nchannel=36\n' > "$R/etc/hostapd.conf"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig wlan0 down" "$R/calls" && ! grep -q sta0 "$R/calls"' "the AP's teardown downs the AP's wlan0, never the station's sta0"
  : > "$R/calls"; printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig sta0 0.0.0.0" "$R/calls" && ! grep -q "sta0 down" "$R/calls"' \
    "an AP raised on sta0 before the link was set up: only its address goes, the interface stays up for the station"
  rm -f "$R/etc/ocbm/wifi_link"; : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig sta0 down" "$R/calls"' "no link: the teardown downs the first interface, as in 2.7.1"
  # ADDENDUM 6: the station's channel the seam hands the AP layer (sta_channel), from the keeper's state, no fork.
  fch() { hal "$R" "$sh" 'sta_channel; echo "[$_fch]"'; }
  printf 'iface=sta0\nstate=joined\nchannel=149\n' > "$R/tmp/wifi_link_state"
  check '[ "$(fch)" = "[]" ]' "sta_channel: no link, a keeper's state left over: nothing to follow"
  printf 'key=%s\nssid_hex=6e6574\npsk=\n' "$(printf '11%.0s' $(seq 32))" > "$R/etc/ocbm/wifi_link"
  check '[ "$(fch)" = "[149]" ]' "  a link, the station joined on 149: 149"
  printf 'iface=sta0\nstate=joining\nchannel=0\n' > "$R/tmp/wifi_link_state"
  check '[ "$(fch)" = "[0]" ]' "  not on the hotspot: 0"
  printf 'iface=\nstate=unsupported\nchannel=0\n' > "$R/tmp/wifi_link_state"
  check '[ "$(fch)" = "[]" ]' "  no station on this unit: nothing"
  rm -f "$R/tmp/wifi_link_state"
  check '[ "$(fch)" = "[0]" ]' "  a link and no keeper state yet (the keeper starting): not on the hotspot, 0"
  # 2 Dec 2026, the hotspot mode's fallback: btd's flag there, no STA mode (the AP on the first interface, nothing to
  # follow) and the link's AP's teardown downs its wlan0 (the AP layer's mark); the flag gone, STA mode again.
  printf 'iface=sta0\nstate=joined\nchannel=6\n' > "$R/tmp/wifi_link_state"; echo "channel=6 after=35" > "$R/tmp/wifi_link_fallback"
  check '! hal "$R" "$sh" "sta_mode" && [ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && [ "$(fch)" = "[]" ]' \
    "the link given up for this boot (btd's fallback): no STA mode, the AP on the first interface (sta0), nothing to follow"
  : > "$R/calls"; printf 'interface=wlan0\nchannel=6\n' > "$R/etc/hostapd.conf"; echo "sta 6" > "$R/tmp/.radio_ap_link"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig wlan0 down" "$R/calls" && [ ! -e "$R/tmp/.radio_ap_link" ]' "  the link's AP's teardown (its mark there): wlan0 down, the mark gone"
  rm -f "$R/tmp/wifi_link_fallback"
  check 'hal "$R" "$sh" "sta_mode" && [ "$(hal "$R" "$sh" "ap_iface")" = wlan0 ] && [ "$(fch)" = "[6]" ]' "  the flag gone: STA mode again (wlan0, the station's 6)"
  rm -f "$R/tmp/wifi_link_state"

  rm -f "$R/etc/ocbm/wifi_link"
done
# The keeper's table of the channels an AP may use is radio_ap_up.sh's.
check '[ "$(grep "^ap_may_use()" "$KEEPER")" = "$(grep "^ap_may_use()" "$REPO/ccpa/rootfs/script/radio_ap_up.sh")" ]' \
  "the keeper's ap_may_use is radio_ap_up.sh's, character for character"
[ "$fails" -eq 0 ] && echo "wifi_sta_test: all passed" || { echo "wifi_sta_test: $fails FAILED"; exit 1; }
