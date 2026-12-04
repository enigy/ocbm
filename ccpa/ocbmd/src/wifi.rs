//! The Wi-Fi link: the OCBM session over TCP (OCBW v1, crate `ocbm-link`) beside the USB accessory, in one of two modes:
//!
//! - the HOTSPOT mode (MGMT_WIFI_LINK version 1): the adapter joins the phone's hotspot as a Wi-Fi client (the station
//!   keeper `/script/wifi_sta.sh`, its state in [`STA_STATE`]), the head unit is on the same hotspot, and ocbmd listens
//!   on the STATION'S address. Retired on 27 Nov 2026 while the IW416 sent nothing at 2.4 GHz, restored on 28 Nov (the
//!   owner's word) once the cause was found: the chip firmware's energy detect, which `ocbmd edmac` turns off before
//!   any 2.4 GHz use (`edmac.rs`, ADDENDUM 29 of the Wi-Fi link plan);
//! - mode `ap` (ADDENDUM 24, MGMT_WIFI_LINK version 2): the head unit joins the adapter's OWN AP, the one the phone's
//!   CarPlay uses, and reaches ocbmd at the AP's own address. No station, no supplicant.
//!
//! OFF unless [`LINK_FILE`] holds a link key. With none, ocbmd is the USB daemon it was in 2.7.1: no thread, no socket
//! and no file of this module's is opened, and the only differences a host can see are the `CAP_WIFI_LINK` bit,
//! `MGMT_WIFI_LINK` answered, and `"wifi_link":{"mode":"off",..}` in MGMT_INFO.
//!
//! ON (a host set the link up with `MGMT_WIFI_LINK`, over whatever session it had):
//!
//! - hotspot: the keeper keeps the station joined to the hotspot from power-up ([`keeper_restart`] when the hotspot
//!   changes), and the AP follows the station's channel at its start (one radio, radio_ap_up.sh);
//! - mode `ap`: the AP is up from power-up and between phone sessions ([`ApKeep`]), on the band the link keeps; v2's
//!   ACK carries the AP's name and passphrase ([`ap_network`]). A band changed while a mode-ap link exists is ON TRIAL
//!   ([`BAND_TRIAL`], the owner's decision of 27 Nov 2026): the link file keeps the band before (`band_prev=`) until a
//!   Wi-Fi host completes the OCBW handshake while the AP runs the new band ([`ap_runs`]), and with none in time the
//!   box goes back to it by itself (main.rs `Daemon::band_back`). A mode change (hotspot -> ap) is no band change: no
//!   trial;
//! - [`start_listener`]'s thread listens on the station's address (hotspot), or on the AP'S OWN ADDRESS on the AP's
//!   interface (mode `ap`, as the radio seam publishes them), port 7020, only there: never on 0.0.0.0 or another
//!   interface. Handshakes run on threads of their own, at most [`MAX_HANDSHAKES`] at once and one per peer address,
//!   each within `ocbm_link::HANDSHAKE_TIMEOUT`, so a stranger on the network costs only itself;
//! - an authenticated connection becomes a [`Link`]: a reader and a writer thread and two pipes, shaped like the USB
//!   relay's, so the poll loop reads and writes it as it does the accessory. The reader ends the link after
//!   `ocbm_link::DEAD_AFTER` (6 s since 1 Dec 2026, was 3 s) with nothing received; the writer sends a keepalive after
//!   `ocbm_link::KEEPALIVE_AFTER` (1 s) with nothing to send, and ends the link when one write has been stuck 6 s (the
//!   same constant), so a head unit's own Wi-Fi scan, up to 5.6 s of nothing either way, ends no link;
//! - ONE HOST AT A TIME (main.rs `Daemon::admit`): the first host whose HELLO the box takes holds it, over USB or
//!   Wi-Fi, until it leaves (CT_STOP, its link ends, or [`HOLD_SILENCE`] without a frame). A Wi-Fi host refused
//!   meanwhile has its connection closed at once, before any OCBM byte. USB ALWAYS WINS: a USB host's frame takes the
//!   box from a Wi-Fi holder at once (its link closes), and no USB frame is ever dropped. On a driver that serializes
//!   reads and writes (a reader-only start, [`Side::usb_direct`]) a USB host's HELLO, or frames with no HELLO that keep
//!   coming ([`usb_run`]), restart ocbmd for one USB-only start instead, and any other USB frame is set aside.
//!
//! The mDNS advert, on the listener's network, is `mdns.rs`.

use ocbm_link::{LinkKey, Session};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The link key and the mode: a hotspot's `key=` / `ssid_hex=` / `psk=` lines, or mode `ap`'s `key=` / `mode=ap` /
/// `band=` (and `band_prev=` while a band change is on trial), 0600. On flash: kept across reboots and updates, removed
/// by MGMT_WIFI_LINK's clear, OCBM_WIFI_RESET, the go-back to stock and the stock restore (stock runs a passwordless
/// telnetd on its AP, and the hashed hotspot key IS the hotspot's WPA key).
#[cfg(not(test))]
pub const LINK_FILE: &str = "/etc/ocbm/wifi_link";
#[cfg(test)]
pub const LINK_FILE: &str = "/tmp/ocbmd_selftest_wifi_link";
/// The station keeper's state (`wifi_sta.sh`): `iface=`, `state=joining|joined|unsupported`, `channel=`. tmpfs.
#[cfg(not(test))]
pub const STA_STATE: &str = "/tmp/wifi_link_state";
#[cfg(test)]
pub const STA_STATE: &str = "/tmp/ocbmd_selftest_wifi_link_state";
/// One start in plain USB mode, then gone: set when a USB host took the box on a driver that serializes reads and
/// writes ([`crate::AccIo::Direct`]), where the Wi-Fi side's USB reader would keep the loop's writes out.
#[cfg(not(test))]
pub const USB_ONCE_FLAG: &str = "/tmp/ocbmd_usb_once";
#[cfg(test)]
pub const USB_ONCE_FLAG: &str = "/tmp/ocbmd_selftest_usb_once";
/// One start with no CarPlay session without a host (M2), then gone (30 Nov 2026, the owner's decision): set just
/// before a start that took no Wi-Fi host exits to take them again after its USB host ended its session with CT_STOP
/// ([`Side::back_stopped`]: the display off, Close app, Reset connection), so a display-off stop does not page the
/// phone and park it for up to 180 s. tmpfs: a power-up never sees it.
#[cfg(not(test))]
pub const BACK_AFTER_STOP_FLAG: &str = "/tmp/ocbmd_back_after_stop";
#[cfg(test)]
pub const BACK_AFTER_STOP_FLAG: &str = "/tmp/ocbmd_selftest_back_after_stop";
/// The bench's interface lever: the listener binds this interface's address instead of the station's or the AP's (a
/// wired bench over NCM, say). Never the AP's subnet. Read at each look; "off" or empty reads as unset.
#[cfg(not(test))]
const BENCH_IF_FILE: &str = "/tmp/bench_wifi_link_if";
#[cfg(test)]
const BENCH_IF_FILE: &str = "/tmp/ocbmd_selftest_no_such_bench_wifi_link_if";
/// The station keeper and its single-instance lock (a directory: its pid in `pid`; `stopping` holds that pid once a
/// SIGTERM is on its way, the keeper's own trap's or ocbmd's: [`KeeperAt`]).
#[cfg(not(test))]
const KEEPER: &str = "/script/wifi_sta.sh";
#[cfg(test)]
const KEEPER: &str = "/tmp/ocbmd_selftest_no_such_wifi_sta.sh";
#[cfg(not(test))]
const KEEPER_LOCK: &str = "/tmp/.wifi_sta_lock";
#[cfg(test)]
const KEEPER_LOCK: &str = "/tmp/ocbmd_selftest_no_such_wifi_sta_lock";
/// The hotspot mode's fallback (2 Dec 2026, `box_common::flags::WIFI_LINK_FALLBACK`): btd's word that the hotspot link
/// is given up for this boot, a phone handed the AP on the link's channel not having joined it in time. While it is
/// there no keeper is started ([`fallback_on`]); a host's CT_STOP and a new link set-up remove it ([`fallback_clear`]).
#[cfg(not(test))]
const LINK_FALLBACK: &str = box_common::flags::WIFI_LINK_FALLBACK;
#[cfg(test)]
const LINK_FALLBACK: &str = "/tmp/ocbmd_selftest_no_such_wifi_link_fallback";
/// The fallback's lapse (3 Dec 2026, `box_common::flags::WIFI_LINK_FALLBACK_LAPSED`): the flag stood [`LAPSE`] with no
/// host subscribed on any transport, and ocbmd ended it by itself ([`KeeperWatch::lapse_due`]). While it is there btd
/// gives the link up no more this boot; a new link set-up removes it ([`lapsed_clear`]), a host's CT_STOP does not.
#[cfg(not(test))]
const LINK_FALLBACK_LAPSED: &str = box_common::flags::WIFI_LINK_FALLBACK_LAPSED;
#[cfg(test)]
const LINK_FALLBACK_LAPSED: &str = "/tmp/ocbmd_selftest_no_such_wifi_link_fallback_lapsed";
/// The AP's configuration, for its channel: [`AP_SESSION_CONF`] while the AP runs from it, else this flash file.
pub const HOSTAPD_CONF: &str = "/etc/hostapd.conf";
/// The configuration the AP runs from where it followed the station's channel (the hotspot mode, radio_ap_up.sh
/// `ap_follow`, ADDENDUM 6) or took mode `ap`'s band (`ap_band_conf`): hostapd.conf with that channel, `hw_mode` and
/// HT40 side, in tmpfs, there only while that AP is.
#[cfg(not(test))]
pub const AP_SESSION_CONF: &str = "/tmp/hostapd_session.conf";
#[cfg(test)]
pub const AP_SESSION_CONF: &str = "/tmp/ocbmd_selftest_no_such_hostapd_session.conf";
/// Mode `ap`: the radio seam's word on the AP once it serves (`result=ok`, `ap_iface=`, `ap_ip=`; gone with the AP).
#[cfg(not(test))]
const WLAN_STATE: &str = "/tmp/.radio_wlan_state";
#[cfg(test)]
const WLAN_STATE: &str = "/tmp/ocbmd_selftest_no_such_radio_wlan_state";
/// Mode `ap`: the band the running AP was started for, and its channel (radio_ap_up.sh: "<band> <channel>").
#[cfg(not(test))]
pub(crate) const AP_LINK_MARK: &str = "/tmp/.radio_ap_link";
#[cfg(test)]
pub(crate) const AP_LINK_MARK: &str = "/tmp/ocbmd_selftest_radio_ap_link";
/// An AP bring-up or teardown under way: the seam's wlan lock, the AP layer's own.
#[cfg(not(test))]
const AP_BUSY: [&str; 2] = ["/tmp/.radio_lock_wlan", "/tmp/.radio_ap_lock"];
#[cfg(test)]
const AP_BUSY: [&str; 2] = ["/tmp/ocbmd_selftest_no_such_lock_wlan", "/tmp/ocbmd_selftest_no_such_ap_lock"];
/// The root the AP's files are read under for v2's ACK ([`ap_network`]): "" on the adapter.
#[cfg(not(test))]
pub const AP_ROOT: &str = "";
#[cfg(test)]
pub const AP_ROOT: &str = "/tmp/ocbmd_selftest_aproot";

/// Handshakes under way at once, all peers together.
pub const MAX_HANDSHAKES: usize = 4;
/// Authenticated links whose host has not yet sent its HELLO, at once.
pub const MAX_CANDIDATES: usize = 4;
/// A host that holds the box and has sent nothing for this long no longer holds it against another host. The heartbeat
/// grace's figure: a subscribed host beats every second.
pub const HOLD_SILENCE: Duration = Duration::from_secs(10);
/// An authenticated link that sends no HELLO within this long is closed.
pub const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// A reader-only start ([`Side::usb_direct`]) restarts for one USB-only start at a USB host's HELLO, which a host
/// sends first and repeats until its HELLO_ACK, or at USB frames with no HELLO that keep coming ([`usb_run`]): each
/// no more than this after the one before...
pub const USB_LIVE_GAP: Duration = Duration::from_secs(2);
/// ...for at least this long: a host's 1 Hz heartbeat. That host's session outlived an ocbmd relaunch (the
/// supervisor's L2 restart, a respawn): it beats on with no HELLO, and SUBSCRIBEs again at the SEV_HOST_GONE the
/// USB-only start answers a beat with. Anything shorter is set aside, such as a frame left over from before the start
/// that came once its read was posted (the 1 Dec 2026 bench: a CT_STOP or a heartbeat sent the adapter straight back
/// to USB only, and TCP 7020 never stayed open).
pub const USB_LIVE_FOR: Duration = Duration::from_secs(3);
/// A band changed while a link exists is on trial this long from the change's apply (half a second after its ACK), or
/// from ocbmd's start when the trial was kept from before it (a power cut, or ocbmd started again: no clock survives a
/// power cut, so every start gives the new band the whole time): no Wi-Fi host completing the OCBW handshake on the new
/// band by then takes the AP back to the band before. Room for the AP's restart (seconds), the head unit to see its
/// network go and join it again on the new band (Android's scans while it has no network: tens of seconds, INFERRED)
/// and Carlink's next link (a search every few seconds), with margin; short enough that a head unit that sees no 5 GHz
/// network has the adapter back on 2.4 GHz within a drive's first minutes.
pub const BAND_TRIAL: Duration = Duration::from_secs(180);

/// The subnets the station (and the bench's interface lever) must never be on: the box's own AP's and NCM's
/// (box-common `net`).
fn reserved_subnet(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 192 && o[1] == 168 && (o[2] == 43 || o[2] == 50)
}

// ---- the link file ------------------------------------------------------------------------------------------------

/// The band of the adapter's own AP in mode `ap`: v2's last byte, the link file's `band=`, MGMT_INFO's `ap_band`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    /// 2.4 GHz: channel 6, 20 MHz (many head units, the owner's included, see only 2.4 GHz).
    G24,
    /// 5 GHz: hostapd.conf's own channel when it is a non-DFS 5 GHz one (36 on the factory file), else 36.
    G5,
}

impl Band {
    /// v2's byte: 0x02 or 0x05.
    pub fn from_wire(b: u8) -> Option<Band> {
        match b {
            0x02 => Some(Band::G24),
            0x05 => Some(Band::G5),
            _ => None,
        }
    }

    /// "2.4" or "5", as the link file, the AP layer's mark and MGMT_INFO say it.
    pub fn name(self) -> &'static str {
        match self {
            Band::G24 => "2.4",
            Band::G5 => "5",
        }
    }

    /// The band a link file's or the AP layer's word names: "2.4" or "5", nothing else.
    fn named(v: &str) -> Option<Band> {
        match v.trim() {
            "2.4" => Some(Band::G24),
            "5" => Some(Band::G5),
            _ => None,
        }
    }

    /// `channel` is one of this band's: 1-14 at 2.4 GHz, 32 and up at 5 GHz.
    fn holds(self, channel: u32) -> bool {
        match self {
            Band::G24 => (1..=14).contains(&channel),
            Band::G5 => (32..=196).contains(&channel),
        }
    }
}

/// What [`LINK_FILE`] holds: a hotspot (v1), the key alone (v1 with no hotspot, the bench's), or mode `ap` (v2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkConf {
    pub key: LinkKey,
    /// The hotspot's name; empty: the key only, no hotspot (the bench's interface lever), or mode `ap`.
    pub ssid: String,
    /// 64 hex digits (the PBKDF2 hash), or the passphrase, or empty (an open network).
    pub psk: String,
    /// Mode `ap` (v2): the head unit joins the adapter's own AP, on this band; no hotspot. None: v1 (a hotspot, or
    /// the key only).
    pub ap: Option<Band>,
    /// Mode `ap`, a band change on trial ([`BAND_TRIAL`]): the band before it, the last one a Wi-Fi host linked on or
    /// set up first, to go back to. None: nothing to undo (a first set-up, a mode change, a band kept, or one gone
    /// back); always None outside mode `ap`.
    pub band_prev: Option<Band>,
}

impl LinkConf {
    /// Mode `ap` on `band`, with `band_prev` on trial (None: none).
    pub fn on_ap(key: LinkKey, band: Band, band_prev: Option<Band>) -> LinkConf {
        LinkConf { key, ssid: String::new(), psk: String::new(), ap: Some(band), band_prev: band_prev.filter(|p| *p != band) }
    }

    /// The hotspot mode: `ssid` and `psk` as v1 carries them (an empty `ssid`: the key alone).
    pub fn on_hotspot(key: LinkKey, ssid: &str, psk: &str) -> LinkConf {
        LinkConf { key, ssid: ssid.to_string(), psk: psk.to_string(), ap: None, band_prev: None }
    }
}

/// [`LINK_FILE`]'s text: `key=` (64 hex), and with a hotspot `ssid_hex=` (the name's bytes in hex, as the station
/// keeper hands them to wpa_supplicant: no quoting, and no hexdump needed on the adapter) and `psk=` (as received:
/// 64 hex digits, or a passphrase [`parse_provision`] checked, or empty); in mode `ap`, `mode=ap` and `band=`
/// (radio_hal.sh's `link_ap` reads the same lines), and `band_prev=` while a band change is on trial (the shell reads
/// none of it).
pub fn link_file_text(c: &LinkConf) -> String {
    let mut t = format!(
        "# OCBM Wi-Fi link (MGMT_WIFI_LINK). Secret: never into a log, a backup or a stick.\nkey={}\n",
        c.key.to_hex()
    );
    if let Some(b) = c.ap {
        t.push_str(&format!("mode=ap\nband={}\n", b.name()));
        if let Some(p) = c.band_prev {
            t.push_str(&format!("band_prev={}\n", p.name()));
        }
    } else if !c.ssid.is_empty() {
        t.push_str(&format!("ssid_hex={}\npsk={}\n", ocbm_link::hex(c.ssid.as_bytes()), c.psk));
    }
    t
}

/// The link a v2 sets up (`key`, `band`) over the one stored (`now`): a band changed while a mode-ap link exists goes
/// on trial with the band it had (the one before the trial already running, if one is: the last band a host linked
/// on); the band before asked again ends the trial; the same band keeps whatever trial runs. A first set-up, and a
/// mode change (a hotspot's link, or the key alone, before it), have nothing to undo: the head unit joins the AP by
/// hand then, as at a first set-up.
pub fn next_conf(now: Option<&LinkConf>, key: LinkKey, band: Band) -> LinkConf {
    let band_prev = match now.and_then(|c| c.ap.map(|b| (b, c.band_prev))) {
        None => None,
        Some((b, prev)) if b == band => prev,
        Some((_, prev)) if prev == Some(band) => None,
        Some((b, prev)) => Some(prev.unwrap_or(b)),
    };
    LinkConf::on_ap(key, band, band_prev)
}

/// The AP layer's mark (`<band asked> <channel run>`, radio_ap_up.sh) says the AP runs `band`: started for it, and on
/// one of its channels (an AP whose channel hostapd refused runs its own, perhaps of the other band: not this one).
pub fn on_band(mark: &str, band: Band) -> bool {
    let mut w = mark.split_whitespace();
    w.next().and_then(Band::named) == Some(band) && w.next().and_then(|c| c.parse().ok()).is_some_and(|c| band.holds(c))
}

/// A Wi-Fi host that completes the OCBW handshake now does it on `band`: the AP runs it ([`on_band`]) and the listener
/// is the AP's (not the bench lever's interface).
pub fn ap_runs(band: Band) -> bool {
    bench_iface().is_none() && on_band(&std::fs::read_to_string(AP_LINK_MARK).unwrap_or_default(), band)
}

/// The file's text read back: the `key=` line must be 64 hex digits; `ssid_hex=` and `psk=` are optional; `mode=ap`
/// is mode `ap` on its `band=` (2.4 unless 5), with no hotspot whatever else the file holds, and its `band_prev=` (2.4
/// or 5, and not the band itself; else none). Outside mode `ap` no `band_prev`.
pub fn parse_link_file(text: &str) -> Option<LinkConf> {
    let mut key = None;
    let (mut ssid, mut psk) = (String::new(), String::new());
    let (mut ap, mut band, mut prev) = (false, Band::G24, None);
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("key=") {
            key = LinkKey::from_hex(v);
        } else if let Some(v) = l.strip_prefix("ssid_hex=") {
            let v = v.trim();
            let bytes: Option<Vec<u8>> = (0..v.len() / 2).map(|i| u8::from_str_radix(v.get(2 * i..2 * i + 2)?, 16).ok()).collect();
            ssid = bytes.and_then(|b| String::from_utf8(b).ok()).filter(|_| v.len() % 2 == 0)?;
        } else if let Some(v) = l.strip_prefix("psk=") {
            psk = v.to_string();
        } else if let Some(v) = l.strip_prefix("mode=") {
            ap = v.trim() == "ap";
        } else if let Some(v) = l.strip_prefix("band=") {
            band = Band::named(v).unwrap_or(Band::G24);
        } else if let Some(v) = l.strip_prefix("band_prev=") {
            prev = Band::named(v);
        }
    }
    let key = key?;
    Some(if ap { LinkConf::on_ap(key, band, prev) } else { LinkConf::on_hotspot(key, &ssid, &psk) })
}

