//! wifi_handoff.rs — DESIGN Phase A3 scaffold: the iAP2 WiFi credential handoff (0x5700–0x5703).
//!
//! WHAT THIS IS. Spec-accurate message *definitions* (types + encoders + decoders) for the four
//! WiFi-handoff messages Apple's authoritative catalog specifies. Once the iAP2 control session is
//! up (post-IdentificationAccepted, see `bt_driver.rs`), this cluster is how the accessory hands the
//! iPhone the Wi-Fi AP credentials it must join to bring up the wireless-CarPlay video/audio bearer.
//!
//! DECODED FROM Apple's internal `.i2mspecarchive` (CarPlaySimulator.devicekitplugin, Xcode 27):
//!
//! | ID       | Dir        | Message                                      | Params |
//! |----------|------------|----------------------------------------------|--------|
//! | `0x5700` | accessory→ | RequestWiFiInformation                       | 0      |
//! | `0x5701` | device→    | WiFiInformation                              | 4      |
//! | `0x5702` | device→    | RequestAccessoryWiFiConfigurationInformation | 0      |
//! | `0x5703` | accessory→ | AccessoryWiFiConfigurationInformation        | 4      |
//!
//! TWO INDEPENDENT SUB-FLOWS (do not conflate them):
//!   * `RequestWiFiInformation`(0x5700, we send) → `WiFiInformation`(0x5701, device replies): the
//!     accessory asks the *device* for the SSID/passphrase of a network the device already knows.
//!   * `RequestAccessoryWiFiConfigurationInformation`(0x5702, device sends) →
//!     `AccessoryWiFiConfigurationInformation`(0x5703, we reply): the *device* asks the accessory to
//!     describe the AP the accessory itself is hosting, so the phone can join it. THIS is the one
//!     wireless CarPlay actually needs — our head unit hosts the AP and answers 0x5703.
//!
//! ⚠️ SecurityType is TWO DIFFERENT enums. Param 1 of 0x5701 and param 3 of 0x5703 are both named
//! "SecurityType" in the spec but have DIFFERENT value tables (see the two enums below). They are
//! kept as separate types deliberately.
//!
//! ⚠️ 0x5703 has NO param 0. Its params are ids 1..=4 (WiFiSSID=1, Passphrase=2, SecurityType=3,
//! Channel=4). 0x5701's params are ids 0..=3 (RequestStatus=0, SecurityType=1, WiFiSSID=2,
//! WiFiPassphrase=3).
//!
//! TLV BODY LAYOUT (shared iAP2 substrate, see iap2-core `message::Tlv`): a concatenation of groups
//! `[group_len BE16][param_id BE16][value...]`, `group_len = 4 + value.len()`. utf8 values are
//! NUL-terminated on the wire (matching `build_ident_info`'s device-verified convention); enums and
//! `uint8` are a single byte. These builders/parsers operate on that *body* — the caller wraps it
//! with `link.build_msg(sess, msg_id, body)` and strips the 6-byte message header before parsing.
//!
//! INTEGRATION BOUNDARY (TODO — on-hardware work, intentionally NOT wired here). These functions are
//! pure byte codecs with full unit coverage. What is deliberately left out because it cannot be
//! verified on this host and would be inventing behavior:
//!   1. Dispatch: routing 0x5702→build 0x5703 and 0x5700→parse 0x5701 inside `bt_driver`'s state
//!      machine. That requires an `iap2-core::state` addition (state.rs is owned by another agent /
//!      is device-scarred) — see the request to the coordinator in this task's report.
//!   2. The actual Wi-Fi AP: hostapd/SSID/passphrase/channel provisioning that `AccessoryWiFiConfig`
//!      must describe truthfully. `AccessoryWiFiConfig` is the *contract*; the socket/AP wiring that
//!      fills it from the live hostapd config is on-target work.
//!
//! This module is marked `#![allow(dead_code)]` for exactly that reason: it is a verified-correct
//! definition layer awaiting its on-hardware dispatch/AP glue, not dead code to delete.

#![allow(dead_code)]

use carplay_iap2_core::{message::Tlv, spec};

// ---- 0x5701 WiFiInformation (device→) enums -------------------------------------------------

/// `WiFiInformation` (0x5701) param 0 — **RequestStatus** (`enum`, required). Apple's value table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WiFiRequestStatus {
    Success = 0,
    UserDeclined = 1,
    NetworkInformationUnavailable = 2,
}

impl WiFiRequestStatus {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Success),
            1 => Some(Self::UserDeclined),
            2 => Some(Self::NetworkInformationUnavailable),
            _ => None,
        }
    }
}

/// `WiFiInformation` (0x5701) param 1 — **SecurityType** (`enum`, optional). Apple's value table for
/// this message describes the security of the *device-known* network (note: distinct from the 0x5703
/// SecurityType enum, which is the accessory-hosted AP's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceWiFiSecurityType {
    Wep = 0,
    Wpa = 1,
    Wpa2 = 2,
    MixedWpaWpa2 = 3,
}

impl DeviceWiFiSecurityType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Wep),
            1 => Some(Self::Wpa),
            2 => Some(Self::Wpa2),
            3 => Some(Self::MixedWpaWpa2),
            _ => None,
        }
    }
}

/// `AccessoryWiFiConfigurationInformation` (0x5703) param 3 — **SecurityType** (`enum`, optional).
/// Apple's value table for the *accessory-hosted* AP. Note value 0 = None and value 2 folds
/// "WPA2 Personal/WPA3 Personal Transition Mode" — this is NOT the same enum as 0x5701's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessoryWiFiSecurityType {
    None = 0,
    Wep = 1,
    /// WPA2 Personal / WPA3 Personal Transition Mode.
    Wpa2OrWpa3Personal = 2,
}

impl AccessoryWiFiSecurityType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Wep),
            2 => Some(Self::Wpa2OrWpa3Personal),
            _ => None,
        }
    }
}

// ---- Param ids (from Apple's spec; local consts since spec.rs has no per-param submodule here) ----

/// Param ids inside `WiFiInformation` (0x5701).
mod wifi_info_param {
    pub const REQUEST_STATUS: u16 = 0; // enum, required
    pub const SECURITY_TYPE: u16 = 1; // enum, optional
    pub const WIFI_SSID: u16 = 2; // utf8, optional
    pub const WIFI_PASSPHRASE: u16 = 3; // utf8, optional
}

/// Param ids inside `AccessoryWiFiConfigurationInformation` (0x5703). NB: no param 0.
mod accessory_wifi_param {
    pub const WIFI_SSID: u16 = 1; // utf8, required
    pub const PASSPHRASE: u16 = 2; // utf8, optional (required if SecurityType != None)
    pub const SECURITY_TYPE: u16 = 3; // enum, optional
    pub const CHANNEL: u16 = 4; // uint8, optional
}

// ---- 0x5700 RequestWiFiInformation (accessory→, 0 params) -----------------------------------

/// Build the body of `RequestWiFiInformation` (0x5700). Zero parameters ⇒ empty body. Send with
/// `link.build_msg(sess, spec::MSG_REQUEST_WI_FI_INFORMATION, &body)`.
pub fn build_request_wifi_information() -> Vec<u8> {
    debug_assert_eq!(spec::MSG_REQUEST_WI_FI_INFORMATION, 0x5700);
    Vec::new()
}

// ---- 0x5701 WiFiInformation (device→) — PARSE ------------------------------------------------

/// Decoded `WiFiInformation` (0x5701). `request_status` is required by the spec; the rest are
/// optional and only present on `Success`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WiFiInformation {
    pub request_status: Option<WiFiRequestStatus>,
    pub security_type: Option<DeviceWiFiSecurityType>,
    pub ssid: Option<String>,
    pub passphrase: Option<String>,
}

