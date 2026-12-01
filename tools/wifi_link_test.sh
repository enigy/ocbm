#!/usr/bin/env bash
# wifi_link_test.sh — radio_hal.sh's part of the Wi-Fi link (ADDENDUM 24 of the Wi-Fi link plan: mode ap, the head unit
# on the adapter's own AP; beside the hotspot mode's STA mode, whose cases are tools/wifi_sta_test.sh's) and of M3's
# set-up network, on the host: which interface the AP takes, with no link, with a hotspot and in mode ap (the uAP beside
# the STA BSS, one interface, the 1 s wait for the pair), the link file read with no fork, what a teardown downs (the
# AP's own interface, also once the link is removed), a session's teardown leaving mode ap's AP up, wifi_ap_restart, the
# early 2 of wifi_ap_on, the band handed to the AP layer and the configuration written ahead only for the AP's
# interface, and the set-up network's configuration (client isolation, its own pool, channel 6). A copy of radio_hal.sh
# with /sys, the link file, hostapd.conf and /tmp moved into a scratch root, sourced for its functions (as
# tools/radio_ap_up_test.sh does), under every POSIX shell found (sh, dash), and BusyBox's by tools/busybox_suites.sh.
#
#   tools/wifi_link_test.sh
set -u
export LC_ALL=C
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/.." && pwd)"
T="$(mktemp -d "${TMPDIR:-/tmp}/wifi_link_test.XXXXXX")"
trap 'rm -rf "$T"' EXIT
fails=0
ok()   { echo "  ok   $*"; }
bad()  { echo "  FAIL $*"; fails=$((fails + 1)); }
check() { if eval "$1"; then ok "$2"; else bad "$2"; fi; }

