//! OCBM v1 wire codec — the Open CCPA Bulk Multiplexer envelope.
//!
//! The envelope itself knows nothing of CarPlay; the channels and control messages below give it
//! its meaning.
//!
//! 16-byte little-endian header + payload, carried over the `/dev/usb_accessory` bulk pipe:
//! ```text
//!   off 0  magic   u32 = 0x4F43424D ("OCBM")   resync marker
//!   off 4  length  u32                          payload byte count
//!   off 8  channel u16                          logical channel ("the type")
//!   off 10 flags   u8                           bit0 SOM, bit1 EOM, bit2 REPLAY
//!   off 11 hcheck  u8                           XOR of header bytes 0..=10
//!   off 12 seq     u32                          per-endpoint sequence (global across channels; debug only)
//!   off 16 payload [length]
//! ```
//! See ../../docs/carplay/01_OCBM_PROTOCOL.md.

pub const MAGIC: u32 = 0x4F43_424D;
pub const HDR_LEN: usize = 16;
pub const VERSION: u8 = 1;
pub const MAX_PAYLOAD: usize = 65536;

// channels
pub const CH_CTRL: u16 = 0x0000;
pub const CH_CONSOLE: u16 = 0x0002;
pub const CH_FILE: u16 = 0x0011; // host->box file push (reliable binary deploy), see FILE_* sub-frames
pub const CH_VIDEO: u16 = 0x0020; // box->host A/V: MAIN screen video. Forward-encrypted (ChaCha20-Poly1305) with seq+SEAM_MAGIC seam framing; the host decrypts + decodes (OCBM_FWD_ENC model). Box seam :9001
pub const CH_MEDIA_AUDIO: u16 = 0x0021; // box->host A/V: media audio, same forward-encrypted seam framing (box hands the per-stream key; host decrypts). Box seam :9002
pub const CH_ALT_AUDIO: u16 = 0x0022; // box->host A/V: voice-sink streams (telephony/speechRecognition/alert/default), same seam framing as media
pub const CH_METADATA: u16 = 0x0023; // box->host: session metadata (Metadata window). Seam :9004, framing [u32 BE "META"][u32 BE len][marker][payload] (v2, audit Fix #17); META_* markers below
pub const CH_ALT_VIDEO: u16 = 0x0024; // box->host: the ALT / navigation (instrument-cluster) screen stream. Same seq+SEAM_MAGIC forward-encrypted framing as CH_VIDEO; the host decodes it on a DEDICATED decoder. Box seam :9005.
// box->host: route A's tunnel to the phone's proxy (setProxyParameters), so the video the phone hands off is
// fetched over the phone's own network. Box seam :9006, framing [u32 BE "TUNL"][u32 BE len][op][id][data],
// len = 2 + data (the metadata seam's shape, op in the marker's place); TUNNEL_* ops below. The bytes are the
// host's TLS stream to the phone: ocbmd read-gates the seam on its own queue and never drops a frame. Host->box
// rides CH_INPUT as INPUT_TUNNEL. A tunnel reaches only the phone (receiver::tunnel), never the box's network:
// the retired CH_IP below was a general relay; this is not.
pub const CH_TUNNEL: u16 = 0x0025;
pub const TUNNEL_SEAM_MAGIC: [u8; 4] = *b"TUNL";

// CH_METADATA seam markers (wire values; producers declare their own local consts — iap2d does not
// link this crate). Payloads are PLAINTEXT (the box decrypts the control connection; the host is
// the trusted consumer over the app-owned USB link).
//   0x01 META_CMD     — payload = the raw binary plist of an inbound iPhone POST /command ({type, params}) — from carplayd
//   0x02 META_JSON    — payload = one JSON object {"kind":…} of iAP2 metadata (nowPlaying/routeGuidance/maneuver/callState/communications/recentCall/favorite/artworkReady) — from iap2d
//   0x03 META_ARTWORK — payload = [artwork id u8][JPEG bytes] — album art via the iAP2 File-Transfer session
//   0x04 META_CORNERMASK — payload = [u32 BE display_width_px][PNG bytes] — iOS's exact per-resolution topLeftCornerMask (docs/carplay/06_AV_PIPELINE.md); host renders the corner curve from it — from carplayd (receiver)
pub const CH_MGMT: u16 = 0x0040; // box management (the app's "CCPA" tab). Request/response, see MGMT_* below.
pub const CH_INPUT: u16 = 0x0030; // host->box: HID input (touch/buttons); ocbmd relays to carplayd -> iPhone
pub const CH_MIC: u16 = 0x0031; // host->box: mic uplink PCM (S16LE, negotiated rate/ch). ocbmd relays each
                                // payload to carplayd's mic-ingest seam; carplayd RTP-uplinks it to the iPhone
                                // on the active type-100 `input=true` MainAudio SETUP (Siri/telephony).
pub const CH_LOG: u16 = 0x0042; // box->host ONLY: the box's universal log (/tmp/box.log), streamed live.
                                // Payload = one or more back-to-back entries, each
                                // [source u8][flags u8][seq u16 LE][unix_ms u64 LE][len u16 LE][text len B]
                                // (see `encode_log_entry`). Off by default; the host arms it with CT_LOG_CTL.

// Retired numbers (OCBM 1.0.5, the CarPlay-only cleanup). Reserved: never reuse one, because an older
// Carlink, the box's older builds and Carlink's protocol checker would read it the old way. Kept here as a
// table, not as constants, so a client that still defines one sees a gap, not a clash.
//
//   channels   CH_MFI 0x0001 (the host MFi relay; the chip's only users are the box's own daemons),
//              CH_IP 0x0010 (the userspace TCP/UDP relay), CH_ETH 0x0012 (the raw ncm0 bridge),
//              CH_ECHO 0x00FF and CH_DISCARD 0x0FFF (the throughput benches),
//              CH_RTSP 0x0041 (the app-driven SETUP relay; its RS_* ops 0x01..=0x05 inside the "RTSP" seam)
//   control    CT_SRC 0x04 (the downlink flood), CT_ETH_START 0x06 and CT_ETH_STOP 0x07
//   caps       CAP_ECHO 0x0000_0002, CAP_MFI 0x0000_0004, CAP_IP 0x0000_0008, CAP_ETH 0x0000_0020
//   CH_IP      IP_OPEN 0x01, IP_DATA 0x02, IP_CLOSE 0x03, IP_OPEN_UDP 0x04
//   PM_*       PM_WIRED_AA 0x03 (aa-bridge), PM_WIRELESS_AA 0x04 (wireless Android Auto)
//   LOG_SRC_*  LOG_SRC_AA_BRIDGE 4 (/tmp/aa-bridge.log)
//   audio seam SEAM_PKT_PLAIN marker 0x03 (btd's SCO call audio), SEAM_FORMAT codec 4 (mSBC); CT_UPLINK
//              codec 4 (mSBC)

// flags
pub const F_SOM: u8 = 0x01;
pub const F_EOM: u8 = 0x02;
/// Set by the box on a state-mirror frame emitted because the receiver had no prior value for it
/// (a fresh `CT_SUBSCRIBE`, or the first read after an `ocbmd` restart) rather than because the
/// value changed. Lets a host tell "this is news" from "this is what you already knew": a mirror
/// file that is never cleared otherwise replays as a live event. Purely advisory — every existing
/// receiver on both ends ignores unknown flag bits, so the two sides may adopt it independently.
pub const F_REPLAY: u8 = 0x04;
/// Set by the box on the FIRST frame it forwards from a newly accepted local A/V seam connection
/// (`:9001`–`:9005`). A re-SETUP reconnects the seam, and ocbmd replaces the previous producer without
/// draining it, so the host's byte-stream reassembly for that channel may hold a partial message from
/// the old producer; this bit tells the host to drop that remainder and start the new producer's bytes
/// at a message boundary. Connection-lifecycle knowledge ocbmd already has — the seam payload itself
/// is still forwarded untouched. Advisory like [`F_REPLAY`]: unknown bits are ignored on both ends.
pub const F_NEW_SOURCE: u8 = 0x08;

// CTRL message types (first payload byte on CH_CTRL)
pub const CT_HELLO: u8 = 0x01; // host->box [CT_HELLO][ver][instance u32 LE] — the trailing 4 bytes are the
                               // HOST INSTANCE NONCE: a value fixed for the lifetime of one host session
                               // object and re-sent on every reattach it makes. 0 = "not supplied" (older
                               // hosts), which the box treats exactly as it always did.
                               //
                               // It exists because nothing else on the wire distinguishes one host PROCESS
                               // from another. A host killed without CT_STOP leaves the box `present`, and a
                               // relaunch inside the heartbeat grace keeps `last_hb` fresh from the NEW
                               // process — so the box sees an unbroken host, never re-arms projection, and
                               // the session survives with no A/V (carplayd is only spawned on the
                               // GONE->PRESENT edge of /tmp/host_present). Comparing nonces separates that
                               // from a genuine reattach by the SAME host, which can still warm-reuse.
pub const CT_HELLO_ACK: u8 = 0x02;
pub const CT_MODE_SELECT: u8 = 0x03;
pub const CT_SETTIME: u8 = 0x05; // [CT_SETTIME][u64 unix_seconds LE] -> box sets its clock (no RTC battery)

// Session-control (docs/carplay/02_SESSION_LIFECYCLE.md lifecycle): the host app is the session's reason to exist. It SUBSCRIBEs
// (announces a live receiver + pushes its ephemeral YAML config), HEARTBEATs to prove liveness, and
// STOPs on clean exit. The box tracks presence and emits SESSION_EVENT on transitions; a heartbeat
// watchdog declares the host gone if beats stop (crash / stall the transport can't otherwise see).
pub const CT_SUBSCRIBE: u8 = 0x10; // host->box [CT_SUBSCRIBE][yaml config bytes...] -> receiver active
pub const CT_STOP: u8 = 0x11; // host->box [CT_STOP] -> receiver stopping (clean)
pub const CT_HEARTBEAT: u8 = 0x12; // host->box [CT_HEARTBEAT] -> liveness ping (send ~1/s)
pub const CT_SESSION_EVENT: u8 = 0x13; // box->host [CT_SESSION_EVENT][SEV_*] -> presence transition
pub const CT_UPLINK: u8 = 0x14; // box->host [CT_UPLINK][state u8][rate u32 LE][ch u8][codec u8] -> mic-uplink
                                // gate. state 1=on (iPhone opened a type-100 input SETUP; app starts
                                // capturing at rate/ch), 0=off (TEARDOWN; app stops).
                                // Mirrors the receiver's `uplink on <rate> <ch> [codec]` / `uplink off`
                                // back-channel across OCBM to the host app.
                                // `codec`: 0 = PCM S16LE, the only value the box sends (4, mSBC, is
                                // retired: see the table at the top).
                                // The ON payload is 8 bytes; the OFF payload stays the pre-2026-09-04
                                // 7-byte all-zero form byte-identically (state 0 has no format to carry, and
                                // an OFF is the one edge an older host must never mis-parse). Hosts parse ON
                                // with `len >= 7` and read the codec only when `len >= 8`, defaulting to 0.
pub const CT_PAIRING_CODE: u8 = 0x15; // box->host [CT_PAIRING_CODE][6 ascii digits | empty] -> the wireless
                                      // SSP Numeric-Comparison code to DISPLAY for the user to match against
                                      // the iPhone. Non-empty = show it; empty payload = clear/hide (pairing
                                      // done or Just-Works). ocbmd mirrors the ssp_agent's /tmp/pairing_code flag.
pub const CT_PAIR_CONFIRM: u8 = 0x1C; // host->box [CT_PAIR_CONFIRM][accept u8: 1 = pair, 0 = cancel] -> the
                                      // USER'S answer to the CT_PAIRING_CODE prompt. Bluetooth SSP Numeric
                                      // Comparison requires a real yes/no on BOTH devices, so the box now
                                      // WAITS for this instead of auto-accepting: ocbmd forwards it to the
                                      // wireless daemon's control port as {"cmd":"pair_answer","accept":…}
                                      // and the ssp_agent replies USER_CONFIRM_REPLY (accept) or
                                      // USER_CONFIRM_NEG_REPLY (cancel). Any byte != 0 reads as accept.
                                      // Unsolicited (no code on screen) is ignored, and the box gives up
                                      // after 55 s — inside the 60 s pairing_aware_connect hold.
