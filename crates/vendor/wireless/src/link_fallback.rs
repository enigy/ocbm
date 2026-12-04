//! The hotspot mode's fallback (2 Dec 2026; docs/wireless/01_BT_AND_RADIO.md, "The hotspot mode's fallback").
//!
//! In the hotspot mode the CarPlay AP follows the Wi-Fi link's station onto the hotspot's channel (radio_ap_up.sh's
//! STA mode: its session configuration, its mark `sta <channel>`, the AP's name `<base>-Ch<channel>`). An iPhone joined to
//! no network when CarPlay asks for the AP was seen going to the channel where it last used a network of that name and
//! timing out there (the truck, 2 Dec). So when btd hands a phone that AP (its Bluetooth session's first 0x5703 names the
//! link's channel) and no station has joined the AP [`JOIN_SECS`] later (the phone's own wait is 30 s; a bench sets it
//! with `link_join_secs`), btd gives the link up for this boot:
//!
//! 1. it writes [`FLAG`] and says why, in its log and the box log (a flag it cannot write: no fallback, the session's
//!    own 90 s rule stays in charge, and no watch again in that run of btd);
//! 2. it ends the phone's Bluetooth session, holding the box for that phone and asking for it, as `Control::carplay_lost`
//!    does (`Control::link_join_missed`);
//! 3. once that session's teardown is over, before the next one starts, it runs `radio_hal.sh wifi_link_fallback`, which
//!    stops the station (its supplicant and DHCP client; the keeper leaves at its next pass and ocbmd starts none) and
//!    brings the AP up as with no link: the first interface, hostapd.conf's own channel and name;
//! 4. the next session pages the phone at once, and its 0x5703 names that AP.
//!
//! The link stays stored. The flag (tmpfs) goes with a reboot, a host's CT_STOP (Carlink's Reset connection among them)
//! or a new link set-up (ocbmd). While it is there no 0x5703 names a link's channel, so nothing arms the watch again: the
//! fallback cannot loop. A station on the AP (`AP-STA-CONNECTED`), a DHCP lease (`sending ACK to`) or a CarPlay session
//! (carplayd's) since the 0x5703 is a join; none of them tells the phone from another station.
//!
//! With no host subscribed on any transport for 60 s from the flag's time, ocbmd ends the fallback by itself (a Carlink
//! with no USB bridge reaches the adapter only over the hotspot link, and could never send that CT_STOP): it writes
//! [`LAPSED`] and removes the flag, and the station keeper goes back to the hotspot. While [`LAPSED`] is there no watch
//! is armed, so the link is given up no more this boot; a reboot or a new link set-up removes it, a CT_STOP does not.

use crate::ap_watch::Follow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// btd's word that the link is given up for this boot (box_common::flags).
pub const FLAG: &str = box_common::flags::WIFI_LINK_FALLBACK;
/// ocbmd's word that a fallback lapsed this boot, no host having come (box_common::flags): no watch again.
pub const LAPSED: &str = box_common::flags::WIFI_LINK_FALLBACK_LAPSED;
/// [`link_channel`]'s answers that are about this boot, not about the 0x5703's AP.
const GIVEN_UP: &str = "the link is given up for this boot already";
const NOT_AGAIN: &str = "the link's fallback lapsed this boot with no host: the link is given up no more";
/// How long after the 0x5703 a phone has to join the AP, by default: the phone's own wait (30 s) and a little more.
pub const JOIN_SECS: u64 = 35;
/// The bench's bounds for `link_join_secs`.
const JOIN_SECS_MIN: u64 = 10;
const JOIN_SECS_MAX: u64 = 300;
/// How long the teardown waits for the seam's verb (its wlan lock, the AP down, the station stopped, the AP up).
const VERB_MAX: Duration = Duration::from_secs(60);

/// Where the watch reads and writes: the adapter's ([`Paths::adapter`]) or a test's scratch tree.
#[derive(Clone, Debug)]
pub(crate) struct Paths {
    pub flag: String,
    /// ocbmd's lapse marker ([`LAPSED`]).
    pub lapsed: String,
    /// radio_ap_up.sh's mark of the AP that runs: `sta <channel>` in STA mode (also where the AP kept its own
    /// channel), `<band> <channel>` in mode ap.
    pub mark: String,
    /// The AP's session configuration (radio_ap_up.sh): there while the AP follows the station, or runs mode ap's band.
    pub session_conf: String,
    /// The link file: an `ssid_hex=` line is a hotspot.
    pub link: String,
    pub box_log: String,
    pub dhcp_log: String,
    pub hal: String,
}

