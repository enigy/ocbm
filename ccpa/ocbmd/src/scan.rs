//! MGMT_WIFI_SCAN (the owner's request of 30 Nov 2026): the networks the adapter's station hears, for the hotspot
//! mode's set-up, so Carlink lists them with no Android permission. The wire format is docs/carplay/01_OCBM_PROTOCOL.md,
//! "MGMT_WIFI_SCAN" (`ocbm_proto::MGMT_WIFI_SCAN` and the `WIFI_SCAN_*`, `WIFI_SEC_*`, `WIFI_NET_*` constants).
//!
//! WHO SCANS: never ocbmd. It runs the station keeper's script's entry, `wifi_sta.sh scan fresh|force|last`, one at a
//! time, and reads its stdout through a pipe it never waits on, on the loop's ticks ([`Scan::tick`]): the list (`ocbmd
//! wpa ... list`: `L`, the age, the list) or a word, `busy`, `busy_ap`, `none` (no station) or `failed`. The script
//! decides everything about the radio: busy in a CarPlay start (the keeper's own START_QUIET rule) or with the seam's
//! wlan lock held, busy_ap while the CarPlay AP runs on the station's interface (by the interface it serves, link or
//! not: an AP on the other one is scanned beside, 1 Dec 2026). With a hotspot set up the running keeper scans between
//! its own steps (`host_scan`), the entry holding the wlan lock, and `last` reads the keeper's supplicant without a
//! scan; with none, `radio_hal.sh wifi_scan` scans with a supplicant of its own under the wlan lock, and `last` says
//! `none` (LAST then answers the last FRESH's list).
//!
//! FORCE (the owner's "Option B", 30 Nov 2026; since 1 Dec Carlink sends it on any Refresh that meets a busy answer)
//! runs `scan force`, which is `scan fresh` except that a CarPlay start's quiet does not hold it, and in busy_ap's
//! states the script has the session restart around the scan (radio_hal.sh `scan_force`). `force call` while the head
//! unit's microphone stream to the phone is open (a call, or Siri: [`Scan::request`]'s `call`), which the script
//! refuses there (busy): CarPlay is never restarted under a call the adapter can see.
//!
//! One run at a time; a FRESH while one scans, or within [`REUSE`] of the last one's end, starts nothing: one radio, so
//! every scan takes it from an AP. PRIVACY: the names cross the pipe into the reply and go nowhere else; the box log
//! says counts and times (the script's lines, `ocbmd wpa`'s count), and the last list stays in this process's memory.

use ocbm_proto as p;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The station keeper's script, for its `scan` entry.
#[cfg(not(test))]
const KEEPER: &str = "/script/wifi_sta.sh";
#[cfg(test)]
pub const KEEPER: &str = "/tmp/ocbmd_selftest_scan_wifi_sta.sh";

/// A FRESH's outcome comes within this (the verb's own bounds are under it: a driver load, the supplicant's start,
/// the scan's 15 s, or the keeper's 30 s).
const FRESH_BOUND: Duration = Duration::from_secs(40);
/// A LAST's read of the station's supplicant is answered within this, with what it got or the last FRESH's list.
const READ_BOUND: Duration = Duration::from_secs(3);
/// The last FRESH's list answers LAST while younger than this (older, the keeper's supplicant is read first)...
const KEEP: Duration = Duration::from_secs(60);
/// ...and answers a FRESH itself while its scan ended under this ago (no new scan).
const REUSE: Duration = Duration::from_secs(10);
/// How often a running verb's pipe is looked at.
const LOOK: Duration = Duration::from_millis(100);

/// A network heard: its name, MHz, dBm, `WIFI_SEC_*` and how long ago (s), one access point's.
pub struct Seen {
    pub name: Vec<u8>,
    pub freq: u16,
    pub level: i8,
    pub sec: u8,
    pub age: u64,
}