pub const CT_PHONE_IDENT: u8 = 0x18; // box->host [CT_PHONE_IDENT][utf8 JSON] -> who the connected phone IS.
                                     // {"name","deviceID","model","osName","osVersion"} lifted verbatim from the
                                     // phone's own AirPlay phase-1 SETUP plist (kAirPlayKey_Name and friends,
                                     // AirPlayReceiverServer.c:3213). `name` is what the user typed in Settings ->
                                     // General -> About -> Name; `deviceID` is the BR/EDR MAC, so it MATCHES an
                                     // entry in MGMT_INFO's bonded list and is the only thing that says WHICH
                                     // bonded phone is the live one. Empty payload = no identity yet / cleared.
pub const CT_BT_PHASE: u8 = 0x17; // box->host [CT_BT_PHASE][BTP_*] -> Bluetooth/iAP2 handshake
                                  // progress. The host is NOT in the BT loop (the box owns the
                                  // radio) and SEV_PHONE_* refer to the box's own USB bus, so
                                  // without this a host app has NO signal for the entire BT phase
                                  // and can only poll /tmp/wl.log over a debug console. Mirrored
                                  // from /tmp/bt_phase on change, same discipline as
                                  // CT_PAIRING_CODE. Advisory/monotonic-ish: a host must treat an
                                  // unknown value as "progress" and never gate on ordering.
pub const BTP_IDLE: u8 = 0x00; // no BT session in progress
pub const BTP_LINK_UP: u8 = 0x01; // RFCOMM/iAP2 link established (SYN-ACK)
pub const BTP_AUTHENTICATING: u8 = 0x02; // MFi cert/challenge exchange under way (0xAA01/0xAA03)
pub const BTP_AUTHENTICATED: u8 = 0x03; // 0xAA05 AuthenticationSucceeded
pub const BTP_IDENTIFYING: u8 = 0x04; // 0x1D01 IdentificationInformation sent
pub const BTP_IDENTIFIED: u8 = 0x05; // 0x1D02 accepted — the phone has the accessory
pub const BTP_WIFI_HANDOFF: u8 = 0x06; // 0x5703 sent: the phone now has the hotspot credentials
pub const BTP_PAIR_REJECTED: u8 = 0x07; // phone rejected N re-pair confirmations without a NEW_LINK_KEY —
                                         // stored key no longer matches; app should tell the user to
                                         // re-pair on the iPhone or forget the box (ssp_agent.rs)
pub const BTP_BOND_LOST: u8 = 0x08; // a bonded phone most likely forgot the pairing: it refused the stored
                                    // link key (AUTH_FAILED 0x05/0x06), or answered and reset the link on 3+
                                    // reconnect pages in a row. The app may ask the driver to forget the
                                    // adapter on the iPhone and pair again (btd; 5 Nov bench)
pub const CT_RADIO: u8 = 0x16; // host->box [CT_RADIO][0=radios off now | 1=radios on if cfg allows]
                               // (docs/carplay/04_CAPABILITIES_AND_CONFIG.md radio gating: mid-session kill switch; radios-on is otherwise
                               // implied by SUBSCRIBE + config push, and app loss powers radios off)
pub const CT_PROJ_MODE: u8 = 0x19; // box->host [CT_PROJ_MODE][PM_*] -> WHICH projection transport owns the
                                   // box right now. Mirrors the box's single-owner arbitration flag
                                   // `/tmp/projection_owner`, which session_supervisor claims.
                                   // Emitted on change and re-emitted to every fresh
                                   // SUBSCRIBE, same discipline as CT_BT_PHASE. Advisory: an unknown value
                                   // means "some transport owns the box" — never gate on ordering.
pub const CT_BOX_HEALTH: u8 = 0x1A; // box->host [CT_BOX_HEALTH][flags u8] -> the box's own readiness, as
                                    // a bitmask of BH_*. Emitted on CHANGE and re-emitted to every fresh
                                    // SUBSCRIBE, same discipline as CT_BT_PHASE and CT_PROJ_MODE.
                                    //
                                    // It exists because until now the ONLY way a host could learn anything
                                    // about the box's health was to ASK — MGMT_GET_INFO, a JSON snapshot
                                    // returned on request and nothing else. In practice hosts asked once at
                                    // bring-up and never again, so a box whose hci went down, or whose
                                    // btd died mid-session, looked exactly like a healthy one.
                                    // A host cannot decide "am I green AND is the box green" against a
                                    // snapshot it took minutes ago.
                                    //
                                    // Deliberately a bitmask, not JSON: this is on a change-triggered path
                                    // that may fire during a live A/V session, and the point is that it is
                                    // cheap enough to never think twice about. MGMT_INFO remains the place
                                    // to go for detail (identity, bonded list, free space).
                                    //
                                    // Advisory, like its siblings: an unknown bit means "something the host
                                    // does not model", never a reason to refuse a session.
pub const BH_HCI_PRESENT: u8 = 0x01; // hci0 exists AND is UP (HCI_UP in /sys/class/bluetooth/hci0/flags).
                                     // CORRECTED 2026-08-29: this used to test only that the sysfs node
                                     // EXISTED, which survives `hciconfig hci0 down` (wireless_down leaves
                                     // the module attached on purpose), so a mid-session hci-down could not
                                     // clear it. It now reflects the radio's actual power state.
                                     // A CLEAR bit still covers the most important case: no controller
                                     // registered at all, which is what a missing hci_uart module produces
                                     // — no hci0 is ever created while every layer above still reports
                                     // success (docs/ops/06_CORRECTIONS_LEDGER.md R-20W-5). Read this bit FIRST when BT
                                     // "does nothing".
pub const BH_SSP: u8 = 0x02; // Secure Simple Pairing enabled on hci0
pub const BH_IAP2D: u8 = 0x04; // iap2d running (wired CarPlay identify path)
pub const BH_AIRPLAYD: u8 = 0x08; // carplayd running
pub const BH_CARPLAY_WIRELESS: u8 = 0x10; // btd running (BT + AP bring-up supervisor)
pub const BH_WLAN_AP: u8 = 0x20; // hostapd running — the box is raising its own AP
pub const BH_ROOTFS_OK: u8 = 0x40; // rootfs has headroom; clear means the box is close to full and may
                                   // fail to write logs, configs or the ephemeral session YAML
pub const BH_PAIR_WINDOW: u8 = 0x80; // the Bluetooth pairing window is open (MGMT_PAIR_WINDOW): the box is
                                     // discoverable and takes new bonds. Security plan 2026-10-21 §3.

pub const CT_LOG_CTL: u8 = 0x1B; // host->box [CT_LOG_CTL][enabled u8][cap_kb u16 LE] -> arm/disarm the
                                 // box->host CH_LOG stream. `cap_kb` 0 means the built-in default
                                 // (LOG_CAP_DEFAULT_KB). DEFAULT IS OFF, and it resets to off on
                                 // CT_STOP / host-gone like every other per-session state.
                                 //
                                 // Enabling streams /tmp/box.log from OFFSET 0 — the file is capped
                                 // small by construction, so that IS the backfill (everything since
                                 // boot) — and then follows EOF. There is no separate "dump" opcode.

// CH_LOG entry `source` ids. There is one STAGED log and N TAIL-ONLY ones, and the split is not a
// style choice: `session_supervisor.sh` and `projection_up.sh` PARSE the per-daemon logs as IPC
// (`grep -q Identified`, `tail -1` stall checks, the `bound_logs` reap list), so those files must
// keep their own identity and lifecycle. The box therefore cannot funnel everything into one file.
//
//   0        /tmp/box.log — STAGED: the box owns it, streams it, and ftruncates it at the cap.
//   1..=254  per-daemon logs — TAIL-ONLY: streamed from offset 0 on enable, followed at EOF, and
//            NEVER truncated by the tailer. The supervisor owns them; a shrink or a replacement
//            just restarts that source at offset 0, and an absent one is polled for.
//   255      the tailer itself.
/// Entry `source`: a line read from the box's universal log, `/tmp/box.log` (staged; rotated at cap).
pub const LOG_SRC_BOX: u8 = 0;
pub const LOG_SRC_AIRPLAYD: u8 = 1; // /tmp/carplayd.log (wired session)
pub const LOG_SRC_AIRPLAYD_WL: u8 = 2; // /tmp/carplayd_wl.log (wireless session — a DIFFERENT file)
pub const LOG_SRC_IAP2D: u8 = 3; // /tmp/iap2d.log
pub const LOG_SRC_RX_CONNECT: u8 = 5; // RETIRED 2026-09-08 — rx-connect merged into carplayd
                                      // (its output is now /tmp/carplayd.log, LOG_SRC_AIRPLAYD).
                                      // The id stays reserved: wire ids are never reused.
pub const LOG_SRC_BT: u8 = 6; // /tmp/bt.log (per-attempt BT bring-up status)
pub const LOG_SRC_RADIO_AP_DHCP: u8 = 7; // /tmp/radio_ap_dhcp.log
pub const LOG_SRC_RADIO_BT_ATTACH: u8 = 8; // /tmp/radio_bt_attach.log
pub const LOG_SRC_RX_CONNECT_WL: u8 = 9; // RETIRED 2026-09-08 — see LOG_SRC_RX_CONNECT; wireless
                                         // the supervisor keeps a separate wireless connect log for
                                         // the same reason carplayd_wl is separate from carplayd,
                                         // and merging them would make a wired and a wireless
                                         // session's lines indistinguishable to the host.
pub const LOG_SRC_CARPLAY_WIRELESS: u8 = 10; // /tmp/wl.log (btd stdout)
/// Entry `source`: generated by the tailer itself (rotation / restart / drop reports), not read
/// from any file. A drop report carries the id of the source whose lines were lost, not this one.
pub const LOG_SRC_INTERNAL: u8 = 255;

/// Label for a `source` id, so a host can tag a line without hardcoding the box's paths. Unknown
/// ids render as `"?"` — a newer box may follow sources this build has never heard of, and that is
/// a display concern, never a reason to drop the entry.
pub fn log_source_name(id: u8) -> &'static str {
    match id {
        LOG_SRC_BOX => "box",
        // PINNED host-facing strings: the macOS app tags box log lines `[box/airplayd]`
        // (BoxLogWindow.swift:170). The daemon was renamed airplayd -> carplayd on
        // 2026-09-08; these display names stay until the app changes with them.
        LOG_SRC_AIRPLAYD => "airplayd",
        LOG_SRC_AIRPLAYD_WL => "airplayd-wl",
        LOG_SRC_IAP2D => "iap2d",
        LOG_SRC_RX_CONNECT => "rx-connect",
        LOG_SRC_BT => "bt",
        LOG_SRC_RADIO_AP_DHCP => "radio_ap_dhcp",
        LOG_SRC_RADIO_BT_ATTACH => "radio_bt_attach",
        LOG_SRC_RX_CONNECT_WL => "rx-connect_wl",
        LOG_SRC_CARPLAY_WIRELESS => "wl",
        LOG_SRC_INTERNAL => "internal",
        _ => "?",
    }
}
/// Entry `flags` bit0: this entry is a DROP REPORT, not a line — `len` is 4 and `text` is a u32 LE
/// count of lines lost to the box's queue cap since the previous report. It is prepended to the next
/// frame so a host can render the gap instead of silently believing it saw everything.
pub const LOG_F_DROPPED: u8 = 0x01;
/// Entry `flags` bit1: the source line was longer than [`LOG_MAX_LINE`] and `text` is its prefix.
pub const LOG_F_TRUNCATED: u8 = 0x02;
/// Entry `flags` bit2: this entry was REPLAYED from the box's existing `box.log` content at
/// enable time (CT_LOG_CTL / SUBSCRIBE backfill), not tailed live. Without it a host cannot tell the
/// day's history from what just happened — the same line re-arrives on every reconnect with a fresh
/// stamp. Advisory; hosts that ignore it see exactly the pre-flag behaviour.
pub const LOG_F_BACKFILL: u8 = 0x04;
/// Longest line body carried in one entry; longer lines are clipped and marked [`LOG_F_TRUNCATED`].
pub const LOG_MAX_LINE: usize = 1024;
/// Entries are packed back-to-back into one CH_LOG frame up to this payload size, then flushed.
pub const LOG_MAX_FRAME: usize = 4096;
/// Default `/tmp/box.log` cap when `CT_LOG_CTL` sends `cap_kb == 0`. /tmp is tmpfs — a bounded
/// STAGING area, not storage — so the box rotates the file rather than letting it eat RAM.
pub const LOG_CAP_DEFAULT_KB: u16 = 256;
/// Fixed header size of one CH_LOG entry: source, flags, seq, unix_ms, len.
pub const LOG_ENTRY_HDR: usize = 14;