/// The link as stored, or None (no file, or no valid key: then the link is off, and the line says why).
pub fn read_link_conf(path: &str) -> Option<LinkConf> {
    let text = std::fs::read_to_string(path).ok()?;
    let c = parse_link_file(&text);
    if c.is_none() {
        eprintln!("[ocbmd] wifi: {path} has no valid key= line; the Wi-Fi link stays off");
    }
    c
}

// ---- MGMT_WIFI_LINK -----------------------------------------------------------------------------------------------

/// What `MGMT_WIFI_LINK` asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Provision {
    /// Remove the link: the box is a USB-only box again.
    Clear,
    /// Version 1 (a hotspot, or the key alone) or version 2 (mode `ap` on a band; `band_prev` none: [`next_conf`]
    /// decides it against the link stored).
    Set(LinkConf),
}

/// A WPA key the supplicant's configuration can hold: 64 hex digits (the hash), or a passphrase of 8..=63 printable
/// ASCII without `"` (wpa_supplicant's quoted string would end there), or empty (an open network).
fn psk_storable(psk: &str) -> bool {
    psk.is_empty()
        || (psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit()))
        || ((8..=63).contains(&psk.len()) && psk.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'"'))
}

/// `MGMT_WIFI_LINK`'s body (after the verb): empty = [`Provision::Clear`], else
/// `[ver 1][key 32][ssid_len u8][ssid][psk_len u8][psk]`, or v2, mode `ap`: `[ver 2][key 32][band u8]` (35 B with the
/// verb; band 0x02 or 0x05). Refuses anything the file or the supplicant could not hold (MGMT_ACK status 1).
pub fn parse_provision(body: &[u8]) -> Result<Provision, &'static str> {
    if body.is_empty() {
        return Ok(Provision::Clear);
    }
    if body[0] == 2 {
        if body.len() != 34 {
            return Err("a v2 that is not 35 B");
        }
        let key: [u8; 32] = body[1..33].try_into().map_err(|_| "a v2 that is not 35 B")?;
        let band = Band::from_wire(body[33]).ok_or("a v2 with an unknown band")?;
        return Ok(Provision::Set(LinkConf::on_ap(LinkKey(key), band, None)));
    }
    if body[0] != 1 {
        return Err("an unknown version");
    }
    let key: [u8; 32] = body.get(1..33).ok_or("a short key")?.try_into().map_err(|_| "a short key")?;
    let sl = *body.get(33).ok_or("no ssid length")? as usize;
    let ssid = body.get(34..34 + sl).ok_or("a short ssid")?;
    let pl = *body.get(34 + sl).ok_or("no psk length")? as usize;
    let psk = body.get(35 + sl..35 + sl + pl).ok_or("a short psk")?;
    if body.len() != 35 + sl + pl {
        return Err("trailing bytes");
    }
    let ssid = std::str::from_utf8(ssid).map_err(|_| "an ssid that is not UTF-8")?;
    let psk = std::str::from_utf8(psk).map_err(|_| "a psk that is not UTF-8")?;
    if ssid.len() > 32 || ssid.chars().any(|c| c == '\n' || c == '\r' || c == '\0') {
        return Err("an ssid the file cannot hold");
    }
    if !psk_storable(psk) {
        return Err("a psk that is neither 64 hex digits nor an 8-63 character passphrase");
    }
    if ssid.is_empty() && !psk.is_empty() {
        return Err("a psk without an ssid");
    }
    Ok(Provision::Set(LinkConf::on_hotspot(LinkKey(key), ssid, psk)))
}

// ---- mode `ap`: the AP the head unit joins ---------------------------------------------------------------------------

/// A WPA passphrase radio_ap_up.sh's `ap_passphrase` would keep: 8..=63 printable ASCII, and none of the defaults it
/// counts as missing (stock's 12345678, an older OCBM's "carplay" + the AP interface's 4 hex: any 4 hex here).
fn ap_psk_good(p: &str) -> bool {
    let known = p == "12345678" || p.strip_prefix("carplay").is_some_and(|s| s.is_empty() || (s.len() == 4 && s.bytes().all(|b| b.is_ascii_hexdigit())));
    (8..=63).contains(&p.len()) && p.bytes().all(|b| (b' '..=b'~').contains(&b)) && !known
}

/// The AP the head unit joins in mode `ap`, for v2's ACK: the adapter's name, which the AP takes as its ssid
/// (`/etc/carplay_ident`, radio_hal.sh's box_name, decided once), and the AP's WPA2 passphrase as radio_ap_up.sh keeps
/// it: hostapd.conf's when good; else, as its ap_passphrase would choose at the AP's next configuration, the one OCBM
/// kept (`/etc/ocbm/wifi_psk`), or a new random one, kept there for it first. Err (v2 refused,
/// nothing stored): no decided name yet, or the AP layer writing its configuration this very moment.
pub fn ap_network(root: &str) -> Result<(String, String), &'static str> {
    let read = |f: &str| std::fs::read_to_string(format!("{root}/{f}")).unwrap_or_default();
    let name = read("etc/carplay_ident").lines().next().unwrap_or("").trim().to_string();
    if !name.starts_with("CarLink-") || name.len() > 32 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("no name decided yet");
    }
    if let Some(p) = read("etc/hostapd.conf").lines().find_map(|l| l.strip_prefix("wpa_passphrase=")).filter(|p| ap_psk_good(p)) {
        return Ok((name, p.to_string()));
    }
    if std::path::Path::new(&format!("{root}/tmp/.radio_ap_lock")).exists() {
        return Err("the AP layer is writing");
    }
    // As ap_passphrase reads it, `tr -cd ' -~' | head -c 63`. Not /etc/wifi_password, its next: a new one kept in
    // wifi_psk comes first for it.
    let kept: String = read("etc/ocbm/wifi_psk").chars().filter(|c| (' '..='~').contains(c)).take(63).collect();
    if ap_psk_good(&kept) {
        return Ok((name, kept));
    }
    let p = ocbm_link::hex(&ocbm_link::random32().map_err(|_| "no randomness")?)[..20].to_string();
    write_0600(&format!("{root}/etc/ocbm/wifi_psk"), &format!("{p}\n")).map_err(|_| "not kept")?;
    Ok((name, p))
}

/// `text` into `path`, 0600, through a synced temporary and a rename; the temporary goes on failure.
fn write_0600(path: &str, text: &str) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = format!("{path}.tmp");
    let written = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Carry a set-up out on flash: [`LINK_FILE`] written 0600 through a synced temporary and a rename (`Some`), or removed
/// (`None`). Either way, once done, the hotspot's address the station keeper kept beside it (`<path>_bssid`, ADDENDUM
/// 11) goes: a new set-up learns its hotspot's address afresh (the owner's rule, 25 Nov 2026). The hotspot's last
/// channel and the station's own address (`_channel`, `_sta`) stay: hints for the keeper, removed with the link by
/// OCBM_WIFI_RESET, the go-back and the stock restore.
pub fn store(c: Option<&LinkConf>, path: &str) -> std::io::Result<()> {
    let done = match c {
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Some(c) => {
            if let Some(dir) = std::path::Path::new(path).parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            write_0600(path, &link_file_text(c))
        }
    };
    if done.is_ok() {
        let _ = std::fs::remove_file(format!("{path}_bssid"));
    }
    done
}

// ---- the station keeper (the hotspot mode) ----------------------------------------------------------------------------

/// Where the station keeper is and how ocbmd starts it: its script, its lock directory, the /proc its pid is looked up
/// in, the link file whose hotspot it keeps, the box log its lines go to, the command in front of the script and the
/// environment beside it. The adapter's is [`KeeperAt::adapter`]; the tests' are scratch ones.
#[derive(Clone, Debug)]
pub struct KeeperAt {
    pub script: String,
    pub lock: String,
    pub proc_dir: String,
    pub link: String,
    pub log: String,
    pub run: Vec<String>,
    pub env: Vec<(String, String)>,
    /// btd's fallback flag ([`LINK_FALLBACK`]).
    pub fallback: String,
    /// The fallback's lapse marker ([`LINK_FALLBACK_LAPSED`]).
    pub lapsed: String,
}

impl KeeperAt {
    /// `setsid sh /script/wifi_sta.sh`, as ocbm_boot.sh starts it (under test: paths that do not exist).
    pub fn adapter() -> KeeperAt {
        KeeperAt {
            script: KEEPER.into(),
            lock: KEEPER_LOCK.into(),
            proc_dir: "/proc".into(),
            link: LINK_FILE.into(),
            log: "/tmp/box.log".into(),
            run: vec!["setsid".into(), "sh".into()],
            env: Vec::new(),
            fallback: LINK_FALLBACK.into(),
            lapsed: LINK_FALLBACK_LAPSED.into(),
        }
    }
}

/// Whether the hotspot link is given up for this boot: btd's fallback flag there (`k.fallback`). One stat, no read.
pub fn fallback_on(k: &KeeperAt) -> bool {
    std::path::Path::new(&k.fallback).exists()
}

/// btd's fallback flag removed (`why`: a host's CT_STOP, a new link set-up), said when there was one: true then. The
/// link file is untouched; a keeper may start again, and the AP follows the station again from its next start.
pub fn fallback_clear(k: &KeeperAt, why: &str) -> bool {
    match std::fs::remove_file(&k.fallback) {
        Ok(()) => {
            eprintln!(
                "[ocbmd] wifi: the hotspot link's fallback for this boot is over ({why}): a station keeper may run again, \
                 and the AP follows the station from its next start"
            );
            true
        }
        Err(_) => false,
    }
}

/// When btd wrote its fallback flag (its mtime, which also tells one flag from the next), if it is there. One stat.
pub fn fallback_since(k: &KeeperAt) -> Option<std::time::SystemTime> {
    let m = std::fs::metadata(&k.fallback).ok()?;
    Some(m.modified().unwrap_or_else(|_| std::time::SystemTime::now()))
}

/// The fallback's lapse marked ([`LINK_FALLBACK_LAPSED`]), before its flag goes: btd gives the link up no more this
/// boot.
pub fn lapsed_mark(k: &KeeperAt) -> std::io::Result<()> {
    std::fs::write(&k.lapsed, b"1\n")
}

/// The lapse marker removed (`why`: a new link set-up), said when there was one: the link may be given up again.
pub fn lapsed_clear(k: &KeeperAt, why: &str) -> bool {
    match std::fs::remove_file(&k.lapsed) {
        Ok(()) => {
            eprintln!("[ocbmd] wifi: the hotspot link's fallback had lapsed this boot; after {why} btd may give it up again");
            true
        }
        Err(_) => false,
    }
}

/// What holds the keeper's lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeper {
    /// No keeper: no lock, or a stale one (its pid gone, a zombie, or now another process's).
    None,
    Running(i32),
    /// SIGTERMed (the lock's `stopping` names its pid): stopping its supplicant, its monitor and its DHCP client.
    Stopping(i32),
}

/// The keeper's lock as `k` finds it, no fork. Its pid is a keeper's while its command line names the script (a
/// zombie's reads empty; a pid the kernel gave another process names something else), or, with no /proc entry to read
/// (a host without /proc), while it lives. A stale lock never counts, and its pid is never signalled.
pub fn keeper_at(k: &KeeperAt) -> Keeper {
    let pid_in = |f: &str| std::fs::read_to_string(format!("{}/{f}", k.lock)).ok().and_then(|s| s.trim().parse::<i32>().ok()).filter(|p| *p > 1);
    let Some(pid) = pid_in("pid") else { return Keeper::None };
    let name = std::path::Path::new(&k.script).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let keeper = match std::fs::read(format!("{}/{pid}/cmdline", k.proc_dir)) {
        Ok(cmd) => !name.is_empty() && cmd.windows(name.len()).any(|w| w == name.as_bytes()),
        // SAFETY: kill(2) with signal 0 sends nothing: it asks whether the pid exists.
        Err(_) => (unsafe { libc::kill(pid, 0) }) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM),
    };
    match keeper {
        false => Keeper::None,
        true if pid_in("stopping") == Some(pid) => Keeper::Stopping(pid),
        true => Keeper::Running(pid),
    }
}

/// One keeper stop or start at a time: MGMT_WIFI_LINK's restarts and the watch's starts ([`KeeperWatch`]).
static KEEPER_TURN: Mutex<()> = Mutex::new(());
/// A watch's start asked and not yet run.
static KEEPER_ASKED: AtomicBool = AtomicBool::new(false);

/// How long a keeper's stop is waited for before the next one is started anyway (that one waits for it itself, 30 s
/// more). The keeper acts on SIGTERM once the command it runs ends (its 2 s tick's sleep; a look's scan, 10 s at most;
/// a host's scan of every channel, 15 s), then stops its supplicant, its monitor and its DHCP client (2 s each at most).
/// 30 Nov 2026: 3 s were waited, and a keeper still stopping then took the next one for a running one.
pub const KEEPER_STOP_WAIT: Duration = Duration::from_secs(30);

/// The link file holds a hotspot (the hotspot mode with one: what ocbm_boot.sh starts a keeper for).
fn hotspot_in(link: &str) -> bool {
    std::fs::read_to_string(link).ok().and_then(|t| parse_link_file(&t)).is_some_and(|c| c.ap.is_none() && !c.ssid.is_empty())
}