impl Paths {
    pub(crate) fn adapter() -> Paths {
        Paths {
            flag: FLAG.into(),
            lapsed: LAPSED.into(),
            mark: "/tmp/.radio_ap_link".into(),
            session_conf: "/tmp/hostapd_session.conf".into(),
            link: "/etc/ocbm/wifi_link".into(),
            box_log: "/tmp/box.log".into(),
            dhcp_log: "/tmp/radio_ap_dhcp.log".into(),
            hal: "/script/radio_hal.sh".into(),
        }
    }
}

/// `@<unix_ms> [link-fallback] …` in btd's log (docs/carplay/01_OCBM_PROTOCOL.md CH_LOG).
fn log(m: &str) {
    println!("@{} [link-fallback] {m}", now_ms());
}

/// The same line in the box log too, which the head unit collects: the fallback's decisions.
fn say(box_log: &str, m: &str) {
    log(m);
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(box_log) {
        let _ = writeln!(f, "@{} [link-fallback] {m}", now_ms());
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The watch's time limit as the bench sets it: `link_join_secs` (`box_common::bench_override`, /tmp first, then
/// /etc/ocbm), whole seconds in 10-300, or `off`: no fallback (the AP stays on the link's channel whatever the phone
/// does, as before 3.0.0's). The line saying what a file did, if one is there.
fn join_limit(over: impl Fn(&str) -> Option<(String, String)>) -> (Option<Duration>, Option<String>) {
    let default = Duration::from_secs(JOIN_SECS);
    match over("link_join_secs") {
        None => (Some(default), None),
        Some((text, at)) if text == "off" => (
            None,
            Some(format!(
                "[bench] link_fallback: link_join_secs=off ({at}): no fallback, the AP stays on the link's channel whatever \
                 the phone does"
            )),
        ),
        Some((text, at)) => match text.parse::<u64>() {
            Ok(n) if (JOIN_SECS_MIN..=JOIN_SECS_MAX).contains(&n) => (
                Some(Duration::from_secs(n)),
                Some(format!(
                    "[bench] link_fallback: link_join_secs={n} ({at}): the link given up when no station joins the AP {n} s \
                     after the 0x5703 named its channel (default {JOIN_SECS} s)"
                )),
            ),
            _ => (
                Some(default),
                Some(format!(
                    "[bench] link_fallback: {at} refused ({text:?}: want s {JOIN_SECS_MIN}-{JOIN_SECS_MAX}): the default"
                )),
            ),
        },
    }
}

/// The channel of the AP that follows the link's station, when the 0x5703 just sent (naming `channel`) handed a phone
/// that AP: STA mode's mark `sta <ch>`, its session configuration there and on the same channel, a hotspot in the link
/// file, and no fallback already, nor one lapsed this boot. Err: why not, for the log.
fn link_channel(p: &Paths, channel: Option<u8>) -> Result<u8, &'static str> {
    if std::path::Path::new(&p.flag).exists() {
        return Err(GIVEN_UP);
    }
    if std::path::Path::new(&p.lapsed).exists() {
        return Err(NOT_AGAIN);
    }
    let hotspot = std::fs::read_to_string(&p.link).is_ok_and(|t| t.lines().any(|l| l.starts_with("ssid_hex=")));
    if !hotspot {
        return Err("no hotspot set up");
    }
    let mark = std::fs::read_to_string(&p.mark).unwrap_or_default();
    let mut words = mark.split_whitespace();
    let ch = match (words.next(), words.next().and_then(|c| c.parse::<u8>().ok())) {
        (Some("sta"), Some(ch)) => ch,
        _ => return Err("the AP is no STA mode AP"),
    };
    let conf = std::fs::read_to_string(&p.session_conf).unwrap_or_default();
    let conf_ch = conf.lines().find_map(|l| l.strip_prefix("channel=")).and_then(|c| c.trim().parse::<u8>().ok());
    if conf_ch != Some(ch) {
        return Err("the AP keeps its own channel (no session configuration)");
    }
    if channel != Some(ch) {
        return Err("the 0x5703 named another channel");
    }
    Ok(ch)
}

/// A 0x5703 that named the link's channel, on watch until a station joins or its time is up.
struct Watch {
    phone: Option<[u8; 6]>,
    channel: u8,
    since: Instant,
    limit: Duration,
    ap: Follow,
    dhcp: Follow,
    /// carplayd's word that a CarPlay session is up was there already (a file a crash left): only the AP's lines count.
    carplay_before: bool,
}

/// The watch, from the session's first 0x5703 that names the link's channel to a join or the fallback.
static WATCH: Mutex<Option<Watch>> = Mutex::new(None);
/// The fallback is decided and its verb not run yet: the teardown runs it ([`take_due`]).
static DUE: AtomicBool = AtomicBool::new(false);
/// The flag could not be written once in this run of btd: no fallback then, and no watch again until btd starts anew.
static NO_FLAG: AtomicBool = AtomicBool::new(false);

/// btd wrote `phone` its Bluetooth session's first 0x5703, naming `channel`: on watch when that is the channel of the AP
/// following the link's station (and no station is on the AP yet). A watch on already (an earlier session's, not joined)
/// keeps its time and takes this phone.
pub fn handed_off(channel: Option<u8>, phone: Option<[u8; 6]>) {
    handed_off_at(
        &Paths::adapter(),
        channel,
        phone,
        Instant::now(),
        box_common::bench_override,
        crate::control::carplay_session_up,
    );
}

fn handed_off_at(
    p: &Paths,
    channel: Option<u8>,
    phone: Option<[u8; 6]>,
    now: Instant,
    over: impl Fn(&str) -> Option<(String, String)>,
    carplay_up: impl Fn() -> bool,
) {
    let ch = match link_channel(p, channel) {
        Ok(ch) => ch,
        Err(why) => {
            // This 0x5703 handed the phone another AP than the link's: a watch on from an earlier one no longer stands
            // (its time would end in a fallback for an AP the phone was not sent to), and is dropped as forget() drops
            // one. Not where the answer is the boot's (a fallback, or one that lapsed): no watch is on then.
            let dropped = if why == GIVEN_UP || why == NOT_AGAIN {
                None
            } else {
                WATCH.lock().unwrap_or_else(|e| e.into_inner()).take()
            };
            if let Some(w) = dropped {
                log(&format!(
                    "this 0x5703 is not for the link's AP ({why}): the watch on the link's channel {} ({} s in) is \
                     dropped",
                    w.channel,
                    now.saturating_duration_since(w.since).as_secs()
                ));
            } else if why != "no hotspot set up" {
                // Said only where the AP is a link's: no line for a box with no hotspot.
                log(&format!("no watch on this 0x5703 ({why})"));
            }
            return;
        }
    };
    if NO_FLAG.load(Ordering::Acquire) {
        log("no watch on this 0x5703: the fallback's flag could not be written in this run of btd");
        return;
    }
    let mut w = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(watch) = w.as_mut() {
        watch.phone = phone.or(watch.phone);
        return;
    }
    // A station on the AP already (a phone that knew it and joined before its 0x5703) is no miss to watch for.
    let log_text = crate::wifi_handoff::tail(&p.box_log, 256 * 1024);
    let (_, since_start) = crate::wifi_handoff::since_last_start(&log_text);
    if crate::wifi_handoff::stations_on(since_start) > 0 {
        log(&format!("no watch on this 0x5703: a station is on the AP (channel {ch}) already"));
        return;
    }
    let (limit, line) = join_limit(over);
    if let Some(l) = line {
        log(&l);
    }
    let Some(limit) = limit else { return };
    *w = Some(Watch {
        phone,
        channel: ch,
        since: now,
        limit,
        ap: Follow::new(&p.box_log),
        dhcp: Follow::new(&p.dhcp_log),
        carplay_before: carplay_up(),
    });
    log(&format!(
        "the 0x5703 named the Wi-Fi link's channel {ch} (the AP that follows the station; its name ends -Ch{ch}): a \
         station must join it within {} s, or the link is given up for this boot",
        limit.as_secs()
    ));
}

/// Polled once a second by `run_active_session`'s wait loop (`Control::link_join_missed`). Some(the phone) once, when
/// the watch's time is up and no station joined the AP: [`FLAG`] written, the decision said, the teardown's verb due.
pub fn missed() -> Option<Option<[u8; 6]>> {
    missed_at(&Paths::adapter(), Instant::now(), crate::control::carplay_session_up)
}

fn missed_at(p: &Paths, now: Instant, carplay_up: impl Fn() -> bool) -> Option<Option<[u8; 6]>> {
    let mut w = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    let watch = w.as_mut()?;
    let joined = if watch.ap.lines().iter().any(|l| l.contains(": AP-STA-CONNECTED ")) {
        Some("a station joined the AP")
    } else if watch.dhcp.lines().iter().any(|l| l.contains("sending ACK to ")) {
        Some("a DHCP lease on the AP")
    } else if !watch.carplay_before && carplay_up() {
        Some("CarPlay is up")
    } else {
        None
    };
    let after = now.saturating_duration_since(watch.since);
    if let Some(how) = joined {
        log(&format!(
            "{how} {} ms after the 0x5703 named the link's channel {}: no fallback",
            after.as_millis(),
            watch.channel
        ));
        *w = None;
        return None;
    }
    if after < watch.limit {
        return None;
    }
    let watch = w.take()?;
    drop(w);
    // No flag, no fallback: without it the next AP start, the keeper and ocbmd would not know the link is given up.
    // The session goes on, the session's own no-CarPlay rule (90 s) in charge, and no watch again in this run of btd.
    if let Err(e) = std::fs::write(&p.flag, format!("channel={} after={}\n", watch.channel, watch.limit.as_secs())) {
        NO_FLAG.store(true, Ordering::Release);
        say(
            &p.box_log,
            &format!(
                "no station joined the AP in {} s since the 0x5703 named the Wi-Fi link's channel {}, but the \
                 fallback's flag could not be written ({e}): no fallback, and no watch again in this run of btd",
                watch.limit.as_secs(),
                watch.channel
            ),
        );
        return None;
    }
    DUE.store(true, Ordering::Release);
    say(
        &p.box_log,
        &format!(
            "no station joined the AP in {} s since the 0x5703 named the Wi-Fi link's channel {} (the phone's own wait is \
             30 s): the hotspot link is given up for this boot. The phone's Bluetooth session ends, the station stops, \
             the AP comes back as with no link (its own channel and name), and the phone is paged again at once. The link \
             stays stored: it is back after a reboot, Reset connection, or a new link set-up",
            watch.limit.as_secs(),
            watch.channel
        ),
    );
    Some(watch.phone)
}

/// Whether the fallback's verb is due (once).
pub fn take_due() -> bool {
    DUE.swap(false, Ordering::AcqRel)
}

/// The end of `run_active_session` (its teardown, after the fallback's verb if one was due): a watch still on is
/// dropped. That session ended for another reason (a wired phone took over, a phone switch, a phone passed over), and a
/// later session's first look must not take the time that passed meanwhile for a miss. Within one `run_active_session` a
/// watch outlives the phone's Bluetooth sessions (a phone that drops its session at its own 30 s and is paged again):
/// only this ends it early. The next 0x5703 that names the link's channel starts a watch again.
pub fn forget() {
    if let Some(w) = WATCH.lock().unwrap_or_else(|e| e.into_inner()).take() {
        log(&format!(
            "the session ended {} s into the watch on the link's channel {} ({} s): the watch is dropped",
            w.since.elapsed().as_secs(),
            w.channel,
            w.limit.as_secs()
        ));
    }
}

/// The fallback's radio step, in the teardown after the phone's session ended and before the next one starts:
/// `radio_hal.sh wifi_link_fallback` (its lines into the box log), waited for [`VERB_MAX`] at most, or until btd is
/// told to stop. Past either it runs on by itself.
pub fn apply(shutdown: &AtomicBool) {
    apply_with(&Paths::adapter(), shutdown, VERB_MAX);
}

fn apply_with(p: &Paths, shutdown: &AtomicBool, max: Duration) -> Option<i32> {
    // btd told to stop (the supervisor's wireless_down, or a reboot): its own AP stop comes first, and the next AP start
    // reads the flag. The verb would only race it.
    if shutdown.load(Ordering::Relaxed) {
        say(&p.box_log, "btd is stopping: radio_hal.sh wifi_link_fallback not run; the next AP start comes as with no link");
        return None;
    }
    let start = Instant::now();
    let mut child = match crate::wifi_handoff::run_seam(&p.hal, "wifi_link_fallback", &p.box_log) {
        Ok(c) => c,
        Err(e) => {
            say(&p.box_log, &format!("radio_hal.sh wifi_link_fallback did not start ({e}): the AP stays as it is"));
            return None;
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let code = st.code();
                let what = match code {
                    Some(0) => "the AP is up as with no link".to_string(),
                    Some(2) => "the AP was up as with no link already".to_string(),
                    Some(3) => "nothing done (no fallback asked, or mode ap)".to_string(),
                    Some(c) => format!("FAILED (exit {c}): the supervisor's next AP start comes as with no link"),
                    None => "ended by a signal".to_string(),
                };
                say(
                    &p.box_log,
                    &format!("radio_hal.sh wifi_link_fallback: {what}, in {} ms; the next session pages the phone", start.elapsed().as_millis()),
                );
                return code;
            }
            Ok(None) if shutdown.load(Ordering::Relaxed) || start.elapsed() >= max => {
                log(&format!(
                    "radio_hal.sh wifi_link_fallback still runs after {} ms: it goes on by itself",
                    start.elapsed().as_millis()
                ));
                let _ = std::thread::Builder::new().name("link-fallback".into()).spawn(move || child.wait());
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                log(&format!("radio_hal.sh wifi_link_fallback: its end not seen ({e})"));
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test owns the watch at a time (it is the process's).
    static SERIAL: Mutex<()> = Mutex::new(());

    const PHONE: [u8; 6] = [0x0A, 0x00, 0x00, 0x00, 0x00, 0x02];

    fn scratch(name: &str) -> (std::path::PathBuf, Paths) {
        let dir = std::env::temp_dir().join(format!("btd_link_fallback_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let at = |f: &str| dir.join(f).to_str().unwrap().to_string();
        let p = Paths {
            flag: at("wifi_link_fallback"),
            lapsed: at("wifi_link_fallback_lapsed"),
            mark: at("radio_ap_link"),
            session_conf: at("hostapd_session.conf"),
            link: at("wifi_link"),
            box_log: at("box.log"),
            dhcp_log: at("radio_ap_dhcp.log"),
            hal: at("radio_hal.sh"),
        };
        (dir, p)
    }

    /// The hotspot mode with the AP following the station onto channel `ch` (its session configuration and mark).
    fn following(p: &Paths, ch: u8) {
        std::fs::write(&p.link, "key=00\nssid_hex=486f7473706f74\npsk=\n").unwrap();
        std::fs::write(&p.mark, format!("sta {ch}\n")).unwrap();
        std::fs::write(&p.session_conf, format!("interface=wlan0\nssid=CarLink-0a1b-Ch{ch}\nchannel={ch}\n")).unwrap();
        std::fs::write(&p.box_log, "[radio] hostapd starting on wlan0\nwlan0: AP-ENABLED \n").unwrap();
    }

    fn append(path: &str, s: &str) {
        use std::io::Write as _;
        std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(s.as_bytes()).unwrap();
    }

    fn reset() {
        *WATCH.lock().unwrap_or_else(|e| e.into_inner()) = None;
        DUE.store(false, Ordering::Release);
        NO_FLAG.store(false, Ordering::Release);
    }

    fn no_file(_: &str) -> Option<(String, String)> {
        None
    }

    /// The tunable: 35 s by default; a number in 10-300 from the bench's file; `off`, no fallback; anything else refused
    /// with a line, the default standing.
    #[test]
    fn the_time_limit_and_its_bench_switch() {
        assert_eq!(join_limit(no_file), (Some(Duration::from_secs(35)), None), "35 s by default, no line");
        let file = |t: &'static str| move |_: &str| Some((t.to_string(), "/tmp/bench_link_join_secs".to_string()));
        let (l, line) = join_limit(file("50"));
        assert_eq!(l, Some(Duration::from_secs(50)));
        assert!(line.unwrap().contains("link_join_secs=50 (/tmp/bench_link_join_secs)"));
        assert_eq!(join_limit(file("10")).0, Some(Duration::from_secs(10)), "the lower bound");
        assert_eq!(join_limit(file("300")).0, Some(Duration::from_secs(300)), "the upper bound");
        let (l, line) = join_limit(file("off"));
        assert_eq!(l, None, "off: no fallback");
        assert!(line.unwrap().contains("link_join_secs=off"));
        for bad in ["9", "301", "", "on", "-5", "35s", "3.5"] {
            let (l, line) = join_limit(file(bad));
            assert_eq!(l, Some(Duration::from_secs(35)), "{bad:?} refused: the default");
            assert!(line.unwrap().contains("refused"), "{bad:?} said");
        }
    }

    /// Only a 0x5703 that hands a phone the AP following the link's station onto its channel is watched.
    #[test]
    fn only_the_ap_on_the_links_channel_is_watched() {
        let (dir, p) = scratch("which");
        assert_eq!(link_channel(&p, Some(36)), Err("no hotspot set up"), "no link: the 2.7.1 AP");
        following(&p, 6);
        assert_eq!(link_channel(&p, Some(6)), Ok(6), "STA mode, the AP on the hotspot's channel 6");
        assert_eq!(link_channel(&p, Some(36)), Err("the 0x5703 named another channel"));
        assert_eq!(link_channel(&p, Some(149)), Err("the 0x5703 named another channel"));
        std::fs::remove_file(&p.session_conf).unwrap();
        assert_eq!(link_channel(&p, Some(6)), Err("the AP keeps its own channel (no session configuration)"));
        following(&p, 149);
        std::fs::write(&p.mark, "5 149\n").unwrap();
        assert_eq!(link_channel(&p, Some(149)), Err("the AP is no STA mode AP"), "mode ap's AP: never");
        std::fs::write(&p.mark, "2.4 6\n").unwrap();
        assert_eq!(link_channel(&p, Some(6)), Err("the AP is no STA mode AP"), "mode ap's 2.4 GHz AP: never");
        following(&p, 149);
        std::fs::write(&p.flag, "channel=149 after=35\n").unwrap();
        assert_eq!(link_channel(&p, Some(149)), Err("the link is given up for this boot already"), "no second fallback");
        std::fs::remove_file(&p.flag).unwrap();
        std::fs::write(&p.lapsed, "").unwrap();
        assert_eq!(link_channel(&p, Some(149)), Err(NOT_AGAIN), "the fallback lapsed this boot: none again");
        std::fs::remove_file(&p.lapsed).unwrap();
        assert_eq!(link_channel(&p, Some(149)), Ok(149), "neither file (a reboot): watched as before");
        std::fs::write(&p.link, "key=00\nmode=ap\nband=5\n").unwrap();
        assert_eq!(link_channel(&p, Some(149)), Err("no hotspot set up"), "mode ap's link file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No station joins in 35 s: the fallback fires at 35 s, once; the flag is written, its verb due, the phone named.
    #[test]
    fn no_join_in_time_gives_the_link_up_once() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let (dir, p) = scratch("fires");
        following(&p, 6);
        let t0 = Instant::now();
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        let never = || false;
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(34), never), None, "34 s: not yet");
        assert!(!std::path::Path::new(&p.flag).exists());
        append(&p.box_log, "wlan0: STA 02:00:00:00:00:0a IEEE 802.11: authenticated\n");
        assert_eq!(missed_at(&p, t0 + Duration::from_millis(34_900), never), None, "an authentication is no join");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), never), Some(Some(PHONE)), "35 s: given up");
        assert_eq!(std::fs::read_to_string(&p.flag).unwrap(), "channel=6 after=35\n");
        assert!(take_due() && !take_due(), "its verb due once");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(70), never), None, "once: the watch is over");
        let said = std::fs::read_to_string(&p.box_log).unwrap();
        assert!(said.contains("[link-fallback] no station joined the AP in 35 s"), "the decision in the box log");
        assert!(!said.contains("CarLink-"), "never the network's name");
        // The flag stands: the next 0x5703 (the AP as with no link, or a link's AP again) is never watched.
        handed_off_at(&p, Some(6), Some(PHONE), t0 + Duration::from_secs(80), no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(200), never), None, "no loop");
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The fallback lapsed this boot (ocbmd's marker, no host having come in 60 s): the link's next 0x5703 arms no
    /// watch and nothing fires, however long no station joins. A reboot (neither file) is a clean start: as before.
    #[test]
    fn after_a_lapse_no_watch_is_armed_this_boot() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let (dir, p) = scratch("lapsed");
        following(&p, 6);
        std::fs::write(&p.lapsed, "").unwrap();
        let t0 = Instant::now();
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        assert!(WATCH.lock().unwrap_or_else(|e| e.into_inner()).is_none(), "no watch");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(300), || false), None, "nothing fires");
        assert!(!std::path::Path::new(&p.flag).exists() && !take_due(), "no second fallback");
        std::fs::remove_file(&p.lapsed).unwrap();
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), || false), Some(Some(PHONE)), "neither file: as before");
        assert!(take_due());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A watch on, and a later 0x5703 that hands the phone another AP than the link's (the AP back on its own channel,
    /// a mode ap AP, another channel named, the link removed): the watch is dropped, and its time ends in no fallback.
    /// An answer about the boot (the link given up already) leaves it.
    #[test]
    fn a_0x5703_for_another_ap_drops_the_watch() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let watching = || WATCH.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let (dir, p) = scratch("other");
        let t0 = Instant::now();
        let cases: [(&str, &dyn Fn(&Paths), Option<u8>); 4] = [
            ("its own channel", &|p| std::fs::remove_file(&p.session_conf).unwrap(), Some(36)),
            ("mode ap", &|p| std::fs::write(&p.mark, "5 149\n").unwrap(), Some(149)),
            ("another channel named", &|_| {}, Some(11)),
            ("the link removed", &|p| std::fs::remove_file(&p.link).unwrap(), Some(36)),
        ];
        for (what, change, named) in cases {
            reset();
            following(&p, 6);
            handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
            assert!(watching(), "{what}: on");
            change(&p);
            handed_off_at(&p, named, Some(PHONE), t0 + Duration::from_secs(20), no_file, || false);
            assert!(!watching(), "{what}: dropped");
            assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), || false), None, "{what}: no fallback");
            assert!(!std::path::Path::new(&p.flag).exists() && !take_due(), "{what}: no flag");
        }
        reset();
        following(&p, 6);
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        std::fs::write(&p.flag, "channel=6 after=35\n").unwrap();
        handed_off_at(&p, Some(6), Some(PHONE), t0 + Duration::from_secs(20), no_file, || false);
        assert!(watching(), "the boot's answer: left as it is");
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The flag cannot be written (here, its directory missing): no fallback (the session is not ended, no verb due),
    /// said in the box log, and no watch again in this run of btd; the session's own 90 s rule stays in charge.
    #[test]
    fn a_flag_that_cannot_be_written_is_no_fallback() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let (dir, mut p) = scratch("unwritable");
        following(&p, 6);
        p.flag = dir.join("no_such_dir/wifi_link_fallback").to_str().unwrap().to_string();
        let t0 = Instant::now();
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), || false), None, "the session goes on");
        assert!(!take_due(), "no verb due");
        assert!(std::fs::read_to_string(&p.box_log).unwrap().contains("the fallback's flag could not be written"));
        handed_off_at(&p, Some(6), Some(PHONE), t0 + Duration::from_secs(60), no_file, || false);
        assert!(WATCH.lock().unwrap_or_else(|e| e.into_inner()).is_none(), "no watch again in this run");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(300), || false), None);
        assert!(!take_due() && !std::path::Path::new(&p.flag).exists());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A join within the time ends the watch: an association, a lease, or CarPlay.
    #[test]
    fn a_join_in_time_ends_the_watch() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let never = || false;
        for how in ["sta", "dhcp", "carplay"] {
            reset();
            let (dir, p) = scratch(how);
            following(&p, 149);
            let t0 = Instant::now();
            handed_off_at(&p, Some(149), Some(PHONE), t0, no_file, || false);
            match how {
                "sta" => append(&p.box_log, "wlan0: AP-STA-CONNECTED 02:00:00:00:00:0a\n"),
                "dhcp" => append(&p.dhcp_log, "udhcpd: sending ACK to 192.0.2.10\n"),
                _ => {}
            }
            let up = || how == "carplay";
            assert_eq!(missed_at(&p, t0 + Duration::from_secs(3), up), None, "{how}: joined");
            assert_eq!(missed_at(&p, t0 + Duration::from_secs(60), never), None, "{how}: the watch is over");
            assert!(!std::path::Path::new(&p.flag).exists() && !take_due(), "{how}: no fallback");
            let _ = std::fs::remove_dir_all(&dir);
        }
        reset();
    }

    /// carplayd's word already there at the 0x5703 (a file a crash left) is no join: only the AP's own lines count then.
    #[test]
    fn a_carplay_word_from_before_is_no_join() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let (dir, p) = scratch("stale");
        following(&p, 6);
        let t0 = Instant::now();
        let always = || true;
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, always);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(3), always), None, "not yet");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), always), Some(Some(PHONE)), "no join seen: given up");
        assert!(take_due());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The end of the session the watch began in (a wired phone took over, say) drops it: a later session's first look,
    /// however late, is no miss.
    #[test]
    fn a_watch_ends_with_its_session() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let (dir, p) = scratch("forget");
        following(&p, 6);
        let t0 = Instant::now();
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        forget();
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(3600), || false), None, "no watch after its session");
        assert!(!std::path::Path::new(&p.flag).exists() && !take_due(), "no fallback");
        forget(); // none on: nothing to drop
        handed_off_at(&p, Some(6), Some(PHONE), t0 + Duration::from_secs(3600), no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(3635), || false), Some(Some(PHONE)), "a new 0x5703: watched again");
        assert!(take_due());
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A later 0x5703 (the phone's retry, or its next Bluetooth session) keeps the first one's time; a station on the
    /// AP before the 0x5703 means no watch; `off` means none; the AP keeping its own channel means none.
    #[test]
    fn the_first_0x5703_keeps_the_time() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let never = || false;
        reset();
        let (dir, p) = scratch("first");
        following(&p, 6);
        let t0 = Instant::now();
        handed_off_at(&p, Some(6), None, t0, no_file, || false);
        handed_off_at(&p, Some(6), Some(PHONE), t0 + Duration::from_secs(30), no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), never), Some(Some(PHONE)), "35 s from the first, the last phone");
        reset();
        std::fs::remove_file(&p.flag).unwrap();

        following(&p, 6);
        append(&p.box_log, "wlan0: AP-STA-CONNECTED 02:00:00:00:00:0b\n");
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(60), never), None, "a station on the AP already: no watch");
        append(&p.box_log, "wlan0: AP-STA-DISCONNECTED 02:00:00:00:00:0b\n");
        handed_off_at(&p, Some(6), Some(PHONE), t0, no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(35), never), Some(Some(PHONE)), "it left: watched");
        reset();
        std::fs::remove_file(&p.flag).unwrap();

        following(&p, 6);
        let off = |_: &str| Some(("off".to_string(), "/etc/ocbm/bench_link_join_secs".to_string()));
        handed_off_at(&p, Some(6), Some(PHONE), t0, off, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(300), never), None, "off: no watch");

        let fifty = |_: &str| Some(("50".to_string(), "/tmp/bench_link_join_secs".to_string()));
        handed_off_at(&p, Some(6), Some(PHONE), t0, fifty, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(49), never), None, "50 s set: not at 49");
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(50), never), Some(Some(PHONE)), "at 50");
        reset();
        std::fs::remove_file(&p.flag).unwrap();

        following(&p, 6);
        std::fs::remove_file(&p.session_conf).unwrap();
        handed_off_at(&p, Some(36), Some(PHONE), t0, no_file, || false);
        assert_eq!(missed_at(&p, t0 + Duration::from_secs(60), never), None, "the AP on its own channel: no watch");
        reset();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The verb: run with its lines into the box log, its exit said; one that outlives the bound is left to run.
    #[test]
    fn the_verb_runs_and_is_waited_for_within_its_bound() {
        let (dir, p) = scratch("verb");
        std::fs::write(&p.hal, "echo \"[radio_hal] $1 ran\"\nexit 0\n").unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(apply_with(&p, &stop, Duration::from_secs(10)), Some(0));
        let log = std::fs::read_to_string(&p.box_log).unwrap();
        assert!(log.contains("[radio_hal] wifi_link_fallback ran"), "its lines in the box log");
        assert!(log.contains("radio_hal.sh wifi_link_fallback: the AP is up as with no link"), "its end said");
        std::fs::write(&p.hal, "exit 1\n").unwrap();
        assert_eq!(apply_with(&p, &stop, Duration::from_secs(10)), Some(1));
        assert!(std::fs::read_to_string(&p.box_log).unwrap().contains("FAILED (exit 1)"));
        std::fs::write(&p.hal, "sleep 5\n").unwrap();
        let t = Instant::now();
        assert_eq!(apply_with(&p, &stop, Duration::from_millis(300)), None, "past the bound: left to run");
        assert!(t.elapsed() < Duration::from_secs(3));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