pub const PM_NONE: u8 = 0x00; // idle — no projection session; a phone may claim the box
pub const PM_WIRED_CP: u8 = 0x01; // wired CarPlay (projection_up -> iap2d + carplayd)
pub const PM_WIRELESS_CP: u8 = 0x02; // wireless CarPlay (btd: BT + WiFi AP)

pub const SEV_HOST_PRESENT: u8 = 0x01; // subscribed + heartbeat-alive
pub const SEV_HOST_GONE: u8 = 0x02; // STOP, or heartbeat watchdog expired
                                    // Phone presence on the box's phone-facing bus (2026-07-12): the supervisor gates projection on the
                                    // iPhone actually being on the bus and publishes /tmp/phone_present; ocbmd mirrors transitions to the
                                    // host so the app can show a TRUTHFUL "waiting for phone" immediately (not a 20 s no-A/V watchdog).
pub const SEV_PHONE_PRESENT: u8 = 0x03; // iPhone (05ac) on the adapter bus
pub const SEV_PHONE_ABSENT: u8 = 0x04; // no iPhone on the adapter bus — plug one in

// CH_MGMT sub-messages (the app's "CCPA" tab). First payload byte = verb. Host->box requests are the
// low range; box->host responses are the 0x8x range.
//   Host->box:
pub const MGMT_GET_INFO: u8 = 0x01; // [MGMT_GET_INFO] -> box replies MGMT_INFO with a JSON snapshot
pub const MGMT_REBOOT: u8 = 0x02; // [MGMT_REBOOT] -> box ACKs then reboots (fork+delay so the ack flushes)
pub const MGMT_FORGET_ALL: u8 = 0x03; // [MGMT_FORGET_ALL] -> clear all BR/EDR bonds + restart wireless
pub const MGMT_FORGET_DEVICE: u8 = 0x04; // [MGMT_FORGET_DEVICE][ascii MAC "AA:BB:.."] -> drop that one bond
pub const MGMT_RESTART_WIRELESS: u8 = 0x05; // [MGMT_RESTART_WIRELESS] -> bounce btd (re-advertise)
/// [MGMT_ENTER_NCM] -> box ACKs, arms the persistent `/script/ncm_only` flag (and drops any pending
/// first-boot trial dead-man), then reboots into NCM maintenance mode (ssh/telnet over USB-NCM; no
/// OCBM). Sticky by design: whoever asked for NCM works on the box over ssh and returns it with
/// `rm /script/ncm_only; reboot` — exactly what `tools/ocbm_install.sh revert` typed over the console.
pub const MGMT_ENTER_NCM: u8 = 0x06;
/// [MGMT_SET_POLICY][utf8 JSON `{"autoConnect":bool,"order":["AA:BB:CC:DD:EE:FF",..]}`] -> the box
/// relays it to btd's control port as `{"cmd":"policy",..}`: the order btd pages bonded phones in
/// when it reconnects, and whether it reconnects at all. btd validates and persists it
/// (`projection_policy.json` beside the link keys). MGMT_ACK status 0 = btd answered ok.
pub const MGMT_SET_POLICY: u8 = 0x07;
/// [MGMT_CONNECT_DEVICE][ascii MAC "AA:BB:.." or empty] -> btd `{"cmd":"connect"}`: page that bonded
/// phone now (empty = first-to-connect). Never preempts a running session (btd refuses to page
/// while one is live).
pub const MGMT_CONNECT_DEVICE: u8 = 0x08;
/// [MGMT_PAIR_WINDOW][seconds u16 LE] -> open the Bluetooth pairing window for that long (the box
/// clamps to 1..300); 0 closes it. Outside the window the box is not discoverable, refuses new bonds,
/// and hands Wi-Fi configuration (iAP2 0x5703) only to bonded phones. MGMT_ACK status 0 = done.
/// Security plan 2026-10-21 §3 (enigy/ocbm docs/ops/SECURITY_PLAN_2026-10-21.md).
pub const MGMT_PAIR_WINDOW: u8 = 0x09;
/// [MGMT_INSTALL_CONFIRM] -> the one-file install's trial (`/script/ocbm_mode` = `trial`) becomes
/// `confirmed`: an app that offers the way back (MGMT_GO_STOCK) has seen this box. When that session
/// ends, or at the next start if the power was cut first, the box removes the Carlinkit stack and the
/// mode becomes `final` (ccpa/installer/ocbm_finish.sh). Send it only from an app that shows the user
/// the way back for the rest of the session. MGMT_ACK status 0 = confirmed (or was already
/// `confirmed`/`final`); 1 = no one-file install on this box.
pub const MGMT_INSTALL_CONFIRM: u8 = 0x0A;
/// [MGMT_GO_STOCK] -> while stock is still on the box (`trial` or `confirmed`) the box ACKs status 0,
/// then goes back to stock Carlinkit firmware (ccpa/installer/ocbm_revert.sh) and restarts. Status 1 =
/// nothing to go back to (`final`, or no one-file install).
pub const MGMT_GO_STOCK: u8 = 0x0B;
/// [MGMT_UPDATE][ascii lower-case hex SHA-256 of /tmp/ocbm-update.tgz, 64 bytes] -> update OCBM from
/// the package the host pushed there over CH_FILE (tools/make_ocbm_update.sh). The box checks the
/// package's SHA-256, then starts ccpa/installer/ocbm_update.sh and ACKs status 0: the script checks
/// the package and the adapter (each refusal changes nothing), places the update and restarts into its
/// trial, which keeps it on a passing self-test and puts the old version back otherwise. Status 1 = no
/// such package, a different SHA-256, or a box without the update script. Progress and the outcome are
/// MGMT_INFO's "update" (`none`, `installing`, `trial`, `committed`, `rolled_back`, `refused`) and
/// "update_result" (one line, with the reason). Only on a box with CAP_UPDATE.
pub const MGMT_UPDATE: u8 = 0x0C;
/// [MGMT_SWITCH_DEVICE][ascii MAC "AA:BB:.."] -> btd `{"cmd":"switch"}`: make that bonded phone the
/// projecting one, the device screen's Connect while another phone projects (owner 2026-11-01). With
/// ANOTHER phone's wireless session live, btd ends it through the go-quiet teardown an arbiter preempt
/// takes, pages the named phone, and for 45 s (btd `control::SWITCH_HOLD`) refuses every other phone,
/// so the one just dropped cannot re-dial in first. Idle, or already that phone's session, it is
/// MGMT_CONNECT_DEVICE. Never ends a wired session: btd has none live then. MGMT_ACK status 1 = not a
/// MAC, not bonded, or btd unreachable. Only on a box with CAP_PHONE_SWITCH.
pub const MGMT_SWITCH_DEVICE: u8 = 0x0D;
/// [MGMT_WIFI_LINK][ver 1][link key 32 B][ssid_len u8][ssid][psk_len u8][psk] -> set up the Wi-Fi link (OCBW v1,
/// crate `ocbm-link`; ocbmd `src/wifi.rs`) in the hotspot mode: the box keeps the key and the phone hotspot's name and
/// WPA key in `/etc/ocbm/wifi_link` (0600), joins that hotspot on its station interface, and listens on it. `psk` =
/// the hotspot's WPA key as 64 hex digits (PBKDF2-SHA1(passphrase, ssid, 4096, 32), worked out on the head unit so the
/// passphrase never reaches the box), or the passphrase itself (8..=63 printable ASCII, no `"`), or empty for an
/// open network. An empty ssid (with an empty psk) keeps the key only: the listener runs on a station interface
/// that already has an address, no hotspot is joined. [MGMT_WIFI_LINK] with no body removes the link. MGMT_ACK
/// status 0 = stored ([MGMT_ACK][0x0E][0], no more); the box then applies it about half a second later, beside the
/// session that asked: a USB session carries on, a Wi-Fi session's link is closed when the key, the hotspot or the
/// mode changed (or the link was removed), and its host reconnects. Status 1 = malformed, not storable, or the file
/// could not be written: nothing changed. (Retired on 27 Nov 2026, when a round-2 box answered a v1 with status 2,
/// and restored on 28 Nov: status 2 is no longer sent.)
/// Version 2 (Wi-Fi link plan, ADDENDUM 24: mode `ap`, the head unit joins the adapter's own AP; no hotspot, no
/// station): [MGMT_WIFI_LINK][ver 2][link key 32 B][band u8], 35 B exactly, band 0x02 = 2.4 GHz, 0x05 = 5 GHz. Its
/// MGMT_ACK status 0 carries the AP the head unit joins: [MGMT_ACK][0x0E][0][ssid_len u8][ssid][pass_len u8][pass]
/// (the AP's name and WPA2 passphrase; never in MGMT_INFO). A changed band or mode (a first set-up too) restarts the
/// AP on the band; a changed key, band or mode closes a Wi-Fi session's link. A band changed while a mode-ap link
/// exists is on trial (27 Nov 2026): unless a Wi-Fi host completes the OCBW handshake on the new band within 180 s of
/// the change's apply (or of the box's next start, which gives it the whole time again), the box goes back to the band
/// before by itself; MGMT_INFO's `wifi_link` says `"band_pending":true` meanwhile. A mode change (from the hotspot
/// mode) is no band change: no trial. Status 1 also when the AP is not nameable yet (try again in a moment).
/// Only on a box with CAP_WIFI_LINK.
pub const MGMT_WIFI_LINK: u8 = 0x0E;
/// [MGMT_WIFI_SCAN][kind u8: WIFI_SCAN_LAST | WIFI_SCAN_FRESH | WIFI_SCAN_FORCE] -> the networks the adapter's station
/// hears, for the hotspot mode's set-up (the owner, 30 Nov 2026). Answered at once with
/// [MGMT_ACK][0x0F][status WIFI_SCAN_*][age u16 LE][count u8] and `count` (at most WIFI_SCAN_MAX) entries of
/// [name_len 1..32][name][freq u16 LE MHz][signal i8 dBm][security WIFI_SEC_*][flags WIFI_NET_*]: one per name, hidden
/// networks left out, the strongest first; `age` = seconds since the oldest entry was heard, 0xFFFF with no list.
/// LAST never scans; FRESH starts a scan of every channel and answers WIFI_SCAN_SCANNING, its outcome then read with
/// LAST. FORCE is FRESH, except where FRESH ends in WIFI_SCAN_BUSY_AP (the CarPlay AP on the station's interface, with
/// no link, the key alone, or a link set up while it ran): there it restarts CarPlay around the scan (the owner's
/// "Option B", 30 Nov 2026; never in a call); and a CarPlay start's quiet does not hold it (1 Dec 2026).
/// Only on a box with CAP_WIFI_SCAN, never on a set-up link. docs/carplay/01_OCBM_PROTOCOL.md, "MGMT_WIFI_SCAN".
pub const MGMT_WIFI_SCAN: u8 = 0x0F;
pub const WIFI_SCAN_LAST: u8 = 0x00;
pub const WIFI_SCAN_FRESH: u8 = 0x01;
pub const WIFI_SCAN_FORCE: u8 = 0x02;
pub const WIFI_SCAN_OK: u8 = 0;
pub const WIFI_SCAN_BUSY: u8 = 1;
pub const WIFI_SCAN_FAILED: u8 = 2;
pub const WIFI_SCAN_NO_RADIO: u8 = 3;
pub const WIFI_SCAN_SCANNING: u8 = 4;
pub const WIFI_SCAN_BUSY_AP: u8 = 5; // refused only for the CarPlay AP on the station's interface: FORCE would scan
pub const WIFI_SCAN_MAX: usize = 32;
pub const WIFI_SEC_OPEN: u8 = 0;
pub const WIFI_SEC_PSK: u8 = 1; // WPA2-PSK, and the WPA/WPA2 and WPA2/WPA3 mixed modes: what the station joins
pub const WIFI_SEC_OTHER: u8 = 2; // WPA3-only, 802.1X, WEP, OWE: what it cannot
pub const WIFI_NET_STORED: u8 = 0x01; // the hotspot the link holds
pub const WIFI_NET_24: u8 = 0x02; // heard on 2.4 GHz
pub const WIFI_NET_5: u8 = 0x04; // heard on 5 GHz
                                            //   Box->host:
pub const MGMT_INFO: u8 = 0x81; // [MGMT_INFO][utf8 JSON] — identity + health + bonded-device snapshot
pub const MGMT_ACK: u8 = 0x82; // [MGMT_ACK][verb u8][status u8] — 0 ok / 1 error, echoing the request verb

// modes
pub const MODE_PROJECTION: u8 = 0x00;
pub const MODE_CONSOLE: u8 = 0x01;

// capability bits
pub const CAP_CONSOLE: u32 = 0x0000_0001;
pub const CAP_FILE: u32 = 0x0000_0010;
pub const CAP_PHONE_POLICY: u32 = 0x0000_0040; // box takes MGMT_SET_POLICY / MGMT_CONNECT_DEVICE
pub const CAP_PAIR_WINDOW: u32 = 0x0000_0080; // box takes MGMT_PAIR_WINDOW and gates pairing behind it
pub const CAP_INSTALL: u32 = 0x0000_0100; // box takes MGMT_INSTALL_CONFIRM / MGMT_GO_STOCK and reports "install" in MGMT_INFO
pub const CAP_UPDATE: u32 = 0x0000_0200; // box takes MGMT_UPDATE and reports "update" in MGMT_INFO
pub const CAP_PHONE_SWITCH: u32 = 0x0000_0400; // box takes MGMT_SWITCH_DEVICE: Connect may end another phone's wireless session
pub const CAP_WIFI_LINK: u32 = 0x0000_0800; // box takes MGMT_WIFI_LINK and reports "wifi_link" in MGMT_INFO
pub const CAP_WIFI_SCAN: u32 = 0x0000_1000; // box takes MGMT_WIFI_SCAN: the networks its station hears

// OCBM_CH_FILE sub-frame types. Host pushes one file at a time to the box so binary
// deploys ride the reliable accessory pipe instead of corruption-prone base64-over-UART.
// Payload = [type u8][...]. The box streams to a "<path>.ocbm.part" temp, verifies the
// end-to-end CRC-32 on close, fchmod()s to the requested mode, then atomically renames
// into place — so a failed transfer never leaves a half-written (or non-exec) binary.
pub const FILE_OPEN: u8 = 0x01; // [FILE_OPEN][mode u32 LE][path bytes] -> box creates <path>.ocbm.part
pub const FILE_DATA: u8 = 0x02; // [FILE_DATA][chunk bytes]            -> box appends to the open temp
pub const FILE_CLOSE: u8 = 0x03; // [FILE_CLOSE][crc32 u32 LE][size u32 LE] -> box verifies, chmods, renames
pub const FILE_ACK: u8 = 0x04; // [FILE_ACK][status u8][crc32 u32 LE][size u32 LE]  box->host
                               // PULL (box->host retrieval, the mirror of push): host sends [FILE_PULL][path bytes]; the box streams
                               // the file back as FILE_DATA sub-frames (box->host direction, same 0x02 opcode) and terminates with a
                               // FILE_ACK carrying (FILE_OK, crc32, size) — the host reassembles and verifies the end-to-end CRC-32.
                               // On a bad path / open failure the box replies with a single FILE_ACK(FILE_ERR_OPEN|FILE_ERR_NOFILE).
pub const FILE_PULL: u8 = 0x05; // [FILE_PULL][path bytes] -> box streams <path> back (FILE_DATA…, then FILE_ACK)
                                // FILE_ACK status: 0 ok · 1 open failed · 2 crc/size mismatch · 3 no open file · 4 write/read/rename failed
pub const FILE_OK: u8 = 0;
pub const FILE_ERR_OPEN: u8 = 1;
pub const FILE_ERR_VERIFY: u8 = 2;
pub const FILE_ERR_NOFILE: u8 = 3;
pub const FILE_ERR_WRITE: u8 = 4;

// OCBM_CH_INPUT sub-frame types (task #20). Payload = [type u8][...]. Coordinates are NORMALIZED
// (u16 LE, 0..=65535 across the display); carplayd scales them to absolute HID coords using the SAME
// resolution it advertised in /info (task #5), so the box stays the single resolution authority.
pub const INPUT_TOUCH: u8 = 0x01; // [INPUT_TOUCH][phase u8][nx u16 LE][ny u16 LE][finger u8]
pub const INPUT_KEYFRAME: u8 = 0x02; // [INPUT_KEYFRAME] -> host asks the box to request an iOS keyframe (task #33)
pub const INPUT_KEYFRAME_ALT: u8 = 0x06; // [INPUT_KEYFRAME_ALT] -> host asks the box to force a keyframe on the
                                     // ALT/cluster stream (VideoStream.Alt1) SPECIFICALLY. A bare INPUT_KEYFRAME only re-IDRs the main
                                     // console (events::send_force_key_frame_stream(None)), so after a cluster view switch (Nav Card/Map/
                                     // Nav App requestUI) the nav feed gaps and stays frozen without addressing its own stream uuid.
                                     // Command/key surface (task #35): the host's media keys + Home/Siri ride CH_INPUT too, so ocbmd's
                                     // opaque relay to carplayd needs no change. Media buttons are HID device uid 2 (the advertised
                                     // "CarLink Media Buttons" Consumer-Control device, uid 2); its 1-byte report is an ARRAY INDEX into
                                     // the descriptor's usage list, and carplayd completes the tap (press index, then release 0). Home /
                                     // Back / D-pad ride a SEPARATE uid-3 D-Pad HID device (Apple's HIDDPadCreateDescriptor), gated behind
                                     // CARPLAY_DPAD and driven by INPUT_NAV — advertising it once broke session reconnect in the sibling
                                     // carplayd project (info.rs INCIDENT 2026-07-06), so it is flag-gated. Siri is an AirPlay `/command`
                                     // (requestSiri), dispatched box-side because only the box owns the encrypted event channel.
pub const INPUT_MEDIA_BTN: u8 = 0x03; // [INPUT_MEDIA_BTN][index u8] -> box taps media-buttons HID uid 2 (press+release)
pub const INPUT_COMMAND: u8 = 0x04; // [INPUT_COMMAND][cmd u8] -> box sends the mapped /command (CMD_*)
pub const INPUT_NAV: u8 = 0x05; // [INPUT_NAV][nav u8] -> box taps the D-Pad HID uid 3 (press+release); NAV_*
pub const INPUT_TELEPHONY: u8 = 0x08; // [INPUT_TELEPHONY][buttonIndex u8] -> box sends the 1-byte HID
                                      // Telephony report (index) then a release (0). 1=Answer(HookSwitch)
                                      // 2=Flash 3=End(Drop) 4=Mute 5..14=DTMF 0..9 15=* 16=# 17=Delete.
pub const INPUT_LOCATION: u8 = 0x09; // [INPUT_LOCATION][one NMEA-0183 sentence, ASCII, `$` to the checksum, no CR LF]
                                     // -> the car's own GPS for the phone (LIVI research item 4). carplayd forwards it as
                                     // iAP2 LocationInformation (0xFFFB) on the wireless tunnel only after the phone's
                                     // StartLocationInformation selected that type, no faster than its minimum interval;
                                     // otherwise it is dropped. Declared only when the app pushed `location: [...]`, and
                                     // the box tells the app when to start and stop with META_JSON {"kind":"location"}.
pub const INPUT_DATASTREAM: u8 = 0x0A; // [INPUT_DATASTREAM][stream u32 LE][JSON message] -> box sends the
                                       // message on that shared DataStream (route A: the phone's video Playback
                                       // channel; receiver::playback).
/// The JSON message's cap in an `INPUT_DATASTREAM` sub-frame. The other sub-frames stay at carplayd's 64 B.
pub const MAX_INPUT_DATASTREAM: usize = 16_384; // 16 KiB
pub const INPUT_TUNNEL: u8 = 0x0B; // [INPUT_TUNNEL][op][id u8][data] -> carplayd opens, writes to or closes route A's
                                   // tunnel `id` to the phone's proxy (CH_TUNNEL). TUNNEL_DATA carries up to
                                   // MAX_INPUT_TUNNEL bytes; like INPUT_DATASTREAM it is allowed past 64 B.
pub const MAX_INPUT_TUNNEL: usize = 16_384; // 16 KiB of data per TUNNEL_DATA sub-frame
// CH_TUNNEL / INPUT_TUNNEL ops.
pub const TUNNEL_OPEN: u8 = 0x01; // host->box: data = [port u16 BE][the proxyUrl's host, UTF-8]; the box answers OPENED or CLOSE
pub const TUNNEL_DATA: u8 = 0x02; // both ways: the stream's bytes
pub const TUNNEL_CLOSE: u8 = 0x03; // host->box: close it; box->host: it closed, data = the reason (UTF-8, may be empty)
pub const TUNNEL_OPENED: u8 = 0x04; // box->host: connected to the phone's proxy
pub const INPUT_VEHICLE_STATUS: u8 = 0x0C; // [INPUT_VEHICLE_STATUS][id u8][value]… -> the car's status for the phone
                                           // (LIVI research item 3): Apple's 0xA101 parameter ids with their values,
                                           // u16/i16 big-endian, a bool one byte (iap2_core::vehicle). carplayd sends
                                           // VehicleStatusUpdate (0xA101) on the wireless tunnel with only what the
                                           // phone's StartVehicleStatusUpdates asked for, which the box tells the app
                                           // as META_JSON {"kind":"vehicleStatus"}. Declared only when the app pushed
                                           // `vehicleStatus: [...]`.
pub const INPUT_KNOB: u8 = 0x07; // [INPUT_KNOB][flags u8][nudge_x i8][nudge_y i8][rotation i8] -> box sends
                                 // one report on the Knob HID (uid 4): flags bit0 Select/bit1 Home/bit2 Back,
                                 // signed X/Y nudge (±127 = a 4-way arrow), signed relative rotation (±1/detent).
                                 // This is how the CarPlay Simulator drives ALL cluster/main navigation (0x06 = INPUT_KEYFRAME_ALT).
                                // INPUT_MEDIA_BTN indices — the Consumer-array index into the uid-2 media-buttons HID descriptor
                                // (receiver info.rs::media_buttons_descriptor); MEDIA-TRANSPORT ONLY (Home/Back/nav are the uid-3
                                // D-Pad, INPUT_NAV). 0 = release; the box completes press+release. Wire indices (the contract with
                                // the descriptor's usage order; carplayd forwards the raw index, the host names them in Swift):
                                //   1 play, 2 pause, 3 play/pause, 4 next, 5 prev, 6 AC Navigation Guidance
                                //   (0x029E, Apple's template), 7 Random Play (0xB9, shuffle), 8 Repeat (0xBC).
                                //   7 and 8 drive the playing app's changeShuffleMode/changeRepeatMode: Apple
                                //   Music cycles them (device-verified 2026-10-27); Spotify ignores both.

// INPUT_NAV actions — the CarPlay D-Pad (HID uid 3, Apple's exact HIDDPadCreateDescriptor). carplayd
// builds the 2-byte variable-bitfield report (byte0 Home/Back, byte1 Menu Select/Up/Down/Left/Right)
// and taps it (press then release). Distinct from the rotary Knob (a separate wheel device).
pub const NAV_UP: u8 = 1;
pub const NAV_DOWN: u8 = 2;
pub const NAV_LEFT: u8 = 3;
pub const NAV_RIGHT: u8 = 4;
pub const NAV_SELECT: u8 = 5;
pub const NAV_HOME: u8 = 6;
pub const NAV_BACK: u8 = 7;
// INPUT_COMMAND values
pub const CMD_REQUEST_UI: u8 = 0x01; // {type:"requestUI"} (bring the accessory UI foreground). NOT the
                                     // CarPlay Home button (that's the uid-3 D-Pad NAV_HOME); box handles
                                     // this if sent, but the host no longer uses it.