/// SIGTERM to the keeper, its lock marked `stopping` first (a keeper started meanwhile then waits for it instead of
/// leaving it the lock), then up to [`KEEPER_STOP_WAIT`] until it is gone. How long it took (the bound: still there);
/// None: no keeper to stop.
fn keeper_stop(k: &KeeperAt) -> Option<Duration> {
    let pid = match keeper_at(k) {
        Keeper::None => return None,
        Keeper::Running(p) | Keeper::Stopping(p) => p,
    };
    let _ = std::fs::write(format!("{}/stopping", k.lock), format!("{pid}\n"));
    eprintln!("[ocbmd] wifi: stopping the station keeper (pid {pid})");
    // SAFETY: kill(2) on a pid keeper_at found to be the keeper's.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t = Instant::now();
    while matches!(keeper_at(k), Keeper::Running(p) | Keeper::Stopping(p) if p == pid) {
        if t.elapsed() >= KEEPER_STOP_WAIT {
            eprintln!(
                "[ocbmd] wifi: the station keeper (pid {pid}) has not stopped in {} s: the next one takes over once it has",
                KEEPER_STOP_WAIT.as_secs()
            );
            return Some(t.elapsed());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("[ocbmd] wifi: the station keeper (pid {pid}) stopped in {} ms", t.elapsed().as_millis());
    Some(t.elapsed())
}

/// Start the keeper as ocbm_boot.sh does, its lines into the box log. Fire and forget: ocbmd ignores SIGCHLD, so
/// nothing may wait on the child.
fn keeper_start(k: &KeeperAt) {
    if !std::path::Path::new(&k.script).exists() {
        eprintln!("[ocbmd] wifi: no {}: no station keeper on this adapter", k.script);
        return;
    }
    let log = || std::fs::OpenOptions::new().append(true).create(true).open(&k.log).ok();
    let (out, err) = match (log(), log()) {
        (Some(o), Some(e)) => (std::process::Stdio::from(o), std::process::Stdio::from(e)),
        _ => (std::process::Stdio::null(), std::process::Stdio::null()),
    };
    let Some((prog, args)) = k.run.split_first() else { return };
    let mut c = std::process::Command::new(prog);
    c.args(args).arg(&k.script).envs(k.env.iter().map(|(a, b)| (a, b)));
    match c.stdin(std::process::Stdio::null()).stdout(out).stderr(err).spawn() {
        Ok(_) => eprintln!("[ocbmd] wifi: station keeper started"),
        Err(e) => eprintln!("[ocbmd] wifi: could not start the station keeper ({e})"),
    }
}

/// MGMT_WIFI_LINK changed the hotspot: the running keeper stopped (it stops its supplicant and DHCP client itself),
/// waited for until it is gone, then one started for the link as stored when this runs (none when it holds no
/// hotspot), so set-ups in quick succession end on the last. On a thread of its own: the poll loop never waits on it.
pub fn keeper_restart(k: KeeperAt) {
    let _ = std::thread::Builder::new().name("wifi-keeper".into()).stack_size(64 * 1024).spawn(move || keeper_restart_now(&k));
}

/// The restart in the caller's thread: how long the keeper before took to stop (None: none ran).
pub fn keeper_restart_now(k: &KeeperAt) -> Option<Duration> {
    let _turn = KEEPER_TURN.lock().unwrap_or_else(|e| e.into_inner());
    let stopped = keeper_stop(k);
    if !hotspot_in(&k.link) {
        eprintln!("[ocbmd] wifi: station keeper stopped; no hotspot to join");
        return stopped;
    }
    if fallback_on(k) {
        eprintln!("[ocbmd] wifi: station keeper stopped; the hotspot link is given up for this boot (btd's fallback): none started");
        return stopped;
    }
    keeper_start(k);
    stopped
}

/// The watch's start ([`KeeperWatch`]): looked at again in its turn (a restart may have started one meanwhile); none
/// there, or one stopping, and a hotspot stored: one started, which takes over from the one stopping once it has gone.
pub fn keeper_ensure(k: KeeperAt) {
    if KEEPER_ASKED.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::thread::Builder::new().name("wifi-keeper".into()).stack_size(64 * 1024).spawn(move || keeper_ensure_now(&k)).is_err() {
        KEEPER_ASKED.store(false, Ordering::Release);
    }
}

pub fn keeper_ensure_now(k: &KeeperAt) {
    let _turn = KEEPER_TURN.lock().unwrap_or_else(|e| e.into_inner());
    KEEPER_ASKED.store(false, Ordering::Release);
    if !hotspot_in(&k.link) || fallback_on(k) {
        return;
    }
    match keeper_at(k) {
        Keeper::Running(_) => return,
        Keeper::Stopping(pid) => eprintln!(
            "[ocbmd] wifi: the station keeper (pid {pid}) is stopping and a hotspot is set up: starting the next, which takes over once it has gone"
        ),
        Keeper::None => eprintln!("[ocbmd] wifi: no station keeper runs and a hotspot is set up: starting one"),
    }
    keeper_start(k);
}

/// The hotspot mode: a keeper runs while the link holds a hotspot. Looked for every [`KEEPER_LOOK`] (the lock's pid
/// and its /proc entry read, no fork), the first look [`KEEPER_FIRST`] after this start of ocbmd or the hotspot's
/// set-up (ocbm_boot.sh starts one at power-up, MGMT_WIFI_LINK's restart another). None there, or one stopping: one
/// started ([`keeper_ensure`]), and should it be gone again at the next look, the one after waits twice as long (5 min
/// at most). 30 Nov 2026: a restart's keeper had left, and none ran until the next boot.
#[derive(Default)]
pub struct KeeperWatch {
    next: Option<Instant>,
    starts: u32,
    /// No keeper's script on this adapter: said once, never looked for again this start.
    pub off: bool,
    /// The hotspot link given up for this boot (btd's fallback) at the last look: said once, no keeper started.
    pub parked: bool,
    /// btd's fallback flag as this start of ocbmd follows it for its lapse; None while no flag is seen.
    fb: Option<FallbackWindow>,
}

pub const KEEPER_FIRST: Duration = Duration::from_secs(30);
pub const KEEPER_LOOK: Duration = Duration::from_secs(10);
const KEEPER_LOOK_MAX: Duration = Duration::from_secs(300);

/// How long btd's fallback flag may stand with no host subscribed on any transport before ocbmd ends it by itself
/// (3 Dec 2026): a Carlink with the USB bridge attaches within its own 6 s + 20 s search; one without it reaches the
/// adapter only over the hotspot link, which the fallback cut, and can send no CT_STOP.
pub const LAPSE: Duration = Duration::from_secs(60);

/// btd's fallback flag as ocbmd follows it for its lapse: the flag's time (its mtime, which tells one flag from the
/// next), when its [`LAPSE`] is over, whether a host held it (no lapse then), and whether its lapse was tried (once).
#[derive(Clone, Copy, Debug)]
struct FallbackWindow {
    flag: std::time::SystemTime,
    until: Instant,
    held: bool,
    tried: bool,
}

impl KeeperWatch {
    /// A look due now: a hotspot stored and its time come. With none, nothing until KEEPER_FIRST after one is.
    pub fn due(&mut self, now: Instant, hotspot: bool) -> bool {
        if !hotspot || self.off {
            self.next = None;
            return false;
        }
        match self.next {
            None => {
                self.next = Some(now + KEEPER_FIRST);
                false
            }
            Some(t) => now >= t,
        }
    }

    /// What a look found: a keeper running, or none (one is being started): the next look's time. No fallback flag
    /// there: nothing of one is followed.
    pub fn seen(&mut self, now: Instant, running: bool) {
        self.starts = if running { 0 } else { self.starts.saturating_add(1) };
        let wait = if running { KEEPER_LOOK } else { (KEEPER_LOOK * (1u32 << self.starts.min(5))).min(KEEPER_LOOK_MAX) };
        self.next = Some(now + wait);
        self.fb = None;
    }

    /// A look that found the link given up for this boot (btd's fallback): no keeper started, the next look in
    /// [`KEEPER_LOOK`] (a keeper goes again within that once the flag goes), no back-off counted. True the first time
    /// in a row: the caller says it.
    pub fn parked_at(&mut self, now: Instant) -> bool {
        self.next = Some(now + KEEPER_LOOK);
        self.starts = 0;
        !std::mem::replace(&mut self.parked, true)
    }

    /// The window of the fallback flag written at `flag`, begun at its first sight (`now`; `wall`: the wall clock then;
    /// `up`: how long this start of ocbmd has run) and kept while that flag stands: over [`LAPSE`] after the flag's
    /// time, whatever comes meanwhile. A flag older than this start begins held: this ocbmd saw only part of its
    /// window, and a host may have attached before it began (its restart for a USB host's HELLO, or after one's
    /// session).
    fn window(
        &mut self,
        now: Instant,
        wall: std::time::SystemTime,
        up: Duration,
        flag: std::time::SystemTime,
    ) -> &mut FallbackWindow {
        if self.fb.is_some_and(|w| w.flag != flag) {
            self.fb = None;
        }
        self.fb.get_or_insert_with(|| {
            let age = wall.duration_since(flag).unwrap_or(Duration::ZERO);
            let held = age > up;
            if held {
                eprintln!(
                    "[ocbmd] wifi: btd's fallback flag is {} s old and this start of ocbmd {} s: a host may have \
                     attached before it, so the fallback does not lapse",
                    age.as_secs(),
                    up.as_secs()
                );
            }
            FallbackWindow { flag, until: now + LAPSE.saturating_sub(age), held, tried: false }
        })
    }

    /// A host attached while the fallback flag written at `flag` stands (its CT_SUBSCRIBE over any transport, or one
    /// subscribed over USB at a look): its window is held, and the fallback stays as before, until a host's CT_STOP, a
    /// new link set-up or a reboot. True the first time.
    pub fn hold(
        &mut self,
        now: Instant,
        wall: std::time::SystemTime,
        up: Duration,
        flag: std::time::SystemTime,
    ) -> bool {
        !std::mem::replace(&mut self.window(now, wall, up, flag).held, true)
    }

    /// A look that found the fallback flag written at `flag` (with [`KeeperWatch::parked_at`]): true once, when its
    /// window is over and no host held it; the caller ends the fallback. Until then the next look comes at the
    /// window's end at the latest, so the lapse is on time; nothing runs between looks.
    pub fn lapse_due(
        &mut self,
        now: Instant,
        wall: std::time::SystemTime,
        up: Duration,
        flag: std::time::SystemTime,
    ) -> bool {
        let w = self.window(now, wall, up, flag);
        if w.held || w.tried {
            return false;
        }
        if now >= w.until {
            w.tried = true;
            return true;
        }
        let until = w.until;
        self.next = Some(self.next.map_or(until, |n| n.min(until)));
        false
    }
}

// ---- the station's state ------------------------------------------------------------------------------------------

/// The station as the keeper last published it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sta {
    pub iface: String,
    pub joined: bool,
    /// The hotspot's channel while joined, else 0.
    pub channel: u32,
    /// No station on this unit (one wireless interface, or no mapped backend): the keeper's `state=unsupported`.
    pub none: bool,
}

/// [`STA_STATE`]'s text: `iface=`, `state=joined|joining|unsupported`, `channel=`.
pub fn parse_sta_state(text: &str) -> Sta {
    let mut s = Sta::default();
    for l in text.lines() {
        if let Some(v) = l.strip_prefix("iface=") {
            s.iface = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("state=") {
            s.joined = v.trim() == "joined";
            s.none = v.trim() == "unsupported";
        } else if let Some(v) = l.strip_prefix("channel=") {
            s.channel = v.trim().parse().unwrap_or(0);
        }
    }
    if !s.joined {
        s.channel = 0;
    }
    s
}

pub fn read_sta(path: &str) -> Option<Sta> {
    std::fs::read_to_string(path).ok().map(|t| parse_sta_state(&t))
}

/// M2 (ADDENDUM 9): there while the adapter's own session runs with no host attached. The AP's start then gives the
/// station a head start (radio_ap_up.sh), and the keeper looks for the hotspot more often (wifi_sta.sh).
#[cfg(not(test))]
pub const PARKED_FLAG: &str = "/tmp/wifi_self_parked";
#[cfg(test)]
pub const PARKED_FLAG: &str = "/tmp/ocbmd_selftest_wifi_self_parked";

pub fn set_parked(on: bool) {
    if on {
        let _ = std::fs::write(PARKED_FLAG, b"1\n");
    } else {
        let _ = std::fs::remove_file(PARKED_FLAG);
    }
}

/// The keeper's `elsewhere=<channel> <uptime s>` (ADDENDUM 9): two looks in a row heard the hotspot on that channel,
/// one an AP may use, while the AP runs on another and the station is not on the hotspot. The channel, when the keeper
/// said it within `fresh` s of `now_s`.
pub fn elsewhere(text: &str, now_s: u64, fresh: u64) -> Option<u32> {
    let (ch, at) = text.lines().find_map(|l| l.strip_prefix("elsewhere="))?.trim().split_once(' ')?;
    let (ch, at): (u32, u64) = (ch.parse().ok()?, at.trim().parse().ok()?);
    (ch != 0 && at <= now_s + 1 && now_s.saturating_sub(at) <= fresh).then_some(ch)
}

/// The IPv4 address and netmask of `iface`, if it has one.
pub fn iface_v4(iface: &str) -> Option<(Ipv4Addr, Ipv4Addr)> {
    if iface.is_empty() {
        return None;
    }
    v4_where(|name, _| name == iface)
}

/// The netmask of the interface holding `ip`.
pub fn mask_of(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    v4_where(|_, a| a == ip).map(|(_, m)| m)
}

/// The first IPv4 address (and its netmask) whose interface name and address pass `pick`.
fn v4_where(pick: impl Fn(&str, Ipv4Addr) -> bool) -> Option<(Ipv4Addr, Ipv4Addr)> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list freed below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return None;
    }
    let mut found = None;
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: `cur` walks the list getifaddrs returned; each name is a C string.
        let ifa = unsafe { &*cur };
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_string_lossy();
        // SAFETY: a non-null ifa_addr points at a sockaddr; AF_INET ones (and their netmasks) are sockaddr_in.
        if !ifa.ifa_addr.is_null() && i32::from(unsafe { (*ifa.ifa_addr).sa_family }) == libc::AF_INET {
            let ip = Ipv4Addr::from(u32::from_be(unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) }.sin_addr.s_addr));
            if pick(&name, ip) {
                let mask = if ifa.ifa_netmask.is_null() {
                    Ipv4Addr::new(255, 255, 255, 0)
                } else {
                    Ipv4Addr::from(u32::from_be(unsafe { &*(ifa.ifa_netmask as *const libc::sockaddr_in) }.sin_addr.s_addr))
                };
                found = Some((ip, mask));
                break;
            }
        }
        cur = ifa.ifa_next;
    }
    // SAFETY: the list getifaddrs returned.
    unsafe { libc::freeifaddrs(head) };
    found
}