/// Parse a `WiFiInformation` (0x5701) message **body** (TLV groups, header already stripped).
/// Unknown params are ignored; malformed groups terminate parsing at that point.
pub fn parse_wifi_information(body: &[u8]) -> WiFiInformation {
    let mut out = WiFiInformation {
        request_status: None,
        security_type: None,
        ssid: None,
        passphrase: None,
    };
    for (pid, value) in TlvGroups::new(body) {
        match pid {
            wifi_info_param::REQUEST_STATUS => {
                out.request_status = value.first().and_then(|&b| WiFiRequestStatus::from_u8(b));
            }
            wifi_info_param::SECURITY_TYPE => {
                out.security_type = value
                    .first()
                    .and_then(|&b| DeviceWiFiSecurityType::from_u8(b));
            }
            wifi_info_param::WIFI_SSID => out.ssid = Some(decode_str(value)),
            wifi_info_param::WIFI_PASSPHRASE => out.passphrase = Some(decode_str(value)),
            _ => {}
        }
    }
    out
}

// ---- 0x5702 RequestAccessoryWiFiConfigurationInformation (device→, 0 params) -----------------

/// `RequestAccessoryWiFiConfigurationInformation` (0x5702) carries no parameters; receipt is the
/// entire signal. Returns `true` if `body` is the expected empty body (tolerates trailing padding).
pub fn is_request_accessory_wifi_configuration(body: &[u8]) -> bool {
    debug_assert_eq!(
        spec::MSG_REQUEST_ACCESSORY_WI_FI_CONFIGURATION_INFORMATION,
        0x5702
    );
    body.is_empty()
}

// ---- 0x5703 AccessoryWiFiConfigurationInformation (accessory→) — BUILD -----------------------

/// The accessory-hosted AP configuration the head unit reports in response to 0x5702. `ssid` is the
/// only required field; `passphrase` is required by the spec whenever `security_type != None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessoryWiFiConfig {
    pub ssid: String,
    pub passphrase: Option<String>,
    pub security_type: Option<AccessoryWiFiSecurityType>,
    pub channel: Option<u8>,
}

/// Build the body of `AccessoryWiFiConfigurationInformation` (0x5703). Params are emitted in
/// ascending id order (1,2,3,4), matching `build_ident_info`'s convention. Send with
/// `link.build_msg(sess, spec::MSG_ACCESSORY_WI_FI_CONFIGURATION_INFORMATION, &body)`.
pub fn build_accessory_wifi_configuration_information(cfg: &AccessoryWiFiConfig) -> Vec<u8> {
    debug_assert_eq!(spec::MSG_ACCESSORY_WI_FI_CONFIGURATION_INFORMATION, 0x5703);
    let mut tlv = Tlv::new();
    tlv.str(accessory_wifi_param::WIFI_SSID, &cfg.ssid);
    if let Some(pass) = &cfg.passphrase {
        tlv.str(accessory_wifi_param::PASSPHRASE, pass);
    }
    if let Some(sec) = cfg.security_type {
        tlv.u8v(accessory_wifi_param::SECURITY_TYPE, sec as u8);
    }
    if let Some(ch) = cfg.channel {
        tlv.u8v(accessory_wifi_param::CHANNEL, ch);
    }
    tlv.0
}

// ---- On-target AP glue: wait out an AP bring-up still running -----------------------------------

/// radio_hal.sh's wlan lock: a directory holding the pid of the `wifi_ap_on` (or `wifi_ap_off`) that holds it.
const WLAN_LOCK: &str = "/tmp/.radio_lock_wlan";
/// How long a 0x5702 waits for the AP. Past it the phone's own retry asks again (it sends 0x5702 three times).
const AP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// A lock with no pid is the moment between its `mkdir` and its pid write, or one a killed holder left behind.
const LOCK_NO_PID_SECS: u64 = 30;
/// How long a 0x5702 waited for the AP: Ok once it serves, Err on the bound or an abort.
pub type ApWait = Result<std::time::Duration, std::time::Duration>;

/// Whether the AP bring-up is still running. Since the Mac's 13 Nov bench btd starts once Bluetooth is up, beside
/// `wifi_ap_on` rather than after it (about 1-2 s of every connect), so a 0x5702 can arrive before the AP serves.
fn ap_bring_up_running(lock: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(lock) else { return false };
    match std::fs::read_to_string(lock.join("pid")) {
        Ok(pid) => pid.trim().parse::<libc::pid_t>().is_ok_and(pid_alive),
        Err(_) => meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age.as_secs() < LOCK_NO_PID_SECS),
    }
}