/// One entry of the supplicant's table (`ocbmd wpa ... list`'s BSS pages, `key=value`) as a sighting; None for one the
/// list leaves out: hidden (an empty name, or all NUL), heard over `max_age` s ago, or with no frequency.
pub fn sighting(e: &[(&str, &str)], max_age: u64) -> Option<Seen> {
    let get = |k| crate::wpa::get(e, k);
    let name = crate::wpa::unescape(get("ssid")?);
    let freq = get("freq")?.parse::<u32>().ok().filter(|f| (1..65536).contains(f))? as u16;
    let age: u64 = get("age")?.parse().ok()?;
    if name.iter().all(|&b| b == 0) || age > max_age {
        return None;
    }
    let level = get("level").and_then(|v| v.parse::<i32>().ok()).unwrap_or(-128).clamp(-128, 127) as i8;
    Some(Seen { name, freq, level, sec: security(get("flags").unwrap_or("")), age })
}

/// The supplicant's `flags` in broad terms (ctrl_iface.c `wpa_supplicant_ie_txt`: `[WPA2-PSK+SAE-CCMP][ESS]`):
/// WIFI_SEC_PSK when a key management is the plain PSK (not PSK-SHA256 or FT/PSK alone: the station's network takes the
/// supplicant's default, WPA-PSK); WIFI_SEC_OTHER for any other WPA, RSN, WEP or OSEN element; else open. This build
/// parses no SAE (no CONFIG_SAE, tools/build_wpa_supplicant.sh), so a WPA3-only network prints an element whose key
/// management it does not name: other.
pub fn security(flags: &str) -> u8 {
    let f = flags.as_bytes();
    let at = |i: usize, w: &[u8]| f.get(i..).is_some_and(|r| r.starts_with(w));
    // `PSK` after the element's `-` or another key management's `+` (not `FT/PSK`), and not `PSK-SHA256`.
    let psk = (1..f.len()).any(|i| at(i, b"PSK") && matches!(f[i - 1], b'-' | b'+') && !at(i + 3, b"-SHA256"));
    let sec = (0..f.len()).any(|i| at(i, b"[WPA") || at(i, b"[RSN") || at(i, b"[WEP") || at(i, b"[OSEN"));
    if psk {
        p::WIFI_SEC_PSK
    } else if sec {
        p::WIFI_SEC_OTHER
    } else {
        p::WIFI_SEC_OPEN
    }
}

/// The reply's list from the sightings: one entry per name, byte for byte, with its strongest sighting's frequency,
/// signal and security, the bands of all of them, and WIFI_NET_STORED for `stored`'s name; the strongest first; at most
/// WIFI_SCAN_MAX. Returns the oldest kept entry's age and `[count][entries]`.
pub fn encode(seen: Vec<Seen>, stored: Option<&[u8]>) -> (u64, Vec<u8>) {
    // In order as they come (in place: a sort's code costs flash), so each name's first is its strongest; equal
    // signals in the order the supplicant's table holds them.
    let mut s: Vec<Seen> = Vec::new();
    for x in seen {
        let at = s.iter().position(|o| x.level > o.level).unwrap_or(s.len());
        s.insert(at, x);
    }
    let mut kept: Vec<(&Seen, u8)> = Vec::new();
    for x in &s {
        let band = if x.freq < 4000 { p::WIFI_NET_24 } else { p::WIFI_NET_5 };
        match kept.iter_mut().find(|(o, _)| o.name == x.name) {
            Some((_, f)) => *f |= band,
            None => kept.push((x, band | if stored == Some(&x.name[..]) { p::WIFI_NET_STORED } else { 0 })),
        }
    }
    kept.truncate(p::WIFI_SCAN_MAX);
    let (mut age, mut b) = (0, vec![kept.len() as u8]);
    for (x, f) in kept {
        age = age.max(x.age);
        b.push(x.name.len() as u8);
        b.extend_from_slice(&x.name);
        b.extend_from_slice(&x.freq.to_le_bytes());
        b.extend_from_slice(&[x.level as u8, x.sec, f]);
    }
    (age, b)
}

/// The reply: `[MGMT_ACK][MGMT_WIFI_SCAN][status][age u16 LE]` and the list (`[count][entries]`), `list` being its age
/// in s and its bytes; none: age 0xFFFF and no entry.
pub fn reply(status: u8, list: Option<(u64, &[u8])>) -> Vec<u8> {
    let (age, body) = list.map_or((0xFFFF, &[0u8][..]), |(a, b)| (a.min(0xFFFE) as u16, b));
    [&[p::MGMT_ACK, p::MGMT_WIFI_SCAN, status][..], &age.to_le_bytes(), body].concat()
}