pub const CMD_REQUEST_SIRI: u8 = 0x02; // DEPRECATED — bare {type:"requestSiri"}; iOS ignores it (validated 2026-07-11). Use the hold pair below.
                                       // Siri is a HOLD over /command requestSiri with siriAction (SDK enum: prewarm/buttondown/buttonup/
                                       // voiceactivation — docs/carplay/05_METADATA_AND_CONTROLS.md §2.4): send SIRI_DOWN on press, SIRI_UP on release. A keyboard tap
                                       // synthesizes the pair with a short gap host-side.
pub const CMD_SIRI_DOWN: u8 = 0x03; // -> {type:"requestSiri", params:{siriAction: 2}}  INTEGER enum,
pub const CMD_SIRI_UP: u8 = 0x04; // -> {type:"requestSiri", params:{siriAction: 3}}  never a string.
                                  // Navigation / instrument-cluster (type-111) video RUNTIME focus toggle. The alt display must already
                                  // be advertised in /info (CARPLAY_ALTSCREEN); these dynamically start/stop iOS's SECOND encoder without
                                  // a reconnect — the AirPlay equivalent of the old Carlinkit firmware's Cmd 508 RequestNaviScreenFocus /
                                  // 509 ReleaseNaviScreenFocus. START = {type:"requestUI", url:"maps:/car/instrumentcluster/map"};
                                  // STOP = {type:"stopUI", url:…}. Host toggles: ON → frames flow → Nav window opens; OFF → frames stop.
pub const CMD_NAV_START: u8 = 0x05; // requestUI(cluster MAP) — iPhone encodes the cluster map stream
pub const CMD_NAV_STOP: u8 = 0x06; // stopUI(cluster) — iPhone stops the cluster stream
                                   // Cluster CONTENT-TYPE selection (the maneuver/ETA "instruction card" is a distinct content type iOS
                                   // renders into the cluster video — `maps:/car/instrumentcluster/instructioncard` vs `.../map`). Lets
                                   // the host switch which surface iOS encodes so we can find the one that shows the in-video info cards.
pub const CMD_NAV_CARD: u8 = 0x07; // requestUI(cluster INSTRUCTION CARD)
                                   // limitedUI (Drive/Park): restrict the CarPlay UI (keyboard, phone keypad, long lists) as if the
                                   // vehicle shifted into Drive, and release it when parked. Runtime /command, no reconnect / no /info
                                   // change. Wire: {type:"setLimitedUI", params:{limitedUI:<bool>}}. (Apple SDK kAirPlayCommand_SetLimitedUI.)
pub const CMD_LIMITED_UI_ON: u8 = 0x08; // setLimitedUI{limitedUI:true} — restrict (Drive)
pub const CMD_LIMITED_UI_OFF: u8 = 0x09; // setLimitedUI{limitedUI:false} — release (Park)
pub const CMD_NAV_APP: u8 = 0x0A; // requestUI(maps:/car/instrumentcluster) — the "Navigation App" cluster view
// Cluster APPEARANCE toggles — the showUI query string elements Apple exposes in the Simulator's Alt1
// Appearance popover (`showSpeedLimit`/`showCompass`/`showETA`, AirPlayShowUIURL.airPlayURL). Wire form
// is 3 bytes: [INPUT_COMMAND][CMD_NAV_APPEARANCE][flags]. The box stores the flags, rebuilds the CURRENT
// cluster surface URL, re-showUIs it, and forces a cluster IDR so the split-seam host decoder re-syncs.
// Map/App surfaces only — instructioncard carries no query string (matching Apple). Default 0x07 = all on.
pub const CMD_NAV_APPEARANCE: u8 = 0x0B;
pub const NAV_APPEARANCE_SPEED_LIMIT: u8 = 0x01; // set → showSpeedLimit=user, clear → =no
pub const NAV_APPEARANCE_COMPASS: u8 = 0x02;     // set → showCompass=user,    clear → =no
pub const NAV_APPEARANCE_ETA: u8 = 0x04;         // set → showETA=yes,         clear → =no
// Cluster map zoom — the Simulator's Alt1 +/- buttons → changeMapZoomLevel{uuid, zoomDirection}.
// AirPlayZoomDirection: 0 = in (+), 1 = out (-). Cluster-only (VideoStream.Alt1).
pub const CMD_NAV_ZOOM_IN: u8 = 0x0C; // changeMapZoomLevel zoomDirection=0 (+)
pub const CMD_NAV_ZOOM_OUT: u8 = 0x0D; // changeMapZoomLevel zoomDirection=1 (−)

// Display APPEARANCE (Light/Dark) — the Simulator's per-display "UI Appearance" and "Map Appearance"
// pickers, plus the global "Night Mode" toggle. Verified from Apple's CarPlaySDK (events.rs cites the
// exact function offsets and the AppearanceMode/AppearanceSetting enum ints). Wire per command:
//   [INPUT_COMMAND][CMD_UI_APPEARANCE ][stream][mode]  → uiAppearanceUpdate{uuid, appearanceMode, ...}
//   [INPUT_COMMAND][CMD_MAP_APPEARANCE][stream][mode]  → mapAppearanceUpdate{uuid, appearanceMode, ...}
//   [INPUT_COMMAND][CMD_NIGHT_MODE    ][on]            → setNightMode{nightMode}
// stream: 0 = main display (DISPLAY_UUID), 1 = alt/cluster (ALT_DISPLAY_UUID, alt-screen-gated like the
// cluster commands). mode/on: 0 = light/off, 1 = dark/on. UI vs Map is the command, not a payload flag.
pub const CMD_UI_APPEARANCE: u8 = 0x0E;
pub const CMD_MAP_APPEARANCE: u8 = 0x0F;
pub const CMD_NIGHT_MODE: u8 = 0x10;
// View-area switch (2026-09-07): the host COMMANDS a main-display view-area transition instead of
// pressing the CarPlay Dock resize button and hoping. `[INPUT_COMMAND][CMD_VIEW_AREA][index u8]` →
// carplayd answers `updateViewArea{uuid: DISPLAY_UUID, viewAreaIndex, animationDurationMillis: 3000,
// adjacentViewAreas}` through the SAME refuse-undeclared policy as the inbound `requestViewArea`
// answer path (`receiver::events::switch_view_area`). Device-proven 2026-09-05: iOS's own request is
// advisory and the accessory is the authority, so this is the deterministic way to drive a resize.
pub const CMD_VIEW_AREA: u8 = 0x11;
// Open a CarPlay app on the MAIN screen by URL (2026-10-25, for the Carlink3 split-screen pane: the
// playing app when the driver taps the source name, Maps back after a call pulled Phone forward).
// `[INPUT_COMMAND][CMD_REQUEST_UI_URL][url…]` — the URL is the remaining bytes, UTF-8, no terminator,
// 1..=REQUEST_UI_URL_MAX bytes. carplayd sends `{type:"requestUI", params:{url}}`, the shape
// `_AirPlayReceiverSessionRequestUI` builds when a url is given (CMD_REQUEST_UI is the no-url twin).
// An empty, over-long or non-UTF-8 URL is refused with a log line and nothing is sent. Which URLs iOS
// honours on the main screen (`maps:`, `nowplaying:`, `mobilephone:`, `music:`) is a bench question;
// only the cluster URLs are proven. If requestUI ignores the url, the fallback is
// `showUI{uuid: DISPLAY_UUID, url}` — same command id, different body.
pub const CMD_REQUEST_UI_URL: u8 = 0x12;
pub const REQUEST_UI_URL_MAX: usize = 255;
// Route A (2026-11-11; the phone's AirPlay video inside CarPlay, always offered since OCBM 2.0):
// whether video may play now, as the host decides it (the car known to be parked), and the play queue's status.
// `[INPUT_COMMAND][CMD_VIDEO_ALLOWED][allowed 0|1][VIDEO_STATUS_*]` -> `setVideoPlaybackAllowed{videoPlaybackAllowed,
// playbackStatus}` to the phone in a session that negotiated videoPlayback, as LIVI sends it: at RECORD (status
// idle), at play start and as parking changes. Before RECORD the word is kept for RECORD's; until the host has said,
// nothing goes out (receiver `playback::host_allows`). A missing status byte is idle.
pub const CMD_VIDEO_ALLOWED: u8 = 0x13;
// 0x14 is retired, never to be reused: route A's screen borrow (`changeModes` borrowID "VideoPlayback"), which
// iOS answered 400 nine times of nine on the bench and which video plays without. Removed in OCBM 2.0.
// playbackStatus (LIVI's words): nothing queued, a queued video allowed to show, one queued that may not show.
pub const VIDEO_STATUS_IDLE: u8 = 0; // "idle"
pub const VIDEO_STATUS_VIDEO: u8 = 1; // "video"
pub const VIDEO_STATUS_AUDIO_ONLY: u8 = 2; // "audioOnly"
pub const APPEARANCE_STREAM_MAIN: u8 = 0x00;
pub const APPEARANCE_STREAM_ALT: u8 = 0x01;
pub const APPEARANCE_MODE_LIGHT: u8 = 0x00;
pub const APPEARANCE_MODE_DARK: u8 = 0x01;

// Audio seam framing v2 (task: all-rates/all-streams audio). Both audio seams (media :9002 →
// CH_MEDIA_AUDIO and voice :9003 → CH_ALT_AUDIO) carry length-prefixed, MAGIC-tagged messages
// `[u32 BE len][SEAM_MAGIC "SEAV"][marker][...]` — the same self-synchronizing shape the video seam
// has always had (receiver `session.rs` `SEAM_MAGIC` / `forward_screen`). `len` counts the magic,
// the marker and the body. EVERY message is scid-tagged so concurrent streams on one seam (e.g.
// telephony + alert on the voice sink) can never clobber each other:
//   [SEAM_KEY   ][key 32][scid 8 LE]                        — per-stream ChaCha20 key  (len == 45)
//   [SEAM_PKT   ][scid 8 LE][raw encrypted RTP packet]      — host decrypts    (len == 13 + pkt)
//   [SEAM_FORMAT][scid 8 LE][codec u8][rate u32 LE][ch u8][bits u8][audio_type u8]    (len == 21)
// MAGIC ADDED 2026-09-03, and it is what makes a re-SETUP survivable. ocbmd replaces a seam producer
// WITHOUT draining the old one, so a host that reassembles the channel as one continuous byte stream
// can be holding half a message when the new producer's first bytes arrive; before the magic the
// SEAM_KEY landed mid-message and the seam desynced permanently (device-proven: 18 bogus keys and a
// "1469658167Hz 232ch" format, no audio on 3 of 4 streams). [`F_NEW_SOURCE`] tells the host to drop
// the remainder at the boundary; the magic lets it RE-ALIGN even when that flag is absent (older
// box, or a lost frame). A host that meets a seam with no magic is talking to a pre-magic box build
// and falls back to the legacy `[u32 BE len][marker][...]` framing (macOS
// `OCBMAVDecrypt.nextAudioMessage`, Android `AudioSeam.drain`).
// The host keeps per-scid key+format tables and pre-warms a playback path per format. Wired streams
// are all PCM at various rates; the codec byte is the WIRELESS prestage hook (AAC-LC/ELD/OPUS ride
// the identical wire — the box forwards encrypted RTP untouched either way).
// Wire values (consumers parse these as raw byte literals):
//   SEAM_MAGIC: 0x53 0x45 0x41 0x56 ("SEAV") — identical to the video seam's
//   markers: 0x00 SEAM_KEY, 0x01 SEAM_PKT, 0x02 SEAM_FORMAT (0x03 retired)
//   SEAM_FORMAT codec: 0 PCM, 1 AAC-LC, 2 AAC-ELD, 3 OPUS (4 retired)
//   SEAM_FORMAT audio_type (the SETUP audioType): 0 media, 1 telephony, 2 speechRecognition (Siri),
//     3 alert, 4 default/absent, 5 compatibility (a MEDIA-carrying PCM fallback, deliberately not
//     folded into 4 — see receiver::forward::tag_voice and docs/carplay/06_AV_PIPELINE.md)