. "$HERE/test_shells.sh"
# radio_hal.sh with its absolute paths moved into the scratch root $1, sourced for its functions.
hal_copy() {  # $1 root
  sed -e "s#/sys/#$1/sys/#g; s#/etc/ocbm/wifi_link#$1/etc/ocbm/wifi_link#g; s#/etc/hostapd.conf#$1/etc/hostapd.conf#g" \
      -e "s#/etc/udhcpd.conf#$1/etc/udhcpd.conf#g; s#=/tmp/#=$1/tmp/#g; s# /tmp/udhcpd_setup# $1/tmp/udhcpd_setup#g" \
      -e "s#/script/radio_ap_up.sh#$1/script/radio_ap_up.sh#g" \
      -e "s#/var/run/wpa_scan#$1/var/run/wpa_scan#g; s#/usr/sbin/ocbm-wpa_supplicant#$1/usr/sbin/ocbm-wpa_supplicant#g" \
      -e "s#/proc/mwlan#$1/proc/mwlan#g" \
    "$REPO/ccpa/rootfs/script/radio_hal.sh" > "$1/radio_hal.sh"
}
hal() {  # $1 root, $2 shell, $3 commands (the functions sourced)
  env RADIO_HAL_FUNCS=1 OCBM_TEST_PATH="${OCBM_TEST_PATH:-}" "$2" -c ". \"\$1\"; $3" sh "$1/radio_hal.sh" 2>/dev/null
}
KEY=$(printf '11%.0s' $(seq 32))
aplink() {  # $1: its band line's value; none when not given. A mode-ap link file in the scratch root $R.
  printf 'key=%s\nmode=ap\n' "$KEY" > "$R/etc/ocbm/wifi_link"
  [ -z "${1:-}" ] || echo "band=$1" >> "$R/etc/ocbm/wifi_link"
}
for sh in ${SHELLS:-$(distinct_shells sh dash)}; do
  echo "== radio_hal.sh, the Wi-Fi link's interface and the link file, under $sh"
  R="$T/hal"; rm -rf "$R"; mkdir -p "$R/etc/ocbm" "$R/tmp" "$R/sys/class/net/sta0/wireless" "$R/sys/class/net/wlan0/wireless" "$R/sys/class/net/ncm0"
  hal_copy "$R"
  gr='grep() { echo grep >> "'"$R"'/calls"; command grep "$@"; }; '
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && ! hal "$R" "$sh" "link_ap"' \
    "no link set up: the AP takes the first interface (sta0), as in 2.7.1"
  : > "$R/calls"; hal "$R" "$sh" "${gr}link_ap; ap_iface >/dev/null; link_ap"
  check '[ ! -s "$R/calls" ]' "  and forks no grep doing it (the shell's own test of the link file first)"
  printf 'key=%s\n' "$KEY" > "$R/etc/ocbm/wifi_link"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && ! hal "$R" "$sh" "link_ap" && ! hal "$R" "$sh" "sta_mode"' \
    "the hotspot mode's key alone (no mode=ap, no hotspot): not mode ap, no station, the first interface"
  printf 'ssid_hex=6e6574\npsk=\n' >> "$R/etc/ocbm/wifi_link"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = wlan0 ] && ! hal "$R" "$sh" "link_ap" && hal "$R" "$sh" "sta_mode"' \
    "  and a hotspot's (ssid_hex=, psk=): STA mode, not mode ap; the AP on wlan0, the station's sta0 beside it"
  band() { hal "$R" "$sh" 'link_ap && echo "[$_lband]" || echo none'; }
  aplink; check '[ "$(band)" = "[2.4]" ] && [ "$(hal "$R" "$sh" "ap_iface")" = wlan0 ] && [ "$(hal "$R" "$sh" "sta_iface")" = sta0 ]' \
    "mode ap, no band line: 2.4 GHz, and the AP on the uAP interface wlan0 (the STA BSS sta0 idle)"
  aplink 5; check '[ "$(band)" = "[5]" ]' "  band=5: 5 GHz"
  : > "$R/calls"; hal "$R" "$sh" "${gr}link_ap"
  check '[ ! -s "$R/calls" ]' "  read with no fork"
  printf 'key=11\nmode=ap\n' > "$R/etc/ocbm/wifi_link"; check '[ "$(band)" = none ]' "  a file with no key of 64 hex: no mode ap"
  aplink 2.4; rm -rf "$R/sys/class/net/wlan0"
  check '[ "$(hal "$R" "$sh" "ap_iface")" = sta0 ] && ! hal "$R" "$sh" "sta_iface"' \
    "mode ap with one wireless interface: the AP takes it"
  st='log() { echo "log $*" >> "'"$R"'/calls"; }; sta_settle; echo "rc=$?"'
  rm -f "$R/tmp/.radio_one_iface"; : > "$R/calls"; t0=$(date +%s)
  check '[ "$(hal "$R" "$sh" "$st")" = rc=1 ] && [ -e "$R/tmp/.radio_one_iface" ] && grep -q "one wireless interface on this driver: the AP takes it, and no station beside it" "$R/calls"' \
    "  the wait for its pair (sta_settle) ends once the driver's probe has settled, and marks it for the boot"
  check '[ $(( $(date +%s) - t0 )) -le 3 ]' "  in about a second"
  : > "$R/calls"
  check '[ "$(hal "$R" "$sh" "$st")" = rc=1 ] && [ ! -s "$R/calls" ]' "  and at once after that, saying nothing"
  rm -f "$R/tmp/.radio_one_iface"; mkdir -p "$R/sys/class/net/wlan0/wireless"
  check '[ "$(hal "$R" "$sh" "$st")" = rc=0 ] && [ ! -e "$R/tmp/.radio_one_iface" ]' "  with the pair there: at once, nothing marked"

  echo "== radio_hal.sh, what a teardown downs, under $sh"
  off='killall() { :; }; ap_dhcp_stop() { :; }; ap_running() { return 1; }; caps() { return 0; }
       ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; do_wifi_ap_off >/dev/null'
  rm -f "$R/etc/ocbm/wifi_link" "$R/tmp/.radio_ap_link"; printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"
  : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig sta0 down" "$R/calls" && ! grep -q wlan0 "$R/calls"' "no link: the teardown downs the first interface, as in 2.7.1"
  gs='sed() { echo sed >> "'"$R"'/calls"; command sed "$@"; }; '
  : > "$R/calls"; hal "$R" "$sh" "${gr}${gs}$off"
  check '! grep -q -e grep -e sed "$R/calls"' "  forking no grep or sed for the link (the shell's own tests)"
  printf 'interface=wlan0\nchannel=6\n' > "$R/etc/hostapd.conf"; echo "2.4 6" > "$R/tmp/.radio_ap_link"
  : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig wlan0 down" "$R/calls" && ! grep -q sta0 "$R/calls" && [ ! -e "$R/tmp/.radio_ap_link" ]' \
    "the link removed with mode ap's AP up (its mark): down on the interface it ran on (wlan0), not the first (sta0)"
  printf 'interface=wlan0\nchannel=6\n' > "$R/etc/hostapd.conf"; echo "sta 6" > "$R/tmp/.radio_ap_link"
  : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig wlan0 down" "$R/calls" && ! grep -q sta0 "$R/calls" && [ ! -e "$R/tmp/.radio_ap_link" ]' \
    "  and a hotspot's removed with STA mode's AP up on wlan0 (its mark, \"sta\"): down there too, not on sta0"
  printf 'key=%s\nssid_hex=6e6574\npsk=\n' "$KEY" > "$R/etc/ocbm/wifi_link"; printf 'interface=wlan0\nchannel=6\n' > "$R/etc/hostapd.conf"
  : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig wlan0 down" "$R/calls" && ! grep -q sta0 "$R/calls"' \
    "STA mode: a session's teardown downs the AP's wlan0, never the station's sta0 (no mode ap: the AP not kept)"
  printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"
  : > "$R/calls"; hal "$R" "$sh" "$off"
  check 'grep -qx "ifconfig sta0 0.0.0.0" "$R/calls" && ! grep -q "sta0 down" "$R/calls"' \
    "  an AP raised on sta0 before the hotspot was set up: only its address goes, sta0 stays up for the station"
  aplink 2.4; printf 'interface=sta0\nchannel=36\n' > "$R/etc/hostapd.conf"
  : > "$R/calls"; hal "$R" "$sh" "_ap_force=1; $off"
  check 'grep -qx "ifconfig sta0 down" "$R/calls" && ! grep -q "ifconfig wlan0" "$R/calls"' \
    "mode ap, forced: an AP raised on sta0 before the link was set up goes down there, the uAP untouched"
  rm -f "$R/etc/ocbm/wifi_link"

  # M3's set-up network: its configuration in /tmp from the CarPlay AP's, client isolation on, the flash file untouched.
  echo "== radio_hal.sh, M3's set-up network, under $sh"
  printf 'interface=sta0\nssid=CarLink-0a1b\nwpa_passphrase=private\nchannel=36\nhw_mode=a\nht_capab=[SHORT-GI-20][SHORT-GI-40][HT40+]\n' > "$R/etc/hostapd.conf"
  printf 'start\t10.0.0.100\nend\t10.0.0.200\ninterface\tsta0\nlease_file\t/var/lib/udhcpd.leases\n' > "$R/etc/udhcpd.conf"   # a custom /etc/wifi_ip's pool
  before=$(cat "$R/etc/hostapd.conf")
  on='caps() { RADIO_BACKEND=mapped; return 0; }; wlan_driver_up() { return 0; }; box_name() { echo CarLink-0a1b; }
      ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; setsid() { echo "setsid $*" >> "'"$R"'/calls"; }
      ap_running() { [ -e "'"$R"'/up" ]; }; setup_dhcp_pids() { echo 1; }; sleep() { : > "'"$R"'/up"; }; log() { :; }
      do_setup_ap_on; echo "rc=$?"'
  : > "$R/calls"; rm -f "$R/up"
  check '[ "$(hal "$R" "$sh" "$on")" = rc=0 ]' "setup_ap_on: the set-up network comes up"
  check 'grep -qx "ssid=CarLink-Setup-0a1b" "$R/tmp/hostapd_setup.conf" && grep -qx "wpa_passphrase=carlinksetup" "$R/tmp/hostapd_setup.conf" && grep -qx "ap_isolate=1" "$R/tmp/hostapd_setup.conf"' \
    "  CarLink-Setup-xxxx, the public passphrase, client isolation"
  check '! grep -q "private" "$R/tmp/hostapd_setup.conf" && [ "$(cat "$R/etc/hostapd.conf")" = "$before" ]' \
    "  the CarPlay AP's passphrase not carried over, its flash configuration untouched"
  check 'grep -q "udhcpd -f $R/tmp/udhcpd_setup.conf" "$R/calls" && grep -q "lease_file	/tmp/udhcpd_setup.leases" "$R/tmp/udhcpd_setup.conf"' \
    "  its own DHCP server and lease file in /tmp"
  check 'grep -qx "start	192.168.43.100" "$R/tmp/udhcpd_setup.conf" && grep -qx "end	192.168.43.200" "$R/tmp/udhcpd_setup.conf" && ! grep -q "10\.0\.0" "$R/tmp/udhcpd_setup.conf"' \
    "  its pool on the set-up address's subnet, whatever /etc/udhcpd.conf holds (a custom /etc/wifi_ip)"
  check 'grep -q "^ok sta0" "$R/tmp/.radio_setup_ap"' "  the marker ocbmd waits for"
  check '[ "$(grep -c "^channel=" "$R/tmp/hostapd_setup.conf")" = 1 ] && grep -qx "channel=6" "$R/tmp/hostapd_setup.conf" && grep -qx "hw_mode=g" "$R/tmp/hostapd_setup.conf" && grep -qxF "ht_capab=[SHORT-GI-20]" "$R/tmp/hostapd_setup.conf"' \
    "  on 2.4 GHz channel 6, 20 MHz, whatever the CarPlay AP's band (ADDENDUM 24: head units that see no 5 GHz)"

  # ADDENDUM 24, mode ap (MGMT_WIFI_LINK v2): a session's teardown leaves the AP up, wifi_ap_restart takes it down and
  # up, and wifi_ap_on with the AP up returns at once.
  echo "== radio_hal.sh, mode ap's AP kept up, restarted, and its band, under $sh"
  rm -f "$R/tmp/.radio_setup_ap" "$R/tmp/hostapd_setup.conf"   # the set-up network's case above
  aplink 2.4
  printf 'interface=wlan0\nchannel=36\n' > "$R/etc/hostapd.conf"; : > "$R/tmp/.radio_ap_link"
  apoff='killall() { echo "killall $*" >> "'"$R"'/calls"; }; ap_dhcp_stop() { :; }; ap_running() { return 1; }; caps() { return 0; }
       ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; log() { echo "log $*" >> "'"$R"'/calls"; }'
  : > "$R/calls"; hal "$R" "$sh" "${apoff}; do_wifi_ap_off"
  check '! grep -q -e killall -e ifconfig "$R/calls" && grep -q "mode ap: the AP stays up" "$R/calls" && [ -e "$R/tmp/.radio_ap_link" ]' \
    "a session's teardown leaves the AP up (the head unit's network), and says so"
  : > "$R/calls"; hal "$R" "$sh" "${apoff}; _ap_force=1; do_wifi_ap_off"
  check 'grep -qx "killall hostapd" "$R/calls" && grep -qx "ifconfig wlan0 down" "$R/calls" && [ ! -e "$R/tmp/.radio_ap_link" ]' \
    "  forced (wifi_ap_restart's): down, on wlan0, its band's mark gone"
  : > "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; ap_running() { [ -e '$R/up' ]; }; killall() { echo killall >> '$R/calls'; rm -f '$R/up'; }
    do_wifi_ap_on() { echo \"on \$_lband\" >> '$R/calls'; }; do_wifi_ap_restart; echo \"rc=\$?\" >> '$R/calls'"
  check '[ "$(grep -e killall -e "^on" "$R/calls" | tr "\n" " ")" = "killall on 2.4 " ] && grep -qx "rc=0" "$R/calls"' \
    "  wifi_ap_restart: the AP down, then up on the band"
  rm -f "$R/etc/ocbm/wifi_link"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; do_wifi_ap_restart; echo \"rc=\$?\" >> '$R/calls'"
  check 'grep -qx "rc=3" "$R/calls" && ! grep -q killall "$R/calls"' "  no link: nothing restarted (3)"
  # 30 Nov 2026, the hotspot mode: the station keeper's move of an AP no phone has been handed (the hotspot heard on
  # another channel): down and up again; with a phone handed its configuration (btd's claim): nothing (2).
  printf 'key=%s\nssid_hex=6e6574\npsk=\n' "$(printf '11%.0s' $(seq 32))" > "$R/etc/ocbm/wifi_link"; mkdir -p "$R/tmp"
  rs="${apoff}; ap_running() { [ -e '$R/up' ]; }; killall() { echo killall >> '$R/calls'; rm -f '$R/up'; }
    do_wifi_ap_on() { echo on >> '$R/calls'; }; do_wifi_ap_restart; echo \"rc=\$?\" >> '$R/calls'"
  : > "$R/up"; : > "$R/calls"; hal "$R" "$sh" "$rs"
  check '[ "$(grep -e killall -e "^on" "$R/calls" | tr "\n" " ")" = "killall on " ] && grep -qx "rc=0" "$R/calls"' \
    "the hotspot mode, no phone handed the AP's configuration: wifi_ap_restart takes it down and up (the keeper's move)"
  echo wireless > "$R/tmp/carplay_transport"; : > "$R/up"; : > "$R/calls"; hal "$R" "$sh" "$rs"
  check 'grep -qx "rc=2" "$R/calls" && ! grep -q -e killall -e "^on" "$R/calls" && grep -q "not moved under it" "$R/calls"' \
    "  a phone handed it (btd's claim): nothing (2), the AP never moved under its session"
  rm -f "$R/tmp/carplay_transport" "$R/up" "$R/etc/ocbm/wifi_link"
  aplink 2.4; : > "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; ap_running() { [ -e '$R/up' ]; }; do_wifi_ap_on; echo \"rc=\$?\" >> '$R/calls'"
  check 'grep -qx "rc=2" "$R/calls" && grep -q "mode ap: the AP is up already" "$R/calls"' \
    "  wifi_ap_on with the AP up: already converged (2) at once, nothing launched"
  # The band to the AP layer (RADIO_AP_BAND), and the fast path only for the configuration written ahead on the AP's
  # interface (a stamp for sta0, from before mode ap, is not it).
  mkdir -p "$R/script" "$R/tmp"; rm -f "$R/up"
  printf '#!/bin/sh\necho "ap_up $RADIO_WLAN_IF band=[${RADIO_AP_BAND:-}] channel=[${RADIO_AP_CHANNEL-none}] $*" >> "%s/calls"; : > "%s/up"\n' "$R" "$R" > "$R/script/radio_ap_up.sh"
  chmod 755 "$R/script/radio_ap_up.sh"
  echo "wlan0 CarLink-0a1b 192.168.43.1 36 0" > "$R/tmp/.radio_ap_prepared"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; ap_running() { [ -e '$R/up' ]; }; do_wifi_ap_on; echo \"rc=\$?\" >> '$R/calls'"
  check 'grep -qx "ap_up wlan0 band=\[2.4\] channel=\[\] AP" "$R/calls" && grep -qx "rc=0" "$R/calls"' \
    "  the configuration written ahead for wlan0: launched, the band handed to the AP layer (and no station's channel)"
  echo "sta0 CarLink-0a1b 192.168.43.1 36 0" > "$R/tmp/.radio_ap_prepared"; rm -f "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; caps() { return 3; }; ap_running() { [ -e '$R/up' ]; }; do_wifi_ap_on >/dev/null; echo \"rc=\$?\" >> '$R/calls'"
  check '! grep -q "configured ahead on sta0" "$R/calls" && ! grep -q "^ap_up" "$R/calls"' \
    "  one written ahead for sta0: not taken (the AP's interface is wlan0)"
  rm -f "$R/etc/ocbm/wifi_link"; rm -f "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "${apoff}; ap_running() { [ -e '$R/up' ]; }; do_wifi_ap_on; echo \"rc=\$?\" >> '$R/calls'"
  check 'grep -qx "ap_up sta0 band=\[\] channel=\[\] AP" "$R/calls" && grep -qx "rc=0" "$R/calls"' \
    "  no link: the configuration written ahead for sta0 launched as in 2.7.1, no band, no channel to follow"
  rm -f "$R/tmp/.radio_ap_prepared" "$R/tmp/.radio_ap_link" "$R/up"

  # MGMT_WIFI_SCAN with no hotspot (30 Nov 2026; wifi_sta.sh scan sends it here): one scan of every channel by a
  # supplicant of the verb's own on the station's interface, under the wlan lock, the list to fd 3, then all as it was.
  echo "== radio_hal.sh wifi_scan (MGMT_WIFI_SCAN, no hotspot) under $sh"
  mkdir -p "$R/usr/sbin" "$R/var/run" "$R/proc"; rm -rf "$R/proc/mwlan"
  cat > "$R/usr/sbin/ocbm-wpa_supplicant" <<EOF
#!/bin/sh
echo "supplicant \$*" >> "$R/calls"
pf=""; i=""; c=""; while [ \$# -gt 0 ]; do [ "\$1" = -P ] && pf=\$2; [ "\$1" = -i ] && i=\$2; [ "\$1" = -c ] && c=\$2; shift; done
cat "\$c" >> "$R/calls"; d=\$(sed -n 's/^ctrl_interface=//p' "\$c"); mkdir -p "\$d"; : > "\$d/\$i"
( trap 'exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &
echo \$! > "\$pf"
EOF
  chmod 755 "$R/usr/sbin/ocbm-wpa_supplicant"
  ws='lock_take() { echo "lock $1" >> "'"$R"'/calls"; }; caps() { RADIO_BACKEND=mapped; return 0; }; wlan_driver_up() { return 0; }
      ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; log() { echo "log $*" >> "'"$R"'/calls"; }
      ap_running() { [ -e "'"$R"'/up" ]; }
      ocbmd() { echo "ocbmd $*" >> "'"$R"'/calls"; case "$*" in *fullscan) [ ! -e "'"$R"'/scanfail" ] ;; *list) printf "L\003\000\000" ;; esac; }
      exec 3>"'"$R"'/out3"; do_wifi_scan; echo "rc=$?" >> "'"$R"'/calls"'
  aplink 5; : > "$R/up"; echo 0x1002 > "$R/sys/class/net/sta0/flags"; : > "$R/calls"; rm -f "$R/scanfail"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=0" "$R/calls" && [ "$(od -An -tx1 "$R/out3" | tr -d " \n")" = 4c030000 ]' \
    "mode ap, its AP up on wlan0: the scan runs beside it (the station's sta0) and the list goes to fd 3"
  check 'grep -qx "lock wlan" "$R/calls" && grep -qx "ifconfig sta0 up" "$R/calls" && grep -q "^supplicant -B -P .* -D nl80211,wext -i sta0 -c " "$R/calls"' \
    "  under the wlan lock: sta0 up, a supplicant of its own on it"
  check 'grep -qx "ctrl_interface=$R/var/run/wpa_scan" "$R/calls" && ! grep -q "network=" "$R/calls"' \
    "  its own control socket (never the keeper's), no network"
  check 'grep -q "^ocbmd wpa -p $R/var/run/wpa_scan sta0 fullscan" "$R/calls" && grep -q "^ocbmd wpa -p $R/var/run/wpa_scan sta0 list" "$R/calls"' \
    "  every channel (fullscan), then its table listed"
  check 'grep -qx "ifconfig sta0 down" "$R/calls" && [ ! -e "$R/tmp/wpa_scan.pid" ] && [ ! -e "$R/tmp/wpa_scan.conf" ] && [ ! -e "$R/var/run/wpa_scan" ]' \
    "  then as it was: the supplicant stopped, its files gone, sta0 down again (it was down)"
  check '! grep -q "ifconfig wlan0" "$R/calls" && grep -q "log wifi_scan: every channel on sta0, its own supplicant: done in" "$R/calls"' \
    "  wlan0 (the AP) untouched; one line with the time"
  check '! grep -q "ocbmd edmac" "$R/calls"' "  no energy detect change without the driver's /proc/mwlan"
  # sta0 as it was before the control directory goes (30 Nov 2026): a keeper started for a hotspot set up meanwhile
  # waits for that directory, so the scan's last step never takes the interface from under the keeper's supplicant.
  : > "$R/calls"; hal "$R" "$sh" "$(printf '%s' "$ws" | sed 's#ifconfig() { echo "ifconfig \$\*"#ifconfig() { [ -d "'"$R"'/var/run/wpa_scan" ] \&\& echo "ifconfig $* (the scan dir there)"#')"
  check 'grep -qx "ifconfig sta0 down (the scan dir there)" "$R/calls"' \
    "  sta0 down again before the scan's control directory goes (a keeper's supplicant waits for that directory)"
  mkdir -p "$R/proc/mwlan"; echo 0x1003 > "$R/sys/class/net/sta0/flags"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "ocbmd edmac sta0" "$R/calls" && ! grep -qx "ifconfig sta0 down" "$R/calls"' \
    "  a link set up and NXP's moal: energy detect off first, as the keeper does; sta0 was up: left up"
  rm -f "$R/etc/ocbm/wifi_link"; rm -f "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=0" "$R/calls" && ! grep -q "ocbmd edmac" "$R/calls"' \
    "no link, no AP up (no phone's wireless CarPlay): the scan runs, energy detect as the firmware has it (regulatory)"
  : > "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=5" "$R/calls" && ! grep -q -e "^supplicant" -e "^killall" "$R/calls" && grep -q "busy, the CarPlay AP holds the station.s interface (no link)" "$R/calls"' \
    "no link, the CarPlay AP up (it holds sta0): busy_ap (5), nothing started, nothing restarted (a FRESH never forces)"
  check '[ ! -e "$R/tmp/wireless_restart" ]' "  and no restart asked for"
  printf 'key=%s\n' "$KEY" > "$R/etc/ocbm/wifi_link"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=4" "$R/calls" && grep -q "busy, an AP holds the station" "$R/calls"' \
    "  the key alone stored, its AP on sta0: busy (1), a link being stored"
  rm -f "$R/etc/ocbm/wifi_link"; : > "$R/tmp/.radio_setup_ap"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=4" "$R/calls"' "  M3's set-up network up: busy (1), not the CarPlay AP"
  rm -f "$R/tmp/.radio_setup_ap"; echo "2.4 6" > "$R/tmp/.radio_ap_link"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=4" "$R/calls"' "  an AP a link raised, still up as the link went (its mark): busy (1), it is not on sta0"
  rm -f "$R/tmp/.radio_ap_link"; mv "$R/usr/sbin/ocbm-wpa_supplicant" "$R/wpa.x"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=3" "$R/calls"' "  no supplicant of OCBM's: none (3), as with no AP up, never a 5 a FORCE could not keep"
  mv "$R/wpa.x" "$R/usr/sbin/ocbm-wpa_supplicant"; rm -rf "$R/sys/class/net/wlan0"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=3" "$R/calls"' "  one wireless interface (no station beside the AP): none (3)"
  mkdir -p "$R/sys/class/net/wlan0/wireless"
  rm -f "$R/up"; : > "$R/scanfail"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=1" "$R/calls" && ! grep -q "sta0 list" "$R/calls" && [ ! -e "$R/tmp/wpa_scan.pid" ] && grep -q ": failed in" "$R/calls"' \
    "  the scan failing: failed (1), no list, the supplicant stopped all the same"
  printf 'key=%s\nssid_hex=6e6574\npsk=\n' "$KEY" > "$R/etc/ocbm/wifi_link"; rm -f "$R/scanfail"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q -e "^lock" -e "^supplicant" "$R/calls"' \
    "  a hotspot set up (the keeper's station, run by hand): busy, never a second supplicant on sta0"
  rm -f "$R/etc/ocbm/wifi_link"
  mkdir -p "$R/tmp/.radio_lock_wlan"; echo $$ > "$R/tmp/.radio_lock_wlan/pid"; : > "$R/calls"
  hal "$R" "$sh" "$ws"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q "^lock" "$R/calls" && grep -q "busy, the wlan lock held" "$R/calls"' \
    "  the wlan lock held by a live bring-up: busy at once (no 30 s wait)"
  rm -rf "$R/tmp/.radio_lock_wlan" "$R/proc/mwlan"

  # FORCE (the owner's "Option B", 30 Nov 2026): in busy_ap's state the session's own restart around the scan, the wlan
  # lock held all through. The supervisor is stood in for by sleep, each of the verb's looks one of its ticks while
  # $R/sup is there: it takes the restart flag; a tick later the session's daemons are gone (its teardown's SIGTERM, then
  # SIGKILL). The AP goes down with the teardown's own function (do_wifi_ap_off: hostapd, its DHCP, sta0 down).
  echo "== radio_hal.sh wifi_scan force (MGMT_WIFI_SCAN FORCE) under $sh"
  fs='lock_take() { echo "lock $1" >> "'"$R"'/calls"; }; caps() { RADIO_BACKEND=mapped; return 0; }; wlan_driver_up() { return 0; }
      ifconfig() { echo "ifconfig $*" >> "'"$R"'/calls"; }; log() { echo "log $*" >> "'"$R"'/calls"; }
      ap_running() { [ -e "'"$R"'/up" ]; }; ap_dhcp_stop() { echo "dhcp stop" >> "'"$R"'/calls"; }
      killall() { echo "killall $*" >> "'"$R"'/calls"; rm -f "'"$R"'/up"; }
      wl_session_live() { [ -e "'"$R"'/session" ]; }
      lock_drop() { echo "lock_drop $1" >> "'"$R"'/calls"; }; do_wifi_ap_on() { echo "ap on" >> "'"$R"'/calls"; }
      sleep() { if [ -e "'"$R"'/ending" ]; then rm -f "'"$R"'/ending" "'"$R"'/session"; echo "sup: the session gone" >> "'"$R"'/calls"
        elif [ -e "'"$R"'/sup" ] && [ -e "'"$R"'/tmp/wireless_restart" ]; then
          echo "sup: $(cat "'"$R"'/tmp/wireless_restart")" >> "'"$R"'/calls"; rm -f "'"$R"'/tmp/wireless_restart"; : > "'"$R"'/ending"; fi; }
      ocbmd() { echo "ocbmd $*" >> "'"$R"'/calls"; case "$*" in *fullscan) [ ! -e "'"$R"'/scanfail" ] ;; *list) printf "L\003\000\000" ;; esac; }
      exec 3>"'"$R"'/out3"; do_wifi_scan force ${CALL:-}; r=$?; [ -n "$_wfd" ] && scan_forced_said; echo "rc=$r" >> "'"$R"'/calls"'
  at() { grep -n -x -m1 "$1" "$R/calls" | cut -d: -f1; }   # the line a call is on
  rm -f "$R/etc/ocbm/wifi_link" "$R/scanfail" "$R/ending"; : > "$R/up"; : > "$R/sup"; : > "$R/session"
  echo 0x1002 > "$R/sys/class/net/sta0/flags"; : > "$R/out3"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=0" "$R/calls" && [ "$(od -An -tx1 "$R/out3" | tr -d " \n")" = 4c030000 ]' \
    "no link, the CarPlay AP up: the scan runs and its list goes to fd 3 (0)"
  check '[ "$(sed -n 1p "$R/calls")" = "lock wlan" ] && [ "$(at "sup: scan")" -lt "$(at "sup: the session gone")" ]' \
    "  the wlan lock first; then the supervisor's restart (the flag's \"scan\") and the session's end"
  check '[ "$(at "sup: the session gone")" -lt "$(at "killall hostapd")" ] && [ "$(at "killall hostapd")" -lt "$(at "dhcp stop")" ] && grep -qx "ifconfig sta0 down" "$R/calls"' \
    "  the AP down only once the session's daemons are gone, as the teardown's own step takes it (hostapd, its DHCP, sta0)"
  check 'grep -q "log wifi AP down" "$R/calls" && [ "$(at "killall hostapd")" -lt "$(grep -n -m1 "^supplicant" "$R/calls" | cut -d: -f1)" ]' \
    "  the scan's supplicant on sta0 after it"
  check 'grep -q "^log wifi_scan: forced: the session ended in [0-9]* ms, the AP down for [0-9]* ms, CarPlay restarting$" "$R/calls"' \
    "  one line, counts and times only: the session's end, the AP down for N ms, CarPlay restarting"
  check '[ ! -e "$R/tmp/wireless_restart" ] && ! grep -q -e "^lock_drop" -e "^ap on" "$R/calls"' \
    "  the flag taken, the lock not let go meanwhile, the AP not raised here (the session's start brings it)"
  : > "$R/up"; : > "$R/session"; : > "$R/scanfail"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=1" "$R/calls" && grep -qx "killall hostapd" "$R/calls" && [ ! -e "$R/tmp/wpa_scan.pid" ] && grep -q "forced: the session ended in" "$R/calls"' \
    "  the scan failing after the AP went down: failed (1), the supplicant stopped (the AP comes back with the session's start)"
  rm -f "$R/scanfail"; : > "$R/up"; : > "$R/session"; : > "$R/calls"
  hal "$R" "$sh" "CALL=call; $fs"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q -e "^sup:" -e "^killall" -e "^supplicant" "$R/calls" && [ ! -e "$R/tmp/wireless_restart" ]' \
    "  in a call (the microphone stream open): busy (1), no restart asked, nothing taken down"
  check 'grep -q "busy, a call" "$R/calls" && ! grep -q forced "$R/calls"' "  said so"
  rm -f "$R/sup"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q -e "^killall" -e "^supplicant" "$R/calls" && [ ! -e "$R/tmp/wireless_restart" ]' \
    "  no supervisor takes the restart (5 s): busy (1), the flag taken back, nothing taken down"
  check 'grep -q "forced: no restart taken in 5 s" "$R/calls"' "  said so"
  : > "$R/sup"; aplink 5; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=0" "$R/calls" && ! grep -q -e "^sup:" -e "^killall" -e "forced" "$R/calls" && [ ! -e "$R/tmp/wireless_restart" ]' \
    "mode ap, its AP on wlan0: FORCE is FRESH, the scan beside it, nothing restarted"
  rm -f "$R/etc/ocbm/wifi_link" "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=0" "$R/calls" && ! grep -q -e "^sup:" -e "^killall" -e "forced" "$R/calls"' \
    "no link, no AP up: FORCE is FRESH, nothing restarted"
  printf 'key=%s\n' "$KEY" > "$R/etc/ocbm/wifi_link"; : > "$R/up"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q -e "^sup:" -e "^killall" "$R/calls"' \
    "the key alone stored, its AP on sta0: busy (1), never forced (a link is stored)"
  rm -f "$R/etc/ocbm/wifi_link"; mkdir -p "$R/tmp/.radio_lock_wlan"; echo $$ > "$R/tmp/.radio_lock_wlan/pid"; : > "$R/calls"
  hal "$R" "$sh" "$fs"
  check 'grep -qx "rc=4" "$R/calls" && ! grep -q -e "^lock" -e "^sup:" -e "^killall" "$R/calls"' \
    "  the wlan lock held by a bring-up: busy at once, as FRESH"
  rm -rf "$R/tmp/.radio_lock_wlan" "$R/up" "$R/sup" "$R/session" "$R/ending"
done
# Round 3 (28 Nov 2026): the hotspot mode's station back in the seam, the AP layer and the payload; none of round 1's
# bench levers for it (the module's words and patch, the join's switches, the keeper's debug mask and miss count).
SCR="$REPO/ccpa/rootfs/script"
check 'grep -q "^do_wifi_sta_up()" "$SCR/radio_hal.sh" && grep -q "^sta_channel()" "$SCR/radio_hal.sh" && grep -q "^ap_follow()" "$SCR/radio_ap_up.sh" && grep -q "^ap_join()" "$SCR/radio_ap_up.sh"' \
  "radio_hal.sh and radio_ap_up.sh: the station's verb and its channel to follow, back"
check '! grep -q -e "bench_sta_" -e "bench sta_" -e "^bench()" -e "^bench_load()" -e "^drv_patch()" -e "^drvdbg()" "$SCR/radio_hal.sh" "$SCR/radio_ap_up.sh" "$SCR/wifi_sta.sh"' \
  "  and none of round 1's station bench levers"
check '[ -e "$SCR/wifi_sta.sh" ] && [ -e "$SCR/wifi_sta_dhcp.sh" ] && WPA_INSTALL_DIR="$T/no_such_wpa_install" bash "$REPO/tools/make_ocbm_installer.sh" --list | grep -qx script/wifi_sta.sh' \
  "the station keeper and its DHCP hook in the tree and in the payload again"
[ "$fails" -eq 0 ] && echo "wifi_link_test: all passed" || { echo "wifi_link_test: $fails FAILED"; exit 1; }