/// What a verb printed, once it ended: `L`, the age (u16 LE) and a list (OK, with its age and its bytes: `ocbmd wpa
/// ... list`, in one write of at most 1.3 KB, so a pipe takes it whole); `busy_ap` (no link, the CarPlay AP on the
/// station's interface: a FORCE would scan); `busy`; `none` (no station on this adapter); anything else, failed.
pub fn outcome(got: &[u8]) -> (u8, Option<(u64, Vec<u8>)>) {
    if let [b'L', a0, a1, body @ ..] = got {
        if !body.is_empty() {
            return (p::WIFI_SCAN_OK, Some((u64::from(u16::from_le_bytes([*a0, *a1])), body.to_vec())));
        }
    }
    let st = if got.starts_with(b"busy_ap") {
        p::WIFI_SCAN_BUSY_AP
    } else if got.starts_with(b"busy") {
        p::WIFI_SCAN_BUSY
    } else if got.starts_with(b"none") {
        p::WIFI_SCAN_NO_RADIO
    } else {
        p::WIFI_SCAN_FAILED
    };
    (st, None)
}

/// A running verb: its pid, the pipe, what came, since when, and whether it scans (a FRESH's) or reads (a LAST's).
struct Run {
    pid: i32,
    out: File,
    got: Vec<u8>,
    at: Instant,
    fresh: bool,
}

/// MGMT_WIFI_SCAN's state in the daemon: idle unless a host asked.
#[derive(Default)]
pub struct Scan {
    run: Option<Run>,
    /// The last FRESH's list (`[count][entries]`) and when its oldest entry was heard.
    list: Option<(Vec<u8>, Instant)>,
    /// The last FRESH's status (OK before any) and when its OK scan ended.
    outcome: u8,
    ended: Option<Instant>,
    /// A LAST waits for its read: [`Scan::tick`] sends the reply.
    owed: bool,
    looked: Option<Instant>,
}

impl Scan {
    /// A verb runs: the loop ticks at least each 500 ms.
    pub fn busy(&self) -> bool {
        self.run.is_some()
    }