// touch phases
pub const TOUCH_DOWN: u8 = 0x00;
pub const TOUCH_MOVE: u8 = 0x01;
pub const TOUCH_UP: u8 = 0x02;

#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub length: u32,
    pub channel: u16,
    pub flags: u8,
    pub seq: u32,
}

fn hcheck(h: &[u8]) -> u8 {
    h[..11].iter().fold(0u8, |a, &b| a ^ b)
}

/// Running-state seed for [`crc32_update`]. Feed chunks with `crc32_update`, then
/// [`crc32_final`] to get the value. `crc32_final(crc32_update(CRC32_INIT, all)) == crc32(all)`.
pub const CRC32_INIT: u32 = 0xFFFF_FFFF;

/// Compile-time CRC-32 lookup table (reflected, poly 0xEDB88320). One 1 KiB table —
/// deliberately single-table rather than slice-by-4 (4 KiB) to limit cache pressure on the
/// Cortex-A7's small L1D, which the A/V hot path also needs.
const CRC32_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xEDB8_8320 & mask);
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// IEEE 802.3 / zlib CRC-32 (reflected, poly 0xEDB88320), dependency-free and table-driven
/// (single 1 KiB table, fits L1D; ~8x over the old bitwise loop on the Cortex-A7).
/// Incremental so the box can verify a pushed file as it streams. Matches Python's
/// `zlib.crc32`, so a deployed file can be cross-checked with standard tooling.
pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ b as u32) & 0xFF) as usize];
    }
    crc
}

/// Finalize a running CRC from [`crc32_update`] (applies the output inversion).
pub fn crc32_final(crc: u32) -> u32 {
    !crc
}

/// One-shot CRC-32 over a full buffer.
pub fn crc32(data: &[u8]) -> u32 {
    crc32_final(crc32_update(CRC32_INIT, data))
}

/// One decoded CH_LOG entry. `text` borrows the frame payload — it is raw bytes, not `str`, because
/// the box lossy-converts on the way out and a receiver should not have to trust that.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LogEntry<'a> {
    pub source: u8,
    pub flags: u8,
    pub seq: u16,
    pub unix_ms: u64,
    pub text: &'a [u8],
}

impl LogEntry<'_> {
    /// The line count carried by a [`LOG_F_DROPPED`] report, or `None` for a normal line entry.
    pub fn dropped_count(&self) -> Option<u32> {
        if self.flags & LOG_F_DROPPED == 0 {
            return None;
        }
        Some(u32::from_le_bytes(self.text.try_into().ok()?))
    }
}

/// Append one CH_LOG entry to `out`:
/// `[source u8][flags u8][seq u16 LE][unix_ms u64 LE][len u16 LE][text: len bytes]`.
///
/// `text` is clipped to [`LOG_MAX_LINE`] and [`LOG_F_TRUNCATED`] set if it did not fit, so an
/// entry this produces always satisfies [`decode_log_entry`]'s bounds — the two are each other's
/// only contract, and both ends fixture-check against them.
pub fn encode_log_entry(out: &mut Vec<u8>, source: u8, flags: u8, seq: u16, unix_ms: u64, text: &[u8]) {
    let (text, flags) = if text.len() > LOG_MAX_LINE {
        (&text[..LOG_MAX_LINE], flags | LOG_F_TRUNCATED)
    } else {
        (text, flags)
    };
    out.reserve(LOG_ENTRY_HDR + text.len());
    out.push(source);
    out.push(flags);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&unix_ms.to_le_bytes());
    out.extend_from_slice(&(text.len() as u16).to_le_bytes());
    out.extend_from_slice(text);
}

/// Decode the entry at the head of `buf`, returning it and the bytes consumed, or `None` if `buf`
/// does not begin with a whole well-formed entry.
///
/// Rejects — rather than tolerates — a `len` past the end of `buf`, a `len` above [`LOG_MAX_LINE`],
/// and a [`LOG_F_DROPPED`] entry whose `len` is not exactly 4. A tolerant decoder here would let a
/// single corrupt length walk the reader off the end of every following entry in the frame, and the
/// drop count is the one field a host acts on.
pub fn decode_log_entry(buf: &[u8]) -> Option<(LogEntry<'_>, usize)> {
    if buf.len() < LOG_ENTRY_HDR {
        return None;
    }
    let flags = buf[1];
    let len = u16::from_le_bytes([buf[12], buf[13]]) as usize;
    if len > LOG_MAX_LINE || buf.len() < LOG_ENTRY_HDR + len {
        return None;
    }
    if flags & LOG_F_DROPPED != 0 && len != 4 {
        return None;
    }
    Some((
        LogEntry {
            source: buf[0],
            flags,
            seq: u16::from_le_bytes([buf[2], buf[3]]),
            unix_ms: u64::from_le_bytes(buf[4..12].try_into().unwrap()),
            text: &buf[LOG_ENTRY_HDR..LOG_ENTRY_HDR + len],
        },
        LOG_ENTRY_HDR + len,
    ))
}

impl Header {
    /// Serialize into `buf[..HDR_LEN]`.
    pub fn write(&self, buf: &mut [u8]) {
        buf[0..4].copy_from_slice(&MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&self.length.to_le_bytes());
        buf[8..10].copy_from_slice(&self.channel.to_le_bytes());
        buf[10] = self.flags;
        buf[11] = hcheck(&buf[..11]);
        buf[12..16].copy_from_slice(&self.seq.to_le_bytes());
    }
    /// Parse and validate (magic + hcheck) a 16-byte header.
    pub fn parse(buf: &[u8]) -> Option<Header> {
        if buf.len() < HDR_LEN {
            return None;
        }
        if u32::from_le_bytes(buf[0..4].try_into().unwrap()) != MAGIC {
            return None;
        }
        if buf[11] != hcheck(&buf[..11]) {
            return None;
        }
        Some(Header {
            length: u32::from_le_bytes(buf[4..8].try_into().unwrap()),
            channel: u16::from_le_bytes(buf[8..10].try_into().unwrap()),
            flags: buf[10],
            seq: u32::from_le_bytes(buf[12..16].try_into().unwrap()),
        })
    }
}

/// Build a full frame (header + payload) into `out`; returns total byte count.
/// Contract: `out.len() >= HDR_LEN + payload.len()` and `payload.len() <= MAX_PAYLOAD`
/// (a receiver's [`Reassembler::next`] rejects any frame whose declared length exceeds `MAX_PAYLOAD`).
pub fn frame(out: &mut [u8], channel: u16, flags: u8, seq: u32, payload: &[u8]) -> usize {
    debug_assert!(
        payload.len() <= MAX_PAYLOAD,
        "frame payload exceeds MAX_PAYLOAD"
    );
    debug_assert!(
        out.len() >= HDR_LEN + payload.len(),
        "frame out buffer too small"
    );
    let h = Header {
        length: payload.len() as u32,
        channel,
        flags,
        seq,
    };
    h.write(&mut out[..HDR_LEN]);
    out[HDR_LEN..HDR_LEN + payload.len()].copy_from_slice(payload);
    HDR_LEN + payload.len()
}

/// Build ONLY the 16-byte OCBM frame header (magic + hcheck) into a stack buffer — for VECTORED writes
/// that keep the payload uncopied (`writev([header, payload])`). Byte-identical to the header
/// [`frame_into`] produces, so a partial vectored write can be finished by re-queuing the same frame and
/// resuming at the already-written offset. `len` is the payload length (caller ensures `<= MAX_PAYLOAD`).
pub fn write_header(out: &mut [u8; HDR_LEN], channel: u16, flags: u8, seq: u32, len: usize) {
    debug_assert!(len <= MAX_PAYLOAD, "header length exceeds MAX_PAYLOAD");
    Header {
        length: len as u32,
        channel,
        flags,
        seq,
    }
    .write(out);
}

/// Append a full frame (header + payload) to a growable buffer — the zero-intermediate-copy variant
/// of [`frame`] for callers that queue frames: the 16-byte header is built on the stack and the
/// payload is copied exactly ONCE, into its final resting place.
pub fn frame_into(out: &mut Vec<u8>, channel: u16, flags: u8, seq: u32, payload: &[u8]) {
    debug_assert!(payload.len() <= MAX_PAYLOAD, "frame payload exceeds MAX_PAYLOAD");
    let mut hdr = [0u8; HDR_LEN];
    Header {
        length: payload.len() as u32,
        channel,
        flags,
        seq,
    }
    .write(&mut hdr);
    out.reserve(HDR_LEN + payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(payload);
}

/// Error from the checked framing helpers: the payload exceeds [`MAX_PAYLOAD`], so a frame built from it
/// would carry a declared length every receiver's [`Reassembler::next`] rejects — emitting it silently
/// loses the frame on the reliable OCBM stream and churns the peer's byte-resync. The checked variants
/// surface this so the caller drops the whole message loudly instead of queuing a corrupt frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Oversize {
    pub len: usize,
    pub max: usize,
}

/// Checked [`frame`]: `Err(Oversize)` if `payload.len() > MAX_PAYLOAD`, emitting nothing; otherwise
/// identical to `frame`. `out` must still be `>= HDR_LEN + payload.len()`.
pub fn try_frame(
    out: &mut [u8],
    channel: u16,
    flags: u8,
    seq: u32,
    payload: &[u8],
) -> Result<usize, Oversize> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Oversize { len: payload.len(), max: MAX_PAYLOAD });
    }
    Ok(frame(out, channel, flags, seq, payload))
}

/// Checked [`frame_into`]: `Err(Oversize)` if `payload.len() > MAX_PAYLOAD`, appending nothing; otherwise
/// identical to `frame_into`. The safety net that stops a future uncapped caller from silently corrupting
/// the reliable OCBM stream.
pub fn try_frame_into(
    out: &mut Vec<u8>,
    channel: u16,
    flags: u8,
    seq: u32,
    payload: &[u8],
) -> Result<(), Oversize> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Oversize { len: payload.len(), max: MAX_PAYLOAD });
    }
    frame_into(out, channel, flags, seq, payload);
    Ok(())
}