/// A signal-0 probe, which works where there is no /proc (the Mac's gate): EPERM is a live process of another user.
fn pid_alive(pid: libc::pid_t) -> bool {
    // SAFETY: kill with signal 0 sends nothing; it only checks that the process exists.
    pid > 0 && (unsafe { libc::kill(pid, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// Wait, up to [`AP_WAIT`], for an AP bring-up still running to finish, so the 0x5703 describes an AP that serves.
/// Ok with the time waited once none is running (zero when the AP was up first); Err with it on the bound or `abort`.
pub fn wait_for_ap(abort: &dyn Fn() -> bool) -> ApWait {
    wait_for_ap_at(std::path::Path::new(WLAN_LOCK), AP_WAIT, abort)
}

fn wait_for_ap_at(lock: &std::path::Path, max: std::time::Duration, abort: &dyn Fn() -> bool) -> ApWait {
    let start = std::time::Instant::now();
    while ap_bring_up_running(lock) {
        if abort() || start.elapsed() >= max {
            return Err(start.elapsed());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Ok(start.elapsed())
}

// ---- On-target AP glue: the AP enabled on the channel the 0x5703 names (2 Dec 2026) ------------------------------------
//
// THE ORDERING RULE: no 0x5703 names a channel before the AP is enabled on it. The wlan lock's wait above covers a
// bring-up still running; it did not cover a start that failed, a hostapd that had gone, an AP on another channel than
// its configuration names, or a 0x5702 before any bring-up (all four were replied to, naming hostapd.conf's channel).
// Now the reply waits for the AP layer's own word (radio_ap_up.sh's result line) and hostapd's (its AP-ENABLED in the box
// log, after radio_ap_up.sh's mark for that start), and with no AP up and none coming up asks the seam's rescue itself:
// the supervisor's own safety net looks only after a 0x5703, which no longer goes out first. hostapd's word is waited
// for up to the bound only: past it, with the AP layer's hostapd alive on that channel and no bring-up holding the lock,
// the reply goes without it (a hostapd that writes no AP-ENABLED into the box log is no AP that is down).

/// Where the AP layer, hostapd and the seam say and do what the reply waits on: the adapter's ([`ApSeam::adapter`]), or a
/// test's scratch tree.
#[derive(Clone, Debug)]
pub struct ApSeam {
    /// radio_ap_up.sh's result for its last start (its AP_RESULT): `up <channel> <hostapd pid> launched|running` or
    /// `fail <channel> <why>`, emptied as each start begins; none before the first start of a boot.
    pub result: String,
    /// The box log: radio_ap_up.sh's mark just before each hostapd launch, then hostapd's own events.
    pub box_log: String,
    /// Where a pid's stat is read (is it hostapd's, and alive).
    pub proc_dir: String,
    /// radio_hal.sh's wlan lock: a bring-up under way holds it.
    pub lock: String,
    /// radio_hal.sh, for its rescue, and the file the rescue's lines go to.
    pub hal: String,
    pub hal_log: String,
}

impl ApSeam {
    pub fn adapter() -> ApSeam {
        ApSeam {
            result: "/tmp/.radio_ap_result".into(),
            box_log: "/tmp/box.log".into(),
            proc_dir: "/proc".into(),
            lock: WLAN_LOCK.into(),
            hal: "/script/radio_hal.sh".into(),
            hal_log: "/tmp/wlan.log".into(),
        }
    }
}

/// radio_ap_up.sh's line just before each hostapd launch (its `_ae_mark`), the interface after it.
pub const START_MARK: &str = "[radio] hostapd starting on ";
/// How much of the box log's end is read: hostapd's own lines come within seconds of the mark.
const LOG_TAIL: u64 = 256 * 1024;
/// How long a reply waits, once no bring-up holds the wlan lock, for hostapd's AP-ENABLED; past it the reply goes
/// without it while the AP layer's hostapd lives on the channel.
const ENABLE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long it waits for the AP a rescue it asked for brings up (a WLAN driver's load and hostapd's start).
const RESCUE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
/// A rescue is asked at most this often (each 0x5702 looks again).
const RESCUE_EVERY: std::time::Duration = std::time::Duration::from_secs(15);

/// What the AP layer and hostapd say of the AP, against the channel a 0x5703 would name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApNow {
    /// Up there: the AP layer's last start went up on that channel, its hostapd lives, and hostapd said AP-ENABLED after
    /// that start's mark; or the box log no longer holds the start (emptied at its cap since), and the AP layer's word
    /// stands, as it did before.
    Ready,
    /// The AP layer's hostapd for that channel lives and has said nothing since its mark yet.
    Starting,
    /// Not up there; why, for the log.
    Down(String),
    /// No word from the AP layer, and a hostapd runs that it says nothing of (another backend's AP): the reply as before.
    Unknown,
}

/// The last `max` bytes of the file at `path` as text ("" when there is none). The cut may fall inside a line, whose
/// piece then reads as no line of anyone's.
pub(crate) fn tail(path: &str, max: u64) -> String {
    use std::io::{Read as _, Seek as _};
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map_or(0, |m| m.len());
    let _ = f.seek(std::io::SeekFrom::Start(len.saturating_sub(max)));
    let mut bytes = Vec::new();
    let _ = f.take(max).read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// What came after radio_ap_up.sh's last mark in `log`: from the mark on, and whether it was there. With no mark the log
/// was emptied since that start (ocbmd's cap), and every line in it came after.
pub(crate) fn since_last_start(log: &str) -> (bool, &str) {
    match log.rfind(START_MARK) {
        Some(i) => (true, &log[i..]),
        None => (false, log),
    }
}

/// hostapd's last word on the AP in `lines`: Some(true) its last AP-ENABLED, Some(false) an AP-DISABLED after it, None
/// neither. The word in any form radio_ap_up.sh's `ap_enabled_seen` takes (`<iface>: AP-ENABLED`, or bare, from a
/// hostapd that names no interface); only the AP layer's own lines never count, which quote it ("AP up ... (AP-ENABLED
/// N ms after ...)", "no AP-ENABLED from it").
fn hostapd_word(lines: &str) -> Option<bool> {
    let mut last = None;
    for l in lines.lines().filter(|l| !l.contains("[radio_ap_up]")) {
        if l.contains("AP-ENABLED") {
            last = Some(true);
        } else if l.contains("AP-DISABLED") {
            last = Some(false);
        }
    }
    last
}

/// How many stations hostapd has on the AP by `lines` (since a start's mark): each `AP-STA-CONNECTED <address>` not
/// followed by its `AP-STA-DISCONNECTED`. Addresses are compared, never kept or logged.
pub(crate) fn stations_on(lines: &str) -> usize {
    let mut on: Vec<&str> = Vec::new();
    for l in lines.lines() {
        if let Some(a) = l.split(": AP-STA-CONNECTED ").nth(1).and_then(|r| r.split_whitespace().next()) {
            if !on.contains(&a) {
                on.push(a);
            }
        } else if let Some(a) = l.split(": AP-STA-DISCONNECTED ").nth(1).and_then(|r| r.split_whitespace().next()) {
            on.retain(|x| *x != a);
        }
    }
    on.len()
}

/// Whether `pid` is a hostapd that has not exited: its stat under `proc_dir` names it and is no zombie's. With no /proc
/// at all (a developer's host), a process that exists.
fn hostapd_alive(proc_dir: &str, pid: libc::pid_t) -> bool {
    match std::fs::read_to_string(format!("{proc_dir}/{pid}/stat")) {
        Ok(stat) => stat_is_hostapd(&stat),
        Err(_) if !std::path::Path::new(proc_dir).join("self").exists() && proc_dir == "/proc" => pid_alive(pid),
        Err(_) => false,
    }
}

/// A /proc stat line (`<pid> (<comm>) <state> ...`) of a hostapd that is no zombie.
fn stat_is_hostapd(stat: &str) -> bool {
    let (Some(open), Some(close)) = (stat.find('('), stat.rfind(')')) else { return false };
    let state = stat[close + 1..].trim_start().chars().next();
    open < close && &stat[open + 1..close] == "hostapd" && state.is_some_and(|s| s != 'Z')
}

/// Whether any hostapd runs, by the stats under `proc_dir` (none found where there is no /proc).
fn hostapd_runs(proc_dir: &str) -> bool {
    let Ok(dir) = std::fs::read_dir(proc_dir) else { return false };
    dir.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_digit())
            && std::fs::read_to_string(e.path().join("stat")).is_ok_and(|s| stat_is_hostapd(&s))
    })
}

/// The AP against `channel` (the one the 0x5703 would name), from the AP layer's `result` line, hostapd's liveness
/// (`alive`), whether any hostapd runs (`any`), and the box log's lines since the last start (`word`: the mark there, and
/// those lines).
fn judge(
    result: Option<&str>,
    channel: Option<u8>,
    alive: impl Fn(libc::pid_t) -> bool,
    any: impl Fn() -> bool,
    word: impl Fn() -> (bool, Option<bool>),
) -> ApNow {
    let text = result.map(str::trim).unwrap_or("");
    let w: Vec<&str> = text.split_whitespace().collect();
    match w.as_slice() {
        [] if any() => ApNow::Unknown,
        [] if result.is_none() => ApNow::Down("no AP runs, and the AP layer has started none this boot".into()),
        [] => ApNow::Down("no AP runs, and the AP layer's last start left no word".into()),
        ["fail", ch, why @ ..] => ApNow::Down(format!("the AP's last start failed on channel {ch} ({})", why.join(" "))),
        ["up", ch, pid, ..] => {
            let (Ok(ch), Ok(pid)) = (ch.parse::<u8>(), pid.parse::<libc::pid_t>()) else { return ApNow::Unknown };
            if !alive(pid) {
                return ApNow::Down(format!("the hostapd the AP layer started on channel {ch} is gone"));
            }
            if channel.is_some_and(|c| c != ch) {
                return ApNow::Down(format!(
                    "the AP runs on channel {ch}, and its configuration names {} now",
                    channel.unwrap_or(0)
                ));
            }
            match word() {
                (_, Some(true)) => ApNow::Ready,
                (_, Some(false)) => ApNow::Down(format!("hostapd said AP-DISABLED on channel {ch} since its start")),
                (true, None) => ApNow::Starting,
                (false, None) => ApNow::Ready,
            }
        }
        _ => ApNow::Unknown,
    }
}

/// [`judge`] on the adapter's files, for a 0x5703 that would name `channel`.
pub fn ap_now(seam: &ApSeam, channel: Option<u8>) -> ApNow {
    let result = std::fs::read_to_string(&seam.result).ok();
    judge(
        result.as_deref(),
        channel,
        |pid| hostapd_alive(&seam.proc_dir, pid),
        || hostapd_runs(&seam.proc_dir),
        || {
            let log = tail(&seam.box_log, LOG_TAIL);
            let (marked, after) = since_last_start(&log);
            (marked, hostapd_word(after))
        },
    )
}

/// The seam's rescue (`radio_hal.sh wifi_ap_rescue`, which brings the AP up under the wlan lock unless one runs or a
/// bring-up holds the lock), started on its own and left to run; its lines to `seam.hal_log`, as the supervisor's.
fn ask_rescue(seam: &ApSeam) -> std::io::Result<()> {
    run_seam(&seam.hal, "wifi_ap_rescue", &seam.hal_log).map(|mut child| {
        let _ = std::thread::Builder::new().name("ap-rescue".into()).spawn(move || child.wait());
    })
}

/// `sh <hal> <verb>` started in a process group of its own (the supervisor's pkill of btd's group never takes it), its
/// output appended to `log`.
pub(crate) fn run_seam(hal: &str, verb: &str, log: &str) -> std::io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt as _;
    let out = std::fs::OpenOptions::new().create(true).append(true).open(log);
    let (o, e) = match out.and_then(|f| f.try_clone().map(|g| (f, g))) {
        Ok((f, g)) => (std::process::Stdio::from(f), std::process::Stdio::from(g)),
        Err(_) => (std::process::Stdio::null(), std::process::Stdio::null()),
    };
    std::process::Command::new("sh").arg(hal).arg(verb).stdin(std::process::Stdio::null()).stdout(o).stderr(e).process_group(0).spawn()
}

/// When this btd last asked the seam's rescue.
static RESCUED_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// The AP's configuration for the 0x5703, once the AP is enabled on the channel it names ([`ApNow::Ready`]). Starting:
/// waited for, [`ENABLE_WAIT`] at most, then replied to without hostapd's AP-ENABLED (said in the note) unless a
/// bring-up still holds the wlan lock. Down with no bring-up holding the wlan lock: the seam's rescue asked (at most
/// once in [`RESCUE_EVERY`]) and its AP waited for, [`RESCUE_WAIT`] at most; a bring-up holding the lock meanwhile is
/// waited out within the same bound. Unknown, or a bench's own configuration file (`BOX_HOSTAPD_CONF`): the reply as
/// before. Ok with a note for the log when the reply waited or is the old one; Err: why not to reply now (the phone asks
/// again, three times in all).
pub fn config_when_up(abort: &dyn Fn() -> bool) -> Result<(AccessoryWiFiConfig, Option<String>), String> {
    let no_config = || "no AP config readable".to_string();
    if box_common::lever("BOX_HOSTAPD_CONF", "CARPLAY_HOSTAPD_CONF").is_some() {
        return read_hostapd_ap_config().map(|c| (c, None)).ok_or_else(no_config);
    }
    config_when_up_at(&ApSeam::adapter(), abort, read_hostapd_ap_config, &|s| ask_rescue(s), &mut || {
        std::thread::sleep(std::time::Duration::from_millis(100))
    })
    .map_err(|e| if e.is_empty() { no_config() } else { e })
}

/// [`config_when_up`] over `seam`, the configuration from `read` (None: none readable, an empty Err), the rescue asked
/// through `rescue`, and `nap` between looks.
fn config_when_up_at(
    seam: &ApSeam,
    abort: &dyn Fn() -> bool,
    read: impl Fn() -> Option<AccessoryWiFiConfig>,
    rescue: &dyn Fn(&ApSeam) -> std::io::Result<()>,
    nap: &mut dyn FnMut(),
) -> Result<(AccessoryWiFiConfig, Option<String>), String> {
    let start = std::time::Instant::now();
    let mut asked: Option<std::time::Instant> = None;
    let mut first = true;
    loop {
        let cfg = read().ok_or_else(String::new)?;
        let ch = cfg.channel.map_or("its".to_string(), |c| c.to_string());
        let waited = start.elapsed().as_millis();
        let busy = ap_bring_up_running(std::path::Path::new(&seam.lock));
        let now = if busy { ApNow::Starting } else { ap_now(seam, cfg.channel) };
        let bound = if asked.is_some() { RESCUE_WAIT } else { ENABLE_WAIT };
        match now {
            ApNow::Ready if std::mem::take(&mut first) => return Ok((cfg, None)),
            ApNow::Ready => {
                let how = if asked.is_some() { ", brought up by the seam's rescue" } else { "" };
                return Ok((cfg, Some(format!("waited {waited} ms for the AP enabled on channel {ch}{how}"))));
            }
            ApNow::Unknown => {
                return Ok((cfg, Some("the AP layer says nothing of the hostapd that runs: replying as before".into())))
            }
            ApNow::Starting if busy && (abort() || start.elapsed() >= bound) => {
                return Err(format!("an AP bring-up still holds the wlan lock on channel {ch} after {waited} ms"));
            }
            ApNow::Starting if abort() => {
                return Err(format!("hostapd has not said AP-ENABLED on channel {ch} after {waited} ms"));
            }
            // The AP layer's result up on this channel, its hostapd alive, no bring-up holding the lock, and still no
            // AP-ENABLED in the box log: a hostapd that writes none there is replied to at the bound, as the AP layer
            // itself counts it up after its 2 s; never withheld for good (the 3.0.0 release review, 3 Dec 2026).
            ApNow::Starting if start.elapsed() >= bound => {
                let how = if asked.is_some() { ", brought up by the seam's rescue" } else { "" };
                return Ok((
                    cfg,
                    Some(format!(
                        "hostapd has not said AP-ENABLED on channel {ch} in {waited} ms, and the AP layer's hostapd lives \
                         there (its result: up{how}): replying without AP-ENABLED"
                    )),
                ));
            }
            ApNow::Down(why) if abort() || start.elapsed() >= bound => {
                return Err(format!("the AP is not up on channel {ch} after {waited} ms: {why}"))
            }
            ApNow::Down(why) if asked.is_none() => {
                let mut last = RESCUED_AT.lock().unwrap_or_else(|e| e.into_inner());
                if last.is_none_or(|t| t.elapsed() >= RESCUE_EVERY) {
                    *last = Some(std::time::Instant::now());
                    asked = Some(std::time::Instant::now());
                    match rescue(seam) {
                        Ok(()) => log(&format!(
                            "0x5702: the AP is not up on channel {ch} ({why}) and no bring-up holds the wlan lock: asked \
                             the seam's rescue (radio_hal.sh wifi_ap_rescue)"
                        )),
                        Err(e) => {
                            return Err(format!("the AP is not up on channel {ch} ({why}), and the seam's rescue did not start ({e})"))
                        }
                    }
                } else {
                    return Err(format!("the AP is not up on channel {ch} ({why}); the seam's rescue was asked moments ago"));
                }
            }
            ApNow::Starting | ApNow::Down(_) => {}
        }
        first = false;
        nap();
    }
}

/// `@<unix_ms> [wifi_handoff] …`, as btd's other lines (docs/carplay/01_OCBM_PROTOCOL.md CH_LOG).
fn log(m: &str) {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    println!("@{ms} [wifi_handoff] {m}");
}

// ---- On-target AP glue: fill AccessoryWiFiConfig from the box's live hostapd.conf --------------

/// The configuration the AP runs from where it followed the Wi-Fi link's station (radio_ap_up.sh, the hotspot mode,
/// ADDENDUM 6 of the Wi-Fi link plan) or took mode ap's band (ADDENDUM 24): hostapd.conf with that channel, band and
/// HT40 side, in tmpfs, there only while that AP is.
const AP_SESSION_CONF: &str = "/tmp/hostapd_session.conf";

/// The file the running AP's configuration is read from: `session` while it is there, else `/etc/hostapd.conf`. The
/// phone is told the channel the AP runs on, not the one the flash file pins.
fn ap_conf_path(session: &str) -> String {
    if std::path::Path::new(session).exists() { session } else { "/etc/hostapd.conf" }.to_string()
}

/// Read the box's hosted-AP configuration from `/etc/hostapd.conf` (the same file
/// `start_bluetooth_wifi.sh` raises the AP from), or from [`AP_SESSION_CONF`] while the AP runs from it,
/// into the `AccessoryWiFiConfig` reported over 0x5703,
/// so the credentials handed to the iPhone are exactly what hostapd is broadcasting. Missing fields
/// fall back to sane defaults. `wpa=`/`wpa_key_mgmt=` present + a passphrase ⇒ WPA2/WPA3-Personal.
///
/// `None` when the file names no SSID. There is no safe default here: an invented SSID describes an
/// AP that is not running, so the phone leaves Bluetooth to join a network that does not exist and
/// never arrives — and the caller would have stood the A/V layer up and claimed the transport for
/// it. Callers must refuse rather than substitute.
pub fn read_hostapd_ap_config() -> Option<AccessoryWiFiConfig> {
    // Path override for hosts whose AP config does not live at the box's `/etc/hostapd.conf`. The
    // Raspberry Pi port runs hostapd standalone (outside Android's Wi-Fi framework) with its conf
    // under /data. Unset keeps the CCPA behaviour exactly as before.
    //
    // This is the answer the accessory gives to iAP2 0x5702 — the credentials the iPhone will use
    // to join. It MUST describe the AP that is actually running, or the phone leaves Bluetooth and
    // never arrives.
    let path = box_common::lever("BOX_HOSTAPD_CONF", "CARPLAY_HOSTAPD_CONF")
        .unwrap_or_else(|| ap_conf_path(AP_SESSION_CONF));
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.is_empty() {
        eprintln!("[wifi_handoff] WARNING: {path} is empty or unreadable — 0x5703 will carry no credentials");
    }
    parse_hostapd_conf(&text, &path)
}

/// [`read_hostapd_ap_config`] on the text of `path`. The passphrase is the rest of its line, trailing whitespace and all,
/// as hostapd reads and broadcasts it: a trimmed one handed the phone a key the AP doesn't have, and every WPA handshake
/// failed silently (the Mac's round 2, R1-2).
fn parse_hostapd_conf(text: &str, path: &str) -> Option<AccessoryWiFiConfig> {
    let mut ssid = String::new();
    let mut passphrase = String::new();
    let mut channel: Option<u8> = None;
    let mut has_wpa = false;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(v) = line.strip_prefix("ssid=") {
            ssid = v.to_string();
        } else if let Some(v) = raw.trim_start().strip_prefix("wpa_passphrase=") {
            passphrase = v.to_string();
        } else if line.starts_with("wpa_psk=") {
            // A raw hex PSK secures the AP but is NOT an ASCII passphrase we can hand the phone (audit B5).
            // Mark the AP secured so we never misreport it as OPEN just because it uses wpa_psk= instead of
            // wpa_passphrase=; auto-handoff still needs wpa_passphrase= for the phone to actually join.
            has_wpa = true;
        } else if let Some(v) = line.strip_prefix("channel=") {
            // channel=0 is hostapd ACS (auto-select), not a literal channel — omit it rather than report 0.
            channel = v.trim().parse().ok().filter(|&c| c != 0);
        } else if line.starts_with("wpa=") || line.starts_with("wpa_key_mgmt=") {
            has_wpa = true;
        }
    }
    if ssid.is_empty() {
        eprintln!("[wifi_handoff] {path} names no SSID — refusing to describe an AP that is not running");
        return None;
    }
    let (security_type, passphrase) = if has_wpa {
        // Secured AP: advertise WPA2/WPA3 and hand over the passphrase if we have one. A secured AP without
        // a usable passphrase (wpa_psk-only) is still advertised as secured rather than open (audit B5).
        (
            Some(AccessoryWiFiSecurityType::Wpa2OrWpa3Personal),
            if passphrase.is_empty() { None } else { Some(passphrase) },
        )
    } else {
        (Some(AccessoryWiFiSecurityType::None), None)
    };
    Some(AccessoryWiFiConfig {
        ssid,
        passphrase,
        security_type,
        channel,
    })
}

// ---- shared TLV helpers ----------------------------------------------------------------------

/// utf8 value decode: the wire form is NUL-terminated (see module docs); drop a single trailing NUL
/// if present and lossily decode. Kept tolerant since the device is the encoder here.
fn decode_str(value: &[u8]) -> String {
    let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
    String::from_utf8_lossy(&value[..end]).into_owned()
}

/// Iterator over TLV groups in a message body: yields `(param_id, value)` for each
/// `[group_len BE16][param_id BE16][value…]`. Stops on the first malformed/truncated group.
struct TlvGroups<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> TlvGroups<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
}