/// The channel the AP is configured for (hostapd.conf `channel=`), 0 when unreadable.
pub fn ap_channel(conf: &str) -> u32 {
    conf.lines().find_map(|l| l.strip_prefix("channel=")).and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// The text of the configuration the AP runs from: `session`'s while it is there, else `flash`'s; "" when neither reads.
pub fn ap_conf_text(session: &str, flash: &str) -> String {
    std::fs::read_to_string(session).or_else(|_| std::fs::read_to_string(flash)).unwrap_or_default()
}

/// What the bench's interface lever names, if anything.
fn bench_iface() -> Option<String> {
    let v = std::fs::read_to_string(BENCH_IF_FILE).ok()?;
    let v = v.trim();
    (!v.is_empty() && v != "off").then(|| v.to_string())
}

/// Mode `ap`: the AP's own address on the AP's interface, port 7020, from the radio seam's word on the AP (`state`:
/// `result=ok`, `ap_iface=`, `ap_ip=`), and only while that interface holds that address (`addr_of`); never loopback,
/// 0.0.0.0 or NCM's subnet (ADDENDUM 24 item 2: the AP side, reversed from the hotspot mode's rule).
pub fn ap_bind(state: &str, addr_of: impl Fn(&str) -> Option<Ipv4Addr>) -> Option<(SocketAddrV4, String)> {
    let get = |k: &str| state.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    let (iface, ip): (&str, Ipv4Addr) = (get("ap_iface=")?, get("ap_ip=")?.parse().ok()?);
    let o = ip.octets();
    if get("result=")? != "ok" || iface.is_empty() || ip.is_loopback() || ip.is_unspecified() || o[..3] == [192, 168, 50] {
        return None;
    }
    (addr_of(iface)? == ip).then(|| (SocketAddrV4::new(ip, ocbm_link::PORT), iface.to_string()))
}

/// Where the listener should be now, port 7020, and on which interface: the interface the bench's lever names
/// (`bench`), else in mode `ap` (`ap`) the AP's ([`ap_bind`]), else the station's while it is joined (`sta`, the
/// hotspot mode). None while there is none, and for a station's or the lever's address on the AP's or NCM's subnet.
pub fn listen_addr(bench: Option<&str>, sta: Option<&Sta>, ap: bool) -> Option<(SocketAddrV4, String)> {
    let iface = match bench {
        Some(i) => i.to_string(),
        None if ap => {
            return ap_bind(&std::fs::read_to_string(WLAN_STATE).unwrap_or_default(), |i| iface_v4(i).map(|(ip, _)| ip))
        }
        None => sta.filter(|s| s.joined).map(|s| s.iface.clone())?,
    };
    let (ip, _) = iface_v4(&iface)?;
    if reserved_subnet(ip) || ip.is_loopback() || ip.is_unspecified() {
        return None;
    }
    Some((SocketAddrV4::new(ip, ocbm_link::PORT), iface))
}

/// Take connections from `iface` only (SO_BINDTODEVICE): under Linux's weak-host model a socket bound to one
/// interface's address answers that address arriving on any interface, the AP's and USB's network included, so the
/// address alone does not keep a client of the box's own AP out (the review of 24 Nov, I). Nothing elsewhere (macOS,
/// the tests' host, has no such option and no such need here).
pub fn only_on(l: &TcpListener, iface: &str) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let name = std::ffi::CString::new(iface).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        let len = name.as_bytes_with_nul().len() as libc::socklen_t;
        // SAFETY: SO_BINDTODEVICE on the listener's own socket, with the interface's NUL-terminated name.
        if unsafe { libc::setsockopt(l.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, name.as_ptr().cast(), len) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    let _ = (l, iface);
    Ok(())
}

// ---- the state the threads share ------------------------------------------------------------------------------------

/// What the listener, the mDNS advert and the daemon share.
pub struct Shared {
    /// The link key new handshakes use; None stops the listener.
    pub key: Mutex<Option<LinkKey>>,
    /// Where the listener is bound now (the mDNS advert's address and port), None while it is not.
    pub bound: Mutex<Option<SocketAddrV4>>,
    /// Set to end the listener and the advert for good (the link was removed).
    pub stop: AtomicBool,
    /// Mode `ap`: the listener takes the AP's address ([`listen_addr`]), else the station's; it follows a change
    /// within its look (1 s).
    pub ap: AtomicBool,
    /// While `crate::mono_ms()` is below this, a host holds the box ([`HOLD_SILENCE`] after its last frame): a new
    /// connection is closed before the box's hello, which Carlink reads as "busy", not as a wrong key (notes, 3b).
    pub busy_until_ms: AtomicU64,
    next_id: AtomicU64,
    handshakes: AtomicUsize,
    inflight: Mutex<Vec<IpAddr>>,
    refused: AtomicU64,
}

impl Shared {
    pub fn new(key: Option<LinkKey>) -> Arc<Self> {
        Arc::new(Shared {
            key: Mutex::new(key),
            bound: Mutex::new(None),
            stop: AtomicBool::new(false),
            ap: AtomicBool::new(false),
            busy_until_ms: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            handshakes: AtomicUsize::new(0),
            inflight: Mutex::new(Vec::new()),
            refused: AtomicU64::new(0),
        })
    }

    pub fn key(&self) -> Option<LinkKey> {
        self.key.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_key(&self, k: Option<LinkKey>) {
        *self.key.lock().unwrap_or_else(|e| e.into_inner()) = k;
    }

    pub fn bound(&self) -> Option<SocketAddrV4> {
        *self.bound.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A connection whose host proved the link key: the loop makes it a [`Link`].
pub struct Authed {
    pub id: u64,
    pub peer: SocketAddr,
    pub stream: TcpStream,
    pub session: Session,
}

/// Where the listener binds.
#[cfg_attr(not(test), allow(dead_code))]
pub enum Bind {
    /// The station's address as it comes and goes, the AP's in mode `ap`, or the bench lever's interface's
    /// ([`listen_addr`]).
    Station,
    /// A fixed address (the tests: loopback, port 0).
    Fixed(SocketAddr),
}

/// The listener's end the loop holds: authenticated connections, and a pipe that is readable when one is waiting.
pub struct Listener {
    pub rx: mpsc::Receiver<Authed>,
    pub wake: File,
    /// The address bound, for [`Bind::Fixed`] (the tests read their port here).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fixed: Option<SocketAddr>,
}

impl Listener {
    /// Empty the wake pipe (the caller then takes every connection waiting in `rx`).
    pub fn drain_wake(&mut self) {
        let mut b = [0u8; 64];
        while matches!((&self.wake).read(&mut b), Ok(n) if n > 0) {}
    }
}

/// A short peer description for the box log: the last octet, as btd logs a station's address (`..7`).
pub fn peer_short(p: &SocketAddr) -> String {
    match p.ip() {
        IpAddr::V4(v) => format!("..{}", v.octets()[3]),
        IpAddr::V6(_) => "an IPv6 peer".to_string(),
    }
}

/// Start the listener's thread: it follows the station's address, or the AP's in mode `ap` (rebinding as it changes),
/// accepts, and hands each connection to a handshake thread of its own.
pub fn start_listener(shared: Arc<Shared>, bind: Bind) -> std::io::Result<Listener> {
    let (tx, rx) = mpsc::channel();
    let (wake, wake_tx) = crate::cloexec_pipe()?;
    crate::set_nonblocking(&wake);
    crate::set_nonblocking(&wake_tx);
    let fixed = match &bind {
        Bind::Fixed(a) => {
            let l = TcpListener::bind(a)?;
            let got = l.local_addr()?;
            std::thread::Builder::new()
                .name("wifi-listen".into())
                .stack_size(96 * 1024)
                .spawn(move || listen_loop(shared, Some(l), tx, wake_tx))?;
            Some(got)
        }
        Bind::Station => {
            std::thread::Builder::new()
                .name("wifi-listen".into())
                .stack_size(96 * 1024)
                .spawn(move || listen_loop(shared, None, tx, wake_tx))?;
            None
        }
    };
    Ok(Listener { rx, wake, fixed })
}

fn listen_loop(shared: Arc<Shared>, fixed: Option<TcpListener>, tx: mpsc::Sender<Authed>, wake: File) {
    let fixed_mode = fixed.is_some();
    let mut cur: Option<((SocketAddrV4, String), TcpListener)> = None;
    let fixed_l = fixed;
    let mut last_look = Instant::now() - Duration::from_secs(10);
    let mut last_refusal_log = Instant::now() - Duration::from_secs(10);
    while !shared.stop.load(Ordering::Acquire) {
        if !fixed_mode && last_look.elapsed() >= Duration::from_secs(1) {
            last_look = Instant::now();
            let bench = bench_iface();
            let ap = shared.ap.load(Ordering::Acquire);
            let sta = if ap || bench.is_some() { None } else { read_sta(STA_STATE) };
            let want = listen_addr(bench.as_deref(), sta.as_ref(), ap);
            if cur.as_ref().map(|(w, _)| w) != want.as_ref() {
                if let Some(((a, _), _)) = cur.take() {
                    eprintln!("[ocbmd] wifi: listener on {a} closed (its address went or changed)");
                }
                *shared.bound.lock().unwrap_or_else(|e| e.into_inner()) = None;
                if let Some((a, i)) = want {
                    match TcpListener::bind(a).and_then(|l| only_on(&l, &i).map(|()| l)) {
                        Ok(l) => {
                            let w = match (bench.is_some(), ap) {
                                (true, _) => "the bench lever's interface's",
                                (false, true) => "the AP's",
                                (false, false) => "the station's",
                            };
                            eprintln!("[ocbmd] wifi: listening on {a} (OCBW v1, {w} address, from {i} only)");
                            *shared.bound.lock().unwrap_or_else(|e| e.into_inner()) = Some(a);
                            cur = Some(((a, i), l));
                        }
                        Err(e) => eprintln!("[ocbmd] wifi: could not listen on {a} from {i} ({e}); trying again"),
                    }
                }
            }
        }
        let l = match (fixed_l.as_ref(), cur.as_ref()) {
            (Some(l), _) => l,
            (None, Some((_, l))) => l,
            (None, None) => {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
        };
        let mut pfd = libc::pollfd { fd: l.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd; a 500 ms bound so the address and the stop flag are looked at.
        if unsafe { libc::poll(&mut pfd, 1, 500) } <= 0 {
            continue;
        }
        let (s, peer) = match l.accept() {
            Ok(x) => x,
            Err(e) => {
                eprintln!("[ocbmd] wifi: accept failed ({e})");
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let Some(key) = shared.key() else { continue };
        // Another host holds the box: closed before the box's hello (a wrong key is closed after the host's proof).
        if crate::mono_ms() < shared.busy_until_ms.load(Ordering::Acquire) {
            let n = shared.refused.fetch_add(1, Ordering::AcqRel) + 1;
            if last_refusal_log.elapsed() >= Duration::from_secs(5) {
                last_refusal_log = Instant::now();
                eprintln!("[ocbmd] wifi: refused a connection from {}: another host holds the box ({n} refused so far)", peer_short(&peer));
            }
            drop(s);
            continue;
        }
        // The caps: all peers together, and one at a time per peer address.
        let busy_peer = {
            let mut inf = shared.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if inf.contains(&peer.ip()) || shared.handshakes.load(Ordering::Acquire) >= MAX_HANDSHAKES {
                true
            } else {
                inf.push(peer.ip());
                shared.handshakes.fetch_add(1, Ordering::AcqRel);
                false
            }
        };
        if busy_peer {
            let n = shared.refused.fetch_add(1, Ordering::AcqRel) + 1;
            if last_refusal_log.elapsed() >= Duration::from_secs(5) {
                last_refusal_log = Instant::now();
                eprintln!("[ocbmd] wifi: refused a connection from {} (handshakes busy; {n} refused so far)", peer_short(&peer));
            }
            drop(s);
            continue;
        }
        let id = shared.next_id.fetch_add(1, Ordering::AcqRel);
        let (tx, wake, sh) = (tx.clone(), wake.try_clone(), shared.clone());
        let spawned = std::thread::Builder::new().name("wifi-hs".into()).stack_size(64 * 1024).spawn(move || {
            let r = handshake(s, &key);
            {
                let mut inf = sh.inflight.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(i) = inf.iter().position(|a| *a == peer.ip()) {
                    inf.remove(i);
                }
            }
            sh.handshakes.fetch_sub(1, Ordering::AcqRel);
            match r {
                Ok((stream, session)) => {
                    if tx.send(Authed { id, peer, stream, session }).is_ok() {
                        if let Ok(mut w) = wake {
                            let _ = w.write(&[1]);
                        }
                    }
                }
                Err(e) => eprintln!("[ocbmd] wifi: refused {}: {e}", peer_short(&peer)),
            }
        });
        if spawned.is_err() {
            eprintln!("[ocbmd] wifi: no thread for a handshake; connection from {} dropped", peer_short(&peer));
            let mut inf = shared.inflight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = inf.iter().position(|a| *a == peer.ip()) {
                inf.remove(i);
            }
            shared.handshakes.fetch_sub(1, Ordering::AcqRel);
        }
    }
    *shared.bound.lock().unwrap_or_else(|e| e.into_inner()) = None;
    eprintln!("[ocbmd] wifi: listener stopped (the link was removed)");
}

/// The box's side of one handshake, within the handshake limit.
fn handshake(s: TcpStream, key: &LinkKey) -> Result<(TcpStream, Session), ocbm_link::LinkError> {
    let nonce = ocbm_link::random32()?;
    let session = ocbm_link::box_handshake(&mut Deadline::new(&s, ocbm_link::HANDSHAKE_TIMEOUT), key, nonce)?;
    Ok((s, session))
}

/// One deadline for a whole exchange, never one per read: each read and write gets what is left of it, so a peer that
/// sends a byte every 4.9 s is cut at the limit, not minutes later (the review of 24 Nov, D). Both listeners' handshakes.
pub struct Deadline<'a>(&'a TcpStream, Instant);

impl<'a> Deadline<'a> {
    pub fn new(s: &'a TcpStream, within: Duration) -> Self {
        Deadline(s, Instant::now() + within)
    }
    fn left(&self) -> std::io::Result<Duration> {
        let left = self.1.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.0.set_read_timeout(Some(self.left()?))?;
        (&*self.0).read(b)
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.set_write_timeout(Some(self.left()?))?;
        (&*self.0).write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ---- a link ----------------------------------------------------------------------------------------------------

/// A link's counters, shared by its two threads and the loop: what each way carried and when, and whether the box shut
/// the socket first. For its end lines and the loop's 30 s line: from the box's log alone the 24 Nov attach bench could
/// not tell who ended a link, nor when either side had last heard the other (ADDENDUM 8 of the Wi-Fi link plan).
#[derive(Default)]
pub struct LinkStats {
    /// `crate::mono_ms()` at the link's start.
    since_ms: AtomicU64,
    in_records: AtomicU64,
    in_bytes: AtomicU64,
    /// `crate::mono_ms()` of the last record opened; 0: none yet.
    last_in_ms: AtomicU64,
    out_records: AtomicU64,
    out_keepalives: AtomicU64,
    out_bytes: AtomicU64,
    /// `crate::mono_ms()` of the last record written whole; 0: none yet.
    last_out_ms: AtomicU64,
    /// `crate::mono_ms()` when the write under way began; 0 between writes.
    write_since_ms: AtomicU64,
    /// The box shut the socket: [`SHUT_BY_LOOP`] or [`SHUT_BY_WRITER`], the first of them. 0: not the box, so an end of
    /// stream the reader reads is the host's.
    box_shut: AtomicU8,
}

/// [`Link::close`]: the loop ended the link.
const SHUT_BY_LOOP: u8 = 1;
/// The writer thread ended (its write failed or stuck, or the loop dropped the link's output) and shut the socket.
const SHUT_BY_WRITER: u8 = 2;

impl LinkStats {
    fn new() -> Arc<Self> {
        let s = LinkStats::default();
        s.since_ms.store(crate::mono_ms(), Ordering::Relaxed);
        Arc::new(s)
    }

    /// Note that the box shut the socket, unless it had already.
    fn shut(&self, by: u8) {
        let _ = self.box_shut.compare_exchange(0, by, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Both ways, the link's age and a write under way: "up 32210 ms; in 53 records, 58361 B, the last 120 ms ago; out
    /// 1412 records (31 keepalives), 474591 B, the last 40 ms ago".
    pub fn line(&self) -> String {
        let now = crate::mono_ms();
        let ago = |at: &AtomicU64| match at.load(Ordering::Relaxed) {
            0 => "never".to_string(),
            t => format!("{} ms ago", now.saturating_sub(t)),
        };
        let w = self.write_since_ms.load(Ordering::Relaxed);
        format!(
            "up {} ms; in {} records, {} B, the last {}; out {} records ({} keepalives), {} B, the last {}{}",
            now.saturating_sub(self.since_ms.load(Ordering::Relaxed)),
            self.in_records.load(Ordering::Relaxed),
            self.in_bytes.load(Ordering::Relaxed),
            ago(&self.last_in_ms),
            self.out_records.load(Ordering::Relaxed),
            self.out_keepalives.load(Ordering::Relaxed),
            self.out_bytes.load(Ordering::Relaxed),
            ago(&self.last_out_ms),
            if w == 0 { String::new() } else { format!("; a write under way for {} ms", now.saturating_sub(w)) },
        )
    }
}

/// What a link's end of stream was: after the box's own shutdown, that shutdown; otherwise the host's FIN.
fn eof_reason(box_shut: u8) -> &'static str {
    match box_shut {
        SHUT_BY_LOOP => "the box closed the link (the loop ended it)",
        SHUT_BY_WRITER => "the box closed the link (its writer ended)",
        _ => "the host closed the link",
    }
}

/// The socket's own view (Linux; nothing elsewhere): its TCP state (1 established; 8 close-wait: the peer's FIN came
/// first; 4/5 fin-wait: this side shut first; 7 closed: a reset), the segments not yet acknowledged, the
/// retransmissions, the RTT, how long since data last came in and went out and since the peer last acknowledged, and
/// the bytes the kernel still holds to send.
pub fn tcp_view(s: &TcpStream) -> String {
    #[cfg(target_os = "linux")]
    {
        let fd = s.as_raw_fd();
        // SAFETY: getsockopt(TCP_INFO) into a zeroed tcp_info with its size; the kernel fills what it has (3.14's
        // fields reach tcpi_total_retrans, the last read here).
        let mut ti: libc::tcp_info = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
        let info = (&mut ti as *mut libc::tcp_info).cast();
        if unsafe { libc::getsockopt(fd, libc::IPPROTO_TCP, libc::TCP_INFO, info, &mut len) } == 0 {
            let mut queued: libc::c_int = 0;
            // SAFETY: TIOCOUTQ (SIOCOUTQ) on a TCP socket: the bytes in its send queue, unsent or unacknowledged.
            let q = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &mut queued as *mut libc::c_int) } == 0;
            return format!(
                "; tcp state {}, unacked {}, retrans {}/{}, rtt {} us, data in {} ms ago, out {} ms ago, \
                 acked {} ms ago, queued {}",
                ti.tcpi_state,
                ti.tcpi_unacked,
                ti.tcpi_retransmits,
                ti.tcpi_total_retrans,
                ti.tcpi_rtt,
                ti.tcpi_last_data_recv,
                ti.tcpi_last_data_sent,
                ti.tcpi_last_ack_recv,
                if q { format!("{queued} B") } else { "?".to_string() },
            );
        }
    }
    let _ = s;
    String::new()
}

/// An authenticated host connection, as the poll loop holds it.
pub struct Link {
    pub id: u64,
    pub peer: SocketAddr,
    /// What the host sent, decrypted (non-blocking; EOF = the link ended).
    pub from_host: File,
    /// Frames for the host (non-blocking): the loop's output while this link holds the box (`Daemon::acc`), else
    /// kept here.
    pub to_host: Option<File>,
    /// Its frames until its HELLO is taken.
    pub reasm: ocbm_proto::Reassembler,
    /// Its HELLO was taken: it holds (or held) the box.
    pub admitted: bool,
    /// A set-up network session (setup.rs, M3): its own rules (two messages, 180 s in all), answered on the link itself.
    pub setup: bool,
    /// A set-up link's own frame sequence (it never takes the box's).
    pub seq: u32,
    pub since: Instant,
    /// Its first record has opened (its reader's word): the peer holds the keys its handshake made. A set-up link's
    /// code goes on the adapter's Bluetooth then (setup.rs).
    opened: Arc<AtomicBool>,
    /// [`Link::close`] has been called: its end is on the way (the loop sees its input's EOF a pass or so later).
    closed: std::cell::Cell<bool>,
    sock: TcpStream,
    /// What the link carried each way, and whether the box shut it ([`LinkStats`]).
    stats: Arc<LinkStats>,
}

impl Link {
    /// End the link now: both threads see the socket shut and end, closing their pipe ends.
    pub fn close(&self) {
        self.stats.shut(SHUT_BY_LOOP);
        self.closed.set(true);
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }

    /// The link's counters and its socket's view, for the loop's 30 s line.
    pub fn stats_line(&self) -> String {
        format!("{}{}", self.stats.line(), tcp_view(&self.sock))
    }

    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// A record from the peer has opened.
    pub fn opened(&self) -> bool {
        self.opened.load(Ordering::Acquire)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}

/// Start a link's two threads. The reader ends it after `DEAD_AFTER` with nothing received, a failed record, or EOF;
/// the writer sends a keepalive after `KEEPALIVE_AFTER` with nothing to send, and ends it on a write stuck
/// `DEAD_AFTER` or the loop closing its end. Both are the socket's own timeouts: a read waits `DEAD_AFTER` for a byte,
/// and a send that moved nothing in `DEAD_AFTER` fails (one that moved part of a record returns, and the rest's send
/// waits afresh: a record caught by a stall that never ends fails 6 to 12 s in, where the reader's rule has ended a
/// silent host's link 6 s after its last byte already).
pub fn start_link(a: Authed) -> std::io::Result<Link> {
    let Authed { id, peer, stream, session } = a;
    let _ = stream.set_nodelay(true);
    stream.set_read_timeout(Some(ocbm_link::DEAD_AFTER))?;
    stream.set_write_timeout(Some(ocbm_link::DEAD_AFTER))?;
    let (from_host, host_bytes) = crate::cloexec_pipe()?;
    let (frames, to_host) = crate::cloexec_pipe()?;
    crate::set_nonblocking(&from_host);
    crate::set_nonblocking(&to_host);
    let Session { tx, rx } = session;
    let rs = stream.try_clone()?;
    let ws = stream.try_clone()?;
    let opened = Arc::new(AtomicBool::new(false));
    let first = opened.clone();
    let stats = LinkStats::new();
    let (rstats, wstats) = (stats.clone(), stats.clone());
    std::thread::Builder::new()
        .name("wifi-read".into())
        .stack_size(crate::RELAY_STACK)
        .spawn(move || link_reader(id, rs, rx, host_bytes, first, rstats))?;
    std::thread::Builder::new()
        .name("wifi-write".into())
        .stack_size(crate::RELAY_STACK)
        .spawn(move || link_writer(id, ws, tx, frames, wstats))?;
    Ok(Link {
        id,
        peer,
        from_host,
        to_host: Some(to_host),
        reasm: ocbm_proto::Reassembler::new(),
        admitted: false,
        setup: false,
        seq: 0,
        since: Instant::now(),
        opened,
        closed: std::cell::Cell::new(false),
        sock: stream,
        stats,
    })
}

fn link_reader(
    id: u64,
    mut s: TcpStream,
    mut rx: ocbm_link::Opener,
    mut host_bytes: File,
    opened: Arc<AtomicBool>,
    stats: Arc<LinkStats>,
) {
    let mut buf = vec![0u8; 32 * 1024];
    let (mut records, mut bytes) = (0u64, 0u64);
    let why = 'outer: loop {
        let n = match s.read(&mut buf) {
            Ok(0) => break eof_reason(stats.box_shut.load(Ordering::SeqCst)).to_string(),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                break format!("nothing from the host for {} s (dead link)", ocbm_link::DEAD_AFTER.as_secs())
            }
            Err(e) => break format!("read failed: {e}"),
        };
        rx.push(&buf[..n]);
        loop {
            match rx.next() {
                Ok(Some(plain)) => {
                    records += 1;
                    stats.in_records.store(records, Ordering::Relaxed);
                    stats.last_in_ms.store(crate::mono_ms(), Ordering::Relaxed);
                    if records == 1 {
                        opened.store(true, Ordering::Release);
                    }
                    if plain.is_empty() {
                        continue; // a keepalive
                    }
                    bytes += plain.len() as u64;
                    stats.in_bytes.store(bytes, Ordering::Relaxed);
                    if let Err(e) = host_bytes.write_all(&plain) {
                        break 'outer format!("the loop's pipe: {e}");
                    }
                }
                Ok(None) => break,
                Err(e) => break 'outer format!("{e}"),
            }
        }
    };
    // The socket's view before this side's shutdown below: a FIN from the host reads tcp state 8 (close-wait).
    eprintln!(
        "[ocbmd] wifi: link {id} reader ended: {why} ({records} records, {bytes} B in) at uptime {} s; {}{}",
        crate::uptime_text(),
        stats.line(),
        tcp_view(&s)
    );
    let _ = s.shutdown(std::net::Shutdown::Both);
    // `host_bytes` drops here: the loop reads EOF.
}

fn link_writer(id: u64, mut s: TcpStream, mut tx: ocbm_link::Sealer, frames: File, stats: Arc<LinkStats>) {
    let mut buf = vec![0u8; ocbm_link::MAX_RECORD];
    let mut out: Vec<u8> = Vec::with_capacity(4 + ocbm_link::MAX_RECORD + ocbm_link::TAG);
    let mut bytes = 0u64;
    let keepalive_ms = ocbm_link::KEEPALIVE_AFTER.as_millis() as libc::c_int;
    let why = loop {
        let mut pfd = libc::pollfd { fd: frames.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd for a descriptor this thread owns.
        let r = unsafe { libc::poll(&mut pfd, 1, keepalive_ms) };
        out.clear();
        let keepalive = r == 0;
        if r == 0 {
            tx.seal_into(&mut out, &[]); // nothing to send for a second: the keepalive
        } else if r < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break format!("poll failed: {e}");
        } else {
            match (&frames).read(&mut buf) {
                Ok(0) => break "the loop closed its end".to_string(),
                Ok(n) => {
                    bytes += n as u64;
                    tx.seal_into(&mut out, &buf[..n]);
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => continue,
                Err(e) => break format!("pipe read failed: {e}"),
            }
        }
        stats.write_since_ms.store(crate::mono_ms(), Ordering::Relaxed);
        let wrote = s.write_all(&out);
        stats.write_since_ms.store(0, Ordering::Relaxed);
        if let Err(e) = wrote {
            break if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) {
                format!("a write stuck for {} s (the host is gone from the network?)", ocbm_link::DEAD_AFTER.as_secs())
            } else {
                format!("send failed: {e}")
            };
        }
        stats.out_records.fetch_add(1, Ordering::Relaxed);
        if keepalive {
            stats.out_keepalives.fetch_add(1, Ordering::Relaxed);
        }
        stats.out_bytes.store(bytes, Ordering::Relaxed);
        stats.last_out_ms.store(crate::mono_ms(), Ordering::Relaxed);
    };
    eprintln!(
        "[ocbmd] wifi: link {id} writer ended: {why} ({bytes} B out) at uptime {} s; {}{}",
        crate::uptime_text(),
        stats.line(),
        tcp_view(&s)
    );
    // Before the shutdown: the reader's end of stream after it is this box's, and its line says so.
    stats.shut(SHUT_BY_WRITER);
    let _ = s.shutdown(std::net::Shutdown::Both);
    // `frames` drops here: the loop's writes fail (EPIPE / POLLERR).
}

/// The first frame of a not-yet-admitted link or transport: Some(nonce) when it is a CT_HELLO (0 = no nonce given).
pub fn hello_nonce(ch: u16, pl: &[u8]) -> Option<u32> {
    if ch != ocbm_proto::CH_CTRL || pl.first() != Some(&ocbm_proto::CT_HELLO) {
        return None;
    }
    Some(if pl.len() >= 6 { u32::from_le_bytes([pl[2], pl[3], pl[4], pl[5]]) } else { 0 })
}

/// A reader-only start's run of USB frames with no HELLO, each within [`USB_LIVE_GAP`] of the one before: its first
/// frame's time, its last's, and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbRun {
    pub first: Instant,
    pub last: Instant,
    pub frames: u32,
}

/// A USB frame with no HELLO at `now` on a reader-only start, after the run so far (None: none yet): the run it is part
/// of (that run's next frame when it came within [`USB_LIVE_GAP`] of its last, else a new run's first), and true once
/// that run has lasted [`USB_LIVE_FOR`]: a live host. Pure: the time is the caller's.
pub fn usb_run(run: Option<UsbRun>, now: Instant) -> (UsbRun, bool) {
    let r = match run {
        Some(r) if now.saturating_duration_since(r.last) <= USB_LIVE_GAP => {
            UsbRun { last: now, frames: r.frames.saturating_add(1), ..r }
        }
        _ => UsbRun { first: now, last: now, frames: 1 },
    };
    (r, now.saturating_duration_since(r.first) >= USB_LIVE_FOR)
}

/// A sink for the loop's output while no host holds the box (Wi-Fi mode): frames are written and gone, so nothing
/// queues and the A/V seams are not held back ("parked").
pub fn sink() -> File {
    std::fs::OpenOptions::new().write(true).open("/dev/null").expect("/dev/null")
}

/// The `"wifi_link"` object of MGMT_INFO in mode `ap` (ADDENDUM 24 item 9): `state` off (the AP not serving: no
/// address to listen on), up (the listener on the AP), linked (a Wi-Fi host holds the box); `ap_band` the link's;
/// `ap_channel` the channel the AP runs on, the band's once it has moved; `band_pending` (27 Nov 2026) true while a band
/// change is on trial: with no Wi-Fi host on `ap_band` within [`BAND_TRIAL`] the adapter goes back to the other band by
/// itself. No name, no key, no address.
pub fn ap_info_json(band: Band, linked: bool, listening: bool, ap_ch: u32, pending: bool) -> String {
    let state = if linked {
        "linked"
    } else if listening {
        "up"
    } else {
        "off"
    };
    format!(
        "{{\"mode\":\"ap\",\"state\":\"{state}\",\"ap_band\":\"{}\",\"ap_channel\":{ap_ch},\"band_pending\":{pending}}}",
        band.name()
    )
}

/// The `"wifi_link"` object of MGMT_INFO with no link (`mode` off) or in the hotspot mode (round 1's, byte for byte):
/// `state` joining (set up, the station not on the hotspot), joined (on it, or the listener bound), linked (a Wi-Fi
/// host holds the box), unsupported (no station on this unit); `channel` the hotspot's while joined, else 0;
/// `ap_channel` the AP's. No name, no key, no address.
pub fn info_json(set_up: bool, linked: bool, sta: Option<&Sta>, listening: bool, ap_ch: u32) -> String {
    let (state, channel) = if !set_up {
        ("off", 0)
    } else if linked {
        ("linked", sta.map_or(0, |s| s.channel))
    } else if listening || sta.is_some_and(|s| s.joined) {
        ("joined", sta.map_or(0, |s| s.channel))
    } else if sta.is_some_and(|s| s.none) {
        ("unsupported", 0)
    } else {
        ("joining", 0)
    };
    let mode = if set_up { "hotspot" } else { "off" };
    format!("{{\"mode\":\"{mode}\",\"state\":\"{state}\",\"channel\":{channel},\"ap_channel\":{ap_ch}}}")
}

/// True once, if [`USB_ONCE_FLAG`] was set; removes it.
pub fn take_usb_once() -> bool {
    std::fs::remove_file(USB_ONCE_FLAG).is_ok()
}

pub fn set_usb_once() {
    let _ = std::fs::write(USB_ONCE_FLAG, b"1\n");
}

/// True once, if [`BACK_AFTER_STOP_FLAG`] was set; removes it.
pub fn take_back_after_stop() -> bool {
    std::fs::remove_file(BACK_AFTER_STOP_FLAG).is_ok()
}

pub fn set_back_after_stop() {
    let _ = std::fs::write(BACK_AFTER_STOP_FLAG, b"1\n");
}

/// Which transport a host frame came over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Usb,
    /// A Wi-Fi link, by its id.
    Wifi(u64),
}

/// The daemon's Wi-Fi side (`Daemon::wifi`). Inert while `on` is false: then nothing here runs, and the daemon is
/// 2.7.1's USB daemon.
pub struct Side {
    /// A link key is set up and this start takes Wi-Fi hosts.
    pub on: bool,
    pub shared: Option<Arc<Shared>>,
    pub listener: Option<Listener>,
    /// Authenticated links: the one holding the box, and the ones whose HELLO has not come yet.
    pub links: Vec<Link>,
    /// The transport whose host holds the box; None: nobody, and the loop's output goes to a sink.
    pub via: Option<Via>,
    /// When the holder's last frame came (the [`HOLD_SILENCE`] rule).
    pub last_host_frame: Option<Instant>,
    /// When the listener was last told the box is held ([`Side::publish_busy`]).
    pub busy_published: Option<Instant>,
    /// USB's output while USB does not hold the box (None on a Direct unit, whose loop owns the device).
    pub usb_out: Option<File>,
    /// This unit's accessory I/O is the loop's own ([`crate::AccIo::Direct`]): a USB host taking the box restarts
    /// ocbmd for one plain USB start ([`USB_ONCE_FLAG`]), since the Wi-Fi side's USB reader would keep writes out.
    pub usb_direct: bool,
    /// When this start of ocbmd began (main's `Side::off`): a reader-only start's restart for a HELLO says how long in.
    pub started: Instant,
    /// A reader-only start's USB frames with no HELLO (main.rs `Daemon::usb_frame`): the run they make ([`usb_run`]),
    /// and how many this start set aside.
    pub usb_run: Option<UsbRun>,
    pub usb_aside: u32,
    /// USB's reader ended while USB did not hold the box: carry on over Wi-Fi, restart once idle.
    pub usb_gone: bool,
    /// A stored MGMT_WIFI_LINK to apply: when, the transport it came over, and the link as it was before.
    pub pending: Option<(Instant, Option<Via>, Option<LinkConf>)>,
    /// Restart ocbmd as soon as no host holds the box and no session is up.
    pub restart_when_idle: bool,
    /// A USB-only start with a link stored (30 Nov 2026): since when USB's host has been away, from the start or its
    /// CT_STOP; None from a host's HELLO or SUBSCRIBE until its CT_STOP. [`HOLD_SILENCE`] on from the later of this and
    /// USB's last frame, with no host's session up, ocbmd starts again taking Wi-Fi hosts (main.rs `Daemon::back_at`).
    pub back: Option<Instant>,
    /// Set with `back` at its USB host's CT_STOP and never cleared: `back` set at the start comes before any, so `back`
    /// with this set runs from a CT_STOP, and the start ocbmd then goes back to begins no session without a host
    /// ([`BACK_AFTER_STOP_FLAG`], main.rs `Daemon::mark_back_after_stop`).
    pub back_stopped: bool,
    /// When the alarm that ends a read of the device the driver keeps until the host writes is set for (`back_at`).
    pub wake: Option<Instant>,
    /// The link as stored.
    pub conf: Option<LinkConf>,
    /// Mode `ap`: the AP kept up for the head unit.
    pub apk: ApKeep,
    /// Mode `ap`, a band change on trial (the link's `band_prev`): when this start's [`BAND_TRIAL`] began. None: none
    /// runs here.
    pub trial: Option<Instant>,
    /// The hotspot mode's station keeper: where it is, and the watch that starts one when none runs.
    pub keeper: KeeperAt,
    pub kw: KeeperWatch,
}

impl Side {
    /// Tell the listener whether a host holds the box now: until `HOLD_SILENCE` after `last` (None: nobody).
    pub fn publish_busy(&mut self, last: Option<Instant>) {
        self.busy_published = last;
        if let Some(s) = self.shared.as_ref() {
            let until = last.map_or(0, |t| {
                let left = (t + HOLD_SILENCE).saturating_duration_since(Instant::now());
                crate::mono_ms() + left.as_millis() as u64
            });
            s.busy_until_ms.store(until, Ordering::Release);
        }
    }

    /// No link set up: 2.7.1's daemon.
    pub fn off() -> Side {
        Side {
            on: false,
            shared: None,
            listener: None,
            links: Vec::new(),
            via: None,
            last_host_frame: None,
            busy_published: None,
            usb_out: None,
            usb_direct: false,
            started: Instant::now(),
            usb_run: None,
            usb_aside: 0,
            usb_gone: false,
            pending: None,
            restart_when_idle: false,
            back: None,
            back_stopped: false,
            wake: None,
            conf: None,
            apk: ApKeep::default(),
            trial: None,
            keeper: KeeperAt::adapter(),
            kw: KeeperWatch::default(),
        }
    }

    /// At ocbmd's start: a band change kept on trial from before this start (a mode-ap link file's `band_prev`) gets
    /// the whole [`BAND_TRIAL`] again from `now` (no clock survives a power cut), said once.
    pub fn resume_trial(&mut self, now: Instant) {
        if let Some((band, prev)) = self.conf.as_ref().and_then(|c| c.ap.zip(c.band_prev)) {
            self.trial = Some(now);
            eprintln!(
                "[ocbmd] wifi: mode ap: the band's change to {} GHz is still on trial: back to {} GHz in {} s unless a \
                 Wi-Fi host links on {} GHz",
                band.name(),
                prev.name(),
                BAND_TRIAL.as_secs(),
                band.name()
            );
        }
    }

    /// Start taking Wi-Fi hosts with `conf`'s key: the listener and the advert, on the station's network (the hotspot
    /// mode) or the AP's (mode `ap`).
    pub fn start(&mut self, conf: &LinkConf) -> std::io::Result<()> {
        let shared = Shared::new(Some(conf.key.clone()));
        shared.ap.store(conf.ap.is_some(), Ordering::Release);
        let l = start_listener(shared.clone(), Bind::Station)?;
        crate::mdns::start(shared.clone());
        self.shared = Some(shared);
        self.listener = Some(l);
        self.on = true;
        Ok(())
    }

    /// Stop taking Wi-Fi hosts: the listener and the advert end, every link closes.
    pub fn stop(&mut self) {
        if let Some(s) = self.shared.take() {
            s.set_key(None);
            s.stop.store(true, Ordering::Release);
        }
        self.listener = None;
        for l in &self.links {
            l.close();
        }
        self.links.clear();
        self.on = false;
    }

    /// The holder holds against another host: it has spoken within [`HOLD_SILENCE`].
    pub fn holder_fresh(&self, now: Instant) -> bool {
        self.via.is_some() && self.last_host_frame.is_some_and(|t| now.duration_since(t) < HOLD_SILENCE)
    }

    pub fn link_index(&self, id: u64) -> Option<usize> {
        self.links.iter().position(|l| l.id == id)
    }

    /// MGMT_INFO's `"wifi_link"` object. With a link stored its last key is `usb_only` (30 Nov 2026): true while this
    /// start of ocbmd takes no Wi-Fi host (a USB-only start, a link set up over USB on a driver that serializes reads
    /// and writes, a listener that could not start). No link: no such key, round 1's object as it was.
    pub fn info(&self) -> String {
        let ap = ap_channel(&ap_conf_text(AP_SESSION_CONF, HOSTAPD_CONF));
        let listening = self.shared.as_ref().is_some_and(|s| s.bound().is_some());
        let linked = matches!(self.via, Some(Via::Wifi(_)));
        let mut j = match self.conf.as_ref().and_then(|c| c.ap.map(|b| (b, c.band_prev.is_some()))) {
            Some((b, pending)) => ap_info_json(b, linked, listening, ap, pending),
            None => info_json(self.conf.is_some(), linked, read_sta(STA_STATE).as_ref(), listening, ap),
        };
        if self.conf.is_some() {
            j.pop(); // the object's closing brace
            j.push_str(if self.on { ",\"usb_only\":false}" } else { ",\"usb_only\":true}" });
        }
        j
    }
}

// ---- mode `ap`: the AP kept up ---------------------------------------------------------------------------------------

/// Mode `ap`: the AP is the head unit's network, up from power-up and between phone sessions (ADDENDUM 24 item 5).
/// The supervisor brings it up for a session as before, and in this mode the seam's teardown leaves it up
/// (radio_hal.sh); this keeps it there, a look every [`AP_LOOK`] while the link is in mode `ap` (never otherwise):
/// raised when no hostapd runs, restarted on the band at once when the mode or the band changed ([`ApKeep::restart`]:
/// the phone's CarPlay drops and comes back), and restarted when it runs a configuration started for another band (or
/// none) while no phone's CarPlay session uses it, a few times a start at most; the band's going back after a trial
/// ([`ApKeep::back`]) takes the same rule, outside that count. Never over an AP bring-up or teardown under way, or a
/// set-up network.
#[derive(Default)]
pub struct ApKeep {
    next: Option<Instant>,
    /// The mode or the band changed: the AP restarts on the band at the next look.
    pub restart: bool,
    /// The band went back after its trial (main.rs `Daemon::band_back`): the AP restarts on it once no phone's CarPlay
    /// session uses it, whatever the fixes made this start; cleared once asked, or once the AP runs the band.
    pub back: bool,
    /// The last raise or restart asked of the seam.
    last: Option<Instant>,
    /// Restarts for a configuration of another band, this start ([`AP_FIXES`] at most).
    fixes: u32,
    /// Raises since an AP was last seen running: each waits twice the last (from [`AP_GAP`], 4 min at most), so a
    /// unit whose AP never comes up is not asked every 15 s for good.
    raises: u32,
}

/// Mode `ap`'s look, and the least gap between two of its raises or restarts (a seam verb takes a few seconds; one that
/// fails is not asked again at once), and the restarts for another band's configuration a start may make.
pub const AP_LOOK: Duration = Duration::from_secs(2);
const AP_GAP: Duration = Duration::from_secs(15);
const AP_FIXES: u32 = 3;

/// What mode `ap`'s look asks of the seam.
#[derive(Debug, PartialEq, Eq)]
pub enum ApAct {
    Wait,
    /// `radio_hal.sh wifi_ap_on`: no AP runs.
    Raise,
    /// `radio_hal.sh wifi_ap_restart`: down and up again on the band.
    Restart,
}

/// The look's decision: an AP bring-up or teardown under way or a set-up network (`busy`) waits; no hostapd: raise;
/// a change asked for a restart: restart; the AP started for another band (`started_for`, the AP layer's mark; None:
/// not started in mode `ap`) and no phone's CarPlay session on it: restart.
pub fn ap_decide(busy: bool, running: bool, asked: bool, started_for: Option<&str>, band: Band, carplay: bool) -> ApAct {
    if busy {
        ApAct::Wait
    } else if !running {
        ApAct::Raise
    } else if asked || (started_for != Some(band.name()) && !carplay) {
        ApAct::Restart
    } else {
        ApAct::Wait
    }
}

impl ApKeep {
    /// One look, for the link's `band` at `now`; the seam's verb it asks for, if any (the caller runs it).
    pub fn tick(&mut self, now: Instant, band: Band, set_up_ap: bool) -> Option<&'static str> {
        if self.next.is_some_and(|t| now < t) {
            return None;
        }
        self.next = Some(now + AP_LOOK);
        let busy = set_up_ap || AP_BUSY.iter().any(|p| std::path::Path::new(p).exists());
        let mark = std::fs::read_to_string(AP_LINK_MARK).unwrap_or_default();
        let carplay = box_common::flags::owner() == box_common::flags::ProjectionOwner::WirelessCp;
        let running = !busy && crate::running_procs(&["hostapd"])[0]; // the set-up network's counts too
        self.step(now, band, busy, running, &mark, carplay)
    }

    /// The look's decision on what it read (`mark`: the AP layer's, `carplay`: a phone's CarPlay session on the AP),
    /// and its pace: the verb to ask of the seam, if any, said in the box log.
    fn step(&mut self, now: Instant, band: Band, busy: bool, running: bool, mark: &str, carplay: bool) -> Option<&'static str> {
        let started_for = mark.split_whitespace().next();
        let act = ap_decide(busy, running, self.restart, started_for, band, carplay);
        if running {
            self.raises = 0;
            if started_for == Some(band.name()) {
                self.back = false; // the AP runs the band gone back to: nothing left to do for it
            }
        }
        let gap = if act == ApAct::Raise { AP_GAP * (1 << self.raises.saturating_sub(1).min(4)) } else { AP_GAP };
        let due = self.last.is_none_or(|t| now.duration_since(t) >= gap);
        let verb = match act {
            ApAct::Raise if due => {
                self.raises += 1;
                "wifi_ap_on"
            }
            ApAct::Restart if self.restart || (due && (self.back || self.fixes < AP_FIXES)) => {
                self.fixes += u32::from(!self.restart && !self.back);
                "wifi_ap_restart"
            }
            _ => return None,
        };
        let why = match (act, self.restart, self.back) {
            (ApAct::Raise, _, _) => "no AP up",
            (_, true, _) => "the mode or the band changed",
            (_, _, true) => "the band went back after its trial, no CarPlay on the AP",
            _ => "an AP of another band, no CarPlay on it",
        };
        eprintln!("[ocbmd] wifi: mode ap: {why}: {verb} on {} GHz", band.name());
        (self.restart, self.back) = (false, false);
        self.last = Some(now);
        Some(verb)
    }
}

/// A link for the daemon's tests, with no threads: `to_host`'s bytes come out of the returned pipe end, and the
/// returned stream is the host's end of its socket (it sees the link's close).
#[cfg(test)]
pub fn test_link(id: u64) -> (Link, File, TcpStream) {
    let l = TcpListener::bind(loopback0()).unwrap();
    let host = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (sock, peer) = l.accept().unwrap();
    let (from_host, _host_bytes) = crate::cloexec_pipe().unwrap();
    let (out_read, to_host) = crate::cloexec_pipe().unwrap();
    crate::set_nonblocking(&from_host);
    crate::set_nonblocking(&out_read);
    let link = Link {
        id,
        peer,
        from_host,
        to_host: Some(to_host),
        reasm: ocbm_proto::Reassembler::new(),
        admitted: false,
        setup: false,
        seq: 0,
        since: Instant::now(),
        opened: Arc::default(),
        closed: std::cell::Cell::new(false),
        sock,
        stats: LinkStats::new(),
    };
    (link, out_read, host)
}

/// The tests' stand-in for a link's reader opening its first record.
#[cfg(test)]
pub fn test_opened(l: &Link) {
    l.opened.store(true, Ordering::Release);
}

/// The tests' scratch adapter for the station keeper's own script (ccpa/rootfs/script/wifi_sta.sh, copied in so its
/// command line is this root's alone, run by `sh` under WIFI_STA_ROOT as tools/wifi_sta_test.sh runs it): a hotspot's
/// link (`ssid`), a station's interface beside the AP's, the uptime, and a supplicant stood in for that daemonizes as
/// the real one does (its control socket and pid file there when it returns). `tick`: the keeper's WIFI_STA_TICK.
#[cfg(test)]
pub fn keeper_scratch(name: &str, ssid: &str, tick: &str) -> KeeperAt {
    use std::os::unix::fs::PermissionsExt;
    let r = format!("/tmp/ocbmd_selftest_keeper_{name}_{}", std::process::id());
    let _ = std::fs::remove_dir_all(&r);
    for d in ["etc/ocbm", "tmp", "proc", "var/run", "usr/sbin", "script", "sys/class/net/sta0/wireless", "sys/class/net/wlan0/wireless"] {
        std::fs::create_dir_all(format!("{r}/{d}")).unwrap();
    }
    std::fs::write(format!("{r}/proc/uptime"), "100.00 50.00\n").unwrap();
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/../rootfs/script/wifi_sta.sh"), format!("{r}/script/wifi_sta.sh")).unwrap();
    let sup = format!("{r}/usr/sbin/ocbm-wpa_supplicant");
    std::fs::write(
        &sup,
        "#!/bin/sh\npf=\"\"; i=\"\"; while [ $# -gt 0 ]; do [ \"$1\" = -P ] && pf=$2; [ \"$1\" = -i ] && i=$2; shift; done\n\
         : > \"$WIFI_STA_ROOT/var/run/wpa_supplicant/$i\"\n\
         ( trap 'exit 0' TERM; while :; do sleep 0.1; done ) </dev/null >/dev/null 2>&1 &\necho $! > \"$pf\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&sup, std::fs::Permissions::from_mode(0o755)).unwrap();
    let k = KeeperAt {
        script: format!("{r}/script/wifi_sta.sh"),
        lock: format!("{r}/tmp/.wifi_sta_lock"),
        proc_dir: format!("{r}/proc"),
        link: format!("{r}/etc/ocbm/wifi_link"),
        log: format!("{r}/tmp/box.log"),
        run: vec!["sh".into()],
        env: vec![("WIFI_STA_ROOT".into(), r.clone()), ("WIFI_STA_TICK".into(), tick.into())],
        fallback: format!("{r}/tmp/wifi_link_fallback"),
        lapsed: format!("{r}/tmp/wifi_link_fallback_lapsed"),
    };
    keeper_scratch_link(&k, ssid);
    k
}

/// The scratch adapter's link set up for the hotspot `ssid` (empty: mode `ap`, no hotspot), as MGMT_WIFI_LINK stores it.
#[cfg(test)]
pub fn keeper_scratch_link(k: &KeeperAt, ssid: &str) {
    let c = match ssid {
        "" => LinkConf::on_ap(LinkKey([0x4b; 32]), Band::G24, None),
        s => LinkConf::on_hotspot(LinkKey([0x4b; 32]), s, &"cd".repeat(32)),
    };
    store(Some(&c), &k.link).unwrap();
}

/// The keepers of the scratch adapter `k` that run (its script's command line, no zombie), by `ps`.
#[cfg(test)]
pub fn keepers_running(k: &KeeperAt) -> Vec<i32> {
    let out = std::process::Command::new("ps").args(["-A", "-o", "pid=,stat=,command="]).output().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (pid, stat) = (w.next()?.parse().ok()?, w.next()?);
            (!stat.starts_with('Z') && l.contains(&k.script)).then_some(pid)
        })
        .collect()
}

/// The scratch adapter's processes ended (its keepers by SIGKILL, and the supplicant they started, by its pid file)
/// and its root removed.
#[cfg(test)]
pub fn keeper_scratch_end(k: &KeeperAt) {
    let r = k.env.iter().find(|(n, _)| n == "WIFI_STA_ROOT").map(|(_, r)| r.clone()).unwrap_or_default();
    let sup = std::fs::read_to_string(format!("{r}/var/run/wpa_sta.pid")).ok().and_then(|s| s.trim().parse::<i32>().ok());
    for p in keepers_running(k).into_iter().chain(sup).filter(|p| *p > 1) {
        // SAFETY: kill(2) on this test's own keepers and the supplicant they started.
        unsafe { libc::kill(p, libc::SIGKILL) };
    }
    if r.starts_with("/tmp/ocbmd_selftest_keeper_") {
        let _ = std::fs::remove_dir_all(&r);
    }
}

/// An address for the tests' listener.
#[cfg(test)]
pub fn loopback0() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocbm_link::host_handshake;

    /// A version 1 body (the hotspot form): `[1][key 32][ssid_len][ssid][psk_len][psk]`.
    fn v1(key: [u8; 32], ssid: &str, psk: &str) -> Vec<u8> {
        let mut b = vec![1];
        b.extend_from_slice(&key);
        b.push(ssid.len() as u8);
        b.extend_from_slice(ssid.as_bytes());
        b.push(psk.len() as u8);
        b.extend_from_slice(psk.as_bytes());
        b
    }

    /// The hotspot mode (round 1, restored 28 Nov 2026): v1's bodies as they were taken and refused at d100800.
    #[test]
    fn provision_bodies_parse_and_refuse() {
        assert_eq!(parse_provision(&[]), Ok(Provision::Clear));
        let hash = "ab".repeat(32);
        let want = LinkConf::on_hotspot(LinkKey([3; 32]), "Example Hotspot", &hash);
        assert_eq!(parse_provision(&v1([3; 32], "Example Hotspot", &hash)), Ok(Provision::Set(want.clone())));
        assert_eq!((want.ap, want.band_prev), (None, None), "the hotspot mode: no AP band, nothing on trial");
        // The file it writes reads back the same.
        assert_eq!(parse_link_file(&link_file_text(&want)), Some(want));
        // A passphrase, an open network, the key only.
        assert!(parse_provision(&v1([3; 32], "net", "a good passphrase")).is_ok());
        assert!(parse_provision(&v1([3; 32], "net", "")).is_ok());
        assert!(parse_provision(&v1([3; 32], "", "")).is_ok());
        // Refusals (MGMT_ACK status 1).
        assert!(parse_provision(&v1([3; 32], "a\nkey=00", &hash)).is_err(), "a line break would forge a line");
        assert!(parse_provision(&v1([3; 32], "net", "short")).is_err());
        assert!(parse_provision(&v1([3; 32], "net", "has a \" quote")).is_err());
        assert!(parse_provision(&v1([3; 32], "net", &"g".repeat(64))).is_err(), "64 characters must be hex");
        assert!(parse_provision(&v1([3; 32], "", &hash)).is_err(), "a psk with no ssid");
        assert!(parse_provision(&v1([3; 32], &"s".repeat(33), &hash)).is_err());
        let mut trailing = v1([3; 32], "net", &hash);
        trailing.push(0);
        assert!(parse_provision(&trailing).is_err());
        assert!(parse_provision(&v1([3; 32], "net", &hash)[..40]).is_err());
        assert!(parse_provision(&[1]).is_err(), "a version byte alone");
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    /// ADDENDUM 24, agent B's wire proposal as adopted (notes/carlink.md, notes/ocbm.md): v2 is mode `ap` on a band,
    /// 35 B with the verb exactly; v1's key-only form keeps its meaning (the bench's "key, no hotspot", NOT mode ap).
    #[test]
    fn v2_is_mode_ap_on_its_band_and_v1_is_as_before() {
        let v2_24 = unhex("0e02111111111111111111111111111111111111111111111111111111111111111102");
        let want = |band| Ok(Provision::Set(LinkConf::on_ap(LinkKey([0x11; 32]), band, None)));
        assert_eq!((v2_24.len(), parse_provision(&v2_24[1..])), (35, want(Band::G24)), "B's vector, 2.4 GHz");
        let mut v2_5 = v2_24.clone();
        v2_5[34] = 0x05;
        assert_eq!(parse_provision(&v2_5[1..]), want(Band::G5), "B's vector, 5 GHz");
        for bad in [0x00, 0x03, 0x24, 0xff] {
            v2_5[34] = bad;
            assert_eq!(parse_provision(&v2_5[1..]), Err("a v2 with an unknown band"), "band {bad:#04x}");
        }
        assert_eq!(parse_provision(&v2_24[1..34]), Err("a v2 that is not 35 B"), "34 B");
        assert_eq!(parse_provision(&[&v2_24[1..], &[0][..]].concat()), Err("a v2 that is not 35 B"), "36 B");
        assert_eq!(parse_provision(&[2]), Err("a v2 that is not 35 B"));
        let key_only = Ok(Provision::Set(LinkConf::on_hotspot(LinkKey([0x11; 32]), "", "")));
        assert_eq!(parse_provision(&v1([0x11; 32], "", "")), key_only, "v1's key only: no mode ap");
        for other in [0, 3, 0xff] {
            assert_eq!(parse_provision(&[other]), Err("an unknown version"), "version {other}");
        }
    }

    /// The round-3 contract's pinned v1 vectors (notes/ocbm.md, "ROUND 3 CONTRACT"; fake values): the hotspot form,
    /// 115 B with the verb, and the key alone, 36 B. Both taken, both the hotspot mode.
    #[test]
    fn round_3s_pinned_v1_vectors_are_the_hotspot_and_the_key_alone() {
        let hotspot = unhex(&format!(
            "0e01{}0f6578616d706c652d686f7473706f7440{}",
            "11".repeat(32),
            "30313233343536373839616263646566".repeat(4)
        ));
        assert_eq!(hotspot.len(), 115);
        let want = LinkConf::on_hotspot(LinkKey([0x11; 32]), "example-hotspot", &"0123456789abcdef".repeat(4));
        assert_eq!(parse_provision(&hotspot[1..]), Ok(Provision::Set(want.clone())));
        let t = link_file_text(&want);
        assert!(t.ends_with(&format!("\nssid_hex=6578616d706c652d686f7473706f74\npsk={}\n", "0123456789abcdef".repeat(4))), "{t}");
        assert!(!t.contains("mode=") && !t.contains("band"), "{t}");
        let key_only = unhex(&format!("0e01{}0000", "11".repeat(32)));
        assert_eq!(key_only.len(), 36);
        let want = LinkConf::on_hotspot(LinkKey([0x11; 32]), "", "");
        assert_eq!(parse_provision(&key_only[1..]), Ok(Provision::Set(want.clone())));
        assert_eq!(link_file_text(&want), format!("# OCBM Wi-Fi link (MGMT_WIFI_LINK). Secret: never into a log, a backup or a stick.\nkey={}\n", "11".repeat(32)));
    }

    #[test]
    fn the_link_file_holds_mode_ap_and_its_band() {
        let c = LinkConf::on_ap(LinkKey([7; 32]), Band::G5, None);
        let t = link_file_text(&c);
        assert!(t.ends_with(&format!("\nkey={}\nmode=ap\nband=5\n", "07".repeat(32))) && !t.contains("ssid_hex"), "{t}");
        assert_eq!(parse_link_file(&t), Some(c.clone()));
        let k = format!("key={}\n", "07".repeat(32));
        assert_eq!(parse_link_file(&format!("{k}mode=ap\n")).and_then(|c| c.ap), Some(Band::G24), "no band: 2.4 GHz");
        assert_eq!(parse_link_file(&format!("{k}mode=ap\nband=24\n")).and_then(|c| c.ap), Some(Band::G24), "an odd band: 2.4");
        let both = parse_link_file(&format!("{k}mode=ap\nband=2.4\nssid_hex=6e6574\npsk=x\n")).unwrap();
        assert_eq!((both.ap, both.ssid.as_str(), both.psk.as_str()), (Some(Band::G24), "", ""), "mode ap: no hotspot");
        let hs = parse_link_file(&format!("{k}ssid_hex=6e6574\npsk=\n")).unwrap();
        assert_eq!((hs.ap, hs.ssid.as_str(), hs.band_prev), (None, "net", None), "v1: the hotspot mode");
        let alone = parse_link_file(&k).unwrap();
        assert_eq!((alone.ap, alone.ssid.as_str()), (None, ""), "the bench's key alone (v1): the hotspot mode, no hotspot");
        assert_eq!(parse_link_file("key=short\nmode=ap\n"), None, "no valid key");
        assert_eq!(parse_link_file(&format!("{k}ssid_hex=6e6\n")), None, "an ssid_hex that is no hex");
        assert_eq!(parse_link_file("key=short\n"), None);
    }

    /// The owner's rule of 27 Nov 2026: a band changed while a mode-ap link exists goes on trial with the band it had; a
    /// first set-up has nothing to undo, nor a mode change from the hotspot mode (28 Nov); the same band again keeps the
    /// trial as it is (a new key too); the band before asked again ends it; a band that moves again keeps the band
    /// before the trial (the last one a host linked on).
    #[test]
    fn a_band_change_goes_on_trial_and_the_band_before_ends_it() {
        let (k1, k2) = (LinkKey([1; 32]), LinkKey([2; 32]));
        let c = |band, band_prev| LinkConf::on_ap(LinkKey([1; 32]), band, band_prev);
        assert_eq!(next_conf(None, k1.clone(), Band::G5), c(Band::G5, None), "a first set-up: nothing to undo");
        let hotspot = LinkConf::on_hotspot(k1.clone(), "net", &"cd".repeat(32));
        assert_eq!(next_conf(Some(&hotspot), k1.clone(), Band::G5), c(Band::G5, None), "hotspot -> ap: a mode change, no trial");
        let alone = LinkConf::on_hotspot(k1.clone(), "", "");
        assert_eq!(next_conf(Some(&alone), k1.clone(), Band::G24), c(Band::G24, None), "the key alone -> ap: no trial");
        let set = c(Band::G24, None);
        assert_eq!(next_conf(Some(&set), k1.clone(), Band::G24), set, "the same band: nothing moves");
        let trial = next_conf(Some(&set), k1.clone(), Band::G5);
        assert_eq!(trial, c(Band::G5, Some(Band::G24)), "2.4 -> 5: on trial, 2.4 kept to go back to");
        assert_eq!(next_conf(Some(&trial), k1.clone(), Band::G5), trial, "5 again: the trial as it is");
        assert_eq!(next_conf(Some(&trial), k2.clone(), Band::G5).band_prev, Some(Band::G24), "a new key, the same band");
        assert_eq!(next_conf(Some(&trial), k1.clone(), Band::G24), set, "back to 2.4 by the host: no trial");
        let kept = c(Band::G5, None);
        assert_eq!(next_conf(Some(&kept), k1, Band::G24), c(Band::G24, Some(Band::G5)), "5 kept, then 2.4: on trial back to 5");
    }

    #[test]
    fn the_link_file_keeps_the_band_on_trial() {
        let c = LinkConf::on_ap(LinkKey([7; 32]), Band::G5, Some(Band::G24));
        let t = link_file_text(&c);
        assert!(t.ends_with("\nmode=ap\nband=5\nband_prev=2.4\n"), "{t}");
        assert_eq!(parse_link_file(&t), Some(c.clone()), "kept across a restart and a power cut: the file");
        let none = LinkConf { band_prev: None, ..c.clone() };
        assert!(!link_file_text(&none).contains("band_prev"), "no trial: no line");
        let k = format!("key={}\nmode=ap\n", "07".repeat(32));
        for (lines, want) in [("band=5\nband_prev=5\n", None), ("band=5\nband_prev=24\n", None), ("band=2.4\nband_prev=5\n", Some(Band::G5))] {
            assert_eq!(parse_link_file(&format!("{k}{lines}")).and_then(|c| c.band_prev), want, "{lines:?}");
        }
        let hs = format!("key={}\nssid_hex=6e6574\npsk=\nband_prev=5\n", "07".repeat(32));
        assert_eq!(parse_link_file(&hs).map(|c| (c.ap, c.band_prev)), Some((None, None)), "never a trial outside mode ap");
        let mut odd = LinkConf::on_hotspot(LinkKey([7; 32]), "net", "");
        odd.band_prev = Some(Band::G5);
        assert!(!link_file_text(&odd).contains("band_prev"), "nor in a hotspot's file");
    }

    /// The AP layer's mark `<band asked> <channel run>`: a handshake counts for a band on trial only while the AP was
    /// started for that band and runs one of its channels.
    #[test]
    fn the_ap_layers_mark_says_whether_the_ap_runs_the_band() {
        assert!(on_band("5 36", Band::G5) && on_band("5 149\n", Band::G5) && on_band("2.4 6", Band::G24));
        assert!(!on_band("2.4 6", Band::G5), "the band before, the AP not moved yet");
        assert!(!on_band("2.4 36", Band::G24), "6 refused: its own 36, not 2.4 GHz");
        assert!(!on_band("5 6", Band::G5) && !on_band("", Band::G5) && !on_band("5", Band::G5) && !on_band("5 x", Band::G5));
    }

    /// The band gone back after its trial: the AP restarts on it once no phone's CarPlay session uses it (the rule for
    /// an AP of another band), whatever restarts of that kind this start made, and only once.
    #[test]
    fn the_band_gone_back_restarts_the_ap_once_no_carplay_uses_it() {
        let t = Instant::now();
        let mut k = ApKeep { fixes: AP_FIXES, back: true, ..ApKeep::default() };
        assert_eq!(k.step(t, Band::G24, false, true, "5 36", true), None, "a phone's CarPlay on the AP: it waits");
        assert!(k.back, "  still to do");
        assert_eq!(k.step(t + AP_LOOK, Band::G24, false, true, "5 36", false), Some("wifi_ap_restart"), "no CarPlay: restarted");
        assert!(!k.back && k.fixes == AP_FIXES, "asked once, and no fix counted");
        let mut k = ApKeep { back: true, ..ApKeep::default() };
        assert_eq!(k.step(t, Band::G24, false, true, "2.4 6", false), None, "the AP on the band already: nothing");
        assert!(!k.back);
        let mut k = ApKeep { fixes: AP_FIXES, ..ApKeep::default() };
        assert_eq!(k.step(t, Band::G24, false, true, "5 36", false), None, "another band with the fixes spent: as before");
    }

    /// Round 2 removed a hotspot's link file at ocbmd's start; round 3 reads it as the hotspot mode again and leaves it,
    /// and what the keeper keeps beside it, where they are.
    #[test]
    fn a_hotspot_link_file_is_read_as_the_hotspot_mode_and_left_as_it_is() {
        let path = format!("/tmp/ocbmd_selftest_wifi_hotspot_{}", std::process::id());
        let beside = |s: &str| format!("{path}{s}");
        let text = format!("key={}\nssid_hex=4578616d706c65\npsk={}\n", "0a".repeat(32), "cd".repeat(32));
        std::fs::write(&path, &text).unwrap();
        for s in ["_channel", "_bssid", "_sta"] {
            std::fs::write(beside(s), "x\n").unwrap();
        }
        let c = read_link_conf(&path).expect("the hotspot mode");
        assert_eq!((c.ssid.as_str(), c.psk.len(), c.ap), ("Example", 64, None));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "the file as it was");
        assert!(["_channel", "_bssid", "_sta"].iter().all(|s| std::path::Path::new(&beside(s)).exists()), "its neighbours too");
        for s in ["", "_channel", "_bssid", "_sta"] {
            let _ = std::fs::remove_file(beside(s));
        }
        assert_eq!(read_link_conf(&path), None, "no file");
    }

    fn ap_root(tag: &str) -> String {
        let r = format!("/tmp/ocbmd_selftest_apnet_{tag}_{}", std::process::id());
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(format!("{r}/etc/ocbm")).unwrap();
        std::fs::create_dir_all(format!("{r}/tmp")).unwrap();
        r
    }

    /// v2's ACK names the AP as the AP layer runs it (radio_ap_up.sh's ap_passphrase), or the v2 is refused.
    #[test]
    fn ap_network_is_the_ap_the_ap_layer_keeps() {
        use std::os::unix::fs::PermissionsExt;
        let r = ap_root("net");
        let put = |f: &str, t: &str| std::fs::write(format!("{r}/{f}"), t).unwrap();
        put("etc/hostapd.conf", "interface=wlan0\nssid=CarLink-0000\nwpa_passphrase=example-pass\nchannel=36\n");
        assert!(ap_network(&r).is_err(), "no name decided yet");
        put("etc/carplay_ident", "ccpa-fe01\n");
        assert!(ap_network(&r).is_err(), "an older OCBM's name is derived again: not this one");
        put("etc/carplay_ident", "CarLink-0000\n");
        assert_eq!(ap_network(&r), Ok(("CarLink-0000".into(), "example-pass".into())), "hostapd.conf's, a good one");
        // Defaults ap_passphrase counts as missing: the one OCBM kept, which it takes first.
        put("etc/ocbm/wifi_psk", "0f3a9c41d27e88b05c6e\n");
        for known in ["12345678", "carplayfd6c", "carplay", "seven77"] {
            put("etc/hostapd.conf", &format!("ssid=CarLink-0000\nwpa_passphrase={known}\n"));
            assert_eq!(ap_network(&r).map(|n| n.1), Ok("0f3a9c41d27e88b05c6e".into()), "{known}: the kept one");
        }
        // Nothing good: a new one, kept for the AP layer (0600), which takes the kept one before /etc/wifi_password;
        // unless that layer is writing right now.
        put("etc/ocbm/wifi_psk", "12345678\n");
        put("etc/wifi_password", "a stock owner's\n");
        put("tmp/.radio_ap_lock", "");
        assert!(ap_network(&r).is_err(), "the AP layer configuring: refused, try again");
        let _ = std::fs::remove_file(format!("{r}/tmp/.radio_ap_lock"));
        let (_, p) = ap_network(&r).unwrap();
        assert!(p.len() == 20 && p.bytes().all(|b| b.is_ascii_hexdigit()), "{p}");
        assert_eq!(std::fs::read_to_string(format!("{r}/etc/ocbm/wifi_psk")).unwrap(), format!("{p}\n"));
        assert_eq!(std::fs::metadata(format!("{r}/etc/ocbm/wifi_psk")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(ap_network(&r).map(|n| n.1), Ok(p), "the same one again");
        let _ = std::fs::remove_dir_all(&r);
    }

    /// Mode `ap`'s listener: the seam's AP on its interface, and nothing else.
    #[test]
    fn mode_ap_listens_on_the_aps_address_on_its_interface_only() {
        let at = |want: &'static str| move |i: &str| (i == want).then(|| Ipv4Addr::new(192, 168, 43, 1));
        let ok = "result=ok\nbackend=mapped\nap_iface=wlan0\nap_ip=192.168.43.1\nwlan_mac=02:00:00:00:00:01\n";
        let want = Some((SocketAddrV4::new(Ipv4Addr::new(192, 168, 43, 1), ocbm_link::PORT), "wlan0".to_string()));
        assert_eq!(ap_bind(ok, at("wlan0")), want, "the AP's own address, from wlan0 only");
        assert_eq!(ap_bind(ok, at("sta0")), None, "the interface does not hold it (yet)");
        assert_eq!(ap_bind(&ok.replace("result=ok", "result=fail"), at("wlan0")), None, "an AP that did not start");
        assert_eq!(ap_bind("", at("wlan0")), None, "no AP (its state goes with it)");
        let ncm = ok.replace("192.168.43.1", "192.168.50.2");
        assert_eq!(ap_bind(&ncm, |_| Some(Ipv4Addr::new(192, 168, 50, 2))), None, "never NCM's subnet");
        let any = ok.replace("192.168.43.1", "0.0.0.0");
        assert_eq!(ap_bind(&any, |_| Some(Ipv4Addr::UNSPECIFIED)), None, "never 0.0.0.0");
        let moved = ok.replace("192.168.43.1", "10.0.0.1");
        assert_eq!(ap_bind(&moved, |_| Some(Ipv4Addr::new(10, 0, 0, 1))).map(|(a, _)| a.ip().octets()), Some([10, 0, 0, 1]), "/etc/wifi_ip's");
    }

    /// Mode `ap`'s object: mode, state, band, channel and (27 Nov 2026) whether a band change is on trial, the last key.
    #[test]
    fn mgmt_info_in_mode_ap_says_mode_state_band_channel_and_a_trial_only() {
        let j = |b, linked, listening, ch, pending| ap_info_json(b, linked, listening, ch, pending);
        assert_eq!(j(Band::G24, false, false, 36, false), "{\"mode\":\"ap\",\"state\":\"off\",\"ap_band\":\"2.4\",\"ap_channel\":36,\"band_pending\":false}");
        assert_eq!(j(Band::G24, false, true, 6, false), "{\"mode\":\"ap\",\"state\":\"up\",\"ap_band\":\"2.4\",\"ap_channel\":6,\"band_pending\":false}");
        assert_eq!(j(Band::G5, true, true, 36, false), "{\"mode\":\"ap\",\"state\":\"linked\",\"ap_band\":\"5\",\"ap_channel\":36,\"band_pending\":false}");
        assert_eq!(j(Band::G5, false, true, 6, true), "{\"mode\":\"ap\",\"state\":\"up\",\"ap_band\":\"5\",\"ap_channel\":6,\"band_pending\":true}", "5 GHz on trial, the AP not moved yet");
    }

    /// Mode `ap`'s look: raise, restart at once for a change, restart for another band's AP only with no CarPlay on
    /// it, and never over a bring-up under way.
    #[test]
    fn mode_aps_look_keeps_the_ap_up_on_its_band() {
        use ApAct::*;
        let d = |busy, running, asked, mark, carplay| ap_decide(busy, running, asked, mark, Band::G24, carplay);
        assert_eq!(d(true, false, true, None, false), Wait, "a bring-up or teardown under way, or a set-up network");
        assert_eq!(d(false, false, false, None, true), Raise, "no AP: raised, whatever runs");
        assert_eq!(d(false, true, true, Some("2.4"), true), Restart, "a change: at once, CarPlay or not");
        assert_eq!(d(false, true, false, Some("2.4"), false), Wait, "the band's AP");
        assert_eq!(d(false, true, false, Some("5"), false), Restart, "another band's, no CarPlay on it");
        assert_eq!(d(false, true, false, None, false), Restart, "one not started in mode ap");
        assert_eq!(d(false, true, false, None, true), Wait, "  but not under a phone's CarPlay");
        // ApKeep's pace (no AP runs on the test host): a look each 2 s, a raise each 15 s at most.
        let mut k = ApKeep::default();
        let t = Instant::now();
        assert_eq!(k.tick(t, Band::G24, false), Some("wifi_ap_on"));
        assert_eq!(k.tick(t + Duration::from_secs(1), Band::G24, false), None, "the next look is 2 s on");
        assert_eq!(k.tick(t + Duration::from_secs(3), Band::G24, false), None, "a raise not again within 15 s");
        assert_eq!(k.tick(t + Duration::from_secs(9), Band::G24, true), None, "a set-up network up: wait");
        k.restart = true;
        assert_eq!(k.tick(t + Duration::from_secs(17), Band::G24, false), Some("wifi_ap_on"), "no AP: a raise takes the band");
        assert!(!k.restart, "asked once");
        // No AP comes up: each raise waits twice the last (15, 30, 60 s ... 4 min).
        assert_eq!(k.tick(t + Duration::from_secs(40), Band::G24, false), None, "the third raise 30 s after the second");
        assert_eq!(k.tick(t + Duration::from_secs(48), Band::G24, false), Some("wifi_ap_on"));
        assert_eq!(k.tick(t + Duration::from_secs(100), Band::G24, false), None, "then 60 s");
        assert_eq!(k.tick(t + Duration::from_secs(108), Band::G24, false), Some("wifi_ap_on"));
    }

    #[test]
    fn the_link_file_is_stored_0600_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let path = format!("/tmp/ocbmd_selftest_wifi_store_{}", std::process::id());
        let c = LinkConf::on_hotspot(LinkKey([9; 32]), "net", &"cd".repeat(32));
        let kept = format!("{path}_bssid"); // the keeper's kept hotspot address: a new set-up clears it
        let channel = format!("{path}_channel"); // the hotspot's last channel: a hint the keeper keeps
        std::fs::write(&kept, "02:11:22:33:44:55\n").unwrap();
        std::fs::write(&channel, "6\n").unwrap();
        store(Some(&c), &path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(read_link_conf(&path), Some(c));
        assert!(!std::path::Path::new(&kept).exists(), "a new set-up: the kept address gone");
        assert!(std::path::Path::new(&channel).exists(), "  the last channel kept (round 1's rule)");
        let ap = LinkConf::on_ap(LinkKey([9; 32]), Band::G24, None);
        store(Some(&ap), &path).unwrap();
        assert_eq!(read_link_conf(&path), Some(ap), "mode ap over it");
        std::fs::write(&kept, "02:11:22:33:44:55\n").unwrap();
        store(None, &path).unwrap();
        assert!(!std::path::Path::new(&path).exists() && !std::path::Path::new(&kept).exists());
        store(None, &path).unwrap(); // removing nothing is fine
        let _ = std::fs::remove_file(&channel);
        assert_eq!(parse_link_file("key=short\n"), None);
    }

    #[test]
    fn station_state_and_ap_channel_read_back() {
        let s = parse_sta_state("iface=sta0\nstate=joined\nchannel=149\n");
        assert_eq!(s, Sta { iface: "sta0".into(), joined: true, channel: 149, none: false });
        assert!(parse_sta_state("iface=\nstate=unsupported\nchannel=0\n").none, "no station on this unit");
        assert_eq!(parse_sta_state("iface=sta0\nstate=joining\nchannel=149\n").channel, 0, "no channel unless joined");
        assert_eq!(ap_channel("interface=wlan0\nchannel=36\nhw_mode=a\n"), 36);
        assert_eq!(ap_channel("ssid=x\n"), 0);
        assert!(reserved_subnet(Ipv4Addr::new(192, 168, 43, 10)) && reserved_subnet(Ipv4Addr::new(192, 168, 50, 2)));
        assert!(!reserved_subnet(Ipv4Addr::new(172, 20, 10, 2)));
    }

    /// `ap_channel` is the running AP's: its per-session configuration's where it followed the station (ADDENDUM 6) or
    /// took mode `ap`'s band.
    #[test]
    fn ap_channel_is_the_running_configurations() {
        let dir = format!("/tmp/ocbmd_selftest_ap_conf_{}", std::process::id());
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (session, flash) = (format!("{dir}/hostapd_session.conf"), format!("{dir}/hostapd.conf"));
        std::fs::write(&flash, "interface=wlan0\nhw_mode=a\nchannel=36\n").unwrap();
        assert_eq!(ap_channel(&ap_conf_text(&session, &flash)), 36, "no session configuration: the flash file's");
        std::fs::write(&session, "interface=wlan0\nhw_mode=a\nchannel=149\n").unwrap();
        assert_eq!(ap_channel(&ap_conf_text(&session, &flash)), 149, "the AP followed the station: its session's");
        std::fs::write(&session, "interface=wlan0\nhw_mode=g\nchannel=6\n").unwrap();
        assert_eq!(ap_channel(&ap_conf_text(&session, &flash)), 6, "the AP on mode ap's 2.4 GHz: its session's");
        std::fs::remove_file(&session).unwrap();
        std::fs::remove_file(&flash).unwrap();
        assert_eq!(ap_channel(&ap_conf_text(&session, &flash)), 0, "neither: unknown");
        let _ = std::fs::remove_dir_all(&dir);
        // The hotspot on a radar channel and the AP on its own: joined, the two channels differ (Carlink's line).
        let dfs = Sta { iface: "sta0".into(), joined: true, channel: 100, none: false };
        assert_eq!(info_json(true, false, Some(&dfs), true, 36), "{\"mode\":\"hotspot\",\"state\":\"joined\",\"channel\":100,\"ap_channel\":36}");
    }

    /// No link and the hotspot mode: round 1's objects, byte for byte (Carlink reads them so).
    #[test]
    fn mgmt_info_names_states_and_channels_only() {
        let joined = Sta { iface: "sta0".into(), joined: true, channel: 36, none: false };
        let none = Sta { none: true, ..Sta::default() };
        assert_eq!(info_json(true, false, Some(&none), false, 36), "{\"mode\":\"hotspot\",\"state\":\"unsupported\",\"channel\":0,\"ap_channel\":36}");
        assert_eq!(info_json(false, false, None, false, 36), "{\"mode\":\"off\",\"state\":\"off\",\"channel\":0,\"ap_channel\":36}");
        assert_eq!(info_json(true, false, None, false, 36), "{\"mode\":\"hotspot\",\"state\":\"joining\",\"channel\":0,\"ap_channel\":36}");
        assert_eq!(info_json(true, false, Some(&joined), false, 36), "{\"mode\":\"hotspot\",\"state\":\"joined\",\"channel\":36,\"ap_channel\":36}");
        assert_eq!(info_json(true, true, Some(&joined), true, 44), "{\"mode\":\"hotspot\",\"state\":\"linked\",\"channel\":36,\"ap_channel\":44}");
    }

    /// The listener's address in each mode: the bench lever's interface first, else the AP's in mode `ap`, else the
    /// station's while joined; never a station on the AP's or NCM's subnet.
    #[test]
    fn the_listener_takes_the_stations_address_in_the_hotspot_mode() {
        let joining = Sta { iface: "lo0".into(), joined: false, channel: 0, none: false };
        assert_eq!(listen_addr(None, Some(&joining), false), None, "the station not joined: nowhere");
        assert_eq!(listen_addr(None, None, false), None, "no keeper state: nowhere");
        assert_eq!(listen_addr(None, Some(&Sta { iface: "no_such_if0".into(), joined: true, ..joining.clone() }), false), None, "no address on it");
        assert_eq!(listen_addr(None, Some(&Sta { joined: true, ..joining.clone() }), false), None, "loopback is never the station's");
        assert_eq!(listen_addr(None, Some(&Sta { joined: true, ..joining }), true), None, "mode ap: the AP's only (none here)");
    }

    #[test]
    fn hello_nonces_are_read_from_the_first_frame() {
        assert_eq!(hello_nonce(ocbm_proto::CH_CTRL, &[ocbm_proto::CT_HELLO, 1, 4, 3, 2, 1]), Some(0x0102_0304));
        assert_eq!(hello_nonce(ocbm_proto::CH_CTRL, &[ocbm_proto::CT_HELLO, 1]), Some(0));
        assert_eq!(hello_nonce(ocbm_proto::CH_CTRL, &[ocbm_proto::CT_HEARTBEAT]), None);
        assert_eq!(hello_nonce(ocbm_proto::CH_MGMT, &[ocbm_proto::CT_HELLO]), None);
    }

    fn read_for(f: &mut File, want: usize, secs: u64) -> Vec<u8> {
        let mut out = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut b = [0u8; 4096];
        while out.len() < want && Instant::now() < deadline {
            match f.read(&mut b) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&b[..n]),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        out
    }

    fn eof_within(f: &mut File, secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut b = [0u8; 256];
        while Instant::now() < deadline {
            match f.read(&mut b) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        false
    }

    /// The listener on loopback: a wrong key is refused, the host's link carries both ways and sends keepalives, and
    /// a host that goes silent is dropped after DEAD_AFTER.
    #[test]
    fn a_link_relays_both_ways_keeps_alive_and_ends_on_silence() {
        let key = LinkKey([5u8; 32]);
        let shared = Shared::new(Some(key.clone()));
        let mut l = start_listener(shared.clone(), Bind::Fixed(loopback0())).unwrap();
        let addr = l.fixed.unwrap();

        let mut bad = TcpStream::connect(addr).unwrap();
        bad.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        assert!(host_handshake(&mut bad, &LinkKey([6u8; 32]), [1u8; 32]).is_err());

        let mut h = TcpStream::connect(addr).unwrap();
        h.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut sess = host_handshake(&mut h, &key, [2u8; 32]).unwrap();
        let a = l.rx.recv_timeout(Duration::from_secs(3)).expect("the authenticated link");
        l.drain_wake();
        let mut link = start_link(a).unwrap();

        h.write_all(&sess.tx.seal(b"HELLO frame bytes")).unwrap();
        let last_sent = Instant::now(); // the host sends nothing after this, not even a keepalive
        assert_eq!(read_for(&mut link.from_host, 17, 3), b"HELLO frame bytes");
        link.to_host.as_mut().unwrap().write_all(b"HELLO_ACK").unwrap();
        // The box's next records: the data, then keepalives once it has nothing to send.
        let (mut got, mut keepalives) = (Vec::new(), 0);
        let mut b = [0u8; 256];
        let deadline = Instant::now() + Duration::from_millis(2600);
        while Instant::now() < deadline {
            while let Some(p) = sess.rx.next().unwrap() {
                if p.is_empty() {
                    keepalives += 1;
                } else {
                    got.extend_from_slice(&p);
                }
            }
            if keepalives >= 2 {
                break;
            }
            let n = h.read(&mut b).unwrap();
            sess.rx.push(&b[..n]);
        }
        assert_eq!(got, b"HELLO_ACK");
        assert!(keepalives >= 2, "keepalives from an idle box: {keepalives}");
        // Its counters, which its end lines and the loop's 30 s line read (ADDENDUM 8 (b)).
        let st = &link.stats;
        assert_eq!((st.in_records.load(Ordering::Relaxed), st.in_bytes.load(Ordering::Relaxed)), (1, 17));
        assert!(st.out_records.load(Ordering::Relaxed) >= 3 && st.out_keepalives.load(Ordering::Relaxed) >= 2);
        assert_eq!(st.out_bytes.load(Ordering::Relaxed), 9);
        assert!(link.stats_line().contains("; in 1 records, 17 B, the last "), "{}", link.stats_line());

        // The host has been silent since its frame (no keepalive): the box drops it DEAD_AFTER after that, and the
        // loop's end reads EOF.
        let dead = ocbm_link::DEAD_AFTER;
        assert!(eof_within(&mut link.from_host, dead.as_secs() + 2), "a silent host's link should end");
        let took = last_sent.elapsed();
        assert!(took >= dead - Duration::from_millis(100) && took <= dead + Duration::from_secs(1), "ended {took:?} after the host's last record");
        shared.stop.store(true, Ordering::Release);
    }

    /// Two links from one listener on loopback, each with its host's socket and session; the listener's stop flag.
    fn two_links(key: u8) -> (Arc<Shared>, [(TcpStream, Session, Link); 2]) {
        let key = LinkKey([key; 32]);
        let shared = Shared::new(Some(key.clone()));
        let l = start_listener(shared.clone(), Bind::Fixed(loopback0())).unwrap();
        let open = |nonce: u8| {
            let mut h = TcpStream::connect(l.fixed.unwrap()).unwrap();
            h.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let sess = host_handshake(&mut h, &key, [nonce; 32]).unwrap();
            // The listener takes the next handshake from this address once this one is over, before its link comes.
            let link = start_link(l.rx.recv_timeout(Duration::from_secs(3)).expect("the authenticated link")).unwrap();
            (h, sess, link)
        };
        let links = [open(1), open(2)];
        (shared, links)
    }

    /// The dead rule's figure (6 s since 1 Dec 2026, as Carlink's): a head unit's own Wi-Fi scan held a link silent up
    /// to 4.6 s on the benches, 5.6 s counted from a keepalive a second before it. Two links, their hosts' last records
    /// at once: A's host sends again 5.6 s on, and the box takes that record and keeps A; B's host sends nothing more,
    /// and the box ends B 6 s after its last record, not sooner.
    #[test]
    fn a_silence_of_5_6_s_keeps_a_link_and_one_of_6_s_ends_it() {
        let (shared, [(mut ha, mut sa, mut a), (mut hb, mut sb, mut b)]) = two_links(9);
        ha.write_all(&sa.tx.seal(b"A")).unwrap();
        let a_sent = Instant::now();
        hb.write_all(&sb.tx.seal(b"B")).unwrap();
        let b_sent = Instant::now();
        assert_eq!((read_for(&mut a.from_host, 1, 3), read_for(&mut b.from_host, 1, 3)), (b"A".to_vec(), b"B".to_vec()));
        std::thread::sleep(Duration::from_millis(5_600).saturating_sub(a_sent.elapsed()));
        ha.write_all(&sa.tx.seal(b"after 5.6 s")).unwrap();
        assert_eq!(read_for(&mut a.from_host, 11, 1), b"after 5.6 s", "A outlived 5.6 s of silence");
        assert!(eof_within(&mut b.from_host, 3), "B's silence went on: its link ends");
        let took = b_sent.elapsed();
        let dead = ocbm_link::DEAD_AFTER;
        assert!(took >= dead - Duration::from_millis(100) && took <= dead + Duration::from_secs(1), "B ended {took:?} after its last record");
        let mut x = [0u8; 8];
        assert!(matches!(a.from_host.read(&mut x), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock), "A goes on");
        assert_eq!(a.stats.box_shut.load(Ordering::SeqCst), 0, "nothing of the box's ended A");
        shared.stop.store(true, Ordering::Release);
    }

    /// The box's output for `l`'s host pushed until its writer is stuck (the host reads nothing, so its socket fills):
    /// the bytes pushed, and `crate::mono_ms()` when the stuck write began.
    fn fill_until_stuck(l: &mut Link) -> (usize, u64) {
        let chunk = [0x5au8; 16 * 1024];
        let (mut pushed, end) = (0, Instant::now() + Duration::from_secs(5));
        loop {
            assert!(Instant::now() < end, "the writer never got stuck ({pushed} B pushed)");
            match l.to_host.as_mut().unwrap().write(&chunk) {
                Ok(n) => pushed += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    // The pipe full, and one write under way for 300 ms: stuck.
                    let w = l.stats.write_since_ms.load(Ordering::Relaxed);
                    if w != 0 && crate::mono_ms().saturating_sub(w) >= 300 {
                        return (pushed, w);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("the link's output: {e}"),
            }
        }
    }

    /// The write side has the same figure (a send that moves nothing for 6 s fails): a host whose radio is away while
    /// the box sends, then back within 5.6 s, keeps its link. Two links whose hosts keep alive (so the read rule never
    /// comes first) and read nothing while the box's output fills their sockets: C's host reads again 5.6 s into its
    /// stuck write and gets every byte, and C goes on; D's never reads, and its writer ends D, never before 6 s. On the
    /// Mac's loopback about 12.3 s after the stuck write began: its first send moved part of the record before the
    /// socket filled, and returned that part 6 s on; the rest's send waited its own 6 s (start_link).
    #[test]
    fn a_write_stuck_5_6_s_keeps_a_link_and_one_stuck_on_ends_it_after_6_s() {
        let (shared, [(mut hc, mut sc, mut c), (mut hd, mut sd, mut d)]) = two_links(10);
        let (pushed, c_stuck) = fill_until_stuck(&mut c);
        let (_, d_stuck) = fill_until_stuck(&mut d);
        let mut kept = Instant::now() - Duration::from_secs(1);
        let mut keep_alive = |hc: &mut TcpStream, sc: &mut Session, hd: &mut TcpStream, sd: &mut Session| {
            if kept.elapsed() >= Duration::from_millis(500) {
                kept = Instant::now();
                let _ = hc.write_all(&sc.tx.keepalive());
                let _ = hd.write_all(&sd.tx.keepalive()); // fails once D has ended
            }
        };
        while crate::mono_ms() < c_stuck + 5_600 {
            keep_alive(&mut hc, &mut sc, &mut hd, &mut sd);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(c.stats.box_shut.load(Ordering::SeqCst), 0, "C's write stuck 5.6 s: still waiting");
        // C's host reads again: every byte the box had for it, in order, and C goes on.
        hc.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let (mut got, mut b, end) = (0, vec![0u8; 64 * 1024], Instant::now() + Duration::from_secs(5));
        while got < pushed && Instant::now() < end {
            keep_alive(&mut hc, &mut sc, &mut hd, &mut sd);
            if let Ok(n @ 1..) = hc.read(&mut b) {
                sc.rx.push(&b[..n]);
                while let Some(p) = sc.rx.next().unwrap() {
                    assert!(p.iter().all(|&x| x == 0x5a));
                    got += p.len();
                }
            }
        }
        assert_eq!(got, pushed, "C's host got every byte");
        // D's writer ends D: never before 6 s into its stuck write.
        let mut x = [0u8; 8];
        let (mut ended, end) = (None, Instant::now() + Duration::from_secs(16));
        while ended.is_none() && Instant::now() < end {
            keep_alive(&mut hc, &mut sc, &mut hd, &mut sd);
            match d.from_host.read(&mut x) {
                Ok(0) => ended = Some(crate::mono_ms()),
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let took = ended.expect("D's link ended") - d_stuck;
        assert!((5_900..=15_000).contains(&took), "D ended {took} ms into its stuck write");
        assert_eq!(d.stats.box_shut.load(Ordering::SeqCst), SHUT_BY_WRITER, "D's writer ended it");
        hc.write_all(&sc.tx.seal(b"C goes on")).unwrap();
        assert_eq!(read_for(&mut c.from_host, 9, 2), b"C goes on");
        assert_eq!(c.stats.box_shut.load(Ordering::SeqCst), 0, "nothing of the box's ended C");
        shared.stop.store(true, Ordering::Release);
    }

    #[test]
    fn a_closed_host_reads_as_eof_at_once() {
        let key = LinkKey([4u8; 32]);
        let shared = Shared::new(Some(key.clone()));
        let l = start_listener(shared.clone(), Bind::Fixed(loopback0())).unwrap();
        let mut h = TcpStream::connect(l.fixed.unwrap()).unwrap();
        h.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let _sess = host_handshake(&mut h, &key, [2u8; 32]).unwrap();
        let mut link = start_link(l.rx.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap();
        drop(h);
        assert!(eof_within(&mut link.from_host, 2));
        assert_eq!(link.stats.box_shut.load(Ordering::SeqCst), 0, "the host's close: the box shut nothing first");
        assert_eq!(eof_reason(0), "the host closed the link");
        shared.stop.store(true, Ordering::Release);
    }

    /// A link the box ends itself reads as the box's end, not as the host's (ADDENDUM 8 (b): its reader said "the host
    /// closed the link" after the box's own shutdown too).
    #[test]
    fn a_link_the_box_closes_is_told_from_one_the_host_closed() {
        let key = LinkKey([3u8; 32]);
        let shared = Shared::new(Some(key.clone()));
        let l = start_listener(shared.clone(), Bind::Fixed(loopback0())).unwrap();
        let mut h = TcpStream::connect(l.fixed.unwrap()).unwrap();
        h.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let _sess = host_handshake(&mut h, &key, [2u8; 32]).unwrap();
        let mut link = start_link(l.rx.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap();
        link.close();
        assert!(eof_within(&mut link.from_host, 2));
        assert_eq!(link.stats.box_shut.load(Ordering::SeqCst), SHUT_BY_LOOP);
        assert_eq!(eof_reason(SHUT_BY_LOOP), "the box closed the link (the loop ended it)");
        // The writer's own end (a failed or stuck write, or the loop dropping the link's output) shuts it first too.
        link.stats.box_shut.store(0, Ordering::SeqCst);
        link.stats.shut(SHUT_BY_WRITER);
        link.stats.shut(SHUT_BY_LOOP);
        assert_eq!(link.stats.box_shut.load(Ordering::SeqCst), SHUT_BY_WRITER, "the first to shut it is the one named");
        assert_eq!(eof_reason(SHUT_BY_WRITER), "the box closed the link (its writer ended)");
        shared.stop.store(true, Ordering::Release);
    }

    /// A box another host holds closes a new connection before its hello (Carlink reads that as busy); a wrong key is
    /// closed only after the host's proof.
    #[test]
    fn a_busy_box_closes_before_its_hello_and_a_wrong_key_after_the_proof() {
        let key = LinkKey([3u8; 32]);
        let shared = Shared::new(Some(key.clone()));
        let l = start_listener(shared.clone(), Bind::Fixed(loopback0())).unwrap();
        let addr = l.fixed.unwrap();
        shared.busy_until_ms.store(crate::mono_ms() + 10_000, Ordering::Release);
        let mut c = TcpStream::connect(addr).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut hello = [0u8; ocbm_link::HELLO_LEN];
        let n = c.read(&mut hello).unwrap_or(0);
        assert_eq!(n, 0, "busy: EOF before any byte of the box's hello");
        shared.busy_until_ms.store(0, Ordering::Release);
        let mut w = TcpStream::connect(addr).unwrap();
        w.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        w.read_exact(&mut hello).unwrap();
        assert_eq!(&hello[..4], b"OCBW", "free: the box's hello");
        let mut reply = [0u8; ocbm_link::REPLY_LEN];
        reply[..4].copy_from_slice(b"OCBW");
        reply[4] = 1;
        w.write_all(&reply).unwrap(); // a proof with no key behind it
        let mut b = [0u8; 32];
        assert!(matches!(w.read(&mut b), Ok(0) | Err(_)), "a wrong proof: closed, no proof from the box");
        shared.stop.store(true, Ordering::Release);
    }

    /// A peer that drips one byte of its reply every 300 ms: in time for every read, so a per-read limit would hold its
    /// slot for 20 s. It is cut 5 s after it connected, all reads together.
    fn slow_drip(addr: SocketAddr) -> (TcpStream, Instant) {
        let s = TcpStream::connect(addr).unwrap();
        let t0 = Instant::now();
        let w = s.try_clone().unwrap();
        std::thread::spawn(move || {
            for _ in 0..ocbm_link::REPLY_LEN {
                if (&w).write_all(b"O").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        (s, t0)
    }

    /// When the box ended a connection, counted from `t0`: its EOF, read past whatever it sent first.
    fn cut_after(mut s: TcpStream, t0: Instant) -> Duration {
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut b = [0u8; 256];
        while matches!(s.read(&mut b), Ok(n) if n > 0) {}
        t0.elapsed()
    }

    /// A stranger dripping bytes from one address costs one slot, its own address's, and only for the handshake's 5 s
    /// in all: the paired host from another address gets in at once meanwhile. Two addresses on a dual-stack loopback
    /// listener (::1 and 127.0.0.1, which macOS has where it has no 127.0.0.2).
    #[test]
    fn a_slow_drip_stranger_is_cut_at_five_seconds_and_the_paired_host_gets_in_meanwhile() {
        let key = LinkKey([7u8; 32]);
        let shared = Shared::new(Some(key.clone()));
        let l = start_listener(shared.clone(), Bind::Fixed("[::]:0".parse().unwrap())).unwrap();
        let port = l.fixed.unwrap().port();
        let (stranger, t0) = slow_drip(SocketAddr::new(IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), port));
        std::thread::sleep(Duration::from_millis(200));
        let mut h = TcpStream::connect(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).unwrap();
        h.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let hs = Instant::now();
        assert!(host_handshake(&mut h, &key, [2u8; 32]).is_ok(), "the paired host, from another address");
        assert!(hs.elapsed() < Duration::from_secs(2), "at once, not after the stranger's slot");
        let took = cut_after(stranger, t0);
        assert!(took >= Duration::from_millis(4500) && took <= Duration::from_millis(6500), "the stranger cut after {took:?}");
        shared.stop.store(true, Ordering::Release);
    }

    /// `cond` true within `secs` s, looked at every 50 ms.
    fn wait_for(cond: impl Fn() -> bool, secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        cond()
    }

    /// The keeper's lock as ocbmd reads it (30 Nov 2026): its pid is the keeper's while its /proc command line names the
    /// script, or with no /proc entry while it lives; the lock's `stopping` naming that pid: stopping. A pid gone, a
    /// zombie (its command line empty) or now another process's: no keeper, so a stale lock never holds a start up and
    /// its pid is never signalled.
    #[test]
    fn the_keepers_lock_is_read_and_a_stale_one_is_no_keeper() {
        let r = format!("/tmp/ocbmd_selftest_keeper_at_{}", std::process::id());
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(format!("{r}/lock")).unwrap();
        let k = KeeperAt { lock: format!("{r}/lock"), proc_dir: format!("{r}/proc"), script: "/script/wifi_sta.sh".into(), ..KeeperAt::adapter() };
        let mut live = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let _ = gone.wait();
        let (lp, gp) = (live.id() as i32, gone.id() as i32);
        let pid = |p: i32| std::fs::write(format!("{r}/lock/pid"), format!("{p}\n")).unwrap();
        let cmdline = |c: &[u8]| {
            std::fs::create_dir_all(format!("{r}/proc/{lp}")).unwrap();
            std::fs::write(format!("{r}/proc/{lp}/cmdline"), c).unwrap();
        };
        assert_eq!(keeper_at(&k), Keeper::None, "no pid in the lock");
        pid(gp);
        assert_eq!(keeper_at(&k), Keeper::None, "its pid gone (no /proc entry, and kill finds none)");
        pid(lp);
        assert_eq!(keeper_at(&k), Keeper::Running(lp), "no /proc entry and the pid alive (a host without /proc)");
        cmdline(b"sh\0/script/wifi_sta.sh\0");
        assert_eq!(keeper_at(&k), Keeper::Running(lp), "its command line names the script");
        std::fs::write(format!("{r}/lock/stopping"), format!("{gp}\n")).unwrap();
        assert_eq!(keeper_at(&k), Keeper::Running(lp), "a stopping mark of another pid's: running");
        std::fs::write(format!("{r}/lock/stopping"), format!("{lp}\n")).unwrap();
        assert_eq!(keeper_at(&k), Keeper::Stopping(lp), "its own pid in the mark: stopping");
        cmdline(b"sleep\x0030\x00");
        assert_eq!(keeper_at(&k), Keeper::None, "the pid now another process's: no keeper");
        cmdline(b"");
        assert_eq!(keeper_at(&k), Keeper::None, "a zombie (its command line empty): no keeper");
        std::fs::write(format!("{r}/lock/pid"), "x\n").unwrap();
        assert_eq!(keeper_at(&k), Keeper::None, "no number");
        let _ = live.kill();
        let _ = live.wait();
        let _ = std::fs::remove_dir_all(&r);
    }

    /// The keeper watch (30 Nov 2026): no look before KEEPER_FIRST from a hotspot's being there (ocbm_boot.sh's keeper,
    /// or the set-up's restart, comes first), then one each KEEPER_LOOK while a keeper runs; none there again after a
    /// start: twice the wait each time, 5 min at most; no hotspot: nothing, and KEEPER_FIRST again once there is one.
    #[test]
    fn the_keeper_watch_looks_after_its_first_wait_then_each_ten_seconds_and_backs_off() {
        let mut w = KeeperWatch::default();
        let t0 = Instant::now();
        assert!(!w.due(t0, false) && !w.due(t0, true), "the first ask with a hotspot: no look yet");
        assert!(!w.due(t0 + KEEPER_FIRST - Duration::from_millis(1), true));
        let t = t0 + KEEPER_FIRST;
        assert!(w.due(t, true), "KEEPER_FIRST on");
        w.seen(t, true);
        assert!(!w.due(t + KEEPER_LOOK - Duration::from_millis(1), true) && w.due(t + KEEPER_LOOK, true), "a keeper running: each 10 s");
        let mut at = t + KEEPER_LOOK;
        let mut waits = Vec::new();
        for _ in 0..7 {
            w.seen(at, false);
            let mut d = Duration::from_secs(1);
            while !w.due(at + d, true) {
                d += Duration::from_secs(1);
            }
            waits.push(d.as_secs());
            at += d;
        }
        assert_eq!(waits, [20, 40, 80, 160, 300, 300, 300], "none there again after each start: twice the wait, 5 min at most");
        w.seen(at, true);
        assert!(w.due(at + KEEPER_LOOK, true), "one running again: 10 s");
        assert!(!w.due(at + KEEPER_LOOK, false), "no hotspot (none, mode ap, a set-up to apply): nothing");
        assert!(!w.due(at + KEEPER_LOOK * 2, true) && w.due(at + KEEPER_LOOK * 2 + KEEPER_FIRST, true), "a hotspot again: KEEPER_FIRST first");
    }

    /// The hotspot mode's fallback (2 Dec 2026, btd's link_fallback.rs) at the watch: a look that finds the link given
    /// up starts nothing and says so once, looks again each KEEPER_LOOK with no back-off, and a look after the flag went
    /// is as before (said again should the link be given up again).
    #[test]
    fn the_keeper_watch_parks_while_the_link_is_given_up_and_says_so_once() {
        let mut w = KeeperWatch::default();
        let t0 = Instant::now();
        assert!(!w.due(t0, true));
        let t = t0 + KEEPER_FIRST;
        assert!(w.due(t, true) && w.parked_at(t), "the first look: parked, said");
        assert!(!w.due(t + KEEPER_LOOK - Duration::from_millis(1), true) && w.due(t + KEEPER_LOOK, true), "each 10 s");
        assert!(!w.parked_at(t + KEEPER_LOOK), "not said again");
        w.parked = false; // keeper_tick: a look with no flag
        w.seen(t + KEEPER_LOOK * 2, false);
        assert!(w.due(t + KEEPER_LOOK * 4, true), "a start counted from 0: 20 s, no back-off from the parked looks");
        assert!(w.parked_at(t + KEEPER_LOOK * 4), "given up again: said again");
    }

    /// The fallback's lapse at the watch (3 Dec 2026): LAPSE from the flag's time, however the looks fall (the last one
    /// comes at the window's end), once, with no host; a host's hold keeps it for good; a flag older than this start of
    /// ocbmd begins held; another flag (another mtime) is a window of its own; a look with no flag forgets it.
    #[test]
    fn the_fallback_lapses_once_lapse_from_its_flags_time_with_no_host() {
        let t0 = Instant::now();
        let wall = std::time::SystemTime::now();
        let flag = wall - Duration::from_secs(5);
        let up = Duration::from_secs(600);
        let run = |w: &mut KeeperWatch, flag: std::time::SystemTime, up: Duration, hold_at: Option<u64>| {
            let mut lapses = Vec::new();
            for ms in (0..=200_000u64).step_by(100) {
                let (now, wall) = (t0 + Duration::from_millis(ms), wall + Duration::from_millis(ms));
                if hold_at == Some(ms) {
                    w.hold(now, wall, up, flag);
                }
                if w.due(now, true) {
                    w.parked_at(now);
                    if w.lapse_due(now, wall, up, flag) {
                        lapses.push(ms);
                    }
                }
            }
            lapses
        };
        // The flag written 5 s before t0, first seen KEEPER_FIRST on (35 s from its time): lapsed 60 s from its time
        // (t0 + 55 s), on time between the 10 s looks, once.
        assert_eq!(run(&mut KeeperWatch::default(), flag, up, None), [55_000]);
        let none: [u64; 0] = [];
        assert_eq!(run(&mut KeeperWatch::default(), flag, up, Some(50_000)), none, "held 55 s in: never");
        assert_eq!(run(&mut KeeperWatch::default(), flag, Duration::from_secs(3), None), none, "older than ocbmd");

        let mut w = KeeperWatch::default();
        assert!(!w.due(t0, true) && w.due(t0 + KEEPER_FIRST, true));
        assert!(w.hold(t0 + KEEPER_FIRST, wall, up, flag) && !w.hold(t0 + KEEPER_FIRST, wall, up, flag), "said once");
        let next = flag + Duration::from_secs(90);
        assert!(!w.lapse_due(t0 + KEEPER_FIRST, wall, up, next), "another flag: a window of its own");
        assert!(w.lapse_due(t0 + KEEPER_FIRST + LAPSE, wall, up, next), "...not held by the one before");
        assert!(!w.lapse_due(t0 + KEEPER_FIRST + LAPSE * 2, wall, up, next), "once");
        w.seen(t0 + KEEPER_FIRST * 4, true);
        assert!(w.fb.is_none(), "a look with no flag: nothing followed");
    }

    /// The fallback's flag at the keeper (2 Dec 2026): while it is there neither the watch's start nor a restart starts
    /// a keeper; cleared (a host's CT_STOP, a new link set-up), the watch's start starts one; set again while one runs,
    /// that keeper stops itself at its next pass. The keeper's own script, in a scratch root.
    #[test]
    fn the_links_fallback_holds_every_keeper_start_until_it_is_cleared() {
        let k = keeper_scratch("fallback", "Example Hotspot", "0.2");
        let log = || std::fs::read_to_string(&k.log).unwrap_or_default();
        let give_up = || std::fs::write(&k.fallback, "channel=6 after=35\n").unwrap();
        give_up();
        assert!(fallback_on(&k));
        keeper_ensure_now(&k);
        assert_eq!(keeper_restart_now(&k), None, "no keeper to stop, and none started");
        std::thread::sleep(Duration::from_millis(500));
        assert!(keepers_running(&k).is_empty() && keeper_at(&k) == Keeper::None, "given up: no keeper\n{}", log());
        assert!(fallback_clear(&k, "a test") && !fallback_on(&k), "cleared");
        assert!(!fallback_clear(&k, "a test"), "nothing to clear");
        keeper_ensure_now(&k);
        assert!(wait_for(|| matches!(keeper_at(&k), Keeper::Running(_)), 10), "cleared: one started\n{}", log());
        give_up();
        assert!(wait_for(|| keeper_at(&k) == Keeper::None && keepers_running(&k).is_empty(), 10), "it stopped itself: {:?}\n{}", keeper_at(&k), log());
        assert!(log().contains("the hotspot link is given up for this boot (btd's fallback"), "{}", log());
        keeper_scratch_end(&k);
    }

    /// The 30 Nov 2026 bench (build 2.7.1 ocbm ad0be08): a new hotspot set up over USB while the keeper ran beside a
    /// phone's CarPlay; ocbmd's restart waited 3 s for the keeper to stop, then started the next one, which found the
    /// first still stopping, said "already running" and left: no keeper ran after, until the next boot. Here the
    /// keeper's own script, its stop held up as on the adapter (a SIGTERM waits for the command it runs: here its tick's
    /// 4 s sleep), and keeper_restart: the first one gone, then one keeper, on the new hotspot, none left as running.
    #[test]
    fn a_hotspot_replaced_while_the_keeper_runs_ends_with_one_keeper_on_the_new_one() {
        let mut k = keeper_scratch("replace", "Old Hotspot", "4");
        let r = k.env[0].1.clone();
        let conf = || std::fs::read_to_string(format!("{r}/tmp/wpa_sta.conf")).unwrap_or_default();
        let ssid = |s: &str| format!("\tssid={}\n", ocbm_link::hex(s.as_bytes()));
        let log = || std::fs::read_to_string(&k.log).unwrap_or_default();
        assert_eq!(keeper_restart_now(&k), None, "no keeper yet: one started");
        assert!(wait_for(|| conf().contains(&ssid("Old Hotspot")) && log().contains("scans every channel (no AP up)"), 10), "the first keeper's first pass:\n{}", log());
        let Keeper::Running(first) = keeper_at(&k) else { panic!("{:?}\n{}", keeper_at(&k), log()) };
        // In its tick's sleep now: the SIGTERM waits for it (the next keeper ticks each 0.2 s).
        std::thread::sleep(Duration::from_millis(300));
        keeper_scratch_link(&k, "New Hotspot");
        k.env[1].1 = "0.2".into();
        let took = keeper_restart_now(&k).expect("the first keeper stopped");
        assert!(took >= Duration::from_secs(3) && took < KEEPER_STOP_WAIT, "its stop outlasted ad0be08's 3 s, and was waited out ({took:?})");
        assert!(
            wait_for(|| conf().contains(&ssid("New Hotspot")) && matches!(keeper_at(&k), Keeper::Running(p) if p != first), 10),
            "the next keeper on the new hotspot: {:?}\n{}",
            keeper_at(&k),
            log()
        );
        let running = keepers_running(&k);
        let Keeper::Running(next) = keeper_at(&k) else { unreachable!() };
        assert_eq!(running, [next], "exactly one keeper, the lock's");
        assert!(!log().contains("already running"), "none left as running:\n{}", log());
        assert_eq!(log().matches("] stopping").count(), 1, "the first one stopped once");
        keeper_scratch_end(&k);
    }

    /// A stale lock never holds a start up and its pid is never signalled (30 Nov 2026): its pid now another process's
    /// (its /proc command line names something else), the restart signals nothing, waits for nothing, and the keeper it
    /// starts takes the lock; its pid gone (a keeper killed outright), the watch's start does the same.
    #[test]
    fn a_stale_keeper_lock_is_never_signalled_and_never_blocks_a_start() {
        let k = keeper_scratch("stale", "Example Hotspot", "0.2");
        let r = k.env[0].1.clone();
        let mut other = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let op = other.id() as i32;
        std::fs::create_dir_all(format!("{r}/proc/{op}")).unwrap();
        std::fs::write(format!("{r}/proc/{op}/cmdline"), b"sleep\x0030\x00").unwrap();
        std::fs::create_dir_all(&k.lock).unwrap();
        std::fs::write(format!("{}/pid", k.lock), format!("{op}\n")).unwrap();
        assert_eq!(keeper_restart_now(&k), None, "no keeper to stop: nothing signalled, nothing waited for");
        assert!(wait_for(|| matches!(keeper_at(&k), Keeper::Running(p) if p != op), 10), "the keeper took the lock: {:?}", keeper_at(&k));
        assert!(other.try_wait().unwrap().is_none(), "the other process was not signalled");
        let _ = other.kill();
        let _ = other.wait();
        keeper_scratch_end(&k);
        let k = keeper_scratch("stale2", "Example Hotspot", "0.2");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let _ = gone.wait();
        std::fs::create_dir_all(&k.lock).unwrap();
        std::fs::write(format!("{}/pid", k.lock), format!("{}\n", gone.id())).unwrap();
        keeper_ensure_now(&k);
        assert!(wait_for(|| matches!(keeper_at(&k), Keeper::Running(p) if p != gone.id() as i32), 10), "taken: {:?}", keeper_at(&k));
        keeper_scratch_end(&k);
    }

    /// A reader-only start's rule for USB frames with no HELLO (1 Dec 2026): a run is frames each no more than
    /// USB_LIVE_GAP after the one before, and a live host's once it has lasted USB_LIVE_FOR. A 1 Hz beat gets there at
    /// its fourth beat (its fifth if a little fast), frames further apart or a burst never do.
    #[test]
    fn usb_frames_with_no_hello_are_a_live_host_once_they_have_kept_coming_3_s() {
        let t0 = Instant::now();
        let lives = |secs: &[f64]| -> Vec<bool> {
            let mut run = None;
            secs.iter()
                .map(|&s| {
                    let (r, live) = usb_run(run, t0 + Duration::from_secs_f64(s));
                    run = Some(r);
                    live
                })
                .collect()
        };
        assert_eq!(usb_run(None, t0), (UsbRun { first: t0, last: t0, frames: 1 }, false), "a first frame: a run of one");
        assert_eq!(lives(&[0.0, 1.0, 2.0, 3.0]), [false, false, false, true], "1 Hz: the fourth beat");
        assert_eq!(lives(&[0.0, 1.1, 2.2, 3.3]), [false, false, false, true], "a little slow");
        assert_eq!(lives(&[0.0, 0.95, 1.9, 2.85, 3.8]), [false, false, false, false, true], "a little fast: the fifth");
        assert_eq!(lives(&[0.0, 2.0, 4.0]), [false, false, true], "2 s apart is still one run");
        assert_eq!(lives(&[0.0, 2.001, 4.002, 6.003, 8.004]), [false; 5], "more than 2 s apart: never");
        assert_eq!(lives(&[0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9]), [false; 10], "a burst within 1 s: never");
        assert_eq!(lives(&[0.0, 0.5, 1.0, 3.1, 3.6, 4.1]), [false; 6], "two bursts 2.1 s apart: never");
    }
}