/// Streaming frame reassembler: `push()` bulk reads, `next()` pops complete frames.
/// Resyncs on the magic + hcheck, so a mid-stream byte loss self-heals. Uses a read cursor
/// (`start`) rather than draining from the front, so popping a frame is O(1) amortized instead
/// of O(n) — the consumed prefix is compacted lazily to keep memory bounded.
pub struct Reassembler {
    buf: Vec<u8>,
    start: usize, // read cursor: `buf[start..]` is the unconsumed bytes
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new() // keep the capacity reservation new() makes (satisfies clippy::new_without_default)
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(HDR_LEN + MAX_PAYLOAD),
            start: 0,
        }
    }
    pub fn push(&mut self, data: &[u8]) {
        self.compact();
        self.buf.extend_from_slice(data);
    }
    /// Reclaim the consumed prefix. Called after popping / on push so `buf` cannot grow without
    /// bound as the cursor advances; a fully-drained buffer resets to empty.
    fn compact(&mut self) {
        if self.start >= self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start > HDR_LEN + MAX_PAYLOAD {
            self.buf.drain(0..self.start);
            self.start = 0;
        }
    }
    /// Pop the next complete frame, copying its payload into `out`.
    /// Returns `(channel, flags, payload_len)` or `None` if no complete frame is buffered.
    /// Contract: `out.len() >= MAX_PAYLOAD` (every accepted frame fits, since `next` rejects any
    /// declared length above `MAX_PAYLOAD`). Callers in this workspace always pass a `MAX_PAYLOAD`
    /// buffer; a smaller buffer is a programming error, asserted in debug builds.
    pub fn next(&mut self, out: &mut [u8]) -> Option<(u16, u8, usize)> {
        debug_assert!(
            out.len() >= MAX_PAYLOAD,
            "Reassembler::next requires out.len() >= MAX_PAYLOAD"
        );
        loop {
            let avail = self.buf.len() - self.start;
            if avail < HDR_LEN {
                self.compact();
                return None; // need more bytes for a header
            }
            let h = match Header::parse(&self.buf[self.start..self.start + HDR_LEN]) {
                Some(h) => h,
                None => {
                    self.start += 1; // bad magic/hcheck: resync one byte and retry
                    continue;
                }
            };
            let plen = h.length as usize;
            if plen > MAX_PAYLOAD {
                self.start += 1; // implausible length: treat the header as junk and resync
                continue;
            }
            let total = HDR_LEN + plen;
            if avail < total {
                self.compact();
                return None; // valid header, waiting on the rest of the payload
            }
            if plen > out.len() {
                // Caller violated the `out.len() >= MAX_PAYLOAD` contract. Drop the whole (in-sync)
                // frame rather than panic on the copy — stays framed, no desync. Asserted in debug.
                debug_assert!(
                    false,
                    "out buffer ({}) smaller than frame payload ({plen})",
                    out.len()
                );
                self.start += total;
                self.compact();
                continue;
            }
            out[..plen].copy_from_slice(&self.buf[self.start + HDR_LEN..self.start + total]);
            self.start += total;
            self.compact();
            return Some((h.channel, h.flags, plen));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f_replay_is_a_distinct_bit_that_does_not_disturb_framing() {
        // Bit2 was documented reserved and is validated by no receiver on either end, so the two
        // sides may adopt it in either order. That only holds while it stays clear of SOM/EOM and
        // the Reassembler keeps ignoring flags for framing.
        assert_eq!(F_REPLAY, 0x04);
        assert_eq!(F_REPLAY & (F_SOM | F_EOM), 0);

        let mut buf = [0u8; HDR_LEN + 8];
        let n = frame(&mut buf, CH_CTRL, F_SOM | F_EOM | F_REPLAY, 3, &[CT_BT_PHASE, BTP_IDENTIFIED]);
        let mut r = Reassembler::new();
        r.push(&buf[..n]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (ch, fl, len) = r.next(&mut out).expect("a replay-flagged frame is still a frame");
        assert_eq!(ch, CH_CTRL);
        assert_eq!(fl, F_SOM | F_EOM | F_REPLAY, "the flag must survive the round trip");
        assert_eq!(&out[..len], &[CT_BT_PHASE, BTP_IDENTIFIED]);
        assert!(r.next(&mut out).is_none());
    }

    #[test]
    fn f_new_source_is_a_distinct_bit_that_survives_the_round_trip() {
        // Same contract as F_REPLAY: an advisory bit clear of SOM/EOM that the Reassembler must hand
        // back untouched, so the two ends can adopt it in either order. The box sets it on the FIRST
        // frame from a newly accepted seam producer; a host that ignores it is unchanged.
        assert_eq!(F_NEW_SOURCE, 0x08);
        assert_eq!(F_NEW_SOURCE & (F_SOM | F_EOM | F_REPLAY), 0);

        let mut buf = [0u8; HDR_LEN + 8];
        let n = frame(&mut buf, CH_MEDIA_AUDIO, F_SOM | F_EOM | F_NEW_SOURCE, 9, &[0xAA, 0xBB]);
        let mut r = Reassembler::new();
        r.push(&buf[..n]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (ch, fl, len) = r.next(&mut out).expect("a new-source-flagged frame is still a frame");
        assert_eq!(ch, CH_MEDIA_AUDIO);
        assert_eq!(fl, F_SOM | F_EOM | F_NEW_SOURCE, "the flag must survive the round trip");
        assert_eq!(fl & F_NEW_SOURCE, F_NEW_SOURCE);
        assert_eq!(&out[..len], &[0xAA, 0xBB]);
        assert!(r.next(&mut out).is_none());
    }

    #[test]
    fn log_entries_round_trip_back_to_back_in_one_frame() {
        // The wire shape both ends fixture-check against: entries are self-delimiting and packed
        // back-to-back, so a reader walks a frame payload with decode_log_entry alone.
        let mut pl = Vec::new();
        encode_log_entry(&mut pl, LOG_SRC_BOX, 0, 0, 1_700_000_000_123, b"[ocbmd] hello");
        encode_log_entry(&mut pl, LOG_SRC_BOX, LOG_F_DROPPED, 1, 7, &9u32.to_le_bytes());
        encode_log_entry(&mut pl, LOG_SRC_INTERNAL, 0, 0xFFFF, 0, b"");
        // Byte-exact head, so a Swift/Kotlin port can be diffed against this and not just "parse".
        assert_eq!(&pl[..2], &[LOG_SRC_BOX, 0]);
        assert_eq!(&pl[2..4], &0u16.to_le_bytes());
        assert_eq!(&pl[4..12], &1_700_000_000_123u64.to_le_bytes());
        assert_eq!(&pl[12..14], &13u16.to_le_bytes());
        assert_eq!(&pl[14..27], b"[ocbmd] hello");

        let mut off = 0;
        let mut got = Vec::new();
        while off < pl.len() {
            let (e, n) = decode_log_entry(&pl[off..]).expect("every packed entry must decode");
            off += n;
            got.push(e);
        }
        assert_eq!(off, pl.len(), "the walk must land exactly on the payload end");
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].text, b"[ocbmd] hello");
        assert_eq!(got[0].unix_ms, 1_700_000_000_123);
        assert_eq!(got[0].dropped_count(), None);
        assert_eq!(got[1].dropped_count(), Some(9));
        assert_eq!(got[2].seq, 0xFFFF);
        assert_eq!(got[2].source, LOG_SRC_INTERNAL);
        assert!(got[2].text.is_empty());
    }

    #[test]
    fn a_line_past_log_max_line_is_clipped_and_flagged() {
        let mut pl = Vec::new();
        encode_log_entry(&mut pl, LOG_SRC_BOX, 0, 3, 1, &vec![b'x'; LOG_MAX_LINE * 3]);
        let (e, n) = decode_log_entry(&pl).unwrap();
        assert_eq!(n, LOG_ENTRY_HDR + LOG_MAX_LINE);
        assert_eq!(e.text.len(), LOG_MAX_LINE);
        assert_eq!(e.flags & LOG_F_TRUNCATED, LOG_F_TRUNCATED);
        // Encoding must never produce something its own decoder rejects.
        assert!(decode_log_entry(&pl).is_some());
    }

    #[test]
    fn malformed_log_entries_are_rejected_not_guessed_at() {
        let mut good = Vec::new();
        encode_log_entry(&mut good, LOG_SRC_BOX, 0, 0, 0, b"abc");

        assert!(decode_log_entry(&[]).is_none(), "empty");
        assert!(decode_log_entry(&good[..LOG_ENTRY_HDR - 1]).is_none(), "short header");
        assert!(decode_log_entry(&good[..good.len() - 1]).is_none(), "text short of len");

        // len past the end of the buffer: must not be clamped to what happens to be there.
        let mut over = good.clone();
        over[12..14].copy_from_slice(&64u16.to_le_bytes());
        assert!(decode_log_entry(&over).is_none());

        // len above LOG_MAX_LINE is impossible from encode_log_entry, so it is corruption.
        let mut huge = vec![0u8; LOG_ENTRY_HDR + LOG_MAX_LINE + 1];
        huge[12..14].copy_from_slice(&((LOG_MAX_LINE + 1) as u16).to_le_bytes());
        assert!(decode_log_entry(&huge).is_none());

        // A drop report whose len is not 4 cannot carry a u32 count.
        let mut bad_drop = Vec::new();
        encode_log_entry(&mut bad_drop, LOG_SRC_BOX, LOG_F_DROPPED, 0, 0, b"abc");
        assert!(decode_log_entry(&bad_drop).is_none());
    }

    #[test]
    fn log_source_ids_are_unique_and_all_named() {
        let ids = [
            LOG_SRC_BOX, LOG_SRC_AIRPLAYD, LOG_SRC_AIRPLAYD_WL, LOG_SRC_IAP2D,
            LOG_SRC_RX_CONNECT, LOG_SRC_RX_CONNECT_WL, LOG_SRC_CARPLAY_WIRELESS, LOG_SRC_BT,
            LOG_SRC_RADIO_AP_DHCP, LOG_SRC_RADIO_BT_ATTACH, LOG_SRC_INTERNAL,
        ];
        for (i, a) in ids.iter().enumerate() {
            assert_ne!(log_source_name(*a), "?", "id {a} has no label");
            for b in &ids[i + 1..] {
                assert_ne!(a, b, "two sources share an id");
            }
        }
        // Ids are fixed by agreement with the host apps — renumbering silently relabels every line
        // a shipped client renders, so they are pinned here rather than left to declaration order.
        assert_eq!(
            [
                LOG_SRC_BOX, LOG_SRC_AIRPLAYD, LOG_SRC_AIRPLAYD_WL, LOG_SRC_IAP2D,
                LOG_SRC_RX_CONNECT, LOG_SRC_BT, LOG_SRC_RADIO_AP_DHCP,
                LOG_SRC_RADIO_BT_ATTACH, LOG_SRC_RX_CONNECT_WL, LOG_SRC_CARPLAY_WIRELESS,
            ],
            [0, 1, 2, 3, 5, 6, 7, 8, 9, 10]
        );
        assert_eq!(log_source_name(4), "?", "4 is retired (aa-bridge) and stays unnamed");
        assert_eq!(LOG_SRC_INTERNAL, 255);
        assert_eq!(log_source_name(LOG_SRC_BOX), "box");
        assert_eq!(log_source_name(LOG_SRC_CARPLAY_WIRELESS), "wl");
        // An unknown id must render, not panic — a newer box may follow sources this build lacks.
        assert_eq!(log_source_name(200), "?");
    }

    #[test]
    fn route_as_tunnel_takes_fresh_numbers() {
        // Never a retired number: CH_IP (0x0010) was a general relay, and an older client would read it so.
        for retired in [0x0001u16, 0x0010, 0x0012, 0x00FF, 0x0FFF, 0x0041] {
            assert_ne!(CH_TUNNEL, retired);
        }
        let channels = [
            CH_CTRL, CH_CONSOLE, CH_FILE, CH_VIDEO, CH_MEDIA_AUDIO, CH_ALT_AUDIO, CH_METADATA, CH_ALT_VIDEO, CH_MGMT,
            CH_INPUT, CH_MIC, CH_LOG,
        ];
        assert!(!channels.contains(&CH_TUNNEL));
        // 0x09 is INPUT_LOCATION on livi-research.
        let inputs = [
            INPUT_TOUCH, INPUT_KEYFRAME, INPUT_MEDIA_BTN, INPUT_COMMAND, INPUT_NAV, INPUT_KEYFRAME_ALT, INPUT_KNOB,
            INPUT_TELEPHONY, 0x09, INPUT_DATASTREAM,
        ];
        assert!(!inputs.contains(&INPUT_TUNNEL));
        let ops = [TUNNEL_OPEN, TUNNEL_DATA, TUNNEL_CLOSE, TUNNEL_OPENED];
        for (i, a) in ops.iter().enumerate() {
            assert!(ops[i + 1..].iter().all(|b| b != a), "duplicate TUNNEL_* op {a:#04x}");
        }
        assert_eq!(&TUNNEL_SEAM_MAGIC, b"TUNL");
    }

    #[test]
    fn ch_log_and_ct_log_ctl_do_not_collide() {
        assert_eq!(CH_LOG, 0x0042);
        for ch in [CH_CTRL, CH_CONSOLE, CH_MGMT, CH_FILE] {
            assert_ne!(CH_LOG, ch);
        }
        assert_ne!(CH_LOG, 0x0041, "CH_RTSP's number is retired, never reused");
        // CT_LOG_CTL extends the CT_* space to 0x1B; docs/carplay/01_OCBM_PROTOCOL.md quotes that range.
        assert_eq!(CT_LOG_CTL, 0x1B);
        assert_ne!(CT_LOG_CTL, CT_BOX_HEALTH);
        assert_eq!(LOG_F_DROPPED & LOG_F_TRUNCATED, 0);
    }

    #[test]
    fn input_command_ids_are_distinct() {
        // The CMD_* space is dispatched by a `match` in carplayd; a duplicate id would silently shadow
        // the later arm. Pinned so a new command cannot reuse one.
        let ids = [
            CMD_REQUEST_UI, CMD_REQUEST_SIRI, CMD_SIRI_DOWN, CMD_SIRI_UP, CMD_NAV_START, CMD_NAV_STOP,
            CMD_NAV_CARD, CMD_LIMITED_UI_ON, CMD_LIMITED_UI_OFF, CMD_NAV_APP, CMD_NAV_APPEARANCE,
            CMD_NAV_ZOOM_IN, CMD_NAV_ZOOM_OUT, CMD_UI_APPEARANCE, CMD_MAP_APPEARANCE, CMD_NIGHT_MODE,
            CMD_VIEW_AREA, CMD_REQUEST_UI_URL, CMD_VIDEO_ALLOWED,
        ];
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "duplicate CMD_* id");
        assert_eq!(CMD_VIEW_AREA, 0x11);
        assert_eq!(CMD_REQUEST_UI_URL, 0x12);
        assert_eq!(CMD_VIDEO_ALLOWED, 0x13);
    }

    /// MGMT_WIFI_SCAN (30 Nov 2026) takes the next verb and the next capability bit: no verb or bit in use, and none of
    /// the retired bits (0x02, 0x04, 0x08, 0x20). Its numbers as the protocol document pins them; FORCE and BUSY_AP
    /// (the owner's "Option B", the same day) the next kind and the next status, under the same bit.
    #[test]
    fn mgmt_wifi_scan_takes_a_fresh_verb_and_capability_bit() {
        let mut verbs = vec![
            MGMT_GET_INFO, MGMT_REBOOT, MGMT_FORGET_ALL, MGMT_FORGET_DEVICE, MGMT_RESTART_WIRELESS, MGMT_ENTER_NCM,
            MGMT_SET_POLICY, MGMT_CONNECT_DEVICE, MGMT_PAIR_WINDOW, MGMT_INSTALL_CONFIRM, MGMT_GO_STOCK, MGMT_UPDATE,
            MGMT_SWITCH_DEVICE, MGMT_WIFI_LINK, MGMT_WIFI_SCAN, MGMT_INFO, MGMT_ACK,
        ];
        let n = verbs.len();
        verbs.sort_unstable();
        verbs.dedup();
        assert_eq!(verbs.len(), n, "duplicate MGMT_* verb");
        let caps = [
            CAP_CONSOLE, CAP_FILE, CAP_PHONE_POLICY, CAP_PAIR_WINDOW, CAP_INSTALL, CAP_UPDATE, CAP_PHONE_SWITCH,
            CAP_WIFI_LINK, CAP_WIFI_SCAN,
        ];
        let all = caps.iter().fold(0u32, |a, c| {
            assert_eq!(c.count_ones(), 1);
            assert_eq!(a & c, 0, "a capability bit used twice");
            a | c
        });
        assert_eq!(all & 0x2e, 0, "a retired capability bit reused");
        assert_eq!((MGMT_WIFI_SCAN, CAP_WIFI_SCAN, WIFI_SCAN_MAX), (0x0F, 0x1000, 32));
        assert_eq!((WIFI_SCAN_LAST, WIFI_SCAN_FRESH, WIFI_SCAN_FORCE), (0, 1, 2));
        let st = [WIFI_SCAN_OK, WIFI_SCAN_BUSY, WIFI_SCAN_FAILED, WIFI_SCAN_NO_RADIO, WIFI_SCAN_SCANNING, WIFI_SCAN_BUSY_AP];
        assert_eq!(st, [0, 1, 2, 3, 4, 5]);
        assert_eq!([WIFI_SEC_OPEN, WIFI_SEC_PSK, WIFI_SEC_OTHER], [0, 1, 2]);
        assert_eq!([WIFI_NET_STORED, WIFI_NET_24, WIFI_NET_5], [1, 2, 4]);
    }

    #[test]
    fn ct_box_health_does_not_collide_with_the_ctrl_space() {
        // docs/carplay/01_OCBM_PROTOCOL.md "Self-describing streams" now says the CT_* space is 0x01-0x1A.
        assert_eq!(CT_BOX_HEALTH, 0x1A);
        assert_ne!(CT_BOX_HEALTH, CT_PROJ_MODE);
        assert_ne!(CT_BOX_HEALTH, CT_BT_PHASE);
    }
    #[test]
    fn roundtrip() {
        let mut buf = [0u8; 64];
        let n = frame(&mut buf, CH_CONSOLE, F_SOM | F_EOM, 7, b"hello");
        let h = Header::parse(&buf[..HDR_LEN]).unwrap();
        assert_eq!(h.channel, CH_CONSOLE);
        assert_eq!(h.length, 5);
        assert_eq!(h.seq, 7);
        assert_eq!(&buf[HDR_LEN..n], b"hello");
    }
    #[test]
    fn frame_into_matches_frame() {
        // frame_into must produce byte-for-byte the same frame as frame() for the same inputs,
        // across an empty payload, a small one, and a full MAX_PAYLOAD one.
        for payload in [
            &b""[..],
            &b"hello"[..],
            &vec![0xA5u8; MAX_PAYLOAD][..],
        ] {
            let mut flat = vec![0u8; HDR_LEN + payload.len()];
            let n = frame(&mut flat, CH_VIDEO, F_SOM | F_EOM, 0xDEAD_BEEF, payload);
            let mut grown = Vec::new();
            frame_into(&mut grown, CH_VIDEO, F_SOM | F_EOM, 0xDEAD_BEEF, payload);
            assert_eq!(&flat[..n], &grown[..]);
        }
    }
    #[test]
    fn reassemble_with_resync() {
        let mut r = Reassembler::new();
        let mut f = [0u8; 64];
        let n = frame(&mut f, CH_CTRL, F_SOM, 1, &[0xAB, 0xCD]);
        r.push(&[0xFF, 0x00]); // junk prefix
        r.push(&f[..n]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (ch, _fl, l) = r.next(&mut out).unwrap();
        assert_eq!(ch, CH_CTRL);
        assert_eq!(&out[..l], &[0xAB, 0xCD]);
        assert!(r.next(&mut out).is_none());
    }
    #[test]
    fn reassemble_coalesced_multiple_frames() {
        // Two whole frames delivered in ONE push must both come out via successive next() calls.
        let mut r = Reassembler::new();
        let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
        let na = frame(&mut a, CH_MGMT, F_SOM | F_EOM, 1, b"one");
        let nb = frame(&mut b, CH_CTRL, F_SOM | F_EOM, 2, b"two!!");
        let mut both = Vec::new();
        both.extend_from_slice(&a[..na]);
        both.extend_from_slice(&b[..nb]);
        r.push(&both);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (c1, _, l1) = r.next(&mut out).unwrap();
        assert_eq!((c1, &out[..l1]), (CH_MGMT, &b"one"[..]));
        let (c2, _, l2) = r.next(&mut out).unwrap();
        assert_eq!((c2, &out[..l2]), (CH_CTRL, &b"two!!"[..]));
        assert!(r.next(&mut out).is_none());
    }
    #[test]
    fn reassemble_split_header_across_pushes() {
        // A frame whose header is split across two push() calls must still parse.
        let mut r = Reassembler::new();
        let mut f = [0u8; 64];
        let n = frame(&mut f, CH_VIDEO, F_SOM | F_EOM, 9, b"pixels");
        r.push(&f[..7]); // mid-header
        let mut out = vec![0u8; MAX_PAYLOAD];
        assert!(r.next(&mut out).is_none());
        r.push(&f[7..n]); // the rest
        let (ch, _, l) = r.next(&mut out).unwrap();
        assert_eq!((ch, &out[..l]), (CH_VIDEO, &b"pixels"[..]));
    }
    #[test]
    fn resync_over_midstream_junk_between_frames() {
        // Junk (including a stray copy of the magic's low byte) between two frames must be skipped.
        let mut r = Reassembler::new();
        let (mut a, mut b) = ([0u8; 64], [0u8; 64]);
        let na = frame(&mut a, CH_CTRL, F_SOM | F_EOM, 1, b"aa");
        let nb = frame(&mut b, CH_CONSOLE, F_SOM | F_EOM, 2, b"bb");
        r.push(&a[..na]);
        r.push(&[0x4D, 0x00, 0x42, 0xFF, 0x11]); // junk, includes a 'M' (magic byte)
        r.push(&b[..nb]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (c1, _, l1) = r.next(&mut out).unwrap();
        assert_eq!((c1, &out[..l1]), (CH_CTRL, &b"aa"[..]));
        let (c2, _, l2) = r.next(&mut out).unwrap();
        assert_eq!((c2, &out[..l2]), (CH_CONSOLE, &b"bb"[..]));
    }
    #[test]
    fn oversize_declared_length_is_rejected_and_resyncs() {
        // A header with a valid magic+hcheck but a length > MAX_PAYLOAD must not stall; the reassembler
        // treats it as junk, resyncs, and still recovers a real frame that follows.
        let mut r = Reassembler::new();
        let mut bad = [0u8; HDR_LEN];
        Header {
            length: (MAX_PAYLOAD as u32) + 1,
            channel: CH_CTRL,
            flags: 0,
            seq: 0,
        }
        .write(&mut bad);
        r.push(&bad);
        let mut good = [0u8; 64];
        let n = frame(&mut good, CH_CTRL, F_SOM | F_EOM, 1, b"ok");
        r.push(&good[..n]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (ch, _, l) = r.next(&mut out).unwrap();
        assert_eq!((ch, &out[..l]), (CH_CTRL, &b"ok"[..]));
    }
    #[test]
    fn crc32_known_vector() {
        // Canonical CRC-32/ISO-HDLC check value for "123456789".
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0x0000_0000);
    }
    #[test]
    fn a_1514_byte_frame_roundtrips_through_reassembler() {
        // An odd-sized payload (once a full ethernet frame, 14 hdr + 1500 MTU) survives framing.
        let mut r = Reassembler::new();
        let frame_bytes: Vec<u8> = (0..1514u32).map(|i| (i ^ 0x5A) as u8).collect();
        let mut buf = vec![0u8; HDR_LEN + frame_bytes.len()];
        let n = frame(&mut buf, CH_FILE, F_SOM | F_EOM, 3, &frame_bytes);
        r.push(&buf[..n]);
        let mut out = vec![0u8; MAX_PAYLOAD];
        let (ch, _fl, l) = r.next(&mut out).unwrap();
        assert_eq!(ch, CH_FILE);
        assert_eq!(&out[..l], &frame_bytes[..]);
    }
    #[test]
    fn crc32_incremental_matches_oneshot() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 37 + 11) as u8).collect();
        let mut c = CRC32_INIT;
        for chunk in data.chunks(7) {
            c = crc32_update(c, chunk);
        }
        assert_eq!(crc32_final(c), crc32(&data));
    }
    #[test]
    fn try_frame_rejects_oversize_accepts_max() {
        let over = vec![0u8; MAX_PAYLOAD + 1];
        let at_max = vec![0u8; MAX_PAYLOAD];
        let mut out = vec![0u8; HDR_LEN + MAX_PAYLOAD + 1];
        // try_frame: over → Err (nothing emitted), exactly MAX_PAYLOAD → Ok.
        assert!(try_frame(&mut out, CH_CTRL, F_SOM | F_EOM, 1, &over).is_err());
        assert!(try_frame(&mut out, CH_CTRL, F_SOM | F_EOM, 1, &at_max).is_ok());
        // try_frame_into: over → Err and appends NOTHING; MAX_PAYLOAD and a small payload → Ok.
        let mut v = Vec::new();
        assert!(try_frame_into(&mut v, CH_CTRL, F_SOM | F_EOM, 1, &over).is_err());
        assert!(v.is_empty(), "try_frame_into must append nothing on Err");
        assert!(try_frame_into(&mut v, CH_CTRL, F_SOM | F_EOM, 1, &at_max).is_ok());
        assert_eq!(v.len(), HDR_LEN + MAX_PAYLOAD);
        v.clear();
        assert!(try_frame_into(&mut v, CH_CTRL, F_SOM | F_EOM, 1, b"ok").is_ok());
        assert_eq!(v.len(), HDR_LEN + 2);
    }
}