impl<'a> Iterator for TlvGroups<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let rest = self.buf.get(self.pos..)?;
        if rest.len() < 4 {
            return None;
        }
        let group_len = ((rest[0] as usize) << 8) | rest[1] as usize;
        if group_len < 4 || group_len > rest.len() {
            return None;
        }
        let pid = ((rest[2] as u16) << 8) | rest[3] as u16;
        let value = &rest[4..group_len];
        self.pos += group_len;
        Some((pid, value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_0x5702_waits_only_while_an_ap_bring_up_holds_the_lock() {
        let dir = std::env::temp_dir().join(format!("ap_wait_{}", std::process::id()));
        let lock = dir.join("lock");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let never = || false;
        let short = std::time::Duration::from_millis(300);
        assert!(wait_for_ap_at(&lock, short, &never).is_ok(), "no lock: the AP was up first");

        std::fs::create_dir(&lock).unwrap();
        std::fs::write(lock.join("pid"), std::process::id().to_string()).unwrap();
        assert!(wait_for_ap_at(&lock, short, &never).is_err(), "a live holder: wait to the bound");
        assert!(wait_for_ap_at(&lock, std::time::Duration::from_secs(5), &|| true).is_err(), "abort ends the wait");

        std::fs::write(lock.join("pid"), "999999999").unwrap();
        assert!(wait_for_ap_at(&lock, short, &never).is_ok(), "a dead holder's lock is not a bring-up");

        std::fs::remove_file(lock.join("pid")).unwrap();
        assert!(wait_for_ap_at(&lock, short, &never).is_err(), "a fresh lock before its pid write");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R1-2 (the Mac's round 2): the passphrase goes to the phone as hostapd has it, a trailing space and all.
    #[test]
    fn the_passphrase_keeps_its_trailing_space() {
        let conf = "interface=wlan0\nssid=CarLink-b0df\nwpa=2\nwpa_passphrase=Family car 1 \nchannel=36\n";
        let cfg = parse_hostapd_conf(conf, "test").unwrap();
        assert_eq!(cfg.passphrase.as_deref(), Some("Family car 1 "));
        assert_eq!((cfg.ssid.as_str(), cfg.channel), ("CarLink-b0df", Some(36)));
        let crlf = "ssid=CarLink-b0df\r\nwpa=2\r\nwpa_passphrase=a/b&c\\d#e\"f'g h \r\n";
        let cfg = parse_hostapd_conf(crlf, "test").unwrap();
        assert_eq!(cfg.passphrase.as_deref(), Some("a/b&c\\d#e\"f'g h "), "a CRLF file: only the line end goes");
    }

    /// The 0x5703 describes the AP that runs: its per-session configuration where it followed the station (ADDENDUM 6)
    /// or took mode ap's band (ADDENDUM 24).
    #[test]
    fn the_0x5703_reads_the_configuration_the_ap_runs_from() {
        let dir = std::env::temp_dir().join(format!("ap_session_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let session = dir.join("hostapd_session.conf");
        let s = session.to_str().unwrap();
        assert_eq!(ap_conf_path(s), "/etc/hostapd.conf", "no session configuration: the flash file");
        // The hotspot mode's AP is named for its channel (radio_ap_up.sh ap_session, 2 Dec 2026): the 0x5703 carries
        // that name, the one hostapd runs with.
        let conf = "interface=wlan0\nssid=CarLink-0a1b-Ch149\nwpa=3\nwpa_passphrase=a made-up key\nhw_mode=a\nchannel=149\n";
        std::fs::write(&session, conf).unwrap();
        assert_eq!(ap_conf_path(s), s, "the AP on the station's channel or mode ap's band: its session's configuration");
        let cfg = parse_hostapd_conf(&std::fs::read_to_string(&session).unwrap(), s).unwrap();
        assert_eq!((cfg.ssid.as_str(), cfg.channel), ("CarLink-0a1b-Ch149", Some(149)));
        assert_eq!(cfg.passphrase.as_deref(), Some("a made-up key"), "the same passphrase");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the ordering rule: no 0x5703 before the AP is enabled on the channel it names (2 Dec 2026) ----

    /// One test at a time owns RESCUED_AT (the process's).
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// hostapd's own lines only: the AP layer's lines that quote AP-ENABLED never count.
    #[test]
    fn hostapds_word_and_its_stations() {
        assert_eq!(hostapd_word(""), None);
        assert_eq!(hostapd_word("[radio] hostapd starting on wlan0\nwlan0: interface state COUNTRY_UPDATE->ENABLED\n"), None);
        assert_eq!(hostapd_word("wlan0: AP-ENABLED \n"), Some(true));
        assert_eq!(hostapd_word("wlan0: AP-ENABLED \nwlan0: AP-DISABLED \n"), Some(false), "the last word stands");
        assert_eq!(hostapd_word("wlan0: AP-DISABLED \nwlan0: AP-ENABLED \n"), Some(true));
        let layer = "[radio_ap_up] AP up: ch=6 if=wlan0 dhcp=yes (AP-ENABLED 650 ms after it was serving)\n\
                     [radio_ap_up] AP up: ch=6 if=wlan0 dhcp=yes (hostapd running; no AP-ENABLED from it in 2 s)\n";
        assert_eq!(hostapd_word(layer), None, "the AP layer's own lines");
        assert_eq!(hostapd_word(&format!("wlan0: AP-ENABLED \n{layer}")), Some(true), "...which change no word either");
        // Every form radio_ap_up.sh's ap_enabled_seen takes: a time before it, or the word bare (no interface named).
        assert_eq!(hostapd_word("1764720000.123456: wlan0: AP-ENABLED \n"), Some(true));
        assert_eq!(hostapd_word("AP-ENABLED \n"), Some(true));
        assert_eq!(hostapd_word("AP-ENABLED\nAP-DISABLED\n"), Some(false));

        assert_eq!(stations_on(""), 0);
        let a = "wlan0: AP-STA-CONNECTED 02:00:00:00:00:0a\n";
        let b = "wlan0: AP-STA-CONNECTED 02:00:00:00:00:0b\n";
        let a_left = "wlan0: AP-STA-DISCONNECTED 02:00:00:00:00:0a\n";
        assert_eq!(stations_on(&format!("{a}{b}")), 2);
        assert_eq!(stations_on(&format!("{a}{b}{a_left}")), 1);
        assert_eq!(stations_on(&format!("{a}{a}")), 1, "one station, said twice");
        assert_eq!(stations_on(&format!("{a_left}{a}{a_left}")), 0);
        assert_eq!(stations_on("wlan0: STA 02:00:00:00:00:0a IEEE 802.11: associated (aid 1)\n"), 0, "only hostapd's events");

        let log = format!("{a}{START_MARK}wlan0\nwlan0: AP-ENABLED \n");
        let (marked, after) = since_last_start(&log);
        assert!(marked && after.starts_with(START_MARK), "from the last mark on");
        assert_eq!(stations_on(after), 0, "a station of an earlier start is not on this one");
        assert_eq!(since_last_start("wlan0: AP-ENABLED \n"), (false, "wlan0: AP-ENABLED \n"), "no mark: all of it");
    }

    #[test]
    fn a_hostapd_by_its_stat() {
        assert!(stat_is_hostapd("4242 (hostapd) S 1 4242 4242 0 -1 4194560"));
        assert!(stat_is_hostapd("4242 (hostapd) R 1"));
        assert!(!stat_is_hostapd("4242 (hostapd) Z 1"), "a zombie has exited");
        assert!(!stat_is_hostapd("4243 (sh) S 1"));
        assert!(!stat_is_hostapd("4244 (hostapd_cli) S 1"));
        assert!(!stat_is_hostapd("garbage"));
        assert!(!stat_is_hostapd(""));
    }

    /// The AP layer's word and hostapd's, against the channel the 0x5703 would name.
    #[test]
    fn the_ap_is_judged_by_the_ap_layers_word_and_hostapds() {
        let live = |_| true;
        let dead = |_| false;
        let none = || false;
        let some = || true;
        let enabled = || (true, Some(true));
        let starting = || (true, None);
        assert_eq!(
            judge(None, Some(36), live, none, enabled),
            ApNow::Down("no AP runs, and the AP layer has started none this boot".into())
        );
        assert_eq!(
            judge(Some(""), Some(36), live, none, enabled),
            ApNow::Down("no AP runs, and the AP layer's last start left no word".into())
        );
        assert_eq!(judge(None, Some(36), live, some, enabled), ApNow::Unknown, "another backend's hostapd: as before");
        assert_eq!(judge(Some(" \n"), Some(36), live, some, enabled), ApNow::Unknown);
        assert_eq!(
            judge(Some("fail 6 hostapd-exited\n"), Some(6), live, none, enabled),
            ApNow::Down("the AP's last start failed on channel 6 (hostapd-exited)".into())
        );
        assert_eq!(
            judge(Some("up 6 4242 launched\n"), Some(6), dead, none, enabled),
            ApNow::Down("the hostapd the AP layer started on channel 6 is gone".into())
        );
        assert_eq!(
            judge(Some("up 36 4242 launched\n"), Some(6), live, none, enabled),
            ApNow::Down("the AP runs on channel 36, and its configuration names 6 now".into()),
            "the truck's case: never name a channel the AP is not on"
        );
        assert_eq!(judge(Some("up 6 4242 launched\n"), Some(6), live, none, enabled), ApNow::Ready);
        assert_eq!(judge(Some("up 6 4242 running\n"), Some(6), live, none, enabled), ApNow::Ready);
        assert_eq!(judge(Some("up 6 4242 launched\n"), Some(6), live, none, starting), ApNow::Starting);
        assert_eq!(
            judge(Some("up 6 4242 launched\n"), Some(6), live, none, || (true, Some(false))),
            ApNow::Down("hostapd said AP-DISABLED on channel 6 since its start".into())
        );
        assert_eq!(
            judge(Some("up 6 4242 launched\n"), Some(6), live, none, || (false, None)),
            ApNow::Ready,
            "the box log emptied at its cap since that start: the AP layer's word stands"
        );
        assert_eq!(judge(Some("up 6 4242 launched\n"), None, live, none, enabled), ApNow::Ready, "no channel named");
        assert_eq!(judge(Some("up six 4242 launched\n"), Some(6), live, none, enabled), ApNow::Unknown);
        assert_eq!(judge(Some("something else\n"), Some(6), live, none, enabled), ApNow::Unknown);
    }

    /// A scratch adapter for [`config_when_up_at`]: the AP layer's result, the box log, a /proc with one hostapd, the lock.
    fn seam(name: &str) -> (std::path::PathBuf, ApSeam) {
        let dir = std::env::temp_dir().join(format!("ap_order_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proc/4242")).unwrap();
        std::fs::write(dir.join("proc/4242/stat"), "4242 (hostapd) S 1 4242 4242 0 -1\n").unwrap();
        let at = |f: &str| dir.join(f).to_str().unwrap().to_string();
        let s = ApSeam {
            result: at("radio_ap_result"),
            box_log: at("box.log"),
            proc_dir: at("proc"),
            lock: at("radio_lock_wlan"),
            hal: at("radio_hal.sh"),
            hal_log: at("wlan.log"),
        };
        (dir, s)
    }

    fn cfg(ch: u8) -> AccessoryWiFiConfig {
        AccessoryWiFiConfig {
            ssid: format!("CarLink-0a1b-Ch{ch}"),
            passphrase: Some("a made-up key".into()),
            security_type: Some(AccessoryWiFiSecurityType::Wpa2OrWpa3Personal),
            channel: Some(ch),
        }
    }

    fn append(path: &str, s: &str) {
        use std::io::Write as _;
        std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(s.as_bytes()).unwrap();
    }

    fn no_rescue(_: &ApSeam) -> std::io::Result<()> {
        panic!("no rescue is asked here")
    }

    /// The AP enabled on the channel: the reply at once. Coming up: waited for. Never before hostapd's AP-ENABLED.
    #[test]
    fn the_0x5703_waits_for_the_ap_enabled_on_its_channel() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, s) = seam("ready");
        std::fs::write(&s.result, "up 6 4242 launched\n").unwrap();
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\nwlan0: AP-ENABLED \n")).unwrap();
        let mut naps = 0;
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || naps += 1);
        assert_eq!(r, Ok((cfg(6), None)), "enabled at the first look: no note, no wait");
        assert_eq!(naps, 0);
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\nAP-ENABLED \n")).unwrap();
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || naps += 1);
        assert_eq!((r, naps), (Ok((cfg(6), None)), 0), "hostapd's word bare (no interface named): the same");

        // A start under way: its mark, no word from hostapd yet. The reply waits; hostapd's AP-ENABLED ends the wait.
        std::fs::write(&s.box_log, format!("wlan0: AP-ENABLED \n{START_MARK}wlan0\n")).unwrap();
        let log = s.box_log.clone();
        let mut naps = 0;
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || {
            naps += 1;
            if naps == 3 {
                append(&log, "wlan0: AP-ENABLED \n");
            }
        });
        let (c, note) = r.unwrap();
        assert_eq!((c, naps), (cfg(6), 3));
        assert!(note.unwrap().contains("for the AP enabled on channel 6"), "the wait said");

        // No AP-ENABLED yet and the session ending (an abort) before the bound: no reply, and why. At the bound, with
        // the AP layer's hostapd alive, the reply goes without it (the_bound_replies_without_ap_enabled_*).
        let naps = std::cell::Cell::new(0);
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\n")).unwrap();
        let r = config_when_up_at(&s, &|| naps.get() >= 2, || Some(cfg(6)), &no_rescue, &mut || naps.set(naps.get() + 1));
        let e = r.unwrap_err();
        assert!(e.starts_with("hostapd has not said AP-ENABLED on channel 6 after "), "{e}");

        // A bring-up holding the wlan lock: waited for, whatever the result file says meanwhile.
        std::fs::create_dir(&s.lock).unwrap();
        std::fs::write(format!("{}/pid", s.lock), std::process::id().to_string()).unwrap();
        std::fs::write(&s.result, "").unwrap();
        let naps = std::cell::Cell::new(0);
        let r = config_when_up_at(&s, &|| naps.get() >= 2, || Some(cfg(6)), &no_rescue, &mut || naps.set(naps.get() + 1));
        assert!(r.unwrap_err().starts_with("an AP bring-up still holds the wlan lock on channel 6"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A nap as the adapter's: the bound is real time.
    fn real_nap() {
        std::thread::sleep(std::time::Duration::from_millis(100))
    }

    /// A hostapd that writes no AP-ENABLED into the box log (its own build, or its line lost) is no AP that is down: at
    /// the bound, with the AP layer's result up on the channel named, that hostapd alive and no bring-up holding the
    /// wlan lock, the reply goes without it, and the note says so. Never withheld for good (the 3.0.0 release review).
    #[test]
    fn the_bound_replies_without_ap_enabled_to_a_live_hostapd_on_the_channel() {
        let (dir, s) = seam("bound_live");
        std::fs::write(&s.result, "up 6 4242 launched\n").unwrap();
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\n")).unwrap();
        let t = std::time::Instant::now();
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut real_nap);
        assert!(t.elapsed() >= ENABLE_WAIT, "hostapd's word waited for to the bound first");
        let (c, note) = r.unwrap();
        assert_eq!(c, cfg(6));
        let note = note.unwrap();
        assert!(note.starts_with("hostapd has not said AP-ENABLED on channel 6 in "), "{note}");
        assert!(note.ends_with("hostapd lives there (its result: up): replying without AP-ENABLED"), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ...but not while a bring-up holds the wlan lock: at the bound, still no reply.
    #[test]
    fn the_bound_replies_without_ap_enabled_never_while_a_bring_up_holds_the_lock() {
        let (dir, s) = seam("bound_busy");
        std::fs::write(&s.result, "up 6 4242 launched\n").unwrap();
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\n")).unwrap();
        std::fs::create_dir(&s.lock).unwrap();
        std::fs::write(format!("{}/pid", s.lock), std::process::id().to_string()).unwrap();
        let t = std::time::Instant::now();
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut real_nap);
        assert!(t.elapsed() >= ENABLE_WAIT);
        let e = r.unwrap_err();
        assert!(e.starts_with("an AP bring-up still holds the wlan lock on channel 6 after "), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ...nor to an AP that is down: its hostapd gone while the reply waits for its word, the AP layer's start failed,
    /// or its result up on another channel. Each is no reply, as before (the rescue's path; asked moments ago here).
    #[test]
    fn the_bound_replies_without_ap_enabled_never_to_an_ap_that_is_down() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *RESCUED_AT.lock().unwrap() = Some(std::time::Instant::now());
        let (dir, s) = seam("bound_down");
        std::fs::write(&s.result, "up 6 4242 launched\n").unwrap();
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\n")).unwrap();
        let stat = dir.join("proc/4242/stat");
        let mut naps = 0;
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || {
            naps += 1;
            if naps == 2 {
                std::fs::remove_file(&stat).unwrap();
            }
        });
        let e = r.unwrap_err();
        assert!(e.contains("the hostapd the AP layer started on channel 6 is gone"), "{e}");
        std::fs::write(&s.result, "fail 6 hostapd-exited\n").unwrap();
        let e = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || {}).unwrap_err();
        assert!(e.contains("the AP's last start failed on channel 6 (hostapd-exited)"), "{e}");
        std::fs::write(&stat, "4242 (hostapd) S 1 4242 4242 0 -1\n").unwrap();
        std::fs::write(&s.result, "up 36 4242 launched\n").unwrap();
        let e = config_when_up_at(&s, &|| false, || Some(cfg(6)), &no_rescue, &mut || {}).unwrap_err();
        assert!(e.contains("the AP runs on channel 36, and its configuration names 6 now"), "{e}");
        *RESCUED_AT.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The truck's order of events, the other way round: the configuration names the hotspot's channel and the AP is not
    /// on it (it ran on its own channel, or its start failed). No reply names that channel; with no bring-up under way the
    /// seam's rescue is asked, once in 15 s, and its AP waited for.
    #[test]
    fn an_ap_not_up_on_the_channel_gets_no_0x5703_and_a_rescue() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        *RESCUED_AT.lock().unwrap() = None;
        let (dir, s) = seam("rescue");
        std::fs::write(&s.result, "fail 6 hostapd-exited\n").unwrap();
        std::fs::write(&s.box_log, format!("{START_MARK}wlan0\n")).unwrap();
        let asked = std::cell::Cell::new(0);
        let rescue = |_: &ApSeam| {
            asked.set(asked.get() + 1);
            Ok(())
        };
        let (result, log) = (s.result.clone(), s.box_log.clone());
        let mut naps = 0;
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &rescue, &mut || {
            naps += 1;
            if naps == 2 {
                std::fs::write(&result, "up 6 4242 launched\n").unwrap();
                append(&log, &format!("{START_MARK}wlan0\nwlan0: AP-ENABLED \n"));
            }
        });
        let (c, note) = r.unwrap();
        assert_eq!((c, asked.get()), (cfg(6), 1), "the rescue asked once, its AP waited for");
        assert!(note.unwrap().ends_with(", brought up by the seam's rescue"));

        // Asked moments ago: not again, and no reply now.
        std::fs::write(&s.result, "up 36 4242 launched\n").unwrap();
        let r = config_when_up_at(&s, &|| false, || Some(cfg(6)), &rescue, &mut || {});
        let e = r.unwrap_err();
        assert!(e.contains("the AP runs on channel 36, and its configuration names 6 now"), "{e}");
        assert!(e.ends_with("the seam's rescue was asked moments ago"), "{e}");
        assert_eq!(asked.get(), 1);

        // The rescue's AP never comes: no reply, past the bound (cut short here).
        *RESCUED_AT.lock().unwrap() = None;
        std::fs::write(&s.result, "fail 6 hostapd-exited\n").unwrap();
        let naps = std::cell::Cell::new(0);
        let r = config_when_up_at(&s, &|| naps.get() >= 3, || Some(cfg(6)), &rescue, &mut || naps.set(naps.get() + 1));
        let e = r.unwrap_err();
        assert!(e.starts_with("the AP is not up on channel 6 after ") && e.ends_with("(hostapd-exited)"), "{e}");
        assert_eq!(asked.get(), 2);

        // A rescue that cannot start: said, no reply.
        *RESCUED_AT.lock().unwrap() = None;
        let broken = |_: &ApSeam| Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no sh"));
        let e = config_when_up_at(&s, &|| false, || Some(cfg(6)), &broken, &mut || {}).unwrap_err();
        assert!(e.contains("the seam's rescue did not start (no sh)"), "{e}");

        // No AP configuration at all: the caller's "no AP config readable".
        assert_eq!(config_when_up_at(&s, &|| false, || None, &no_rescue, &mut || {}), Err(String::new()));
        *RESCUED_AT.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No word from the AP layer and a hostapd it says nothing of (another backend's AP): the reply as before.
    #[test]
    fn an_ap_the_ap_layer_says_nothing_of_is_replied_to_as_before() {
        let _s = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, s) = seam("unknown");
        let r = config_when_up_at(&s, &|| false, || Some(cfg(36)), &no_rescue, &mut || {});
        let (c, note) = r.unwrap();
        assert_eq!(c, cfg(36));
        assert!(note.unwrap().contains("replying as before"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_wifi_information_is_empty_body() {
        // 0x5700 has 0 params.
        assert!(build_request_wifi_information().is_empty());
    }

    #[test]
    fn build_accessory_wifi_config_full_byte_layout() {
        let cfg = AccessoryWiFiConfig {
            ssid: "CarLink-AP".to_string(),
            passphrase: Some("secretpw".to_string()),
            security_type: Some(AccessoryWiFiSecurityType::Wpa2OrWpa3Personal),
            channel: Some(44),
        };
        let body = build_accessory_wifi_configuration_information(&cfg);

        // Expected: four groups in id order 1,2,3,4.
        // SSID (pid 1): NUL-terminated "CarLink-AP" (10+1=11 value bytes) -> group_len = 4+11 = 15.
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x00, 15, 0x00, accessory_wifi_param::WIFI_SSID as u8]);
        expected.extend_from_slice(b"CarLink-AP\0");
        // Passphrase (pid 2): "secretpw" (8+1=9) -> group_len = 13.
        expected.extend_from_slice(&[0x00, 13, 0x00, accessory_wifi_param::PASSPHRASE as u8]);
        expected.extend_from_slice(b"secretpw\0");
        // SecurityType (pid 3): u8 value 2 -> group_len = 5.
        expected.extend_from_slice(&[0x00, 5, 0x00, accessory_wifi_param::SECURITY_TYPE as u8, 2]);
        // Channel (pid 4): u8 value 44 -> group_len = 5.
        expected.extend_from_slice(&[0x00, 5, 0x00, accessory_wifi_param::CHANNEL as u8, 44]);

        assert_eq!(body, expected);
    }

    #[test]
    fn build_accessory_wifi_config_omits_optional_fields() {
        // Open network: only the required SSID (pid 1) is present.
        let cfg = AccessoryWiFiConfig {
            ssid: "Open".to_string(),
            passphrase: None,
            security_type: None,
            channel: None,
        };
        let body = build_accessory_wifi_configuration_information(&cfg);
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x00, 9, 0x00, accessory_wifi_param::WIFI_SSID as u8]);
        expected.extend_from_slice(b"Open\0");
        assert_eq!(body, expected);
    }

    #[test]
    fn accessory_wifi_config_roundtrips_through_the_group_iterator() {
        let cfg = AccessoryWiFiConfig {
            ssid: "Head-Unit".to_string(),
            passphrase: Some("pw".to_string()),
            security_type: Some(AccessoryWiFiSecurityType::Wep),
            channel: Some(6),
        };
        let body = build_accessory_wifi_configuration_information(&cfg);
        let groups: Vec<(u16, &[u8])> = TlvGroups::new(&body).collect();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].0, accessory_wifi_param::WIFI_SSID);
        assert_eq!(decode_str(groups[0].1), "Head-Unit");
        assert_eq!(groups[1].0, accessory_wifi_param::PASSPHRASE);
        assert_eq!(decode_str(groups[1].1), "pw");
        assert_eq!(groups[2].0, accessory_wifi_param::SECURITY_TYPE);
        assert_eq!(groups[2].1, &[AccessoryWiFiSecurityType::Wep as u8]);
        assert_eq!(groups[3].0, accessory_wifi_param::CHANNEL);
        assert_eq!(groups[3].1, &[6u8]);
    }

    #[test]
    fn parse_wifi_information_full() {
        // Build a device->accessory 0x5701 body by hand and parse it.
        // RequestStatus(pid 0)=Success(0), SecurityType(pid 1)=WPA2(2),
        // WiFiSSID(pid 2)="Net", WiFiPassphrase(pid 3)="pass".
        let mut body = Vec::new();
        body.extend_from_slice(&[0x00, 5, 0x00, wifi_info_param::REQUEST_STATUS as u8, 0]);
        body.extend_from_slice(&[0x00, 5, 0x00, wifi_info_param::SECURITY_TYPE as u8, 2]);
        body.extend_from_slice(&[0x00, 8, 0x00, wifi_info_param::WIFI_SSID as u8]);
        body.extend_from_slice(b"Net\0");
        body.extend_from_slice(&[0x00, 9, 0x00, wifi_info_param::WIFI_PASSPHRASE as u8]);
        body.extend_from_slice(b"pass\0");

        let info = parse_wifi_information(&body);
        assert_eq!(info.request_status, Some(WiFiRequestStatus::Success));
        assert_eq!(info.security_type, Some(DeviceWiFiSecurityType::Wpa2));
        assert_eq!(info.ssid.as_deref(), Some("Net"));
        assert_eq!(info.passphrase.as_deref(), Some("pass"));
    }

    #[test]
    fn parse_wifi_information_declined_only_status() {
        // UserDeclined: only RequestStatus present, no network info.
        let body = [0x00, 5, 0x00, wifi_info_param::REQUEST_STATUS as u8, 1];
        let info = parse_wifi_information(&body);
        assert_eq!(info.request_status, Some(WiFiRequestStatus::UserDeclined));
        assert_eq!(info.security_type, None);
        assert_eq!(info.ssid, None);
        assert_eq!(info.passphrase, None);
    }

    #[test]
    fn parse_wifi_information_ignores_unknown_param_and_survives_truncation() {
        // Unknown pid 99 group, then a valid status; then a truncated trailing group.
        let mut body = Vec::new();
        body.extend_from_slice(&[0x00, 6, 0x00, 99, 0xAB, 0xCD]);
        body.extend_from_slice(&[0x00, 5, 0x00, wifi_info_param::REQUEST_STATUS as u8, 2]);
        body.extend_from_slice(&[0x00, 20, 0x00, 2]); // group_len 20 > remaining -> stop
        let info = parse_wifi_information(&body);
        assert_eq!(
            info.request_status,
            Some(WiFiRequestStatus::NetworkInformationUnavailable)
        );
        assert_eq!(info.ssid, None);
    }

    #[test]
    fn request_accessory_wifi_configuration_is_empty() {
        assert!(is_request_accessory_wifi_configuration(&[]));
        assert!(!is_request_accessory_wifi_configuration(&[0x00]));
    }

    #[test]
    fn security_type_enums_are_distinct_tables() {
        // The two "SecurityType" enums must not be conflated: value 2 means WPA2 in 0x5701 but
        // WPA2/WPA3-Personal in 0x5703; value 0 is WEP in 0x5701 but None in 0x5703.
        assert_eq!(
            DeviceWiFiSecurityType::from_u8(0),
            Some(DeviceWiFiSecurityType::Wep)
        );
        assert_eq!(
            AccessoryWiFiSecurityType::from_u8(0),
            Some(AccessoryWiFiSecurityType::None)
        );
        assert_eq!(
            DeviceWiFiSecurityType::from_u8(3),
            Some(DeviceWiFiSecurityType::MixedWpaWpa2)
        );
        assert_eq!(AccessoryWiFiSecurityType::from_u8(3), None); // 0x5703 has no value 3
    }
}