    fn scanning(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.fresh)
    }

    /// MGMT_WIFI_SCAN's body (after the verb): the reply to send now, or None while a LAST reads the station (the
    /// reply comes from [`Scan::tick`]). LAST reads unless a FRESH scans or its list is under [`KEEP`] old; FRESH and
    /// FORCE start the verb unless one scans or the last scan ended under [`REUSE`] ago (a LAST's read gives way to
    /// them). `call`: the head unit's microphone stream to the phone is open (a call or Siri), for a FORCE's verb.
    pub fn request(&mut self, body: &[u8], now: Instant, call: bool) -> Option<Vec<u8>> {
        let fresh = self.scanning();
        match *body {
            [p::WIFI_SCAN_LAST] if !fresh && self.list.as_ref().is_none_or(|l| now.duration_since(l.1) >= KEEP) => {
                if self.run.is_some() || self.start(&["last"], now) {
                    self.owed = true;
                    return None;
                }
            }
            // A LAST's read under way is dropped (its pipe closed: it ends at its write), and its reply with it.
            [k @ (p::WIFI_SCAN_FRESH | p::WIFI_SCAN_FORCE)]
                if !fresh && self.ended.is_none_or(|t| now.duration_since(t) >= REUSE) =>
            {
                self.owed = false;
                let args: &[&str] = match (k, call) {
                    (p::WIFI_SCAN_FRESH, _) => &["fresh"],
                    (_, false) => &["force"],
                    (_, true) => &["force", "call"],
                };
                if !self.start(args, now) {
                    self.outcome = p::WIFI_SCAN_FAILED;
                }
            }
            [p::WIFI_SCAN_LAST | p::WIFI_SCAN_FRESH | p::WIFI_SCAN_FORCE] => {}
            _ => return Some(reply(p::WIFI_SCAN_FAILED, None)),
        }
        Some(self.answer(now))
    }

    /// The reply from what is held: SCANNING while a FRESH runs, else the last FRESH's status; its list.
    fn answer(&self, now: Instant) -> Vec<u8> {
        let st = if self.scanning() { p::WIFI_SCAN_SCANNING } else { self.outcome };
        reply(st, self.list.as_ref().map(|(b, t)| (now.duration_since(*t).as_secs(), &b[..])))
    }

    /// `sh wifi_sta.sh scan fresh|force [call]|last`, its stdout a pipe read without waiting (ocbmd ignores SIGCHLD:
    /// nothing waits on the child), stdin and stderr the daemon's (the verb writes its lines to the box log). False when
    /// it could not start.
    fn start(&mut self, args: &[&str], now: Instant) -> bool {
        let fresh = args != ["last"];
        let ch = Command::new("sh").args([KEEPER, "scan"]).args(args).stdout(Stdio::piped()).spawn();
        let Ok(mut ch) = ch else { return false };
        let (pid, Some(out)) = (ch.id() as i32, ch.stdout.take()) else { return false };
        let fd = out.as_raw_fd();
        // SAFETY: fcntl on the pipe's own descriptor.
        unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) };
        self.run = Some(Run { pid, out: File::from(OwnedFd::from(out)), got: Vec::new(), at: now, fresh });
        true
    }

    /// Each pass while a verb runs, at most each [`LOOK`]: what it printed, once it ends (or is over its bound, then
    /// ended). A list is kept (a LAST's read's too); a FRESH's status is kept (the verb's lines in the box log say why
    /// and how long); a LAST's reply is sent.
    pub fn tick(&mut self, now: Instant) -> Option<Vec<u8>> {
        let r = self.run.as_mut()?;
        if self.looked.is_some_and(|t| now.duration_since(t) < LOOK) {
            return None;
        }
        self.looked = Some(now);
        let mut b = [0u8; 512];
        let ended = loop {
            match r.out.read(&mut b) {
                Ok(0) => break true,
                Ok(n) => r.got.extend_from_slice(&b[..n]),
                Err(e) => break e.kind() != std::io::ErrorKind::WouldBlock,
            }
        };
        if !ended && now.duration_since(r.at) < if r.fresh { FRESH_BOUND } else { READ_BOUND } {
            return None;
        }
        let r = self.run.take()?;
        if !ended {
            // SAFETY: kill(2) on the pid of our own child, over its bound (the verb cleans up on SIGTERM).
            unsafe { libc::kill(r.pid, libc::SIGTERM) };
        }
        let (st, list) = if ended { outcome(&r.got) } else { (p::WIFI_SCAN_FAILED, None) };
        if let Some((age, b)) = list {
            self.list = Some((b, now.checked_sub(Duration::from_secs(age)).unwrap_or(now)));
            if r.fresh {
                self.ended = Some(now);
            }
        }
        if r.fresh {
            self.outcome = st;
            return None;
        }
        std::mem::take(&mut self.owed).then(|| self.answer(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(s: &str) -> Vec<(&str, &str)> {
        s.lines().filter_map(|l| l.split_once('=')).collect()
    }

    fn seen(name: &[u8], freq: u16, level: i8, sec: u8, age: u64) -> Seen {
        Seen { name: name.to_vec(), freq, level, sec, age }
    }

    /// The protocol document's example (docs/carplay/01_OCBM_PROTOCOL.md, "MGMT_WIFI_SCAN"), byte for byte: a LAST
    /// answered with two networks, 3 s old; a FRESH just started with nothing known; with no link and the CarPlay AP
    /// up, LAST after that FRESH (BUSY_AP, no list), and the FORCE asked for then.
    #[test]
    fn the_reply_is_the_documents_vector() {
        let (age, body) = encode(
            vec![seen(b"\x43\x61\x66\xe9", 5180, -71, p::WIFI_SEC_OPEN, 3), seen(b"Example Net", 2437, -40, p::WIFI_SEC_PSK, 1)],
            Some(b"Example Net"),
        );
        assert_eq!(age, 3, "the oldest entry's");
        let want = ["820f00030002", "0b4578616d706c65204e65748509d80103", "04436166e93c14b90004"].concat();
        assert_eq!(ocbm_link::hex(&reply(p::WIFI_SCAN_OK, Some((age, &body)))), want);
        assert_eq!(reply(p::WIFI_SCAN_SCANNING, None), [0x82, 0x0f, 0x04, 0xff, 0xff, 0x00]);
        assert_eq!(reply(0, Some((70_000, &[0]))), [0x82, 0x0f, 0, 0xfe, 0xff, 0], "an age past 0xFFFE says 0xFFFE");
        assert_eq!(reply(p::WIFI_SCAN_BUSY_AP, None), [0x82, 0x0f, 0x05, 0xff, 0xff, 0x00]);
        assert_eq!([p::MGMT_WIFI_SCAN, p::WIFI_SCAN_FORCE], [0x0f, 0x02], "the FORCE request");
    }

    /// One entry per name, its strongest sighting's frequency, signal and security, the bands of all of them; the
    /// strongest first, equal signals by name; at most 32 names, the strongest; the stored hotspot by its bytes.
    #[test]
    fn duplicates_collapse_to_one_entry_per_name_strongest_first_and_32_at_most() {
        let mut v = vec![
            seen(b"Net B", 5745, -60, p::WIFI_SEC_PSK, 2),
            seen(b"Net A", 2412, -60, p::WIFI_SEC_OPEN, 4),
            seen(b"Net B", 2437, -50, p::WIFI_SEC_OTHER, 1),
            seen(b"Net C", 5180, -80, p::WIFI_SEC_PSK, 9),
        ];
        let (age, b) = encode(std::mem::take(&mut v), Some(b"Net C"));
        assert_eq!(b[0], 3);
        let mut want = vec![3u8];
        for (name, freq, level, sec, flags) in [
            (&b"Net B"[..], 2437u16, -50i8, p::WIFI_SEC_OTHER, p::WIFI_NET_24 | p::WIFI_NET_5),
            (b"Net A", 2412, -60, p::WIFI_SEC_OPEN, p::WIFI_NET_24),
            (b"Net C", 5180, -80, p::WIFI_SEC_PSK, p::WIFI_NET_5 | p::WIFI_NET_STORED),
        ] {
            want.push(name.len() as u8);
            want.extend_from_slice(name);
            want.extend_from_slice(&freq.to_le_bytes());
            want.extend_from_slice(&[level as u8, sec, flags]);
        }
        assert_eq!(b, want, "Net B's strongest (2.4 GHz, -50) with both bands; Net A before Net C");
        assert_eq!(age, 9);
        // 40 names, 32-byte ones: the 32 strongest, 1 + 32 * 38 bytes, the reply 1222 B.
        for i in 0..40u8 {
            v.push(seen(&[b'a' + i % 26, b'0' + i / 26].repeat(16), 5180, -90 + i as i8, p::WIFI_SEC_PSK, 0));
        }
        let (_, b) = encode(v, None);
        assert_eq!((b[0], b.len()), (32, 1 + 32 * 38));
        assert_eq!(b[34 + 2] as i8, -51, "the strongest first (-51 dBm, the 40th)");
        assert_eq!(reply(0, Some((0, &b))).len(), 1222, "the worst case in one frame");
        let (age, b) = encode(Vec::new(), None);
        assert_eq!((age, b), (0, vec![0]), "nothing heard: an empty list");
    }

    /// The supplicant's BSS entries as sightings: names back to their bytes (\xNN, \\, \", 32 bytes, not UTF-8),
    /// hidden ones and old ones left out; the level clamped into an i8.
    #[test]
    fn bss_entries_become_sightings_and_hidden_old_or_ad_hoc_ones_are_left_out() {
        let e = "id=3\nfreq=2437\nlevel=-40\nage=2\nflags=[WPA2-PSK-CCMP][ESS]\nssid=Caf\\xe9 \\\"Net\\\" \\\\ 1\n";
        let s = sighting(&kv(e), 10).unwrap();
        assert_eq!(s.name, b"Caf\xe9 \"Net\" \\ 1", "not UTF-8, escapes undone");
        assert_eq!((s.freq, s.level, s.sec, s.age), (2437, -40, p::WIFI_SEC_PSK, 2));
        let long = "\\x41".repeat(32);
        let s = sighting(&kv(&format!("freq=5180\nlevel=-300\nage=0\nflags=[ESS]\nssid={long}")), 0).unwrap();
        assert_eq!((s.name.len(), s.level, s.sec), (32, -128, p::WIFI_SEC_OPEN), "32 bytes; -300 dBm clamped");
        for (what, e) in [
            ("an empty name", "freq=2412\nlevel=-50\nage=0\nflags=[ESS]\nssid=\n"),
            ("a name of NULs", "freq=2412\nlevel=-50\nage=0\nflags=[ESS]\nssid=\\x00\\x00\n"),
            ("older than asked", "freq=2412\nlevel=-50\nage=11\nflags=[ESS]\nssid=Net\n"),
            ("no frequency", "level=-50\nage=0\nflags=[ESS]\nssid=Net\n"),
        ] {
            assert!(sighting(&kv(e), 10).is_none(), "{what}");
        }
    }

    /// Security in broad terms, from the flags as wpa_supplicant 2.11 prints them (ctrl_iface.c wpa_supplicant_ie_txt).
    #[test]
    fn security_is_open_a_psk_the_station_joins_or_other() {
        for (flags, want) in [
            ("[ESS]", p::WIFI_SEC_OPEN),
            ("", p::WIFI_SEC_OPEN),
            ("[WPA2-PSK-CCMP][ESS]", p::WIFI_SEC_PSK),
            ("[WPA2-PSK+SAE-CCMP][SAE-H2E][ESS]", p::WIFI_SEC_PSK), // WPA2/WPA3 mixed, with SAE parsed
            ("[WPA-PSK-TKIP][WPA2-PSK-CCMP+TKIP-preauth][ESS]", p::WIFI_SEC_PSK),
            ("[WPA-PSK-TKIP][ESS]", p::WIFI_SEC_PSK),
            ("[WPA2-EAP+PSK-CCMP][ESS]", p::WIFI_SEC_PSK),
            ("[WPA2-PSK+PSK-SHA256-CCMP][ESS]", p::WIFI_SEC_PSK),
            ("[WPA2--CCMP][ESS]", p::WIFI_SEC_OTHER), // WPA3-only in this build: SAE not named
            ("[WPA2-SAE-CCMP][ESS]", p::WIFI_SEC_OTHER),
            ("[WPA2-PSK-SHA256-CCMP][ESS]", p::WIFI_SEC_OTHER),
            ("[WPA2-FT/PSK-CCMP][ESS]", p::WIFI_SEC_OTHER),
            ("[WPA2-EAP-CCMP][ESS]", p::WIFI_SEC_OTHER),
            ("[WPA2-OWE-CCMP][ESS]", p::WIFI_SEC_OTHER),
            ("[WPA2-?][ESS]", p::WIFI_SEC_OTHER),
            ("[WEP][ESS]", p::WIFI_SEC_OTHER),
        ] {
            assert_eq!(security(flags), want, "{flags}");
        }
    }

    /// A verb's output: `L`, the age and a list, or a word; anything else (a header alone, nothing) is failed.
    #[test]
    fn a_verbs_output_is_a_list_or_a_word() {
        let (_, body) = encode(vec![seen(b"Example Net", 2437, -40, p::WIFI_SEC_PSK, 1)], None);
        let out = [&b"L\x01\x01"[..], &body].concat();
        assert_eq!(outcome(&out), (p::WIFI_SCAN_OK, Some((257, body.clone()))));
        assert_eq!(outcome(b"L\x00\x00\x00"), (p::WIFI_SCAN_OK, Some((0, vec![0]))), "an empty list");
        assert_eq!(outcome(b"busy\n").0, p::WIFI_SCAN_BUSY);
        assert_eq!(outcome(b"busy_ap\n"), (p::WIFI_SCAN_BUSY_AP, None), "the no-link CarPlay AP on the station's interface");
        assert_eq!(outcome(b"none\n").0, p::WIFI_SCAN_NO_RADIO);
        for bad in [&b""[..], b"failed\n", b"L\x00", b"L\x00\x00"] {
            assert_eq!(outcome(bad), (p::WIFI_SCAN_FAILED, None), "{bad:?}");
        }
    }
}
